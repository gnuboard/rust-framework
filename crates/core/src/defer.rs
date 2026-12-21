//! `laravel::defer`, which the `laravel-rust` package documents.

use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{self, Poll};

use axum_core::body::Body;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body::{Body as HttpBody, Frame, SizeHint};

use crate::context::{Context, Internals};
use crate::errors::panic;
use crate::{Error, Result};

type Callback = Box<dyn FnOnce() -> BoxFuture<'static, Result<()>> + Send>;

/// One deferred callback, which [`defer`] returns so you can name it or make it run always.
///
/// The callback is already registered when `defer` returns, so dropping a `Deferred` doesn't
/// cancel it. Cancel a named callback with [`forget`].
pub struct Deferred {
    entry: Arc<Entry>,
}

impl fmt::Debug for Deferred {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.entry.lock();
        formatter
            .debug_struct("Deferred")
            .field("name", &state.name)
            .field("always", &state.always)
            .finish_non_exhaustive()
    }
}

#[expect(
    clippy::return_self_not_must_use,
    reason = "a deferred callback often ends its statement (`defer(..).name(..);`), as in Laravel, so the handle goes unused"
)]
impl Deferred {
    /// Names the callback. When the work ends, only the last callback registered under a name
    /// runs, in that callback's place, and [`forget`] cancels the callbacks with the name.
    ///
    /// Laravel's `defer(fn () => ..., 'name')` and `->name('name')` do the same.
    pub fn name(self, name: impl Into<String>) -> Self {
        self.entry.lock().name = Some(name.into());
        self
    }

    /// Runs the callback even when the response is an error (status 400 or above), the command
    /// exits with a non-zero code, or the queued job fails. Without it, the callback runs only
    /// after a successful response, command, or job.
    pub fn always(self) -> Self {
        self.always_if(true)
    }

    /// Sets whether the callback runs even when the work fails, as Laravel's `->always($always)`.
    pub fn always_if(self, always: bool) -> Self {
        self.entry.lock().always = always;
        self
    }
}

struct Entry(Mutex<EntryState>);

struct EntryState {
    name: Option<String>,
    always: bool,
    callback: Option<Callback>,
}

impl Entry {
    fn lock(&self) -> std::sync::MutexGuard<'_, EntryState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A context's deferred callbacks, kept as one of its locals.
#[derive(Default)]
struct Collection(Mutex<Pending>);

#[derive(Default)]
struct Pending {
    entries: Vec<Arc<Entry>>,
    /// Set once the callbacks of an HTTP response were handed to the task that runs them, so
    /// callbacks deferred later are dropped instead of waiting for a run that won't come.
    closed: bool,
}

impl Collection {
    fn lock(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The pending callbacks, without duplicate names: of the callbacks sharing a name, the last
    /// one registered stays, in its own place, as Laravel's `forgetDuplicates` keeps them.
    fn take(&self) -> Vec<Arc<Entry>> {
        let entries = std::mem::take(&mut self.lock().entries);
        let names: Vec<Option<String>> = entries.iter().map(|entry| entry.lock().name.clone()).collect();

        entries
            .into_iter()
            .enumerate()
            .filter(|(index, _)| match &names[*index] {
                None => true,
                Some(name) => !names[index + 1..].iter().any(|later| later.as_ref() == Some(name)),
            })
            .map(|(_, entry)| entry)
            .collect()
    }

    fn is_empty(&self) -> bool {
        self.lock().entries.is_empty()
    }
}

/// Defers `callback` until the current unit of work is over: after the server has sent the
/// response to the current request, after the current console command, or after the current
/// queued job.
///
/// This is Laravel's `defer()` with its `InvokeDeferredCallbacks` middleware, which this framework
/// always applies. Callbacks run in registration order, in the same context, so `config`,
/// `resolve`, the request's metadata, and the context's values work in them. They run outside the
/// request's database transaction. A callback's error or panic is reported, and the later
/// callbacks still run. Nothing a callback does changes the response, which has already gone.
///
/// By default a callback runs only when the work succeeded: a response with a status below 400, a
/// command that exits with `0`, or a job that didn't fail. Call [`Deferred::always`] to run it in
/// any case. Name a callback with [`Deferred::name`] to replace earlier callbacks of the same name
/// or to cancel it with [`forget`].
///
/// A job dispatched with `dispatch_sync` or on a `sync` connection defers into the code that
/// dispatched it, as in Laravel. Callbacks deferred by a deferred callback run after it, in the
/// same pass. Shutdown waits for deferred callbacks until its cut-off.
///
/// Unlike [`context::on_finish`](crate::context::on_finish), which runs before the server sends
/// the response, deferred callbacks don't delay the response.
///
/// ```no_run
/// # async fn record_visit(path: String) -> laravel::Result<()> { let _ = path; Ok(()) }
/// fn visited(path: String) {
///     laravel::defer(move || record_visit(path)).name("visit").always();
/// }
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn defer<F>(callback: impl FnOnce() -> F + Send + 'static) -> Deferred
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    let context = Context::expect("laravel::defer()");
    let callback: Callback = Box::new(move || Box::pin(callback()));
    let entry = Arc::new(Entry(Mutex::new(EntryState {
        name: None,
        always: false,
        callback: Some(callback),
    })));

    let collection = context.local::<Collection>();
    let mut pending = collection.lock();
    if pending.closed {
        drop(pending);
        tracing::warn!(
            target: "laravel::defer",
            "a callback was deferred after the response's deferred callbacks had started, so it won't run"
        );
    } else {
        pending.entries.push(Arc::clone(&entry));
    }

    Deferred { entry }
}

/// Cancels the pending deferred callbacks named `name` in the current unit of work, as Laravel's
/// `defer()->forget($name)`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn forget(name: &str) {
    let context = Context::expect("laravel::defer::forget()");
    let Some(collection) = context.existing_local::<Collection>() else {
        return;
    };
    let removed: Vec<Arc<Entry>> = {
        let mut pending = collection.lock();
        let (removed, kept) = std::mem::take(&mut pending.entries)
            .into_iter()
            .partition(|entry| entry.lock().name.as_deref() == Some(name));
        pending.entries = kept;
        removed
    };
    // Drop the callbacks outside the lock, since their captures' `Drop` is application code.
    drop(removed);
}

/// How many deferred callbacks the current unit of work would run, counting each name once, as
/// Laravel's `count(defer())`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn pending() -> usize {
    let context = Context::expect("laravel::defer::pending()");
    let Some(collection) = context.existing_local::<Collection>() else {
        return 0;
    };
    let entries = collection.take();
    let count = entries.len();
    let mut pending = collection.lock();
    let later = std::mem::replace(&mut pending.entries, entries);
    pending.entries.extend(later);
    count
}

