//! Throughput of track assembly, LOD generation, satellite label selection, and spatial index
//! building.

use std::f64::consts::TAU;
use std::hint;
use std::path::PathBuf;

use criterion::{BatchSize, Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_track_builder::{FileMeta, SegmentationConfig, SpatialIndex};
use gt_types::coordinates::{Latitude, Longitude};
use gt_types::fixtures::{self, FixKind, SatelliteCounts};
use gt_types::nav_point::NavPoint;
use gt_types::time_types::GpsTime;
use gt_types::track::FileSource;
use jiff::{SignedDuration, Timestamp};

#[derive(Clone, Copy)]
enum TrackLayout {
    MultiTrack,
    SingleTrack,
}

impl TrackLayout {
    const fn track_count(self) -> usize {
        match self {
            Self::SingleTrack => 1,
            Self::MultiTrack => MULTI_TRACK_COUNT,
        }
    }

    fn build_points(self) -> Vec<NavPoint> {
        let track_count = self.track_count();
        let per_track = TOTAL_FIXES / track_count;
        let mut points = Vec::with_capacity(TOTAL_FIXES);
        let mut clock = Timestamp::from_second(BASE_UNIX_SECS).unwrap_or(Timestamp::UNIX_EPOCH);

        for track_index in 0..track_count {
            if track_index > 0 {
                clock += SignedDuration::from_secs(INTER_TRACK_GAP_SECS);
            }
            for step in 0..per_track {
                let global_index = track_index * per_track + step;
                let t = step as f64 / per_track.max(1) as f64;
                let lat = 55.6 + 0.05 * (t * 4.0 * TAU).sin() + (track_index as f64) * 0.01;
                let lon = 12.5 + 0.08 * t + 0.02 * (t * 9.0 * TAU).cos();
                let point = if step > 0 && step % 500 == 0 {
                    fixtures::nav_point(
                        clock,
                        Latitude::new(lat),
                        Longitude::new(lon),
                        FixKind::GhostWithoutSatellitesInFix,
                    )
                } else {
                    let in_fix = match (global_index / 40) % 4 {
                        0 => 14,
                        1 => 11,
                        2 => 7,
                        _ => 12,
                    };
                    let report = fixtures::satellite_report(
                        Some(GpsTime::from_utc(clock)),
                        SatelliteCounts {
                            in_fix,
                            in_view_only: 4,
                        },
                    );
                    fixtures::nav_point_with_report(
                        clock,
                        Latitude::new(lat),
                        Longitude::new(lon),
                        report,
                    )
                };
                points.push(point);
                clock += SignedDuration::from_secs(1);
            }
        }
        points
    }
}

impl WorkloadAxis for TrackLayout {
    const VARIANTS: &'static [Self] = &[Self::SingleTrack, Self::MultiTrack];

    fn case_label(self) -> &'static str {
        match self {
            Self::MultiTrack => "multi_track_8x2500",
            Self::SingleTrack => "single_track_20000",
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies synthetic file builds"
)]
fn bench_track_build(criterion: &mut Criterion) {
    let config = SegmentationConfig::default();
    let mut group = criterion.benchmark_group("track_build");
    group.sample_size(15);
    group.throughput(Throughput::Elements(TOTAL_FIXES as u64));

    for &layout in TrackLayout::VARIANTS {
        let points = layout.build_points();
        let case = benchmark_case_name!("build_loaded_file", layout);
        let built = gt_track_builder::build_loaded_file(
            "bench.gtd".to_owned(),
            &points,
            &[],
            Vec::new(),
            Vec::new(),
            &[],
            &config,
            FileSource::GtdPath(PathBuf::from("bench.gtd")),
            FileMeta::default(),
            Vec::new(),
        );
        assert_eq!(built.tracks.len(), layout.track_count(), "{case} tracks");
        let built_points: usize = built.tracks.iter().map(|t| t.points.len()).sum();
        assert_eq!(built_points, TOTAL_FIXES, "{case} total points");
        assert!(
            built
                .tracks
                .first()
                .expect("at least one track")
                .geometry
                .measured()
                .is_some(),
            "{case} measured geometry"
        );
        drop(built);

        group.bench_function(&case, |bencher| {
            bencher.iter_batched(
                || points.clone(),
                |owned_points| {
                    let loaded = gt_track_builder::build_loaded_file(
                        "bench.gtd".to_owned(),
                        &owned_points,
                        &[],
                        Vec::new(),
                        Vec::new(),
                        &[],
                        &config,
                        FileSource::GtdPath(PathBuf::from("bench.gtd")),
                        FileMeta::default(),
                        Vec::new(),
                    );
                    (loaded, owned_points)
                },
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup verifies synthetic track builds with geometry"
)]
fn bench_track_substeps(criterion: &mut Criterion) {
    let config = SegmentationConfig::default();
    let points = TrackLayout::SingleTrack.build_points();
    let built = gt_track_builder::build_loaded_file(
        "bench.gtd".to_owned(),
        &points,
        &[],
        Vec::new(),
        Vec::new(),
        &[],
        &config,
        FileSource::GtdPath(PathBuf::from("bench.gtd")),
        FileMeta::default(),
        Vec::new(),
    );
    let track = built.tracks.first().expect("single track");
    let placed = track.placed_points().expect("track has measured geometry");

    let lod = gt_track_builder::build_track_lod(placed);
    assert!(!lod.full_point_chunks().is_empty(), "lod chunks");
    drop(lod);

    let anchors = gt_track_builder::build_sat_label_anchors(placed);
    assert!(!anchors.is_empty(), "sat label anchors");
    drop(anchors);

    let files = [built];
    let index = SpatialIndex::build(&files);
    assert_eq!(index.fixes.size(), TOTAL_FIXES, "spatial index fixes");
    drop(index);

    let mut group = criterion.benchmark_group("track_substeps");
    group.sample_size(20);
    group.throughput(Throughput::Elements(TOTAL_FIXES as u64));

    group.bench_function("build_track_lod/20000", |bencher| {
        let placed = files
            .first()
            .and_then(|file| file.tracks.first())
            .and_then(|t| t.placed_points())
            .expect("single track placed points");
        bencher.iter_with_large_drop(|| gt_track_builder::build_track_lod(hint::black_box(placed)));
    });

    group.bench_function("build_sat_label_anchors/20000", |bencher| {
        let placed = files
            .first()
            .and_then(|file| file.tracks.first())
            .and_then(|t| t.placed_points())
            .expect("single track placed points");
        bencher.iter_with_large_drop(|| {
            gt_track_builder::build_sat_label_anchors(hint::black_box(placed))
        });
    });

    group.bench_function("spatial_index_build/20000", |bencher| {
        bencher.iter_with_large_drop(|| SpatialIndex::build(hint::black_box(&files)));
    });

    group.finish();
}

const BASE_UNIX_SECS: i64 = 1_748_000_000;
const INTER_TRACK_GAP_SECS: i64 = 600;
const MULTI_TRACK_COUNT: usize = 8;
const TOTAL_FIXES: usize = 20_000;

benchmark_entry_point!(bench_track_build, bench_track_substeps);
