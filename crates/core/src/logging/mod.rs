//! `laravel::logging`, which the `laravel-rust` package documents: named log channels, each a
//! [`Logger`] with its own processors and handlers.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::str::FromStr;
use std::sync::{Arc, PoisonError, RwLock};

use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use crate::Result;
use crate::config::UnknownValue;
use crate::config::logging::{Logging, NamedChannel};
use crate::container::{Container, Inject, LazyDriver};
use crate::context::{Context, Internals};
use crate::time::Timestamp;

/// The driver of a channel that writes its records to the application's log.
pub const STACK: &str = "stack";

/// The driver of a channel that drops its records.
pub const NULL: &str = "null";

/// How serious a record is, from `Debug` to `Emergency`, as PHP Laravel's log levels are.
///
/// ```
/// use laravel::logging::Level;
///
/// assert!(Level::Error > Level::Warning);
/// assert_eq!("notice".parse::<Level>()?, Level::Notice);
/// assert_eq!(Level::Critical.as_str(), "critical");
/// # Ok::<(), laravel::config::UnknownValue>(())
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// Detailed information for debugging.
    #[default]
    Debug,
    /// Something of interest that happened, such as a user logging in.
    Info,
    /// Something normal but significant.
    Notice,
    /// Something exceptional that isn't an error.
    Warning,
    /// An error that doesn't need immediate action.
    Error,
    /// A critical condition, such as a component that's unavailable.
    Critical,
    /// Something that needs action immediately.
    Alert,
    /// The system is unusable.
    Emergency,
}

impl Level {
    /// The level's name in lowercase, such as `warning`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Notice => "notice",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Critical => "critical",
            Self::Alert => "alert",
            Self::Emergency => "emergency",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Level {
    type Err = UnknownValue;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "debug" => Ok(Self::Debug),
            "info" => Ok(Self::Info),
            "notice" => Ok(Self::Notice),
            "warning" | "warn" => Ok(Self::Warning),
            "error" => Ok(Self::Error),
            "critical" => Ok(Self::Critical),
            "alert" => Ok(Self::Alert),
            "emergency" => Ok(Self::Emergency),
            _ => Err(UnknownValue::new(value, "a log level, such as `info` or `warning`")),
        }
    }
}

/// One record of a channel: what a [`Logger`] hands its processors and handlers.
///
/// The context holds the record's structured values. A value that isn't JSON, such as a model
/// that a handler stores, travels in the record's [extensions](Self::extensions).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Record {
    /// The name of the channel the record was written to.
    pub channel: String,
    /// How serious the record is.
    pub level: Level,
    /// The record's message.
    pub message: String,
    /// The record's structured values.
    pub context: Map<String, Value>,
    /// When the record was written.
    pub time: Timestamp,
    extensions: http::Extensions,
}

impl Record {
    /// A record written now.
    pub fn new(
        channel: impl Into<String>,
        level: Level,
        message: impl Into<String>,
        context: impl IntoContext,
    ) -> Self {
        Self {
            channel: channel.into(),
            level,
            message: message.into(),
            context: context.into_context(),
            time: crate::clock::now_or_system().timestamp(),
            extensions: http::Extensions::new(),
        }
    }

    /// The typed values that travel with the record, for a processor or a handler to read.
    #[must_use]
    pub const fn extensions(&self) -> &http::Extensions {
        &self.extensions
    }

    /// The typed values that travel with the record, to add one.
    pub const fn extensions_mut(&mut self) -> &mut http::Extensions {
        &mut self.extensions
    }
}

/// A record's context: a JSON object, a `serde_json::Value` that is one, or `()` for none. A value
/// that isn't an object becomes the context's `value`.
pub trait IntoContext {
    /// Converts the value into a record's context.
    fn into_context(self) -> Map<String, Value>;
}

impl IntoContext for Map<String, Value> {
    fn into_context(self) -> Map<String, Value> {
        self
    }
}

impl IntoContext for () {
    fn into_context(self) -> Map<String, Value> {
        Map::new()
    }
}

