//! Rules that judge values as PHP Laravel's rules of the same names do.

use laravel::Application;
use laravel::config::Env;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::{InputValue, Rule, Rules, ValidationError};
use serde_json::{Value, json};

/// The message `rule` gives `value`, or `None` when the value passes.
async fn message(rule: Rule, value: Value) -> Option<String> {
    let input = json!({ "value": value });
    let input = input.as_object().expect("an object");
    match Rules::new().field("value", [rule]).validate(input).await {
        Ok(_) => None,
        Err(ValidationError::Invalid(errors)) => Some(errors.errors()["value"][0].clone()),
        Err(error) => panic!("{error:?}"),
    }
}

async fn passes(rule: &Rule, value: Value) -> bool {
    message(rule.clone(), value).await.is_none()
}

#[tokio::test]
async fn type_rules_judge_values_as_php_laravel_does() {
    let integer = Rule::integer();
    for value in [
        json!(42),
        json!(-7),
        json!(3.0),
        json!(true),
        json!("12"),
        json!(" -3 "),
        json!("+0"),
    ] {
        assert!(passes(&integer, value.clone()).await, "integer {value}");
    }
    for value in [
        json!(1.5),
        json!(false),
        json!(null),
        json!("012"),
        json!("1.0"),
        json!("1e3"),
        json!([]),
    ] {
        assert!(!passes(&integer, value.clone()).await, "integer {value}");
    }

    let numeric = Rule::numeric();
    for value in [
        json!(1.5),
        json!(-3),
        json!("12"),
        json!(" -1.5"),
        json!(".5"),
        json!("1e3"),
        json!("5."),
    ] {
        assert!(passes(&numeric, value.clone()).await, "numeric {value}");
    }
    for value in [
        json!(true),
        json!(null),
        json!("0x1A"),
        json!("."),
        json!("abc"),
        json!({}),
    ] {
        assert!(!passes(&numeric, value.clone()).await, "numeric {value}");
    }

    let boolean = Rule::boolean();
    for value in [json!(true), json!(false), json!(0), json!(1), json!("0"), json!("1")] {
        assert!(passes(&boolean, value.clone()).await, "boolean {value}");
    }
    for value in [
        json!("true"),
        json!("yes"),
        json!(2),
        json!(1.0),
        json!(null),
        json!([]),
    ] {
        assert!(!passes(&boolean, value.clone()).await, "boolean {value}");
    }

    let array = Rule::array();
    for value in [json!([]), json!([1, 2]), json!({ "a": 1 })] {
        assert!(passes(&array, value.clone()).await, "array {value}");
    }
    for value in [json!("[]"), json!(1), json!(null)] {
        assert!(!passes(&array, value.clone()).await, "array {value}");
    }

    assert_eq!(
        message(Rule::integer(), json!("x")).await.as_deref(),
        Some("The value field must be an integer.")
    );
    assert_eq!(
        message(Rule::boolean(), json!("x")).await.as_deref(),
        Some("The value field must be true or false.")
    );
}

#[tokio::test]
async fn any_url_accepts_laravels_schemes() {
    let url = Rule::any_url();
    for value in [
        "https://example.com",
        "ftp://files.example.com/a.txt",
        "ssh://git@example.com",
        "z39.50r://host",
    ] {
        assert!(passes(&url, json!(value)).await, "{value}");
    }
    for value in ["unknown://example.com", "example.com", "https://"] {
        assert!(!passes(&url, json!(value)).await, "{value}");
    }
    assert!(laravel::validation::URL_SCHEMES.contains(&"mailto"));
    assert_eq!(laravel::validation::URL_SCHEMES.len(), 312);
    assert!(!passes(&Rule::url(Vec::<String>::new()), json!("https://example.com")).await);
}

