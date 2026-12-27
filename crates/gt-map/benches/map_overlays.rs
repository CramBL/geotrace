//! Latency of sky glyph selection, disc tangent lookup, TEC heatmap framing,
//! log match clustering, interference overlay framing, and TPV icon painting.

use std::array;
use std::fs;
use std::hint;
use std::str::FromStr as _;
use std::sync::Arc;

use criterion::{Criterion, Throughput};
use egui::{Pos2, Vec2};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_filter::GlobalFilter;
use gt_ionex::grid::{AxisDeclaration, GridAxis, LatitudeAxis, LongitudeAxis, MapGrid};
use gt_ionex::maps::{GlobalIonosphereMaps, TecMap};
use gt_ionex::tec::TotalElectronContent;
use gt_jam::CapturedDay;
use gt_jam::dataset::JamDataset;
use gt_jam::wire::{self, ParseWarningReporter};
use gt_map::TecHeatmapSnapshot;
use gt_map::benchmark_support::{
    self, FramePlanInputs, JammingBench, LogMatchBench, MapViewSpec, SkyGlyphBench, TpvIconBench,
    TpvIconFadeMode,
};
use gt_types::fixtures::{self, FixKind};
use gt_types::satellites::{Constellation, Satellite, Satellites};
use gt_types::{
    FileIdx, FixRef, GpsTime, Latitude, LoadedFile, LoadedTrack, Longitude, MercBounds, NavPoint,
    PointIdx, SolutionState, TimePositionVelocity, TrackIdx, TrackRef,
};
use gt_ui_types::{
    DisplayMask, EventMarkerVisibility, GeneratedMarkerVisibility, LoadedLogId, LogMatch,
    LogMatchColor, LogMatchLayer, LogMatchSource, LogMatches, SkyGlyphVariant, TrackDataVisibility,
};
use h3o::{CellIndex, LatLng};
use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};
use uom::si::angle::degree;
use uom::si::f64::Angle;

#[derive(Clone, Copy)]
enum GlyphVariantAxis {
    Disc,
    Ring,
}

impl GlyphVariantAxis {
    const fn variant(self) -> SkyGlyphVariant {
        match self {
            Self::Disc => SkyGlyphVariant::Disc,
            Self::Ring => SkyGlyphVariant::Ring,
        }
    }
}

impl WorkloadAxis for GlyphVariantAxis {
    const VARIANTS: &'static [Self] = &[Self::Ring, Self::Disc];

    fn case_label(self) -> &'static str {
        match self {
            Self::Disc => "disc",
            Self::Ring => "ring",
        }
    }
}

#[derive(Clone, Copy)]
enum SkyViewport {
    TimeWindowed,
    WholeTrack,
    ZoomedIn,
}

impl WorkloadAxis for SkyViewport {
    const VARIANTS: &'static [Self] = &[Self::ZoomedIn, Self::TimeWindowed, Self::WholeTrack];

    fn case_label(self) -> &'static str {
        match self {
            Self::TimeWindowed => "time_windowed",
            Self::WholeTrack => "whole_track",
            Self::ZoomedIn => "zoomed_in",
        }
    }
}

#[derive(Clone, Copy)]
enum TrackMotion {
    Moving,
    Stationary,
}

impl WorkloadAxis for TrackMotion {
    const VARIANTS: &'static [Self] = &[Self::Moving, Self::Stationary];

    fn case_label(self) -> &'static str {
        match self {
            Self::Moving => "moving",
            Self::Stationary => "stationary",
        }
    }
}

#[derive(Clone, Copy)]
enum TecFraming {
    World,
    ZoomedRegion,
}

impl TecFraming {
    fn view(self) -> MapViewSpec {
        match self {
            Self::World => MapViewSpec {
                zoom: 1.0,
                center_lat: Latitude::new(0.0),
                center_lon: Longitude::new(0.0),
                viewport_size: Vec2::new(1024.0, 512.0),
            },
            Self::ZoomedRegion => MapViewSpec {
                zoom: 5.0,
                center_lat: Latitude::new(55.0),
                center_lon: Longitude::new(12.0),
                viewport_size: Vec2::new(1280.0, 720.0),
            },
        }
    }
}

