use jiff::SignedDuration;
use proptest::prelude::*;
use rstest::rstest;

use super::{AssociationWindow, InvalidAssociationWindow};

#[rstest]
#[case::zero(SignedDuration::ZERO, Ok(AssociationWindow::ZERO))]
#[case::maximum(SignedDuration::from_hours(365 * 24), Ok(AssociationWindow::MAX))]
#[case::negative(SignedDuration::from_nanos(-1), Err(InvalidAssociationWindow))]
#[case::above_maximum(
    SignedDuration::from_hours(365 * 24) + SignedDuration::from_nanos(1),
    Err(InvalidAssociationWindow)
)]
#[case::minimum_duration(SignedDuration::MIN, Err(InvalidAssociationWindow))]
#[case::maximum_duration(SignedDuration::MAX, Err(InvalidAssociationWindow))]
fn construction_enforces_inclusive_bounds(
    #[case] duration: SignedDuration,
    #[case] expected: Result<AssociationWindow, InvalidAssociationWindow>,
) {
    assert_eq!(AssociationWindow::try_from(duration), expected);
}

#[rstest]
#[case::zero(0, Ok(AssociationWindow::ZERO))]
#[case::maximum(31_536_000, Ok(AssociationWindow::MAX))]
#[case::above_maximum(31_536_001, Err(InvalidAssociationWindow))]
#[case::signed_overflow(u64::MAX, Err(InvalidAssociationWindow))]
#[case::duration_overflow(i64::MAX as u64, Err(InvalidAssociationWindow))]
fn seconds_input_enforces_bounds_without_overflow(
    #[case] seconds: u64,
    #[case] expected: Result<AssociationWindow, InvalidAssociationWindow>,
) {
    assert_eq!(AssociationWindow::try_from_seconds(seconds), expected);
}

proptest! {
    #[test]
    fn construction_preserves_every_valid_nanosecond(nanoseconds in 0i64..=31_536_000_000_000_000) {
        let duration = SignedDuration::from_nanos(nanoseconds);
        let window = AssociationWindow::try_from(duration).expect("valid duration");
        prop_assert_eq!(SignedDuration::from(window), duration);
    }
}
