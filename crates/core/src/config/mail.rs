//! The `mail` configuration section, which holds the named mailers, the default sender, and the
//! queue that delivers queued email.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use super::app::App;
use super::queue::AwsCredentials;
use super::{DriverSettings, Env};
use crate::mail::address::Address;
use crate::time::ExactDuration;

/// The default sender and the named mailers, each using a transport.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `MAIL_MAILER` | `log` |
/// | `from` | `MAIL_FROM_ADDRESS`, `MAIL_FROM_NAME` | `hello@example.com`, with the application's name |
/// | `queue_connection` | `MAIL_QUEUE_CONNECTION` | The default queue connection |
/// | `queue` | `MAIL_QUEUE` | The connection's default queue |
/// | `logo` | `MAIL_LOGO_URL` | None, so the header shows the application's name |
/// | `mailers` | | `resend`, `ses`, `smtp`, `mailgun`, `log`, and a `failover` mailer that tries `resend`, then `ses` |
///
/// The `resend` mailer reads `RESEND_API_KEY`. The `ses` mailer reads the AWS variables that
/// [`Ses::from_env`] lists, the `smtp` mailer the variables that [`Smtp::from_env`] lists, and the
/// `mailgun` mailer those that [`Mailgun::from_env`] lists. Reading the configuration doesn't
/// contact any provider. The default
/// mailer, and every mailer that a failover mailer names, must exist when the application starts.
/// A missing Resend key fails when you send an email, not at startup.
///
/// ```
/// use laravel::config::mail::{Mail, MailerConfig, Resend};
/// use laravel::config::{self, Env};
///
/// #[config::section]
/// fn mail(env: &Env) -> Mail {
///     let mut mail = Mail::from_env(env);
///
///     mail.add_mailer("marketing", Resend::new("re_marketing_key"));
///
///     mail
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Mail {
    /// The name of the mailer that `laravel::mail` uses when a send doesn't name one.
    pub default: String,
    /// The sender of every email that doesn't set its own sender.
    pub from: Address,
    /// The queue connection for queued email, or `None` for the default queue connection.
    pub queue_connection: Option<String>,
    /// The queue for queued email, or `None` for the queue connection's default queue.
    pub queue: Option<String>,
    /// The URL of the image that the `laravel::mail.message` view shows in its header, or `None`
    /// to show the application's name. Mail clients load the image from the URL, so the URL must
    /// be public.
    pub logo: Option<String>,
    /// The mailers, keyed by name.
    pub mailers: BTreeMap<String, MailerConfig>,
}

impl Default for Mail {
    fn default() -> Self {
        let mut mail = Self {
            default: "log".into(),
            from: Address::new("hello@example.com").with_name(App::default().name),
            queue_connection: None,
            queue: None,
            logo: None,
            mailers: BTreeMap::new(),
        };
        mail.add_mailer("resend", Resend::new(""))
            .add_mailer("ses", Ses::new())
            .add_mailer("smtp", Smtp::new("127.0.0.1", 2525))
            .add_mailer("mailgun", Mailgun::new("", ""))
            .add_mailer("log", MailerConfig::Log)
            .add_mailer("failover", MailerConfig::failover(["resend", "ses"]));

        mail
    }
}

impl Mail {
    /// Reads the section from the environment, starting from its defaults.
    pub fn from_env(env: &Env) -> Self {
        let mail = Self::default();
        let address = env
            .get::<String>("MAIL_FROM_ADDRESS")
            .unwrap_or_else(|| mail.from.email().to_owned());
        let name = env
            .get::<String>("MAIL_FROM_NAME")
            .or_else(|| env.get("APP_NAME"))
            .unwrap_or_else(|| App::default().name);

        let mut mail = Self {
            default: env.get("MAIL_MAILER").unwrap_or(mail.default),
            from: Address::new(address).with_name(name),
            queue_connection: env.get("MAIL_QUEUE_CONNECTION"),
            queue: env.get("MAIL_QUEUE"),
            logo: env.get("MAIL_LOGO_URL"),
            ..mail
        };
        mail.add_mailer("resend", Resend::from_env(env))
            .add_mailer("ses", Ses::from_env(env))
            .add_mailer("smtp", Smtp::from_env(env))
            .add_mailer("mailgun", Mailgun::from_env(env));

        mail
    }

    /// Adds a named mailer, replacing any mailer with the same name.
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig, Resend};
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer("transactional", Resend::new("re_key"));
    /// mail.add_mailer("postmark", MailerConfig::custom("postmark"));
    /// ```
    pub fn add_mailer(&mut self, name: impl Into<String>, mailer: impl Into<MailerConfig>) -> &mut Self {
        self.mailers.insert(name.into(), mailer.into());

        self
    }
}

