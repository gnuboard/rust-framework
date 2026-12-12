use cronexpr::Crontab;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

pub(super) struct Expression(Vec<Crontab>);

impl Expression {
    pub(super) fn parse(fields: &[String; 5]) -> Result<Self, String> {
        let parse = |fields: &[String; 5]| {
            cronexpr::parse_crontab(&format!("{} UTC", fields.join(" "))).map_err(|error| error.to_string())
        };

        // Separate restricted day fields so wildcard steps retain union semantics...
        if fields[2] != "*" && fields[4] != "*" {
            let mut month_days = fields.clone();
            "*".clone_into(&mut month_days[4]);
            let mut week_days = fields.clone();
            "*".clone_into(&mut week_days[2]);
            Ok(Self(vec![parse(&month_days)?, parse(&week_days)?]))
        } else {
            Ok(Self(vec![parse(fields)?]))
        }
    }

    pub(super) fn matches(&self, timestamp: Timestamp) -> bool {
        self.0
            .iter()
            .any(|expression| expression.matches(timestamp).unwrap_or(false))
    }

    pub(super) fn next(&self, timestamp: Timestamp) -> Option<ZonedDateTime> {
        let next = self
            .0
            .iter()
            .filter_map(|expression| expression.find_next(timestamp).ok())
            .map(|next| next.timestamp())
            .min()?;

        Some(next.to_zoned_datetime(TimeZone::UTC))
    }
}

/// A cron expression of five fields, such as `*/5 * * * *`, as a task's
/// [`cron`](super::Task::cron) frequency takes it, read in any time zone.
///
/// The scheduler reads its tasks' expressions in UTC. Use a `CronExpression` to check an
/// expression of your own in another time zone, as PHP Laravel's `CronExpression::isDue` checks a
/// task with a `timezone`: the fields match the time on the zone's clock.
///
/// ```
/// use laravel::schedule::CronExpression;
/// use laravel::time::Timestamp;
/// use laravel::time::tz::TimeZone;
///
/// let nine_am = CronExpression::parse("0 9 * * *")?;
/// let seoul = TimeZone::get("Asia/Seoul")?;
/// let now: Timestamp = "2026-12-11T00:00:00Z".parse()?;
///
/// assert!(nine_am.is_due(now, &seoul), "it's 9:00 in Seoul");
/// assert!(!nine_am.is_due(now, &TimeZone::UTC));
/// assert_eq!(
///     nine_am.next_due(now, &seoul).unwrap().to_string(),
///     "2026-12-12T09:00:00+09:00[Asia/Seoul]"
/// );
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct CronExpression {
    text: String,
    expression: Expression,
}

impl CronExpression {
    /// Reads an expression of five fields: minute, hour, day of month, month, and day of week.
    ///
    /// It also reads the aliases that PHP Laravel's cron expressions take, in any letter case,
    /// as the expressions they stand for:
    ///
    /// | Alias | Expression |
    /// | --- | --- |
    /// | `@yearly`, `@annually` | `0 0 1 1 *` |
    /// | `@monthly` | `0 0 1 * *` |
    /// | `@weekly` | `0 0 * * 0` |
    /// | `@daily`, `@midnight` | `0 0 * * *` |
    /// | `@hourly` | `0 * * * *` |
    ///
    /// ```
    /// use laravel::schedule::CronExpression;
    ///
    /// assert_eq!(CronExpression::parse("@daily")?.as_str(), "0 0 * * *");
    /// # Ok::<(), laravel::schedule::InvalidCronExpression>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the expression doesn't have five fields, or a field isn't valid.
    pub fn parse(expression: &str) -> Result<Self, InvalidCronExpression> {
        let invalid = |reason: String| InvalidCronExpression {
            expression: expression.to_owned(),
            reason,
        };
        let aliased = alias(expression.trim()).unwrap_or(expression);
        let fields: Vec<String> = aliased.split_whitespace().map(str::to_owned).collect();
        let fields: [String; 5] = fields
            .try_into()
            .map_err(|fields: Vec<String>| invalid(format!("it has {} fields, not 5", fields.len())))?;

        Ok(Self {
            text: fields.join(" "),
            expression: Expression::parse(&fields).map_err(invalid)?,
        })
    }

    /// The expression, with its fields separated by single spaces.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the expression matches the minute of `at` on `zone`'s clock.
    #[must_use]
    pub fn is_due(&self, at: Timestamp, zone: &TimeZone) -> bool {
        self.expression.matches(on_clock(at, zone))
    }

