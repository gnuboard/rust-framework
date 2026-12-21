//! Create, change, and inspect tables without writing SQL for each database.
//!
//! Each database writes `CREATE TABLE` and `ALTER TABLE` a little differently. With this module, a
//! migration describes a table once, as a [`Blueprint`], and the module writes the DDL for the
//! connection's database. Call `schema()` on a connection or on a migration's transaction,
//! describe the table, and `.await` the change. The
//! [schema guide](https://github.com/laravel/rust-framework/blob/0.x/docs/schema.md) lists the
//! column types and modifiers.
//!
//! ```no_run
//! use laravel::db::Transaction;
//!
//! pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
//!     tx.schema()
//!         .create("flights", |table| {
//!             table.id();
//!             table.string("name");
//!             table.string("airline").index();
//!             table.timestamps();
//!         })
//!         .await
//! }
//! ```

mod blueprint;
mod compile;
mod inspect;
mod sqlite;

use std::fmt;
use std::panic::Location;

use futures_util::future::BoxFuture;

use self::compile::{Backslashes, Step};
use crate::Result;
use crate::config::database::ConnectionConfig;
use crate::db::identifier::TableName;
use crate::db::{AssertSqlSafe, Connection, Driver, Query, Transaction};
use crate::error::ErrorInternals as _;

pub use self::blueprint::{
    Blueprint, ColumnDefinition, DropColumns, ForeignColumns, ForeignKeyDefinition, IndexDefinition, IntoColumns,
    IntoIndexName, Lock, ReferentialAction, Timestamps,
};
pub use self::inspect::{
    CheckConstraint, Column, ForeignKey, Generation, GenerationKind, Index, Table, TypeKind, UserType, View,
};

impl Connection {
    /// Return a [`Schema`] that creates, changes, and inspects this connection's tables. Each
    /// change commits when it runs.
    ///
    /// ```no_run
    /// # async fn example(db: &laravel::db::Connection) -> laravel::Result<()> {
    /// if !db.schema().has_table("flights").await? {
    ///     db.schema().create("flights", |table| {
    ///         table.id();
    ///         table.string("name");
    ///     }).await?;
    /// }
    /// # Ok(()) }
    /// ```
    pub fn schema(&self) -> Schema<'_> {
        Schema {
            on: On::Connection(self),
        }
    }
}

impl Transaction<'_> {
    /// Return a [`Schema`] that creates, changes, and inspects tables in this transaction. On MySQL
    /// and MariaDB, a schema change commits the transaction.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("users", |table| {
    ///     table.string("nickname").nullable();
    /// }).await?;
    /// # Ok(()) }
    /// ```
    pub fn schema(&mut self) -> Schema<'_> {
        Schema {
            on: On::Transaction(self),
        }
    }
}

/// Creates, changes, and inspects the tables of a connection or a transaction.
///
/// Get a `Schema` from `schema()` on a connection or a transaction. Each method consumes the
/// schema, so call `schema()` again for the next change.
pub struct Schema<'a> {
    on: On<'a>,
}

impl fmt::Debug for Schema<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Schema")
            .field("driver", &self.on.driver())
            .finish_non_exhaustive()
    }
}

