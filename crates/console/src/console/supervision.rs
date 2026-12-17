//! What a process supervisor hands the long-running commands: a listening socket, a socket to
//! report readiness on, and standard input as a stop channel.
//!
//! `serve` and `reverb:start` accept connections on a socket the supervisor passes, instead of
//! binding their own, so the supervisor can start a new process on the same socket before it
//! stops the old one. Each long-running command reports that it's ready once it has booted, and
//! stops gracefully when the supervisor closes its standard input, which works on every platform,
//! where a signal can't single out one process on Windows.
//!
//! The variables:
//!
//! | Variable | Meaning |
//! | --- | --- |
//! | `LISTEN_FDS` | `1` passes one listening TCP socket. On Unix, it's descriptor 3, as systemd's socket activation passes it. On Windows, the supervisor writes the socket's `WSAPROTOCOL_INFOW`, from `WSADuplicateSocketW` for this process, as one line of hexadecimal on standard input |
//! | `LISTEN_PID` | Unix only and optional: the process the socket is for. Another process ignores the socket |
//! | `NOTIFY_SOCKET` | Where to send `READY=1`: a Unix datagram socket's path, or on Linux an abstract name starting with `@`, as systemd's notification socket. On Windows, a named pipe's path |
//! | `LARAVEL_STOP_ON_STDIN_CLOSE` | `1` or `true` stops the command gracefully once standard input closes, as `SIGTERM` does |
//!
//! `Application::run` reads the variables before the command runs and removes them, so processes
//! that the command starts, such as the `schedule:run` that `schedule:work` starts every minute,
//! don't take them too.

use std::ffi::OsString;
use std::io;
use std::sync::{Mutex, OnceLock, PoisonError};

use tokio::sync::watch;

const LISTEN_FDS: &str = "LISTEN_FDS";
const LISTEN_PID: &str = "LISTEN_PID";
const LISTEN_FDNAMES: &str = "LISTEN_FDNAMES";
const NOTIFY_SOCKET: &str = "NOTIFY_SOCKET";
const STOP_ON_STDIN_CLOSE: &str = "LARAVEL_STOP_ON_STDIN_CLOSE";

/// What the supervisor handed this process.
#[derive(Debug, Default)]
struct Handed {
    /// The passed listening socket, or why it can't be used, until a server takes it.
    listener: Mutex<Option<io::Result<std::net::TcpListener>>>,
    /// Where to report readiness.
    notify: Option<OsString>,
    /// Whether closing standard input stops the command.
    stop_on_stdin_close: bool,
}

static HANDED: OnceLock<Handed> = OnceLock::new();

/// What the variables ask for, before the process takes the socket.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    /// The number of passed sockets, or why the count can't be read.
    sockets: Result<u32, String>,
    notify: Option<OsString>,
    stop_on_stdin_close: bool,
}

impl Request {
    fn read(var: impl Fn(&str) -> Option<OsString>, pid: u32) -> Self {
        let text = |name: &str| var(name).map(|value| value.to_string_lossy().trim().to_owned());
        let for_this_process = text(LISTEN_PID).is_none_or(|listen_pid| listen_pid == pid.to_string());
        let sockets = match text(LISTEN_FDS) {
            Some(count) if for_this_process => count
                .parse()
                .map_err(|_| format!("`{LISTEN_FDS}` must be a number of sockets, not `{count}`")),
            _ => Ok(0),
        };

        Self {
            sockets,
            notify: var(NOTIFY_SOCKET).filter(|path| !path.is_empty()),
            stop_on_stdin_close: text(STOP_ON_STDIN_CLOSE)
                .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true")),
        }
    }

    fn listener(&self) -> Option<io::Result<std::net::TcpListener>> {
        match &self.sockets {
            Ok(0) => None,
            Ok(1) => Some(passed_listener()),
            Ok(count) => Some(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the supervisor passed {count} sockets, but a server listens on one"),
            ))),
            Err(message) => Some(Err(io::Error::new(io::ErrorKind::InvalidInput, message.clone()))),
        }
    }
}