impl IntoContext for Value {
    fn into_context(self) -> Map<String, Value> {
        match self {
            Self::Object(context) => context,
            Self::Null => Map::new(),
            value => Map::from_iter([("value".to_owned(), value)]),
        }
    }
}

/// Changes a record before the handlers see it, such as by adding the request's user to its
/// context, as a Monolog processor does. A function that takes and returns a [`Record`] is a
/// processor.
pub trait Processor: Send + Sync + 'static {
    /// Returns the record to hand on.
    fn process(&self, record: Record) -> Record;
}

impl<F: Fn(Record) -> Record + Send + Sync + 'static> Processor for F {
    fn process(&self, record: Record) -> Record {
        self(record)
    }
}

/// Writes a channel's records somewhere, such as to a database table, as a Monolog handler does.
/// Handling is asynchronous, so a handler may await the write.
///
/// ```
/// use std::sync::Mutex;
///
/// use laravel::logging::{Handler, Record};
///
/// #[derive(Default)]
/// struct Remember(Mutex<Vec<String>>);
///
/// impl Handler for Remember {
///     async fn handle(&self, record: &Record) -> laravel::Result<bool> {
///         self.0.lock().unwrap().push(record.message.clone());
///
///         Ok(false)
///     }
/// }
/// ```
pub trait Handler: Send + Sync + 'static {
    /// Whether the handler wants records of this level. The default is every level.
    fn handles(&self, level: Level) -> bool {
        let _ = level;
        true
    }

    /// Handles a record. Returns `true` to keep the record from the handlers after this one, or
    /// `false` to let it go on to them.
    ///
    /// # Errors
    ///
    /// Fails when the record can't be written. The logger returns the error to the code that
    /// wrote the record, and the handlers after this one don't see the record.
    fn handle(&self, record: &Record) -> impl Future<Output = Result<bool>> + Send;
}

trait ErasedHandler: Send + Sync + 'static {
    fn handles(&self, level: Level) -> bool;

    fn handle<'a>(&'a self, record: &'a Record) -> BoxFuture<'a, Result<bool>>;
}

impl<H: Handler> ErasedHandler for H {
    fn handles(&self, level: Level) -> bool {
        Handler::handles(self, level)
    }

    fn handle<'a>(&'a self, record: &'a Record) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Handler::handle(self, record))
    }
}

/// A channel's logger: its [processors](Processor) change each record, and its
/// [handlers](Handler) write it.
///
/// ```
/// use laravel::logging::{Level, Logger, Record};
///
/// # struct WriteToAuditTable;
/// # impl laravel::logging::Handler for WriteToAuditTable {
/// #     async fn handle(&self, _: &Record) -> laravel::Result<bool> { Ok(false) }
/// # }
/// let mut audit = Logger::new("audit").level(Level::Info);
/// audit.push_handler(WriteToAuditTable);
/// audit.push_processor(|mut record: Record| {
///     record.context.insert("source".into(), "web".into());
///     record
/// });
///
/// # async fn example(audit: Logger) -> laravel::Result<()> {
/// audit.info("user.login", serde_json::json!({ "user_id": 7 })).await?;
/// # Ok(()) }
/// ```
///
/// As in Monolog, the processor pushed last runs first, and the handler pushed last receives each
/// record first. Writing a record awaits its handlers in turn, so the code that writes it learns
/// of a handler's error.
#[derive(Clone)]
pub struct Logger {
    name: Arc<str>,
    level: Level,
    processors: Vec<Arc<dyn Processor>>,
    handlers: Vec<Arc<dyn ErasedHandler>>,
}

impl fmt::Debug for Logger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Logger")
            .field("name", &self.name)
            .field("level", &self.level)
            .field("processors", &self.processors.len())
            .field("handlers", &self.handlers.len())
            .finish()
    }
}

impl Logger {
    /// A logger for the channel `name`, without processors or handlers, which writes every level.
    pub fn new(name: impl AsRef<str>) -> Self {
        Self {
            name: Arc::from(name.as_ref()),
            level: Level::Debug,
            processors: Vec::new(),
            handlers: Vec::new(),
        }
    }

