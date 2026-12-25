use geotrace_sdk::jiff::tz::Offset;
use geotrace_sdk::{Angle, Error, SignedDuration, Timestamp, Velocity, jiff};
use proptest::prelude::*;
use rstest::rstest;

#[test]
fn signed_arc_crosses_the_compass_wraparound() {
    let arc = |from: f64, to: f64| Angle::degrees(from).signed_arc_to(Angle::degrees(to));
    assert_eq!(arc(359.0, 1.0).as_degrees(), 2.0);
    assert_eq!(arc(1.0, 359.0).as_degrees(), -2.0);
    assert_eq!(
        arc(0.0, 180.0).as_degrees(),
        -180.0,
        "the tie lands at -180"
    );
    assert_eq!(arc(90.0, 45.0).as_degrees(), -45.0);
    assert_eq!(arc(45.0, 45.0).as_degrees(), 0.0);
}

proptest! {
    /// The arc always lands in [-180, 180) and, applied to the start,
    /// reproduces the target heading (mod 360).
    #[test]
    fn signed_arc_stays_in_range_and_recomposes(from in -720.0_f64..720.0, to in -720.0_f64..720.0) {
        let arc = Angle::degrees(from).signed_arc_to(Angle::degrees(to)).as_degrees();
        prop_assert!((-180.0..180.0).contains(&arc));
        let recomposed = (from + arc).rem_euclid(360.0);
        prop_assert!((recomposed - to.rem_euclid(360.0)).abs() < 1e-9);
    }
}

#[rstest]
#[case(Timestamp::try_from_unix_seconds(1_700_000_000), 1_700_000_000_000_000)]
#[case(
    Timestamp::try_from_unix_millis(1_700_000_000_123),
    1_700_000_000_123_000
)]
#[case(
    Timestamp::try_from_unix_micros(1_700_000_000_123_456),
    1_700_000_000_123_456
)]
#[case(
    Timestamp::try_from_unix_nanos(1_700_000_000_123_456_789),
    1_700_000_000_123_456
)]
#[case(Timestamp::try_from_unix_seconds(-1), -1_000_000)]
#[case(Timestamp::try_from_unix_millis(-1), -1_000)]
#[case(Timestamp::try_from_unix_micros(-1), -1)]
#[case(Timestamp::try_from_unix_nanos(-1_000), -1)]
fn a_unit_constructor_converts_a_count_to_its_microseconds(
    #[case] converted: Result<Timestamp, Error>,
    #[case] expected_micros: i64,
) {
    let timestamp = converted.expect("the count is inside the range a UTC timestamp covers");
    assert_eq!(
        jiff::Timestamp::from(timestamp).as_microsecond(),
        expected_micros
    );
}

#[rstest]
#[case(
    Timestamp::try_from_unix_seconds(i64::MAX),
    "9223372036854775807 seconds since the Unix epoch is past the range a UTC timestamp covers"
)]
#[case(
    Timestamp::try_from_unix_millis(i64::MAX),
    "9223372036854775807 milliseconds since the Unix epoch is past the range a UTC timestamp covers"
)]
#[case(
    Timestamp::try_from_unix_micros(i64::MAX),
    "9223372036854775807 microseconds since the Unix epoch is past the range a UTC timestamp covers"
)]
fn a_unit_constructor_reports_a_count_past_the_range_with_its_unit(
    #[case] converted: Result<Timestamp, Error>,
    #[case] expected_message: &str,
) {
    let error = converted.expect_err("the count is past the range a UTC timestamp covers");
    assert_eq!(error.to_string(), expected_message);
}

#[test]
fn try_from_unix_nanos_truncates_towards_zero() {
    let unix_micros_from_nanos = |nanos| {
        let timestamp = Timestamp::try_from_unix_nanos(nanos).expect("well inside the range");
        jiff::Timestamp::from(timestamp).as_microsecond()
    };
    assert_eq!(unix_micros_from_nanos(999), 0);
    assert_eq!(unix_micros_from_nanos(-999), 0);
}

#[test]
fn try_from_unix_nanos_converts_the_largest_i64_count() {
    let timestamp = Timestamp::try_from_unix_nanos(i64::MAX).expect("2262 is inside the range");
    assert_eq!(
        jiff::Timestamp::from(timestamp).as_microsecond(),
        9_223_372_036_854_775
    );
}

