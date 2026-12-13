//! The session cookie's `Partitioned` attribute, and a route that hands out the CSRF cookie.

use laravel::Application;
use laravel::config::Env;
use laravel::config::session::Driver;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::{NoContent, header};
use laravel::routing::Router;
use laravel::testing::{MakesHttpRequests, TestResponse};

use crate::support::received_cookie;

fn app(env: &[(&str, &str)]) -> Application {
    Application::configure()
        .replace_env(env.iter().copied().collect::<Env>())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/sanctum/csrf-cookie", || async { NoContent });
                route.post("/submit", || async { "submitted" });
            });
        })
        .create()
}

fn set_cookies(response: &TestResponse) -> Vec<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_session_and_csrf_cookies_are_partitioned_when_configured() {
    let partitioned = app(&[
        ("SESSION_PARTITIONED_COOKIE", "true"),
        ("SESSION_SECURE_COOKIE", "true"),
        ("SESSION_SAME_SITE", "none"),
    ]);
    let cookies = set_cookies(&partitioned.get("/sanctum/csrf-cookie").await);
    assert_eq!(cookies.len(), 2, "{cookies:?}");
    for cookie in &cookies {
        assert!(cookie.contains("; Partitioned"), "{cookie}");
    }

    let cookies = set_cookies(&app(&[]).get("/sanctum/csrf-cookie").await);
    assert_eq!(cookies.len(), 2, "{cookies:?}");
    for cookie in &cookies {
        assert!(!cookie.to_ascii_lowercase().contains("partitioned"), "{cookie}");
    }
}

#[tokio::test]
async fn a_route_in_the_web_group_hands_out_the_csrf_cookie() {
    let app = app(&[]);

    let response = app.get("/sanctum/csrf-cookie").await;
    response.assert_no_content().assert_cookie_present("XSRF-TOKEN");
    assert_eq!(response.text(), "");

    // A client that sends the cookie's value back in `X-XSRF-TOKEN` passes the CSRF check...
    let xsrf = received_cookie(&response, "XSRF-TOKEN").unwrap();
    app.post("/submit")
        .header("sec-fetch-site", "cross-site")
        .with_cookies_from(&response)
        .header("x-xsrf-token", &xsrf)
        .await
        .assert_ok()
        .assert_see("submitted");
    app.post("/submit")
        .header("sec-fetch-site", "cross-site")
        .with_cookies_from(&response)
        .await
        .assert_status(403);
}