/// How a named mailer sends email.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum MailerConfig {
    /// Sends email through Resend's HTTP API.
    Resend(Resend),
    /// Sends email through Amazon SES. Needs the `ses` feature.
    Ses(Ses),
    /// Sends email to an SMTP server.
    Smtp(Smtp),
    /// Sends email through Mailgun's HTTP API.
    Mailgun(Mailgun),
    /// Writes email to the application's log, and sends nothing.
    Log,
    /// Sends email through the first of several other mailers that works. To learn more, read
    /// [`MailerConfig::failover`].
    Failover(FailoverMailer),
    /// Spreads email over several other mailers in turn. To learn more, read
    /// [`MailerConfig::round_robin`].
    RoundRobin(RoundRobinMailer),
    /// Sends email through a transport that the application or a package registers by name. To
    /// learn more, read [`MailerConfig::custom`].
    Custom(CustomMailer),
}

impl MailerConfig {
    /// Returns a mailer that uses a transport registered with
    /// [`Drivers::extend`](crate::mail::Drivers::extend).
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer("postmark", MailerConfig::custom("postmark"));
    /// ```
    pub fn custom(driver: impl Into<String>) -> CustomMailer {
        CustomMailer {
            driver: driver.into(),
            settings: None,
        }
    }

    /// Returns a mailer that sends through the first of the named mailers, and keeps using a
    /// mailer that works.
    ///
    /// When a mailer returns an error, the failover mailer logs a warning with that mailer's name
    /// and the error, and tries the next mailer. It then skips the failed mailer for 60 seconds,
    /// or the period that [`retry_after`](Self::retry_after) sets, and keeps sending through the
    /// mailer that worked until that one fails too, as PHP Laravel's failover mailer does. If
    /// every mailer it tries fails, it returns the last error, and when every mailer failed within
    /// the period it fails without trying any. If a provider accepts an email and then times out,
    /// the next mailer sends the same email again.
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer("resilient", MailerConfig::failover(["resend", "ses"]));
    /// ```
    pub fn failover(mailers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::Failover(FailoverMailer {
            mailers: mailers.into_iter().map(Into::into).collect(),
            retry_after: RETRY_AFTER,
        })
    }

    /// Returns a mailer that spreads email over the named mailers, each email through the next
    /// mailer in turn, starting from a random one, as PHP Laravel's `roundrobin` mailer does.
    ///
    /// When a mailer returns an error, the round-robin mailer logs a warning with that mailer's
    /// name and the error, and tries the next mailer. It then skips the failed mailer for 60
    /// seconds, or the period that [`retry_after`](Self::retry_after) sets. If every mailer it
    /// tries fails, it returns the last error, and when every mailer failed within the period it
    /// fails without trying any.
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer("roundrobin", MailerConfig::round_robin(["ses", "resend"]));
    /// ```
    pub fn round_robin(mailers: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::RoundRobin(RoundRobinMailer {
            mailers: mailers.into_iter().map(Into::into).collect(),
            retry_after: RETRY_AFTER,
        })
    }

