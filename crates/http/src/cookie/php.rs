//! `Set-Cookie` headers written the way PHP Laravel writes them.

use std::fmt::Write as _;

use http::{HeaderValue, header};
use jiff::Timestamp;

use super::parse_set_cookie;
use crate::error::Result;
use crate::http::{Middleware, Next, Request, Response};

/// How far in the past Symfony dates the `expires` attribute of a cookie it deletes: one year and one second.
const DELETED_EXPIRES_AGO: i64 = 31_536_001;

/// How far in the past Laravel's `Cookie::forget` dates a removal cookie: 2,628,000 minutes, about five years.
const FORGOTTEN_EXPIRES_AGO: i64 = 2_628_000 * 60;

/// Writes every `Set-Cookie` header on the response the way PHP Laravel writes it, as Symfony's
/// `Cookie` turns into a header, so a client that compares the headers byte for byte sees the
/// same cookies.
///
/// The cookies keep their names, values, and attributes. Only the way they're written changes:
///
/// - Attribute names are lowercase, in the order `expires`, `Max-Age`, `path`, `domain`, `secure`,
///   `httponly`, `samesite`, and `partitioned`, and the `SameSite` value is lowercase too.
/// - A cookie with a lifetime has both `expires` and `Max-Age`, whichever one it was given.
/// - The value is percent-encoded like PHP's `rawurlencode`, which leaves only letters, digits,
///   `-`, `_`, `.`, and `~` as they are.
/// - A cookie with an empty value is sent as `name=deleted; expires=<a year ago>; Max-Age=0` with
///   its other attributes.
/// - A cookie that the response removes but that still has a value, such as a removal that
///   [`EncryptCookies`](super::EncryptCookies) encrypted, expires 2,628,000 minutes ago, as
///   Laravel's `Cookie::forget` dates it.
///
/// So removing the session cookie at noon on 10 December 2026 sends
/// `laravel_session=deleted; expires=Wed, 10 Dec 2025 11:59:59 GMT; Max-Age=0; path=/; httponly; samesite=lax`.
///
/// Add it to the global middleware, so it sees every cookie, the encrypted ones included:
///
/// ```
/// use laravel::Application;
/// use laravel::cookie::PhpCookieHeaders;
///
/// Application::configure().with_middleware(|middleware, _| {
///     middleware.append(PhpCookieHeaders);
/// });
/// ```
///
/// A header that isn't a valid cookie is left as it is.
#[derive(Debug, Clone, Copy, Default)]
pub struct PhpCookieHeaders;

impl Middleware for PhpCookieHeaders {
    async fn handle(&self, request: Request, next: Next) -> Result<Response> {
        let mut response = next.run(request).await;
        let header::Entry::Occupied(entry) = response.headers_mut().entry(header::SET_COOKIE) else {
            return Ok(response);
        };

        let (_, values) = entry.remove_entry_mult();
        let values: Vec<HeaderValue> = values.collect();
        let now = crate::clock::system_timestamp();

        for value in values {
            let value = php_set_cookie(&value, now).unwrap_or(value);
            response.headers_mut().append(header::SET_COOKIE, value);
        }

        Ok(response)
    }
}

/// A `Set-Cookie` header's value as Symfony's `Cookie::__toString` writes it, or `None` when the value isn't a
/// cookie.
pub(crate) fn php_set_cookie(value: &HeaderValue, now: Timestamp) -> Option<HeaderValue> {
    let cookie = parse_set_cookie(value)?;
    let mut header = encode_name(cookie.name());
    header.push('=');

    if cookie.value().is_empty() {
        let expires = now
            .checked_sub(jiff::SignedDuration::from_secs(DELETED_EXPIRES_AGO))
            .ok()?;
        let _ = write!(header, "deleted; expires={}; Max-Age=0", http_date(expires));
    } else {
        header.push_str(&raw_url_encode(cookie.value()));

        let expires = match (cookie.max_age(), cookie.expires_datetime()) {
            (Some(max_age), _) if max_age.is_positive() => Some(
                now.checked_add(jiff::SignedDuration::from_secs(max_age.whole_seconds()))
                    .unwrap_or(Timestamp::MAX),
            ),
            (Some(_), _) => Some(
                now.checked_sub(jiff::SignedDuration::from_secs(FORGOTTEN_EXPIRES_AGO))
                    .unwrap_or(Timestamp::MIN),
            ),
            (None, Some(expires)) => Timestamp::from_second(expires.unix_timestamp()).ok(),
            (None, None) => None,
        };

        if let Some(expires) = expires {
            let max_age = (expires.as_second() - now.as_second()).max(0);
            let _ = write!(header, "; expires={}; Max-Age={max_age}", http_date(expires));
        }
    }

    if let Some(path) = cookie.path().filter(|path| !path.is_empty()) {
        header.push_str("; path=");
        header.push_str(path);
    }

    if let Some(domain) = cookie.domain().filter(|domain| !domain.is_empty()) {
        header.push_str("; domain=");
        header.push_str(domain);
    }

    if cookie.secure() == Some(true) {
        header.push_str("; secure");
    }

    if cookie.http_only() == Some(true) {
        header.push_str("; httponly");
    }

    if let Some(same_site) = cookie.same_site() {
        header.push_str("; samesite=");
        header.push_str(&same_site.to_string().to_ascii_lowercase());
    }

    if cookie.partitioned() == Some(true) {
        header.push_str("; partitioned");
    }

    HeaderValue::try_from(header).ok()
}

