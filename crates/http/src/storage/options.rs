use http::{HeaderMap, HeaderName, HeaderValue, header};

use super::error;
use crate::Result;

/// The headers that a bucket stores with a file and sends whenever it serves the file, for
/// [`Disk::put_with_options`](super::Disk::put_with_options) and
/// [`Disk::write_stream_with_options`](super::Disk::write_stream_with_options).
///
/// A file's public or CDN URL goes straight to the bucket, so your application can't add headers
/// to the response. Set them when you write the file instead, such as to have browsers download
/// a user's upload rather than open it:
///
/// ```no_run
/// # async fn example(html: String) -> laravel::Result<()> {
/// use laravel::storage::{self, WriteOptions};
///
/// let options = WriteOptions::new()
///     .content_type("text/html")
///     .content_disposition("attachment")
///     .cache_control("max-age=86400");
///
/// storage::disk("s3")?
///     .put_with_options("uploads/report.html", html, options)
///     .await?;
/// # Ok(()) }
/// ```
///
/// A local disk keeps no headers with its files, so it ignores the options.
#[must_use]
#[derive(Debug, Clone, Default)]
pub struct WriteOptions {
    content_type: Option<String>,
    content_disposition: Option<String>,
    cache_control: Option<String>,
}

impl WriteOptions {
    /// Returns options that set nothing, as a plain [`Disk::put`](super::Disk::put) does.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the file's `Content-Type`, such as `image/png`, instead of the type of its path's
    /// extension.
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }

    /// Sets the file's `Content-Disposition`. `attachment` downloads the file instead of showing
    /// it in the browser.
    pub fn content_disposition(mut self, disposition: impl Into<String>) -> Self {
        self.content_disposition = Some(disposition.into());
        self
    }

    /// Sets the file's `Cache-Control`, such as `public, max-age=31536000, immutable`.
    pub fn cache_control(mut self, cache_control: impl Into<String>) -> Self {
        self.cache_control = Some(cache_control.into());
        self
    }

    /// The options as headers, with the content type of `path`'s extension unless one is set.
    ///
    /// # Errors
    ///
    /// Fails when an option isn't a valid header value.
    pub(super) fn headers(&self, path: &str) -> Result<HeaderMap> {
        let content_type = self
            .content_type
            .as_deref()
            .or_else(|| mime_guess::from_path(path).first_raw());

        let mut headers = HeaderMap::new();
        for (name, value) in [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, self.content_disposition.as_deref()),
            (header::CACHE_CONTROL, self.cache_control.as_deref()),
        ] {
            if let Some(value) = value {
                headers.insert(name.clone(), checked(&name, value)?);
            }
        }

        Ok(headers)
    }
}

/// A header's value, which S3 only signs and stores as visible ASCII.
fn checked(name: &HeaderName, value: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(value)
        .ok()
        .filter(|value| !value.is_empty() && value.to_str().is_ok())
        .ok_or_else(|| {
            error::unsupported(format!(
                "the `{name}` of a stored file can't be `{}`, since it must be visible ASCII",
                value.escape_debug()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_hold_the_set_options_and_default_to_the_extensions_type() {
        let plain = WriteOptions::new().headers("reports/2026.pdf").unwrap();
        assert_eq!(plain[header::CONTENT_TYPE], "application/pdf");
        assert_eq!(plain.len(), 1);
        assert!(WriteOptions::new().headers("no-extension").unwrap().is_empty());

        let set = WriteOptions::new()
            .content_type("text/plain")
            .content_disposition("attachment; filename=\"a.txt\"")
            .cache_control("no-store")
            .headers("reports/2026.pdf")
            .unwrap();
        assert_eq!(set[header::CONTENT_TYPE], "text/plain");
        assert_eq!(set[header::CONTENT_DISPOSITION], "attachment; filename=\"a.txt\"");
        assert_eq!(set[header::CACHE_CONTROL], "no-store");
    }

    #[test]
    fn values_that_would_break_a_header_are_refused() {
        for value in [
            "",
            "attachment\r\nx-amz-acl: public-read",
            "attachment; filename=\"€.txt\"",
        ] {
            let error = WriteOptions::new()
                .content_disposition(value)
                .headers("a.txt")
                .unwrap_err()
                .to_string();
            assert!(error.contains("content-disposition"), "{error}");
            assert!(!error.contains('\r'), "{error}");
        }
    }
}
