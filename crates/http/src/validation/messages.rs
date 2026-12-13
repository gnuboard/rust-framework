use std::borrow::Cow;
use std::sync::Arc;

use crate::context::Internals as _;
use crate::http::input::InputValue;
use crate::str::Str;

/// The application's wording for built-in rule messages and field names, such as translations.
///
/// The framework asks while it writes each message, inside the request that failed, so an
/// implementation may answer in that request's language. Returning `None` keeps the English
/// default. A message set with [`Rule::message`](super::Rule::message) and a field's `label` or
/// `invalid` still win over this wording.
///
/// Register the wording as a service under the `dyn Wording` contract, with `instance_as` or with a
/// factory such as `singleton_as`. Messages are written without waiting for a factory, so the
/// application builds a registered wording when it boots, after the `booted` callbacks, and fails
/// to boot when the factory fails. Each application has its own, and a test may replace it with
/// [`swap_as`](https://github.com/laravel/rust-framework/blob/0.x/docs/testing.md#swapping-services).
///
/// ```
/// use std::sync::Arc;
///
/// use laravel::Application;
/// use laravel::validation::Wording;
///
/// struct Korean;
///
/// impl Wording for Korean {
///     fn rule(&self, rule: &str) -> Option<String> {
///         (rule == "required").then(|| ":attribute 항목은 필수입니다.".to_owned())
///     }
///
///     fn attribute(&self, path: &str) -> Option<String> {
///         (path == "email").then(|| "이메일".to_owned())
///     }
/// }
///
/// let app = Application::configure().with_services(|app| {
///     app.instance_as::<dyn Wording>(Arc::new(Korean));
/// });
/// ```
pub trait Wording: Send + Sync + 'static {
    /// The template for a built-in rule, named as in the rule list, such as `required` or
    /// `max_length`. It may use the rule's placeholders.
    fn rule(&self, rule: &str) -> Option<String> {
        let _ = rule;
        None
    }

    /// The template for a built-in rule, given the values that fill its placeholders, such as
    /// `min` for `min_items`. A wording may read them to choose a template, such as a singular one
    /// for `min_items(1)` and a plural one otherwise.
    ///
    /// By default, this returns [`rule`](Self::rule).
    ///
    /// ```
    /// use laravel::validation::{Placeholders, Wording};
    ///
    /// struct Counted;
    ///
    /// impl Wording for Counted {
    ///     fn rule_with(&self, rule: &str, placeholders: &Placeholders<'_>) -> Option<String> {
    ///         match (rule, placeholders.get("min")) {
    ///             ("min_items", Some("1")) => Some("The :attribute field must have at least 1 item.".to_owned()),
    ///             _ => None,
    ///         }
    ///     }
    /// }
    /// ```
    fn rule_with(&self, rule: &str, placeholders: &Placeholders<'_>) -> Option<String> {
        let _ = placeholders;
        self.rule(rule)
    }

    /// The template to show in place of `message`, a message that the application attached to a
    /// rule with [`Rule::message`](super::Rule::message), given the values that fill the failed
    /// rule's placeholders. `None` shows `message` as it's written, which is the default.
    ///
    /// The values are known only once the rule fails, such as the other field's value that
    /// `:value` stands for in a `gt` message. So a wording may pick one form out of a message
    /// that carries several, such as the singular or the plural of `"one item|:value items"`,
    /// which the code that attached the message couldn't choose.
    ///
    /// `rule` names the built-in rule that failed, as [`rule_with`](Self::rule_with) receives it.
    /// It's `None` for a [custom rule](super::ValidationRule), whose `placeholders` are the ones
    /// its own message added.
    ///
    /// ```
    /// use laravel::validation::{Placeholders, Wording};
    ///
    /// struct Counted;
    ///
    /// impl Wording for Counted {
    ///     fn custom_with(&self, _rule: Option<&str>, message: &str, placeholders: &Placeholders<'_>) -> Option<String> {
    ///         let (singular, plural) = message.split_once('|')?;
    ///         let one = placeholders.get("value") == Some("1");
    ///         Some(if one { singular } else { plural }.to_owned())
    ///     }
    /// }
    /// ```
    fn custom_with(&self, rule: Option<&str>, message: &str, placeholders: &Placeholders<'_>) -> Option<String> {
        let _ = (rule, message, placeholders);
        None
    }

    /// The name shown for the field at a dotted path, such as `user.email`, when the field has no
    /// label.
    fn attribute(&self, path: &str) -> Option<String> {
        let _ = path;
        None
    }
}

