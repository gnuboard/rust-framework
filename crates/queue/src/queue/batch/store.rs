use jiff::Timestamp;
use uuid::Uuid;

use super::{Batch, BatchId, BatchInternals as _, BatchSpec, Created, Ended, Options, Reached};
use crate::Result;
use crate::clock::system_timestamp;
use crate::config::queue::TableFormat;
use crate::db::{Builder, Connection, Value, Values, col, values};
use crate::queue::{JobId, QueueManager, database};

/// How many jobs' rows one statement inserts or updates, within every database's limit on
/// placeholders.
const CHUNK: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Prune {
    Finished,
    Unfinished,
    Cancelled,
}

pub(crate) struct Store {
    connection: Connection,
    table: String,
    jobs_table: String,
    format: TableFormat,
}

type BatchRow = (
    Option<String>,
    i64,
    i64,
    i64,
    Timestamp,
    Option<Timestamp>,
    Option<Timestamp>,
);

type LaravelBatchRow = (Option<String>, i64, i64, i64, i64, Option<i64>, Option<i64>);

/// How a job's end changed the rows of its batch's jobs.
struct Moved {
    /// Whether the job's own row changed.
    changed: u64,
    /// Whether the job succeeded after it had failed.
    retried: bool,
    /// The rest of the job's chain that won't run.
    skipped: u64,
    /// The rest of the job's chain that will run again after a retry.
    revived: u64,
}

impl Store {
    pub(crate) fn open(manager: &QueueManager) -> Result<Self> {
        let database = database::manager(&manager.services)?;
        let config = &manager.config.batches;

        Ok(Self {
            connection: database::connection(&database, config.connection.as_deref())?,
            table: config.table.clone(),
            jobs_table: config.jobs_table.clone(),
            format: config.format,
        })
    }

