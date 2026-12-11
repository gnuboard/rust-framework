use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::Request;
use laravel::testing::MakesHttpRequests;
use rstest::rstest;
use serde_json::json;
use tokio::sync::Notify;

use crate::support::TempDir;

/// Holds `/slow` requests after they've read the session, until the test releases them.
#[derive(Default)]
struct Gate {
    started: Notify,
    release: Notify,
}

fn application(driver: Driver, sessions: &TempDir) -> Application {
    let sessions = sessions.to_path_buf();

    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = driver;
            config.session.files = sessions;
        })
        .with_services(|app| {
            app.instance(Gate::default());
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post("/login", |request: Request| async move {
                    let session = request.session()?;
                    session.put("user", 7);
                    session.regenerate()?;
                    Ok::<_, laravel::Error>(session.id())
                });
                route.get("/show", |request: Request| async move {
                    Ok::<_, laravel::Error>(laravel::http::Json(
                        json!({ "user": request.session()?.get::<u64>("user") }),
                    ))
                });
                route.get("/slow", |request: Request| async move {
                    let gate = laravel::resolve::<Gate>().await?;
                    gate.started.notify_one();
                    gate.release.notified().await;
                    Ok::<_, laravel::Error>(request.session()?.id())
                });
                route.get("/id", |request: Request| async move {
                    Ok::<_, laravel::Error>(request.session()?.id())
                });
                route.get("/short", |request: Request| async move {
                    let session = request.session()?;
                    session.set_lifetime(laravel::time::ToSpan::minutes(30));
                    session.put("user", 8);
                    Ok::<_, laravel::Error>(session.id())
                });
                route.post(
                    "/logout",
                    |request: Request| async move { request.session()?.invalidate() },
                );
            });
        })
        .create()
}

#[rstest]
#[case::file(Driver::File)]
#[case::memory(Driver::Memory)]
#[tokio::test]
async fn a_request_in_flight_during_logout_does_not_store_the_session_again(#[case] driver: Driver) {
    let sessions = TempDir::new("session-stores");
    let app = application(driver, &sessions);
    let login = app.post("/login").await;
    app.get("/show")
        .with_cookies_from(&login)
        .await
        .assert_json(json!({ "user": 7 }));

    let gate = app.resolve::<Gate>().await;
    let (slow, ()) = tokio::join!(app.get("/slow").with_cookies_from(&login), async {
        gate.started.notified().await;
        app.post("/logout").with_cookies_from(&login).await.assert_ok();
        gate.release.notify_one();
    });

    assert_eq!(slow.text(), login.text());
    app.get("/show")
        .with_cookies_from(&slow)
        .await
        .assert_json(json!({ "user": null }));
}

#[rstest]
#[case::file(Driver::File)]
#[case::memory(Driver::Memory)]
#[tokio::test]
async fn a_session_id_the_store_does_not_hold_is_replaced(#[case] driver: Driver) {
    let sessions = TempDir::new("session-stores");
    let app = application(driver, &sessions);

    let chosen = "a".repeat(40);
    assert_ne!(app.get("/id").cookie("laravel_session", &chosen).await.text(), chosen);

    let guest = app.get("/id").await;
    app.post("/login").with_cookies_from(&guest).await.assert_ok();
    assert_ne!(app.get("/id").with_cookies_from(&guest).await.text(), guest.text());
}

fn max_ages(response: &laravel::testing::TestResponse) -> Vec<(String, Option<i64>)> {
    response
        .headers()
        .get_all(laravel::http::header::SET_COOKIE)
        .iter()
        .map(|value| {
            let value = value.to_str().unwrap();
            let name = value.split_once('=').unwrap().0.to_owned();
            let max_age = value
                .split("; ")
                .find_map(|attribute| attribute.strip_prefix("Max-Age="))
                .map(|seconds| seconds.parse().unwrap());
            (name, max_age)
        })
        .collect()
}

