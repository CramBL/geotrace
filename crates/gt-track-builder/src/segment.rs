use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use gt_analysis::clock_offset::{self, ClockOffsetExcursion};
use gt_analysis::robust;
use gt_analysis::{SlipAnalysisConfig, SlipThresholds};
use gt_geo_math::GreatCircleArc;
use gt_types::channel::Channel;
use gt_types::coordinates::{Latitude, Longitude};
use gt_types::geo_bounds::{GeoBounds, PoleWinding};
use gt_types::load_warning::{AlterationWording, LoadWarning};
use gt_types::markers::{
    CustomMarker, EventMarker, EventMarkerStyle, GeneratedMarker, GeneratedMarkerKind,
};
use gt_types::nav_point::{NavPoint, ResolvedPosition};
use gt_types::placed_point::{PlacedPoint, PlacedPoints};
use gt_types::satellites::SlipEvent;
use gt_types::time_types::GpsTime;
use gt_types::track::{
    FileMetadata, FileSource, FixStats, LoadedFile, LoadedTrack, MeasuredTrackGeometry, MercBounds,
    SegmentLengthRange, TimeRange, TrackAggregates, TrackGeometry, TrackMetadata, TravelMode,
};
use gt_types::{PositionProvenance, SkyEvidenceTimeBounds, SkyGeometry, SolutionState};
use jiff::{SignedDuration, Timestamp};
use rustc_hash::FxHashMap;
use uom::si::f64::Length;
use uom::si::length::meter;
use vec1::Vec1;

use crate::{lod, navigation_timeline, sat_label};

/// The rule segmentation splits tracks by.
///
/// The history database holds the rule a recording's stored tracks were split
/// by: re-running segmentation under that rule reproduces the stored ranges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrackSplitRule {
    /// A forward timestamp gap reaching `track_split_gap` starts a new track.
    /// A recording stored by an earlier version was split by this rule.
    ForwardGapOnly,
    /// A timestamp step reaching `track_split_gap` in either direction starts a
    /// new track.
    #[default]
    StepInEitherDirection,
}

/// Configuration that affects the track ranges produced by segmentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackLayoutConfig {
    /// Size of the timestamp step between consecutive points that starts a new
    /// track, in the directions `track_split_rule` covers.
    pub track_split_gap: SignedDuration,
    pub track_split_rule: TrackSplitRule,
}

impl Default for TrackLayoutConfig {
    fn default() -> Self {
        Self {
            track_split_gap: SignedDuration::from_secs(300),
            track_split_rule: TrackSplitRule::default(),
        }
    }
}

impl TrackLayoutConfig {
    fn starts_a_new_track(self, step: SignedDuration) -> bool {
        match self.track_split_rule {
            TrackSplitRule::ForwardGapOnly => step >= self.track_split_gap,
            TrackSplitRule::StepInEitherDirection => {
                self.track_split_gap.is_negative()
                    || step.unsigned_abs() >= self.track_split_gap.unsigned_abs()
            }
        }
    }
}

/// Which fixes the builder places between the fixes around them, and where it
/// places one stamped outside the time span those two fixes cover.
///
/// The history database holds the rule a recording's stored geometry was
/// placed by. Re-running the builder under that rule reproduces the positions
/// its fixes are drawn at, and the distances and bounding boxes measured over
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FixPlacementRule {
    /// A fix with no heading is dead-reckoned. One stamped outside its
    /// anchors' time span is placed along the great circle through them,
    /// continued past the anchor it is stamped beyond. A recording stored by
    /// an earlier version was placed by this rule.
    MissingHeading,
    /// A fix with no heading and no satellite in fix is dead-reckoned. One
    /// stamped outside its anchors' time span is placed at the anchor it is
    /// stamped nearer to.
    MissingHeadingAndNothingInFix,
    #[default]
    SynthesizedOrHeadinglessNoFix,
}

impl FixPlacementRule {
    fn requires_placement(self, point: &NavPoint) -> bool {
        match self {
            Self::MissingHeading => point.tpv.heading().is_none(),
            Self::MissingHeadingAndNothingInFix => {
                point.tpv.heading().is_none() && point.fix_count() == 0
            }
            Self::SynthesizedOrHeadinglessNoFix => {
                point.navigation.position_provenance == Some(PositionProvenance::SdkSynthesized)
                    || (point.tpv.heading().is_none()
                        && point.resolved_navigation_state().state == SolutionState::NoFix)
            }
        }
    }

    /// Where along its anchors' arc a fix is placed, given the share of their
    /// time span that has passed at its own timestamp. A backward time step
    /// under the split gap leaves a fix inside one track with a share below
    /// zero, and a forward one with a share above one.
    fn share_along_the_arc(self, elapsed_share: f64) -> f64 {
        match self {
            Self::MissingHeading => elapsed_share,
            Self::MissingHeadingAndNothingInFix | Self::SynthesizedOrHeadinglessNoFix => {
                elapsed_share.clamp(0.0, 1.0)
            }
        }
    }
}

/// Configuration for per-kind generated-marker detection.
///
/// These settings affect marker output only. They do not change track ranges
/// or hidden-track index meaning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratedMarkerConfig {
    pub detect_gnss_fix_lost: bool,
    pub detect_gnss_fix_regained: bool,
    /// Whether to flag abrupt GPS↔system clock-offset jumps as
    /// [`GeneratedMarkerKind::ClockDiscontinuity`] markers.
    pub detect_clock_discontinuities: bool,
    /// Sensitivity of the clock-discontinuity outlier test: a step must exceed
    /// this many robust standard deviations from the track's median step to be
    /// flagged.  Lower is more sensitive.  See `detect_clock_discontinuities`.
    pub clock_discontinuity_sigmas: f64,
    /// Whether to flag isolated departures of the GPS↔system clock offset as
    /// [`GeneratedMarkerKind::ClockOffsetExcursion`] markers.
    pub detect_clock_offset_excursions: bool,
    /// Deviation from a track's baseline clock offset, in seconds, above which a
    /// sample counts as an excursion.  Shared with the plot, which keeps those
    /// samples off its shared y-axis. See `gt_analysis::clock_offset`.
    pub clock_excursion_threshold_s: f32,
    /// Whether to flag loss-of-lock (cycle slip) events as
    /// [`GeneratedMarkerKind::Slip`] markers.
    pub detect_slips: bool,
    /// Elevation mask (degrees) for slip detection.  Shared with the slip-rate
    /// plot so markers and plot agree. See `gt_analysis::slip`.
    pub slip_elevation_mask_deg: f32,
    /// SNR drop (dB-Hz between epochs) above which a still-tracked satellite is
    /// counted as having slipped.
    pub slip_snr_drop_db: f32,
}

