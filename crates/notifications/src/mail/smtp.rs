//! The `smtp` transport: an SMTP client for one message at a time.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use super::{Email, SentMessage, Transport};
use crate::config::mail::Smtp;
use crate::queue::delivery::Refused;
use crate::{Error, Result};

/// How long connecting, and each command's reply, may take unless the mailer sets a timeout.
const TIMEOUT: Duration = Duration::from_secs(60);

/// The longest reply the client reads, so a server can't make it buffer without end.
const MAX_REPLY: usize = 64 * 1024;

/// Sends email to an SMTP server: one connection for each message, encrypted when the mailer's
/// scheme or port asks for it or the server offers `STARTTLS`.
pub(super) struct SmtpTransport {
    settings: Smtp,
    /// The certificate authorities that a server's certificate may come from.
    roots: fn() -> RootCertStore,
}

impl SmtpTransport {
    pub(super) const fn new(settings: Smtp) -> Self {
        let roots = if settings.system_roots {
            web_and_system_roots
        } else {
            web_roots
        };

        Self { settings, roots }
    }

    fn timeout(&self) -> Duration {
        self.settings.timeout.map_or(TIMEOUT, |timeout| *timeout)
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
        let tcp = within(timeout, TcpStream::connect((host, port)))
            .await
            .map_err(|error| unreachable_server(host, port, &error))?;

        if settings.uses_implicit_tls() {
            let mut connection = Connection::new(encrypt(host, tcp, timeout, self.roots).await?, timeout);
            connection.expect(&[220]).await?;
            let capabilities = connection.hello(&settings.ehlo_domain()).await?;

            return self.converse(&mut connection, &capabilities, envelope).await;
        }

        let mut connection = Connection::new(tcp, timeout);
        connection.expect(&[220]).await?;
        let capabilities = connection.hello(&settings.ehlo_domain()).await?;
        if !capabilities.has("STARTTLS") {
            return self.converse(&mut connection, &capabilities, envelope).await;
        }

        connection.command("STARTTLS", &[220]).await?;
        let mut connection = Connection::new(encrypt(host, connection.stream, timeout, self.roots).await?, timeout);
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
            connection.authenticate(capabilities, username, password).await?;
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
            if address.contains(['\r', '\n', '<', '>', ' ']) {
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

    /// Logs in with the first mechanism this client knows that the server offers.
    async fn authenticate(&mut self, capabilities: &Capabilities, username: &str, password: &str) -> Result<()> {
        let Some(offered) = capabilities.parameters("AUTH") else {
            return Err(refused(
                "the SMTP server doesn't accept a login, but the mailer has a username",
            ));
        };
        let offers = |mechanism: &str| offered.iter().any(|offered| offered == mechanism);

        if offers("LOGIN") {
            self.command("AUTH LOGIN", &[334]).await?;
            self.secret(&STANDARD.encode(username), &[334]).await?;
            self.secret(&STANDARD.encode(password), &[235]).await?;
        } else if offers("PLAIN") {
            let credentials = STANDARD.encode(format!("\0{username}\0{password}"));
            self.secret(&format!("AUTH PLAIN {credentials}"), &[235]).await?;
        } else {
            return Err(refused(format!(
                "the SMTP server offers no login this mailer knows, only {}",
                offered.join(", ")
            )));
        }

        Ok(())
    }

    /// Sends a command and returns the server's reply when its code is one of `expected`.
    async fn command(&mut self, command: &str, expected: &[u16]) -> Result<Reply> {
        self.send(format!("{command}\r\n").as_bytes()).await?;
        // A command's first word names it, and the rest may hold an address...
        self.answer(command.split([' ', ':']).next().unwrap_or(command), expected)
            .await
    }

    /// Sends a command that holds a credential, which an error must not repeat.
    async fn secret(&mut self, command: &str, expected: &[u16]) -> Result<Reply> {
        self.send(format!("{command}\r\n").as_bytes()).await?;
        self.answer("AUTH", expected).await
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
/// of the authorities in `roots`.
async fn encrypt(
    host: &str,
    tcp: TcpStream,
    timeout: Duration,
    roots: fn() -> RootCertStore,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
    crate::tls::install_crypto_provider();

    // The operating system's authorities are read from files...
    let roots = tokio::task::spawn_blocking(roots)
        .await
        .map_err(|error| crate::error::fail(format!("couldn't load the certificate authorities: {error}")))?;
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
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
            assert_eq!(received.await.unwrap().last(), Some(&login()));
        }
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
    async fn a_certificate_for_another_host_is_refused() {
        let (port, received) = server(Tls::FromTheStart, LOGGED_IN).await;
        let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();

        let error = encrypt("smtp.example.com", tcp, TIMEOUT, test_roots)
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
