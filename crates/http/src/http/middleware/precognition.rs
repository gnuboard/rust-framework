//! Precognitive requests, which validate a form before it's submitted.

use http::{HeaderMap, HeaderValue, StatusCode, header};

use crate::error::{Error, Result};
use crate::http::{Middleware, Next, Request, Response};
use crate::routing::precognition::Precognition;

const PRECOGNITION: &str = "precognition";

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
/// as `email,address.city`, where `*` stands for one segment, as in `contacts.*.email`. Only the
/// listed fields' rules run, and when they pass the response is the `204`.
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
/// Unlike [`Route::precognitive`](crate::routing::Route::precognitive), which answers only `POST`,
/// `PUT`, and `PATCH` requests and rejects a precognitive request to any other route with a `400`,
/// this middleware answers every method, and a route without it ignores the header, as PHP Laravel
/// does.
///
/// A handler that validates inside its body, such as with
/// [`Request::validate`], doesn't run for a precognitive request either, so validate with an
/// argument on a route that takes them. [`Request::is_precognitive`] tells middleware that runs
/// after this one whether the request is precognitive.
#[derive(Debug, Clone, Copy, Default)]
pub struct HandlePrecognitiveRequests;

/// Marks a request that [`HandlePrecognitiveRequests`] made precognitive, whatever its method.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AnyMethod;

/// The error that ends a precognitive request whose listed fields are all valid, when
/// [`Request::validate`] checks them. It renders as the empty `204` of a successful precognitive
/// request.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, thiserror::Error)]
#[error("The precognitive request succeeded.")]
pub(crate) struct PrecognitionSucceeded;

impl PrecognitionSucceeded {
    #[track_caller]
    pub(crate) fn error() -> Error {
        Error::new(StatusCode::NO_CONTENT, Self)
    }
}

/// The built-in rendering of [`PrecognitionSucceeded`].
pub(crate) fn render_success(
    error: &Error,
    _request: &Request,
    _status: StatusCode,
) -> Option<axum::response::Response> {
    error.downcast_ref::<PrecognitionSucceeded>()?;

    Some(crate::routing::precognition::success())
}

impl Middleware for HandlePrecognitiveRequests {
    async fn handle(&self, mut request: Request, next: Next) -> Result<Response> {
        if !request.is_attempting_precognition() {
            let mut response = next.run(request).await;
            vary_by_precognition(response.headers_mut());

            return Ok(response);
        }

        request.extensions_mut().insert(Precognition);
        request.extensions_mut().insert(AnyMethod);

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
