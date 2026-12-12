//! The `CompressResponses` middleware.

use std::io::Read as _;

use laravel::Application;
use laravel::axum::Json;
use laravel::http::middleware::CompressResponses;
use laravel::http::{Method, Response};
use laravel::routing::Router;
use laravel::testing::{MakesHttpRequests, TestResponse};
use serde_json::json;

fn long() -> String {
    "A response long enough to be worth compressing. ".repeat(40)
}

fn app(compress: CompressResponses) -> Application {
    Application::configure()
        .with_middleware(move |middleware, _| {
            middleware.append(compress);
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/long", || async { Json(json!({ "text": long() })) });
                route.get("/short", || async { Json(json!({ "text": "short" })) });
                route.get("/tagged", || async {
                    Response::new(long())
                        .with_header("etag", "\"v1\"")
                        .with_header("accept-ranges", "bytes")
                        .with_header("vary", "Origin")
                });
                route.get("/image", || async {
                    Response::new(long()).with_header("content-type", "image/png")
                });
                route.get("/skipped", || async { CompressResponses::skip(Response::new(long())) });
                route.get("/encoded", || async {
                    Response::new(long()).with_header("content-encoding", "br")
                });
                route.get("/partial", || async {
                    Response::new(long())
                        .with_status(206)
                        .with_header("content-range", "bytes 0-9/100")
                });
            });
        })
        .create()
}

fn varies_by_encoding(response: &TestResponse) -> bool {
    response
        .headers()
        .get_all("vary")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.contains("Accept-Encoding"))
}

fn gunzip(response: &TestResponse) -> String {
    let mut text = String::new();
    flate2::read::GzDecoder::new(response.bytes())
        .read_to_string(&mut text)
        .expect("a gzip body");
    text
}

#[tokio::test]
async fn long_responses_are_compressed_for_clients_that_accept_gzip() {
    let app = app(CompressResponses::new());

    let response = app.get("/api/long").header("accept-encoding", "br, gzip").await;
    response
        .assert_ok()
        .assert_header("content-encoding", "gzip")
        .assert_header("vary", "Accept-Encoding");
    let plain = json!({ "text": long() }).to_string();
    assert_eq!(gunzip(&response), plain);
    assert_eq!(
        response.header("content-length"),
        Some(response.bytes().len().to_string().as_str())
    );
    assert!(response.bytes().len() < plain.len() / 4);

    // A client that doesn't accept gzip gets the body as it is, and caches still learn it varies.
    for accept in ["", "br", "gzip;q=0"] {
        app.get("/api/long")
            .header("accept-encoding", accept)
            .await
            .assert_ok()
            .assert_header_missing("content-encoding")
            .assert_header("vary", "Accept-Encoding")
            .assert_json_path("text", long());
    }
}

#[tokio::test]
async fn the_compressed_representation_has_its_own_entity_tag_and_no_ranges() {
    let response = app(CompressResponses::new())
        .get("/api/tagged")
        .header("accept-encoding", "gzip")
        .await;

    response
        .assert_header("content-encoding", "gzip")
        .assert_header("etag", "\"v1-gzip\"")
        .assert_header("vary", "Origin, Accept-Encoding")
        .assert_header_missing("accept-ranges");
    assert_eq!(gunzip(&response), long());
}

#[tokio::test]
async fn responses_that_shouldnt_be_compressed_are_left_alone() {
    let app = app(CompressResponses::new());

    for path in [
        "/api/short",
        "/api/image",
        "/api/skipped",
        "/api/encoded",
        "/api/partial",
    ] {
        let response = app.get(path).header("accept-encoding", "gzip").await;
        let encoding = response.header("content-encoding");
        assert!(encoding.is_none() || encoding == Some("br"), "{path}: {encoding:?}");
    }
    assert!(!varies_by_encoding(
        &app.get("/api/image").header("accept-encoding", "gzip").await
    ));
    app.get("/api/skipped")
        .header("accept-encoding", "gzip")
        .await
        .assert_header("vary", "Accept-Encoding")
        .assert_see("worth compressing");
    app.request(Method::HEAD, "/api/long")
        .header("accept-encoding", "gzip")
        .await
        .assert_header_missing("content-encoding");
}

#[tokio::test]
async fn the_sizes_level_and_types_are_set_on_the_middleware() {
    let small = app(CompressResponses::new().min_size(1).level(9));
    let response = small.get("/api/short").header("accept-encoding", "gzip").await;
    response.assert_header("content-encoding", "gzip");
    assert_eq!(gunzip(&response), json!({ "text": "short" }).to_string());

    let images = app(CompressResponses::new().types(["image/png"]));
    images
        .get("/api/image")
        .header("accept-encoding", "gzip")
        .await
        .assert_header("content-encoding", "gzip");
    let json = images.get("/api/long").header("accept-encoding", "gzip").await;
    json.assert_header_missing("content-encoding");
    assert!(!varies_by_encoding(&json));
    assert!(CompressResponses::new().compresses("text/html; charset=utf-8"));
    assert!(!CompressResponses::new().compresses("image/png"));
}
