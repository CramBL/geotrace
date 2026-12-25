use std::fmt;
use std::fs::File;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use geotrace_sdk::jiff::Timestamp as SdkTimestamp;
use geotrace_sdk::{
    AnnotationIcon as SdkAnnotationIcon, Constellation as SdkConstellation,
    DebugTimeRepair as SdkDebugTimeRepair, EventMarker as SdkEventMarker,
    EventMarkerColor as SdkEventMarkerColor, EventMarkerIconChoice as SdkEventMarkerIconChoice,
    EventMarkerPoint, EventMarkerStyle as SdkEventMarkerStyle, Marker as SdkMarker,
    MarkerIcon as SdkMarkerIcon, NavFile, NavFileBuilder, NavFileOpenMode, NavFixTime,
    Satellite as SdkSatellite, SatelliteReport, SignedDuration as SdkSignedDuration,
    TravelMode as SdkTravelMode,
};
use gt_track_builder::{SegmentationConfig, TrackPartition};
use gt_types::coordinates::{CoordinateAxis, OutOfRange, RawDegrees};
use gt_types::load_warning;
use gt_types::satellites::{Constellation, Satellite, Satellites};
use gt_types::time_types::{EventTime, FixTimestamp, GpsTime, SysTime};
use gt_types::{
    AlterationWording, BootClockBackwardStep, Channel, CustomMarker, EventMarker, EventMarkerStyle,
    FileSource, Latitude, LoadWarning, LoadedFile, Longitude, MarkerColor, MarkerIcon, NavPoint,
    RecordedLatitude, RecordedLongitude, SystemBootComparison, SystemBootTimePair,
    TimePositionVelocity, TravelMode,
};

pub use error::LoadError;
pub use geotrace_sdk::{BundledLog, Error as SdkError};

mod error;
mod navigation;

/// Derive a stable grouping identity from GTD file metadata.
///
/// Priority:
/// 1. Explicit SDK-supplied identity - returned as-is.
/// 2. `meta_title` and/or `meta_device` - combined as `auto:title::device`,
///    `auto:title`, or `auto:device`.
/// 3. Filename fallback - `auto:<filename>`.
pub fn derive_identity(
    explicit: Option<&str>,
    title: Option<&str>,
    device: Option<&str>,
    filename: &str,
) -> String {
    if let Some(id) = explicit {
        return id.to_owned();
    }

    // A filename already prefixed with auto: is used as-is.
    if filename.starts_with("auto:") {
        return filename.to_owned();
    }

    match (title, device) {
        (Some(t), Some(d)) => format!("auto:{t}::{d}"),
        (Some(t), None) => format!("auto:{t}"),
        (None, Some(d)) => format!("auto:{d}"),
        (None, None) => format!("auto:{filename}"),
    }
}

pub struct LoadedGtd {
    pub file: LoadedFile,
    pub identity: String,
    pub bundled_logs: Vec<BundledLog>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DebugTimeRepairConfig {
    pub backward_jump_threshold: Duration,
}

impl DebugTimeRepairConfig {
    fn sdk_config(self) -> Result<SdkDebugTimeRepair, LoadError> {
        let threshold = SdkSignedDuration::new(
            self.backward_jump_threshold.num_seconds(),
            self.backward_jump_threshold.subsec_nanos(),
        );
        SdkDebugTimeRepair::new(threshold).map_err(LoadError::from)
    }
}

pub(crate) fn chrono_from_sdk_timestamp(ts: SdkTimestamp) -> DateTime<Utc> {
    let nanos = ts.subsec_nanosecond();
    let (secs, subsec_nanos) = if nanos < 0 {
        (
            ts.as_second() - 1,
            (nanos + NANOS_PER_SECOND).cast_unsigned(),
        )
    } else {
        (ts.as_second(), nanos.cast_unsigned())
    };
    DateTime::from_timestamp(secs, subsec_nanos).unwrap_or(DateTime::UNIX_EPOCH)
}

fn chrono_duration_from_sdk(duration: SdkSignedDuration) -> Duration {
    Duration::seconds(duration.as_secs())
        + Duration::nanoseconds(i64::from(duration.subsec_nanos()))
}

fn to_uom_velocity(v: geotrace_sdk::Velocity) -> uom::si::f64::Velocity {
    uom::si::f64::Velocity::new::<uom::si::velocity::meter_per_second>(v.as_meters_per_second())
}

fn to_uom_angle(a: geotrace_sdk::Angle) -> uom::si::f64::Angle {
    uom::si::f64::Angle::new::<uom::si::angle::degree>(a.as_degrees())
}

/// Load a `.gtd` file from `path`, segment it into tracks, and return a fully
/// populated `LoadedFile`.
pub fn load_file(path: impl AsRef<Path>) -> Result<LoadedFile, LoadError> {
    load_file_with_progress(path, |_, _| {}, &SegmentationConfig::default())
}

/// Parse a `.gtd` file from raw bytes (e.g. delivered via drag-and-drop on Wayland).
pub fn load_bytes(bytes: &[u8], filename: String) -> Result<LoadedFile, LoadError> {
    load_bytes_with_progress(bytes, filename, |_, _| {}, &SegmentationConfig::default())
}

/// Like [`load_file`] but calls `progress(fraction, stage)` at key milestones so
/// the caller can drive a progress bar. `fraction` is in `[0.0, 1.0]`.
pub fn load_file_with_progress(
    path: impl AsRef<Path>,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
) -> Result<LoadedFile, LoadError> {
    load_gtd_file_with_progress(path, progress, config).map(|loaded| loaded.file)
}

pub fn load_gtd_file_with_progress(
    path: impl AsRef<Path>,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
) -> Result<LoadedGtd, LoadError> {
    load_gtd_file_with_progress_and_time_repair(path, progress, config, None)
}

pub fn load_gtd_file_with_debug_time_repair_progress(
    path: impl AsRef<Path>,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
    time_repair: DebugTimeRepairConfig,
) -> Result<LoadedGtd, LoadError> {
    load_gtd_file_with_progress_and_time_repair(path, progress, config, Some(time_repair))
}

fn load_gtd_file_with_progress_and_time_repair(
    path: impl AsRef<Path>,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
    time_repair: Option<DebugTimeRepairConfig>,
) -> Result<LoadedGtd, LoadError> {
    let path = path.as_ref();
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_else(|| path.to_str().unwrap_or("unknown"))
        .to_owned();
    progress(0.05, STAGE_READING);
    let file = File::open(path)?;
    progress(0.20, STAGE_PARSING);
    let open_mode = time_repair
        .map(DebugTimeRepairConfig::sdk_config)
        .transpose()?
        .map_or(NavFileOpenMode::Regular, NavFileOpenMode::DebugTimeRepair);
    let nav_file = NavFile::read_with_mode(file, open_mode)?;
    let source = FileSource::GtdPath(path.to_path_buf());
    build_loaded_gtd(
        &nav_file,
        filename,
        source,
        progress,
        config,
        time_repair,
        None,
    )
}

fn build_loaded_gtd(
    nav_file: &NavFile,
    filename: String,
    source: FileSource,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
    time_repair: Option<DebugTimeRepairConfig>,
    track_ranges: Option<Vec<Range<usize>>>,
) -> Result<LoadedGtd, LoadError> {
    let debug_time_repair_threshold = time_repair
        .map(|config| config.backward_jump_threshold)
        .or_else(|| {
            nav_file
                .debug_time_repair_tag()
                .map(|tag| chrono_duration_from_sdk(tag.backward_jump_threshold()))
        });
    progress(0.65, STAGE_CONVERTING);
    let contents = from_nav_file(nav_file, debug_time_repair_threshold)?;
    progress(0.90, STAGE_SEGMENTING);
    let identity = derive_identity(
        nav_file.meta().identity(),
        nav_file.meta().title(),
        nav_file.meta().device(),
        &filename,
    );
    let points = &contents.nav_points;
    let partition = track_ranges
        .and_then(|ranges| TrackPartition::from_ranges(points, ranges))
        .unwrap_or_else(|| TrackPartition::segmented(points, &config.track_layout));
    let file = gt_track_builder::build_loaded_file_from_partition(
        filename,
        partition,
        &contents.markers,
        contents.event_markers,
        contents.event_marker_styles,
        &contents.channels,
        config,
        source,
        file_meta_from_nav(nav_file, debug_time_repair_threshold),
        contents.load_warnings,
    );
    Ok(LoadedGtd {
        file,
        identity,
        bundled_logs: nav_file.bundled_logs().to_vec(),
    })
}

/// Capture the recording's SDK file metadata (title/device/notes/travel mode)
/// for display in the app. The identity is handled separately by
/// [`derive_identity`].
fn file_meta_from_nav(
    nav_file: &NavFile,
    debug_time_repair_threshold: Option<Duration>,
) -> gt_track_builder::FileMeta {
    let meta = nav_file.meta();
    gt_track_builder::FileMeta {
        title: meta.title().map(str::to_owned),
        device: meta.device().map(str::to_owned),
        notes: meta.notes().map(str::to_owned),
        travel_mode: meta.travel_mode().map(convert_travel_mode),
        debug_time_repair_threshold,
    }
}

/// Map the SDK's wire-format travel mode onto the app type. Unknown wire
/// values stay preserved verbatim across the boundary.
fn convert_travel_mode(mode: &SdkTravelMode) -> TravelMode {
    match mode {
        SdkTravelMode::Car => TravelMode::Car,
        SdkTravelMode::Motorcycle => TravelMode::Motorcycle,
        SdkTravelMode::Bicycle => TravelMode::Bicycle,
        SdkTravelMode::Pedestrian => TravelMode::Pedestrian,
        SdkTravelMode::Boat => TravelMode::Boat,
        SdkTravelMode::Rail => TravelMode::Rail,
        SdkTravelMode::Aircraft => TravelMode::Aircraft,
        SdkTravelMode::Unknown(raw) => TravelMode::Unknown(raw.clone()),
    }
}

/// Like [`load_bytes`] but calls `progress(fraction, stage)` at key milestones.
pub fn load_bytes_with_progress(
    bytes: &[u8],
    filename: String,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
) -> Result<LoadedFile, LoadError> {
    load_gtd_bytes_with_progress(bytes, filename, progress, config).map(|loaded| loaded.file)
}

pub fn load_gtd_bytes_with_progress(
    bytes: &[u8],
    filename: String,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
) -> Result<LoadedGtd, LoadError> {
    load_gtd_bytes_with_progress_and_time_repair(bytes, filename, progress, config, None)
}

pub fn load_gtd_bytes_with_debug_time_repair_progress(
    bytes: &[u8],
    filename: String,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
    time_repair: DebugTimeRepairConfig,
) -> Result<LoadedGtd, LoadError> {
    load_gtd_bytes_with_progress_and_time_repair(
        bytes,
        filename,
        progress,
        config,
        Some(time_repair),
    )
}

fn load_gtd_bytes_with_progress_and_time_repair(
    bytes: &[u8],
    filename: String,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
    time_repair: Option<DebugTimeRepairConfig>,
) -> Result<LoadedGtd, LoadError> {
    let source = FileSource::GtdBytes(Arc::from(bytes));
    load_gtd_contents(bytes, filename, source, progress, config, time_repair, None)
}

/// Uses the stored ranges when they partition the decoded fixes in order.
/// Otherwise the loader segments the fixes using `config`.
pub fn load_stored_gtd_bytes_with_progress(
    StoredGtdBytes(bytes): StoredGtdBytes<'_>,
    filename: String,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
    time_repair: Option<DebugTimeRepairConfig>,
    track_ranges: Vec<Range<usize>>,
) -> Result<LoadedGtd, LoadError> {
    let source = FileSource::GtdBytes(Arc::from(bytes));
    load_gtd_contents(
        bytes,
        filename,
        source,
        progress,
        config,
        time_repair,
        Some(track_ranges),
    )
}

pub fn load_gtd_path_contents(
    bytes: &[u8],
    path: &Path,
    filename: String,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
    time_repair: Option<DebugTimeRepairConfig>,
) -> Result<LoadedGtd, LoadError> {
    let source = FileSource::GtdPath(path.to_owned());
    load_gtd_contents(bytes, filename, source, progress, config, time_repair, None)
}

fn load_gtd_contents(
    bytes: &[u8],
    filename: String,
    source: FileSource,
    progress: impl Fn(f32, &'static str),
    config: &SegmentationConfig,
    time_repair: Option<DebugTimeRepairConfig>,
    track_ranges: Option<Vec<Range<usize>>>,
) -> Result<LoadedGtd, LoadError> {
    progress(0.15, STAGE_PARSING);
    let open_mode = time_repair
        .map(DebugTimeRepairConfig::sdk_config)
        .transpose()?
        .map_or(NavFileOpenMode::Regular, NavFileOpenMode::DebugTimeRepair);
    let nav_file = NavFile::read_with_mode(bytes, open_mode)?;
    build_loaded_gtd(
        &nav_file,
        filename,
        source,
        progress,
        config,
        time_repair,
        track_ranges,
    )
}

pub struct StoredGtdBytes<'a>(pub &'a [u8]);

/// Compares the recorded content decoded by [`NavFile`].
pub fn same_recorded_payload(
    incoming: &[u8],
    StoredGtdBytes(stored): StoredGtdBytes<'_>,
) -> Result<bool, LoadError> {
    Ok(NavFile::read(incoming)?.equals_ignoring_build_provenance(&NavFile::read(stored)?))
}

/// Re-encode a `.gtd` recording with the nav points in `drop_ranges` removed.
///
/// Each range is a half-open `[start, end)` slice of the original nav-point
/// sequence - the same index ranges that track segmentation produces (see
/// [`gt_track_builder::segment_tracks`]). The fixes in those ranges and their
/// satellite reports are dropped. File metadata, markers, event markers, their
/// styles, channels, and bundled logs are all preserved. Marker and event-marker
/// positions are re-interpolated from the surviving fixes by the SDK builder, in
/// lenient mode so a marker that ends up outside the surviving time range is
/// clamped with a warning.
///
/// This is the persisted half of a permanent per-track delete: once the new
/// bytes replace the old recording, the dropped points cannot be recovered.
pub fn reencode_dropping_ranges(
    bytes: &[u8],
    drop_ranges: &[std::ops::Range<usize>],
    time_repair: Option<DebugTimeRepairConfig>,
) -> Result<Vec<u8>, LoadError> {
    let explicit_repair = time_repair
        .map(DebugTimeRepairConfig::sdk_config)
        .transpose()?;
    let open_mode =
        explicit_repair.map_or(NavFileOpenMode::Regular, NavFileOpenMode::DebugTimeRepair);
    let nav_file = NavFile::read_with_mode(bytes, open_mode)?;
    let point_count = nav_file.nav_points().len();

    // Mark every index that falls inside a dropped range. Ranges past the end
    // are clamped so a stale range can never panic the re-encode.
    let mut dropped = vec![false; point_count];
    for range in drop_ranges {
        let end = range.end.min(point_count);
        for slot in dropped.iter_mut().take(end).skip(range.start) {
            *slot = true;
        }
    }

    let mut recorder = NavFileBuilder::new()
        .with_meta(nav_file.meta().clone())
        .with_lenient_errors()
        .open();

    let retained = nav_file
        .nav_points()
        .iter()
        .zip(&dropped)
        .filter_map(|(point, drop)| (!drop).then_some(point));
    for point in retained.clone() {
        recorder.add_nav_fix(point.fix);
    }

    for marker in nav_file.markers() {
        recorder.add_annotation(marker.annotation.clone());
    }

    for event in nav_file.event_markers() {
        let marker = SdkEventMarker::builder()
            .variant_path(event.variant_path.clone())
            .time(event.time)
            .maybe_annotation(event.annotation.clone())
            .build()?;
        recorder.add_event_marker(marker);
    }

    for style in nav_file.event_marker_styles() {
        recorder.add_event_marker_style(style.clone());
    }

    // Channels are their own time series, independent of the dropped point
    // ranges, so carry them through unchanged. Samples that end up outside every
    // surviving track are dropped when the reencoded file is next segmented.
    for channel in nav_file.channels() {
        recorder.add_channel(channel.clone());
    }

    for bundled_log in nav_file.bundled_logs() {
        recorder.add_bundled_log(bundled_log.clone());
    }

    let mut rebuilt = recorder.finish()?;
    // The SDK sorts fixes for marker interpolation. Stored row ranges use recording order.
    for (point, original) in rebuilt.nav_points_mut().iter_mut().zip(retained) {
        point.clone_from(original);
    }
    if let Some(tag) = explicit_repair.or_else(|| nav_file.debug_time_repair_tag()) {
        rebuilt.set_applied_debug_time_repair_tag(tag);
    }
    let mut out = Vec::new();
    rebuilt.write(&mut out)?;
    Ok(out)
}

fn satellite_warnings_from_nav_file(nav_file: &NavFile) -> Vec<LoadWarning> {
    geotrace_sdk::collect_satellite_warnings(
        nav_file
            .nav_points()
            .iter()
            .filter_map(|p| p.satellites().as_ref()),
    )
    .into_iter()
    .map(|w| LoadWarning {
        count: w.count,
        issue: w.issue.to_owned(),
        description: w.description.to_owned(),
    })
    .collect()
}

/// One fix's recorded coordinate on one axis, outside that axis' range.
struct CoordinateOutOfRange {
    record: usize,
    degrees: RawDegrees,
}

impl fmt::Display for CoordinateOutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { record, degrees } = self;
        write!(f, "record {record} wrote {degrees}")
    }
}

