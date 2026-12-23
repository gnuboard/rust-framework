//! The `cors` configuration section. The section reads no environment variables, so change it in
//! a config file.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use http::{HeaderName, HeaderValue, Method};

use crate::time::ExactDuration;

/// Cross-origin resource sharing (CORS), which controls the other origins whose browser code may
/// call the application.
///
/// For example, a single-page app on another domain might call the application's API.
///
/// | Field | Default |
/// | --- | --- |
/// | `paths` | `api/*` |
/// | `host_paths` | none |
/// | `origins` | any |
/// | `origin_patterns` | none |
/// | `methods` | any |
/// | `headers` | any |
/// | `exposed_headers` | none |
/// | `max_age` | none |
/// | `credentials` | `false` |
///
/// ```
/// use laravel::config::Config;
/// use laravel::config::cors::Allowed;
///
/// fn configure(config: &mut Config) {
///     config.cors.origins = Allowed::only(["https://app.example.com", "https://*.example.org"]);
///     config.cors.credentials = true;
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cors {
    /// The paths that answer cross-origin requests, such as `api/*`, where `*` is a wildcard.
    /// Leading and trailing slashes are ignored.
    ///
    /// With the `HandleCors::like_php_laravel` middleware, a pattern may also match the whole URL,
    /// such as `https://api.example.com/api/*` or `*/api/*`.
    pub paths: Vec<String>,
    /// The paths for requests to one host, by the host's name in lowercase and without a port, such
    /// as `api.example.com`. A host listed here uses its own paths in place of
    /// [`paths`](Self::paths), so an empty list turns cross-origin requests off for the host.
    ///
    /// ```
    /// use laravel::config::Config;
    ///
    /// fn configure(config: &mut Config) {
    ///     config
    ///         .cors
    ///         .host_paths
    ///         .insert("api.example.com".to_owned(), vec!["*".to_owned()]);
    /// }
    /// ```
    pub host_paths: BTreeMap<String, Vec<String>>,
    /// The origins allowed to call the application. A `*` is a wildcard, as in
    /// `https://*.example.com`.
    pub origins: Allowed<HeaderValue>,
    /// Regular expressions that match more origins allowed to call the application.
    pub origin_patterns: Vec<OriginPattern>,
    /// The methods that allowed origins may use.
    pub methods: Allowed<Method>,
    /// The request headers that allowed origins may send.
    pub headers: Allowed<HeaderName>,
    /// The response headers that allowed origins' JavaScript may read.
    pub exposed_headers: Vec<HeaderName>,
    /// How long browsers may cache the response to a preflight request. `None` sends no
    /// `Access-Control-Max-Age` header.
    pub max_age: Option<ExactDuration>,
    /// Whether requests may carry cookies and credentials.
    pub credentials: bool,
}

impl Default for Cors {
    fn default() -> Self {
        Self {
            paths: vec!["api/*".to_owned()],
            host_paths: BTreeMap::new(),
            origins: Allowed::Any,
            origin_patterns: Vec::new(),
            methods: Allowed::Any,
            headers: Allowed::Any,
            exposed_headers: Vec::new(),
            max_age: None,
            credentials: false,
        }
    }
}

/// The values a CORS setting allows: any value, or only the given values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allowed<T> {
    /// Allows any value. When [`Cors::credentials`] is `true`, the response echoes the request's
    /// own origin, method, or headers instead of a wildcard, because browsers reject a wildcard
    /// alongside credentials.
    Any,
    /// Allows only these values.
    Only(Vec<T>),
}

