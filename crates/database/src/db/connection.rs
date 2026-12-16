//! Managed database connection handles.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::config::database::ConnectionConfig;
use crate::context::Internals;
use crate::{Error, Result};

use super::callbacks::Enclosing;
use super::driver::DatabaseError;
use super::pools::{Lease, Pools};
use super::query::Source;
use super::routing::RoutingState;
use super::transaction::Joined;
use super::{Driver, Entry, Query, SqlSafeStr, Transaction};

/// A handle to a managed database connection on any enabled backend.
///
/// Get one with [`db::connection`](super::connection) or
/// [`db::default_connection`](super::default_connection). Clones share the connection's reader and
/// writer pools, which open lazily on the first query that needs them.
#[derive(Clone)]
pub struct Connection {
    pub(super) entry: Arc<Entry>,
    outside_transaction: bool,
}

/// Marks the [`Connection::transaction_key`] of a handle outside the connection's transactions.
const OUTSIDE_TRANSACTION: u64 = 1 << 63;

/// The pools a connection comes from: the reader, routed by the request's state, or the writer.
#[derive(Clone, Copy, Debug)]
pub(super) enum Side<'a> {
    Reader(Option<&'a RoutingState>),
    Writer,
}

impl Connection {
    pub(super) const fn new(entry: Arc<Entry>) -> Self {
        Self {
            entry,
            outside_transaction: false,
        }
    }

    /// Return a handle whose queries don't join a transaction open on this connection.
    ///
    /// The queries run on another pooled connection, so they don't see the transaction's uncommitted
    /// rows, and the transaction's rollback doesn't undo them.
    ///
    /// A transaction that this handle begins, such as with [`transaction`](Self::transaction) or
    /// [`schema::transaction`](super::schema::transaction), is the handle's own: the handle's
    /// queries in its callback join it, and the other handles' queries don't.
    ///
    /// On writable SQLite connections, Laravel starts transactions with `BEGIN IMMEDIATE`. Writes
    /// to the same database through this handle must wait for the transaction to end and may time out.
    #[must_use]
    pub const fn outside_transaction(mut self) -> Self {
        self.outside_transaction = true;
        self
    }