#[tokio::test]
async fn php_patterns_match_as_they_do_in_php() {
    let code = Rule::php_regex("/^[A-Z]{3}-\\d{4}$/").unwrap();
    assert!(passes(&code, json!("ABC-1234")).await);
    assert!(passes(&code, json!("ABC-1234\n")).await);
    assert!(!passes(&code, json!("abc-1234")).await);
    assert!(passes(&Rule::php_regex("regex:/^[a-z]+$/i").unwrap(), json!("ABC")).await);
    assert!(!passes(&Rule::php_not_regex("/admin/i").unwrap(), json!("Admin")).await);
    assert_eq!(
        Rule::php_regex("/(?=a)/").unwrap_err().to_string(),
        "lookaheads aren't supported, because Rust's regex engine doesn't support them"
    );
}

#[tokio::test]
async fn date_rules_compare_with_literal_dates_and_todays_date_in_a_time_zone() {
    let app = Application::configure().replace_env(Env::default()).create();
    app.travel_to("2026-12-10T20:00:00Z".parse::<Timestamp>().unwrap());

    app.scope(async || {
        let after = Rule::after_date("2026-01-01").unwrap();
        assert!(passes(&after, json!("2026-01-02")).await);
        assert!(!passes(&after, json!("2026-01-01")).await);
        assert!(passes(&after, json!("2026-01-02T00:00:00Z")).await);
        assert!(!passes(&after, json!("2026-01-01T23:00:00Z")).await);
        assert_eq!(
            message(after, json!("2025-12-31")).await.as_deref(),
            Some("The value field must be a date after 2026-01-01.")
        );
        assert!(passes(&Rule::after_or_equal_date("2026-01-01").unwrap(), json!("2026-01-01")).await);
        assert!(passes(&Rule::before_date("2026-01-01T09:00:00Z").unwrap(), json!("2026-01-01")).await);
        assert!(!passes(&Rule::before_date("2026-01-01T09:00:00Z").unwrap(), json!("2026-01-02")).await);
        assert!(passes(&Rule::before_or_equal_date("2026-01-01").unwrap(), json!("2026-01-01")).await);
        assert!(Rule::after_date("next week").is_err());

        // It's already 11 December in Seoul, so a timestamp late on the 1st there is on the 2nd...
        let seoul = TimeZone::get("Asia/Seoul").unwrap();
        let in_seoul = Rule::after_date("2026-01-01").unwrap().in_time_zone(seoul.clone());
        assert!(passes(&in_seoul, json!("2026-01-01T16:00:00Z")).await);
        assert!(!passes(&Rule::after_date("2026-01-01").unwrap(), json!("2026-01-01T16:00:00Z")).await);

        assert!(!passes(&Rule::after_today(), json!("2026-12-10")).await);
        assert!(passes(&Rule::today_or_after().in_time_zone(seoul.clone()), json!("2026-12-11")).await);
        assert!(!passes(&Rule::after_today().in_time_zone(seoul.clone()), json!("2026-12-11")).await);
        assert!(passes(&Rule::before_today().in_time_zone(seoul), json!("2026-12-10")).await);
        assert!(!passes(&Rule::before_today(), json!("2026-12-10")).await);
    })
    .await;
}

