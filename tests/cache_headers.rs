use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::http::middleware::CacheHeaders;
use laravel::http::{Streamed, header};
use laravel::routing::Router;
use laravel::testing::MakesHttpRequests;
use laravel::time::ToSpan;

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                let cached = || CacheHeaders::new().public().max_age(Duration::from_secs(300)).etag();
                route.get("/pricing", || async { "Pro: $19" }).middleware(cached());
                route.post("/pricing", || async { "posted" }).middleware(cached());
                route
                    .get("/missing", || async { Err::<(), _>(laravel::abort(404)) })
                    .middleware(cached());
                route
                    .get("/own", || async { ([(header::CACHE_CONTROL, "no-store")], "mine") })
                    .middleware(cached());
                route.get("/revised", || async { "revised" }).middleware(
                    CacheHeaders::new()
                        .public()
                        .max_age(1.minute())
                        .private()
                        .max_age(5.minutes())
                        .s_maxage(1.hour()),
                );
                route
                    .get("/stream", || async { Streamed::new(laravel::stream::iter(["a", "b"])) })
                    .middleware(cached());
                route
                    .get("/partial", || async {
                        (
                            laravel::http::StatusCode::PARTIAL_CONTENT,
                            [(header::CONTENT_RANGE, "bytes 0-2/6")],
                            "abc",
                        )
                    })
                    .middleware(cached());
            });
        })
        .create()
}

#[tokio::test]
async fn the_remaining_directives_are_written_and_merged() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                let headers = || {
                    CacheHeaders::new()
                        .no_transform()
                        .proxy_revalidate()
                        .stale_while_revalidate(Duration::from_millis(60_999))
                        .stale_if_error(1.day())
                };
                route.get("/plain", || async { "plain" }).middleware(headers());
                route
                    .get("/merged", || async {
                        ([(header::CACHE_CONTROL, "stale-if-error=5, public")], "merged")
                    })
                    .middleware(headers().stale_if_error(0.seconds()).merging());
            });
        })
        .create();

    app.get("/api/plain").await.assert_header(
        "cache-control",
        "no-transform, proxy-revalidate, stale-while-revalidate=60, stale-if-error=86400",
    );
    app.get("/api/merged").await.assert_header(
        "cache-control",
        "stale-if-error=0, public, no-transform, proxy-revalidate, stale-while-revalidate=60",
    );
}

#[tokio::test]
async fn a_given_etag_is_quoted_and_answers_not_modified() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route
                    .get("/release", || async { ([(header::ETAG, "\"own\"")], "release") })
                    .middleware(CacheHeaders::new().etag_value("v2").etag());
                route
                    .get("/weak", || async { Streamed::new(laravel::stream::iter(["a", "b"])) })
                    .middleware(CacheHeaders::new().etag_value("W/\"v3\""));
                route
                    .get("/quoted", || async { "quoted" })
                    .middleware(CacheHeaders::new().etag_value("\"v4\""));
                route
                    .get("/missing", || async { Err::<(), _>(laravel::abort(404)) })
                    .middleware(CacheHeaders::new().etag_value("v5"));
            });
        })
        .create();

    // The given tag replaces the handler's...
    app.get("/api/release")
        .await
        .assert_ok()
        .assert_header("etag", "\"v2\"")
        .assert_see("release");
    let again = app
        .get("/api/release")
        .header("if-none-match", "\"v1\", W/\"v2\"")
        .await;
    again
        .assert_status(304)
        .assert_header("etag", "\"v2\"")
        .assert_header_missing("content-type");
    assert!(again.text().is_empty());
    app.get("/api/release")
        .header("if-none-match", "\"own\"")
        .await
        .assert_ok();

    // ...streams get one too, weak tags stay weak, and quoted ones aren't quoted twice.
    app.get("/api/weak")
        .await
        .assert_header("etag", "W/\"v3\"")
        .assert_see("ab");
    app.get("/api/weak")
        .header("if-none-match", "\"v3\"")
        .await
        .assert_status(304);
    app.get("/api/quoted").await.assert_header("etag", "\"v4\"");
    app.get("/api/missing").await.assert_header_missing("etag");
}

#[test]
#[should_panic(expected = "isn't a valid ETag")]
fn an_etag_with_a_line_break_is_a_mistake() {
    let _ = CacheHeaders::new().etag_value("v2\r\nset-cookie: a=b");
}

const CHANGED: &str = "Mon, 05 Oct 2026 09:00:00 GMT";

