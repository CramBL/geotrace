//! Which UTC days are worth requesting, and for which index.
//!
//! Two facts are knowable without a request: an index has no values before
//! [`GeomagneticIndex::coverage_start`], and none for a day that has not
//! happened. Everything else is [`DayOutlook::Fetchable`], the current day
//! included: GFZ publishes a nowcast value for the running period and replaces
//! it with a definitive one once every station has reported.

use jiff::civil::Date;
use strum::IntoEnumIterator as _;

use crate::GeomagneticIndex;

/// What the calendar alone says about one index on one day, before any
/// request is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::Display, strum::EnumIter)]
#[strum(serialize_all = "snake_case")]
pub enum DayOutlook {
    /// Earlier than the index's first published day.
    BeforeCoverage,
    /// Inside the index's coverage and not in the future. Worth requesting,
    /// even if the service turns out to have no value for it.
    Fetchable,
    /// Later than the current UTC day.
    InFuture,
}

/// The calendar's verdict on `index` for `day`.
pub fn day_outlook(index: GeomagneticIndex, day: Date, today_utc: Date) -> DayOutlook {
    if day < index.coverage_start() {
        DayOutlook::BeforeCoverage
    } else if day > today_utc {
        DayOutlook::InFuture
    } else {
        DayOutlook::Fetchable
    }
}

/// The indices worth requesting for `day`, in [`GeomagneticIndex`] declaration
/// order.
///
/// The two indices can differ per day, not only per recording: a receiver
/// without time lock timestamps its fixes in 1970, which is inside Kp's
/// coverage but before Hp30's.
pub fn fetchable_indices(day: Date, today_utc: Date) -> impl Iterator<Item = GeomagneticIndex> {
    GeomagneticIndex::iter()
        .filter(move |index| day_outlook(*index, day, today_utc) == DayOutlook::Fetchable)
}

/// Every day in `from..=to` at least one index covers, oldest first.
pub fn fetchable_days(from: Date, to: Date, today_utc: Date) -> Vec<Date> {
    let mut days = Vec::new();
    // The lower bound keeps a range starting in the year 1 out of the walk.
    let mut day = from.max(COVERAGE_START);
    while day <= to {
        if fetchable_indices(day, today_utc).next().is_some() {
            days.push(day);
        }
        let Ok(next) = day.tomorrow() else {
            break;
        };
        day = next;
    }
    days
}

/// First day any index has values for, and so the earliest day worth
/// requesting. Kp reaches furthest back.
pub const COVERAGE_START: Date = GeomagneticIndex::Kp.coverage_start();

/// Most UTC days one recording is allowed to pull in.
///
/// A recording spanning longer than this is left to an explicit backfill: a
/// recording should not silently turn into hundreds of requests.
pub const MAX_DAYS_PER_TRACK: usize = 7;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use rstest::rstest;

    use super::*;

    fn today() -> Date {
        Date::constant(2026, 7, 29)
    }

    #[rstest]
    #[case::before_kp(
        GeomagneticIndex::Kp,
        Date::constant(1931, 12, 31),
        DayOutlook::BeforeCoverage
    )]
    #[case::the_first_kp_day(
        GeomagneticIndex::Kp,
        Date::constant(1932, 1, 1),
        DayOutlook::Fetchable
    )]
    #[case::before_hp30(
        GeomagneticIndex::Hp30,
        Date::constant(1984, 12, 31),
        DayOutlook::BeforeCoverage
    )]
    #[case::the_first_hp30_day(
        GeomagneticIndex::Hp30,
        Date::constant(1985, 1, 1),
        DayOutlook::Fetchable
    )]
    #[case::a_settled_day(
        GeomagneticIndex::Hp30,
        Date::constant(2026, 7, 20),
        DayOutlook::Fetchable
    )]
    #[case::today(
        GeomagneticIndex::Kp,
        Date::constant(2026, 7, 29),
        DayOutlook::Fetchable
    )]
    #[case::tomorrow(
        GeomagneticIndex::Kp,
        Date::constant(2026, 7, 30),
        DayOutlook::InFuture
    )]
    fn day_outlook_covers_every_calendar_boundary(
        #[case] index: GeomagneticIndex,
        #[case] day: Date,
        #[case] expected: DayOutlook,
    ) {
        assert_eq!(day_outlook(index, day, today()), expected);
    }

    /// A variant cannot be added without a day that reaches it.
    #[test]
    fn every_outlook_is_reachable() {
        let reached: HashSet<DayOutlook> = [
            day_outlook(GeomagneticIndex::Kp, Date::constant(1900, 1, 1), today()),
            day_outlook(GeomagneticIndex::Kp, today(), today()),
            day_outlook(GeomagneticIndex::Kp, Date::constant(2030, 1, 1), today()),
        ]
        .into_iter()
        .collect();
        assert_eq!(reached, DayOutlook::iter().collect::<HashSet<_>>());
    }

    /// A 1970 day, as a receiver without time lock reports, has Kp and no
    /// Hp30.
    #[rstest]
    #[case::both_indices(
        Date::constant(2026, 7, 20),
        vec![GeomagneticIndex::Kp, GeomagneticIndex::Hp30]
    )]
    #[case::kp_only(Date::constant(1970, 1, 1), vec![GeomagneticIndex::Kp])]
    #[case::in_the_future(Date::constant(2026, 7, 30), vec![])]
    #[case::before_every_index(Date::constant(1900, 1, 1), vec![])]
    fn fetchable_indices_drops_what_the_service_cannot_have(
        #[case] day: Date,
        #[case] expected: Vec<GeomagneticIndex>,
    ) {
        assert_eq!(
            fetchable_indices(day, today()).collect::<Vec<_>>(),
            expected
        );
    }

    /// Adding an index that reaches further back moves the start of coverage.
    #[test]
    fn coverage_starts_with_the_index_that_reaches_furthest_back() {
        assert_eq!(
            Some(COVERAGE_START),
            GeomagneticIndex::iter()
                .map(GeomagneticIndex::coverage_start)
                .min()
        );
        assert_eq!(COVERAGE_START, Date::constant(1932, 1, 1));
    }

    #[rstest]
    #[case::a_week(Date::constant(2026, 7, 20), Date::constant(2026, 7, 26), 7)]
    #[case::one_day(Date::constant(2026, 7, 20), Date::constant(2026, 7, 20), 1)]
    #[case::reversed(Date::constant(2026, 7, 26), Date::constant(2026, 7, 20), 0)]
    #[case::clamped_to_coverage(Date::constant(1900, 1, 1), COVERAGE_START, 1)]
    #[case::stops_at_today(Date::constant(2026, 7, 27), Date::constant(2026, 8, 10), 3)]
    #[case::entirely_in_the_future(Date::constant(2026, 8, 1), Date::constant(2026, 8, 10), 0)]
    fn fetchable_days_covers_the_range_the_service_can_serve(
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
