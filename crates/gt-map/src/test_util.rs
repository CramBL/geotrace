//! The harness every map test draws through: the scene a case builds, the
//! per-frame state it draws from, and the recordings and overlays it puts on
//! the map.
//!
//! The crate's own tests reach it as `crate::test_util`. The integration test
//! binaries reach it as `gt_map::test_util`, through the `test-util` feature
//! gt-map's dev-dependency on itself enables.

#![expect(
    clippy::expect_used,
    reason = "the harness is not covered by clippy's in-test relaxations"
)]

use std::iter;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use egui::{Color32, Pos2, Shape, ViewportId};
use gt_filter::GlobalFilter;
use gt_ionex::TecInstantSelection;
use gt_ionex::maps::GlobalIonosphereMaps;
use gt_jam::dataset::JamDataset;
use gt_jam::day_selection::DaySelection;
use gt_jam::wire::HexObservation;
use gt_loaded_files::RecordingNames;
use gt_logfile::{LogText, ParsedLog};
use gt_test_utils::{
    By, HarnessInteraction as _, NodeT as _, Queryable as _, TestHarness, TestHarnessBuilder,
};
use gt_types::satellites::{Constellation, Prn, SatSample, Satellite, Satellites};
use gt_types::{
    CustomMarker, CustomMarkerIdx, CustomMarkerRef, DataCategory, EventMarker, EventMarkerIdx,
    EventMarkerRef, EventTime, FileIdx, FileSource, FixRef, GeneratedMarker, GeneratedMarkerIdx,
    GeneratedMarkerKind, GeneratedMarkerRef, Latitude, LoadedFile, LoadedTrack, Longitude,
    MarkerIcon, MercPoint, NavPoint, PointIdx, SatelliteCoverage, SatelliteEvidence,
    SatelliteIdentity, SatelliteMembership, SatelliteObservation, SatelliteObservationReport,
    SatelliteReportMetadata, SatelliteScope, SatelliteUsage, SatelliteUsageReport, SysTime,
    TimeRange, TrackIdx, TrackRef,
};
use gt_ui_types::{
    CalloutId, CalloutStore, DisplayCategory, DisplayMask, DrawLayer, EventMarkerVisibility,
    GeneratedMarkerVisibility, HighlightScope, LoadedLogId, LogMatch, LogMatchColor, LogMatchGlyph,
    LogMatchHover, LogMatchLayer, LogMatchSource, LogMatches, MapElementRef, MapEligibility,
    MapHighlight, MatchRevealTarget, PointWindowFolds, QueryMatches, SkyGlyphVariant,
    SnappedEdgeInfo, SnappedEdgeSpan, SnappedSegment, SnappedTrackGeometry, SnappedTracks,
    TrackDataVisibility, TrackRanges, TrackSpaceWeatherWarning, WarningLevelExplanation,
};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};
use uom::si::f64::Length;
use uom::si::length::{kilometer, meter};

use crate::{
    MapAction, MapDrawContext, MapFiles, NavMap, PresentationCamera, SpaceWeatherIndicator,
    TecHeatmapSnapshot, TecLayer, TileAccess, ViewportBounds, icon_mesh,
};

/// [`TestHarness::builder`] plus the GPU icon pipeline the application
/// installs at startup.
pub fn harness_builder<'a>() -> TestHarnessBuilder<'a> {
    TestHarness::builder()
        .render_state_hook(icon_mesh::gpu::install_embedded_library_without_dithering)
}

/// The middle of the viewport, where the pointer reaches what the camera is
/// centred on.
pub fn viewport_center() -> egui::Pos2 {
    egui::Rect::from_min_size(egui::Pos2::ZERO, VIEWPORT).center()
}

/// The instant every recording here starts at.
pub fn epoch() -> Timestamp {
    Timestamp::UNIX_EPOCH + SignedDuration::from_secs(1_700_000_000)
}

pub fn track0() -> TrackRef {
    TrackRef::new(FileIdx::new(0), TrackIdx::new(0))
}

/// The element at `point_index` of the first track of the first recording.
pub fn point_ref(category: DataCategory, point_index: usize) -> MapElementRef {
    point_ref_in(FileIdx::new(0), category, point_index)
}

/// The element at `point_index` of the first track of the recording at `file`.
pub fn point_ref_in(file: FileIdx, category: DataCategory, point_index: usize) -> MapElementRef {
    let track = TrackRef::new(file, TrackIdx::new(0));
    match category {
        DataCategory::Track => None,
        DataCategory::Tpv => Some(MapElementRef::Fix(FixRef::new(
            track,
            PointIdx::new(point_index),
        ))),
        DataCategory::SatelliteReport => Some(MapElementRef::SatelliteReport(FixRef::new(
            track,
            PointIdx::new(point_index),
        ))),
        DataCategory::CustomMarker => Some(MapElementRef::CustomMarker(CustomMarkerRef::new(
            track,
            CustomMarkerIdx::new(point_index),
        ))),
        DataCategory::GeneratedMarker => Some(MapElementRef::GeneratedMarker(
            GeneratedMarkerRef::new(track, GeneratedMarkerIdx::new(point_index)),
        )),
        DataCategory::EventMarker => Some(MapElementRef::EventMarker(EventMarkerRef::new(
            track,
            EventMarkerIdx::new(point_index),
        ))),
    }
    .expect("a trackline is not a point-like map element")
}

/// One completed run whose single draw layer covers `points` of `track`.
pub fn a_run_drawing(track: TrackRef, points: Range<usize>) -> QueryMatches {
    QueryMatches {
        draws: vec![DrawLayer {
            color: 0,
            ranges: TrackRanges::from_iter([(track, vec![points])]),
        }],
        run: 1,
        ..QueryMatches::default()
    }
}

/// A fix `index` steps east of the map's default centre, recorded `index`
/// minutes after the epoch, carrying `satellites`.
fn fix_at(index: usize, step_degrees: f64, satellites: Option<Satellites>) -> NavPoint {
    let time = epoch() + SignedDuration::from_mins(index as i64);
    let tpv = gt_types::TimePositionVelocity::builder()
        .time(gt_types::GpsTime::from_utc(time))
        .lat(Latitude::new(CENTER_LAT))
        .lon(Longitude::new(CENTER_LON + index as f64 * step_degrees))
        .build();
    NavPoint::new(tpv, satellites)
}

/// A satellite report with two satellites in the fix, each with an azimuth
/// and an elevation, which is the geometry a sky glyph draws.
fn a_satellite_report(index: usize) -> Satellites {
    let time = epoch() + SignedDuration::from_mins(index as i64);
    Satellites::new(
        Some(gt_types::GpsTime::from_utc(time)),
        None,
        vec![
            Satellite::new(
                Constellation::Gps,
                1,
                Some(45.0),
                Some(90.0),
                Some(30.0),
                true,
            ),
            Satellite::new(
                Constellation::Galileo,
                2,
                Some(20.0),
                Some(200.0),
                Some(25.0),
                true,
            ),
        ],
    )
}

