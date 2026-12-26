use jiff::Timestamp;
use thiserror::Error;

use crate::{DatabaseRef, StoredTrackSnapshot, TrackRange, TrackState};

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StoredTrackRowIndex(usize);

impl StoredTrackRowIndex {
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    pub const fn index(self) -> usize {
        self.0
    }

    pub const fn display_number(self) -> usize {
        self.0.saturating_add(1)
    }
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StoredTrackKey {
    recording: DatabaseRef,
    row: StoredTrackRowIndex,
}

impl StoredTrackKey {
    pub fn new(recording: DatabaseRef, row: StoredTrackRowIndex) -> Self {
        Self { recording, row }
    }

    pub fn recording(&self) -> &DatabaseRef {
        &self.recording
    }

    pub fn row(&self) -> StoredTrackRowIndex {
        self.row
    }

    pub fn with_recording(mut self, recording: DatabaseRef) -> Self {
        self.recording = recording;
        self
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StoredUtcTimeRange {
    start: Timestamp,
    end: Timestamp,
}

impl StoredUtcTimeRange {
    pub fn new(start: Timestamp, end: Timestamp) -> Option<Self> {
        (start <= end).then_some(Self { start, end })
    }

    pub const fn start(self) -> Timestamp {
        self.start
    }

    pub const fn end(self) -> Timestamp {
        self.end
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoredTrackTimeRange {
    EmptyRange,
    MissingTimestamps,
    Span(StoredUtcTimeRange),
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum StoredTrackRangeError {
    #[error(
        "stored track row {} has an inverted navigation range ({start}..{end})",
        row.index()
    )]
    Inverted {
        row: StoredTrackRowIndex,
        start: u64,
        end: u64,
    },
    #[error(
        "stored track row {} has an out-of-bounds navigation range ({start}..{end}) for {nav_point_count} stored navigation points",
        row.index()
    )]
    OutOfBounds {
        row: StoredTrackRowIndex,
        start: u64,
        end: u64,
        nav_point_count: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredTrackSummary {
    key: StoredTrackKey,
    state: TrackState,
    nav_point_count: u64,
    time_range: StoredTrackTimeRange,
}

impl StoredTrackSummary {
    pub fn parse(
        key: StoredTrackKey,
        track: TrackRange,
        nav_point_times: Option<&[i64]>,
    ) -> Result<Self, StoredTrackRangeError> {
        let row = key.row();
        if track.start > track.end {
            return Err(StoredTrackRangeError::Inverted {
                row,
                start: track.start,
                end: track.end,
            });
        }
        let (nav_point_count, time_range) = match nav_point_times {
            Some(times) => {
                let (Ok(start), Ok(end)) =
                    (usize::try_from(track.start), usize::try_from(track.end))
                else {
                    return Err(StoredTrackRangeError::OutOfBounds {
                        row,
                        start: track.start,
                        end: track.end,
                        nav_point_count: times.len(),
                    });
                };
                let Some(slice) = times.get(start..end) else {
                    return Err(StoredTrackRangeError::OutOfBounds {
                        row,
                        start: track.start,
                        end: track.end,
                        nav_point_count: times.len(),
                    });
                };
                let time_range = if slice.is_empty() {
                    StoredTrackTimeRange::EmptyRange
                } else {
                    match covering_usable_timestamps(slice) {
                        Some(range) => StoredTrackTimeRange::Span(range),
                        None => StoredTrackTimeRange::MissingTimestamps,
                    }
                };
                (slice.len() as u64, time_range)
            }
            None => {
                let nav_point_count = track.end - track.start;
                let time_range = if nav_point_count == 0 {
                    StoredTrackTimeRange::EmptyRange
                } else {
                    StoredTrackTimeRange::MissingTimestamps
                };
                (nav_point_count, time_range)
            }
        };
        Ok(Self {
            key,
            state: track.state,
            nav_point_count,
            time_range,
        })
    }

    pub fn key(&self) -> &StoredTrackKey {
        &self.key
    }

    pub fn row(&self) -> StoredTrackRowIndex {
        self.key.row()
    }

    pub fn state(&self) -> TrackState {
        self.state
    }

    pub fn nav_point_count(&self) -> u64 {
        self.nav_point_count
    }

    pub fn time_range(&self) -> StoredTrackTimeRange {
        self.time_range
    }

    fn with_recording(mut self, recording: DatabaseRef) -> Self {
        self.key = self.key.with_recording(recording);
        self
    }
}

#[derive(Clone, Debug)]
pub struct StoredTrackTableSummary {
    snapshot: StoredTrackSnapshot,
    tracks: Vec<StoredTrackSummary>,
}

impl StoredTrackTableSummary {
    pub fn parse(
        snapshot: StoredTrackSnapshot,
        nav_point_times: Option<&[i64]>,
    ) -> Result<Self, StoredTrackRangeError> {
        let recording = snapshot.recording().clone();
        let tracks = snapshot
            .rows()
            .iter()
            .enumerate()
            .map(|(index, &track)| {
                let key = StoredTrackKey::new(recording.clone(), StoredTrackRowIndex::new(index));
                StoredTrackSummary::parse(key, track, nav_point_times)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { snapshot, tracks })
    }

    pub fn snapshot(&self) -> &StoredTrackSnapshot {
        &self.snapshot
    }

    pub fn recording(&self) -> &DatabaseRef {
        self.snapshot.recording()
    }

    pub fn tracks(&self) -> &[StoredTrackSummary] {
        &self.tracks
    }

    pub fn shelved_tracks(&self) -> impl Iterator<Item = &StoredTrackSummary> {
        self.tracks
            .iter()
            .filter(|track| track.state == TrackState::Shelved)
    }

    pub fn is_row_shelved(&self, row: StoredTrackRowIndex) -> bool {
        self.tracks
            .get(row.index())
            .is_some_and(|track| track.state == TrackState::Shelved)
    }

    pub fn with_retargeted_snapshot(&self, snapshot: StoredTrackSnapshot) -> Self {
        let recording = snapshot.recording();
        let tracks = self
            .tracks
            .iter()
            .cloned()
            .map(|track| track.with_recording(recording.clone()))
            .collect();
        Self { snapshot, tracks }
    }
}

fn covering_usable_timestamps(times: &[i64]) -> Option<StoredUtcTimeRange> {
    let mut bounds: Option<(Timestamp, Timestamp)> = None;
    for &us in times {
        let Ok(timestamp) = Timestamp::from_microsecond(us) else {
            continue;
        };
        bounds = Some(match bounds {
            Some((min_ts, max_ts)) => (min_ts.min(timestamp), max_ts.max(timestamp)),
            None => (timestamp, timestamp),
        });
    }
    let (start, end) = bounds?;
    Some(StoredUtcTimeRange { start, end })
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use proptest::prelude::*;
    use rstest::rstest;

    use super::{
        StoredTrackKey, StoredTrackRangeError, StoredTrackRowIndex, StoredTrackSummary,
        StoredTrackTimeRange, StoredUtcTimeRange,
    };
    use crate::{DatabaseRef, TrackRange, TrackState};

    fn key(row: usize) -> StoredTrackKey {
        StoredTrackKey::new(
            DatabaseRef {
                identity: "auto:ride.gtd".to_owned(),
                group_name: "2024-05-10T14:32:00Z_id".to_owned(),
            },
            StoredTrackRowIndex::new(row),
        )
    }

    fn bound_strategy() -> impl Strategy<Value = u64> {
        prop_oneof![0_u64..24, any::<u64>()]
    }

    fn timestamp_us_strategy() -> impl Strategy<Value = i64> {
        prop_oneof![
            1_700_000_000_000_000_i64..1_750_000_000_000_000_i64,
            Just(i64::MIN),
            Just(i64::MAX),
            any::<i64>(),
        ]
    }

    #[test]
    fn parses_unordered_timestamps_using_min_and_max() {
        let times = [
            1_715_351_520_000_000,
            1_715_351_600_000_000,
            1_715_351_500_000_000,
            1_715_351_540_000_000,
        ];
        let summary = StoredTrackSummary::parse(
            key(2),
            TrackRange {
                start: 1,
                end: 4,
                state: TrackState::Shelved,
            },
            Some(&times),
        )
        .expect("in-bounds track parses");

        assert_eq!(summary.row(), StoredTrackRowIndex::new(2));
        assert_eq!(summary.row().display_number(), 3);
        assert_eq!(summary.nav_point_count(), 3);
        assert_eq!(
            summary.time_range(),
            StoredTrackTimeRange::Span(
                StoredUtcTimeRange::new(
                    Timestamp::from_microsecond(1_715_351_500_000_000).expect("valid timestamp"),
                    Timestamp::from_microsecond(1_715_351_600_000_000).expect("valid timestamp"),
                )
                .expect("ordered range"),
            )
        );
    }

    #[test]
    fn skips_unusable_timestamps_when_valid_timestamps_exist() {
        let times = [
            i64::MIN,
            1_715_351_530_000_000,
            i64::MAX,
            1_715_351_510_000_000,
        ];
        let summary = StoredTrackSummary::parse(
            key(0),
            TrackRange {
                start: 0,
                end: 4,
                state: TrackState::Shelved,
            },
            Some(&times),
        )
        .expect("mixed usable and unusable timestamps parse");

        assert_eq!(summary.nav_point_count(), 4);
        assert_eq!(
            summary.time_range(),
            StoredTrackTimeRange::Span(
                StoredUtcTimeRange::new(
                    Timestamp::from_microsecond(1_715_351_510_000_000).expect("valid timestamp"),
                    Timestamp::from_microsecond(1_715_351_530_000_000).expect("valid timestamp"),
                )
                .expect("ordered range"),
            )
        );
    }

    #[rstest]
    #[case::empty_slice(
        Some(&[1_715_351_520_000_000][..]),
        1,
        1,
        0,
        StoredTrackTimeRange::EmptyRange
    )]
    #[case::empty_without_dataset(None, 0, 0, 0, StoredTrackTimeRange::EmptyRange)]
    #[case::all_unusable_timestamps(
        Some(&[i64::MIN, i64::MAX][..]),
        0,
        2,
        2,
        StoredTrackTimeRange::MissingTimestamps
    )]
    #[case::absent_time_dataset(None, 2, 7, 5, StoredTrackTimeRange::MissingTimestamps)]
    fn distinguishes_empty_range_from_missing_timestamps(
        #[case] nav_times: Option<&[i64]>,
        #[case] start: u64,
        #[case] end: u64,
        #[case] expected_count: u64,
        #[case] expected_time_range: StoredTrackTimeRange,
    ) {
        let summary = StoredTrackSummary::parse(
            key(1),
            TrackRange {
                start,
                end,
                state: TrackState::Shelved,
            },
            nav_times,
        )
        .expect("valid range parses");

        assert_eq!(summary.nav_point_count(), expected_count);
        assert_eq!(summary.time_range(), expected_time_range);
    }

