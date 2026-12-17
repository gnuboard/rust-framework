//! Cache control and conditional responses.

use std::time::Duration;

use axum::body::Body;
use http::{HeaderValue, Method, StatusCode, header};
use http_body_util::BodyExt;
use jiff::{Timestamp, ZonedDateTimeArithmetic};
use sha2::{Digest, Sha256};

use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// Sets `Cache-Control` on the responses of the routes it's attached to. With
/// [`etag`](CacheHeaders::etag), it also tags responses so browsers and CDNs can revalidate them
/// with a `304 Not Modified`.
///
/// ```
/// # use laravel::routing::Router;
/// use laravel::http::middleware::CacheHeaders;
/// use laravel::time::ToSpan;
///
/// # async fn pricing() {}
/// # fn routes(route: &mut Router) {
/// route
///     .get("/pricing", pricing)
///     .middleware(CacheHeaders::new().public().max_age(5.minutes()).etag());
/// # }
/// ```
///
/// The middleware changes only successful responses to `GET` and `HEAD` requests, so error pages
/// are never cached. A `Cache-Control` header that the handler sets itself wins, unless the
/// middleware is [`merging`](CacheHeaders::merging).
///
/// With [`last_modified`](CacheHeaders::last_modified), the response says when it last changed,
/// and a request whose `If-Modified-Since` header names that time or a later one gets a
/// `304 Not Modified` response with no body.
///
/// With `etag`, a `200` response whose body is in memory and at most 1 MB gets an `ETag` computed
/// from its contents, unless it already has one. A request whose `If-None-Match` header lists that
/// tag gets a `304 Not Modified` response with no body. An Inertia page gets its tag once it's
/// rendered. Streamed responses and files get no tag. [`etag_value`](CacheHeaders::etag_value)
/// tags every successful response with a tag of your own instead.
///
/// The `web` group sets cookies on its responses, such as the session cookie, and shared caches
/// shouldn't keep a response that sets cookies. Use `public` only on routes outside the `web`
/// group.
#[derive(Debug, Clone, Default)]
#[must_use = "cache headers do nothing unless they're added as middleware"]
pub struct CacheHeaders {
    visibility: Option<Visibility>,
    no_cache: bool,
    no_store: bool,
    must_revalidate: bool,
    max_age: Option<Duration>,
    s_maxage: Option<Duration>,
    immutable: bool,
    no_transform: bool,
    proxy_revalidate: bool,
    stale_while_revalidate: Option<Duration>,
    stale_if_error: Option<Duration>,
    etag: bool,
    given_etag: Option<HeaderValue>,
    last_modified: Option<Timestamp>,
    merge: bool,
    revalidate: bool,
}

#[derive(Debug, Clone, Copy)]
enum Visibility {
    Public,
    Private,
}

impl CacheHeaders {
    /// Cache headers with no directives. Until you add a directive, the middleware sets no
    /// `Cache-Control` header.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `public`, so shared caches such as CDNs may keep the response. Replaces
    /// [`private`](Self::private).
    pub fn public(mut self) -> Self {
        self.visibility = Some(Visibility::Public);
        self
    }

    /// Add `private`, so only the user's own browser may keep the response. Replaces
    /// [`public`](Self::public).
    pub fn private(mut self) -> Self {
        self.visibility = Some(Visibility::Private);
        self
    }

    /// Add `no-cache`, so caches must check with the server before using a kept response.
    pub fn no_cache(mut self) -> Self {
        self.no_cache = true;
        self
    }

    /// Add `no-store`, so caches must not keep the response at all.
    pub fn no_store(mut self) -> Self {
        self.no_store = true;
        self
    }

    /// Add `must-revalidate`, so caches must check with the server once the response is stale.
    pub fn must_revalidate(mut self) -> Self {
        self.must_revalidate = true;
        self
    }