    /// The channel's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Drops the records below `level`, before any processor runs.
    #[must_use]
    pub const fn level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }

    /// The lowest level the logger writes.
    #[must_use]
    pub const fn minimum_level(&self) -> Level {
        self.level
    }

    /// Adds a processor, which runs before the processors added earlier.
    pub fn push_processor(&mut self, processor: impl Processor) -> &mut Self {
        self.processors.insert(0, Arc::new(processor));
        self
    }

    /// Adds a handler, which receives each record before the handlers added earlier.
    pub fn push_handler(&mut self, handler: impl Handler) -> &mut Self {
        self.handlers.insert(0, Arc::new(handler));
        self
    }

    /// How many handlers the logger has.
    #[must_use]
    pub fn handler_count(&self) -> usize {
        self.handlers.len()
    }

    /// Writes a record of `level` with a message and a context.
    ///
    /// # Errors
    ///
    /// Fails with the error of the first handler that can't write the record.
    pub async fn log(&self, level: Level, message: impl Into<String>, context: impl IntoContext) -> Result<()> {
        if level < self.level || self.handlers.is_empty() {
            return Ok(());
        }

        self.write(Record::new(&*self.name, level, message, context)).await
    }

    /// Writes a record you built yourself, such as one with [extensions](Record::extensions_mut).
    /// The record keeps its own channel name.
    ///
    /// # Errors
    ///
    /// Fails with the error of the first handler that can't write the record.
    pub async fn write(&self, mut record: Record) -> Result<()> {
        if record.level < self.level || self.handlers.is_empty() {
            return Ok(());
        }
        for processor in &self.processors {
            record = processor.process(record);
        }
        for handler in &self.handlers {
            if handler.handles(record.level) && handler.handle(&record).await? {
                break;
            }
        }

        Ok(())
    }
}

macro_rules! levels {
    ($($method:ident => $level:ident),+ $(,)?) => {
        impl Logger {
            $(
                #[doc = concat!("Writes a record of the `", stringify!($method), "` level.")]
                ///
                /// # Errors
                ///
                /// Fails as [`log`](Self::log) does.
                pub async fn $method(&self, message: impl Into<String>, context: impl IntoContext) -> Result<()> {
                    self.log(Level::$level, message, context).await
                }
            )+
        }
    };
}

levels! {
    debug => Debug,
    info => Info,
    notice => Notice,
    warning => Warning,
    error => Error,
    critical => Critical,
    alert => Alert,
    emergency => Emergency,
}

/// The target of the lines that a `stack` channel writes to the application's log.
const TARGET: &str = "laravel::logging";

/// Writes each record to the application's log, as a line on the `laravel::logging` target with
/// the channel's name and the record's context as JSON.
struct WriteToLog;

impl Handler for WriteToLog {
    async fn handle(&self, record: &Record) -> Result<bool> {
        let (channel, message) = (record.channel.as_str(), record.message.as_str());
        let context = Value::Object(record.context.clone()).to_string();
        let level = record.level.as_str();
        match record.level {
            Level::Debug => tracing::debug!(target: TARGET, %channel, %context, "{message}"),
            Level::Info | Level::Notice => tracing::info!(target: TARGET, %channel, level, %context, "{message}"),
            Level::Warning => tracing::warn!(target: TARGET, %channel, %context, "{message}"),
            _ => tracing::error!(target: TARGET, %channel, level, %context, "{message}"),
        }

        Ok(false)
    }
}

type Factory = Arc<dyn Fn(Container, ChannelDefinition) -> BoxFuture<'static, Result<Arc<Logger>>> + Send + Sync>;

