//! The `CompressResponses` middleware.

use std::io::Read as _;
use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::axum::Json;
use laravel::http::middleware::{CompressResponses, TooLargeToCompress};
use laravel::http::{Method, Middleware, Next, Request, Response};
use laravel::routing::Router;
use laravel::testing::{MakesHttpRequests, TestResponse};
use serde_json::json;

fn long() -> String {
    "A response long enough to be worth compressing. ".repeat(40)
}

/// A marker of the application's own that keeps a response uncompressed.
#[derive(Clone)]
struct Uncompressed;

/// Marks the requests for `/api/marked-request`, as a middleware outside the handler does.
struct MarkRequests;

impl Middleware for MarkRequests {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        if request.path() == "/api/marked-request" {
            request.extensions_mut().insert(Uncompressed);
        }
        Ok(next.run(request).await)
    }
}

/// A response whose body streams, with its length in `Content-Length`, as a file's does.
fn streamed(text: String) -> Response {
    let length = text.len();
    let chunks = futures_util::stream::once(async move { Ok::<_, std::io::Error>(text) });

    Response::new(
        laravel::axum::http::Response::builder()
            .header("content-type", "text/plain")
            .header("content-length", length)
            .body(laravel::axum::body::Body::from_stream(chunks))
            .unwrap(),
    )
}

fn app(compress: CompressResponses) -> Application {
    Application::configure()
        .with_middleware(move |middleware, _| {
            // A marker on the request comes from a middleware outside this one...
            middleware.append(MarkRequests);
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
                route.get("/marked", || async {
                    let mut response = Response::new(long());
                    response.extensions_mut().insert(Uncompressed);
                    response
                });
                route.get("/marked-request", || async { long() });
                route.get("/file", || async { streamed(long()) });
                route.get("/large-file", || async { streamed(long().repeat(4)) });
                route.get("/lowercase-vary", || async {
                    Response::new(long()).with_header("vary", "accept-encoding")
                });
                route.get("/any-vary", || async { Response::new(long()).with_header("vary", "*") });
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
    flate2::read::GzDecoder::new(&response.bytes()[..])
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

#[tokio::test]
async fn a_literal_vary_adds_the_header_unless_it_has_those_letters() {
    let literal = app(CompressResponses::new().literal_vary());
    let get = async |app: &Application, path: &str| app.get(path).header("accept-encoding", "gzip").await;

    get(&literal, "/api/lowercase-vary")
        .await
        .assert_header("vary", "accept-encoding, Accept-Encoding")
        .assert_header("content-encoding", "gzip");
    get(&literal, "/api/any-vary")
        .await
        .assert_header("vary", "*, Accept-Encoding");
    get(&literal, "/api/tagged")
        .await
        .assert_header("vary", "Origin, Accept-Encoding");
    get(&literal, "/api/long")
        .await
        .assert_header("vary", "Accept-Encoding");

    // By default the names are compared without case, and `*` already covers the header...
    let default = app(CompressResponses::new());
    get(&default, "/api/lowercase-vary")
        .await
        .assert_header("vary", "accept-encoding");
    get(&default, "/api/any-vary").await.assert_header("vary", "*");
}

#[tokio::test]
async fn responses_and_requests_with_a_marker_of_the_applications_own_are_left_alone() {
    let marked = app(CompressResponses::new().skip_marked_with::<Uncompressed>());

    for path in ["/api/marked", "/api/marked-request"] {
        marked
            .get(path)
            .header("accept-encoding", "gzip")
            .await
            .assert_ok()
            .assert_header_missing("content-encoding")
            .assert_header("vary", "Accept-Encoding")
            .assert_see("worth compressing");
    }
    marked
        .get("/api/long")
        .header("accept-encoding", "gzip")
        .await
        .assert_header("content-encoding", "gzip");

    // A marker the middleware wasn't told of means nothing to it...
    let unaware = app(CompressResponses::new());
    for path in ["/api/marked", "/api/marked-request"] {
        unaware
            .get(path)
            .header("accept-encoding", "gzip")
            .await
            .assert_header("content-encoding", "gzip");
    }
}

#[tokio::test]
async fn a_function_hears_of_files_too_large_to_compress() {
    let heard: Arc<Mutex<Vec<TooLargeToCompress>>> = Arc::default();
    let limit = long().len() as u64 * 2;
    let app = app(CompressResponses::new().max_file_size(limit).on_too_large({
        let heard = Arc::clone(&heard);
        move |response| heard.lock().unwrap().push(response.clone())
    }));

    let file = app.get("/api/file").header("accept-encoding", "gzip").await;
    file.assert_header("content-encoding", "gzip");
    assert_eq!(gunzip(&file), long());
    assert!(heard.lock().unwrap().is_empty());

    app.get("/api/large-file")
        .header("accept-encoding", "gzip")
        .await
        .assert_ok()
        .assert_header_missing("content-encoding")
        .assert_header("vary", "Accept-Encoding");
    {
        let heard = heard.lock().unwrap();
        assert_eq!(heard.len(), 1);
        assert_eq!(heard[0].path, "/api/large-file");
        assert_eq!(heard[0].size, long().len() as u64 * 4);
        assert_eq!(heard[0].limit, limit);
    }

    // A file that wouldn't be compressed anyway isn't reported...
    app.get("/api/large-file").await.assert_ok();
    app.get("/api/long").header("accept-encoding", "gzip").await.assert_ok();
    assert_eq!(heard.lock().unwrap().len(), 1);
}
