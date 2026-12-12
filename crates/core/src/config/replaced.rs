//! An application's own configuration sections, replaced while the application runs.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use crate::context::{Context, Internals};

/// The sections that [`replace_section`] set, by type. The application keeps one.
#[derive(Debug, Default)]
pub struct ReplacedSections(RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>);

/// Replaces one of the application's own configuration sections while the application runs, such
/// as after an administrator saves a setting that the section holds. [`current_section`] returns
/// the new section from then on, in this process.
///
/// The configuration itself never changes: [`config()`](super::config) and
/// [`Config::section`](super::Config::section) keep returning the section the application
/// started with, so code that must see the change reads the section with [`current_section`]. A
/// replaced framework section, such as `App`, changes nothing the framework does. The framework's
/// own settings change through their managers instead, such as
/// [`CacheManager`](https://docs.rs/laravel-rust/latest/laravel/cache/struct.CacheManager.html).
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
        .0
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
            .0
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
            .0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&TypeId::of::<T>());
    }
}
