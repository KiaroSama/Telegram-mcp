//! Date and timestamp formats shared by tool responses and persisted records.

use jiff::{
    Timestamp, ZonedDateTime,
    civil::{Date, DateTime},
    tz::{Offset, TimeZone},
};
use regex::{Captures, Regex};
use std::sync::LazyLock;

pub fn now_utc_rfc3339() -> String {
    format_utc_rfc3339(Timestamp::now())
}

pub fn format_utc_rfc3339(ts: Timestamp) -> String {
    format_rfc3339(ts, false)
}

fn format_rfc3339(ts: Timestamp, leap_second: bool) -> String {
    let date = ts.to_zoned_datetime(TimeZone::UTC);
    let nanos = date.subsec_nanosecond();
    let format = if nanos == 0 {
        "-%m-%dT%H:%M:%S+00:00"
    } else if nanos % 1_000_000 == 0 {
        "-%m-%dT%H:%M:%S.%3f+00:00"
    } else if nanos % 1_000 == 0 {
        "-%m-%dT%H:%M:%S.%6f+00:00"
    } else {
        "-%m-%dT%H:%M:%S.%9f+00:00"
    };
    if leap_second {
        format_with_year(date.datetime(), &format.replace("%S", "60"))
    } else {
        format_with_year(date.datetime(), format)
    }
}

pub fn format_utc_z_secs(unix_secs: i64) -> Option<String> {
    Some(format_with_year(
        utc_datetime(unix_secs)?,
        "-%m-%dT%H:%M:%SZ",
    ))
}

pub fn format_utc_naive_secs(unix_secs: i64) -> Option<String> {
    Some(format_with_year(
        utc_datetime(unix_secs)?,
        "-%m-%dT%H:%M:%S",
    ))
}

fn format_with_year(date: DateTime, rest: &str) -> String {
    let year = date.year();
    let tail = date.strftime(rest);
    if year < 0 {
        format!("{year:+05}{tail}")
    } else {
        format!("{year:04}{tail}")
    }
}

pub(crate) fn utc_datetime(unix_secs: i64) -> Option<DateTime> {
    Timestamp::from_second(unix_secs)
        .ok()
        .map(|ts| Offset::UTC.to_datetime(ts))
}

pub fn format_utc_compact(ts: Timestamp) -> String {
    format_with_year(Offset::UTC.to_datetime(ts), "%m%dT%H%M%SZ")
}

pub fn format_utc_filename_nanos(ts: Timestamp) -> String {
    format_with_year(Offset::UTC.to_datetime(ts), "-%m-%d_%H-%M-%S_%9f_UTC")
}

pub fn parse_rfc3339_strict(input: &str) -> Result<Timestamp, String> {
    static RFC3339: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A([0-9]{4})-([0-9]{2})-([0-9]{2})[Tt ]([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.([0-9]+))?(?:[Zz]|([+−-])([0-9]{2}):([0-9]{2}))\z").expect("valid RFC3339 pattern")
    });
    RFC3339
        .captures(input)
        .and_then(parse_date_capture)
        .map(|date| date.timestamp)
        .ok_or_else(|| "Invalid RFC 3339 timestamp".into())
}

pub fn parse_persisted_utc(input: &str) -> Result<Timestamp, String> {
    PersistedDate::parse(input).map(|date| date.timestamp)
}

/// A leap second follows every ordinary fraction of the same Unix second.
/// Once the second and leap marker match, the Unix projection orders the fractions.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct PersistedDate {
    unix_second: i64,
    leap_second: bool,
    timestamp: Timestamp,
}

impl PersistedDate {
    fn new(timestamp: Timestamp, leap_second: bool) -> Self {
        Self {
            unix_second: timestamp_floor_seconds(timestamp),
            leap_second,
            timestamp,
        }
    }

    pub(crate) fn from_second(second: i64) -> Result<Self, jiff::Error> {
        Ok(Self::new(Timestamp::from_second(second)?, false))
    }

