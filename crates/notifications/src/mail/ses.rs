use aws_sdk_sesv2::Client;
use aws_sdk_sesv2::config::{BehaviorVersion, Credentials, Region, SharedHttpClient};
use aws_sdk_sesv2::error::DisplayErrorContext;
use aws_sdk_sesv2::primitives::Blob;
use aws_sdk_sesv2::types::{Destination, EmailContent, MessageTag, RawMessage};
use aws_smithy_http_client::Connector;
use aws_smithy_http_client::proxy::ProxyConfig;
use aws_smithy_http_client::tls::{Provider, rustls_provider::CryptoMode};
use tokio::sync::OnceCell;

use super::{Email, SentMessage, Transport};
use crate::config::mail::Ses;
use crate::{Error, Result};

/// Sends email with SES's `SendEmail`, as raw MIME so attachments, inline images, and custom
/// headers all arrive.
pub(super) struct SesTransport {
    settings: Ses,
    client: OnceCell<Client>,
}

impl SesTransport {
    pub(super) fn new(settings: Ses) -> Self {
        Self {
            settings,
            client: OnceCell::new(),
        }
    }

    async fn client(&self) -> &Client {
        self.client
            .get_or_init(|| async {
                let mut loader =
                    aws_config::defaults(BehaviorVersion::latest()).http_client(http_client(ProxyConfig::from_env()));
                if let Some(region) = &self.settings.region {
                    loader = loader.region(Region::new(region.clone()));
                }
                if let Some(endpoint) = &self.settings.endpoint {
                    loader = loader.endpoint_url(endpoint);
                }
                if let Some(credentials) = &self.settings.credentials {
                    loader = loader.credentials_provider(Credentials::new(
                        &credentials.key,
                        &credentials.secret,
                        credentials.token.clone(),
                        None,
                        "laravel",
                    ));
                }

                Client::new(&loader.load().await)
            })
            .await
    }
}

/// An HTTPS client that goes through a proxy when one is set, as the clients of the other mailers
/// do with `HTTPS_PROXY` and `NO_PROXY`.
fn http_client(proxy: ProxyConfig) -> SharedHttpClient {
    aws_smithy_http_client::Builder::new().build_with_connector_fn(move |settings, components| {
        let mut connector = Connector::builder().proxy_config(proxy.clone());
        connector.set_connector_settings(settings.cloned());
        if let Some(components) = components {
            connector.set_sleep_impl(components.sleep_impl());
        }

        connector.tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build()
    })
}

impl Transport for SesTransport {
    async fn send(&self, email: &Email) -> Result<SentMessage> {
        if email.html().is_none() && email.text().is_none() {
            return Err(crate::error::fail("SES needs an `html` or `text` body"));
        }
        let addresses = |addresses: &[super::Address]| {
            Some(
                addresses
                    .iter()
                    .map(|address| address.email().to_owned())
                    .collect::<Vec<_>>(),
            )
            .filter(|list| !list.is_empty())
        };
        let destination = Destination::builder()
            .set_to_addresses(addresses(email.to()))
            .set_cc_addresses(addresses(email.cc()))
            .set_bcc_addresses(addresses(email.bcc()))
            .build();
        let raw = RawMessage::builder()
            .data(Blob::new(email.to_mime().await?))
            .build()
            .map_err(|error| Error::new(500, error))?;
        let tags = email
            .tags()
            .iter()
            .map(|(name, value)| MessageTag::builder().name(name).value(value).build())
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| Error::new(500, error))?;

        let output = self
            .client()
            .await
            .send_email()
            .destination(destination)
            .content(EmailContent::builder().raw(raw).build())
            .set_email_tags(Some(tags).filter(|tags| !tags.is_empty()))
            .set_configuration_set_name(self.settings.configuration_set.clone())
            .send()
            .await
            .map_err(|error| {
                let message = format!("SES didn't send the email: {}", DisplayErrorContext(&error));
                match error.raw_response().map(|response| response.status().as_u16()) {
                    Some(status) if crate::http::client::is_permanent_status(status) => {
                        Error::new(500, crate::queue::delivery::Refused(message))
                    }
                    _ => crate::error::fail(message),
                }
            })?;

        Ok(output.message_id.map_or_else(SentMessage::default, SentMessage::new))
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn a_proxy_carries_the_request_to_ses() {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = proxy.local_addr().unwrap();
        let asked = tokio::spawn(async move {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await.unwrap();

            String::from_utf8(request).unwrap()
        });
        let config = aws_sdk_sesv2::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new("key", "secret", None, None, "laravel"))
            .http_client(http_client(ProxyConfig::all(format!("http://{address}")).unwrap()))
            .retry_config(aws_sdk_sesv2::config::retry::RetryConfig::disabled())
            .build();

        assert!(Client::from_conf(config).get_account().send().await.is_err());
        let asked = asked.await.unwrap();
        assert!(
            asked.starts_with("CONNECT email.us-east-1.amazonaws.com:443 "),
            "{asked}"
        );
    }
}
