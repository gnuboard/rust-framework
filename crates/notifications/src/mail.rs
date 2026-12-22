//! `laravel::mail`, which the `laravel-rust` package documents.

pub(crate) use laravel_core::mail::address;
#[doc(hidden)]
pub mod attachment;
mod drivers;
mod email;
mod fake;
mod mailgun;
mod message;
#[doc(hidden)]
pub mod pending;
mod recipients;
pub mod resend;
#[cfg(feature = "ses")]
mod ses;
mod smtp;
mod subject;
mod text;
mod transport;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use crate::Result;
use crate::config::mail::{Mail as MailConfig, MailerConfig};
use crate::container::{Container, ContainerInternals as _, Inject};
use crate::context::{Context, Internals};

pub use self::address::{Address, Recipients};
pub use self::attachment::Attachment;
#[doc(hidden)]
pub use self::drivers::Factories;
pub use self::drivers::{Drivers, DriversInternals, MailerDefinition};
pub use self::email::{Email, SentMessage, TransportOption};
pub use self::fake::{MailFake, QueuedEmail, SentEmail, fake};
pub use self::message::{Body, Mailable, Message};

pub(crate) use self::fake::Built;
pub use self::pending::{PendingMail, PendingQueue, PendingSend};
pub(crate) use self::pending::{Rendered, queue_placement};
#[doc(hidden)]
pub use self::subject::__subject;
pub use self::transport::Transport;
/// Derive [`Mailable`] for a struct whose fields are its view's data.
///
/// ```no_run
/// use laravel::mail::{self, Attachment, Mailable};
///
/// #[derive(Mailable)]
/// #[mail(subject = "Order #{order_id} has shipped")]
/// pub struct OrderShipped {
///     pub order_id: u64,
///     pub tracking_url: String,
///     #[mail(attach)]
///     pub invoice: Attachment,
/// }
///
/// # async fn example(invoice: Attachment) -> laravel::Result<()> {
/// let tracking_url = "https://acme.test/track/42".to_owned();
///
/// mail::to("taylor@laravel.com")
///     .queue(OrderShipped { order_id: 42, tracking_url, invoice })
///     .await?;
/// # Ok(()) }
/// ```
///
/// The message's view is `mail.order-shipped`, named after the struct in kebab case. The view
/// receives each field under its name, as `{{ order_id }}` and `{{ tracking_url }}`, so every field
/// type must implement `Serialize`. The derive passes the view to [`Message::view`], which renders
/// the HTML body and generates the text body.
///
/// These options go on the struct, in `#[mail(..)]`:
///
/// | Option | Sets | Default |
/// | --- | --- | --- |
/// | `view = "mail.shipped"` | The view | `mail.` and the struct's name in kebab case |
/// | `text = "mail.shipped-text"` | A view for the text body. Without `view`, the message has no HTML body | Text generated from the view |
/// | `subject = "Order #{order_id}"` | The subject. Each `{field}` placeholder shows that field with `Display`, and accepts format specs such as `{total:.2}`. It names a field of the struct itself, not a path such as `{order.id}`. A translation's key is the subject as written, with its placeholders | The struct's name as words, such as `Order Shipped` |
/// | `subject = Self::subject` | The subject, from a function that takes `&self` and returns a `String` or `&str`. It runs in the email's language, so it may translate the subject itself | |
///
/// These options go on a field:
///
/// | Option | Adds the field as | The view receives it |
/// | --- | --- | --- |
/// | `#[mail(to)]`, `cc`, `bcc`, `reply_to` | Recipients, such as a `User` with `From<&User> for Address` | Yes |
/// | `#[mail(attach)]` | An [`Attachment`] | No |
///
/// When a send names recipients, as `mail::to(&user)` does, the email goes to them and to the
/// recipients from the fields. Compute values such as URLs in a constructor. The constructor runs
/// in the sender's context, as `build` does. To set tags, headers, or other message fields,
/// implement [`Mailable`] yourself.
pub use laravel_rust_queue_macros::Mailable;

use self::transport::{ErasedTransport, FailoverTransport, LazyTransport, LogTransport, Mailer, RoundRobinTransport};

