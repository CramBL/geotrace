//! Whole-track sky trails: each satellite's path across the sky over a
//! track, extracted once from the recorded points for the trails window.
//!
//! Pure data, no rendering - the window projects and draws these, sharing
//! the same [`crate::projection`] the per-report plot uses.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use egui::Vec2;
use gt_types::satellites::{Constellation, Prn, SlipCause, Snr};
use gt_types::{
    GeneratedMarkerKind, GpsTime, GpsTimeRange, LoadedTrack, PointIdx, SatelliteMembership,
    SatelliteQueryScope, SatelliteReportMetadata,
};
use smallvec::SmallVec;
use strum::{EnumCount as _, IntoEnumIterator as _};

use crate::projection;

/// The report index and preceding report index for this constellation.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EpochIdx {
    index: usize,
    previous: Option<usize>,
}

impl EpochIdx {
    pub fn new(n: usize) -> Self {
        Self {
            index: n,
            previous: n.checked_sub(1),
        }
    }

    pub fn follows(self, earlier: Self) -> bool {
        self.previous == Some(earlier.index)
    }
}

/// One satellite's position at one report epoch, a vertex of a [`SkyTrail`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrailSample {
    pub time: GpsTime,
    /// The report this sample came from.
    pub epoch: EpochIdx,
    /// The track point this sample came from, so the scrubber can
    /// cross-highlight the map through the existing highlight channel.
    pub point_index: PointIdx,
    azimuth: f32,
    elevation: f32,
    unit_disc: Vec2,
    pub snr: Option<Snr>,
    pub membership: SatelliteMembership,
    pub usage_report_index: Option<usize>,
}

impl TrailSample {
    pub(crate) fn new(
        TrailSampleInit {
            time,
            epoch,
            point_index,
            azimuth,
            elevation,
            snr,
            membership,
            usage_report_index,
        }: TrailSampleInit,
    ) -> Self {
        Self {
            time,
            epoch,
            point_index,
            azimuth,
            elevation,
            unit_disc: projection::unit_disc_position(azimuth, elevation),
            snr,
            membership,
            usage_report_index,
        }
    }

    pub fn azimuth(&self) -> f32 {
        self.azimuth
    }

    pub fn elevation(&self) -> f32 {
        self.elevation
    }

    pub fn unit_disc(&self) -> Vec2 {
        self.unit_disc
    }

    pub fn in_fix(&self) -> bool {
        self.membership == SatelliteMembership::Used
    }
}

/// One satellite's path across the sky over a track: the polyline through
/// its azimuth/elevation at every report epoch where it had a sky position.
/// Epochs where the satellite lacked azimuth or elevation are simply gaps.
#[derive(Clone, Debug, PartialEq)]
pub struct SkyTrail {
    pub constellation: Constellation,
    pub prn: Prn,
    samples: Vec<TrailSample>,
    ever_in_fix: bool,
    has_used_or_unknown_membership: bool,
    is_time_monotonic: bool,
}

impl SkyTrail {
    pub(crate) fn new(constellation: Constellation, prn: Prn, samples: Vec<TrailSample>) -> Self {
        let mut ever_in_fix = false;
        let mut has_used_or_unknown_membership = false;
        let mut is_time_monotonic = true;
        let mut previous_time = None;
        for sample in &samples {
            ever_in_fix |= sample.in_fix();
            has_used_or_unknown_membership |= sample.membership != SatelliteMembership::Unused;
            if previous_time.is_some_and(|previous| sample.time < previous) {
                is_time_monotonic = false;
            }
            previous_time = Some(sample.time);
        }
        Self {
            constellation,
            prn,
            samples,
            ever_in_fix,
            has_used_or_unknown_membership,
            is_time_monotonic,
        }
    }

    pub fn samples(&self) -> &[TrailSample] {
        &self.samples
    }

    pub fn ever_in_fix(&self) -> bool {
        self.ever_in_fix
    }

    pub fn has_used_or_unknown_membership(&self) -> bool {
        self.has_used_or_unknown_membership
    }

    pub fn is_time_monotonic(&self) -> bool {
        self.is_time_monotonic
    }