impl<'a> Schema<'a> {
    #[track_caller]
    fn change(self, operation: Operation) -> Change<'a> {
        Change {
            on: self.on,
            operation,
            location: Location::caller(),
        }
    }

    /// Create a table with the columns, indexes, and constraints that `define` adds to its
    /// blueprint.
    ///
    /// A qualified name such as `"analytics.events"` creates the table in another PostgreSQL
    /// schema, or in another MySQL or MariaDB database.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
    /// use laravel::db::col;
    ///
    /// tx.schema().create("posts", |table| {
    ///     table.id();
    ///     table.foreign_id("user_id").constrained().cascade_on_delete();
    ///     table.string("title");
    ///     table.string("status").default("draft");
    ///     table.integer("votes").default(0);
    ///     table.timestamps();
    ///
    ///     table.check("posts_votes_check", col("votes").ge(0));
    /// }).await?;
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn create(self, table: impl Into<String>, define: impl FnOnce(&mut Blueprint)) -> Change<'a> {
        let mut blueprint = Blueprint::new(self.on.table(&table.into()), self.on.config());
        define(&mut blueprint);
        self.change(Operation::Create(blueprint.with_column_constraints()))
    }

    /// Change a table by adding, changing, renaming, or dropping its columns, indexes, and
    /// constraints.
    ///
    /// SQLite can't change columns, primary keys, foreign keys, or checks in place, and can't add
    /// a column that needs a computed value. For those changes, `alter` rebuilds the table on
    /// SQLite, keeping its rows and indexes.
    ///
    /// A rebuild runs in one transaction. An `autoincrement` key keeps counting where it left off,
    /// and views that select from the table keep working. Foreign key checks are off during the
    /// rebuild, so rows in other tables that reference the table aren't deleted. Before the
    /// transaction commits, SQLite checks every reference, and a change that breaks one rolls
    /// back.
    ///
    /// SQLite can't turn foreign key checks off inside a transaction that you opened yourself. In
    /// such a transaction, rebuilding a table that other rows reference fails with an error that
    /// names the referencing table.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
    /// tx.schema().alter("users", |table| {
    ///     table.string("nickname").nullable().after("name");
    ///     table.string("name").length(100).change();
    ///     table.rename_column("bio", "about");
    ///     table.drop_column("legacy_flags");
    /// }).await?;
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn alter(self, table: impl Into<String>, define: impl FnOnce(&mut Blueprint)) -> Change<'a> {
        let mut blueprint = Blueprint::new(self.on.table(&table.into()), self.on.config());
        define(&mut blueprint);
        self.change(Operation::Alter(blueprint.with_column_constraints()))
    }

    /// Drop a table. Awaiting the change fails if the table doesn't exist.
    #[track_caller]
    pub fn drop(self, table: impl Into<String>) -> Change<'a> {
        let table = self.on.table(&table.into());
        self.change(Operation::Drop {
            table,
            if_exists: false,
        })
    }

    /// Drop a table if it exists.
    #[track_caller]
    pub fn drop_if_exists(self, table: impl Into<String>) -> Change<'a> {
        let table = self.on.table(&table.into());
        self.change(Operation::Drop { table, if_exists: true })
    }

    /// Rename a table. The table's indexes and foreign keys keep their names. On PostgreSQL, the
    /// primary key is renamed after the new table name, so [`Blueprint::drop_primary`] still finds
    /// it.
    #[track_caller]
    pub fn rename(self, from: impl Into<String>, to: impl Into<String>) -> Change<'a> {
        let (from, to) = (self.on.table(&from.into()), self.on.table(&to.into()));
        self.change(Operation::Rename { from, to })
    }

    /// Run `callback` in a transaction with foreign key checks off, so that you may truncate or
    /// seed tables in any order.
    ///
    /// Queries on this connection inside the callback join the transaction. The checks turn back
    /// on when the transaction ends, even when the callback fails. SQLite also checks every
    /// reference before the transaction commits, so the callback must not leave any reference
    /// broken.
    ///
    /// PostgreSQL can't turn foreign key checks off. Instead, it defers the checks of foreign keys
    /// created as `deferrable` until the commit. On PostgreSQL, `truncate` also removes the rows
    /// that reference a truncated table.
    ///
    /// If a transaction is already open on the connection, such as a seeder's, the callback runs
    /// in a savepoint and the checks stay off until the savepoint ends. Then the checks turn back
    /// on, and PostgreSQL checks the deferred references.
    ///
    /// ```no_run
    /// # async fn example(db: &laravel::db::Connection) -> laravel::Result<()> {
    /// use laravel::db;
    ///
    /// db.schema()
    ///     .without_foreign_key_constraints(async |_| {
    ///         db::table("users").truncate().await?;
    ///         db::table("posts").truncate().await
    ///     })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the callback's error. Also fails when the transaction can't begin, when a reference
    /// fails the check, or when the transaction can't commit.
    ///
    /// A transaction's schema can't change the checks, so calling this method on one fails. Call
    /// it on the connection's schema instead.
    pub async fn without_foreign_key_constraints<T>(
        self,
        callback: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let On::Connection(connection) = self.on else {
            return Err(crate::error::fail(
                "foreign key checks can't change on a transaction's schema; call \
                 `without_foreign_key_constraints` on the connection's schema, such as \
                 `db::default_connection()?.schema()`",
            ));
        };
        let joined = connection.joined(None)?.is_some();
        match connection.driver() {
            #[cfg(feature = "database-postgres")]
            Driver::Postgres if !joined => {
                let mut tx = connection.begin().await?;
                tx.query("set constraints all deferred").statement().await?;
                finish(tx, Verify::Nothing, callback).await
            }
            #[cfg(feature = "database-postgres")]
            Driver::Postgres => {
                let checks = ("SET CONSTRAINTS ALL DEFERRED", "SET CONSTRAINTS ALL IMMEDIATE");
                in_transaction(connection, checks, Verify::Nothing, callback).await
            }
            #[cfg(feature = "database-mysql")]
            Driver::MySql | Driver::MariaDb if !joined => without_checks(connection, Verify::Nothing, callback).await,
            #[cfg(feature = "database-mysql")]
            Driver::MySql | Driver::MariaDb => {
                let checks = ("SET FOREIGN_KEY_CHECKS = 0", "SET FOREIGN_KEY_CHECKS = 1");
                in_transaction(connection, checks, Verify::Nothing, callback).await
            }
            #[cfg(feature = "database-sqlite")]
            Driver::Sqlite if !joined => without_checks(connection, Verify::References, callback).await,
            #[cfg(feature = "database-sqlite")]
            Driver::Sqlite => {
                let checks = ("PRAGMA defer_foreign_keys = ON", "PRAGMA defer_foreign_keys = OFF");
                in_transaction(connection, checks, Verify::References, callback).await
            }
            #[cfg_attr(
                all(
                    feature = "database-postgres",
                    feature = "database-mysql",
                    feature = "database-sqlite"
                ),
                expect(unreachable_patterns, reason = "every driver is enabled")
            )]
            _ => unreachable!("a connection's driver is always an enabled one"),
        }
    }

    /// Create a database, as PHP Laravel's `Schema::createDatabase` does.
    ///
    /// Call it on a connection to the server, which needn't select a database. The name is quoted
    /// as one identifier and gets no table prefix. On MySQL and MariaDB, the database's default
    /// character set and collation are the connection's [`SchemaOptions`] `charset` and
    /// `collation`, when set. On PostgreSQL, the `charset` is the database's encoding. Awaiting
    /// the change fails when the database exists, and on PostgreSQL inside a transaction.
    ///
    /// On SQLite, a database is a file: the name is its path, relative to the application's base
    /// path as a connection's file is, and awaiting the change writes an empty file there. It
    /// fails when a file is already at that path, where PHP Laravel overwrites the file, so that a
    /// wrongly named database is never emptied, as on the server databases. Call it on the
    /// connection's schema, not a transaction's.
    ///
    /// [`SchemaOptions`]: crate::config::database::SchemaOptions
    ///
    /// ```no_run
    /// # async fn example(server: &laravel::db::Connection) -> laravel::Result<()> {
    /// server.schema().drop_database_if_exists("app_testing").await?;
    /// server.schema().create_database("app_testing").await?;
    /// # Ok(()) }
    /// ```
    #[track_caller]
    pub fn create_database(self, name: impl Into<String>) -> Change<'a> {
        self.change(Operation::CreateDatabase(name.into()))
    }

    /// Drop a database if it exists, as PHP Laravel's `Schema::dropDatabaseIfExists` does. The
    /// name is quoted as one identifier and gets no table prefix.
    ///
    /// On SQLite, the name is the database file's path, as for
    /// [`create_database`](Self::create_database), and awaiting the change deletes the file when
    /// it exists.
    #[track_caller]
    pub fn drop_database_if_exists(self, name: impl Into<String>) -> Change<'a> {
        self.change(Operation::DropDatabaseIfExists(name.into()))
    }

    /// On PostgreSQL, create the pgvector extension if it doesn't exist, so that tables may have
    /// [`vector`](Blueprint::vector) columns. On other databases, awaiting the change fails.
    #[track_caller]
    pub fn ensure_vector_extension(self) -> Change<'a> {
        self.change(Operation::VectorExtension)
    }
}