    /// Return the name the connection is registered under, or `on-demand` for one from
    /// [`DatabaseManager::connect`](super::DatabaseManager::connect).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.entry.name
    }

    /// Return the database backend's name, such as `PostgreSQL`, `MySQL`, `MariaDB`, or `SQLite`.
    #[must_use]
    pub fn driver_name(&self) -> &'static str {
        self.entry.driver.name()
    }

    /// Return the connection's SQL dialect.
    #[must_use]
    pub fn driver(&self) -> Driver {
        self.entry.driver
    }

    /// The name of the database that this connection writes to, as PHP Laravel's
    /// `Connection::getDatabaseName` returns it, read from the configuration without connecting.
    ///
    /// In a test that refreshes the database, it's the test's own database. On PostgreSQL, a
    /// connection that names no database uses the one named after its user. On MySQL and MariaDB,
    /// a connection that names no database has none, and the name is `None`. On SQLite, it's the
    /// database file's path, or `:memory:` for an in-memory database.
    ///
    /// ```
    /// use laravel::config::database::{ConnectionConfig, Database};
    /// use laravel::db::DatabaseManager;
    ///
    /// # #[cfg(feature = "database-mysql")] {
    /// let db = DatabaseManager::new(&Database::default(), "/srv/app")
    ///     .connect(ConnectionConfig::new("mysql://app@localhost/shop"))?;
    /// assert_eq!(db.database_name()?.as_deref(), Some("shop"));
    /// # }
    /// # Ok::<(), laravel::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the connection's configuration doesn't parse.
    pub fn database_name(&self) -> Result<Option<String>> {
        use super::driver::options::DriverOptions;

        Ok(
            match DriverOptions::resolve(&self.writer_source(), &self.base_path(), None)? {
                #[cfg(feature = "database-postgres")]
                DriverOptions::Postgres(options) => Some(options.database.unwrap_or(options.username)),
                #[cfg(feature = "database-mysql")]
                DriverOptions::MySql { options, .. } => options.database,
                #[cfg(feature = "database-sqlite")]
                DriverOptions::Sqlite(options) if options.in_memory => Some(":memory:".to_owned()),
                #[cfg(feature = "database-sqlite")]
                DriverOptions::Sqlite(options) => Some(options.filename.display().to_string()),
            },
        )
    }

    /// Read the settings that the server applied to a session of this connection, as they are,
    /// rather than as the configuration asks for them, such as to check that the configuration
    /// reached the server.
    ///
    /// MySQL and MariaDB report the session's time zone, collation, and SQL mode, and PostgreSQL
    /// its time zone. SQLite has no session settings, so every setting is `None` and no query runs.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let settings = laravel::db::default_connection()?.session_settings().await?;
    ///
    /// assert_eq!(settings.time_zone.as_deref(), Some("+00:00"));
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn session_settings(&self) -> Result<SessionSettings> {
        let (sql, columns): (&'static str, usize) = match self.driver() {
            Driver::MySql | Driver::MariaDb => (
                "SELECT @@session.time_zone, @@session.collation_connection, @@session.sql_mode",
                3,
            ),
            Driver::Postgres => ("SELECT current_setting('TimeZone')", 1),
            Driver::Sqlite => return Ok(SessionSettings::default()),
        };
        let Some(row) = self.query(sql).select_one().await? else {
            return Ok(SessionSettings::default());
        };

        Ok(SessionSettings {
            time_zone: row.try_get(0_usize)?,
            collation: if columns > 1 { row.try_get(1_usize)? } else { None },
            sql_mode: if columns > 2 { row.try_get(2_usize)? } else { None },
        })
    }

    /// Read the server's own settings, which a session starts from unless it sets its own, such as
    /// to tell an administrator which time zone the server runs in.
    ///
    /// MySQL and MariaDB report the global time zone, `@@global.time_zone`, and the time zone of
    /// the server's system, `@@system_time_zone`. PostgreSQL reports the time zone that a session
    /// starts with and the time zone of its log. SQLite has no server, so every setting is `None`
    /// and no query runs.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let server = laravel::db::default_connection()?.server_settings().await?;
    ///
    /// if server.time_zone.as_deref() == Some("SYSTEM") {
    ///     println!("The server runs in {:?}", server.system_time_zone);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn server_settings(&self) -> Result<ServerSettings> {
        let sql = match self.driver() {
            Driver::MySql | Driver::MariaDb => "SELECT @@global.time_zone, @@system_time_zone",
            Driver::Postgres => {
                "SELECT (SELECT reset_val FROM pg_settings WHERE name = 'TimeZone'), current_setting('log_timezone')"
            }
            Driver::Sqlite => return Ok(ServerSettings::default()),
        };
        let Some(row) = self.query(sql).select_one().await? else {
            return Ok(ServerSettings::default());
        };

        Ok(ServerSettings {
            time_zone: row.try_get(0_usize)?,
            system_time_zone: row.try_get(1_usize)?,
        })
    }

    /// Return the configuration this handle was created with. A later
    /// [`add_connection`](super::DatabaseManager::add_connection) under the same name doesn't change it.
    /// The configuration may hold credentials, so don't log or serialize it.
    #[must_use]
    pub fn configuration(&self) -> &ConnectionConfig {
        &self.entry.config
    }

    /// Return the prefix that every table name gets on this connection, or an empty string
    /// without one. Set it with
    /// [`ConnectionConfig::prefix`](crate::config::database::ConnectionConfig::prefix).
    #[must_use]
    pub fn table_prefix(&self) -> &str {
        &self.entry.config.prefix
    }

    /// Where writes go: a test's own database, the writer's first URL, or the connection's source.
    pub(crate) fn writer_source(&self) -> crate::config::database::Source {
        self.entry.writer_source()
    }

    /// The application's base path, which a relative SQLite file is in.
    pub(crate) fn base_path(&self) -> std::path::PathBuf {
        self.entry.base_path.clone()
    }

    fn uses_writer(&self, state: Option<&RoutingState>, force_write: bool) -> bool {
        force_write || state.is_none_or(|state| state.uses_writer(self.entry.config.sticky))
    }

    /// Lease a writer connection for the framework's own queries and transactions, which decide
    /// whether to join an open transaction before they lease.
    pub(crate) async fn lease(&self) -> Result<Lease> {
        self.acquire_from_pools(Side::Writer).await
    }

    /// Acquire from `side`'s pools. A lost connection replaces the pools and closes the old ones,
    /// which fails every wait on them, so a closed wait moves to the new pools.
    pub(super) async fn acquire_from_pools(&self, side: Side<'_>) -> Result<Lease> {
        let pools = self.entry.pools();
        let acquired = self.acquire_in(&pools, side).await;
        let current = self.entry.pools();
        match acquired {
            Err(error)
                if !Arc::ptr_eq(&pools, &current)
                    && matches!(error.downcast_ref::<DatabaseError>(), Some(DatabaseError::PoolClosed)) =>
            {
                self.acquire_in(&current, side).await
            }
            acquired => acquired,
        }
    }

    async fn acquire_in(&self, pools: &Pools, side: Side<'_>) -> Result<Lease> {
        let config = &self.entry.config;
        let (group, endpoint, state) = match (side, &pools.reader, &pools.outside_transaction) {
            (Side::Reader(state), Some(reader), _) => (reader, config.read.as_ref(), state),
            (_, _, Some(outside)) if self.outside_transaction => (outside, config.write.as_ref(), None),
            _ => (&pools.writer, config.write.as_ref(), None),
        };
        group.acquire(&self.entry, endpoint, state).await
    }

    /// The key of the transactions this handle opens and joins: the connection's, or another for a
    /// handle outside them, which joins only the transactions that such handles open.
    pub(super) fn transaction_key(&self) -> u64 {
        if self.outside_transaction {
            self.entry.id | OUTSIDE_TRANSACTION
        } else {
            self.entry.id
        }
    }

    /// The open transaction level that this handle's queries join in the current task, if any.
    pub(super) fn joined(&self, sql: Option<&str>) -> Result<Option<Joined>> {
        match super::callbacks::enclosing(self.transaction_key()) {
            Enclosing::Outside => Ok(None),
            Enclosing::Joins(frame) => Ok(Joined::from_frame(frame)),
            Enclosing::OtherTask => {
                let query = sql.map_or_else(|| "this query".to_owned(), |sql| format!("the query `{sql}`"));
                Err(crate::error::fail(format!(
                    "database connection `{}` has a transaction open in another task, such as the one that \
                         spawned this task, and {query} can't join it from here; await the work inside the \
                         transaction instead of spawning it, spawn it after the transaction, or use \
                         `task::background` to run it outside the transaction",
                    self.entry.name
                )))
            }
        }
    }

    /// Return whether this handle's queries join a transaction open on this connection in the
    /// current task.
    ///
    /// It's `true` inside a [`transaction`](Self::transaction) closure or a
    /// [`scope`](Transaction::scope) on this connection, including in a savepoint, and `false`
    /// outside one, inside another connection's transaction, and on a handle from
    /// [`outside_transaction`](Self::outside_transaction).
    #[must_use]
    pub fn in_transaction(&self) -> bool {
        matches!(self.joined(None), Ok(Some(_)))
    }

    /// How many attempts a transaction gets, and which errors retry it. Inside a pending transaction of
    /// this connection, it runs once in a savepoint, because a deadlock aborts the whole transaction.
    pub(super) fn retry_policy(&self, attempts: u32) -> (u32, impl Fn(&Error) -> bool) {
        let attempts = if self.in_transaction() {
            attempts.min(1)
        } else {
            attempts
        };
        let driver = self.driver();
        (attempts, move |error: &Error| {
            error
                .downcast_ref::<DatabaseError>()
                .is_some_and(|error| error.is_retryable(driver))
        })
    }

    pub(super) async fn acquire_read(&self, state: Option<&RoutingState>, force_write: bool) -> Result<Lease> {
        if self.entry.pools().reader.is_some() && !self.uses_writer(state, force_write) {
            return self.acquire_from_pools(Side::Reader(state)).await;
        }
        self.lease().await
    }

    /// Begin a transaction on one writer connection, which you commit or roll back yourself.
    ///
    /// Queries on this connection that don't go through the transaction join it only while this task
    /// runs its [`scope`](Transaction::scope). Inside a transaction already open on this connection,
    /// this method begins a savepoint, which commits with the outer transaction.
    ///
    /// # Errors
    ///
    /// Returns an error when a writer connection can't be acquired, the database can't begin the
    /// transaction, or a
    /// [`before_starting_transaction`](super::DatabaseManager::before_starting_transaction) guard
    /// rejects it.
    pub async fn begin(&self) -> Result<Transaction<'static>> {
        if let Some(joined) = self.joined(None)? {
            self.entry.before_transaction(joined.pinned.depth)?;
            let frame = Arc::clone(&joined.frame);
            return Transaction::new(self.clone(), joined.pinned, Some(frame)).await;
        }
        self.entry.before_transaction(0)?;
        for attempt in 0..2 {
            let result = Transaction::new(
                self.clone(),
                super::transaction::share(self.lease().await?, self.driver()),
                None,
            )
            .await;
            match result {
                Err(error) if attempt == 0 && super::is_lost_connection(&error) => self.disconnect(),
                result => return result,
            }
        }
        unreachable!("the second begin attempt always returns")
    }

    /// Run `callback` in a transaction on this connection's writer, returning the callback's value.
    ///
    /// The transaction commits when the callback returns `Ok`, and rolls back when it returns an
    /// error. Queries on this connection that don't go through `tx` join the transaction while the
    /// callback runs. Inside a transaction already open on this connection, the callback runs in a
    /// savepoint.
    ///
    /// # Errors
    ///
    /// Returns the callback's error after rolling back. Also returns an error when the transaction
    /// can't begin, commit, or roll back, or when [`after_commit`](super::after_commit) work fails
    /// after the commit, as an [`AfterCommitError`](super::AfterCommitError).
    pub async fn transaction<T, F>(&self, callback: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction<'_>) -> Result<T>,
    {
        super::transaction::run_once(self.begin(), callback).await
    }

    /// Run `callback` in a transaction, and run it again from the start when the database cancels the
    /// transaction for a deadlock, a serialization failure, or a lock it can't get.
    ///
    /// `attempts` counts the first attempt and must be at least 1. Each failed attempt rolls back and
    /// discards its after-commit work.
    ///
    /// # Errors
    ///
    /// Returns an error when `attempts` is 0, an error doesn't retry, the last attempt fails, or a
    /// rollback fails.
    pub async fn transaction_with_attempts<T, F>(&self, attempts: u32, callback: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction<'_>) -> Result<T> + Clone,
    {
        let (attempts, retryable) = self.retry_policy(attempts);
        super::transaction::run(attempts, || self.begin(), callback, retryable).await
    }

    /// Send this connection's reads to the writer for the rest of the current request or command.
    /// Returns `self` for chaining.
    ///
    /// # Panics
    ///
    /// Panics outside an application context. Call a query's `use_write_connection` there instead.
    #[track_caller]
    pub fn use_write_connection_when_reading(&self, value: bool) -> &Self {
        let state = crate::context::Context::expect("db::Connection::use_write_connection_when_reading")
            .database_routing(self.entry.id);
        state.force_write.store(value, Ordering::Release);
        self
    }

    /// Return whether a write on this connection has run in the current request or command, which
    /// sends later reads to the writer when the connection is `sticky`. Returns `false` outside an
    /// application context.
    #[must_use]
    pub fn has_modified_records(&self) -> bool {
        self.entry
            .routing()
            .is_some_and(|state| state.modified.load(Ordering::Acquire))
    }

    /// Set whether the current request or command has written to this connection.
    ///
    /// # Panics
    ///
    /// Panics outside an application context.
    #[track_caller]
    pub fn set_record_modification_state(&self, value: bool) {
        let state = crate::context::Context::expect("db::Connection::set_record_modification_state")
            .database_routing(self.entry.id);
        state.modified.store(value, Ordering::Release);
    }

    /// Close the connection's reader and writer pools.
    ///
    /// Every handle opens new pools on its next query, and connections already checked out, such as
    /// an open transaction's, may finish. Read routing state doesn't change.
    pub fn disconnect(&self) {
        self.entry.disconnect();
    }

    /// Close the connection's pools and wait until their checked-out connections are returned.
    ///
    /// Afterward, queries through every handle fail until a call to [`disconnect`](Self::disconnect)
    /// lets them open new pools.
    pub async fn close(&self) {
        self.entry.pools().close().await;
    }

    /// Start a raw SQL query with the backend's own placeholders, `$1` on PostgreSQL and `?` on MySQL
    /// and SQLite. Bind a value for each with [`Query::bind`].
    ///
    /// The method that runs the query decides whether it reads from a replica or the writer. Wrap SQL
    /// built at run time in [`AssertSqlSafe`](super::AssertSqlSafe), and never build it from user
    /// input. Prefer [`db::query!`](super::query!), which writes the placeholders for you.
    #[track_caller]
    pub fn query(&self, sql: impl SqlSafeStr) -> Query<'static> {
        Query::new(Source::Connection(self.clone()), sql)
    }

    /// Return the writer's version string, such as `8.4.3` on MySQL. Each call runs a query.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails, or the server returns no version.
    pub async fn server_version(&self) -> Result<String> {
        let sql = match self.driver() {
            Driver::Sqlite => "SELECT sqlite_version()",
            Driver::Postgres | Driver::MySql | Driver::MariaDb => "SELECT version()",
        };
        self.query(sql)
            .use_write_connection()
            .scalar::<String>()
            .await?
            .ok_or_else(|| crate::error::fail("database server returned no version"))
    }

    /// Begin a transaction on its own writer connection with foreign key checks off. Returns the
    /// checks to restore once the transaction ends, or `None` when they were off. Inside a pending
    /// transaction of this connection, checks can't change, so this begins a savepoint and returns
    /// `None`.
    #[cfg(any(feature = "database-mysql", feature = "database-sqlite"))]
    pub(super) async fn begin_without_foreign_keys(
        &self,
    ) -> Result<(Transaction<'static>, Option<super::transaction::ForeignKeysOff>)> {
        if self.joined(None)?.is_some() {
            return Ok((self.begin().await?, None));
        }
        self.entry.before_transaction(0)?;
        let pinned = super::transaction::share(self.lease().await?, self.driver());
        let off = super::transaction::ForeignKeysOff::turn_off(&pinned, self.driver()).await?;
        let tx = Transaction::new(self.clone(), pinned, None).await?;
        Ok((tx, off))
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("name", &self.entry.name)
            .field("driver", &self.entry.driver)
            .finish()
    }
}

/// A database server's own settings, from [`Connection::server_settings`]. A setting that the
/// database doesn't have is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerSettings {
    /// The time zone that sessions start with, such as `SYSTEM` or `+09:00` on MySQL and MariaDB,
    /// or `Asia/Seoul` on PostgreSQL.
    pub time_zone: Option<String>,
    /// The time zone of the server's system on MySQL and MariaDB, such as `KST` or `UTC`, or of
    /// its log on PostgreSQL.
    pub system_time_zone: Option<String>,
}

/// The settings that a database server applied to a session, from
/// [`Connection::session_settings`]. A setting that the database doesn't have is `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionSettings {
    /// The session's time zone, such as `+00:00` or `SYSTEM` on MySQL and MariaDB, or `UTC` on
    /// PostgreSQL.
    pub time_zone: Option<String>,
    /// The collation of the connection's character set on MySQL and MariaDB, such as
    /// `utf8mb4_unicode_ci`.
    pub collation: Option<String>,
    /// The SQL mode on MySQL and MariaDB, as a comma-separated list such as
    /// `STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION`.
    pub sql_mode: Option<String>,
}
