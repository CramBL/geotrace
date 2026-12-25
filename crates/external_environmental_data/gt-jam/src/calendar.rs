//! Which UTC days are worth requesting.
//!
//! Only two facts are knowable without a request: nothing exists before
//! [`COVERAGE_START`], and nothing exists for a day that has not happened.
//! Everything else is [`DayOutlook::Fetchable`], including days too recent
//! to be published - the lag runs one to three days and is unannounced, so
//! gating on it would hide days the host does serve.
//!
//! [`awaiting_publication`] only shapes how a 404 is worded.

use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{Span, Timestamp};

/// What the calendar alone says about a day, before any request is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::Display, strum::EnumIter)]
#[strum(serialize_all = "snake_case")]
pub enum DayOutlook {
    /// Earlier than [`COVERAGE_START`].
    BeforeCoverage,
    /// Inside the coverage window and not in the future. Worth requesting,
    /// even if it turns out to be unpublished or a gap.
    Fetchable,
    /// Later than the current UTC day.
    InFuture,
}

/// The calendar's verdict on `day`.
pub fn day_outlook(day: Date, today_utc: Date) -> DayOutlook {
    if day < COVERAGE_START {
        DayOutlook::BeforeCoverage
    } else if day > today_utc {
        DayOutlook::InFuture
    } else {
        DayOutlook::Fetchable
    }
}

/// Whether `day` is recent enough that the host is not expected to have
/// published it yet.
///
/// Distinguishes a pending day from a gap in the record when a dataset is
/// missing. Never determines whether to request one.
pub fn awaiting_publication(day: Date, today_utc: Date) -> bool {
    match today_utc.checked_sub(Span::new().days(TYPICAL_PUBLICATION_LAG_DAYS)) {
        Ok(newest_expected) => day > newest_expected,
        // Only reachable within three days of `Date::MIN`.
        Err(_) => true,
    }
}

/// The UTC days `start..=end` touches, oldest first.
///
/// [`None`] when the span covers more than [`MAX_DAYS_PER_TRACK`], or when
/// `end` precedes `start`.
pub fn days_spanned(start: Timestamp, end: Timestamp) -> Option<Vec<Date>> {
    if end < start {
        return None;
    }
    let mut day = Offset::UTC.to_datetime(start).date();
    let last = Offset::UTC.to_datetime(end).date();
    let mut days = Vec::new();
    loop {
        if days.len() >= MAX_DAYS_PER_TRACK {
            return None;
        }
        days.push(day);
        if day == last {
            return Some(days);
        }
        let Ok(next) = day.tomorrow() else {
            return Some(days);
        };
        day = next;
    }
}

/// Every [`DayOutlook::Fetchable`] day in `from..=to`, oldest first.
pub fn fetchable_days(from: Date, to: Date, today_utc: Date) -> Vec<Date> {
    let mut days = Vec::new();
    // The lower bound keeps a range starting in the year 1 out of the walk.
    let mut day = from.max(COVERAGE_START);
    while day <= to {
        if day_outlook(day, today_utc) == DayOutlook::Fetchable {
            days.push(day);
        }
        let Ok(next) = day.tomorrow() else {
            break;
        };
        day = next;
    }
    days
}

/// The current UTC day. Datasets are UTC-day granular, so a local date is
/// never the right input.
pub fn today_utc() -> Date {
    Offset::UTC.to_datetime(Timestamp::now()).date()
}

/// First UTC day the host published a dataset for.
///
/// Probed, not taken from the publisher's prose, which states February 2022
/// without a day: on 2026-07-31 every day from 2022-01-31 through
/// 2022-02-13 returned 404, and 2022-02-14 returned 200.
pub const COVERAGE_START: Date = Date::constant(2022, 2, 14);

/// How far behind the current day the host typically runs, in days. Observed
/// at one to three days. The largest is used so a 404 inside the window is
/// worded as not published yet.
pub const TYPICAL_PUBLICATION_LAG_DAYS: i64 = 3;

