//! Rules that check a text's length, a collection's items, a file's kilobytes, or a number exactly,
//! in a range, or against another field.

use std::collections::BTreeSet;
use std::sync::Arc;

use laravel::Application;
use laravel::config::Env;
use laravel::http::client::Attachment;
use laravel::http::{Json, UploadedFile};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::validation::{Placeholders, Rule, Rules, Valid, Validate, Wording};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::validation::errors;

#[tokio::test]
async fn exact_sizes_count_characters_items_and_numbers() {
    let rules = Rules::new()
        .field("country", [Rule::length(2)])
        .field("point", [Rule::items(2)])
        .field("seats", [Rule::size(4)]);

    assert_eq!(
        errors(&rules, json!({"country": "KR", "point": [1, 2], "seats": 4})).await,
        json!({})
    );
    assert_eq!(
        errors(
            &rules,
            json!({"country": "한국", "point": {"x": 1, "y": 2}, "seats": "4.0"})
        )
        .await,
        json!({})
    );
    assert_eq!(
        errors(&rules, json!({"country": "KOR", "point": [1], "seats": 5})).await,
        json!({
            "country": ["The country field must be 2 characters."],
            "point": ["The point field must contain 2 items."],
            "seats": ["The seats field must be 4."],
        })
    );
    assert_eq!(
        errors(&rules, json!({"country": 82, "point": "1,2", "seats": "four"})).await,
        json!({
            "country": ["The country field must be a string."],
            "point": ["The point field must be an array."],
            "seats": ["The seats field must be a number."],
        })
    );
}

#[tokio::test]
async fn ranges_of_sizes_are_inclusive() {
    let rules = Rules::new()
        .field("code", [Rule::length_between(2, 3)])
        .field("tags", [Rule::items_between(1, 2)]);

    assert_eq!(errors(&rules, json!({"code": "ab", "tags": ["a"]})).await, json!({}));
    assert_eq!(
        errors(&rules, json!({"code": "abc", "tags": ["a", "b"]})).await,
        json!({})
    );
    assert_eq!(
        errors(&rules, json!({"code": "abcd", "tags": []})).await,
        json!({
            "code": ["The code field must be between 2 and 3 characters."],
            "tags": ["The tags field must have between 1 and 2 items."],
        })
    );
}

#[tokio::test]
async fn sizes_compare_with_another_fields_size() {
    let rules = Rules::new()
        .field("summary", [Rule::lt_length("body")])
        .field("headline", [Rule::gte_length("summary")])
        .field("picked", [Rule::lte_items("offered")])
        .field("extra", [Rule::gt_items("offered")])
        .label("body", "article");

    assert_eq!(
        errors(
            &rules,
            json!({"body": "abcdef", "summary": "abc", "headline": "abc", "picked": [1], "offered": [1, 2], "extra": [1, 2, 3]})
        )
        .await,
        json!({})
    );
    assert_eq!(
        errors(
            &rules,
            json!({"body": "abc", "summary": "abcd", "headline": "ab", "picked": [1, 2, 3], "offered": [1, 2], "extra": [1, 2]})
        )
        .await,
        json!({
            "summary": ["The summary field must be less than 3 characters."],
            "headline": ["The headline field must be greater than or equal to 4 characters."],
            "picked": ["The picked field must not have more than 2 items."],
            "extra": ["The extra field must have more than 2 items."],
        })
    );
}

#[tokio::test]
async fn a_comparison_fails_when_the_other_field_is_missing_or_of_another_type() {
    let rules = Rules::new()
        .field("summary", [Rule::lt_length("body")])
        .field("picked", [Rule::lte_items("offered")])
        .label("body", "article");

    assert_eq!(
        errors(&rules, json!({"summary": "abc", "picked": [1]})).await,
        json!({
            "summary": ["The summary field must be less than article characters."],
            "picked": ["The picked field must not have more than offered items."],
        })
    );
    assert_eq!(
        errors(
            &rules,
            json!({"summary": "abc", "body": 10, "picked": [1], "offered": "1,2"})
        )
        .await,
        json!({
            "summary": ["The summary field must be less than article characters."],
            "picked": ["The picked field must not have more than offered items."],
        })
    );
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[validate(anyone)]
struct Address {
    #[validate(required, length(2))]
    country: String,
    #[validate(length_between(3, 10), gt_length(country))]
    city: Option<String>,
    #[validate(items(2))]
    coordinates: Option<Vec<f64>>,
    #[validate(size(1))]
    floor: Option<u32>,
}

#[derive(Deserialize, Validate)]
#[validate(anyone)]
struct Upload {
    #[validate(required, kilobytes_between(1, 2))]
    document: UploadedFile,
    #[validate(lte_kilobytes(document))]
    preview: Option<UploadedFile>,
    #[validate(kilobytes(1))]
    stamp: Option<UploadedFile>,
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/addresses", |Valid(input): Valid<Address>| async { Json(input) });
                route.post("/uploads", |Valid(input): Valid<Upload>| async move {
                    input.document.client_name().to_owned()
                });
            });
        })
        .create()
}