#[tokio::test]
async fn date_rules_compare_times_as_instants_as_php_laravel_does() {
    let app = Application::configure().replace_env(Env::default()).create();
    app.travel_to("2026-12-10T20:00:00Z".parse::<Timestamp>().unwrap());

    app.scope(async || {
        // PHP Laravel's `after:2026-01-01` accepts a time later on the 1st, as midnight comes first...
        let after = Rule::after_date("2026-01-01").unwrap().as_instants();
        assert!(passes(&after, json!("2026-01-01T09:00:00Z")).await);
        assert!(passes(&after, json!("2026-01-01 00:00:01")).await);
        assert!(!passes(&after, json!("2026-01-01")).await);
        assert!(!passes(&after, json!("2025-12-31 23:59:59")).await);
        assert_eq!(
            message(after.clone(), json!("next week")).await.as_deref(),
            Some("The value field must be a valid date.")
        );
        assert!(
            passes(
                &Rule::after_or_equal_date("2026-01-01").unwrap().as_instants(),
                json!("2026-01-01")
            )
            .await
        );
        assert!(
            !passes(
                &Rule::before_date("2026-01-01T09:00:00Z").unwrap().as_instants(),
                json!("2026-01-01 09:00:00")
            )
            .await
        );

        // A date and time without an offset is a time on the clock of the rule's time zone...
        let seoul = TimeZone::get("Asia/Seoul").unwrap();
        let opens = Rule::after_or_equal_date("2026-11-11T09:30").unwrap().as_instants();
        assert!(passes(&opens, json!("2026-11-11T09:30")).await);
        assert!(passes(&opens, json!("2026-11-11 09:30:00")).await);
        assert!(!passes(&opens, json!("2026-11-11T09:29")).await);
        assert!(passes(&opens, json!("2026-11-11T09:30:00Z")).await);
        assert!(!passes(&opens, json!("2026-11-11")).await);
        assert!(passes(&opens, json!("2026-11-12")).await);
        let opens_in_seoul = opens.clone().in_time_zone(seoul.clone());
        assert!(
            passes(&opens_in_seoul, json!("2026-11-11T00:30:00Z")).await,
            "09:30 in Seoul"
        );
        assert!(!passes(&opens_in_seoul, json!("2026-11-11T00:29:59Z")).await);
        assert_eq!(
            message(
                Rule::before_date("2026-11-11 09:30:00").unwrap().as_instants(),
                json!("2026-11-11T09:30")
            )
            .await
            .as_deref(),
            Some("The value field must be a date before 2026-11-11 09:30:00.")
        );
        // Compared as dates, a timestamp compares on that clock too, and a date from its midnight...
        let closes = Rule::before_date("2026-11-11T09:30").unwrap();
        assert!(passes(&closes, json!("2026-11-11T09:29:59Z")).await);
        assert!(!passes(&closes, json!("2026-11-11T09:30:00Z")).await);
        assert!(passes(&closes, json!("2026-11-11")).await);
        assert!(!passes(&closes, json!("2026-11-12")).await);
        assert!(Rule::after_date("2026-11-11T25:00").is_err());
        assert!(Rule::after_date("09:30").is_err());

        // `after:today` accepts any later time today, from midnight in the time zone...
        assert!(passes(&Rule::after_today().as_instants(), json!("2026-12-10 00:00:01")).await);
        assert!(!passes(&Rule::after_today(), json!("2026-12-10T00:00:01Z")).await);
        assert!(!passes(&Rule::after_today().as_instants(), json!("2026-12-10")).await);
        assert!(passes(&Rule::today_or_after().as_instants(), json!("2026-12-10")).await);
        let in_seoul = Rule::after_today().in_time_zone(seoul.clone()).as_instants();
        assert!(passes(&in_seoul, json!("2026-12-11 00:00:01")).await);
        assert!(
            !passes(&in_seoul, json!("2026-12-10T15:00:00Z")).await,
            "midnight in Seoul"
        );
        assert!(passes(&in_seoul, json!("2026-12-10T15:00:01Z")).await);
        assert!(passes(&Rule::before_today().as_instants(), json!("2026-12-09 23:59:59")).await);

        // With the field's date format, the value reads as the format says...
        let formatted = Rule::after_date("2026-01-01")
            .unwrap()
            .with_date_format(["%d/%m/%Y %H:%M"])
            .unwrap();
        assert!(passes(&formatted, json!("01/01/2026 08:00")).await);
        assert!(!passes(&formatted, json!("31/12/2025 23:00")).await);
        assert!(
            !passes(&formatted, json!("2026-01-02")).await,
            "the format doesn't read it"
        );
        // A format without a time takes the current time of day, 20:00 UTC...
        let today_only = Rule::after_today().with_date_format(["%d/%m/%Y"]).unwrap();
        assert!(passes(&today_only, json!("10/12/2026")).await);
        assert!(Rule::after_today().with_date_format(["%Q"]).is_err());
    })
    .await;
}

#[test]
fn input_values_convert_to_json() {
    let value = InputValue::from(json!({ "name": "Taylor", "tags": [1, 2.5, null, true] }));

    assert_eq!(
        value.to_json(),
        Some(json!({ "name": "Taylor", "tags": [1, 2.5, null, true] }))
    );
}
