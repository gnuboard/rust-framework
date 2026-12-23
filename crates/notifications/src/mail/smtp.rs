//! The `smtp` transport: an SMTP client for one message at a time.

use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use md5::{Digest as _, Md5};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_rustls::TlsConnector;

use super::{Email, SentMessage, Transport};
use crate::config::mail::{PeerFingerprint, Smtp};
use crate::foundation::telemetry::MAIL_TARGET;
use crate::queue::delivery::Refused;
use crate::{Error, Result};

/// The longest wait between two emails that a limit on the emails of each second makes: a day.
const LONGEST_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// How long connecting, and each command's reply, may take unless the mailer sets a timeout.
const TIMEOUT: Duration = Duration::from_secs(60);

/// The longest reply the client reads, so a server can't make it buffer without end.
const MAX_REPLY: usize = 64 * 1024;

/// The login mechanisms the client knows, in the order it tries those that a server offers, as
/// Symfony's `EsmtpTransport` does. `XOAUTH2` takes an OAuth access token as the password.
const MECHANISMS: [&str; 4] = ["CRAM-MD5", "LOGIN", "PLAIN", "XOAUTH2"];

/// Sends email to an SMTP server: one connection for each message, encrypted when the mailer's
/// scheme or port asks for it or the server offers `STARTTLS`.
pub(super) struct SmtpTransport {
    settings: Smtp,
    /// The certificate authorities that a server's certificate may come from.
    roots: fn() -> RootCertStore,
    /// When the next email may go, with a limit on the emails of each second.
    next_send: Mutex<Option<Instant>>,
}

impl SmtpTransport {
    pub(super) const fn new(settings: Smtp) -> Self {
        let roots = if settings.system_roots {
            web_and_system_roots
        } else {
            web_roots
        };

        Self {
            settings,
            roots,
            next_send: Mutex::const_new(None),
        }
    }

    fn timeout(&self) -> Duration {
        self.settings.timeout.map_or(TIMEOUT, |timeout| *timeout)
    }

    /// The authorities to check the server's certificate against, or `None` to accept any.
    fn trust(&self) -> Option<fn() -> RootCertStore> {
        self.settings.verify_peer.then_some(self.roots)
    }

    /// Waits for this email's turn when the mailer limits how many it sends each second. Emails
    /// sent at the same time take turns one interval apart.
    async fn wait_for_turn(&self) {
        let Some(rate) = self.settings.max_per_second.filter(|rate| *rate > 0.0) else {
            return;
        };
        let interval = Duration::try_from_secs_f64(rate.recip()).unwrap_or(LONGEST_INTERVAL);
        let turn = {
            let mut next_send = self.next_send.lock().await;
            let now = Instant::now();
            let turn = next_send.map_or(now, |next| next.max(now));
            *next_send = Some(turn + interval.min(LONGEST_INTERVAL));
            turn
        };

        tokio::time::sleep_until(turn).await;
    }

    /// Encrypts the connection, and checks the server's certificate as the settings ask.
    async fn encrypt(&self, tcp: TcpStream) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let host = self.settings.host.as_str();
        let stream = encrypt(host, tcp, self.timeout(), self.trust()).await?;
        // Nothing but the handshake has crossed the connection yet...
        let certificate = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(<[CertificateDer<'_>]>::first);
        for expected in &self.settings.peer_fingerprints {
            if !certificate.is_some_and(|certificate| has_fingerprint(certificate, expected)) {
                return Err(refused(format!(
                    "the certificate of the SMTP server `{host}` doesn't have the expected fingerprint"
                )));
            }
        }

        Ok(stream)
    }

    async fn deliver(&self, envelope: &Envelope<'_>) -> Result<()> {
        let settings = &self.settings;
        // A mistyped `smtps` mustn't send the login and the message without encryption...
        if let Some(scheme) = settings.scheme.as_deref()
            && !scheme.is_empty()
            && !super::is_smtp_scheme(scheme)
        {
            return Err(refused(format!(
                "the SMTP mailer uses the scheme `{}`, which must be `smtp` or `smtps`",
                scheme.escape_debug()
            )));
        }
        let (host, port) = (settings.host.as_str(), settings.effective_port());
        let timeout = self.timeout();
        let source = settings.source_ip.as_deref().filter(|address| !address.is_empty());
        let source = source.map(source_address).transpose()?;
        self.wait_for_turn().await;
        let tcp = within(timeout, connect(host, port, source))
            .await
            .map_err(|error| unreachable_server(host, port, &error))?;

        if settings.uses_implicit_tls() {
            let mut connection = Connection::new(self.encrypt(tcp).await?, timeout);
            connection.expect(&[220]).await?;
            let capabilities = connection.hello(&settings.ehlo_domain()).await?;

            return self.converse(&mut connection, &capabilities, envelope).await;
        }

        let mut connection = Connection::new(tcp, timeout);
        connection.expect(&[220]).await?;
        let capabilities = connection.hello(&settings.ehlo_domain()).await?;
        if !settings.auto_tls || !capabilities.has("STARTTLS") {
            if settings.require_tls {
                return Err(refused(format!(
                    "the SMTP mailer requires TLS, and the connection to `{host}` isn't encrypted"
                )));
            }

            return self.converse(&mut connection, &capabilities, envelope).await;
        }

        connection.command("STARTTLS", &[220]).await?;
        let mut connection = Connection::new(self.encrypt(connection.stream).await?, timeout);
        let capabilities = connection.hello(&settings.ehlo_domain()).await?;

        self.converse(&mut connection, &capabilities, envelope).await
    }

    /// Authenticates, hands over the message, and says goodbye.
    async fn converse<S>(
        &self,
        connection: &mut Connection<S>,
        capabilities: &Capabilities,
        envelope: &Envelope<'_>,
    ) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if let Some(username) = self.settings.username.as_deref().filter(|name| !name.is_empty()) {
            let password = self.settings.password.as_deref().unwrap_or_default();
            match capabilities.parameters("AUTH") {
                Some(offered) => connection.authenticate(&offered, username, password).await?,
                // As Symfony's EsmtpTransport does, which PHP Laravel uses, a server that takes no
                // login gets the message without one...
                None => tracing::warn!(
                    target: MAIL_TARGET,
                    host = %self.settings.host,
                    "The SMTP server doesn't accept a login, so the mailer sends without its username",
                ),
            }
        }

        connection
            .command(&format!("MAIL FROM:<{}>", envelope.sender), &[250])
            .await?;
        for recipient in &envelope.recipients {
            connection
                .command(&format!("RCPT TO:<{recipient}>"), &[250, 251, 252])
                .await?;
        }
        connection.command("DATA", &[354]).await?;
        connection.send(&dot_stuffed(envelope.message)).await?;
        connection.answer("the message", &[250]).await?;
        // The server has the message now, so a failed goodbye changes nothing...
        let _ = connection.command("QUIT", &[221]).await;

        Ok(())
    }
}