/// A marker the loader left out: the position written for it is no position.
struct DroppedMarker {
    label: String,
    out_of_range: OutOfRange,
}

impl fmt::Display for DroppedMarker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            label,
            out_of_range,
        } = self;
        write!(f, "{label:?}: {out_of_range}")
    }
}

/// One satellite of one record's report, in the same notation as the app's
/// satellite tables.
struct SatelliteInRecord {
    record: usize,
    constellation: Constellation,
    prn: u32,
}

impl SatelliteInRecord {
    fn from_row(row: &SdkSatellite, record: usize) -> Self {
        Self {
            record,
            constellation: convert_constellation(row.constellation),
            prn: row.prn,
        }
    }
}

impl fmt::Display for SatelliteInRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            record,
            constellation,
            prn,
        } = self;
        write!(f, "record {record}: {}{prn:02}", constellation.prn_prefix())
    }
}

/// A satellite whose several rows in one report the loader folded into one.
struct MergedSatelliteRows {
    satellite: SatelliteInRecord,
    rows: usize,
}

impl fmt::Display for MergedSatelliteRows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { satellite, rows } = self;
        write!(f, "{satellite} on {rows} rows")
    }
}

/// An event marker style holding a color field that is not a `#RRGGBB` hex
/// value.
struct UnrecognizedEventMarkerColor {
    variant_path: String,
    written_color: String,
}

impl fmt::Display for UnrecognizedEventMarkerColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            variant_path,
            written_color,
        } = self;
        write!(f, "{variant_path:?}: {written_color:?}")
    }
}

/// An event marker style with an icon outside the set this build draws.
struct UnrecognizedEventMarkerIcon {
    variant_path: String,
    written_icon_name: String,
}

impl fmt::Display for UnrecognizedEventMarkerIcon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            variant_path,
            written_icon_name,
        } = self;
        write!(f, "{variant_path:?}: {written_icon_name:?}")
    }
}

/// A custom marker whose icon code is outside the set this build draws.
struct UnrecognizedCustomMarkerIcon {
    label: String,
    written_icon_code: u8,
}

impl fmt::Display for UnrecognizedCustomMarkerIcon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            label,
            written_icon_code,
        } = self;
        write!(f, "{label:?}: {written_icon_code}")
    }
}

/// What the loader changed about a recording's event marker styles. The
/// load-warnings dialog lists each change.
#[derive(Default)]
struct EventMarkerStyleAlterations {
    unrecognized_icons: Vec<UnrecognizedEventMarkerIcon>,
    unrecognized_colors: Vec<UnrecognizedEventMarkerColor>,
}

/// What the loader changed about the satellite rows a recording holds, so the
/// load-warnings dialog lists each change and a user can trace a satellite
/// count or a signal strength on screen back to it.
#[derive(Default)]
struct SatelliteAlterations {
    satellites_merged_from_several_rows: Vec<MergedSatelliteRows>,
}

fn coordinates_out_of_range_warning(
    axis: CoordinateAxis,
    fixes: &[CoordinateOutOfRange],
) -> Option<LoadWarning> {
    (!fixes.is_empty()).then(|| LoadWarning {
        count: u32::try_from(fixes.len()).unwrap_or(u32::MAX),
        issue: format!("fix(es) with a {axis} out of range"),
        description: format!(
            "{}. Each is drawn between the fixes around it.",
            load_warning::first_few_listed(fixes)
        ),
    })
}

/// A channel whose sample timestamps step backwards, from a recorder whose
/// clock stepped back while it was sampling.
struct ChannelWithBackwardTimeSteps {
    name: String,
    steps: usize,
    worst_step_back: Duration,
}

impl ChannelWithBackwardTimeSteps {
    /// `None` for a channel whose sample timestamps never step backwards.
    fn of(channel: &Channel) -> Option<Self> {
        let steps = channel.backward_time_steps();
        let worst_step_back = steps.iter().map(|step| step.step_back).max()?;
        Some(Self {
            name: channel.name.clone(),
            steps: steps.len(),
            worst_step_back,
        })
    }
}

impl fmt::Display for ChannelWithBackwardTimeSteps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            name,
            steps,
            worst_step_back,
        } = self;
        write!(
            f,
            "{name:?}: {steps} backward {}, worst {} back",
            gt_fmt::pluralize(*steps, "step", "steps"),
            gt_fmt::format_human_terse_duration(*worst_step_back)
        )
    }
}

fn channels_with_backward_time_steps_warning(
    channels: &[ChannelWithBackwardTimeSteps],
) -> Option<LoadWarning> {
    (!channels.is_empty()).then(|| LoadWarning {
        count: u32::try_from(channels.len()).unwrap_or(u32::MAX),
        issue: "sensor channel(s) whose sample timestamps step backwards".to_owned(),
        description: format!(
            "{}. The recorder's clock stepped back while the channel was sampled: the plot \
            draws each stretch between two backward steps as its own line.",
            load_warning::first_few_listed(channels)
        ),
    })
}

