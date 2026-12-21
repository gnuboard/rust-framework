use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::time::Instant;
use tracing::Instrument;

use super::drivers::MailerDefinition;
use super::{Email, SentMessage};
use crate::Result;
use crate::container::LazyDriver;
use crate::foundation::telemetry::MAIL_TARGET;

/// Sends rendered email through a provider.
///
/// Every mailer sends its email through a `Transport`.
///
/// Laravel has Resend, SES, SMTP, Mailgun, log, failover, and round-robin transports. A package adds another by
/// implementing this trait and registering a named factory with
/// [`Drivers::extend`](super::Drivers::extend):
///
/// ```
/// use laravel::mail::{Email, SentMessage, Transport};
///
/// struct PostmarkTransport { token: String }
///
/// impl Transport for PostmarkTransport {
///     async fn send(&self, email: &Email) -> laravel::Result<SentMessage> {
///         // POST https://api.postmarkapp.com/email...
///         # let _ = (&self.token, email);
///         Ok(SentMessage::new("b7bc2f4a-e38e-4336-af7d-e6c392c2f817"))
///     }
/// }
/// ```
///
/// The email arrives rendered and checked, and Laravel has already read its storage and local
/// attachments. Laravel wraps each call in a `mail.send` span, so a transport needs no tracing of
/// its own. If an error carries an HTTP client response with a 4xx status other than 408, 409, or
/// 429, a queued email fails without another attempt.
pub trait Transport: Send + Sync + 'static {
    /// Send the email and report the provider's message ID, if the provider returns one.
    ///
    /// # Errors
    ///
    /// Fails when the provider can't be reached or doesn't accept the email.
    fn send(&self, email: &Email) -> impl Future<Output = Result<SentMessage>> + Send;
}

pub(super) trait ErasedTransport: Send + Sync + 'static {
    fn send<'a>(&'a self, email: &'a Email) -> BoxFuture<'a, Result<SentMessage>>;
}

impl<T: Transport> ErasedTransport for T {
    fn send<'a>(&'a self, email: &'a Email) -> BoxFuture<'a, Result<SentMessage>> {
        Box::pin(Transport::send(self, email))
    }
}

/// A mailer by name, with the transport that sends its email.
#[derive(Clone)]
pub(crate) struct Mailer {
    pub(super) name: Arc<str>,
    pub(super) driver: Arc<str>,
    pub(super) transport: Arc<dyn ErasedTransport>,
}

impl std::fmt::Debug for Mailer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mailer")
            .field("name", &self.name)
            .field("driver", &self.driver)
            .finish_non_exhaustive()
    }
}

impl Mailer {
    /// Read the email's storage and local attachments, then send it.
    pub(super) async fn deliver(&self, mut email: Email) -> Result<SentMessage> {
        let span = self.span(&email);
        let sent = async {
            let mut remaining = super::attachment::LIMIT;
            for attachment in &mut email.attachments {
                attachment.load(&mut remaining).await?;
            }

            self.transport.send(&email).await
        }
        .instrument(span.clone())
        .await;
        finish(&span, &sent);
        if let Ok(sent) = &sent {
            span.in_scope(|| {
                tracing::debug!(
                    target: MAIL_TARGET,
                    mailer = %self.name,
                    id = email.id(),
                    provider_id = sent.id(),
                    "Mail sent",
                );
            });
        }

        sent
    }

    /// Send an email whose attachments are already read, as a failover mailer does.
    pub(super) async fn send(&self, email: &Email) -> Result<SentMessage> {
        let span = self.span(email);
        let sent = self.transport.send(email).instrument(span.clone()).await;
        finish(&span, &sent);

        sent
    }

    fn span(&self, email: &Email) -> tracing::Span {
        tracing::debug_span!(
            target: MAIL_TARGET,
            "mail",
            otel.name = "mail.send",
            sentry.name = "mail.send",
            sentry.op = "mail.send",
            otel.kind = "client",
            otel.status_code = tracing::field::Empty,
            mail.mailer = %self.name,
            mail.transport = %self.driver,
            mail.message.id = %email.id(),
            mail.recipients = email.recipient_count(),
            mail.provider.message_id = tracing::field::Empty,
        )
    }
}

fn finish(span: &tracing::Span, sent: &Result<SentMessage>) {
    match sent {
        Ok(sent) => {
            if let Some(id) = sent.id() {
                span.record("mail.provider.message_id", id);
            }
        }
        Err(error) => crate::foundation::telemetry::fail(span, error),
    }
}

/// Writes each email to the log instead of sending it.
pub(super) struct LogTransport;

impl Transport for LogTransport {
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        let recipients =
            |addresses: &[super::Address]| addresses.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        tracing::info!(
            target: MAIL_TARGET,
            id = email.id(),
            from = %email.from(),
            to = recipients(email.to()),
            cc = recipients(email.cc()),
            bcc = recipients(email.bcc()),
            subject = email.subject(),
            attachments = email.attachments().len(),
            text = email.text(),
            "Mail logged",
        );
        if let Some(html) = email.html() {
            tracing::debug!(
                target: MAIL_TARGET,
                id = email.id(),
                html,
                "Mail logged HTML",
            );
        }

        Ok(SentMessage::default())
    }
}

/// Refuses each email, for an SES mailer in a build without the `ses` feature, so a failover
/// mailer moves on to its next mailer.
#[cfg(not(feature = "ses"))]
pub(super) struct SesUnavailable(pub(super) String);

#[cfg(not(feature = "ses"))]
impl Transport for SesUnavailable {
    async fn send(&self, _: &Email) -> Result<SentMessage> {
        Err(crate::Error::new(
            500,
            crate::queue::delivery::Refused(format!("mailer `{}` needs the `ses` feature", self.0)),
        ))
    }
}