/// Runs the current context's deferred callbacks whose condition holds, then drops the rest, as
/// Laravel's `invokeWhen`. `succeeded` says whether the work succeeded: a callback runs when it did,
/// or when the callback is marked `always`. Callbacks deferred while these run, run after them.
///
/// The framework calls this when a console command or a queued job ends.
#[doc(hidden)]
pub async fn __invoke(succeeded: bool) {
    let Some(context) = Context::current() else {
        return;
    };
    let Some(collection) = context.existing_local::<Collection>() else {
        return;
    };
    run(&context, &collection, succeeded).await;
}

async fn run(context: &Context, collection: &Collection, succeeded: bool) {
    loop {
        let entries = collection.take();
        if entries.is_empty() {
            return;
        }
        for entry in entries {
            let (callback, always) = {
                let mut state = entry.lock();
                (state.callback.take(), state.always)
            };
            let Some(callback) = callback else {
                continue;
            };
            if !(succeeded || always) {
                drop(callback);
                continue;
            }
            if let Err(error) = panic::catch(async move { callback().await }).await {
                context.report(error);
            }
        }
    }
}

/// The deferred callbacks of a job that ran in the current context's place, which the job hands
/// back to its dispatcher (on a `sync` connection) or runs once the job ends (on a worker).
#[doc(hidden)]
#[derive(Default)]
pub struct __Taken(Vec<Arc<Entry>>);

impl fmt::Debug for __Taken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("Taken").field(&self.0.len()).finish()
    }
}

/// Takes the current context's pending deferred callbacks.
#[doc(hidden)]
#[must_use]
pub fn __take() -> __Taken {
    Context::current()
        .and_then(|context| context.existing_local::<Collection>())
        .map(|collection| __Taken(collection.take()))
        .unwrap_or_default()
}

impl __Taken {
    /// Adds the callbacks to the current context's pending ones, as a `sync` job shares its
    /// dispatcher's callbacks in Laravel.
    pub fn adopt(self) {
        if self.0.is_empty() {
            return;
        }
        let Some(context) = Context::current() else {
            return;
        };
        context.local::<Collection>().lock().entries.extend(self.0);
    }

    /// Runs the callbacks in the current context, as a worker does when a job ends.
    pub async fn invoke(self, succeeded: bool) {
        if self.0.is_empty() {
            return;
        }
        let Some(context) = Context::current() else {
            return;
        };
        let collection = context.local::<Collection>();
        {
            let mut pending = collection.lock();
            let later = std::mem::replace(&mut pending.entries, self.0);
            pending.entries.extend(later);
        }
        run(&context, &collection, succeeded).await;
    }
}

/// Wraps the response's body so that, once the server is done with it, the request's deferred
/// callbacks run in a background task of the request's context. A response with a status of 400
/// or more runs only the callbacks marked `always`.
#[doc(hidden)]
#[must_use]
pub fn __after_response(response: http::Response<Body>, context: &Context) -> http::Response<Body> {
    // An empty body is never polled, so it's only worth wrapping when callbacks are waiting. A body
    // with content may defer more while it streams, so it's always wrapped.
    if response.body().is_end_stream()
        && context
            .existing_local::<Collection>()
            .is_none_or(|collection| collection.is_empty())
    {
        return response;
    }

    let succeeded = response.status().as_u16() < 400;
    let context = context.clone();
    response.map(|body| {
        Body::new(AfterResponse {
            body,
            after: Some(After { context, succeeded }),
        })
    })
}

