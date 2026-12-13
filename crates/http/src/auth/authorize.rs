//! Authorizing a route's requests in middleware.

use std::fmt;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::{Ability, Access, Auth, Authenticatable};
use crate::error::Result;
use crate::http::{Middleware, Next, Request, Response};

type Check = Arc<dyn for<'a> Fn(&'a Request) -> BoxFuture<'a, Result<Access>> + Send + Sync>;

/// Middleware that lets a request through only when a [policy](macro@super::policy) allows it, as
/// PHP Laravel's `can` middleware does.
///
/// A denied request gets the denial's response: a `403` with "This action is unauthorized."
/// unless the policy method returns an [`Access`] with another status or message. A guest is
/// denied the same way, without being sent to log in, unless the method takes an
/// `Option<&User>`.
///
/// [`Authorize::ability`] checks a policy method that takes only the user, such as a `create`
/// method:
///
/// ```no_run
/// # use laravel::auth::policy;
/// # use laravel::routing::Router;
/// # #[derive(Clone)] pub struct User { pub is_editor: bool }
/// # impl laravel::auth::Authenticatable for User {
/// #     type Id = u64;
/// #     fn auth_id(&self) -> u64 { 1 }
/// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
/// #     fn remember_token(&self) -> Option<&str> { None }
/// # }
/// # pub struct PostPolicy;
/// # #[policy]
/// # impl PostPolicy {
/// #     pub fn create(user: &User) -> bool { user.is_editor }
/// # }
/// # async fn store() {}
/// use laravel::auth::Authorize;
///
/// # fn routes(route: &mut Router) {
/// route.post("/posts", store).middleware(Authorize::ability(PostPolicy::create));
/// # }
/// ```
///
/// [`Authorize::using`] decides from the request, such as with a record that a route parameter
/// names.
#[derive(Clone)]
#[must_use = "authorization middleware does nothing unless it's added to a route or group"]
pub struct Authorize(Check);

impl Authorize {
    /// Lets through the requests whose user a policy method allows. The method takes only the
    /// user, as `&User` or `Option<&User>`, which is the user that [`Auth`] returns for the
    /// request.
    pub fn ability<U, M>(ability: impl Ability<U, (), M> + 'static) -> Self
    where
        U: Authenticatable,
        M: 'static,
    {
        Self(Arc::new(move |request| {
            Box::pin(async move {
                let user = Auth::<U>::of(request.parts()).await?.user().await?;

                ability.check(user.as_ref(), ()).await
            })
        }))
    }

    /// Lets through the requests that `check` allows. The function receives the request and
    /// returns a boxed future of an [`Access`], so it may load what a policy method needs, such
    /// as the record that a route parameter names.
    ///
    /// ```no_run
    /// # use laravel::auth::{Access, Authorizable, policy};
    /// # use laravel::routing::Router;
    /// # #[derive(Clone)] pub struct User { pub id: u64 }
    /// # impl laravel::auth::Authenticatable for User {
    /// #     type Id = u64;
    /// #     fn auth_id(&self) -> u64 { self.id }
    /// #     fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> { None }
    /// #     fn remember_token(&self) -> Option<&str> { None }
    /// # }
    /// # pub struct Post { pub user_id: u64 }
    /// # async fn find_post(_: u64) -> laravel::Result<Post> { Ok(Post { user_id: 1 }) }
    /// # pub struct PostPolicy;
    /// # #[policy]
    /// # impl PostPolicy {
    /// #     pub fn update(user: &User, post: &Post) -> bool { user.id == post.user_id }
    /// # }
    /// # async fn update() {}
    /// use laravel::auth::Authorize;
    ///
    /// # fn routes(route: &mut Router) {
    /// route.put("/posts/{post}", update).middleware(Authorize::using(|request| {
    ///     Box::pin(async move {
    ///         let post = find_post(request.route_as("post")?).await?;
    ///         let allowed = match request.user::<User>().await? {
    ///             Some(user) => user.can(PostPolicy::update, &post).await?,
    ///             None => false,
    ///         };
    ///
    ///         Ok(Access::from(allowed))
    ///     })
    /// }));
    /// # }
    /// ```
    pub fn using<F>(check: F) -> Self
    where
        F: for<'a> Fn(&'a Request) -> BoxFuture<'a, Result<Access>> + Send + Sync + 'static,
    {
        Self(Arc::new(check))
    }
}

impl fmt::Debug for Authorize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Authorize").finish_non_exhaustive()
    }
}

impl Middleware for Authorize {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        (self.0)(&request).await?.authorize()?;

        Ok(next.run(request).await)
    }
}