    /// Sets how long a failover or round-robin mailer skips a mailer that failed, as the
    /// `retry_after` option of PHP Laravel's mail configuration does. Other mailers ignore it.
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer(
    ///     "roundrobin",
    ///     MailerConfig::round_robin(["ses", "resend"]).retry_after(Duration::from_secs(300)),
    /// );
    /// ```
    #[must_use]
    pub fn retry_after(mut self, period: Duration) -> Self {
        match &mut self {
            Self::Failover(mailer) => mailer.retry_after = period,
            Self::RoundRobin(mailer) => mailer.retry_after = period,
            _ => {}
        }

        self
    }

    /// The names of the mailers that a failover or round-robin mailer uses, or `None` for another
    /// mailer.
    #[must_use]
    pub fn members(&self) -> Option<&[String]> {
        match self {
            Self::Failover(mailer) => Some(&mailer.mailers),
            Self::RoundRobin(mailer) => Some(&mailer.mailers),
            _ => None,
        }
    }

    /// Returns the name of the transport that sends the mailer's email.
    #[must_use]
    pub fn driver(&self) -> &str {
        match self {
            Self::Resend(_) => "resend",
            Self::Ses(_) => "ses",
            Self::Smtp(_) => "smtp",
            Self::Mailgun(_) => "mailgun",
            Self::Log => "log",
            Self::Failover(_) => "failover",
            Self::RoundRobin(_) => "roundrobin",
            Self::Custom(mailer) => &mailer.driver,
        }
    }
}

/// A mailer that sends email through Resend's HTTP API, with the `resend` transport.
///
/// Each request sends the email's ID as its `Idempotency-Key`, so a retry after a timeout doesn't
/// send the email twice. When an email has no `text` body, Resend generates one from the HTML.
///
/// ```
/// use laravel::config::mail::Resend;
///
/// let resend = Resend::new("re_123");
/// ```
#[derive(Clone)]
pub struct Resend {
    /// The API key. The `Debug` output never includes it.
    pub key: String,
    /// The API's origin. The default is `https://api.resend.com`. Change it for a test server or
    /// a proxy.
    pub endpoint: String,
    /// How long one request may take. The default is ten seconds.
    pub timeout: ExactDuration,
}

impl Resend {
    /// Returns a mailer that uses the given API key, the endpoint `https://api.resend.com`, and a
    /// ten-second timeout.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            endpoint: "https://api.resend.com".into(),
            timeout: ExactDuration::new(Duration::from_secs(10)),
        }
    }

    /// Returns a mailer that uses the key in `RESEND_API_KEY`, or an empty key when the variable
    /// isn't set. Sending with an empty key fails.
    pub fn from_env(env: &Env) -> Self {
        Self::new(env.get::<String>("RESEND_API_KEY").unwrap_or_default())
    }

    /// Sends requests to another origin, such as a proxy.
    #[must_use]
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

impl fmt::Debug for Resend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resend")
            .field("key", &"[redacted]")
            .field("endpoint", &self.endpoint)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl From<Resend> for MailerConfig {
    fn from(mailer: Resend) -> Self {
        Self::Resend(mailer)
    }
}

/// A mailer that sends email through Amazon SES, with the `ses` transport. Needs the `ses`
/// feature.
///
/// The mailer passes attachments, inline images, and custom headers to SES, and turns tags into
/// SES message tags. SES needs an `html` or `text` body, and sends only the bodies that the email
/// has. SES has no idempotency key, so if a request times out after SES accepts the email, a
/// retry can send the email twice.
///
/// ```
/// use laravel::config::mail::Ses;
///
/// let ses = Ses::new().region("eu-west-1").configuration_set("transactional");
/// ```
#[derive(Debug, Clone, Default)]
pub struct Ses {
    /// The AWS region, or `None` for the region that the AWS SDK finds, such as from
    /// `AWS_REGION`.
    pub region: Option<String>,
    /// Another SES endpoint, such as a local emulator's endpoint.
    pub endpoint: Option<String>,
    /// An access key, or `None` for the credentials that the AWS SDK finds, such as an instance's
    /// role.
    pub credentials: Option<AwsCredentials>,
    /// The configuration set that every email uses, for event publishing and dedicated IP pools.
    pub configuration_set: Option<String>,
}

impl Ses {
    /// Returns a mailer that uses the region and credentials that the AWS SDK finds.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a mailer that reads these variables when they're set:
    ///
    /// | Variable | Setting |
    /// | --- | --- |
    /// | `AWS_DEFAULT_REGION` | `region` |
    /// | `AWS_ENDPOINT_URL_SESV2` | `endpoint` |
    /// | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN` | `credentials`, when both the key and the secret are set |
    /// | `SES_CONFIGURATION_SET` | `configuration_set` |
    pub fn from_env(env: &Env) -> Self {
        let credentials = env
            .get::<String>("AWS_ACCESS_KEY_ID")
            .zip(env.get::<String>("AWS_SECRET_ACCESS_KEY"))
            .map(|(key, secret)| AwsCredentials {
                key,
                secret,
                token: env.get("AWS_SESSION_TOKEN"),
            });

        Self {
            region: env.get("AWS_DEFAULT_REGION"),
            endpoint: env.get("AWS_ENDPOINT_URL_SESV2"),
            credentials,
            configuration_set: env.get("SES_CONFIGURATION_SET"),
        }
    }

    /// Sets the AWS region.
    #[must_use]
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// Sends requests to another endpoint, such as a local emulator.
    #[must_use]
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    /// Signs requests with the given access key, instead of the credentials that the AWS SDK
    /// finds.
    #[must_use]
    pub fn credentials(mut self, key: impl Into<String>, secret: impl Into<String>) -> Self {
        self.credentials = Some(AwsCredentials {
            key: key.into(),
            secret: secret.into(),
            token: None,
        });
        self
    }

    /// Sends every email with the given configuration set.
    #[must_use]
    pub fn configuration_set(mut self, name: impl Into<String>) -> Self {
        self.configuration_set = Some(name.into());
        self
    }
}

