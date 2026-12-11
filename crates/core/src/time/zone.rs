use jiff::tz::{Offset, TimeZone};

/// Reads a time zone from its IANA name, such as `Asia/Seoul` or `UTC`, or from an offset from
/// UTC, such as `+09:00`, `-0530`, or `+09`, as PHP's `new DateTimeZone(..)` reads both.
///
/// An offset gives a fixed time zone, without daylight saving time. The offset's hours go up to
/// 25, and its minutes up to 59.
///
/// ```
/// use laravel::time::{Timestamp, time_zone};
///
/// let seoul = time_zone("+09:00")?;
/// let noon: Timestamp = "2026-12-11T03:00:00Z".parse()?;
///
/// assert_eq!(seoul.to_datetime(noon).to_string(), "2026-12-11T12:00:00");
/// assert_eq!(time_zone("Asia/Seoul")?.iana_name(), Some("Asia/Seoul"));
/// assert!(time_zone("+9:00").is_err());
/// # Ok::<(), laravel::time::Error>(())
/// ```
///
/// # Errors
///
/// Fails when the text is neither a time zone that the time zone database knows nor an offset.
pub fn time_zone(name: &str) -> Result<TimeZone, jiff::Error> {
    match offset(name) {
        Some(offset) => Ok(TimeZone::fixed(offset)),
        None if name.starts_with(['+', '-']) => Err(jiff::Error::from_args(format_args!(
            "`{name}` isn't an offset such as `+09:00`, `+0900`, or `+09`"
        ))),
        None => TimeZone::get(name),
    }
}

/// The offset that `text` writes as `±HH:MM`, `±HHMM`, or `±HH`.
fn offset(text: &str) -> Option<Offset> {
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    let digits = match digits.as_bytes() {
        [h1, h2, b':', m1, m2] => [*h1, *h2, *m1, *m2],
        [h1, h2, m1, m2] => [*h1, *h2, *m1, *m2],
        [h1, h2] => [*h1, *h2, b'0', b'0'],
        _ => return None,
    };
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let hours = i32::from((digits[0] - b'0') * 10 + (digits[1] - b'0'));
    let minutes = i32::from((digits[2] - b'0') * 10 + (digits[3] - b'0'));
    if hours > 25 || minutes > 59 {
        return None;
    }

    Offset::from_seconds(sign * (hours * 3600 + minutes * 60)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_and_names_read_as_time_zones() {
        for (text, seconds) in [
            ("+09:00", 9 * 3600),
            ("-0530", -(5 * 3600 + 1800)),
            ("+09", 9 * 3600),
            ("-00:00", 0),
        ] {
            let zone = time_zone(text).unwrap();
            assert_eq!(zone.to_offset(jiff::Timestamp::UNIX_EPOCH).seconds(), seconds, "{text}");
        }
        assert_eq!(time_zone("UTC").unwrap(), TimeZone::UTC);
        for invalid in ["+9", "+09:60", "+26:00", "+09:0", "09:00", "Mars/Olympus"] {
            assert!(time_zone(invalid).is_err(), "{invalid}");
        }
    }
}
