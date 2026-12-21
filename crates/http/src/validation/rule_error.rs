/// The error a custom rule returns: a rejected field, or a check that couldn't run.
///
/// To reject invalid input, return [`RuleError::invalid`] or [`Field::reject`](super::Field::reject).
/// Propagate service and I/O errors with `?`, including [`laravel::Result`](crate::Result) failures
/// from the database or cache. Those errors stop validation and reach the application's error
/// handler with their original status, headers, and location.
///
/// ```
/// use laravel::validation::{Field, RuleError, ValidationRule};
///
/// struct NotReserved;
///
/// impl ValidationRule for NotReserved {
///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
///         match field.value.and_then(|value| value.as_str()) {
///             Some("admin" | "root") => Err(RuleError::invalid("This username is reserved.")),
///             _ => Ok(()),
///         }
///     }
/// }
/// ```
#[derive(Debug)]
pub enum RuleError {
    /// The field is invalid. The string is the message to show for the field.
    Invalid(String),
    /// The field is invalid for several reasons, each with its message, in order. An empty list
    /// rejects nothing. [`RuleError::invalid_all`] and [`Field::reject_all`](super::Field::reject_all)
    /// return it.
    InvalidAll(Vec<String>),
    /// The check couldn't run, such as when the database is unavailable.
    Failed(crate::Error),
}

impl RuleError {
    /// Returns an error that rejects the field with `message` as written. Placeholders such as
    /// `:attribute` stay as they are, so use [`Field::reject`](super::Field::reject) to fill them in.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    /// Returns an error that rejects the field with each of `messages` as written, in order, as a
    /// PHP Laravel rule that calls `$fail` more than once does. The field gets each message once,
    /// as it would from several rules. An empty list rejects nothing, as a PHP rule that never
    /// calls `$fail` passes.
    ///
    /// ```
    /// use laravel::validation::{Field, RuleError, ValidationRule};
    ///
    /// struct KnownTags(&'static [&'static str]);
    ///
    /// impl ValidationRule for KnownTags {
    ///     async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
    ///         let tags = field.value.and_then(|value| value.as_array()).into_iter().flatten();
    ///         let unknown: Vec<String> = tags
    ///             .filter_map(|tag| tag.as_str())
    ///             .filter(|tag| !self.0.iter().any(|known| known == tag))
    ///             .map(|tag| format!("The tag {tag} isn't known."))
    ///             .collect();
    ///
    ///         if unknown.is_empty() { Ok(()) } else { Err(RuleError::invalid_all(unknown)) }
    ///     }
    /// }
    /// ```
    pub fn invalid_all(messages: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::InvalidAll(messages.into_iter().map(Into::into).collect())
    }
}

/// Converts any error that [`laravel::Error`](crate::Error) converts from into
/// [`RuleError::Failed`], so `?` works on I/O errors, `anyhow::Error`, and `laravel::Error`.
impl<E> From<E> for RuleError
where
    crate::Error: From<E>,
{
    #[track_caller]
    fn from(error: E) -> Self {
        Self::Failed(crate::Error::from(error))
    }
}