/// Most UTC days one recording is allowed to pull in.
///
/// A track spanning longer than this is left to an explicit backfill: a
/// recording should not silently turn into hundreds of requests.
pub const MAX_DAYS_PER_TRACK: usize = 7;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use rstest::rstest;
    use strum::IntoEnumIterator;

    use super::*;

    fn utc_instant(date: Date, hour: i8) -> Timestamp {
        Offset::UTC
            .to_timestamp(date.at(hour, 0, 0, 0))
            .expect("a UTC instant")
    }

    #[test]
    fn coverage_start_is_the_first_published_day() {
        assert_eq!(COVERAGE_START, Date::constant(2022, 2, 14));
    }

    #[rstest]
    #[case::the_day_before_coverage(Date::constant(2022, 2, 13), DayOutlook::BeforeCoverage)]
    #[case::long_before_coverage(Date::constant(2019, 6, 4), DayOutlook::BeforeCoverage)]
    #[case::the_first_covered_day(Date::constant(2022, 2, 14), DayOutlook::Fetchable)]
    #[case::a_settled_past_day(Date::constant(2026, 7, 20), DayOutlook::Fetchable)]
    // Inside the publication lag: still requested, the host determines the
    // outcome.
    #[case::yesterday(Date::constant(2026, 7, 28), DayOutlook::Fetchable)]
    #[case::today(Date::constant(2026, 7, 29), DayOutlook::Fetchable)]
    #[case::tomorrow(Date::constant(2026, 7, 30), DayOutlook::InFuture)]
    fn day_outlook_covers_every_calendar_boundary(#[case] day: Date, #[case] expected: DayOutlook) {
        assert_eq!(day_outlook(day, Date::constant(2026, 7, 29)), expected);
    }

    /// A variant cannot be added without a day that reaches it.
    #[test]
    fn every_outlook_is_reachable() {
        let today = Date::constant(2026, 7, 29);
        let reached: HashSet<DayOutlook> = [
            day_outlook(Date::constant(2021, 1, 1), today),
            day_outlook(today, today),
            day_outlook(Date::constant(2030, 1, 1), today),
        ]
        .into_iter()
        .collect();
        let declared: HashSet<DayOutlook> = DayOutlook::iter().collect();
        assert_eq!(reached, declared);
    }

    #[rstest]
    #[case::within_one_day(
        utc_instant(Date::constant(2026, 7, 20), 8),
        utc_instant(Date::constant(2026, 7, 20), 17),
        Some(vec![Date::constant(2026, 7, 20)])
    )]
    #[case::across_midnight(
        utc_instant(Date::constant(2026, 7, 20), 23),
        utc_instant(Date::constant(2026, 7, 21), 1),
        Some(vec![Date::constant(2026, 7, 20), Date::constant(2026, 7, 21)])
    )]
    #[case::exactly_the_limit(
        utc_instant(Date::constant(2026, 7, 20), 0),
        utc_instant(Date::constant(2026, 7, 26), 23),
        Some(vec![
            Date::constant(2026, 7, 20),
            Date::constant(2026, 7, 21),
            Date::constant(2026, 7, 22),
            Date::constant(2026, 7, 23),
            Date::constant(2026, 7, 24),
            Date::constant(2026, 7, 25),
            Date::constant(2026, 7, 26),
        ])
    )]
    #[case::one_past_the_limit(
        utc_instant(Date::constant(2026, 7, 20), 0),
        utc_instant(Date::constant(2026, 7, 27), 0),
        None
    )]
    #[case::end_before_start(
        utc_instant(Date::constant(2026, 7, 21), 0),
        utc_instant(Date::constant(2026, 7, 20), 0),
        None
    )]
    fn days_spanned_covers_the_recording(
        #[case] start: Timestamp,
        #[case] end: Timestamp,
        #[case] expected: Option<Vec<Date>>,
    ) {
        assert_eq!(days_spanned(start, end), expected);
    }

    #[rstest]
    #[case::a_week(Date::constant(2026, 7, 20), Date::constant(2026, 7, 26), 7)]
    #[case::one_day(Date::constant(2026, 7, 20), Date::constant(2026, 7, 20), 1)]
    #[case::reversed(Date::constant(2026, 7, 26), Date::constant(2026, 7, 20), 0)]
    #[case::clamped_to_coverage(Date::constant(2020, 1, 1), COVERAGE_START, 1)]
    #[case::clamped_to_today(Date::constant(2026, 7, 29), Date::constant(2027, 1, 1), 3)]
    #[case::entirely_before_coverage(Date::constant(2019, 1, 1), Date::constant(2020, 1, 1), 0)]
    #[case::entirely_in_the_future(Date::constant(2027, 1, 1), Date::constant(2027, 2, 1), 0)]
    fn fetchable_days_covers_the_range_inside_coverage(
        #[case] from: Date,
        #[case] to: Date,
        #[case] expected: usize,
    ) {
        let days = fetchable_days(from, to, Date::constant(2026, 7, 31));
        assert_eq!(days.len(), expected);
        assert!(days.iter().all(|day| *day >= COVERAGE_START));
        assert!(days.windows(2).all(|pair| pair[0] < pair[1]), "ascending");
    }

    #[test]
    fn fetchable_days_terminates_at_the_end_of_the_calendar() {
        assert_eq!(fetchable_days(Date::MAX, Date::MAX, Date::MAX), [Date::MAX]);
    }

    #[rstest]
    // The lag is three days, so the three most recent days are pending.
    #[case::today(Date::constant(2026, 7, 29), true)]
    #[case::yesterday(Date::constant(2026, 7, 28), true)]
    #[case::two_days_back(Date::constant(2026, 7, 27), true)]
    #[case::the_newest_expected_day(Date::constant(2026, 7, 26), false)]
    #[case::a_settled_day(Date::constant(2026, 7, 20), false)]
    fn awaiting_publication_marks_only_the_lag_window(#[case] day: Date, #[case] expected: bool) {
        assert_eq!(
            awaiting_publication(day, Date::constant(2026, 7, 29)),
            expected
        );
    }
}
