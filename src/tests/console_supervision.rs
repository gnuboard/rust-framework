//! Tests of `console::supervision` that need an application: a supervisor passes `serve` its
//! listening socket, waits for each process to report readiness, and stops a process by closing its
//! standard input, as a supervisor that restarts the server without dropping connections does.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsRawFd as _;
use std::os::unix::net::UnixDatagram;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use crate::Application;
use crate::config::Env;

const CHILD: &str = "LARAVEL_SUPERVISED_CHILD";
const GENERATION: &str = "LARAVEL_SUPERVISED_GENERATION";
const PATIENCE: Duration = Duration::from_secs(30);

/// A long-running command of an application's own.
#[crate::console::command("feeds:watch", long_running)]
async fn watch_feeds(console: &mut crate::console::Console) -> crate::Result<()> {
    let shutdown = console.trap_shutdown()?;
    console.notify_ready();
    shutdown.wait().await;
    Ok(())
}

/// A command that waits for a signal as a program without a console does.
#[crate::console::command("feeds:supervise", long_running)]
async fn supervise_feeds(console: &mut crate::console::Console) {
    let mut signal = std::pin::pin!(crate::console::shutdown_signal());
    // Polling starts to handle the signals, so one that arrives after the notice isn't missed...
    assert!(futures_util::poll!(&mut signal).is_pending());
    console.notify_ready();
    signal.await;
}

// The supervised processes are children that run this test, so the test runner never takes a socket...
#[test]
fn supervised_child() {
    let Ok(command) = std::env::var(CHILD) else {
        return;
    };
    let generation = std::env::var(GENERATION).unwrap_or_default();
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_KEY", ""),
            ("REVERB_APP_ID", "1"),
            ("REVERB_APP_KEY", "key"),
            ("REVERB_APP_SECRET", "secret"),
        ]))
        .with_config(|config, _| {
            config.logging.channels = Vec::new();
            config.server.shutdown_timeout = Duration::from_secs(5).into();
            // The worker only has to start and stop, so its queue's table needn't exist...
            #[cfg(feature = "database-sqlite")]
            {
                config.database.connections.insert(
                    "sqlite".into(),
                    crate::config::database::ConnectionConfig::new("sqlite::memory:"),
                );
                config.database.default = "sqlite".into();
            }
        })
        .with_commands(|commands, _| {
            commands.add::<watch_feeds>().add::<supervise_feeds>();
        })
        .with_routing(move |routing, _| {
            routing.routes(move |route| {
                route.get("/generation", move || {
                    let generation = generation.clone();
                    async move { generation }
                });
                route.get("/slow", || async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    "slow"
                });
                route.get("/handed", || async { handed() });
            });
        })
        .create();

    // The passed socket wins over the address, so serving on port 1, which needs privileges, proves it's used...
    let arguments: Vec<OsString> = match command.as_str() {
        "serve" => vec!["serve".into(), "--port".into(), "1".into()],
        "reverb:start" => vec!["reverb:start".into(), "--port".into(), "1".into()],
        "queue:work" => vec!["queue:work".into(), "database".into(), "--sleep".into(), "1".into()],
        other => vec![other.into()],
    };

    assert_eq!(app.run_with("app".into(), arguments), ExitCode::SUCCESS);
}

/// What the child still sees of the supervisor's variables and socket.
fn handed() -> String {
    let variables = [
        "LISTEN_FDS",
        "LISTEN_PID",
        "NOTIFY_SOCKET",
        "LARAVEL_STOP_ON_STDIN_CLOSE",
    ]
    .into_iter()
    .filter(|name| std::env::var_os(name).is_some())
    .collect::<Vec<_>>();
    // SAFETY: `fcntl` only reads descriptor 3's flags.
    let flags = unsafe { libc::fcntl(3, libc::F_GETFD) };

    format!(
        "variables={variables:?} close_on_exec={}",
        flags & libc::FD_CLOEXEC != 0
    )
}

struct Supervisor {
    listener: TcpListener,
    notifications: UnixDatagram,
    notify: PathBuf,
    _directory: tempfile::TempDir,
}

