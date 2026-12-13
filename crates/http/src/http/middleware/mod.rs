//! The middleware that needs only the request and the response. The `laravel-rust` package documents
//! `laravel::http::middleware` and adds the session and routing middleware to it.

pub(crate) mod cache;
mod compress;
mod cors;
pub(crate) mod hosts;
mod input;
pub(crate) mod limits;
mod path_encoding;
pub(super) mod pipeline;
pub(crate) mod precognition;
mod proxies;
mod security;
mod spoofing;
mod throttle;

pub use self::cache::{CacheHeaders, NormalizeCacheControl};
pub use self::compress::{CompressResponses, TooLargeToCompress};
pub use self::cors::HandleCors;
pub use self::hosts::TrustHosts;
pub use self::input::{ConvertEmptyStringsToNull, TrimStrings};
pub use self::limits::{LimitBody, LimitUploads, TimedOut, Timeout};
pub use self::path_encoding::ValidatePathEncoding;
pub use self::precognition::HandlePrecognitiveRequests;
pub use self::proxies::InvalidProxy;
#[doc(hidden)]
pub use self::proxies::TrustProxies;
#[doc(hidden)]
pub use self::proxies::trusted_proxies_of;
pub(crate) use self::proxies::{AskProxies, ForwardedPort, RemovedForwardedHeaders, TrustedClient};
pub use self::proxies::{TrustedProxies, trusted_proxies};
pub use self::security::SecurityHeaders;
pub use self::spoofing::SpoofMethods;
pub use self::throttle::Throttle;