    /// The first minute after `at` that the expression matches on `zone`'s clock. A minute that a
    /// daylight saving change skips is the minute after the change.
    #[must_use]
    pub fn next_due(&self, at: Timestamp, zone: &TimeZone) -> Option<ZonedDateTime> {
        let next = self.expression.next(on_clock(at, zone))?.datetime();

        next.to_zoned_datetime(zone.clone()).ok()
    }
}

/// The expression an alias such as `@daily` stands for, as `dragonmantank/cron-expression` maps
/// them for PHP Laravel.
fn alias(expression: &str) -> Option<&'static str> {
    const ALIASES: [(&str, &str); 7] = [
        ("@yearly", "0 0 1 1 *"),
        ("@annually", "0 0 1 1 *"),
        ("@monthly", "0 0 1 * *"),
        ("@weekly", "0 0 * * 0"),
        ("@daily", "0 0 * * *"),
        ("@midnight", "0 0 * * *"),
        ("@hourly", "0 * * * *"),
    ];

    ALIASES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(expression))
        .map(|(_, expression)| *expression)
}

impl std::fmt::Debug for CronExpression {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CronExpression").field(&self.text).finish()
    }
}

/// A cron expression that [`CronExpression::parse`] couldn't read.
#[derive(Debug, Clone)]
pub struct InvalidCronExpression {
    expression: String,
    reason: String,
}

impl std::fmt::Display for InvalidCronExpression {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "`{}` isn't a cron expression: {}", self.expression, self.reason)
    }
}

impl std::error::Error for InvalidCronExpression {}

/// The time on `zone`'s clock, as a timestamp in UTC, which an expression read in UTC matches.
fn on_clock(at: Timestamp, zone: &TimeZone) -> Timestamp {
    zone.to_datetime(at)
        .to_zoned_datetime(TimeZone::UTC)
        .map_or(at, |clock| clock.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_read_as_the_expressions_they_stand_for() {
        for (alias, expression) in [
            ("@yearly", "0 0 1 1 *"),
            ("@annually", "0 0 1 1 *"),
            ("@monthly", "0 0 1 * *"),
            ("@weekly", "0 0 * * 0"),
            ("@daily", "0 0 * * *"),
            ("@midnight", "0 0 * * *"),
            ("@hourly", "0 * * * *"),
            (" @Daily ", "0 0 * * *"),
        ] {
            assert_eq!(CronExpression::parse(alias).unwrap().as_str(), expression, "{alias}");
        }

        let sunday_midnight: Timestamp = "2026-12-13T00:00:00Z".parse().unwrap();
        assert!(
            CronExpression::parse("@weekly")
                .unwrap()
                .is_due(sunday_midnight, &TimeZone::UTC)
        );
        assert!(
            !CronExpression::parse("@monthly")
                .unwrap()
                .is_due(sunday_midnight, &TimeZone::UTC)
        );

        let error = CronExpression::parse("@fortnightly").unwrap_err();
        assert_eq!(
            error.to_string(),
            "`@fortnightly` isn't a cron expression: it has 1 fields, not 5"
        );
    }

    #[test]
    fn expressions_match_the_clock_of_a_time_zone() {
        let every_weekday_morning = CronExpression::parse("30  8 * * 1-5").unwrap();
        assert_eq!(every_weekday_morning.as_str(), "30 8 * * 1-5");
        let seoul = TimeZone::get("Asia/Seoul").unwrap();
        let friday_morning_in_seoul: Timestamp = "2026-12-10T23:30:00Z".parse().unwrap();

        assert!(every_weekday_morning.is_due(friday_morning_in_seoul, &seoul));
        assert!(!every_weekday_morning.is_due(friday_morning_in_seoul, &TimeZone::UTC));
        let fixed = TimeZone::fixed(jiff::tz::offset(9));
        assert!(every_weekday_morning.is_due(friday_morning_in_seoul, &fixed));
        assert_eq!(
            every_weekday_morning
                .next_due(friday_morning_in_seoul, &seoul)
                .unwrap()
                .to_string(),
            "2026-12-14T08:30:00+09:00[Asia/Seoul]",
            "the next weekday is Monday"
        );

        let error = CronExpression::parse("* * *").unwrap_err();
        assert_eq!(
            error.to_string(),
            "`* * *` isn't a cron expression: it has 3 fields, not 5"
        );
        assert!(CronExpression::parse("61 * * * *").is_err());
    }
}