impl Default for GeneratedMarkerConfig {
    fn default() -> Self {
        Self {
            detect_gnss_fix_lost: true,
            detect_gnss_fix_regained: true,
            detect_clock_discontinuities: true,
            clock_discontinuity_sigmas: DEFAULT_CLOCK_OUTLIER_SIGMAS,
            detect_clock_offset_excursions: true,
            clock_excursion_threshold_s: DEFAULT_CLOCK_EXCURSION_THRESHOLD_S,
            detect_slips: true,
            slip_elevation_mask_deg: DEFAULT_SLIP_ELEVATION_MASK_DEG,
            slip_snr_drop_db: DEFAULT_SLIP_SNR_DROP_DB,
        }
    }
}

/// Full processing configuration for building a loaded file.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SegmentationConfig {
    pub track_layout: TrackLayoutConfig,
    pub fix_placement_rule: FixPlacementRule,
    pub generated_markers: GeneratedMarkerConfig,
}

/// Partitions `points` into contiguous track ranges. A new track begins where
/// the timestamp step between consecutive points reaches
/// `config.track_split_gap` in a direction `config.track_split_rule` covers.
/// Returns an empty `Vec` for empty input.
pub fn segment_tracks(points: &[NavPoint], config: &TrackLayoutConfig) -> Vec<Range<usize>> {
    if points.is_empty() {
        return Vec::new();
    }

    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut start = 0usize;

    for (i, pair) in points.windows(2).enumerate() {
        if let [a, b] = pair
            && config.starts_a_new_track(b.tpv.time() - a.tpv.time())
        {
            ranges.push(start..i + 1);
            start = i + 1;
        }
    }
    ranges.push(start..points.len());
    ranges
}

enum GpsFixState {
    HasFix {
        last_time: GpsTime,
        last_position: (Latitude, Longitude),
    },
    LostFix {
        /// When the fix was last seen, for the regained-duration.
        lost_at: GpsTime,
    },
    Waiting,
}

struct GpsFixTracker {
    state: GpsFixState,
}

impl GpsFixTracker {
    fn new() -> Self {
        Self {
            state: GpsFixState::Waiting,
        }
    }

    fn update(&mut self, point: PlacedPoint<'_>, state: SolutionState) -> Option<GeneratedMarker> {
        if state == SolutionState::Unknown {
            self.state = GpsFixState::Waiting;
            return None;
        }
        let result;
        self.state = match self.state {
            GpsFixState::Waiting => {
                result = None;
                if state == SolutionState::Fix {
                    GpsFixState::HasFix {
                        last_time: point.fix.tpv.time(),
                        last_position: point.resolved_position(),
                    }
                } else {
                    GpsFixState::Waiting
                }
            }
            GpsFixState::HasFix {
                last_time,
                last_position: (last_lat, last_lon),
            } => {
                if state != SolutionState::Fix {
                    result = Some(GeneratedMarker::new(
                        last_time.utc(),
                        GeneratedMarkerKind::GnssFixLost,
                        last_lat,
                        last_lon,
                    ));
                    GpsFixState::LostFix { lost_at: last_time }
                } else {
                    result = None;
                    GpsFixState::HasFix {
                        last_time: point.fix.tpv.time(),
                        last_position: point.resolved_position(),
                    }
                }
            }
            GpsFixState::LostFix { lost_at } => {
                if state == SolutionState::Fix {
                    let duration = point.fix.tpv.time().signed_duration_since(lost_at);
                    let (lat, lon) = point.resolved_position();
                    result = Some(GeneratedMarker::new(
                        point.fix.tpv.time().utc(),
                        GeneratedMarkerKind::GnssFixRegained {
                            fix_lost_duration: duration,
                        },
                        lat,
                        lon,
                    ));
                    GpsFixState::HasFix {
                        last_time: point.fix.tpv.time(),
                        last_position: (lat, lon),
                    }
                } else {
                    result = None;
                    GpsFixState::LostFix { lost_at }
                }
            }
        };
        result
    }
}

/// Every generated marker sits at a position, so only a track that has a
/// geometry has any.
#[cfg(test)]
fn detect_generated_markers(
    points: PlacedPoints<'_>,
    config: &GeneratedMarkerConfig,
) -> Vec<GeneratedMarker> {
    let (_, mut markers) = analyze_navigation_timeline(points.fixes(), Some(points), config);
    append_non_fix_generated_markers(&mut markers, points, config);
    markers
}

fn analyze_navigation_timeline(
    points: &[NavPoint],
    placed_points: Option<PlacedPoints<'_>>,
    config: &GeneratedMarkerConfig,
) -> (Option<FixStats>, Vec<GeneratedMarker>) {
    let mut stats = FixStats::default();
    let mut markers = Vec::new();
    for run in navigation_timeline::runs(points) {
        stats += run.statistics();
        if let Some(placed) = placed_points {
            let mut tracker = GpsFixTracker::new();
            for observation in run.observations {
                if let Some(point) = placed.get(observation.point_index)
                    && let Some(marker) = tracker.update(point, observation.state)
                    && fix_marker_enabled(&marker.kind, config)
                {
                    markers.push(marker);
                }
            }
        }
    }
    let fix_stats = (stats.total_duration() > SignedDuration::ZERO).then_some(stats);
    (fix_stats, markers)
}

fn append_non_fix_generated_markers(
    markers: &mut Vec<GeneratedMarker>,
    points: PlacedPoints<'_>,
    config: &GeneratedMarkerConfig,
) {
    // Classify excursions whenever either clock toggle is enabled: discontinuity
    // detection needs them removed from its step series.
    if config.detect_clock_offset_excursions || config.detect_clock_discontinuities {
        let excursions =
            clock_offset::detect_excursions(points.fixes(), config.clock_excursion_threshold_s);
        if config.detect_clock_offset_excursions {
            markers.extend(excursion_markers(points, &excursions));
        }
        if config.detect_clock_discontinuities {
            markers.extend(detect_clock_discontinuities(
                points,
                config.clock_discontinuity_sigmas,
                &clock_offset::excursion_indices(&excursions),
            ));
        }
    }
    if config.detect_slips {
        markers.extend(detect_slip_markers(points, config));
    }
    markers.sort_by_key(|m| m.time);
}