/// What a [`Change`] does, in a form the compiler turns into each database's DDL.
#[derive(Clone, Debug)]
pub(crate) enum Operation {
    Create(Blueprint),
    Alter(Blueprint),
    Drop { table: TableName, if_exists: bool },
    Rename { from: TableName, to: TableName },
    VectorExtension,
    CreateDatabase(String),
    DropDatabaseIfExists(String),
}

/// A schema change that a [`Schema`] method returns.
///
/// The change runs when you `.await` it, and [`Self::to_sql`] returns its statements without
/// running them. If a modifier doesn't apply to its column's type, such as `.unsigned()` on a
/// string, awaiting the change fails with an error that names the modifier and the column.
#[must_use = "a schema change runs only when you `.await` it"]
pub struct Change<'a> {
    on: On<'a>,
    operation: Operation,
    location: &'static Location<'static>,
}

impl fmt::Debug for Change<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Change")
            .field("driver", &self.on.driver())
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

impl Change<'_> {
    /// Return the statements that this change runs, in order, for review and tests.
    ///
    /// ```
    /// # #[cfg(feature = "database-sqlite")]
    /// # fn example() -> laravel::Result<()> {
    /// use laravel::config::database::{ConnectionConfig, Database};
    /// use laravel::db::DatabaseManager;
    ///
    /// let db = DatabaseManager::new(&Database::default(), "/tmp")
    ///     .connect(ConnectionConfig::new("sqlite::memory:"))?;
    ///
    /// let sql = db.schema().create("tags", |table| {
    ///     table.id();
    ///     table.string("name").unique();
    /// }).to_sql()?;
    ///
    /// assert_eq!(sql, [
    ///     "create table `tags` (`id` integer primary key autoincrement not null, `name` varchar not null)",
    ///     "create unique index `tags_name_unique` on `tags` (`name`)",
    /// ]);
    /// # Ok(()) }
    /// # #[cfg(feature = "database-sqlite")]
    /// # example().unwrap();
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the change can't compile for the database, such as a vector column on
    /// SQLite. On SQLite, also returns an error when the change rebuilds the table, renames an
    /// index, or drops a column, because those changes read the table's current definition when
    /// they run. On MySQL and MariaDB, also returns an error when a comment or an enumeration value
    /// contains a backslash, which the session's `NO_BACKSLASH_ESCAPES` mode decides how to write,
    /// unless the connection's settings set the session's SQL mode, as
    /// [`MySqlOptions::strict`](crate::config::database::MySqlOptions::strict) and
    /// [`MySqlOptions::modes`](crate::config::database::MySqlOptions::modes) do. Awaiting the change
    /// reads the mode first.
    pub fn to_sql(&self) -> Result<Vec<String>> {
        let steps = compile::plan(
            self.on.driver(),
            self.on.config(),
            &self.operation,
            Backslashes::configured(self.on.driver(), self.on.config()),
        )
        .map_err(|error| error.at(self.location))?;
        steps
            .into_iter()
            .map(|step| match step {
                Step::Sql(sql) => Ok(sql),
                Step::Sqlite(_) => Err(crate::error::fail(
                    "SQLite makes this change from the table's current definition, so it has no SQL until it runs",
                )
                .at(self.location)),
            })
            .collect()
    }
}

