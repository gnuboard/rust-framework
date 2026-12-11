use std::sync::Mutex;

use laravel::Application;
use laravel::config::Env;
use laravel::http::{Middleware, MiddlewareConfig, Next, Request, Response};
use laravel::testing::MakesHttpRequests;

static RAN: Mutex<Vec<(&str, &str)>> = Mutex::new(Vec::new());

macro_rules! recording {
    ($($name:ident),*) => {$(
        struct $name;

        impl Middleware for $name {
            async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
                let path = if request.path().ends_with("/sorted") { "sorted" } else { "unsorted" };
                RAN.lock().unwrap().push((path, stringify!($name)));
                Ok(next.run(request).await)
            }
        }
    )*};
}

recording!(Session, Authenticate, Throttle, Log);

fn app(priority: impl FnOnce(&mut MiddlewareConfig) + Send + 'static) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_middleware(|middleware, _| {
            middleware.api(|api| {
                api.append(Log).append(Session);
            });
            priority(middleware);
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.middleware((Throttle, Authenticate)).group(|route| {
                    route.get("/sorted", || async { "sorted" });
                    route.get("/unsorted", || async { "unsorted" });
                });
            });
        })
        .create()
}

fn ran(path: &str) -> Vec<&'static str> {
    RAN.lock()
        .unwrap()
        .iter()
        .filter(|(ran_for, _)| *ran_for == path)
        .map(|(_, name)| *name)
        .collect()
}

fn listed(app: &Application, uri: &str) -> Vec<String> {
    let route = app.routes().iter().find(|route| route.uri == uri).unwrap().clone();
    route
        .middleware
        .iter()
        .map(|name| name.rsplit("::").next().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_priority_list_sorts_each_routes_middleware() {
    let unsorted = app(|_| {});
    unsorted.get("/api/unsorted").await.assert_ok();
    assert_eq!(
        ran("unsorted"),
        ["Log", "Session", "Throttle", "Authenticate"],
        "without a priority list, middleware run in the order they were added"
    );

    let sorted = app(|middleware| {
        middleware
            .append_to_priority::<Session>()
            .append_to_priority::<Authenticate>()
            .append_to_priority::<Throttle>()
            .prepend_to_priority::<Session>();
    });
    sorted.get("/api/sorted").await.assert_ok();
    assert_eq!(
        ran("sorted"),
        ["Log", "Session", "Authenticate", "Throttle"],
        "listed middleware keep the list's order, and the rest keep their places"
    );
    assert_eq!(
        listed(&sorted, "/api/sorted"),
        ["Log", "Session", "Authenticate", "Throttle"]
    );
    assert_eq!(
        listed(&unsorted, "/api/unsorted"),
        ["Log", "Session", "Throttle", "Authenticate"]
    );

    let mut config = MiddlewareConfig::default();
    config.append_to_priority::<Throttle>().prepend_to_priority::<Session>();
    assert_eq!(
        config
            .priority()
            .map(|name| name.rsplit("::").next().unwrap())
            .collect::<Vec<_>>(),
        ["Session", "Throttle"]
    );
}