impl Transport for SmtpTransport {
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        let message = email.to_mime().await?;
        let recipients: Vec<&str> = [email.to(), email.cc(), email.bcc()]
            .into_iter()
            .flatten()
            .map(super::Address::email)
            .collect();
        if recipients.is_empty() {
            return Err(refused("an email needs a recipient to go to an SMTP server"));
        }
        let envelope = Envelope {
            sender: email.from().email(),
            recipients,
            message: &message,
        };
        for address in std::iter::once(&envelope.sender).chain(&envelope.recipients) {
            if !fits_in_a_command(address) {
                return Err(refused(format!("`{address}` isn't an address an SMTP server accepts")));
            }
        }

        self.deliver(&envelope).await?;

        Ok(SentMessage::default())
    }
}

/// Who a message is from and for, which the server reads apart from the message's own headers.
struct Envelope<'a> {
    sender: &'a str,
    recipients: Vec<&'a str>,
    message: &'a [u8],
}

/// One connection to a server, which reads replies and writes commands with a time limit on each.
struct Connection<S> {
    stream: S,
    /// The bytes read past the reply the client last returned.
    unread: Vec<u8>,
    timeout: Duration,
}

/// A server's reply: its status code and the text of each of its lines.
#[derive(Debug)]
struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    fn text(&self) -> String {
        self.lines.join(" ")
    }
}

/// The extensions a server lists in its reply to `EHLO`, such as `STARTTLS` and `AUTH LOGIN PLAIN`.
#[derive(Debug, Default)]
struct Capabilities(Vec<String>);

impl Capabilities {
    fn has(&self, name: &str) -> bool {
        self.parameters(name).is_some()
    }

