//! `HandleCors::like_php_laravel`, which answers as PHP Laravel's `HandleCors` (`fruitcake/php-cors`) does.

use laravel::Application;
use laravel::config::Config;
use laravel::config::cors::Allowed;
use laravel::http::Method;
use laravel::http::middleware::HandleCors;
use laravel::routing::Router;
use laravel::testing::{MakesHttpRequests, TestResponse};
use laravel::time::ToSpan;

fn app(configure: impl FnOnce(&mut Config) + 'static) -> Application {
    Application::configure()
        .with_config(move |config, _| configure(config))
        .with_middleware(|middleware, _| {
            middleware.replace(HandleCors::like_php_laravel());
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/users", || async { "users" });
                route.options("/webhooks", || async { "webhook options" });
            });
        })
        .create()
}

fn vary(response: &TestResponse) -> Vec<String> {
    response
        .headers()
        .get_all("vary")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn responses_that_arent_preflights_dont_vary_by_what_a_preflight_asks() {
    let response = app(|_| {})
        .get("/api/users")
        .header("origin", "https://spa.example.com")
        .await;

    response.assert_ok().assert_header("access-control-allow-origin", "*");
    assert!(vary(&response).is_empty(), "{:?}", vary(&response));
}

#[tokio::test]
async fn preflights_are_no_content_and_answer_headers_nobody_asked_for() {
    let response = app(|config| config.cors.max_age = Some(0.seconds().into()))
        .request(Method::OPTIONS, "/api/users")
        .header("origin", "https://spa.example.com")
        .header("access-control-request-method", "delete")
        .await;

    response
        .assert_status(204)
        .assert_header("access-control-allow-origin", "*")
        .assert_header("access-control-allow-methods", "DELETE")
        .assert_header("access-control-allow-headers", "")
        .assert_header("access-control-max-age", "0")
        .assert_header_missing("access-control-allow-credentials");
    assert_eq!(
        vary(&response),
        ["Access-Control-Request-Method, Access-Control-Request-Headers"]
    );
}

#[tokio::test]
async fn preflights_repeat_the_headers_asked_for() {
    app(|_| {})
        .request(Method::OPTIONS, "/api/users")
        .header("origin", "https://spa.example.com")
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "content-type, x-custom-header")
        .await
        .assert_status(204)
        .assert_header("access-control-allow-headers", "content-type, x-custom-header")
        .assert_header_missing("access-control-max-age");
}

#[tokio::test]
async fn listed_methods_and_headers_are_answered_as_listed() {
    let response = app(|config| {
        config.cors.methods = Allowed::only(["GET", "POST"]);
        config.cors.headers = Allowed::only(["content-type", "x-requested-with"]);
    })
    .request(Method::OPTIONS, "/api/users")
    .header("origin", "https://spa.example.com")
    .header("access-control-request-method", "DELETE")
    .await;

    response
        .assert_status(204)
        .assert_header("access-control-allow-methods", "GET, POST")
        .assert_header("access-control-allow-headers", "content-type, x-requested-with");
    assert_eq!(vary(&response), ["Access-Control-Request-Method"]);
}

#[tokio::test]
async fn options_requests_that_arent_preflights_vary_by_the_request_method() {
    let response = app(|_| {})
        .request(Method::OPTIONS, "/api/webhooks")
        .header("origin", "https://spa.example.com")
        .await;

    response
        .assert_ok()
        .assert_see("webhook options")
        .assert_header("access-control-allow-origin", "*");
    assert_eq!(vary(&response), ["Access-Control-Request-Method"]);
}

#[tokio::test]
async fn a_single_origin_answers_every_request() {
    let app = app(|config| {
        config.cors.origins = Allowed::only(["https://spa.example.com"]);
        config.cors.credentials = true;
        config.cors.exposed_headers = vec![laravel::http::header::HeaderName::from_static("x-total")];
    });

    let response = app
        .get("/api/users")
        .header("origin", "https://other.example.com")
        .await;

    response
        .assert_header("access-control-allow-origin", "https://spa.example.com")
        .assert_header("access-control-allow-credentials", "true")
        .assert_header("access-control-expose-headers", "x-total");
    assert!(vary(&response).is_empty(), "{:?}", vary(&response));
}

#[tokio::test]
async fn several_origins_answer_the_requests_origin_and_vary_by_it() {
    let app = app(|config| {
        config.cors.origins = Allowed::only(["https://spa.example.com", "https://*.example.org"]);
        config.cors.credentials = true;
    });

    let allowed = app.get("/api/users").header("origin", "https://app.example.org").await;
    allowed
        .assert_header("access-control-allow-origin", "https://app.example.org")
        .assert_header("access-control-allow-credentials", "true");
    assert_eq!(vary(&allowed), ["Origin"]);

    let refused = app.get("/api/users").header("origin", "https://attacker.dev").await;
    refused
        .assert_header_missing("access-control-allow-origin")
        .assert_header_missing("access-control-allow-credentials");
    assert_eq!(vary(&refused), ["Origin"]);

    let preflight = app
        .request(Method::OPTIONS, "/api/users")
        .header("origin", "https://attacker.dev")
        .header("access-control-request-method", "POST")
        .await;
    preflight
        .assert_status(204)
        .assert_header_missing("access-control-allow-origin")
        .assert_header_missing("access-control-allow-methods");
    assert_eq!(vary(&preflight), ["Origin, Access-Control-Request-Method"]);
}

#[tokio::test]
async fn any_origin_with_credentials_answers_the_requests_origin() {
    let response = app(|config| config.cors.credentials = true)
        .get("/api/users")
        .header("origin", "https://spa.example.com")
        .await;

    response
        .assert_header("access-control-allow-origin", "https://spa.example.com")
        .assert_header("access-control-allow-credentials", "true");
    assert_eq!(vary(&response), ["Origin"]);
}

#[tokio::test]
async fn other_paths_get_no_cors_headers() {
    let response = app(|_| {}).get("/up").header("origin", "https://spa.example.com").await;

    response.assert_header_missing("access-control-allow-origin");
    assert!(vary(&response).is_empty(), "{:?}", vary(&response));
}