/// The satellite evidence of the fix at `index`: a global usage report and an
/// observation report, without the legacy combined report a version 2
/// recording carries beside it.
fn a_satellite_evidence(index: usize) -> SatelliteEvidence {
    let time = gt_types::GpsTime::from_utc(epoch() + SignedDuration::from_mins(index as i64));
    let metadata = SatelliteReportMetadata {
        gps_time: Some(time),
        sys_time: None,
        normalized_time: time,
        input_order: 0,
        scope: SatelliteScope::Global,
        coverage: SatelliteCoverage::Complete,
        reported_count: None,
    };
    let identity = SatelliteIdentity {
        constellation: Constellation::Gps,
        prn: Prn::new(1),
    };
    SatelliteEvidence {
        usage: vec![SatelliteUsageReport {
            metadata,
            satellites: vec![SatelliteUsage {
                identity,
                membership: SatelliteMembership::Used,
            }],
        }],
        observations: vec![SatelliteObservationReport {
            metadata,
            satellites: vec![SatelliteObservation {
                identity,
                measurements: SatSample {
                    elevation: Some(45.0),
                    azimuth: Some(90.0),
                    snr: None,
                },
            }],
        }],
    }
}

/// One file over one track of `count` fixes, a minute apart, walking east in
/// steps of `step_degrees`.
pub fn a_recording_of(count: usize, step_degrees: f64) -> Vec<LoadedFile> {
    a_recording_over((0..count).map(|i| fix_at(i, step_degrees, None)).collect())
}

/// One file over one track of [`WALKING_FIX_COUNT`] fixes, a minute apart,
/// walking east in steps of [`WALKING_STEP_DEGREES`].
pub fn a_walking_recording() -> Vec<LoadedFile> {
    a_recording_of(WALKING_FIX_COUNT, WALKING_STEP_DEGREES)
}

/// One file over one track of [`WALKING_FIX_COUNT`] fixes, a minute apart,
/// walking east in steps of [`WALKING_STEP_DEGREES`], each fix carrying a
/// satellite report with the geometry a sky glyph needs.
pub fn a_walking_recording_with_satellite_reports() -> Vec<LoadedFile> {
    a_recording_over(
        (0..WALKING_FIX_COUNT)
            .map(|i| fix_at(i, WALKING_STEP_DEGREES, Some(a_satellite_report(i))))
            .collect(),
    )
}

/// One file over one track of [`WALKING_FIX_COUNT`] fixes, a minute apart,
/// walking east in steps of [`WALKING_STEP_DEGREES`], each fix carrying the
/// satellite evidence alone, without the legacy combined report.
pub fn a_walking_recording_with_satellite_evidence() -> Vec<LoadedFile> {
    a_recording_over(
        (0..WALKING_FIX_COUNT)
            .map(|i| {
                let mut fix = fix_at(i, WALKING_STEP_DEGREES, None);
                fix.satellite_evidence = a_satellite_evidence(i);
                fix
            })
            .collect(),
    )
}

/// One file over one track of four sides of `per_side` fixes, a minute apart,
/// walking a rectangle `step_degrees` on a side and ending on the fix it
/// started at.
pub fn a_recording_looping_back_to_its_start(
    per_side: usize,
    step_degrees: f64,
) -> Vec<LoadedFile> {
    let corners = [(0.0, 0.0), (0.0, 1.0), (1.0, 1.0), (1.0, 0.0)];
    let points = corners
        .iter()
        .zip(corners.iter().cycle().skip(1))
        .flat_map(|(&(north, east), &(next_north, next_east))| {
            (0..per_side).map(move |step| {
                let along = step as f64 / per_side as f64;
                (
                    north + (next_north - north) * along,
                    east + (next_east - east) * along,
                )
            })
        })
        .chain(iter::once((0.0, 0.0)))
        .enumerate()
        .map(|(index, (north, east))| {
            let tpv = gt_types::TimePositionVelocity::builder()
                .time(gt_types::GpsTime::from_utc(
                    epoch() + SignedDuration::from_mins(index as i64),
                ))
                .lat(Latitude::new(CENTER_LAT + north * step_degrees))
                .lon(Longitude::new(CENTER_LON + east * step_degrees))
                .build();
            NavPoint::new(tpv, None)
        })
        .collect();
    a_recording_over(points)
}

/// One file over `count` tracks recorded from one door, each walking out in
/// its own direction for `reach_degrees` and back to the fix it started at,
/// one track per hour from [`epoch`].
///
/// Each track's first fix sits [`DOOR_SCATTER_DEGREES`] from the door, the way
/// a receiver's first fixes scatter, and close enough that the flags of all
/// [`count`] of them fold into one cluster.
pub fn a_recording_of_round_trips_from_one_door(
    count: usize,
    reach_degrees: f64,
) -> Vec<LoadedFile> {
    let tracks = (0..count)
        .map(|index| {
            let bearing = index as f64 / count.max(1) as f64 * std::f64::consts::TAU;
            let out: Vec<(f64, f64)> = (0..=ROUND_TRIP_STEPS_PER_LEG)
                .map(|step| {
                    let along = DOOR_SCATTER_DEGREES
                        + step as f64 / ROUND_TRIP_STEPS_PER_LEG as f64 * reach_degrees;
                    (bearing.cos() * along, bearing.sin() * along)
                })
                .collect();
            let start = epoch() + SignedDuration::from_hours(index as i64);
            a_track_over(
                out.iter()
                    .copied()
                    .chain(out.iter().rev().skip(1).copied())
                    .enumerate()
                    .map(|(minute, (north, east))| {
                        fix_at_time(
                            start + SignedDuration::from_mins(minute as i64),
                            north,
                            east,
                        )
                    })
                    .collect(),
            )
        })
        .collect();
    vec![gt_test_utils::loaded_file_with_tracks(tracks)]
}

/// One file over two tracks that meet mid-route: the first walks east up to
/// [`MID_ROUTE_MEETING_DEGREES`], and the second starts `metres_apart` east of
/// that fix and walks on north east, an hour later.
pub fn a_recording_of_two_tracks_meeting_mid_route(metres_apart: f64) -> Vec<LoadedFile> {
    let apart = degrees_of_longitude(metres_apart);
    let step = degrees_of_longitude(MID_ROUTE_STEP_METRES);
    let arriving = (0..MID_ROUTE_FIXES).map(|index| {
        let short_of_the_meeting_place = (MID_ROUTE_FIXES - 1 - index) as f64 * step;
        fix_at_time(
            epoch() + SignedDuration::from_mins(index as i64),
            0.0,
            -short_of_the_meeting_place,
        )
    });
    let leaving = (0..MID_ROUTE_FIXES).map(|index| {
        let along = index as f64 * step;
        fix_at_time(
            epoch() + SignedDuration::from_hours(1) + SignedDuration::from_mins(index as i64),
            along,
            apart + along,
        )
    });
    vec![gt_test_utils::loaded_file_with_tracks(vec![
        a_track_over(arriving.collect()),
        a_track_over(leaving.collect()),
    ])]
}

/// One fix `north` and `east` of the map's default centre, in degrees.
fn fix_at_time(time: Timestamp, north: f64, east: f64) -> NavPoint {
    let tpv = gt_types::TimePositionVelocity::builder()
        .time(gt_types::GpsTime::from_utc(time))
        .lat(Latitude::new(CENTER_LAT + north))
        .lon(Longitude::new(CENTER_LON + east))
        .build();
    NavPoint::new(tpv, None)
}

