use laravel::Application;
use laravel::config::Env;
use laravel::http::Request;
use laravel::testing::MakesHttpRequests;

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.get("/token", |request: Request| async move {
                    format!("{:?} {:?}", request.last_bearer_token(), request.bearer_token())
                });
            });
        })
        .create()
}

#[tokio::test]
async fn the_last_bearer_token_is_read_as_php_laravel_reads_it() {
    let app = app();
    for (header, expected) in [
        ("Bearer abc", r#"Some("abc") Some("abc")"#),
        ("bearer abc", r#"Some("abc") Some("abc")"#),
        ("Basic xyz, Bearer abc", r#"Some("abc") None"#),
        ("Bearer abc,def", r#"Some("abc") Some("abc,def")"#),
        ("Bearer one Bearer two", r#"Some("two") Some("one Bearer two")"#),
        ("Bearer ", r#"Some("") None"#),
        ("Basic xyz", "None None"),
    ] {
        let response = app.get("/api/token").header("authorization", header).await;
        assert_eq!(response.text(), expected, "{header:?}");
    }
    assert_eq!(app.get("/api/token").await.text(), "None None");
}