impl From<Ses> for MailerConfig {
    fn from(mailer: Ses) -> Self {
        Self::Ses(mailer)
    }
}

/// A mailer that sends email to an SMTP server, with the `smtp` transport. Its settings are those
/// of the `smtp` mailer in PHP Laravel's `config/mail.php`.
///
/// The connection is encrypted from the start when the [`scheme`](Self::scheme) is `smtps` or the
/// port is 465. Otherwise it starts plain and switches to TLS with `STARTTLS` when the server
/// offers it. A mailer with a username logs in with `AUTH LOGIN` or `AUTH PLAIN`, whichever the
/// server offers. Each email uses a connection of its own.
///
/// ```
/// use laravel::config::mail::Smtp;
///
/// let smtp = Smtp::new("smtp.example.com", 587).credentials("mailer", "secret");
///
/// assert!(!smtp.uses_implicit_tls());
/// assert!(Smtp::new("smtp.example.com", 465).uses_implicit_tls());
/// ```
#[derive(Clone)]
pub struct Smtp {
    /// The server's host name or IP address. The default is `127.0.0.1`.
    pub host: String,
    /// The server's port. The default is 2525. Zero stands for the scheme's own port: 465 with
    /// TLS from the start, and 25 otherwise.
    pub port: u16,
    /// The username to log in with, or `None` to send without logging in.
    pub username: Option<String>,
    /// The password to log in with. The `Debug` output never includes it.
    pub password: Option<String>,
    /// `smtps` to encrypt the connection from the start, or `smtp` to start plain. `None` decides
    /// from the [`encryption`](Self::encryption) and the port.
    pub scheme: Option<String>,
    /// The `encryption` setting of older PHP Laravel configurations. `tls` with port 465 encrypts
    /// the connection from the start, as the `smtps` scheme does.
    pub encryption: Option<String>,
    /// How long connecting, and each of the server's replies, may take. `None` allows a minute.
    pub timeout: Option<ExactDuration>,
    /// The domain the mailer names itself with in `EHLO`, or `None` for `[127.0.0.1]`.
    pub local_domain: Option<String>,
    /// Whether to also trust the certificate authorities that the operating system trusts, as PHP
    /// does. The default is `false`, which trusts only the web's public authorities.
    pub system_roots: bool,
    /// Whether to switch to TLS with `STARTTLS` when the server offers it. The default is `true`.
    pub auto_tls: bool,
    /// Whether to refuse to send over a connection that isn't encrypted. The default is `false`.
    pub require_tls: bool,
    /// Whether to check the server's certificate. The default is `true`.
    pub verify_peer: bool,
    /// The fingerprints that the server's certificate must have, all of them. The default is none,
    /// which leaves the certificate to [`verify_peer`](Self::verify_peer) alone.
    pub peer_fingerprints: Vec<PeerFingerprint>,
    /// The IP address of this machine to connect from, or `None` to leave it to the system.
    pub source_ip: Option<String>,
    /// How many emails the mailer sends each second at most. `None`, or a number that isn't above
    /// zero, sets no limit.
    pub max_per_second: Option<f64>,
}

/// A fingerprint that an SMTP server's certificate must have: the digest of the certificate, in
/// hexadecimal without colons.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerFingerprint {
    /// The digest's algorithm, such as `sha256`. `None` tells it from the digest's length, as PHP
    /// does: MD5 with 32 digits, or SHA-1 with 40.
    pub algorithm: Option<String>,
    /// The digest, in either case.
    pub digest: String,
}

