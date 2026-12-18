//! Which proxies' forwarded headers the kernel trusts.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use axum::extract::ConnectInfo;
use http::header::Entry;
use http::{HeaderMap, HeaderName};
use ipnet::IpNet;

use crate::config::Config;

/// Which proxies' `X-Forwarded-*` headers to believe.
///
/// Behind a load balancer, the client's IP address, scheme, and host arrive in the
/// `X-Forwarded-For`, `X-Forwarded-Proto`, and `X-Forwarded-Host` headers. Any client can send
/// those headers, so the kernel trusts them only from the configured proxies and removes them from
/// every other request.
///
/// You configure the trusted proxies with
/// [`MiddlewareConfig::trust_proxies`](super::MiddlewareConfig::trust_proxies). The kernel applies
/// them first, before any middleware runs.
#[derive(Debug, Clone, Default)]
pub enum TrustProxies {
    #[default]
    Unset,
    All,
    Networks(Vec<IpNet>),
}

/// The client's IP address, as a trusted proxy reports it.
#[derive(Debug, Clone, Copy)]
pub struct TrustedClient(pub(crate) IpAddr);

/// The port a trusted proxy reports in `X-Forwarded-Port`, when the application reads it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ForwardedPort(pub(crate) u16);

/// The forwarded headers the kernel removed from a request, because its peer isn't a trusted
/// proxy: their names, in the order of [`FORWARDED_HEADERS`], and every value they had.
#[derive(Debug, Clone)]
pub(crate) struct RemovedForwardedHeaders {
    pub(crate) names: Arc<[HeaderName]>,
    pub(crate) values: Arc<HeaderMap>,
}

/// The proxies the running application trusts, which you can change while it runs. Get it from
/// [`trusted_proxies`].
///
/// It starts with the proxies from
/// [`MiddlewareConfig::trust_proxies`](super::MiddlewareConfig::trust_proxies). A change applies
/// to the requests that arrive after it, in this process only. Use it when the proxies come from
/// a setting that an administrator may save while the application runs:
///
/// ```no_run
/// # fn example(saved: &str) {
/// if let Err(error) = laravel::http::middleware::trusted_proxies().trust(saved.split(',')) {
///     tracing::warn!("keeping the trusted proxies: {error}");
/// }
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct TrustedProxies(Arc<RwLock<Trust>>);

#[derive(Debug, Clone)]
struct Trust {
    proxies: TrustProxies,
    laravel_cloud: bool,
    port: bool,
    asked: Option<AskProxies>,
}

/// A function that names the trusted proxies, which the kernel asks on every request. See
/// [`MiddlewareConfig::trust_proxies_asking`](super::MiddlewareConfig::trust_proxies_asking).
#[derive(Clone)]
pub(crate) struct AskProxies {
    ask: Ask,
    /// The last answer and the proxies it named, so an unchanged answer isn't parsed again.
    last: Arc<Mutex<Option<Answer>>>,
}

type Ask = Arc<dyn Fn(&Config) -> Vec<String> + Send + Sync>;

/// What the function answered, and the proxies the answer names.
type Answer = (Vec<String>, TrustProxies);

impl fmt::Debug for AskProxies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AskProxies").finish_non_exhaustive()
    }
}

impl AskProxies {
    pub(crate) fn new(ask: impl Fn(&Config) -> Vec<String> + Send + Sync + 'static) -> Self {
        Self {
            ask: Arc::new(ask),
            last: Arc::default(),
        }
    }

    /// The proxies the function names now.
    fn proxies(&self, config: &Config) -> TrustProxies {
        let answer = (self.ask)(config);
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((asked, proxies)) = &*last
            && *asked == answer
        {
            return proxies.clone();
        }

        let proxies = TrustProxies::lenient(&answer);
        *last = Some((answer, proxies.clone()));
        proxies
    }

    /// The proxies of the function's last answer, where there's no configuration to ask with.
    fn last(&self) -> Option<TrustProxies> {
        self.last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|(_, proxies)| proxies.clone())
    }
}

