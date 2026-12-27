//! Architectural baselines for map visibility, frame planning, counts, and fit scans.

use std::hint;
use std::iter;
use std::ops::Range;
use std::sync::Arc;

use criterion::{Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_filter::GlobalFilter;
use gt_loaded_files::{FileHistory, LoadedFiles};
use gt_map::benchmark_support::{self, CountsBench, FramePlanBench, FramePlanInputs};
use gt_map::test_util;
use gt_track_builder::SpatialIndex;
use gt_types::{
    DataCategory, FileIdx, FixRef, LoadedFile, MercPoint, NavPoint, PointIdx, SolutionState,
    SpatialPoint, TrackIdx,
};
use gt_ui_types::{
    DisplayCategory, DisplayMask, DrawLayer, EventMarkerVisibility, GeneratedMarkerVisibility,
    MapElementRef, QueryMatches, TrackDataVisibility, TrackRanges,
};

#[derive(Clone, Copy)]
enum RecordingShape {
    Tracks1024Points100,
    Tracks128Points100,
    Tracks128Points10000,
    Tracks8Points100,
}

impl RecordingShape {
    const fn track_count(self) -> usize {
        match self {
            Self::Tracks8Points100 => 8,
            Self::Tracks128Points100 | Self::Tracks128Points10000 => 128,
            Self::Tracks1024Points100 => 1_024,
        }
    }

    const fn points_per_track(self) -> usize {
        match self {
            Self::Tracks8Points100 | Self::Tracks128Points100 | Self::Tracks1024Points100 => 100,
            Self::Tracks128Points10000 => 10_000,
        }
    }
}

impl WorkloadAxis for RecordingShape {
    const VARIANTS: &'static [Self] = &[
        Self::Tracks8Points100,
        Self::Tracks128Points100,
        Self::Tracks1024Points100,
        Self::Tracks128Points10000,
    ];

    fn case_label(self) -> &'static str {
        match self {
            Self::Tracks8Points100 => "8_tracks_100_points",
            Self::Tracks128Points100 => "128_tracks_100_points",
            Self::Tracks1024Points100 => "1024_tracks_100_points",
            Self::Tracks128Points10000 => "128_tracks_10000_points",
        }
    }
}

#[derive(Clone, Copy)]
enum NearestScenario {
    EightHiddenThenVisible,
    VisibleFirst,
}

impl NearestScenario {
    fn expected_point_index(self) -> PointIdx {
        match self {
            Self::VisibleFirst => PointIdx::new(0),
            Self::EightHiddenThenVisible => PointIdx::new(8),
        }
    }
}

impl WorkloadAxis for NearestScenario {
    const VARIANTS: &'static [Self] = &[Self::VisibleFirst, Self::EightHiddenThenVisible];

    fn case_label(self) -> &'static str {
        match self {
            Self::VisibleFirst => "visible_first",
            Self::EightHiddenThenVisible => "8_hidden_then_visible",
        }
    }
}

#[derive(Clone, Copy)]
enum CandidatesPerTrack {
    Count1,
    Count64,
    Count8,
}

impl CandidatesPerTrack {
    const fn value(self) -> usize {
        match self {
            Self::Count1 => 1,
            Self::Count8 => 8,
            Self::Count64 => 64,
        }
    }
}

impl WorkloadAxis for CandidatesPerTrack {
    const VARIANTS: &'static [Self] = &[Self::Count1, Self::Count8, Self::Count64];

    fn case_label(self) -> &'static str {
        match self {
            Self::Count1 => "1",
            Self::Count8 => "8",
            Self::Count64 => "64",
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark fixture builder requires a non-empty synthetic recording"
)]
fn recording_with_tracks(track_count: usize, points_per_track: usize) -> Vec<LoadedFile> {
    let mut files = test_util::a_recording_of(points_per_track, TRACK_STEP_DEGREES);
    let file = files
        .first_mut()
        .expect("a_recording_of always creates one file");
    let template = file
        .tracks
        .first()
        .cloned()
        .expect("a positive point count creates one track");
    file.tracks = (0..track_count)
        .map(|index| {
            let mut track = template.clone();
            track.metadata.index = index + 1;
            track
        })
        .collect();
    files
}

