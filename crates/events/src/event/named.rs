//! Events named by a string, such as `hooks.user.created`, with listeners that may match many
//! names through a `*` pattern, as PHP Laravel's string events have.

use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use futures_util::future::BoxFuture;
use serde::Serialize;

use crate::Result;
use crate::context::{Context, Internals};
use crate::str::Str as _;

/// A named event that a [named listener](super::Dispatcher::listen_named) receives: the name it
/// was dispatched with, and its payload as JSON.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct NamedEvent {
    /// The name the event was dispatched with, such as `hooks.user.created`.
    pub name: String,
    /// The event's payload, as [`dispatch_named`] serialized it.
    pub payload: serde_json::Value,
}

/// The ID of a named listener, which [`forget_listener`] removes it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ListenerId(u64);

type Call = Arc<dyn Fn(NamedEvent) -> BoxFuture<'static, Result<()>> + Send + Sync>;

struct NamedListener {
    id: ListenerId,
    pattern: String,
    name: &'static str,
    call: Call,
}

impl NamedListener {
    fn is_wildcard(&self) -> bool {
        self.pattern.contains('*')
    }

    fn matches(&self, name: &str) -> bool {
        if self.is_wildcard() {
            name.resembles(&self.pattern)
        } else {
            self.pattern == name
        }
    }
}

/// The named listeners of a dispatcher, which may change while the application runs.
#[derive(Default)]
pub(super) struct Named {
    listeners: RwLock<Vec<NamedListener>>,
    next: AtomicU64,
}

impl Named {
    pub(super) fn listen<H, F>(&self, pattern: &str, listener: H) -> ListenerId
    where
        H: Fn(NamedEvent) -> F + Send + Sync + 'static,
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let id = ListenerId(self.next.fetch_add(1, Ordering::Relaxed));
        let call: Call = Arc::new(move |event| Box::pin(listener(event)));
        self.write().push(NamedListener {
            id,
            pattern: pattern.to_owned(),
            name: std::any::type_name::<H>(),
            call,
        });

        id
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Vec<NamedListener>> {
        self.listeners.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Vec<NamedListener>> {
        self.listeners.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The listeners for `name`, as PHP Laravel orders them: those registered for the name
    /// itself, then those whose pattern matches it, each in registration order.
    fn matching(&self, name: &str) -> Vec<(&'static str, Call)> {
        let listeners = self.read();
        let exact = listeners
            .iter()
            .filter(|listener| !listener.is_wildcard() && listener.matches(name));
        let wildcard = listeners
            .iter()
            .filter(|listener| listener.is_wildcard() && listener.matches(name));

        exact
            .chain(wildcard)
            .map(|listener| (listener.name, Arc::clone(&listener.call)))
            .collect()
    }

    pub(super) fn listener_names(&self, name: &str) -> Vec<&'static str> {
        self.matching(name).into_iter().map(|(name, _)| name).collect()
    }

    pub(super) fn forget(&self, pattern: &str) -> usize {
        let removed: Vec<_> = {
            let mut listeners = self.write();
            let (removed, kept) = std::mem::take(&mut *listeners)
                .into_iter()
                .partition(|listener: &NamedListener| listener.pattern == pattern);
            *listeners = kept;
            removed
        };
        // Drop the listeners after the lock, since dropping them may run application code...
        removed.len()
    }

    pub(super) fn forget_listener(&self, id: ListenerId) -> bool {
        let removed = {
            let mut listeners = self.write();
            listeners
                .iter()
                .position(|listener| listener.id == id)
                .map(|index| listeners.remove(index))
        };
        removed.is_some()
    }

    pub(super) async fn dispatch(&self, name: &str, payload: serde_json::Value) -> Result<()> {
        let event = NamedEvent {
            name: name.to_owned(),
            payload,
        };
        for (_, call) in self.matching(name) {
            call(event.clone()).await?;
        }

        Ok(())
    }
}

impl fmt::Debug for Named {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.read().iter().map(|listener| &listener.pattern))
            .finish()
    }
}

fn named() -> crate::container::Inject<super::Dispatcher> {
    super::Dispatcher::of(Context::expect("laravel::event named events").services())
}

/// Listens for the events named `pattern`, while the application runs, as PHP Laravel's
/// `Event::listen('orders.shipped', ..)` does. A `*` in the pattern matches any text, so
/// `orders.*` listens for every event whose name starts with `orders.`.
///
/// The listener receives the [`NamedEvent`]. Returns the listener's ID, which
/// [`forget_listener`] removes it by. To register at setup, call
/// [`Dispatcher::listen_named`](super::Dispatcher::listen_named).
///
/// ```no_run
/// use laravel::event::{self, NamedEvent};
///
/// # fn example() {
/// event::listen_named("orders.*", |event: NamedEvent| async move {
///     tracing::info!(event = %event.name, "Order event");
///     Ok(())
/// });
/// # }
/// ```
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
pub fn listen_named<H, F>(pattern: &str, listener: H) -> ListenerId
where
    H: Fn(NamedEvent) -> F + Send + Sync + 'static,
    F: Future<Output = Result<()>> + Send + 'static,
{
    named().named.listen(pattern, listener)
}

/// Dispatches the event `name` with `payload`, and awaits its listeners: those for the name,
/// then those whose pattern matches it, each in the order they were registered, as PHP Laravel's
/// `Event::dispatch('orders.shipped', [..])` runs them.
///
/// Unlike typed events, a named event runs its listeners at once, even inside a database
/// transaction, and [event fakes](super::fake) don't record it.
///
/// # Errors
///
/// Fails when the payload can't be serialized to JSON, or returns the first listener's error,
/// which stops the dispatch.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
pub async fn dispatch_named(name: &str, payload: impl Serialize) -> Result<()> {
    let payload = serde_json::to_value(payload)?;
    named().named.dispatch(name, payload).await
}

/// Whether the event `name` has listeners, for the name itself or through a pattern, as PHP
/// Laravel's `Event::hasListeners(..)` says.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
#[must_use]
pub fn has_named_listeners(name: &str) -> bool {
    !named().named.listener_names(name).is_empty()
}

/// The type names of the listeners that the event `name` runs, in the order it runs them, as
/// PHP Laravel's `Event::getListeners(..)` lists them.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
#[must_use]
pub fn named_listeners(name: &str) -> Vec<&'static str> {
    named().named.listener_names(name)
}

/// Removes the listeners registered for `pattern`, as PHP Laravel's `Event::forget(..)` does:
/// `orders.shipped` removes the listeners for that name, and `orders.*` the listeners registered
/// with that pattern. Returns how many it removed.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
pub fn forget_named(pattern: &str) -> usize {
    named().named.forget(pattern)
}

/// Removes the named listener with the ID that [`listen_named`] returned. Returns whether it was
/// registered.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
pub fn forget_listener(id: ListenerId) -> bool {
    named().named.forget_listener(id)
}