    /// Add `immutable`, for a response that never changes while it's fresh, such as a versioned
    /// asset.
    pub fn immutable(mut self) -> Self {
        self.immutable = true;
        self
    }

    /// Add `no-transform`, so proxies must not change the response, such as by recompressing an
    /// image.
    pub fn no_transform(mut self) -> Self {
        self.no_transform = true;
        self
    }

    /// Add `proxy-revalidate`, so shared caches must check with the server once the response is
    /// stale. Unlike [`must_revalidate`](Self::must_revalidate), it doesn't bind browsers.
    pub fn proxy_revalidate(mut self) -> Self {
        self.proxy_revalidate = true;
        self
    }

    /// Set `max-age`, how long the response stays fresh, such as `5.minutes()`. The header holds
    /// whole seconds, rounded down. When you call this more than once, the last age wins.
    pub fn max_age(mut self, age: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.max_age = Some(crate::clock::exact_duration(age));
        self
    }

    /// Set `s-maxage`, how long the response stays fresh in shared caches such as CDNs. The header
    /// holds whole seconds, rounded down. When you call this more than once, the last age wins.
    pub fn s_maxage(mut self, age: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.s_maxage = Some(crate::clock::exact_duration(age));
        self
    }

    /// Set `stale-while-revalidate`, how long after the response goes stale a cache may still serve
    /// it while it fetches a new one in the background. The header holds whole seconds, rounded
    /// down. When you call this more than once, the last age wins.
    ///
    /// ```
    /// use laravel::http::middleware::CacheHeaders;
    /// use laravel::time::ToSpan;
    ///
    /// let headers = CacheHeaders::new()
    ///     .public()
    ///     .max_age(5.minutes())
    ///     .stale_while_revalidate(1.minute())
    ///     .stale_if_error(1.day());
    /// ```
    pub fn stale_while_revalidate(mut self, age: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.stale_while_revalidate = Some(crate::clock::exact_duration(age));
        self
    }

    /// Set `stale-if-error`, how long after the response goes stale a cache may still serve it when
    /// the server answers with an error. The header holds whole seconds, rounded down. When you
    /// call this more than once, the last age wins.
    pub fn stale_if_error(mut self, age: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.stale_if_error = Some(crate::clock::exact_duration(age));
        self
    }

    /// Give responses an `ETag` computed from their contents, and answer a request whose
    /// `If-None-Match` header lists that tag with a `304 Not Modified`.
    pub const fn etag(mut self) -> Self {
        self.etag = true;
        self
    }

    /// Give every response this `ETag`, such as a release's version, and answer a request whose
    /// `If-None-Match` header lists it with a `304 Not Modified`, as PHP Laravel's `etag=value`
    /// option does.
    ///
    /// The tag is put in double quotes unless it has them already, as `"v2"` and the weak tag
    /// `W/"v2"` do. It replaces an `ETag` that the handler set, and [`etag`](Self::etag) computes
    /// none beside it. Streamed responses, files, and responses of any size get it too.
    ///
    /// ```
    /// use laravel::http::middleware::CacheHeaders;
    ///
    /// let headers = CacheHeaders::new().public().etag_value("v2");
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the tag can't be a header's value, such as one with a line break. Routes are
    /// registered when the application starts, so this panic happens at startup.
    #[track_caller]
    pub fn etag_value(mut self, tag: impl AsRef<str>) -> Self {
        let tag = tag.as_ref();
        let quoted = if tag.starts_with('"') || tag.starts_with("W/\"") {
            tag.to_owned()
        } else {
            format!("\"{tag}\"")
        };
        match HeaderValue::from_str(&quoted) {
            Ok(value) => self.given_etag = Some(value),
            Err(_) => panic!("`{}` isn't a valid ETag", tag.escape_debug()),
        }
        self
    }