/// Log channel drivers, registered before the application boots.
///
/// A channel that the [`logging`](crate::config::logging::Logging::add_channel) configuration
/// defines with [`NamedChannel::custom`] names its driver. The first
/// [`channel`](crate::logging::channel) call for it runs the driver's factory, which returns the
/// channel's [`Logger`], as the `via` class of a `custom` channel does in PHP Laravel.
///
/// ```
/// use laravel::Application;
/// use laravel::config::logging::NamedChannel;
/// use laravel::logging::{Handler, Logger, Record};
///
/// struct WriteToAuditTable;
///
/// impl Handler for WriteToAuditTable {
///     async fn handle(&self, record: &Record) -> laravel::Result<bool> {
///         // INSERT INTO audit_log ...
///         # let _ = record;
///         Ok(false)
///     }
/// }
///
/// Application::configure()
///     .with_config(|config, _| {
///         config.logging.add_channel("audit", NamedChannel::custom("audit-table"));
///     })
///     .with_services(|app| {
///         app.log_channels().extend("audit-table", async |_app, channel| {
///             let mut logger = Logger::new(channel.name());
///             logger.push_handler(WriteToAuditTable);
///             Ok(logger)
///         });
///     });
/// ```
///
/// A channel that the configuration doesn't define still resolves when a driver is registered
/// under the channel's own name.
#[derive(Default)]
pub struct Channels {
    factories: HashMap<String, Factory>,
}

impl fmt::Debug for Channels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<_> = self.factories.keys().collect();
        names.sort();
        f.debug_struct("Channels").field("drivers", &names).finish()
    }
}

impl Channels {
    /// Register a logger factory under a case-insensitive driver name.
    ///
    /// The factory receives the container, with the final configuration, and the definition of
    /// the channel that needs a logger. It runs on the channel's first use. When it fails, that
    /// use fails, and the next one calls the factory again.
    pub fn extend<F, Fut>(&mut self, driver: &str, factory: F) -> &mut Self
    where
        F: Fn(Container, ChannelDefinition) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Logger>> + Send + 'static,
    {
        self.factories.insert(
            driver.to_ascii_lowercase(),
            Arc::new(move |app, definition| {
                let minimum = definition.config.level;
                let logger = factory(app, definition);
                Box::pin(async move {
                    let logger = logger.await?;
                    // The channel's configured level is a floor under the logger's own...
                    let level = logger.minimum_level().max(minimum);

                    Ok(Arc::new(logger.level(level)))
                })
            }),
        );
        self
    }
}

/// The name and configuration of the channel that a driver's factory creates a logger for.
#[derive(Debug, Clone)]
pub struct ChannelDefinition {
    name: String,
    config: NamedChannel,
}

impl ChannelDefinition {
    /// The channel's name, as the code that writes to it names it.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The channel's configuration.
    #[must_use]
    pub const fn config(&self) -> &NamedChannel {
        &self.config
    }
}

/// The application's named log channels. Get it from [`manager`], or use [`channel`].
pub struct LogManager {
    defined: BTreeMap<String, NamedChannel>,
    factories: HashMap<String, Factory>,
    services: Container,
    /// The loggers that have been created, or that [`set`](Self::set) put in place.
    loggers: RwLock<HashMap<String, Arc<Logger>>>,
    lazy: RwLock<HashMap<String, Arc<LazyChannel>>>,
}

type LazyChannel = LazyDriver<ChannelDefinition, Arc<Logger>>;