    pub fn marker_at(&self, time: GpsTime) -> Option<TrailMarker<'_>> {
        if self.is_time_monotonic {
            self.marker_at_monotonic(time)
        } else {
            self.marker_at_linear(time)
        }
    }

    fn marker_at_monotonic(&self, time: GpsTime) -> Option<TrailMarker<'_>> {
        let index = self.samples.partition_point(|sample| sample.time < time);
        if let Some(sample) = self.samples.get(index)
            && sample.time == time
        {
            return Some(TrailMarker::exact(sample));
        }
        let earlier = self.samples.get(index.checked_sub(1)?)?;
        let later = self.samples.get(index)?;
        if !later.epoch.follows(earlier.epoch) {
            return None;
        }
        Some(TrailMarker::interpolated(
            SampleBracket { earlier, later },
            time,
        ))
    }

    fn marker_at_linear(&self, time: GpsTime) -> Option<TrailMarker<'_>> {
        if let Some(sample) = self.samples.iter().find(|sample| sample.time == time) {
            return Some(TrailMarker::exact(sample));
        }
        let [earlier, later] = self.samples.windows(2).find(
            |pair| matches!(pair, [a, b] if a.time < time && time < b.time && b.epoch.follows(a.epoch)),
        )? else {
            return None;
        };
        Some(TrailMarker::interpolated(
            SampleBracket { earlier, later },
            time,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrailMarker<'a> {
    /// Membership and time refer to this recorded sample, including during interpolation.
    pub sample: &'a TrailSample,
    azimuth: f32,
    elevation: f32,
    unit_disc: Option<Vec2>,
}

impl<'a> TrailMarker<'a> {
    fn exact(sample: &'a TrailSample) -> Self {
        Self {
            sample,
            azimuth: sample.azimuth(),
            elevation: sample.elevation(),
            unit_disc: Some(sample.unit_disc()),
        }
    }

    fn interpolated(SampleBracket { earlier, later }: SampleBracket<'a>, time: GpsTime) -> Self {
        let fraction = time.signed_duration_since(earlier.time).as_secs_f64()
            / later.time.signed_duration_since(earlier.time).as_secs_f64();
        Self {
            sample: earlier,
            azimuth: earlier.azimuth() + (later.azimuth() - earlier.azimuth()) * fraction as f32,
            elevation: earlier.elevation()
                + (later.elevation() - earlier.elevation()) * fraction as f32,
            unit_disc: None,
        }
    }

    pub fn azimuth(&self) -> f32 {
        self.azimuth
    }

    pub fn elevation(&self) -> f32 {
        self.elevation
    }

    pub fn unit_disc(&self) -> Vec2 {
        self.unit_disc
            .unwrap_or_else(|| projection::unit_disc_position(self.azimuth, self.elevation))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TrailMembershipFilter {
    pub show_not_in_fix: bool,
    pub in_fix_only: bool,
}

impl TrailMembershipFilter {
    pub fn allows(self, trail: &SkyTrail, marker: TrailMarker<'_>) -> bool {
        (self.show_not_in_fix || trail.has_used_or_unknown_membership())
            && (!self.in_fix_only || marker.sample.in_fix())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrailDisplayCount {
    pub constellation: Constellation,
    pub shown: usize,
    pub before_membership_filters: usize,
    /// Unavailable when any displayed satellite has unknown membership.
    pub used: Option<usize>,
}

/// One report epoch on the track's timeline - the scrubber walks these.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrailEpoch {
    pub time: GpsTime,
    pub point_index: PointIdx,
    pub observation_index: usize,
    pub metadata: SatelliteReportMetadata,
}

/// A cycle slip placed on the sky (lost lock, or a sharp SNR drop). Positioned
/// at its last-known sky position before the slip, the `from` side of the
/// detected transition. `from` is used for both causes: `to` is unavailable for
/// a lost-lock slip, and the from/to drift for an SNR drop is one report epoch,
/// negligible at plot scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlipMark {
    pub constellation: Constellation,
    pub prn: Prn,
    azimuth: f32,
    elevation: f32,
    unit_disc: Vec2,
    pub cause: SlipCause,
    trail_ever_in_fix: bool,
    trail_has_used_or_unknown_membership: bool,
}

impl SlipMark {
    pub(crate) fn new(
        SlipMarkInit {
            constellation,
            prn,
            azimuth,
            elevation,
            cause,
        }: SlipMarkInit,
        owner: Option<&SkyTrail>,
    ) -> Self {
        Self {
            constellation,
            prn,
            azimuth,
            elevation,
            unit_disc: projection::unit_disc_position(azimuth, elevation),
            cause,
            trail_ever_in_fix: owner.is_some_and(SkyTrail::ever_in_fix),
            trail_has_used_or_unknown_membership: owner
                .is_some_and(SkyTrail::has_used_or_unknown_membership),
        }
    }

    pub fn azimuth(&self) -> f32 {
        self.azimuth
    }

    pub fn elevation(&self) -> f32 {
        self.elevation
    }

    pub fn unit_disc(&self) -> Vec2 {
        self.unit_disc
    }

    pub fn trail_ever_in_fix(&self) -> bool {
        self.trail_ever_in_fix
    }

    pub fn trail_has_used_or_unknown_membership(&self) -> bool {
        self.trail_has_used_or_unknown_membership
    }
}

/// Every satellite's trail over a track, plus the report-epoch timeline and
/// overall time span the window needs to normalize the time-ramp and drive
/// the scrubber.
#[derive(Clone, Debug)]
pub struct SkyTrails {
    id: SkyTrailsId,
    trails: Vec<SkyTrail>,
    epochs: Vec<TrailEpoch>,
    epochs_time_monotonic: bool,
    time_range: Option<GpsTimeRange>,
    slips: Vec<SlipMark>,
}

impl SkyTrails {
    pub(crate) fn new(
        trails: Vec<SkyTrail>,
        epochs: Vec<TrailEpoch>,
        time_range: Option<GpsTimeRange>,
        slips: Vec<SlipMark>,
    ) -> Self {
        let epochs_time_monotonic = epochs
            .windows(2)
            .all(|pair| matches!(pair, [a, b] if a.time <= b.time));
        Self {
            id: SkyTrailsId::next(),
            trails,
            epochs,
            epochs_time_monotonic,
            time_range,
            slips,
        }
    }

    pub fn trails(&self) -> &[SkyTrail] {
        &self.trails
    }

    pub fn epochs(&self) -> &[TrailEpoch] {
        &self.epochs
    }

    pub fn time_range(&self) -> Option<GpsTimeRange> {
        self.time_range
    }

    pub fn slips(&self) -> &[SlipMark] {
        &self.slips
    }

    /// The distinct constellations present, in `Constellation` order. Relies
    /// on `trails` being sorted by constellation (as [`extract_trails`]
    /// produces).
    pub fn constellations(&self) -> impl Iterator<Item = Constellation> + '_ {
        let mut last = None;
        self.trails.iter().filter_map(move |trail| {
            let constellation = trail.constellation;
            if last == Some(constellation) {
                return None;
            }
            last = Some(constellation);
            Some(constellation)
        })
    }

    pub fn display_counts_at(
        &self,
        time: GpsTime,
        filter: TrailMembershipFilter,
    ) -> SmallVec<[TrailDisplayCount; Constellation::COUNT]> {
        let mut counts: SmallVec<[TrailDisplayCount; Constellation::COUNT]> = SmallVec::new();
        for trail in &self.trails {
            let count = match counts.last_mut() {
                Some(last) if last.constellation == trail.constellation => last,
                _ => {
                    counts.push(TrailDisplayCount {
                        constellation: trail.constellation,
                        shown: 0,
                        before_membership_filters: 0,
                        used: Some(0),
                    });
                    let Some(last) = counts.last_mut() else {
                        continue;
                    };
                    last
                }
            };
            let Some(marker) = trail.marker_at(time) else {
                continue;
            };
            count.before_membership_filters += 1;
            if filter.allows(trail, marker) {
                count.shown += 1;
                count.used = count
                    .used
                    .filter(|_| marker.sample.membership != SatelliteMembership::Unknown)
                    .map(|used| used + usize::from(marker.sample.in_fix()));
            }
        }
        counts
    }

    pub fn floor_epoch(&self, time: GpsTime) -> Option<&TrailEpoch> {
        if self.epochs_time_monotonic {
            let index = self.epochs.partition_point(|epoch| epoch.time <= time);
            self.epochs.get(index.checked_sub(1)?)
        } else {
            self.epochs
                .iter()
                .filter(|epoch| epoch.time <= time)
                .max_by_key(|epoch| epoch.time)
        }
    }

    pub(crate) fn id(&self) -> SkyTrailsId {
        self.id
    }
}

impl Default for SkyTrails {
    fn default() -> Self {
        Self {
            id: SkyTrailsId::next(),
            trails: Vec::new(),
            epochs: Vec::new(),
            epochs_time_monotonic: true,
            time_range: None,
            slips: Vec::new(),
        }
    }
}

impl PartialEq for SkyTrails {
    fn eq(&self, other: &Self) -> bool {
        self.trails == other.trails
            && self.epochs == other.epochs
            && self.time_range == other.time_range
            && self.slips == other.slips
    }
}

/// Extract every satellite's sky trail from a track.
pub fn extract_trails(track: &LoadedTrack) -> SkyTrails {
    let mut by_satellite: BTreeMap<(Constellation, Prn), Vec<TrailSample>> = BTreeMap::new();
    let mut epochs: Vec<TrailEpoch> = Vec::new();

    let mut previous_by_constellation = BTreeMap::new();
    let mut previous_time = None;
    let mut previous_fix_time = None;
    for (index, point) in track.points.iter().enumerate() {
        if previous_fix_time.is_some_and(|time| point.tpv.time() < time) {
            previous_by_constellation.clear();
            previous_time = None;
        }
        previous_fix_time = Some(point.tpv.time());
        for (observation_index, observation) in
            point.satellite_evidence.observations.iter().enumerate()
        {
            let time = observation.metadata.normalized_time;
            if previous_time.is_some_and(|previous| time < previous) {
                previous_by_constellation.clear();
            }
            previous_time = Some(time);
            let point_index = PointIdx::new(index);
            let epoch_index = epochs.len();
            epochs.push(TrailEpoch {
                time,
                point_index,
                observation_index,
                metadata: observation.metadata,
            });
            for satellite in &observation.satellites {
                let (Some(azimuth), Some(elevation)) = (
                    satellite.measurements.azimuth,
                    satellite.measurements.elevation,
                ) else {
                    continue;
                };
                let resolved = point.resolved_satellite_membership(satellite.identity);
                let constellation = satellite.identity.constellation;
                let epoch = EpochIdx {
                    index: epoch_index,
                    previous: previous_by_constellation.get(&constellation).copied(),
                };
                by_satellite
                    .entry((constellation, satellite.identity.prn))
                    .or_default()
                    .push(TrailSample::new(TrailSampleInit {
                        time,
                        epoch,
                        point_index,
                        azimuth,
                        elevation,
                        snr: satellite.measurements.snr,
                        membership: resolved.membership,
                        usage_report_index: resolved.usage_report_index,
                    }));
            }
            for constellation in Constellation::iter().filter(|constellation| {
                observation
                    .metadata
                    .scope
                    .covers(SatelliteQueryScope::Constellation(*constellation))
            }) {
                previous_by_constellation.insert(constellation, epoch_index);
            }
        }
    }

    let time_range = epochs
        .iter()
        .map(|epoch| epoch.time)
        .min()
        .zip(epochs.iter().map(|epoch| epoch.time).max())
        .map(|(first, last)| GpsTimeRange::new(first, last));
    let trails: Vec<SkyTrail> = by_satellite
        .into_iter()
        .map(|((constellation, prn), samples)| SkyTrail::new(constellation, prn, samples))
        .collect();
    let slips = extract_slips(track, &trails);

    SkyTrails::new(trails, epochs, time_range, slips)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SkyTrailsId(u64);

impl SkyTrailsId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TrailSampleInit {
    pub time: GpsTime,
    pub epoch: EpochIdx,
    pub point_index: PointIdx,
    pub azimuth: f32,
    pub elevation: f32,
    pub snr: Option<Snr>,
    pub membership: SatelliteMembership,
    pub usage_report_index: Option<usize>,
}

#[derive(Clone, Copy)]
pub(crate) struct SlipMarkInit {
    pub constellation: Constellation,
    pub prn: Prn,
    pub azimuth: f32,
    pub elevation: f32,
    pub cause: SlipCause,
}

struct SampleBracket<'a> {
    earlier: &'a TrailSample,
    later: &'a TrailSample,
}

/// Collect the cycle-slip marks from a track's generated markers, each placed
/// at the slipped satellite's last-known sky position (the `from` side).
/// Slips whose `from` sample lacks an azimuth or elevation are skipped.
fn extract_slips(track: &LoadedTrack, trails: &[SkyTrail]) -> Vec<SlipMark> {
    track
        .generated_markers
        .iter()
        .filter_map(|marker| match &marker.kind {
            GeneratedMarkerKind::Slip(event) => Some(&event.slips),
            _ => None,
        })
        .flatten()
        .filter_map(|slip| {
            let owner = trails
                .binary_search_by_key(&(slip.constellation, slip.prn), |trail| {
                    (trail.constellation, trail.prn)
                })
                .ok()
                .and_then(|index| trails.get(index));
            Some(SlipMark::new(
                SlipMarkInit {
                    constellation: slip.constellation,
                    prn: slip.prn,
                    azimuth: slip.from.azimuth?,
                    elevation: slip.from.elevation?,
                    cause: slip.cause,
                },
                owner,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use gt_types::satellites::{Constellation, Prn, SatSample, Slip, SlipCause, SlipEvent, Snr};
    use gt_types::{
        GeneratedMarker, GeneratedMarkerKind, GpsTime, Latitude, Longitude, SatelliteCoverage,
        SatelliteMembership, SatelliteReportMetadata, SatelliteScope, mercator,
    };
    use jiff::SignedDuration;
    use rstest::rstest;

    use super::{
        EpochIdx, PointIdx, SkyTrail, SkyTrails, TrailEpoch, TrailMembershipFilter, TrailSample,
        TrailSampleInit,
    };
    use crate::projection;
    use crate::test_util::{self, Azimuth, Elevation};

    fn sample_at(
        secs: i64,
        epoch: EpochIdx,
        Azimuth(azimuth): Azimuth,
        Elevation(elevation): Elevation,
        membership: SatelliteMembership,
    ) -> TrailSample {
        TrailSample::new(TrailSampleInit {
            time: test_util::at(secs),
            epoch,
            point_index: PointIdx::new(0),
            azimuth,
            elevation,
            snr: Some(Snr::new(test_util::FIXTURE_SNR_DB)),
            membership,
            usage_report_index: None,
        })
    }

    fn trail_epoch(secs: i64, observation_index: usize) -> TrailEpoch {
        let time = test_util::at(secs);
        TrailEpoch {
            time,
            point_index: PointIdx::new(observation_index),
            observation_index,
            metadata: SatelliteReportMetadata {
                gps_time: Some(time),
                sys_time: None,
                normalized_time: time,
                input_order: observation_index as u64,
                scope: SatelliteScope::Global,
                coverage: SatelliteCoverage::Complete,
                reported_count: None,
            },
        }
    }

    #[test]
    fn display_counts_separate_used_and_shown_per_constellation() {
        let trails = super::extract_trails(&gt_test_utils::loaded_track_with_points(vec![
            test_util::nav_point_reporting(
                0,
                Some(vec![
                    test_util::sat(
                        Constellation::Gps,
                        5,
                        Some(Azimuth(40.0)),
                        Some(Elevation(45.0)),
                        true,
                    ),
                    test_util::sat(
                        Constellation::Gps,
                        12,
                        Some(Azimuth(120.0)),
                        Some(Elevation(30.0)),
                        false,
                    ),
                    test_util::sat(
                        Constellation::Galileo,
                        3,
                        Some(Azimuth(60.0)),
                        Some(Elevation(50.0)),
                        true,
                    ),
                ]),
            ),
        ]));

        let counts = trails.display_counts_at(
            trails.epochs[0].time,
            TrailMembershipFilter {
                show_not_in_fix: true,
                in_fix_only: false,
            },
        );
        let gps = counts
            .iter()
            .find(|c| c.constellation == Constellation::Gps)
            .expect("gps present");
        assert_eq!((gps.shown, gps.used), (2, Some(1)));
        let galileo = counts
            .iter()
            .find(|c| c.constellation == Constellation::Galileo)
            .expect("galileo present");
        assert_eq!((galileo.shown, galileo.used), (1, Some(1)));

        assert_eq!(gps.before_membership_filters, 2);

        let in_fix_only = trails.display_counts_at(
            trails.epochs[0].time,
            TrailMembershipFilter {
                show_not_in_fix: false,
                in_fix_only: false,
            },
        );
        let gps = in_fix_only
            .iter()
            .find(|c| c.constellation == Constellation::Gps)
            .expect("gps present");
        assert_eq!((gps.shown, gps.used), (1, Some(1)));
        assert_eq!(gps.before_membership_filters, 2);
    }

    #[test]
    fn ever_in_fix_reflects_any_fix_over_the_track() {
        let trails = super::extract_trails(&gt_test_utils::loaded_track_with_points(vec![
            test_util::nav_point_reporting(
                0,
                Some(vec![test_util::sat(
                    Constellation::Gps,
                    5,
                    Some(Azimuth(40.0)),
                    Some(Elevation(45.0)),
                    false,
                )]),
            ),
            test_util::nav_point_reporting(
                1,
                Some(vec![test_util::sat(
                    Constellation::Gps,
                    5,
                    Some(Azimuth(50.0)),
                    Some(Elevation(40.0)),
                    true,
                )]),
            ),
        ]));
        assert!(trails.trails[0].ever_in_fix());

        let never = super::extract_trails(&gt_test_utils::loaded_track_with_points(vec![
            test_util::nav_point_reporting(
                0,
                Some(vec![test_util::sat(
                    Constellation::Gps,
                    5,
                    Some(Azimuth(40.0)),
                    Some(Elevation(45.0)),
                    false,
                )]),
            ),
        ]));
        assert!(!never.trails[0].ever_in_fix());
    }

    #[test]
    fn display_counts_include_interpolated_markers() {
        let trails = super::extract_trails(&gt_test_utils::loaded_track_with_points(vec![
            test_util::nav_point_reporting(
                0,
                Some(vec![test_util::sat(
                    Constellation::Gps,
                    5,
                    Some(Azimuth(40.0)),
                    Some(Elevation(45.0)),
                    true,
                )]),
            ),
            test_util::nav_point_reporting(
                2,
                Some(vec![test_util::sat(
                    Constellation::Gps,
                    5,
                    Some(Azimuth(50.0)),
                    Some(Elevation(40.0)),
                    true,
                )]),
            ),
        ]));
        let between = test_util::at(1);
        let counts = trails.display_counts_at(
            between,
            TrailMembershipFilter {
                show_not_in_fix: true,
                in_fix_only: false,
            },
        );
        assert!(counts.iter().all(|c| c.shown == 1 && c.used == Some(1)));
    }

    #[test]
    fn slips_are_placed_at_their_from_position() {
        let placeable = Slip {
            constellation: Constellation::Gps,
            prn: Prn::new(5),
            cause: SlipCause::LostLock,
            from: SatSample {
                elevation: Some(30.0),
                azimuth: Some(120.0),
                snr: Some(Snr::new(38.0)),
            },
            to: None,
        };
        // A second slip whose `from` lacks a sky position: skipped.
        let unplaceable = Slip {
            cause: SlipCause::SnrDrop,
            from: SatSample {
                elevation: None,
                azimuth: Some(90.0),
                snr: None,
            },
            to: None,
            ..placeable
        };
        let lat = Latitude::new(55.0);
        let lon = Longitude::new(12.0);
        let mut track =
            gt_test_utils::loaded_track_with_points(vec![test_util::nav_point_reporting(0, None)]);
        track.generated_markers = vec![GeneratedMarker {
            time: test_util::start(),
            kind: GeneratedMarkerKind::Slip(SlipEvent {
                slips: vec![placeable, unplaceable],
            }),
            lat,
            lon,
            merc: mercator::normalize(lat, lon),
        }];

        let slips = super::extract_trails(&track).slips;
        assert_eq!(slips.len(), 1);
        assert_eq!(slips[0].constellation, Constellation::Gps);
        assert_eq!(slips[0].azimuth(), 120.0);
        assert_eq!(slips[0].elevation(), 30.0);
        assert_eq!(
            slips[0].unit_disc(),
            projection::unit_disc_position(120.0, 30.0)
        );
        assert_eq!(slips[0].cause, SlipCause::LostLock);
        assert!(!slips[0].trail_ever_in_fix());
        assert!(!slips[0].trail_has_used_or_unknown_membership());
    }

    #[test]
    fn extracted_slips_precompute_owner_membership_flags() {
        let lat = Latitude::new(55.0);
        let lon = Longitude::new(12.0);
        let mut track =
            gt_test_utils::loaded_track_with_points(vec![test_util::nav_point_reporting(
                0,
                Some(vec![
                    test_util::sat(
                        Constellation::Gps,
                        5,
                        Some(Azimuth(40.0)),
                        Some(Elevation(45.0)),
                        true,
                    ),
                    test_util::sat(
                        Constellation::Gps,
                        12,
                        Some(Azimuth(120.0)),
                        Some(Elevation(30.0)),
                        false,
                    ),
                ]),
            )]);
        let slip_for = |prn| Slip {
            constellation: Constellation::Gps,
            prn: Prn::new(prn),
            cause: SlipCause::LostLock,
            from: SatSample {
                elevation: Some(30.0),
                azimuth: Some(120.0),
                snr: Some(Snr::new(38.0)),
            },
            to: None,
        };
        track.generated_markers = vec![GeneratedMarker {
            time: test_util::start(),
            kind: GeneratedMarkerKind::Slip(SlipEvent {
                slips: vec![slip_for(5), slip_for(12), slip_for(99)],
            }),
            lat,
            lon,
            merc: mercator::normalize(lat, lon),
        }];

        let slips = super::extract_trails(&track).slips;
        assert_eq!(slips.len(), 3);
        assert!(
            (
                slips[0].trail_ever_in_fix(),
                slips[0].trail_has_used_or_unknown_membership()
            ) == (true, true)
        );
        assert!(
            (
                slips[1].trail_ever_in_fix(),
                slips[1].trail_has_used_or_unknown_membership()
            ) == (false, false)
        );
        assert!(
            (
                slips[2].trail_ever_in_fix(),
                slips[2].trail_has_used_or_unknown_membership()
            ) == (false, false)
        );
    }

    #[test]
    fn groups_by_satellite_sorted_with_gaps() {
        // Reports at t0 and t2 (t1 has none). GPS G05 has a sky position at
        // both. Galileo E03 has one only at t0, so its trail has one sample.
        let track = gt_test_utils::loaded_track_with_points(vec![
            test_util::nav_point_reporting(
                0,
                Some(vec![
                    test_util::sat(
                        Constellation::Gps,
                        5,
                        Some(Azimuth(45.0)),
                        Some(Elevation(60.0)),
                        true,
                    ),
                    test_util::sat(
                        Constellation::Galileo,
                        3,
                        Some(Azimuth(80.0)),
                        Some(Elevation(40.0)),
                        true,
                    ),
                ]),
            ),
            test_util::nav_point_reporting(1, None),
            test_util::nav_point_reporting(
                2,
                Some(vec![test_util::sat(
                    Constellation::Gps,
                    5,
                    Some(Azimuth(50.0)),
                    Some(Elevation(58.0)),
                    true,
                )]),
            ),
        ]);

        let trails = super::extract_trails(&track);

        // Two report epochs, at points 0 and 2.
        assert_eq!(trails.epochs.len(), 2);
        assert_eq!(trails.epochs[0].point_index, PointIdx::new(0));
        assert_eq!(trails.epochs[1].point_index, PointIdx::new(2));
        assert_eq!(
            trails.time_range,
            Some(gt_types::GpsTimeRange::new(
                trails.epochs[0].time,
                trails.epochs[1].time
            ))
        );

        // Sorted by constellation: GPS before Galileo.
        assert_eq!(trails.trails.len(), 2);
        let gps = &trails.trails[0];
        assert_eq!(gps.constellation, Constellation::Gps);
        assert_eq!(gps.prn.value(), 5);
        assert_eq!(gps.samples.len(), 2);
        assert!(gps.samples[0].time < gps.samples[1].time);
        assert_eq!(gps.samples[1].point_index, PointIdx::new(2));

        let galileo = &trails.trails[1];
        assert_eq!(galileo.constellation, Constellation::Galileo);
        assert_eq!(galileo.samples.len(), 1);
    }

    #[test]
    fn a_sample_carries_the_satellites_values() {
        let track = gt_test_utils::loaded_track_with_points(vec![test_util::nav_point_reporting(
            0,
            Some(vec![test_util::sat(
                Constellation::Gps,
                5,
                Some(Azimuth(45.0)),
                Some(Elevation(60.0)),
                true,
            )]),
        )]);
        let sample = super::extract_trails(&track).trails[0].samples[0];
        assert_eq!(sample.point_index, PointIdx::new(0));
        assert_eq!(sample.azimuth(), 45.0);
        assert_eq!(sample.elevation(), 60.0);
        assert_eq!(
            sample.unit_disc(),
            projection::unit_disc_position(45.0, 60.0)
        );
        assert_eq!(sample.snr.map(Snr::value), Some(40.0));
        assert!(sample.in_fix());
    }

    #[test]
    fn constellations_lists_each_present_one_once_in_order() {
        // Two GPS satellites and one Galileo, interleaved across epochs.
        // `constellations()` collapses to one entry each, GPS before Galileo.
        let track = gt_test_utils::loaded_track_with_points(vec![
            test_util::nav_point_reporting(
                0,
                Some(vec![
                    test_util::sat(
                        Constellation::Gps,
                        5,
                        Some(Azimuth(45.0)),
                        Some(Elevation(60.0)),
                        true,
                    ),
                    test_util::sat(
                        Constellation::Galileo,
                        3,
                        Some(Azimuth(80.0)),
                        Some(Elevation(40.0)),
                        true,
                    ),
                ]),
            ),
            test_util::nav_point_reporting(
                1,
                Some(vec![test_util::sat(
                    Constellation::Gps,
                    12,
                    Some(Azimuth(30.0)),
                    Some(Elevation(50.0)),
                    true,
                )]),
            ),
        ]);
        let present: Vec<_> = super::extract_trails(&track).constellations().collect();
        assert_eq!(present, vec![Constellation::Gps, Constellation::Galileo]);
    }

    #[test]
    fn same_prn_in_two_constellations_stays_separate() {
        // GPS and Galileo both have a PRN 5: the compound `(constellation, prn)`
        // key must keep them in distinct trails.
        let track = gt_test_utils::loaded_track_with_points(vec![test_util::nav_point_reporting(
            0,
            Some(vec![
                test_util::sat(
                    Constellation::Gps,
                    5,
                    Some(Azimuth(45.0)),
                    Some(Elevation(60.0)),
                    true,
                ),
                test_util::sat(
                    Constellation::Galileo,
                    5,
                    Some(Azimuth(80.0)),
                    Some(Elevation(40.0)),
                    true,
                ),
            ]),
        )]);
        let trails = super::extract_trails(&track);
        assert_eq!(trails.trails.len(), 2);
        assert_eq!(trails.trails[0].constellation, Constellation::Gps);
        assert_eq!(trails.trails[1].constellation, Constellation::Galileo);
        assert!(trails.trails.iter().all(|t| t.prn.value() == 5));
    }

    #[test]
    fn unplaceable_samples_are_skipped() {
        // Azimuth but no elevation -> not placeable -> no sample, no trail.
        let track = gt_test_utils::loaded_track_with_points(vec![test_util::nav_point_reporting(
            0,
            Some(vec![test_util::sat(
                Constellation::Gps,
                5,
                Some(Azimuth(45.0)),
                None,
                true,
            )]),
        )]);
        let trails = super::extract_trails(&track);
        assert!(trails.trails.is_empty());
        // The epoch still exists - the report was there, just unplaceable.
        assert_eq!(trails.epochs.len(), 1);
    }

    #[test]
    fn a_track_without_reports_has_no_trails() {
        let trails = super::extract_trails(&gt_test_utils::loaded_track_with_points(vec![
            test_util::nav_point_reporting(0, None),
            test_util::nav_point_reporting(1, None),
        ]));
        assert!(trails.trails.is_empty());
        assert!(trails.epochs.is_empty());
        assert_eq!(trails.time_range, None);
    }

    #[rstest]
    #[case::before_first(-1_000)]
    #[case::exact_first(0)]
    #[case::between_consecutive(1_000)]
    #[case::exact_duplicate_first_tie_break(2_000)]
    #[case::between_duplicate_and_following(3_000)]
    #[case::exact_before_gap(4_000)]
    #[case::inside_epoch_gap(5_000)]
    #[case::exact_after_gap(6_000)]
    #[case::between_final_pair(7_500)]
    #[case::exact_last(8_000)]
    #[case::after_last(10_000)]
    fn monotonic_marker_at_matches_linear_scan(#[case] offset_ms: i64) {
        let trail = SkyTrail::new(
            Constellation::Gps,
            Prn::new(5),
            vec![
                sample_at(
                    0,
                    EpochIdx::new(0),
                    Azimuth(10.0),
                    Elevation(20.0),
                    SatelliteMembership::Used,
                ),
                sample_at(
                    2,
                    EpochIdx::new(1),
                    Azimuth(30.0),
                    Elevation(40.0),
                    SatelliteMembership::Used,
                ),
                sample_at(
                    2,
                    EpochIdx::new(2),
                    Azimuth(35.0),
                    Elevation(45.0),
                    SatelliteMembership::Unused,
                ),
                sample_at(
                    4,
                    EpochIdx::new(3),
                    Azimuth(55.0),
                    Elevation(65.0),
                    SatelliteMembership::Used,
                ),
                // Skipped epoch 4 leaves a gap between t=4 and t=6.
                sample_at(
                    6,
                    EpochIdx::new(5),
                    Azimuth(75.0),
                    Elevation(55.0),
                    SatelliteMembership::Used,
                ),
                sample_at(
                    8,
                    EpochIdx::new(6),
                    Azimuth(95.0),
                    Elevation(35.0),
                    SatelliteMembership::Used,
                ),
            ],
        );
        assert!(trail.is_time_monotonic());

        let query = GpsTime::from_utc(test_util::start() + SignedDuration::from_millis(offset_ms));
        let expected = trail.marker_at_linear(query);
        let actual = trail.marker_at(query);
        assert_eq!(actual, expected);

        if offset_ms == 2_000 {
            let marker = actual.expect("exact match on duplicate timestamp");
            assert_eq!(marker.azimuth(), 30.0);
            assert_eq!(marker.sample.epoch, EpochIdx::new(1));
        }
        if offset_ms == 3_000 {
            let marker = actual.expect("interpolates after last duplicate");
            assert_eq!(marker.sample.epoch, EpochIdx::new(2));
            assert_eq!(marker.azimuth(), 45.0);
        }
        if offset_ms == 5_000 {
            assert_eq!(actual, None);
        }
    }

    #[test]
    fn non_monotonic_trail_falls_back_to_linear_scan() {
        let trail = SkyTrail::new(
            Constellation::Gps,
            Prn::new(5),
            vec![
                sample_at(
                    10,
                    EpochIdx::new(0),
                    Azimuth(40.0),
                    Elevation(60.0),
                    SatelliteMembership::Used,
                ),
                sample_at(
                    12,
                    EpochIdx::new(1),
                    Azimuth(60.0),
                    Elevation(40.0),
                    SatelliteMembership::Used,
                ),
                // Clock stepped back to t=4 while epochs continue.
                sample_at(
                    4,
                    EpochIdx::new(2),
                    Azimuth(80.0),
                    Elevation(30.0),
                    SatelliteMembership::Used,
                ),
                sample_at(
                    6,
                    EpochIdx::new(3),
                    Azimuth(100.0),
                    Elevation(50.0),
                    SatelliteMembership::Used,
                ),
            ],
        );
        assert!(!trail.is_time_monotonic());

        for secs in [3, 4, 5, 6, 8, 10, 11, 12, 14] {
            let query = test_util::at(secs);
            assert_eq!(trail.marker_at(query), trail.marker_at_linear(query));
        }
        let interpolated = trail.marker_at(test_util::at(5)).expect("interpolated");
        assert_eq!(
            (interpolated.azimuth(), interpolated.elevation()),
            (90.0, 40.0)
        );
        let exact = trail.marker_at(test_util::at(4)).expect("exact");
        assert_eq!(exact.azimuth(), 80.0);
    }

    #[test]
    fn empty_and_single_sample_trails_stay_monotonic() {
        let empty = SkyTrail::new(Constellation::Gps, Prn::new(1), Vec::new());
        assert!(empty.is_time_monotonic());
        assert_eq!(empty.marker_at(test_util::at(0)), None);

        let single = SkyTrail::new(
            Constellation::Gps,
            Prn::new(1),
            vec![sample_at(
                5,
                EpochIdx::new(0),
                Azimuth(45.0),
                Elevation(60.0),
                SatelliteMembership::Used,
            )],
        );
        assert!(single.is_time_monotonic());
        assert_eq!(single.marker_at(test_util::at(4)), None);
        assert_eq!(
            single.marker_at(test_util::at(5)).map(|m| m.azimuth()),
            Some(45.0)
        );
        assert_eq!(single.marker_at(test_util::at(6)), None);
    }

    #[test]
    fn floor_epoch_handles_monotonic_duplicates_and_non_monotonic_epochs() {
        let monotonic = SkyTrails::new(
            Vec::new(),
            vec![
                trail_epoch(0, 0),
                trail_epoch(2, 1),
                trail_epoch(2, 2),
                trail_epoch(5, 3),
            ],
            None,
            Vec::new(),
        );
        assert_eq!(monotonic.floor_epoch(test_util::at(-1)), None);
        assert_eq!(
            monotonic
                .floor_epoch(test_util::at(0))
                .map(|epoch| epoch.observation_index),
            Some(0)
        );
        assert_eq!(
            monotonic
                .floor_epoch(test_util::at(2))
                .map(|epoch| epoch.observation_index),
            Some(2)
        );
        assert_eq!(
            monotonic
                .floor_epoch(test_util::at(4))
                .map(|epoch| epoch.observation_index),
            Some(2)
        );
        assert_eq!(
            monotonic
                .floor_epoch(test_util::at(10))
                .map(|epoch| epoch.observation_index),
            Some(3)
        );

        let non_monotonic = SkyTrails::new(
            Vec::new(),
            vec![trail_epoch(10, 0), trail_epoch(4, 1), trail_epoch(8, 2)],
            None,
            Vec::new(),
        );
        assert_eq!(
            non_monotonic
                .floor_epoch(test_util::at(6))
                .map(|epoch| epoch.observation_index),
            Some(1)
        );
        assert_eq!(
            non_monotonic
                .floor_epoch(test_util::at(9))
                .map(|epoch| epoch.observation_index),
            Some(2)
        );
    }
}