impl Supervisor {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let notify = directory.path().join("notify");
        let notifications = UnixDatagram::bind(&notify).unwrap();
        notifications.set_read_timeout(Some(PATIENCE)).unwrap();

        Self {
            listener: TcpListener::bind("127.0.0.1:0").unwrap(),
            notifications,
            notify,
            _directory: directory,
        }
    }

    fn address(&self) -> SocketAddr {
        self.listener.local_addr().unwrap()
    }

    /// Start a command with the socket as descriptor 3, as socket activation passes it.
    fn start(&self, command: &str, generation: u32, stop_on_close: bool) -> Child {
        let mut process = self.command(command, generation, stop_on_close);
        let socket = self.listener.as_raw_fd();
        process.env("LISTEN_FDS", "1");
        // SAFETY: between `fork` and `exec`, only `fcntl` and `dup2`, which are async-signal-safe.
        unsafe {
            process.pre_exec(move || {
                let result = if socket == 3 {
                    let flags = libc::fcntl(3, libc::F_GETFD);
                    libc::fcntl(3, libc::F_SETFD, flags & !libc::FD_CLOEXEC)
                } else {
                    libc::dup2(socket, 3)
                };
                if result < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }

        process.spawn().unwrap()
    }

    /// Start a command without a socket.
    fn start_without_socket(&self, command: &str, stop_on_close: bool) -> Child {
        self.command(command, 0, stop_on_close).spawn().unwrap()
    }

    fn command(&self, command: &str, generation: u32, stop_on_close: bool) -> Command {
        let mut process = Command::new(std::env::current_exe().unwrap());
        process
            .args(["--exact", "tests::console_supervision::supervised_child", "--nocapture"])
            .env(CHILD, command)
            .env(GENERATION, generation.to_string())
            .env("NOTIFY_SOCKET", &self.notify)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if stop_on_close {
            process.env("LARAVEL_STOP_ON_STDIN_CLOSE", "1");
        }
        process
    }

    /// Wait for the child to report readiness, returning how long that took.
    fn ready(&self, child: &mut Child) -> Duration {
        let started = Instant::now();
        let mut buffer = [0_u8; 256];
        let read = match self.notifications.recv(&mut buffer) {
            Ok(read) => read,
            Err(error) => {
                child.kill().unwrap();
                panic!("no readiness: {error}: {:?}", output(child));
            }
        };
        let message = String::from_utf8_lossy(&buffer[..read]);

        assert_eq!(message, format!("READY=1\nMAINPID={}\n", child.id()));
        started.elapsed()
    }
}

/// Close the child's standard input and wait for it to exit successfully.
fn stop(mut child: Child) -> Duration {
    let started = Instant::now();
    drop(child.stdin.take());
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > PATIENCE {
            child.kill().unwrap();
            panic!("the child didn't stop: {:?}", output(&mut child));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let elapsed = started.elapsed();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    elapsed
}

fn output(child: &mut Child) -> (String, String) {
    let mut stdout = String::new();
    let mut stderr = String::new();
    let _ = child.wait();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr);
    }
    (stdout, stderr)
}

/// Send one request on a new connection and return the status line and body.
fn get(address: SocketAddr, path: &str) -> io::Result<(String, String)> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    let status = response.lines().next().unwrap_or_default().to_owned();
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();

    Ok((status, body))
}

#[test]
fn serve_takes_the_passed_socket_reports_readiness_and_stops_once_stdin_closes() {
    let supervisor = Supervisor::new();
    let mut child = supervisor.start("serve", 1, true);
    supervisor.ready(&mut child);

    assert_eq!(
        get(supervisor.address(), "/generation").unwrap(),
        ("HTTP/1.1 200 OK".into(), "1".into())
    );
    // The child removed the variables, so its own children don't take them, and won't pass on the socket...
    assert_eq!(
        get(supervisor.address(), "/handed").unwrap().1,
        "variables=[] close_on_exec=true"
    );

    // A request in progress when the supervisor closes standard input still finishes...
    let address = supervisor.address();
    let slow = std::thread::spawn(move || get(address, "/slow"));
    std::thread::sleep(Duration::from_millis(100));
    stop(child);

    assert_eq!(slow.join().unwrap().unwrap(), ("HTTP/1.1 200 OK".into(), "slow".into()));
}