/// Non-fix kinds are gated at their call sites and return `true` here.
fn fix_marker_enabled(kind: &GeneratedMarkerKind, config: &GeneratedMarkerConfig) -> bool {
    match kind {
        GeneratedMarkerKind::GnssFixLost => config.detect_gnss_fix_lost,
        GeneratedMarkerKind::GnssFixRegained { .. } => config.detect_gnss_fix_regained,
        GeneratedMarkerKind::ClockDiscontinuity { .. }
        | GeneratedMarkerKind::ClockOffsetExcursion { .. }
        | GeneratedMarkerKind::Slip(_) => true,
    }
}

/// Build one [`GeneratedMarkerKind::Slip`] marker per epoch that had any
/// loss-of-lock, grouping every satellite that slipped at that epoch into the
/// one marker, placed at the position and time of that epoch.
fn detect_slip_markers(
    points: PlacedPoints<'_>,
    config: &GeneratedMarkerConfig,
) -> Vec<GeneratedMarker> {
    gt_analysis::loss_of_lock::slip_epochs(
        points.fixes(),
        SlipAnalysisConfig {
            thresholds: SlipThresholds {
                elevation_mask_deg: config.slip_elevation_mask_deg,
                snr_drop_db: config.slip_snr_drop_db,
            },
            rate_window_min: None,
        },
    )
    .into_iter()
    .filter(|epoch| !epoch.slips.is_empty())
    .filter_map(|epoch| {
        let point = points.get(epoch.source.point_index)?;
        let (lat, lon) = point.resolved_position();
        Some(GeneratedMarker::new(
            epoch.source.metadata.normalized_time.utc(),
            GeneratedMarkerKind::Slip(SlipEvent { slips: epoch.slips }),
            lat,
            lon,
        ))
    })
    .collect()
}

/// Smallest clock-offset jump, in seconds, that a given sensitivity flags on a
/// track with negligible clock jitter (where the noise floor dominates).
///
/// Lets the UI give users a concrete sense of a `sigmas` setting without
/// duplicating the noise-floor constant: the threshold there is
/// `sigmas × MIN_CLOCK_SPREAD_MS`.  On noisier tracks the real bar is higher,
/// since the track's own spread takes over.
pub fn clock_discontinuity_floor_seconds(sigmas: f64) -> f64 {
    sigmas * MIN_CLOCK_SPREAD_MS / 1000.0
}

/// Emit a [`GeneratedMarkerKind::ClockDiscontinuity`] for each sample where the
/// GPS−system offset *jumps* abruptly from the previous sample.
///
/// Detection runs on the first-difference (step) series, the change in offset
/// between consecutive with-system-timestamp samples. Two passes: the first
/// measures the track's typical step size (median and median absolute
/// deviation), the second flags any step more than `sigmas` robust standard
/// deviations from that, floored at [`MIN_CLOCK_SPREAD_MS`].
///
/// Working on jumps, not levels, flags a discontinuity once at the transition,
/// not once per sample of a shifted plateau. A steady large offset has no jump
/// to flag.
///
/// `sigmas` is the outlier sensitivity (see
/// [`SegmentationConfig::clock_discontinuity_sigmas`]). `excursion_indices`
/// (ascending) lists the samples already explained by a
/// [`GeneratedMarkerKind::ClockOffsetExcursion`], which are left out of the
/// step series.
fn detect_clock_discontinuities(
    points: PlacedPoints<'_>,
    sigmas: f64,
    excursion_indices: &[usize],
) -> Vec<GeneratedMarker> {
    // Pass 1: offset (ms) and source index for each with-system-timestamp
    // sample, then the step (first difference) between consecutive samples.
    let samples: Vec<(usize, i64)> = points
        .fixes()
        .iter()
        .enumerate()
        .filter(|(i, _)| excursion_indices.binary_search(i).is_err())
        .filter_map(|(i, p)| {
            Some((
                i,
                i64::try_from(p.tpv.gps_system_clock_offset()?.as_millis()).ok()?,
            ))
        })
        .collect();
    if samples.len() < MIN_CLOCK_SAMPLES {
        return Vec::new();
    }
    // Saturating arithmetic throughout: offsets come from a parsed binary
    // format and may be adversarial.
    let steps: Vec<i64> = samples
        .windows(2)
        .filter_map(|w| match w {
            [a, b] => Some(b.1.saturating_sub(a.1)),
            _ => None,
        })
        .collect();

    let Some(median) = robust::median_i64(&steps) else {
        return Vec::new();
    };
    let deviations: Vec<i64> = steps
        .iter()
        .map(|&s| s.saturating_sub(median).saturating_abs())
        .collect();
    let Some(mad) = robust::median_i64(&deviations) else {
        return Vec::new();
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "comparison only; realistic offsets are exact in f64, and precision \
                  loss at extreme (adversarial) magnitudes cannot change the verdict"
    )]
    let threshold = (mad as f64 * MAD_TO_SIGMA).max(MIN_CLOCK_SPREAD_MS) * sigmas;

    // Pass 2: flag the later sample of each outlier step.
    let mut markers = Vec::new();
    for pair in samples.windows(2) {
        let [a, b] = pair else { continue };
        let step = b.1.saturating_sub(a.1);
        #[expect(
            clippy::cast_precision_loss,
            reason = "comparison only; realistic offsets are exact in f64, and precision \
                      loss at extreme (adversarial) magnitudes cannot change the verdict"
        )]
        let is_outlier = (step.saturating_sub(median).saturating_abs() as f64) > threshold;
        if is_outlier && let Some(point) = points.get(b.0) {
            let (lat, lon) = point.resolved_position();
            markers.push(GeneratedMarker::new(
                point.fix.tpv.time().utc(),
                GeneratedMarkerKind::ClockDiscontinuity {
                    step: SignedDuration::from_millis(step),
                },
                lat,
                lon,
            ));
        }
    }
    markers
}