impl WorkloadAxis for TecFraming {
    const VARIANTS: &'static [Self] = &[Self::World, Self::ZoomedRegion];

    fn case_label(self) -> &'static str {
        match self {
            Self::World => "world",
            Self::ZoomedRegion => "zoomed_region",
        }
    }
}

#[derive(Clone, Copy)]
enum OverlayPointer {
    Hovered,
    Idle,
}

impl OverlayPointer {
    fn pos(self, view: MapViewSpec) -> Option<Pos2> {
        match self {
            Self::Hovered => Some(Pos2::new(
                view.viewport_size.x * 0.5,
                view.viewport_size.y * 0.5,
            )),
            Self::Idle => None,
        }
    }
}

impl WorkloadAxis for OverlayPointer {
    const VARIANTS: &'static [Self] = &[Self::Idle, Self::Hovered];

    fn case_label(self) -> &'static str {
        match self {
            Self::Hovered => "hovered",
            Self::Idle => "idle",
        }
    }
}

#[derive(Clone, Copy)]
enum MatchCount {
    Count10000,
    Count2000,
}

impl MatchCount {
    const fn total_matches(self) -> usize {
        match self {
            Self::Count2000 => 2_000,
            Self::Count10000 => 10_000,
        }
    }
}

impl WorkloadAxis for MatchCount {
    const VARIANTS: &'static [Self] = &[Self::Count2000, Self::Count10000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Count2000 => "2000",
            Self::Count10000 => "10000",
        }
    }
}

#[derive(Clone, Copy)]
enum LogFrameKind {
    PanWithinZoomBucket,
    ZoomBucketChange,
}

impl WorkloadAxis for LogFrameKind {
    const VARIANTS: &'static [Self] = &[Self::PanWithinZoomBucket, Self::ZoomBucketChange];

    fn case_label(self) -> &'static str {
        match self {
            Self::PanWithinZoomBucket => "pan_same_zoom",
            Self::ZoomBucketChange => "zoom_bucket_change",
        }
    }
}

#[derive(Clone, Copy)]
enum JammingFraming {
    Continental,
    Regional,
}

impl JammingFraming {
    fn view(self, center: LatLng) -> MapViewSpec {
        let zoom = match self {
            Self::Continental => 4.5,
            Self::Regional => 6.5,
        };
        MapViewSpec {
            zoom,
            center_lat: Latitude::new(center.lat()),
            center_lon: Longitude::new(center.lng()),
            viewport_size: Vec2::new(1280.0, 720.0),
        }
    }
}

impl WorkloadAxis for JammingFraming {
    const VARIANTS: &'static [Self] = &[Self::Continental, Self::Regional];

    fn case_label(self) -> &'static str {
        match self {
            Self::Continental => "continental",
            Self::Regional => "regional",
        }
    }
}

#[derive(Clone, Copy)]
enum TpvFadeAxis {
    AllVisible,
    PerFix,
}

impl TpvFadeAxis {
    const fn mode(self) -> TpvIconFadeMode {
        match self {
            Self::AllVisible => TpvIconFadeMode::AllVisible,
            Self::PerFix => TpvIconFadeMode::PerFix,
        }
    }
}

impl WorkloadAxis for TpvFadeAxis {
    const VARIANTS: &'static [Self] = &[Self::AllVisible, Self::PerFix];

    fn case_label(self) -> &'static str {
        match self {
            Self::AllVisible => "all_visible",
            Self::PerFix => "per_fix",
        }
    }
}

#[derive(Clone, Copy)]
enum TpvFixCount {
    Count2000,
    Count8000,
}

impl TpvFixCount {
    const fn count(self) -> usize {
        match self {
            Self::Count2000 => 2_000,
            Self::Count8000 => 8_000,
        }
    }
}

impl WorkloadAxis for TpvFixCount {
    const VARIANTS: &'static [Self] = &[Self::Count2000, Self::Count8000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Count2000 => "2000",
            Self::Count8000 => "8000",
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup uses a fixed UTC timestamp"
)]
fn base_epoch(hour: i8) -> Timestamp {
    Offset::UTC
        .to_timestamp(Date::constant(2024, 5, 10).at(hour, 0, 0, 0))
        .expect("fixed benchmark date is valid")
}

