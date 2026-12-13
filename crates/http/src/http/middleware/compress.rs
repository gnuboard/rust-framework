//! The `CompressResponses` middleware: gzip for responses whose client accepts it.

use std::fmt;
use std::io::Write as _;
use std::sync::Arc;

use axum::body::Body;
use flate2::Compression;
use flate2::write::GzEncoder;
use http::{HeaderMap, HeaderValue, Method, header};
use http_body::Body as _;

use crate::error::Result;
use crate::http::{Middleware, Next};
use crate::http::{Request, Response};

/// The content types that compress well, which [`CompressResponses`] compresses unless it's given
/// [others](CompressResponses::types).
const TYPES: [&str; 9] = [
    "application/json",
    "text/html",
    "text/plain",
    "text/css",
    "text/javascript",
    "application/javascript",
    "application/xml",
    "text/xml",
    "image/svg+xml",
];

/// Compresses responses with gzip for clients that accept it, so an application served without a
/// web server or CDN in front of it still sends small responses.
///
/// Most applications run behind a proxy that compresses for them and don't need this
/// middleware. Add it to the global middleware when yours doesn't:
///
/// ```
/// use laravel::http::MiddlewareConfig;
/// use laravel::http::middleware::CompressResponses;
///
/// fn configure(middleware: &mut MiddlewareConfig) {
///     middleware.append(CompressResponses::new());
/// }
/// ```
///
/// A response is compressed when all of these hold:
///
/// - The request's `Accept-Encoding` accepts `gzip`, by its weights, and the request isn't a
///   `HEAD`.
/// - The response's `Content-Type` is JSON, HTML, plain text, CSS, JavaScript, XML, or SVG, or
///   one of the [types](Self::types) you list.
/// - The response has no `Content-Encoding` yet, isn't a `304` or a `206`, has no
///   `Content-Range`, and doesn't hand its body to the web server with `X-Sendfile` or
///   `X-Accel-Redirect`.
/// - The body is at least a [kilobyte](Self::min_size). A body that streams from a file must also
///   be at most [8 MB](Self::max_file_size), because the middleware reads the whole body to
///   compress it. A streamed body of unknown length, such as server-sent events, is never
///   compressed.
/// - The response isn't marked with [`CompressResponses::skip`], and neither the request nor the
///   response has a marker of a type given to [`skip_marked_with`](Self::skip_marked_with).
///
/// The compressed response has `Content-Encoding: gzip` and its new `Content-Length`, loses
/// `Accept-Ranges`, and has `-gzip` added to its `ETag`, since it's another representation. Every
/// response of a compressible type has `Vary: Accept-Encoding`, compressed or not, so shared
/// caches keep the two apart.
#[derive(Clone)]
pub struct CompressResponses {
    min_size: u64,
    max_file_size: u64,
    level: u32,
    types: Vec<String>,
    literal_vary: bool,
    markers: Vec<Marked>,
    too_large: Option<Notify>,
}

/// Hears of a file that was too large to compress.
type Notify = Arc<dyn Fn(&TooLargeToCompress) + Send + Sync>;

/// Says whether a request's or a response's extensions hold a marker type.
type Marked = fn(&http::Extensions) -> bool;

fn has_marker<T: Send + Sync + 'static>(extensions: &http::Extensions) -> bool {
    extensions.get::<T>().is_some()
}

/// Marks a response that [`CompressResponses`] must leave as it is.
#[derive(Debug, Clone, Copy)]
struct Skip;

/// A response that [`CompressResponses`] left uncompressed only because its body, which streams
/// from a file, is larger than [`max_file_size`](CompressResponses::max_file_size). The function
/// given to [`CompressResponses::on_too_large`] receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TooLargeToCompress {
    /// The path of the request, such as `/downloads/report.csv`.
    pub path: String,
    /// The size of the response's body in bytes, from its `Content-Length`.
    pub size: u64,
    /// The largest file body the middleware compresses, in bytes.
    pub limit: u64,
}

