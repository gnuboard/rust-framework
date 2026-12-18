use std::collections::BTreeMap;

use laravel::Application;
use laravel::routing::{self, Router};
use laravel::testing::MakesHttpRequests;

async fn stream_uri() -> String {
    routing::routes()
        .and_then(|routes| routes.named("media.stream").map(|route| route.uri.clone()))
        .unwrap_or_else(|| "none".to_owned())
}

fn routes(route: &mut Router) {
    route
        .get("/posts/{post}", stream_uri)
        .name("posts.show")
        .where_number("post");
    route.get("/plain/{page}", stream_uri).name("plain");
    route
        .prefix("/media")
        .name("media.")
        .where_matches("kind", "video|audio")
        .where_matches("size", "[0-9]+")
        .group(|route| {
            route
                .get("/{kind}/{file}", stream_uri)
                .name("stream")
                .where_matches("file", ".+");
            route
                .get("/{kind}/thumb/{file}", stream_uri)
                .name("thumb")
                .where_matches("kind", "image");
        });
    route
        .domain("{account}.example.com")
        .where_matches("account", "[a-z]+")
        .group(|route| {
            route.get("/home", stream_uri).name("account.home");
        });
}

fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(|routing, _| {
            routing.web(routes);
        })
        .create()
}

fn constraints_of(app: &Application, name: &str) -> BTreeMap<String, String> {
    app.routes()
        .named(name)
        .expect("the route")
        .constraints()
        .map(|(parameter, pattern)| (parameter.to_owned(), pattern.to_owned()))
        .collect()
}

fn pairs<const N: usize>(pairs: [(&str, &str); N]) -> BTreeMap<String, String> {
    pairs
        .into_iter()
        .map(|(parameter, pattern)| (parameter.to_owned(), pattern.to_owned()))
        .collect()
}

#[test]
fn a_route_lists_the_constraints_it_applies() {
    let app = app();

    assert_eq!(constraints_of(&app, "posts.show"), pairs([("post", "[0-9]+")]));
    assert_eq!(constraints_of(&app, "plain"), pairs([]));
    // The group's `size` has no parameter in either route, so neither lists it...
    assert_eq!(
        constraints_of(&app, "media.stream"),
        pairs([("kind", "video|audio"), ("file", ".+")])
    );
    assert_eq!(
        constraints_of(&app, "media.thumb"),
        pairs([("kind", "image")]),
        "the route's own constraint replaces its group's"
    );
    assert_eq!(constraints_of(&app, "account.home"), pairs([("account", "[a-z]+")]));
}

#[tokio::test]
async fn a_handler_reads_the_applications_routes() {
    let app = app();

    let response = app.get("/posts/1").await;
    response.assert_ok();
    assert_eq!(response.text(), "/media/{kind}/{file}");

    let shared = app
        .scope(async || routing::routes())
        .await
        .expect("inside the application");
    assert!(std::ptr::eq(&*shared, app.routes()), "the application's own table");
}

#[test]
fn outside_the_application_there_are_no_routes() {
    assert!(routing::routes().is_none());
}