/// Start an email to these recipients.
///
/// You may add more recipients with [`cc`](PendingMail::cc) and [`bcc`](PendingMail::bcc). Then
/// pass a [`Mailable`] to [`send`](PendingMail::send), [`queue`](PendingMail::queue), or
/// [`send_background`](PendingMail::send_background).
///
/// ```no_run
/// use laravel::mail::{self, Message};
///
/// # async fn example() -> laravel::Result<()> {
/// mail::to(("taylor@laravel.com", "Taylor Otwell"))
///     .bcc("audit@example.com")
///     .send(Message::new().subject("Welcome").text("Thanks for signing up."))
///     .await?;
/// # Ok(()) }
/// ```
pub fn to(recipients: impl Recipients) -> PendingMail {
    PendingMail::new().to(recipients)
}

/// Start an email that the named mailer sends instead of the default mailer.
///
/// If no mailer has this name, the send fails.
///
/// ```no_run
/// use laravel::mail::{self, Message};
///
/// # async fn example() -> laravel::Result<()> {
/// mail::mailer("ses").to("taylor@laravel.com").send(Message::new().text("Hi")).await?;
/// # Ok(()) }
/// ```
pub fn mailer(name: impl Into<String>) -> PendingMail {
    PendingMail::new().mailer(name)
}

/// Start an email that a mailer made from `config` sends, such as to try the settings an
/// administrator typed before saving them. The mailer sends this one email, and the application's
/// own mailers, and email sent at the same time, aren't affected.
///
/// ```no_run
/// use laravel::config::mail::Smtp;
/// use laravel::mail::{self, Message};
///
/// # async fn example(host: String, sender: String, recipient: String) -> laravel::Result<()> {
/// mail::build(Smtp::new(host, 587).credentials("mailer", "secret"))
///     .from(sender)
///     .to(recipient)
///     .send(Message::new().subject("Test email").text("Your mail settings work."))
///     .await?;
/// # Ok(()) }
/// ```
///
/// Any mailer's settings work, including those of a [custom driver](Drivers::extend), whose factory
/// runs for this email alone. A failover mailer uses the application's mailers that it names. Logs
/// and traces call the mailer `ondemand`.
///
/// If the settings aren't valid, the send fails. The email can't be [queued](PendingMail::queue),
/// since a worker wouldn't have the mailer.
pub fn build(config: impl Into<MailerConfig>) -> PendingMail {
    PendingMail::new().built(config.into())
}

/// Start an email in this language, for a mailable that sets its own recipients.
///
/// It works as [`PendingMail::locale`] does.
///
/// ```no_run
/// use laravel::mail::{self, Message};
/// use laravel::view::{data, view};
///
/// # async fn example() -> laravel::Result<()> {
/// let message = Message::new().to("taylor@laravel.com").view(view("mail.welcome", data! {}));
///
/// mail::locale("es").queue(message).await?;
/// # Ok(()) }
/// ```
pub fn locale(locale: impl Into<String>) -> PendingMail {
    PendingMail::new().locale(locale)
}

/// Send a mailable that sets its own recipients now, and wait for the provider.
///
/// Awaiting it works as [`PendingMail::send`] does.
#[track_caller]
pub fn send<M: Mailable>(mailable: M) -> PendingSend<M> {
    PendingMail::new().send(mailable)
}

/// Queue a mailable that sets its own recipients for a worker to send.
///
/// Awaiting it works as [`PendingMail::queue`] does.
#[track_caller]
pub fn queue<M: Mailable>(mailable: M) -> PendingQueue<M> {
    PendingMail::new().queue(mailable)
}

/// Send a mailable that sets its own recipients in the background, without waiting for the
/// provider.
///
/// The send works as [`PendingMail::send_background`] does.
///
/// # Errors
///
/// Fails for the same reasons as [`PendingMail::send_background`], such as a mailable that can't
/// render or an email with no recipients.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn send_background<M: Mailable>(mailable: M) -> Result<()> {
    PendingMail::new().send_background(mailable)
}

/// Render a mailable into the [`Email`] a transport would receive, without sending it. Use it to
/// preview an email or test a mailable on its own.
///
/// ```no_run
/// use laravel::mail::{self, Message};
///
/// # fn example() -> laravel::Result<()> {
/// let email = mail::render(Message::new().subject("Hi").html("<p>Hello</p>"))?;
///
/// assert_eq!(email.subject(), "Hi");
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails when the mailable can't be built, a view can't render, or a field is invalid. An email
/// without recipients still renders.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
#[expect(
    clippy::needless_pass_by_value,
    reason = "takes the mailable as `send` and `queue` do, so a preview reads like a send"
)]
pub fn render<M: Mailable>(mailable: M) -> Result<Email> {
    let context = Context::expect("laravel::mail::render()");
    let current = MailManager::of(&context).current();

    pending::render(&mailable, message::Envelope::default(), &current.config.from)
}