impl fmt::Debug for CompressResponses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompressResponses")
            .field("min_size", &self.min_size)
            .field("max_file_size", &self.max_file_size)
            .field("level", &self.level)
            .field("types", &self.types)
            .field("literal_vary", &self.literal_vary)
            .field("markers", &self.markers.len())
            .field("on_too_large", &self.too_large.is_some())
            .finish()
    }
}

impl Default for CompressResponses {
    fn default() -> Self {
        Self::new()
    }
}

impl CompressResponses {
    /// Compress bodies of at least a kilobyte, and file bodies of at most 8 MB, at gzip's level 6.
    #[must_use]
    pub fn new() -> Self {
        Self {
            min_size: 1024,
            max_file_size: 8 * 1024 * 1024,
            level: 6,
            types: TYPES.iter().map(|kind| (*kind).to_owned()).collect(),
            literal_vary: false,
            markers: Vec::new(),
            too_large: None,
        }
    }

    /// Leave bodies smaller than `bytes` uncompressed, since compressing them costs more than it
    /// saves. The default is 1024.
    #[must_use]
    pub const fn min_size(mut self, bytes: u64) -> Self {
        self.min_size = bytes;
        self
    }

    /// Leave bodies that stream from a file and are larger than `bytes` uncompressed, so one
    /// large download can't fill memory. The default is 8 MB.
    #[must_use]
    pub const fn max_file_size(mut self, bytes: u64) -> Self {
        self.max_file_size = bytes;
        self
    }

    /// Compress at this gzip level, from 1, the fastest, to 9, the smallest. The default is 6.
    ///
    /// # Panics
    ///
    /// Panics when `level` isn't from 1 to 9.
    #[must_use]
    #[track_caller]
    pub const fn level(mut self, level: u32) -> Self {
        assert!(level >= 1 && level <= 9, "a gzip level is from 1 to 9");
        self.level = level;
        self
    }

    /// Compress responses of these content types instead of the default ones. A response's type
    /// matches when its `Content-Type` contains one of them, so `application/json` also matches
    /// `application/json; charset=utf-8`.
    #[must_use]
    pub fn types<I, S>(mut self, types: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.types = types.into_iter().map(Into::into).collect();
        self
    }

    /// Decide whether a response's `Vary` header already lists `Accept-Encoding` by looking for
    /// those letters as written, as PHP's `str_contains($vary, 'Accept-Encoding')` does. A header
    /// that lists `accept-encoding` in another case, or `*`, then still gets `, Accept-Encoding`
    /// added. Without it, the middleware compares the header's names without case and leaves a
    /// header with `*` alone.
    ///
    /// Use it when responses must match, byte for byte, those of a PHP application that adds the
    /// header that way.
    #[must_use]
    pub const fn literal_vary(mut self) -> Self {
        self.literal_vary = true;
        self
    }