fn first_tpv_point(track_index: TrackIdx) -> SpatialPoint {
    SpatialPoint {
        merc: MercPoint { x: 0.0, y: 0.0 },
        file_index: FileIdx::new(0),
        track_index,
        point_index: PointIdx::new(0),
        category: DataCategory::Tpv,
    }
}

fn assert_first_and_last_track_visible(case: &str, plan: &FramePlanBench<'_>, track_count: usize) {
    assert!(
        plan.spatial_point_visible(&first_tpv_point(TrackIdx::new(0))),
        "{case} first track visible"
    );
    assert!(
        plan.spatial_point_visible(&first_tpv_point(TrackIdx::new(track_count - 1))),
        "{case} last track visible"
    );
}

fn bench_frame_policy_scaling(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("frame_policy");
    for &shape in RecordingShape::VARIANTS {
        let track_count = shape.track_count();
        let files = recording_with_tracks(track_count, shape.points_per_track());
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let generated_visibility = GeneratedMarkerVisibility::default();
        let event_visibility = EventMarkerVisibility::default();
        let inputs = FramePlanInputs::new(
            &files,
            &visibility,
            &filter,
            None,
            &generated_visibility,
            &event_visibility,
            DisplayMask::default(),
        );
        let case = benchmark_case_name!("compile", shape);
        let plan = benchmark_support::compile_frame_plan(inputs, BENCH_ZOOM);
        assert_first_and_last_track_visible(&case, &plan, track_count);

        group.throughput(Throughput::Elements(track_count as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| {
                benchmark_support::compile_frame_plan(hint::black_box(inputs), BENCH_ZOOM)
            });
        });
    }
    group.finish();
}

fn hidden_range(range: Range<usize>) -> QueryMatches {
    QueryMatches {
        hidden: TrackRanges::from_iter([(test_util::track0(), iter::once(range).collect())]),
        ..QueryMatches::default()
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup asserts fixed fixture structure"
)]
fn bench_candidate_resolution(criterion: &mut Criterion) {
    let mut files = vec![test_util::a_recording_with_every_marker_kind()];
    let track = files
        .first_mut()
        .and_then(|file| file.tracks.first_mut())
        .expect("the marker fixture has one track");
    let ghost_point = Arc::make_mut(&mut track.points)
        .get_mut(2)
        .expect("the marker fixture has at least three fixes");
    ghost_point.navigation.state = Some(SolutionState::NoFix);

    let track = files
        .first()
        .and_then(|file| file.tracks.first())
        .expect("the marker fixture has one track");
    let measured_index = track
        .points
        .iter()
        .position(|point| !point.is_navigation_estimate())
        .expect("the marker fixture has a measured fix");
    let ghost_index = track
        .points
        .iter()
        .position(NavPoint::is_navigation_estimate)
        .expect("the marker fixture has a ghost fix");
    let outside_time_index = 20;
    let time_end = track
        .points
        .get(10)
        .expect("the marker fixture has more than ten fixes")
        .tpv
        .time()
        .utc();
    let generated_kind = track
        .generated_markers
        .first()
        .expect("the marker fixture has a generated marker")
        .kind
        .tag();
    let event_path = &track
        .event_markers
        .first()
        .expect("the marker fixture has an event marker")
        .variant_path;
    let event_parent = event_path
        .split('/')
        .next()
        .expect("the fixture event path is non-empty")
        .to_owned();

    let visibility = TrackDataVisibility::from_loaded(&files);
    let mut generated_visibility = GeneratedMarkerVisibility::default();
    generated_visibility.set_hidden(test_util::track0(), iter::once(generated_kind));
    let mut event_visibility = EventMarkerVisibility::default();
    event_visibility.set_hidden(test_util::track0(), iter::once(event_parent));
    let filter = GlobalFilter::default().with_time_bounds(None, Some(time_end));
    let query_matches = hidden_range(measured_index..measured_index + 1);
    let spatial_index = SpatialIndex::build(&files);
    let plan = benchmark_support::compile_frame_plan(
        FramePlanInputs::new(
            &files,
            &visibility,
            &filter,
            Some(&query_matches),
            &generated_visibility,
            &event_visibility,
            DisplayMask::default(),
        ),
        BENCH_ZOOM,
    );
    let candidate = |category, index| {
        *spatial_index
            .points()
            .find(|point| point.category == category && point.point_index.as_usize() == index)
            .expect("benchmark candidate is indexed")
    };
    let workload = [
        candidate(DataCategory::Tpv, measured_index + 1),
        candidate(DataCategory::Tpv, measured_index),
        candidate(DataCategory::Tpv, ghost_index),
        candidate(DataCategory::Tpv, outside_time_index),
        candidate(DataCategory::CustomMarker, 0),
        candidate(DataCategory::GeneratedMarker, 0),
        candidate(DataCategory::EventMarker, 0),
    ];

    let resolved = workload.map(|point| plan.spatial_point_visible(&point));
    assert_eq!(
        resolved,
        [true, false, true, false, true, false, false],
        "{MIXED_CANDIDATES_CASE} mixed candidate visibility"
    );

    let mut group = criterion.benchmark_group("candidate_resolution");
    group.throughput(Throughput::Elements(workload.len() as u64));
    group.bench_function(MIXED_CANDIDATES_CASE, |bencher| {
        bencher.iter(|| {
            let mut visible = 0_usize;
            for point in hint::black_box(&workload) {
                visible += usize::from(plan.spatial_point_visible(point));
            }
            visible
        });
    });
    group.finish();
}

