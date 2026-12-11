//! The session driver and lifetime of a running application.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;

use super::drivers::{Factory, driver_name};
use super::middleware::Backend;
use super::{FileStore, MemoryStore};
use crate::config::session::Driver;
use crate::container::Container;
use crate::error::Result;

/// The session driver and lifetime that [`StartSession`](super::StartSession) uses, which may
/// change while the application runs, such as after an administrator saves the session settings.
///
/// Resolve it from the container. A change applies from the next request that starts its session:
/// a request already running keeps the store and lifetime it started with. Sessions don't move
/// between stores, so changing the driver signs out the users whose sessions the old store holds.
///
/// ```no_run
/// use laravel::config::session::Driver;
/// use laravel::session::SessionManager;
/// use laravel::time::ToSpan;
///
/// # async fn example(app: laravel::Application) -> laravel::Result<()> {
/// let sessions = app.resolve::<SessionManager>().await;
/// sessions.set_driver(Driver::Database).await?;
/// sessions.set_lifetime(30.minutes());
/// # Ok(()) }
/// ```
pub struct SessionManager {
    services: Container,
    /// The drivers that the application and packages registered, by name.
    factories: HashMap<String, Factory>,
    /// The store that replaced the configured driver's, if any, and its driver.
    backend: RwLock<Option<(Driver, Arc<Backend>)>>,
    /// The lifetime that replaced the configured one, if any.
    lifetime: RwLock<Option<Duration>>,
}

impl SessionManager {
    pub(super) fn new(services: Container, factories: HashMap<String, Factory>) -> Self {
        Self {
            services,
            factories,
            backend: RwLock::default(),
            lifetime: RwLock::default(),
        }
    }

    /// Stores the sessions of later requests with `driver`, in place of the configured one. The
    /// driver's other settings, such as the `database` driver's table, come from the configuration.
    ///
    /// # Errors
    ///
    /// Fails when the driver isn't registered or needs a Cargo feature that isn't enabled, or when
    /// its store can't be created. The sessions keep their store then.
    pub async fn set_driver(&self, driver: Driver) -> Result<()> {
        let backend = Arc::new(self.create(&driver).await?);
        let replaced = self
            .backend
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .replace((driver, backend));
        drop(replaced);

        Ok(())
    }

    /// Keeps the sessions of later requests for `lifetime`, such as `30.minutes()`, in place of the
    /// configured [`lifetime`](crate::config::session::Session::lifetime). A request may still give
    /// its own session another lifetime with [`Session::set_lifetime`](super::Session::set_lifetime).
    ///
    /// Calendar units count from [`laravel::now()`](crate::now) in UTC.
    pub fn set_lifetime(&self, lifetime: impl Into<ZonedDateTimeArithmetic>) {
        let lifetime = crate::clock::exact_duration(lifetime);
        *self.lifetime.write().unwrap_or_else(PoisonError::into_inner) = Some(lifetime);
    }

    /// The lifetime that [`set_lifetime`](Self::set_lifetime) gave sessions, or `None` while they
    /// keep the configured one.
    #[must_use]
    pub fn lifetime(&self) -> Option<Duration> {
        *self.lifetime.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The driver that stores the sessions of later requests: the one
    /// [`set_driver`](Self::set_driver) set, or else the configured
    /// [`driver`](crate::config::session::Session::driver).
    ///
    /// ```no_run
    /// use laravel::config::session::Driver;
    /// use laravel::session::SessionManager;
    ///
    /// # async fn example(app: laravel::Application) {
    /// let sessions = app.resolve::<SessionManager>().await;
    /// if sessions.driver() != Driver::Database {
    ///     // ...
    /// }
    /// # }
    /// ```
    #[must_use]
    pub fn driver(&self) -> Driver {
        match &*self.backend.read().unwrap_or_else(PoisonError::into_inner) {
            Some((driver, _)) => driver.clone(),
            None => self.services.config().session.driver.clone(),
        }
    }

    /// The store that replaced the configured driver's, if any.
    pub(super) fn backend(&self) -> Option<Arc<Backend>> {
        self.backend
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|(_, backend)| Arc::clone(backend))
    }

    async fn create(&self, driver: &Driver) -> Result<Backend> {
        if let Some(factory) = self.factories.get(&driver_name(driver).to_ascii_lowercase()) {
            return factory(self.services.clone()).await;
        }

        let config = self.services.config();
        match driver {
            Driver::File => Ok(Backend::Store(Box::new(FileStore::new(
                config.app.base_path.join(&config.session.files),
            )))),
            Driver::Memory => Ok(Backend::Store(Box::new(MemoryStore::default()))),
            Driver::Cookie => Ok(Backend::Cookie),
            #[cfg(feature = "redis")]
            Driver::Redis => super::redis::backend(self.services.clone()).await,
            #[cfg(not(feature = "redis"))]
            Driver::Redis => Err(crate::Error::msg(
                "the `redis` session driver needs the `redis` feature",
            )),
            Driver::Database => Err(crate::Error::msg(
                "the `database` session driver needs a database driver feature: `database-sqlite`, \
                 `database-postgres` or `database-mysql`",
            )),
            Driver::Custom(name) => Err(crate::Error::msg(format!(
                "the session driver `{name}` isn't registered"
            ))),
        }
    }
}

impl fmt::Debug for SessionManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionManager")
            .field("driver", &self.driver())
            .field("lifetime", &self.lifetime())
            .finish_non_exhaustive()
    }
}
