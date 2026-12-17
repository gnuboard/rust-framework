//! Requests that the application sends to its own routes while it handles another.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::config::Env;
use laravel::foundation::{InternalRequest, InternalResponse, is_internal_request};
use laravel::http::middleware::{Throttle, Timeout};
use laravel::http::{Json, Middleware, Next, Request, Response, StatusCode};
use laravel::routing::Router;
use laravel::session::Session;
use laravel::testing::MakesHttpRequests;
use laravel::time::ToSpan;
use serde_json::{Value, json};

/// Tags each response with the kind of middleware that saw it.
struct Tag(&'static str);

impl Middleware for Tag {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let mut response = next.run(request).await;
        response.headers_mut().insert(self.0, "ran".parse()?);
        Ok(response)
    }
}

#[derive(Clone)]
struct Trusted(&'static str);

async fn describe(request: Request) -> Json<Value> {
    laravel::context::add("inner", "value");
    Json(json!({
        "id": request.id(),
        "ip": request.ip().to_string(),
        "origin": request.origin(),
        "url": request.full_url(),
        "cookie": request.header("cookie"),
        "agent": request.header("user-agent"),
        "outer": laravel::context::get::<String>("outer"),
        "trusted": request.extension::<Trusted>().map(|trusted| trusted.0),
        "internal": is_internal_request(),
        "body": request.content().map(|body| String::from_utf8_lossy(body).into_owned()),
    }))
}

/// Requests the path in the `path` parameter, and shows both sides.
async fn outer(request: Request) -> laravel::Result<Json<Value>> {
    laravel::context::add("outer", "value");
    let path = request
        .query_parameters()
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("/api/describe")
        .to_owned();
    let response = InternalRequest::get(path).send().await?;

    Ok(Json(json!({
        "id": request.id(),
        "inner_value": laravel::context::get::<String>("inner"),
        "outer_value": laravel::context::get::<String>("outer"),
        "internal": is_internal_request(),
        "status": response.status().as_u16(),
        "global": response.header("x-global"),
        "route": response.header("x-route"),
        "set_cookie": response.header("set-cookie").is_some(),
        "inner": response.json::<Value>().unwrap_or_default(),
    })))
}

async fn again() -> laravel::Result<String> {
    let response = InternalRequest::get("/api/again").send().await?;
    Ok(format!("{}", response.status().as_u16()))
}

static DEEPEST: AtomicUsize = AtomicUsize::new(0);

fn app() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "production"),
            ("APP_URL", "https://example.com/blog"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("CACHE_STORE", "memory"),
            ("SESSION_DRIVER", "memory"),
        ]))
        .with_middleware(|middleware, _| {
            middleware.trust_proxies(["10.0.0.0/8"]);
            middleware.append(Tag("x-global"));
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/outer", outer);
                route.get("/visits", |session: Session| async move {
                    session.put("visited", true);
                    "visited"
                });
            });
            routing.api(|route: &mut Router| {
                route.get("/describe", describe).middleware(Tag("x-route"));
                route.any("/echo", describe);
                route.get("/again", || async {
                    DEEPEST.fetch_add(1, Ordering::SeqCst);
                    again().await
                });
                route.get("/broken", || async {
                    Err::<&str, _>(laravel::Error::msg("the secret reason"))
                });
                route
                    .get("/limited", || async { "ok" })
                    .middleware(Throttle::per_minute(2));
                route.get("/large", || async { "x".repeat(101) });
                route
                    .get("/slow", || async {
                        std::future::pending::<()>().await;
                        "never"
                    })
                    .middleware(Timeout::after(20.milliseconds()));
            });
        })
        .create()
}

#[tokio::test]
async fn an_internal_request_runs_every_middleware_in_a_context_of_its_own() {
    let seen = app()
        .get("/outer")
        .with_ip([10, 0, 0, 1])
        .header("host", "example.com")
        .header("x-forwarded-for", "203.0.113.7")
        .header("x-forwarded-proto", "https")
        .header("user-agent", "Browser")
        .cookie("theme", "dark")
        .await
        .assert_ok()
        .json();

    assert_eq!(seen["status"], 200);
    assert_eq!(seen["global"], "ran");
    assert_eq!(seen["route"], "ran");

    let inner = &seen["inner"];
    assert_eq!(inner["ip"], "203.0.113.7", "the client that the trusted proxy reported");
    assert_eq!(inner["origin"], "https://example.com");
    assert_eq!(inner["url"], "https://example.com/api/describe");
    assert_eq!(inner["internal"], true);
    for (name, why) in [
        ("cookie", "the outer cookies stay out"),
        ("agent", "the outer headers stay out"),
        ("outer", "the outer context's values stay out"),
        ("trusted", "no extension was added"),
    ] {
        assert_eq!(inner[name], Value::Null, "{why}");
    }
    assert_ne!(inner["id"], seen["id"], "each request has its own ID");

    assert_eq!(seen["inner_value"], Value::Null, "the inner context's values stay in");
    assert_eq!(seen["outer_value"], "value", "the outer context is current again");
    assert_eq!(seen["internal"], false);
}

