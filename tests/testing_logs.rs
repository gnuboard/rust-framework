//! Capturing an application's log lines in a test, with `Application::capture_logs`.

use laravel::Application;
use laravel::config::Env;
use laravel::routing::Router;
use laravel::testing::{Level, MakesHttpRequests};
use serde_json::json;

use crate::support::failure;

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/posts/{post}", || async {
                    tracing::info!(post.id = 42, published = true, "Post viewed");
                    tracing::warn!(provider = %"postmark", "The mail provider is slow");
                    "viewed"
                });
                route.get("/broken", || async {
                    std::fs::read("/no/such/file")?;
                    Ok::<_, laravel::Error>("read")
                });
                route.get("/quiet", || async { "quiet" });
            });
        })
        .create()
}

#[tokio::test]
async fn a_request_s_lines_are_captured_with_their_level_message_and_fields() {
    let app = app();
    let logs = app.capture_logs();

    app.get("/posts/42").await.assert_ok();

    logs.assert_logged(Level::INFO, "Post viewed")
        .assert_logged(Level::WARN, "The mail provider")
        .assert_not_logged(Level::ERROR, "Post viewed")
        .assert_not_logged(Level::INFO, "The mail provider")
        .assert_nothing_logged_at(Level::ERROR)
        .assert_logged_where(|line| line.level == Level::WARN && line.field("provider") == Some(&json!("postmark")));

    let line = logs.find("Post viewed").expect("the line was captured");
    assert_eq!(line.level, Level::INFO);
    assert_eq!(line.message, "Post viewed");
    assert!(line.target.ends_with("testing_logs"), "{}", line.target);
    assert_eq!(line.fields.get("post.id"), Some(&json!(42)));
    assert_eq!(line.field("published"), Some(&json!(true)));
    assert_eq!(line.field("missing"), None);
    // The request's context comes from the span the line was written in...
    assert_eq!(line.field("method"), Some(&json!("GET")));
    assert_eq!(line.field("path"), Some(&json!("/posts/42")));
    assert_eq!(line.fields.get("path"), None);
    assert!(logs.find("No such line").is_none());
}

#[tokio::test]
async fn a_failure_is_captured_as_an_error_line() {
    let app = app();
    let logs = app.capture_logs();

    app.get("/broken").await.assert_server_error();

    logs.assert_logged_where(|line| line.level == Level::ERROR && line.target == "laravel::errors");
    let message = failure(|| {
        logs.assert_nothing_logged_at(Level::ERROR);
    });
    assert!(message.contains("lines were logged at ERROR or above"), "{message}");
}

#[tokio::test]
async fn each_application_captures_its_own_lines() {
    let (first, second) = (app(), app());
    let first_logs = first.capture_logs();
    let second_logs = second.capture_logs();

    first.get("/posts/1").await.assert_ok();
    second.get("/quiet").await.assert_ok();
    tracing::info!("Outside every application");

    first_logs.assert_logged(Level::INFO, "Post viewed");
    second_logs.assert_not_logged(Level::INFO, "Post viewed");
    for logs in [&first_logs, &second_logs] {
        logs.assert_not_logged(Level::INFO, "Outside every application");
    }

    second
        .scope(async || {
            tracing::debug!("Inside the second application");
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    second_logs.assert_logged(Level::DEBUG, "Inside the second application");
    first_logs.assert_not_logged(Level::DEBUG, "Inside the second application");
}

#[tokio::test]
async fn failed_assertions_list_the_captured_lines() {
    let app = app();
    let logs = app.capture_logs();

    app.get("/posts/42").await.assert_ok();

    let message = failure(|| {
        logs.assert_logged(Level::ERROR, "Post viewed");
    });
    assert!(message.contains("no ERROR line says `Post viewed`"), "{message}");
    assert!(message.contains("The mail provider is slow"), "{message}");
    let message = failure(|| {
        logs.assert_not_logged(Level::INFO, "Post");
    });
    assert!(message.contains("a INFO line says `Post`"), "{message}");
    let message = failure(|| {
        logs.assert_logged_where(|line| line.field("post.id") == Some(&json!(7)));
    });
    assert!(message.contains("no captured line matches"), "{message}");

    assert!(!logs.records().is_empty());
    logs.clear();
    assert!(logs.records().is_empty());
}