impl fmt::Debug for LogManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogManager")
            .field("channels", &self.defined.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl LogManager {
    /// The manager of the channels that `config` defines, with the drivers the application
    /// registered. Only the framework calls this function.
    #[doc(hidden)]
    pub fn new(config: &Logging, channels: Channels, services: &Container) -> Self {
        Self {
            defined: config.named.clone(),
            factories: channels.factories,
            services: services.clone(),
            loggers: RwLock::default(),
            lazy: RwLock::default(),
        }
    }

    /// The names of the channels the configuration defines, in order.
    pub fn channels(&self) -> impl Iterator<Item = &str> {
        self.defined.keys().map(String::as_str)
    }

    /// The logger of the channel `name`, which the first call creates and later calls share.
    ///
    /// # Errors
    ///
    /// Fails when the configuration doesn't define the channel and no driver has its name, when
    /// the channel's driver isn't registered, or when the driver's factory fails.
    pub async fn channel(&self, name: &str) -> Result<Arc<Logger>> {
        if let Some(logger) = read(&self.loggers).get(name) {
            return Ok(Arc::clone(logger));
        }

        let config = match self.defined.get(name) {
            Some(config) => config.clone(),
            None if self.factories.contains_key(&name.to_ascii_lowercase()) => NamedChannel::custom(name),
            None => {
                return Err(crate::error::fail(format!(
                    "log channel `{name}` isn't defined: add it with `config.logging.add_channel`"
                )));
            }
        };
        let logger = match config.driver.to_ascii_lowercase().as_str() {
            STACK => {
                let mut logger = Logger::new(name).level(config.level);
                logger.push_handler(WriteToLog);
                Arc::new(logger)
            }
            NULL => Arc::new(Logger::new(name)),
            driver => {
                let Some(factory) = self.factories.get(driver) else {
                    return Err(crate::error::fail(format!(
                        "log channel `{name}` uses driver `{}`, which isn't registered",
                        config.driver
                    )));
                };
                let lazy = self.lazy(name, config, factory);
                lazy.get().await?
            }
        };

        Ok(Arc::clone(
            self.loggers
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(name.to_owned())
                .or_insert(logger),
        ))
    }

    /// Puts `logger` in place of the channel `name` from now on, such as a logger that records
    /// what a test writes. The channel doesn't have to be defined.
    pub fn set(&self, name: &str, logger: Logger) {
        self.loggers
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), Arc::new(logger));
    }

    /// Forgets the logger of the channel `name`, so its next use creates it again from the
    /// configuration and its driver.
    pub fn forget(&self, name: &str) {
        self.loggers
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
        self.lazy.write().unwrap_or_else(PoisonError::into_inner).remove(name);
    }

    /// The channel's lazily created logger, which concurrent first uses share.
    fn lazy(&self, name: &str, config: NamedChannel, factory: &Factory) -> Arc<LazyChannel> {
        if let Some(lazy) = read(&self.lazy).get(name) {
            return Arc::clone(lazy);
        }

        let definition = ChannelDefinition {
            name: name.to_owned(),
            config,
        };
        Arc::clone(
            self.lazy
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(name.to_owned())
                .or_insert_with(|| {
                    Arc::new(LazyDriver::new(
                        format!("log channel `{name}`"),
                        definition,
                        Arc::clone(factory),
                        self.services.clone(),
                    ))
                }),
        )
    }

    fn of(context: &Context) -> Inject<Self> {
        Inject::from(
            context
                .services()
                .built()
                .expect("the application registers its log manager as an instance"),
        )
    }
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// The application's [`LogManager`], to list its channels or replace one.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
#[must_use]
#[track_caller]
pub fn manager() -> Inject<LogManager> {
    LogManager::of(&Context::expect("laravel::logging::manager()"))
}