fn revalidating() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                let changed = || "2026-10-05T09:00:00.750Z".parse::<laravel::time::Timestamp>().unwrap();
                route
                    .get("/dated", || async { "dated" })
                    .middleware(CacheHeaders::new().public().last_modified(changed()));
                route
                    .get("/dated-and-tagged", || async { "both" })
                    .middleware(CacheHeaders::new().last_modified(changed()).etag());
                route
                    .get("/merged", || async {
                        ([(header::CACHE_CONTROL, "private, max-age=60, no-transform")], "mine")
                    })
                    .middleware(CacheHeaders::new().public().max_age(5.minutes()).merging());
                route
                    .get("/merged-plain", || async { "plain" })
                    .middleware(CacheHeaders::new().public().max_age(5.minutes()).merging());
            });
        })
        .create()
}

#[tokio::test]
async fn a_response_says_when_it_last_changed_and_answers_not_modified_since() {
    let app = revalidating();

    app.get("/api/dated")
        .await
        .assert_ok()
        .assert_header("last-modified", CHANGED)
        .assert_header("cache-control", "public")
        .assert_see("dated");

    // A client that has the response as of that time, or of a later one, gets no body...
    for since in [CHANGED, "Tue, 06 Oct 2026 00:00:00 GMT"] {
        let again = app.get("/api/dated").header("if-modified-since", since).await;
        again
            .assert_status(304)
            .assert_header_missing("last-modified")
            .assert_header_missing("content-type")
            .assert_header("cache-control", "public");
        assert!(again.text().is_empty());
    }

    // ...while an older copy, or a header that isn't a date, gets the response again.
    for since in ["Mon, 05 Oct 2026 08:59:59 GMT", "yesterday"] {
        app.get("/api/dated")
            .header("if-modified-since", since)
            .await
            .assert_ok()
            .assert_see("dated");
    }
    app.post("/api/dated")
        .header("if-modified-since", CHANGED)
        .await
        .assert_status(405);
}

#[tokio::test]
async fn tags_decide_before_dates_when_a_request_sends_both() {
    let app = revalidating();
    let etag = app
        .get("/api/dated-and-tagged")
        .await
        .header("etag")
        .unwrap()
        .to_owned();

    // A stale tag wins over a fresh date, as RFC 7232 section 3.3 says...
    app.get("/api/dated-and-tagged")
        .header("if-none-match", "\"stale\"")
        .header("if-modified-since", CHANGED)
        .await
        .assert_ok()
        .assert_see("both");
    // ...a matching tag answers by itself...
    app.get("/api/dated-and-tagged")
        .header("if-none-match", &etag)
        .header("if-modified-since", "Mon, 05 Oct 2026 08:00:00 GMT")
        .await
        .assert_status(304);
    // ...and without a tag in the request, the date decides.
    app.get("/api/dated-and-tagged")
        .header("if-modified-since", CHANGED)
        .await
        .assert_status(304);
}

#[tokio::test]
async fn merging_adds_the_directives_to_the_handlers_own() {
    let app = revalidating();

    // The middleware's `public` replaces `private`, and its `max-age` the handler's...
    app.get("/api/merged")
        .await
        .assert_ok()
        .assert_header("cache-control", "max-age=300, no-transform, public");
    // ...and a response without the header gets the middleware's directives as they are.
    app.get("/api/merged-plain")
        .await
        .assert_header("cache-control", "public, max-age=300");
}

#[tokio::test]
async fn revalidating_compares_the_handlers_own_validators_and_skips_empty_responses() {
    let app = Application::configure()
        .replace_env(Env::default())
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                let tagged = || async {
                    (
                        [(header::ETAG, "W/\"own\""), (header::LAST_MODIFIED, CHANGED)],
                        "tagged",
                    )
                };
                let dated = || async { ([(header::LAST_MODIFIED, CHANGED)], "dated") };
                let empty = || async { (laravel::http::StatusCode::NO_CONTENT, [(header::ETAG, "\"own\"")]) };
                let headers = || CacheHeaders::new().public().revalidating();
                route.get("/tagged", tagged).middleware(headers());
                route.get("/tagged-too", tagged).middleware(headers().etag());
                route.get("/dated", dated).middleware(headers());
                route.get("/empty", empty).middleware(headers());
                route.get("/unasked", tagged).middleware(CacheHeaders::new().public());
                route
                    .get("/unasked-empty", empty)
                    .middleware(CacheHeaders::new().public());
            });
        })
        .create();

    for path in ["/api/tagged", "/api/tagged-too"] {
        let current = app.get(path).header("if-none-match", "\"old\", \"own\"").await;
        current
            .assert_status(304)
            .assert_header("etag", "W/\"own\"")
            .assert_header("cache-control", "public");
        assert!(current.text().is_empty());
        // The tags decide, even when the date says that nothing changed...
        app.get(path)
            .header("if-none-match", "\"old\"")
            .header("if-modified-since", CHANGED)
            .await
            .assert_ok()
            .assert_see("tagged");
    }
    app.get("/api/dated")
        .header("if-modified-since", CHANGED)
        .await
        .assert_status(304);
    app.get("/api/dated")
        .header("if-modified-since", "Mon, 05 Oct 2026 08:59:59 GMT")
        .await
        .assert_ok()
        .assert_see("dated");
    app.get("/api/empty")
        .header("if-none-match", "\"own\"")
        .await
        .assert_status(204)
        .assert_header_missing("cache-control");

    // Without `revalidating`, the handler's own tag isn't compared...
    app.get("/api/unasked")
        .header("if-none-match", "\"own\"")
        .await
        .assert_ok();
    app.get("/api/unasked-empty")
        .await
        .assert_status(204)
        .assert_header("cache-control", "public");
}