struct After {
    context: Context,
    succeeded: bool,
}

impl After {
    fn start(self) {
        let Some(collection) = self.context.existing_local::<Collection>() else {
            return;
        };
        {
            let mut pending = collection.lock();
            if pending.entries.is_empty() {
                pending.closed = true;
                return;
            }
        }

        let Ok((runtime, work)) = crate::task::admit(&self.context, Context::committed_work, "deferred callbacks")
        else {
            let dropped = std::mem::take(&mut collection.lock().entries);
            drop(dropped);
            tracing::warn!(
                target: "laravel::defer",
                "deferred callbacks were dropped, since the application is shutting down"
            );
            return;
        };

        let succeeded = self.succeeded;
        crate::task::run_background(self.context, &runtime, work, async move {
            let context = Context::expect("deferred callbacks");
            run(&context, &collection, succeeded).await;
            collection.lock().closed = true;
            let late = std::mem::take(&mut collection.lock().entries);
            drop(late);
            Ok::<(), Error>(())
        });
    }
}

struct AfterResponse {
    body: Body,
    after: Option<After>,
}

impl HttpBody for AfterResponse {
    type Data = Bytes;
    type Error = axum_core::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut task::Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, axum_core::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Drop for AfterResponse {
    fn drop(&mut self) {
        // The server drops the body once it has sent it, or once the client went away; Laravel runs
        // `terminate` in both cases too.
        if let Some(after) = self.after.take() {
            after.start();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::context::App;

    fn context() -> Context {
        Context::new(App::empty(), None)
    }

    fn push(log: &Arc<Mutex<Vec<&'static str>>>, value: &'static str) -> Deferred {
        let log = Arc::clone(log);
        defer(move || async move {
            log.lock().unwrap().push(value);
            Ok(())
        })
    }

    #[tokio::test]
    async fn callbacks_run_in_order_keeping_the_last_of_each_name_in_its_place() {
        let log = Arc::new(Mutex::new(Vec::new()));

        context()
            .run_work({
                let log = Arc::clone(&log);
                async move {
                    let _ = push(&log, "a1").name("a");
                    let _ = push(&log, "b");
                    let _ = push(&log, "a2").name("a");
                    let _ = push(&log, "c");
                    assert_eq!(pending(), 3);
                    __invoke(true).await;
                }
            })
            .await;

        assert_eq!(*log.lock().unwrap(), ["b", "a2", "c"]);
    }

    #[tokio::test]
    async fn forget_cancels_named_callbacks_and_failure_runs_only_always() {
        let log = Arc::new(Mutex::new(Vec::new()));

        context()
            .run_work({
                let log = Arc::clone(&log);
                async move {
                    let _ = push(&log, "named").name("gone");
                    let _ = push(&log, "plain");
                    let _ = push(&log, "always").always();
                    let _ = push(&log, "not-always").always().always_if(false);
                    forget("gone");
                    assert_eq!(pending(), 3);
                    __invoke(false).await;
                    assert_eq!(pending(), 0);
                }
            })
            .await;

        assert_eq!(*log.lock().unwrap(), ["always"]);
    }

    #[tokio::test]
    async fn errors_and_panics_do_not_stop_later_callbacks_and_nested_ones_run_after() {
        let log = Arc::new(Mutex::new(Vec::new()));

        context()
            .run_work({
                let log = Arc::clone(&log);
                async move {
                    defer(|| async { Err::<(), _>(crate::error::fail("deferred failure")) });
                    defer(|| async {
                        if true {
                            panic!("deferred panic");
                        }
                        Ok(())
                    });
                    let nested = Arc::clone(&log);
                    let _ = defer(move || async move {
                        nested.lock().unwrap().push("outer");
                        let inner = Arc::clone(&nested);
                        let _ = defer(move || async move {
                            inner.lock().unwrap().push("inner");
                            Ok(())
                        });
                        Ok(())
                    });
                    __invoke(true).await;
                }
            })
            .await;

        assert_eq!(*log.lock().unwrap(), ["outer", "inner"]);
    }

    #[tokio::test]
    async fn taken_callbacks_move_to_another_context() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let job = context();
        let taken = job
            .run_work({
                let log = Arc::clone(&log);
                async move {
                    let _ = push(&log, "from-job");
                    __take()
                }
            })
            .await;

        context()
            .run_work({
                let log = Arc::clone(&log);
                async move {
                    taken.adopt();
                    let _ = push(&log, "own");
                    assert_eq!(pending(), 2);
                    __invoke(true).await;
                }
            })
            .await;

        assert_eq!(*log.lock().unwrap(), ["from-job", "own"]);
    }
}