    /// Send `Last-Modified` with the time the response last changed, as PHP Laravel's
    /// `last_modified` option does, and answer a request whose `If-Modified-Since` header names
    /// that time or a later one with a `304 Not Modified`. The header holds whole seconds.
    ///
    /// A request that also sends `If-None-Match` is compared by its tags alone when the response
    /// has an `ETag`, as HTTP says. The time replaces a `Last-Modified` header that the handler
    /// set.
    ///
    /// ```
    /// use laravel::http::middleware::CacheHeaders;
    /// use laravel::time::Timestamp;
    ///
    /// let headers = CacheHeaders::new().public().last_modified(Timestamp::UNIX_EPOCH);
    /// ```
    pub fn last_modified(mut self, time: impl Into<Timestamp>) -> Self {
        self.last_modified = Some(time.into());
        self
    }

    /// Add the directives to a `Cache-Control` header that the handler set, as PHP Laravel does,
    /// instead of leaving the handler's header as it is. A directive of the middleware replaces
    /// the handler's directive of the same name, and `public` and `private` replace each other.
    pub const fn merging(mut self) -> Self {
        self.merge = true;
        self
    }

    /// Compare the request with any `ETag` or `Last-Modified` header of the response, including
    /// one that the handler set, and leave a response without a body as it is, both as PHP Laravel
    /// does.
    ///
    /// Without this, only the tag and the time that the middleware itself adds can answer a request
    /// with a `304 Not Modified`, and an empty response gets its `Cache-Control` header too.
    ///
    /// ```
    /// use laravel::http::middleware::CacheHeaders;
    ///
    /// let headers = CacheHeaders::new().public().merging().revalidating();
    /// ```
    pub const fn revalidating(mut self) -> Self {
        self.revalidate = true;
        self
    }

    /// The middleware's directives, each with its value if it has one.
    fn directives(&self) -> Vec<(&'static str, Option<String>)> {
        let mut directives = Vec::new();
        match self.visibility {
            Some(Visibility::Public) => directives.push(("public", None)),
            Some(Visibility::Private) => directives.push(("private", None)),
            None => {}
        }
        let flags = [
            (self.no_cache, "no-cache"),
            (self.no_store, "no-store"),
            (self.must_revalidate, "must-revalidate"),
        ];
        directives.extend(flags.into_iter().filter(|(set, _)| *set).map(|(_, flag)| (flag, None)));
        if let Some(age) = self.max_age {
            directives.push(("max-age", Some(age.as_secs().to_string())));
        }
        if let Some(age) = self.s_maxage {
            directives.push(("s-maxage", Some(age.as_secs().to_string())));
        }
        if self.immutable {
            directives.push(("immutable", None));
        }
        if self.no_transform {
            directives.push(("no-transform", None));
        }
        if self.proxy_revalidate {
            directives.push(("proxy-revalidate", None));
        }
        if let Some(age) = self.stale_while_revalidate {
            directives.push(("stale-while-revalidate", Some(age.as_secs().to_string())));
        }
        if let Some(age) = self.stale_if_error {
            directives.push(("stale-if-error", Some(age.as_secs().to_string())));
        }

        directives
    }

    fn cache_control(&self) -> String {
        write_directives(
            self.directives()
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value)),
        )
    }

    /// The handler's `Cache-Control` value `existing` with the middleware's directives added.
    fn merged_cache_control(&self, existing: &str) -> String {
        let mut merged: Vec<(String, Option<String>)> = Vec::new();
        for part in split_outside_quotes(existing, ',') {
            let mut pair = split_outside_quotes(&part, '=').into_iter();
            if let Some(name) = pair.next().filter(|name| !name.is_empty()) {
                merged.push((name.to_ascii_lowercase(), pair.next()));
            }
        }
        for (name, value) in self.directives() {
            let replaced = match name {
                "public" => "private",
                "private" => "public",
                _ => "",
            };
            merged.retain(|(existing, _)| existing != replaced);
            match merged.iter_mut().find(|(existing, _)| existing == name) {
                Some(directive) => directive.1 = value,
                None => merged.push((name.to_owned(), value)),
            }
        }

        write_directives(merged.into_iter())
    }
}