#[tokio::test]
async fn the_attributes_check_sizes() {
    let app = app();

    app.post("/api/addresses")
        .json(json!({"country": "KR", "city": "Seoul", "coordinates": [37.5, 127.0], "floor": 1}))
        .await
        .assert_ok();
    app.post("/api/addresses")
        .json(json!({"country": "KOR", "city": "A", "coordinates": [37.5], "floor": 2}))
        .await
        .assert_status(422)
        .assert_json(json!({"errors": {
            "country": ["The country field must be 2 characters."],
            "city": [
                "The city field must be between 3 and 10 characters.",
                "The city field must be greater than 3 characters.",
            ],
            "coordinates": ["The coordinates field must contain 2 items."],
            "floor": ["The floor field must be 1."],
        }}));
}

#[tokio::test]
async fn file_sizes_count_kilobytes() {
    let app = app();
    let kilobytes = |count: usize, name: &str| Attachment::from_data(vec![b'a'; count * 1024], name.to_owned());

    app.post("/api/uploads")
        .attach("document", kilobytes(2, "report.txt"))
        .attach("preview", kilobytes(1, "preview.txt"))
        .attach("stamp", kilobytes(1, "stamp.txt"))
        .await
        .assert_ok()
        .assert_see("report.txt");
    app.post("/api/uploads")
        .attach("document", kilobytes(3, "report.txt"))
        .attach(
            "preview",
            Attachment::from_data(vec![b'a'; 3 * 1024 + 512], "preview.txt".to_owned()),
        )
        .attach("stamp", kilobytes(2, "stamp.txt"))
        .await
        .assert_status(422)
        .assert_json(json!({"errors": {
            "document": ["The document field must be between 1 and 2 kilobytes."],
            "preview": ["The preview field must be less than or equal to 3 kilobytes."],
            "stamp": ["The stamp field must be 1 kilobytes."],
        }}));
}

/// Words `min_items` in the singular for a limit of one.
struct Counted;

impl Wording for Counted {
    fn rule_with(&self, rule: &str, placeholders: &Placeholders<'_>) -> Option<String> {
        let min = placeholders.get("min")?;
        (rule == "min_items").then(|| {
            let noun = if min == "1" { "item" } else { "items" };
            format!(":attribute: at least :min {noun}")
        })
    }
}

#[tokio::test]
async fn a_wording_reads_the_values_of_a_rules_placeholders() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_services(|app| {
            app.instance_as::<dyn Wording>(Arc::new(Counted));
        })
        .create();

    let messages = app
        .scope(async || {
            let rules = Rules::new()
                .field("one", [Rule::min_items(1)])
                .field("two", [Rule::min_items(2)])
                .field("name", [Rule::required()]);
            errors(rules, json!({"one": [], "two": [1]})).await
        })
        .await;

    assert_eq!(
        messages,
        json!({
            "one": ["one: at least 1 item"],
            "two": ["two: at least 2 items"],
            "name": ["The name field is required."],
        })
    );
}

#[test]
fn the_builtin_messages_name_every_rule_once() {
    let messages: Vec<(&str, &str)> = laravel::validation::builtin_messages().collect();
    let names: BTreeSet<&str> = messages.iter().map(|(name, _)| *name).collect();

    assert_eq!(names.len(), messages.len());
    for name in [
        "required",
        "max_length",
        "invalid",
        "size",
        "length",
        "length_between",
        "gt_length",
        "items",
        "items_between",
        "lte_items",
        "kilobytes",
        "kilobytes_between",
        "gte_kilobytes",
    ] {
        assert!(names.contains(name), "{name}");
    }
    assert!(
        messages
            .iter()
            .all(|(_, template)| template.contains(":attribute") || *template == "The password is incorrect.")
    );
}