/// Build one [`GeneratedMarkerKind::ClockOffsetExcursion`] per excursion,
/// placed at the sample that departed furthest from the track's baseline
/// offset.  Detection lives in `gt_analysis::clock_offset` so the plot and these
/// markers agree on what an excursion is.
fn excursion_markers(
    points: PlacedPoints<'_>,
    excursions: &[ClockOffsetExcursion],
) -> Vec<GeneratedMarker> {
    excursions
        .iter()
        .filter_map(|excursion| {
            let peak = excursion.peak();
            let point = points.get(peak.index)?;
            let (lat, lon) = point.resolved_position();
            Some(GeneratedMarker::new(
                point.fix.tpv.time().utc(),
                GeneratedMarkerKind::ClockOffsetExcursion {
                    deviation: SignedDuration::from_millis(excursion.deviation_ms()),
                    offset: SignedDuration::from_millis(peak.offset_ms),
                    samples: u32::try_from(excursion.samples.len()).unwrap_or(u32::MAX),
                },
                lat,
                lon,
            ))
        })
        .collect()
}

/// Returns interval estimates when at least one chronological run has positive duration.
pub fn compute_fix_stats(points: &[NavPoint]) -> Option<FixStats> {
    let mut stats = FixStats::default();
    for run in navigation_timeline::runs(points) {
        stats += run.statistics();
    }
    (stats.total_duration() > SignedDuration::ZERO).then_some(stats)
}

/// The span from the earliest to the latest fix time. A fix stamped before its
/// predecessor still falls inside it: nothing sorts the points a recording is
/// read from.
fn time_range_spanning_every_fix(points: &Vec1<NavPoint>) -> TimeRange {
    TimeRange::spanning(
        points.first().tpv.time().utc(),
        points.iter().map(|p| p.tpv.time().utc()),
    )
}

/// Computes `TrackMetadata` from a non-empty slice of points.
///
/// What the track's fixes measure is its geometry, computed separately by
/// [`measure_track_geometry`].
pub fn compute_track_metadata(
    index: usize,
    points: &Vec1<NavPoint>,
    custom_markers: &[CustomMarker],
    generated_markers: &[GeneratedMarker],
) -> TrackMetadata {
    compute_track_metadata_with_precomputed(
        index,
        points,
        time_range_spanning_every_fix(points),
        compute_fix_stats(points),
        custom_markers,
        generated_markers,
    )
}

fn compute_track_metadata_with_precomputed(
    index: usize,
    points: &Vec1<NavPoint>,
    time_range: TimeRange,
    fix_stats: Option<FixStats>,
    custom_markers: &[CustomMarker],
    generated_markers: &[GeneratedMarker],
) -> TrackMetadata {
    TrackMetadata {
        index,
        duration: time_range.duration(),
        time_range,
        has_custom_markers: !custom_markers.is_empty(),
        tpv_count: points.len(),
        invalid_position_count: points
            .iter()
            .filter(|point| point.tpv.position().is_none() && !point.has_unreported_position())
            .count(),
        satellite_report_count: points
            .iter()
            .filter(|point| point.supports_sky_geometry(SkyGeometry::Identities))
            .count(),
        custom_marker_count: custom_markers.len(),
        generated_marker_count: generated_markers.len(),
        event_marker_count: 0, // filled in by `build_loaded_file` after event marker assignment
        fix_stats,
        sky_evidence_bounds: SkyEvidenceTimeBounds::from_points(points),
    }
}

/// Where the builder has placed each fix so far, `None` for a fix it has not
/// placed: the receiver wrote no position for it and no anchor gives it one.
type FixPlacements = Vec<Option<ResolvedPosition>>;

/// The recorded position of every fix that has one, before any interpolation.
fn recorded_placements(points: &[NavPoint]) -> FixPlacements {
    points
        .iter()
        .map(|point| {
            point
                .tpv
                .position()
                .map(|(latitude, longitude)| ResolvedPosition::measured(latitude, longitude))
        })
        .collect()
}

/// The geometry of `points` taken as a track on their own: every fix `rule`
/// names as dead-reckoned is placed from the fixes that have a recorded
/// position, and the geometry is measured over where they all landed.
///
/// [`TrackGeometry::NoValidPosition`] when no fix of `points` has a recorded
/// position, which leaves the whole track unplaced.
pub fn measure_track_geometry(points: &[NavPoint], rule: FixPlacementRule) -> TrackGeometry {
    let mut placements = recorded_placements(points);
    place_track_fixes(points, &mut placements, rule);
    track_geometry(placements, None)
}

/// Places the fixes of one track from its own fixes: first those the receiver
/// wrote no position for, then the ones it dead-reckoned.
fn place_track_fixes(points: &[NavPoint], placements: &mut FixPlacements, rule: FixPlacementRule) {
    place_fixes(
        points,
        placements,
        PlacementPass::CoordinateOutOfRange,
        rule,
    );
    place_fixes(points, placements, PlacementPass::UnreportedPosition, rule);
    place_fixes(points, placements, PlacementPass::Navigation, rule);
}

fn track_geometry(
    placements: FixPlacements,
    segment_distances_out: Option<&mut Vec<f64>>,
) -> TrackGeometry {
    placements
        .into_iter()
        .collect::<Option<Vec<ResolvedPosition>>>()
        .and_then(|resolved| measured_geometry(resolved, segment_distances_out))
        .map_or(TrackGeometry::NoValidPosition, TrackGeometry::Measured)
}

/// Measures a track over the positions its fixes are drawn at, so the geometry
/// describes the path the map draws. `None` for an empty track.
fn measured_geometry(
    resolved_positions: Vec<ResolvedPosition>,
    mut segment_distances_out: Option<&mut Vec<f64>>,
) -> Option<MeasuredTrackGeometry> {
    let positions: Vec<(Latitude, Longitude)> = resolved_positions
        .iter()
        .map(|resolved| resolved.coordinates())
        .collect();
    let (first, rest) = positions.split_first()?;

    let bounding_box = GeoBounds::from_first_position_and_rest(*first, rest.iter().copied())
        .extended_to_the_encircled_pole(PoleWinding::of_track(positions.iter().copied()));

    if let Some(distances) = segment_distances_out.as_deref_mut() {
        distances.clear();
        distances.reserve(positions.len().saturating_sub(1));
    }

    let mut total_m = 0.0_f64;
    let mut length_range: Option<(f64, f64)> = None;
    for segment_m in gt_geo_math::segment_distances_m(&positions) {
        total_m += segment_m;
        length_range = Some(
            length_range.map_or((segment_m, segment_m), |(min_m, max_m)| {
                (min_m.min(segment_m), max_m.max(segment_m))
            }),
        );
        if let Some(distances) = segment_distances_out.as_deref_mut() {
            distances.push(segment_m);
        }
    }

    Some(MeasuredTrackGeometry {
        bounding_box,
        merc_bounds: MercBounds::from(bounding_box),
        distance_km: Length::new::<meter>(total_m),
        point_set_diameter_m: Length::new::<meter>(gt_geo_math::point_set_diameter_m(&positions)),
        segment_length_range: length_range.map(|(min_m, max_m)| SegmentLengthRange {
            min: Length::new::<meter>(min_m),
            max: Length::new::<meter>(max_m),
        }),
        resolved_positions,
    })
}

