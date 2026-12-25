#[cfg(feature = "schema")]
use std::borrow::Cow;
use std::fmt;
use std::ops::RangeInclusive;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::Offset;
#[cfg(feature = "schema")]
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::{self, Error as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

#[derive(Debug, Error)]
pub(crate) enum ParseError {
    #[error("Expected an RFC 3339 date as YYYY-MM-DD")]
    DateFormat,
    #[error(transparent)]
    Jiff(#[from] jiff::Error),
    #[error("Expected an RFC 3339 timestamp")]
    TimestampFormat,
}

#[cfg(feature = "schema")]
pub(crate) struct DateSchema;

#[cfg(feature = "schema")]
impl JsonSchema for DateSchema {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("Date")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed("jiff::civil::Date")
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "type": "string",
            "format": "date"
        })
    }
}

#[cfg(feature = "schema")]
pub(crate) struct TimestampSchema;

#[cfg(feature = "schema")]
impl JsonSchema for TimestampSchema {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("Timestamp")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed("jiff::Timestamp")
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "type": "string",
            "format": "date-time"
        })
    }
}

pub(crate) fn rfc3339_bound(time: Timestamp) -> Option<Timestamp> {
    RFC3339_YEARS
        .contains(&Offset::UTC.to_datetime(time).year())
        .then_some(time)
}

pub(crate) fn parse_date(raw: &str) -> Result<Date, ParseError> {
    let Ok([y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1]) = <[u8; 10]>::try_from(raw.as_bytes())
    else {
        return Err(ParseError::DateFormat);
    };
    if ![y0, y1, y2, y3, m0, m1, d0, d1]
        .into_iter()
        .all(|byte| byte.is_ascii_digit())
    {
        return Err(ParseError::DateFormat);
    }
    Ok(raw.parse()?)
}

pub(crate) fn parse_timestamp(raw: &str) -> Result<Timestamp, ParseError> {
    let Some((
        &[
            y0,
            y1,
            y2,
            y3,
            b'-',
            m0,
            m1,
            b'-',
            d0,
            d1,
            b'T' | b't' | b' ',
            h0,
            h1,
            b':',
            mi0,
            mi1,
            b':',
            s0,
            s1,
        ],
        rest,
    )) = raw.as_bytes().split_first_chunk::<19>()
    else {
        return Err(ParseError::TimestampFormat);
    };
    if ![y0, y1, y2, y3, m0, m1, d0, d1, h0, h1, mi0, mi1, s0, s1]
        .into_iter()
        .all(|byte| byte.is_ascii_digit())
    {
        return Err(ParseError::TimestampFormat);
    }
    let offset = match rest.split_first() {
        Some((b'.', after_dot)) => {
            let digits = after_dot
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if !(1..=MAX_FRACTIONAL_DIGITS).contains(&digits) {
                return Err(ParseError::TimestampFormat);
            }
            after_dot.get(digits..).ok_or(ParseError::TimestampFormat)?
        }
        _ => rest,
    };
    if !self::is_rfc3339_offset(offset) {
        return Err(ParseError::TimestampFormat);
    }
    let timestamp: Timestamp = raw.parse()?;
    self::rfc3339_bound(timestamp).ok_or(ParseError::TimestampFormat)
}

pub(crate) fn serialize<S: Serializer>(
    timestamp: &Timestamp,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    Rfc3339Timestamp(*timestamp).serialize(serializer)
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Timestamp, D::Error> {
    deserializer.deserialize_str(TimestampVisitor)
}

#[expect(
    clippy::ref_option,
    reason = "serde serialize_with passes a reference to the Option field"
)]
pub(crate) fn serialize_option<S: Serializer>(
    timestamp: &Option<Timestamp>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    timestamp.map(Rfc3339Timestamp).serialize(serializer)
}

pub(crate) fn deserialize_option<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Timestamp>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|raw| self::parse_timestamp(&raw).map_err(D::Error::custom))
        .transpose()
}

pub(crate) fn deserialize_option_date<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Date>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|raw| self::parse_date(&raw).map_err(D::Error::custom))
        .transpose()
}

struct Rfc3339Timestamp(Timestamp);

impl Serialize for Rfc3339Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let precision = self::fractional_precision(self.0);
        serializer.collect_str(&format_args!("{:.precision$}", self.0))
    }
}

struct TimestampVisitor;

impl de::Visitor<'_> for TimestampVisitor {
    type Value = Timestamp;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an RFC 3339 timestamp string")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        self::parse_timestamp(value).map_err(E::custom)
    }
}

