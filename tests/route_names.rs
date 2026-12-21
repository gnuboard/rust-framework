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

/// Registers two routes, as PHP Laravel code that keeps both `Route` objects does, and changes each
/// one after both are registered.
fn routes_changed_later(route: &mut Router) {
    let json = route.get("/docs/{page}/raw", current_name).id();
    let html = route.get("/docs/{page}", current_name).id();
    route
        .route_mut(json)
        .expect("the router has the route")
        .name("docs.json");
    route
        .route_mut(html)
        .expect("the router has the route")
        .name("docs.html")
        .where_number("page");

    route.name("admin.").group(|route| {
        route.get("/admin/panel", current_name).name("panel");
    });
    // The group's routes are the router's once the group is registered, and the last route with a
    // name is the one found...
    route.get("/admin/old-panel", current_name).name("admin.old");
    route.get("/admin/new-panel", current_name).name("admin.old");
    route
        .named_mut("admin.panel")
        .expect("the group's route has its full name")
        .name("panel.main");
    route
        .named_mut("admin.old")
        .expect("the last route with the name")
        .name("admin.new");
    assert!(route.named_mut("panel").is_none(), "names include their groups' prefix");

    let fallback = route.fallback(|| async { "fallback" }).id();
    assert!(route.route_mut(fallback).is_some(), "fallbacks are found too");
    let other = Router::default().get("/elsewhere", current_name).id();
    assert!(
        route.route_mut(other).is_none(),
        "another router's route isn't this router's"
    );
}

#[tokio::test]
async fn registered_routes_change_later_by_their_id_or_name() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(|routing, _| {
            routing.web(routes_changed_later);
        })
        .create();

    for (uri, expected) in [
        ("/docs/7/raw", "docs.json admin:false"),
        ("/docs/7", "docs.html admin:false"),
        ("/admin/panel", "admin.panel.main admin:true"),
        ("/admin/old-panel", "admin.old admin:true"),
        ("/admin/new-panel", "admin.new admin:true"),
    ] {
        let response = app.get(uri).await;
        response.assert_ok();
        assert_eq!(response.text(), expected, "{uri}");
    }
    // The constraint added later applies: `intro` isn't a number, so the fallback answers...
    assert_eq!(app.get("/docs/intro").await.text(), "fallback");
}