fn dropped_markers_warning(issue: &str, dropped: &[DroppedMarker]) -> Option<LoadWarning> {
    (!dropped.is_empty()).then(|| LoadWarning {
        count: u32::try_from(dropped.len()).unwrap_or(u32::MAX),
        issue: issue.to_owned(),
        description: format!(
            "{}. Left off the map: outside the coordinate ranges.",
            load_warning::first_few_listed(dropped)
        ),
    })
}

struct NavFileContents {
    nav_points: Vec<NavPoint>,
    markers: Vec<CustomMarker>,
    event_markers: Vec<EventMarker>,
    event_marker_styles: Vec<EventMarkerStyle>,
    channels: Vec<Channel>,
    load_warnings: Vec<LoadWarning>,
}

fn from_nav_file(
    nav_file: &NavFile,
    debug_time_repair_threshold: Option<Duration>,
) -> Result<NavFileContents, LoadError> {
    let reference = nav_file.nav_points().iter().find_map(|point| {
        Some(SystemBootTimePair {
            system_time: SysTime::from_utc(chrono_from_sdk_timestamp(point.fix.sys_time()?)),
            boot_time: point.fix.boot_time?,
        })
    });
    let mut previous_boot_reading = None;
    let mut boot_backward_steps = Vec::new();
    let mut nav_points = Vec::with_capacity(nav_file.nav_points().len());
    let mut latitudes_out_of_range: Vec<CoordinateOutOfRange> = Vec::new();
    let mut longitudes_out_of_range: Vec<CoordinateOutOfRange> = Vec::new();
    let mut satellite_alterations = SatelliteAlterations::default();
    let mut evidence_alterations = navigation::EvidenceAlterations::default();

    for (record, sdk_point) in nav_file.nav_points().iter().enumerate() {
        let lat = RecordedLatitude::from_degrees(sdk_point.fix.lat.as_degrees());
        let lon = RecordedLongitude::from_degrees(sdk_point.fix.lon.as_degrees());
        let time = match sdk_point.fix.time {
            NavFixTime::Receiver(gps) | NavFixTime::Both { gps, .. } => {
                FixTimestamp::FromGpsReceiver(GpsTime::from_utc(chrono_from_sdk_timestamp(gps)))
            }
            NavFixTime::Host(host) => {
                FixTimestamp::FromHostClock(SysTime::from_utc(chrono_from_sdk_timestamp(host)))
            }
        };

        let boot_clock_backward_step = sdk_point.fix.boot_time.and_then(|boot_time| {
            let previous = previous_boot_reading.replace((record, boot_time));
            let (previous_record, previous_boot_time) = previous?;
            (boot_time < previous_boot_time).then_some(BootClockBackwardStep {
                previous_record,
                record,
                previous_boot_time,
                boot_time,
            })
        });
        boot_backward_steps.extend(boot_clock_backward_step);
        let comparison = reference.and_then(|reference| {
            let pair = SystemBootTimePair {
                system_time: SysTime::from_utc(chrono_from_sdk_timestamp(
                    sdk_point.fix.sys_time()?,
                )),
                boot_time: sdk_point.fix.boot_time?,
            };
            Some(SystemBootComparison {
                reference,
                delta: pair.system_boot_delta_since(reference),
            })
        });
        let tpv = TimePositionVelocity::builder()
            .time(time)
            .lat(lat)
            .lon(lon)
            .maybe_heading(sdk_point.fix.heading.map(to_uom_angle))
            .maybe_velocity(sdk_point.fix.speed.map(to_uom_velocity))
            .maybe_sys_time(
                sdk_point
                    .fix
                    .sys_time()
                    .map(chrono_from_sdk_timestamp)
                    .map(SysTime::from_utc),
            )
            .maybe_boot_time(sdk_point.fix.boot_time)
            .maybe_system_boot_comparison(comparison)
            .maybe_boot_clock_backward_step(boot_clock_backward_step)
            .maybe_debug_time_repair_threshold(debug_time_repair_threshold)
            .maybe_eph_m(sdk_point.fix.eph_m.map(|v| v as f32))
            .build();

        let satellites = sdk_point
            .satellites()
            .as_ref()
            .map(|report| convert_satellite_report(report, record, &mut satellite_alterations));
        let point = NavPoint {
            tpv,
            satellites,
            navigation: navigation::convert_navigation(&sdk_point.fix),
            satellite_evidence: navigation::convert_evidence(
                sdk_point,
                record,
                &mut evidence_alterations,
            )?,
        };
        if !point.has_unreported_position() {
            if let RecordedLatitude::Invalid(degrees) = lat {
                latitudes_out_of_range.push(CoordinateOutOfRange { record, degrees });
            }
            if let RecordedLongitude::Invalid(degrees) = lon {
                longitudes_out_of_range.push(CoordinateOutOfRange { record, degrees });
            }
        }
        nav_points.push(point);
    }

    let mut markers = Vec::new();
    let mut dropped_markers = Vec::new();
    let mut unrecognized_marker_icons = Vec::new();
    for marker in nav_file.markers() {
        match convert_marker(marker, &mut unrecognized_marker_icons) {
            Ok(marker) => markers.push(marker),
            Err(dropped) => dropped_markers.push(dropped),
        }
    }

    let mut event_markers = Vec::new();
    let mut dropped_event_markers = Vec::new();
    for event_marker in nav_file.event_markers() {
        match convert_event_marker(event_marker) {
            Ok(event_marker) => event_markers.push(event_marker),
            Err(dropped) => dropped_event_markers.push(dropped),
        }
    }

    let mut style_alterations = EventMarkerStyleAlterations::default();
    let event_marker_styles = nav_file
        .event_marker_styles()
        .iter()
        .map(|style| convert_event_marker_style(style, &mut style_alterations))
        .collect();

    let channels: Vec<Channel> = nav_file.channels().iter().map(convert_channel).collect();
    let channels_with_backward_time_steps: Vec<ChannelWithBackwardTimeSteps> = channels
        .iter()
        .filter_map(ChannelWithBackwardTimeSteps::of)
        .collect();

    let load_warnings = [
        coordinates_out_of_range_warning(CoordinateAxis::Latitude, &latitudes_out_of_range),
        coordinates_out_of_range_warning(CoordinateAxis::Longitude, &longitudes_out_of_range),
        dropped_markers_warning(
            "custom marker(s) with a position out of range",
            &dropped_markers,
        ),
        dropped_markers_warning(
            "event marker(s) with a position out of range",
            &dropped_event_markers,
        ),
        MERGED_SATELLITE_ROWS
            .load_warning(&satellite_alterations.satellites_merged_from_several_rows),
        evidence_alterations.warning(),
        REPLACED_CUSTOM_MARKER_ICONS.load_warning(&unrecognized_marker_icons),
        REPLACED_EVENT_MARKER_ICONS.load_warning(&style_alterations.unrecognized_icons),
        REPLACED_EVENT_MARKER_COLORS.load_warning(&style_alterations.unrecognized_colors),
        channels_with_backward_time_steps_warning(&channels_with_backward_time_steps),
        BOOT_CLOCK_BACKWARD_STEPS.load_warning(&boot_backward_steps),
    ]
    .into_iter()
    .flatten()
    .chain(satellite_warnings_from_nav_file(nav_file))
    .collect();

    Ok(NavFileContents {
        nav_points,
        markers,
        event_markers,
        event_marker_styles,
        channels,
        load_warnings,
    })
}

fn convert_channel(sdk: &geotrace_sdk::Channel) -> Channel {
    Channel {
        name: sdk.name().to_owned(),
        unit: sdk.unit().cloned(),
        period: sdk.period().map(to_uom_angle),
        description: sdk.description().map(str::to_owned),
        components: sdk.components().to_vec(),
        times: sdk
            .times()
            .iter()
            .copied()
            .map(chrono_from_sdk_timestamp)
            .collect(),
        boot_times: sdk.boot_times().to_vec(),
        values: sdk.values().to_vec(),
    }
}

fn convert_event_marker(m: &EventMarkerPoint) -> Result<EventMarker, DroppedMarker> {
    match (
        Latitude::try_new(m.lat.as_degrees()),
        Longitude::try_new(m.lon.as_degrees()),
    ) {
        (Ok(lat), Ok(lon)) => Ok(EventMarker::new(
            EventTime::new(
                SysTime::from_utc(chrono_from_sdk_timestamp(m.time.sys_time)),
                m.time.boot_time,
            ),
            m.variant_path.clone(),
            m.annotation.clone(),
            lat,
            lon,
        )),
        (Err(out_of_range), _) | (Ok(_), Err(out_of_range)) => Err(DroppedMarker {
            label: m.variant_path.clone(),
            out_of_range,
        }),
    }
}

fn convert_event_marker_style(
    s: &SdkEventMarkerStyle,
    alterations: &mut EventMarkerStyleAlterations,
) -> EventMarkerStyle {
    let icon = match s.icon() {
        SdkEventMarkerIconChoice::Auto => MarkerIcon::Pin,
        SdkEventMarkerIconChoice::Icon(icon) => convert_icon(*icon),
        SdkEventMarkerIconChoice::Unrecognized(name) => {
            alterations
                .unrecognized_icons
                .push(UnrecognizedEventMarkerIcon {
                    variant_path: s.variant_path().to_owned(),
                    written_icon_name: name.clone(),
                });
            MarkerIcon::Pin
        }
    };
    let color = match s.color() {
        SdkEventMarkerColor::Auto => {
            gt_types::markers::event_marker_fallback_color(s.variant_path())
        }
        SdkEventMarkerColor::Hex(hex) | SdkEventMarkerColor::Unrecognized(hex) => {
            parse_hex_color(hex).unwrap_or_else(|| {
                alterations
                    .unrecognized_colors
                    .push(UnrecognizedEventMarkerColor {
                        variant_path: s.variant_path().to_owned(),
                        written_color: hex.clone(),
                    });
                UNRECOGNIZED_COLOR_REPLACEMENT
            })
        }
    };
    EventMarkerStyle {
        variant_path: s.variant_path().to_owned(),
        icon,
        color,
    }
}

fn parse_hex_color(hex: &str) -> Option<MarkerColor> {
    let hex = hex.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(hex.get(..2)?, 16).ok()?;
    let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
    let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
    Some(MarkerColor::new(r, g, b))
}

fn convert_constellation(c: SdkConstellation) -> Constellation {
    match c {
        SdkConstellation::Gps => Constellation::Gps,
        SdkConstellation::Glonass => Constellation::Glonass,
        SdkConstellation::Galileo => Constellation::Galileo,
        SdkConstellation::Beidou => Constellation::Beidou,
        SdkConstellation::Navic => Constellation::Navic,
        SdkConstellation::Qzss => Constellation::Qzss,
    }
}