fn fractional_precision(timestamp: Timestamp) -> usize {
    let nanos = timestamp.subsec_nanosecond();
    if nanos == 0 {
        0
    } else if nanos % NANOS_PER_MILLISECOND == 0 {
        MILLISECOND_DIGITS
    } else if nanos % NANOS_PER_MICROSECOND == 0 {
        MICROSECOND_DIGITS
    } else {
        MAX_FRACTIONAL_DIGITS
    }
}

fn is_rfc3339_offset(bytes: &[u8]) -> bool {
    match bytes {
        [b'Z' | b'z'] => true,
        [b'+' | b'-', h0, h1, b':', m0, m1]
            if [*h0, *h1, *m0, *m1]
                .into_iter()
                .all(|byte| byte.is_ascii_digit()) =>
        {
            let hour = (h0 - b'0') * 10 + (h1 - b'0');
            let minute = (m0 - b'0') * 10 + (m1 - b'0');
            hour <= MAX_OFFSET_HOUR && minute <= MAX_OFFSET_MINUTE
        }
        _ => false,
    }
}

const NANOS_PER_MILLISECOND: i32 = 1_000_000;
const NANOS_PER_MICROSECOND: i32 = 1_000;
const MILLISECOND_DIGITS: usize = 3;
const MICROSECOND_DIGITS: usize = 6;
pub(crate) const MAX_FRACTIONAL_DIGITS: usize = 9;
const MAX_OFFSET_HOUR: u8 = 23;
const MAX_OFFSET_MINUTE: u8 = 59;
const RFC3339_YEARS: RangeInclusive<i16> = 0..=9_999;

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use jiff::civil::Date;
    use jiff::tz::Offset;
    use proptest::{arbitrary, prop_assert_eq, proptest};
    use rstest::rstest;
    #[cfg(feature = "schema")]
    use serde_json::Value;
    use serde_json::json;

    use super::Rfc3339Timestamp;
    #[cfg(feature = "schema")]
    use crate::history::HistoryDates;
    #[cfg(feature = "schema")]
    use crate::protocol::{DataSpaceTarget, PingTarget};
    #[cfg(feature = "schema")]
    use crate::session_view::TimeFilterChange;

    #[rstest]
    #[case::whole_second(Timestamp::UNIX_EPOCH, "1970-01-01T00:00:00Z")]
    #[case::milliseconds(Timestamp::new(0, 250_000_000).unwrap(), "1970-01-01T00:00:00.250Z")]
    #[case::microseconds(Timestamp::new(0, 1_000).unwrap(), "1970-01-01T00:00:00.000001Z")]
    #[case::nanoseconds(Timestamp::new(0, 21).unwrap(), "1970-01-01T00:00:00.000000021Z")]
    #[case::pre_epoch_milliseconds(
        Timestamp::new(0, -125_000_000).unwrap(),
        "1969-12-31T23:59:59.875Z"
    )]
    fn timestamps_serialize_with_three_six_or_nine_fractional_digits(
        #[case] timestamp: Timestamp,
        #[case] expected: &str,
    ) {
        assert_eq!(
            serde_json::to_value(Rfc3339Timestamp(timestamp)).unwrap(),
            json!(expected)
        );
    }

    #[rstest]
    #[case::utc_z("2026-02-01T14:00:00Z")]
    #[case::lowercase_separators("2026-02-01t14:00:00z")]
    #[case::space_separator_and_offset("2026-02-01 14:00:00+02:30")]
    #[case::nanosecond_fraction("2026-02-01T14:00:00.123456789Z")]
    fn strict_timestamp_parser_accepts_rfc3339_inputs(#[case] raw: &str) {
        assert_eq!(super::parse_timestamp(raw).unwrap(), raw.parse().unwrap());
    }

    #[rstest]
    #[case::ixdtf_utc_annotation("2026-02-01T14:00:00Z[UTC]")]
    #[case::ixdtf_iana_annotation("2026-02-01T14:00:00+00:00[America/New_York]")]
    #[case::omitted_seconds("2026-02-01T14:00Z")]
    #[case::basic_iso_format("20260201T140000Z")]
    #[case::comma_fraction("2026-02-01T14:00:00,5Z")]
    #[case::empty_fraction("2026-02-01T14:00:00.Z")]
    #[case::ten_fractional_digits("2026-02-01T14:00:00.1234567891Z")]
    #[case::short_offset("2026-02-01T14:00:00+00")]
    #[case::sub_minute_offset("2026-02-01T14:00:00+00:00:00")]
    #[case::offset_hour_out_of_range("2026-02-01T14:00:00+24:00")]
    #[case::missing_offset("2026-02-01T14:00:00")]
    #[case::invalid_calendar_day("2026-02-29T14:00:00Z")]
    #[case::positive_offset_before_year_zero("0000-01-01T00:00:00+01:00")]
    fn strict_timestamp_parser_rejects_non_rfc3339_inputs(#[case] raw: &str) {
        super::parse_timestamp(raw).unwrap_err();
    }

    #[rstest]
    #[case::datetime("2025-02-02T00:00:00")]
    #[case::ixdtf_calendar_annotation("2025-02-02[u-ca=iso8601]")]
    #[case::basic_iso_format("20250202")]
    #[case::invalid_calendar_day("2025-02-29")]
    fn strict_date_parser_rejects_non_rfc3339_dates(#[case] raw: &str) {
        super::parse_date(raw).unwrap_err();
    }

    proptest! {
        #[test]
        fn arbitrary_strings_never_panic_and_parsed_values_round_trip(
            raw in arbitrary::any::<String>(),
        ) {
            if let Ok(timestamp) = super::parse_timestamp(&raw) {
                let encoded = serde_json::to_value(Rfc3339Timestamp(timestamp)).unwrap();
                let text = encoded.as_str().unwrap();
                prop_assert_eq!(super::parse_timestamp(text).unwrap(), timestamp);
            }
            if let Ok(date) = super::parse_date(&raw) {
                let encoded = serde_json::to_value(date).unwrap();
                let text = encoded.as_str().unwrap();
                prop_assert_eq!(super::parse_date(text).unwrap(), date);
            }
        }

        #[test]
        fn rfc3339_timestamps_round_trip_through_wire_encoding(
            second in Offset::UTC
                .to_timestamp(Date::constant(0, 1, 1).at(0, 0, 0, 0))
                .unwrap()
                .as_second()..=Timestamp::MAX.as_second(),
            nanos in 0i32..1_000_000_000,
        ) {
            let timestamp = Timestamp::new(second, nanos).unwrap();
            let encoded = serde_json::to_value(Rfc3339Timestamp(timestamp)).unwrap();
            let text = encoded.as_str().unwrap();
            prop_assert_eq!(super::parse_timestamp(text).unwrap(), timestamp);
        }

        #[test]
        fn rfc3339_dates_round_trip_through_wire_encoding(
            year in 0i16..=9_999,
            month in 1i8..=12,
            day in 1i8..=31,
        ) {
            let max_day = Date::new(year, month, 1).unwrap().days_in_month();
            let date = Date::new(year, month, day.min(max_day)).unwrap();
            let encoded = serde_json::to_value(date).unwrap();
            let text = encoded.as_str().unwrap();
            prop_assert_eq!(super::parse_date(text).unwrap(), date);
        }
    }

    #[cfg(feature = "schema")]
    #[test]
    fn json_schemas_emit_rfc3339_string_formats_inline() {
        let ping = serde_json::to_value(schemars::schema_for!(PingTarget)).unwrap();
        let plot_time = ping
            .pointer("/oneOf")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .find(|variant| variant.pointer("/properties/kind/const") == Some(&json!("plot_time")))
            .unwrap();
        assert_eq!(
            plot_time.pointer("/properties/time"),
            Some(&json!({"type": "string", "format": "date-time"}))
        );

        let data_space = serde_json::to_value(schemars::schema_for!(DataSpaceTarget)).unwrap();
        assert_eq!(
            data_space.pointer("/properties/time/type"),
            Some(&json!(["string", "null"]))
        );
        assert_eq!(
            data_space.pointer("/properties/time/format"),
            Some(&json!("date-time"))
        );

        let time_filter = serde_json::to_value(schemars::schema_for!(TimeFilterChange)).unwrap();
        let set_variant = time_filter
            .pointer("/oneOf")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .find(|variant| variant.pointer("/properties/action/const") == Some(&json!("set")))
            .unwrap();
        assert_eq!(
            set_variant.pointer("/properties/start/type"),
            Some(&json!(["string", "null"]))
        );
        assert_eq!(
            set_variant.pointer("/properties/start/format"),
            Some(&json!("date-time"))
        );

        let dates = serde_json::to_value(schemars::schema_for!(HistoryDates)).unwrap();
        assert_eq!(
            dates.pointer("/properties/from/type"),
            Some(&json!(["string", "null"]))
        );
        assert_eq!(
            dates.pointer("/properties/from/format"),
            Some(&json!("date"))
        );
        assert!(dates.get("$defs").is_none());
    }
}