/// The trusted proxies an application starts with. Only the framework calls this function.
#[doc(hidden)]
pub fn trusted_proxies_of(middleware: &crate::http::MiddlewareConfig, laravel_cloud: bool) -> TrustedProxies {
    TrustedProxies(Arc::new(RwLock::new(Trust {
        proxies: middleware.proxies.clone(),
        laravel_cloud,
        port: middleware.forwarded_port,
        asked: middleware.asked_proxies.clone(),
    })))
}

/// The proxies the running application trusts, to read or change them.
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
#[must_use]
#[track_caller]
pub fn trusted_proxies() -> TrustedProxies {
    use crate::context::Internals as _;

    crate::context::Context::expect("laravel::http::middleware::trusted_proxies()")
        .part::<TrustedProxies>()
        .clone()
}

impl TrustedProxies {
    /// Trust the `X-Forwarded-*` and `Forwarded` headers from these proxies, and no others, from
    /// the next request on. Each proxy is an IP address, a network such as `10.0.0.0/8`, or `*`
    /// for the proxy that calls the application, as
    /// [`MiddlewareConfig::trust_proxies`](crate::http::MiddlewareConfig::trust_proxies) takes them. An
    /// empty list trusts no proxy.
    ///
    /// # Errors
    ///
    /// Fails with the first proxy that isn't an IP address or network. The trusted proxies stay
    /// as they were then.
    pub fn trust<I, S>(&self, proxies: I) -> Result<(), InvalidProxy>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let proxies = TrustProxies::try_at(proxies)?;
        self.0.write().unwrap_or_else(PoisonError::into_inner).proxies = proxies;
        Ok(())
    }

    /// Whether to read the port of a request's URL from a trusted proxy's `X-Forwarded-Port`
    /// header, as
    /// [`MiddlewareConfig::trust_forwarded_port`](crate::http::MiddlewareConfig::trust_forwarded_port)
    /// turns on.
    pub fn trust_forwarded_port(&self, trust: bool) {
        self.0.write().unwrap_or_else(PoisonError::into_inner).port = trust;
    }

    /// Whether a request whose peer has this address is trusted to send forwarded headers. When
    /// the application [asks for its proxies](crate::http::MiddlewareConfig::trust_proxies_asking)
    /// on every request, this is by the answer the last request got.
    #[must_use]
    pub fn trusts(&self, peer: IpAddr) -> bool {
        let trust = self.0.read().unwrap_or_else(PoisonError::into_inner);
        trust
            .current()
            .on_laravel_cloud(trust.laravel_cloud)
            .trust(peer.to_canonical())
    }

    /// Whether the application trusts any proxy.
    #[must_use]
    pub fn trusts_any(&self) -> bool {
        let trust = self.0.read().unwrap_or_else(PoisonError::into_inner);
        match trust.current() {
            TrustProxies::Unset => trust.laravel_cloud,
            TrustProxies::All => true,
            TrustProxies::Networks(networks) => !networks.is_empty(),
        }
    }

    /// Removes the forwarded headers of a request whose peer isn't trusted, and records what a
    /// trusted proxy reports, by the proxies the application last named.
    pub fn apply<B>(&self, request: &mut http::Request<B>) {
        let trust = self.0.read().unwrap_or_else(PoisonError::into_inner);
        trust
            .current()
            .on_laravel_cloud(trust.laravel_cloud)
            .apply_reading(request, trust.port);
    }

    /// The request as the kernel would read it if it trusted `proxies` instead, without changing
    /// the proxies the application trusts. Use it to try proxies before saving them, such as to
    /// show an administrator the client address and scheme that a candidate setting gives.
    ///
    /// The kernel already applied the application's own proxies to `request`, so this function
    /// first puts back the forwarded headers that the kernel removed, then applies `proxies` as the
    /// kernel does, with the application's
    /// [`trust_forwarded_port`](crate::http::MiddlewareConfig::trust_forwarded_port) setting. The
    /// returned request has the method, URL, headers, and peer address of `request`, but no body,
    /// input, session, or route, so read only what the proxies decide from it:
    /// [`ip`](crate::http::Request::ip), [`is_secure`](crate::http::Request::is_secure),
    /// [`origin`](crate::http::Request::origin), and
    /// [`removed_forwarded_headers`](crate::http::Request::removed_forwarded_headers).
    ///
    /// ```no_run
    /// use laravel::http::Request;
    /// use laravel::http::middleware::{InvalidProxy, TrustProxies, trusted_proxies};
    ///
    /// fn try_proxies(request: &Request, saved: &str) -> Result<String, InvalidProxy> {
    ///     let candidate = TrustProxies::try_at(saved.split(','))?;
    ///     let resolved = trusted_proxies().resolve_with(request, &candidate);
    ///
    ///     Ok(format!("{} {}", resolved.ip(), resolved.is_secure()))
    /// }
    /// ```
    #[must_use]
    pub fn resolve_with(&self, request: &crate::http::Request, proxies: &TrustProxies) -> crate::http::Request {
        let (laravel_cloud, port) = {
            let trust = self.0.read().unwrap_or_else(PoisonError::into_inner);
            (trust.laravel_cloud, trust.port)
        };

        let mut headers = request.headers().clone();
        for (name, value) in request.removed_forwarded_header_values() {
            headers.append(name.clone(), value.clone());
        }

        let mut resolved = http::Request::new(axum::body::Body::empty());
        *resolved.method_mut() = request.method().clone();
        *resolved.uri_mut() = request.uri().clone();
        *resolved.version_mut() = request.parts().version;
        *resolved.headers_mut() = headers;
        if let Some(peer) = request.extension::<ConnectInfo<SocketAddr>>() {
            resolved.extensions_mut().insert(*peer);
        }

        proxies
            .clone()
            .on_laravel_cloud(laravel_cloud)
            .apply_reading(&mut resolved, port);

        crate::http::Request::from_http(resolved)
    }

    /// Applies the trusted proxies as [`apply`](Self::apply) does, first asking the application's
    /// function for them when it has one. The kernel calls it before any middleware runs.
    pub fn apply_asking<B>(&self, config: &Config, request: &mut http::Request<B>) {
        let trust = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let proxies = match &trust.asked {
            Some(asked) => asked.proxies(config),
            None => trust.proxies.clone(),
        };
        proxies
            .on_laravel_cloud(trust.laravel_cloud)
            .apply_reading(request, trust.port);
    }
}

