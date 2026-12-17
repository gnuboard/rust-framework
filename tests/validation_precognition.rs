use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::config::{Env, session::Driver};
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::{Json, Request};
use laravel::testing::MakesHttpRequests;
use laravel::validation::{
    Field, Rule, RuleError, Rules, Valid, ValidRequest, Validate, ValidatesRequest, ValidationRule,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize, Validate)]
struct Registration {
    #[validate(required, email)]
    email: String,
    age: u32,
    contacts: Option<Vec<Contact>>,
}

#[derive(Deserialize, Validate)]
struct Contact {
    #[validate(required, email, Available)]
    email: String,
}

struct Available;

impl ValidationRule for Available {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        if field.value.and_then(|value| value.as_str()) == Some("unavailable@example.com") {
            return Err(laravel::abort(429).into());
        }
        Ok(())
    }
}

impl ValidatesRequest for Registration {
    async fn authorize(request: &Request) -> laravel::Result<bool> {
        assert_eq!(request.is_precognitive(), request.is_attempting_precognition());
        Ok(request.header("deny").is_none())
    }

    async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
        let reserved = request.header("reserved").unwrap_or_default().to_owned();
        Ok(rules.field("email", [Rule::not_one_of([reserved])]))
    }
}

#[tokio::test]
async fn precognition_keeps_request_rules_when_another_field_cannot_decode() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route| {
                route
                    .post("/users", |_: Valid<Registration>| async { "saved" })
                    .precognitive();
            });
        })
        .create();

    for age in ["34", "bad", ""] {
        app.post("/api/users")
            .precognitive()
            .header("precognition-validate-only", "email")
            .header("reserved", "admin@example.com")
            .json(json!({"email": "admin@example.com", "age": age}))
            .await
            .assert_status(422)
            .assert_invalid(&["email"])
            .assert_valid(&["age"])
            .assert_header_missing("precognition-success");
    }
}

#[tokio::test]
async fn precognition_selects_checks_before_the_action_runs() {
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(move |routing, _| {
            routing.api(move |route| {
                route
                    .post("/users", move |_: Valid<Registration>| async move {
                        count.fetch_add(1, Ordering::Relaxed);
                        "saved"
                    })
                    .precognitive();
                route.post("/plain", || async { "saved" });
            });
        })
        .create();
    let input = json!({
        "email": "a@example.com",
        "age": "bad",
        "contacts": [{"email": "bad"}, {"email": "bad"}],
    });
    let only = "precognition-validate-only";
    for fields in ["email", "", "contacts.*", "unknown"] {
        app.post("/api/users")
            .precognitive()
            .header(only, fields)
            .json(&input)
            .await
            .assert_successful_precognition()
            .assert_header("vary", "Precognition")
            .assert_nothing_reported();
    }
    app.post("/api/users")
        .precognitive()
        .header(only, "contacts.*.email")
        .json(&input)
        .await
        .assert_status(422)
        .assert_invalid(&["contacts.0.email", "contacts.1.email"])
        .assert_valid(&["age"])
        .assert_header("precognition", "true")
        .assert_header_missing("precognition-success");
    app.post("/api/users")
        .precognitive()
        .header(only, "age,contacts.1.email")
        .json(&input)
        .await
        .assert_status(422)
        .assert_invalid(&["age", "contacts.1.email"])
        .assert_valid(&["contacts.0.email"]);
    app.post("/api/users")
        .precognitive()
        .header("deny", "true")
        .json(&input)
        .await
        .assert_status(403)
        .assert_header("precognition", "true")
        .assert_header_missing("precognition-success");
    // A route without Precognition ignores the header, as PHP Laravel does (g7 fork)...
    app.post("/api/plain")
        .precognitive()
        .await
        .assert_ok()
        .assert_header_missing("precognition");
    app.post("/api/users")
        .header(only, "email")
        .json(&input)
        .await
        .assert_status(422)
        .assert_invalid(&["age"]);

    let unavailable = json!({
        "email": "a@example.com",
        "age": 34,
        "contacts": [{"email": "unavailable@example.com"}],
    });
    app.post("/api/users")
        .precognitive()
        .header(only, "email")
        .json(&unavailable)
        .await
        .assert_successful_precognition();
    app.post("/api/users")
        .precognitive()
        .json(unavailable)
        .await
        .assert_status(429)
        .assert_header("precognition", "true");

    let valid = json!({"email": "a@example.com", "age": 34});
    app.post("/api/users")
        .precognitive()
        .json(&valid)
        .await
        .assert_successful_precognition();
    assert_eq!(writes.load(Ordering::Relaxed), 0);
    app.post("/api/users")
        .json(valid)
        .await
        .assert_ok()
        .assert_header_missing("precognition")
        .assert_header("vary", "Precognition");
    assert_eq!(writes.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn precognition_preserves_flash_and_skips_handlers_in_a_group() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = Driver::Memory;
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/start", |request: Request| async move {
                    request.session().unwrap().flash("notice", "saved");
                });
                route.precognitive().group(|route| {
                    route.post("/edit", |_: ValidRequest<Registration>| async { "saved" });
                    route.post("/empty", || async { "ran" });
                    route.delete("/users", || async { "deleted" });
                });
                route.get("/notice", |request: Request| async move {
                    Json(request.session().unwrap().get::<String>("notice"))
                });
            });
        })
        .create();
    let start = app.get("/start").await;
    start.assert_cookie_present("XSRF-TOKEN");
    app.post("/edit")
        .with_cookies_from(&start)
        .precognitive()
        .header("sec-fetch-site", "cross-site")
        .await
        .assert_status(403)
        .assert_header("x-csrf-error", "token-mismatch");
    app.post("/edit")
        .with_cookies_from(&start)
        .header("precognition", "true")
        .form([("email", "bad")])
        .await
        .assert_status(422)
        .assert_cookie_missing("XSRF-TOKEN")
        .assert_invalid(&["email", "age"]);
    app.post("/edit")
        .with_cookies_from(&start)
        .precognitive()
        .header("precognition-validate-only", "email")
        .form([("email", "a@example.com")])
        .await
        .assert_cookie_missing("XSRF-TOKEN")
        .assert_successful_precognition();
    app.post("/empty")
        .with_cookies_from(&start)
        .precognitive()
        .await
        .assert_successful_precognition();
    app.delete("/users?email=bad")
        .with_cookies_from(&start)
        .precognitive()
        .await
        .assert_status(400)
        .assert_header_missing("precognition-success");
    app.get("/notice")
        .with_cookies_from(&start)
        .await
        .assert_json(json!("saved"));
}

