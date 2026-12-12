//! Which proxies' forwarded headers the kernel trusts.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, PoisonError, RwLock};

use axum::extract::ConnectInfo;
use http::HeaderName;
use ipnet::IpNet;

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

/// The names of the forwarded headers the kernel removed from a request, because its peer isn't a
/// trusted proxy.
#[derive(Debug, Clone)]
pub(crate) struct RemovedForwardedHeaders(pub(crate) Arc<[HeaderName]>);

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
}

/// The trusted proxies an application starts with. Only the framework calls this function.
#[doc(hidden)]
pub fn trusted_proxies_of(middleware: &crate::http::MiddlewareConfig, laravel_cloud: bool) -> TrustedProxies {
    TrustedProxies(Arc::new(RwLock::new(Trust {
        proxies: middleware.proxies.clone(),
        laravel_cloud,
        port: middleware.forwarded_port,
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

    /// Whether a request whose peer has this address is trusted to send forwarded headers.
    #[must_use]
    pub fn trusts(&self, peer: IpAddr) -> bool {
        let trust = self.0.read().unwrap_or_else(PoisonError::into_inner);
        trust
            .proxies
            .clone()
            .on_laravel_cloud(trust.laravel_cloud)
            .trust(peer.to_canonical())
    }

    /// Whether the application trusts any proxy.
    #[must_use]
    pub fn trusts_any(&self) -> bool {
        let trust = self.0.read().unwrap_or_else(PoisonError::into_inner);
        match &trust.proxies {
            TrustProxies::Unset => trust.laravel_cloud,
            TrustProxies::All => true,
            TrustProxies::Networks(networks) => !networks.is_empty(),
        }
    }

    /// Removes the forwarded headers of a request whose peer isn't trusted, and records what a
    /// trusted proxy reports. The kernel calls it before any middleware runs.
    pub fn apply<B>(&self, request: &mut http::Request<B>) {
        let trust = self.0.read().unwrap_or_else(PoisonError::into_inner);
        match (&trust.proxies, trust.laravel_cloud) {
            (TrustProxies::Unset, true) => TrustProxies::All.apply_reading(request, trust.port),
            (proxies, _) => proxies.apply_reading(request, trust.port),
        }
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

    pub(crate) fn try_at<I, S>(proxies: I) -> Result<Self, InvalidProxy>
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
            let mut removed = Vec::new();
            for header in FORWARDED_HEADERS {
                let header = HeaderName::from_static(header);
                if request.headers_mut().remove(&header).is_some() {
                    removed.push(header);
                }
            }
            if !removed.is_empty() {
                request.extensions_mut().insert(RemovedForwardedHeaders(removed.into()));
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
        let names: Vec<&str> = removed.0.iter().map(HeaderName::as_str).collect();
        assert_eq!(names, ["x-forwarded-for", "x-forwarded-proto"]);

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
    #[should_panic(expected = "isn't an IP address or network")]
    fn invalid_proxies_are_rejected() {
        let _ = TrustProxies::at(["not-an-ip"]);
    }
}
