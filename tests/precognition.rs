use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::container::Inject;
use laravel::http::middleware::HandlePrecognitiveRequests;
use laravel::http::{Middleware, Next, Request, Response};
use laravel::testing::prelude::*;
use laravel::validation::{Valid, Validate};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct StoreUser {
    #[validate(required, email)]
    email: String,
    #[validate(required, max_length(5))]
    name: String,
}

/// How many times a handler ran.
#[derive(Default)]
struct Calls(AtomicUsize);

async fn store(calls: Inject<Calls>, input: Valid<StoreUser>) -> String {
    calls.0.fetch_add(1, Ordering::SeqCst);
    format!("stored {} {}", input.email, input.name)
}

async fn ping(calls: Inject<Calls>) -> &'static str {
    calls.0.fetch_add(1, Ordering::SeqCst);
    "pong"
}

/// Says in a header whether the request it received is precognitive.
struct Tell;

impl Middleware for Tell {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let precognitive = request.is_precognitive();
        Ok(next
            .run(request)
            .await
            .with_header("x-precognitive", precognitive.to_string()))
    }
}

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(|app| {
            app.instance(Calls::default());
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.middleware(HandlePrecognitiveRequests).group(|route| {
                    route.post("/users", store).middleware(Tell);
                    route.get("/ping", ping);
                    route.get("/closure", || async { "ran" });
                });
                route.post("/plain", store);
            });
        })
        .create()
}

async fn calls(app: &Application) -> usize {
    app.resolve::<Calls>().await.0.load(Ordering::SeqCst)
}

fn valid() -> serde_json::Value {
    json!({ "email": "taylor@example.com", "name": "Tay" })
}

#[tokio::test]
async fn other_requests_run_the_handler_and_vary_by_precognition() {
    let app = app();

    let response = app.post("/api/users").json(valid()).await;

    response
        .assert_ok()
        .assert_see("stored taylor@example.com Tay")
        .assert_header_contains("vary", "Precognition")
        .assert_header("x-precognitive", "false")
        .assert_header_missing("precognition")
        .assert_header_missing("precognition-success");
    assert_eq!(calls(&app).await, 1);

    // Any other value of the header isn't precognitive either...
    app.post("/api/users")
        .header("precognition", "1")
        .json(valid())
        .await
        .assert_ok()
        .assert_header_missing("precognition");
    assert_eq!(calls(&app).await, 2);
}

#[tokio::test]
async fn a_precognitive_request_that_would_reach_its_handler_succeeds_without_running_it() {
    let app = app();

    let response = app
        .post("/api/users")
        .header("precognition", "true")
        .json(valid())
        .await;

    response
        .assert_no_content()
        .assert_header("precognition", "true")
        .assert_header("precognition-success", "true")
        .assert_header("vary", "Precognition")
        .assert_header("x-precognitive", "true");
    assert_eq!(response.text(), "");
    assert_eq!(calls(&app).await, 0);

    for path in ["/api/ping", "/api/closure"] {
        app.get(path)
            .header("precognition", "true")
            .await
            .assert_no_content()
            .assert_header("precognition-success", "true");
    }
    assert_eq!(calls(&app).await, 0);
}

#[tokio::test]
async fn a_precognitive_request_with_invalid_input_gets_the_errors() {
    let app = app();

    let response = app
        .post("/api/users")
        .header("precognition", "true")
        .json(json!({ "email": "not-an-email", "name": "Taylor Otwell" }))
        .await;

    response
        .assert_status(422)
        .assert_invalid(&["email", "name"])
        .assert_header("precognition", "true")
        .assert_header("vary", "Precognition")
        .assert_header_missing("precognition-success");
    assert_eq!(calls(&app).await, 0);
}

#[tokio::test]
async fn validate_only_reports_the_listed_fields_alone() {
    let app = app();
    let request = |only: &str, body: serde_json::Value| {
        app.post("/api/users")
            .header("precognition", "true")
            .header("precognition-validate-only", only)
            .json(body)
    };

    let invalid = json!({ "email": "not-an-email", "name": "Taylor Otwell" });
    let response = request("name", invalid.clone()).await;
    response
        .assert_status(422)
        .assert_invalid(&["name"])
        .assert_valid(&["email"]);

    let response = request("email,name", invalid).await;
    response.assert_status(422).assert_invalid(&["email", "name"]);

    // The listed field is valid, so the request succeeds whatever the other fields hold...
    request("name", json!({ "email": "not-an-email", "name": "Tay" }))
        .await
        .assert_no_content()
        .assert_header("precognition-success", "true")
        .assert_header("precognition", "true");
    request("email", json!({ "email": "taylor@example.com" }))
        .await
        .assert_no_content()
        .assert_header("precognition-success", "true");
    assert_eq!(calls(&app).await, 0);
}

#[tokio::test]
async fn routes_without_the_middleware_ignore_the_header() {
    let app = app();

    let response = app
        .post("/api/plain")
        .header("precognition", "true")
        .header("precognition-validate-only", "name")
        .json(valid())
        .await;
    response.assert_ok().assert_header_missing("precognition");
    assert!(!response.header("vary").unwrap_or_default().contains("Precognition"));
    assert_eq!(calls(&app).await, 1);

    // Without the middleware, every field is validated...
    app.post("/api/plain")
        .header("precognition", "true")
        .header("precognition-validate-only", "name")
        .json(json!({ "email": "not-an-email", "name": "Tay" }))
        .await
        .assert_status(422)
        .assert_invalid(&["email"]);
}