    /// The words after an extension's name, such as an `AUTH` line's mechanisms.
    fn parameters(&self, name: &str) -> Option<Vec<String>> {
        self.0.iter().find_map(|line| {
            let mut words = line.split([' ', '=']).filter(|word| !word.is_empty());
            words
                .next()?
                .eq_ignore_ascii_case(name)
                .then(|| words.map(str::to_ascii_uppercase).collect())
        })
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Connection<S> {
    const fn new(stream: S, timeout: Duration) -> Self {
        Self {
            stream,
            unread: Vec::new(),
            timeout,
        }
    }

    /// Greets the server with `EHLO`, or with `HELO` when the server doesn't know `EHLO`.
    async fn hello(&mut self, domain: &str) -> Result<Capabilities> {
        self.send(format!("EHLO {domain}\r\n").as_bytes()).await?;
        let reply = self.reply().await?;
        if reply.code == 250 {
            return Ok(Capabilities(reply.lines.into_iter().skip(1).collect()));
        }

        self.command(&format!("HELO {domain}"), &[250]).await?;

        Ok(Capabilities::default())
    }

    /// Logs in with each mechanism this client knows that the server offers, in the order of
    /// [`MECHANISMS`], until one works. After a refused mechanism the client sends `RSET` and tries
    /// the next, as Symfony's `EsmtpTransport` does. When every mechanism is refused, the error
    /// holds each mechanism's reply, and never the credentials.
    async fn authenticate(&mut self, offered: &[String], username: &str, password: &str) -> Result<()> {
        let mut refusals: Vec<(&str, Reply)> = Vec::new();
        for mechanism in MECHANISMS {
            if !offered.iter().any(|offered| offered == mechanism) {
                continue;
            }
            match self.log_in(mechanism, username, password).await? {
                Ok(()) => return Ok(()),
                Err(reply) => {
                    // A server that ends the conversation fails the next mechanism anyway...
                    let _ = self.command("RSET", &[250]).await;
                    refusals.push((mechanism, reply));
                }
            }
        }

        let Some((_, last)) = refusals.last() else {
            return Err(refused(format!(
                "the SMTP server offers no login this mailer knows, only {}",
                offered.join(", ")
            )));
        };
        let mut message = format!(
            "the SMTP server refused the login with {}",
            refusals
                .iter()
                .map(|(mechanism, _)| *mechanism)
                .collect::<Vec<_>>()
                .join(", ")
        );
        for (mechanism, reply) in &refusals {
            let _ = write!(message, "; {mechanism} got {} {}", reply.code, reply.text());
        }
        // A `5xx` reply is final, and logging in again gets the same one...
        Err(if (500..600).contains(&last.code) {
            refused(message)
        } else {
            crate::error::fail(message)
        })
    }

    /// Logs in with one mechanism. Returns the server's reply as the inner error when the server
    /// refuses the mechanism, and fails when the connection does.
    async fn log_in(
        &mut self,
        mechanism: &str,
        username: &str,
        password: &str,
    ) -> Result<std::result::Result<(), Reply>> {
        // Returns the reply as a refusal unless its code is `$code`...
        macro_rules! expect_code {
            ($reply:expr, $code:expr) => {{
                let reply = $reply;
                if reply.code != $code {
                    return Ok(Err(reply));
                }
                reply
            }};
        }

        match mechanism {
            "CRAM-MD5" => {
                let challenge = expect_code!(self.exchange("AUTH CRAM-MD5").await?, 334);
                // PHP's base64_decode, which Symfony uses, reads a malformed challenge as empty...
                let challenge = STANDARD
                    .decode(challenge.lines.first().map_or("", |line| line.trim()))
                    .unwrap_or_default();
                if password.is_empty() {
                    return Err(refused("the SMTP mailer needs a password to log in with CRAM-MD5"));
                }
                let response = format!("{username} {}", cram_md5(password, &challenge));
                expect_code!(self.exchange(&STANDARD.encode(response)).await?, 235);
            }
            "LOGIN" => {
                expect_code!(self.exchange("AUTH LOGIN").await?, 334);
                expect_code!(self.exchange(&STANDARD.encode(username)).await?, 334);
                expect_code!(self.exchange(&STANDARD.encode(password)).await?, 235);
            }
            "PLAIN" => {
                let credentials = STANDARD.encode(format!("\0{username}\0{password}"));
                expect_code!(self.exchange(&format!("AUTH PLAIN {credentials}")).await?, 235);
            }
            "XOAUTH2" => {
                // The password is the OAuth access token...
                let credentials = STANDARD.encode(format!("user={username}\x01auth=Bearer {password}\x01\x01"));
                expect_code!(self.exchange(&format!("AUTH XOAUTH2 {credentials}")).await?, 235);
            }
            _ => unreachable!("only the mechanisms in MECHANISMS are tried"),
        }

        Ok(Ok(()))
    }

    /// Sends a command, which may hold a credential, and returns the server's reply whatever its
    /// code. Only a failed connection is an error.
    async fn exchange(&mut self, command: &str) -> Result<Reply> {
        self.send(format!("{command}\r\n").as_bytes()).await?;
        self.reply().await
    }

    /// Sends a command and returns the server's reply when its code is one of `expected`.
    async fn command(&mut self, command: &str, expected: &[u16]) -> Result<Reply> {
        self.send(format!("{command}\r\n").as_bytes()).await?;
        // A command's first word names it, and the rest may hold an address...
        self.answer(command.split([' ', ':']).next().unwrap_or(command), expected)
            .await
    }

    /// Reads a reply that no command asked for, such as the server's greeting.
    async fn expect(&mut self, expected: &[u16]) -> Result<Reply> {
        self.answer("the connection", expected).await
    }

    /// Reads the reply to `asked` and returns it when its code is one of `expected`.
    async fn answer(&mut self, asked: &str, expected: &[u16]) -> Result<Reply> {
        let reply = self.reply().await?;
        if expected.contains(&reply.code) {
            return Ok(reply);
        }

        let message = format!("the SMTP server answered {asked} with {} {}", reply.code, reply.text());
        // A `5xx` reply is final, and sending the message again gets the same one...
        Err(if (500..600).contains(&reply.code) {
            refused(message)
        } else {
            crate::error::fail(message)
        })
    }

    async fn send(&mut self, bytes: &[u8]) -> Result<()> {
        within(self.timeout, async {
            self.stream.write_all(bytes).await?;
            self.stream.flush().await
        })
        .await
        .map_err(|error| crate::error::fail(format!("the SMTP server stopped reading: {error}")))
    }

    /// Reads one reply, whose last line has a space after its code where the others have a `-`.
    async fn reply(&mut self) -> Result<Reply> {
        let mut lines = Vec::new();
        loop {
            let line = self.line().await?;
            let code = line.get(..3).and_then(|code| code.parse::<u16>().ok());
            let Some(code) = code else {
                return Err(crate::error::fail(format!(
                    "the SMTP server sent a line that isn't a reply: {line}"
                )));
            };
            let last = line.as_bytes().get(3) != Some(&b'-');
            lines.push(line.get(4..).unwrap_or_default().to_owned());
            if last {
                return Ok(Reply { code, lines });
            }
        }
    }

    async fn line(&mut self) -> Result<String> {
        loop {
            if let Some(end) = self.unread.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.unread.drain(..=end).collect();
                return Ok(String::from_utf8_lossy(&line).trim_end().to_owned());
            }
            if self.unread.len() > MAX_REPLY {
                return Err(crate::error::fail("the SMTP server sent a reply without an end"));
            }

            let mut chunk = [0; 1024];
            let read = within(self.timeout, self.stream.read(&mut chunk))
                .await
                .map_err(|error| crate::error::fail(format!("the SMTP server stopped answering: {error}")))?;
            if read == 0 {
                return Err(crate::error::fail("the SMTP server closed the connection"));
            }
            self.unread.extend_from_slice(&chunk[..read]);
        }
    }
}

/// Runs an I/O operation, failing it when it takes longer than `timeout`.
async fn within<T>(timeout: Duration, operation: impl Future<Output = std::io::Result<T>>) -> std::io::Result<T> {
    match tokio::time::timeout(timeout, operation).await {
        Ok(result) => result,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("no answer within {} seconds", timeout.as_secs()),
        )),
    }
}

/// Whether an address can stand between the angle brackets of a command. Only a quoted name before
/// the `@` may hold spaces, as in `"jane doe"@example.com`.
fn fits_in_a_command(address: &str) -> bool {
    let quoted = || {
        address.rsplit_once('@').is_some_and(|(name, domain)| {
            name.len() > 2 && name.starts_with('"') && name.ends_with('"') && !domain.contains(' ')
        })
    };

    !address.contains(['\r', '\n', '<', '>']) && (!address.contains(' ') || quoted())
}

/// The address that a mailer's `source_ip` names. An IPv6 address may be in brackets, as PHP wants
/// it.
fn source_address(written: &str) -> Result<IpAddr> {
    let address = written
        .strip_prefix('[')
        .and_then(|address| address.strip_suffix(']'))
        .unwrap_or(written);

    address.parse().map_err(|_| {
        refused(format!(
            "the SMTP mailer connects from `{}`, which isn't an IP address",
            written.escape_debug()
        ))
    })
}

/// Connects to the server, from the `source` address when there's one. The server's addresses of
/// the other IP version are then passed over.
async fn connect(host: &str, port: u16, source: Option<IpAddr>) -> std::io::Result<TcpStream> {
    let Some(source) = source else {
        return TcpStream::connect((host, port)).await;
    };

    let mut failure = None;
    for address in tokio::net::lookup_host((host, port)).await? {
        if address.is_ipv4() != source.is_ipv4() {
            continue;
        }
        let socket = if source.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        socket.bind(SocketAddr::new(source, 0))?;
        match socket.connect(address).await {
            Ok(stream) => return Ok(stream),
            Err(error) => failure = Some(error),
        }
    }

    Err(failure.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            format!("the server has no address that `{source}` can connect to"),
        )
    }))
}

