//! Logging a session out when its user's password changes.

use crate::error::Result;
use crate::http::{Middleware, Next, Request, Response};
use crate::session::Session;

/// Middleware that rejects a request whose session, or remember cookie, logged in a user whose
/// password has changed since, as PHP Laravel's `auth.session` middleware does.
///
/// The session guard already ignores such a session: it keeps a fingerprint of the password hash
/// in the session and the remember cookie, and a login made before the password changed doesn't
/// log the user in. Without this middleware the request goes on as a guest's. With it, the
/// request gets the response that [`Authenticate`](super::Authenticate) gives a guest, a redirect
/// to the login page or a `401`, even on a route that guests may visit.
///
/// A request without a session, a guest's request, and a request that a
/// [`RequestGuard`](super::RequestGuard) authenticated pass.
///
/// ```
/// use laravel::auth::AuthenticateSession;
/// use laravel::http::MiddlewareConfig;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.web(|web| {
///         web.append(AuthenticateSession);
///     });
/// }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct AuthenticateSession;

impl Middleware for AuthenticateSession {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        if request.extension::<Session>().is_none() {
            return Ok(next.run(request).await);
        }

        let registry = super::middleware::registry(&request).await?;
        if let Some(guard) = &registry.guard
            && guard.password_changed(&request).await?
        {
            return Err(super::unauthenticated());
        }

        Ok(next.run(request).await)
    }
}
