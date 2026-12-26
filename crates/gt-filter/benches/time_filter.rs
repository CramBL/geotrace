//! Throughput of time-window range filtering on chunked tracks.

use std::hint;
use std::ops::Range;

use criterion::{Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_filter::{GlobalFilter, TimeWindow};
use gt_test_utils::FileParts;
use gt_types::coordinates::{Latitude, Longitude};
use gt_types::fixtures::{self, FixKind};
use gt_types::{LoadedTrack, NavPoint};
use jiff::{SignedDuration, Timestamp};

#[derive(Clone, Copy)]
enum TrackSize {
    Points10000,
    Points100000,
}

impl TrackSize {
    const fn count(self) -> usize {
        match self {
            Self::Points10000 => 10_000,
            Self::Points100000 => 100_000,
        }
    }
}

impl WorkloadAxis for TrackSize {
    const VARIANTS: &'static [Self] = &[Self::Points10000, Self::Points100000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Points10000 => "10000",
            Self::Points100000 => "100000",
        }
    }
}

#[derive(Clone, Copy)]
enum WindowKind {
    All,
    Disjoint,
    Empty,
    Interior1Pct,
}

impl WindowKind {
    fn filter(self, count: usize) -> GlobalFilter {
        let start = at_second(0);
        match self {
            Self::All => GlobalFilter::default(),
            Self::Empty => GlobalFilter::default().with_time_window(TimeWindow::Empty),
            Self::Interior1Pct => {
                let lo = count / 2;
                let hi = lo + (count / 100).max(1) - 1;
                GlobalFilter::default().with_time_bounds(
                    Some(start + SignedDuration::from_secs(lo as i64)),
                    Some(start + SignedDuration::from_secs(hi as i64)),
                )
            }
            Self::Disjoint => GlobalFilter::default().with_time_bounds(
                Some(start + SignedDuration::from_secs(count as i64 + 1_000)),
                Some(start + SignedDuration::from_secs(count as i64 + 2_000)),
            ),
        }
    }

    fn expected_range(self, count: usize) -> Range<usize> {
        match self {
            Self::All => 0..count,
            Self::Empty | Self::Disjoint => 0..0,
            Self::Interior1Pct => {
                let lo = count / 2;
                let hi = lo + (count / 100).max(1);
                lo..hi
            }
        }
    }
}

impl WorkloadAxis for WindowKind {
    const VARIANTS: &'static [Self] = &[Self::All, Self::Empty, Self::Interior1Pct, Self::Disjoint];

    fn case_label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Disjoint => "disjoint",
            Self::Empty => "empty",
            Self::Interior1Pct => "interior_1pct",
        }
    }
}

fn at_second(offset: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH + SignedDuration::from_secs(FIRST_FIX_SECS + offset)
}

fn chunked_track(count: usize) -> LoadedTrack {
    let start = at_second(0);
    let points: Vec<NavPoint> = (0..count)
        .map(|index| {
            fixtures::nav_point(
                start + SignedDuration::from_secs(index as i64),
                Latitude::new(55.0),
                Longitude::new(12.0 + index as f64 * 0.0001),
                FixKind::Measured,
            )
        })
        .collect();
    let mut file = gt_test_utils::build_file("bench.gtd", &points, FileParts::default());
    let track = file.tracks.swap_remove(0);
    assert!(
        !track.lod.full_point_chunks().is_empty(),
        "benchmark track must have full point chunks"
    );
    track
}

fn bench_time_filter(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("time_filter");
    for &size in TrackSize::VARIANTS {
        let count = size.count();
        let track = chunked_track(count);
        group.throughput(Throughput::Elements(count as u64));

        for &window in WindowKind::VARIANTS {
            let filter = window.filter(count);
            let expected = window.expected_range(count);

            let range_case = benchmark_case_name!("time_filtered_range", window, size);
            assert_eq!(
                gt_filter::time_filtered_range(&track.points, &filter),
                expected,
                "{range_case}"
            );
            group.bench_function(&range_case, |bencher| {
                bencher.iter(|| {
                    gt_filter::time_filtered_range(
                        hint::black_box(&track.points),
                        hint::black_box(&filter),
                    )
                });
            });

            let enclosing_case = benchmark_case_name!("enclosing_fix_range", window, size);
            assert_eq!(
                gt_filter::time_filtered_range(&track.points, &filter),
                expected,
                "{enclosing_case}"
            );
            group.bench_function(&enclosing_case, |bencher| {
                bencher.iter(|| {
                    gt_filter::time_filtered_range(
                        hint::black_box(&track.points),
                        hint::black_box(&filter),
                    )
                });
            });
        }
    }
    group.finish();
}

const FIRST_FIX_SECS: i64 = 1_705_320_000;

benchmark_entry_point!(bench_time_filter);