/// How many degrees of longitude `metres` span at the map's default centre.
fn degrees_of_longitude(metres: f64) -> f64 {
    metres
        / gt_geo_math::haversine_m(
            Latitude::new(CENTER_LAT),
            Longitude::new(CENTER_LON),
            Latitude::new(CENTER_LAT),
            Longitude::new(CENTER_LON + 1.0),
        )
}

/// One file over one track of `points`. The metadata has the time range and
/// the duration the track filter reads.
fn a_recording_over(points: Vec<NavPoint>) -> Vec<LoadedFile> {
    let track = a_track_over(points);
    vec![LoadedFile {
        metadata: gt_test_utils::empty_file_metadata(),
        tracks: vec![track],
        event_marker_styles: rustc_hash::FxHashMap::default(),
        orphaned_event_markers: Vec::new(),
        source: FileSource::GtdPath(std::path::PathBuf::from("recording.gtd")),
        load_warnings: Vec::new(),
    }]
}

/// One track over `points`, with the time range and the duration the track
/// filter reads.
fn a_track_over(points: Vec<NavPoint>) -> LoadedTrack {
    let first = points.first().map_or_else(epoch, |p| p.tpv.time().utc());
    let last = points.last().map_or_else(epoch, |p| p.tpv.time().utc());
    let time_range = TimeRange::new(first, last);
    LoadedTrack {
        metadata: gt_types::TrackMetadata {
            duration: time_range.duration(),
            time_range,
            tpv_count: points.len(),
            ..gt_test_utils::empty_track_metadata()
        },
        ..gt_test_utils::loaded_track_with_points(points)
    }
}

/// [`gt_test_utils::loaded_track_with_points`] with the LOD levels and the
/// satellite label anchors the track builder computes for `points`.
pub fn track_built_from(points: Vec<NavPoint>) -> LoadedTrack {
    let mut track = gt_test_utils::loaded_track_with_points(points);
    if let Some(placed) = track.placed_points() {
        let lod = gt_track_builder::build_track_lod(placed);
        let anchors = gt_track_builder::build_sat_label_anchors(placed);
        track.lod = lod;
        track.sat_label_anchors = anchors;
    }
    track
}

/// The recording most map baselines are framed on: one track of
/// [`gt_test_utils::nav_test_data`] carrying one custom marker, one event
/// marker and one `GnssFixRegained` generated marker, all at its first fix.
///
/// The geometry is written out here, not measured by the track builder. It
/// sets the fit every baseline is framed at, so a change in what the builder
/// measures must leave the baselines where they are.
pub fn a_recording_with_every_marker_kind() -> LoadedFile {
    let points = gt_test_utils::nav_test_data();
    let first_fix = points
        .first()
        .map_or_else(epoch, |point| point.tpv.time().utc());
    let (latitude_degrees, longitude_degrees) = MARKER_POSITION_DEGREES;
    let latitude = Latitude::new(latitude_degrees);
    let longitude = Longitude::new(longitude_degrees);
    let span = SignedDuration::from_secs(points.len() as i64);

    let bounding_box = gt_types::GeoBounds::from_positions([
        (Latitude::new(55.67), Longitude::new(12.55)),
        (Latitude::new(55.69), Longitude::new(12.59)),
    ])
    .expect("two positions");
    let geometry = gt_types::TrackGeometry::Measured(gt_types::MeasuredTrackGeometry {
        resolved_positions: points
            .iter()
            .filter_map(|point| point.tpv.position())
            .map(|(lat, lon)| gt_types::ResolvedPosition::measured(lat, lon))
            .collect(),
        bounding_box,
        merc_bounds: gt_types::MercBounds::from(bounding_box),
        distance_km: Length::new::<kilometer>(RECORDING_DISTANCE_KM),
        point_set_diameter_m: Length::new::<meter>(500.0),
        segment_length_range: None,
    });
    let sat_label_anchors = geometry
        .measured()
        .and_then(|measured| gt_types::PlacedPoints::new(&points, &measured.resolved_positions))
        .map_or_else(Vec::new, gt_track_builder::build_sat_label_anchors);

    let time_range = TimeRange::new(first_fix, first_fix + span);
    let track = LoadedTrack {
        metadata: gt_types::TrackMetadata {
            duration: time_range.duration(),
            time_range,
            has_custom_markers: true,
            tpv_count: points.len(),
            // Counted from the points: `SkySection::resolve` short-circuits on
            // a zero count, so claiming zero here would hide the sky plot even
            // though these points have satellite reports.
            satellite_report_count: points
                .iter()
                .filter(|point| point.satellites.is_some())
                .count(),
            custom_marker_count: 1,
            generated_marker_count: 1,
            event_marker_count: 1,
            ..gt_test_utils::empty_track_metadata()
        },
        geometry,
        sat_label_anchors,
        custom_markers: vec![gt_types::CustomMarker::new(
            first_fix,
            "Coffee stop".to_owned(),
            gt_types::MarkerIcon::Pin,
            latitude,
            longitude,
        )],
        generated_markers: vec![gt_types::GeneratedMarker {
            time: first_fix,
            kind: gt_types::GeneratedMarkerKind::GnssFixRegained {
                fix_lost_duration: SignedDuration::from_millis(12_300),
            },
            lat: latitude,
            lon: longitude,
            merc: gt_types::mercator::normalize(latitude, longitude),
        }],
        event_markers: vec![EventMarker::new(
            EventTime::new(SysTime::from_utc(first_fix), None),
            "Lap/Start".to_owned(),
            Some("Lap start point".to_owned()),
            latitude,
            longitude,
        )],
        ..gt_test_utils::loaded_track_with_points(points)
    };
    LoadedFile {
        metadata: gt_types::FileMetadata {
            filename: RECORDING_FILENAME.to_owned(),
            total_distance: gt_types::TotalDistance::Measured(Length::new::<kilometer>(
                RECORDING_DISTANCE_KM,
            )),
            total_duration: time_range.duration(),
            time_range: Some(time_range),
            ..gt_test_utils::empty_file_metadata()
        },
        source: FileSource::GtdPath(std::path::PathBuf::from(RECORDING_FILENAME)),
        ..gt_test_utils::loaded_file_with_tracks(vec![track])
    }
}

/// A window that keeps the fixes up to and including `index`.
pub fn window_ending_at(index: usize) -> GlobalFilter {
    GlobalFilter::default().with_time_bounds(
        None,
        Some(epoch() + SignedDuration::from_mins(index as i64)),
    )
}

/// The tree of `files` with every track unchecked and every file checked.
pub fn a_tree_with_every_track_unchecked(files: &[LoadedFile]) -> TrackDataVisibility {
    let mut tree = TrackDataVisibility::from_loaded(files);
    for file in &mut tree.files {
        for track in &mut file.tracks {
            track.enabled = false;
        }
    }
    tree
}

