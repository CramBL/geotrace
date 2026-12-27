//! Robust statistics shared by the clock analyses.

/// Median of `values`, averaging the two central elements for an even count.
pub fn median_i64(values: &[i64]) -> Option<i64> {
    if values.is_empty() {
        return None;
    }
    let mut scratch = values.to_vec();
    median_i64_in_place(&mut scratch)
}

/// Median of `values` in place, reordering `values` and averaging the two
/// central elements for an even count.
pub fn median_i64_in_place(values: &mut [i64]) -> Option<i64> {
    let len = values.len();
    if len == 0 {
        return None;
    }
    let mid = len / 2;
    let (lower, &mut hi, _) = values.select_nth_unstable(mid);
    if !len.is_multiple_of(2) {
        Some(hi)
    } else {
        let lo = lower.iter().copied().max()?;
        // Overflow-safe midpoint: `lo + hi` can exceed i64 for extreme inputs.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the midpoint of two i64 values is itself within i64 range"
        )]
        let mid_avg = ((i128::from(lo) + i128::from(hi)) / 2) as i64;
        Some(mid_avg)
    }
}

#[cfg(test)]
mod tests {
    use proptest::collection;
    use proptest::prelude::*;

    fn sort_median_i64(values: &[i64]) -> Option<i64> {
        if values.is_empty() {
            return None;
        }
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let mid = sorted.len() / 2;
        let hi = sorted.get(mid).copied()?;
        if !sorted.len().is_multiple_of(2) {
            Some(hi)
        } else {
            let lo = mid.checked_sub(1).and_then(|i| sorted.get(i).copied())?;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the midpoint of two i64 values is itself within i64 range"
            )]
            let mid_avg = ((i128::from(lo) + i128::from(hi)) / 2) as i64;
            Some(mid_avg)
        }
    }

    #[test]
    fn median_i64_is_none_when_empty_and_the_overflow_safe_midpoint_otherwise() {
        assert_eq!(super::median_i64(&[3, 1, 2]), Some(2));
        assert_eq!(super::median_i64(&[1, 2, 3, 4]), Some(2)); // (2 + 3) / 2, truncated
        assert_eq!(super::median_i64(&[]), None);
        assert_eq!(super::median_i64(&[7]), Some(7));
        // Midpoint of the full i64 span: computed in i128, so no overflow.
        assert_eq!(super::median_i64(&[i64::MIN, i64::MAX]), Some(0));
    }

    proptest! {
        #[test]
        fn median_i64_in_place_matches_sorted_median(
            values in collection::vec(
                prop_oneof![
                    any::<i64>(),
                    -10_i64..=10,
                    Just(i64::MIN),
                    Just(i64::MAX),
                ],
                0..128,
            )
        ) {
            let expected = sort_median_i64(&values);
            prop_assert_eq!(super::median_i64(&values), expected);
            let mut copy = values;
            prop_assert_eq!(super::median_i64_in_place(&mut copy), expected);
        }
    }
}
