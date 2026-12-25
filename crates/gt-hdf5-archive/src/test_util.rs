//! Day builders, row values and assertions over an archive operation, for the
//! tests of this crate and of the archives built on it.

use jiff::Span;
use jiff::civil::Date;

use crate::dates;
use crate::prune::PruneProgress;

/// Fails unless the delete `reported` before it rewrote a column, never went
/// backwards or past what it counted, and ended on the last column with a
/// full bar.
#[track_caller]
pub fn assert_progress_ran_to_completion(reported: &[PruneProgress]) {
    assert!(
        matches!(reported, [first, ..] if first.columns_rewritten == 0),
        "a delete reports before it rewrites a column: {reported:?}"
    );
    assert!(
        reported.windows(2).all(|pair| matches!(
            pair,
            [before, after] if after.columns_rewritten >= before.columns_rewritten
        )),
        "progress went backwards: {reported:?}"
    );
    assert!(
        reported
            .iter()
            .all(|progress| progress.columns_rewritten <= progress.columns_total),
        "progress passed the columns it counts: {reported:?}"
    );
    assert!(
        matches!(reported, [.., last] if last.columns_rewritten == last.columns_total),
        "the delete ended short of the columns it counted: {reported:?}"
    );
    assert!(
        matches!(reported, [.., last] if (last.fraction() - 1.0).abs() < f32::EPSILON),
        "the delete ended on a bar short of full: {reported:?}"
    );
}

pub const fn day_at(offset: i8) -> Date {
    Date::constant(2026, 8, 10 + offset)
}

pub fn day(offset: i64) -> Date {
    Span::new()
        .try_days(offset)
        .and_then(|span| day_at(0).checked_add(span))
        .unwrap_or(day_at(0))
}

/// Values whose file size follows the rows they fill: they do not compress.
pub fn values_of(day: Date, rows: usize) -> Vec<u64> {
    let seed = dates::epoch_days_from_date(day)
        .ok()
        .and_then(|days| u64::try_from(days).ok())
        .unwrap_or_default();
    (0..rows)
        .map(|row| (seed * 1_000 + row as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .collect()
}
