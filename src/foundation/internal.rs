//! Requests that the application sends to its own routes while it handles another.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use ::url::Url;
use axum::body::Body;
use axum::extract::ConnectInfo;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::kernel::{Depth, Inside, depth_of};
use crate::context::{Context, Internals};
use crate::error::{Error, Result};

/// The response body that [`InternalRequest::send`] reads unless the request sets its own limit.
const DEFAULT_LIMIT: usize = 16 * 1024 * 1024;

/// How deep internal requests may nest, so a route that requests itself fails instead of never
/// answering.
const MAX_DEPTH: u8 = 4;

/// A request that the application sends to one of its own routes, without leaving the process, as
/// PHP Laravel's `app(Kernel::class)->handle(Request::create(..))` does.
///
/// Use it when a page is built from what the application's API answers. The request passes through
/// the kernel, the global middleware, and the route's middleware, as a client's request does, so
/// the API's own authentication, permissions, and rate limits decide the response.
///
/// ```no_run
/// use laravel::foundation::InternalRequest;
/// use serde_json::Value;
///
/// # async fn example() -> laravel::Result<()> {
/// let response = InternalRequest::get("/api/posts")
///     .query([("page", "2")])
///     .header("accept", "application/json")
///     .send()
///     .await?;
///
/// if response.status() == 200 {
///     let posts: Value = response.json()?;
/// }
/// # Ok(())
/// # }
/// ```
///
/// The two requests share only what a client can't choose. The internal request has the outer
/// request's scheme, host, and client address, so rate limits count it against the same client.
/// Outside a request, such as in a command, it has those of `APP_URL` and the address `127.0.0.1`.
/// Nothing else crosses in either direction: the internal request has its own
/// [context](crate::context), with its own [request ID](crate::http::RequestId), `once` values,
/// session, and logged-in user, and it has none of the outer request's headers and cookies. Add
/// what the route needs with [`header`](Self::header), [`acting_as`](Self::acting_as), and
/// [`extension`](Self::extension). Cookies that the response sets stay in the response.
///
/// The internal request doesn't join a database transaction that's open around it. It can't see
/// the transaction's rows, and it waits for rows the transaction has locked, so send it outside
/// transactions.
#[must_use = "an internal request does nothing until it's sent"]
pub struct InternalRequest {
    method: Method,
    path: String,
    query: String,
    headers: HeaderMap,
    body: Bytes,
    extensions: http::Extensions,
    limit: usize,
    /// The first value that couldn't be used, which `send` returns.
    problem: Option<Error>,
}

