//! The `session` configuration section.

use std::path::PathBuf;
use std::str::FromStr;

use super::app::App;
use super::{Env, Section, UnknownValue};
use crate::cookie::same_site::SameSite;
use crate::lottery::Lottery;
use crate::time::ExactDuration;

/// Where sessions are stored, how long they last, and the session cookie's attributes.
///
/// [`Session::from_env`] reads the section from the environment. Read it as
/// `laravel::config().session`.
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Session {
    /// Where session data is stored. The default is the encrypted session cookie.
    #[env("SESSION_DRIVER", default = Driver::Cookie)]
    pub driver: Driver,
    /// How long an idle session lasts, read from `SESSION_LIFETIME` in minutes.
    #[env("SESSION_LIFETIME", minutes, default = 120)]
    pub lifetime: ExactDuration,
    /// Whether the session ends when the browser closes.
    #[env("SESSION_EXPIRE_ON_CLOSE", default = false)]
    pub expire_on_close: bool,
    /// Whether to encrypt session data in the `file`, `database`, `redis`, and custom stores. The
    /// `cookie` driver always encrypts.
    #[env("SESSION_ENCRYPT", default = false)]
    pub encrypt: bool,
    /// The directory where the `file` driver stores sessions. A relative path resolves against
    /// the application's [base path](super::app::App::base_path).
    #[section(default = "storage/framework/sessions")]
    pub files: PathBuf,
    /// The database connection the `database` driver uses, or the Redis connection the `redis`
    /// driver uses. `None` uses the default connection.
    #[env("SESSION_CONNECTION")]
    pub connection: Option<String>,
    /// The cache store that a session driver built on the cache keeps sessions in, read from
    /// `SESSION_STORE`, as PHP Laravel's `session.store` names it. The `redis` driver requires the
    /// store to be a Redis cache store, and still chooses its Redis connection with
    /// [`connection`](Self::connection). A [driver of your own](crate::session::Drivers) may read
    /// the name to pick its store.
    #[env("SESSION_STORE")]
    pub store: Option<String>,
    /// The table the `database` driver uses, optionally qualified by its schema, such as
    /// `app.sessions`. The name may contain only letters, digits, and underscores, and any other
    /// name stops the application from starting.
    #[env("SESSION_TABLE", default = "sessions")]
    pub table: String,
    /// How the `database` driver stores each session's `last_activity` column. The default is a
    /// timestamp, and [`LastActivity::UnixSeconds`] reads and writes an integer column instead.
    #[section(default = LastActivity::Timestamp)]
    pub last_activity: LastActivity,
    /// The odds that a request also cleans up expired sessions. The default is 2 in 100.
    #[section(default = Lottery::odds(2, 100))]
    pub lottery: Lottery,
    /// The name of the session cookie, read from `SESSION_COOKIE`. The default comes from
    /// `APP_NAME`, so `My App` uses `my_app_session`.
    #[env(with = cookie_from_env, default = cookie_name(&App::default().name))]
    pub cookie: String,
    /// The path that the browser sends the session cookie for.
    #[env("SESSION_PATH", default = "/")]
    pub path: String,
    /// The domain that the browser sends the session cookie for. `None` sends it only to the
    /// host that set it.
    #[env("SESSION_DOMAIN")]
    pub domain: Option<String>,
    /// Whether the browser sends the cookie only over HTTPS. `None` leaves the decision to
    /// [`secure_from`](Self::secure_from), which reads `APP_URL` unless you change it.
    #[env("SESSION_SECURE_COOKIE")]
    pub secure: Option<bool>,
    /// What decides whether a cookie is sent only over HTTPS when neither the cookie nor
    /// [`secure`](Self::secure) says. The default is [`SecureFrom::AppUrl`], and
    /// [`SecureFrom::Request`] follows the scheme of the request being answered, as PHP Laravel
    /// does.
    #[section(default = SecureFrom::AppUrl)]
    pub secure_from: SecureFrom,
    /// Whether the browser hides the cookie from JavaScript.
    #[env("SESSION_HTTP_ONLY", default = true)]
    pub http_only: bool,
    /// The cookie's `SameSite` attribute.
    #[env("SESSION_SAME_SITE", default = SameSite::Lax)]
    pub same_site: SameSite,
    /// Whether the session cookie and the `XSRF-TOKEN` cookie have the `Partitioned` attribute,
    /// read from `SESSION_PARTITIONED_COOKIE`. A browser keeps a partitioned cookie apart for each
    /// site that embeds the application, and accepts one only when it's also `Secure` with
    /// `SameSite=None`.
    #[env("SESSION_PARTITIONED_COOKIE", default = false)]
    pub partitioned: bool,
}

fn cookie_from_env(env: &Env) -> Option<String> {
    env.get("SESSION_COOKIE")
        .or_else(|| env.get::<String>("APP_NAME").map(|name| cookie_name(&name)))
}

fn cookie_name(app_name: &str) -> String {
    format!("{}_session", super::app::slug(app_name))
}