/// Reject text that would break a header onto another line.
fn check_line(value: &str, what: &str) -> Result<()> {
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(crate::error::fail(format!(
            "{what} `{}` can't contain line breaks or control characters",
            value.escape_debug()
        )));
    }

    Ok(())
}

/// Accept only the characters that both Resend and SES allow in tag names and values.
fn check_token(value: &str, what: &str) -> Result<()> {
    let valid = !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if !valid {
        return Err(crate::error::fail(format!(
            "{what} `{}` must be 1 to 256 ASCII letters, digits, `_`, or `-`",
            value.escape_debug()
        )));
    }

    Ok(())
}

/// The application's mailers by name, built at startup. Get it from [`manager`].
///
/// A custom driver's factory runs on the first send through its mailer.
pub struct MailManager {
    /// What sends use now. A send takes it once, so a change never mixes two configurations in
    /// one email.
    current: RwLock<Arc<Current>>,
    /// Held while the configuration changes, so that two changes at once both take effect.
    changing: Mutex<()>,
    drivers: Factories,
    services: Container,
    fakes: Arc<fake::Fakes>,
}

/// The mail configuration, and the mailers built from it.
pub(crate) struct Current {
    pub(crate) config: Arc<MailConfig>,
    mailers: Arc<BTreeMap<String, Mailer>>,
}

/// The application's [`MailManager`], to read or change the mail configuration while the
/// application runs.
///
/// ```no_run
/// # fn example() -> laravel::Result<()> {
/// laravel::mail::manager().set_default_mailer("ses")?;
/// # Ok(()) }
/// ```
///
/// # Panics
///
/// Panics outside a request, a command, a job, or an
/// [`Application::scope`](crate::Application::scope).
#[must_use]
#[track_caller]
pub fn manager() -> Inject<MailManager> {
    MailManager::of(&Context::expect("laravel::mail::manager()"))
}

impl MailManager {
    pub fn new(config: &MailConfig, drivers: &Factories, services: &Container) -> Self {
        let mailers = build_all(config, drivers, services);

        Self {
            current: RwLock::new(Arc::new(Current {
                config: Arc::new(config.clone()),
                mailers: Arc::new(mailers),
            })),
            changing: Mutex::new(()),
            drivers: Factories(drivers.0.clone()),
            services: services.clone(),
            fakes: Arc::default(),
        }
    }

    /// The name of the mailer that sends email that names no mailer.
    #[must_use]
    pub fn default_mailer(&self) -> String {
        self.current().config.default.clone()
    }

    /// Makes another defined mailer the default, for the email sent afterwards in this process,
    /// such as after an administrator chooses a provider. Email already queued keeps the mailer
    /// it was queued with.
    ///
    /// # Errors
    ///
    /// Fails when no mailer has the name. The default stays as it was then.
    pub fn set_default_mailer(&self, name: &str) -> Result<()> {
        let _changing = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let current = self.current();
        current.mailer(name)?;
        let mut config = MailConfig::clone(&current.config);
        name.clone_into(&mut config.default);
        self.replace(Current {
            config: Arc::new(config),
            mailers: Arc::clone(&current.mailers),
        });

        Ok(())
    }

    /// The mail configuration that sends use now: the one the application started with, with the
    /// changes of [`configure`](Self::configure) and
    /// [`set_default_mailer`](Self::set_default_mailer). `laravel::config().mail` keeps the one it
    /// started with.
    #[must_use]
    pub fn config(&self) -> Arc<MailConfig> {
        Arc::clone(&self.current().config)
    }