impl<T> Allowed<T> {
    /// Returns an [`Allowed::Only`] that holds these values, converted to `T`, such as
    /// `Allowed::only(["https://app.example.com"])`.
    ///
    /// # Panics
    ///
    /// Panics when a value isn't valid, such as a header name with a space. Config files run
    /// when the application starts, so this panic happens at startup, not while the application
    /// serves requests.
    #[track_caller]
    pub fn only<I, S>(values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: TryInto<T> + fmt::Debug + Clone,
        S::Error: fmt::Debug,
    {
        let mut allowed = Vec::new();
        for value in values {
            match value.clone().try_into() {
                Ok(converted) => allowed.push(converted),
                Err(error) => panic!("`{value:?}` isn't allowed in CORS: {error:?}"),
            }
        }
        Self::Only(allowed)
    }
}

/// A regular expression that matches origins allowed to call the application, such as
/// `OriginPattern::new(r"https://(.+\.)?example\.com")`.
///
/// The pattern must match the whole origin, as if it began with `^` and ended with `$`. So the
/// pattern `https://example\.com` doesn't allow `https://example.com.attacker.dev`.
#[derive(Clone)]
pub struct OriginPattern {
    pattern: String,
    allows: Allows,
}

/// How a pattern decides on an origin.
#[derive(Clone)]
enum Allows {
    Regex(regex::Regex),
    Function(Arc<dyn Fn(&str) -> bool + Send + Sync>),
}

impl OriginPattern {
    /// Compiles a pattern in the [`regex`](https://docs.rs/regex) crate's syntax.
    ///
    /// # Panics
    ///
    /// Panics when the pattern isn't a valid regular expression. Config files run when the
    /// application starts, so this panic happens at startup, not while the application serves
    /// requests.
    #[track_caller]
    #[must_use]
    pub fn new(pattern: &str) -> Self {
        match regex::Regex::new(&format!("^(?:{pattern})$")) {
            Ok(regex) => Self {
                pattern: pattern.to_owned(),
                allows: Allows::Regex(regex),
            },
            Err(error) => panic!("`{pattern}` isn't a valid origin pattern: {error}"),
        }
    }

    /// Allows the origins that `allows` returns `true` for, for patterns that the `regex` crate
    /// doesn't take, such as a PCRE pattern with a lookahead. `pattern` names the function: two
    /// patterns with the same name are equal.
    ///
    /// ```
    /// use laravel::config::cors::OriginPattern;
    ///
    /// let pattern = OriginPattern::from_fn("example.com", |origin| origin.ends_with(".example.com"));
    ///
    /// assert!(pattern.matches("https://app.example.com"));
    /// ```
    #[must_use]
    pub fn from_fn(pattern: impl Into<String>, allows: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        Self {
            pattern: pattern.into(),
            allows: Allows::Function(Arc::new(allows)),
        }
    }

    /// Returns whether the whole origin matches the pattern.
    #[must_use]
    pub fn matches(&self, origin: &str) -> bool {
        match &self.allows {
            Allows::Regex(regex) => regex.is_match(origin),
            Allows::Function(allows) => allows(origin),
        }
    }

    /// Returns the pattern as it was given, without the anchors that `new` adds.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.pattern
    }
}

impl PartialEq for OriginPattern {
    fn eq(&self, other: &Self) -> bool {
        self.pattern == other.pattern
    }
}

impl Eq for OriginPattern {}

impl fmt::Debug for OriginPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("OriginPattern").field(&self.pattern).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_function_decides_on_origins_and_its_name_tells_patterns_apart() {
        let pattern = OriginPattern::from_fn("apps", |origin| origin == "https://app.example.com");

        assert!(pattern.matches("https://app.example.com"));
        assert!(!pattern.matches("https://app.example.com.attacker.dev"));
        assert_eq!(pattern.as_str(), "apps");
        assert_eq!(pattern, OriginPattern::from_fn("apps", |_| false));
        assert_ne!(pattern, OriginPattern::new("app"));
    }

    #[test]
    fn patterns_match_whole_origins() {
        let pattern = OriginPattern::new(r"https://(.+\.)?example\.com");

        assert!(pattern.matches("https://example.com"));
        assert!(pattern.matches("https://app.example.com"));
        assert!(!pattern.matches("https://example.com.attacker.dev"));
        assert!(!pattern.matches("http://example.com"));
    }

    #[test]
    #[should_panic(expected = "isn't a valid origin pattern")]
    fn invalid_patterns_are_mistakes() {
        let _ = OriginPattern::new("https://(example.com");
    }

    #[test]
    #[should_panic(expected = "isn't allowed in CORS")]
    fn invalid_values_are_mistakes() {
        let _ = Allowed::<HeaderName>::only(["not a header"]);
    }
}
