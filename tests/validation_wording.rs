//! The application's wording for built-in validation messages, which each application registers
//! as a service.

use std::sync::Arc;

use laravel::Application;
use laravel::config::Env;
use laravel::http::Json;
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Placeholders, Rule, Rules, Valid, Validate, ValidationError, Wording};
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

/// Picks the singular or the plural of a message such as `"one|many"`, by the number in the
/// rule's `value`, `min`, or `max`. It leaves other messages as they're written.
struct Counted;

impl Wording for Counted {
    fn custom_with(&self, rule: Option<&str>, message: &str, placeholders: &Placeholders<'_>) -> Option<String> {
        let (singular, plural) = message.split_once('|')?;
        let number = ["value", "min", "max"]
            .into_iter()
            .find_map(|name| placeholders.get(name));
        let chosen = if number == Some("1") { singular } else { plural };

        Some(format!("{chosen} [{}]", rule.unwrap_or("custom")))
    }
}

async fn counted_errors(input: serde_json::Value) -> serde_json::Value {
    struct Even;

    impl laravel::validation::ValidationRule for Even {
        async fn validate(&self, field: &laravel::validation::Field<'_>) -> Result<(), laravel::validation::RuleError> {
            Err(field.reject(laravel::validation::Message::new("unused").with("value", "1")))
        }
    }

    let app = configure()
        .with_services(|app| {
            app.instance_as::<dyn Wording>(Arc::new(Counted));
        })
        .create();

    app.scope(async || {
        let rules = Rules::new()
            .field(
                "seats",
                [Rule::gte("guests").message("Book :value seat or more.|Book :value seats or more.")],
            )
            .field("tags", [Rule::min_items(1).message("Pick :min tag.|Pick :min tags.")])
            .field("name", [Rule::required().message("Enter the :attribute.")])
            .field("code", [Rule::custom(Even).message("One :attribute.|Many :attribute.")]);
        let input = serde_json::from_value(input).unwrap();
        match rules.validate(&input).await {
            Err(ValidationError::Invalid(errors)) => serde_json::to_value(errors.errors()).unwrap(),
            _ => json!({}),
        }
    })
    .await
}

#[tokio::test]
async fn a_wording_rewords_an_attached_message_by_the_failed_rules_values() {
    // `:value` is the other field's value, which only the failed request knows...
    let errors = counted_errors(json!({"seats": 0, "guests": 1, "tags": ["a"], "name": "x"})).await;
    assert_eq!(errors["seats"], json!(["Book 1 seat or more. [gte]"]));
    let errors = counted_errors(json!({"seats": 0, "guests": 3, "tags": ["a"], "name": "x"})).await;
    assert_eq!(errors["seats"], json!(["Book 3 seats or more. [gte]"]));

    // ...a rule's own value chooses the same way...
    let errors = counted_errors(json!({"seats": 1, "guests": 1, "tags": [], "name": "x"})).await;
    assert_eq!(errors["tags"], json!(["Pick 1 tag. [min_items]"]));

    // ...a message the wording declines stays as it's written...
    let errors = counted_errors(json!({"seats": 1, "guests": 1, "tags": ["a"], "code": "x"})).await;
    assert_eq!(errors["name"], json!(["Enter the name."]));

    // ...and a custom rule's attached message arrives without a rule name.
    assert_eq!(errors["code"], json!(["One code. [custom]"]));
}

#[tokio::test]
async fn an_attached_message_is_shown_as_written_without_a_wording_that_rewords_it() {
    let response = app().post("/api/wording").json(json!({"name": "ab"})).await;
    response.assert_status(422);
    assert_eq!(response.json()["errors"], json!({"nick": ["Enter your nickname."]}));
}