impl Smtp {
    /// Returns a mailer that sends to the server at `host` and `port`, without logging in.
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            username: None,
            password: None,
            scheme: None,
            encryption: None,
            timeout: None,
            local_domain: None,
            system_roots: false,
            auto_tls: true,
            require_tls: false,
            verify_peer: true,
            peer_fingerprints: Vec::new(),
            source_ip: None,
            max_per_second: None,
        }
    }

    /// Returns a mailer that reads these variables when they're set:
    ///
    /// | Variable | Setting | Default |
    /// | --- | --- | --- |
    /// | `MAIL_HOST` | `host` | `127.0.0.1` |
    /// | `MAIL_PORT` | `port` | 2525 |
    /// | `MAIL_USERNAME`, `MAIL_PASSWORD` | `username`, `password` | None |
    /// | `MAIL_SCHEME` | `scheme` | None |
    /// | `MAIL_ENCRYPTION` | `encryption` | None |
    /// | `MAIL_EHLO_DOMAIN` | `local_domain` | The host of `APP_URL` |
    pub fn from_env(env: &Env) -> Self {
        let app_host = env.get::<String>("APP_URL").and_then(|url| host_of(&url));

        Self {
            host: env.get("MAIL_HOST").unwrap_or_else(|| "127.0.0.1".to_owned()),
            port: env.get("MAIL_PORT").unwrap_or(2525),
            username: env.get("MAIL_USERNAME"),
            password: env.get("MAIL_PASSWORD"),
            scheme: env.get("MAIL_SCHEME"),
            encryption: env.get("MAIL_ENCRYPTION"),
            timeout: None,
            local_domain: env.get("MAIL_EHLO_DOMAIN").or(app_host),
            system_roots: false,
            auto_tls: true,
            require_tls: false,
            verify_peer: true,
            peer_fingerprints: Vec::new(),
            source_ip: None,
            max_per_second: None,
        }
    }

    /// Logs in with a username and password.
    #[must_use]
    pub fn credentials(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.username = Some(username.into());
        self.password = Some(password.into());
        self
    }

    /// Sets the scheme: `smtps` to encrypt the connection from the start, or `smtp`.
    #[must_use]
    pub fn scheme(mut self, scheme: impl Into<String>) -> Self {
        self.scheme = Some(scheme.into());
        self
    }

    /// Sets the `encryption` of an older configuration, such as `tls`.
    #[must_use]
    pub fn encryption(mut self, encryption: impl Into<String>) -> Self {
        self.encryption = Some(encryption.into());
        self
    }

    /// Sets how long connecting, and each of the server's replies, may take.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(ExactDuration::new(timeout));
        self
    }

    /// Sets the domain the mailer names itself with in `EHLO`.
    #[must_use]
    pub fn local_domain(mut self, domain: impl Into<String>) -> Self {
        self.local_domain = Some(domain.into());
        self
    }

    /// Also trusts the certificate authorities that the operating system trusts, such as the
    /// private authority of a company's own mail server.
    #[must_use]
    pub const fn trust_system_roots(mut self) -> Self {
        self.system_roots = true;
        self
    }

    /// Refuses to log in or send unless the connection is encrypted, as the `require_tls` option of
    /// PHP Laravel's mail configuration does.
    #[must_use]
    pub const fn require_tls(mut self) -> Self {
        self.require_tls = true;
        self
    }

    /// Doesn't use the `STARTTLS` that a server offers, as an `auto_tls` of `false` does in PHP
    /// Laravel's mail configuration. The login and the email then cross the network unencrypted,
    /// unless the scheme is `smtps`.
    #[must_use]
    pub const fn without_auto_tls(mut self) -> Self {
        self.auto_tls = false;
        self
    }

    /// Accepts any certificate, as a `verify_peer` of `false` does in PHP Laravel's mail
    /// configuration. Anyone between the application and the server can then read the login and the
    /// email. For a private authority, prefer [`trust_system_roots`](Self::trust_system_roots).
    #[must_use]
    pub const fn without_peer_verification(mut self) -> Self {
        self.verify_peer = false;
        self
    }

    /// Sends only to a server whose certificate has this MD5 or SHA-1 fingerprint, as the
    /// `peer_fingerprint` option of PHP Laravel's mail configuration does. The certificate must
    /// also pass the other checks, so a self-signed one needs
    /// [`without_peer_verification`](Self::without_peer_verification) too. Prefer SHA-256, with
    /// [`peer_fingerprint_of`](Self::peer_fingerprint_of).
    #[must_use]
    pub fn peer_fingerprint(mut self, digest: impl Into<String>) -> Self {
        self.peer_fingerprints.push(PeerFingerprint {
            algorithm: None,
            digest: digest.into(),
        });
        self
    }

    /// Sends only to a server whose certificate has this fingerprint by `algorithm`: `md5`, `sha1`,
    /// `sha224`, `sha256`, `sha384`, or `sha512`. With several fingerprints, the certificate must
    /// have them all.
    ///
    /// ```
    /// use laravel::config::mail::Smtp;
    ///
    /// let smtp = Smtp::new("mail.internal", 587)
    ///     .without_peer_verification()
    ///     .peer_fingerprint_of("sha256", "7d1a54127b222502f5b79b5fb0803061152a44f92b37e23c6527baf665d4da9a");
    /// ```
    #[must_use]
    pub fn peer_fingerprint_of(mut self, algorithm: impl Into<String>, digest: impl Into<String>) -> Self {
        self.peer_fingerprints.push(PeerFingerprint {
            algorithm: Some(algorithm.into()),
            digest: digest.into(),
        });
        self
    }

    /// Connects from this IP address, on a machine that has several.
    #[must_use]
    pub fn source_ip(mut self, address: impl Into<String>) -> Self {
        self.source_ip = Some(address.into());
        self
    }

    /// Sends at most this many emails each second, such as `0.5` for one every two seconds. An
    /// email past the limit waits for its turn. Each process counts its own emails.
    #[must_use]
    pub const fn max_per_second(mut self, emails: f64) -> Self {
        self.max_per_second = Some(emails);
        self
    }

    /// Whether the connection is encrypted from the start, as Symfony's mailer decides it: the
    /// scheme is `smtps`, the port is 465, or the port is unset and the host isn't `localhost`.
    /// Without a scheme, an `encryption` of `tls` means `smtps` on port 465 alone. Without
    /// [`auto_tls`](Self::auto_tls), the scheme `smtp` starts plain on every port.
    #[must_use]
    pub fn uses_implicit_tls(&self) -> bool {
        let scheme = match self.scheme.as_deref().filter(|scheme| !scheme.is_empty()) {
            Some(scheme) => scheme,
            None if self.encryption.as_deref() == Some("tls") && self.port == 465 => "smtps",
            None => "",
        };

        if !self.auto_tls {
            return scheme.eq_ignore_ascii_case("smtps") || (scheme.is_empty() && self.port == 465);
        }

        scheme.eq_ignore_ascii_case("smtps") || self.port == 465 || (self.port == 0 && self.host != "localhost")
    }

    /// The port the mailer connects to: the configured one, or the scheme's own when it's zero.
    #[must_use]
    pub fn effective_port(&self) -> u16 {
        match self.port {
            0 if self.uses_implicit_tls() => 465,
            0 => 25,
            port => port,
        }
    }

    /// The name the mailer gives the server in `EHLO`. An IP address is written in brackets, as
    /// SMTP wants it.
    #[must_use]
    pub fn ehlo_domain(&self) -> String {
        let domain = self.local_domain.as_deref().unwrap_or_default();
        if domain.is_empty() {
            return "[127.0.0.1]".to_owned();
        }

        match domain.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(address)) => format!("[{address}]"),
            Ok(std::net::IpAddr::V6(address)) => format!("[IPv6:{address}]"),
            Err(_) => domain.to_owned(),
        }
    }
}