    /// Leave a response uncompressed when its extensions, or its request's, hold a value of type
    /// `T`. Use it for a marker type of your own, which code that can't name this middleware puts
    /// on a response, or which an earlier middleware puts on a request. The response still has
    /// `Vary: Accept-Encoding` when its type is compressible.
    ///
    /// ```
    /// use laravel::http::Response;
    /// use laravel::http::middleware::CompressResponses;
    ///
    /// #[derive(Clone)]
    /// pub struct Uncompressed;
    ///
    /// fn upload(bytes: Vec<u8>) -> Response {
    ///     let mut response = Response::new(bytes);
    ///     response.extensions_mut().insert(Uncompressed);
    ///     response
    /// }
    ///
    /// let compress = CompressResponses::new().skip_marked_with::<Uncompressed>();
    /// ```
    #[must_use]
    pub fn skip_marked_with<T: Send + Sync + 'static>(mut self) -> Self {
        self.markers.push(has_marker::<T>);
        self
    }

    /// Call `notify` for each response that the middleware leaves uncompressed only because its
    /// body, which streams from a file, is larger than [`max_file_size`](Self::max_file_size),
    /// such as to log the request while you look for the cause of a slow download.
    ///
    /// ```
    /// use laravel::http::middleware::CompressResponses;
    ///
    /// let compress = CompressResponses::new().on_too_large(|response| {
    ///     tracing::debug!(
    ///         path = %response.path,
    ///         size = response.size,
    ///         limit = response.limit,
    ///         "a file was too large to compress"
    ///     );
    /// });
    /// ```
    #[must_use]
    pub fn on_too_large(mut self, notify: impl Fn(&TooLargeToCompress) + Send + Sync + 'static) -> Self {
        self.too_large = Some(Arc::new(notify));
        self
    }

    /// Adds `Accept-Encoding` to the `Vary` header of a response whose `Content-Type` is one the
    /// middleware compresses, as the middleware does for every response it sees. Call it for a
    /// response that's built where the middleware doesn't run.
    pub fn vary(&self, headers: &mut HeaderMap) {
        if self.compresses_type_of(headers) {
            self.vary_by_accept_encoding(headers);
        }
    }

    fn vary_by_accept_encoding(&self, headers: &mut HeaderMap) {
        if self.literal_vary {
            vary_by_accept_encoding_literally(headers);
        } else {
            vary_by_accept_encoding(headers);
        }
    }

    /// Marks a response that mustn't be compressed, such as a file a user uploaded or a feed
    /// that readers fetch without decoding. The response still has `Vary: Accept-Encoding` when
    /// its type is compressible.
    ///
    /// ```
    /// use laravel::http::Response;
    /// use laravel::http::middleware::CompressResponses;
    ///
    /// fn feed(xml: String) -> Response {
    ///     CompressResponses::skip(Response::new(xml).with_header("content-type", "application/xml"))
    /// }
    /// ```
    pub fn skip(mut response: Response) -> Response {
        response.extensions_mut().insert(Skip);
        response
    }

    /// Whether a response of this `Content-Type` is one the middleware compresses.
    #[must_use]
    pub fn compresses(&self, content_type: &str) -> bool {
        self.types.iter().any(|kind| content_type.contains(kind.as_str()))
    }

    fn compresses_type_of(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|content_type| self.compresses(content_type))
    }

    /// Whether to compress the response, and how many bytes of body to read for it.
    fn size_to_compress(&self, request: &Facts, response: &Response) -> Option<u64> {
        let Facts {
            head,
            accept_encoding,
            marked,
            path,
        } = request;
        let headers = response.headers();
        let status = response.status().as_u16();
        if response.extensions().get::<Skip>().is_some()
            || *marked
            || self.markers.iter().any(|holds| holds(response.extensions()))
            || *head
            || headers.contains_key("x-sendfile")
            || headers.contains_key("x-accel-redirect")
            || headers.contains_key(header::CONTENT_ENCODING)
            || headers.contains_key(header::CONTENT_RANGE)
            || matches!(status, 206 | 304)
            || !accepts_gzip(accept_encoding)
            || !self.compresses_type_of(headers)
        {
            return None;
        }

        // A body in memory knows its size. A file streams, and says its size in `Content-Length`.
        if let Some(size) = response.body().size_hint().exact() {
            return (size >= self.min_size).then_some(size);
        }
        let length: u64 = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse().ok())?;
        if length > self.max_file_size
            && let Some(notify) = &self.too_large
        {
            notify(&TooLargeToCompress {
                path: path.clone().unwrap_or_default(),
                size: length,
                limit: self.max_file_size,
            });
        }
        (self.min_size..=self.max_file_size).contains(&length).then_some(length)
    }
}

/// What the middleware reads from a request before it passes the request on.
struct Facts {
    head: bool,
    accept_encoding: String,
    /// Whether the request has a marker that keeps its response uncompressed.
    marked: bool,
    /// The request's path, when a function wants to hear of files too large to compress.
    path: Option<String>,
}

impl Middleware for CompressResponses {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let facts = Facts {
            head: *request.method() == Method::HEAD,
            accept_encoding: request.header(header::ACCEPT_ENCODING).unwrap_or_default().to_owned(),
            marked: self.markers.iter().any(|holds| holds(&request.parts().extensions)),
            path: self.too_large.is_some().then(|| request.path().to_owned()),
        };