    /// Changes the mail configuration while the application runs, such as after an administrator
    /// saves an SMTP server or a sender. `change` edits a copy of the current configuration, and
    /// all of its edits take effect at once, for the email sent afterwards in this process.
    ///
    /// ```no_run
    /// use laravel::config::mail::Smtp;
    /// use laravel::mail::{self, Address};
    ///
    /// # fn example(host: String, username: String, password: String) -> laravel::Result<()> {
    /// mail::manager().configure(|mail| {
    ///     mail.add_mailer("smtp", Smtp::new(host, 587).credentials(username, password));
    ///     mail.default = "smtp".into();
    ///     mail.from = Address::new("orders@example.com").with_name("Acme Orders");
    /// })?;
    /// # Ok(()) }
    /// ```
    ///
    /// Every mailer is built again, so a failover mailer uses the new settings of the mailers it
    /// names, and the factory of a [custom driver](Drivers::extend) runs again on the next send,
    /// with the new [`MailerDefinition`]. An email that is being sent finishes with the settings
    /// it started with. A queued email keeps the sender it was rendered with and the name of its
    /// mailer, and the worker sends it with the settings that mailer has in the worker's process.
    ///
    /// Each process keeps its own configuration, so call this in every process that should see the
    /// change, such as your queue workers. The header of the mail views keeps showing the
    /// [`logo`](crate::config::mail::Mail::logo) that the application started with.
    ///
    /// Don't call `configure` or `set_default_mailer` inside `change`, which would wait for itself.
    ///
    /// # Errors
    ///
    /// Fails, and keeps the old configuration, when the default mailer or a mailer that a failover
    /// mailer names isn't defined, a mailer's driver isn't registered, a failover mailer fails over
    /// to itself, or the new sender's address, queue connection, or SMTP scheme isn't valid. It
    /// doesn't contact a provider, so a wrong host or password fails the next send instead. To try
    /// settings before you save them, send an email with [`mail::build`](build).
    pub fn configure(&self, change: impl FnOnce(&mut MailConfig)) -> Result<()> {
        let _changing = self.changing.lock().unwrap_or_else(PoisonError::into_inner);
        let current = self.current();
        let mut config = MailConfig::clone(&current.config);
        change(&mut config);

        self.drivers.check(&config).map_err(crate::error::fail)?;
        // Settings that were there before don't stand in the way of a change to others...
        if config.from != current.config.from {
            recipients::check(&config.from, "sender")?;
        }
        for (name, mailer) in &config.mailers {
            let scheme = smtp_scheme(mailer);
            if scheme != current.config.mailers.get(name).and_then(smtp_scheme) {
                check_scheme(name, scheme)?;
            }
        }
        if config.queue_connection != current.config.queue_connection
            && let Some(connection) = &config.queue_connection
            && let Some(queue) = self.services.built::<crate::queue::QueueManager>()
            && queue.connection_config(connection).is_none()
        {
            return Err(crate::error::fail(format!(
                "mail queue connection `{connection}` isn't configured"
            )));
        }

        let mailers = build_all(&config, &self.drivers, &self.services);
        self.replace(Current {
            config: Arc::new(config),
            mailers: Arc::new(mailers),
        });

        Ok(())
    }

    /// The names of the mailers that are defined now, in order.
    pub fn mailers(&self) -> impl Iterator<Item = String> {
        let names: Vec<String> = self.current().mailers.keys().cloned().collect();

        names.into_iter()
    }

    fn of(context: &Context) -> Inject<Self> {
        Inject::from(
            context
                .services()
                .built()
                .expect("the application registers its mail manager as an instance"),
        )
    }

    pub(crate) fn current(&self) -> Arc<Current> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn replace(&self, current: Current) {
        let old = std::mem::replace(
            &mut *self.current.write().unwrap_or_else(PoisonError::into_inner),
            Arc::new(current),
        );
        // Dropped after the lock, since dropping a transport may run a driver's code...
        drop(old);
    }

    /// Build the mailer of a [`mail::build`](build), which no other send uses.
    fn on_demand(&self, settings: &MailerConfig, current: &Current) -> Result<Mailer> {
        self.drivers
            .check_mailer(ON_DEMAND, settings)
            .map_err(crate::error::fail)?;
        check_scheme(ON_DEMAND, smtp_scheme(settings))?;
        if let Some(members) = settings.members() {
            if members.is_empty() {
                return Err(crate::error::fail(format!(
                    "{} mailer `{ON_DEMAND}` has no mailers",
                    settings.driver()
                )));
            }
            for member in members {
                current.mailer(member)?;
            }
        }

        Ok(create(ON_DEMAND, settings, &self.drivers, &self.services, |members| {
            members.iter().map(|member| current.mailers[member].clone()).collect()
        }))
    }
}

impl Current {
    fn mailer(&self, name: &str) -> Result<Mailer> {
        self.mailers
            .get(name)
            .cloned()
            .ok_or_else(|| crate::error::fail(format!("mailer `{name}` isn't defined")))
    }
}

