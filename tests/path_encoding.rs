use laravel::Application;
use laravel::http::middleware::ValidatePathEncoding;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;

fn app(validate: bool) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_middleware(move |middleware, _| {
            if validate {
                middleware.prepend(ValidatePathEncoding);
            }
        })
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/files/{name}", || async { "file" });
            });
            routing.web(|route: &mut Router| {
                route.get("/pages/{name}", || async { "page" });
            });
        })
        .create()
}

#[tokio::test]
async fn paths_that_arent_utf8_are_malformed() {
    let app = app(true);

    for path in ["/api/files/%C0%AF", "/api/%FF", "/nowhere/%E9", "/pages/%C0%AF"] {
        app.get(path)
            .header("accept", "application/json")
            .await
            .assert_status(400)
            .assert_json_path("message", "Malformed URL.");
    }
    app.get("/pages/%C0%AF").await.assert_status(400);
}

#[tokio::test]
async fn utf8_paths_pass() {
    let app = app(true);

    app.get("/api/files/caf%C3%A9").await.assert_ok().assert_see("file");
    app.get("/api/files/100%25").await.assert_ok();
    app.get("/pages/%ED%95%9C%EA%B8%80")
        .await
        .assert_ok()
        .assert_see("page");
    app.get("/api/nowhere").await.assert_not_found();
}

#[tokio::test]
async fn without_the_middleware_the_path_is_routed_as_it_is() {
    let app = app(false);

    // No route's pattern matches the raw path...
    app.get("/api/%FF").await.assert_not_found();
    app.get("/nowhere/%E9").await.assert_not_found();
}