/// Optional file-level metadata carried from the recording's SDK metadata into
/// the built [`LoadedFile`]. All fields are absent for sources that have none.
#[derive(Debug, Clone, Default)]
pub struct FileMeta {
    pub title: Option<String>,
    pub device: Option<String>,
    pub notes: Option<String>,
    pub travel_mode: Option<TravelMode>,
    pub debug_time_repair_threshold: Option<SignedDuration>,
}

impl From<&FileMetadata> for FileMeta {
    /// Recover the metadata inputs from an already-built [`FileMetadata`], so a
    /// re-segmentation preserves them without re-listing the field names.
    fn from(metadata: &FileMetadata) -> Self {
        Self {
            title: metadata.title.clone(),
            device: metadata.device.clone(),
            notes: metadata.notes.clone(),
            travel_mode: metadata.travel_mode.clone(),
            debug_time_repair_threshold: metadata.debug_time_repair_threshold,
        }
    }
}

/// A variant path a recording holds more than one event marker style for, and
/// how many it holds.
struct RepeatedEventMarkerStyle {
    variant_path: String,
    styles: usize,
}

impl fmt::Display for RepeatedEventMarkerStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            variant_path,
            styles,
        } = self;
        write!(f, "{variant_path:?}: {styles} styles")
    }
}

/// Keeps the last style a recording holds for each variant path, which is the
/// one every marker on that path is drawn with.
fn keep_the_last_event_marker_style_per_variant_path(
    styles: Vec<EventMarkerStyle>,
    load_warnings: &mut Vec<LoadWarning>,
) -> FxHashMap<String, EventMarkerStyle> {
    let mut kept: FxHashMap<String, EventMarkerStyle> = FxHashMap::default();
    let mut repeated: Vec<RepeatedEventMarkerStyle> = Vec::new();
    for style in styles {
        let Some(replaced) = kept.insert(style.variant_path.clone(), style) else {
            continue;
        };
        match repeated
            .iter_mut()
            .find(|entry| entry.variant_path == replaced.variant_path)
        {
            Some(entry) => entry.styles += 1,
            None => repeated.push(RepeatedEventMarkerStyle {
                variant_path: replaced.variant_path,
                styles: 2,
            }),
        }
    }
    load_warnings.extend(REPEATED_EVENT_MARKER_STYLES.load_warning(&repeated));
    kept
}

pub struct TrackPartition {
    points: Vec<NavPoint>,
    ranges: Vec<Range<usize>>,
}

impl TrackPartition {
    pub fn segmented(points: Vec<NavPoint>, config: &TrackLayoutConfig) -> Self {
        let ranges = self::segment_tracks(&points, config);
        Self { points, ranges }
    }

    /// Each range must contain fixes, and the ranges must cover all fixes in order.
    /// Returns the original `points` when `ranges` do not form a valid partition.
    pub fn from_ranges(
        points: Vec<NavPoint>,
        ranges: Vec<Range<usize>>,
    ) -> Result<Self, Vec<NavPoint>> {
        let mut end = 0;
        for range in &ranges {
            if range.start != end || range.is_empty() {
                return Err(points);
            }
            end = range.end;
        }
        if end == points.len() {
            Ok(Self { points, ranges })
        } else {
            Err(points)
        }
    }
}

pub fn resegment_loaded_file(file: LoadedFile, config: &SegmentationConfig) -> LoadedFile {
    if file.tracks.iter().all(|track| track.points.is_empty()) {
        return file;
    }
    let total_points: usize = file.tracks.iter().map(|track| track.points.len()).sum();
    let all_channels = self::reassemble_channels(&file.tracks);
    let LoadedFile {
        metadata,
        tracks,
        event_marker_styles,
        orphaned_event_markers,
        source,
        load_warnings,
    } = file;
    let file_meta = FileMeta {
        title: metadata.title,
        device: metadata.device,
        notes: metadata.notes,
        travel_mode: metadata.travel_mode,
        debug_time_repair_threshold: metadata.debug_time_repair_threshold,
    };
    let mut all_points: Option<Vec<NavPoint>> = None;
    let mut all_custom_markers = Vec::new();
    let mut all_event_markers = Vec::new();
    for track in tracks {
        all_custom_markers.extend(track.custom_markers);
        all_event_markers.extend(track.event_markers);
        match &mut all_points {
            None => {
                let mut points =
                    Arc::try_unwrap(track.points).unwrap_or_else(|shared| (*shared).clone());
                points.reserve(total_points.saturating_sub(points.len()));
                all_points = Some(points);
            }
            Some(points) => match Arc::try_unwrap(track.points) {
                Ok(track_points) => points.extend(track_points),
                Err(shared) => points.extend(shared.iter().cloned()),
            },
        }
    }
    all_event_markers.extend(orphaned_event_markers);
    let event_marker_styles: Vec<EventMarkerStyle> = event_marker_styles.into_values().collect();
    self::build_loaded_file(
        metadata.filename,
        all_points.unwrap_or_default(),
        &all_custom_markers,
        all_event_markers,
        event_marker_styles,
        &all_channels,
        config,
        source,
        file_meta,
        load_warnings,
    )
}

/// Segments `points` using the track layout configuration.
#[expect(
    clippy::too_many_arguments,
    reason = "constructor assembles all LoadedFile fields; no natural grouping to extract"
)]
pub fn build_loaded_file(
    filename: String,
    points: Vec<NavPoint>,
    custom_markers: &[CustomMarker],
    event_markers: Vec<EventMarker>,
    event_marker_styles: Vec<EventMarkerStyle>,
    channels: &[Channel],
    config: &SegmentationConfig,
    source: FileSource,
    file_meta: FileMeta,
    load_warnings: Vec<LoadWarning>,
) -> LoadedFile {
    self::build_loaded_file_from_partition(
        filename,
        TrackPartition::segmented(points, &config.track_layout),
        custom_markers,
        event_markers,
        event_marker_styles,
        channels,
        config,
        source,
        file_meta,
        load_warnings,
    )
}

