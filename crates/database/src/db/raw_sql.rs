//! A query's SQL with its bound values written into it, for people to read.

use std::fmt::Write as _;

use jiff::civil::{DateTime, Time};
use jiff::tz::Offset;

use super::temporal::{truncate_timestamp, truncated};
use super::{Driver, Value};

/// `sql` with each placeholder outside quoted text replaced by its value. A placeholder without a
/// value stays as it is.
pub(super) fn raw_sql(driver: Driver, sql: &str, values: &[Value<'static>], precision: u8) -> String {
    let mut raw = String::with_capacity(sql.len() + values.len() * 8);
    let mut quote = None;
    let mut next = 0;
    let mut characters = sql.char_indices();

    while let Some((start, character)) = characters.next() {
        if let Some(open) = quote {
            raw.push(character);
            if character == '\\' && open != '`' && matches!(driver, Driver::MySql | Driver::MariaDb) {
                raw.extend(characters.next().map(|(_, escaped)| escaped));
            } else if character == open {
                // A doubled quote closes the text and opens it again...
                quote = None;
            }
            continue;
        }

        let index = match (driver, character) {
            (_, '\'' | '"' | '`') => {
                quote = Some(character);
                None
            }
            (Driver::Postgres, '$') => {
                let digits = sql[start + 1..].bytes().take_while(u8::is_ascii_digit).count();
                let number = sql[start + 1..=start + digits].parse::<usize>().ok();
                let index = number
                    .and_then(|number| number.checked_sub(1))
                    .filter(|index| *index < values.len());
                if index.is_some() {
                    for _ in 0..digits {
                        characters.next();
                    }
                }
                index
            }
            (Driver::MySql | Driver::MariaDb | Driver::Sqlite, '?') => {
                next += 1;
                Some(next - 1)
            }
            _ => None,
        };

        match index.and_then(|index| values.get(index)) {
            Some(value) => raw.push_str(&literal(driver, value, precision)),
            None => raw.push(character),
        }
    }

    raw
}

/// A value as a literal of the driver's SQL.
fn literal(driver: Driver, value: &Value<'static>, precision: u8) -> String {
    let text = |text: &str| quoted(driver, text);

    match value {
        value if value.is_null() => "null".to_owned(),
        Value::Boolean(Some(value)) => match (driver, value) {
            (Driver::Postgres, value) => value.to_string(),
            (_, true) => "1".to_owned(),
            (_, false) => "0".to_owned(),
        },
        Value::SmallInteger(Some(value)) => value.to_string(),
        Value::Integer(Some(value)) => value.to_string(),
        Value::BigInteger(Some(value)) => value.to_string(),
        Value::UnsignedInteger(Some(value)) => value.to_string(),
        Value::Real(Some(value)) => value.to_string(),
        Value::Double(Some(value)) => value.to_string(),
        Value::Text(Some(value)) => text(value),
        Value::Binary(Some(value)) => match driver {
            Driver::Postgres => format!("'\\x{}'::bytea", hex::encode(value)),
            Driver::MySql | Driver::MariaDb | Driver::Sqlite => format!("x'{}'", hex::encode(value)),
        },
        Value::Date(Some(value)) => text(&value.to_string()),
        Value::Time(Some(value)) => text(&time(*value, precision)),
        Value::DateTime(Some(value)) => text(&datetime(*value, ' ', precision)),
        Value::Timestamp(Some(value)) => {
            let utc = Offset::UTC.to_datetime(truncate_timestamp(*value, precision));
            // SQLite keeps an instant as text with its offset...
            text(&match driver {
                Driver::Sqlite => format!("{}+00:00", datetime(utc, 'T', precision)),
                Driver::Postgres | Driver::MySql | Driver::MariaDb => datetime(utc, ' ', precision),
            })
        }
        // ...and a decimal as text.
        Value::Decimal(Some(value)) => match driver {
            Driver::Sqlite => text(&value.to_string()),
            Driver::Postgres | Driver::MySql | Driver::MariaDb => value.to_string(),
        },
        Value::Uuid(Some(value)) => text(&value.to_string()),
        Value::Ulid(Some(value)) => text(&value.to_string()),
        Value::Vector(Some(value)) => {
            let components: Vec<String> = value.iter().map(ToString::to_string).collect();
            text(&format!("[{}]", components.join(",")))
        }
        // A value that can't be serialized fails its query, so only listeners that run before the
        // query see this one.
        value => text(&value.to_json_string().unwrap_or_default()),
    }
}

fn datetime(value: DateTime, separator: char, precision: u8) -> String {
    format!("{}{separator}{}", value.date(), time(value.time(), precision))
}

/// A time as `23:17:41`, with the fraction's digits up to the last that isn't zero.
fn time(value: Time, precision: u8) -> String {
    let mut text = format!("{:02}:{:02}:{:02}", value.hour(), value.minute(), value.second());
    let nanos = truncated(u32::try_from(value.subsec_nanosecond()).unwrap_or(0), precision);
    if nanos > 0 {
        let fraction = format!("{nanos:09}");
        write!(text, ".{}", fraction.trim_end_matches('0')).expect("writing to a string succeeds");
    }

    text
}

/// Text in single quotes, escaped as the driver reads it.
fn quoted(driver: Driver, text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for character in text.chars() {
        match (driver, character) {
            (Driver::MySql | Driver::MariaDb, '\\' | '\'' | '"') => quoted.extend(['\\', character]),
            (Driver::MySql | Driver::MariaDb, '\0') => quoted.push_str("\\0"),
            (Driver::MySql | Driver::MariaDb, '\n') => quoted.push_str("\\n"),
            (Driver::MySql | Driver::MariaDb, '\r') => quoted.push_str("\\r"),
            (Driver::MySql | Driver::MariaDb, '\u{1a}') => quoted.push_str("\\Z"),
            (Driver::Postgres | Driver::Sqlite, '\'') => quoted.push_str("''"),
            _ => quoted.push(character),
        }
    }
    quoted.push('\'');

    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(values: impl IntoIterator<Item = Value<'static>>) -> Vec<Value<'static>> {
        values.into_iter().collect()
    }

    #[test]
    fn placeholders_outside_quotes_take_the_values_in_order() {
        let bound = values([1.into(), "a?b".into(), true.into(), None::<i64>.into()]);

        assert_eq!(
            raw_sql(
                Driver::MySql,
                r"select '?', 'it\'s ?', `odd?` from t where a = ? and b = ? and c = ? and d is ? and e = ?",
                &bound,
                6,
            ),
            r"select '?', 'it\'s ?', `odd?` from t where a = 1 and b = 'a?b' and c = 1 and d is null and e = ?"
        );
        // Outside MySQL, a backslash escapes nothing...
        assert_eq!(
            raw_sql(Driver::Sqlite, r"select '\', ?, 'it''s ?'", &bound, 6),
            r"select '\', 1, 'it''s ?'"
        );
        assert_eq!(raw_sql(Driver::Sqlite, "", &bound, 6), "");
    }

    #[test]
    fn postgres_placeholders_name_their_value() {
        let mut bound = values((1..=10).map(|number| Value::BigInteger(Some(number))));
        bound[1] = Value::Boolean(Some(false));

        assert_eq!(
            raw_sql(
                Driver::Postgres,
                "select $10, $1, $2, $1 where a ?| b and c = $11 and d = '$1' and $ = $0",
                &bound,
                6
            ),
            "select 10, 1, false, 1 where a ?| b and c = $11 and d = '$1' and $ = $0"
        );
    }

    #[test]
    fn values_are_written_as_the_drivers_literals() {
        let instant: jiff::Timestamp = "2026-12-18T01:02:03.4567891Z".parse().unwrap();
        let cases: [(Value<'static>, &str, &str, &str); 8] = [
            (
                "O'Brien \\ \"x\"\n".into(),
                r#"'O\'Brien \\ \"x\"\n'"#,
                "'O''Brien \\ \"x\"\n'",
                "'O''Brien \\ \"x\"\n'",
            ),
            (vec![0_u8, 255].into(), "x'00ff'", r"'\x00ff'::bytea", "x'00ff'"),
            (1.5_f64.into(), "1.5", "1.5", "1.5"),
            (
                instant.into(),
                "'2026-12-18 01:02:03.456789'",
                "'2026-12-18 01:02:03.456789'",
                "'2026-12-18T01:02:03.456789+00:00'",
            ),
            (
                jiff::civil::date(2026, 1, 2).into(),
                "'2026-01-02'",
                "'2026-01-02'",
                "'2026-01-02'",
            ),
            (
                jiff::civil::date(2026, 1, 2).at(3, 4, 5, 0).into(),
                "'2026-01-02 03:04:05'",
                "'2026-01-02 03:04:05'",
                "'2026-01-02 03:04:05'",
            ),
            (Value::json([1, 2]), "'[1,2]'", "'[1,2]'", "'[1,2]'"),
            (
                "12.50".parse::<crate::numeric::Decimal>().unwrap().into(),
                "12.50",
                "12.50",
                "'12.50'",
            ),
        ];

        for (value, mysql, postgres, sqlite) in cases {
            assert_eq!(literal(Driver::MySql, &value, 6), mysql);
            assert_eq!(literal(Driver::MariaDb, &value, 6), mysql);
            assert_eq!(literal(Driver::Postgres, &value, 6), postgres);
            assert_eq!(literal(Driver::Sqlite, &value, 6), sqlite);
        }
        assert_eq!(literal(Driver::MySql, &instant.into(), 0), "'2026-12-18 01:02:03'");
    }
}
