//! Capturing the log lines that an application writes during a test.

use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context as LayerContext, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};

use crate::context::{Context, Internals as _};
use crate::foundation::Application;

/// One log line that an application wrote while a test [captured its logs](Application::capture_logs).
#[derive(Clone, Debug, PartialEq)]
pub struct LogRecord {
    /// The line's level, such as [`Level::WARN`].
    pub level: Level,
    /// Where the line was written: the module path of the `tracing` macro, unless the macro names
    /// another target.
    pub target: String,
    /// The line's message.
    pub message: String,
    /// The line's structured fields, such as `post.id` of `tracing::info!(post.id = 42, "Post published")`.
    pub fields: Map<String, Value>,
    /// The fields of the spans the line was written in, such as the request's `method` and `path`.
    /// An inner span's field replaces an outer span's field of the same name.
    pub context: Map<String, Value>,
}

impl LogRecord {
    /// The value of one of the line's structured fields, or of a field of the spans the line was
    /// written in when the line has no such field.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields.get(name).or_else(|| self.context.get(name))
    }
}

/// The log lines of one application, kept as a service of that application so the lines of
/// another application in the same test stay apart.
#[derive(Default)]
struct Recorder(Mutex<Vec<LogRecord>>);

impl Recorder {
    fn records(&self) -> std::sync::MutexGuard<'_, Vec<LogRecord>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The log lines that an application writes while this handle lives, which
/// [`Application::capture_logs`] returns.
///
/// ```
/// use laravel::Application;
/// use laravel::testing::Level;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> laravel::Result<()> {
/// let app = Application::configure().create();
/// let logs = app.capture_logs();
///
/// app.scope(async || {
///     tracing::warn!(attempts = 3, "The mail provider is slow");
///     Ok::<_, laravel::Error>(())
/// })
/// .await?;
///
/// logs.assert_logged(Level::WARN, "The mail provider is slow");
/// logs.assert_logged_where(|line| line.field("attempts") == Some(&3.into()));
/// logs.assert_not_logged(Level::ERROR, "The mail provider");
/// # Ok(()) }
/// ```
#[must_use = "the logs are captured while this handle lives"]
pub struct CapturedLogs {
    recorder: Arc<Recorder>,
    _subscriber: tracing::subscriber::DefaultGuard,
}

impl fmt::Debug for CapturedLogs {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CapturedLogs")
            .field("records", &*self.recorder.records())
            .finish_non_exhaustive()
    }
}

impl CapturedLogs {
    /// The captured lines, oldest first.
    #[must_use]
    pub fn records(&self) -> Vec<LogRecord> {
        self.recorder.records().clone()
    }

    /// The first captured line whose message starts with `message`.
    #[must_use]
    pub fn find(&self, message: &str) -> Option<LogRecord> {
        self.recorder
            .records()
            .iter()
            .find(|line| line.message.starts_with(message))
            .cloned()
    }

    /// Forget the lines captured so far.
    pub fn clear(&self) -> &Self {
        self.recorder.records().clear();
        self
    }

    /// Assert that the application wrote a line at `level` whose message starts with `message`.
    ///
    /// # Panics
    ///
    /// Panics when no such line was captured. The message lists the captured lines.
    #[track_caller]
    pub fn assert_logged(&self, level: Level, message: &str) -> &Self {
        let records = self.recorder.records();
        assert!(
            records
                .iter()
                .any(|line| line.level == level && line.message.starts_with(message)),
            "no {level} line says `{message}`: {:#?}",
            *records
        );
        drop(records);
        self
    }

    /// Assert that the application wrote a line that `matches` accepts.
    ///
    /// # Panics
    ///
    /// Panics when `matches` accepts none of the captured lines. The message lists them.
    #[track_caller]
    pub fn assert_logged_where(&self, matches: impl Fn(&LogRecord) -> bool) -> &Self {
        let records = self.recorder.records();
        assert!(records.iter().any(matches), "no captured line matches: {:#?}", *records);
        drop(records);
        self
    }

    /// Assert that the application wrote no line at `level` whose message starts with `message`.
    ///
    /// # Panics
    ///
    /// Panics when such a line was captured.
    #[track_caller]
    pub fn assert_not_logged(&self, level: Level, message: &str) -> &Self {
        let records = self.recorder.records();
        let found = records
            .iter()
            .find(|line| line.level == level && line.message.starts_with(message));
        assert!(found.is_none(), "a {level} line says `{message}`: {found:#?}");
        drop(records);
        self
    }