/// The host of a URL such as `https://example.com:8080/path`, without its port.
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };

    (!host.is_empty()).then(|| host.to_owned())
}

impl fmt::Debug for Smtp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Smtp")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .field("scheme", &self.scheme)
            .field("encryption", &self.encryption)
            .field("timeout", &self.timeout)
            .field("local_domain", &self.local_domain)
            .field("system_roots", &self.system_roots)
            .field("auto_tls", &self.auto_tls)
            .field("require_tls", &self.require_tls)
            .field("verify_peer", &self.verify_peer)
            .field("peer_fingerprints", &self.peer_fingerprints)
            .field("source_ip", &self.source_ip)
            .field("max_per_second", &self.max_per_second)
            .finish()
    }
}

impl From<Smtp> for MailerConfig {
    fn from(mailer: Smtp) -> Self {
        Self::Smtp(mailer)
    }
}

/// A mailer that sends email through Mailgun's HTTP API, with the `mailgun` transport. Its
/// settings are those of `mailgun` in PHP Laravel's `config/services.php`.
///
/// The mailer posts each email as MIME to `/v3/{domain}/messages.mime`, so attachments, inline
/// images, and custom headers all arrive, and sends each of the email's tags as an `o:tag`.
///
/// ```
/// use laravel::config::mail::Mailgun;
///
/// let mailgun = Mailgun::new("mg.example.com", "key-123").endpoint("api.eu.mailgun.net");
/// ```
#[derive(Clone)]
pub struct Mailgun {
    /// The sending domain, such as `mg.example.com`.
    pub domain: String,
    /// The API key. The `Debug` output never includes it.
    pub secret: String,
    /// The API's host. The default is `api.mailgun.net`, and the EU region's is
    /// `api.eu.mailgun.net`.
    pub endpoint: String,
    /// The scheme of the API's URL. The default is `https`.
    pub scheme: String,
    /// How long one request may take. The default is ten seconds.
    pub timeout: ExactDuration,
}

impl Mailgun {
    /// Returns a mailer that sends from `domain` with the API key `secret`, to `api.mailgun.net`.
    pub fn new(domain: impl Into<String>, secret: impl Into<String>) -> Self {
        Self {
            domain: domain.into(),
            secret: secret.into(),
            endpoint: "api.mailgun.net".into(),
            scheme: "https".into(),
            timeout: ExactDuration::new(Duration::from_secs(10)),
        }
    }

