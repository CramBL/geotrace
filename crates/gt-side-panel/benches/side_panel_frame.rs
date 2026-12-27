//! Frame time of [`gt_side_panel::show_side_panel`] with expanded point lists,
//! sparse satellite reports, hierarchical event markers, and off-screen track columns.

use criterion::{Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_filter::GlobalFilter;
use gt_history_types::DatabaseRef;
use gt_loaded_files::{FileHistory, LoadedFiles, RecordingNames};
use gt_side_panel::{
    FilterPanelState, PanelContext, RecordingDetails, SnapCostingTarget, SnapPanelView,
    SnapProgressView, SnapRowView, TreeState,
};
use gt_test_utils::FileParts;
use gt_types::coordinates::{Latitude, Longitude};
use gt_types::fixtures::{self, FixKind, NavPointSpec};
use gt_types::time_types::{EventTime, SysTime};
use gt_types::{
    DataCategory, EventMarker, FileIdx, LoadWarning, LoadedFile, NavPoint, TrackIdx, TrackRef,
};
use gt_ui_types::{DisplayMask, MapHighlight, SkyTrailsRequest, SnapCosting};
use jiff::SignedDuration;
use rustc_hash::FxHashMap;

#[derive(Clone, Copy)]
enum TpvPointCount {
    Points10000,
    Points100000,
}

impl TpvPointCount {
    const fn count(self) -> usize {
        match self {
            Self::Points10000 => 10_000,
            Self::Points100000 => 100_000,
        }
    }
}

impl WorkloadAxis for TpvPointCount {
    const VARIANTS: &'static [Self] = &[Self::Points10000, Self::Points100000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Points10000 => "10000",
            Self::Points100000 => "100000",
        }
    }
}

#[derive(Clone, Copy)]
enum SatelliteTrackPoints {
    Points100000,
    Points50000,
}

impl SatelliteTrackPoints {
    const fn count(self) -> usize {
        match self {
            Self::Points50000 => 50_000,
            Self::Points100000 => 100_000,
        }
    }
}

impl WorkloadAxis for SatelliteTrackPoints {
    const VARIANTS: &'static [Self] = &[Self::Points50000, Self::Points100000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Points50000 => "50000",
            Self::Points100000 => "100000",
        }
    }
}

#[derive(Clone, Copy)]
enum EventMarkerCount {
    Markers10000,
    Markers5000,
}

impl EventMarkerCount {
    const fn count(self) -> usize {
        match self {
            Self::Markers5000 => 5_000,
            Self::Markers10000 => 10_000,
        }
    }
}

impl WorkloadAxis for EventMarkerCount {
    const VARIANTS: &'static [Self] = &[Self::Markers5000, Self::Markers10000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Markers5000 => "500_paths_5000_markers",
            Self::Markers10000 => "500_paths_10000_markers",
        }
    }
}

#[derive(Clone, Copy)]
enum TrackColumnCount {
    Tracks200,
}

impl TrackColumnCount {
    const fn count(self) -> usize {
        match self {
            Self::Tracks200 => 200,
        }
    }
}

impl WorkloadAxis for TrackColumnCount {
    const VARIANTS: &'static [Self] = &[Self::Tracks200];

    fn case_label(self) -> &'static str {
        match self {
            Self::Tracks200 => "200",
        }
    }
}

struct PanelBenchState {
    egui_ctx: egui::Context,
    files: LoadedFiles,
    recording_names: RecordingNames,
    tree: TreeState,
    filter: GlobalFilter,
    filter_state: FilterPanelState,
    highlight: MapHighlight,
    map_center: Option<(f64, f64)>,
    popup_pos: Option<egui::Pos2>,
    zoom_to_visible: bool,
    warnings_request: Option<(String, Vec<LoadWarning>)>,
    shelf_request: Option<DatabaseRef>,
    clear_query_request: bool,
    metadata_request: Option<RecordingDetails>,
    snap_rows: FxHashMap<TrackRef, SnapRowView>,
    snap_progress: SnapProgressView,
    snap_request: Option<TrackRef>,
    snap_visibility_request: Option<TrackRef>,
    snap_costing_request: Option<(SnapCostingTarget, SnapCosting)>,
    sky_trails_request: Option<SkyTrailsRequest>,
}

impl PanelBenchState {
    fn new(file: LoadedFile) -> Self {
        let mut files = LoadedFiles::new();
        files.push(file, FileHistory::None);
        let recording_names = RecordingNames::resolve(files.view(), "{filename}");
        let mut tree = TreeState::new();
        tree.sync_from_loaded_files(files.view());

        let egui_ctx = egui::Context::default();
        gt_ui_theme::install_app_style(&egui_ctx);

        Self {
            egui_ctx,
            files,
            recording_names,
            tree,
            filter: GlobalFilter::default(),
            filter_state: FilterPanelState::default(),
            highlight: MapHighlight::default(),
            map_center: None,
            popup_pos: None,
            zoom_to_visible: false,
            warnings_request: None,
            shelf_request: None,
            clear_query_request: false,
            metadata_request: None,
            snap_rows: FxHashMap::default(),
            snap_progress: SnapProgressView::default(),
            snap_request: None,
            snap_visibility_request: None,
            snap_costing_request: None,
            sky_trails_request: None,
        }
    }