    #[rstest]
    #[case::inverted_with_dataset(
        Some(&[1_715_351_520_000_000, 1_715_351_521_000_000][..]),
        2,
        1,
        StoredTrackRangeError::Inverted {
            row: StoredTrackRowIndex::new(3),
            start: 2,
            end: 1,
        }
    )]
    #[case::inverted_without_dataset(
        None,
        5,
        2,
        StoredTrackRangeError::Inverted {
            row: StoredTrackRowIndex::new(3),
            start: 5,
            end: 2,
        }
    )]
    #[case::end_past_nav_points(
        Some(&[1_715_351_520_000_000, 1_715_351_521_000_000][..]),
        1,
        3,
        StoredTrackRangeError::OutOfBounds {
            row: StoredTrackRowIndex::new(3),
            start: 1,
            end: 3,
            nav_point_count: 2,
        }
    )]
    #[case::empty_range_past_nav_points(
        Some(&[1_715_351_520_000_000][..]),
        2,
        2,
        StoredTrackRangeError::OutOfBounds {
            row: StoredTrackRowIndex::new(3),
            start: 2,
            end: 2,
            nav_point_count: 1,
        }
    )]
    fn rejects_inverted_and_out_of_bounds_ranges(
        #[case] nav_times: Option<&[i64]>,
        #[case] start: u64,
        #[case] end: u64,
        #[case] expected: StoredTrackRangeError,
    ) {
        let error = StoredTrackSummary::parse(
            key(3),
            TrackRange {
                start,
                end,
                state: TrackState::Shelved,
            },
            nav_times,
        )
        .expect_err("malformed range must fail");

        assert_eq!(error, expected);
    }

    proptest! {
        #[test]
        fn parse_upholds_range_and_timestamp_invariants(
            start in bound_strategy(),
            end in bound_strategy(),
            nav_times in proptest::option::of(
                proptest::collection::vec(timestamp_us_strategy(), 0..20)
            ),
        ) {
            let row = StoredTrackRowIndex::new(4);
            let parsed = StoredTrackSummary::parse(
                key(row.index()),
                TrackRange {
                    start,
                    end,
                    state: TrackState::Shelved,
                },
                nav_times.as_deref(),
            );

            if start > end {
                prop_assert_eq!(
                    parsed,
                    Err(StoredTrackRangeError::Inverted { row, start, end })
                );
                return Ok(());
            }

            match nav_times.as_deref() {
                Some(times) => {
                    let in_bounds = usize::try_from(start).ok()
                        .zip(usize::try_from(end).ok())
                        .and_then(|(s, e)| times.get(s..e));
                    match in_bounds {
                        None => {
                            prop_assert_eq!(
                                parsed,
                                Err(StoredTrackRangeError::OutOfBounds {
                                    row,
                                    start,
                                    end,
                                    nav_point_count: times.len(),
                                })
                            );
                        }
                        Some(slice) => {
                            let summary = parsed.expect("in-bounds track parses");
                            prop_assert_eq!(summary.nav_point_count(), slice.len() as u64);
                            let usable: Vec<Timestamp> = slice
                                .iter()
                                .filter_map(|&us| Timestamp::from_microsecond(us).ok())
                                .collect();
                            if slice.is_empty() {
                                prop_assert_eq!(summary.time_range(), StoredTrackTimeRange::EmptyRange);
                            } else if usable.is_empty() {
                                prop_assert_eq!(summary.time_range(), StoredTrackTimeRange::MissingTimestamps);
                            } else {
                                let expected_start = *usable.iter().min().expect("non-empty");
                                let expected_end = *usable.iter().max().expect("non-empty");
                                prop_assert_eq!(
                                    summary.time_range(),
                                    StoredTrackTimeRange::Span(
                                        StoredUtcTimeRange::new(expected_start, expected_end)
                                            .expect("min <= max"),
                                    )
                                );
                            }
                        }
                    }
                }
                None => {
                    let summary = parsed.expect("non-inverted range without dataset parses");
                    let expected_count = end - start;
                    prop_assert_eq!(summary.nav_point_count(), expected_count);
                    if expected_count == 0 {
                        prop_assert_eq!(summary.time_range(), StoredTrackTimeRange::EmptyRange);
                    } else {
                        prop_assert_eq!(summary.time_range(), StoredTrackTimeRange::MissingTimestamps);
                    }
                }
            }
        }
    }
}