fn sample_satellites() -> Satellites {
    Satellites::new(
        None,
        None,
        [
            (Constellation::Gps, 1, 20.0, 55.0),
            (Constellation::Gps, 7, 85.0, 42.0),
            (Constellation::Galileo, 11, 145.0, 68.0),
            (Constellation::Galileo, 18, 215.0, 31.0),
            (Constellation::Glonass, 4, 275.0, 48.0),
            (Constellation::Beidou, 9, 330.0, 25.0),
        ]
        .into_iter()
        .map(|(constellation, prn, azimuth, elevation)| {
            Satellite::new(
                constellation,
                prn,
                Some(elevation),
                Some(azimuth),
                Some(40.0),
                true,
            )
        })
        .collect(),
    )
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup builds a non-empty track with LOD chunks"
)]
fn track_with_reports(point_count: usize, lon_step_deg: f64, report_stride: usize) -> LoadedTrack {
    let start = base_epoch(8);
    let report = sample_satellites();
    let points = (0..point_count)
        .map(|index| {
            let time = start + SignedDuration::from_secs(index as i64);
            let lon = 12.0 + index as f64 * lon_step_deg;
            let mut point = fixtures::nav_point(
                time,
                Latitude::new(55.0),
                Longitude::new(lon),
                FixKind::Measured,
            );
            if index % report_stride == 0 {
                point = NavPoint::new(point.tpv, Some(report.clone()));
            }
            point
        })
        .collect();
    let mut track = gt_test_utils::loaded_track_with_points(points);
    let placed = track.placed_points().expect("benchmark track has geometry");
    track.lod = gt_track_builder::build_track_lod(placed);
    track
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup asserts fixed fixture midpoint"
)]
fn bench_sky_glyph_selection(criterion: &mut Criterion) {
    let track = track_with_reports(SKY_TRACK_POINTS, SKY_LON_STEP_DEG, SKY_REPORT_STRIDE);
    let mid_index = SKY_TRACK_POINTS / 2;
    let mid_point = track
        .points
        .get(mid_index)
        .expect("benchmark track contains midpoint");
    let (mid_lat, mid_lon) = mid_point
        .tpv
        .position()
        .expect("benchmark midpoint has an in-range position");
    let mid_time = mid_point.tpv.time().utc();
    let zoomed_view = MapViewSpec {
        zoom: 15.0,
        center_lat: mid_lat,
        center_lon: mid_lon,
        viewport_size: Vec2::new(1280.0, 720.0),
    };
    let zoomed_bounds = zoomed_view.merc_bounds();
    let world_bounds = MercBounds {
        x_min: 0.0,
        x_max: 1.0,
        y_min: 0.0,
        y_max: 1.0,
    };
    let open_filter = GlobalFilter::default();
    let narrow_filter = GlobalFilter::default().with_time_bounds(
        Some(mid_time - SignedDuration::from_mins(2)),
        Some(mid_time + SignedDuration::from_mins(2)),
    );
    let tracks = [track];

    let mut group = criterion.benchmark_group("sky_glyph_selection");
    group.throughput(Throughput::Elements(SKY_TRACK_POINTS as u64));

    for &framing in SkyViewport::VARIANTS {
        let (viewport, filter, zoom) = match framing {
            SkyViewport::ZoomedIn => (zoomed_bounds, &open_filter, 15.0),
            SkyViewport::TimeWindowed => (zoomed_bounds, &narrow_filter, 15.0),
            SkyViewport::WholeTrack => (world_bounds, &open_filter, 13.0),
        };
        for &variant_axis in GlyphVariantAxis::VARIANTS {
            let variant = variant_axis.variant();
            let case = benchmark_case_name!("select", framing, variant_axis);
            let mut bench = SkyGlyphBench::default();
            let selected = bench.select(&tracks, viewport, filter, zoom, variant);
            assert!(selected > 0, "{case} selects at least one glyph");

            group.bench_function(&case, |bencher| {
                bencher.iter(|| {
                    bench.select(
                        hint::black_box(&tracks),
                        hint::black_box(viewport),
                        hint::black_box(filter),
                        zoom,
                        variant,
                    )
                });
            });
        }
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup asserts fixed fixture midpoint"
)]
fn bench_sky_disc_offset(criterion: &mut Criterion) {
    let moving = track_with_reports(DISC_TRACK_POINTS, SKY_LON_STEP_DEG, 10);
    let stationary = track_with_reports(DISC_TRACK_POINTS, 0.0, 10);
    let mid_index = DISC_TRACK_POINTS / 2;

    let mut group = criterion.benchmark_group("sky_disc_offset");
    group.throughput(Throughput::Elements(1));

    for &motion in TrackMotion::VARIANTS {
        let track = match motion {
            TrackMotion::Moving => &moving,
            TrackMotion::Stationary => &stationary,
        };
        let (center_lat, center_lon) = track
            .points
            .get(mid_index)
            .and_then(|point| point.tpv.position())
            .expect("benchmark track contains an in-range midpoint");
        let view = MapViewSpec {
            zoom: 15.0,
            center_lat,
            center_lon,
            viewport_size: Vec2::new(1280.0, 720.0),
        };
        let case = benchmark_case_name!("offset", motion);
        let offset = benchmark_support::sky_disc_offset(track, mid_index, view);
        assert!(
            offset.is_some_and(|vec| vec.length() > 1.0),
            "{case} resolves a non-zero offset",
        );

        group.bench_function(&case, |bencher| {
            bencher.iter(|| {
                benchmark_support::sky_disc_offset(hint::black_box(track), mid_index, view)
            });
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup uses valid standard JPL grid declarations"
)]
fn jpl_tec_maps() -> GlobalIonosphereMaps {
    let lat_axis = GridAxis::new(AxisDeclaration {
        first_degrees: 87.5,
        last_degrees: -87.5,
        step_degrees: -2.5,
    })
    .expect("standard JPL latitude axis is valid");
    let lon_axis = GridAxis::new(AxisDeclaration {
        first_degrees: -180.0,
        last_degrees: 180.0,
        step_degrees: 5.0,
    })
    .expect("standard JPL longitude axis is valid");
    let grid = MapGrid {
        latitudes: LatitudeAxis::new(lat_axis),
        longitudes: LongitudeAxis::new(lon_axis),
        shell_height_km: 450.0,
    };
    let build_map = |hour: i8, offset: f64| {
        let bands = (0..grid.latitudes.node_count())
            .map(|lat| {
                (0..grid.longitudes.node_count())
                    .map(|lon| {
                        Some(TotalElectronContent::from_tecu(
                            10.0 + offset + ((lat + lon) % 40) as f64,
                        ))
                    })
                    .collect()
            })
            .collect();
        TecMap::new(base_epoch(hour), bands)
    };
    GlobalIonosphereMaps::new(
        grid,
        SignedDuration::from_hours(2),
        vec![build_map(10, 0.0), build_map(12, 5.0)],
    )
}

fn bench_tec_heatmap(criterion: &mut Criterion) {
    let maps = jpl_tec_maps();
    let snapshot = TecHeatmapSnapshot {
        maps: &maps,
        instant: base_epoch(11),
    };
    let total_nodes = snapshot.node_count();
    assert_eq!(total_nodes, 71 * 73);

    let mut group = criterion.benchmark_group("tec_heatmap");
    group.throughput(Throughput::Elements(total_nodes as u64));

    for &framing in TecFraming::VARIANTS {
        let view = framing.view();
        for &pointer_mode in OverlayPointer::VARIANTS {
            let pointer = pointer_mode.pos(view);
            let case = benchmark_case_name!("frame", framing, pointer_mode);
            let checked =
                benchmark_support::tec_heatmap_frame(&snapshot, view, pointer, true, 75.0);
            match framing {
                TecFraming::World => {
                    assert_eq!(
                        checked.mesh.vertices.len(),
                        total_nodes * 4,
                        "{case} vertices"
                    );
                    assert_eq!(
                        checked.mesh.indices.len(),
                        total_nodes * 6,
                        "{case} indices"
                    );
                }
                TecFraming::ZoomedRegion => {
                    assert!(
                        !checked.mesh.vertices.is_empty()
                            && checked.mesh.vertices.len() < total_nodes * 4,
                        "{case} culled vertices",
                    );
                }
            }
            match pointer_mode {
                OverlayPointer::Hovered => assert!(checked.hover.is_some(), "{case} hover hit"),
                OverlayPointer::Idle => assert!(checked.hover.is_none(), "{case} no hover"),
            }

            group.bench_function(&case, |bencher| {
                bencher.iter_with_large_drop(|| {
                    benchmark_support::tec_heatmap_frame(
                        hint::black_box(&snapshot),
                        view,
                        pointer,
                        true,
                        75.0,
                    )
                });
            });
        }
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup constructs a valid synthetic log and track"
)]
fn log_match_fixture(total_matches: usize) -> (Vec<LoadedFile>, LogMatches) {
    let start = base_epoch(8);
    let points_count = total_matches / 2;
    let points: Vec<_> = (0..points_count)
        .map(|index| {
            fixtures::nav_point(
                start + SignedDuration::from_secs(index as i64),
                Latitude::new(55.0 + (index % 50) as f64 * 0.000_05),
                Longitude::new(12.0 + index as f64 * 0.000_1),
                FixKind::Measured,
            )
        })
        .collect();
    let track = gt_test_utils::loaded_track_with_points(points);
    let placed = track
        .placed_points()
        .expect("log fixture track has geometry");
    let track_ref = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));

    let log_text: String = (0..points_count)
        .map(|index| {
            let time = start + SignedDuration::from_secs(index as i64);
            format!(
                "{} navsyncd[770]: gnss event {index}\n",
                time.strftime("%Y-%m-%d %H:%M:%S")
            )
        })
        .collect();
    let parsed = Arc::new(
        gt_logfile::parse_log(log_text.into(), start).expect("benchmark synthetic log parses"),
    );
    let source = LogMatchSource {
        id: LoadedLogId::new(1),
        parsed,
        display_name: None,
    };
    let entries: Vec<LogMatch> = (0..points_count)
        .map(|index| LogMatch {
            merc: placed.get(index).expect("point index in bounds").merc(),
            entry_index: index,
            fix: FixRef::new(track_ref, PointIdx::new(index)),
        })
        .collect();
    let matches = LogMatches::from_layers(vec![
        LogMatchLayer {
            color: LogMatchColor::LayerSlot {
                index: 0,
                shared: false,
            },
            log: source.clone(),
            matches: entries.clone(),
        },
        LogMatchLayer {
            color: LogMatchColor::LiveFilter,
            log: source,
            matches: entries,
        },
    ]);
    let files = vec![gt_test_utils::loaded_file_with_tracks(vec![track])];
    (files, matches)
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup asserts fixed fixture midpoint"
)]
fn bench_log_match_overlay(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("log_match_overlay");

    for &count_axis in MatchCount::VARIANTS {
        let total = count_axis.total_matches();
        let (files, matches) = log_match_fixture(total);
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let generated = GeneratedMarkerVisibility::default();
        let events = EventMarkerVisibility::default();
        let inputs = FramePlanInputs::new(
            &files,
            &visibility,
            &filter,
            None,
            &generated,
            &events,
            DisplayMask::default(),
        );
        let plan = benchmark_support::compile_frame_plan(inputs, 15.0);
        let (mid_lat, mid_lon) = files
            .first()
            .and_then(|file| file.tracks.first())
            .and_then(|track| track.points.get(track.points.len() / 2))
            .and_then(|point| point.tpv.position())
            .expect("log match fixture contains an in-range midpoint");
        let pan_viewports: [MercBounds; 8] = array::from_fn(|step| {
            MapViewSpec {
                zoom: 15.0,
                center_lat: mid_lat,
                center_lon: Longitude::new(mid_lon.as_degrees() + step as f64 * 0.002),
                viewport_size: Vec2::new(1280.0, 720.0),
            }
            .merc_bounds()
        });
        let [first_viewport, ..] = pan_viewports;

        group.throughput(Throughput::Elements(total as u64));

        for &frame_kind in LogFrameKind::VARIANTS {
            let case = benchmark_case_name!("cluster", frame_kind, count_axis);
            let mut bench = LogMatchBench::default();
            let checked =
                bench.collect_frame(&matches, &plan, &files, &filter, first_viewport, 15.0);
            assert!(
                checked.visible_clusters > 0 && checked.visible_members > 0,
                "{case} produces visible clusters",
            );

            let mut step = 0_usize;
            group.bench_function(&case, |bencher| {
                bencher.iter(|| {
                    let viewport = pan_viewports
                        .get(step % pan_viewports.len())
                        .copied()
                        .unwrap_or(first_viewport);
                    let zoom = match frame_kind {
                        LogFrameKind::PanWithinZoomBucket => 15.0,
                        LogFrameKind::ZoomBucketChange => {
                            if step.is_multiple_of(2) {
                                15.0
                            } else {
                                14.0
                            }
                        }
                    };
                    step = step.wrapping_add(1);
                    bench.collect_frame(
                        hint::black_box(&matches),
                        hint::black_box(&plan),
                        hint::black_box(&files),
                        hint::black_box(&filter),
                        hint::black_box(viewport),
                        zoom,
                    )
                });
            });
        }
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup reads the committed captured interference dataset"
)]
fn captured_jamming_dataset() -> JamDataset {
    let capture = gt_jam::CAPTURED_DAYS
        .into_iter()
        .find(CapturedDay::is_served)
        .expect("a served captured day exists");
    let day = gt_jam::parse_day(capture.day).expect("captured day parses");
    let path = gt_jam::captures_dir().join(gt_jam::dataset_file_name(day));
    let csv = fs::read_to_string(&path).expect("captured jamming dataset is readable");
    let observations =
        wire::parse_dataset(&csv, &ParseWarningReporter::default()).expect("capture parses");
    JamDataset::new(day, observations)
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup parses a fixed H3 cell from the captured dataset"
)]
fn bench_jamming_overlay(criterion: &mut Criterion) {
    let dataset = captured_jamming_dataset();
    let baltic_cell = CellIndex::from_str(JAMMING_BALTIC_CELL).expect("fixed H3 cell parses");
    let baltic_center = LatLng::from(baltic_cell);
    assert!(
        dataset.len() > 10_000,
        "captured dataset holds tens of thousands of cells"
    );

    let mut group = criterion.benchmark_group("jamming_overlay");
    group.throughput(Throughput::Elements(dataset.len() as u64));

    for &framing in JammingFraming::VARIANTS {
        let view = framing.view(baltic_center);
        for &pointer_mode in OverlayPointer::VARIANTS {
            let pointer = pointer_mode.pos(view);
            let case = benchmark_case_name!("frame", framing, pointer_mode);
            let mut bench = JammingBench::default();
            let checked = bench.frame(&dataset, view, pointer, true);
            assert!(checked.solid_cells > 0, "{case} draws solid cells");
            assert!(checked.hatch_segments > 0, "{case} draws hatch segments");
            match pointer_mode {
                OverlayPointer::Hovered => {
                    assert_eq!(
                        checked.hover.map(|hit| hit.cell),
                        Some(baltic_cell),
                        "{case} hits the centred Baltic cell",
                    );
                }
                OverlayPointer::Idle => assert!(checked.hover.is_none(), "{case} no hover"),
            }

            group.bench_function(&case, |bencher| {
                bencher.iter_with_large_drop(|| {
                    bench.frame(hint::black_box(&dataset), view, pointer, true)
                });
            });
        }
    }

    group.finish();
}

