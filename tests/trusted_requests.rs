//! Trusted hosts and proxies that an application asks for on each request or changes while it runs, the
//! forwarded port, and the forwarded headers the kernel removed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use laravel::Application;
use laravel::axum::Json;
use laravel::http::Request;
use laravel::http::middleware::{TrustHosts, trusted_proxies};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use serde_json::{Value, json};

const PRODUCTION: [(&str, &str); 2] = [("APP_ENV", "production"), ("APP_URL", "https://example.com")];

fn app(configure: impl FnOnce(&mut laravel::http::MiddlewareConfig) + 'static) -> Application {
    Application::configure()
        .replace_env(PRODUCTION.into_iter().collect())
        .with_middleware(move |middleware, _| configure(middleware))
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.get("/request", |request: Request| async move {
                    let removed: Vec<&str> = request
                        .removed_forwarded_headers()
                        .iter()
                        .map(laravel::http::header::HeaderName::as_str)
                        .collect();
                    Json(json!({
                        "origin": request.origin(),
                        "ip": request.ip().to_string(),
                        "secure": request.is_secure(),
                        "removed": removed,
                    }))
                });
                route.post("/trust", |Json(proxies): Json<Vec<String>>| async move {
                    match trusted_proxies().trust(&proxies) {
                        Ok(()) => "trusted".to_owned(),
                        Err(error) => error.to_string(),
                    }
                });
            });
        })
        .create()
}

async fn forwarded(app: &Application) -> Value {
    app.get("/api/request")
        .with_ip([10, 0, 0, 1])
        .header("host", "example.com")
        .header("x-forwarded-for", "203.0.113.7")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "shop.example.com")
        .header("x-forwarded-port", "8443")
        .await
        .assert_ok()
        .json()
}

#[tokio::test]
async fn the_forwarded_port_is_ignored_unless_the_application_reads_it() {
    let app = app(|middleware| {
        middleware.trust_proxies(["10.0.0.0/8"]);
    });

    assert_eq!(forwarded(&app).await["origin"], "https://shop.example.com");
}

#[tokio::test]
async fn the_forwarded_port_sets_the_origins_port() {
    let app = app(|middleware| {
        middleware.trust_proxies(["10.0.0.0/8"]).trust_forwarded_port();
    });

    let request = forwarded(&app).await;
    assert_eq!(request["origin"], "https://shop.example.com:8443");
    assert_eq!(request["secure"], true);

    app.get("/api/request")
        .with_ip([10, 0, 0, 1])
        .header("host", "example.com:8000")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-port", "443")
        .await
        .assert_json_path("origin", "https://example.com");
}

#[tokio::test]
async fn an_untrusted_peers_forwarded_port_is_ignored() {
    let app = app(|middleware| {
        middleware.trust_proxies(["192.168.0.0/16"]).trust_forwarded_port();
    });

    let request = forwarded(&app).await;
    assert_eq!(request["origin"], "https://example.com");
    assert_eq!(request["ip"], "10.0.0.1");
}

#[tokio::test]
async fn removed_forwarded_headers_are_named_on_the_request() {
    let app = app(|_| {});

    let request = forwarded(&app).await;
    assert_eq!(
        request["removed"],
        json!([
            "x-forwarded-for",
            "x-forwarded-host",
            "x-forwarded-port",
            "x-forwarded-proto"
        ])
    );

    app.get("/api/request")
        .header("host", "example.com")
        .await
        .assert_json_path("removed", json!([]));
}

#[tokio::test]
async fn trusted_proxies_change_while_the_application_runs() {
    let app = app(|_| {});
    assert_eq!(forwarded(&app).await["ip"], "10.0.0.1");
    assert!(!app.scope(async || trusted_proxies().trusts_any()).await);

    app.post("/api/trust")
        .json(json!(["10.0.0.0/8"]))
        .header("host", "example.com")
        .await
        .assert_see("trusted");

    let request = forwarded(&app).await;
    assert_eq!(request["ip"], "203.0.113.7");
    assert_eq!(request["removed"], json!([]));
    assert!(app.scope(async || trusted_proxies().trusts([10, 0, 0, 9].into())).await);

    // A list with an invalid entry changes nothing.
    app.post("/api/trust")
        .json(json!(["192.168.0.1", "proxy.internal"]))
        .header("host", "example.com")
        .await
        .assert_see("isn't an IP address or network");
    assert_eq!(forwarded(&app).await["ip"], "203.0.113.7");

    app.scope(async || trusted_proxies().trust_forwarded_port(true)).await;
    assert_eq!(forwarded(&app).await["origin"], "https://shop.example.com:8443");

    app.post("/api/trust")
        .json(json!([]))
        .header("host", "example.com")
        .await
        .assert_see("trusted");
    assert_eq!(forwarded(&app).await["ip"], "10.0.0.1");
}