#[tokio::test]
async fn responses_get_cache_control_and_an_etag() {
    let response = app().get("/api/pricing").await;

    response
        .assert_ok()
        .assert_header("cache-control", "public, max-age=300")
        .assert_see("Pro: $19");
    let etag = response.header("etag").expect("an ETag");
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");
}

#[tokio::test]
async fn the_last_visibility_and_age_win() {
    app()
        .get("/api/revised")
        .await
        .assert_header("cache-control", "private, max-age=300, s-maxage=3600");
}

#[tokio::test]
async fn a_client_with_the_contents_gets_not_modified() {
    let app = app();
    let etag = app.get("/api/pricing").await.header("etag").unwrap().to_owned();

    let again = app.get("/api/pricing").header("if-none-match", &etag).await;
    again.assert_status(304).assert_header("etag", &etag);
    assert!(again.text().is_empty());

    let weak = app
        .get("/api/pricing")
        .header("if-none-match", format!("W/{etag}, \"other\""))
        .await;
    weak.assert_status(304);

    app.get("/api/pricing")
        .header("if-none-match", "\"stale\"")
        .await
        .assert_ok()
        .assert_see("Pro: $19");
}

#[tokio::test]
async fn head_requests_use_the_same_etag_as_get() {
    let app = app();
    let etag = app.get("/api/pricing").await.header("etag").unwrap().to_owned();

    app.request(laravel::http::Method::HEAD, "/api/pricing")
        .await
        .assert_ok()
        .assert_header("etag", &etag);
}

#[tokio::test]
async fn only_successful_reads_are_cached() {
    let app = app();

    app.post("/api/pricing")
        .await
        .assert_ok()
        .assert_header_missing("cache-control");
    app.get("/api/missing")
        .await
        .assert_not_found()
        .assert_header_missing("cache-control")
        .assert_header_missing("etag");
}

#[tokio::test]
async fn the_handlers_own_cache_control_wins() {
    app().get("/api/own").await.assert_header("cache-control", "no-store");
}

#[tokio::test]
async fn streams_get_no_etag() {
    app()
        .get("/api/stream")
        .await
        .assert_ok()
        .assert_header("cache-control", "public, max-age=300")
        .assert_header_missing("etag")
        .assert_see("ab");
}

#[tokio::test]
async fn ranges_arent_hashed_as_if_they_were_the_whole_response() {
    app()
        .get("/api/partial")
        .header("if-none-match", "*")
        .await
        .assert_status(206)
        .assert_header_missing("etag")
        .assert_see("abc");
}

#[cfg(feature = "inertia")]
mod inertia_pages {
    use laravel::Application;
    use laravel::crypt::{Cipher, Encrypter};
    use laravel::http::Request;
    use laravel::inertia::{self, Inertia, props};

    use super::*;

    struct HandleInertiaRequests;

    impl inertia::Middleware for HandleInertiaRequests {}

    fn app() -> Application {
        Application::configure()
            .replace_env(Env::default())
            .with_config(|config, _| {
                config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            })
            .with_routing(|routing, _| {
                routing.web(|route: &mut Router| {
                    route
                        .get("/plans", |inertia: Inertia, request: Request| async move {
                            #[laravel::query]
                            struct Plan {
                                plan: Option<String>,
                            }
                            let plan = request.query::<Plan>().await.ok().and_then(|query| query.plan);
                            inertia.render("Plans", props! { "plan" => plan })
                        })
                        .middleware(CacheHeaders::new().private().etag());
                });
            })
            .with_middleware(|middleware, _| {
                middleware.web(|web| {
                    web.append(inertia::middleware(HandleInertiaRequests));
                });
            })
            .create()
    }

    #[tokio::test]
    async fn pages_are_tagged_once_theyre_rendered() {
        let app = app();
        let etag = app
            .get("/plans?plan=pro")
            .header("x-inertia", "true")
            .await
            .assert_header("cache-control", "private")
            .header("etag")
            .expect("an ETag")
            .to_owned();

        app.get("/plans?plan=pro")
            .header("x-inertia", "true")
            .header("if-none-match", &etag)
            .await
            .assert_status(304);
        app.get("/plans?plan=team")
            .header("x-inertia", "true")
            .header("if-none-match", &etag)
            .await
            .assert_ok()
            .assert_inertia()
            .equals("plan", "team");
    }
}
