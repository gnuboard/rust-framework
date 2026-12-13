//! Rejecting request paths that aren't UTF-8.

use percent_encoding::percent_decode_str;

use crate::error::Result;
use crate::http::{Middleware, Next, Request, Response};

/// Middleware that rejects a request whose path, once its percent-encoding is decoded, isn't
/// valid UTF-8, such as `/%C0%AF`, as PHP Laravel's `ValidatePathEncoding` global middleware does.
/// The request gets a `400` with the message "Malformed URL." and never reaches a route.
///
/// Without it, such a request is routed like any other, so it gets a `404` unless a route's
/// pattern matches the raw path.
///
/// Add it to the start of the global middleware, so it runs before the others:
///
/// ```
/// use laravel::Application;
/// use laravel::http::middleware::ValidatePathEncoding;
///
/// Application::configure().with_middleware(|middleware, _| {
///     middleware.prepend(ValidatePathEncoding);
/// });
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidatePathEncoding;

impl Middleware for ValidatePathEncoding {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        if !decodes_to_utf8(request.path()) {
            return Err(crate::abort_with(400, "Malformed URL."));
        }

        Ok(next.run(request).await)
    }
}

fn decodes_to_utf8(path: &str) -> bool {
    !path.contains('%') || percent_decode_str(path).decode_utf8().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_decode_to_utf8_or_dont() {
        for path in [
            "/",
            "/posts/42",
            "/caf%C3%A9",
            "/%ED%95%9C%EA%B8%80",
            "/100%25",
            "/a%2Fb",
        ] {
            assert!(decodes_to_utf8(path), "{path}");
        }
        for path in ["/%C0%AF", "/%FF", "/caf%C3", "/%ED%A0%80", "/ok/%E9"] {
            assert!(!decodes_to_utf8(path), "{path}");
        }
        // A `%` that doesn't start an escape stays as it is, as PHP's `rawurldecode` leaves it...
        assert!(decodes_to_utf8("/100%"));
        assert!(decodes_to_utf8("/%zz"));
    }
}
