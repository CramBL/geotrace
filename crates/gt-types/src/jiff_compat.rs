use chrono::{DateTime, Duration, Utc};
use jiff::{SignedDuration, Timestamp};

pub fn chrono_timestamp(timestamp: Timestamp) -> DateTime<Utc> {
    let nanos = timestamp.subsec_nanosecond();
    let (seconds, subsec_nanos) = if nanos < 0 {
        (
            timestamp.as_second() - 1,
            (nanos + NANOS_PER_SECOND).cast_unsigned(),
        )
    } else {
        (timestamp.as_second(), nanos.cast_unsigned())
    };
    DateTime::from_timestamp(seconds, subsec_nanos).unwrap_or(DateTime::UNIX_EPOCH)
}

pub fn try_jiff_timestamp(timestamp: DateTime<Utc>) -> Option<Timestamp> {
    Timestamp::new(
        timestamp.timestamp(),
        timestamp
            .timestamp_subsec_nanos()
            .min((NANOS_PER_SECOND - 1).cast_unsigned())
            .cast_signed(),
    )
    .ok()
}

pub fn jiff_timestamp(timestamp: DateTime<Utc>) -> Timestamp {
    try_jiff_timestamp(timestamp).unwrap_or_else(|| {
        if timestamp.timestamp() < 0 {
            Timestamp::MIN
        } else {
            Timestamp::MAX
        }
    })
}

pub fn chrono_duration(duration: SignedDuration) -> Duration {
    let nanos = duration.subsec_nanos();
    let converted = if nanos < 0 {
        duration
            .as_secs()
            .checked_sub(1)
            .and_then(|secs| Duration::new(secs, (nanos + NANOS_PER_SECOND).cast_unsigned()))
    } else {
        Duration::new(duration.as_secs(), nanos.cast_unsigned())
    };
    converted.unwrap_or(if duration.is_negative() {
        Duration::MIN
    } else {
        Duration::MAX
    })
}

pub fn jiff_duration(duration: Duration) -> SignedDuration {
    SignedDuration::new(duration.num_seconds(), duration.subsec_nanos())
}

pub fn floored_unix_second(timestamp: Timestamp) -> i64 {
    timestamp.as_second() - i64::from(timestamp.subsec_nanosecond() < 0)
}

const NANOS_PER_SECOND: i32 = 1_000_000_000;

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::before_epoch_with_subseconds("1969-12-31T23:59:59.5Z".parse().unwrap())]
    #[case::unix_epoch(Timestamp::UNIX_EPOCH)]
    #[case::after_epoch_with_subseconds("2024-05-10T18:30:00.25Z".parse().unwrap())]
    fn timestamps_survive_the_round_trip_through_chrono(#[case] original: Timestamp) {
        let converted = chrono_timestamp(original);
        assert_eq!(try_jiff_timestamp(converted), Some(original));
        assert_eq!(jiff_timestamp(converted), original);
    }

    #[rstest]
    #[case::before_min(Utc.with_ymd_and_hms(-10_000, 1, 1, 0, 0, 0).single().unwrap(), Timestamp::MIN)]
    #[case::after_max(Utc.with_ymd_and_hms(10_000, 1, 1, 0, 0, 0).single().unwrap(), Timestamp::MAX)]
    fn out_of_range_chrono_timestamps_clamp_to_jiff_bounds(
        #[case] input: DateTime<Utc>,
        #[case] expected: Timestamp,
    ) {
        assert_eq!(try_jiff_timestamp(input), None);
        assert_eq!(jiff_timestamp(input), expected);
    }

    #[rstest]
    #[case::negative_subsecond(SignedDuration::new(-1, -500_000_000))]
    #[case::negative_fractional_only(SignedDuration::from_millis(-500))]
    #[case::zero(SignedDuration::ZERO)]
    #[case::positive_subsecond(SignedDuration::new(1, 500_000_000))]
    fn durations_survive_the_round_trip_through_chrono(#[case] original: SignedDuration) {
        assert_eq!(jiff_duration(chrono_duration(original)), original);
    }

    #[rstest]
    #[case::minimum(SignedDuration::MIN, Duration::MIN)]
    #[case::maximum(SignedDuration::MAX, Duration::MAX)]
    fn out_of_range_jiff_durations_clamp_to_chrono_bounds(
        #[case] input: SignedDuration,
        #[case] expected: Duration,
    ) {
        assert_eq!(chrono_duration(input), expected);
    }

    #[rstest]
    #[case::pre_epoch_fractional("1969-12-31T23:59:59.5Z".parse().unwrap(), -1)]
    #[case::pre_epoch_whole("1969-12-31T23:59:59Z".parse().unwrap(), -1)]
    #[case::unix_epoch(Timestamp::UNIX_EPOCH, 0)]
    #[case::post_epoch_fractional("1970-01-01T00:00:00.5Z".parse().unwrap(), 0)]
    fn floored_unix_second_floors_pre_epoch_subseconds(
        #[case] input: Timestamp,
        #[case] expected: i64,
    ) {
        assert_eq!(floored_unix_second(input), expected);
    }
}