/// The per-frame state a [`MapDrawContext`] borrows, owned so a case spells
/// out only the inputs it is about and takes the defaults for the rest.
pub struct DrawState {
    pub recording_names: RecordingNames,
    pub filter: GlobalFilter,
    pub event_marker_visibility: EventMarkerVisibility,
    pub generated_marker_visibility: GeneratedMarkerVisibility,
    pub display_mask: DisplayMask,
    pub sky_glyph_variant: SkyGlyphVariant,
    pub point_window_folds: PointWindowFolds,
    pub highlight: MapHighlight,
    pub day_selection: DaySelection,
    pub tec_instant: TecInstantSelection,

    /// The archived maps and the instant the heatmap draws them at, `None`
    /// while the map draws no heatmap.
    pub tec_snapshot: Option<(GlobalIonosphereMaps, Timestamp)>,

    pub log_matches: LogMatches,
    pub log_hover: LogMatchHover,
    pub clicked_log_glyph: Option<LogMatchGlyph>,
    pub space_weather_warnings: Vec<TrackSpaceWeatherWarning>,
    pub space_weather_levels: Vec<WarningLevelExplanation>,

    /// The position the camera is held on, `None` while it stays where the
    /// frames so far put it.
    pub center_request: Option<(f64, f64)>,

    pub log_jump_request: Option<(Latitude, Longitude)>,

    /// The callouts the map draws.
    pub callouts: CalloutStore,
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            recording_names: RecordingNames::default(),
            filter: GlobalFilter::default(),
            event_marker_visibility: EventMarkerVisibility::default(),
            generated_marker_visibility: GeneratedMarkerVisibility::default(),
            display_mask: DisplayMask::default(),
            sky_glyph_variant: SkyGlyphVariant::default(),
            point_window_folds: PointWindowFolds::default(),
            highlight: MapHighlight::default(),
            day_selection: DaySelection::new(None, gt_jam::calendar::today_utc()),
            tec_instant: TecInstantSelection::new(None, Offset::UTC.to_datetime(epoch()).date()),
            tec_snapshot: None,
            log_matches: LogMatches::default(),
            log_hover: LogMatchHover::default(),
            clicked_log_glyph: None,
            space_weather_warnings: Vec::new(),
            space_weather_levels: Vec::new(),
            center_request: None,
            log_jump_request: None,
            callouts: CalloutStore::default(),
        }
    }
}

impl DrawState {
    /// The context for one [`NavMap::draw`] call, with every overlay absent.
    /// A caller sets what its case is about with struct update syntax.
    pub fn context<'a>(
        &'a mut self,
        files: &'a [LoadedFile],
        visibility: &'a TrackDataVisibility,
    ) -> MapDrawContext<'a> {
        MapDrawContext {
            files: MapFiles::Borrowed(files),
            recording_names: &self.recording_names,
            snapped_tracks: None,
            jamming_dataset: None,
            tec: TecLayer {
                snapshot: self
                    .tec_snapshot
                    .as_ref()
                    .map(|(maps, instant)| TecHeatmapSnapshot {
                        maps,
                        instant: *instant,
                    }),
                instant: &mut self.tec_instant,
                empty_reason: None,
            },
            query_matches: None,
            log_matches: &self.log_matches,
            log_hover: &mut self.log_hover,
            clicked_log_glyph: &mut self.clicked_log_glyph,
            empty_reason: None,
            space_weather: SpaceWeatherIndicator {
                track_warnings: &self.space_weather_warnings,
                levels: &self.space_weather_levels,
                tec_deviation_caveat: &gt_ionex::text::DEVIATION_REFERENCE_CAVEAT,
            },
            filter: &self.filter,
            visibility,
            event_marker_visibility: &self.event_marker_visibility,
            generated_marker_visibility: &self.generated_marker_visibility,
            display_mask: &mut self.display_mask,
            day_selection: &mut self.day_selection,
            highlight: &mut self.highlight,
            sky_glyph_variant: &mut self.sky_glyph_variant,
            point_window_folds: &mut self.point_window_folds,
            center_request: self.center_request,
            log_jump_request: self.log_jump_request.take(),
            zoom_to_visible: false,
            reveal_query_matches: None,
            frame_bounds: None,
            sticky_pos_override: None,
            presentation_camera: None,
            callouts: &self.callouts,
        }
    }
}

/// What a frame draws over the recordings, each layer as the application hands
/// it to the map.
#[derive(Default)]
pub struct Overlays {
    pub snapped_tracks: Option<SnappedTracks>,
    pub jamming_dataset: Option<JamDataset>,
    pub query_matches: Option<QueryMatches>,
    pub reveal: Option<MatchRevealTarget>,
    pub presentation_camera: Option<PresentationCamera>,
}

/// The recordings and overlays one case draws, the canvas it draws them on,
/// and where its camera is held.
pub struct MapScene {
    files: Vec<LoadedFile>,
    tiles: TileAccess,
    size: egui::Vec2,
    dark_mode: Option<bool>,
    zoom: Option<f64>,
    clip_rect: Option<egui::Rect>,
    draw: DrawState,
    overlays: Overlays,
    motion: bool,
}

impl MapScene {
    /// `files` on a map reaching no tile server, with no overlay and the
    /// camera on the fit the load gives it.
    pub fn of(files: Vec<LoadedFile>) -> Self {
        Self {
            files,
            tiles: TileAccess::Offline,
            size: VIEWPORT,
            dark_mode: None,
            zoom: None,
            clip_rect: None,
            draw: DrawState::default(),
            overlays: Overlays::default(),
            motion: true,
        }
    }

    /// Draws the scene without motion, which leaves every animation at the
    /// state it starts in.
    pub fn without_motion(mut self) -> Self {
        self.motion = false;
        self
    }

    /// The base layer the map draws under the recordings.
    pub fn tiles(mut self, tiles: TileAccess) -> Self {
        self.tiles = tiles;
        self
    }

    pub fn size(mut self, size: egui::Vec2) -> Self {
        self.size = size;
        self
    }

    /// Draws under dark or light visuals, rather than egui's default.
    pub fn theme(mut self, dark_mode: bool) -> Self {
        self.dark_mode = Some(dark_mode);
        self
    }

    /// Holds the camera at `zoom`, which overrides the fit on every frame.
    pub fn zoomed_to(mut self, zoom: f64) -> Self {
        self.zoom = Some(zoom);
        self
    }

    #[cfg(test)]
    pub(crate) fn clipped_to(mut self, clip_rect: egui::Rect) -> Self {
        self.clip_rect = Some(clip_rect);
        self
    }

    /// Puts what is drawn at `position`, in degrees, at [`viewport_center`]:
    /// the camera is held there from the first frame on.
    pub fn centred_on(mut self, position: (f64, f64)) -> Self {
        self.draw.center_request = Some(position);
        self
    }

    /// [`Self::centred_on`] the fix at `index` of the first track of the first
    /// recording.
    pub fn centred_on_fix(self, index: usize) -> Self {
        let position = fix_position(&self.files, index);
        self.centred_on(position)
    }

    /// Draws `dataset` and shows the interference category, which a fresh
    /// install hides.
    pub fn showing_the_interference_layer(mut self, dataset: JamDataset) -> Self {
        self.overlays.jamming_dataset = Some(dataset);
        self.draw
            .display_mask
            .set_visible(DisplayCategory::JammingHexes, true);
        self
    }

