//! Throughput of building track series and refreshing analysis-dependent series
//! on multi-constellation tracks.

use std::hint;

use criterion::{BatchSize, Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_plot::{AnalysisConfig, PlotState};
use gt_types::fixtures;
use gt_types::{FileIdx, LoadedFile, MetricKind, TrackIdx, TrackRef};
use jiff::{SignedDuration, Timestamp};

#[derive(Clone, Copy)]
enum TrackSize {
    Points10000,
    Points50000,
}

impl TrackSize {
    const fn count(self) -> usize {
        match self {
            Self::Points10000 => 10_000,
            Self::Points50000 => 50_000,
        }
    }
}

impl WorkloadAxis for TrackSize {
    const VARIANTS: &'static [Self] = &[Self::Points10000, Self::Points50000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Points10000 => "10000",
            Self::Points50000 => "50000",
        }
    }
}

fn synthetic_file(point_count: usize) -> LoadedFile {
    let start = Timestamp::UNIX_EPOCH + SignedDuration::from_secs(BASE_UNIX_SECS);
    let points = fixtures::multi_constellation_track(start, point_count);
    gt_test_utils::loaded_file_with_tracks(vec![gt_test_utils::loaded_track_with_points(points)])
}

fn bench_series_build(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("plot_series_build");
    group.sample_size(10);
    let initial_config = AnalysisConfig::default();
    let updated_config = AnalysisConfig {
        elevation_mask_deg: 20.0,
        ..initial_config
    };
    let track = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));

    for &size in TrackSize::VARIANTS {
        let count = size.count();
        let file = synthetic_file(count);
        let mid_time =
            Timestamp::UNIX_EPOCH + SignedDuration::from_secs(BASE_UNIX_SECS + (count / 2) as i64);

        let build_case = benchmark_case_name!("prepare_file_series", size);
        let mut check_state = PlotState::default();
        check_state.integrate_file(0, gt_plot::prepare_file_series(&file, initial_config));
        for kind in [
            MetricKind::SatsFix,
            MetricKind::SatsSeen,
            MetricKind::UtilAll,
            MetricKind::SlipAll,
            MetricKind::Hdop,
        ] {
            assert!(
                check_state
                    .resolve_metric_value(track, kind, mid_time)
                    .is_some(),
                "{build_case} populates {kind:?}"
            );
        }

        let files = [file];
        let refresh_case = benchmark_case_name!("set_analysis", size);
        check_state.set_analysis(&files, updated_config);
        assert!(
            check_state
                .resolve_metric_value(track, MetricKind::UtilAll, mid_time)
                .is_some(),
            "{refresh_case} refreshes utilization series"
        );
        assert!(
            check_state
                .resolve_metric_value(track, MetricKind::SlipAll, mid_time)
                .is_some(),
            "{refresh_case} refreshes slip series"
        );
        drop(check_state);

        let [file] = &files;
        group.throughput(Throughput::Elements(count as u64));
        group.bench_function(&build_case, |bencher| {
            bencher.iter_with_large_drop(|| {
                gt_plot::prepare_file_series(hint::black_box(file), initial_config)
            });
        });

        group.bench_function(&refresh_case, |bencher| {
            bencher.iter_batched(
                || {
                    let mut state = PlotState::default();
                    state.integrate_file(0, gt_plot::prepare_file_series(file, initial_config));
                    state
                },
                |mut state| {
                    state.set_analysis(hint::black_box(&files), updated_config);
                    state
                },
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

const BASE_UNIX_SECS: i64 = 1_748_000_000;

benchmark_entry_point!(bench_series_build);
