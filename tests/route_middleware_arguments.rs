use laravel::Application;
use laravel::config::Env;
use laravel::http::middleware::TrimStrings;
use laravel::http::{Middleware, MiddlewareGroup, Next, Request, Response};
use laravel::session::StartSession;

struct RequirePermission(&'static str);

impl Middleware for RequirePermission {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        Ok(next.run(request).await)
    }
}

#[test]
fn the_route_table_shows_each_routes_middleware_with_its_arguments() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.web(|route| {
                route
                    .get("/users", || async { "users" })
                    .middleware((RequirePermission("users.read"), RequirePermission("users.list")));
                route.get("/about", || async { "about" });
            });
        })
        .create();

    let users = app
        .routes()
        .iter()
        .find(|route| route.uri == "/users")
        .expect("the route");
    let permissions: Vec<_> = users
        .middleware_of::<RequirePermission>()
        .map(|required| required.0)
        .collect();
    assert_eq!(permissions, ["users.read", "users.list"]);
    assert_eq!(
        users.middleware_of::<StartSession>().count(),
        1,
        "the group's middleware too"
    );
    assert!(users.middleware.iter().any(|name| name.ends_with("RequirePermission")));

    let trimmed = MiddlewareGroup::new().with(TrimStrings::except(["password"]));
    assert_eq!(
        trimmed.instances::<TrimStrings>().count(),
        1,
        "the framework's own middleware too"
    );

    let about = app
        .routes()
        .iter()
        .find(|route| route.uri == "/about")
        .expect("the route");
    assert_eq!(about.middleware_of::<RequirePermission>().count(), 0);
}