impl Trust {
    /// The proxies in effect: the last answer of the application's function when it has one and
    /// has been asked, or else the configured proxies.
    fn current(&self) -> TrustProxies {
        self.asked
            .as_ref()
            .and_then(AskProxies::last)
            .unwrap_or_else(|| self.proxies.clone())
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

/// The error returned when a proxy given to
/// [`MiddlewareConfig::try_trust_proxies`](super::pipeline::MiddlewareConfig::try_trust_proxies)
/// isn't an IP address, a network such as `10.0.0.0/8`, or `*`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` isn't an IP address or network, such as `10.0.0.0/8`")]
pub struct InvalidProxy(String);

impl TrustProxies {
    #[track_caller]
    pub(crate) fn at<I, S>(proxies: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        match Self::try_at(proxies) {
            Ok(trusted) => trusted,
            Err(error) => panic!("{error}"),
        }
    }

    /// The proxies to trust, from a list in which each proxy is an IP address, a network such as
    /// `10.0.0.0/8`, or `*` for the proxy that calls the application, as
    /// [`MiddlewareConfig::trust_proxies`](crate::http::MiddlewareConfig::trust_proxies) takes them.
    /// An empty list trusts no proxy. Pass the result to
    /// [`TrustedProxies::resolve_with`] to try the proxies on a request without trusting them.
    ///
    /// # Errors
    ///
    /// Fails with the first proxy that isn't an IP address or network.
    pub fn try_at<I, S>(proxies: I) -> Result<Self, InvalidProxy>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut networks = Vec::new();

        for proxy in proxies {
            let proxy = proxy.as_ref().trim();

            if proxy == "*" {
                return Ok(Self::All);
            }

            let network = IpNet::from_str(proxy)
                .or_else(|_| IpAddr::from_str(proxy).map(IpNet::from))
                .map_err(|_| InvalidProxy(proxy.to_owned()))?;
            networks.push(network);
        }

        Ok(Self::Networks(networks))
    }

    /// The proxies among `proxies`, leaving out any entry that isn't an IP address, a network, or
    /// `*`, as PHP Laravel matches a request's address against each entry it can read.
    fn lenient(proxies: &[String]) -> Self {
        let mut networks = Vec::new();
        for proxy in proxies {
            match Self::try_at([proxy]) {
                Ok(Self::All) => return Self::All,
                Ok(Self::Networks(parsed)) => networks.extend(parsed),
                Ok(Self::Unset) => {}
                Err(error) => crate::foundation::telemetry::logging(&error, || {
                    tracing::debug!(%error, "skipping a trusted proxy that can't be read");
                }),
            }
        }

        Self::Networks(networks)
    }

    /// On Laravel Cloud, an application that doesn't say which proxies to trust trusts the proxy
    /// that calls it, as `*` does, because it can't know the addresses of Laravel Cloud's load
    /// balancers.
    #[must_use]
    pub fn on_laravel_cloud(self, laravel_cloud: bool) -> Self {
        match self {
            Self::Unset if laravel_cloud => Self::All,
            proxies => proxies,
        }
    }

    pub fn apply<B>(&self, request: &mut http::Request<B>) {
        self.apply_reading(request, false);
    }

    /// Applies the trusted proxies, reading `X-Forwarded-Port` from a trusted proxy when `port`
    /// is set.
    fn apply_reading<B>(&self, request: &mut http::Request<B>, port: bool) {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip().to_canonical());

        if !peer.is_some_and(|peer| self.trust(peer)) {
            let mut names = Vec::new();
            let mut values = HeaderMap::new();
            for header in FORWARDED_HEADERS {
                // Keep every value of a repeated header, so the request can be read again by other
                // proxies, as `TrustedProxies::resolve_with` does...
                if let Entry::Occupied(entry) = request.headers_mut().entry(HeaderName::from_static(header)) {
                    let (name, removed) = entry.remove_entry_mult();
                    for value in removed {
                        values.append(name.clone(), value);
                    }
                    names.push(name);
                }
            }
            if !names.is_empty() {
                request.extensions_mut().insert(RemovedForwardedHeaders {
                    names: names.into(),
                    values: Arc::new(values),
                });
            }
            return;
        }

        if port {
            let reported = request
                .headers()
                .get("x-forwarded-port")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.split(',').next())
                .and_then(|value| value.trim().parse::<u16>().ok());
            if let Some(reported) = reported {
                request.extensions_mut().insert(ForwardedPort(reported));
            }
        }