#[tokio::test]
async fn hosts_are_asked_for_on_every_request() {
    let open = Arc::new(AtomicBool::new(false));
    let asked = Arc::clone(&open);
    let app = app(move |middleware| {
        middleware.replace(TrustHosts::asking(move |config| {
            let mut hosts = vec![TrustHosts::host_of(&config.app.url).to_owned()];
            if asked.load(Ordering::Relaxed) {
                hosts.push("*.partner.test".to_owned());
            }
            hosts
        }));
    });

    app.get("/api/request").header("host", "example.com").await.assert_ok();
    app.get("/api/request")
        .header("host", "api.example.com")
        .await
        .assert_status(400);
    app.get("/api/request")
        .header("host", "shop.partner.test")
        .await
        .assert_status(400);

    open.store(true, Ordering::Relaxed);
    app.get("/api/request")
        .header("host", "shop.partner.test")
        .await
        .assert_ok();
}

#[tokio::test]
async fn an_asked_wildcard_trusts_any_host() {
    let app = app(|middleware| {
        middleware.replace(TrustHosts::asking(|_| vec!["*".to_owned()]));
    });

    app.get("/api/request")
        .header("host", "anything.test")
        .await
        .assert_ok();
}

#[tokio::test]
async fn untrusted_hosts_are_not_found_as_php_laravel_answers() {
    let app = app(|middleware| {
        middleware.replace(TrustHosts::only(["example.com"]).rejecting_as_not_found());
    });

    app.get("/api/request").header("host", "example.com").await.assert_ok();
    app.get("/api/request")
        .header("host", "attacker.example")
        .header("accept", "application/json")
        .await
        .assert_status(404)
        .assert_json_path("message", "Bad hostname provided.")
        .assert_dont_see("attacker.example");
}

#[tokio::test]
async fn a_missing_page_allows_no_methods() {
    let app = app(|_| {});

    for path in ["/missing", "/api/missing"] {
        app.post(path)
            .json(json!({}))
            .header("host", "example.com")
            .await
            .assert_status(404)
            .assert_header_missing("allow");
        app.delete(path)
            .header("host", "example.com")
            .await
            .assert_status(404)
            .assert_header_missing("allow");
    }

    // A path with a route still names its methods.
    app.delete("/api/request")
        .header("host", "example.com")
        .await
        .assert_status(405)
        .assert_header("allow", "GET, HEAD");
}

#[tokio::test]
async fn proxies_asked_for_on_each_request_apply_to_the_request_that_follows_a_change() {
    let saved = Arc::new(std::sync::RwLock::new(vec!["10.0.0.0/8".to_owned()]));
    let app = app({
        let saved = Arc::clone(&saved);
        move |middleware| {
            middleware.trust_proxies(["192.168.0.0/16"]);
            middleware.trust_proxies_asking(move |_config| saved.read().unwrap().clone());
        }
    });
    let origin = async |peer: [u8; 4]| {
        let response = app
            .get("/api/request")
            .with_ip(peer)
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-host", "shop.example.com")
            .await;
        response.json()["origin"].as_str().unwrap().to_owned()
    };

    // The function's answer stands in for the configured proxies...
    assert_eq!(origin([10, 0, 0, 1]).await, "https://shop.example.com");
    assert_ne!(origin([192, 168, 0, 1]).await, "https://shop.example.com");

    // ...and the first request after a change sees the new answer.
    *saved.write().unwrap() = vec!["192.168.0.1".to_owned(), "not an address".to_owned()];
    assert_eq!(origin([192, 168, 0, 1]).await, "https://shop.example.com");
    assert_ne!(origin([10, 0, 0, 1]).await, "https://shop.example.com");

    saved.write().unwrap().clear();
    assert_ne!(origin([192, 168, 0, 1]).await, "https://shop.example.com");
}