fn data_point_ref(point: &SpatialPoint) -> MapElementRef {
    MapElementRef::Fix(FixRef::new(point.track_ref(), point.point_index))
}

fn nearest_visible_fix(
    spatial_index: &SpatialIndex,
    cursor: [f64; 2],
    plan: &FramePlanBench<'_>,
) -> Option<MapElementRef> {
    spatial_index
        .fixes
        .nearest_neighbor_iter(cursor)
        .find_map(|point| {
            plan.spatial_point_visible(point)
                .then_some(data_point_ref(point))
        })
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup asserts fixed fixture structure"
)]
fn bench_nearest_candidate(criterion: &mut Criterion) {
    let files = test_util::a_recording_of(16, TRACK_STEP_DEGREES);
    let spatial_index = SpatialIndex::build(&files);
    let first = spatial_index
        .fixes
        .iter()
        .find(|point| point.point_index == PointIdx::new(0))
        .expect("the spatial fixture indexes its first fix");
    let cursor = [first.merc.x, first.merc.y];
    let visibility = TrackDataVisibility::from_loaded(&files);
    let event_visibility = EventMarkerVisibility::default();
    let generated_visibility = GeneratedMarkerVisibility::default();
    let filter = GlobalFilter::default();
    let hidden = hidden_range(0..8);

    let mut group = criterion.benchmark_group("nearest_candidate");
    for &scenario in NearestScenario::VARIANTS {
        let query_matches = match scenario {
            NearestScenario::VisibleFirst => None,
            NearestScenario::EightHiddenThenVisible => Some(&hidden),
        };
        let plan = benchmark_support::compile_frame_plan(
            FramePlanInputs::new(
                &files,
                &visibility,
                &filter,
                query_matches,
                &generated_visibility,
                &event_visibility,
                DisplayMask::default(),
            ),
            BENCH_ZOOM,
        );
        let case = benchmark_case_name!("nearest", scenario);
        assert_eq!(
            nearest_visible_fix(&spatial_index, cursor, &plan),
            Some(MapElementRef::Fix(FixRef::new(
                test_util::track0(),
                scenario.expected_point_index(),
            ))),
            "{case} nearest fix"
        );

        group.bench_function(&case, |bencher| {
            bencher.iter(|| nearest_visible_fix(hint::black_box(&spatial_index), cursor, &plan));
        });
    }
    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup asserts fixed fixture structure"
)]
fn bench_scan_and_marker_workloads(criterion: &mut Criterion) {
    let mut files = vec![test_util::a_recording_with_every_marker_kind()];
    let file = files
        .first_mut()
        .expect("the marker fixture has one loaded file");
    let template = file
        .tracks
        .first()
        .cloned()
        .expect("the marker fixture has one track");
    file.tracks = (0..128)
        .map(|_| {
            let mut track = template.clone();
            track.custom_markers = template
                .custom_markers
                .iter()
                .cycle()
                .take(1_000)
                .cloned()
                .collect();
            track.generated_markers = template
                .generated_markers
                .iter()
                .cycle()
                .take(1_000)
                .cloned()
                .collect();
            track.event_markers = template
                .event_markers
                .iter()
                .cycle()
                .take(1_000)
                .cloned()
                .collect();
            track
        })
        .collect();
    let mut loaded_files = LoadedFiles::new();
    for file in files {
        loaded_files.push(file, FileHistory::None);
    }
    let files = loaded_files.files();
    let visibility = TrackDataVisibility::from_loaded(files);
    let filter = GlobalFilter::default();
    let generated = GeneratedMarkerVisibility::default();
    let events = EventMarkerVisibility::default();
    let inputs = FramePlanInputs::new(
        files,
        &visibility,
        &filter,
        None,
        &generated,
        &events,
        DisplayMask::default(),
    );

    let plan = benchmark_support::compile_frame_plan(inputs, BENCH_ZOOM);
    assert_first_and_last_track_visible(MARKER_COMPILE_CASE, &plan, 128);

    let cold_counts = inputs.count_elements();
    assert_eq!(
        cold_counts.get(DisplayCategory::Tracks),
        128,
        "{MARKER_COUNTS_COLD_CASE} track count"
    );
    assert_eq!(
        cold_counts.get(DisplayCategory::CustomMarkers),
        128_000,
        "{MARKER_COUNTS_COLD_CASE} custom marker count"
    );
    assert_eq!(
        cold_counts.get(DisplayCategory::GeneratedMarkers),
        128_000,
        "{MARKER_COUNTS_COLD_CASE} generated marker count"
    );
    assert_eq!(
        cold_counts.get(DisplayCategory::EventMarkers),
        128_000,
        "{MARKER_COUNTS_COLD_CASE} event marker count"
    );

    let mut cache = CountsBench::default();
    assert_eq!(
        cache.get(loaded_files.view(), inputs),
        cold_counts,
        "{MARKER_COUNTS_HIT_CASE} cached counts match cold scan"
    );

    assert!(
        inputs.fit_bounds().is_some(),
        "{MARKER_FIT_CASE} non-empty bounds"
    );

    let mut group = criterion.benchmark_group("marker_heavy");
    group.bench_function(MARKER_COMPILE_CASE, |bencher| {
        bencher.iter_with_large_drop(|| {
            benchmark_support::compile_frame_plan(hint::black_box(inputs), BENCH_ZOOM)
        });
    });
    group.bench_function(MARKER_COUNTS_COLD_CASE, |bencher| {
        bencher.iter(|| hint::black_box(inputs).count_elements());
    });
    group.bench_function(MARKER_COUNTS_HIT_CASE, |bencher| {
        bencher.iter(|| cache.get(loaded_files.view(), hint::black_box(inputs)));
    });
    group.bench_function(MARKER_FIT_CASE, |bencher| {
        bencher.iter(|| hint::black_box(inputs).fit_bounds());
    });
    group.finish();
}

