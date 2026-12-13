//! The middleware that validates signed URLs.

use super::signed::InvalidSignature;
use crate::error::{Error, Result};
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Rejects requests whose URL isn't [signed](crate::url::signed_route), or whose signature has
/// expired, with a `403 Forbidden`.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::ValidateSignature;
///
/// # async fn unsubscribe() {}
/// # fn routes(route: &mut Router) {
/// route.get("/unsubscribe/{user}", unsubscribe).middleware(ValidateSignature);
/// # }
/// ```
///
/// To allow specific query parameters to be added or changed, such as `utm_source`, use
/// [`ValidateSignature::ignore`].
///
/// The error is an [`InvalidSignature`](crate::url::InvalidSignature), which says whether the link
/// expired or was never valid. When the link expired, you may render a page that offers a new one.
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidateSignature;

impl ValidateSignature {
    /// Allow these query parameters to be added or changed, such as the `utm_source` that an email
    /// service adds to links. Your handler can't trust their values. The middleware always
    /// validates `expires`, even when you list it.
    ///
    /// ```
    /// # use laravel::routing::Router;
    /// use laravel::http::middleware::ValidateSignature;
    ///
    /// # async fn unsubscribe() {}
    /// # fn routes(route: &mut Router) {
    /// route
    ///     .get("/unsubscribe/{user}", unsubscribe)
    ///     .middleware(ValidateSignature::ignore(["utm_source", "utm_campaign"]));
    /// # }
    /// ```
    #[must_use]
    pub fn ignore<I, S>(parameters: I) -> ValidateSignatureIgnoring
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        ValidateSignatureIgnoring {
            ignore: parameters.into_iter().map(Into::into).collect(),
            relative: false,
            hide_expiry: false,
        }
    }

    /// Validate a signature that covers only the path and the query string, not the scheme and
    /// host, as PHP Laravel's `signed:relative` middleware does. Use it for URLs that PHP Laravel
    /// signed with `absolute: false`, which stay valid when the application's domain changes.
    ///
    /// ```
    /// # use laravel::routing::Router;
    /// use laravel::http::middleware::ValidateSignature;
    ///
    /// # async fn unsubscribe() {}
    /// # fn routes(route: &mut Router) {
    /// route
    ///     .get("/unsubscribe/{user}", unsubscribe)
    ///     .middleware(ValidateSignature::relative());
    /// # }
    /// ```
    #[must_use]
    pub fn relative() -> ValidateSignatureIgnoring {
        ValidateSignatureIgnoring {
            ignore: Vec::new(),
            relative: true,
            hide_expiry: false,
        }
    }

    /// Answer a link that has expired as one whose signature is wrong: with
    /// [`InvalidSignature::Incorrect`](crate::url::InvalidSignature::Incorrect), whose message is
    /// `Invalid signature.`, as PHP Laravel's `signed` middleware does. The response then doesn't
    /// tell a visitor that the link was once valid.
    ///
    /// ```
    /// # use laravel::routing::Router;
    /// use laravel::http::middleware::ValidateSignature;
    ///
    /// # async fn unsubscribe() {}
    /// # fn routes(route: &mut Router) {
    /// route
    ///     .get("/unsubscribe/{user}", unsubscribe)
    ///     .middleware(ValidateSignature::hiding_expiry());
    /// # }
    /// ```
    #[must_use]
    pub const fn hiding_expiry() -> ValidateSignatureIgnoring {
        ValidateSignatureIgnoring {
            ignore: Vec::new(),
            relative: false,
            hide_expiry: true,
        }
    }
}

impl Middleware for ValidateSignature {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        request
            .validate_signature(&[])
            .map_err(|invalid| Error::new(403, invalid))?;

        Ok(next.run(request).await)
    }
}

/// Validates signed URLs while ignoring specific query parameters. See
/// [`ValidateSignature::ignore`].
#[derive(Debug, Clone, Default)]
pub struct ValidateSignatureIgnoring {
    ignore: Vec<String>,
    relative: bool,
    hide_expiry: bool,
}

impl ValidateSignatureIgnoring {
    /// Allow additional query parameters to be added or changed.
    #[must_use]
    pub fn ignore<I, S>(mut self, parameters: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.ignore.extend(parameters.into_iter().map(Into::into));
        self
    }

    /// Validate a signature that covers only the path and the query string, as
    /// [`ValidateSignature::relative`] does.
    #[must_use]
    pub const fn relative(mut self) -> Self {
        self.relative = true;
        self
    }

    /// Answer an expired link as one whose signature is wrong, as
    /// [`ValidateSignature::hiding_expiry`] does.
    #[must_use]
    pub const fn hiding_expiry(mut self) -> Self {
        self.hide_expiry = true;
        self
    }
}

impl Middleware for ValidateSignatureIgnoring {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let valid = if self.relative {
            request.validate_relative_signature(&self.ignore)
        } else {
            request.validate_signature(&self.ignore)
        };
        valid.map_err(|invalid| {
            let invalid = if self.hide_expiry {
                InvalidSignature::Incorrect
            } else {
                invalid
            };

            Error::new(403, invalid)
        })?;

        Ok(next.run(request).await)
    }
}
