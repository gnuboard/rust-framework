//! HTTP Basic authentication with the session guard.

use base64::Engine as _;
use base64::alphabet::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

use crate::error::{Error, Result};
use crate::hash::Password;
use crate::http::{Middleware, Next, Request, Response};

/// Base64 as clients write it in an `Authorization` header, with or without padding.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Middleware that logs a user in with the session guard from the request's HTTP Basic
/// credentials, as PHP Laravel's `auth.basic` middleware does.
///
/// A request whose session already has a user passes. Any other request must carry an
/// `Authorization: Basic` header with a login and a password, which the middleware checks as
/// [`Auth::attempt`](super::Auth::attempt) does. The login is whatever the user provider's
/// [`find_for_login`](super::UserProvider::find_for_login) looks users up by, such as their email
/// address. Credentials that match log the user in to the session, so the route needs one, as
/// routes in the `web` group have.
///
/// A request without credentials, or with credentials that match no user, gets a `401` with a
/// `WWW-Authenticate: Basic` header, which makes a browser ask for them. The error is an
/// [`InvalidBasicCredentials`].
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn show() {}
/// use laravel::auth::AuthenticateWithBasicAuth;
///
/// # fn routes(route: &mut Router) {
/// route.get("/reports", show).middleware(AuthenticateWithBasicAuth);
/// # }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct AuthenticateWithBasicAuth;

impl Middleware for AuthenticateWithBasicAuth {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let registry = super::middleware::registry(&request).await?;
        let guard = registry.guard()?;

        if guard.authenticated(&request).await? {
            return Ok(next.run(request).await);
        }

        let credentials = request.header(http::header::AUTHORIZATION).and_then(basic_credentials);
        let Some((login, password)) = credentials else {
            return Err(invalid_credentials());
        };
        if !guard.attempt(&request, &login, &Password::from(password)).await? {
            return Err(invalid_credentials());
        }

        Ok(next.run(request).await)
    }
}

/// The `401` error of a request that [`AuthenticateWithBasicAuth`] rejects, because it has no
/// HTTP Basic credentials or because they match no user. Its response has a
/// `WWW-Authenticate: Basic` header.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, thiserror::Error)]
#[error("Invalid credentials.")]
#[non_exhaustive]
pub struct InvalidBasicCredentials;

#[track_caller]
fn invalid_credentials() -> Error {
    Error::new(401, InvalidBasicCredentials).with_header(http::header::WWW_AUTHENTICATE, "Basic")
}

/// The login and password of an `Authorization: Basic` header, as PHP reads them: the scheme in
/// any case, and the decoded value split at its first colon. A header without a login is `None`,
/// as is one whose login is `0`, which PHP counts as empty.
fn basic_credentials(header: &str) -> Option<(String, String)> {
    let scheme = header.get(..6)?;
    if !scheme.eq_ignore_ascii_case("basic ") {
        return None;
    }

    let decoded = BASE64.decode(header[6..].trim()).ok()?;
    let decoded = String::from_utf8_lossy(&decoded);
    let (login, password) = decoded.split_once(':')?;
    if login.is_empty() || login == "0" {
        return None;
    }

    Some((login.to_owned(), password.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_login_and_password_of_a_basic_header() {
        // "taylor@example.com:secret:word"
        let header = "Basic dGF5bG9yQGV4YW1wbGUuY29tOnNlY3JldDp3b3Jk";

        assert_eq!(
            basic_credentials(header),
            Some(("taylor@example.com".to_owned(), "secret:word".to_owned()))
        );
        assert_eq!(
            basic_credentials(&header.replace("Basic", "basic")),
            basic_credentials(header)
        );
    }

    #[test]
    fn padding_is_optional() {
        // "a:b" is "YTpi", and "ab:c" is "YWI6Yw==".
        assert_eq!(
            basic_credentials("Basic YWI6Yw"),
            Some(("ab".to_owned(), "c".to_owned()))
        );
        assert_eq!(basic_credentials("Basic YWI6Yw=="), basic_credentials("Basic YWI6Yw"));
    }

    #[test]
    fn headers_without_a_login_have_no_credentials() {
        // ":secret", "0:secret", and "taylor" without a colon.
        for header in [
            "Basic OnNlY3JldA==",
            "Basic MDpzZWNyZXQ=",
            "Basic dGF5bG9y",
            "Bearer dGF5bG9yOnNlY3JldA==",
            "Basic !!!",
            "Basic",
            "",
        ] {
            assert_eq!(basic_credentials(header), None, "{header}");
        }
    }
}