    /// The column value for `time`: a timestamp, or the Unix seconds of Laravel's integer columns.
    fn at(&self, time: Timestamp) -> Value<'static> {
        match self.format {
            TableFormat::Framework => Value::Timestamp(Some(time)),
            TableFormat::Laravel => Value::BigInteger(Some(time.as_second())),
        }
    }

    fn maybe_at(&self, time: Option<Timestamp>) -> Value<'static> {
        match (self.format, time) {
            (_, Some(time)) => self.at(time),
            (TableFormat::Framework, None) => Value::Timestamp(None),
            (TableFormat::Laravel, None) => Value::BigInteger(None),
        }
    }

    fn batches(&self) -> Builder {
        self.connection.table(self.table.as_str())
    }

    fn batch(&self, id: &str) -> Builder {
        self.batches().filter(col("id").eq(id))
    }

    fn jobs(&self, batch: &str) -> Builder {
        self.connection
            .table(self.jobs_table.as_str())
            .filter(col("batch_id").eq(batch))
    }

    pub(crate) async fn create(&self, batch: &BatchSpec) -> Result<Created> {
        let id = batch.id.to_string();
        if self.batch(&id).use_write_connection().exists().await? {
            return Ok(Created::Already);
        }

        let members = batch.member_ids();
        let options = serde_json::to_string(&batch.options)
            .map_err(|error| crate::error::fail(format!("the batch couldn't be encoded: {error}")))?;
        let now = system_timestamp();
        let total = count(members.len());
        let row = match self.format {
            TableFormat::Framework => values! {
                id: id.as_str(),
                name: batch.name.as_deref(),
                total_jobs: total,
                pending_jobs: total,
                failed_jobs: 0,
                options: options,
                created_at: now,
                finished_at: members.is_empty().then_some(now),
            },
            // Laravel's `name` column isn't nullable, and Laravel names an unnamed batch `''`.
            TableFormat::Laravel => values! {
                id: id.as_str(),
                name: batch.name.as_deref().unwrap_or_default(),
                total_jobs: total,
                pending_jobs: total,
                failed_jobs: 0,
                failed_job_ids: "[]",
                options: options,
                created_at: self.at(now),
                cancelled_at: self.maybe_at(None),
                finished_at: self.maybe_at(members.is_empty().then_some(now)),
            },
        };
        self.connection
            .transaction(async |_| {
                self.batches().insert(row).await?;
                self.insert_members(&id, &members).await
            })
            .await?;

        Ok(if members.is_empty() {
            Created::Empty
        } else {
            Created::Pending
        })
    }

    pub(crate) async fn add(&self, id: BatchId, members: &[Uuid]) -> Result<Options> {
        let id = id.to_string();
        self.connection
            .transaction(async |_| {
                let added = count(members.len());
                let updated = self
                    .batch(&id)
                    .update(values! {
                        total_jobs: col("total_jobs") + added,
                        pending_jobs: col("pending_jobs") + added,
                        finished_at: self.maybe_at(None),
                    })
                    .await?;
                if updated == 0 {
                    return Err(crate::error::fail(format!("the batch `{id}` doesn't exist")));
                }
                self.insert_members(&id, members).await?;

                let options: Option<String> = self.batch(&id).value("options").await?;
                decode_options(options.as_deref().unwrap_or("{}"))
            })
            .await
    }

    async fn insert_members(&self, batch: &str, members: &[Uuid]) -> Result<()> {
        if self.format == TableFormat::Laravel {
            return Ok(());
        }
        for chunk in members.chunks(CHUNK) {
            let rows: Vec<Values> = chunk
                .iter()
                .map(|member| values! { batch_id: batch, job_id: member.to_string(), status: "pending" })
                .collect();
            self.connection.table(self.jobs_table.as_str()).insert(rows).await?;
        }

        Ok(())
    }

    pub(crate) async fn record(
        &self,
        id: BatchId,
        member: Uuid,
        ended: Ended,
        rest: &[Uuid],
        joined: &[Uuid],
    ) -> Result<Option<Reached>> {
        self.connection
            .transaction(async |_| {
                let batch = id.to_string();
                let member = member.to_string();
                let Moved {
                    changed,
                    retried,
                    skipped,
                    revived,
                } = match self.format {
                    TableFormat::Framework => self.move_members(&batch, &member, ended, rest).await?,
                    TableFormat::Laravel => self.move_failed_ids(&batch, &member, ended, rest).await?,
                };
                if changed == 0 && skipped == 0 {
                    return Ok(None);
                }
                let joined = if ended == Ended::Succeeded { joined } else { &[] };
                self.insert_members(&batch, joined).await?;

                let failed_by = match (ended, retried) {
                    (Ended::Failed, _) => count(changed),
                    (Ended::Succeeded, true) => -1,
                    _ => 0,
                };
                let pending_by = match ended {
                    Ended::Failed => 0,
                    Ended::Succeeded | Ended::Skipped => count(changed),
                } + count(skipped)
                    - count(revived)
                    - count(joined.len());
                self.batch(&batch)
                    .update(values! {
                        total_jobs: col("total_jobs") + count(joined.len()),
                        pending_jobs: col("pending_jobs") - pending_by,
                        failed_jobs: col("failed_jobs") + failed_by,
                    })
                    .await?;

                let Some((pending, failed, cancelled, finished, options)) = self.state(&batch).await? else {
                    return Ok(None);
                };
                let (was_pending, was_failed) = (pending + pending_by, failed - failed_by);
                let mut cancelled = cancelled;
                let options = decode_options(&options)?;
                let now = system_timestamp();

                let failed_now = ended == Ended::Failed && changed > 0;
                if failed_now && !options.allow_failures && !cancelled {
                    self.batch(&batch)
                        .update(values! { cancelled_at: self.at(now) })
                        .await?;
                    cancelled = true;
                }
                let finished_now = pending - failed == 0;
                if finished_now != finished {
                    let finished_at = self.maybe_at(finished_now.then_some(now));
                    self.batch(&batch).update(values! { finished_at: finished_at }).await?;
                }

                Ok(Some(Reached {
                    then: !cancelled && was_pending > 0 && pending == 0,
                    catch: failed_now && was_failed == 0,
                    finally: finished_now && !finished,
                    cancelled,
                    options,
                }))
            })
            .await
    }

    /// The batch's pending and failed counts, whether it's cancelled and finished, and its options.
    async fn state(&self, batch: &str) -> Result<Option<(i64, i64, bool, bool, String)>> {
        let columns = ["pending_jobs", "failed_jobs", "cancelled_at", "finished_at", "options"];
        let query = self.batch(batch).select(columns);

        Ok(match self.format {
            TableFormat::Framework => query
                .first::<(i64, i64, Option<Timestamp>, Option<Timestamp>, Option<String>)>()
                .await?
                .map(|(pending, failed, cancelled_at, finished_at, options)| {
                    let options = options.unwrap_or_default();
                    (pending, failed, cancelled_at.is_some(), finished_at.is_some(), options)
                }),
            TableFormat::Laravel => query
                .first::<(i64, i64, Option<i64>, Option<i64>, Option<String>)>()
                .await?
                .map(|(pending, failed, cancelled_at, finished_at, options)| {
                    let options = options.unwrap_or_default();
                    (pending, failed, cancelled_at.is_some(), finished_at.is_some(), options)
                }),
        })
    }

    /// Moves the job, and the rest of its chain, between the statuses of the batch's jobs table.
    async fn move_members(&self, batch: &str, member: &str, ended: Ended, rest: &[Uuid]) -> Result<Moved> {
        let mut changed = self.set_status(batch, member, "pending", ended).await?;
        let retried =
            ended == Ended::Succeeded && changed == 0 && self.set_status(batch, member, "failed", ended).await? > 0;
        let (skipped, revived) = match ended {
            Ended::Failed | Ended::Skipped => (self.move_all(batch, rest, "pending", "skipped").await?, 0),
            Ended::Succeeded if retried => (0, self.move_all(batch, rest, "skipped", "pending").await?),
            Ended::Succeeded => (0, 0),
        };
        if retried {
            changed = 1;
        }

        Ok(Moved {
            changed,
            retried,
            skipped,
            revived,
        })
    }

    /// Keeps Laravel's `failed_job_ids` column instead of a row for each job: a job that fails
    /// joins it, and a failed job that's retried and succeeds leaves it. A job is pending unless
    /// it's in the column, so the rest of a chain counts as skipped once, when its failing job
    /// first joins the column.
    async fn move_failed_ids(&self, batch: &str, member: &str, ended: Ended, rest: &[Uuid]) -> Result<Moved> {
        // Writing the row first locks it until the transaction ends, on every database, so two
        // jobs can't both change the list they read.
        self.batch(batch)
            .update(values! { failed_jobs: col("failed_jobs") })
            .await?;
        let ids: Option<Option<String>> = self.batch(batch).value("failed_job_ids").await?;
        let mut ids: Vec<String> = match ids.flatten().as_deref() {
            None | Some("") => Vec::new(),
            Some(ids) => serde_json::from_str(ids).map_err(|error| {
                crate::error::fail(format!(
                    "the failed job IDs of the batch `{batch}` couldn't be read: {error}"
                ))
            })?,
        };
        let was_failed = ids.iter().any(|id| id == member);
        let rest = count(rest.len()).unsigned_abs();
        let moved = match ended {
            Ended::Succeeded if was_failed => {
                ids.retain(|id| id != member);
                Moved {
                    changed: 1,
                    retried: true,
                    skipped: 0,
                    revived: rest,
                }
            }
            Ended::Succeeded => Moved {
                changed: 1,
                retried: false,
                skipped: 0,
                revived: 0,
            },
            Ended::Failed if was_failed => Moved {
                changed: 0,
                retried: false,
                skipped: 0,
                revived: 0,
            },
            Ended::Failed => {
                ids.push(member.to_owned());
                Moved {
                    changed: 1,
                    retried: false,
                    skipped: rest,
                    revived: 0,
                }
            }
            Ended::Skipped => Moved {
                changed: 1,
                retried: false,
                skipped: rest,
                revived: 0,
            },
        };
        if moved.retried || (ended == Ended::Failed && moved.changed > 0) {
            let ids = serde_json::to_string(&ids)
                .map_err(|error| crate::error::fail(format!("the failed job IDs couldn't be encoded: {error}")))?;
            self.batch(batch).update(values! { failed_job_ids: ids }).await?;
        }

        Ok(moved)
    }

    async fn move_all(&self, batch: &str, members: &[Uuid], from: &str, to: &str) -> Result<u64> {
        let mut moved = 0;
        for chunk in members.chunks(CHUNK) {
            let ids: Vec<String> = chunk.iter().map(Uuid::to_string).collect();
            moved += self
                .jobs(batch)
                .filter(col("status").eq(from) & col("job_id").is_in(&ids))
                .update(values! { status: to })
                .await?;
        }

        Ok(moved)
    }

    async fn set_status(&self, batch: &str, member: &str, from: &str, to: Ended) -> Result<u64> {
        let to = match to {
            Ended::Succeeded => "succeeded",
            Ended::Failed => "failed",
            Ended::Skipped => "skipped",
        };

        self.jobs(batch)
            .filter(col("job_id").eq(member) & col("status").eq(from))
            .update(values! { status: to })
            .await
    }

    pub(crate) async fn cancel(&self, id: BatchId) -> Result<()> {
        self.batch(&id.to_string())
            .filter(col("cancelled_at").is_null())
            .update(values! { cancelled_at: self.at(system_timestamp()) })
            .await?;

        Ok(())
    }

    pub(crate) async fn failed_jobs(&self, id: BatchId) -> Result<Vec<JobId>> {
        let jobs: Vec<String> = match self.format {
            TableFormat::Framework => {
                self.jobs(&id.to_string())
                    .filter(col("status").eq("failed"))
                    .order_by("job_id")
                    .use_write_connection()
                    .pluck("job_id")
                    .await?
            }
            TableFormat::Laravel => {
                let ids: Option<Option<String>> = self
                    .batch(&id.to_string())
                    .use_write_connection()
                    .value("failed_job_ids")
                    .await?;
                match ids.flatten().as_deref() {
                    None | Some("") => Vec::new(),
                    Some(ids) => {
                        let mut ids: Vec<String> = serde_json::from_str(ids).map_err(|error| {
                            crate::error::fail(format!(
                                "the failed job IDs of the batch `{id}` couldn't be read: {error}"
                            ))
                        })?;
                        ids.sort();
                        ids
                    }
                }
            }
        };

        jobs.iter()
            .map(|job| {
                job.parse().map_err(|error| {
                    crate::error::fail(format!("the batch `{id}` has an invalid job ID `{job}`: {error}"))
                })
            })
            .collect()
    }

    pub(crate) async fn prune(&self, prune: Prune, before: Timestamp) -> Result<u64> {
        let before = self.at(before);
        let selected = match prune {
            Prune::Finished => !col("finished_at").is_null() & col("finished_at").lt(before),
            Prune::Unfinished => col("finished_at").is_null() & col("created_at").lt(before),
            Prune::Cancelled => !col("cancelled_at").is_null() & col("created_at").lt(before),
        };
        let mut deleted = 0;
        loop {
            let ids: Vec<String> = self
                .batches()
                .filter(selected.clone())
                .order_by("id")
                .limit(CHUNK as u64)
                .use_write_connection()
                .pluck("id")
                .await?;
            if ids.is_empty() {
                return Ok(deleted);
            }

            deleted += self
                .connection
                .transaction(async |_| {
                    if self.format == TableFormat::Framework {
                        self.connection
                            .table(self.jobs_table.as_str())
                            .filter(col("batch_id").is_in(&ids))
                            .delete()
                            .await?;
                    }
                    self.batches().filter(col("id").is_in(&ids)).delete().await
                })
                .await?;
        }
    }

    pub(crate) async fn find(&self, id: BatchId) -> Result<Option<Batch>> {
        let query = self
            .batch(&id.to_string())
            .select([
                "name",
                "total_jobs",
                "pending_jobs",
                "failed_jobs",
                "created_at",
                "cancelled_at",
                "finished_at",
            ])
            .use_write_connection();
        let row: Option<BatchRow> = match self.format {
            TableFormat::Framework => query.first().await?,
            TableFormat::Laravel => query.first::<LaravelBatchRow>().await?.map(
                |(name, total, pending, failed, created_at, cancelled_at, finished_at)| {
                    let time = |seconds: i64| Timestamp::from_second(seconds).unwrap_or(Timestamp::UNIX_EPOCH);
                    (
                        name.filter(|name| !name.is_empty()),
                        total,
                        pending,
                        failed,
                        time(created_at),
                        cancelled_at.map(time),
                        finished_at.map(time),
                    )
                },
            ),
        };

        let unsigned = |value: i64| u64::try_from(value).unwrap_or(0);

        Ok(row.map(
            |(name, total, pending, failed, created_at, cancelled_at, finished_at)| {
                Batch::new(
                    id,
                    name,
                    (unsigned(total), unsigned(pending), unsigned(failed)),
                    created_at,
                    cancelled_at,
                    finished_at,
                )
            },
        ))
    }
}

fn decode_options(options: &str) -> Result<Options> {
    serde_json::from_str(options)
        .map_err(|error| crate::error::fail(format!("a batch's options couldn't be read: {error}")))
}

fn count(rows: impl TryInto<i64>) -> i64 {
    rows.try_into().unwrap_or(i64::MAX)
}
