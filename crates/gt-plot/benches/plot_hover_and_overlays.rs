//! Throughput of unsnapped plot hover, off-scale and anomaly overlays, and
//! archive availability checks.

use std::hint;

use criterion::{Criterion, Throughput};
use egui_plot::PlotPoint;
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_filter::GlobalFilter;
use gt_plot::benchmark_support::{
    self, OverlayFrameBench, PlotBoundsBench, PlotTrackSeriesBench, SnapErrorBench,
};
use gt_test_utils::FileParts;
use gt_types::coordinates::{Latitude, Longitude};
use gt_types::fixtures::{self, FixKind};
use gt_types::satellites::{Constellation, Satellite, Satellites};
use gt_types::time_types::{GpsTime, SysTime};
use gt_types::tpv::TimePositionVelocity;
use gt_types::{FileIdx, LoadedFile, NavPoint, PointIdx, TrackIdx, TrackRef};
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
enum OverlaySize {
    Points10000,
    Points50000,
}

impl OverlaySize {
    const fn count(self) -> usize {
        match self {
            Self::Points10000 => 10_000,
            Self::Points50000 => 50_000,
        }
    }
}

impl WorkloadAxis for OverlaySize {
    const VARIANTS: &'static [Self] = &[Self::Points10000, Self::Points50000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Points10000 => "10000",
            Self::Points50000 => "50000",
        }
    }
}

#[derive(Clone, Copy)]
enum HoverFilter {
    TimeWindowed,
    Unfiltered,
}

impl WorkloadAxis for HoverFilter {
    const VARIANTS: &'static [Self] = &[Self::Unfiltered, Self::TimeWindowed];

    fn case_label(self) -> &'static str {
        match self {
            Self::TimeWindowed => "time_windowed",
            Self::Unfiltered => "unfiltered",
        }
    }
}

fn at_second(offset: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH + SignedDuration::from_secs(FIRST_FIX_SECS + offset)
}

fn chunked_file(points: &[NavPoint]) -> LoadedFile {
    let file = gt_test_utils::build_file("bench.gtd", points, FileParts::default());
    assert!(
        file.tracks
            .first()
            .is_some_and(|track| !track.lod.full_point_chunks().is_empty()),
        "benchmark track must have full point chunks"
    );
    file
}

fn nav_points(count: usize) -> Vec<NavPoint> {
    let start = at_second(0);
    (0..count)
        .map(|index| {
            fixtures::nav_point(
                start + SignedDuration::from_secs(index as i64),
                Latitude::new(55.0),
                Longitude::new(12.0 + index as f64 * 0.0001),
                FixKind::Measured,
            )
        })
        .collect()
}

fn off_scale_points(count: usize, host_ahead: SignedDuration) -> Vec<NavPoint> {
    let start = at_second(0);
    (0..count)
        .map(|index| {
            let time = start + SignedDuration::from_secs(index as i64);
            let tpv = TimePositionVelocity::builder()
                .time(GpsTime::from_utc(time))
                .sys_time(SysTime::from_utc(time + host_ahead))
                .lat(Latitude::new(55.0))
                .lon(Longitude::new(12.0 + index as f64 * 0.0001))
                .build();
            NavPoint::new(tpv, None)
        })
        .collect()
}

fn anomaly_file(count: usize) -> LoadedFile {
    let points: Vec<NavPoint> = nav_points(count)
        .into_iter()
        .map(|point| {
            let report = Satellites::new(
                Some(point.tpv.time()),
                None,
                vec![
                    Satellite::new(
                        Constellation::Gps,
                        1,
                        Some(45.0),
                        Some(120.0),
                        Some(38.0),
                        true,
                    ),
                    Satellite::new(
                        Constellation::Gps,
                        2,
                        Some(5.0),
                        Some(210.0),
                        Some(30.0),
                        true,
                    ),
                ],
            );
            NavPoint::new(point.tpv, Some(report))
        })
        .collect();
    gt_test_utils::loaded_file_with_tracks(vec![gt_test_utils::loaded_track_with_points(points)])
}