/// A recording without a valid recorded position produces tracks without geometry.
#[expect(
    clippy::too_many_arguments,
    reason = "constructor assembles all LoadedFile fields; no natural grouping to extract"
)]
pub fn build_loaded_file_from_partition(
    filename: String,
    TrackPartition { points, ranges }: TrackPartition,
    custom_markers: &[CustomMarker],
    event_markers: Vec<EventMarker>,
    event_marker_styles: Vec<EventMarkerStyle>,
    channels: &[Channel],
    config: &SegmentationConfig,
    source: FileSource,
    file_meta: FileMeta,
    mut load_warnings: Vec<LoadWarning>,
) -> LoadedFile {
    // A fix with no recorded position is placed across the whole recording
    // first. The per-track pass below refines it from its own track's fixes,
    // and a track holding no fix with a position keeps this placement.
    let mut placements = recorded_placements(&points);
    place_fixes(
        &points,
        &mut placements,
        PlacementPass::CoordinateOutOfRange,
        config.fix_placement_rule,
    );

    let event_marker_styles =
        keep_the_last_event_marker_style_per_variant_path(event_marker_styles, &mut load_warnings);

    let partitioned_points = partition_vec(points, &ranges);
    let partitioned_placements = partition_vec(placements, &ranges);
    let mut segment_distances_m: Vec<f64> = Vec::new();

    let mut loaded_tracks: Vec<LoadedTrack> = partitioned_points
        .into_iter()
        .zip(partitioned_placements)
        .enumerate()
        .filter_map(|(track_idx, (track_points_vec, mut track_placements))| {
            let Ok(track_points) = Vec1::try_from_vec(track_points_vec) else {
                debug_assert!(false, "partition ranges are nonempty");
                return None;
            };

            // The fixes the receiver did not measure are placed first: the
            // geometry, the generated markers and the LOD levels below all
            // read the positions they landed at.
            place_track_fixes(
                &track_points,
                &mut track_placements,
                config.fix_placement_rule,
            );
            let geometry = track_geometry(track_placements, Some(&mut segment_distances_m));

            let placed_points = geometry.measured().and_then(|measured| {
                PlacedPoints::new(&track_points, &measured.resolved_positions)
            });

            let track_time_range = time_range_spanning_every_fix(&track_points);

            let track_custom: Vec<CustomMarker> = custom_markers
                .iter()
                .filter(|m| track_time_range.contains(m.time))
                .cloned()
                .collect();

            let track_channels: Vec<Channel> = channels
                .iter()
                .map(|c| c.slice_time_range(track_time_range.start, track_time_range.end))
                .filter(|c| !c.times.is_empty())
                .collect();

            let (fix_stats, mut track_generated) = analyze_navigation_timeline(
                &track_points,
                placed_points,
                &config.generated_markers,
            );
            if let Some(placed) = placed_points {
                append_non_fix_generated_markers(
                    &mut track_generated,
                    placed,
                    &config.generated_markers,
                );
            }
            let lod = placed_points.map(lod::build_track_lod).unwrap_or_default();
            let sat_label_anchors = placed_points.map_or_else(Vec::new, |placed| {
                sat_label::build_sat_label_anchors_with_distances(placed, &segment_distances_m)
            });

            let metadata = compute_track_metadata_with_precomputed(
                track_idx + 1,
                &track_points,
                track_time_range,
                fix_stats,
                &track_custom,
                &track_generated,
            );

            let track_points_vec = track_points.into_vec();

            Some(LoadedTrack {
                metadata,
                points: Arc::new(track_points_vec),
                geometry,
                lod,
                sat_label_anchors,
                custom_markers: track_custom,
                generated_markers: track_generated,
                event_markers: Vec::new(),
                channels: Arc::new(track_channels),
            })
        })
        .collect();

    // Assign event markers to tracks by timestamp. Orphans go into LoadedFile.
    let mut orphaned_event_markers = Vec::new();
    for em in event_markers {
        let mut em = Some(em);
        for track in &mut loaded_tracks {
            let start = track.metadata.time_range.start;
            let end = track.metadata.time_range.end;
            if em.as_ref().is_some_and(|e| {
                let instant = e.time.utc();
                instant >= start && instant <= end
            }) {
                track.event_markers.push(
                    #[expect(clippy::expect_used, reason = "just checked is_some")]
                    em.take().expect("checked above"),
                );
                break;
            }
        }
        if let Some(unassigned) = em {
            orphaned_event_markers.push(unassigned);
        }
    }
    place_event_markers(&mut loaded_tracks);

    // Back-fill `event_marker_count` now that assignment is done.
    for track in &mut loaded_tracks {
        track.metadata.event_marker_count = track.event_markers.len();
    }

    // Channel samples that fell in a between-track gap (e.g. a sensor still
    // logging while GPS had no fix) belong to no track and were dropped above.
    // Surface the loss.
    let input_samples: usize = channels.iter().map(|c| c.times.len()).sum();
    let kept_samples: usize = loaded_tracks
        .iter()
        .flat_map(|t| t.channels.iter())
        .map(|c| c.times.len())
        .sum();
    if let Some(dropped) = input_samples.checked_sub(kept_samples).filter(|&d| d > 0) {
        load_warnings.push(LoadWarning {
            count: u32::try_from(dropped).unwrap_or(u32::MAX),
            issue: "channel sample(s) outside every track".to_owned(),
            description: "Sensor samples whose timestamp fell between tracks (no \
                nav fix covers that time) were dropped and are not shown."
                .to_owned(),
        });
    }

    let TrackAggregates {
        total_distance,
        total_duration,
        time_range,
        fix_stats,
    } = TrackAggregates::over_tracks(&loaded_tracks);

    LoadedFile {
        metadata: FileMetadata {
            filename,
            total_distance,
            total_duration,
            time_range,
            fix_stats,
            title: file_meta.title,
            device: file_meta.device,
            notes: file_meta.notes,
            travel_mode: file_meta.travel_mode,
            debug_time_repair_threshold: file_meta.debug_time_repair_threshold,
        },
        tracks: loaded_tracks,
        event_marker_styles,
        orphaned_event_markers,
        source,
        load_warnings,
    }
}

