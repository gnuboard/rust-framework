use std::cmp::Ordering;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::fmt::strtime::BrokenDownTime;
use jiff::tz::TimeZone;

use super::Field;
use super::decoded::Decoded;
use super::messages::Message;

fn calendar_str(text: &str) -> Option<Date> {
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || &bytes[..4] == b"0000"
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
    {
        return None;
    }
    text.parse().ok()
}

fn instant_str(text: &str) -> Option<Timestamp> {
    let bytes = text.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
        || !bytes[..19]
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7 | 10 | 13 | 16) || byte.is_ascii_digit())
        || &bytes[11..13] >= b"24".as_slice()
        || &bytes[14..16] >= b"60".as_slice()
        || &bytes[17..19] >= b"60".as_slice()
    {
        return None;
    }
    let mut end = 19;
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        let start = end;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if !(1..=9).contains(&(end - start)) {
            return None;
        }
    }
    let offset = &bytes[end..];
    match offset {
        [b'Z' | b'z'] => {}
        [b'+' | b'-', h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|byte| byte.is_ascii_digit())
                && &offset[1..3] < b"24".as_slice()
                && &offset[4..6] < b"60".as_slice() => {}
        _ => return None,
    }
    text.parse().ok()
}

fn calendar(value: &Decoded<'_>) -> Option<Date> {
    match value {
        Decoded::Date(date) => Some(*date),
        other => other.as_str().and_then(calendar_str),
    }
}

fn instant(value: &Decoded<'_>) -> Option<Timestamp> {
    match value {
        Decoded::Timestamp(timestamp) => Some(*timestamp),
        other => other.as_str().and_then(instant_str),
    }
}

#[derive(Clone, Copy, Debug)]
enum Temporal {
    Calendar(Date),
    Instant(Timestamp),
}

/// A literal date or timestamp that a rule compares values with, and its text for messages.
#[derive(Clone, Debug)]
pub(super) struct Bound {
    text: String,
    value: BoundValue,
}

#[derive(Clone, Copy, Debug)]
enum BoundValue {
    Calendar(Date),
    Instant(Timestamp),
    /// A date and time without an offset, such as `2026-01-01T09:30`, which is a time on the
    /// clock of the rule's time zone.
    Local(jiff::civil::DateTime),
}

impl BoundValue {
    /// The literal as an instant: a date is the start of its day, and a time without an offset is
    /// read in `zone`.
    fn instant(self, zone: TimeZone) -> Option<Timestamp> {
        match self {
            Self::Instant(bound) => Some(bound),
            Self::Calendar(bound) => bound.to_zoned_datetime(zone).ok().map(|start| start.timestamp()),
            Self::Local(bound) => bound.to_zoned_datetime(zone).ok().map(|time| time.timestamp()),
        }
    }
}

impl Bound {
    pub(super) fn parse(text: &str) -> Result<Self, jiff::Error> {
        let value = calendar_str(text)
            .map(BoundValue::Calendar)
            .or_else(|| instant_str(text).map(BoundValue::Instant))
            .or_else(|| local_str(text).map(BoundValue::Local))
            .ok_or_else(|| {
                jiff::Error::from_args(format_args!(
                    "expected a date such as 2026-01-01, a timestamp such as 2026-01-01T09:00:00Z, or a date and \
                     time without an offset such as 2026-01-01T09:00"
                ))
            })?;

        Ok(Self {
            text: text.to_owned(),
            value,
        })
    }
}

/// A date and time without an offset, such as `2026-01-01T09:30` or `2026-01-01 09:30:00`.
fn local_str(text: &str) -> Option<jiff::civil::DateTime> {
    let bytes = text.as_bytes();
    if bytes.len() < 16 || !matches!(bytes[10], b'T' | b't' | b' ') || calendar_str(&text[..10]).is_none() {
        return None;
    }
    text.parse().ok()
}

impl Temporal {
    fn parse(raw: Option<&crate::http::input::InputValue>, value: &Decoded<'_>) -> Option<Self> {
        if let Some(raw) = raw {
            let text = raw.as_str()?;
            return calendar_str(text)
                .map(Self::Calendar)
                .or_else(|| instant_str(text).map(Self::Instant));
        }
        calendar(value)
            .map(Self::Calendar)
            .or_else(|| instant(value).map(Self::Instant))
    }

    fn compare(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Calendar(left), Self::Calendar(right)) => Some(left.cmp(&right)),
            (Self::Instant(left), Self::Instant(right)) => Some(left.cmp(&right)),
            _ => None,
        }
    }
}