impl<'a> IntoFuture for Change<'a> {
    type Output = Result<()>;
    type IntoFuture = BoxFuture<'a, Result<()>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self {
            on,
            operation,
            location,
        } = self;
        Box::pin(async move {
            let mut on = on;
            if on.driver() == Driver::Sqlite
                && let Operation::CreateDatabase(name) | Operation::DropDatabaseIfExists(name) = &operation
            {
                let create = matches!(operation, Operation::CreateDatabase(_));
                let path = sqlite_database_path(&on, name).map_err(|error| error.at(location))?;
                return sqlite_database_file(path, create)
                    .await
                    .map_err(|error| error.at(location));
            }
            let backslashes = if compile::quotes_backslash(on.driver(), on.config(), &operation) {
                let mode = on
                    .query("select @@session.sql_mode".into())
                    .at(location)
                    .scalar::<String>()
                    .await?;
                Backslashes::of_sql_mode(mode.as_deref().unwrap_or_default())
            } else {
                Backslashes::Unknown
            };
            let steps =
                compile::plan(on.driver(), on.config(), &operation, backslashes).map_err(|error| error.at(location))?;
            match on {
                On::Connection(connection) if connection.driver() == Driver::Sqlite => {
                    transaction(connection, async |tx| sqlite_steps(tx, location, steps).await)
                        .await
                        .map_err(|error| error.at(location))
                }
                On::Transaction(tx) if tx.driver() == Driver::Sqlite => sqlite_steps(tx, location, steps).await,
                mut on => {
                    for step in steps {
                        let Step::Sql(sql) = step else {
                            unreachable!("only SQLite plans steps that read the table's definition");
                        };
                        on.query(sql).at(location).statement().await?;
                    }
                    Ok(())
                }
            }
        })
    }
}