/// Reassemble file-level channels from a file's per-track channel slices, for
/// re-segmentation. Concatenates each channel's samples across tracks (in track
/// order, which is time order) and returns them sorted by name, mirroring the
/// order a fresh load produces.
pub fn reassemble_channels(tracks: &[LoadedTrack]) -> Vec<Channel> {
    let mut by_name: Vec<Channel> = Vec::new();
    for track in tracks {
        for channel in track.channels.iter() {
            if let Some(existing) = by_name.iter_mut().find(|c| c.name == channel.name) {
                existing.times.extend_from_slice(&channel.times);
                existing.boot_times.extend_from_slice(&channel.boot_times);
                existing.values.extend_from_slice(&channel.values);
            } else {
                by_name.push(channel.clone());
            }
        }
    }
    by_name.sort_by(|a, b| a.name.cmp(&b.name));
    by_name
}

/// `ranges` must cover `0..items.len()` contiguously and in order.
fn partition_vec<T>(items: Vec<T>, ranges: &[Range<usize>]) -> Vec<Vec<T>> {
    match ranges {
        [] => Vec::new(),
        [_] => vec![items],
        _ => {
            let mut iter = items.into_iter();
            ranges
                .iter()
                .map(|range| iter.by_ref().take(range.len()).collect())
                .collect()
        }
    }
}

/// A position with the instant the recording holds it at.
#[derive(Clone, Copy)]
struct TimedPosition {
    time: Timestamp,
    position: (Latitude, Longitude),
}

/// The great circle from `start` to `end`, interpolated in proportion to the
/// time between the two.
#[derive(Clone, Copy)]
struct TimedArc {
    start: TimedPosition,
    end: TimedPosition,
}

impl TimedArc {
    /// The share of the arc's time span that has passed at `time`: negative
    /// before its start, above one after its end. `None` when both ends stamp
    /// one instant, spanning no time to place `time` in.
    fn elapsed_share(self, time: Timestamp) -> Option<f64> {
        let Self { start, end } = self;
        let span_secs = end.time.duration_since(start.time).as_secs_f64();
        (span_secs > 0.0).then(|| time.duration_since(start.time).as_secs_f64() / span_secs)
    }

    fn position_at_share(self, share: f64) -> (Latitude, Longitude) {
        let Self { start, end } = self;
        GreatCircleArc {
            start: start.position,
            end: end.position,
        }
        .position_at_ratio(share)
    }
}

#[derive(Clone, Copy)]
enum PlacementPass {
    CoordinateOutOfRange,
    Navigation,
    UnreportedPosition,
}

impl PlacementPass {
    fn is_target(self, point: &NavPoint, rule: FixPlacementRule) -> bool {
        match self {
            Self::Navigation => point.tpv.position().is_some() && rule.requires_placement(point),
            Self::CoordinateOutOfRange => {
                point.tpv.position().is_none() && !point.has_unreported_position()
            }
            Self::UnreportedPosition => point.has_unreported_position(),
        }
    }

    fn is_anchor(self, point: &NavPoint, rule: FixPlacementRule) -> bool {
        match self {
            Self::Navigation if rule == FixPlacementRule::SynthesizedOrHeadinglessNoFix => {
                point.tpv.position().is_some()
                    && !rule.requires_placement(point)
                    && point.resolved_navigation_state().state != SolutionState::NoFix
            }
            Self::Navigation => point.tpv.position().is_some() && point.fix_count() > 0,
            Self::CoordinateOutOfRange | Self::UnreportedPosition => point.tpv.position().is_some(),
        }
    }

    /// Where `point` falls between its anchors: the share of their time span
    /// that has passed at its own timestamp, along the great circle between
    /// them.
    ///
    /// `None` leaves the point where it is, which is what a ghost fix does
    /// when nothing anchors it and when its anchors stamp the same instant,
    /// spanning no time to place it in.
    fn placement(
        self,
        points: &[NavPoint],
        placements: &FixPlacements,
        point: &NavPoint,
        (preceding, following): (Option<usize>, Option<usize>),
        rule: FixPlacementRule,
    ) -> Option<ResolvedPosition> {
        let anchor = |index: Option<usize>| {
            let index = index?;
            Some((points.get(index)?, (*placements.get(index)?)?))
        };
        let before = anchor(preceding);
        let after = anchor(following);

        let interpolated = match (before, after) {
            (Some((before, before_position)), Some((after, after_position))) => {
                let arc = TimedArc {
                    start: TimedPosition {
                        time: before.tpv.time().utc(),
                        position: before_position.coordinates(),
                    },
                    end: TimedPosition {
                        time: after.tpv.time().utc(),
                        position: after_position.coordinates(),
                    },
                };
                arc.elapsed_share(point.tpv.time().utc())
                    .map(|share| arc.position_at_share(rule.share_along_the_arc(share)))
            }
            (Some((_, position)), None) | (None, Some((_, position))) => {
                Some(position.coordinates())
            }
            (None, None) => None,
        };

        let (latitude, longitude) = match self {
            Self::Navigation => interpolated,
            // Any anchor places a fix out of range better than none does: it
            // has no recorded position to be left at.
            Self::CoordinateOutOfRange | Self::UnreportedPosition => interpolated
                .or_else(|| before.or(after).map(|(_, position)| position.coordinates())),
        }?;
        Some(ResolvedPosition::interpolated(latitude, longitude))
    }
}

/// Places every fix of `kind` at the position its anchors give it, writing it
/// into `placements`. What the receiver recorded stays on [`NavPoint::tpv`],
/// and the placed position is what the renderers draw.
///
/// Running this again over the same placements repeats the same placement:
/// both the targets and the anchors are read off the recorded coordinates.
/// Runs in O(n) over the points.
fn place_fixes(
    points: &[NavPoint],
    placements: &mut FixPlacements,
    kind: PlacementPass,
    rule: FixPlacementRule,
) {
    if !points.iter().any(|point| kind.is_target(point, rule)) {
        return;
    }
    let anchors = nearest_anchors(points, |point| kind.is_anchor(point, rule));

    let placed: Vec<(usize, ResolvedPosition)> = points
        .iter()
        .enumerate()
        .zip(&anchors)
        .filter(|((_, point), _)| kind.is_target(point, rule))
        .filter_map(|((index, point), anchors)| {
            Some((
                index,
                kind.placement(points, placements, point, *anchors, rule)?,
            ))
        })
        .collect();

    for (index, position) in placed {
        if let Some(placement) = placements.get_mut(index) {
            *placement = Some(position);
        }
    }
}