fn fixed_precision(format: &str, precision: u8) -> Option<String> {
    let mut fixed = String::with_capacity(format.len() + 2);
    let digit = char::from(b'0' + precision);
    let mut found = false;
    let mut rest = format;
    while let Some(index) = rest.find('%') {
        fixed.push_str(&rest[..index]);
        rest = &rest[index..];
        if let Some(after) = rest.strip_prefix("%f") {
            fixed.extend(['%', digit, 'f']);
            (found, rest) = (true, after);
        } else if let Some(after) = rest.strip_prefix("%.f") {
            fixed.extend(['%', '.', digit, 'f']);
            (found, rest) = (true, after);
        } else {
            // Copy `%` with the next character, so `%%f` stays a literal...
            let length = rest[1..].chars().next().map_or(1, |next| 1 + next.len_utf8());
            fixed.push_str(&rest[..length]);
            rest = &rest[length..];
        }
    }
    fixed.push_str(rest);
    found.then_some(fixed)
}

pub(super) fn formatted(format: &str, text: &str) -> Result<(), jiff::Error> {
    let parsed = BrokenDownTime::parse(format, text)?;
    let has_date = parsed.year().is_some()
        || parsed.iso_week_year().is_some()
        || parsed.month().is_some()
        || parsed.day().is_some()
        || parsed.day_of_year().is_some()
        || parsed.iso_week().is_some()
        || parsed.weekday().is_some();
    if !has_date && parsed.hour().is_none() {
        return Err(jiff::Error::from_args(format_args!(
            "expected a complete date or a time with an hour"
        )));
    }
    let time = parsed.to_time()?;
    let mut normalized = if has_date {
        BrokenDownTime::from(jiff::civil::DateTime::from_parts(parsed.to_date()?, time))
    } else {
        BrokenDownTime::from(time)
    };
    normalized.set_offset(parsed.offset());
    if has_date && parsed.offset().is_some() {
        parsed.to_timestamp()?;
    }
    // A bare `%f` or `%.f` prints no trailing zeros, so `.120` must also be tried against a fixed precision...
    if normalized.to_string(format)? != text
        && !(1..=9)
            .map_while(|precision| fixed_precision(format, precision))
            .any(|format| normalized.to_string(&format).is_ok_and(|rendered| rendered == text))
    {
        return Err(jiff::Error::from_args(format_args!(
            "input does not match the date format exactly"
        )));
    }
    Ok(())
}

pub(super) fn date(field: &Field<'_>) -> Option<Message> {
    // Check raw string format when submitted so `Date` fields still enforce strict `YYYY-MM-DD`...
    if let Some(raw) = field.value {
        return raw
            .as_str()
            .and_then(calendar_str)
            .is_none()
            .then(|| Message::rule("date"));
    }
    calendar(field.decoded).is_none().then(|| Message::rule("date"))
}

pub(super) fn datetime(field: &Field<'_>) -> Option<Message> {
    if let Some(raw) = field.value {
        return raw
            .as_str()
            .and_then(instant_str)
            .is_none()
            .then(|| Message::rule("datetime"));
    }
    instant(field.decoded).is_none().then(|| Message::rule("datetime"))
}

pub(super) fn timezone(field: &Field<'_>) -> Option<Message> {
    field
        .decoded
        .as_str()
        .and_then(|name| jiff::tz::TimeZone::get(name).ok())
        .is_none()
        .then(|| Message::rule("timezone"))
}

pub(super) fn date_format(field: &Field<'_>, formats: &[String]) -> Option<Message> {
    (!field
        .decoded
        .as_str()
        .is_some_and(|text| formats.iter().any(|format| formatted(format, text).is_ok())))
    .then(|| Message::rule("date_format").with("format", formats.join(", ")))
}

pub(super) fn compare(
    field: &Field<'_>,
    other: &str,
    rule: &'static str,
    expected: fn(Ordering) -> bool,
) -> Option<Message> {
    let Some(value) = Temporal::parse(field.value, field.decoded) else {
        return Some(Message::rule("date").implied_by_type());
    };
    let order = field
        .other_is_present(other)
        .then(|| Temporal::parse(field.get(other), &field.other_decoded(other)))
        .flatten()
        .and_then(|other| value.compare(other));
    (!order.is_some_and(expected)).then(|| {
        let label = field.other_label(other);
        Message::rule(rule).with("date", label.clone()).with("other", label)
    })
}

/// How a rule compares a value with today or with a literal date.
#[derive(Clone, Debug)]
pub(super) struct Comparing {
    /// The time zone of today, of a timestamp's date, and of a day's start, or `None` for UTC.
    pub(super) zone: Option<TimeZone>,
    /// Whether values compare as instants, as PHP Laravel compares them, rather than as dates.
    pub(super) instants: bool,
    /// The formats that read the submitted value as an instant, or none for the default formats.
    pub(super) formats: Vec<String>,
}

impl Comparing {
    /// Dates in UTC.
    pub(super) const DATES: Self = Self {
        zone: None,
        instants: false,
        formats: Vec::new(),
    };

    fn zone(&self) -> TimeZone {
        self.zone.clone().unwrap_or(TimeZone::UTC)
    }

