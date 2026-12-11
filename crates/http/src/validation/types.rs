//! The type rules `integer`, `numeric`, `boolean`, and `array`, which judge a value as PHP Laravel's rules of the
//! same names do.

use std::borrow::Cow;

use super::Field;
use super::decoded::Decoded;
use super::messages::{Message, float_text};
use crate::http::input::InputValue;

/// A field's value as PHP would hold it after decoding the request.
enum Php<'a> {
    Null,
    Bool(bool),
    /// A number, with the text it was written as and whether that text is a float's.
    Number(Cow<'a, str>, bool),
    String(Cow<'a, str>),
    /// An array, from a list or an object.
    Array,
    /// A file or another value that none of the type rules accept.
    Other,
}

impl<'a> Php<'a> {
    fn of(field: &'a Field<'a>) -> Self {
        match field.value {
            Some(raw) => Self::raw(raw),
            None => Self::decoded(field.decoded),
        }
    }

    fn raw(value: &'a InputValue) -> Self {
        use crate::http::input::InputKind;

        match value.kind() {
            InputKind::Null => Self::Null,
            InputKind::Bool(value) => Self::Bool(value),
            InputKind::Number(number) => {
                let text = number.to_string();
                let float = text.bytes().any(|byte| matches!(byte, b'.' | b'e' | b'E'));
                Self::Number(Cow::Owned(text), float)
            }
            InputKind::String(text) => Self::String(Cow::Borrowed(text)),
            InputKind::Array(_) | InputKind::Object(_) => Self::Array,
            InputKind::File(_) => Self::Other,
        }
    }

    fn json(value: &'a serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Self::Null,
            serde_json::Value::Bool(value) => Self::Bool(*value),
            serde_json::Value::Number(number) => Self::Number(Cow::Owned(number.to_string()), number.is_f64()),
            serde_json::Value::String(text) => Self::String(Cow::Borrowed(text)),
            serde_json::Value::Array(_) | serde_json::Value::Object(_) => Self::Array,
        }
    }

    fn decoded(value: &'a Decoded<'a>) -> Self {
        match value {
            Decoded::Missing | Decoded::Null => Self::Null,
            Decoded::Bool(value) => Self::Bool(*value),
            Decoded::Int(number) => Self::Number(Cow::Owned(number.to_string()), false),
            Decoded::UInt(number) => Self::Number(Cow::Owned(number.to_string()), false),
            Decoded::F32(number) => Self::Number(Cow::Owned(float_text(f64::from(*number))), true),
            Decoded::F64(number) => Self::Number(Cow::Owned(float_text(*number)), true),
            Decoded::Decimal(number) => Self::Number(Cow::Owned(number.to_string()), true),
            Decoded::Json(value) => Self::json(value),
            Decoded::Raw(raw) => Self::raw(raw),
            Decoded::Struct(_) | Decoded::List(_) | Decoded::Set(_) | Decoded::Map(_) => Self::Array,
            Decoded::File(_) => Self::Other,
            other => other
                .as_str()
                .map_or(Self::Other, |text| Self::String(Cow::Borrowed(text))),
        }
    }
}

/// PHP's `filter_var($value, FILTER_VALIDATE_INT)`, which Laravel's `integer` rule runs.
pub(super) fn integer(field: &Field<'_>) -> Option<Message> {
    let valid = match Php::of(field) {
        Php::Bool(value) => value,
        Php::Number(text, false) => text.parse::<i64>().is_ok(),
        // PHP writes a float as text with 14 significant digits before filtering it, so only a whole float
        // under 10^14 reads as an integer...
        Php::Number(text, true) => text
            .parse::<f64>()
            .is_ok_and(|float| float.is_finite() && float.fract() == 0.0 && float.abs() < 1e14),
        Php::String(text) => filters_as_int(&text),
        Php::Null | Php::Array | Php::Other => false,
    };

    (!valid).then(|| Message::rule("integer"))
}

/// PHP's `is_numeric`, which Laravel's `numeric` rule runs.
pub(super) fn numeric(field: &Field<'_>) -> Option<Message> {
    let valid = match Php::of(field) {
        Php::Number(..) => true,
        Php::String(text) => is_numeric(&text),
        Php::Null | Php::Bool(_) | Php::Array | Php::Other => false,
    };

    (!valid).then(|| Message::rule("numeric"))
}

/// Laravel's `boolean` rule: `true`, `false`, the integers `0` and `1`, and the strings `"0"` and `"1"`.
pub(super) fn boolean(field: &Field<'_>) -> Option<Message> {
    let valid = match Php::of(field) {
        Php::Bool(_) => true,
        Php::Number(text, false) => matches!(text.parse::<i64>(), Ok(0 | 1)),
        Php::String(text) => text == "0" || text == "1",
        Php::Number(_, true) | Php::Null | Php::Array | Php::Other => false,
    };

    (!valid).then(|| Message::rule("boolean"))
}

/// Laravel's `array` rule: a list or an object, which PHP decodes into an array.
pub(super) fn array(field: &Field<'_>) -> Option<Message> {
    (!matches!(Php::of(field), Php::Array)).then(|| Message::rule("array"))
}

/// Whether PHP's `FILTER_VALIDATE_INT` accepts the text: an optional sign and decimal digits without a leading
/// zero, within a 64-bit integer, after trimming spaces, tabs, and line breaks.
fn filters_as_int(text: &str) -> bool {
    let text = text.trim_matches([' ', '\t', '\r', '\u{b}', '\n']);
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let leading_zero = digits.len() > 1 && digits.starts_with('0');

    !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && !leading_zero
        && text.parse::<i64>().is_ok()
}

/// Whether PHP's `is_numeric` accepts the text: optional whitespace, an optional sign, digits with an optional
/// decimal point, or a decimal point and digits, an optional exponent, and optional trailing whitespace.
fn is_numeric(text: &str) -> bool {
    let whitespace = [' ', '\t', '\n', '\r', '\u{b}', '\u{c}'];
    let text = text.trim_start_matches(whitespace).trim_end_matches(whitespace);
    let text = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(index) => (&text[..index], Some(&text[index + 1..])),
        None => (text, None),
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let mantissa = (!integer.is_empty() || !fraction.is_empty()) && digits(integer) && digits(fraction);
    let exponent = exponent.is_none_or(|exponent| {
        let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        !exponent.is_empty() && digits(exponent)
    });

    mantissa && exponent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_filter_as_php_filters_them() {
        for valid in [
            "0",
            "-0",
            "+0",
            "42",
            "-7",
            "+3",
            " 12 ",
            "\t9\n",
            "9223372036854775807",
            "-9223372036854775808",
        ] {
            assert!(filters_as_int(valid), "{valid:?}");
        }
        for invalid in [
            "",
            " ",
            "012",
            "-012",
            "1.0",
            "1e3",
            "0x1A",
            "9223372036854775808",
            "1 2",
            "+",
            "--1",
            "\u{c}1",
        ] {
            assert!(!filters_as_int(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn numbers_are_numeric_as_php_judges_them() {
        for valid in ["0", "-1.5", "+.5", "5.", "1e3", "1E-3", " 12", "12 ", "\n12\t", "007"] {
            assert!(is_numeric(valid), "{valid:?}");
        }
        for invalid in [
            "", ".", "e3", "1e", "1e+", "0x1A", "1_000", "1,5", "--1", "1.2.3", "NaN", "INF",
        ] {
            assert!(!is_numeric(invalid), "{invalid:?}");
        }
    }
}
