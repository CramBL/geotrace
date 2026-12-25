use jiff::SignedDuration;
use rstest::rstest;

use crate::MINUS_SIGN;

#[rstest]
#[case::zero(SignedDuration::ZERO, "0s")]
#[case::one_millisecond(SignedDuration::from_millis(1), "0.1s")]
#[case::a_third_of_a_second(SignedDuration::from_millis(333), "0.4s")]
#[case::just_under_a_second(SignedDuration::from_millis(999), "0.9s")]
#[case::exactly_one_second(SignedDuration::from_millis(1_000), "1s")]
#[case::negative_under_a_second(SignedDuration::from_millis(-500), "0s")]
#[case::seconds_below_two_minutes(SignedDuration::from_secs(45), "45s")]
#[case::minutes_and_seconds(SignedDuration::from_mins(1) + SignedDuration::from_secs(30), "1m30s")]
#[case::just_under_two_minutes(SignedDuration::from_mins(1) + SignedDuration::from_secs(59), "1m59s")]
#[case::exactly_two_minutes(SignedDuration::from_mins(2), "2m")]
#[case::minutes_alone(SignedDuration::from_mins(20), "20m")]
#[case::hours_and_minutes(
    SignedDuration::from_hours(1) + SignedDuration::from_mins(28) + SignedDuration::from_secs(15),
    "1h28m"
)]
#[case::hours_alone(SignedDuration::from_hours(2), "2h")]
#[case::three_hours_drop_the_minutes(
    SignedDuration::from_hours(3) + SignedDuration::from_mins(45) + SignedDuration::from_secs(10),
    "3h"
)]
#[case::just_under_two_days(SignedDuration::from_hours(47), "47h")]
#[case::exactly_two_days(SignedDuration::from_hours(48), "2d")]
#[case::days_and_hours(SignedDuration::from_hours(53), "2d5h")]
#[case::nearly_five_days(SignedDuration::from_hours(119), "4d23h")]
fn the_terse_reading_keeps_every_scale(#[case] duration: SignedDuration, #[case] expected: &str) {
    assert_eq!(crate::format_human_terse_duration(duration), expected);
}

#[rstest]
#[case::zero(SignedDuration::ZERO, "0s")]
#[case::one_microsecond(SignedDuration::from_micros(1), "1µs")]
#[case::sub_millisecond(SignedDuration::from_micros(900), "900µs")]
#[case::whole_milliseconds(SignedDuration::from_millis(4), "4ms")]
#[case::milliseconds_with_a_fraction(SignedDuration::from_micros(4_500), "4.5ms")]
#[case::milliseconds_to_the_microsecond(SignedDuration::from_micros(250_125), "250.125ms")]
#[case::just_under_a_second(SignedDuration::from_micros(999_999), "999.999ms")]
#[case::whole_seconds(SignedDuration::from_secs(4), "4s")]
#[case::seconds_with_a_fraction(SignedDuration::from_millis(1_500), "1.5s")]
#[case::seconds_cut_at_milliseconds(SignedDuration::from_micros(1_500_400), "1.5s")]
#[case::just_under_a_minute(SignedDuration::from_micros(59_999_999), "59.999s")]
#[case::a_minute(SignedDuration::from_secs(60), "1m")]
#[case::past_a_minute(SignedDuration::from_secs(90), "1m30s")]
#[case::negative_microseconds(SignedDuration::from_micros(-900), &format!("{MINUS_SIGN}900µs"))]
#[case::negative_past_a_minute(SignedDuration::from_secs(-90), &format!("{MINUS_SIGN}1m30s"))]
#[case::outside_i64_microseconds(SignedDuration::from_secs(i64::MAX / 1_000), "106751991167d7h")]
#[case::maximum(SignedDuration::MAX, "106751991167300d15h")]
#[case::minimum(SignedDuration::MIN, &format!("{MINUS_SIGN}106751991167300d15h"))]
fn the_microsecond_reading_keeps_every_scale(
    #[case] duration: SignedDuration,
    #[case] expected: &str,
) {
    assert_eq!(
        crate::format_human_terse_duration_with_microseconds(duration),
        expected
    );
}

#[rstest]
#[case::milliseconds(250, "+250ms")]
#[case::negative_milliseconds(-50, &format!("{MINUS_SIGN}50ms"))]
#[case::just_under_two_seconds(1_999, "+1999ms")]
#[case::exactly_two_seconds(2_000, "+2s")]
#[case::one_decimal_place(2_100, "+2.1s")]
#[case::two_decimal_places(2_140, "+2.14s")]
#[case::seconds_with_a_fraction(9_230, "+9.23s")]
#[case::negative_two_decimal_places(-2_140, &format!("{MINUS_SIGN}2.14s"))]
#[case::just_under_a_minute(59_990, "+59.99s")]
#[case::a_minute(60_000, "+1m")]
#[case::minutes_and_seconds(69_000, "+1m9s")]
#[case::hours_minutes_and_seconds(3_661_000, "+1h1m1s")]
fn the_signed_delta_reading_keeps_every_scale(#[case] delta_ms: i64, #[case] expected: &str) {
    assert_eq!(crate::format_signed_delta(delta_ms), expected);
}