/// The logger of the named channel, as PHP Laravel's `Log::channel(..)` returns it.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// laravel::logging::channel("audit")
///     .await?
///     .info("order.refunded", serde_json::json!({ "order_id": 42 }))
///     .await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails as [`LogManager::channel`] does.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
#[track_caller]
pub fn channel(name: &str) -> impl Future<Output = Result<Arc<Logger>>> + Send + use<> {
    let manager = manager();
    let name = name.to_owned();

    async move { manager.channel(&name).await }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    #[derive(Clone, Default)]
    struct Remember(Arc<Mutex<Vec<String>>>);

    impl Remember {
        fn taken(&self) -> Vec<String> {
            std::mem::take(&mut self.0.lock().unwrap())
        }
    }

    struct Write {
        to: Remember,
        label: &'static str,
        from: Level,
        stops: bool,
    }

    impl Handler for Write {
        fn handles(&self, level: Level) -> bool {
            level >= self.from
        }

        async fn handle(&self, record: &Record) -> Result<bool> {
            self.to.0.lock().unwrap().push(format!(
                "{} {} {} {} {}",
                self.label,
                record.channel,
                record.level,
                record.message,
                Value::Object(record.context.clone())
            ));

            Ok(self.stops)
        }
    }

    fn write(to: &Remember, label: &'static str, from: Level, stops: bool) -> Write {
        Write {
            to: to.clone(),
            label,
            from,
            stops,
        }
    }

    #[tokio::test]
    async fn the_handler_pushed_last_sees_a_record_first_and_may_keep_it() {
        let seen = Remember::default();
        let mut logger = Logger::new("audit");
        logger.push_handler(write(&seen, "first", Level::Debug, false));
        logger.push_handler(write(&seen, "errors", Level::Error, true));

        logger.info("saved", json!({ "id": 1 })).await.unwrap();
        logger.error("failed", ()).await.unwrap();

        assert_eq!(
            seen.taken(),
            [r#"first audit info saved {"id":1}"#, "errors audit error failed {}"]
        );
    }

    #[tokio::test]
    async fn processors_run_last_pushed_first_and_the_level_drops_lower_records() {
        let seen = Remember::default();
        let mut logger = Logger::new("audit").level(Level::Notice);
        logger.push_handler(write(&seen, "all", Level::Debug, false));
        logger.push_processor(|mut record: Record| {
            record.message.push_str(" then-first-pushed");
            record
        });
        logger.push_processor(|mut record: Record| {
            record.message.push_str(" last-pushed");
            record.context.insert("by".into(), json!("processor"));
            record
        });

        logger.info("dropped", ()).await.unwrap();
        logger.warning("kept", json!("a value")).await.unwrap();

        assert_eq!(
            seen.taken(),
            [r#"all audit warning kept last-pushed then-first-pushed {"value":"a value","by":"processor"}"#]
        );
    }

    #[tokio::test]
    async fn a_handlers_error_reaches_the_writer_and_stops_the_record() {
        struct Fails;

        impl Handler for Fails {
            async fn handle(&self, _: &Record) -> Result<bool> {
                Err(crate::error::fail("the table is gone"))
            }
        }

        let seen = Remember::default();
        let mut logger = Logger::new("audit");
        logger.push_handler(write(&seen, "after", Level::Debug, false));
        logger.push_handler(Fails);

        let error = logger.alert("lost", ()).await.unwrap_err();

        assert!(error.to_string().contains("the table is gone"));
        assert!(seen.taken().is_empty());
    }

    #[tokio::test]
    async fn a_record_carries_typed_values_beside_its_context() {
        #[derive(Clone, PartialEq, Debug)]
        struct Subject(u64);

        struct ReadSubject(Remember);

        impl Handler for ReadSubject {
            async fn handle(&self, record: &Record) -> Result<bool> {
                let subject = record.extensions().get::<Subject>().cloned();
                self.0.0.lock().unwrap().push(format!("{subject:?}"));

                Ok(false)
            }
        }

        let seen = Remember::default();
        let mut logger = Logger::new("audit");
        logger.push_handler(ReadSubject(seen.clone()));

        let mut record = Record::new("audit", Level::Info, "viewed", ());
        record.extensions_mut().insert(Subject(42));
        logger.write(record).await.unwrap();

        assert_eq!(seen.taken(), ["Some(Subject(42))"]);
    }

    #[test]
    fn levels_order_and_parse_as_laravels_do() {
        let levels = [
            "debug",
            "info",
            "notice",
            "warning",
            "error",
            "critical",
            "alert",
            "emergency",
        ];
        let parsed: Vec<Level> = levels.iter().map(|level| level.parse().unwrap()).collect();

        assert!(parsed.is_sorted());
        assert_eq!(parsed.iter().map(|level| level.as_str()).collect::<Vec<_>>(), levels);
        assert_eq!("WARN".parse::<Level>(), Ok(Level::Warning));
        assert!("loud".parse::<Level>().is_err());
    }
}
