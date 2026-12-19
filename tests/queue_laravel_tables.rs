//! The `database` queue driver, failed jobs, and batches on the tables that Laravel's `jobs`,
//! `failed_jobs`, and `job_batches` migrations create, with `TableFormat::Laravel`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::config::database::ConnectionConfig;
use laravel::config::queue::{DatabaseQueue, TableFormat};
use laravel::container::Inject;
use laravel::db::{self, col};
use laravel::queue::{self, BatchId, JobId, Queueable, job};
use laravel::testing::{MakesConsoleRequests, TestCommandResult};
use laravel::time::{Timestamp, ToSpan};

use crate::queue::Records;
use crate::support::on_each_database;

#[derive(Default)]
struct Repaired(AtomicBool);

#[derive(Debug, Queueable)]
struct Step {
    name: String,
    breaks: bool,
}

fn step(name: &str) -> Step {
    Step {
        name: name.into(),
        breaks: false,
    }
}

fn broken(name: &str) -> Step {
    Step {
        name: name.into(),
        breaks: true,
    }
}

#[job]
impl Step {
    async fn handle(self, records: Inject<Records>, repaired: Inject<Repaired>) -> laravel::Result<()> {
        records.push(self.name.clone());
        if self.breaks && !repaired.0.load(Ordering::SeqCst) {
            return Err(laravel::abort_with(500, format!("{} broke", self.name)));
        }

        Ok(())
    }
}

fn app(connection: ConnectionConfig) -> Application {
    Application::configure()
        .replace_env(Env::default())
        .with_config(move |config, _| {
            let mut connection = connection;
            connection.idle_timeout = None;
            connection.max_lifetime = None;
            config.database.default = "primary".into();
            config.database.add_connection("primary", connection);
            config.queue.default = "database".into();
            config
                .queue
                .add_connection("database", DatabaseQueue::new().retry_after(90.seconds()));
            config.queue.table_format(TableFormat::Laravel);
        })
        .with_services(|services| {
            services.instance(Records::default());
            services.instance(Repaired::default());
        })
        .create()
}

/// The tables as Laravel's migrations create them.
async fn create_tables(app: &Application) -> laravel::Result<()> {
    app.scope(async || {
        let connection = db::default_connection()?;
        for table in ["jobs", "failed_jobs", "job_batches"] {
            connection.schema().drop_if_exists(table).await?;
        }
        connection
            .schema()
            .create("jobs", |table| {
                table.id();
                table.string("queue").index();
                table.long_text("payload");
                table.tiny_integer("attempts").unsigned();
                table.integer("reserved_at").unsigned().nullable();
                table.integer("available_at").unsigned();
                table.integer("created_at").unsigned();
            })
            .await?;
        connection
            .schema()
            .create("failed_jobs", |table| {
                table.id();
                table.string("uuid").unique();
                table.text("connection");
                table.text("queue");
                table.long_text("payload");
                table.long_text("exception");
                table.timestamp("failed_at").use_current();
            })
            .await?;
        connection
            .schema()
            .create("job_batches", |table| {
                table.string("id").primary();
                table.string("name");
                table.integer("total_jobs");
                table.integer("pending_jobs");
                table.integer("failed_jobs");
                table.long_text("failed_job_ids");
                table.medium_text("options").nullable();
                table.integer("cancelled_at").nullable();
                table.integer("created_at");
                table.integer("finished_at").nullable();
            })
            .await
    })
    .await
}

async fn work(app: &Application) -> TestCommandResult {
    tokio::time::timeout(
        Duration::from_secs(60),
        app.command("queue:work database --stop-when-empty"),
    )
    .await
    .expect("the worker should stop once no job is available")
}

async fn records(app: &Application) -> Vec<String> {
    app.resolve::<Records>().await.all()
}

async fn dispatch(app: &Application, job: Step) -> laravel::Result<JobId> {
    let id = app.scope(async || queue::dispatch(job).await).await?;
    Ok(id.expect("a job that isn't unique is always pushed"))
}

type JobRow = (String, i64, Option<i64>, i64, i64);

async fn jobs(app: &Application) -> laravel::Result<Vec<JobRow>> {
    app.scope(async || {
        db::table("jobs")
            .select(["queue", "attempts", "reserved_at", "available_at", "created_at"])
            .order_by("id")
            .get()
            .await
    })
    .await
}

async fn jobs_hold_unix_seconds_and_lapse_after_retry_after(app: Application) -> laravel::Result<()> {
    create_tables(&app).await?;
    let now = Timestamp::from_second(1_800_000_000).unwrap();
    app.travel_to(now);
    let now = now.as_second();

    dispatch(&app, step("now")).await?;
    app.scope(async || queue::dispatch(step("later")).delay(90.seconds()).await)
        .await?;
    assert_eq!(
        jobs(&app).await?,
        [
            ("default".to_owned(), 0, None, now, now),
            ("default".to_owned(), 0, None, now + 90, now),
        ]
    );

    work(&app).await.assert_successful();
    assert_eq!(records(&app).await, ["now"]);
    let sizes = app
        .scope(async || queue::manager().sizes("database", "default").await)
        .await?
        .expect("the database driver counts its jobs");
    assert_eq!((sizes.pending, sizes.delayed, sizes.reserved), (0, 1, 0));

    // A worker that stopped left the job reserved: another worker takes it once `retry_after`
    // has passed since the reservation, and not before.
    app.scope(async || db::table("jobs").update(db::values! { reserved_at: now + 30 }).await)
        .await?;
    app.travel_to(Timestamp::from_second(now + 100).unwrap());
    work(&app).await.assert_successful();
    assert_eq!(records(&app).await, ["now"], "the reservation still holds");

    app.travel_to(Timestamp::from_second(now + 121).unwrap());
    work(&app).await.assert_successful();
    assert_eq!(records(&app).await, ["now", "later"]);
    assert_eq!(jobs(&app).await?, []);

    Ok(())
}