    /// Hides the fix icons, which takes the fixes off the map and out of the
    /// hit test.
    pub fn hiding_the_fix_icons(mut self) -> Self {
        self.draw
            .display_mask
            .set_visible(DisplayCategory::TrackPoints, false);
        self.draw
            .display_mask
            .set_visible(DisplayCategory::GhostFixes, false);
        self
    }

    pub fn draw_state(mut self, set: impl FnOnce(&mut DrawState)) -> Self {
        set(&mut self.draw);
        self
    }

    /// Start the rendered scene with `point_ref` pinned through the same
    /// complete presence policy used by production click routes.
    pub fn pinned(mut self, point_ref: MapElementRef) -> Self {
        let visibility = TrackDataVisibility::from_loaded(&self.files);
        let scope = MapEligibility::new(
            &self.files,
            &visibility,
            &self.draw.filter,
            self.overlays.query_matches.as_ref(),
            &self.draw.generated_marker_visibility,
            &self.draw.event_marker_visibility,
        )
        .with_display_mask(self.draw.display_mask);
        assert!(
            self.draw.highlight.toggle_sticky_if_drawn(scope, point_ref),
            "test scene can only start pinned to a present element"
        );
        self
    }

    pub fn overlays(mut self, set: impl FnOnce(&mut Overlays)) -> Self {
        set(&mut self.overlays);
        self
    }

    /// Renders the scene over [`FRAMES_TO_SETTLE`] frames, which frame the
    /// recordings and settle the load animation.
    pub fn render(self) -> RenderedMap {
        let mut rendered = self.build();
        for _ in 0..FRAMES_TO_SETTLE {
            rendered.harness.run();
        }
        rendered
    }

    /// Renders the single frame the scene loads on, which is where a case
    /// reads an animation at its start.
    pub fn render_one_frame(self) -> RenderedMap {
        let mut rendered = self.build();
        rendered.harness.step();
        rendered
    }

    fn build(self) -> RenderedMap {
        let visibility = TrackDataVisibility::from_loaded(&self.files);
        let mut builder = harness_builder().size(self.size);
        if let Some(dark_mode) = self.dark_mode {
            builder = builder.theme(dark_mode);
        }
        let harness = builder.ui_state(
            |ui,
             MapSceneState {
                 map,
                 tiles,
                 zoom,
                 clip_rect,
                 draw,
                 overlays,
                 files,
                 visibility,
                 returned_action,
                 dismissed_callout,
                 drawn_time_range,
                 motion,
             }: &mut MapSceneState| {
                if !*motion {
                    ui.style_mut().animation_time = 0.0;
                }
                if let Some(clip_rect) = *clip_rect {
                    ui.set_clip_rect(ui.clip_rect().intersect(clip_rect));
                }
                let map = map.get_or_insert_with(|| NavMap::new(ui.ctx().clone(), tiles.clone()));
                if let Some(zoom) = *zoom {
                    map.map_memory
                        .set_zoom(zoom)
                        .expect("a zoom inside the map's range");
                }
                let returned = map.draw(
                    ui,
                    MapDrawContext {
                        snapped_tracks: overlays.snapped_tracks.as_ref(),
                        jamming_dataset: overlays.jamming_dataset.as_ref(),
                        query_matches: overlays.query_matches.as_ref(),
                        reveal_query_matches: overlays.reveal.clone(),
                        presentation_camera: overlays.presentation_camera,
                        ..draw.context(files, visibility)
                    },
                );
                if returned.action.is_some() {
                    *returned_action = returned.action;
                }
                if returned.dismissed_callout.is_some() {
                    *dismissed_callout = returned.dismissed_callout;
                }
                *drawn_time_range = returned.drawn_time_range;
            },
            MapSceneState {
                map: None,
                tiles: self.tiles,
                zoom: self.zoom,
                clip_rect: self.clip_rect,
                draw: self.draw,
                overlays: self.overlays,
                files: self.files,
                visibility,
                returned_action: None,
                dismissed_callout: None,
                drawn_time_range: None,
                motion: self.motion,
            },
        );
        RenderedMap { harness }
    }
}

/// Everything one rendered frame reads. It is carried across frames: the
/// renderers read the state the previous frame left.
pub struct MapSceneState {
    map: Option<NavMap>,
    tiles: TileAccess,
    zoom: Option<f64>,
    clip_rect: Option<egui::Rect>,
    draw: DrawState,
    overlays: Overlays,
    files: Vec<LoadedFile>,
    visibility: TrackDataVisibility,
    returned_action: Option<MapAction>,
    dismissed_callout: Option<CalloutId>,
    drawn_time_range: Option<TimeRange>,
    /// Whether the frames draw with motion.
    motion: bool,
}

/// One hover label the map has open, and the screen rect it is drawn in.
pub struct HoverLabel {
    pub rect: egui::Rect,
    pub text: String,
}

#[derive(Clone, Copy, Debug)]
pub struct PaintedCircle {
    pub center: Pos2,
    pub radius: f32,
    pub fill: Color32,
    pub stroke_width: f32,
    pub stroke_color: Color32,
}

/// A rendered map a case drives frame by frame, reading what each frame drew
/// and what it left open.
pub struct RenderedMap {
    pub harness: TestHarness<'static, MapSceneState>,
}

impl RenderedMap {
    pub fn add_file(&mut self, file: LoadedFile) {
        let state = self.harness.state_mut();
        state.files.push(file);
        state.visibility = TrackDataVisibility::from_loaded(&state.files);
    }

    /// Renders one more frame, with the pointer where the last one left it.
    pub fn render_one_more_frame(&mut self) {
        self.harness.step();
    }

    pub fn step_by(&mut self, dt_sec: f64) {
        let now = self.harness.inner.ctx.input(|input| input.time);
        self.harness.inner.input_mut().time = Some(now + dt_sec);
        self.render_one_more_frame();
        self.harness.inner.input_mut().time = None;
    }

    /// Publishes `scope` as the hover, the way the side panel publishes the
    /// row the pointer is on, and renders one more frame.
    ///
    /// The scope lasts that frame: the map writes its own pointer hover back
    /// at the end of every draw.
    pub fn render_one_more_frame_hovering(&mut self, scope: HighlightScope) {
        self.draw_state().highlight.hover = Some(scope);
        self.harness.step();
    }

    /// The map the frames drew, `None` before the first frame.
    pub fn map(&self) -> Option<&NavMap> {
        self.harness.state().map.as_ref()
    }

    pub fn map_mut(&mut self) -> Option<&mut NavMap> {
        self.harness.state_mut().map.as_mut()
    }

    /// The per-frame state the next frame draws from.
    pub fn draw_state(&mut self) -> &mut DrawState {
        &mut self.harness.state_mut().draw
    }

    /// The side panel tree the next frame draws under, every file and track
    /// checked until a case leaves one unchecked.
    pub fn tree(&mut self) -> &mut TrackDataVisibility {
        &mut self.harness.state_mut().visibility
    }

    /// The overlays the next frame draws.
    pub fn overlays(&mut self) -> &mut Overlays {
        &mut self.harness.state_mut().overlays
    }

    /// The geographic bounds of the last frame's viewport, `None` before the
    /// first frame.
    pub fn framed(&self) -> Option<ViewportBounds> {
        self.map().and_then(NavMap::viewport_geo_bounds)
    }