/// Run `callback` in a transaction for schema changes, as a migration runner does. On SQLite, the
/// transaction runs with foreign key enforcement off, because SQLite rebuilds a table by dropping
/// the old one, which would run the `on delete` actions of the rows that reference it. Every
/// foreign key is checked before the transaction commits, and a row that references a missing row
/// rolls the transaction back. Other databases run an ordinary transaction.
///
/// Start it outside a transaction: SQLite reads `PRAGMA foreign_keys` only outside one.
///
/// ```no_run
/// # async fn example() -> laravel::Result<()> {
/// use laravel::db::{self, schema};
///
/// let connection = db::default_connection()?;
/// schema::transaction(&connection, async |tx| {
///     tx.query("ALTER TABLE users RENAME TO members").statement().await?;
///     Ok(())
/// })
/// .await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Returns the callback's error, or an error when the transaction can't begin or commit, or when a
/// foreign key check fails.
pub async fn transaction<T>(
    connection: &Connection,
    callback: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>,
) -> Result<T> {
    match connection.driver() {
        #[cfg(feature = "database-sqlite")]
        Driver::Sqlite => without_checks(connection, Verify::References, callback).await,
        _ => connection.transaction(callback).await,
    }
}

/// Whether a transaction without foreign key checks checks every reference before it commits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verify {
    References,
    Nothing,
}

/// Run `callback` in a transaction on a connection whose foreign key checks are off, then turn
/// them back on.
#[cfg(any(feature = "database-mysql", feature = "database-sqlite"))]
async fn without_checks<T>(
    connection: &Connection,
    verify: Verify,
    callback: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let (tx, off) = connection.begin_without_foreign_keys().await?;
    let verify = if off.is_some() { verify } else { Verify::Nothing };
    let result = finish(tx, verify, callback).await;
    let restored = match off {
        Some(off) => off.restore().await,
        None => Ok(()),
    };
    let value = result?;
    restored?;
    Ok(value)
}

/// Run `callback` in a savepoint of the transaction open on `connection`, with the checks off
/// between the `(off, on)` statements, which change only the transaction's connection. Turning
/// PostgreSQL's checks back on checks the references the callback deferred.
async fn in_transaction<T>(
    connection: &Connection,
    (off, on): (&'static str, &'static str),
    verify: Verify,
    callback: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>,
) -> Result<T> {
    connection.query(off).statement().await?;
    let result = connection
        .transaction(async |tx| {
            let value = callback(tx).await?;
            if verify == Verify::References {
                check_foreign_keys(tx).await?;
            }
            Ok(value)
        })
        .await;
    let restored = connection.query(on).statement().await;
    let value = result?;
    restored?;
    Ok(value)
}

/// Run `callback` in `tx`, then commit, or roll back after an error.
async fn finish<T>(
    mut tx: Transaction<'static>,
    verify: Verify,
    callback: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>,
) -> Result<T> {
    let result = match tx.scope(callback).await {
        Ok(value) if verify == Verify::References => check_foreign_keys(&mut tx).await.map(|()| value),
        result => result,
    };
    match result {
        Ok(value) => tx.commit().await.map(|()| value),
        Err(error) => tx.rollback_after_error(&error).await.and(Err(error)),
    }
}

/// Fail when a row references a row that doesn't exist, which SQLite doesn't check while
/// enforcement is off.
async fn check_foreign_keys(tx: &mut Transaction<'_>) -> Result<()> {
    let violations = tx.query("pragma foreign_key_check").select().await?;
    let Some(violation) = violations.first() else {
        return Ok(());
    };
    let table: String = violation.try_get("table")?;
    let parent: String = violation.try_get("parent")?;
    Err(crate::error::fail(format!(
        "the change leaves rows in `{table}` that reference missing rows in `{parent}`"
    )))
}