#[rstest]
#[case::utc("2026-02-01T15:00:00Z", 1_769_958_000_000_000)]
#[case::over_nine_fractional_digits("2026-02-01T15:00:00.1234567890-05:30", 1_769_977_800_123_456)]
#[case::pre_epoch_fraction("1969-12-31T23:59:59.123456Z", -876_544)]
#[case::leap_second("2024-06-01T12:00:60Z", 1_717_243_260_000_000)]
fn try_from_iso8601_parses_to_expected_microseconds(
    #[case] input: &str,
    #[case] expected_micros: i64,
) {
    let timestamp = Timestamp::try_from_iso8601(input).expect("valid ISO 8601 timestamp");
    assert_eq!(
        jiff::Timestamp::from(timestamp).as_microsecond(),
        expected_micros
    );
}

#[rstest]
#[case::empty("")]
#[case::missing_timezone("2026-02-01T15:00:00")]
#[case::garbage_after_long_fraction("2026-02-01T15:00:00.1234567890xZ")]
#[case::leap_second_past_max("9999-12-31T23:59:60Z")]
fn try_from_iso8601_rejects_invalid_strings(#[case] input: &str) {
    let error = Timestamp::try_from_iso8601(input).expect_err("invalid ISO 8601 timestamp");
    assert!(matches!(error, Error::ParseError { .. }), "got {error:?}");
}

proptest! {
    #[test]
    fn try_from_iso8601_never_panics_on_arbitrary_strings(input in ".*") {
        Timestamp::try_from_iso8601(input).ok();
    }

    #[test]
    fn try_from_iso8601_truncates_extra_fractional_digits_and_advances_leap_seconds(
        base_minute in -1_000_000_000_i64..4_000_000_000_i64,
        second in prop_oneof![4 => 0_i64..60_i64, 1 => Just(60_i64)],
        sep in prop_oneof![Just('T'), Just('t'), Just(' ')],
        frac_sep in prop_oneof![Just('.'), Just(',')],
        frac_digits in "[0-9]{0,20}",
        offset_minutes in prop_oneof![1 => Just(None), 3 => (-720_i32..=720_i32).prop_map(Some)],
    ) {
        let base_ts = jiff::Timestamp::from_second(base_minute * 60)
            .expect("base minute inside jiff Timestamp range");
        let offset = match offset_minutes {
            Some(mins) => Offset::from_seconds(mins * 60).expect("offset inside +/-12h"),
            None => Offset::UTC,
        };
        let civil = offset.to_datetime(base_ts);
        let tz = match offset_minutes {
            None => String::from("Z"),
            Some(mins) => {
                let sign = if mins < 0 { '-' } else { '+' };
                let abs_mins = mins.unsigned_abs();
                format!("{sign}{:02}:{:02}", abs_mins / 60, abs_mins % 60)
            }
        };
        let frac_part = if frac_digits.is_empty() {
            String::new()
        } else {
            format!("{frac_sep}{frac_digits}")
        };
        let input = format!(
            "{:04}-{:02}-{:02}{sep}{:02}:{:02}:{second:02}{frac_part}{tz}",
            civil.year(),
            civil.month(),
            civil.day(),
            civil.hour(),
            civil.minute(),
        );
        let kept = frac_digits.get(..frac_digits.len().min(9)).unwrap_or("");
        let expected_nanos = format!("{kept:0<9}")
            .parse::<i32>()
            .expect("nine decimal digits fit in i32");
        let expected = base_ts + SignedDuration::new(second, expected_nanos);

        let parsed = Timestamp::try_from_iso8601(&input)
            .map(jiff::Timestamp::from)
            .expect("generated ISO 8601 timestamp must parse");
        prop_assert_eq!(parsed, expected);
    }
}

#[test]
fn try_from_knots_str_parses_a_speed_in_knots() {
    assert_eq!(
        Velocity::try_from_knots_str("13").ok(),
        Some(Velocity::knot(13.0))
    );
}

#[test]
fn try_from_knots_str_reports_a_string_that_is_no_number_with_the_knots_unit() {
    let error = Velocity::try_from_knots_str("fast").expect_err("\"fast\" is no number");
    assert_eq!(
        error.to_string(),
        "failed to parse Velocity (knots) from \"fast\": invalid float literal"
    );
}