fn bench_query_heavy_policy(criterion: &mut Criterion) {
    let files = recording_with_tracks(8, 1_000);
    let visibility = TrackDataVisibility::from_loaded(&files);
    let filter = GlobalFilter::default();
    let generated = GeneratedMarkerVisibility::default();
    let events = EventMarkerVisibility::default();
    let query = QueryMatches {
        draws: (0..8)
            .map(|color| DrawLayer {
                color,
                ranges: TrackRanges::from_iter([(
                    test_util::track0(),
                    iter::once(0..1_000).collect(),
                )]),
            })
            .collect(),
        ..hidden_range(100..200)
    };
    let inputs = FramePlanInputs::new(
        &files,
        &visibility,
        &filter,
        Some(&query),
        &generated,
        &events,
        DisplayMask::default(),
    );
    let spatial = SpatialIndex::build(&files);
    let candidates: Vec<_> = spatial.points().take(32).copied().collect();
    let plan = benchmark_support::compile_frame_plan(inputs, BENCH_ZOOM);

    let visible_candidates = candidates
        .iter()
        .filter(|point| plan.spatial_point_visible(point))
        .count();
    assert_eq!(candidates.len(), 32, "{QUERY_CANDIDATES_CASE} sample size");
    assert!(
        visible_candidates > 0,
        "{QUERY_CANDIDATES_CASE} visible count"
    );

    let counts = inputs.count_elements();
    assert_eq!(
        counts.get(DisplayCategory::Tracks),
        8,
        "{QUERY_COUNT_CASE} track count"
    );
    assert_eq!(
        counts.get(DisplayCategory::TrackPoints),
        7_900,
        "{QUERY_COUNT_CASE} visible point count"
    );
    assert_eq!(
        counts.get(DisplayCategory::QueryHighlights),
        8,
        "{QUERY_COUNT_CASE} highlighted range count"
    );

    let mut group = criterion.benchmark_group("query_heavy");
    group.bench_function(QUERY_CANDIDATES_CASE, |bencher| {
        bencher.iter(|| {
            let mut visible = 0_usize;
            for point in hint::black_box(&candidates) {
                visible += usize::from(plan.spatial_point_visible(point));
            }
            visible
        });
    });
    group.bench_function(QUERY_COUNT_CASE, |bencher| {
        bencher.iter(|| hint::black_box(inputs).count_elements());
    });
    group.finish();
}

