//! Precognitive requests, which validate a form before it's submitted.

use std::sync::Arc;

use http::{HeaderMap, HeaderValue, StatusCode, header};

use crate::error::{Error, Result};
use crate::http::{Middleware, Next, Request, Response};

const PRECOGNITION: &str = "precognition";
const VALIDATE_ONLY: &str = "precognition-validate-only";
const SUCCESS: &str = "precognition-success";

/// Middleware that answers precognitive requests, which ask what a request would do without
/// doing it, as PHP Laravel's `precognitive` middleware does. A frontend sends one to validate a
/// form while the user fills it in.
///
/// A request with the header `Precognition: true` runs the route's middleware and extracts the
/// handler's arguments, so a [`Valid<T>`](crate::validation::Valid) or
/// [`ValidRequest<T>`](crate::validation::ValidRequest) argument validates the input. The handler
/// itself doesn't run. When every argument extracts, the response is an empty `204` with the
/// header `Precognition-Success: true`. Otherwise it's the response the request would have got,
/// such as a `422` with the validation errors.
///
/// A `Precognition-Validate-Only` header lists the fields to validate, separated by commas, such
/// as `email,address.city`. The other fields' errors are left out, and when the listed fields
/// have none the response is the `204`.
///
/// Every response of a precognitive request has the header `Precognition: true`, and every
/// response that passes through the middleware has `Precognition` added to its `Vary` header, so
/// caches keep the two kinds of response apart.
///
/// ```no_run
/// # use laravel::routing::Router;
/// # async fn store() {}
/// use laravel::http::middleware::HandlePrecognitiveRequests;
///
/// # fn routes(route: &mut Router) {
/// route.post("/users", store).middleware(HandlePrecognitiveRequests);
/// # }
/// ```
///
/// A handler that validates inside its body, such as with
/// [`Request::validate`], doesn't run for a precognitive request either, so validate with an
/// argument on a route that takes them. [`Request::is_precognitive`] tells middleware that runs
/// after this one whether the request is precognitive.
#[derive(Debug, Clone, Copy, Default)]
pub struct HandlePrecognitiveRequests;

/// Marks a request as precognitive, with the fields that it asks to validate, if it lists any.
#[derive(Debug, Clone)]
pub(crate) struct Precognitive {
    pub(crate) only: Option<Arc<[String]>>,
}

impl Precognitive {
    /// Whether the handler of the request with these extensions must not run.
    pub(crate) fn applies(extensions: &http::Extensions) -> bool {
        extensions.get::<Self>().is_some()
    }
}

/// The error that ends a precognitive request whose listed fields are all valid. It renders as
/// the empty `204` of a successful precognitive request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, thiserror::Error)]
#[error("The precognitive request succeeded.")]
pub(crate) struct PrecognitionSucceeded;

impl PrecognitionSucceeded {
    #[track_caller]
    pub(crate) fn error() -> Error {
        Error::new(StatusCode::NO_CONTENT, Self)
    }
}

/// The response of a precognitive request that would have reached its handler.
pub(crate) fn success() -> axum::response::Response {
    let mut response = axum::response::Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    response.headers_mut().insert(SUCCESS, HeaderValue::from_static("true"));

    response
}

/// The built-in rendering of [`PrecognitionSucceeded`].
pub(crate) fn render_success(
    error: &Error,
    _request: &Request,
    _status: StatusCode,
) -> Option<axum::response::Response> {
    error.downcast_ref::<PrecognitionSucceeded>()?;

    Some(success())
}

impl Middleware for HandlePrecognitiveRequests {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        if request.header(PRECOGNITION) != Some("true") {
            let mut response = next.run(request).await;
            vary_by_precognition(response.headers_mut());

            return Ok(response);
        }

        let only = request
            .header(VALIDATE_ONLY)
            .map(|fields| fields.split(',').map(str::to_owned).collect());
        request.extensions_mut().insert(Precognitive { only });

        let mut response = next.run(request).await;
        response
            .headers_mut()
            .insert(PRECOGNITION, HeaderValue::from_static("true"));
        vary_by_precognition(response.headers_mut());

        Ok(response)
    }
}

/// Adds `Precognition` to the `Vary` header as PHP Laravel does: after the header's first value,
/// in one value that replaces the others.
fn vary_by_precognition(headers: &mut HeaderMap) {
    let value = match headers.get(header::VARY).and_then(|value| value.to_str().ok()) {
        Some(vary) if !vary.is_empty() => format!("{vary}, Precognition"),
        _ => "Precognition".to_owned(),
    };
    if let Ok(value) = HeaderValue::try_from(value) {
        headers.insert(header::VARY, value);
    }
}

impl Request {
    /// Whether the request is precognitive: it has the header `Precognition: true`, and
    /// [`HandlePrecognitiveRequests`] has seen it. A precognitive request's handler doesn't run.
    #[must_use]
    pub fn is_precognitive(&self) -> bool {
        self.extension::<Precognitive>().is_some()
    }

    /// The fields a precognitive request asks to validate, when it lists them.
    pub(crate) fn precognition_fields(&self) -> Option<Arc<[String]>> {
        self.extension::<Precognitive>()?.only.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precognition_follows_the_first_vary_value() {
        let mut headers = HeaderMap::new();
        vary_by_precognition(&mut headers);
        assert_eq!(headers[header::VARY], "Precognition");

        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        headers.append(header::VARY, HeaderValue::from_static("Origin"));
        vary_by_precognition(&mut headers);

        let values: Vec<_> = headers.get_all(header::VARY).iter().collect();
        assert_eq!(values, ["Accept-Encoding, Precognition"]);
    }
}
