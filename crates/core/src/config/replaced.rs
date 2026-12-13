//! An application's own configuration sections, replaced while the application runs.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use crate::context::{Context, Internals};

/// The sections that [`replace_section`] set, by type, and the URL that [`replace_app_url`] set.
/// The application keeps one.
#[derive(Debug, Default)]
pub struct ReplacedSections {
    sections: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
    app_url: RwLock<Option<Arc<str>>>,
}

impl ReplacedSections {
    /// The URL that [`replace_app_url`] set, if it set one.
    pub(crate) fn app_url(&self) -> Option<Arc<str>> {
        self.app_url.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Replaces one of the application's own configuration sections while the application runs, such
/// as after an administrator saves a setting that the section holds. [`current_section`] returns
/// the new section from then on, in this process.
///
/// The configuration itself never changes: [`config()`](super::config) and
/// [`Config::section`](super::Config::section) keep returning the section the application
/// started with, so code that must see the change reads the section with [`current_section`]. A
/// replaced framework section, such as `App`, changes nothing the framework does. The framework's
/// own settings change through their managers instead, such as
/// [`CacheManager`](https://docs.rs/laravel-rust/latest/laravel/cache/struct.CacheManager.html),
/// and the application's URL changes with [`replace_app_url`].
///
/// ```no_run
/// use laravel::config;
///
/// #[derive(Clone)]
/// pub struct Site {
///     pub schedule_time_zone: String,
/// }
///
/// # fn example(saved: String) {
/// config::replace_section(Site {
///     schedule_time_zone: saved,
/// });
/// let time_zone = config::current_section::<Site>().map(|site| site.schedule_time_zone.clone());
/// # }
/// ```
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](https://docs.rs/laravel-rust/latest/laravel/struct.Application.html#method.scope).
#[track_caller]
pub fn replace_section<T: Send + Sync + 'static>(section: T) {
    let context = Context::expect("laravel::config::replace_section()");
    let Some(replaced) = context.try_part::<ReplacedSections>() else {
        return;
    };
    replaced
        .sections
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(TypeId::of::<T>(), Arc::new(section));
}

/// Returns the section of type `T` that the application uses now: the one [`replace_section`]
/// last set, or else the configuration's. Returns `None` when neither has the section.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](https://docs.rs/laravel-rust/latest/laravel/struct.Application.html#method.scope).
#[track_caller]
#[must_use]
pub fn current_section<T: Clone + Send + Sync + 'static>() -> Option<Arc<T>> {
    let context = Context::expect("laravel::config::current_section()");
    let replaced = context.try_part::<ReplacedSections>().and_then(|replaced| {
        replaced
            .sections
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&TypeId::of::<T>())
            .cloned()
    });
    match replaced {
        Some(section) => section.downcast::<T>().ok(),
        None => context.config().get::<T>().cloned().map(Arc::new),
    }
}

/// Forgets the section of type `T` that [`replace_section`] set, so [`current_section`] returns
/// the configuration's again.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](https://docs.rs/laravel-rust/latest/laravel/struct.Application.html#method.scope).
#[track_caller]
pub fn restore_section<T: Send + Sync + 'static>() {
    let context = Context::expect("laravel::config::restore_section()");
    if let Some(replaced) = context.try_part::<ReplacedSections>() {
        replaced
            .sections
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&TypeId::of::<T>());
    }
}

/// Replaces the application's URL, which `APP_URL` set, while the application runs, such as after
/// an administrator saves the site's address. A trailing slash is trimmed, as it is from
/// `APP_URL`.
///
/// From then on, in this process, the framework uses the new URL wherever it would read
/// `app.url`: for the URLs it generates outside a request, for the default of a cookie's `Secure`
/// attribute, and for the host that [`TrustHosts`] answers by default. [`current_app_url`]
/// returns it too. The configuration itself never changes, so `laravel::config().app.url` keeps
/// returning the URL the application started with.
///
/// A unit of work that already generated a URL outside a request, such as a job that built a
/// link before it called this, keeps the URL it used until it ends. Requests, jobs, and commands
/// that start afterwards use the new one. Templates' `app_url` variable keeps the configured URL.
///
/// [`TrustHosts`]: https://docs.rs/laravel-rust/latest/laravel/http/middleware/struct.TrustHosts.html
///
/// ```no_run
/// use laravel::config;
///
/// # fn example(saved: String) {
/// config::replace_app_url(saved);
/// let url = config::current_app_url();
/// # }
/// ```
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](https://docs.rs/laravel-rust/latest/laravel/struct.Application.html#method.scope).
#[track_caller]
pub fn replace_app_url(url: impl AsRef<str>) {
    let context = Context::expect("laravel::config::replace_app_url()");
    if let Some(replaced) = context.try_part::<ReplacedSections>() {
        let url = Arc::from(url.as_ref().trim_end_matches('/'));
        *replaced.app_url.write().unwrap_or_else(PoisonError::into_inner) = Some(url);
    }
}

/// Returns the URL the application uses now: the one [`replace_app_url`] last set, or else the
/// configuration's `app.url`.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](https://docs.rs/laravel-rust/latest/laravel/struct.Application.html#method.scope).
#[track_caller]
#[must_use]
pub fn current_app_url() -> String {
    let context = Context::expect("laravel::config::current_app_url()");
    context
        .try_part::<ReplacedSections>()
        .and_then(ReplacedSections::app_url)
        .map_or_else(|| context.config().app.url.clone(), |url| url.to_string())
}

/// Forgets the URL that [`replace_app_url`] set, so the application uses the configuration's
/// `app.url` again.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](https://docs.rs/laravel-rust/latest/laravel/struct.Application.html#method.scope).
#[track_caller]
pub fn restore_app_url() {
    let context = Context::expect("laravel::config::restore_app_url()");
    if let Some(replaced) = context.try_part::<ReplacedSections>() {
        *replaced.app_url.write().unwrap_or_else(PoisonError::into_inner) = None;
    }
}
