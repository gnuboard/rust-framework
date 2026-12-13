use std::sync::Arc;
use std::time::Duration;

use super::middleware::Backend;
use super::{Identity, SessionStore, Write};
use crate::config::Config;
use crate::config::cache::StoreConfig;
use crate::container::{Bindings, Container};
use crate::error::Result;
use crate::redis::client::{ExistenceCheck, SetExpiry, SetOptions};
use crate::redis::{Commands, Connection, RedisManager, milliseconds};

struct RedisStore {
    redis: Arc<RedisManager>,
    connection: Option<String>,
    prefix: String,
}

/// Checks that the cache store `SESSION_STORE` names, if it names one, is a Redis store, as the
/// `redis` driver of PHP Laravel needs it to be.
pub(super) fn check_store(config: &Config) -> Result<()> {
    let Some(name) = &config.session.store else {
        return Ok(());
    };

    match config.cache.stores.get(name) {
        Some(StoreConfig::Redis(_)) => Ok(()),
        Some(_) => Err(crate::Error::msg(format!(
            "the `redis` session driver can't keep sessions in the cache store `{name}`, which isn't a Redis \
             store: name a Redis cache store in `SESSION_STORE`, or leave it unset"
        ))),
        None => Err(crate::Error::msg(format!(
            "the session's cache store `{name}` isn't configured: `SESSION_STORE` names a store in the cache \
             configuration"
        ))),
    }
}

/// The store of the `redis` driver, for a [`SessionManager`](super::SessionManager) that switches to it.
pub(super) async fn backend(app: Container) -> Result<Backend> {
    let config = app.config();
    check_store(config)?;
    let (connection, prefix) = (config.session.connection.clone(), config.cache.prefix.clone());
    let redis = app.resolve::<RedisManager>().await?;

    Ok(Backend::Store(Box::new(RedisStore {
        redis,
        connection,
        prefix,
    })))
}

pub(super) fn register(app: &mut Bindings) {
    let config = app.config();
    let (connection, prefix) = (config.session.connection.clone(), config.cache.prefix.clone());

    app.singleton(move |app| {
        let (connection, prefix) = (connection.clone(), prefix.clone());
        async move {
            let redis = app.resolve::<RedisManager>().await?;
            Ok(Backend::Store(Box::new(RedisStore {
                redis,
                connection,
                prefix,
            })))
        }
    });
}

impl RedisStore {
    fn connection(&self) -> Result<Connection> {
        match &self.connection {
            Some(name) => self.redis.connection(name),
            None => self.redis.default_connection(),
        }
    }

    fn key(&self, id: &str) -> String {
        format!("{}{id}", self.prefix)
    }
}

impl SessionStore for RedisStore {
    async fn read(&self, id: &str, _lifetime: Duration) -> Result<Option<String>> {
        Ok(self.connection()?.get(self.key(id)).await?)
    }

    async fn write(
        &self,
        id: &str,
        payload: String,
        lifetime: Duration,
        _identity: &Identity,
        write: Write,
    ) -> Result<()> {
        let mut options = SetOptions::default().with_expiration(SetExpiry::PX(milliseconds(lifetime)));
        // Only rewrite a session that's still stored, so a request in flight during a logout can't store it again...
        if write == Write::Existing {
            options = options.conditional_set(ExistenceCheck::XX);
        }
        self.connection()?.set_options(self.key(id), payload, options).await?;

        Ok(())
    }

    async fn destroy(&self, id: &str) -> Result<()> {
        self.connection()?.del(self.key(id)).await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sessions_cache_store_must_be_a_redis_store() {
        let mut config = Config::default();
        assert!(check_store(&config).is_ok());

        config.cache.stores.insert(
            "sessions".to_owned(),
            StoreConfig::Redis(crate::config::cache::RedisStore::new()),
        );
        config.cache.stores.insert("local".to_owned(), StoreConfig::Memory);

        config.session.store = Some("sessions".to_owned());
        assert!(check_store(&config).is_ok());

        config.session.store = Some("local".to_owned());
        let error = check_store(&config).unwrap_err().to_string();
        assert!(error.contains("isn't a Redis"), "{error}");

        config.session.store = Some("missing".to_owned());
        let error = check_store(&config).unwrap_err().to_string();
        assert!(error.contains("isn't configured"), "{error}");
    }
}
