//! Throughput of satellite utilization, loss-of-lock, and clock-offset
//! analyses over multi-constellation tracks.

use std::hint;

use criterion::{Criterion, Throughput};
use gt_analysis::clock_offset::{self, ClockOffsetPlacement, DEFAULT_EXCURSION_THRESHOLD_S};
use gt_analysis::{
    SlipAnalysisConfig, SlipThresholds, loss_of_lock, robust, satellite_utilization,
};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_types::fixtures;
use jiff::{SignedDuration, Timestamp};

#[derive(Clone, Copy)]
enum EpochCount {
    Epochs10000,
    Epochs50000,
}

impl EpochCount {
    const fn count(self) -> usize {
        match self {
            Self::Epochs10000 => 10_000,
            Self::Epochs50000 => 50_000,
        }
    }
}

impl WorkloadAxis for EpochCount {
    const VARIANTS: &'static [Self] = &[Self::Epochs10000, Self::Epochs50000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Epochs10000 => "10000",
            Self::Epochs50000 => "50000",
        }
    }
}

fn benchmark_start() -> Timestamp {
    Timestamp::UNIX_EPOCH + SignedDuration::from_secs(BASE_UNIX_SECS)
}

fn synthetic_offsets(count: usize) -> Vec<i64> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    (0..count)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            ((state >> 32) as i64) - (1_i64 << 31)
        })
        .collect()
}

fn bench_utilization_epochs(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("satellite_utilization");
    group.sample_size(20);

    for &size in EpochCount::VARIANTS {
        let count = size.count();
        let points = fixtures::multi_constellation_track(benchmark_start(), count);
        let case = benchmark_case_name!("utilization_epochs", size);
        let epochs = satellite_utilization::utilization_epochs(&points, ELEVATION_MASK_DEG);
        assert_eq!(epochs.len(), count, "{case} epoch count");
        assert!(
            epochs.iter().all(|epoch| epoch.rates.all.is_some()),
            "{case} global rates populated"
        );
        assert!(
            epochs.iter().any(|epoch| !epoch.masked.is_empty()),
            "{case} sub-mask anomalies present"
        );
        drop(epochs);

        group.throughput(Throughput::Elements(count as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| {
                satellite_utilization::utilization_epochs(
                    hint::black_box(&points),
                    ELEVATION_MASK_DEG,
                )
            });
        });
    }

    group.finish();
}

fn bench_slip_epochs(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("loss_of_lock");
    group.sample_size(20);
    let config = SlipAnalysisConfig {
        thresholds: SlipThresholds {
            elevation_mask_deg: ELEVATION_MASK_DEG,
            snr_drop_db: SNR_DROP_DB,
        },
        rate_window_min: Some(SLIP_WINDOW_MIN),
    };

    for &size in EpochCount::VARIANTS {
        let count = size.count();
        let points = fixtures::multi_constellation_track(benchmark_start(), count);
        let case = benchmark_case_name!("slip_epochs", size);
        let epochs = loss_of_lock::slip_epochs(&points, config);
        assert_eq!(epochs.len(), count, "{case} epoch count");
        assert!(
            epochs.iter().any(|epoch| !epoch.slips.is_empty()),
            "{case} slips detected"
        );
        assert!(
            epochs.last().is_some_and(|epoch| epoch.rates.all.is_some()),
            "{case} trailing slip rate populated"
        );
        drop(epochs);

        group.throughput(Throughput::Elements(count as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| {
                loss_of_lock::slip_epochs(hint::black_box(&points), config)
            });
        });
    }

    group.finish();
}

fn bench_clock_offset_and_median(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("clock_offset_and_median");
    group.sample_size(20);

    for &size in EpochCount::VARIANTS {
        let count = size.count();
        let points = fixtures::multi_constellation_track(benchmark_start(), count);
        let placement_case = benchmark_case_name!("detect_placement", size);
        let placement = clock_offset::detect_placement(&points, DEFAULT_EXCURSION_THRESHOLD_S);
        assert!(
            matches!(
                &placement,
                ClockOffsetPlacement::BaselineOnScale(excursions) if !excursions.is_empty()
            ),
            "{placement_case} must stay on scale with excursions"
        );
        drop(placement);

        group.throughput(Throughput::Elements(count as u64));
        group.bench_function(&placement_case, |bencher| {
            bencher.iter_with_large_drop(|| {
                clock_offset::detect_placement(
                    hint::black_box(&points),
                    DEFAULT_EXCURSION_THRESHOLD_S,
                )
            });
        });

        let offsets = synthetic_offsets(count);
        let median_case = benchmark_case_name!("median_i64", size);
        assert!(
            robust::median_i64(&offsets).is_some(),
            "{median_case} returns a median"
        );
        group.bench_function(&median_case, |bencher| {
            bencher.iter(|| robust::median_i64(hint::black_box(&offsets)));
        });
    }

    group.finish();
}

const BASE_UNIX_SECS: i64 = 1_748_000_000;
const ELEVATION_MASK_DEG: f32 = 15.0;
const SNR_DROP_DB: f32 = 10.0;
const SLIP_WINDOW_MIN: f32 = 10.0;

benchmark_entry_point!(
    bench_utilization_epochs,
    bench_slip_epochs,
    bench_clock_offset_and_median,
);