fn dense_tpv_track(fix_count: usize) -> LoadedTrack {
    let start = base_epoch(8);
    let cols = 100_usize;
    let rows = fix_count.div_ceil(cols);
    let half_cols = (cols as f64) * 0.5;
    let half_rows = (rows as f64) * 0.5;
    let points = (0..fix_count)
        .map(|index| {
            let time = GpsTime::from_utc(start + SignedDuration::from_secs(index as i64));
            let row = index / cols;
            let col = index % cols;
            // Alternate moving and parked stretches so `PerFix` exercises both
            // opaque and faded-out icons.
            let parked = (col % 20) >= 16;
            let col_offset = if parked {
                let cluster_base = (col / 20) * 20 + 16;
                (cluster_base as f64) + ((col - cluster_base) as f64) * 0.04
            } else {
                col as f64
            };
            let lat = 55.0 + (row as f64 - half_rows) * 0.000_07;
            let lon = 12.0 + (col_offset - half_cols) * 0.000_18;
            let is_ghost = index % 20 == 19;
            let heading = (!is_ghost && index % 17 != 0)
                .then(|| Angle::new::<degree>(((index * 13) % 360) as f64));
            let eph_m = (!is_ghost).then_some(18.0_f32);
            let tpv = TimePositionVelocity::builder()
                .time(time)
                .lat(Latitude::new(lat))
                .lon(Longitude::new(lon))
                .maybe_heading(heading)
                .maybe_eph_m(eph_m)
                .build();
            let mut point = NavPoint::new(tpv, None);
            point.navigation.state = Some(if is_ghost {
                SolutionState::NoFix
            } else {
                SolutionState::Fix
            });
            point
        })
        .collect();
    gt_test_utils::loaded_track_with_points(points)
}