impl InternalRequest {
    /// A request for `path`, which starts with `/` and may have a query string.
    pub fn new(method: Method, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            query: String::new(),
            headers: HeaderMap::new(),
            body: Bytes::new(),
            extensions: http::Extensions::new(),
            limit: DEFAULT_LIMIT,
            problem: None,
        }
    }

    /// A `GET` request for `path`.
    pub fn get(path: impl Into<String>) -> Self {
        Self::new(Method::GET, path)
    }

    /// A `POST` request to `path`.
    pub fn post(path: impl Into<String>) -> Self {
        Self::new(Method::POST, path)
    }

    /// A `PUT` request to `path`.
    pub fn put(path: impl Into<String>) -> Self {
        Self::new(Method::PUT, path)
    }

    /// A `PATCH` request to `path`.
    pub fn patch(path: impl Into<String>) -> Self {
        Self::new(Method::PATCH, path)
    }

    /// A `DELETE` request to `path`.
    pub fn delete(path: impl Into<String>) -> Self {
        Self::new(Method::DELETE, path)
    }

    /// Add parameters to the query string, after any in the path.
    pub fn query(mut self, parameters: impl Serialize) -> Self {
        match serde_urlencoded::to_string(parameters) {
            Ok(parameters) => {
                if !self.query.is_empty() && !parameters.is_empty() {
                    self.query.push('&');
                }
                self.query.push_str(&parameters);
            }
            Err(error) => self.fail(error.into()),
        }
        self
    }

    /// Set a header, replacing any header with the same name.
    ///
    /// The `Host` header and the `Forwarded` and `X-Forwarded-*` headers are left out, since the
    /// outer request decides the host and the client's address.
    pub fn header(mut self, name: &str, value: impl AsRef<str>) -> Self {
        match (HeaderName::try_from(name), HeaderValue::try_from(value.as_ref())) {
            (Ok(name), Ok(value)) => {
                self.headers.insert(name, value);
            }
            // The value may be a credential, so the message names only the header...
            _ => self.fail(Error::msg(format!(
                "the internal request's `{}` header isn't valid",
                name.escape_debug()
            ))),
        }
        self
    }

    /// Send a JSON body, and ask for a JSON response.
    pub fn json(mut self, body: impl Serialize) -> Self {
        match serde_json::to_vec(&body) {
            Ok(body) => self.body = body.into(),
            Err(error) => self.fail(error.into()),
        }
        let json = HeaderValue::from_static("application/json");
        self.headers.insert(header::CONTENT_TYPE, json.clone());
        self.headers.insert(header::ACCEPT, json);
        self
    }

    /// Send a body exactly as given. Set its `content-type` with [`header`](Self::header).
    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = body.into();
        self
    }

    /// Send the request as `user`, for the guard that authenticates the user's type, as PHP
    /// Laravel's `Auth::guard(..)->setUser(..)` does before a request.
    ///
    /// The route's `Authenticate` middleware lets the request through without running a
    /// [request guard](crate::auth::Authenticate::via), so check that the user may act before you
    /// pass them, such as by passing the outer request's logged-in user.
    pub fn acting_as<U: crate::auth::Authenticatable>(mut self, user: &U) -> Self {
        crate::auth::RequestUser::acting_as(&mut self.extensions, user.clone());
        self
    }

    /// Add a value to the request's extensions, for the route's middleware to read with
    /// [`Request::extension`](crate::http::Request::extension). A client can't send one, so it may
    /// carry what the middleware should trust.
    pub fn extension<T: Clone + Send + Sync + 'static>(mut self, value: T) -> Self {
        self.extensions.insert(value);
        self
    }

    /// Fail when the response's body is larger than this many bytes, instead of 16 MB.
    pub const fn limit_response(mut self, bytes: usize) -> Self {
        self.limit = bytes;
        self
    }

    fn fail(&mut self, problem: Error) {
        self.problem.get_or_insert(problem);
    }

    /// Send the request, and read the whole response.
    ///
    /// Any response is an `Ok`, including a `404` or the `500` of a handler that failed, whose
    /// error has been reported. [`on_finish`](crate::context::on_finish) callbacks that the route
    /// registered have run by then, and [background tasks](crate::task::background) that it started
    /// keep running. When this future is dropped, such as because the outer request timed out,
    /// the internal request stops too.
    ///
    /// # Errors
    ///
    /// Fails when the path doesn't start with `/` or isn't valid in a URL, when a header or body
    /// can't be sent, when internal requests are nested more than 4 deep, or when the response's
    /// body ends early or is larger than [its limit](Self::limit_response).
    ///
    /// # Panics
    ///
    /// Panics outside a request, a command, a job, or an
    /// [`Application::scope`](crate::Application::scope).
    pub async fn send(self) -> Result<InternalResponse> {
        let context = Context::expect("laravel::foundation::InternalRequest::send()");
        let limit = self.limit;
        // Leave out the query string, which may hold a token...
        let target = format!("{} {}", self.method, self.path_alone());
        let request = self.build(&context)?;

        let response = context
            .part::<Inside>()
            .run(request)
            .await
            .ok_or_else(|| Error::msg("the application can't handle requests yet"))?;

        let (parts, body) = response.into_parts();
        let body = Limited::new(body, limit)
            .collect()
            .await
            .map_err(|error| {
                if error.is::<LengthLimitError>() {
                    Error::msg(format!("the response to `{target}` is larger than {limit} bytes"))
                } else {
                    Error::msg(format!("the response to `{target}` ended early: {error}"))
                }
            })?
            .to_bytes();

        Ok(InternalResponse {
            status: parts.status,
            headers: parts.headers,
            body,
        })
    }

    fn path_alone(&self) -> &str {
        self.path.split(['?', '#']).next().unwrap_or_default()
    }

    fn build(mut self, context: &Context) -> Result<axum::extract::Request> {
        if let Some(problem) = self.problem.take() {
            return Err(problem);
        }
        if !self.path.starts_with('/') {
            return Err(Error::msg(format!(
                "an internal request's path starts with `/`, unlike `{}`",
                self.path_alone()
            )));
        }
        let depth = depth_of(context) + 1;
        if depth > MAX_DEPTH {
            return Err(Error::msg(format!(
                "`{}` is inside more than {MAX_DEPTH} internal requests, which is likely a route that requests itself",
                self.path_alone()
            )));
        }

        let origin = if context.is_request() {
            context.origin().to_owned()
        } else {
            // `APP_URL` may have a path, which routes don't...
            Url::parse(context.origin())?.origin().ascii_serialization()
        };
        let mut uri = format!("{origin}{}", self.path);
        if !self.query.is_empty() {
            uri.push(if self.path.contains('?') { '&' } else { '?' });
            uri.push_str(&self.query);
        }
        let uri: http::Uri = uri
            .parse()
            .map_err(|_| Error::msg(format!("`{}` isn't a valid path", self.path_alone())))?;

        let mut headers = self.headers;
        for name in FORWARDED_HEADERS {
            headers.remove(name);
        }
        headers.remove(header::HOST);
        if let Some(host) = uri.authority() {
            headers.insert(header::HOST, HeaderValue::try_from(host.as_str())?);
        }
        if self.body.is_empty() {
            headers.remove(header::CONTENT_LENGTH);
        } else {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(self.body.len()));
        }

        let mut extensions = self.extensions;
        let client = crate::errors::client_address(context).unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        extensions.insert(ConnectInfo(SocketAddr::new(client, 0)));
        extensions.insert(Depth(depth));

        let mut request = axum::extract::Request::new(Body::from(self.body));
        *request.method_mut() = self.method;
        *request.uri_mut() = uri;
        *request.headers_mut() = headers;
        *request.extensions_mut() = extensions;

        Ok(request)
    }
}