fn convert_satellite_report(
    report: &SatelliteReport,
    record: usize,
    alterations: &mut SatelliteAlterations,
) -> Satellites {
    let mut satellites: Vec<Satellite> = Vec::with_capacity(report.tracked.len());
    let mut repeated: Vec<IndexedMergedSatelliteRows> = Vec::new();
    for row in &report.tracked {
        let constellation = convert_constellation(row.constellation);
        let converted = Satellite::new(
            constellation,
            row.prn,
            row.elevation,
            row.azimuth,
            row.snr,
            row.in_fix,
        );

        let same_satellite = satellites
            .iter_mut()
            .enumerate()
            .find(|(_, output_satellite)| {
                output_satellite.constellation() == constellation
                    && output_satellite.prn() == row.prn
            });
        if let Some((index, satellite)) = same_satellite {
            satellite.absorb_repeated_row(converted);
            match repeated
                .iter_mut()
                .find(|counted| counted.satellite_index == index)
            {
                Some(counted) => counted.merged.rows += 1,
                None => repeated.push(IndexedMergedSatelliteRows {
                    satellite_index: index,
                    merged: MergedSatelliteRows {
                        satellite: SatelliteInRecord::from_row(row, record),
                        rows: 2,
                    },
                }),
            }
        } else {
            satellites.push(converted);
        }
    }

    repeated.sort_unstable_by_key(|counted| counted.satellite_index);
    alterations
        .satellites_merged_from_several_rows
        .extend(repeated.into_iter().map(|counted| counted.merged));

    let gps_time = report
        .gps_time()
        .map(chrono_from_sdk_timestamp)
        .map(GpsTime::from_utc);
    let sys_time = report
        .sys_time()
        .map(chrono_from_sdk_timestamp)
        .map(SysTime::from_utc);
    Satellites::new(gps_time, sys_time, satellites)
}

/// A [`MergedSatelliteRows`] under construction, and the index of its satellite
/// in the report's converted satellites. The index orders the warning's
/// satellites by where each first appears in the report.
struct IndexedMergedSatelliteRows {
    satellite_index: usize,
    merged: MergedSatelliteRows,
}

fn convert_marker(
    m: &SdkMarker,
    unrecognized_icons: &mut Vec<UnrecognizedCustomMarkerIcon>,
) -> Result<CustomMarker, DroppedMarker> {
    let label = m.annotation.label().unwrap_or("").to_owned();
    match (
        Latitude::try_new(m.lat.as_degrees()),
        Longitude::try_new(m.lon.as_degrees()),
    ) {
        (Ok(lat), Ok(lon)) => {
            let icon = match m.annotation.icon() {
                SdkAnnotationIcon::Icon(icon) => convert_icon(icon),
                SdkAnnotationIcon::Unrecognized(code) => {
                    unrecognized_icons.push(UnrecognizedCustomMarkerIcon {
                        label: label.clone(),
                        written_icon_code: code,
                    });
                    MarkerIcon::Pin
                }
            };
            Ok(CustomMarker::new(
                chrono_from_sdk_timestamp(m.annotation.time()),
                label,
                icon,
                lat,
                lon,
            ))
        }
        (Err(out_of_range), _) | (Ok(_), Err(out_of_range)) => Err(DroppedMarker {
            label,
            out_of_range,
        }),
    }
}

/// Converts the SDK's wire-format icon to the app's internal [`MarkerIcon`].
///
/// This is the only place that maps between the two, so a rename on either
/// side fails to compile here.
fn convert_icon(icon: SdkMarkerIcon) -> MarkerIcon {
    match icon {
        SdkMarkerIcon::Pin => MarkerIcon::Pin,
        SdkMarkerIcon::Cross => MarkerIcon::Cross,
        SdkMarkerIcon::Circle => MarkerIcon::Circle,
        SdkMarkerIcon::Lightning => MarkerIcon::Lightning,
        SdkMarkerIcon::Warning => MarkerIcon::Warning,
        SdkMarkerIcon::Error => MarkerIcon::Error,
        SdkMarkerIcon::Check => MarkerIcon::Check,
        SdkMarkerIcon::Satellite => MarkerIcon::Satellite,
        SdkMarkerIcon::SatelliteLost => MarkerIcon::SatelliteLost,
        SdkMarkerIcon::Gear => MarkerIcon::Gear,
        SdkMarkerIcon::Refresh => MarkerIcon::Refresh,
        SdkMarkerIcon::Download => MarkerIcon::Download,
        SdkMarkerIcon::Upload => MarkerIcon::Upload,
        SdkMarkerIcon::Wrench => MarkerIcon::Wrench,
    }
}

const BOOT_CLOCK_BACKWARD_STEPS: AlterationWording = AlterationWording {
    issue: "fix(es) with a boot-clock backward step",
    consequence: "Boot readings are preserved. The reference remains the first complete system/boot pair.",
};

const STAGE_READING: &str = "Reading…";
const STAGE_PARSING: &str = "Parsing…";
const STAGE_CONVERTING: &str = "Converting…";
const STAGE_SEGMENTING: &str = "Segmenting…";

const MERGED_SATELLITE_ROWS: AlterationWording = AlterationWording {
    issue: "satellite(s) merged from several rows of one report",
    consequence: "Every satellite count shown is one per satellite, not one per row: \
        the merged satellite takes the highest SNR measured on its rows, the first \
        elevation and azimuth reported, and is in the fix when any row was.",
};

const REPLACED_EVENT_MARKER_ICONS: AlterationWording = AlterationWording {
    issue: "event marker icon(s) replaced with the pin",
    consequence: "Those markers are drawn as a pin: the style names an icon this version \
        of GeoTrace does not have.",
};

const REPLACED_CUSTOM_MARKER_ICONS: AlterationWording = AlterationWording {
    issue: "custom marker icon(s) replaced with the pin",
    consequence: "Those markers are drawn as a pin: the file holds an icon code this version \
        of GeoTrace does not have.",
};

const REPLACED_EVENT_MARKER_COLORS: AlterationWording = AlterationWording {
    issue: "event marker color(s) replaced with gray",
    consequence: "Those markers are drawn mid-gray: the style holds a color that is not \
        a #RRGGBB hex value.",
};

const NANOS_PER_SECOND: i32 = 1_000_000_000;

/// Drawn for an event marker whose style holds a color field that is not a
/// `#RRGGBB` hex value.
const UNRECOGNIZED_COLOR_REPLACEMENT: MarkerColor = MarkerColor::new(128, 128, 128);

#[cfg(test)]
mod tests {
    use std::fs;
    use std::slice;

    use geotrace_sdk::{
        Angle, Annotation, Constellation as SdkConst, MarkerIcon as SdkIcon, NavFile,
        NavFileBuilder, NavFix, NavFixTime, Satellite as SdkSat, SatelliteCoverage,
        SatelliteEvidence, SatelliteObservationReport, SatelliteReport, SatelliteScope,
        SatelliteUsageReport, Unit, Velocity,
    };
    use geotrace_sdk_test_util as test_util;
    use geotrace_sdk_test_util::{
        ANNOTATION_ROW_BYTES, COLOR_HEX_ROW_BYTES, GtdFileContents, ICON_NAME_ROW_BYTES,
        MARKER_LABEL_ROW_BYTES, StyleFieldRows, VARIANT_PATH_ROW_BYTES,
    };
    use gt_track_builder::{SegmentationConfig, TrackLayoutConfig, TrackSplitRule};
    use gt_types::TrackGeometry;
    use hdf5_pure::{AttrValue, FileBuilder};
    use proptest::prelude::*;
    use rstest::rstest;
    use strum::{EnumCount, IntoEnumIterator};
    use uom::si::velocity::meter_per_second as uom_mps;

    use super::*;

    fn base() -> DateTime<Utc> {
        DateTime::from_timestamp(1_748_000_000, 0).expect("fixed timestamp is always valid")
    }

    fn sdk_base() -> SdkTimestamp {
        SdkTimestamp::from_second(1_748_000_000).expect("fixed timestamp is always valid")
    }

    fn minimal_fix(time: DateTime<Utc>) -> NavFix {
        NavFix::builder()
            .time(NavFixTime::Receiver(
                SdkTimestamp::from_microsecond(time.timestamp_micros()).expect("valid timestamp"),
            ))
            .lat(Angle::degrees(55.0))
            .lon(Angle::degrees(12.0))
            .heading(Angle::degrees(0.0))
            .build()
    }

    fn build(nav_file: &NavFile) -> (Vec<NavPoint>, Vec<CustomMarker>) {
        let contents = from_nav_file(nav_file, None).expect("the recording converts");
        (contents.nav_points, contents.markers)
    }