    /// Assert that the application wrote no line at `level` or a more severe level.
    ///
    /// # Panics
    ///
    /// Panics when such a line was captured. The message lists those lines.
    #[track_caller]
    pub fn assert_nothing_logged_at(&self, level: Level) -> &Self {
        let records = self.recorder.records();
        let found: Vec<&LogRecord> = records.iter().filter(|line| line.level <= level).collect();
        assert!(found.is_empty(), "lines were logged at {level} or above: {found:#?}");
        drop(records);
        self
    }
}

impl Application {
    /// Capture the log lines written inside this application, until the returned handle drops.
    ///
    /// A line belongs to the application whose request, command, job, or
    /// [`scope`](Application::scope) wrote it, so two applications in one test capture their own
    /// lines. The capture replaces the test thread's `tracing` subscriber, so it sees every level,
    /// whatever `LOG_LEVEL` says, and the lines written on that thread. A
    /// [`#[laravel::test]`](crate::test) and a `#[tokio::test]` run the application on the test
    /// thread.
    ///
    /// ```
    /// use laravel::Application;
    /// use laravel::routing::Router;
    /// use laravel::testing::{Level, MakesHttpRequests};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let app = Application::configure()
    ///     .with_routing(|routing, _| {
    ///         routing.routes(|route: &mut Router| {
    ///             route.get("/posts/{post}", || async {
    ///                 tracing::info!(post.id = 42, "Post viewed");
    ///                 "viewed"
    ///             });
    ///         });
    ///     })
    ///     .create();
    /// let logs = app.capture_logs();
    ///
    /// app.get("/posts/42").await.assert_ok();
    ///
    /// logs.assert_logged(Level::INFO, "Post viewed");
    /// let line = logs.find("Post viewed").unwrap();
    /// assert_eq!(line.field("post.id"), Some(&42.into()));
    /// assert_eq!(line.field("path"), Some(&"/posts/42".into()));
    /// # }
    /// ```
    pub fn capture_logs(&self) -> CapturedLogs {
        // With one live thread-local subscriber, tracing decides whether a line is enabled on
        // whichever thread reaches it first, so a thread without the capture would cache the line
        // as disabled. A second subscriber, registered for the whole run, prevents that caching.
        static REGISTERED: LazyLock<tracing::Dispatch> = LazyLock::new(|| {
            let dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
            drop(tracing::dispatcher::set_default(&dispatch));
            dispatch
        });
        LazyLock::force(&REGISTERED);

        let recorder = Arc::new(Recorder::default());
        self.services().insert(Arc::clone(&recorder));

        CapturedLogs {
            recorder,
            _subscriber: tracing::subscriber::set_default(Registry::default().with(Capture)),
        }
    }
}

/// Gives each line to the recorder of the application that the line was written in.
struct Capture;

/// The fields of a span, kept with the span so the lines written in it can carry them.
struct SpanFields(Map<String, Value>);

impl<S> Layer<S> for Capture
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: LayerContext<'_, S>) {
        let mut fields = Fields::default();
        attributes.record(&mut fields);
        if let Some(span) = context.span(id) {
            span.extensions_mut().insert(SpanFields(fields.values));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, context: LayerContext<'_, S>) {
        let Some(span) = context.span(id) else {
            return;
        };
        let mut fields = Fields::default();
        values.record(&mut fields);
        let mut extensions = span.extensions_mut();
        match extensions.get_mut::<SpanFields>() {
            Some(recorded) => recorded.0.extend(fields.values),
            None => extensions.insert(SpanFields(fields.values)),
        }
    }

    fn on_event(&self, event: &Event<'_>, context: LayerContext<'_, S>) {
        let Some(Some(recorder)) = Context::with_current(|current| current.services().built::<Recorder>()) else {
            return;
        };
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut spans = Map::new();
        for span in context
            .event_scope(event)
            .into_iter()
            .flat_map(|scope| scope.from_root())
        {
            if let Some(recorded) = span.extensions().get::<SpanFields>() {
                spans.extend(recorded.0.clone());
            }
        }
        let message = match fields.values.remove("message") {
            Some(Value::String(message)) => message,
            Some(other) => other.to_string(),
            None => String::new(),
        };
        recorder.records().push(LogRecord {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            message,
            fields: fields.values,
            context: spans,
        });
    }
}

/// Collects fields as JSON values: numbers, booleans, and strings as they are, and a field
/// written with `%` or `?` as its text.
#[derive(Default)]
struct Fields {
    values: Map<String, Value>,
}

impl Fields {
    fn set(&mut self, field: &Field, value: impl Into<Value>) {
        self.values.insert(field.name().to_owned(), value.into());
    }
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.set(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.set(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.set(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.set(field, value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.set(field, value);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.set(field, value);
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.set(field, value.to_string());
    }
}