    /// The submitted value as an instant: read with the formats, or as a date at the start of its
    /// day, a timestamp, or a date and time without an offset in the time zone.
    fn instant(&self, field: &Field<'_>) -> Option<Timestamp> {
        let zone = self.zone();
        let text = field
            .value
            .and_then(|raw| raw.as_str())
            .or_else(|| field.decoded.as_str());
        if !self.formats.is_empty() {
            let text = text?;
            return self.formats.iter().find_map(|format| from_format(format, text, &zone));
        }
        match Temporal::parse(field.value, field.decoded) {
            Some(Temporal::Instant(timestamp)) => Some(timestamp),
            Some(Temporal::Calendar(date)) => date.to_zoned_datetime(zone).ok().map(|start| start.timestamp()),
            None => text
                .and_then(|text| text.parse::<jiff::civil::DateTime>().ok())
                .and_then(|time| time.to_zoned_datetime(zone).ok())
                .map(|time| time.timestamp()),
        }
    }
}

/// `text` read with `format`, as PHP's `DateTime::createFromFormat` reads it: the parts the format
/// leaves out are now's, in `zone`.
fn from_format(format: &str, text: &str, zone: &TimeZone) -> Option<Timestamp> {
    formatted(format, text).ok()?;
    let parsed = BrokenDownTime::parse(format, text).ok()?;
    let now = crate::now().with_time_zone(zone.clone());
    let has_date = parsed.year().is_some() || parsed.month().is_some() || parsed.day().is_some();
    let date = if has_date { parsed.to_date().ok()? } else { now.date() };
    let time = if parsed.hour().is_some() {
        parsed.to_time().ok()?
    } else {
        now.time().with().subsec_nanosecond(0).build().ok()?
    };
    let civil = jiff::civil::DateTime::from_parts(date, time);
    match parsed.offset() {
        Some(offset) => offset.to_timestamp(civil).ok(),
        None => civil.to_zoned_datetime(zone.clone()).ok().map(|time| time.timestamp()),
    }
}

/// Compares a date, or a timestamp's date, with today's date, in `zone` or in UTC.
pub(super) fn against_today(
    field: &Field<'_>,
    rule: &'static str,
    expected: fn(Ordering) -> bool,
    comparing: &Comparing,
) -> Option<Message> {
    if comparing.instants {
        let Some(value) = comparing.instant(field) else {
            return Some(Message::rule("date").implied_by_type());
        };
        let today = crate::now().with_time_zone(comparing.zone()).start_of_day().ok()?;

        return (!expected(value.cmp(&today.timestamp()))).then(|| Message::rule(rule));
    }
    let zone = comparing.zone.as_ref();
    let date = match Temporal::parse(field.value, field.decoded) {
        Some(Temporal::Calendar(date)) => date,
        Some(Temporal::Instant(timestamp)) => match zone {
            Some(zone) => zone.to_datetime(timestamp).date(),
            None => jiff::tz::Offset::UTC.to_datetime(timestamp).date(),
        },
        None => return Some(Message::rule("date").implied_by_type()),
    };
    let today = match zone {
        Some(zone) => crate::now().with_time_zone(zone.clone()).date(),
        None => crate::time::today(),
    };

    (!expected(date.cmp(&today))).then(|| Message::rule(rule))
}

/// Compares a date or timestamp with a literal one. A timestamp compares with a date by its date, and a date with a
/// timestamp from the start of its day, in `zone` or in UTC.
pub(super) fn against_bound(
    field: &Field<'_>,
    bound: &Bound,
    rule: &'static str,
    expected: fn(Ordering) -> bool,
    comparing: &Comparing,
) -> Option<Message> {
    let zone = comparing.zone();
    if comparing.instants {
        let Some(value) = comparing.instant(field) else {
            return Some(Message::rule("date").implied_by_type());
        };
        let order = bound.value.instant(zone).map(|bound| value.cmp(&bound));

        return (!order.is_some_and(expected)).then(|| Message::rule(rule).with("date", bound.text.clone()));
    }
    let Some(value) = Temporal::parse(field.value, field.decoded) else {
        return Some(Message::rule("date").implied_by_type());
    };
    let order = match (value, bound.value) {
        (Temporal::Calendar(value), BoundValue::Calendar(bound)) => Some(value.cmp(&bound)),
        (Temporal::Instant(value), BoundValue::Instant(bound)) => Some(value.cmp(&bound)),
        (Temporal::Instant(value), BoundValue::Calendar(bound)) => Some(zone.to_datetime(value).date().cmp(&bound)),
        (Temporal::Calendar(value), BoundValue::Instant(bound)) => value
            .to_zoned_datetime(zone)
            .ok()
            .map(|start| start.timestamp().cmp(&bound)),
        // A time without an offset is on the zone's clock, so the value's time on that clock compares with it.
        (Temporal::Calendar(value), BoundValue::Local(bound)) => Some(value.at(0, 0, 0, 0).cmp(&bound)),
        (Temporal::Instant(value), BoundValue::Local(bound)) => Some(zone.to_datetime(value).cmp(&bound)),
    };

    (!order.is_some_and(expected)).then(|| Message::rule(rule).with("date", bound.text.clone()))
}