    fn run_frame(&mut self) -> egui::FullOutput {
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(PANEL_WIDTH, PANEL_HEIGHT),
            )),
            ..egui::RawInput::default()
        };
        let mut event = None;
        let mut output = self.egui_ctx.run_ui(raw_input, |ui| {
            let mut ctx = PanelContext {
                loaded_files: self.files.view(),
                tree: &mut self.tree,
                highlight: &mut self.highlight,
                filter: &mut self.filter,
                filter_state: &mut self.filter_state,
                map_center_request: &mut self.map_center,
                popup_pos_request: &mut self.popup_pos,
                query_matches: None,
                zoom_to_visible_request: &mut self.zoom_to_visible,
                warnings_request: &mut self.warnings_request,
                shelf_request: &mut self.shelf_request,
                read_only_recording_history_hover: None,
                clear_query_request: &mut self.clear_query_request,
                display_mask: DisplayMask::default(),
                recording_names: &self.recording_names,
                metadata_request: &mut self.metadata_request,
                snap: SnapPanelView {
                    offline: false,
                    consent_pending: false,
                    rows: &self.snap_rows,
                    costing_choices: &[],
                    progress: &self.snap_progress,
                },
                snap_request: &mut self.snap_request,
                snap_visibility_request: &mut self.snap_visibility_request,
                snap_costing_request: &mut self.snap_costing_request,
                sky_trails_request: &mut self.sky_trails_request,
            };
            event = gt_side_panel::show_side_panel(ui, &mut ctx);
        });
        assert!(
            event.is_none(),
            "benchmark frame must not emit panel events"
        );
        // Drop without a painter panics if texture updates remain unapplied.
        output.textures_delta.clear();
        output
    }

    fn expand_category(&mut self, category: DataCategory) {
        let file = FileIdx::new(0);
        let track = TrackRef::new(file, TrackIdx::new(0));
        self.tree.toggle_expand_file(file);
        self.tree.toggle_expand_track(track);
        self.tree.toggle_category_expanded(track, category);
    }

    fn warm_up(&mut self, case: &str) {
        let _ = self.run_frame();
        let output = self.run_frame();
        assert!(!output.shapes.is_empty(), "{case} rendered shapes");
        let text_shapes = output
            .shapes
            .iter()
            .filter(|clipped| matches!(clipped.shape, egui::Shape::Text(_)))
            .count();
        assert!(text_shapes > 0, "{case} rendered text shapes");
    }
}

fn hierarchical_event_markers(count: usize) -> Vec<EventMarker> {
    let start = fixtures::utc_instant(2026, 1, 1, 12, 0);
    let unique_paths: Vec<String> = (0..EVENT_SUBSYSTEMS)
        .flat_map(|subsystem| {
            (0..EVENT_GROUPS_PER_SUBSYSTEM).flat_map(move |group| {
                (0..EVENT_LEAVES_PER_GROUP)
                    .map(move |leaf| format!("sys_{subsystem:02}/grp_{group:02}/evt_{leaf:02}"))
            })
        })
        .collect();
    assert_eq!(unique_paths.len(), EXPECTED_UNIQUE_EVENT_PATHS);
    (0..count)
        .map(|index| {
            let path = unique_paths
                .get(index % unique_paths.len())
                .cloned()
                .unwrap_or_default();
            EventMarker::new(
                EventTime::new(
                    SysTime::from_utc(
                        start + SignedDuration::from_secs((index % EVENT_SPAN_SECS) as i64),
                    ),
                    None,
                ),
                path,
                None,
                Latitude::new(55.0),
                Longitude::new(12.0),
            )
        })
        .collect()
}

fn multi_track_points(track_count: usize) -> Vec<NavPoint> {
    let start = fixtures::utc_instant(2026, 1, 1, 12, 0);
    let mut points = Vec::with_capacity(track_count * POINTS_PER_COLUMN_TRACK);
    for track_index in 0..track_count {
        let track_start = start + SignedDuration::from_secs((track_index as i64) * TRACK_GAP_SECS);
        points.extend(fixtures::nav_points_from(
            track_start,
            POINTS_PER_COLUMN_TRACK,
            1,
        ));
    }
    points
}

fn bench_expanded_tpv(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("side_panel_expanded_tpv");
    group.sample_size(10);

    for &size in TpvPointCount::VARIANTS {
        let points = fixtures::nav_points_from_specs(
            fixtures::utc_instant(2026, 1, 1, 12, 0),
            size.count(),
            FIX_STEP_MS,
            |_| NavPointSpec {
                fix: FixKind::GhostWithoutHeading,
                eph_m: None,
            },
        );
        let file = gt_test_utils::build_file("tpv_bench.gtd", &points, FileParts::default());
        assert_eq!(file.tracks.len(), 1);
        assert_eq!(
            file.tracks.first().map(|t| t.points.len()),
            Some(size.count())
        );

        let mut state = PanelBenchState::new(file);
        state.expand_category(DataCategory::Tpv);
        let case = benchmark_case_name!("tpv", size);
        state.warm_up(&case);

        group.throughput(Throughput::Elements(size.count() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| state.run_frame());
        });
    }

    group.finish();
}

