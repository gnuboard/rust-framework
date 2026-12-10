//! The application's wording for built-in validation messages, which each application registers
//! as a service.

use std::sync::Arc;

use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Valid, Validate, Wording};
use serde::{Deserialize, Serialize};
use serde_json::json;

struct Korean;

impl Wording for Korean {
    fn rule(&self, rule: &str) -> Option<String> {
        match rule {
            "required" => Some(":attribute 항목은 필수입니다.".to_owned()),
            "max_length" => Some(":attribute 항목은 :max자 이하여야 합니다.".to_owned()),
            "integer" => Some(":attribute 항목은 정수여야 합니다.".to_owned()),
            "required_if" => Some(":other 값이 :value 이면 :attribute 항목은 필수입니다.".to_owned()),
            _ => None,
        }
    }

    fn attribute(&self, path: &str) -> Option<String> {
        match path {
            "name" => Some("이름".to_owned()),
            "delivery" => Some("배송 방법".to_owned()),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct Input {
    #[validate(required, max_length(2))]
    name: String,
    #[validate(required.message("Enter your :attribute."), label = "nickname")]
    nick: String,
    age: Option<u8>,
    #[validate(invalid = "Enter a whole :attribute.")]
    count: Option<u8>,
    #[validate(email)]
    email: Option<String>,
    delivery: Option<String>,
    #[validate(required_if(delivery, "ship"))]
    address: Option<String>,
}

/// Words only the `required` rule, in upper case.
struct Shouting;

impl Wording for Shouting {
    fn rule(&self, rule: &str) -> Option<String> {
        (rule == "required").then(|| "THE :ATTRIBUTE FIELD IS REQUIRED.".to_owned())
    }
}

fn app() -> Application {
    configure()
        .with_services(|app| {
            app.instance_as::<dyn Wording>(Arc::new(Korean));
        })
        .create()
}

fn configure() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/wording", |Valid(input): Valid<Input>| async { Json(input) });
            });
        })
}

#[tokio::test]
async fn the_application_words_rules_and_field_names() {
    let response = app()
        .post("/api/wording")
        .json(json!({"name": "abc", "age": "x", "count": "x", "email": "x", "delivery": "ship"}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "name": ["이름 항목은 2자 이하여야 합니다."],
            "nick": ["Enter your nickname."],
            "age": ["age 항목은 정수여야 합니다."],
            "count": ["Enter a whole count."],
            "email": ["The email field must be a valid email address."],
            "address": ["배송 방법 값이 ship 이면 address 항목은 필수입니다."]
        })
    );
}

#[tokio::test]
async fn a_missing_field_uses_the_application_wording() {
    let response = app().post("/api/wording").json(json!({"nick": "a"})).await;
    response.assert_status(422);
    assert_eq!(response.json()["errors"], json!({"name": ["이름 항목은 필수입니다."]}));
}

#[tokio::test]
async fn an_application_without_a_wording_keeps_the_defaults() {
    let response = configure()
        .create()
        .post("/api/wording")
        .json(json!({"nick": "a"}))
        .await;
    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({"name": ["The name field is required."]})
    );
}

#[tokio::test]
async fn each_application_has_its_own_wording() {
    let korean = app();
    let shouting = configure()
        .with_services(|app| {
            app.instance_as::<dyn Wording>(Arc::new(Shouting));
        })
        .create();

    let response = shouting.post("/api/wording").json(json!({"nick": "a"})).await;
    assert_eq!(
        response.json()["errors"],
        json!({"name": ["THE NAME FIELD IS REQUIRED."]})
    );
    let response = korean.post("/api/wording").json(json!({"nick": "a"})).await;
    assert_eq!(response.json()["errors"], json!({"name": ["이름 항목은 필수입니다."]}));
}

#[tokio::test]
async fn a_test_swaps_the_wording() {
    let app = app();
    app.swap_as(Arc::new(Shouting) as Arc<dyn Wording>);

    let response = app.post("/api/wording").json(json!({"nick": "a"})).await;
    assert_eq!(
        response.json()["errors"],
        json!({"name": ["THE NAME FIELD IS REQUIRED."]})
    );
}

#[tokio::test]
async fn a_wording_that_a_factory_builds_words_the_first_request() {
    let app = configure()
        .with_services(|app| {
            app.singleton_as(|_| async { Ok(Arc::new(Korean) as Arc<dyn Wording>) });
        })
        .create();

    let response = app.post("/api/wording").json(json!({"nick": "a"})).await;
    assert_eq!(response.json()["errors"], json!({"name": ["이름 항목은 필수입니다."]}));
}

#[tokio::test]
async fn a_wording_whose_factory_fails_stops_the_boot() {
    let app = configure()
        .with_services(|app| {
            app.singleton_as(|_| async {
                Err::<Arc<dyn Wording>, _>(anyhow::anyhow!("the catalog is missing").into())
            });
        })
        .create();

    let error = app.boot().await.unwrap_err().to_string();
    assert!(
        error.starts_with("building the validation wording failed: ") && error.ends_with("the catalog is missing"),
        "{error}"
    );
}