/// A time as PHP's `gmdate('D, d M Y H:i:s T')` writes it.
fn http_date(at: Timestamp) -> String {
    at.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

/// The name with the characters that can't appear in a cookie's name percent-encoded, as Symfony encodes them.
fn encode_name(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());

    for character in name.chars() {
        match character {
            '=' | ',' | ';' | ' ' | '\t' | '\r' | '\n' | '\u{b}' | '\u{c}' => {
                let _ = write!(encoded, "%{:02X}", character as u32);
            }
            other => encoded.push(other),
        }
    }

    encoded
}

/// The value percent-encoded like PHP's `rawurlencode`: everything except ASCII letters, digits, `-`, `_`, `.`,
/// and `~`.
fn raw_url_encode(value: &str) -> String {
    const RAW: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');

    percent_encoding::utf8_percent_encode(value, RAW).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        "2026-12-10T12:00:00Z".parse().unwrap()
    }

    fn php(value: &str) -> String {
        let value = HeaderValue::try_from(value).unwrap();

        php_set_cookie(&value, now())
            .expect("a cookie")
            .to_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn removed_cookies_are_deleted_a_year_ago() {
        assert_eq!(
            php(
                "laravel_session=; HttpOnly; SameSite=Lax; Secure; Path=/; Max-Age=0; Expires=Wed, 10 Dec 2025 12:00:00 GMT"
            ),
            "laravel_session=deleted; expires=Wed, 10 Dec 2025 11:59:59 GMT; Max-Age=0; path=/; secure; httponly; samesite=lax"
        );
    }

    #[test]
    fn a_lifetime_gives_both_expires_and_max_age() {
        assert_eq!(
            php("XSRF-TOKEN=abc%3D; Path=/; Max-Age=7200; SameSite=Lax"),
            "XSRF-TOKEN=abc%3D; expires=Thu, 10 Dec 2026 14:00:00 GMT; Max-Age=7200; path=/; samesite=lax"
        );
        assert_eq!(
            php("theme=dark; Expires=Thu, 10 Dec 2026 12:01:00 GMT; Domain=example.com"),
            "theme=dark; expires=Thu, 10 Dec 2026 12:01:00 GMT; Max-Age=60; domain=example.com"
        );
        assert_eq!(
            php("theme=dark; Expires=Thu, 10 Dec 2026 11:00:00 GMT"),
            "theme=dark; expires=Thu, 10 Dec 2026 11:00:00 GMT; Max-Age=0",
            "a past expiry has no negative Max-Age"
        );
    }

    #[test]
    fn removals_with_a_value_expire_when_laravel_forgets_them() {
        assert_eq!(
            php("tour=encrypted; Path=/; Max-Age=0; Expires=Wed, 10 Dec 2025 12:00:00 GMT"),
            "tour=encrypted; expires=Sat, 11 Dec 2021 12:00:00 GMT; Max-Age=0; path=/"
        );
    }

    #[test]
    fn cookies_that_last_until_the_browser_closes_have_no_expiry() {
        assert_eq!(
            php("theme=dark; HttpOnly; SameSite=Strict; Partitioned; Secure"),
            "theme=dark; secure; httponly; samesite=strict; partitioned"
        );
    }

    #[test]
    fn values_are_raw_url_encoded_and_names_keep_their_characters() {
        assert_eq!(
            php("a.b-c_d~e=a%20b%2Bc%2Fd~e.f-g_h%C3%A9"),
            "a.b-c_d~e=a%20b%2Bc%2Fd~e.f-g_h%C3%A9"
        );
        assert_eq!(encode_name("a b;c"), "a%20b%3Bc");
    }

    #[test]
    fn headers_that_arent_cookies_are_none() {
        assert!(php_set_cookie(&HeaderValue::from_static("no-equals-sign"), now()).is_none());
    }
}