/// Run a SQLite change's steps in one transaction, so a failure leaves the tables as they were.
async fn sqlite_steps(
    tx: &mut (dyn Statements + Send + '_),
    location: &'static Location<'static>,
    steps: Vec<Step>,
) -> Result<()> {
    // A connection resolves `rename column` and `drop column` against the schema it read last,
    // which lacks columns other connections added since. Reading `sqlite_master` first makes
    // SQLite check the schema version and reload a stale schema...
    tx.query("select count(*) from sqlite_master".into())
        .at(location)
        .scalar::<i64>()
        .await?;
    for step in steps {
        match step {
            Step::Sql(sql) => {
                tx.query(sql).at(location).statement().await?;
            }
            Step::Sqlite(task) => sqlite::run(tx, location, task).await?,
        }
    }

    Ok(())
}

/// Create an empty SQLite database file, or delete the file when it exists, as PHP Laravel's
/// `SQLiteBuilder::createDatabase` and `dropDatabaseIfExists` do. A relative path is relative to
/// the application's base path, as a connection's file is.
///
/// Unlike PHP Laravel, which overwrites a file already at the path, creating fails when the file
/// exists, as creating a MySQL, MariaDB or PostgreSQL database that exists does: a tool passing the
/// wrong name doesn't empty a database that's in use.
async fn sqlite_database_file(path: std::path::PathBuf, create: bool) -> Result<()> {
    let done = if create {
        tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
            .map(drop)
    } else {
        match tokio::fs::remove_file(&path).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            done => done,
        }
    };
    done.map_err(|error| {
        crate::error::fail(format!(
            "couldn't {} the SQLite database `{}`: {error}",
            if create { "create" } else { "drop" },
            path.display()
        ))
    })
}

/// The file a SQLite database name points at, read before any `.await` so the future holds no
/// reference to the schema's target.
fn sqlite_database_path(on: &On<'_>, name: &str) -> Result<std::path::PathBuf> {
    let On::Connection(connection) = on else {
        return Err(crate::error::fail(
            "SQLite creates and drops a database file outside a transaction; call it on the \
             connection's schema, such as `db::default_connection()?.schema()`",
        ));
    };
    if name.is_empty() || name == ":memory:" {
        return Err(crate::error::fail(format!(
            "`{}` isn't a path SQLite can keep a database file at",
            name.escape_debug()
        )));
    }
    let path = std::path::Path::new(name);
    Ok(if path.is_absolute() {
        path.to_path_buf()
    } else {
        connection.base_path().join(path)
    })
}

/// Where a schema change runs.
enum On<'a> {
    Connection(&'a Connection),
    Transaction(&'a mut (dyn Statements + Send + 'a)),
}

impl On<'_> {
    fn driver(&self) -> Driver {
        match self {
            Self::Connection(connection) => connection.driver(),
            Self::Transaction(tx) => tx.driver(),
        }
    }

    /// The connection's configuration, whose prefix and schema options the change follows.
    fn config(&self) -> &ConnectionConfig {
        match self {
            Self::Connection(connection) => connection.configuration(),
            Self::Transaction(tx) => tx.config(),
        }
    }

    /// The connection's table prefix.
    fn prefix(&self) -> &str {
        &self.config().prefix
    }

    /// The table that the application names `table`, as the database names it: with the
    /// connection's prefix.
    fn table(&self, table: &str) -> TableName {
        TableName::parse(table).prefixed(self.prefix())
    }

    fn query(&mut self, sql: String) -> Query<'_> {
        match self {
            // Reads see the changes this connection just made, which a lagging replica may lack...
            Self::Connection(connection) => connection.query(AssertSqlSafe(sql)).use_write_connection(),
            Self::Transaction(tx) => tx.query(sql),
        }
    }
}

/// A transaction, erased so [`Schema`] needs one lifetime.
trait Statements {
    fn driver(&self) -> Driver;
    fn config(&self) -> &ConnectionConfig;
    fn query(&mut self, sql: String) -> Query<'_>;
}

impl Statements for Transaction<'_> {
    fn driver(&self) -> Driver {
        Self::driver(self)
    }

    fn config(&self) -> &ConnectionConfig {
        Self::config(self)
    }

    fn query(&mut self, sql: String) -> Query<'_> {
        Self::query(self, AssertSqlSafe(sql))
    }
}