/// Whether a certificate has a fingerprint, compared as PHP compares its `peer_fingerprint`: in
/// either case, and never when the algorithm is unknown.
fn has_fingerprint(certificate: &[u8], expected: &PeerFingerprint) -> bool {
    let algorithm = match (expected.algorithm.as_deref(), expected.digest.len()) {
        (Some(algorithm), _) => algorithm.to_ascii_lowercase(),
        (None, 32) => "md5".to_owned(),
        (None, 40) => "sha1".to_owned(),
        (None, _) => return false,
    };
    let digest = match algorithm.as_str() {
        "md5" => Md5::digest(certificate).to_vec(),
        "sha1" => sha1::Sha1::digest(certificate).to_vec(),
        "sha224" => sha2::Sha224::digest(certificate).to_vec(),
        "sha256" => sha2::Sha256::digest(certificate).to_vec(),
        "sha384" => sha2::Sha384::digest(certificate).to_vec(),
        "sha512" => sha2::Sha512::digest(certificate).to_vec(),
        _ => return false,
    };
    let actual = digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    });

    actual.eq_ignore_ascii_case(&expected.digest)
}

/// The web's certificate authorities.
fn web_roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    roots
}

/// The web's certificate authorities, and those the operating system trusts.
fn web_and_system_roots() -> RootCertStore {
    let mut roots = web_roots();
    for certificate in rustls_native_certs::load_native_certs().certs {
        // The system may trust certificates that rustls can't read. The others still count.
        let _ = roots.add(certificate);
    }

    roots
}

/// Encrypts a connection, checking that the server's certificate names `host` and comes from one
/// of the authorities in `roots`. Without `roots`, any certificate is accepted.
async fn encrypt(
    host: &str,
    tcp: TcpStream,
    timeout: Duration,
    roots: Option<fn() -> RootCertStore>,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
    crate::tls::install_crypto_provider();

    let config = if let Some(roots) = roots {
        // The operating system's authorities are read from files...
        let roots = tokio::task::spawn_blocking(roots)
            .await
            .map_err(|error| crate::error::fail(format!("couldn't load the certificate authorities: {error}")))?;

        ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth()
    } else {
        let builder = ClientConfig::builder();
        let algorithms = builder.crypto_provider().signature_verification_algorithms;

        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate(algorithms)))
            .with_no_client_auth()
    };
    let name = ServerName::try_from(host.to_owned())
        .map_err(|error| refused(format!("`{host}` isn't a host name TLS can check: {error}")))?;

    within(timeout, TlsConnector::from(Arc::new(config)).connect(name, tcp))
        .await
        .map_err(|error| {
            crate::error::fail(format!(
                "the connection to the SMTP server `{host}` couldn't be encrypted: {error}"
            ))
        })
}

