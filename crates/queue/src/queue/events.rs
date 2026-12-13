//! Events that the queue worker dispatches as it processes jobs.
//!
//! The `sync` connection and `dispatch_sync` don't dispatch these events, unless the queue
//! configuration's [`sync_events`](crate::config::queue::Queue::sync_events) is on. Listeners run
//! in the job's context, so they see the context values that the job was dispatched with and the
//! values it added while it ran:
//!
//! ```
//! use laravel::Application;
//! use laravel::event::Event;
//! use laravel::queue::events::JobFailed;
//!
//! Application::configure().with_events(|events, _| {
//!     events.listen(|event: Event<JobFailed>| async move {
//!         tracing::error!(
//!             job = %event.job.name,
//!             error = %event.error,
//!             "A job failed for good",
//!         );
//!     });
//! });
//! ```

use std::fmt;

use super::JobId;
use crate::time::ExactDuration;

/// The job that an event is about, and where the job ran.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobInfo {
    /// The ID that the job's dispatch returned.
    pub id: JobId,
    /// The job's registered name.
    pub name: String,
    /// The connection the job came from.
    pub connection: String,
    /// The queue the job came from.
    pub queue: String,
    /// The number of this run, starting at 1.
    pub attempt: u32,
    /// The name the job's dispatch gave it to show, such as in `queue:work`'s output, if any.
    pub display_name: Option<String>,
    /// The job's fields, as its payload keeps them, as PHP Laravel's `$job->payload()['data']`.
    pub data: serde_json::Value,
}

impl JobInfo {
    /// A job named `name` with a new ID, on its first attempt, from the `sync` connection's
    /// `default` queue, with no display name and no fields.
    ///
    /// Use it to build an event for a test of a listener, then set the fields the listener
    /// reads:
    ///
    /// ```
    /// use laravel::queue::events::{JobInfo, JobProcessing};
    ///
    /// let mut job = JobInfo::new("process_podcast");
    /// job.queue = "podcasts".to_owned();
    /// job.attempt = 2;
    ///
    /// let event = JobProcessing::new(job);
    /// assert_eq!(event.job.queue, "podcasts");
    /// ```
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: JobId::generate(),
            name: name.into(),
            connection: "sync".to_owned(),
            queue: "default".to_owned(),
            attempt: 1,
            display_name: None,
            data: serde_json::Value::Null,
        }
    }
}

/// The event dispatched before each attempt of a job runs, as PHP Laravel's `JobProcessing`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct JobProcessing {
    /// The job about to run.
    pub job: JobInfo,
}

impl JobProcessing {
    /// The event for `job`, for a test that dispatches it to a listener.
    #[must_use]
    pub const fn new(job: JobInfo) -> Self {
        Self { job }
    }
}

/// The event that `queue:work` dispatches each time it looks for a job, as PHP Laravel's
/// `Looping`. A listener can't stop the worker, but it can see that the worker is alive.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WorkerLooping {
    /// The connection the worker works.
    pub connection: String,
    /// The queues the worker works, in priority order.
    pub queues: Vec<String>,
}

impl WorkerLooping {
    /// The event of a worker of `connection`'s `queues`, for a test that dispatches it to a
    /// listener.
    pub fn new(connection: impl Into<String>, queues: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            connection: connection.into(),
            queues: queues.into_iter().map(Into::into).collect(),
        }
    }
}

/// The event that `queue:work` dispatches once it stops taking jobs, as PHP Laravel's
/// `WorkerStopping`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WorkerStopping {
    /// The connection the worker worked.
    pub connection: String,
    /// The queues the worker worked, in priority order.
    pub queues: Vec<String>,
}

impl WorkerStopping {
    /// The event of a worker of `connection`'s `queues`, for a test that dispatches it to a
    /// listener.
    pub fn new(connection: impl Into<String>, queues: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            connection: connection.into(),
            queues: queues.into_iter().map(Into::into).collect(),
        }
    }
}

/// The event dispatched after each attempt of a job, however the attempt ended.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct JobProcessed {
    /// The job that ran.
    pub job: JobInfo,
    /// How the attempt ended.
    pub outcome: JobOutcome,
    /// How long the attempt took, including its `failed` hook.
    pub duration: ExactDuration,
    /// The error the attempt ended with, if any.
    ///
    /// This is `Some` for [`JobOutcome::Retrying`] and [`JobOutcome::Failed`], and for
    /// [`JobOutcome::Released`] when a [`TooManyAttempts`](crate::rate_limit::TooManyAttempts)
    /// error released the job.
    pub error: Option<crate::Error>,
}

impl JobProcessed {
    /// The event of an attempt of `job` that ended with `outcome` after `duration`, without an
    /// error, for a test that dispatches it to a listener. Set [`error`](Self::error) for an
    /// attempt that failed.
    pub fn new(job: JobInfo, outcome: JobOutcome, duration: impl Into<ExactDuration>) -> Self {
        Self {
            job,
            outcome,
            duration: duration.into(),
            error: None,
        }
    }
}

/// The event dispatched when a job fails for good, after the job's `failed` hook runs.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct JobFailed {
    /// The job that failed.
    pub job: JobInfo,
    /// The error the job failed with.
    ///
    /// Check what failed with [`Error::is`](crate::Error::is), such as
    /// `error.is::<JobTimedOut>()` for [`JobTimedOut`](crate::queue::JobTimedOut).
    pub error: crate::Error,
}

impl JobFailed {
    /// The event of `job` failing for good with `error`, for a test that dispatches it to a
    /// listener.
    #[must_use]
    pub const fn new(job: JobInfo, error: crate::Error) -> Self {
        Self { job, error }
    }
}

/// How an attempt of a job ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum JobOutcome {
    /// The attempt finished, and the job was removed from its queue.
    Succeeded,
    /// The attempt released the job to run again after a delay.
    Released,
    /// The attempt deleted the job.
    Deleted,
    /// A later dispatch of the debounced job replaced this one, so the job was removed without
    /// running.
    Debounced,
    /// The row of one of the job's models was gone, so the job was removed without running, and
    /// its chain ended.
    MissingModels,
    /// The attempt failed, and the job will be retried after its backoff.
    Retrying,
    /// The attempt failed, and the job failed for good.
    Failed,
}

impl fmt::Display for JobOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Succeeded => "succeeded",
            Self::Released => "released",
            Self::Deleted => "deleted",
            Self::Debounced => "debounced",
            Self::MissingModels => "missing models",
            Self::Retrying => "retrying",
            Self::Failed => "failed",
        })
    }
}