/// Every built-in rule, as its name and its English message, in no particular order.
///
/// The names are the ones a [`Wording`] receives, such as `required`, `max_length`, or `invalid`,
/// which a field reports when its value can't be read as the field's type. A wording may map each
/// name to its own catalog, and a test may check that the catalog covers every rule.
///
/// ```
/// let names: Vec<&str> = laravel::validation::builtin_messages().map(|(name, _)| name).collect();
///
/// assert!(names.contains(&"max_length"));
/// ```
pub fn builtin_messages() -> impl ExactSizeIterator<Item = (&'static str, &'static str)> {
    RULES.iter().copied()
}

/// The [`Wording`] that the current application registered, if it registered one. Outside an
/// application, such as in a unit test of a rule, there is none.
fn wording() -> Option<Arc<dyn Wording>> {
    crate::context::Context::current()?.services().built::<dyn Wording>()
}

/// The message `custom`, which the application attached to a rule, as the application's wording
/// rewords it for the failed rule's values, or as it's written.
fn customized<'a>(rule: Option<&str>, custom: &'a str, replacements: &[(&'static str, String)]) -> Cow<'a, str> {
    wording()
        .and_then(|wording| wording.custom_with(rule, custom, &Placeholders(replacements)))
        .map_or(Cow::Borrowed(custom), Cow::Owned)
}

fn worded(rule: &str, replacements: &[(&'static str, String)]) -> Cow<'static, str> {
    wording()
        .and_then(|wording| wording.rule_with(rule, &Placeholders(replacements)))
        .map_or_else(|| Cow::Borrowed(default(rule)), Cow::Owned)
}

/// The values that fill a built-in rule's placeholders, which a [`Wording`] may read in
/// [`rule_with`](Wording::rule_with). The field's own placeholders, such as `:attribute`, aren't
/// among them.
#[derive(Clone, Copy, Debug)]
pub struct Placeholders<'a>(&'a [(&'static str, String)]);

impl<'a> Placeholders<'a> {
    /// The value of a placeholder, named without its leading colon, such as `min` for `:min`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&'a str> {
        self.0
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Every placeholder's name and value, in the order the rule added them.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &'a str)> + 'a {
        self.0.iter().map(|(name, value)| (*name, value.as_str()))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Presentation {
    pub label: Option<String>,
    pub invalid: Option<String>,
}

/// A validation message template and its placeholder replacements.
///
/// Pass a message to [`Field::reject`](super::Field::reject), which fills in the field's label and
/// applies any message attached to the rule with [`Rule::message`](super::Rule::message). A
/// replacement value is inserted as written, so placeholders inside it stay as they are.
///
/// ```
/// use laravel::validation::Message;
///
/// let message = Message::new("The :attribute must contain :prefix.")
///     .with("prefix", "+44");
/// ```
#[derive(Clone, Debug)]
pub struct Message {
    template: Template,
    replacements: Vec<(&'static str, String)>,
    /// Whether a field's type made the check, so the field's `invalid` message words it unless the
    /// field overrides this rule's message.
    from_type: bool,
}

/// A literal template, or a built-in rule whose template is chosen when rendering.
#[derive(Clone, Debug)]
enum Template {
    Text(String),
    Rule(&'static str),
}

impl Message {
    /// Creates a message from a template, such as `"The :attribute must be a slug."`.
    pub fn new(template: impl Into<String>) -> Self {
        Self::from_template(Template::Text(template.into()))
    }

    /// A built-in rule's message, worded by the application's override or the rule's default.
    pub(crate) const fn rule(rule: &'static str) -> Self {
        Self::from_template(Template::Rule(rule))
    }

    const fn from_template(template: Template) -> Self {
        Self {
            template,
            replacements: Vec::new(),
            from_type: false,
        }
    }

    /// Mark a message as one a field's type produced, such as `integer` for a `u32` field.
    #[must_use]
    pub(crate) const fn implied_by_type(mut self) -> Self {
        self.from_type = true;
        self
    }

    /// Adds a value for a placeholder. Name the placeholder without its leading colon, such as
    /// `prefix` for `:prefix`. When the same name is added twice, the first value is used.
    ///
    /// The field placeholders `attribute`, `Attribute`, `ATTRIBUTE`, `index`, and `position` are
    /// reserved, and values added for them are ignored.
    #[must_use]
    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.replacements.push((name, value.into()));
        self
    }

    pub(super) fn extend_replacements(&mut self, other: Self) {
        self.replacements.extend(other.replacements);
    }

    pub(crate) fn default_message(&self, path: &str) -> String {
        self.render(path, &Presentation::default(), None)
    }

    /// Render the message for the field at `path`. An `overridden` template wins over the message's
    /// own template, except for type-prerequisite failures (`from_type`), which use the field's
    /// `invalid` message or the default type message instead of a rule-specific message.
    pub(super) fn render(&self, path: &str, presentation: &Presentation, overridden: Option<&str>) -> String {
        let template: Cow<'_, str> = match (&self.template, overridden) {
            (Template::Text(_), Some(custom)) => customized(None, custom, &self.replacements),
            (Template::Text(text), None) => Cow::Borrowed(text.as_str()),
            (Template::Rule(rule), _) if self.from_type => presentation
                .invalid
                .as_deref()
                .map_or_else(|| worded(rule, &self.replacements), Cow::Borrowed),
            (Template::Rule(rule), Some(custom)) => customized(Some(*rule), custom, &self.replacements),
            (Template::Rule(rule), None) => (*rule == "invalid")
                .then_some(presentation.invalid.as_deref())
                .flatten()
                .map_or_else(|| worded(rule, &self.replacements), Cow::Borrowed),
        };
        render(&template, path, presentation, &self.replacements)
    }
}

impl From<&str> for Message {
    fn from(template: &str) -> Self {
        Self::new(template)
    }
}

impl From<String> for Message {
    fn from(template: String) -> Self {
        Self::new(template)
    }
}

/// Framework-only [`Message`] operations, unexported by `laravel`.
pub trait MessageInternals {
    /// Returns a built-in rule's default message.
    fn rule(rule: &'static str) -> Self;
}

impl MessageInternals for Message {
    fn rule(rule: &'static str) -> Self {
        Self::rule(rule)
    }
}

fn render(template: &str, path: &str, presentation: &Presentation, replacements: &[(&str, String)]) -> String {
    let attribute = presentation.label.clone().unwrap_or_else(|| display_name(path));
    let index = path.split('.').find_map(|part| part.parse::<usize>().ok());
    let mut parameters = Vec::new();
    parameters.push(("attribute", attribute.clone()));
    parameters.push(("Attribute", capitalize(&attribute)));
    parameters.push(("ATTRIBUTE", attribute.to_uppercase()));
    if let Some(index) = index {
        parameters.push(("index", index.to_string()));
        parameters.push(("position", (index as u128 + 1).to_string()));
    }
    parameters.extend(
        replacements
            .iter()
            .filter(|(name, _)| !matches!(*name, "attribute" | "Attribute" | "ATTRIBUTE" | "index" | "position"))
            .cloned(),
    );

    replace_placeholders(template, &parameters)
}

pub(super) fn display_name(path: &str) -> String {
    if let Some(name) = wording().and_then(|wording| wording.attribute(path)) {
        return name;
    }
    if path.split('.').any(|segment| segment.parse::<usize>().is_ok()) {
        path.to_owned()
    } else {
        path.snake().replace('_', " ")
    }
}

pub(super) fn display_value(value: &InputValue) -> String {
    use crate::http::input::InputKind;

    match value.kind() {
        InputKind::Null => "empty".to_owned(),
        InputKind::Array(_) | InputKind::Object(_) => "array".to_owned(),
        InputKind::String(value) => value.to_owned(),
        InputKind::Bool(value) => value.to_string(),
        InputKind::File(file) => file.client_name().to_owned(),
        InputKind::Number(number) => number.as_i64().map_or_else(
            || {
                float_text(
                    number
                        .as_str()
                        .parse()
                        .expect("JSON numbers have valid floating-point syntax"),
                )
            },
            |integer| integer.to_string(),
        ),
    }
}

/// A float written as text with fourteen significant digits, in scientific notation outside
/// `1e-4..1e14`.
pub(super) fn float_text(value: f64) -> String {
    if !value.is_finite() {
        return if value.is_sign_negative() { "-INF" } else { "INF" }.to_owned();
    }

    let scientific = format!("{value:.13e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("scientific notation has an exponent");
    let exponent: i32 = exponent.parse().expect("a floating-point exponent fits i32");
    if !(-4..14).contains(&exponent) {
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        let fraction = if mantissa.contains('.') { "" } else { ".0" };
        return format!("{mantissa}{fraction}E{exponent:+}");
    }

    let places = usize::try_from(13 - exponent).expect("fixed notation has nonnegative precision");
    let fixed = format!("{value:.places$}");
    if fixed.contains('.') {
        fixed.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        fixed
    }
}

fn replace_placeholders(template: &str, parameters: &[(&str, String)]) -> String {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find(':') {
        output.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let name = &rest[..end];
        if let Some((_, value)) = parameters.iter().find(|(key, _)| *key == name) {
            output.push_str(value);
        } else {
            output.push(':');
            output.push_str(name);
        }
        rest = &rest[end..];
    }
    output.push_str(rest);
    output
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

/// Every built-in rule's name and its English message.
const RULES: [(&str, &str); 136] = [
    ("min_value", "The :attribute field must be at least :min."),
    ("max_value", "The :attribute field must not be greater than :max."),
    ("decimal", "The :attribute field must have :decimal decimal places."),
    ("multiple_of", "The :attribute field must be a multiple of :value."),
    ("gt", "The :attribute field must be greater than :value."),
    ("gte", "The :attribute field must be greater than or equal to :value."),
    ("lt", "The :attribute field must be less than :value."),
    ("lte", "The :attribute field must be less than or equal to :value."),
    ("date", "The :attribute field must be a valid date."),
    ("datetime", "The :attribute field must be a valid date."),
    ("timezone", "The :attribute field must be a valid timezone."),
    ("date_format", "The :attribute field must match the format :format."),
    ("date_equals", "The :attribute field must be a date equal to :date."),
    ("after", "The :attribute field must be a date after :date."),
    (
        "after_or_equal",
        "The :attribute field must be a date after or equal to :date.",
    ),
    ("after_today", "The :attribute field must be a date after today."),
    (
        "today_or_after",
        "The :attribute field must be a date after or equal to today.",
    ),
    ("before_today", "The :attribute field must be a date before today."),
    (
        "today_or_before",
        "The :attribute field must be a date before or equal to today.",
    ),
    ("before", "The :attribute field must be a date before :date."),
    (
        "before_or_equal",
        "The :attribute field must be a date before or equal to :date.",
    ),
    ("min_length", "The :attribute field must be at least :min characters."),
    ("filled", "The :attribute field must have a value."),
    ("present", "The :attribute field must be present."),
    ("missing", "The :attribute field must be missing."),
    ("accepted", "The :attribute field must be accepted."),
    ("declined", "The :attribute field must be declined."),
    (
        "ascii",
        "The :attribute field must only contain single-byte alphanumeric characters and symbols.",
    ),
    ("alpha", "The :attribute field must only contain letters."),
    (
        "alpha_dash",
        "The :attribute field must only contain letters, numbers, dashes, and underscores.",
    ),
    (
        "alpha_num",
        "The :attribute field must only contain letters and numbers.",
    ),
    ("lowercase", "The :attribute field must be lowercase."),
    ("uppercase", "The :attribute field must be uppercase."),
    ("email", "The :attribute field must be a valid email address."),
    ("url", "The :attribute field must be a valid URL."),
    ("hex_color", "The :attribute field must be a valid hexadecimal color."),
    ("ip", "The :attribute field must be a valid IP address."),
    ("ipv4", "The :attribute field must be a valid IPv4 address."),
    ("ipv6", "The :attribute field must be a valid IPv6 address."),
    ("mac_address", "The :attribute field must be a valid MAC address."),
    ("json", "The :attribute field must be a valid JSON string."),
    ("uuid", "The :attribute field must be a valid UUID."),
    ("ulid", "The :attribute field must be a valid ULID."),
    ("regex", "The :attribute field format is invalid."),
    ("not_regex", "The :attribute field format is invalid."),
    ("base64", "The :attribute field must be a valid Base64 string."),
    ("digits", "The :attribute field must be :digits digits."),
    ("min_digits", "The :attribute field must have at least :min digits."),
    (
        "max_digits",
        "The :attribute field must not have more than :max digits.",
    ),
    (
        "accepted_if",
        "The :attribute field must be accepted when :other is :value.",
    ),
    (
        "declined_if",
        "The :attribute field must be declined when :other is :value.",
    ),
    (
        "present_if",
        "The :attribute field must be present when :other is :value.",
    ),
    (
        "present_unless",
        "The :attribute field must be present unless :other is :value.",
    ),
    (
        "missing_if",
        "The :attribute field must be missing when :other is :value.",
    ),
    (
        "missing_unless",
        "The :attribute field must be missing unless :other is :value.",
    ),
    (
        "required_unless",
        "The :attribute field is required unless :other is in :values.",
    ),
    (
        "prohibited_unless",
        "The :attribute field is prohibited unless :other is in :values.",
    ),
    (
        "required_with_all",
        "The :attribute field is required when :values are present.",
    ),
    (
        "required_without",
        "The :attribute field is required when :values is not present.",
    ),
    (
        "required_without_all",
        "The :attribute field is required when none of :values are present.",
    ),
    (
        "present_with",
        "The :attribute field must be present when :values is present.",
    ),
    (
        "present_with_all",
        "The :attribute field must be present when :values are present.",
    ),
    (
        "missing_with",
        "The :attribute field must be missing when :values is present.",
    ),
    (
        "missing_with_all",
        "The :attribute field must be missing when :values are present.",
    ),
    ("prohibits", "The :attribute field prohibits :other from being present."),
    (
        "starts_with",
        "The :attribute field must start with one of the following: :values.",
    ),
    (
        "ends_with",
        "The :attribute field must end with one of the following: :values.",
    ),
    (
        "doesnt_start_with",
        "The :attribute field must not start with one of the following: :values.",
    ),
    (
        "doesnt_end_with",
        "The :attribute field must not end with one of the following: :values.",
    ),
    ("one_of", "The selected :attribute is invalid."),
    ("not_one_of", "The selected :attribute is invalid."),
    ("selected", "The selected :attribute is invalid."),
    (
        "required_if_accepted",
        "The :attribute field is required when :other is accepted.",
    ),
    (
        "required_if_declined",
        "The :attribute field is required when :other is declined.",
    ),
    (
        "prohibited_if_accepted",
        "The :attribute field is prohibited when :other is accepted.",
    ),
    (
        "prohibited_if_declined",
        "The :attribute field is prohibited when :other is declined.",
    ),
    ("same", "The :attribute field must match :other."),
    ("different", "The :attribute field and :other must be different."),
    (
        "digits_between",
        "The :attribute field must be between :min and :max digits.",
    ),
    ("required", "The :attribute field is required."),
    ("string", "The :attribute field must be a string."),
    (
        "max_length",
        "The :attribute field must not be greater than :max characters.",
    ),
    ("max_bytes", "The :attribute field must not be greater than :max bytes."),
    ("min_items", "The :attribute field must have at least :min items."),
    ("max_items", "The :attribute field must not have more than :max items."),
    ("list", "The :attribute field must be a list."),
    (
        "allowed_keys",
        "The :attribute field must only contain the following keys: :values.",
    ),
    (
        "required_keys",
        "The :attribute field must contain entries for: :values.",
    ),
    ("contains", "The :attribute field is missing a required value."),
    (
        "doesnt_contain",
        "The :attribute field must not contain any of the following: :values.",
    ),
    ("distinct", "The :attribute field has a duplicate value."),
    ("required_if", "The :attribute field is required when :other is :value."),
    (
        "required_with",
        "The :attribute field is required when :values is present.",
    ),
    (
        "prohibited_if",
        "The :attribute field is prohibited when :other is :value.",
    ),
    ("confirmed", "The :attribute field confirmation does not match."),
    ("current_password", "The password is incorrect."),
    (
        "password_letters",
        "The :attribute field must contain at least one letter.",
    ),
    (
        "password_mixed_case",
        "The :attribute field must contain at least one uppercase and one lowercase letter.",
    ),
    (
        "password_numbers",
        "The :attribute field must contain at least one number.",
    ),
    (
        "password_symbols",
        "The :attribute field must contain at least one symbol.",
    ),
    ("unique", "The :attribute has already been taken."),
    ("exists", "The selected :attribute is invalid."),
    ("array", "The :attribute field must be an array."),
    ("integer", "The :attribute field must be an integer."),
    ("between", "The :attribute field must be between :min and :max."),
    ("numeric", "The :attribute field must be a number."),
    ("finite", "The :attribute field must be a finite number."),
    ("boolean", "The :attribute field must be true or false."),
    ("character", "The :attribute field must be a single character."),
    ("prohibited", "The :attribute field is prohibited."),
    ("file", "The :attribute field must be a file."),
    ("image", "The :attribute field must be an image."),
    ("mimes", "The :attribute field must be a file of type: :values."),
    (
        "extensions",
        "The :attribute field must have one of the following extensions: :values.",
    ),
    ("min_kilobytes", "The :attribute field must be at least :min kilobytes."),
    (
        "max_kilobytes",
        "The :attribute field must not be greater than :max kilobytes.",
    ),
    ("size", "The :attribute field must be :size."),
    ("length", "The :attribute field must be :size characters."),
    (
        "length_between",
        "The :attribute field must be between :min and :max characters.",
    ),
    (
        "gt_length",
        "The :attribute field must be greater than :value characters.",
    ),
    (
        "gte_length",
        "The :attribute field must be greater than or equal to :value characters.",
    ),
    ("lt_length", "The :attribute field must be less than :value characters."),
    (
        "lte_length",
        "The :attribute field must be less than or equal to :value characters.",
    ),
    ("items", "The :attribute field must contain :size items."),
    (
        "items_between",
        "The :attribute field must have between :min and :max items.",
    ),
    ("gt_items", "The :attribute field must have more than :value items."),
    ("gte_items", "The :attribute field must have :value items or more."),
    ("lt_items", "The :attribute field must have less than :value items."),
    (
        "lte_items",
        "The :attribute field must not have more than :value items.",
    ),
    ("kilobytes", "The :attribute field must be :size kilobytes."),
    (
        "kilobytes_between",
        "The :attribute field must be between :min and :max kilobytes.",
    ),
    (
        "gt_kilobytes",
        "The :attribute field must be greater than :value kilobytes.",
    ),
    (
        "gte_kilobytes",
        "The :attribute field must be greater than or equal to :value kilobytes.",
    ),
    (
        "lt_kilobytes",
        "The :attribute field must be less than :value kilobytes.",
    ),
    (
        "lte_kilobytes",
        "The :attribute field must be less than or equal to :value kilobytes.",
    ),
    ("invalid", "The :attribute field is invalid."),
];

/// The default message of a built-in rule, or the generic one for a name that isn't a rule.
fn default(rule: &str) -> &'static str {
    RULES
        .iter()
        .find(|(name, _)| *name == rule)
        .map_or(INVALID, |(_, template)| template)
}

const INVALID: &str = "The :attribute field is invalid.";

#[cfg(test)]
mod tests {
    #[test]
    fn default_templates_match_classic_for_every_builtin_and_equivalent_decoder_error() {
        let defaults: std::collections::BTreeMap<String, String> = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/validation-default-messages.json"
        ))
        .unwrap();
        for (rule, template) in defaults {
            assert_eq!(super::default(&rule), template, "{rule}");
        }
    }
}