/// Sends through the first mailer that works, and keeps using it until it fails, as Symfony's
/// `FailoverTransport` does, which PHP Laravel's `failover` mailer uses.
pub(super) struct FailoverTransport(Rotation);

impl FailoverTransport {
    pub(super) fn new(name: &str, mailers: Vec<Mailer>, retry_after: Duration) -> Self {
        Self(Rotation::new(name, mailers, retry_after, true))
    }
}

impl Transport for FailoverTransport {
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        self.0.send(email).await
    }
}

/// Sends each email through the next mailer in turn, starting from a random one, as Symfony's
/// `RoundRobinTransport` does, which PHP Laravel's `roundrobin` mailer uses.
pub(super) struct RoundRobinTransport(Rotation);

impl RoundRobinTransport {
    pub(super) fn new(name: &str, mailers: Vec<Mailer>, retry_after: Duration) -> Self {
        Self(Rotation::new(name, mailers, retry_after, false))
    }
}

impl Transport for RoundRobinTransport {
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        self.0.send(email).await
    }
}

/// The mailers of a failover or round-robin mailer, and which of them it skips because they
/// failed. Rebuilding the mailers, as `MailManager::configure` does, forgets the failures, as PHP
/// Laravel's `forgetMailers` does.
struct Rotation {
    name: String,
    mailers: Vec<Mailer>,
    retry_after: Duration,
    /// Whether the mailer keeps using a mailer that works, as a failover mailer does.
    sticky: bool,
    turn: Mutex<Turn>,
}

/// Where a rotation is, kept apart from the sends so that concurrent sends share it.
#[derive(Debug, Default)]
struct Turn {
    /// The index of the mailer to look at next, or `None` before the first send.
    cursor: Option<usize>,
    /// When each mailer that failed last failed, by index.
    failed: HashMap<usize, Instant>,
    /// The mailer that a failover mailer keeps using.
    current: Option<usize>,
}

impl Rotation {
    fn new(name: &str, mailers: Vec<Mailer>, retry_after: Duration, sticky: bool) -> Self {
        assert!(
            !mailers.is_empty(),
            "a failover or round-robin mailer has at least one mailer"
        );

        Self {
            name: name.to_owned(),
            mailers,
            retry_after,
            sticky,
            turn: Mutex::new(Turn::default()),
        }
    }

    /// Sends through the mailer whose turn it is, and on an error through the next one, skipping
    /// mailers that failed within `retry_after`. Each mailer is tried once at most.
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        let mut failure = None;
        let mut tried = Vec::new();
        // A mailer whose period has passed comes back, even within this send, so the send stops
        // at a mailer it has tried...
        while let Some(index) = self.next().filter(|index| !tried.contains(index)) {
            tried.push(index);
            let mailer = &self.mailers[index];
            match mailer.send(email).await {
                Ok(sent) => return Ok(sent),
                Err(error) => {
                    crate::foundation::telemetry::logging(&error, || {
                        tracing::warn!(
                            target: MAIL_TARGET,
                            failover = %self.name,
                            mailer = %mailer.name,
                            error = %error,
                            "Mailer failed, trying the next one",
                        )
                    });
                    self.lock().failed.insert(index, Instant::now());
                    failure = Some(error);
                }
            }
        }

        Err(failure.unwrap_or_else(|| {
            crate::error::fail(format!(
                "every mailer of `{}` failed within the last {} seconds",
                self.name,
                self.retry_after.as_secs()
            ))
        }))
    }

    /// The index of the mailer to send through, or `None` when every mailer failed within
    /// `retry_after`.
    fn next(&self) -> Option<usize> {
        let mut turn = self.lock();
        if !self.sticky {
            return self.rotate(&mut turn);
        }
        if let Some(current) = turn.current
            && !turn.failed.contains_key(&current)
        {
            return Some(current);
        }
        let next = self.rotate(&mut turn);
        turn.current = next;

        next
    }

    /// Symfony's `RoundRobinTransport::getNextTransport`: the first mailer from the cursor that
    /// hasn't failed, or whose period has passed, after which the cursor moves past it.
    fn rotate(&self, turn: &mut Turn) -> Option<usize> {
        let count = self.mailers.len();
        let start = *turn.cursor.get_or_insert_with(|| {
            // A random start spreads email when each process sends a few, as Symfony's does...
            if self.sticky { 0 } else { random_index(count) }
        });
        let mut index = start;
        loop {
            match turn.failed.get(&index) {
                None => break,
                Some(failed) if failed.elapsed() > self.retry_after => {
                    turn.failed.remove(&index);
                    break;
                }
                Some(_) => {
                    index = (index + 1) % count;
                    if index == start {
                        return None;
                    }
                }
            }
        }
        turn.cursor = Some((index + 1) % count);

        Some(index)
    }

    fn lock(&self) -> MutexGuard<'_, Turn> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A random index below `count`, which is at least one.
fn random_index(count: usize) -> usize {
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&crate::str::random_bytes(8));

    usize::try_from(u64::from_le_bytes(bytes) % count as u64).unwrap_or(0)
}

/// A custom transport, created by its driver's factory on the mailer's first send. A failed
/// factory runs again on the next send.
pub(super) type LazyTransport = LazyDriver<MailerDefinition, Arc<dyn ErasedTransport>>;

impl ErasedTransport for LazyTransport {
    fn send<'a>(&'a self, email: &'a Email) -> BoxFuture<'a, Result<SentMessage>> {
        Box::pin(async move { self.get().await?.send(email).await })
    }
}