    fn debug_repeated_span_gtd_bytes(t0: DateTime<Utc>) -> Vec<u8> {
        let offsets = [0, 3, 6, 0, 3, 6, 0, 3, 6].map(Duration::seconds);
        let times_us: Vec<i64> = offsets
            .iter()
            .map(|offset| (t0 + *offset).timestamp_micros())
            .collect();
        let times_us_as_u64: Vec<u64> = times_us
            .iter()
            .map(|time| u64::try_from(*time).expect("positive timestamp"))
            .collect();
        let count = times_us.len();
        let shape = [count as u64];
        let mut fb = FileBuilder::new();
        fb.set_attr("geotrace_version", AttrValue::String("1".to_owned()));

        let mut nav_points = fb.create_group("nav_points");
        nav_points
            .create_dataset("time")
            .with_data::<i64>(&times_us)
            .with_shape(&shape);
        nav_points
            .create_dataset("gps_time_us")
            .with_data::<u64>(&times_us_as_u64)
            .with_shape(&shape);
        nav_points
            .create_dataset("sys_time_us")
            .with_data::<u64>(&times_us_as_u64)
            .with_shape(&shape);
        for (name, value) in [
            ("lat", 55.0),
            ("lon", 12.0),
            ("heading", 0.0),
            ("speed_mps", f64::NAN),
            ("eph_m", f64::NAN),
        ] {
            nav_points
                .create_dataset(name)
                .with_data::<f64>(&vec![value; count])
                .with_shape(&shape);
        }
        fb.add_group(nav_points.finish());

        let nav_point_indices: Vec<u64> = (0..count as u64).collect();
        let mut sat_reports = fb.create_group("sat_reports");
        sat_reports
            .create_dataset("nav_point_idx")
            .with_data::<u64>(&nav_point_indices)
            .with_shape(&shape);
        sat_reports
            .create_dataset("time")
            .with_data::<i64>(&times_us)
            .with_shape(&shape);
        sat_reports
            .create_dataset("gps_time_us")
            .with_data::<u64>(&times_us_as_u64)
            .with_shape(&shape);
        sat_reports
            .create_dataset("sys_time_us")
            .with_data::<u64>(&times_us_as_u64)
            .with_shape(&shape);
        fb.add_group(sat_reports.finish());

        let mut tracked_sats = fb.create_group("tracked_sats");
        tracked_sats
            .create_dataset("sat_report_idx")
            .with_data::<u64>(&nav_point_indices)
            .with_shape(&shape);
        tracked_sats
            .create_dataset("constellation")
            .with_data::<u8>(&vec![SdkConst::Gps.wire_code(); count])
            .with_shape(&shape);
        tracked_sats
            .create_dataset("prn")
            .with_data::<u32>(&vec![3; count])
            .with_shape(&shape);
        tracked_sats
            .create_dataset("in_fix")
            .with_data::<u8>(&vec![1; count])
            .with_shape(&shape);
        for name in ["elevation", "azimuth", "snr"] {
            tracked_sats
                .create_dataset(name)
                .with_data::<f32>(&vec![f32::NAN; count])
                .with_shape(&shape);
        }
        fb.add_group(tracked_sats.finish());

        let marker_times = [
            (t0 + Duration::seconds(6)).timestamp_micros(),
            (t0 + Duration::seconds(3)).timestamp_micros(),
        ];
        let mut markers = fb.create_group("markers");
        markers
            .create_dataset("time")
            .with_data::<i64>(&marker_times)
            .with_shape(&[2]);
        markers
            .create_dataset("lat")
            .with_data::<f64>(&[55.0, 55.0])
            .with_shape(&[2]);
        markers
            .create_dataset("lon")
            .with_data::<f64>(&[12.0, 12.0])
            .with_shape(&[2]);
        markers
            .create_dataset("icon")
            .with_data::<u8>(&[SdkIcon::Pin.wire_code(), SdkIcon::Pin.wire_code()])
            .with_shape(&[2]);
        markers
            .create_dataset("label")
            .with_data::<u8>(
                &[
                    test_util::nul_padded_row(b"first", MARKER_LABEL_ROW_BYTES),
                    test_util::nul_padded_row(b"second", MARKER_LABEL_ROW_BYTES),
                ]
                .concat(),
            )
            .with_shape(&[2, MARKER_LABEL_ROW_BYTES as u64]);
        fb.add_group(markers.finish());

        let event_times = [
            u64::try_from((t0 + Duration::seconds(6)).timestamp_micros())
                .expect("positive timestamp"),
            u64::try_from((t0 + Duration::seconds(3)).timestamp_micros())
                .expect("positive timestamp"),
        ];
        let mut event_markers = fb.create_group("event_markers");
        event_markers
            .create_dataset("sys_time_us")
            .with_data::<u64>(&event_times)
            .with_shape(&[2]);
        event_markers
            .create_dataset("lat")
            .with_data::<f64>(&[55.0, 55.0])
            .with_shape(&[2]);
        event_markers
            .create_dataset("lon")
            .with_data::<f64>(&[12.0, 12.0])
            .with_shape(&[2]);
        event_markers
            .create_dataset("variant_path")
            .with_data::<u8>(
                &[
                    test_util::nul_padded_row(b"debug/first", VARIANT_PATH_ROW_BYTES),
                    test_util::nul_padded_row(b"debug/second", VARIANT_PATH_ROW_BYTES),
                ]
                .concat(),
            )
            .with_shape(&[2, VARIANT_PATH_ROW_BYTES as u64]);
        event_markers
            .create_dataset("annotation")
            .with_data::<u8>(
                &[
                    test_util::nul_padded_row(b"", ANNOTATION_ROW_BYTES),
                    test_util::nul_padded_row(b"", ANNOTATION_ROW_BYTES),
                ]
                .concat(),
            )
            .with_shape(&[2, ANNOTATION_ROW_BYTES as u64]);
        fb.add_group(event_markers.finish());

        let mut channels = fb.create_group("channels");
        let mut clock = channels.create_group("clock");
        clock
            .create_dataset("time")
            .with_data::<i64>(&times_us)
            .with_shape(&shape);
        clock
            .create_dataset("value")
            .with_data::<f64>(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0])
            .with_shape(&shape);
        channels.add_group(clock.finish());
        let mut sparse = channels.create_group("sparse");
        sparse
            .create_dataset("time")
            .with_data::<i64>(&[
                (t0 + Duration::seconds(6)).timestamp_micros(),
                (t0 + Duration::seconds(3)).timestamp_micros(),
            ])
            .with_shape(&[2]);
        sparse
            .create_dataset("value")
            .with_data::<f64>(&[10.0, 11.0])
            .with_shape(&[2]);
        channels.add_group(sparse.finish());
        fb.add_group(channels.finish());