/// The name of a mailer that [`build`] makes, in logs and traces, as in PHP Laravel.
const ON_DEMAND: &str = "ondemand";

/// The scheme of an SMTP mailer, when it has one.
fn smtp_scheme(mailer: &MailerConfig) -> Option<&str> {
    match mailer {
        MailerConfig::Smtp(smtp) => smtp.scheme.as_deref().filter(|scheme| !scheme.is_empty()),
        _ => None,
    }
}

/// Refuse a scheme that PHP Laravel's SMTP transport doesn't support, so that a change to the
/// configuration fails before any email is sent. The transport refuses one that the application
/// started with.
fn check_scheme(name: &str, scheme: Option<&str>) -> Result<()> {
    match scheme.filter(|scheme| !is_smtp_scheme(scheme)) {
        Some(scheme) => Err(crate::error::fail(format!(
            "mailer `{name}` uses the scheme `{}`, which must be `smtp` or `smtps`",
            scheme.escape_debug()
        ))),
        None => Ok(()),
    }
}

fn is_smtp_scheme(scheme: &str) -> bool {
    ["smtp", "smtps"].iter().any(|known| scheme.eq_ignore_ascii_case(known))
}

fn build_all(config: &MailConfig, drivers: &Factories, services: &Container) -> BTreeMap<String, Mailer> {
    let mut mailers = BTreeMap::new();
    for name in config.mailers.keys() {
        build_named(name, config, drivers, services, &mut mailers);
    }

    mailers
}

/// Build the named mailer and, first, the mailers it fails over to. [`Factories::check`] has
/// checked that every driver is registered and every failover mailer is defined, without cycles.
fn build_named(
    name: &str,
    config: &MailConfig,
    drivers: &Factories,
    services: &Container,
    mailers: &mut BTreeMap<String, Mailer>,
) -> Mailer {
    if let Some(mailer) = mailers.get(name) {
        return mailer.clone();
    }
    let mailer = create(name, &config.mailers[name], drivers, services, |members| {
        members
            .iter()
            .map(|member| build_named(member, config, drivers, services, mailers))
            .collect()
    });
    mailers.insert(name.to_owned(), mailer.clone());

    mailer
}

/// Create a mailer from its settings. `members` returns the mailers that a failover mailer names.
fn create(
    name: &str,
    settings: &MailerConfig,
    drivers: &Factories,
    services: &Container,
    members: impl FnOnce(&[String]) -> Vec<Mailer>,
) -> Mailer {
    let driver = settings.driver().to_ascii_lowercase();
    let transport: Arc<dyn ErasedTransport> = if let Some(factory) = drivers.0.get(&driver) {
        Arc::new(LazyTransport::new(
            format!("mailer `{name}`"),
            MailerDefinition::new(name, settings.clone()),
            Arc::clone(factory),
            services.clone(),
        ))
    } else {
        match settings {
            MailerConfig::Resend(settings) => Arc::new(resend::ResendTransport::new(settings.clone())),
            #[cfg(feature = "ses")]
            MailerConfig::Ses(settings) => Arc::new(ses::SesTransport::new(settings.clone())),
            #[cfg(not(feature = "ses"))]
            MailerConfig::Ses(_) => Arc::new(transport::SesUnavailable(name.to_owned())),
            MailerConfig::Smtp(settings) => Arc::new(smtp::SmtpTransport::new(settings.clone())),
            MailerConfig::Mailgun(settings) => Arc::new(mailgun::MailgunTransport::new(settings.clone())),
            MailerConfig::Log => Arc::new(LogTransport),
            MailerConfig::Failover(failover) => Arc::new(FailoverTransport::new(
                name,
                members(&failover.mailers),
                failover.retry_after,
            )),
            MailerConfig::RoundRobin(round_robin) => Arc::new(RoundRobinTransport::new(
                name,
                members(&round_robin.mailers),
                round_robin.retry_after,
            )),
            MailerConfig::Custom(_) => unreachable!("mailers whose driver isn't registered are rejected"),
            _ => unreachable!("every mailer the configuration defines is handled above"),
        }
    };

    Mailer {
        name: name.into(),
        driver: driver.into(),
        transport,
    }
}

impl fmt::Debug for MailManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailManager")
            .field("default", &self.default_mailer())
            .field("mailers", &self.mailers().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}