        let mut response = next.run(request).await;
        self.vary(response.headers_mut());
        let Some(size) = self.size_to_compress(&facts, &response) else {
            return Ok(response);
        };

        let body = std::mem::replace(response.body_mut(), Body::empty());
        let content = axum::body::to_bytes(body, usize::try_from(size).unwrap_or(usize::MAX))
            .await
            .map_err(|error| crate::error::fail(format!("a response body couldn't be read to compress it: {error}")))?;
        let Some(compressed) = gzip(&content, self.level) else {
            *response.body_mut() = Body::from(content);
            return Ok(response);
        };

        let length = compressed.len();
        *response.body_mut() = Body::from(compressed);
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        // The ranges and the entity tag belong to the uncompressed representation.
        headers.remove(header::ACCEPT_RANGES);
        mark_etag(headers);

        Ok(response)
    }
}

fn gzip(content: &[u8], level: u32) -> Option<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(content.len() / 2), Compression::new(level));
    encoder.write_all(content).ok()?;
    encoder.finish().ok()
}

/// The characters PHP's `trim` removes, which surround the codings and parameters of a header.
const PADDING: [char; 6] = [' ', '\t', '\n', '\r', '\0', '\x0B'];

/// The characters that may surround the `=` of a weight, which are those of a regular
/// expression's `\s`.
fn is_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\n' | '\x0B' | '\x0C' | '\r')
}

/// Whether an `Accept-Encoding` header accepts gzip, by the weights of RFC 9110: `q=0` refuses a
/// coding, `*` stands for every coding the header doesn't name, `x-gzip` is gzip, and the lowest
/// weight given for a coding applies. A weight that isn't `0` to `1` with up to three decimals is
/// ignored.
fn accepts_gzip(accept_encoding: &str) -> bool {
    let mut gzip: Option<f32> = None;
    let mut wildcard: Option<f32> = None;

    for member in accept_encoding.split(',') {
        let mut parts = member.split(';').map(|part| part.trim_matches(PADDING));
        let coding = parts.next().unwrap_or_default().to_ascii_lowercase();
        if coding.is_empty() {
            continue;
        }
        let weight = parts.filter_map(weight).reduce(f32::min).unwrap_or(1.0);
        match coding.as_str() {
            "gzip" | "x-gzip" => gzip = Some(gzip.map_or(weight, |lowest| lowest.min(weight))),
            "*" => wildcard = Some(wildcard.map_or(weight, |lowest| lowest.min(weight))),
            _ => {}
        }
    }

    gzip.or(wildcard).is_some_and(|weight| weight > 0.0)
}

/// The weight a parameter such as `q=0.5` gives, or `None` for another parameter or a malformed weight.
fn weight(parameter: &str) -> Option<f32> {
    let value = parameter
        .strip_prefix(['q', 'Q'])?
        .trim_start_matches(is_space)
        .strip_prefix('=')?
        .trim_start_matches(is_space);
    let valid = match value.as_bytes() {
        [b'0' | b'1'] => true,
        [b'0', b'.', fraction @ ..] => (1..=3).contains(&fraction.len()) && fraction.iter().all(u8::is_ascii_digit),
        [b'1', b'.', fraction @ ..] => (1..=3).contains(&fraction.len()) && fraction.iter().all(|digit| *digit == b'0'),
        _ => false,
    };

    valid.then(|| value.parse().ok()).flatten()
}

/// Adds `-gzip` to a quoted entity tag, since the compressed body is another representation.
fn mark_etag(headers: &mut HeaderMap) {
    let Some(etag) = headers.get(header::ETAG).and_then(|value| value.to_str().ok()) else {
        return;
    };
    if etag.contains("-gzip\"") {
        return;
    }
    let Some(stem) = etag.strip_suffix('"') else {
        return;
    };
    if let Ok(marked) = HeaderValue::from_str(&format!("{stem}-gzip\"")) {
        headers.insert(header::ETAG, marked);
    }
}