/// What decides whether a cookie is sent only over HTTPS when nothing else says: neither the
/// cookie's own [`secure`](crate::cookie::Cookie::secure) nor `SESSION_SECURE_COOKIE`.
///
/// ```
/// use laravel::config::session::{SecureFrom, Session};
/// use laravel::config::Env;
///
/// assert_eq!(Session::from_env(&Env::default()).secure_from, SecureFrom::AppUrl);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SecureFrom {
    /// The cookie is sent only over HTTPS when `APP_URL` starts with `https`.
    #[default]
    AppUrl,
    /// The cookie is sent only over HTTPS when the request being answered was made over HTTPS,
    /// as PHP Laravel decides when it prepares a response. Behind a
    /// trusted proxy, the proxy's forwarded
    /// headers decide. Outside a request, `APP_URL` decides.
    Request,
}

/// How the `database` session driver stores the time of a session's most recent request.
///
/// ```
/// use laravel::config::session::{LastActivity, Session};
/// use laravel::config::Env;
///
/// assert_eq!(Session::from_env(&Env::default()).last_activity, LastActivity::Timestamp);
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LastActivity {
    /// A timestamp column, as the `session::table!` migration creates.
    #[default]
    Timestamp,
    /// An integer column holding the seconds since the Unix epoch, as PHP Laravel's sessions table
    /// does, so an application can share that table.
    UnixSeconds,
}

/// Where session data is stored.
///
/// The default is the cookie, which needs no storage. Driver names are case-insensitive. Any
/// name other than the built-in ones selects a store registered through
/// [`Drivers`](crate::session::Drivers), and a name with no registered store stops the
/// application at startup. An empty name fails to parse.
///
/// ```
/// use laravel::config::session::Driver;
///
/// assert_eq!("dynamodb".parse::<Driver>()?, Driver::Custom("dynamodb".to_owned()));
/// # Ok::<(), laravel::config::UnknownValue>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Driver {
    /// Stores sessions in files, in the [`Session::files`] directory.
    File,
    /// Stores sessions in the [`Session::table`] table, on the [`Session::connection`] database
    /// connection. Sessions are always read from the write connection, never a read replica. The
    /// [`lottery`](Session::lottery) decides when a request deletes expired rows.
    Database,
    /// Stores sessions in Redis, on the Redis connection that [`Session::connection`] names, with
    /// the cache prefix. Needs the `redis` feature.
    ///
    /// Each request writes its session's key again with the session's lifetime, so Redis expires
    /// idle sessions. Unless `REDIS_URL` names a database, the default connection uses a
    /// different database from the `cache` connection, so clearing the cache keeps sessions.
    Redis,
    /// Stores sessions in the encrypted session cookie itself.
    #[default]
    Cookie,
    /// Stores sessions in memory, for tests. The sessions are lost when the process exits.
    Memory,
    /// Stores sessions in a store that the application or a package registers.
    Custom(String),
}

impl FromStr for Driver {
    type Err = UnknownValue;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "file" => Ok(Self::File),
            "database" => Ok(Self::Database),
            "redis" => Ok(Self::Redis),
            "cookie" => Ok(Self::Cookie),
            "memory" => Ok(Self::Memory),
            "" => Err(UnknownValue::new(value, "a session driver name")),
            name => Ok(Self::Custom(name.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_database_driver_reads_its_connection_and_table() {
        let session = Session::from_env(&Env::from_iter([
            ("SESSION_DRIVER", "Database"),
            ("SESSION_CONNECTION", "sessions"),
            ("SESSION_TABLE", "app.sessions"),
        ]));

        assert_eq!(session.driver, Driver::Database);
        assert_eq!(session.connection.as_deref(), Some("sessions"));
        assert_eq!(session.table, "app.sessions");
        assert_eq!(Session::from_env(&Env::default()).table, "sessions");
    }

    #[test]
    fn the_cache_store_and_the_partitioned_cookie_are_read_from_the_environment() {
        let session = Session::from_env(&Env::from_iter([
            ("SESSION_STORE", "sessions"),
            ("SESSION_PARTITIONED_COOKIE", "true"),
        ]));

        assert_eq!(session.store.as_deref(), Some("sessions"));
        assert!(session.partitioned);

        let defaults = Session::from_env(&Env::default());
        assert_eq!(defaults.store, None);
        assert!(!defaults.partitioned);
    }

    #[test]
    fn custom_drivers_parse_case_insensitively() {
        assert_eq!("Redis".parse::<Driver>(), Ok(Driver::Redis));
        assert_eq!("DynamoDB".parse::<Driver>(), Ok(Driver::Custom("dynamodb".to_owned())));
        assert!("".parse::<Driver>().is_err());
    }

    #[test]
    fn cookie_names_are_the_app_names_slug() {
        assert_eq!(cookie_name("Laravel"), "laravel_session");
        assert_eq!(cookie_name("My App!"), "my_app_session");
        assert_eq!(cookie_name("Café Olé"), "caf_ol_session");
    }
}