    /// How many shapes the last frame painted.
    ///
    /// A layer that must draw nothing shows up as a difference against the
    /// same frame without it: the count is the whole frame's.
    pub fn shapes_painted(&self) -> usize {
        self.harness.inner.output().shapes.len()
    }

    /// The action the map returned, which the application acts on. `None`
    /// while no frame has returned one.
    pub fn returned_action(&self) -> Option<MapAction> {
        self.harness.state().returned_action
    }

    /// The callout the last frame dismissed, which the application removes
    /// from its store.
    pub fn dismissed_callout(&self) -> Option<CalloutId> {
        self.harness.state().dismissed_callout
    }

    /// The time range of the fixes the last frame drew, which the
    /// application takes as the range the plot follows.
    pub fn drawn_time_range(&self) -> Option<TimeRange> {
        self.harness.state().drawn_time_range
    }

    /// The rectangles the last frame stroked, in the frame coordinates.
    pub fn stroked_rects(&self) -> Vec<egui::Rect> {
        self.stroked_rects_with_their_strokes()
            .into_iter()
            .map(|(rect, _, _)| rect)
            .collect()
    }

    /// The rectangles the last frame stroked, with the width and the colour
    /// of each stroke.
    pub fn stroked_rects_with_their_strokes(&self) -> Vec<(egui::Rect, f32, egui::Color32)> {
        self.harness
            .inner
            .output()
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect) if rect.stroke.width > 0.0 => {
                    Some((rect.rect, rect.stroke.width, rect.stroke.color))
                }
                _ => None,
            })
            .collect()
    }

    /// The triangles the last frame painted with a fill and a line around
    /// them, with the area they were painted into.
    pub fn outlined_triangles(&self) -> Vec<(egui::Rect, Vec<egui::Pos2>)> {
        self.harness
            .inner
            .output()
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Path(path)
                    if path.points.len() == 3
                        && path.stroke.width > 0.0
                        && path.fill != egui::Color32::TRANSPARENT =>
                {
                    Some((clipped.clip_rect, path.points.clone()))
                }
                _ => None,
            })
            .collect()
    }

    pub fn enable_motion(&self) {
        self.harness
            .inner
            .ctx
            .all_styles_mut(|style| style.animation_time = 0.2);
    }

    pub fn repaint_delay(&self) -> Duration {
        self.harness
            .inner
            .output()
            .viewport_output
            .get(&ViewportId::ROOT)
            .map_or(Duration::MAX, |output| output.repaint_delay)
    }

    pub fn painted_circles(&self) -> Vec<PaintedCircle> {
        self.harness
            .inner
            .output()
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Circle(circle) => Some(PaintedCircle {
                    center: circle.center,
                    radius: circle.radius,
                    fill: circle.fill,
                    stroke_width: circle.stroke.width,
                    stroke_color: circle.stroke.color,
                }),
                _ => None,
            })
            .collect()
    }

    /// The log hexagon the last frame published under the cursor.
    pub fn hovered_log_glyph(&self) -> Option<LogMatchGlyph> {
        self.harness.state().draw.log_hover.glyph.clone()
    }

    /// The log hexagon a click published for the viewer to open on.
    pub fn clicked_log_glyph(&self) -> Option<LogMatchGlyph> {
        self.harness.state().draw.clicked_log_glyph.clone()
    }

    /// Renders one frame that reads a pointer move to `target`.
    pub fn move_pointer_to(&mut self, target: egui::Pos2) {
        self.harness.inner.hover_at(target);
        self.harness.step();
    }

    /// The primary hover candidate one frame after the frame that reads the
    /// pointer move to `target`: egui reads a widget's hover against the
    /// widget rect of the previous frame.
    pub fn primary_hover_candidate_at(&mut self, target: egui::Pos2) -> Option<MapElementRef> {
        self.move_pointer_to(target);
        self.render_one_more_frame();
        self.map().and_then(|map| map.hover_candidates.primary())
    }

    /// Pin a present recorded element through the same checked presence policy
    /// production click routes use.
    pub fn pin(&mut self, point_ref: MapElementRef) -> bool {
        let state = self.harness.state_mut();
        let MapSceneState {
            draw,
            overlays,
            files,
            visibility,
            ..
        } = state;
        let scope = MapEligibility::new(
            files,
            visibility,
            &draw.filter,
            overlays.query_matches.as_ref(),
            &draw.generated_marker_visibility,
            &draw.event_marker_visibility,
        )
        .with_display_mask(draw.display_mask);
        draw.highlight.toggle_sticky_if_drawn(scope, point_ref)
    }

    /// The pinned point after [`Self::click_at`] `target`.
    pub fn point_pinned_by_a_click_at(&mut self, target: egui::Pos2) -> Option<MapElementRef> {
        self.click_at(target);
        self.finish_primary_click();
        self.draw_state().highlight.sticky()
    }

    /// Moves the pointer to `target` and runs past egui's hover delay, which
    /// is what a tooltip needs to open and lay itself out.
    pub fn hover_at_and_settle(&mut self, target: egui::Pos2) {
        self.harness.inner.hover_at(target);
        for _ in 0..TOOLTIP_SETTLE_FRAMES {
            self.harness.run();
        }
    }

    /// Presses and releases the primary button at `target`, one frame for the
    /// move and one for the click.
    pub fn click_at(&mut self, target: egui::Pos2) {
        self.harness.inner.click_at(target);
    }

    pub fn finish_primary_click(&mut self) {
        let now = self.harness.inner.ctx.input(|input| input.time);
        let delay = self
            .harness
            .inner
            .ctx
            .options(|options| options.input_options.max_double_click_delay);
        self.harness.inner.input_mut().time = Some(now + delay);
        self.harness.step();
        self.harness.inner.input_mut().time = None;
    }

    pub fn release_camera_overrides(&mut self) {
        let state = self.harness.state_mut();
        state.zoom = None;
        state.draw.center_request = None;
    }

    /// [`Self::click_at`] with the secondary button, which opens the map's
    /// context menu on the element under the pointer.
    pub fn secondary_click_at(&mut self, target: egui::Pos2) {
        self.harness.inner.secondary_click_at(target);
    }

    /// Renders one frame that reads a press of Escape, which closes the
    /// disambiguation popup and the context menu.
    pub fn press_escape(&mut self) {
        self.harness.inner.key_press(egui::Key::Escape);
        self.harness.step();
    }

    /// The labels the last frame left open, in text order.
    ///
    /// The lines of one label are joined the way the tooltip stacks them. The
    /// order is the text's and not the screen's: a label's rect is not settled
    /// on the frame it opens.
    pub fn hover_labels(&self) -> Vec<HoverLabel> {
        let mut labels: Vec<HoverLabel> = self
            .open_tooltip_layers()
            .into_iter()
            .map(|(id, rect)| HoverLabel {
                rect,
                text: self.lines_under(id).join("\n"),
            })
            .filter(|label| !label.text.is_empty())
            .collect();
        labels.sort_by(|left, right| left.text.cmp(&right.text));
        labels
    }

    /// Whether an egui popup is open, which is the flag
    /// [`MapHighlight::shows_hover_label`] reads. The map's context menu is
    /// one. The disambiguation popup is an [`egui::Area`] and is not.
    pub fn any_popup_is_open(&self) -> bool {
        self.harness.inner.ctx.any_popup_open()
    }

    pub fn disambiguation_popup_is_open(&self) -> bool {
        self.map().is_some_and(NavMap::disambiguation_is_open)
    }

    /// [`Self::hover_labels`] as their texts alone.
    pub fn hover_label_texts(&self) -> Vec<String> {
        self.hover_labels()
            .into_iter()
            .map(|label| label.text)
            .collect()
    }

    /// The texts of the labels the last frame left open, the topmost on the
    /// screen first, which is the order the map stacks them in.
    ///
    /// Only a frame that had every one of those labels open already reads
    /// this way: a label of a tooltip that opened this frame is laid out away
    /// from where the tooltip will be drawn.
    pub fn hover_label_texts_top_to_bottom(&self) -> Vec<String> {
        let mut labels = self.hover_labels();
        labels.sort_by(|left, right| left.rect.top().total_cmp(&right.rect.top()));
        labels.into_iter().map(|label| label.text).collect()
    }

    pub fn snapshot(&mut self, name: &str) {
        self.harness.snapshot_with_mesh_edge_tolerance(name);
    }

    /// The id and rect of every layer the last frame left open at
    /// [`egui::Order::Tooltip`], which is where all three of the map's label
    /// mechanisms draw.
    fn open_tooltip_layers(&self) -> Vec<(egui::Id, egui::Rect)> {
        self.harness.inner.ctx.memory(|memory| {
            memory
                .areas()
                .visible_layer_ids()
                .into_iter()
                .filter(|layer| layer.order == egui::Order::Tooltip)
                .filter_map(|layer| Some((layer.id, memory.area_rect(layer.id)?)))
                .collect()
        })
    }

    /// The label lines drawn under the accesskit node of the layer `id`,
    /// which resolves them by the tree and not by their rects: a label of a
    /// tooltip that opened this frame is laid out away from where the tooltip
    /// will be drawn.
    fn lines_under(&self, id: egui::Id) -> Vec<String> {
        let accesskit_id = id.accesskit_id();
        self.harness
            .inner
            .query(By::new().predicate(move |node| node.locate().0 == accesskit_id))
            .map(|root| {
                root.children_recursive()
                    .filter(|node| node.accesskit_node().role() == egui::accesskit::Role::Label)
                    .map(|node| node.accesskit_node().value().unwrap_or_default())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The moment each fix of the recording was made, in fix order.
fn fix_times(files: &[LoadedFile]) -> Vec<Timestamp> {
    files
        .first()
        .and_then(|file| file.tracks.first())
        .map(|track| {
            track
                .points
                .iter()
                .map(|point| point.tpv.time().utc())
                .collect()
        })
        .unwrap_or_default()
}

/// Where the map draws the fixes of track 0 of the first recording, in
/// normalized Mercator.
pub fn drawn_positions(files: &[LoadedFile]) -> Vec<MercPoint> {
    files
        .first()
        .and_then(|file| file.tracks.first())
        .and_then(LoadedTrack::placed_points)
        .map(|placed| placed.iter().map(|point| point.merc()).collect())
        .unwrap_or_default()
}

/// The position of the fix at `index`, in degrees. A case centres the camera
/// on it, which draws what sits at that fix in the middle of the viewport.
pub fn fix_position(files: &[LoadedFile], index: usize) -> (f64, f64) {
    files
        .first()
        .and_then(|file| file.tracks.first())
        .and_then(LoadedTrack::placed_points)
        .and_then(|placed| placed.get(index))
        .map(|point| {
            let (lat, lon) = point.resolved_position();
            (lat.as_degrees(), lon.as_degrees())
        })
        .unwrap_or_default()
}

/// A log of one line per fix of the recording, each timestamped at that fix.
pub fn a_log_over(files: &[LoadedFile]) -> Arc<ParsedLog> {
    let text: String = fix_times(files)
        .into_iter()
        .map(|time| {
            format!(
                "{} tracklogd[311]: heading hold engaged\n",
                time.strftime("%Y-%m-%d %H:%M:%S")
            )
        })
        .collect();
    let parsed = gt_logfile::parse_log(LogText::decode_lossy(text.as_bytes()), epoch())
        .expect("the generated lines carry ISO 8601 timestamps");
    Arc::new(parsed)
}

/// One layer of hexagons over the entries in `entries`, each at the position of
/// the fix it was recorded at, as a layer chip puts them on the map.
pub fn matches_over(
    files: &[LoadedFile],
    log: &Arc<ParsedLog>,
    entries: Range<usize>,
) -> LogMatches {
    let positions = drawn_positions(files);
    let matches: Vec<LogMatch> = entries
        .filter_map(|entry_index| {
            Some(LogMatch {
                merc: *positions.get(entry_index)?,
                entry_index,
                fix: FixRef::new(track0(), PointIdx::new(entry_index)),
            })
        })
        .collect();
    LogMatches::from_layers(vec![LogMatchLayer {
        color: LogMatchColor::LayerSlot {
            index: 0,
            shared: false,
        },
        log: LogMatchSource {
            id: LoadedLogId::new(1),
            parsed: Arc::clone(log),
            display_name: None,
        },
        matches,
    }])
}

/// A click on the fix at `fix_index` reaches two elements, the fix and an
/// event marker: `files` with that marker added at the fix's position and
/// instant.
pub fn with_an_event_marker_on_a_fix(files: Vec<LoadedFile>, fix_index: usize) -> Vec<LoadedFile> {
    with_a_marker_on_a_fix(files, fix_index, |track, time, lat, lon| {
        track.event_markers.push(EventMarker::new(
            EventTime::new(SysTime::from_utc(time), None),
            EVENT_MARKER_ON_A_FIX_PATH.to_owned(),
            None,
            lat,
            lon,
        ));
    })
}

/// `files` with a [`GeneratedMarkerKind::GnssFixLost`] marker added at the
/// position and instant of the fix at `fix_index`.
pub fn with_a_generated_marker_on_a_fix(
    files: Vec<LoadedFile>,
    fix_index: usize,
) -> Vec<LoadedFile> {
    with_a_marker_on_a_fix(files, fix_index, |track, time, lat, lon| {
        track.generated_markers.push(GeneratedMarker {
            time,
            kind: GeneratedMarkerKind::GnssFixLost,
            lat,
            lon,
            merc: gt_types::mercator::normalize(lat, lon),
        });
    })
}

/// `files` with a custom marker added at the position and instant of the fix
/// at `fix_index`.
pub fn with_a_custom_marker_on_a_fix(files: Vec<LoadedFile>, fix_index: usize) -> Vec<LoadedFile> {
    with_a_marker_on_a_fix(files, fix_index, |track, time, lat, lon| {
        track.custom_markers.push(CustomMarker::new(
            time,
            CUSTOM_MARKER_ON_A_FIX_LABEL.to_owned(),
            MarkerIcon::Pin,
            lat,
            lon,
        ));
    })
}

/// `files` after `push_marker` runs on the first track with the instant and the
/// position of the fix at `fix_index`.
fn with_a_marker_on_a_fix(
    mut files: Vec<LoadedFile>,
    fix_index: usize,
    push_marker: impl FnOnce(&mut LoadedTrack, Timestamp, Latitude, Longitude),
) -> Vec<LoadedFile> {
    if let Some(track) = files.first_mut().and_then(|file| file.tracks.first_mut())
        && let Some(fix) = track.points.get(fix_index)
        && let Some((lat, lon)) = fix.tpv.position()
    {
        let time = fix.tpv.time().utc();
        push_marker(track, time, lat, lon);
    }
    files
}

/// The interference layer a case draws: one cell around `position`, over which
/// 2 of 100 aircraft reported low navigation accuracy. The cell covers the
/// whole viewport at the zoom that frames a walking track: an H3 resolution 4
/// cell spans about 22 km.
pub fn an_interference_cell_around(position: (f64, f64)) -> JamDataset {
    let (latitude, longitude) = position;
    let cell = h3o::LatLng::new(latitude, longitude)
        .expect("a position on the globe")
        .to_cell(gt_jam::H3_RESOLUTION);
    JamDataset::new(
        Offset::UTC.to_datetime(epoch()).date(),
        vec![HexObservation {
            cell,
            good: 98,
            bad: 2,
        }],
    )
}

/// The interference layer over a ring of seven cells around `position`, one
/// per tally of [`INTERFERENCE_RING_TALLIES`], which covers the whole ramp
/// from clear to heavy and both low-sample fills.
pub fn an_interference_ring_around(position: (f64, f64)) -> JamDataset {
    let (latitude, longitude) = position;
    let center = h3o::LatLng::new(latitude, longitude)
        .expect("a position on the globe")
        .to_cell(gt_jam::H3_RESOLUTION);
    let observations = center
        .grid_disk::<Vec<_>>(1)
        .into_iter()
        .zip(INTERFERENCE_RING_TALLIES)
        .map(|(cell, (good, bad))| HexObservation { cell, good, bad })
        .collect();
    JamDataset::new(Offset::UTC.to_datetime(epoch()).date(), observations)
}

/// One straight snapped edge running west to east through `merc`, matched to a
/// named road whose class, speed limit and surface the edge's hover label
/// states.
pub fn a_snapped_edge_at(merc: MercPoint) -> SnappedTrackGeometry {
    SnappedTrackGeometry {
        segments: vec![SnappedSegment {
            points: vec![
                MercPoint {
                    x: merc.x - SNAPPED_EDGE_HALF_LENGTH_MERC,
                    y: merc.y,
                },
                MercPoint {
                    x: merc.x + SNAPPED_EDGE_HALF_LENGTH_MERC,
                    y: merc.y,
                },
            ],
            recorded_points: Vec::new(),
            edge_spans: vec![SnappedEdgeSpan {
                start: 0,
                end: 2,
                edge: 0,
            }],
        }],
        edges: vec![SnappedEdgeInfo {
            name: Some("H.C. Andersens Boulevard".to_owned()),
            road_class: Some("Tertiary".to_owned()),
            speed_limit: Some("50 km/h".to_owned()),
            surface: Some("Paved smooth".to_owned()),
        }],
        whiskers: Vec::new(),
    }
}

/// [`a_snapped_edge_at`] the position `position` states in degrees, as the
/// only snapped track of the first recording.
pub fn a_snapped_edge_through(position: (f64, f64)) -> SnappedTracks {
    let (latitude, longitude) = position;
    let merc = gt_types::mercator::normalize(Latitude::new(latitude), Longitude::new(longitude));
    let mut snapped = SnappedTracks::default();
    snapped.insert(track0(), Arc::new(a_snapped_edge_at(merc)));
    snapped
}

/// The viewport every case draws into, in logical pixels.
pub const VIEWPORT: egui::Vec2 = egui::vec2(800.0, 600.0);

/// Frames a case runs before it reads what the map drew: the first one frames
/// the recording, and the rest settle the load animation.
pub const FRAMES_TO_SETTLE: usize = 8;

/// Frames a case runs after it moves the pointer, past egui's hover delay and
/// the layout of the tooltip that opens.
pub const TOOLTIP_SETTLE_FRAMES: usize = 60;

/// The map's own default centre, which it keeps while no fit runs.
const CENTER_LAT: f64 = 55.676;
pub const CENTER_LON: f64 = 12.565;

/// Longitude between consecutive fixes of a walking track, about 63 m at this
/// latitude. The whole track draws without a fit: thirty of these steps span a
/// third of the viewport at the map's default zoom of 16.
pub const WALKING_STEP_DEGREES: f64 = 0.001;

/// Fixes of [`a_walking_recording`].
pub const WALKING_FIX_COUNT: usize = 30;

/// The fix mid-way along [`a_walking_recording`]. A scene
/// [`MapScene::centred_on_fix`] with it draws that fix at [`viewport_center`].
pub const CENTRE_FIX: usize = 15;

/// Where the two tracks of [`a_recording_of_two_tracks_meeting_mid_route`]
/// meet, in degrees.
pub const MID_ROUTE_MEETING_DEGREES: (f64, f64) = (CENTER_LAT, CENTER_LON);

/// Fixes per leg of a track of [`a_recording_of_round_trips_from_one_door`],
/// which walks each leg out and back.
const ROUND_TRIP_STEPS_PER_LEG: usize = 10;

/// How far the first fix of each track of
/// [`a_recording_of_round_trips_from_one_door`] sits from the door: about 11 m
/// north, 6 m east.
const DOOR_SCATTER_DEGREES: f64 = 0.000_1;

/// Fixes per track of [`a_recording_of_two_tracks_meeting_mid_route`].
const MID_ROUTE_FIXES: usize = 12;

/// Ground distance between consecutive fixes of a track of
/// [`a_recording_of_two_tracks_meeting_mid_route`].
const MID_ROUTE_STEP_METRES: f64 = 20.0;

/// The variant path of the event marker that [`with_an_event_marker_on_a_fix`]
/// adds.
pub const EVENT_MARKER_ON_A_FIX_PATH: &str = "power/boot";

const CUSTOM_MARKER_ON_A_FIX_LABEL: &str = "Coffee stop";

/// Where every marker of [`a_recording_with_every_marker_kind`] sits, in
/// degrees.
pub const MARKER_POSITION_DEGREES: (f64, f64) = (55.686_7, 12.563_8);

/// The path [`a_recording_with_every_marker_kind`] was loaded from.
const RECORDING_FILENAME: &str = "snapshot_test.gtd";

/// The distance [`a_recording_with_every_marker_kind`] states, which is what
/// the map frames its baselines at.
const RECORDING_DISTANCE_KM: f64 = 5.0;

/// The tallies of [`an_interference_ring_around`], from a cell no aircraft
/// reported trouble in to two cells too thinly sampled to colour.
const INTERFERENCE_RING_TALLIES: [(u32, u32); 7] = [
    (400, 0),
    (98, 2),
    (94, 6),
    (90, 10),
    (60, 40),
    (2, 2),
    (1, 1),
];

/// Half the length of the snapped edge, in normalized Mercator: about 2 km
/// each way, which crosses the whole viewport at the zoom that frames a
/// walking track.
const SNAPPED_EDGE_HALF_LENGTH_MERC: f64 = 1.0e-4;