/// Take what a supervisor handed this process from its environment, and remove the variables.
///
/// # Safety
///
/// This removes environment variables, so no other thread may read or write the environment
/// while it runs. Call it before the process starts other threads, as `Application::run` does.
#[doc(hidden)]
pub unsafe fn adopt() {
    let request = Request::read(|name| std::env::var_os(name), std::process::id());
    let handed = Handed {
        listener: Mutex::new(request.listener()),
        notify: request.notify,
        stop_on_stdin_close: request.stop_on_stdin_close,
    };

    for name in [
        LISTEN_FDS,
        LISTEN_PID,
        LISTEN_FDNAMES,
        NOTIFY_SOCKET,
        STOP_ON_STDIN_CLOSE,
    ] {
        // SAFETY: the caller promises that no other thread uses the environment yet.
        unsafe { std::env::remove_var(name) };
    }
    let _ = HANDED.set(handed);
}

/// Take the listening socket that the supervisor passed, if it passed one and no server has taken
/// it yet. The socket is in nonblocking mode, ready for Tokio.
///
/// # Errors
///
/// Fails when the supervisor's variables are invalid or the passed socket isn't a listening TCP
/// socket.
#[doc(hidden)]
pub fn take_listener() -> io::Result<Option<tokio::net::TcpListener>> {
    let Some(handed) = HANDED.get() else {
        return Ok(None);
    };
    let Some(listener) = handed.listener.lock().unwrap_or_else(PoisonError::into_inner).take() else {
        return Ok(None);
    };
    let listener = listener?;
    listener.set_nonblocking(true)?;

    tokio::net::TcpListener::from_std(listener).map(Some)
}

/// Tell the supervisor that the command has booted and is ready for work. Does nothing when the
/// supervisor gave no notification socket.
#[doc(hidden)]
pub fn notify_ready() {
    let Some(socket) = HANDED.get().and_then(|handed| handed.notify.as_ref()) else {
        return;
    };
    let message = format!("READY=1\nMAINPID={}\n", std::process::id());
    if let Err(error) = notify(socket, message.as_bytes()) {
        crate::foundation::telemetry::logging(&error, || {
            tracing::warn!(
                target: "laravel::console",
                "Couldn't tell the supervisor at `{}` that this process is ready: {error}",
                socket.to_string_lossy(),
            );
        });
    }
}

/// A future that completes once the supervisor closes standard input, or `None` when the
/// supervisor didn't ask for that.
#[doc(hidden)]
pub fn stop_request() -> Option<impl Future<Output = ()> + Send + 'static> {
    static CLOSED: OnceLock<watch::Receiver<bool>> = OnceLock::new();

    if !HANDED.get().is_some_and(|handed| handed.stop_on_stdin_close) {
        return None;
    }
    let mut closed = CLOSED.get_or_init(watch_stdin).clone();

    Some(async move {
        // Without the reading thread, standard input can't report its close...
        if closed.wait_for(|closed| *closed).await.is_err() {
            std::future::pending::<()>().await;
        }
    })
}

fn watch_stdin() -> watch::Receiver<bool> {
    let (closed, receiver) = watch::channel(false);
    let reading = std::thread::Builder::new()
        .name("laravel-stdin-close".into())
        .spawn(move || {
            wait_for_close(&mut io::stdin());
            closed.send_replace(true);
        });
    if let Err(error) = reading {
        crate::foundation::telemetry::logging(&error, || {
            tracing::warn!(
                target: "laravel::console",
                "Couldn't watch standard input, so closing it won't stop this process: {error}",
            );
        });
    }
    receiver
}