        fb.finish().expect("valid debug recording")
    }

    /// The identity the recording states wins. Without one, the title and
    /// the device identify it, then the filename, each under the `auto:`
    /// prefix. A filename that already carries the prefix is returned as
    /// it stands.
    #[rstest]
    #[case::the_identity_the_recording_states(
        Some("my-device"),
        Some("title"),
        Some("device"),
        "file.gtd",
        "my-device"
    )]
    #[case::the_title_and_the_device(
        None,
        Some("MyTitle"),
        Some("MyDevice"),
        "file.gtd",
        "auto:MyTitle::MyDevice"
    )]
    #[case::the_title_alone(None, Some("MyTitle"), None, "file.gtd", "auto:MyTitle")]
    #[case::the_device_alone(None, None, Some("MyDevice"), "file.gtd", "auto:MyDevice")]
    #[case::the_filename(None, None, None, "recording.gtd", "auto:recording.gtd")]
    #[case::a_filename_already_prefixed(None, None, None, "auto:file.gtd", "auto:file.gtd")]
    fn derive_identity_prefers_the_stated_identity_then_the_metadata_then_the_filename(
        #[case] explicit: Option<&str>,
        #[case] title: Option<&str>,
        #[case] device: Option<&str>,
        #[case] filename: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(derive_identity(explicit, title, device, filename), expected);
    }

    #[test]
    fn a_loaded_fix_keeps_which_clock_stamped_it() {
        let receiver_stamp = base() + Duration::seconds(2);
        let host_stamp = base() + Duration::seconds(1);
        let mut recorder = NavFileBuilder::new().open();
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Receiver(
                    sdk_base() + SdkSignedDuration::from_secs(2),
                ))
                .lat(Angle::degrees(55.0))
                .lon(Angle::degrees(12.0))
                .build(),
        );
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Host(
                    sdk_base() + SdkSignedDuration::from_secs(1),
                ))
                .lat(Angle::degrees(55.0))
                .lon(Angle::degrees(12.0))
                .build(),
        );

        let (points, _) = build(&recorder.finish().unwrap());

        let stamped: Vec<(DateTime<Utc>, Option<DateTime<Utc>>)> = points
            .iter()
            .map(|p| (p.tpv.time().utc(), p.tpv.gps_time().map(GpsTime::utc)))
            .collect();
        assert_eq!(
            stamped,
            vec![(host_stamp, None), (receiver_stamp, Some(receiver_stamp))]
        );
    }

    #[test]
    fn loaded_file_carries_channels_on_its_track() {
        let t0 = base();
        let mut recorder = NavFileBuilder::new().open();
        for i in 0..3i64 {
            recorder.add_nav_fix(minimal_fix(t0 + Duration::seconds(i)));
        }
        recorder.add_channel(
            geotrace_sdk::Channel::builder()
                .name("orientation")
                .unit(Unit::DEG)
                .period(Angle::degrees(360.0))
                .components(["x", "y", "z"].map(String::from).to_vec())
                .times(vec![
                    sdk_base(),
                    sdk_base() + SdkSignedDuration::from_secs(2),
                ])
                .values(vec![0.1, 0.2, 0.98, -0.1, 0.3, 1.02])
                .build()
                .expect("valid channel"),
        );
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();

        let file = load_bytes(&bytes, "ride.gtd".to_owned()).unwrap();
        // Three consecutive fixes form one track carrying the channel.
        assert_eq!(file.tracks.len(), 1);
        let channels = &file.tracks[0].channels;
        assert_eq!(channels.len(), 1);
        let orientation = &channels[0];
        assert_eq!(orientation.name, "orientation");
        assert!(orientation.is_vector());
        assert_eq!(orientation.components, ["x", "y", "z"]);
        assert_eq!(
            orientation
                .unit
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some("deg")
        );
        assert_eq!(
            orientation
                .period
                .map(|a| a.get::<uom::si::angle::degree>()),
            Some(360.0)
        );
        assert_eq!(orientation.times.len(), 2);
        assert_eq!(orientation.values, vec![0.1, 0.2, 0.98, -0.1, 0.3, 1.02]);
    }

    #[test]
    fn debug_time_repair_lays_repeated_spans_out_as_later_tracks() {
        let t0 = base();
        let bytes = debug_repeated_span_gtd_bytes(t0);
        let config = SegmentationConfig {
            track_layout: TrackLayoutConfig {
                track_split_gap: Duration::seconds(5),
                track_split_rule: TrackSplitRule::StepInEitherDirection,
            },
            ..SegmentationConfig::default()
        };

        let file = load_gtd_bytes_with_debug_time_repair_progress(
            &bytes,
            "sim.gtd".to_owned(),
            |_, _| {},
            &config,
            DebugTimeRepairConfig {
                backward_jump_threshold: Duration::seconds(5),
            },
        )
        .expect("debug load succeeds")
        .file;

        assert_eq!(file.tracks.len(), 3);
        assert_eq!(
            file.tracks
                .iter()
                .map(|track| track
                    .points
                    .iter()
                    .map(|point| point.tpv.time().utc())
                    .collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            vec![
                vec![t0, t0 + Duration::seconds(3), t0 + Duration::seconds(6)],
                vec![
                    t0 + Duration::seconds(11),
                    t0 + Duration::seconds(14),
                    t0 + Duration::seconds(17)
                ],
                vec![
                    t0 + Duration::seconds(22),
                    t0 + Duration::seconds(25),
                    t0 + Duration::seconds(28)
                ]
            ]
        );
        assert_eq!(
            file.tracks[1].points[0]
                .satellites
                .as_ref()
                .and_then(Satellites::gps_time)
                .map(GpsTime::utc),
            Some(t0 + Duration::seconds(11))
        );
        assert_eq!(
            file.tracks[1]
                .channels
                .first()
                .map(|channel| channel.times.clone()),
            Some(vec![
                t0 + Duration::seconds(11),
                t0 + Duration::seconds(14),
                t0 + Duration::seconds(17)
            ])
        );
        assert_eq!(
            file.tracks[2]
                .channels
                .first()
                .map(|channel| channel.times.clone()),
            Some(vec![
                t0 + Duration::seconds(22),
                t0 + Duration::seconds(25),
                t0 + Duration::seconds(28)
            ])
        );
        let sparse_track_one = file.tracks[0]
            .channels
            .iter()
            .find(|channel| channel.name == "sparse")
            .expect("track one sparse channel");
        assert_eq!(sparse_track_one.times, vec![t0 + Duration::seconds(6)]);
        let sparse_track_two = file.tracks[1]
            .channels
            .iter()
            .find(|channel| channel.name == "sparse")
            .expect("track two sparse channel");
        assert_eq!(sparse_track_two.times, vec![t0 + Duration::seconds(14)]);
        assert_eq!(
            file.tracks[1]
                .custom_markers
                .first()
                .map(|marker| marker.time),
            Some(t0 + Duration::seconds(14))
        );
        assert_eq!(
            file.tracks[1]
                .event_markers
                .first()
                .map(|marker| marker.time.utc()),
            Some(t0 + Duration::seconds(14))
        );
    }

    #[rstest]
    #[case(
        Some("Morning ride"),
        Some("uBlox F9P"),
        Some("cross-town commute"),
        Some(SdkTravelMode::Bicycle),
        Some(TravelMode::Bicycle)
    )]
    #[case(
        None,
        None,
        None,
        Some(SdkTravelMode::Unknown("hovercraft".to_owned())),
        Some(TravelMode::Unknown("hovercraft".to_owned()))
    )]
    #[case(None, None, None, None, None)]
    fn loaded_file_carries_sdk_metadata(
        #[case] title: Option<&str>,
        #[case] device: Option<&str>,
        #[case] notes: Option<&str>,
        #[case] sdk_travel_mode: Option<SdkTravelMode>,
        #[case] travel_mode: Option<TravelMode>,
    ) {
        let t0 = base();
        let mut builder = NavFileBuilder::new();
        if let Some(title) = title {
            builder = builder.with_title(title).unwrap();
        }
        if let Some(device) = device {
            builder = builder.with_device(device).unwrap();
        }
        if let Some(notes) = notes {
            builder = builder.with_notes(notes).unwrap();
        }
        if let Some(mode) = sdk_travel_mode {
            builder = builder.with_travel_mode(mode).unwrap();
        }
        let mut recorder = builder.open();
        for i in 0..3i64 {
            recorder.add_nav_fix(minimal_fix(t0 + Duration::seconds(i)));
        }
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();

        let file = load_bytes(&bytes, "ride.gtd".to_owned()).unwrap();
        assert_eq!(file.metadata.title.as_deref(), title);
        assert_eq!(file.metadata.device.as_deref(), device);
        assert_eq!(file.metadata.notes.as_deref(), notes);
        assert_eq!(file.metadata.travel_mode, travel_mode);
    }

    /// The SDK and app travel-mode `enum` types are structurally identical. Every
    /// SDK variant must map onto the app variant of the same name. Iterating the
    /// app `enum` and converting its wire form back through the SDK type pins
    /// the two variant sets together, so adding a variant to one without the
    /// other fails here.
    #[test]
    fn convert_travel_mode_covers_every_variant() {
        for app_mode in TravelMode::iter() {
            let sdk_mode = SdkTravelMode::from_lower_case(app_mode.to_string());
            assert_eq!(convert_travel_mode(&sdk_mode), app_mode);
        }
    }

    #[rstest]
    #[case::post_epoch_fraction("2024-06-01T08:00:05.123456789Z", 1_717_228_805, 123_456_789)]
    #[case::unix_epoch("1970-01-01T00:00:00Z", 0, 0)]
    #[case::pre_epoch_whole_second("1969-12-31T23:59:59Z", -1, 0)]
    #[case::pre_epoch_fraction("1969-12-31T23:59:59.123456Z", -1, 123_456_000)]
    fn chrono_from_sdk_timestamp_preserves_signed_subseconds(
        #[case] iso: &str,
        #[case] expected_secs: i64,
        #[case] expected_nanos: u32,
    ) {
        let sdk_ts = iso.parse::<SdkTimestamp>().expect("valid timestamp");
        let converted = chrono_from_sdk_timestamp(sdk_ts);
        assert_eq!(converted.timestamp(), expected_secs);
        assert_eq!(converted.timestamp_subsec_nanos(), expected_nanos);
    }

    #[test]
    fn a_nav_fix_converts_field_by_field() {
        let t0 = base();
        let mut recorder = NavFileBuilder::new().open();
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Receiver(sdk_base()))
                .lat(Angle::degrees(51.5))
                .lon(Angle::degrees(-0.1))
                .heading(Angle::degrees(270.0))
                .speed(Velocity::meter_per_second(12.5))
                .build(),
        );
        let (nav_points, _) = build(&recorder.finish().unwrap());
        assert_eq!(nav_points.len(), 1);
        let tpv = nav_points[0].tpv;
        assert_eq!(tpv.time().utc(), t0);
        assert_eq!(tpv.lat().as_written(), 51.5);
        assert_eq!(tpv.lon().as_written(), -0.1);
        assert_eq!(
            tpv.heading().map(|h| h.get::<uom::si::angle::degree>()),
            Some(270.0)
        );
        assert_eq!(tpv.velocity().map(|v| v.get::<uom_mps>()), Some(12.5));
    }

    #[test]
    fn a_nav_fix_without_a_speed_converts_to_no_velocity() {
        let mut recorder = NavFileBuilder::new().open();
        recorder.add_nav_fix(minimal_fix(base()));
        let (nav_points, _) = build(&recorder.finish().unwrap());
        assert_eq!(nav_points[0].tpv.velocity(), None);
    }

    #[test]
    fn a_satellite_report_converts_every_satellite_and_its_fields() {
        let t0 = base();
        let mut recorder = NavFileBuilder::new().open();
        recorder.add_nav_fix(minimal_fix(t0));
        recorder.add_satellite_report(
            SatelliteReport::builder()
                .time(NavFixTime::Receiver(sdk_base()))
                .tracked(vec![
                    SdkSat::builder()
                        .constellation(SdkConst::Gps)
                        .prn(3u32)
                        .elevation(30.0f32)
                        .azimuth(90.0f32)
                        .snr(28.0f32)
                        .in_fix(true)
                        .build(),
                    SdkSat::builder()
                        .constellation(SdkConst::Galileo)
                        .prn(7u32)
                        .build(),
                ])
                .build(),
        );
        let (nav_points, _) = build(&recorder.finish().unwrap());
        let sats = nav_points[0].satellites.as_ref().unwrap();
        assert_eq!(sats.satellite_count(), 2);
        assert_eq!(sats.fix_count(), 1);
        let first = sats.satellites().next().unwrap();
        assert_eq!(first.constellation(), Constellation::Gps);
        assert_eq!(first.prn(), 3);
        assert_eq!(first.elevation(), Some(30.0));
        assert_eq!(first.azimuth(), Some(90.0));
        assert_eq!(first.snr().map(|s| s.value()), Some(28.0));
    }

    #[test]
    fn every_sdk_constellation_converts_to_the_app_constellation_of_the_same_name() {
        // The full mapping table, checked against `SdkConst::COUNT`.
        let pairs = [
            (SdkConst::Gps, Constellation::Gps),
            (SdkConst::Glonass, Constellation::Glonass),
            (SdkConst::Galileo, Constellation::Galileo),
            (SdkConst::Beidou, Constellation::Beidou),
            (SdkConst::Navic, Constellation::Navic),
            (SdkConst::Qzss, Constellation::Qzss),
        ];
        assert_eq!(pairs.len(), SdkConst::COUNT);
        for (sdk, expected) in pairs {
            assert_eq!(convert_constellation(sdk), expected);
        }
    }

    #[rstest]
    #[case::no_label(None)]
    #[case::an_empty_label(Some(String::new()))]
    fn a_marker_without_a_label_loads_with_an_empty_label(#[case] label: Option<String>) {
        let t0 = base();
        let mut recorder = NavFileBuilder::new().open();
        recorder.add_nav_fix(minimal_fix(t0));
        recorder.add_nav_fix(minimal_fix(t0 + Duration::seconds(1)));
        recorder.add_annotation(
            Annotation::builder()
                .time(sdk_base() + SdkSignedDuration::from_millis(500))
                .maybe_label(label)
                .build()
                .unwrap(),
        );

        let (_, markers) = build(&recorder.finish().unwrap());

        assert_eq!(markers[0].label, "");
    }

    #[test]
    fn every_sdk_marker_icon_converts_to_the_app_icon_of_the_same_name() {
        // The full mapping table, checked against `SdkIcon::COUNT`.
        let pairs = [
            (SdkIcon::Pin, MarkerIcon::Pin),
            (SdkIcon::Cross, MarkerIcon::Cross),
            (SdkIcon::Circle, MarkerIcon::Circle),
            (SdkIcon::Lightning, MarkerIcon::Lightning),
            (SdkIcon::Warning, MarkerIcon::Warning),
            (SdkIcon::Error, MarkerIcon::Error),
            (SdkIcon::Check, MarkerIcon::Check),
            (SdkIcon::Satellite, MarkerIcon::Satellite),
            (SdkIcon::SatelliteLost, MarkerIcon::SatelliteLost),
            (SdkIcon::Gear, MarkerIcon::Gear),
            (SdkIcon::Refresh, MarkerIcon::Refresh),
            (SdkIcon::Download, MarkerIcon::Download),
            (SdkIcon::Upload, MarkerIcon::Upload),
            (SdkIcon::Wrench, MarkerIcon::Wrench),
        ];
        assert_eq!(pairs.len(), SdkIcon::COUNT);
        for (sdk, expected) in pairs {
            assert_eq!(convert_icon(sdk), expected);
        }
    }

    #[test]
    fn reencode_preserves_channels() {
        let t0 = base();
        let mut recorder = NavFileBuilder::new().open();
        for i in 0..5i64 {
            recorder.add_nav_fix(minimal_fix(t0 + Duration::seconds(i)));
        }
        recorder.add_channel(
            geotrace_sdk::Channel::builder()
                .name("accel")
                .unit(Unit::G)
                .components(["x", "y", "z"].map(String::from).to_vec())
                .times(vec![
                    sdk_base(),
                    sdk_base() + SdkSignedDuration::from_secs(4),
                ])
                .values(vec![0.1, 0.2, 0.98, -0.1, 0.3, 1.02])
                .build()
                .expect("valid channel"),
        );
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();

        // Dropping a point range must not drop the channel.
        let reencoded =
            reencode_dropping_ranges(&bytes, std::slice::from_ref(&(1usize..3)), None).unwrap();
        let nav_file = NavFile::read(reencoded.as_slice()).unwrap();
        assert_eq!(nav_file.channels().len(), 1);
        let accel = &nav_file.channels()[0];
        assert_eq!(accel.name(), "accel");
        assert_eq!(accel.components(), ["x", "y", "z"]);
        assert_eq!(accel.times().len(), 2);
    }

    #[test]
    fn reencode_preserves_independent_evidence_with_each_retained_fix() {
        let mut recorder = NavFileBuilder::new().open();
        for second in 0..3 {
            recorder.add_nav_fix(minimal_fix(base() + Duration::seconds(second)));
        }
        let mut file = recorder.finish().unwrap();
        let evidence = SatelliteEvidence::new(
            vec![
                SatelliteUsageReport::builder()
                    .time(NavFixTime::Host(
                        sdk_base() + SdkSignedDuration::from_millis(400),
                    ))
                    .scope(SatelliteScope::Global)
                    .coverage(SatelliteCoverage::Partial)
                    .reported_count(8)
                    .satellites(Vec::new())
                    .build(),
            ],
            vec![
                SatelliteObservationReport::builder()
                    .time(NavFixTime::Receiver(
                        sdk_base() + SdkSignedDuration::from_millis(600),
                    ))
                    .scope(SatelliteScope::Global)
                    .coverage(SatelliteCoverage::Complete)
                    .satellites(Vec::new())
                    .build(),
            ],
        );
        file.nav_points_mut()[0].set_satellite_evidence(evidence.clone());
        file.nav_points_mut().reverse();
        let bytes = test_util::to_bytes(&file).unwrap();
        let reencoded =
            reencode_dropping_ranges(&bytes, std::slice::from_ref(&(1usize..2)), None).unwrap();
        let decoded = NavFile::read(reencoded.as_slice()).unwrap();
        assert_eq!(decoded.nav_points().len(), 2);
        assert_eq!(decoded.nav_points()[0], file.nav_points()[0]);
        assert_eq!(decoded.nav_points()[1], file.nav_points()[2]);
        assert_eq!(decoded.nav_points()[1].satellite_evidence(), &evidence);
        assert_eq!(decoded.nav_points()[1].satellites(), &None);
    }

    #[test]
    fn reencoding_a_tagged_recording_preserves_surviving_times() {
        let time = |seconds| sdk_base() + SdkSignedDuration::from_secs(seconds);
        let mut recorder = NavFileBuilder::new().open();
        for seconds in [0, 4, 100, 104, 200, 204] {
            recorder.add_nav_fix(minimal_fix(base() + Duration::seconds(seconds)));
        }
        recorder.add_annotation(Annotation::builder().time(time(2)).build().unwrap());
        recorder.add_event_marker(
            SdkEventMarker::builder()
                .variant_path("test/retained")
                .time(time(2))
                .build()
                .unwrap(),
        );
        recorder.add_channel(
            geotrace_sdk::Channel::builder()
                .name("speed")
                .unit(Unit::M_PER_S)
                .times(vec![time(2), time(202)])
                .values(vec![1.0, 2.0])
                .build()
                .unwrap(),
        );
        let mut file = recorder.finish().unwrap();
        let original_points = file.nav_points_mut();
        original_points.swap(0, 4);
        original_points.swap(1, 5);
        original_points[4].set_satellite_evidence(SatelliteEvidence::new(
            vec![
                SatelliteUsageReport::builder()
                    .time(NavFixTime::Receiver(time(1)))
                    .scope(SatelliteScope::Global)
                    .coverage(SatelliteCoverage::Partial)
                    .reported_count(4)
                    .satellites(Vec::new())
                    .build(),
            ],
            Vec::new(),
        ));
        let repair = SdkDebugTimeRepair::new(SdkSignedDuration::from_secs(150)).unwrap();
        file.set_debug_time_repair_tag(repair);
        let bytes = test_util::to_bytes(&file).unwrap();
        let retained =
            reencode_dropping_ranges(&bytes, std::slice::from_ref(&(2usize..4)), None).unwrap();

        let decoded = NavFile::read(retained.as_slice()).unwrap();
        assert_eq!(decoded.debug_time_repair_tag(), Some(repair));
        assert_eq!(&decoded.nav_points()[..2], &file.nav_points()[..2]);
        assert_eq!(&decoded.nav_points()[2..], &file.nav_points()[4..]);
        assert_eq!(decoded.markers(), file.markers());
        assert_eq!(decoded.event_markers(), file.event_markers());
        assert_eq!(decoded.channels(), file.channels());
        assert_eq!(
            NavFile::read_with_mode(
                retained.as_slice(),
                NavFileOpenMode::DebugTimeRepair(repair)
            )
            .unwrap(),
            decoded,
        );
        let other_threshold = SdkDebugTimeRepair::new(SdkSignedDuration::from_secs(100)).unwrap();
        let reopened = NavFile::read_with_mode(
            retained.as_slice(),
            NavFileOpenMode::DebugTimeRepair(other_threshold),
        )
        .unwrap();
        assert_eq!(
            reopened.nav_points()[2].fix.time,
            NavFixTime::Receiver(time(304))
        );
        let attributes = hdf5_pure::File::from_bytes(retained)
            .unwrap()
            .root()
            .attrs()
            .unwrap();
        assert!(!attributes.contains_key("debug_time_repair_backward_jump_threshold_us"));
    }

    #[test]
    fn reencode_clamps_ranges_past_the_end() {
        let t0 = base();
        let mut recorder = NavFileBuilder::new().open();
        recorder.add_nav_fix(minimal_fix(t0));
        recorder.add_nav_fix(minimal_fix(t0 + Duration::seconds(1)));
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();

        // A range that runs past the end must not panic and must keep the rest.
        let reencoded =
            reencode_dropping_ranges(&bytes, std::slice::from_ref(&(1usize..99)), None).unwrap();
        let nav_file = NavFile::read(reencoded.as_slice()).unwrap();
        assert_eq!(nav_file.nav_points().len(), 1);
    }

    proptest! {
        /// Permanent delete is irreversible, so pin down the drop-range handling
        /// against arbitrary ranges - including reversed, overlapping, and
        /// out-of-bounds ones. Survivors must be exactly the points no (clamped)
        /// range covers. The all-dropped case is a don't-care (the worker deletes
        /// the whole recording), so we only require it not to invent points.
        #[test]
        fn reencode_keeps_exactly_the_undropped_points(
            raw in proptest::collection::vec((0usize..14, 0usize..14), 0..6),
        ) {
            const N: usize = 10;
            // N points with distinct longitudes 0..N, so survivors are identifiable.
            let mut recorder = NavFileBuilder::new().open();
            for i in 0..N {
                recorder.add_nav_fix(
                    NavFix::builder()
                        .time(NavFixTime::Receiver(
                            sdk_base() + SdkSignedDuration::from_secs(i as i64),
                        ))
                        .lat(Angle::degrees(55.0))
                        .lon(Angle::degrees(i as f64))
                        .heading(Angle::degrees(0.0))
                        .build(),
                );
            }
            let mut bytes = Vec::new();
            recorder.finish().unwrap().write(&mut bytes).unwrap();

            let ranges: Vec<std::ops::Range<usize>> = raw.iter().map(|&(a, b)| a..b).collect();

            // Independently compute which indices a range covers (half-open, clamped
            // to the point count. Reversed/out-of-bounds ranges cover nothing).
            let mut dropped = [false; N];
            for r in &ranges {
                let end = r.end.min(N);
                for slot in dropped.iter_mut().take(end).skip(r.start) {
                    *slot = true;
                }
            }
            let expected: Vec<f64> = (0..N)
                .filter(|&i| !dropped[i])
                .map(|i| i as f64)
                .collect();

            let result = reencode_dropping_ranges(&bytes, &ranges, None);
            if expected.is_empty() {
                // Every point dropped: either re-encode errors, or it yields a file
                // with no nav points - never one that resurrects dropped points.
                if let Ok(reencoded) = result {
                    let nav = NavFile::read(reencoded.as_slice()).expect("read back");
                    prop_assert!(nav.nav_points().is_empty());
                }
            } else {
                let reencoded = result.expect("re-encode");
                let nav = NavFile::read(reencoded.as_slice()).expect("read back");
                let lons: Vec<f64> = nav
                    .nav_points()
                    .iter()
                    .map(|p| p.fix.lon.as_degrees().round())
                    .collect();
                prop_assert_eq!(lons, expected);
            }
        }
    }

    /// A file can hold a marker position no interpolation would produce: the
    /// marker is left out and a load warning lists which one and why.
    #[test]
    fn a_marker_outside_the_coordinate_range_is_dropped_and_named() {
        let recording = recording_with_markers_out_of_range();
        let nav_file = NavFile::read(recording.as_slice()).expect("read back");
        let marker = &nav_file.markers()[0];
        let event_marker = &nav_file.event_markers()[0];

        assert_eq!(
            convert_marker(marker, &mut Vec::new())
                .expect_err("latitude 91 is out of range")
                .to_string(),
            "\"launch\": latitude 91 is outside -90..90"
        );
        assert_eq!(
            convert_event_marker(event_marker)
                .expect_err("longitude -181 is out of range")
                .to_string(),
            "\"power/boot\": longitude -181 is outside -180..180"
        );
    }

    /// A recording whose first fix carries a latitude of 91° and whose
    /// second fix carries a longitude of -181°, with an annotation at the
    /// first fix and an event marker at the second.
    fn recording_with_markers_out_of_range() -> Vec<u8> {
        let fix_at = |time: SdkTimestamp, lat: f64, lon: f64| {
            NavFix::builder()
                .time(NavFixTime::Receiver(time))
                .lat(Angle::degrees(lat))
                .lon(Angle::degrees(lon))
                .build()
        };
        let (first, second) = (sdk_base(), sdk_base() + SdkSignedDuration::from_secs(1));
        let mut recorder = NavFileBuilder::new().open();
        recorder.add_nav_fix(fix_at(first, 91.0, 12.0));
        recorder.add_nav_fix(fix_at(second, 55.0, -181.0));
        recorder.add_annotation(
            Annotation::builder()
                .time(first)
                .label("launch")
                .build()
                .unwrap(),
        );
        recorder.add_event_marker(
            SdkEventMarker::builder()
                .variant_path("power/boot")
                .time(second)
                .build()
                .unwrap(),
        );
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();
        bytes
    }

    /// Ten fixes a second apart along the equator at longitudes 0 to 9, with
    /// an unusable latitude at record 3 and an unusable longitude at record 5.
    /// A position kept as recorded is distinguishable from one placed between
    /// the neighbouring fixes: each of the two carries a plausible value on
    /// its other axis, far from the fixes around it.
    fn recording_with_two_coordinates_out_of_range() -> Vec<u8> {
        let mut recorder = NavFileBuilder::new().open();
        for record in 0..10i64 {
            let (lat_degrees, lon_degrees) = match record {
                3 => (f64::NAN, 100.0),
                5 => (45.0, -181.0),
                _ => (0.0, record as f64),
            };
            recorder.add_nav_fix(
                NavFix::builder()
                    .time(NavFixTime::Receiver(
                        sdk_base() + SdkSignedDuration::from_secs(record),
                    ))
                    .lat(Angle::degrees(lat_degrees))
                    .lon(Angle::degrees(lon_degrees))
                    .heading(Angle::degrees(90.0))
                    .build(),
            );
        }
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();
        bytes
    }

    fn assert_drawn_at(drawn: (Latitude, Longitude), expected_degrees: (f64, f64)) {
        let (latitude, longitude) = drawn;
        let (expected_latitude, expected_longitude) = expected_degrees;
        assert!(
            (latitude.as_degrees() - expected_latitude).abs() < DEGREE_TOLERANCE
                && (longitude.as_degrees() - expected_longitude).abs() < DEGREE_TOLERANCE,
            "drawn at {}, {}, expected {expected_latitude}, {expected_longitude}",
            latitude.as_degrees(),
            longitude.as_degrees()
        );
    }

    fn listed_warnings(file: &LoadedFile) -> Vec<(u32, &str, &str)> {
        file.load_warnings
            .iter()
            .map(|w| (w.count, w.issue.as_str(), w.description.as_str()))
            .collect()
    }

    #[test]
    fn fixes_with_a_coordinate_out_of_range_load_with_a_warning_naming_them() {
        let file = load_bytes(
            &recording_with_two_coordinates_out_of_range(),
            "out_of_range.gtd".to_owned(),
        )
        .unwrap();

        let track = file.tracks.first().expect("the ten fixes form one track");
        assert_eq!(track.points.len(), 10);
        assert_eq!(track.metadata.invalid_position_count, 2);
        assert_eq!(
            listed_warnings(&file),
            vec![
                (
                    1,
                    "fix(es) with a latitude out of range",
                    "record 3 wrote NaN°. Each is drawn between the fixes around it."
                ),
                (
                    1,
                    "fix(es) with a longitude out of range",
                    "record 5 wrote -181°. Each is drawn between the fixes around it."
                ),
            ]
        );
    }

    /// Record 3 is drawn between records 2 and 4 (longitudes 2 and 4), record
    /// 5 between records 4 and 6 (longitudes 4 and 6), both halfway in time.
    #[test]
    fn a_fix_with_a_coordinate_out_of_range_keeps_it_and_is_drawn_between_its_neighbours() {
        let file = load_bytes(
            &recording_with_two_coordinates_out_of_range(),
            "out_of_range.gtd".to_owned(),
        )
        .unwrap();

        let track = file.tracks.first().expect("the ten fixes form one track");
        let placed = track.placed_points().expect("the track has a geometry");
        let out_of_range_latitude = placed.get(3).expect("record 3");
        let out_of_range_longitude = placed.get(5).expect("record 5");

        assert!(out_of_range_latitude.fix.tpv.lat().as_written().is_nan());
        assert_eq!(
            out_of_range_latitude.fix.tpv.lon(),
            RecordedLongitude::from_degrees(100.0)
        );
        assert_eq!(
            out_of_range_longitude.fix.tpv.lat(),
            RecordedLatitude::from_degrees(45.0)
        );
        assert_eq!(
            out_of_range_longitude.fix.tpv.lon(),
            RecordedLongitude::from_degrees(-181.0)
        );
        assert_drawn_at(out_of_range_latitude.resolved_position(), (0.0, 3.0));
        assert_drawn_at(out_of_range_longitude.resolved_position(), (0.0, 5.0));
    }

    /// A recording no fix of which has a position has nowhere to draw its
    /// track, and still loads: the fixes reach the plot and the history, and
    /// the warning lists the records.
    #[test]
    fn a_recording_whose_every_latitude_is_nan_loads_with_tracks_that_have_no_geometry() {
        let mut recorder = NavFileBuilder::new().open();
        for record in 0..3i64 {
            recorder.add_nav_fix(
                NavFix::builder()
                    .time(NavFixTime::Receiver(
                        sdk_base() + SdkSignedDuration::from_secs(record),
                    ))
                    .lat(Angle::degrees(f64::NAN))
                    .lon(Angle::degrees(12.0))
                    .heading(Angle::degrees(90.0))
                    .build(),
            );
        }
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();

        let file = load_bytes(&bytes, "no_position.gtd".to_owned()).unwrap();

        let track = file.tracks.first().expect("the three fixes form one track");
        assert_eq!(track.points.len(), 3);
        assert_eq!(track.geometry, TrackGeometry::NoValidPosition);
        assert!(track.placed_points().is_none());
        assert_eq!(track.metadata.invalid_position_count, 3);
        let warnings: Vec<(u32, &str)> = file
            .load_warnings
            .iter()
            .map(|w| (w.count, w.issue.as_str()))
            .collect();
        assert_eq!(warnings, vec![(3, "fix(es) with a latitude out of range")]);
    }

    /// Three fixes a second apart, and the event marker styles in `styles`, in
    /// the order they are written.
    fn recording_with_event_marker_styles(styles: Vec<SdkEventMarkerStyle>) -> Vec<u8> {
        let mut recorder = NavFileBuilder::new().open();
        for second in 0..3i64 {
            recorder.add_nav_fix(minimal_fix(base() + Duration::seconds(second)));
        }
        for style in styles {
            recorder.add_event_marker_style(style);
        }
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();
        bytes
    }

    fn style_field_rows(variant_path: &str, color_hex: &str) -> StyleFieldRows {
        StyleFieldRows {
            variant_path: test_util::nul_padded_row(
                variant_path.as_bytes(),
                VARIANT_PATH_ROW_BYTES,
            ),
            icon_name: test_util::nul_padded_row(b"", ICON_NAME_ROW_BYTES),
            color_hex: test_util::nul_padded_row(color_hex.as_bytes(), COLOR_HEX_ROW_BYTES),
        }
    }

    /// `GtdFileContents` writes a file with one style of `color_hex`, and the SDK reads the style
    /// back: the style builder rejects a color that is not `#RRGGBB`.
    fn event_marker_style_read_from_a_file(
        variant_path: &str,
        color_hex: &str,
    ) -> SdkEventMarkerStyle {
        let bytes = GtdFileContents {
            styles: vec![style_field_rows(variant_path, color_hex)],
            ..GtdFileContents::default()
        }
        .into_gtd_bytes();
        NavFile::read(bytes.as_slice())
            .unwrap()
            .event_marker_styles()[0]
            .clone()
    }

    #[test]
    fn an_event_marker_color_that_is_not_hex_loads_as_gray_with_a_warning_naming_the_variant() {
        let bytes = recording_with_event_marker_styles(vec![event_marker_style_read_from_a_file(
            "power/boot",
            COLOR_THAT_IS_NOT_HEX,
        )]);

        let file = load_bytes(&bytes, "marker_color.gtd".to_owned()).unwrap();

        assert_eq!(
            file.event_marker_styles
                .get("power/boot")
                .map(|style| style.color),
            Some(MarkerColor::new(128, 128, 128))
        );
        assert_eq!(
            listed_warnings(&file),
            vec![(
                1,
                "event marker color(s) replaced with gray",
                "\"power/boot\": \"#ZZZZZZ\". Those markers are drawn mid-gray: the style \
                 holds a color that is not a #RRGGBB hex value."
            )]
        );
    }

    #[test]
    fn an_event_marker_icon_outside_the_known_set_loads_as_a_pin_with_a_warning_naming_the_variant()
    {
        let bytes = recording_with_event_marker_styles(vec![
            SdkEventMarkerStyle::builder()
                .variant_path("power/boot")
                .icon(SdkEventMarkerIconChoice::Unrecognized(
                    "hovercraft".to_owned(),
                ))
                .build()
                .unwrap(),
        ]);

        let file = load_bytes(&bytes, "marker_icon.gtd".to_owned()).unwrap();

        assert_eq!(
            file.event_marker_styles
                .get("power/boot")
                .map(|style| style.icon),
            Some(MarkerIcon::Pin)
        );
        assert_eq!(
            listed_warnings(&file),
            vec![(
                1,
                "event marker icon(s) replaced with the pin",
                "\"power/boot\": \"hovercraft\". Those markers are drawn as a pin: the style \
                 names an icon this version of GeoTrace does not have."
            )]
        );
    }

    /// The last style written for a variant path is the one every marker on it
    /// is drawn with: the styles reach the builder in the order the file holds
    /// them.
    #[test]
    fn several_styles_for_one_variant_path_load_as_the_last_one_with_a_warning_listing_the_path() {
        let bytes = GtdFileContents {
            styles: vec![
                style_field_rows("power/boot", "#112233"),
                style_field_rows("power/boot", "#445566"),
                style_field_rows("power/shutdown", "#778899"),
            ],
            ..GtdFileContents::default()
        }
        .into_gtd_bytes();

        let file = load_bytes(&bytes, "repeated_style.gtd".to_owned()).unwrap();

        assert_eq!(
            file.event_marker_styles
                .get("power/boot")
                .map(|style| style.color),
            Some(MarkerColor::new(0x44, 0x55, 0x66))
        );
        assert_eq!(
            file.event_marker_styles
                .get("power/shutdown")
                .map(|style| style.color),
            Some(MarkerColor::new(0x77, 0x88, 0x99)),
            "the style of the path written once is the one it was written with"
        );
        assert_eq!(
            listed_warnings(&file),
            vec![(
                1,
                "event marker variant path(s) with several styles",
                "\"power/boot\": 2 styles. Every marker on those paths is drawn with the \
                 last style the recording holds for it: one style is kept per variant path."
            )]
        );
    }

    fn recording_with_bundled_logs(logs: Vec<BundledLog>) -> Vec<u8> {
        let mut recorder = NavFileBuilder::new().open();
        for second in 0..5i64 {
            recorder.add_nav_fix(minimal_fix(base() + Duration::seconds(second)));
        }
        for log in logs {
            recorder.add_bundled_log(log);
        }
        let mut bytes = Vec::new();
        recorder.finish().unwrap().write(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn loading_a_gtd_with_bundled_logs_exposes_them_in_canonical_order() {
        let zed = BundledLog::new("zed.log", "2025-05-23 10:00:00Z boot started\n").unwrap();
        let alpha = BundledLog::new("alpha.log", "2025-05-23 10:00:01Z gps lock\n").unwrap();
        let bytes = recording_with_bundled_logs(vec![zed.clone(), alpha.clone()]);
        let expected = vec![alpha, zed];

        let from_bytes = load_gtd_bytes_with_progress(
            &bytes,
            "with_logs.gtd".to_owned(),
            |_, _| {},
            &SegmentationConfig::default(),
        )
        .unwrap();
        assert_eq!(from_bytes.bundled_logs, expected);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("with_logs.gtd");
        fs::write(&path, &bytes).unwrap();
        let from_file =
            load_gtd_file_with_progress(&path, |_, _| {}, &SegmentationConfig::default()).unwrap();
        assert_eq!(from_file.bundled_logs, expected);
    }

    #[test]
    fn loading_a_gtd_without_bundled_logs_returns_an_empty_vec() {
        let bytes = recording_with_bundled_logs(Vec::new());
        let loaded = load_gtd_bytes_with_progress(
            &bytes,
            "without_logs.gtd".to_owned(),
            |_, _| {},
            &SegmentationConfig::default(),
        )
        .unwrap();
        assert!(loaded.bundled_logs.is_empty());
    }

    #[test]
    fn reencode_preserves_bundled_logs() {
        let zed = BundledLog::new("zed.log", "2025-05-23 10:00:00Z boot started\n").unwrap();
        let alpha = BundledLog::new("alpha.log", "2025-05-23 10:00:01Z gps lock\n").unwrap();
        let bytes = recording_with_bundled_logs(vec![zed.clone(), alpha.clone()]);

        let reencoded =
            reencode_dropping_ranges(&bytes, slice::from_ref(&(1usize..3)), None).unwrap();
        let nav_file = NavFile::read(reencoded.as_slice()).unwrap();
        assert_eq!(nav_file.nav_points().len(), 3);
        assert_eq!(nav_file.bundled_logs(), &[alpha, zed]);
    }

    #[test]
    fn same_recorded_payload_compares_bundled_logs() {
        let original = recording_with_bundled_logs(vec![
            BundledLog::new("gnss.log", "2025-05-23 10:00:00Z gps lock\n").unwrap(),
        ]);
        let matching = recording_with_bundled_logs(vec![
            BundledLog::new("gnss.log", "2025-05-23 10:00:00Z gps lock\n").unwrap(),
        ]);
        let different_text = recording_with_bundled_logs(vec![
            BundledLog::new("gnss.log", "2025-05-23 10:00:00Z gps lost\n").unwrap(),
        ]);
        let different_name = recording_with_bundled_logs(vec![
            BundledLog::new("modem.log", "2025-05-23 10:00:00Z gps lock\n").unwrap(),
        ]);
        let without_logs = recording_with_bundled_logs(Vec::new());

        assert!(same_recorded_payload(&original, StoredGtdBytes(&matching)).unwrap());
        assert!(!same_recorded_payload(&original, StoredGtdBytes(&different_text)).unwrap());
        assert!(!same_recorded_payload(&original, StoredGtdBytes(&different_name)).unwrap());
        assert!(!same_recorded_payload(&original, StoredGtdBytes(&without_logs)).unwrap());
    }

    /// 1e-9° is about 0.1 mm.
    const DEGREE_TOLERANCE: f64 = 1e-9;

    /// A color field a file can hold that is not a `#RRGGBB` hex value.
    const COLOR_THAT_IS_NOT_HEX: &str = "#ZZZZZZ";
}