    /// Returns a mailer that uses the domain in `MAILGUN_DOMAIN`, the key in `MAILGUN_SECRET`,
    /// and the host in `MAILGUN_ENDPOINT`, or `api.mailgun.net`. Sending without a domain or a
    /// key fails.
    pub fn from_env(env: &Env) -> Self {
        let mailgun = Self::new(
            env.get::<String>("MAILGUN_DOMAIN").unwrap_or_default(),
            env.get::<String>("MAILGUN_SECRET").unwrap_or_default(),
        );

        match env.get::<String>("MAILGUN_ENDPOINT") {
            Some(endpoint) => mailgun.endpoint(endpoint),
            None => mailgun,
        }
    }

    /// Sends requests to another host, such as `api.eu.mailgun.net`.
    #[must_use]
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    /// Sets the scheme of the API's URL, such as `http` for a server on your own machine.
    #[must_use]
    pub fn scheme(mut self, scheme: impl Into<String>) -> Self {
        self.scheme = scheme.into();
        self
    }
}

impl fmt::Debug for Mailgun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mailgun")
            .field("domain", &self.domain)
            .field("secret", &"[redacted]")
            .field("endpoint", &self.endpoint)
            .field("scheme", &self.scheme)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl From<Mailgun> for MailerConfig {
    fn from(mailer: Mailgun) -> Self {
        Self::Mailgun(mailer)
    }
}

/// A mailer that uses other mailers in order, with the `failover` transport.
///
/// [`MailerConfig::failover`] describes how the mailer chooses between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailoverMailer {
    /// The names of the mailers to try, first to last.
    pub mailers: Vec<String>,
    /// How long the mailer skips a mailer that failed. The default is 60 seconds.
    pub retry_after: Duration,
}

/// A mailer that uses other mailers in turn, with the `roundrobin` transport.
///
/// [`MailerConfig::round_robin`] describes how the mailer chooses between them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundRobinMailer {
    /// The names of the mailers to use in turn.
    pub mailers: Vec<String>,
    /// How long the mailer skips a mailer that failed. The default is 60 seconds.
    pub retry_after: Duration,
}

/// How long a failover or round-robin mailer skips a mailer that failed, unless the mailer sets
/// its own period: 60 seconds, as in PHP Laravel's mail configuration.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// A mailer that uses a transport the application or a package registers by name.
///
/// [`MailerConfig::custom`] returns one.
#[derive(Debug, Clone)]
pub struct CustomMailer {
    /// The driver's name, matched case-insensitively.
    pub driver: String,
    /// The mailer's own settings, which the driver's factory reads with
    /// [`MailerDefinition::settings`](crate::mail::MailerDefinition::settings).
    pub settings: Option<DriverSettings>,
}

impl CustomMailer {
    /// Gives the mailer settings of a type that the driver defines, for a driver that several
    /// mailers use with different options.
    ///
    /// ```
    /// use laravel::config::mail::{Mail, MailerConfig};
    ///
    /// #[derive(Debug)]
    /// struct PostmarkSettings {
    ///     stream: String,
    /// }
    ///
    /// let mut mail = Mail::default();
    /// mail.add_mailer(
    ///     "broadcasts",
    ///     MailerConfig::custom("postmark").settings(PostmarkSettings {
    ///         stream: "broadcast".into(),
    ///     }),
    /// );
    /// ```
    #[must_use]
    pub fn settings<T: fmt::Debug + Send + Sync + 'static>(mut self, settings: T) -> Self {
        self.settings = Some(DriverSettings::new(settings));
        self
    }
}

