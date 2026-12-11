use laravel::Application;
use laravel::http::middleware::TrimStrings;
use laravel::http::{Middleware, Next, Request, Response};
use laravel::routing::Router;
use laravel::session::StartSession;
use laravel::testing::MakesHttpRequests;

struct RequirePermission(&'static str);

impl Middleware for RequirePermission {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        Ok(next.run(request).await)
    }
}

struct Exempt;

impl Middleware for Exempt {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        Ok(next.run(request).await)
    }
}

async fn describe(request: Request) -> String {
    let route = request.current_route().expect("a route matched");
    let permissions: Vec<_> = route
        .middleware_of::<RequirePermission>()
        .map(|required| required.0)
        .collect();

    format!(
        "{permissions:?} exempt:{} session:{} trim:{} count:{}",
        route.has_middleware::<Exempt>(),
        route.has_middleware::<StartSession>(),
        route.has_middleware::<TrimStrings>(),
        route.middleware().len()
    )
}

fn routes(route: &mut Router) {
    route
        .middleware((RequirePermission("users.read"), Exempt))
        .group(|route| {
            route
                .get("/users", describe)
                .middleware(RequirePermission("users.list"));
            route.get("/open", describe).without_middleware::<Exempt>();
        });
    route.get("/plain", describe);
}

#[tokio::test]
async fn middleware_and_handlers_read_the_routes_middleware() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(|routing, _| {
            routing.web(routes);
        })
        .create();

    for (uri, expected) in [
        (
            "/users",
            r#"["users.read", "users.list"] exempt:true session:true trim:false count:6"#,
        ),
        (
            "/open",
            r#"["users.read"] exempt:false session:true trim:false count:4"#,
        ),
        ("/plain", "[] exempt:false session:true trim:false count:3"),
    ] {
        let response = app.get(uri).await;
        response.assert_ok();
        assert_eq!(response.text(), expected, "{uri}");
    }
}