fn bench_preparation_and_candidates(criterion: &mut Criterion) {
    let files = recording_with_tracks(128, 100);
    let visibility = TrackDataVisibility::from_loaded(&files);
    let filter = GlobalFilter::default();
    let generated = GeneratedMarkerVisibility::default();
    let events = EventMarkerVisibility::default();
    let spatial = SpatialIndex::build(&files);
    let inputs = FramePlanInputs::new(
        &files,
        &visibility,
        &filter,
        None,
        &generated,
        &events,
        DisplayMask::default(),
    );
    let mut group = criterion.benchmark_group("preparation_and_candidates");
    for &candidates_per_track in CandidatesPerTrack::VARIANTS {
        let limit = candidates_per_track.value();
        let candidates: Vec<_> = spatial
            .points()
            .filter(|point| {
                point.category == DataCategory::Tpv && point.point_index.as_usize() < limit
            })
            .copied()
            .collect();
        let case = benchmark_case_name!("compile_and_resolve", candidates_per_track);
        assert_eq!(candidates.len(), 128 * limit, "{case} candidate count");
        let plan = benchmark_support::compile_frame_plan(inputs, BENCH_ZOOM);
        let visible = candidates
            .iter()
            .filter(|point| plan.spatial_point_visible(point))
            .count();
        assert_eq!(visible, candidates.len(), "{case} all candidates visible");

        group.throughput(Throughput::Elements(candidates.len() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| {
                let plan =
                    benchmark_support::compile_frame_plan(hint::black_box(inputs), BENCH_ZOOM);
                let mut visible = 0_usize;
                for point in hint::black_box(&candidates) {
                    visible += usize::from(plan.spatial_point_visible(point));
                }
                (plan, visible)
            });
        });
    }
    group.finish();
}

const BENCH_ZOOM: f64 = 15.0;
const TRACK_STEP_DEGREES: f64 = 0.000_01;
const MIXED_CANDIDATES_CASE: &str = "resolve/mixed";
const MARKER_COMPILE_CASE: &str = "compile/128_tracks_3000_markers";
const MARKER_COUNTS_COLD_CASE: &str = "display_counts_cold/128_tracks_3000_markers";
const MARKER_COUNTS_HIT_CASE: &str = "display_counts_hit/128_tracks_3000_markers";
const MARKER_FIT_CASE: &str = "fit_bounds/128_tracks_3000_markers";
const QUERY_CANDIDATES_CASE: &str = "candidates/8_draw_layers";
const QUERY_COUNT_CASE: &str = "count_scan/8_draw_layers";

benchmark_entry_point!(
    bench_frame_policy_scaling,
    bench_candidate_resolution,
    bench_nearest_candidate,
    bench_scan_and_marker_workloads,
    bench_query_heavy_policy,
    bench_preparation_and_candidates,
);