fn bench_unsnapped_hover(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("plot_unsnapped_hover");
    for &size in TrackSize::VARIANTS {
        let count = size.count();
        let points = nav_points(count);
        let files = [chunked_file(&points)];
        let target_index = count / 2;
        let target = at_second(target_index as i64);
        let window_start = at_second((target_index - count / 20) as i64);
        let window_end = at_second((target_index + count / 20) as i64);
        let filter = GlobalFilter::default().with_time_bounds(Some(window_start), Some(window_end));

        group.throughput(Throughput::Elements(count as u64));
        for &mode in HoverFilter::VARIANTS {
            let case = benchmark_case_name!("find_closest_tpv_matching", mode, size);
            let run = || match mode {
                HoverFilter::Unfiltered => {
                    gt_plot::find_closest_tpv_matching(hint::black_box(&files), target, |_| {
                        Some(|_| true)
                    })
                }
                HoverFilter::TimeWindowed => gt_plot::find_closest_tpv_matching(
                    hint::black_box(&files),
                    target,
                    |track_ref| {
                        let track = track_ref.resolve(&files)?;
                        Some(move |point: PointIdx| {
                            point.get(&track.points).is_some_and(|fix| {
                                gt_filter::point_passes_time_filter(fix.tpv.time().utc(), &filter)
                            })
                        })
                    },
                ),
            };
            assert_eq!(
                run(),
                Some((
                    FileIdx::new(0),
                    TrackIdx::new(0),
                    PointIdx::new(target_index)
                )),
                "{case}"
            );
            group.bench_function(&case, |bencher| bencher.iter(&run));
        }
    }
    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup requires fixture track series and snap error caches"
)]
fn bench_overlays(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("plot_overlays");
    let start_x = FIRST_FIX_SECS as f64;
    let track = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));

    for &size in OverlaySize::VARIANTS {
        let count = size.count();
        let end_x = start_x + (count - 1) as f64;
        let mid_x = start_x + (count / 2) as f64;
        group.throughput(Throughput::Elements(count as u64));

        let off_scale_points = off_scale_points(count, SignedDuration::from_hours(48));
        let off_scale_file =
            gt_test_utils::loaded_file_with_tracks(vec![gt_test_utils::loaded_track_with_points(
                off_scale_points,
            )]);
        let off_scale_series = PlotTrackSeriesBench::from_file(&off_scale_file)
            .expect("fixture file has one off-scale track series");
        let clock_frame = OverlayFrameBench::new(PlotBoundsBench {
            x: start_x..=end_x,
            y: -100.0..=100.0,
        });

        let clock_case = benchmark_case_name!("clock_offset_overlay", size);
        let (hovered, shapes) = clock_frame.run_clock_offset_overlay(&off_scale_series, mid_x);
        assert!(hovered, "{clock_case} must hit a marker");
        assert!(shapes > 0, "{clock_case} must paint shapes");
        group.bench_function(&clock_case, |bencher| {
            bencher.iter(|| {
                clock_frame.run_clock_offset_overlay(
                    hint::black_box(&off_scale_series),
                    hint::black_box(mid_x),
                )
            });
        });

        let disjoint = GlobalFilter::default().with_time_bounds(
            Some(at_second(count as i64 + 1_000)),
            Some(at_second(count as i64 + 2_000)),
        );
        let interior = GlobalFilter::default().with_time_bounds(
            Some(at_second((count / 2) as i64)),
            Some(at_second((count / 2 + 10) as i64)),
        );
        let samples_case = benchmark_case_name!("clock_delta_has_samples_in", size);
        assert!(
            off_scale_series.has_clock_delta_in(&interior),
            "{samples_case} interior"
        );
        assert!(
            !off_scale_series.has_clock_delta_in(&disjoint),
            "{samples_case} disjoint"
        );
        group.bench_function(&samples_case, |bencher| {
            bencher.iter(|| off_scale_series.has_clock_delta_in(hint::black_box(&disjoint)));
        });

        let sorted_points: Vec<PlotPoint> = (0..count)
            .map(|index| PlotPoint::new(start_x + index as f64, 0.0))
            .collect();
        let hover_frame = OverlayFrameBench::new(PlotBoundsBench {
            x: start_x..=end_x,
            y: -10.0..=10.0,
        });
        let hover_case = benchmark_case_name!("sorted_marker_hover", size);
        assert_eq!(
            hover_frame.run_sorted_hover_lookup(&sorted_points, mid_x),
            Some(mid_x),
            "{hover_case}"
        );
        group.bench_function(&hover_case, |bencher| {
            bencher.iter(|| {
                hover_frame.run_sorted_hover_lookup(
                    hint::black_box(&sorted_points),
                    hint::black_box(mid_x),
                )
            });
        });
    }

    let anomaly_count = 10_000;
    let anomaly_end_x = start_x + (anomaly_count - 1) as f64;
    let anomaly_mid_x = start_x + (anomaly_count / 2) as f64;
    let anomaly_file = anomaly_file(anomaly_count);
    let anomaly_series = PlotTrackSeriesBench::from_file(&anomaly_file)
        .expect("fixture file has one anomaly track series");
    assert_eq!(anomaly_series.anomaly_count(), anomaly_count);
    let anomaly_frame = OverlayFrameBench::new(PlotBoundsBench {
        x: start_x..=anomaly_end_x,
        y: 0.0..=100.0,
    });
    let anomaly_hover = PlotPoint::new(anomaly_mid_x, 100.0);
    let (hovered, shapes) = anomaly_frame.run_util_anomaly_overlay(&anomaly_series, anomaly_hover);
    assert!(hovered, "util_anomaly_overlay must hit an anomaly");
    assert!(shapes > 0, "util_anomaly_overlay must paint shapes");
    group.throughput(Throughput::Elements(anomaly_count as u64));
    group.bench_function("util_anomaly_overlay/10000", |bencher| {
        bencher.iter(|| {
            anomaly_frame.run_util_anomaly_overlay(
                hint::black_box(&anomaly_series),
                hint::black_box(anomaly_hover),
            )
        });
    });

    let snap = SnapErrorBench::unsnapped_series(track, start_x, anomaly_count)
        .expect("fixture snap error cache has one track entry");
    let snap_frame = OverlayFrameBench::new(PlotBoundsBench {
        x: start_x..=anomaly_end_x,
        y: -10.0..=10.0,
    });
    let (hovered, shapes) = snap_frame.run_snap_error_overlay(&snap, anomaly_mid_x);
    assert!(hovered, "snap_error_overlay must hit an unsnapped point");
    assert!(shapes > 0, "snap_error_overlay must paint shapes");
    group.bench_function("snap_error_overlay/10000", |bencher| {
        bencher.iter(|| {
            snap_frame
                .run_snap_error_overlay(hint::black_box(&snap), hint::black_box(anomaly_mid_x))
        });
    });

    group.finish();
}

fn bench_archive_availability(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("plot_archive_availability");
    let track = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));
    let tracks = [track];

    for &size in TrackSize::VARIANTS {
        let count = size.count();
        let series = benchmark_support::hp30_only_geomagnetic_series(track, count);
        let case = benchmark_case_name!("geomagnetic_availability_hp30_only", size);
        assert_eq!(
            benchmark_support::geomagnetic_availability(&tracks, &series),
            (true, false),
            "{case}"
        );
        group.throughput(Throughput::Elements(count as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter(|| {
                benchmark_support::geomagnetic_availability(
                    hint::black_box(&tracks),
                    hint::black_box(&series),
                )
            });
        });
    }
    group.finish();
}

const FIRST_FIX_SECS: i64 = 1_705_320_000;

benchmark_entry_point!(
    bench_unsnapped_hover,
    bench_overlays,
    bench_archive_availability,
);