    pub(crate) fn parse(input: &str) -> Result<Self, String> {
        static PERSISTED: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\A\s*([+-]?[0-9]{1,4})\s*-\s*([0-9]{1,2})\s*-\s*([0-9]{1,2})[Tt ]\s*([0-9]{1,2})\s*:\s*([0-9]{1,2})\s*:\s*([0-9]{1,2})(?:\.([0-9]+))?\s*(?:[Zz]|[Uu][Tt][Cc]|([+−-])([0-9]{2})[:\s]*([0-9]{2}))\s*\z").expect("valid persisted timestamp pattern")
        });
        PERSISTED
            .captures(input)
            .and_then(parse_date_capture)
            .ok_or_else(|| "Invalid persisted timestamp".into())
    }

    pub(crate) fn format_utc(self) -> String {
        format_rfc3339(self.timestamp, self.leap_second)
    }
}

fn parse_date_capture(parts: Captures<'_>) -> Option<PersistedDate> {
    let number = |i: usize| parts.get(i)?.as_str().parse::<i8>().ok();
    let second = number(6)?;
    let leap_second = second == 60;
    let mut nanos = 0;
    if let Some(fraction) = parts.get(7) {
        let bytes = fraction.as_str().as_bytes();
        for place in 0..9 {
            nanos = nanos * 10 + i32::from(bytes.get(place).copied().unwrap_or(b'0') - b'0');
        }
    }
    let date = DateTime::new(
        parts[1].parse().ok()?,
        number(2)?,
        number(3)?,
        number(4)?,
        number(5)?,
        if leap_second { 59 } else { second },
        nanos,
    )
    .ok()?;
    let offset = if let Some(sign) = parts.get(8) {
        let (hours, minutes) = (number(9)?, number(10)?);
        if hours > 23 || minutes > 59 {
            return None;
        }
        let seconds = i32::from(hours) * 3600 + i32::from(minutes) * 60;
        Offset::from_seconds(if sign.as_str() == "+" {
            seconds
        } else {
            -seconds
        })
        .ok()?
    } else {
        Offset::UTC
    };
    let timestamp = offset.to_timestamp(date).ok()?;
    Some(PersistedDate::new(timestamp, leap_second))
}

pub fn timestamp_floor_seconds(ts: Timestamp) -> i64 {
    ts.as_nanosecond().div_euclid(1_000_000_000) as i64
}

pub fn now_unix_seconds() -> i64 {
    timestamp_floor_seconds(Timestamp::now())
}

pub fn format_local_date_today() -> String {
    ZonedDateTime::now().date().to_string()
}

pub fn utc_today() -> Date {
    Offset::UTC.to_datetime(Timestamp::now()).date()
}

pub(crate) fn parse_civil_date(input: &str) -> Result<Date, jiff::Error> {
    Date::strptime("%Y-%m-%d", input)
}

pub fn parse_civil_datetime(input: &str, format: &str) -> Result<DateTime, jiff::Error> {
    DateTime::strptime(format, input)
}

pub(crate) fn parse_civil_utc_seconds(input: &str, format: &str) -> Result<i64, jiff::Error> {
    Offset::UTC
        .to_timestamp(parse_civil_datetime(input, format)?)
        .map(timestamp_floor_seconds)
}

