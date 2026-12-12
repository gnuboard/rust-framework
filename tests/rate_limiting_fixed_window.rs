//! Limits that count in fixed windows, as PHP Laravel's `RateLimiter` and `ThrottleRequests` do.

use laravel::http::middleware::Throttle;
use laravel::rate_limit::{self, Limit, TooManyAttempts};
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};

fn app() -> Application {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(|routing, _| {
            routing.api(|route| {
                route
                    .get("/three", async || "ok")
                    .middleware(Throttle::per_minute(3).fixed_window());
                route
                    .get("/three-and-five", async || "ok")
                    .middleware(Throttle::per_minute(3).and(Limit::per_hour(5)).fixed_window());
                route.get("/bucket", async || "ok").middleware(Throttle::per_minute(3));
            });
        })
        .create();

    app.travel_to("2026-10-28T12:00:00Z".parse::<Timestamp>().unwrap());
    app
}

#[tokio::test]
async fn a_window_allows_its_limit_then_nothing_until_it_ends() {
    let app = app();

    for remaining in ["2", "1", "0"] {
        app.get("/api/three")
            .await
            .assert_ok()
            .assert_header("x-ratelimit-limit", "3")
            .assert_header("x-ratelimit-remaining", remaining);
        app.travel(5.seconds());
    }

    // The window began with the first request, 15 seconds ago, so 45 seconds are left of it.
    app.get("/api/three")
        .await
        .assert_status(429)
        .assert_error::<TooManyAttempts>()
        .assert_header("retry-after", "45")
        .assert_header("x-ratelimit-limit", "3")
        .assert_header("x-ratelimit-remaining", "0")
        .assert_header("x-ratelimit-reset", "1793188860");

    // A bucket would have given one attempt back after 20 seconds.
    app.travel(44.seconds());
    app.get("/api/three")
        .await
        .assert_status(429)
        .assert_header("retry-after", "1");

    // The next window allows the whole limit at once.
    app.travel(1.second());
    for remaining in ["2", "1", "0"] {
        app.get("/api/three")
            .await
            .assert_ok()
            .assert_header("x-ratelimit-remaining", remaining);
    }
    app.get("/api/three")
        .await
        .assert_status(429)
        .assert_header("retry-after", "60");
}

#[tokio::test]
async fn a_request_one_window_rejects_isnt_counted_in_the_others() {
    let app = app();

    for _ in 0..3 {
        app.get("/api/three-and-five").await.assert_ok();
    }
    for _ in 0..4 {
        app.get("/api/three-and-five").await.assert_status(429);
    }

    // The hour's window counted three requests, not seven, so two are left of its five.
    app.travel(1.minute());
    app.get("/api/three-and-five")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-limit", "5")
        .assert_header("x-ratelimit-remaining", "1");
    app.get("/api/three-and-five").await.assert_ok();
    app.get("/api/three-and-five")
        .await
        .assert_status(429)
        .assert_header("x-ratelimit-limit", "5");
}

#[tokio::test]
async fn fixed_windows_and_buckets_count_apart() {
    let app = app();

    for _ in 0..3 {
        app.get("/api/three").await.assert_ok();
    }
    app.get("/api/three").await.assert_status(429);

    app.get("/api/bucket")
        .await
        .assert_ok()
        .assert_header("x-ratelimit-remaining", "2");
}

#[tokio::test]
async fn check_hit_and_clear_count_in_a_window() -> laravel::Result<()> {
    let app = app();
    const LOGIN: Limit = Limit::per_minute(3).fixed_window();

    app.scope(async || {
        assert_eq!(rate_limit::check("login:taylor", LOGIN).await?.unwrap().remaining(), 3);

        for _ in 0..3 {
            rate_limit::hit("login:taylor", LOGIN).await?;
        }
        let too_many = rate_limit::check("login:taylor", LOGIN).await?.unwrap_err();
        assert_eq!(too_many.limit(), 3);
        assert_eq!(too_many.retry_after().as_secs(), 60);
        assert_eq!(too_many.headers()["retry-after"], "60");
        assert_eq!(too_many.headers()["x-ratelimit-remaining"], "0");
        assert!(rate_limit::check("login:other", LOGIN).await?.is_ok());

        // An attempt over the limit isn't counted, and a hit is.
        assert!(rate_limit::attempt("login:taylor", LOGIN).await?.is_err());
        rate_limit::hit("login:taylor", LOGIN).await?;

        rate_limit::clear("login:taylor").await?;
        let quota = rate_limit::attempt("login:taylor", LOGIN).await??;
        assert_eq!((quota.limit(), quota.remaining()), (3, 2));
        Ok::<(), laravel::Error>(())
    })
    .await?;

    app.travel(1.minute());
    app.scope(async || {
        assert_eq!(rate_limit::check("login:taylor", LOGIN).await?.unwrap().remaining(), 3);
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_many_attempts_in_a_window_exactly_the_limit_succeed() -> laravel::Result<()> {
    let app = app();
    const LIMIT: Limit = Limit::per_hour(25).fixed_window();

    let attempts = (0..100).map(|_| {
        let app = app.clone();
        tokio::spawn(async move {
            app.scope(async || rate_limit::attempt("imports", LIMIT).await)
                .await
                .map(|attempt| attempt.is_ok())
        })
    });
    let mut allowed = 0;
    for attempt in attempts.collect::<Vec<_>>() {
        if attempt.await.expect("the attempt ran")? {
            allowed += 1;
        }
    }

    assert_eq!(allowed, 25);
    Ok(())
}