fn write_directives(directives: impl Iterator<Item = (String, Option<String>)>) -> String {
    directives
        .map(|(name, value)| match value {
            Some(value) => format!("{name}={value}"),
            None => name,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Gives every response the `Cache-Control` header that a Laravel response has, as Symfony's
/// response headers write it.
///
/// A response without the header gets `no-cache, private`, or `private, must-revalidate` when it
/// has a `Last-Modified` or `Expires` header. A response with the header gets its directives in
/// order of name, with a duplicate directive's last value, and gets `private` added unless it has
/// `public`, `private`, or `s-maxage`. So `no-store, max-age=0` becomes
/// `max-age=0, no-store, private`.
///
/// Add it to the global middleware, so it sees every response, error responses included:
///
/// ```
/// use laravel::Application;
/// use laravel::http::middleware::NormalizeCacheControl;
///
/// Application::configure().with_middleware(|middleware, _| {
///     middleware.append(NormalizeCacheControl);
/// });
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct NormalizeCacheControl;

impl Middleware for NormalizeCacheControl {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let mut response = next.run(request).await;
        let headers = response.headers();
        let validators = headers.contains_key(header::LAST_MODIFIED) || headers.contains_key(header::EXPIRES);
        let directives: Vec<&str> = headers
            .get_all(header::CACHE_CONTROL)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        let value = normalized_cache_control(&directives.join(", "), validators);
        if let Ok(value) = HeaderValue::try_from(value) {
            response.headers_mut().insert(header::CACHE_CONTROL, value);
        }

        Ok(response)
    }
}

/// A `Cache-Control` value as Symfony's response headers write it.
pub(crate) fn normalized_cache_control(header: &str, validators: bool) -> String {
    let mut directives = std::collections::BTreeMap::new();
    for part in split_outside_quotes(header, ',') {
        let mut pair = split_outside_quotes(&part, '=').into_iter();
        let Some(name) = pair
            .next()
            .map(|name| name.to_ascii_lowercase())
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        directives.insert(name, pair.next().map(|value| unquote(&value)));
    }
    if directives.is_empty() {
        return if validators {
            "private, must-revalidate"
        } else {
            "no-cache, private"
        }
        .to_owned();
    }

    let mut parts: Vec<String> = directives
        .iter()
        .map(|(name, value)| match value {
            Some(value) => format!("{name}={}", quote(value)),
            None => name.clone(),
        })
        .collect();
    if !["public", "private", "s-maxage"]
        .iter()
        .any(|name| directives.contains_key(*name))
    {
        parts.push("private".to_owned());
    }

    parts.join(", ")
}

/// The trimmed parts of `text` between separators that aren't inside double quotes.
fn split_outside_quotes(text: &str, separator: char) -> Vec<String> {
    let mut parts = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for character in text.chars() {
        let part = parts.last_mut().expect("there's always a part");
        if escaped {
            escaped = false;
        } else if character == '\\' && quoted {
            escaped = true;
        } else if character == '"' {
            quoted = !quoted;
        } else if character == separator && !quoted {
            parts.push(String::new());
            continue;
        }
        part.push(character);
    }

    parts.into_iter().map(|part| part.trim().to_owned()).collect()
}

fn unquote(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"').and_then(|value| value.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut unquoted = String::with_capacity(inner.len());
    let mut escaped = false;
    for character in inner.chars() {
        if character == '\\' && !escaped {
            escaped = true;
            continue;
        }
        escaped = false;
        unquoted.push(character);
    }

    unquoted
}

/// A directive's value, quoted unless it's a token, as Symfony's `HeaderUtils::quote` does.
fn quote(value: &str) -> String {
    let token = !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "!#$%&'*.^_`|~-".contains(character));
    if token {
        return value.to_owned();
    }

    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

const ETAG_LIMIT: u64 = 1024 * 1024;

impl Middleware for CacheHeaders {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let cacheable = matches!(*request.method(), Method::GET | Method::HEAD);
        let if_none_match = request.header(header::IF_NONE_MATCH).map(str::to_owned);
        let if_modified_since = request.header(header::IF_MODIFIED_SINCE).and_then(parse_http_date);

        let mut response = next.run(request).await;
        if !cacheable || !response.status().is_success() {
            return Ok(response);
        }
        // An Inertia page has no body yet, since it's rendered after the route's middleware...
        #[cfg(feature = "inertia")]
        let unrendered = ::inertia::axum::is_render(&response);
        #[cfg(not(feature = "inertia"))]
        let unrendered = false;
        let revalidate = self.revalidate && !unrendered;
        if revalidate && http_body::Body::size_hint(response.body()).exact() == Some(0) {
            return Ok(response);
        }

        let own: Vec<&str> = response
            .headers()
            .get_all(header::CACHE_CONTROL)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect();
        let cache_control = match (own.is_empty(), self.merge) {
            (true, _) => self.cache_control(),
            (false, true) => self.merged_cache_control(&own.join(", ")),
            (false, false) => String::new(),
        };
        if !cache_control.is_empty()
            && let Ok(value) = HeaderValue::try_from(cache_control)
        {
            response.headers_mut().insert(header::CACHE_CONTROL, value);
        }

        if let Some(last_modified) = self.last_modified
            && let Some(value) = http_date(last_modified)
        {
            response.headers_mut().insert(header::LAST_MODIFIED, value);
        }

        if self.etag || self.given_etag.is_some() {
            // Inertia renders its page after the route's middleware, so tag the page after rendering...
            #[cfg(feature = "inertia")]
            if unrendered {
                response.extensions_mut().insert(PendingEtag {
                    given: self.given_etag.clone(),
                    if_none_match,
                });
                return Ok(response);
            }

            response = match &self.given_etag {
                Some(etag) => tag_as(response, etag, if_none_match.as_deref()),
                None => tag(response, if_none_match.as_deref()).await?,
            };
        }

        if revalidate && response.status() != StatusCode::NOT_MODIFIED {
            return Ok(if is_current(&response, if_none_match.as_deref(), if_modified_since) {
                not_modified(response)
            } else {
                response
            });
        }

        // The tags decide when the request sends them and the response has one...
        let tags_decide = if_none_match.is_some() && response.headers().contains_key(header::ETAG);
        match (self.last_modified, if_modified_since) {
            (Some(last_modified), Some(since))
                if !tags_decide
                    && response.status() != StatusCode::NOT_MODIFIED
                    && since.as_second() >= last_modified.as_second() =>
            {
                Ok(not_modified(response))
            }
            _ => Ok(response),
        }
    }
}

/// Whether the request's copy is the response that its `ETag` or, when the request sends no tags or
/// the response has none, its `Last-Modified` header names.
fn is_current(response: &Response, if_none_match: Option<&str>, if_modified_since: Option<Timestamp>) -> bool {
    let header = |name: header::HeaderName| response.headers().get(name).and_then(|value| value.to_str().ok());
    if let (Some(tags), Some(etag)) = (if_none_match, header(header::ETAG)) {
        return matches_etag(tags, etag.trim_start_matches("W/"));
    }

    match (
        if_modified_since,
        header(header::LAST_MODIFIED).and_then(parse_http_date),
    ) {
        (Some(since), Some(last_modified)) => since.as_second() >= last_modified.as_second(),
        _ => false,
    }
}

/// A time as an HTTP header writes it, such as `Sun, 06 Nov 1994 08:49:37 GMT`.
fn http_date(time: Timestamp) -> Option<HeaderValue> {
    let date = jiff::fmt::rfc2822::DateTimePrinter::new()
        .timestamp_to_rfc9110_string(&time)
        .ok()?;

    HeaderValue::try_from(date).ok()
}

/// The time an HTTP date header names, or `None` when it isn't a date, which a conditional
/// request ignores.
fn parse_http_date(value: &str) -> Option<Timestamp> {
    jiff::fmt::rfc2822::DateTimeParser::new().parse_timestamp(value).ok()
}

/// The `304 Not Modified` answer in place of `response`, without its body and the headers that
/// describe the body, as Symfony's `setNotModified` leaves it.
fn not_modified(response: Response) -> Response {
    let (mut parts, _) = response.into_http().into_parts();
    parts.status = StatusCode::NOT_MODIFIED;
    for name in [
        header::ALLOW,
        header::CONTENT_ENCODING,
        header::CONTENT_LANGUAGE,
        header::CONTENT_LENGTH,
        header::HeaderName::from_static("content-md5"),
        header::CONTENT_TYPE,
        header::LAST_MODIFIED,
    ] {
        parts.headers.remove(name);
    }

    Response::from_http(http::Response::from_parts(parts, Body::empty()))
}

#[cfg(feature = "inertia")]
#[derive(Debug, Clone)]
struct PendingEtag {
    given: Option<HeaderValue>,
    if_none_match: Option<String>,
}

#[cfg(feature = "inertia")]
pub(crate) async fn tag_rendered(mut response: Response) -> Result<Response> {
    match response.extensions_mut().remove::<PendingEtag>() {
        Some(PendingEtag {
            given: Some(etag),
            if_none_match,
        }) => Ok(tag_as(response, &etag, if_none_match.as_deref())),
        Some(PendingEtag {
            given: None,
            if_none_match,
        }) => tag(response, if_none_match.as_deref()).await,
        None => Ok(response),
    }
}

/// The response with the tag `etag`, or `304 Not Modified` when the request lists that tag.
fn tag_as(mut response: Response, etag: &HeaderValue, if_none_match: Option<&str>) -> Response {
    response.headers_mut().insert(header::ETAG, etag.clone());

    let matches = match (if_none_match, etag.to_str()) {
        (Some(tags), Ok(etag)) => matches_etag(tags, etag.trim_start_matches("W/")),
        _ => false,
    };
    if matches { not_modified(response) } else { response }
}

async fn tag(response: Response, if_none_match: Option<&str>) -> Result<Response> {
    let in_memory = http_body::Body::size_hint(response.body())
        .exact()
        .is_some_and(|length| length <= ETAG_LIMIT);
    if response.status() != StatusCode::OK || !in_memory || response.headers().contains_key(header::ETAG) {
        return Ok(response);
    }

    let (mut parts, body) = response.into_http().into_parts();
    let bytes = body.collect().await.map(http_body_util::Collected::to_bytes)?;
    let etag = format!("\"{}\"", hex::encode(&Sha256::digest(&bytes)[..16]));
    parts
        .headers
        .insert(header::ETAG, HeaderValue::try_from(etag.as_str())?);

    if if_none_match.is_some_and(|tags| matches_etag(tags, &etag)) {
        parts.status = StatusCode::NOT_MODIFIED;
        for name in [header::CONTENT_LENGTH, header::CONTENT_TYPE, header::CONTENT_ENCODING] {
            parts.headers.remove(name);
        }
        return Ok(Response::from_http(http::Response::from_parts(parts, Body::empty())));
    }

    Ok(Response::from_http(http::Response::from_parts(
        parts,
        Body::from(bytes),
    )))
}

/// Whether an `If-None-Match` list matches the tag, either with `*` or with the tag itself. Weak
/// and strong tags both match, because `If-None-Match` uses weak comparison.
fn matches_etag(tags: &str, etag: &str) -> bool {
    tags.split(',')
        .map(|tag| tag.trim().trim_start_matches("W/"))
        .any(|tag| tag == "*" || tag == etag)
}
