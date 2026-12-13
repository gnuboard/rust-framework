//! The `mailgun` transport: Mailgun's HTTP API for a message that's already MIME.

use std::sync::LazyLock;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::Value;

use super::{Email, SentMessage, Transport};
use crate::config::mail::Mailgun;
use crate::http::client::{self, Attachment, Client};
use crate::queue::delivery::Rejection;
use crate::{Error, Result};

static CLIENT: LazyLock<Client> = LazyLock::new(Client::for_provider);

/// The characters of a domain that a URL's path writes as they are, as PHP's `urlencode` does.
const DOMAIN: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.');

/// Sends email with Mailgun's `POST /v3/{domain}/messages.mime`, as PHP Laravel's `mailgun`
/// transport does: the recipients in a `to` field, and the whole message as MIME, so
/// attachments, inline images, and custom headers all arrive.
pub(super) struct MailgunTransport {
    settings: Mailgun,
}

impl MailgunTransport {
    pub(super) const fn new(settings: Mailgun) -> Self {
        Self { settings }
    }

    fn url(&self) -> Result<String> {
        let Mailgun {
            domain,
            endpoint,
            scheme,
            ..
        } = &self.settings;
        if !matches!(scheme.as_str(), "https" | "http") {
            return Err(crate::error::fail(format!(
                "the Mailgun mailer sends over `https`, not `{scheme}`"
            )));
        }
        let endpoint = endpoint
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_end_matches('/');

        Ok(format!(
            "{scheme}://{endpoint}/v3/{}/messages.mime",
            utf8_percent_encode(domain, DOMAIN)
        ))
    }
}

impl Transport for MailgunTransport {
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        if self.settings.domain.is_empty() {
            return Err(crate::error::fail(
                "the Mailgun mailer has no domain; set `MAILGUN_DOMAIN`",
            ));
        }
        if self.settings.secret.is_empty() {
            return Err(crate::error::fail(
                "the Mailgun mailer has no API key; set `MAILGUN_SECRET`",
            ));
        }
        let url = self.url()?;
        let recipients = [email.to(), email.cc(), email.bcc()]
            .into_iter()
            .flatten()
            .map(super::Address::email)
            .collect::<Vec<_>>()
            .join(",");
        let mut fields = vec![("to".to_owned(), recipients)];
        fields.extend(
            email
                .tags()
                .iter()
                .map(|(_, value)| ("o:tag".to_owned(), value.clone())),
        );
        let message = email.to_mime().await?;

        let response = CLIENT
            .post(url)
            .basic_auth("api", &self.settings.secret)
            .form(fields)
            .attach(
                "message",
                Attachment::from_data(message, "message.mime").mime("message/rfc822"),
            )
            .timeout(self.settings.timeout)
            .send()
            .await
            .map_err(|error| {
                use crate::error::ErrorInternals as _;

                Error::wrap(error, "couldn't send the email to Mailgun")
            })?;
        if !response.successful() {
            return Err(rejection(response));
        }

        #[derive(Deserialize)]
        struct Queued {
            id: Option<String>,
        }
        let queued: Queued = response.json()?;

        Ok(queued.id.map_or_else(SentMessage::default, SentMessage::new))
    }
}

/// Mailgun's error, with the response as its source so a queued email can tell a rejection from
/// an outage.
fn rejection(response: client::Response) -> Error {
    let message = response
        .json::<Value>()
        .ok()
        .and_then(|body| body.get("message").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| response.text().into_owned());

    Error::new(500, Rejection::new("Mailgun", "email", response, message))
}