const FORWARDED_HEADERS: [&str; 6] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-forwarded-proto",
];

/// Shows the method and path without the query string, headers, and body, which may hold
/// credentials.
impl fmt::Debug for InternalRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InternalRequest")
            .field("method", &self.method)
            .field("path", &self.path_alone())
            .finish_non_exhaustive()
    }
}

/// The response to an [`InternalRequest`], with its whole body.
#[derive(Clone)]
pub struct InternalResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl InternalResponse {
    /// The response's status.
    #[must_use]
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    /// Whether the status is a `2xx`.
    #[must_use]
    pub fn is_success(&self) -> bool {
        self.status.is_success()
    }

    /// The response's headers.
    #[must_use]
    pub const fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// A header's value, or `None` when the response doesn't have it or it isn't text.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    /// The response's body.
    #[must_use]
    pub const fn body(&self) -> &Bytes {
        &self.body
    }

    /// The response's body as text, with `�` in place of bytes that aren't UTF-8.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The response's body, read from JSON.
    ///
    /// # Errors
    ///
    /// Fails when the body isn't JSON for a `T`.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_json::from_slice(&self.body)?)
    }
}

/// Shows the status and the body's size, without the headers and the body, which may hold
/// credentials.
impl fmt::Debug for InternalResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InternalResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// Whether the current request is an [`InternalRequest`], so a route can refuse to be called from
/// inside the application, such as one that logs a user in to the session.
///
/// Returns `false` outside a request.
#[must_use]
pub fn is_internal_request() -> bool {
    Context::with_current(|context| depth_of(context) > 0).unwrap_or(false)
}
