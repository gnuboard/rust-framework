use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::BodyExt;
use laravel::Application;
use laravel::config::Env;
use laravel::console::clap;
use laravel::http::StatusCode;
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use tower::ServiceExt;

#[derive(Default)]
struct Log(Mutex<Vec<String>>);

impl Log {
    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Records `value` through the container, so recording also checks that the callback runs in the
/// application's context.
async fn record(value: impl Into<String>) -> laravel::Result<()> {
    laravel::resolve::<Log>().await?.0.lock().unwrap().push(value.into());
    Ok(())
}

fn defer_record(value: &'static str) -> laravel::defer::Deferred {
    laravel::defer(move || record(value))
}

/// The log once it holds `expected` entries, and a moment longer, so a callback that shouldn't run
/// has had its chance to.
async fn logged(app: &Application, expected: usize) -> Vec<String> {
    for _ in 0..400 {
        if app.resolve::<Log>().await.all().len() >= expected {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    app.resolve::<Log>().await.all()
}

fn app(reported: Arc<Mutex<Vec<String>>>, routes: impl FnOnce(&mut Router) + Send + Sync + 'static) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_services(|services| {
            services.instance(Log::default());
        })
        .with_routing(move |routing, _| {
            routing.api(routes);
        })
        .with_errors(move |errors, _| {
            errors.report_all(move |error| reported.lock().unwrap().push(error.to_string()));
        })
        .with_commands(|commands, _| {
            commands.add::<DeferWork>();
        })
        .create()
}

fn get(uri: &str) -> http::Request<laravel::axum::body::Body> {
    http::Request::get(uri)
        .header("host", "localhost")
        .body(laravel::axum::body::Body::empty())
        .unwrap()
}

#[tokio::test]
async fn deferred_callbacks_run_in_order_after_the_response_is_sent() {
    let reported = Arc::new(Mutex::new(Vec::new()));
    let app = app(Arc::clone(&reported), |route| {
        route.get("/visit", || async {
            laravel::context::add("tenant", "acme");
            laravel::defer(|| async {
                let tenant = laravel::context::get::<String>("tenant").unwrap_or_default();
                record(format!("first for {tenant}")).await
            });
            defer_record("replaced").name("dup");
            laravel::defer(|| async {
                Err::<(), laravel::Error>(std::io::Error::other("the deferred write failed").into())
            });
            laravel::defer(|| async {
                if true {
                    panic!("the deferred callback crashed");
                }
                Ok(())
            });
            defer_record("kept").name("dup");
            defer_record("forgotten").name("gone");
            laravel::defer::forget("gone");
            defer_record("last");
            assert_eq!(laravel::defer::pending(), 5);
            "visited"
        });
    });

    let response = app.clone().into_router().oneshot(get("/api/visit")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        app.resolve::<Log>().await.all().is_empty(),
        "nothing runs while the server still holds the body"
    );

    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"visited");

    assert_eq!(logged(&app, 3).await, ["first for acme", "kept", "last"]);
    let reported = reported.lock().unwrap().join("\n");
    assert!(reported.contains("the deferred write failed"), "{reported}");
    assert!(reported.contains("the deferred callback crashed"), "{reported}");
}

#[tokio::test]
async fn error_responses_run_only_the_callbacks_marked_always() {
    let app = app(Arc::default(), |route| {
        route.get("/failing", || async {
            defer_record("plain");
            defer_record("always").always();
            defer_record("not always").always().always_if(false);
            Err::<&str, _>(laravel::abort_with(422, "the input was wrong"))
        });
        route.get("/redirecting", || async {
            defer_record("redirect");
            laravel::http::Redirect::to("/elsewhere")
        });
    });

    app.get("/api/failing").await.assert_status(422);
    assert_eq!(logged(&app, 1).await, ["always"]);

    app.get("/api/redirecting").await.assert_redirect();
    assert_eq!(logged(&app, 2).await, ["always", "redirect"]);
}

#[tokio::test]
async fn responses_without_a_body_still_run_their_callbacks() {
    let app = app(Arc::default(), |route| {
        route.get("/empty", || async {
            defer_record("empty");
            StatusCode::NO_CONTENT
        });
        route.get("/quiet", || async { StatusCode::NO_CONTENT });
    });

    app.get("/api/quiet").await.assert_status(204);
    app.get("/api/empty").await.assert_status(204);
    assert_eq!(logged(&app, 1).await, ["empty"]);
}

#[tokio::test]
async fn callbacks_deferred_by_callbacks_run_in_the_same_pass() {
    let app = app(Arc::default(), |route| {
        route.get("/nested", || async {
            laravel::defer(|| async {
                record("outer").await?;
                defer_record("inner");
                Ok::<(), laravel::Error>(())
            });
            "nested"
        });
    });

    app.get("/api/nested").await.assert_ok();
    assert_eq!(logged(&app, 2).await, ["outer", "inner"]);
}

/// Defer work in a command.
#[derive(clap::Parser)]
#[command(name = "defer:work")]
struct DeferWork {
    #[arg(long)]
    fail: bool,
}

#[laravel::console::command]
impl DeferWork {
    async fn handle(self) -> laravel::Result<()> {
        defer_record("command");
        defer_record("command always").always();
        if self.fail {
            return Err(std::io::Error::other("the command failed").into());
        }
        Ok(())
    }
}

#[tokio::test]
async fn commands_run_their_callbacks_when_they_end() {
    let app = app(Arc::default(), |_| {});

    app.command("defer:work").await.assert_successful();
    assert_eq!(app.resolve::<Log>().await.all(), ["command", "command always"]);

    app.command("defer:work --fail").await.assert_failed();
    assert_eq!(
        app.resolve::<Log>().await.all(),
        ["command", "command always", "command always"]
    );
}