/// Read and discard input until it ends or fails.
fn wait_for_close(input: &mut impl io::Read) {
    let mut buffer = [0_u8; 256];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

#[cfg(unix)]
fn passed_listener() -> io::Result<std::net::TcpListener> {
    use std::os::fd::FromRawFd as _;

    // Socket activation passes the first socket as descriptor 3...
    const FIRST: i32 = 3;

    // SAFETY: `fcntl` only reads and sets the descriptor's flags, and fails on a closed descriptor.
    let flags = unsafe { libc::fcntl(FIRST, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{LISTEN_FDS}` passes a socket, but descriptor {FIRST} isn't open"),
        ));
    }
    // Supervisors pass the socket without close-on-exec, which the processes this one starts mustn't inherit...
    // SAFETY: as above.
    if unsafe { libc::fcntl(FIRST, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor is open, and `LISTEN_FDS` gives it to this process, so nothing else owns it.
    let listener = unsafe { std::net::TcpListener::from_raw_fd(FIRST) };
    listener.local_addr().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("`{LISTEN_FDS}` passes descriptor {FIRST}, which isn't a TCP socket: {error}"),
        )
    })?;

    Ok(listener)
}

#[cfg(windows)]
fn passed_listener() -> io::Result<std::net::TcpListener> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;

    windows::listener(line.trim())
}

#[cfg(not(any(unix, windows)))]
fn passed_listener() -> io::Result<std::net::TcpListener> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "a passed listening socket isn't supported on this platform",
    ))
}

#[cfg(unix)]
fn notify(socket: &std::ffi::OsStr, message: &[u8]) -> io::Result<()> {
    use std::os::unix::net::UnixDatagram;

    let sender = UnixDatagram::unbound()?;
    #[cfg(target_os = "linux")]
    if let Some(name) = socket.as_encoded_bytes().strip_prefix(b"@") {
        use std::os::linux::net::SocketAddrExt as _;

        let address = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
        sender.send_to_addr(message, &address)?;
        return Ok(());
    }
    sender.send_to(message, socket)?;

    Ok(())
}

#[cfg(windows)]
fn notify(socket: &std::ffi::OsStr, message: &[u8]) -> io::Result<()> {
    use std::io::Write as _;

    std::fs::OpenOptions::new().write(true).open(socket)?.write_all(message)
}

#[cfg(not(any(unix, windows)))]
fn notify(_: &std::ffi::OsStr, _: &[u8]) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "a notification socket isn't supported on this platform",
    ))
}

/// A socket shared by another process, from `WSADuplicateSocketW`.
#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::io::FromRawSocket as _;

    /// `WSAPROTOCOL_INFOW`, as `winsock2.h` declares it, which passes through unread.
    #[repr(C)]
    struct ProtocolInfo([u32; 157]);

    /// Room for `WSADATA`, which is 408 bytes on 64-bit Windows and 400 on 32-bit.
    #[repr(C)]
    struct WsaData([u64; 64]);

    const FROM_PROTOCOL_INFO: i32 = -1;
    const WSA_FLAG_OVERLAPPED: u32 = 0x01;
    const WSA_FLAG_NO_HANDLE_INHERIT: u32 = 0x80;
    const INVALID_SOCKET: usize = !0;

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAStartup(version: u16, data: *mut WsaData) -> i32;
        fn WSASocketW(
            family: i32,
            kind: i32,
            protocol: i32,
            info: *const ProtocolInfo,
            group: u32,
            flags: u32,
        ) -> usize;
        fn WSAGetLastError() -> i32;
    }

    pub(super) fn listener(hex: &str) -> io::Result<std::net::TcpListener> {
        let bytes = hex::decode(hex).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the passed socket's protocol information isn't hexadecimal: {error}"),
            )
        })?;
        let mut info = ProtocolInfo([0; 157]);
        if bytes.len() != size_of::<ProtocolInfo>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the passed socket's protocol information is {} bytes, not {}",
                    bytes.len(),
                    size_of::<ProtocolInfo>()
                ),
            ));
        }
        for (word, chunk) in info.0.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *word = u32::from_ne_bytes(*chunk);
        }

        // SAFETY: `WSAStartup` writes at most `WSADATA`'s size into `data`, which is larger. Winsock counts the
        // startups, so this one only keeps Winsock started, whatever the standard library has done.
        let started = unsafe {
            let mut data = WsaData([0; 64]);
            WSAStartup(0x0202, &raw mut data)
        };
        if started != 0 {
            return Err(io::Error::from_raw_os_error(started));
        }
        // SAFETY: `info` is a whole `WSAPROTOCOL_INFOW`, which `WSASocketW` only reads. The new socket belongs to
        // nothing else, so the listener may own it.
        unsafe {
            let socket = WSASocketW(
                FROM_PROTOCOL_INFO,
                FROM_PROTOCOL_INFO,
                FROM_PROTOCOL_INFO,
                &raw const info,
                0,
                WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
            );
            if socket == INVALID_SOCKET {
                return Err(io::Error::from_raw_os_error(WSAGetLastError()));
            }
            Ok(std::net::TcpListener::from_raw_socket(socket as u64))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn request(vars: &[(&str, &str)], pid: u32) -> Request {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
            .collect();
        Request::read(|name| vars.get(name).cloned(), pid)
    }

    #[test]
    fn nothing_is_handed_without_the_variables() {
        let request = request(&[], 7);

        assert_eq!(
            request,
            Request {
                sockets: Ok(0),
                notify: None,
                stop_on_stdin_close: false,
            }
        );
        assert!(request.listener().is_none());
    }

    #[test]
    fn reads_the_socket_count_the_notification_socket_and_the_stop_channel() {
        let request = request(
            &[
                ("LISTEN_FDS", " 1 "),
                ("NOTIFY_SOCKET", "/run/app/notify"),
                ("LARAVEL_STOP_ON_STDIN_CLOSE", "true"),
            ],
            7,
        );

        assert_eq!(request.sockets, Ok(1));
        assert_eq!(request.notify, Some(OsString::from("/run/app/notify")));
        assert!(request.stop_on_stdin_close);
    }

    #[test]
    fn sockets_for_another_process_are_ignored() {
        assert_eq!(request(&[("LISTEN_FDS", "1"), ("LISTEN_PID", "8")], 7).sockets, Ok(0));
        assert_eq!(request(&[("LISTEN_FDS", "1"), ("LISTEN_PID", "7")], 7).sockets, Ok(1));
    }

    #[test]
    fn only_one_or_true_stops_on_close_and_an_empty_socket_is_none() {
        for value in ["0", "false", "yes", ""] {
            assert!(
                !request(&[("LARAVEL_STOP_ON_STDIN_CLOSE", value)], 7).stop_on_stdin_close,
                "{value}"
            );
        }
        assert!(request(&[("LARAVEL_STOP_ON_STDIN_CLOSE", "1")], 7).stop_on_stdin_close);
        assert_eq!(request(&[("NOTIFY_SOCKET", "")], 7).notify, None);
    }

    #[test]
    fn invalid_counts_fail_when_a_server_takes_the_socket() {
        let error = request(&[("LISTEN_FDS", "two")], 7).listener().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "`LISTEN_FDS` must be a number of sockets, not `two`");

        let error = request(&[("LISTEN_FDS", "2")], 7).listener().unwrap().unwrap_err();
        assert_eq!(
            error.to_string(),
            "the supervisor passed 2 sockets, but a server listens on one"
        );
    }

    #[test]
    fn waiting_for_close_ends_at_the_end_of_the_input() {
        let mut input = io::Cursor::new(vec![b'x'; 1000]);
        wait_for_close(&mut input);

        assert_eq!(input.position(), 1000);
    }

    #[cfg(unix)]
    #[test]
    fn notifies_a_datagram_socket_with_the_process_id() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notify");
        let receiver = std::os::unix::net::UnixDatagram::bind(&path).unwrap();

        notify(path.as_os_str(), b"READY=1\n").unwrap();

        let mut buffer = [0_u8; 64];
        let read = receiver.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..read], b"READY=1\n");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn notifies_an_abstract_socket() {
        use std::os::linux::net::SocketAddrExt as _;

        let name = format!("laravel-notify-test-{}", std::process::id());
        let address = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let receiver = std::os::unix::net::UnixDatagram::bind_addr(&address).unwrap();

        notify(&OsString::from(format!("@{name}")), b"READY=1\n").unwrap();

        let mut buffer = [0_u8; 64];
        let read = receiver.recv(&mut buffer).unwrap();
        assert_eq!(&buffer[..read], b"READY=1\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_notification_socket_fails() {
        let directory = tempfile::tempdir().unwrap();

        assert!(notify(directory.path().join("missing").as_os_str(), b"READY=1\n").is_err());
    }
}