fn bench_tpv_icon_pass(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("tpv_icon_pass");
    let view = MapViewSpec {
        zoom: 16.0,
        center_lat: Latitude::new(55.0),
        center_lon: Longitude::new(12.0),
        viewport_size: Vec2::new(1280.0, 720.0),
    };
    let track_ref = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));

    for &count_axis in TpvFixCount::VARIANTS {
        let fix_count = count_axis.count();
        let files = vec![gt_test_utils::loaded_file_with_tracks(vec![
            dense_tpv_track(fix_count),
        ])];
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let generated = GeneratedMarkerVisibility::default();
        let events = EventMarkerVisibility::default();
        let inputs = FramePlanInputs::new(
            &files,
            &visibility,
            &filter,
            None,
            &generated,
            &events,
            DisplayMask::default(),
        );
        let plan = benchmark_support::compile_frame_plan(inputs, view.zoom);
        let viewport_fixes: Vec<usize> = (0..fix_count).rev().collect();
        let Some(track) = files.first().and_then(|file| file.tracks.first()) else {
            continue;
        };

        group.throughput(Throughput::Elements(fix_count as u64));

        for &fade_axis in TpvFadeAxis::VARIANTS {
            let fade_mode = fade_axis.mode();
            let case = benchmark_case_name!("draw", fade_axis, count_axis);
            let mut bench = TpvIconBench::default();
            let checked =
                bench.draw_track(track_ref, track, &viewport_fixes, view, fade_mode, &plan);
            assert!(checked.circle_count() > 0, "{case} draws accuracy circles");
            assert_eq!(checked.mesh_count(), 1, "{case} batches icons in one mesh");
            assert!(checked.mesh_vertex_count() > 0, "{case} tessellates icons");

            group.bench_function(&case, |bencher| {
                bencher.iter_with_large_drop(|| {
                    bench.draw_track(
                        track_ref,
                        hint::black_box(track),
                        hint::black_box(&viewport_fixes),
                        view,
                        fade_mode,
                        hint::black_box(&plan),
                    )
                });
            });
        }
    }

    group.finish();
}

const SKY_TRACK_POINTS: usize = 50_000;
const SKY_LON_STEP_DEG: f64 = 0.000_1;
const SKY_REPORT_STRIDE: usize = 5;
const DISC_TRACK_POINTS: usize = 20_000;
const JAMMING_BALTIC_CELL: &str = "841f0c9ffffffff";

benchmark_entry_point!(
    bench_sky_glyph_selection,
    bench_sky_disc_offset,
    bench_tec_heatmap,
    bench_log_match_overlay,
    bench_jamming_overlay,
    bench_tpv_icon_pass,
);