#[test]
fn restarting_on_the_passed_socket_fails_no_request() {
    const REQUESTS: u32 = 400;
    const INTERVAL: Duration = Duration::from_millis(5);

    let supervisor = Supervisor::new();
    let mut current = supervisor.start("serve", 1, true);
    supervisor.ready(&mut current);

    // Each request starts on its own schedule, whatever happens to the requests before it...
    let address = supervisor.address();
    let start = Arc::new(Barrier::new(2));
    let load = {
        let start = Arc::clone(&start);
        std::thread::spawn(move || {
            start.wait();
            let began = Instant::now();
            let requests: Vec<_> = (0..REQUESTS)
                .map(|index| {
                    let at = began + INTERVAL * index;
                    std::thread::spawn(move || {
                        std::thread::sleep(at.saturating_duration_since(Instant::now()));
                        get(address, "/generation")
                    })
                })
                .collect();
            requests
                .into_iter()
                .map(|request| request.join().unwrap())
                .collect::<Vec<_>>()
        })
    };

    start.wait();
    let mut restarts = Vec::new();
    for generation in 2..=3 {
        std::thread::sleep(Duration::from_millis(400));
        let mut next = supervisor.start("serve", generation, true);
        let ready = supervisor.ready(&mut next);
        let previous = std::mem::replace(&mut current, next);
        restarts.push((ready, stop(previous)));
    }
    let responses = load.join().unwrap();
    stop(current);

    let failures: Vec<_> = responses
        .iter()
        .filter(|response| !matches!(response, Ok((status, _)) if status == "HTTP/1.1 200 OK"))
        .collect();
    assert!(
        failures.is_empty(),
        "{} of {REQUESTS} failed: {failures:?}",
        failures.len()
    );
    let generations: BTreeSet<_> = responses.into_iter().map(|response| response.unwrap().1).collect();
    assert!(generations.contains("1"), "{generations:?}");
    assert!(generations.len() >= 2, "{generations:?} after restarts {restarts:?}");
}

#[test]
fn closing_stdin_stops_nothing_unless_the_supervisor_asks_for_it() {
    let supervisor = Supervisor::new();
    let mut child = supervisor.start("serve", 1, false);
    supervisor.ready(&mut child);

    drop(child.stdin.take());
    std::thread::sleep(Duration::from_millis(300));

    assert!(child.try_wait().unwrap().is_none(), "the server is still running");
    assert_eq!(get(supervisor.address(), "/generation").unwrap().1, "1");
    // SAFETY: the child hasn't been waited for, so its process ID is still its own.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGTERM) };
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn the_worker_and_the_scheduler_report_readiness_and_stop_once_stdin_closes() {
    let supervisor = Supervisor::new();
    let mut commands = vec!["schedule:work", "feeds:watch"];
    if cfg!(feature = "database-sqlite") {
        commands.push("queue:work");
    }
    for command in commands {
        let mut child = supervisor.start_without_socket(command, true);
        supervisor.ready(&mut child);
        let stopped = stop(child);

        assert!(stopped < Duration::from_secs(5), "{command} took {stopped:?}");
    }
}

#[test]
fn code_without_a_console_waits_for_signals() {
    let supervisor = Supervisor::new();
    let mut child = supervisor.start_without_socket("feeds:supervise", false);
    supervisor.ready(&mut child);

    // SAFETY: the child hasn't been waited for, so its process ID is still its own.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGTERM) };
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(feature = "reverb")]
#[test]
fn reverb_takes_the_passed_socket_and_stops_once_stdin_closes() {
    let supervisor = Supervisor::new();
    let mut child = supervisor.start("reverb:start", 1, true);
    supervisor.ready(&mut child);

    let (status, _) = get(supervisor.address(), "/").unwrap();
    assert!(status.starts_with("HTTP/1.1 "), "{status}");
    stop(child);
}
