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
}

impl SmtpTransport {
    pub(super) const fn new(settings: Smtp) -> Self {
        Self { settings }
    }

    fn timeout(&self) -> Duration {
        self.settings.timeout.map_or(TIMEOUT, |timeout| *timeout)
    }

    async fn deliver(&self, envelope: &Envelope<'_>) -> Result<()> {
        let settings = &self.settings;
        let (host, port) = (settings.host.as_str(), settings.effective_port());
        let timeout = self.timeout();
        let tcp = within(timeout, TcpStream::connect((host, port)))
            .await
            .map_err(|error| unreachable_server(host, port, &error))?;

        if settings.uses_implicit_tls() {
            let mut connection = Connection::new(encrypt(host, tcp, timeout).await?, timeout);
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
        let mut connection = Connection::new(encrypt(host, connection.stream, timeout).await?, timeout);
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

/// Encrypts a connection, checking the server's certificate against the web's certificate
/// authorities.
async fn encrypt(host: &str, tcp: TcpStream, timeout: Duration) -> Result<tokio_rustls::client::TlsStream<TcpStream>> {
    crate::tls::install_crypto_provider();

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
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
    use super::*;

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
