//! Which UTC days are worth requesting.
//!
//! Two facts are knowable without a request: JPL has no maps before
//! [`COVERAGE_START`], and none for a day that has not happened. Everything
//! else is [`DayOutlook::Fetchable`], the current day included, where both
//! products return 404 until the day has been processed.

use jiff::civil::Date;

use crate::IonexProduct;

/// What the calendar alone says about one day, before any request is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::Display, strum::EnumIter)]
#[strum(serialize_all = "snake_case")]
pub enum DayOutlook {
    /// Earlier than the first published day.
    BeforeCoverage,
    /// Inside JPL's coverage and not in the future. Worth requesting, even if
    /// neither product turns out to have a file for it.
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

/// The products worth requesting for `day`, settled product first, or nothing
/// for a day outside coverage.
pub fn fetchable_products(day: Date, today_utc: Date) -> &'static [IonexProduct] {
    match day_outlook(day, today_utc) {
        DayOutlook::Fetchable => &IonexProduct::PREFERENCE_ORDER,
        DayOutlook::BeforeCoverage | DayOutlook::InFuture => &[],
    }
}

/// Every day in `from..=to` inside coverage, oldest first.
pub fn fetchable_days(from: Date, to: Date, today_utc: Date) -> Vec<Date> {
    let mut days = Vec::new();
    // The lower bound keeps a range starting in the year 1 out of the walk.
    let mut day = from.max(COVERAGE_START);
    while day <= to {
        if !fetchable_products(day, today_utc).is_empty() {
            days.push(day);
        }
        let Ok(next) = day.tomorrow() else {
            break;
        };
        day = next;
    }
    days
}

/// First UTC day JPL published a final map for, day 324 of 2008.
///
/// Read off the earliest `JPLG` file in `IONEX_final/y2008/`, checked on
/// 2026-08-17.
pub const COVERAGE_START: Date = Date::constant(2008, 11, 19);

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
        Date::constant(2026, 8, 17)
    }

    #[rstest]
    #[case::before_coverage(Date::constant(2008, 11, 18), DayOutlook::BeforeCoverage)]
    #[case::the_first_published_day(Date::constant(2008, 11, 19), DayOutlook::Fetchable)]
    #[case::a_settled_day(Date::constant(2024, 5, 10), DayOutlook::Fetchable)]
    #[case::today(Date::constant(2026, 8, 17), DayOutlook::Fetchable)]
    #[case::tomorrow(Date::constant(2026, 8, 18), DayOutlook::InFuture)]
    fn day_outlook_covers_every_calendar_boundary(#[case] day: Date, #[case] expected: DayOutlook) {
        assert_eq!(day_outlook(day, today()), expected);
    }

    /// A variant cannot be added without a day that reaches it.
    #[test]
    fn every_outlook_is_reachable() {
        let reached: HashSet<DayOutlook> = [
            day_outlook(Date::constant(1900, 1, 1), today()),
            day_outlook(today(), today()),
            day_outlook(Date::constant(2030, 1, 1), today()),
        ]
        .into_iter()
        .collect();
        assert_eq!(reached, DayOutlook::iter().collect::<HashSet<_>>());
    }

    /// A fetchable day requests the settled product first, and a day outside
    /// coverage is never requested at all.
    #[rstest]
    #[case::a_settled_day(Date::constant(2024, 5, 10), &[IonexProduct::Final, IonexProduct::Rapid])]
    #[case::before_coverage(Date::constant(1970, 1, 1), &[])]
    #[case::in_the_future(Date::constant(2026, 8, 18), &[])]
    fn fetchable_products_orders_the_settled_product_first(
        #[case] day: Date,
        #[case] expected: &[IonexProduct],
    ) {
        assert_eq!(fetchable_products(day, today()), expected);
    }

    #[rstest]
    #[case::a_week(Date::constant(2024, 5, 10), Date::constant(2024, 5, 16), 7)]
    #[case::one_day(Date::constant(2024, 5, 10), Date::constant(2024, 5, 10), 1)]
    #[case::reversed(Date::constant(2024, 5, 16), Date::constant(2024, 5, 10), 0)]
    #[case::clamped_to_coverage(Date::constant(1900, 1, 1), COVERAGE_START, 1)]
    #[case::stops_at_today(Date::constant(2026, 8, 15), Date::constant(2026, 8, 30), 3)]
    #[case::entirely_in_the_future(Date::constant(2026, 9, 1), Date::constant(2026, 9, 10), 0)]
    fn fetchable_days_covers_the_range_the_archive_can_serve(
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
