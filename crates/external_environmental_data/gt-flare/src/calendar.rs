//! Which UTC days are worth requesting.
//!
//! Two facts are knowable without a request: the catalog lists nothing before
//! [`COVERAGE_START`], and nothing for a day that has not happened. Everything
//! else is [`DayOutlook::Fetchable`], the current day included, since an event
//! is submitted after it is observed.

use jiff::civil::Date;

/// What the calendar alone says about one day, before any request is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::Display, strum::EnumIter)]
#[strum(serialize_all = "snake_case")]
pub enum DayOutlook {
    /// Earlier than the catalog's first listed day.
    BeforeCoverage,
    /// Inside the catalog's coverage and not in the future. Worth requesting,
    /// even if the catalog turns out to have no flare for it.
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

/// Every day in `from..=to` the catalog can list events for, oldest first.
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

/// First day the catalog lists an event for, probed against the endpoint.
pub const COVERAGE_START: Date = Date::constant(2010, 4, 3);

/// Most UTC days one recording is allowed to pull in.
///
/// A recording spanning longer than this is left to an explicit backfill: a
/// recording should not silently turn into hundreds of requests.
pub const MAX_DAYS_PER_TRACK: usize = 7;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use rstest::rstest;
    use strum::IntoEnumIterator as _;

    use super::*;

    fn today() -> Date {
        Date::constant(2026, 7, 29)
    }

    #[rstest]
    #[case::before_the_catalog(Date::constant(2010, 4, 2), DayOutlook::BeforeCoverage)]
    #[case::the_first_listed_day(Date::constant(2010, 4, 3), DayOutlook::Fetchable)]
    #[case::a_settled_day(Date::constant(2024, 5, 9), DayOutlook::Fetchable)]
    #[case::today(Date::constant(2026, 7, 29), DayOutlook::Fetchable)]
    #[case::tomorrow(Date::constant(2026, 7, 30), DayOutlook::InFuture)]
    fn day_outlook_covers_every_calendar_boundary(#[case] day: Date, #[case] expected: DayOutlook) {
        assert_eq!(day_outlook(day, today()), expected);
    }

    /// A variant cannot be added without a day that reaches it.
    #[test]
    fn every_outlook_is_reachable() {
        let reached: HashSet<DayOutlook> = [
            day_outlook(Date::constant(1970, 1, 1), today()),
            day_outlook(today(), today()),
            day_outlook(Date::constant(2030, 1, 1), today()),
        ]
        .into_iter()
        .collect();
        assert_eq!(reached, DayOutlook::iter().collect::<HashSet<_>>());
    }

    #[rstest]
    #[case::a_week(Date::constant(2026, 7, 20), Date::constant(2026, 7, 26), 7)]
    #[case::one_day(Date::constant(2026, 7, 20), Date::constant(2026, 7, 20), 1)]
    #[case::reversed(Date::constant(2026, 7, 26), Date::constant(2026, 7, 20), 0)]
    #[case::clamped_to_coverage(Date::constant(1900, 1, 1), COVERAGE_START, 1)]
    #[case::stops_at_today(Date::constant(2026, 7, 27), Date::constant(2026, 8, 10), 3)]
    #[case::entirely_in_the_future(Date::constant(2026, 8, 1), Date::constant(2026, 8, 10), 0)]
    fn fetchable_days_covers_the_range_the_catalog_can_serve(
        #[case] from: Date,
        #[case] to: Date,
        #[case] expected: usize,
    ) {
        let days = fetchable_days(from, to, today());
        assert_eq!(days.len(), expected);
        assert!(days.iter().all(|day| *day >= COVERAGE_START));
        assert!(days.iter().all(|day| *day <= today()));
    }

    #[test]
    fn fetchable_days_terminates_at_the_end_of_the_calendar() {
        assert_eq!(fetchable_days(Date::MAX, Date::MAX, Date::MAX), [Date::MAX]);
    }
}