impl From<CustomMailer> for MailerConfig {
    fn from(mailer: CustomMailer) -> Self {
        Self::Custom(mailer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_selects_the_mailer_sender_and_credentials() {
        let env = Env::from_iter([
            ("MAIL_MAILER", "resend"),
            ("MAIL_FROM_ADDRESS", "orders@example.com"),
            ("APP_NAME", "Acme"),
            ("RESEND_API_KEY", "re_123"),
            ("MAIL_QUEUE", "mail"),
        ]);
        let mail = Mail::from_env(&env);

        assert_eq!(mail.default, "resend");
        assert_eq!(mail.from, Address::new("orders@example.com").with_name("Acme"));
        assert_eq!(mail.queue.as_deref(), Some("mail"));
        let Some(MailerConfig::Resend(resend)) = mail.mailers.get("resend") else {
            panic!("the resend mailer is defined");
        };
        assert_eq!(resend.key, "re_123");
        assert!(!format!("{resend:?}").contains("re_123"));
    }

    #[test]
    fn the_smtp_mailer_reads_laravels_variables() {
        let env = Env::from_iter([
            ("APP_URL", "https://shop.example.com:8443/store"),
            ("MAIL_HOST", "smtp.example.com"),
            ("MAIL_PORT", "587"),
            ("MAIL_USERNAME", "mailer"),
            ("MAIL_PASSWORD", "s3cret"),
        ]);
        let Some(MailerConfig::Smtp(smtp)) = Mail::from_env(&env).mailers.remove("smtp") else {
            panic!("the smtp mailer is defined");
        };

        assert_eq!((smtp.host.as_str(), smtp.port), ("smtp.example.com", 587));
        assert_eq!(smtp.username.as_deref(), Some("mailer"));
        assert_eq!(smtp.ehlo_domain(), "shop.example.com");
        assert!(!format!("{smtp:?}").contains("s3cret"));

        let Some(MailerConfig::Smtp(defaults)) = Mail::from_env(&Env::default()).mailers.remove("smtp") else {
            panic!("the smtp mailer is defined");
        };
        assert_eq!((defaults.host.as_str(), defaults.port), ("127.0.0.1", 2525));
        assert_eq!(defaults.ehlo_domain(), "[127.0.0.1]");
    }

    #[test]
    fn the_scheme_the_encryption_and_the_port_decide_when_tls_starts() {
        let smtp = |port: u16| Smtp::new("smtp.example.com", port);

        assert!(!smtp(587).uses_implicit_tls());
        assert!(!smtp(2525).encryption("tls").uses_implicit_tls());
        assert!(!smtp(587).scheme("smtp").uses_implicit_tls());
        assert!(smtp(465).uses_implicit_tls());
        assert!(smtp(465).encryption("tls").uses_implicit_tls());
        assert!(smtp(2465).scheme("smtps").uses_implicit_tls());
        // Without automatic TLS, only `smtps` counts, which port 465 stands for without a scheme...
        assert!(smtp(465).without_auto_tls().uses_implicit_tls());
        assert!(smtp(2465).scheme("smtps").without_auto_tls().uses_implicit_tls());
        assert!(!smtp(465).scheme("smtp").without_auto_tls().uses_implicit_tls());
        assert!(!smtp(0).without_auto_tls().uses_implicit_tls());

        assert_eq!(smtp(0).effective_port(), 465);
        assert_eq!(Smtp::new("localhost", 0).effective_port(), 25);
        assert_eq!(smtp(0).scheme("smtp").effective_port(), 465);
        assert_eq!(smtp(587).effective_port(), 587);
    }

    #[test]
    fn an_ip_address_is_bracketed_in_ehlo() {
        let ehlo = |domain: &str| Smtp::new("127.0.0.1", 25).local_domain(domain).ehlo_domain();

        assert_eq!(ehlo("mail.example.com"), "mail.example.com");
        assert_eq!(ehlo("10.0.0.5"), "[10.0.0.5]");
        assert_eq!(ehlo("::1"), "[IPv6:::1]");
        assert_eq!(ehlo("[10.0.0.5]"), "[10.0.0.5]");
        assert_eq!(host_of("http://[::1]:8000/"), Some("::1".to_owned()));
        assert_eq!(host_of("localhost"), Some("localhost".to_owned()));
        assert_eq!(host_of("http://"), None);
    }

    #[test]
    fn the_mailgun_mailer_reads_its_domain_key_and_endpoint() {
        let env = Env::from_iter([
            ("MAILGUN_DOMAIN", "mg.example.com"),
            ("MAILGUN_SECRET", "key-123"),
            ("MAILGUN_ENDPOINT", "api.eu.mailgun.net"),
        ]);
        let Some(MailerConfig::Mailgun(mailgun)) = Mail::from_env(&env).mailers.remove("mailgun") else {
            panic!("the mailgun mailer is defined");
        };

        assert_eq!(mailgun.domain, "mg.example.com");
        assert_eq!(mailgun.endpoint, "api.eu.mailgun.net");
        assert_eq!(mailgun.scheme, "https");
        assert!(!format!("{mailgun:?}").contains("key-123"));
    }

    #[test]
    fn the_sender_name_prefers_mail_from_name() {
        let env = Env::from_iter([("APP_NAME", "Acme"), ("MAIL_FROM_NAME", "Acme Orders")]);

        assert_eq!(Mail::from_env(&env).from.name(), Some("Acme Orders"));
    }
}