#[rstest]
#[case::cookie(Driver::Cookie)]
#[case::file(Driver::File)]
#[case::memory(Driver::Memory)]
#[tokio::test]
async fn a_request_can_change_its_sessions_lifetime(#[case] driver: Driver) {
    let sessions = TempDir::new("session-stores");
    let app = application(driver, &sessions);
    app.freeze_time();

    let mut configured = max_ages(&app.get("/id").await);
    configured.sort();
    assert_eq!(
        configured,
        [
            ("XSRF-TOKEN".to_owned(), Some(7200)),
            ("laravel_session".to_owned(), Some(7200))
        ]
    );

    let short = app.get("/short").await;
    let mut changed = max_ages(&short);
    changed.sort();
    assert_eq!(
        changed,
        [
            ("XSRF-TOKEN".to_owned(), Some(1800)),
            ("laravel_session".to_owned(), Some(1800))
        ],
        "the request's lifetime applies to its cookies"
    );

    let mut next = max_ages(&app.get("/id").with_cookies_from(&short).await);
    next.sort();
    assert_eq!(
        next,
        [
            ("XSRF-TOKEN".to_owned(), Some(7200)),
            ("laravel_session".to_owned(), Some(7200))
        ],
        "later requests start with the configured lifetime"
    );
}

#[tokio::test]
async fn a_cookie_session_expires_after_the_lifetime_its_request_gave_it() {
    let sessions = TempDir::new("session-stores");
    let app = application(Driver::Cookie, &sessions);
    app.freeze_time();

    let short = app.get("/short").await;
    let cookie = short.cookie("laravel_session").expect("a session cookie");
    app.travel(std::time::Duration::from_secs(29 * 60));
    app.get("/show")
        .cookie("laravel_session", &cookie)
        .await
        .assert_json(json!({ "user": 8 }));

    app.travel(std::time::Duration::from_secs(60));
    app.get("/show")
        .cookie("laravel_session", &cookie)
        .await
        .assert_json(json!({ "user": null }));
}

#[tokio::test]
async fn stores_clean_up_sessions_idle_longer_than_the_requests_lifetime() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
            config.session.lottery = laravel::lottery::Lottery { wins: 1, out_of: 1 };
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post("/login", |request: Request| async move {
                    request.session()?.put("user", 7);
                    Ok::<_, laravel::Error>("")
                });
                route.get("/show", |request: Request| async move {
                    Ok::<_, laravel::Error>(laravel::http::Json(
                        json!({ "user": request.session()?.get::<u64>("user") }),
                    ))
                });
                route.get("/short", |request: Request| async move {
                    request.session()?.set_lifetime(laravel::time::ToSpan::minutes(30));
                    Ok::<_, laravel::Error>("")
                });
            });
        })
        .create();
    app.freeze_time();

    let login = app.post("/login").await;
    app.travel(std::time::Duration::from_secs(40 * 60));
    app.get("/short").await;

    app.get("/show")
        .with_cookies_from(&login)
        .await
        .assert_json(json!({ "user": null }));
}

#[tokio::test]
async fn the_driver_and_lifetime_can_change_while_the_application_runs() {
    let sessions = TempDir::new("session-switch");
    let app = application(Driver::Memory, &sessions);
    let login = app.post("/login").await;
    app.get("/show")
        .with_cookies_from(&login)
        .await
        .assert_json(json!({ "user": 7 }));

    // A request that started before the change finishes with the store it started with...
    let manager = app.resolve::<laravel::session::SessionManager>().await;
    let gate = app.resolve::<Gate>().await;
    let configured = manager.driver();
    let (slow, ()) = tokio::join!(app.get("/slow").with_cookies_from(&login), async {
        gate.started.notified().await;
        manager.set_driver(Driver::File).await.unwrap();
        gate.release.notify_one();
    });
    slow.assert_ok();

    app.get("/show")
        .with_cookies_from(&login)
        .await
        .assert_json(json!({ "user": null }));
    let login = app.post("/login").await;
    app.get("/show")
        .with_cookies_from(&login)
        .await
        .assert_json(json!({ "user": 7 }));
    assert!(
        std::fs::read_dir(&*sessions).unwrap().count() > 0,
        "the file store holds the new sessions"
    );

    assert_eq!(manager.lifetime(), None);
    manager.set_lifetime(laravel::time::ToSpan::minutes(30));
    let mut ages = max_ages(&app.get("/id").await);
    ages.sort();
    assert_eq!(
        ages,
        [
            ("XSRF-TOKEN".to_owned(), Some(1800)),
            ("laravel_session".to_owned(), Some(1800))
        ]
    );
    assert!(manager.set_driver(Driver::Custom("dynamodb".into())).await.is_err());
    assert_ne!(configured, Driver::File);
    assert_eq!(manager.driver(), Driver::File, "a failed change keeps the driver");
}
