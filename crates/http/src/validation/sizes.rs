//! The rules that check a size: a text's length in characters, a collection's items, or a file's
//! kilobytes. Each checks an exact size, a range, or the size of another field.

use std::cmp::Ordering;

use super::Field;
use super::collections::item_count;
use super::decoded::Decoded;
use super::messages::{Message, float_text};
use crate::http::UploadedFile;
use crate::http::input::InputValue;

/// What a size rule counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Measure {
    /// A text's characters.
    Length,
    /// A list's or map's items.
    Items,
    /// A file's kilobytes, compared in bytes.
    Kilobytes,
}

impl Measure {
    /// The message for a value this measure can't count, which names the type the rule expects.
    fn wrong_type(self) -> Message {
        Message::rule(match self {
            Self::Length => "string",
            Self::Items => "array",
            Self::Kilobytes => "file",
        })
        .implied_by_type()
    }

    /// The value's size: characters, items, or bytes. `None` when the value isn't of the type
    /// this measure counts.
    fn of(self, decoded: &Decoded<'_>) -> Option<u64> {
        let size = match self {
            Self::Length => decoded.text_representation()?.chars().count(),
            Self::Items => item_count(decoded)?,
            Self::Kilobytes => return file(decoded).map(UploadedFile::size),
        };
        Some(u64::try_from(size).unwrap_or(u64::MAX))
    }

    /// A limit written in this measure's unit, in the unit [`of`](Self::of) counts.
    fn limit(self, limit: usize) -> u64 {
        let limit = u64::try_from(limit).unwrap_or(u64::MAX);
        match self {
            Self::Length | Self::Items => limit,
            Self::Kilobytes => limit.saturating_mul(1024),
        }
    }

    /// A size as the message shows it: kilobytes for a file, which may have a fraction.
    fn display(self, size: u64) -> String {
        match self {
            Self::Length | Self::Items => size.to_string(),
            #[expect(clippy::cast_precision_loss, reason = "the message shows a rounded size")]
            Self::Kilobytes => float_text(size as f64 / 1024.0),
        }
    }
}

/// Fails unless the size is exactly `size`. Every file of a list of files must have that size.
pub(super) fn exactly(field: &Field<'_>, measure: Measure, rule: &'static str, size: usize) -> Option<Message> {
    let expected = measure.limit(size);
    check(field, measure, |actual| actual == expected)
        .map(|failed| failed.unwrap_or_else(|| Message::rule(rule).with("size", size.to_string())))
}

/// Fails unless the size is from `min` to `max`, inclusive.
pub(super) fn between(
    field: &Field<'_>,
    measure: Measure,
    rule: &'static str,
    min: usize,
    max: usize,
) -> Option<Message> {
    let (low, high) = (measure.limit(min), measure.limit(max));
    check(field, measure, |actual| (low..=high).contains(&actual)).map(|failed| {
        failed.unwrap_or_else(|| {
            Message::rule(rule)
                .with("min", min.to_string())
                .with("max", max.to_string())
        })
    })
}

/// Compares the size with the size of the `other` field, which must hold the same type. The rule
/// fails when the other field is missing.
pub(super) fn compare(
    field: &Field<'_>,
    measure: Measure,
    other: &str,
    rule: &'static str,
    expected: fn(Ordering) -> bool,
) -> Option<Message> {
    let Some(size) = measure.of(field.decoded) else {
        return Some(measure.wrong_type());
    };
    let other_size = if field.other_is_present(other) {
        measure.of(&field.other_decoded(other))
    } else {
        None
    };
    let passes = other_size.is_some_and(|other_size| expected(size.cmp(&other_size)));
    (!passes).then(|| {
        let label = field.other_label(other);
        let value = other_size.map_or_else(|| label.clone(), |other_size| measure.display(other_size));
        Message::rule(rule).with("value", value).with("other", label)
    })
}

/// Runs `valid` on the field's size. `Some(Some(..))` is a value of the wrong type, and
/// `Some(None)` a size that fails.
fn check(field: &Field<'_>, measure: Measure, valid: impl Fn(u64) -> bool) -> Option<Option<Message>> {
    if measure == Measure::Kilobytes {
        return match files(field.decoded) {
            Some(files) if !files.is_empty() => (!files.iter().all(|file| valid(file.size()))).then_some(None),
            _ => Some(Some(measure.wrong_type())),
        };
    }
    match measure.of(field.decoded) {
        Some(size) => (!valid(size)).then_some(None),
        None => Some(Some(measure.wrong_type())),
    }
}

fn file<'a>(decoded: &'a Decoded<'a>) -> Option<&'a UploadedFile> {
    match decoded {
        Decoded::File(file) => Some(file),
        Decoded::Raw(value) => value.as_file(),
        _ => None,
    }
}

/// The uploaded file, or every file of a list or map of them, as the other file rules check.
/// `None` when any item isn't a file.
fn files<'a>(decoded: &'a Decoded<'a>) -> Option<Vec<&'a UploadedFile>> {
    use crate::http::input::InputKind;

    match decoded {
        Decoded::File(file) => Some(vec![file]),
        Decoded::List(items) => items.iter().map(file).collect(),
        Decoded::Set(set) => set.items.iter().map(file).collect(),
        Decoded::Map(map) => map.entries.iter().map(|(_, _, item)| file(item)).collect(),
        Decoded::Raw(value) => match value.kind() {
            InputKind::File(file) => Some(vec![file]),
            InputKind::Array(items) => items.iter().map(InputValue::as_file).collect(),
            InputKind::Object(items) => items.values().map(InputValue::as_file).collect(),
            _ => None,
        },
        _ => None,
    }
}
