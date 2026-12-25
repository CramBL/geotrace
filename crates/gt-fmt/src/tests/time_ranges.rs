use jiff::Timestamp;
use rstest::rstest;

fn dt(s: &str) -> Timestamp {
    s.parse().expect("valid rfc3339")
}

#[test]
fn a_time_range_within_one_day_omits_the_end_date() {
    assert_eq!(
        crate::format_time_range(dt("2024-01-05T12:00:00Z"), dt("2024-01-05T12:30:45Z")),
        "2024-01-05 12:00:00 – 12:30:45"
    );
}

#[test]
fn a_time_range_across_midnight_states_the_end_date() {
    assert_eq!(
        crate::format_time_range(dt("2024-01-05T23:50:00Z"), dt("2024-01-06T00:10:00Z")),
        "2024-01-05 23:50:00 – 2024-01-06 00:10:00"
    );
}

#[rstest]
#[case::whole_second("2025-05-23T11:33:20Z", "2025-05-23 11:33:20 UTC", "11:33:20")]
#[case::milliseconds(
    "2025-05-23T11:33:20.4Z",
    "2025-05-23 11:33:20.400 UTC",
    "11:33:20.400"
)]
#[case::microseconds(
    "2025-05-23T11:33:20.000001Z",
    "2025-05-23 11:33:20.000001 UTC",
    "11:33:20.000001"
)]
#[case::nanoseconds(
    "2025-05-23T11:33:20.000000021Z",
    "2025-05-23 11:33:20.000000021 UTC",
    "11:33:20.000000021"
)]
#[case::pre_epoch_milliseconds(
    "1969-12-31T23:59:59.875Z",
    "1969-12-31 23:59:59.875 UTC",
    "23:59:59.875"
)]
fn format_utc_subsecond_uses_three_six_or_nine_fractional_digits(
    #[case] raw: &str,
    #[case] expected: &str,
    #[case] expected_time: &str,
) {
    let instant = dt(raw);
    assert_eq!(crate::format_utc_subsecond(instant), expected);
    assert_eq!(
        instant
            .strftime(crate::utc_time_subsecond_format(instant))
            .to_string(),
        expected_time
    );
}