#[tokio::test]
async fn an_internal_request_has_a_session_of_its_own() {
    let seen = app()
        .get("/outer?path=/visits")
        .header("host", "example.com")
        .await
        .assert_ok()
        .json();

    assert_eq!(seen["status"], 200);
    assert_eq!(seen["set_cookie"], true, "the inner response started a session");
}

#[tokio::test]
async fn a_request_outside_a_request_uses_the_applications_url() {
    let app = app();
    let inner: Value = app
        .scope(async || InternalRequest::get("/api/describe").send().await)
        .await
        .unwrap()
        .json()
        .unwrap();

    assert_eq!(inner["origin"], "https://example.com", "without the path of `APP_URL`");
    assert_eq!(inner["ip"], "127.0.0.1");
}

#[tokio::test]
async fn a_request_sends_what_its_given() {
    let send = async || {
        InternalRequest::put("/api/echo?a=1")
            .query([("b", "한글 &")])
            .json(json!({ "name": "Taylor" }))
            .header("user-agent", "Screens")
            .header("host", "evil.example")
            .header("x-forwarded-for", "198.51.100.1")
            .extension(Trusted("yes"))
            .send()
            .await
    };
    let inner: Value = app().scope(send).await.unwrap().json().unwrap();

    assert_eq!(
        inner["url"],
        "https://example.com/api/echo?a=1&b=%ED%95%9C%EA%B8%80+%26"
    );
    assert_eq!(inner["body"], r#"{"name":"Taylor"}"#);
    assert_eq!(inner["agent"], "Screens");
    assert_eq!(inner["trusted"], "yes");
    assert_eq!(inner["ip"], "127.0.0.1", "a forwarded header can't choose the address");
    assert_eq!(inner["origin"], "https://example.com", "nor the host");
}

#[tokio::test]
async fn failed_responses_come_back_as_they_are() {
    let app = app();
    let send = async |path: &'static str| {
        app.scope(async || InternalRequest::get(path).send().await)
            .await
            .unwrap()
    };

    assert_eq!(send("/api/nowhere").await.status(), StatusCode::NOT_FOUND);

    let broken = send("/api/broken").await;
    assert_eq!(broken.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!broken.is_success());
    assert_eq!(broken.json::<Value>().unwrap(), json!({ "message": "Server Error" }));

    assert_eq!(send("/api/slow").await.status(), StatusCode::SERVICE_UNAVAILABLE);

    // The two requests count against the same client...
    let statuses = [
        send("/api/limited").await.status().as_u16(),
        send("/api/limited").await.status().as_u16(),
        send("/api/limited").await.status().as_u16(),
    ];
    assert_eq!(statuses, [200, 200, 429]);
}

#[tokio::test]
async fn requests_that_cant_be_sent_are_errors() {
    let app = app();
    let problem = async |request: InternalRequest| -> String {
        app.scope(async move || request.send().await)
            .await
            .unwrap_err()
            .to_string()
    };

    assert!(
        problem(InternalRequest::get("https://evil.example/"))
            .await
            .contains("starts with `/`")
    );
    assert!(
        problem(InternalRequest::get("api/describe"))
            .await
            .contains("starts with `/`")
    );
    assert!(
        problem(InternalRequest::get("/a b"))
            .await
            .contains("isn't a valid path")
    );

    let token = problem(InternalRequest::get("/api/describe").header("authorization", "Bearer s3cret\n")).await;
    assert!(token.contains("`authorization` header isn't valid"), "{token}");
    assert!(!token.contains("s3cret"), "{token}");

    let large = problem(InternalRequest::get("/api/large?token=s3cret").limit_response(100)).await;
    assert!(large.contains("larger than 100 bytes"), "{large}");
    assert!(!large.contains("s3cret"), "{large}");
    let fits: InternalResponse = app
        .scope(async || InternalRequest::get("/api/large").limit_response(101).send().await)
        .await
        .unwrap();
    assert_eq!(fits.body().len(), 101);
}

#[tokio::test]
async fn a_route_that_requests_itself_stops() {
    let response = app()
        .scope(async || InternalRequest::get("/api/again").send().await)
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK, "only the innermost request fails");
    assert_eq!(DEEPEST.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn finish_callbacks_run_before_the_response_comes_back() {
    let finished = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&finished);
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(move |routing, _| {
            routing.api(move |route: &mut Router| {
                route.get("/inner", move || {
                    let count = Arc::clone(&count);
                    async move {
                        laravel::context::on_finish(move || async move {
                            count.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        });
                        "done"
                    }
                });
            });
        })
        .create();

    app.scope(async || {
        InternalRequest::get("/api/inner").send().await.unwrap();
        assert_eq!(finished.load(Ordering::SeqCst), 1, "the outer work is still running");
    })
    .await;
}

#[tokio::test]
async fn debug_output_hides_credentials() {
    let request = InternalRequest::get("/api/describe?token=s3cret")
        .header("authorization", "Bearer s3cret")
        .body("s3cret");
    let debug = format!("{request:?}");

    assert!(debug.contains("/api/describe"), "{debug}");
    assert!(!debug.contains("s3cret"), "{debug}");
}