/// Accepts any certificate, whoever issued it and whatever it names. The server must still prove
/// that it holds the certificate's key.
#[derive(Debug)]
struct AnyCertificate(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, certificate, signature, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, signature, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// A message as `DATA` sends it: a line that starts with a dot gets another, so the server doesn't
/// take it for the end, and the message ends with a line that holds one dot.
fn dot_stuffed(message: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(message.len() + 16);
    let mut at_line_start = true;
    for byte in message {
        if at_line_start && *byte == b'.' {
            data.push(b'.');
        }
        data.push(*byte);
        at_line_start = *byte == b'\n';
    }
    if !data.ends_with(b"\r\n") {
        data.extend_from_slice(b"\r\n");
    }
    data.extend_from_slice(b".\r\n");

    data
}

/// The `CRAM-MD5` digest of a server's challenge (RFC 2195): HMAC-MD5 keyed with the password, in
/// lowercase hexadecimal. HMAC hashes a key longer than 64 bytes first, as Symfony's
/// `CramMd5Authenticator` does.
fn cram_md5(password: &str, challenge: &[u8]) -> String {
    let mut mac = <Hmac<Md5> as KeyInit>::new_from_slice(password.as_bytes()).expect("HMAC accepts keys of any size");
    mac.update(challenge);

    mac.finalize()
        .into_bytes()
        .iter()
        .fold(String::with_capacity(32), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[track_caller]
fn refused(message: impl Into<String>) -> Error {
    Error::new(500, Refused(message.into()))
}

#[track_caller]
fn unreachable_server(host: &str, port: u16, error: &std::io::Error) -> Error {
    crate::error::fail(format!("the SMTP server `{host}:{port}` couldn't be reached: {error}"))
}

#[cfg(test)]
mod tests {
    use rustls::ServerConfig;
    use rustls::pki_types::pem::PemObject as _;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio_rustls::TlsAcceptor;

    use super::*;

    /// When a server in a test encrypts its connection.
    #[derive(Clone, Copy, PartialEq)]
    enum Tls {
        Never,
        FromTheStart,
        /// After `STARTTLS`, which the server answers with this line.
        OnceAsked(&'static str),
    }

    const LOGGED_IN: &str = "235 2.7.0 Authentication successful";
    const REFUSED_LOGIN: &str = "535 5.7.8 Username and Password not accepted";

    /// The authority that issued the test server's certificate, which names `localhost` and
    /// `127.0.0.1`.
    fn test_roots() -> RootCertStore {
        let mut roots = RootCertStore::empty();
        let authority = include_bytes!("../../../reverb/src/reverb/testdata/ca.pem");
        roots.add(CertificateDer::from_pem_slice(authority).unwrap()).unwrap();

        roots
    }

    fn acceptor() -> TlsAcceptor {
        crate::tls::install_crypto_provider();
        let certificate = include_bytes!("../../../reverb/src/reverb/testdata/localhost.pem");
        let key = include_bytes!("../../../reverb/src/reverb/testdata/localhost-key.pem");
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(certificate).unwrap()],
                PrivateKeyDer::from_pem_slice(key).unwrap(),
            )
            .unwrap();

        TlsAcceptor::from(Arc::new(config))
    }

    /// Starts an SMTP server for one connection, which answers a login with `login`. Returns its
    /// port and the lines it will have received, with `(TLS)` where the encryption started.
    async fn server(tls: Tls, login: &'static str) -> (u16, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = tokio::spawn(async move {
            let mut received = Vec::new();
            let (mut tcp, _) = listener.accept().await.unwrap();
            let tcp = if tls == Tls::FromTheStart {
                tcp
            } else {
                tcp.write_all(b"220 mail.test ESMTP\r\n").await.unwrap();
                match talk(tcp, tls, login, &mut received).await {
                    Some(tcp) => tcp,
                    None => return received,
                }
            };
            // The handshake fails when the client doesn't trust the certificate...
            let Ok(mut encrypted) = acceptor().accept(tcp).await else {
                return received;
            };
            received.push("(TLS)".to_owned());
            if tls == Tls::FromTheStart {
                encrypted.write_all(b"220 mail.test ESMTP\r\n").await.unwrap();
            }
            talk(encrypted, Tls::Never, login, &mut received).await;

            received
        });

        (port, received)
    }

    /// Answers a client until it leaves, or returns the connection once the client may encrypt it.
    async fn talk<S>(stream: S, tls: Tls, login: &str, received: &mut Vec<String>) -> Option<S>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut stream = BufReader::new(stream);
        let mut reading_message = false;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return None;
            }
            let line = line.trim_end().to_owned();
            received.push(line.clone());
            if reading_message && line != "." {
                continue;
            }

            let reply = match (line.as_str(), tls) {
                (".", _) => "250 2.0.0 Ok: queued",
                ("STARTTLS", Tls::OnceAsked(reply)) => reply,
                ("DATA", _) => "354 End data with <CR><LF>.<CR><LF>",
                ("QUIT", _) => "221 2.0.0 Bye",
                (line, Tls::OnceAsked(_)) if line.starts_with("EHLO") => {
                    "250-mail.test\r\n250-STARTTLS\r\n250 AUTH PLAIN"
                }
                (line, _) if line.starts_with("EHLO") => "250-mail.test\r\n250 AUTH PLAIN",
                (line, _) if line.starts_with("AUTH") => login,
                _ => "250 2.1.0 Ok",
            };
            reading_message = line == "DATA";
            stream.write_all(format!("{reply}\r\n").as_bytes()).await.ok()?;
            stream.flush().await.ok()?;
            if line == "STARTTLS" && reply.starts_with("220") {
                return Some(stream.into_inner());
            }
        }
    }

    async fn deliver(settings: Smtp, roots: fn() -> RootCertStore) -> Result<()> {
        let envelope = Envelope {
            sender: "orders@acme.test",
            recipients: vec!["taylor@laravel.com"],
            message: b"Subject: Hi\r\n\r\nHi",
        };

        SmtpTransport {
            settings: settings.credentials("mailer", "s3cret"),
            roots,
            next_send: Mutex::const_new(None),
        }
        .deliver(&envelope)
        .await
    }

    fn login() -> String {
        format!("AUTH PLAIN {}", STANDARD.encode("\0mailer\0s3cret"))
    }

    const MESSAGE: [&str; 8] = [
        "MAIL FROM:<orders@acme.test>",
        "RCPT TO:<taylor@laravel.com>",
        "DATA",
        "Subject: Hi",
        "",
        "Hi",
        ".",
        "QUIT",
    ];

    #[test]
    fn the_systems_authorities_are_trusted_only_when_asked_for() {
        let plain = SmtpTransport::new(Smtp::new("mail.test", 465));
        let trusting = SmtpTransport::new(Smtp::new("mail.test", 465).trust_system_roots());
        let system = rustls_native_certs::load_native_certs().certs;
        let mut readable = RootCertStore::empty();
        let (added, _) = readable.add_parsable_certificates(system);

        assert_eq!((plain.roots)().len(), web_roots().len());
        assert_eq!((trusting.roots)().len(), web_roots().len() + added);
    }

    #[tokio::test]
    async fn smtps_encrypts_before_the_server_says_anything() {
        let (port, received) = server(Tls::FromTheStart, LOGGED_IN).await;

        deliver(Smtp::new("localhost", port).scheme("smtps"), test_roots)
            .await
            .unwrap();

        let login = login();
        let expected = ["(TLS)", "EHLO [127.0.0.1]", &login].into_iter().chain(MESSAGE);
        assert_eq!(received.await.unwrap(), expected.collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_mistyped_scheme_fails_before_the_mailer_connects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let timeout = Duration::from_millis(300);

        let error = deliver(
            Smtp::new("127.0.0.1", port).scheme("smpts").timeout(timeout),
            test_roots,
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("uses the scheme `smpts`"), "{error}");
        assert!(tokio::time::timeout(timeout, listener.accept()).await.is_err());
    }

    #[tokio::test]
    async fn an_empty_scheme_and_one_in_capitals_are_accepted() {
        for scheme in ["", "SMTP"] {
            let (port, received) = server(Tls::Never, LOGGED_IN).await;

            deliver(Smtp::new("127.0.0.1", port).scheme(scheme), test_roots)
                .await
                .unwrap();

            assert_eq!(received.await.unwrap().last().unwrap(), "QUIT");
        }
    }

    #[tokio::test]
    async fn starttls_encrypts_the_login_and_the_message() {
        let (port, received) = server(Tls::OnceAsked("220 2.0.0 Ready to start TLS"), LOGGED_IN).await;

        // The certificate names the server's IP address too...
        deliver(Smtp::new("127.0.0.1", port), test_roots).await.unwrap();

        let login = login();
        let expected = [
            "EHLO [127.0.0.1]",
            "STARTTLS",
            "(TLS)",
            // What the server said before the encryption doesn't count...
            "EHLO [127.0.0.1]",
            &login,
        ];
        assert_eq!(
            received.await.unwrap(),
            expected.into_iter().chain(MESSAGE).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn a_server_without_tls_gets_the_message_unencrypted() {
        let (port, received) = server(Tls::Never, LOGGED_IN).await;

        deliver(Smtp::new("127.0.0.1", port), test_roots).await.unwrap();

        let login = login();
        let expected = ["EHLO [127.0.0.1]", &login].into_iter().chain(MESSAGE);
        assert_eq!(received.await.unwrap(), expected.collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_refused_login_is_final_and_keeps_the_password_out_of_the_error() {
        for (tls, scheme) in [
            (Tls::Never, "smtp"),
            (Tls::FromTheStart, "smtps"),
            (Tls::OnceAsked("220 2.0.0 Ready to start TLS"), "smtp"),
        ] {
            let (port, received) = server(tls, REFUSED_LOGIN).await;

            let error = deliver(Smtp::new("127.0.0.1", port).scheme(scheme), test_roots)
                .await
                .unwrap_err();

            assert!(crate::queue::delivery::refused(&error), "{error}");
            let error = format!("{error:#} {error:?}");
            assert!(error.contains(REFUSED_LOGIN), "{error}");
            assert!(!error.contains("s3cret"), "{error}");
            assert!(!error.contains(&STANDARD.encode("\0mailer\0s3cret")), "{error}");
            // The client resets after the refusal, as Symfony does, and has no other mechanism to try...
            let received = received.await.unwrap();
            assert_eq!(received[received.len() - 2..], [login(), "RSET".to_owned()]);
        }
    }

    /// Starts a server without TLS for one connection, which answers each line with `answer`,
    /// except the message and the commands around it. Returns its port and the lines it will have
    /// received.
    async fn scripted(answer: fn(&str) -> String) -> (u16, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            tcp.write_all(b"220 mail.test ESMTP\r\n").await.unwrap();
            let mut stream = BufReader::new(tcp);
            let mut received = Vec::new();
            let mut reading_message = false;
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return received;
                }
                let line = line.trim_end().to_owned();
                received.push(line.clone());
                if reading_message && line != "." {
                    continue;
                }
                let reply = match line.as_str() {
                    "." => "250 2.0.0 Ok: queued".to_owned(),
                    "DATA" => "354 End data with <CR><LF>.<CR><LF>".to_owned(),
                    "QUIT" => "221 2.0.0 Bye".to_owned(),
                    "RSET" => "250 2.0.0 Ok".to_owned(),
                    line if line.starts_with("MAIL FROM") || line.starts_with("RCPT TO") => "250 2.1.0 Ok".to_owned(),
                    line => answer(line),
                };
                reading_message = line == "DATA";
                if stream.write_all(format!("{reply}\r\n").as_bytes()).await.is_err() {
                    return received;
                }
            }
        });

        (port, received)
    }

    /// The challenge of the `CRAM-MD5` example in RFC 2195.
    const CHALLENGE: &str = "<1896.697170952@postoffice.reston.mci.net>";

    #[test]
    fn the_cram_md5_digest_matches_the_rfc_example() {
        assert_eq!(
            cram_md5("tanstaaftanstaaf", CHALLENGE.as_bytes()),
            "b913a602c7eda7a495b4e6e7334d3890"
        );
    }

    #[tokio::test]
    async fn cram_md5_comes_first_and_answers_the_servers_challenge() {
        let (port, received) = scripted(|line| match line {
            line if line.starts_with("EHLO") => "250-mail.test\r\n250 AUTH LOGIN PLAIN CRAM-MD5 XOAUTH2".to_owned(),
            "AUTH CRAM-MD5" => format!("334 {}", STANDARD.encode(CHALLENGE)),
            _ => LOGGED_IN.to_owned(),
        })
        .await;

        deliver(Smtp::new("127.0.0.1", port), test_roots).await.unwrap();

        let response = STANDARD.encode(format!("mailer {}", cram_md5("s3cret", CHALLENGE.as_bytes())));
        let expected = ["EHLO [127.0.0.1]", "AUTH CRAM-MD5", &response]
            .into_iter()
            .chain(MESSAGE);
        assert_eq!(received.await.unwrap(), expected.collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_refused_mechanism_is_reset_and_the_next_one_is_tried() {
        let (port, received) = scripted(|line| match line {
            line if line.starts_with("EHLO") => "250-mail.test\r\n250 AUTH LOGIN CRAM-MD5".to_owned(),
            "AUTH CRAM-MD5" => "504 5.5.4 Mechanism not available".to_owned(),
            "AUTH LOGIN" => "334 VXNlcm5hbWU6".to_owned(),
            line if line == STANDARD.encode("mailer") => "334 UGFzc3dvcmQ6".to_owned(),
            _ => LOGGED_IN.to_owned(),
        })
        .await;

        deliver(Smtp::new("127.0.0.1", port), test_roots).await.unwrap();

        let (username, password) = (STANDARD.encode("mailer"), STANDARD.encode("s3cret"));
        let expected = [
            "EHLO [127.0.0.1]",
            "AUTH CRAM-MD5",
            "RSET",
            "AUTH LOGIN",
            &username,
            &password,
        ];
        assert_eq!(
            received.await.unwrap(),
            expected.into_iter().chain(MESSAGE).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn xoauth2_sends_the_password_as_a_bearer_token() {
        let (port, received) = scripted(|line| match line {
            line if line.starts_with("EHLO") => "250-mail.test\r\n250 AUTH XOAUTH2".to_owned(),
            _ => LOGGED_IN.to_owned(),
        })
        .await;

        deliver(Smtp::new("127.0.0.1", port), test_roots).await.unwrap();

        let login = format!(
            "AUTH XOAUTH2 {}",
            STANDARD.encode("user=mailer\x01auth=Bearer s3cret\x01\x01")
        );
        let expected = ["EHLO [127.0.0.1]", &login].into_iter().chain(MESSAGE);
        assert_eq!(received.await.unwrap(), expected.collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn every_refused_mechanism_is_reported_without_the_credentials() {
        let (port, received) = scripted(|line| match line {
            line if line.starts_with("EHLO") => "250-mail.test\r\n250 AUTH XOAUTH2 PLAIN".to_owned(),
            line if line.starts_with("AUTH PLAIN") => REFUSED_LOGIN.to_owned(),
            line if line.starts_with("AUTH XOAUTH2") => "454 4.7.0 Temporary authentication failure".to_owned(),
            _ => "250 2.0.0 Ok".to_owned(),
        })
        .await;

        let error = deliver(Smtp::new("127.0.0.1", port), test_roots).await.unwrap_err();

        // The last refusal is temporary, so a queued email is tried again later...
        assert!(!crate::queue::delivery::refused(&error), "{error}");
        let error = format!("{error:#} {error:?}");
        assert!(error.contains("PLAIN got 535 5.7.8"), "{error}");
        assert!(error.contains("XOAUTH2 got 454 4.7.0"), "{error}");
        assert!(!error.contains("s3cret"), "{error}");
        assert!(!error.contains(&STANDARD.encode("\0mailer\0s3cret")), "{error}");
        let received = received.await.unwrap();
        assert_eq!(
            received.iter().filter(|line| *line == "RSET").count(),
            2,
            "{received:?}"
        );
        assert!(
            !received.iter().any(|line| line.starts_with("MAIL FROM")),
            "{received:?}"
        );
    }

    #[tokio::test]
    async fn a_server_that_takes_no_login_gets_the_message_without_one() {
        let (port, received) = scripted(|line| match line {
            line if line.starts_with("EHLO") => "250-mail.test\r\n250 SIZE 10240000".to_owned(),
            _ => "502 5.5.1 Unrecognized command".to_owned(),
        })
        .await;

        // The mailer has a username, which the server doesn't ask for...
        deliver(Smtp::new("127.0.0.1", port), test_roots).await.unwrap();

        let expected = ["EHLO [127.0.0.1]"].into_iter().chain(MESSAGE);
        assert_eq!(received.await.unwrap(), expected.collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn cram_md5_needs_a_password() {
        let (port, received) = scripted(|line| match line {
            line if line.starts_with("EHLO") => "250-mail.test\r\n250 AUTH CRAM-MD5".to_owned(),
            _ => format!("334 {}", STANDARD.encode(CHALLENGE)),
        })
        .await;
        let envelope = Envelope {
            sender: "orders@acme.test",
            recipients: vec!["taylor@laravel.com"],
            message: b"Subject: Hi\r\n\r\nHi",
        };

        let error = SmtpTransport {
            settings: Smtp::new("127.0.0.1", port).credentials("mailer", ""),
            roots: test_roots,
            next_send: Mutex::const_new(None),
        }
        .deliver(&envelope)
        .await
        .unwrap_err();

        assert!(crate::queue::delivery::refused(&error), "{error}");
        assert!(error.to_string().contains("needs a password"), "{error}");
        assert_eq!(received.await.unwrap(), ["EHLO [127.0.0.1]", "AUTH CRAM-MD5"]);
    }

    #[tokio::test]
    async fn a_certificate_from_an_unknown_authority_gets_no_login() {
        for (tls, scheme) in [
            (Tls::FromTheStart, "smtps"),
            (Tls::OnceAsked("220 2.0.0 Ready to start TLS"), "smtp"),
        ] {
            let (port, received) = server(tls, LOGGED_IN).await;

            let error = deliver(Smtp::new("localhost", port).scheme(scheme), web_roots)
                .await
                .unwrap_err();

            // Not final, since the server's certificate may be renewed before another attempt...
            assert!(!crate::queue::delivery::refused(&error), "{error}");
            assert!(error.to_string().contains("couldn't be encrypted"), "{error}");
            let received = received.await.unwrap();
            assert!(!received.iter().any(|line| line.starts_with("AUTH")), "{received:?}");
        }
    }

    #[tokio::test]
    async fn a_mailer_that_requires_tls_sends_nothing_unencrypted() {
        let offered = Tls::OnceAsked("220 2.0.0 Ready to start TLS");
        for (tls, settings) in [
            (Tls::Never, Smtp::new("127.0.0.1", 0)),
            (offered, Smtp::new("127.0.0.1", 0).without_auto_tls()),
        ] {
            let (port, received) = server(tls, LOGGED_IN).await;

            let error = deliver(Smtp { port, ..settings }.require_tls(), test_roots)
                .await
                .unwrap_err();

            assert!(crate::queue::delivery::refused(&error), "{error}");
            assert!(error.to_string().contains("requires TLS"), "{error}");
            assert_eq!(received.await.unwrap(), ["EHLO [127.0.0.1]"]);
        }

        let (port, received) = server(offered, LOGGED_IN).await;
        deliver(Smtp::new("127.0.0.1", port).require_tls(), test_roots)
            .await
            .unwrap();
        assert!(received.await.unwrap().contains(&"(TLS)".to_owned()));
    }

    #[tokio::test]
    async fn a_mailer_without_automatic_tls_ignores_starttls() {
        let (port, received) = server(Tls::OnceAsked("220 2.0.0 Ready to start TLS"), LOGGED_IN).await;

        deliver(Smtp::new("127.0.0.1", port).without_auto_tls(), test_roots)
            .await
            .unwrap();

        let received = received.await.unwrap();
        assert!(
            !received.iter().any(|line| line == "STARTTLS" || line == "(TLS)"),
            "{received:?}"
        );
    }

    #[tokio::test]
    async fn a_mailer_without_peer_verification_accepts_any_certificate() {
        for (tls, scheme) in [
            (Tls::FromTheStart, "smtps"),
            (Tls::OnceAsked("220 2.0.0 Ready to start TLS"), "smtp"),
        ] {
            let (port, received) = server(tls, LOGGED_IN).await;
            let settings = Smtp::new("localhost", port).scheme(scheme).without_peer_verification();

            deliver(settings, web_roots).await.unwrap();

            assert!(received.await.unwrap().contains(&"(TLS)".to_owned()), "{scheme}");
        }
    }

    /// The fingerprint of the test server's certificate.
    fn fingerprint(digest: fn(&[u8]) -> Vec<u8>) -> String {
        let certificate = include_bytes!("../../../reverb/src/reverb/testdata/localhost.pem");
        let certificate = CertificateDer::from_pem_slice(certificate).unwrap();

        hex::encode(digest(&certificate))
    }

    // What PHP 8.3's `peer_fingerprint` stream option accepts and refuses...
    #[tokio::test]
    async fn a_certificate_must_have_every_expected_fingerprint() {
        let md5 = fingerprint(|bytes| Md5::digest(bytes).to_vec());
        let sha1 = fingerprint(|bytes| sha1::Sha1::digest(bytes).to_vec());
        let sha256 = fingerprint(|bytes| sha2::Sha256::digest(bytes).to_vec());
        let with_colons = sha1
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).unwrap())
            .collect::<Vec<_>>()
            .join(":");
        let zeros = "0".repeat(40);
        let smtp = || Smtp::new("localhost", 0).without_peer_verification();

        for (settings, accepted) in [
            (smtp().peer_fingerprint(&md5), true),
            (smtp().peer_fingerprint(&sha1), true),
            (smtp().peer_fingerprint(sha1.to_uppercase()), true),
            (smtp().peer_fingerprint_of("sha256", &sha256), true),
            (smtp().peer_fingerprint_of("SHA1", &sha1).peer_fingerprint(&md5), true),
            (smtp().peer_fingerprint(with_colons), false),
            (smtp().peer_fingerprint(&sha256), false),
            (smtp().peer_fingerprint(&zeros), false),
            (smtp().peer_fingerprint(""), false),
            (smtp().peer_fingerprint_of("nope", &sha256), false),
            (
                smtp().peer_fingerprint_of("sha256", &sha256).peer_fingerprint(&zeros),
                false,
            ),
            // A fingerprint doesn't stand in for the authority...
            (Smtp::new("localhost", 0).peer_fingerprint(&sha1), false),
        ] {
            for (tls, scheme) in [
                (Tls::FromTheStart, "smtps"),
                (Tls::OnceAsked("220 2.0.0 Ready to start TLS"), "smtp"),
            ] {
                let (port, received) = server(tls, LOGGED_IN).await;
                let expected = format!("{scheme} {:?}", settings.peer_fingerprints);
                let settings = Smtp {
                    port,
                    ..settings.clone().scheme(scheme)
                };

                assert_eq!(deliver(settings, web_roots).await.is_ok(), accepted, "{expected}");
                let logged_in = received.await.unwrap().contains(&login());
                assert_eq!(logged_in, accepted, "{expected}");
            }
        }
    }

    #[tokio::test]
    async fn a_mailer_connects_from_its_source_address() {
        for (source, peer) in [("127.0.0.2", "127.0.0.2"), ("", "127.0.0.1")] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let sending = tokio::spawn(deliver(Smtp::new("127.0.0.1", port).source_ip(source), web_roots));

            let (connection, from) = listener.accept().await.unwrap();
            assert_eq!(from.ip().to_string(), peer, "{source}");
            drop(connection);
            assert!(sending.await.unwrap().is_err());
        }

        let (port, received) = server(Tls::Never, LOGGED_IN).await;
        for (source, message) in [
            ("office", "`office`, which isn't an IP address"),
            ("[::1]", "no address that `::1` can connect to"),
        ] {
            let error = deliver(Smtp::new("127.0.0.1", port).source_ip(source), web_roots)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{error}");
        }
        received.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn emails_past_the_limit_of_a_second_wait_for_their_turn() {
        let waited = async |limit: Option<f64>| {
            let transport = SmtpTransport::new(Smtp {
                max_per_second: limit,
                ..Smtp::new("mail.test", 25)
            });
            let start = Instant::now();
            transport.wait_for_turn().await;
            tokio::join!(transport.wait_for_turn(), transport.wait_for_turn());
            start.elapsed().as_millis()
        };

        // Three emails at two a second leave at 0, 0.5, and 1 seconds. Tokio's timer rounds up...
        assert!((1000..1010).contains(&waited(Some(2.0)).await));
        assert!((4000..4010).contains(&waited(Some(0.5)).await));
        for unlimited in [None, Some(0.0), Some(-1.0), Some(f64::NAN)] {
            assert_eq!(waited(unlimited).await, 0, "{unlimited:?}");
        }
    }

    #[test]
    fn only_a_quoted_name_may_hold_spaces() {
        for (address, fits) in [
            ("taylor@laravel.com", true),
            ("\"jane doe\"@example.com", true),
            ("jane doe@example.com", false),
            ("\"jane doe\"@exam ple.com", false),
            ("\"jane> doe\"@example.com", false),
            ("\"jane\r\ndoe\"@example.com", false),
            ("\" @example.com", false),
        ] {
            assert_eq!(fits_in_a_command(address), fits, "{address:?}");
        }
    }

    #[tokio::test]
    async fn a_certificate_for_another_host_is_refused() {
        let (port, received) = server(Tls::FromTheStart, LOGGED_IN).await;
        let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();

        let error = encrypt("smtp.example.com", tcp, TIMEOUT, Some(test_roots))
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("`smtp.example.com` couldn't be encrypted"), "{error}");
        assert_eq!(received.await.unwrap(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_server_that_refuses_starttls_gets_no_login() {
        let (port, received) = server(Tls::OnceAsked("454 4.7.0 TLS not available"), LOGGED_IN).await;

        let error = deliver(Smtp::new("127.0.0.1", port), test_roots).await.unwrap_err();

        assert!(error.to_string().contains("454 4.7.0 TLS not available"), "{error}");
        assert_eq!(received.await.unwrap(), ["EHLO [127.0.0.1]", "STARTTLS"]);
    }

    #[tokio::test]
    async fn a_server_on_the_wrong_kind_of_port_fails_without_a_login() {
        // The client waits for a greeting that a TLS server doesn't send, and the other way around...
        let timeout = Duration::from_millis(300);
        let (tls_port, _received) = server(Tls::FromTheStart, LOGGED_IN).await;
        let plain = deliver(Smtp::new("127.0.0.1", tls_port).timeout(timeout), test_roots).await;
        assert!(plain.unwrap_err().to_string().contains("stopped answering"));

        let (plain_port, _received) = server(Tls::Never, LOGGED_IN).await;
        let encrypted = Smtp::new("127.0.0.1", plain_port).scheme("smtps").timeout(timeout);
        let error = deliver(encrypted, test_roots).await.unwrap_err();
        assert!(error.to_string().contains("couldn't be encrypted"), "{error}");
    }

    #[test]
    fn lines_that_start_with_a_dot_get_another() {
        assert_eq!(
            dot_stuffed(b"Hi\r\n.\r\n..two\r\nend."),
            b"Hi\r\n..\r\n...two\r\nend.\r\n.\r\n"
        );
        assert_eq!(dot_stuffed(b".first\r\n"), b"..first\r\n.\r\n");
        assert_eq!(dot_stuffed(b""), b"\r\n.\r\n");
    }

    #[test]
    fn capabilities_are_read_by_name_whatever_their_case() {
        let capabilities = Capabilities(vec![
            "PIPELINING".to_owned(),
            "starttls".to_owned(),
            "AUTH login PLAIN".to_owned(),
            "SIZE 10240000".to_owned(),
        ]);

        assert!(capabilities.has("STARTTLS"));
        assert!(!capabilities.has("CHUNKING"));
        assert_eq!(
            capabilities.parameters("AUTH"),
            Some(vec!["LOGIN".to_owned(), "PLAIN".to_owned()])
        );
        // Some servers write the mechanisms after an equals sign...
        let legacy = Capabilities(vec!["AUTH=PLAIN LOGIN".to_owned()]);
        assert_eq!(
            legacy.parameters("AUTH"),
            Some(vec!["PLAIN".to_owned(), "LOGIN".to_owned()])
        );
    }
}
