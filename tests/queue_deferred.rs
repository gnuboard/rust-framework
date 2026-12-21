use std::sync::Mutex;

use laravel::Application;
use laravel::config::Env;
use laravel::queue::{Queueable, job};
use laravel::testing::RunsJobs;

#[derive(Default)]
struct Deferrals(Mutex<Vec<String>>);

impl Deferrals {
    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

async fn record(value: &'static str) -> laravel::Result<()> {
    laravel::resolve::<Deferrals>()
        .await?
        .0
        .lock()
        .unwrap()
        .push(value.to_owned());
    Ok(())
}

#[derive(Queueable)]
struct DeferringJob {
    fail: bool,
}

#[job]
impl DeferringJob {
    async fn handle(self) -> laravel::Result<()> {
        laravel::defer(|| record("job"));
        laravel::defer(|| record("job always")).always();
        if self.fail {
            return Err(std::io::Error::other("the job failed").into());
        }
        Ok(())
    }
}

fn app() -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(|config, _| {
            config.queue.default = "discard".into();
        })
        .with_services(|services| {
            services.instance(Deferrals::default());
        })
        .create()
}

#[tokio::test]
async fn jobs_run_their_deferred_callbacks_once_they_end() {
    let app = app();

    app.job(DeferringJob { fail: false }).await.assert_succeeded();
    assert_eq!(app.resolve::<Deferrals>().await.all(), ["job", "job always"]);

    app.job(DeferringJob { fail: true }).await.assert_failed();
    assert_eq!(
        app.resolve::<Deferrals>().await.all(),
        ["job", "job always", "job always"]
    );
}

#[tokio::test]
async fn sync_jobs_hand_their_deferred_callbacks_to_the_dispatcher() {
    let app = app();

    app.scope(async || {
        DeferringJob { fail: false }.dispatch_sync().await.unwrap();
        assert!(
            laravel::resolve::<Deferrals>().await.unwrap().all().is_empty(),
            "a sync job's callbacks wait for the code that dispatched it"
        );
        assert_eq!(laravel::defer::pending(), 2);
    })
    .await;
}