/// For each point, the nearest anchor before it and the nearest one after it.
fn nearest_anchors(
    points: &[NavPoint],
    is_anchor: impl Fn(&NavPoint) -> bool,
) -> Vec<(Option<usize>, Option<usize>)> {
    let mut preceding: Vec<Option<usize>> = Vec::with_capacity(points.len());
    let mut latest: Option<usize> = None;
    for (index, point) in points.iter().enumerate() {
        preceding.push(latest);
        if is_anchor(point) {
            latest = Some(index);
        }
    }

    let mut following: Vec<Option<usize>> = Vec::with_capacity(points.len());
    let mut earliest: Option<usize> = None;
    for (index, point) in points.iter().enumerate().rev() {
        following.push(earliest);
        if is_anchor(point) {
            earliest = Some(index);
        }
    }
    following.reverse();

    preceding.into_iter().zip(following).collect()
}

/// Writes onto each event marker of `tracks` where the map draws it, which is
/// where the builder drew the fixes its timestamp falls between.
///
/// Running this again over the same markers repeats the same placement: it
/// reads the recorded coordinates of every marker and every fix.
fn place_event_markers(tracks: &mut [LoadedTrack]) {
    for track in tracks {
        if track.event_markers.is_empty() {
            continue;
        }
        let fixes = track
            .placed_points()
            .map(placed_fixes_in_time_order)
            .unwrap_or_default();
        for marker in &mut track.event_markers {
            marker.resolved_position = position_between_placed_fixes(&fixes, marker.time.utc())
                .unwrap_or_else(|| ResolvedPosition::measured(marker.lat, marker.lon));
        }
    }
}

/// Every fix of `placed` with where the builder drew it, in ascending time
/// order. A track holds its fixes in recording order, which a backward time
/// step leaves out of time order.
fn placed_fixes_in_time_order(placed: PlacedPoints<'_>) -> Vec<(Timestamp, ResolvedPosition)> {
    let mut fixes: Vec<(Timestamp, ResolvedPosition)> = placed
        .iter()
        .map(|point| (point.fix.tpv.time().utc(), point.resolved()))
        .collect();
    fixes.sort_by_key(|&(time, _)| time);
    fixes
}

/// Where `time` falls along the drawn track: on the great circle between the
/// two fixes of `fixes` it lies between.
///
/// `None` leaves an event marker at the coordinates the recording holds for
/// it, which is where a marker between two measured fixes already sits: the
/// recorder interpolated it over those same two positions. A track with no
/// drawn fix returns `None` too.
fn position_between_placed_fixes(
    fixes: &[(Timestamp, ResolvedPosition)],
    time: Timestamp,
) -> Option<ResolvedPosition> {
    let index = fixes.partition_point(|&(fix_time, _)| fix_time <= time);
    let before = index.checked_sub(1).and_then(|i| fixes.get(i));
    let after = fixes.get(index);

    match (before, after) {
        (Some(&(before_time, before_position)), Some(&(after_time, after_position))) => {
            if matches!(before_position, ResolvedPosition::Measured(_))
                && matches!(after_position, ResolvedPosition::Measured(_))
            {
                return None;
            }
            let arc = TimedArc {
                start: TimedPosition {
                    time: before_time,
                    position: before_position.coordinates(),
                },
                end: TimedPosition {
                    time: after_time,
                    position: after_position.coordinates(),
                },
            };
            let (latitude, longitude) = arc.position_at_share(arc.elapsed_share(time)?);
            Some(ResolvedPosition::interpolated(latitude, longitude))
        }
        (Some(&(_, position)), None) | (None, Some(&(_, position))) => match position {
            ResolvedPosition::Measured(_) => None,
            ResolvedPosition::Interpolated(_) => Some(position),
        },
        (None, None) => None,
    }
}

/// Default elevation mask (degrees) for slip detection.  Mirrors the slip-rate
/// plot's default so a fresh config matches the plot out of the box.
pub const DEFAULT_SLIP_ELEVATION_MASK_DEG: f32 = 15.0;

/// Default SNR drop (dB-Hz) that counts as a slip.
pub const DEFAULT_SLIP_SNR_DROP_DB: f32 = 10.0;

/// Default deviation from a track's baseline clock offset, in seconds, above
/// which a sample counts as a clock offset excursion.  Re-exported from the
/// detector so the marker default and the plot default are one value.
pub const DEFAULT_CLOCK_EXCURSION_THRESHOLD_S: f32 = clock_offset::DEFAULT_EXCURSION_THRESHOLD_S;

/// Fewest with-system-timestamp samples a track needs before clock-outlier
/// detection runs.  Detection works on the step series (one shorter), and the
/// median/MAD must survive a single outlier step, so at least three steps - four
/// samples - are required. Below that, detection is skipped to avoid a spurious
/// marker from an unstable estimate.
const MIN_CLOCK_SAMPLES: usize = 4;

/// Scales the median absolute deviation to an estimate of the standard
/// deviation for normally-distributed data (the usual robust-statistics
/// constant, `1 / Φ⁻¹(3/4)`).
const MAD_TO_SIGMA: f64 = 1.4826;

/// Default sensitivity for the clock-discontinuity outlier test (robust σ from
/// the median step), used when no configuration overrides it.  Public so the
/// persisted settings default and this algorithm stay in sync from one source.
pub const DEFAULT_CLOCK_OUTLIER_SIGMAS: f64 = 5.0;

/// Floor on the robust spread of the step series, in milliseconds.  A healthy
/// clock has near-zero step-to-step change and thus a near-zero MAD. Without a
/// floor, ordinary sub-second jitter would register as an outlier.  This is a
/// noise gate, not the detection threshold - on a track with genuinely jittery
/// clock steps the MAD dominates and the bar rises with the data.
const MIN_CLOCK_SPREAD_MS: f64 = 200.0;

const REPEATED_EVENT_MARKER_STYLES: AlterationWording = AlterationWording {
    issue: "event marker variant path(s) with several styles",
    consequence: "Every marker on those paths is drawn with the last style the recording \
        holds for it: one style is kept per variant path.",
};

#[cfg(test)]
mod tests;
