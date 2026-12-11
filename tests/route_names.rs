use laravel::Application;
use laravel::http::Request;
use laravel::routing::{Resource, Router};
use laravel::testing::MakesHttpRequests;

async fn current_name(request: Request) -> String {
    let route = request.current_route().expect("a route matched");
    format!(
        "{} admin:{}",
        route.name().unwrap_or("-"),
        route.named(["admin.*", "settings"])
    )
}

async fn list_photos(request: Request) -> String {
    current_name(request).await
}

async fn show_photo(request: Request) -> String {
    current_name(request).await
}

fn routes(route: &mut Router) {
    route.get("/home", current_name).name("home");
    route.get("/plain", current_name);
    route.prefix("/admin").name("admin.").group(|route| {
        route.get("/users", current_name).name("users.index");
        route.get("/unnamed", current_name);
        route.name("reports.").group(|route| {
            route.get("/reports", current_name).name("daily");
        });
        route.resource("photos", Resource::new().index(list_photos).show(show_photo));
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

#[tokio::test]
async fn routes_have_names_their_groups_prefix() {
    let app = app();
    for (uri, expected) in [
        ("/home", "home admin:false"),
        ("/plain", "- admin:false"),
        ("/admin/users", "admin.users.index admin:true"),
        ("/admin/unnamed", "admin. admin:true"),
        ("/admin/reports", "admin.reports.daily admin:true"),
        ("/admin/photos", "admin.photos.index admin:true"),
        ("/admin/photos/1", "admin.photos.show admin:true"),
    ] {
        let response = app.get(uri).await;
        response.assert_ok();
        assert_eq!(response.text(), expected, "{uri}");
    }

    let table = app.routes();
    assert_eq!(
        table.named("admin.users.index").map(|route| route.uri.as_str()),
        Some("/admin/users")
    );
    assert!(table.named("users.index").is_none());
    assert_eq!(
        table
            .iter()
            .find(|route| route.uri == "/plain")
            .and_then(|route| route.name.as_deref()),
        None
    );
}
