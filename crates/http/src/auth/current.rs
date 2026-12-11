//! The user of the current context, whether a request, a queued job, or a command.

use std::any::{Any, TypeId, type_name};
use std::sync::{Arc, Mutex, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{Authenticatable, Registry};
use crate::context::{self, Context, Internals};
use crate::error::Result;

/// The hidden context value that holds the current user's ID and type.
const KEY: &str = "laravel.auth.user";

#[derive(Serialize, Deserialize)]
struct Stored {
    id: serde_json::Value,
    #[serde(rename = "type")]
    user_type: String,
}

/// The current user as the context last set it, so reading it back doesn't look the user up.
#[derive(Default)]
struct Loaded(Mutex<Option<(TypeId, Arc<dyn Any + Send + Sync>)>>);

impl Loaded {
    fn of(context: &Context) -> Arc<Self> {
        context.local::<Self>()
    }

    fn set(&self, user: Option<(TypeId, Arc<dyn Any + Send + Sync>)>) {
        let replaced = std::mem::replace(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner), user);
        // Drop the replaced user after the lock, since the user type's `Drop` is application code...
        drop(replaced);
    }

    fn get<U: Authenticatable>(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Some((id, user)) if *id == TypeId::of::<U>() => Some(Arc::clone(user)),
            _ => None,
        }
    }
}

/// Makes `user` the current context's user, as PHP Laravel's `Auth::setUser` does.
///
/// The user's ID is a hidden [context value](crate::context), so a job dispatched afterwards
/// carries it, and [`id`] and [`user`] return the user while the job runs. Outside a request, a
/// job, a command, or an [`Application::scope`](crate::Application::scope), it does nothing.
///
/// In a request, the session guard and request guards don't set the current user unless the
/// application calls [`AuthConfig::share_user_with_context`](super::AuthConfig::share_user_with_context).
///
/// ```no_run
/// # use laravel::auth::Authenticatable;
/// # use laravel::hash::PasswordHash;
/// # #[derive(Clone)] pub struct User { id: u64 }
/// # impl Authenticatable for User {
/// #     type Id = u64;
/// #     fn auth_id(&self) -> u64 { self.id }
/// #     fn auth_password(&self) -> Option<&PasswordHash> { None }
/// #     fn remember_token(&self) -> Option<&str> { None }
/// # }
/// use laravel::auth::current;
///
/// # fn example(admin: &User) -> laravel::Result<()> {
/// current::set_user(admin)?;
/// assert_eq!(current::id_as::<u64>(), Some(admin.id));
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails when the user's ID can't be serialized to JSON.
pub fn set_user<U: Authenticatable>(user: &U) -> Result<()> {
    let Some(context) = Context::current() else {
        return Ok(());
    };
    let stored = Stored {
        id: serde_json::to_value(user.auth_id())?,
        user_type: type_name::<U>().to_owned(),
    };
    context::add_hidden(KEY, stored);
    Loaded::of(&context).set(Some((TypeId::of::<U>(), Arc::new(user.clone()))));

    Ok(())
}

/// Leaves the current context without a user, as PHP Laravel's `Auth::forgetUser` does. Jobs
/// dispatched afterwards carry no user.
pub fn forget_user() {
    let Some(context) = Context::current() else {
        return;
    };
    context::forget_hidden(KEY);
    Loaded::of(&context).set(None);
}

fn stored() -> Option<Stored> {
    Context::current()?;
    context::get_hidden::<Stored>(KEY)
}

/// The current user's ID, as JSON, or `None` without one, as PHP Laravel's `Auth::id()` returns
/// it once the guard knows the user.
#[must_use]
pub fn id() -> Option<serde_json::Value> {
    stored().map(|stored| stored.id)
}

/// The current user's ID as `Id`, or `None` without one or when the ID isn't an `Id`.
#[must_use]
pub fn id_as<Id: DeserializeOwned>() -> Option<Id> {
    serde_json::from_value(id()?).ok()
}

/// Whether the current context has a user, as PHP Laravel's `Auth::hasUser()` says.
#[must_use]
pub fn has_user() -> bool {
    stored().is_some()
}

/// The current user, or `None` without one or when the user isn't a `U`.
///
/// The user that [`set_user`] set in this context returns as it was. In a job that carries a
/// user, the session guard's provider looks the user up by ID the first time, and `None` comes
/// back when it doesn't find the user.
///
/// # Errors
///
/// Fails when the user must be looked up and no session guard is registered for `U`, or the
/// provider fails.
pub async fn user<U: Authenticatable>() -> Result<Option<U>> {
    let Some(context) = Context::current() else {
        return Ok(None);
    };
    let Some(stored) = stored() else {
        return Ok(None);
    };
    if stored.user_type != type_name::<U>() {
        return Ok(None);
    }
    let loaded = Loaded::of(&context);
    if let Some(user) = loaded.get::<U>().and_then(|user| user.downcast_ref::<U>().cloned()) {
        return Ok(Some(user));
    }

    let services = context.services().clone();
    let registry = services.resolve::<Registry>().await?;
    let provider = (registry.definition::<U>()?.provider)(services).await?;
    let id: U::Id = serde_json::from_value(stored.id)?;
    let user = provider.find(&id).await?;
    if let Some(user) = &user {
        loaded.set(Some((TypeId::of::<U>(), Arc::new(user.clone()))));
    }

    Ok(user)
}