/// Adds `Accept-Encoding` to the response's `Vary`, unless it's there.
fn vary_by_accept_encoding(headers: &mut HeaderMap) {
    let listed: Vec<&str> = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    if listed.is_empty() {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        return;
    }
    let joined = listed.join(", ");
    if joined
        .split(',')
        .any(|name| name.trim().eq_ignore_ascii_case("accept-encoding") || name.trim() == "*")
    {
        return;
    }
    if let Ok(value) = HeaderValue::from_str(&format!("{joined}, Accept-Encoding")) {
        headers.insert(header::VARY, value);
    }
}

/// Adds `Accept-Encoding` to the response's `Vary`, unless the header has those letters as written.
fn vary_by_accept_encoding_literally(headers: &mut HeaderMap) {
    let listed: Vec<&str> = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    let joined = listed.join(", ");
    if joined.is_empty() {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        return;
    }
    if joined.contains("Accept-Encoding") {
        return;
    }
    if let Ok(value) = HeaderValue::from_str(&format!("{joined}, Accept-Encoding")) {
        headers.insert(header::VARY, value);
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::plain("gzip", true)]
    #[case::among_others("br, gzip;q=0.8, deflate", true)]
    #[case::x_gzip("x-gzip", true)]
    #[case::uppercase("GZIP", true)]
    #[case::wildcard("br, *", true)]
    #[case::refused("gzip;q=0", false)]
    #[case::refused_with_decimals("gzip; q=0.000", false)]
    #[case::refused_beside_a_wildcard("gzip;q=0, *", false)]
    #[case::wildcard_refused("*;q=0", false)]
    #[case::the_lowest_weight_applies("gzip, gzip;q=0", false)]
    #[case::a_malformed_weight_is_ignored("gzip;q=2", true)]
    #[case::other_codings("br, deflate", false)]
    #[case::none("", false)]
    #[case::identity("identity", false)]
    fn accept_encoding_is_read_by_its_weights(#[case] header: &str, #[case] accepts: bool) {
        assert_eq!(accepts_gzip(header), accepts, "{header}");
    }

    #[test]
    fn vary_gains_accept_encoding_once() {
        let mut headers = HeaderMap::new();
        vary_by_accept_encoding(&mut headers);
        assert_eq!(headers["vary"], "Accept-Encoding");
        vary_by_accept_encoding(&mut headers);
        assert_eq!(headers["vary"], "Accept-Encoding");

        let mut headers = HeaderMap::new();
        headers.insert("vary", "Origin".parse().unwrap());
        vary_by_accept_encoding(&mut headers);
        assert_eq!(headers["vary"], "Origin, Accept-Encoding");

        let mut headers = HeaderMap::new();
        headers.insert("vary", "origin, accept-encoding".parse().unwrap());
        vary_by_accept_encoding(&mut headers);
        assert_eq!(headers["vary"], "origin, accept-encoding");
    }

    #[test]
    fn a_literal_vary_looks_for_the_letters_as_written() {
        let vary = |existing: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("vary", existing.parse().unwrap());
            vary_by_accept_encoding_literally(&mut headers);
            headers["vary"].to_str().unwrap().to_owned()
        };

        assert_eq!(vary("Origin"), "Origin, Accept-Encoding");
        assert_eq!(vary("Origin, Accept-Encoding"), "Origin, Accept-Encoding");
        assert_eq!(vary("accept-encoding"), "accept-encoding, Accept-Encoding");
        assert_eq!(vary("*"), "*, Accept-Encoding");
        assert_eq!(vary("X-Accept-Encoding-Hint"), "X-Accept-Encoding-Hint");

        let mut headers = HeaderMap::new();
        vary_by_accept_encoding_literally(&mut headers);
        assert_eq!(headers["vary"], "Accept-Encoding");
    }

    #[test]
    fn a_quoted_entity_tag_is_marked_once() {
        let mut headers = HeaderMap::new();
        headers.insert("etag", "\"abc\"".parse().unwrap());
        mark_etag(&mut headers);
        mark_etag(&mut headers);
        assert_eq!(headers["etag"], "\"abc-gzip\"");

        headers.insert("etag", "W/\"abc\"".parse().unwrap());
        mark_etag(&mut headers);
        assert_eq!(headers["etag"], "W/\"abc-gzip\"");
    }
}
