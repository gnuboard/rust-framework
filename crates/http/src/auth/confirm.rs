//! Asking a user to confirm their password before a sensitive action.

use std::time::Duration;

use http::{Method, StatusCode};
use jiff::ZonedDateTimeArithmetic;
use serde_json::json;

use super::INTENDED;
use crate::error::Result;
use crate::http::{Json, Middleware, Next, Redirect, Request, Response};

/// How long a confirmation lasts unless [`RequirePassword::timeout`] says otherwise: three hours,
/// as PHP Laravel's `auth.password_timeout` defaults to.
const TIMEOUT: Duration = Duration::from_secs(10_800);

/// Middleware that lets a request through only when its user confirmed their password recently,
/// as PHP Laravel's `password.confirm` middleware does.
///
/// The session holds the time of the last confirmation, which
/// [`Session::password_confirmed`](crate::session::Session::password_confirmed) records after
/// your handler has checked the password. A request whose session has no confirmation, or one
/// older than the [`timeout`](Self::timeout), doesn't reach the handler. A browser is redirected
/// to the page that [`redirect_to`](Self::redirect_to) names, and the session remembers the page
/// it asked for so that [`Redirect::intended`] returns to it. A request that expects JSON, or any
/// request when the middleware has no page to redirect to, gets a `423` with the message
/// "Password confirmation required."
///
/// The middleware reads the session, so the route needs one, as routes in the `web` group have.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn edit() {}
/// use laravel::auth::RequirePassword;
/// use laravel::time::ToSpan;
///
/// # fn routes(route: &mut Router) {
/// route
///     .get("/settings/security", edit)
///     .middleware(RequirePassword::new().redirect_to("/confirm-password").timeout(15.minutes()));
/// # }
/// ```
#[derive(Debug, Clone)]
#[must_use = "password confirmation does nothing unless it's added to a route or group"]
pub struct RequirePassword {
    redirect_to: Option<String>,
    timeout: Duration,
}

impl Default for RequirePassword {
    fn default() -> Self {
        Self::new()
    }
}

impl RequirePassword {
    /// Requires a confirmation within the last three hours, and answers every request without
    /// one with a `423`.
    pub const fn new() -> Self {
        Self {
            redirect_to: None,
            timeout: TIMEOUT,
        }
    }

    /// Redirects a browser without a recent confirmation to this path or URL, such as the page
    /// with the form that asks for the password. A path is resolved as
    /// [`url::to`](crate::url::to) resolves it.
    pub fn redirect_to(mut self, path: impl Into<String>) -> Self {
        self.redirect_to = Some(path.into());
        self
    }

    /// Sets how long a confirmation lasts, such as `15.minutes()`, in place of three hours.
    ///
    /// Calendar units count from [`laravel::now()`](crate::now) in UTC.
    pub fn timeout(mut self, timeout: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.timeout = crate::clock::exact_duration(timeout);
        self
    }
}

impl Middleware for RequirePassword {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let session = request.session()?.clone();
        let confirmed_at = session.get::<i64>(crate::session::PASSWORD_CONFIRMED_AT).unwrap_or(0);
        let since = crate::clock::system_timestamp()
            .as_second()
            .saturating_sub(confirmed_at);
        let timeout = i64::try_from(self.timeout.as_secs()).unwrap_or(i64::MAX);
        if since <= timeout {
            return Ok(next.run(request).await);
        }

        let Some(page) = self.redirect_to.as_deref().filter(|_| !request.expects_json()) else {
            let body = Json(json!({ "message": "Password confirmation required." }));
            return Ok(Response::new((StatusCode::LOCKED, body)));
        };

        // The page to return to, as PHP Laravel's `redirect()->guest()` chooses it...
        let intended = if *request.method() == Method::GET && request.current_route().is_some() {
            request.full_url()
        } else {
            session.previous_url().unwrap_or_else(|| crate::url::to("/"))
        };
        session.put(INTENDED, intended);

        let page = if page.contains("://") {
            page.to_owned()
        } else {
            crate::url::to(page)
        };

        Ok(Response::new(Redirect::to(page)))
    }
}