fn bench_expanded_satellite_reports(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("side_panel_expanded_satellite_reports");
    group.sample_size(10);

    for &size in SatelliteTrackPoints::VARIANTS {
        let points = fixtures::nav_points_from_specs(
            fixtures::utc_instant(2026, 1, 1, 12, 0),
            size.count(),
            FIX_STEP_MS,
            |index| NavPointSpec {
                fix: if index % SATELLITE_REPORT_STRIDE == 0 {
                    FixKind::Measured
                } else {
                    FixKind::GhostWithoutHeading
                },
                eph_m: None,
            },
        );
        let file = gt_test_utils::build_file("sat_bench.gtd", &points, FileParts::default());
        let expected_reports = size.count() / SATELLITE_REPORT_STRIDE;
        assert_eq!(file.tracks.len(), 1);
        assert_eq!(
            file.tracks
                .first()
                .map(|t| t.metadata.satellite_report_count),
            Some(expected_reports)
        );

        let mut state = PanelBenchState::new(file);
        state.expand_category(DataCategory::SatelliteReport);
        let case = benchmark_case_name!("satellite_reports", size);
        state.warm_up(&case);

        group.throughput(Throughput::Elements(size.count() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| state.run_frame());
        });
    }

    group.finish();
}

fn bench_expanded_events(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("side_panel_expanded_events");
    group.sample_size(10);

    for &size in EventMarkerCount::VARIANTS {
        let points = fixtures::nav_points_from_specs(
            fixtures::utc_instant(2026, 1, 1, 12, 0),
            EVENT_TRACK_POINTS,
            FIX_STEP_MS,
            |_| NavPointSpec {
                fix: FixKind::GhostWithoutHeading,
                eph_m: None,
            },
        );
        let event_markers = hierarchical_event_markers(size.count());
        let file = gt_test_utils::build_file(
            "events_bench.gtd",
            &points,
            FileParts {
                event_markers,
                ..FileParts::default()
            },
        );
        assert_eq!(file.tracks.len(), 1);
        assert_eq!(
            file.tracks.first().map(|t| t.event_markers.len()),
            Some(size.count())
        );

        let mut state = PanelBenchState::new(file);
        let track = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));
        assert_eq!(
            state
                .tree
                .track_node(track)
                .map(|node| node.event_paths.nodes.len()),
            Some(EXPECTED_EVENT_PREFIX_NODES)
        );
        state.expand_category(DataCategory::EventMarker);
        let case = benchmark_case_name!("events", size);
        state.warm_up(&case);

        group.throughput(Throughput::Elements(size.count() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| state.run_frame());
        });
    }

    group.finish();
}

fn bench_expanded_track_columns(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("side_panel_expanded_track_columns");
    group.sample_size(20);

    for &size in TrackColumnCount::VARIANTS {
        let points = multi_track_points(size.count());
        let file = gt_test_utils::build_file("columns_bench.gtd", &points, FileParts::default());
        assert_eq!(file.tracks.len(), size.count());

        let mut state = PanelBenchState::new(file);
        state.tree.toggle_expand_file(FileIdx::new(0));
        let case = benchmark_case_name!("track_columns", size);
        state.warm_up(&case);

        group.throughput(Throughput::Elements(size.count() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| state.run_frame());
        });
    }

    group.finish();
}

const FIX_STEP_MS: i64 = 1_000;
const PANEL_WIDTH: f32 = 280.0;
const PANEL_HEIGHT: f32 = 600.0;
const SATELLITE_REPORT_STRIDE: usize = 10;
const EVENT_TRACK_POINTS: usize = 1_000;
const EVENT_SPAN_SECS: usize = 900;
const EVENT_SUBSYSTEMS: usize = 10;
const EVENT_GROUPS_PER_SUBSYSTEM: usize = 10;
const EVENT_LEAVES_PER_GROUP: usize = 5;
const EXPECTED_UNIQUE_EVENT_PATHS: usize =
    EVENT_SUBSYSTEMS * EVENT_GROUPS_PER_SUBSYSTEM * EVENT_LEAVES_PER_GROUP;
const EXPECTED_EVENT_PREFIX_NODES: usize =
    EVENT_SUBSYSTEMS + EVENT_SUBSYSTEMS * EVENT_GROUPS_PER_SUBSYSTEM + EXPECTED_UNIQUE_EVENT_PATHS;
const POINTS_PER_COLUMN_TRACK: usize = 10;
const TRACK_GAP_SECS: i64 = 600;

benchmark_entry_point!(
    bench_expanded_tpv,
    bench_expanded_satellite_reports,
    bench_expanded_events,
    bench_expanded_track_columns,
);