/// An application with a form that takes live validation, and the notice that `/start` flashes.
fn live_form(driver: Driver, like_php_laravel: bool) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = driver;
            config.server.precognition_like_php_laravel = like_php_laravel;
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/start", |request: Request| async move {
                    request.session().unwrap().flash("notice", "saved");
                });
                route
                    .post("/edit", |_: ValidRequest<Registration>| async { "saved" })
                    .precognitive();
                route.get("/notice", |request: Request| async move {
                    Json(request.session().unwrap().get::<String>("notice"))
                });
            });
        })
        .create()
}

#[tokio::test]
async fn precognition_like_php_laravel_sends_the_cookies_without_saving_the_session() {
    let app = live_form(Driver::Memory, true);
    let start = app.get("/start").await;
    let id = start.cookie("laravel_session").expect("a session cookie");

    for email in ["bad", "a@example.com"] {
        let response = app
            .post("/edit")
            .with_cookies_from(&start)
            .precognitive()
            .header("precognition-validate-only", "email")
            .form([("email", email)])
            .await;

        response.assert_status(if email == "bad" { 422 } else { 204 });
        response.assert_cookie_present("XSRF-TOKEN");
        assert_eq!(response.cookie("laravel_session"), Some(id.clone()));
    }

    // The flashed notice is still there, so neither request aged the session...
    app.get("/notice")
        .with_cookies_from(&start)
        .await
        .assert_json(json!("saved"));
}

#[tokio::test]
async fn precognition_like_php_laravel_expects_json_only_when_asked() {
    let invalid = async |app: &Application| {
        app.post("/edit")
            .header("sec-fetch-site", "same-origin")
            .header("precognition", "true")
            .header("accept", "text/html")
            .form([("email", "bad")])
            .await
    };

    let app = live_form(Driver::Memory, true);
    invalid(&app)
        .await
        .assert_redirect()
        .assert_header("precognition", "true");
    app.post("/edit")
        .header("sec-fetch-site", "same-origin")
        .precognitive()
        .form([("email", "bad")])
        .await
        .assert_status(422);

    let app = live_form(Driver::Memory, false);
    invalid(&app)
        .await
        .assert_status(422)
        .assert_cookie_missing("XSRF-TOKEN")
        .assert_cookie_missing("laravel_session");
}

#[tokio::test]
async fn precognition_like_php_laravel_never_sends_the_cookie_drivers_session() {
    let app = live_form(Driver::Cookie, true);
    let start = app.get("/start").await;

    app.post("/edit")
        .with_cookies_from(&start)
        .precognitive()
        .form([("email", "bad")])
        .await
        .assert_status(422)
        .assert_cookie_present("XSRF-TOKEN")
        .assert_cookie_missing("laravel_session");
}

#[tokio::test]
async fn precognition_handles_large_wildcard_validate_only_headers() {
    #[derive(serde::Deserialize, laravel::validation::Validate)]
    #[validate(anyone)]
    struct ItemForm {
        #[validate(required, email)]
        email: String,
    }

    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route| {
                route
                    .post("/items", |Valid(form): Valid<ItemForm>| async move { form.email })
                    .precognitive();
            });
        })
        .create();

    let header = (0..2_000)
        .map(|i| format!("items.*.field_{i}"))
        .chain(std::iter::once("email".to_owned()))
        .collect::<Vec<_>>()
        .join(",");

    app.post("/api/items")
        .precognitive()
        .header("precognition-validate-only", &header)
        .json(json!({ "email": "not-an-email" }))
        .await
        .assert_status(422)
        .assert_invalid(&["email"]);
}