        let forwarded: Vec<IpAddr> = request
            .headers()
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(forwarded_address)
            .collect();

        let proxy = |address: IpAddr| match self {
            Self::All => Some(address) == peer,
            _ => self.trust(address),
        };
        let client = forwarded
            .iter()
            .rev()
            .find(|address| !proxy(**address))
            .or_else(|| forwarded.first())
            .copied();

        if let Some(client) = client {
            request.extensions_mut().insert(TrustedClient(client));
        }
    }

    fn trust(&self, ip: IpAddr) -> bool {
        match self {
            Self::Unset => false,
            Self::All => true,
            Self::Networks(networks) => networks.iter().any(|network| network.contains(&ip)),
        }
    }
}

/// The address in an `X-Forwarded-For` entry. Proxies such as Azure's Application Gateway add the
/// client's port, as in `203.0.113.5:54321` or `[2001:db8::1]:443`, so this function removes it.
/// An IPv4 address written as IPv6, such as `::ffff:203.0.113.5`, is read as IPv4, so it matches
/// IPv4 networks. A server listening on `::` sees IPv4 clients written that way.
///
/// Returns `None` for an entry that isn't an address, so the caller skips it.
fn forwarded_address(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();

    let address = IpAddr::from_str(entry)
        .or_else(|_| SocketAddr::from_str(entry).map(|address| address.ip()))
        .or_else(|_| {
            let bracketed = entry.strip_prefix('[').and_then(|entry| entry.strip_suffix(']'));
            IpAddr::from_str(bracketed.unwrap_or_default())
        })
        .ok()?;

    Some(address.to_canonical())
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use rstest::rstest;

    use super::*;

    fn request(peer: &str) -> http::Request<Body> {
        let mut request = http::Request::get("/")
            .header("x-forwarded-proto", "https")
            .header("x-forwarded-for", "203.0.113.7, 10.0.0.2")
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer.parse().unwrap(), 4000)));
        request
    }

    #[test]
    fn untrusted_peers_lose_their_forwarded_headers_and_dont_report_the_client() {
        let mut untrusted = request("198.51.100.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut untrusted);

        assert!(untrusted.headers().get("x-forwarded-proto").is_none());
        assert!(reported_client(&untrusted).is_none());
    }

    #[test]
    fn nothing_is_trusted_by_default() {
        let mut request = request("10.0.0.1");
        TrustProxies::default().apply(&mut request);

        assert!(request.headers().get("x-forwarded-for").is_none());
    }

    #[test]
    fn trusted_peers_report_the_client() {
        let mut trusted = request("10.0.0.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut trusted);

        assert_eq!(trusted.headers()["x-forwarded-proto"], "https");
        assert_eq!(reported_client(&trusted).as_deref(), Some("203.0.113.7"));
    }

    fn reported_client(request: &http::Request<Body>) -> Option<String> {
        request
            .extensions()
            .get::<TrustedClient>()
            .map(|client| client.0.to_string())
    }

    fn client(proxies: &[&str], peer: &str, forwarded_for: &str) -> Option<String> {
        let mut request = request(peer);
        request
            .headers_mut()
            .insert("x-forwarded-for", forwarded_for.parse().unwrap());
        TrustProxies::at(proxies).apply(&mut request);

        reported_client(&request)
    }

    #[rstest]
    #[case::any_proxy_one_hop(&["*"], "10.0.0.1", "203.0.113.7", "203.0.113.7")]
    #[case::any_proxy_trusts_only_the_caller(&["*"], "10.0.0.1", "198.51.100.9, 203.0.113.7", "203.0.113.7")]
    #[case::any_proxy_skips_the_caller(&["*"], "10.0.0.1", "198.51.100.9, 203.0.113.7, 10.0.0.1", "203.0.113.7")]
    #[case::trusted_hops_are_skipped(
        &["10.0.0.0/8"],
        "10.0.0.1",
        "198.51.100.9, 203.0.113.7, 10.0.0.3, 10.0.0.2",
        "203.0.113.7"
    )]
    #[case::every_hop_trusted(&["10.0.0.0/8"], "10.0.0.1", "10.0.0.9, 10.0.0.2", "10.0.0.9")]
    #[case::ipv4_port(&["10.0.0.0/8"], "10.0.0.1", "198.51.100.9, 203.0.113.7:54321", "203.0.113.7")]
    #[case::ipv6_port(&["10.0.0.0/8"], "10.0.0.1", "[2001:db8::1]:443", "2001:db8::1")]
    #[case::bracketed_ipv6(&["10.0.0.0/8"], "10.0.0.1", "[2001:db8::1]", "2001:db8::1")]
    #[case::ipv4_written_as_ipv6(&["10.0.0.0/8"], "::ffff:10.0.0.1", "::ffff:203.0.113.7, 10.0.0.2", "203.0.113.7")]
    fn the_client_is_the_nearest_untrusted_hop(
        #[case] proxies: &[&str],
        #[case] peer: &str,
        #[case] forwarded_for: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(client(proxies, peer, forwarded_for).as_deref(), Some(expected));
    }

    #[test]
    fn the_calling_proxy_is_trusted_on_laravel_cloud() {
        let mut request = request("10.0.0.1");
        request
            .headers_mut()
            .insert("x-forwarded-for", "198.51.100.9, 203.0.113.7".parse().unwrap());
        TrustProxies::default().on_laravel_cloud(true).apply(&mut request);

        assert_eq!(reported_client(&request).as_deref(), Some("203.0.113.7"));
        assert_eq!(request.headers()["x-forwarded-proto"], "https");
    }

    #[test]
    fn the_applications_proxies_win_on_laravel_cloud() {
        let mut request = request("10.0.0.1");
        TrustProxies::at(["192.168.0.0/16"])
            .on_laravel_cloud(true)
            .apply(&mut request);

        assert!(reported_client(&request).is_none());
        assert!(request.headers().get("x-forwarded-proto").is_none());
    }

    #[test]
    fn removed_forwarded_headers_are_remembered_by_name() {
        let mut untrusted = request("198.51.100.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut untrusted);

        let removed = untrusted.extensions().get::<RemovedForwardedHeaders>().unwrap();
        let names: Vec<&str> = removed.names.iter().map(HeaderName::as_str).collect();
        assert_eq!(names, ["x-forwarded-for", "x-forwarded-proto"]);
        assert_eq!(removed.values["x-forwarded-for"], "203.0.113.7, 10.0.0.2");
        assert_eq!(removed.values["x-forwarded-proto"], "https");

        let mut trusted = request("10.0.0.1");
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut trusted);
        assert!(trusted.extensions().get::<RemovedForwardedHeaders>().is_none());
    }

    #[test]
    fn the_forwarded_port_is_read_only_on_request_and_only_from_trusted_proxies() {
        let with_port = |peer: &str, port: bool| {
            let mut request = request(peer);
            request
                .headers_mut()
                .insert("x-forwarded-port", "8443".parse().unwrap());
            TrustProxies::at(["10.0.0.0/8"]).apply_reading(&mut request, port);
            request.extensions().get::<ForwardedPort>().map(|port| port.0)
        };

        assert_eq!(with_port("10.0.0.1", true), Some(8443));
        assert_eq!(with_port("10.0.0.1", false), None);
        assert_eq!(with_port("198.51.100.1", true), None);
    }

    #[test]
    fn asked_proxies_follow_each_answer_and_skip_entries_that_cant_be_read() {
        let config = Config::default();
        let answers = Arc::new(Mutex::new(vec!["10.0.0.0/8".to_owned(), "not-an-ip".to_owned()]));
        let asked = AskProxies::new({
            let answers = Arc::clone(&answers);
            move |_| answers.lock().unwrap().clone()
        });
        let trusted = TrustedProxies(Arc::new(RwLock::new(Trust {
            proxies: TrustProxies::at(["192.168.0.0/16"]),
            laravel_cloud: false,
            port: false,
            asked: Some(asked),
        })));
        let client = |peer: &str| {
            let mut request = request(peer);
            trusted.apply_asking(&config, &mut request);
            reported_client(&request)
        };

        // Before the first request, the configured proxies stand...
        assert!(trusted.trusts("192.168.0.1".parse().unwrap()));

        assert_eq!(client("10.0.0.1").as_deref(), Some("203.0.113.7"));
        assert_eq!(client("192.168.0.1"), None);
        assert!(trusted.trusts("10.0.0.1".parse().unwrap()));
        assert!(!trusted.trusts("192.168.0.1".parse().unwrap()));

        // The very next request sees a changed answer, by which `10.0.0.2` is no proxy but the client...
        *answers.lock().unwrap() = vec!["192.168.0.0/16".to_owned()];
        assert_eq!(client("192.168.0.1").as_deref(), Some("10.0.0.2"));
        assert_eq!(client("10.0.0.1"), None);

        *answers.lock().unwrap() = Vec::new();
        assert_eq!(client("192.168.0.1"), None);
        assert!(!trusted.trusts_any());

        *answers.lock().unwrap() = vec!["*".to_owned()];
        assert_eq!(client("198.51.100.1").as_deref(), Some("10.0.0.2"));
    }

    #[test]
    fn removed_forwarded_headers_keep_every_value() {
        let mut untrusted = request("198.51.100.1");
        untrusted
            .headers_mut()
            .append("x-forwarded-for", "198.51.100.9".parse().unwrap());
        TrustProxies::at(["10.0.0.0/8"]).apply(&mut untrusted);

        let removed = untrusted.extensions().get::<RemovedForwardedHeaders>().unwrap();
        let values: Vec<&str> = removed
            .values
            .get_all("x-forwarded-for")
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect();
        assert_eq!(values, ["203.0.113.7, 10.0.0.2", "198.51.100.9"]);
        assert!(untrusted.headers().get("x-forwarded-for").is_none());
    }

    fn trusting(port: bool) -> TrustedProxies {
        TrustedProxies(Arc::new(RwLock::new(Trust {
            proxies: TrustProxies::default(),
            laravel_cloud: false,
            port,
            asked: None,
        })))
    }

    /// A request from `peer` with a forwarded port, as the kernel hands it to the application
    /// after applying `proxies`.
    fn handed_over(proxies: &[&str], peer: &str) -> crate::http::Request {
        let mut request = request(peer);
        request
            .headers_mut()
            .insert("x-forwarded-port", "8443".parse().unwrap());
        request.headers_mut().insert("host", "internal".parse().unwrap());
        request
            .headers_mut()
            .insert("x-forwarded-host", "example.com".parse().unwrap());
        TrustProxies::at(proxies).apply(&mut request);

        crate::http::Request::from_http(request)
    }

    #[test]
    fn candidate_proxies_read_the_headers_the_kernel_removed() {
        let untrusted = handed_over(&[], "10.0.0.1");
        assert_eq!(untrusted.ip().to_string(), "10.0.0.1");
        assert!(!untrusted.is_secure());

        let resolved = trusting(true).resolve_with(&untrusted, &TrustProxies::try_at(["10.0.0.0/8"]).unwrap());
        assert_eq!(resolved.ip().to_string(), "203.0.113.7");
        assert!(resolved.is_secure());
        assert_eq!(resolved.origin(), "https://example.com:8443");
        assert!(resolved.removed_forwarded_headers().is_empty());

        // The original request stays as the kernel handed it over...
        assert_eq!(untrusted.ip().to_string(), "10.0.0.1");
        assert!(untrusted.headers().get("x-forwarded-for").is_none());
    }

    #[test]
    fn candidate_proxies_read_the_port_only_when_the_application_does() {
        let untrusted = handed_over(&[], "10.0.0.1");
        let candidate = TrustProxies::try_at(["*"]).unwrap();

        assert_eq!(
            trusting(false).resolve_with(&untrusted, &candidate).origin(),
            "https://example.com"
        );
        assert_eq!(
            trusting(true).resolve_with(&untrusted, &candidate).origin(),
            "https://example.com:8443"
        );
    }

    #[test]
    fn candidate_proxies_that_leave_out_the_peer_remove_its_headers() {
        let trusted = handed_over(&["10.0.0.0/8"], "10.0.0.1");
        assert_eq!(trusted.ip().to_string(), "203.0.113.7");

        let resolved = trusting(false).resolve_with(&trusted, &TrustProxies::try_at(["192.168.0.0/16"]).unwrap());
        assert_eq!(resolved.ip().to_string(), "10.0.0.1");
        assert!(!resolved.is_secure());
        assert_eq!(
            resolved.removed_forwarded_headers(),
            [
                "x-forwarded-for",
                "x-forwarded-host",
                "x-forwarded-port",
                "x-forwarded-proto"
            ]
        );

        let nobody = trusting(false).resolve_with(&trusted, &TrustProxies::try_at(Vec::<&str>::new()).unwrap());
        assert_eq!(nobody.ip().to_string(), "10.0.0.1");
    }

    #[test]
    fn try_at_rejects_a_proxy_that_isnt_an_address() {
        assert_eq!(
            TrustProxies::try_at(["10.0.0.0/8", "proxy.internal"])
                .unwrap_err()
                .to_string(),
            "`proxy.internal` isn't an IP address or network, such as `10.0.0.0/8`"
        );
    }

    #[test]
    #[should_panic(expected = "isn't an IP address or network")]
    fn invalid_proxies_are_rejected() {
        let _ = TrustProxies::at(["not-an-ip"]);
    }
}
