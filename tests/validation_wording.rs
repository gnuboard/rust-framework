//! The application's wording for built-in validation messages. The wording is set once for the
//! process, so these tests have a binary to themselves.

use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Valid, Validate, Wording, set_wording};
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

fn app() -> Application {
    assert!(set_wording(Korean) || !set_wording(Korean));
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/wording", |Valid(input): Valid<Input>| async { Json(input) });
            });
        })
        .create()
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

#[test]
fn only_the_first_wording_is_kept() {
    set_wording(Korean);
    assert!(!set_wording(Korean));
}