pub(crate) fn utc_midnight_secs(date: Date) -> Result<i64, jiff::Error> {
    Offset::UTC
        .to_timestamp(date.at(0, 0, 0, 0))
        .map(timestamp_floor_seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_seconds_floor_before_epoch() {
        let ts = parse_rfc3339_strict("1969-12-31T23:59:59.999999999+00:00").unwrap();
        assert_eq!(timestamp_floor_seconds(ts), -1);
        let ordinary = PersistedDate::parse("1969-12-31T23:59:59.999999999Z").unwrap();
        let leap = PersistedDate::parse("1970-01-01 0:59:60.000000001 +0100").unwrap();
        let epoch = PersistedDate::from_second(0).unwrap();
        assert!(ordinary < leap && leap < epoch);
        assert_eq!(leap.format_utc(), "1969-12-31T23:59:60.000000001+00:00");
    }

    #[test]
    fn rfc3339_uses_legacy_fraction_widths() {
        for (fraction, canonical) in [
            ("", ""),
            (".1", ".100"),
            (".1234", ".123400"),
            (".1234567", ".123456700"),
        ] {
            let ts = parse_rfc3339_strict(&format!("2001-02-03T04:05:06{fraction}Z")).unwrap();
            assert_eq!(
                format_utc_rfc3339(ts),
                format!("2001-02-03T04:05:06{canonical}+00:00")
            );
        }
    }

    #[test]
    fn strict_rfc3339_requires_an_explicit_offset_and_no_suffix() {
        for input in [
            "2024-02-29T04:00:00",
            "2024-02-29T04:00:00Z[UTC]",
            "2024-02-29T04:00:00+0400",
            "2024-02-29T04:00:00+04",
            "2024-02-29T04:00Z",
            "2024-02-29T04:00:00,123Z",
            "2024-02-29T04:00:00Z ",
        ] {
            assert!(parse_rfc3339_strict(input).is_err(), "{input}");
        }
        let expected = parse_rfc3339_strict("2024-02-29T00:00:00Z").unwrap();
        for input in [
            "2024-02-29t00:00:00z",
            "2024-02-29 04:00:00+04:00",
            "2024-02-28T19:00:00-05:00",
        ] {
            assert_eq!(parse_rfc3339_strict(input).unwrap(), expected, "{input}");
        }
    }

    #[test]
    fn persisted_utc_accepts_legacy_separators_and_offsets() {
        let expected = parse_rfc3339_strict("2024-02-29T00:00:00Z").unwrap();
        for input in [
            "2024-02-29T00:00:00 UTC",
            "2024-02-29 00:00:00 UTC",
            "2024-02-29T04:00:00+0400",
            "2024-02-29 04:00:00 +04:00",
            "2024-02-29 00:00:00z",
            "2024-2-29T0:0:0Z",
        ] {
            assert_eq!(parse_persisted_utc(input).unwrap(), expected, "{input}");
        }
        for input in [
            "2024-02-29 00:00:00",
            "2024-02-29 00:00:00[UTC]",
            "2024-02-29 00:00:00Z[UTC]",
            "2024-02-29 00:00:00+00",
        ] {
            assert!(parse_persisted_utc(input).is_err(), "{input}");
        }
    }

    #[test]
    fn leap_second_retains_legacy_unix_seconds() {
        let ts = parse_rfc3339_strict("2016-12-31T23:59:60.123Z").unwrap();
        assert_eq!(timestamp_floor_seconds(ts), 1_483_228_799);
        assert_eq!(parse_persisted_utc("2017-1-1 3:29:60.123 +0330"), Ok(ts));
        assert_eq!(parse_rfc3339_strict("2016-12-31T23:59:59.123Z"), Ok(ts));
        assert_eq!(
            parse_civil_utc_seconds("2016-12-31T23:59:60", "%Y-%m-%dT%H:%M:%S").unwrap(),
            1_483_228_799
        );
    }

    #[test]
    fn seconds_formats_reject_values_outside_the_timestamp_range() {
        assert_eq!(
            format_utc_z_secs(0).as_deref(),
            Some("1970-01-01T00:00:00Z")
        );
        assert_eq!(
            format_utc_naive_secs(0).as_deref(),
            Some("1970-01-01T00:00:00")
        );
        let negative_year = Offset::UTC
            .to_timestamp(Date::constant(-1, 1, 1).at(0, 0, 0, 0))
            .unwrap();
        assert_eq!(
            format_utc_rfc3339(negative_year),
            "-0001-01-01T00:00:00+00:00"
        );
        assert_eq!(
            format_utc_z_secs(timestamp_floor_seconds(negative_year)).as_deref(),
            Some("-0001-01-01T00:00:00Z")
        );
        assert!(format_utc_z_secs(timestamp_floor_seconds(Timestamp::MIN) - 1).is_none());
        assert!(format_utc_naive_secs(timestamp_floor_seconds(Timestamp::MAX) + 1).is_none());
    }

    #[test]
    fn filename_uses_exactly_nine_fractional_digits() {
        let ts = parse_rfc3339_strict("2001-02-03T04:05:06.001Z").unwrap();
        assert_eq!(
            format_utc_filename_nanos(ts),
            "2001-02-03_04-05-06_001000000_UTC"
        );
        assert_eq!(format_utc_compact(ts), "20010203T040506Z");
    }
}
