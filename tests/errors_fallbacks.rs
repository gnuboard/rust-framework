//! Rendering errors that no renderer for their type answers, Laravel's routing messages, the
//! call stack of an error, and `Cache-Control` on every response.

use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::errors::StackFrame;
use laravel::http::middleware::NormalizeCacheControl;
use laravel::http::{IntoResponse, Json, Response, StatusCode};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use serde_json::json;

#[derive(Debug, thiserror::Error)]
#[error("The card was declined")]
struct CardDeclined;

#[derive(Debug, thiserror::Error)]
#[error("The coupon has expired")]
struct CouponExpired;

fn app(configure: impl Fn(&mut laravel::errors::Errors) + Send + Sync + 'static) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/declined", || async {
                    Err::<(), _>(laravel::Error::from(CardDeclined))
                });
                route.get("/expired", || async {
                    Err::<(), _>(laravel::Error::from(CouponExpired))
                });
                route.get("/posts", || async { "posts" });
                route.post("/posts", || async { "created" });
                route.delete("/posts", || async { "deleted" });
            });
            routing.web(|route: &mut Router| {
                route.get("/pages", || async { "pages" });
            });
        })
        .with_errors(move |errors, _| configure(errors))
        .create()
}

#[tokio::test]
async fn a_fallback_renders_errors_that_no_renderer_for_their_type_answered() {
    let app = app(|errors| {
        errors
            .status::<CardDeclined>(402)
            .status::<CouponExpired>(410)
            .render(|_: &CouponExpired, _request, status| Some((status, "expired page")))
            .render_fallback(|error, _request, status| {
                (status != StatusCode::NOT_FOUND).then(|| {
                    let body = json!({"success": false, "status": status.as_u16(), "message": error.to_string()});
                    (status, Json(body)).into_response()
                })
            });
    });

    app.get("/api/declined")
        .await
        .assert_status(402)
        .assert_json(json!({"success": false, "status": 402, "message": "The card was declined"}));
    app.get("/api/expired")
        .await
        .assert_status(410)
        .assert_see("expired page");
    app.get("/api/missing")
        .await
        .assert_not_found()
        .assert_json(json!({"message": "Not Found"}));
}

#[tokio::test]
async fn routing_errors_may_have_laravels_messages() {
    let detailed = app(|errors| {
        errors.detailed_routing_messages();
    });

    detailed
        .get("/api/missing/page")
        .await
        .assert_not_found()
        .assert_json(json!({"message": "The route api/missing/page could not be found."}));
    detailed
        .put("/api/posts")
        .await
        .assert_status(405)
        .assert_header("allow", "GET, HEAD, POST, DELETE")
        .assert_json(json!({
            "message": "The PUT method is not supported for route api/posts. Supported methods: GET, HEAD, POST, DELETE."
        }));
    let page = detailed.post("/pages").await;
    page.assert_status(405);
    assert!(page.text().contains("Method Not Allowed"));

    app(|_| {})
        .put("/api/posts")
        .await
        .assert_status(405)
        .assert_json(json!({"message": "Method Not Allowed"}));
}

#[tokio::test]
async fn the_allow_header_is_part_of_the_error_and_follows_laravels_order() {
    let allow = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&allow);
    let app = app(move |errors| {
        let seen = Arc::clone(&seen);
        errors.render_fallback(move |error, _request, status| {
            *seen.lock().unwrap() = error
                .downcast_ref::<laravel::routing::MethodNotAllowed>()
                .map(|refused| refused.allowed().to_vec());
            Some((status, "refused").into_response())
        });
    });

    let response = app.put("/api/posts").await;
    response
        .assert_status(405)
        .assert_header("allow", "GET, HEAD, POST, DELETE");
    assert_eq!(response.headers().get_all("allow").iter().count(), 1);
    assert_eq!(
        allow.lock().unwrap().as_deref(),
        Some(
            [
                laravel::http::Method::GET,
                laravel::http::Method::HEAD,
                laravel::http::Method::POST,
                laravel::http::Method::DELETE
            ]
            .as_slice()
        )
    );
    app.request(laravel::http::Method::OPTIONS, "/api/posts")
        .await
        .assert_ok()
        .assert_header("allow", "GET, HEAD, POST, DELETE");
}

#[tokio::test]
async fn errors_keep_their_call_stack_in_debug_mode() {
    let frames: Arc<Mutex<Vec<StackFrame>>> = Arc::default();
    let seen = Arc::clone(&frames);
    let app = Application::configure()
        .replace_env(Env::from_iter([("APP_DEBUG", "true")]))
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/failing", || async {
                    Err::<(), _>(laravel::Error::msg("the disk is full"))
                });
            });
        })
        .with_errors(move |errors, _| {
            let seen = Arc::clone(&seen);
            errors.respond(move |response: Response, error, _request| {
                *seen.lock().unwrap() = error.stack_frames();
                response
            });
        })
        .create();

    app.get("/api/failing").await.assert_server_error();

    let frames = frames.lock().unwrap();
    assert!(!frames.is_empty());
    assert!(
        frames
            .iter()
            .any(|frame| frame.file.as_deref().is_some_and(|file| file.ends_with(".rs")) && frame.line.is_some()),
        "{frames:?}"
    );
}

fn cached(header: Option<&'static str>, last_modified: bool) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_middleware(|middleware, _| {
            middleware.append(NormalizeCacheControl);
        })
        .with_routing(move |routing, _| {
            routing.api(move |route: &mut Router| {
                route.get("/report", move || async move {
                    let mut response = Response::new("report");
                    if let Some(header) = header {
                        response = response.with_header("cache-control", header);
                    }
                    if last_modified {
                        response = response.with_header("last-modified", "Wed, 21 Oct 2026 07:28:00 GMT");
                    }
                    response
                });
            });
        })
        .create()
}

#[tokio::test]
async fn responses_get_the_cache_control_of_a_laravel_response() {
    let control = async |header, last_modified| {
        cached(header, last_modified)
            .get("/api/report")
            .await
            .header("cache-control")
            .unwrap_or_default()
            .to_owned()
    };

    assert_eq!(control(None, false).await, "no-cache, private");
    assert_eq!(control(None, true).await, "private, must-revalidate");
    assert_eq!(
        control(Some("no-store, no-cache, must-revalidate, max-age=0"), false).await,
        "max-age=0, must-revalidate, no-cache, no-store, private"
    );
    assert_eq!(
        control(Some("public, max-age=3600"), false).await,
        "max-age=3600, public"
    );
    assert_eq!(
        control(Some("s-maxage=600, Max-Age=60, max-age=30"), false).await,
        "max-age=30, s-maxage=600"
    );
    assert_eq!(
        control(Some(r#"no-cache="set-cookie, x-a", max-age=0"#), false).await,
        r#"max-age=0, no-cache="set-cookie, x-a", private"#
    );
    cached(None, false)
        .get("/api/missing")
        .await
        .assert_not_found()
        .assert_header("cache-control", "no-cache, private");
}
