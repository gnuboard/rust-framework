//! Middleware chosen by name while the application runs.

use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::config::Env;
use laravel::http::middleware::LimitBody;
use laravel::http::{
    IntoMiddleware, Middleware, MiddlewareAliases, MiddlewareConfig, MiddlewareGroup, Next, Request, Response,
    UnknownMiddleware, layer,
};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use serde_json::json;

/// A response hook for a tower layer.
async fn tag(mut response: laravel::axum::response::Response) -> laravel::axum::response::Response {
    response
        .headers_mut()
        .insert("x-layer", laravel::http::HeaderValue::from_static("ran"));
    response
}

type Ran = Arc<Mutex<Vec<String>>>;

struct First(Ran);
struct Second(Ran, String);

impl Middleware for First {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        self.0.lock().unwrap().push("first".to_owned());
        Ok(next.run(request).await)
    }
}

impl Middleware for Second {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        self.0.lock().unwrap().push(format!("second({})", self.1));
        Ok(next.run(request).await)
    }
}

struct Refuse;

impl Middleware for Refuse {
    async fn handle(&self, _: Request, _: Next) -> laravel::Result<Response> {
        Err(laravel::abort_with(403, "Members only"))
    }
}

/// Runs the middleware that a header names, and records the response it sees, as a middleware outside the chosen ones.
struct Choose {
    aliases: MiddlewareAliases,
    ran: Ran,
}

impl Middleware for Choose {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let names = request.header("x-middleware").unwrap_or_default().to_owned();
        let group = self.aliases.resolve(names.split('|').filter(|name| !name.is_empty()))?;
        let response = next.through(group).run(request).await;
        self.ran.lock().unwrap().push(format!(
            "{} {}",
            response.status().as_u16(),
            response.headers().contains_key("content-type")
        ));
        Ok(response)
    }
}

fn aliases(ran: &Ran) -> MiddlewareAliases {
    let mut aliases = MiddlewareAliases::new();
    let (first, second, both) = (Arc::clone(ran), Arc::clone(ran), Arc::clone(ran));
    aliases
        .alias("first", move |_| Ok(First(Arc::clone(&first))))
        .alias("second", move |arguments| {
            Ok(Second(Arc::clone(&second), arguments.join("+")))
        })
        .alias("both", move |_| {
            Ok(MiddlewareGroup::new()
                .with(First(Arc::clone(&both)))
                .with(Second(Arc::clone(&both), "group".to_owned())))
        })
        .alias("refuse", |_| Ok(Refuse))
        .alias("layer", |_| Ok(layer(laravel::axum::middleware::map_response(tag))))
        .alias("limit", |arguments| {
            Ok(LimitBody::bytes(arguments.first().unwrap_or(&"").parse()?))
        });
    aliases
}

fn app(ran: &Ran, configure: impl FnOnce(&mut MiddlewareConfig) + 'static) -> Application {
    let choose = Choose {
        aliases: aliases(ran),
        ran: Arc::clone(ran),
    };
    Application::configure()
        .replace_env(Env::default())
        .with_middleware(move |middleware, _| configure(middleware))
        .with_routing(move |routing, _| {
            routing.api(move |route: &mut Router| {
                route.middleware(choose).group(|route| {
                    route.get("/posts/{post}", |request: Request| async move {
                        format!("post {}", request.route("post").unwrap_or_default())
                    });
                    route.post("/posts", |request: Request| async move {
                        request.content().map_or(0, |body| body.len()).to_string()
                    });
                });
            });
        })
        .create()
}

fn take(ran: &Ran) -> Vec<String> {
    std::mem::take(&mut *ran.lock().unwrap())
}

#[tokio::test]
async fn each_request_runs_the_middleware_chosen_for_it() {
    let ran = Ran::default();
    let app = app(&ran, |_| {});
    let get = async |names: &str| app.get("/api/posts/7").header("x-middleware", names).await;

    get("").await.assert_ok().assert_see("post 7");
    assert_eq!(take(&ran), ["200 true"]);

    get("second:a,b|first").await.assert_ok().assert_see("post 7");
    assert_eq!(take(&ran), ["second(a+b)", "first", "200 true"]);

    get("both|first|first").await.assert_ok();
    assert_eq!(take(&ran), ["first", "second(group)", "first", "200 true"]);

    get("layer")
        .await
        .assert_ok()
        .assert_see("post 7")
        .assert_header("x-layer", "ran");
}

#[tokio::test]
async fn an_error_is_rendered_before_the_middleware_outside_sees_it() {
    let ran = Ran::default();

    app(&ran, |_| {})
        .get("/api/posts/7")
        .header("x-middleware", "first|refuse|second")
        .await
        .assert_forbidden()
        .assert_json(json!({ "message": "Members only" }));
    assert_eq!(take(&ran), ["first", "403 true"], "the rest of the stack didn't run");
}

#[tokio::test]
async fn the_chosen_middleware_keep_the_priority_list() {
    let ran = Ran::default();
    let app = app(&ran, |middleware| {
        middleware.append_to_priority::<First>().append_to_priority::<Second>();
    });

    app.get("/api/posts/7")
        .header("x-middleware", "second:x|first")
        .await
        .assert_ok();
    assert_eq!(take(&ran), ["first", "second(x)", "200 true"]);
}

#[tokio::test]
async fn a_chosen_limit_applies_to_the_rest_of_the_stack() {
    let app = app(&Ran::default(), |_| {});
    let post = async |body: &'static str| {
        app.post("/api/posts")
            .header("x-middleware", "limit:4")
            .header("content-type", "text/plain")
            .body(body)
            .await
    };

    post("1234").await.assert_ok().assert_see("4");
    post("12345").await.assert_status(413);
}

#[test]
fn names_that_cant_be_resolved_are_errors() {
    let aliases = aliases(&Ran::default());

    let error = aliases.resolve(["first", "secnd:a"]).unwrap_err();
    assert_eq!(
        error.downcast_ref::<UnknownMiddleware>().map(UnknownMiddleware::name),
        Some("secnd")
    );
    assert!(aliases.resolve([" first"]).is_err(), "names aren't trimmed");
    assert!(aliases.resolve([""]).is_err());
    assert!(aliases.resolve(["limit:many"]).is_err());
    assert!(aliases.resolve(["limit"]).is_err());

    let none: [&str; 0] = [];
    assert!(aliases.resolve(none).unwrap().is_empty());
    assert_eq!(
        aliases.names().collect::<Vec<_>>(),
        ["both", "first", "layer", "limit", "refuse", "second"]
    );
    let _ = aliases.resolve(["first"]).unwrap().into_group();
}