async fn failed_jobs_are_kept_by_uuid_with_their_exception(app: Application) -> laravel::Result<()> {
    create_tables(&app).await?;
    let id = dispatch(&app, broken("import")).await?;
    work(&app).await.assert_error_output_contains(" failed  ");

    let failed: Vec<(String, String, String, String)> = app
        .scope(async || {
            db::table("failed_jobs")
                .select(["uuid", "connection", "queue", "exception"])
                .get()
                .await
        })
        .await?;
    assert_eq!(
        failed,
        [(
            id.to_string(),
            "database".to_owned(),
            "default".to_owned(),
            "import broke".to_owned()
        )]
    );
    app.command("queue:failed")
        .await
        .assert_successful()
        .assert_output_contains(&id.to_string());

    app.resolve::<Repaired>().await.0.store(true, Ordering::SeqCst);
    app.command(&format!("queue:retry {id}")).await.assert_successful();
    work(&app).await.assert_successful();
    assert_eq!(records(&app).await, ["import", "import"]);
    let left: u64 = app.scope(async || db::table("failed_jobs").count().await).await?;
    assert_eq!(left, 0, "a retried job leaves the failed jobs");

    app.resolve::<Repaired>().await.0.store(false, Ordering::SeqCst);
    let id = dispatch(&app, broken("export")).await?;
    work(&app).await.assert_error_output_contains(" failed  ");
    app.command(&format!("queue:forget {id}")).await.assert_successful();
    let left: u64 = app.scope(async || db::table("failed_jobs").count().await).await?;
    assert_eq!(left, 0);

    dispatch(&app, broken("report")).await?;
    work(&app).await.assert_error_output_contains(" failed  ");
    app.command("queue:flush").await.assert_successful();
    let left: u64 = app.scope(async || db::table("failed_jobs").count().await).await?;
    assert_eq!(left, 0);

    Ok(())
}

type BatchRow = (String, i64, i64, i64, String, Option<i64>, i64, Option<i64>);

async fn batch_row(app: &Application, id: BatchId) -> laravel::Result<BatchRow> {
    app.scope(async || {
        db::table("job_batches")
            .select([
                "name",
                "total_jobs",
                "pending_jobs",
                "failed_jobs",
                "failed_job_ids",
                "cancelled_at",
                "created_at",
                "finished_at",
            ])
            .filter(col("id").eq(id.to_string()))
            .first()
            .await
    })
    .await
    .map(|row: Option<BatchRow>| row.expect("the batch is stored"))
}

async fn batches_keep_laravels_columns(app: Application) -> laravel::Result<()> {
    create_tables(&app).await?;
    let now = Timestamp::from_second(1_800_000_000).unwrap();
    app.travel_to(now);
    let now = now.as_second();

    let id = app
        .scope(async || queue::batch([step("a"), broken("b"), step("c")]).allow_failures().await)
        .await?;
    assert_eq!(
        batch_row(&app, id).await?,
        (String::new(), 3, 3, 0, "[]".to_owned(), None, now, None)
    );

    work(&app).await;
    let (_, total, pending, failed, failed_ids, cancelled_at, _, finished_at) = batch_row(&app, id).await?;
    assert_eq!((total, pending, failed, cancelled_at), (3, 1, 1, None));
    let failed_ids: Vec<String> = serde_json::from_str(&failed_ids).unwrap();
    assert_eq!(failed_ids.len(), 1);
    assert_eq!(finished_at, Some(now), "every job has run once");
    let batch = app.scope(async || queue::find_batch(id).await).await?.unwrap();
    assert_eq!(batch.name(), None, "Laravel's empty name is no name");
    assert_eq!(
        (batch.total_jobs(), batch.pending_jobs(), batch.failed_jobs()),
        (3, 1, 1)
    );
    assert!(batch.is_finished() && batch.has_failures());

    app.resolve::<Repaired>().await.0.store(true, Ordering::SeqCst);
    app.command(&format!("queue:retry-batch {id}"))
        .await
        .assert_successful();
    work(&app).await.assert_successful();
    let (_, total, pending, failed, failed_ids, ..) = batch_row(&app, id).await?;
    assert_eq!((total, pending, failed, failed_ids.as_str()), (3, 0, 0, "[]"));

    let named = app
        .scope(async || queue::batch([step("d")]).name("reports").await)
        .await?;
    work(&app).await.assert_successful();
    assert_eq!(batch_row(&app, named).await?.0, "reports");

    app.travel_to(Timestamp::from_second(now + 2 * 24 * 3600).unwrap());
    app.command("queue:prune-batches --hours=24")
        .await
        .assert_successful()
        .assert_error_output_contains("2 finished batches deleted.");

    Ok(())
}

on_each_database! {
    jobs_hold_unix_seconds_and_lapse_after_retry_after => "laravel_queue_tables_jobs",
    failed_jobs_are_kept_by_uuid_with_their_exception => "laravel_queue_tables_failed",
    batches_keep_laravels_columns => "laravel_queue_tables_batches",
}
