//! The responses that the global middleware sees for requests that no route answers.

use laravel::Application;
use laravel::http::{Middleware, Next, Request, Response};
use laravel::routing::Router;
use laravel::testing::{MakesHttpRequests, TestResponse};

/// Copies what it sees of a response into headers, as a middleware that decides by the response's type does.
struct Seen;

impl Middleware for Seen {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let response = next.run(request).await;
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("none")
            .to_owned();
        let status = response.status().as_u16().to_string();

        Ok(response
            .with_header("x-seen-content-type", content_type)
            .with_header("x-seen-status", status))
    }
}

fn app(with_fallback: bool) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_middleware(|middleware, _| {
            middleware.append(Seen);
        })
        .with_routing(move |routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/users", || async { "users" });
            });
            routing.web(move |route: &mut Router| {
                route.get("/pages", || async { "pages" });
                if with_fallback {
                    route.fallback(|| async { laravel::abort(404) });
                }
            });
        })
        .create()
}

fn assert_seen(response: &TestResponse, status: u16, content_type: &str) {
    response.assert_status(status);
    assert_eq!(response.header("x-seen-status"), Some(status.to_string().as_str()));
    let seen = response.header("x-seen-content-type").unwrap_or_default();
    assert!(seen.starts_with(content_type), "saw `{seen}`, not `{content_type}`");
    assert_eq!(response.header("content-type"), Some(seen));
}

#[tokio::test]
async fn global_middleware_sees_the_rendered_404_of_any_method() {
    for with_fallback in [false, true] {
        let app = app(with_fallback);

        assert_seen(&app.get("/api/missing").await, 404, "application/json");
        assert_seen(&app.post("/api/missing").await, 404, "application/json");
        assert_seen(&app.delete("/api/missing").await, 404, "application/json");
        assert_seen(&app.get("/missing").await, 404, "text/html");
        assert_seen(&app.post("/missing").await, 404, "text/html");
        app.post("/api/missing").await.assert_header_missing("allow");
    }
}

#[tokio::test]
async fn global_middleware_sees_the_rendered_405() {
    for with_fallback in [false, true] {
        let app = app(with_fallback);

        let refused = app.delete("/api/users").await;
        assert_seen(&refused, 405, "application/json");
        refused.assert_header("allow", "GET, HEAD");
        assert_seen(&app.post("/pages").await, 405, "text/html");
    }
}
