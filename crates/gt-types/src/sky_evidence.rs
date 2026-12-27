use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::time::Duration;

use jiff::SignedDuration;

use crate::satellites::{Constellation, Prn, SatSample, Satellite, Snr};
use crate::{
    GpsTime, LoadedTrack, NavPoint, NavigationEvidenceSource, PointIdx, ResolvedSatelliteCount,
    SKY_REPORT_MAX_AGE_SECS, SatelliteIdentity, SatelliteMembership, SatelliteObservationReport,
    SatelliteQueryScope, SatelliteReportMetadata, SatelliteUsageReport,
};

/// Monotonic fix-time ordering and maximum report-time offset from each fix,
/// bounding [`LoadedTrack::nearest_sky_evidence`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SkyEvidenceTimeBounds {
    max_report_ahead: Duration,
    max_report_behind: Duration,
}

impl SkyEvidenceTimeBounds {
    /// Returns `None` when any fix timestamp precedes the one before it.
    pub fn from_points(points: &[NavPoint]) -> Option<Self> {
        let mut previous_time: Option<GpsTime> = None;
        let mut max_report_ahead = Duration::ZERO;
        let mut max_report_behind = Duration::ZERO;
        for point in points {
            let fix_time = point.tpv.time();
            if previous_time.is_some_and(|previous| fix_time < previous) {
                return None;
            }
            previous_time = Some(fix_time);
            for report_time in point
                .satellite_evidence
                .observations
                .iter()
                .map(|report| report.metadata.normalized_time)
                .chain(
                    point
                        .satellite_evidence
                        .usage
                        .iter()
                        .map(|report| report.metadata.normalized_time),
                )
            {
                let offset = report_time - fix_time;
                if offset >= SignedDuration::ZERO {
                    max_report_ahead = max_report_ahead.max(offset.unsigned_abs());
                } else {
                    max_report_behind = max_report_behind.max(offset.unsigned_abs());
                }
            }
        }
        Some(Self {
            max_report_ahead,
            max_report_behind,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkyGeometry {
    Identities,
    Azimuth,
    Position,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkySatellite {
    pub identity: SatelliteIdentity,
    pub membership: SatelliteMembership,
    pub usage_report_index: Option<usize>,
    pub measurements: SatSample,
}

impl SkySatellite {
    pub fn from_legacy(satellite: &Satellite) -> Self {
        Self {
            identity: SatelliteIdentity {
                constellation: satellite.constellation(),
                prn: satellite.prn(),
            },
            membership: if satellite.in_fix() {
                SatelliteMembership::Used
            } else {
                SatelliteMembership::Unused
            },
            usage_report_index: None,
            measurements: SatSample::of(satellite),
        }
    }

    pub fn constellation(&self) -> Constellation {
        self.identity.constellation
    }

    pub fn prn(&self) -> Prn {
        self.identity.prn
    }

    pub fn in_fix(&self) -> bool {
        self.membership == SatelliteMembership::Used
    }

    pub fn elevation(&self) -> Option<f32> {
        self.measurements.elevation
    }

    pub fn azimuth(&self) -> Option<f32> {
        self.measurements.azimuth
    }

    pub fn snr(&self) -> Option<Snr> {
        self.measurements.snr
    }

    pub fn sky_position(&self) -> Option<(f32, f32)> {
        Some((self.azimuth()?, self.elevation()?))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SkyEvidence<'a> {
    pub point: &'a NavPoint,
    pub usage_context: Option<(usize, &'a SatelliteUsageReport)>,
    pub used_count: Option<ResolvedSatelliteCount>,
    pub seen_count: Option<ResolvedSatelliteCount>,
    pub observation: Option<(usize, &'a SatelliteObservationReport)>,
}

#[derive(Clone, Copy, Debug)]
pub struct NearbySkyEvidence<'a> {
    pub point_index: PointIdx,
    pub evidence: SkyEvidence<'a>,
    pub age: SignedDuration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SkyCounts {
    pub used: Option<u32>,
    pub seen: Option<u32>,
}

impl<'a> SkyEvidence<'a> {
    fn for_point(
        point: &'a NavPoint,
        observation: Option<(usize, &'a SatelliteObservationReport)>,
        usage_context: Option<(usize, &'a SatelliteUsageReport)>,
    ) -> Self {
        Self {
            point,
            observation,
            usage_context,
            used_count: point.resolved_used_count(SatelliteQueryScope::Global),
            seen_count: point.resolved_seen_count(SatelliteQueryScope::Global),
        }
    }

    pub fn observed_satellites_into(&self, out: &mut Vec<SkySatellite>) {
        out.clear();
        out.extend(
            self.observation
                .into_iter()
                .flat_map(|(_, report)| &report.satellites)
                .map(|satellite| {
                    let resolved = self.point.resolved_satellite_membership(satellite.identity);
                    SkySatellite {
                        identity: satellite.identity,
                        membership: resolved.membership,
                        usage_report_index: resolved.usage_report_index,
                        measurements: satellite.measurements,
                    }
                }),
        );
        out.sort_by_key(|satellite| (satellite.identity.constellation, satellite.identity.prn));
    }

    pub fn satellites(&self) -> Vec<SkySatellite> {
        let mut satellites = Vec::new();
        self.observed_satellites_into(&mut satellites);
        let observed_count = satellites.len();
        for satellite in self
            .point
            .satellite_evidence
            .usage
            .iter()
            .flat_map(|report| &report.satellites)
        {
            if satellites
                .iter()
                .any(|row| row.identity == satellite.identity)
            {
                continue;
            }
            let resolved = self.point.resolved_satellite_membership(satellite.identity);
            satellites.push(SkySatellite {
                identity: satellite.identity,
                membership: resolved.membership,
                usage_report_index: resolved.usage_report_index,
                measurements: SatSample {
                    elevation: None,
                    azimuth: None,
                    snr: None,
                },
            });
        }
        if satellites.len() != observed_count {
            satellites.sort_by_key(|satellite| {
                (satellite.identity.constellation, satellite.identity.prn)
            });
        }
        satellites
    }

    pub fn usage_reports(&self) -> Vec<(usize, &'a SatelliteUsageReport)> {
        let mut indices: BTreeSet<_> = self
            .satellites()
            .iter()
            .filter_map(|satellite| satellite.usage_report_index)
            .collect();
        if let Some((index, _)) = self.usage_context {
            indices.insert(index);
        }
        if let Some(count) = self.used_count {
            match count.evidence {
                NavigationEvidenceSource::UsageAggregate(index)
                | NavigationEvidenceSource::UsageList(index) => {
                    indices.insert(index);
                }
                _ => {}
            }
        }
        indices
            .into_iter()
            .filter_map(|index| {
                self.point
                    .satellite_evidence
                    .usage
                    .get(index)
                    .map(|report| (index, report))
            })
            .collect()
    }

    pub fn counts(&self) -> SkyCounts {
        SkyCounts {
            used: self.used_count.map(|count| count.count),
            seen: self.seen_count.map(|count| count.count),
        }
    }
}

impl SatelliteObservationReport {
    pub fn supports_sky_geometry(&self, geometry: SkyGeometry) -> bool {
        match geometry {
            SkyGeometry::Identities => true,
            SkyGeometry::Azimuth => self.has_azimuth(),
            SkyGeometry::Position => self.has_sky_position(),
        }
    }
}

impl NavPoint {
    pub fn sky_evidence(&self, geometry: SkyGeometry) -> Option<SkyEvidence<'_>> {
        let observation = self
            .satellite_evidence
            .select_observation_report(self.tpv.time(), |report| {
                report.supports_sky_geometry(geometry)
            });
        if observation.is_none()
            && (geometry != SkyGeometry::Identities || self.satellite_evidence.usage.is_empty())
        {
            return None;
        }
        let usage_context = if observation.is_none() {
            self.satellite_evidence
                .usage
                .iter()
                .enumerate()
                .min_by(|(_, left), (_, right)| {
                    left.metadata
                        .compare_for_fix(&right.metadata, self.tpv.time())
                })
        } else {
            None
        };
        Some(SkyEvidence::for_point(self, observation, usage_context))
    }

    pub fn supports_sky_geometry(&self, geometry: SkyGeometry) -> bool {
        (geometry == SkyGeometry::Identities && !self.satellite_evidence.usage.is_empty())
            || self
                .satellite_evidence
                .observations
                .iter()
                .any(|report| report.supports_sky_geometry(geometry))
    }
}

impl LoadedTrack {
    pub fn nearest_sky_evidence(
        &self,
        point_index: PointIdx,
        geometry: SkyGeometry,
    ) -> Option<NearbySkyEvidence<'_>> {
        let origin_index = point_index.as_usize();
        let origin = self.points.get(origin_index)?;
        let fix_time = origin.tpv.time();
        let max_age = SignedDuration::from_secs(SKY_REPORT_MAX_AGE_SECS).unsigned_abs();
        let mut search = NearestSkySearch {
            fix_time,
            geometry,
            max_age,
            best: None,
        };

        match self.metadata.sky_evidence_bounds {
            Some(bounds) => self.search_monotonic_sky_evidence(&mut search, origin_index, bounds),
            None => {
                for (index, point) in self.points.iter().enumerate() {
                    search.consider_point(index, point);
                }
            }
        }

        search.best.map(|candidate| candidate.into_nearby(fix_time))
    }

    fn search_monotonic_sky_evidence<'a>(
        &'a self,
        search: &mut NearestSkySearch<'a>,
        origin_index: usize,
        bounds: SkyEvidenceTimeBounds,
    ) {
        if let Some(origin) = self.points.get(origin_index) {
            search.consider_point(origin_index, origin);
        }
        let mut left = origin_index.checked_sub(1);
        let mut right = (origin_index + 1 < self.points.len()).then_some(origin_index + 1);
        loop {
            let distance_limit = search.distance_limit();
            let left_limit = distance_limit.saturating_add(bounds.max_report_ahead);
            let left_step = left.and_then(|index| {
                let point = self.points.get(index)?;
                let gap = (search.fix_time - point.tpv.time()).unsigned_abs();
                (gap <= left_limit).then_some((index, point, gap))
            });
            if left_step.is_none() {
                left = None;
            }

            let right_limit = distance_limit.saturating_add(bounds.max_report_behind);
            let right_step = right.and_then(|index| {
                let point = self.points.get(index)?;
                let gap = (point.tpv.time() - search.fix_time).unsigned_abs();
                (gap <= right_limit).then_some((index, point, gap))
            });
            if right_step.is_none() {
                right = None;
            }

            match (left_step, right_step) {
                (Some((index, point, left_gap)), Some((_, _, right_gap)))
                    if left_gap <= right_gap =>
                {
                    search.consider_point(index, point);
                    left = index.checked_sub(1);
                }
                (Some((index, point, _)), None) => {
                    search.consider_point(index, point);
                    left = index.checked_sub(1);
                }
                (_, Some((index, point, _))) => {
                    search.consider_point(index, point);
                    right = (index + 1 < self.points.len()).then_some(index + 1);
                }
                (None, None) => break,
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SkyReportRef<'a> {
    Observation(&'a SatelliteObservationReport),
    Usage(&'a SatelliteUsageReport),
}

impl SkyReportRef<'_> {
    fn tie_rank(self) -> u8 {
        match self {
            Self::Observation(_) => 0,
            Self::Usage(_) => 1,
        }
    }
}

#[derive(Clone, Copy)]
struct SkyCandidate<'a> {
    metadata: SatelliteReportMetadata,
    distance: Duration,
    point_index: PointIdx,
    point: &'a NavPoint,
    report_index: usize,
    report: SkyReportRef<'a>,
}

impl<'a> SkyCandidate<'a> {
    fn compare_for_fix(&self, other: &Self, fix_time: GpsTime) -> Ordering {
        self.metadata
            .compare_for_fix(&other.metadata, fix_time)
            .then_with(|| self.report.tie_rank().cmp(&other.report.tie_rank()))
            .then_with(|| self.point_index.cmp(&other.point_index))
            .then_with(|| self.report_index.cmp(&other.report_index))
    }

    fn into_nearby(self, fix_time: GpsTime) -> NearbySkyEvidence<'a> {
        let Self {
            metadata,
            distance: _,
            point_index,
            point,
            report_index,
            report,
        } = self;
        let (observation, usage) = match report {
            SkyReportRef::Observation(report) => (Some((report_index, report)), None),
            SkyReportRef::Usage(report) => (None, Some((report_index, report))),
        };
        NearbySkyEvidence {
            point_index,
            evidence: SkyEvidence::for_point(point, observation, usage),
            age: fix_time - metadata.normalized_time,
        }
    }
}

struct NearestSkySearch<'a> {
    fix_time: GpsTime,
    geometry: SkyGeometry,
    max_age: Duration,
    best: Option<SkyCandidate<'a>>,
}

impl<'a> NearestSkySearch<'a> {
    fn consider_point(&mut self, point_index: usize, point: &'a NavPoint) {
        let point_idx = PointIdx::new(point_index);
        for (report_index, report) in point.satellite_evidence.observations.iter().enumerate() {
            let distance = (self.fix_time - report.metadata.normalized_time).unsigned_abs();
            if distance > self.distance_limit() || !report.supports_sky_geometry(self.geometry) {
                continue;
            }
            self.consider_candidate(SkyCandidate {
                metadata: report.metadata,
                distance,
                point_index: point_idx,
                point,
                report_index,
                report: SkyReportRef::Observation(report),
            });
        }
        if self.geometry != SkyGeometry::Identities {
            return;
        }
        for (report_index, report) in point.satellite_evidence.usage.iter().enumerate() {
            let distance = (self.fix_time - report.metadata.normalized_time).unsigned_abs();
            if distance > self.distance_limit() {
                continue;
            }
            self.consider_candidate(SkyCandidate {
                metadata: report.metadata,
                distance,
                point_index: point_idx,
                point,
                report_index,
                report: SkyReportRef::Usage(report),
            });
        }
    }

    fn consider_candidate(&mut self, candidate: SkyCandidate<'a>) {
        if self
            .best
            .as_ref()
            .is_none_or(|current| candidate.compare_for_fix(current, self.fix_time).is_lt())
        {
            self.best = Some(candidate);
        }
    }

    fn distance_limit(&self) -> Duration {
        self.best
            .as_ref()
            .map_or(self.max_age, |candidate| candidate.distance)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use jiff::Timestamp;
    use proptest::collection;
    use proptest::prelude::*;

    use super::*;
    use crate::satellites::ConstellationSet;
    use crate::{
        Latitude, Longitude, SatelliteCoverage, SatelliteObservation, SatelliteScope,
        SatelliteUsage, TimePositionVelocity, TimeRange, TrackGeometry, TrackLod, TrackMetadata,
    };

    fn gps_at_ms(millis: i64) -> GpsTime {
        GpsTime::from_utc(Timestamp::UNIX_EPOCH + SignedDuration::from_millis(millis))
    }

    fn track_from_points(points: Vec<NavPoint>, with_bounds: bool) -> LoadedTrack {
        let sky_evidence_bounds = with_bounds
            .then(|| SkyEvidenceTimeBounds::from_points(&points))
            .flatten();
        LoadedTrack {
            metadata: TrackMetadata {
                index: 1,
                duration: SignedDuration::ZERO,
                time_range: TimeRange::new(Timestamp::UNIX_EPOCH, Timestamp::UNIX_EPOCH),
                has_custom_markers: false,
                tpv_count: points.len(),
                invalid_position_count: 0,
                satellite_report_count: points.len(),
                custom_marker_count: 0,
                generated_marker_count: 0,
                event_marker_count: 0,
                fix_stats: None,
                sky_evidence_bounds,
            },
            points: Arc::new(points),
            geometry: TrackGeometry::NoValidPosition,
            lod: TrackLod::default(),
            sat_label_anchors: Vec::new(),
            custom_markers: Vec::new(),
            generated_markers: Vec::new(),
            event_markers: Vec::new(),
            channels: Arc::new(Vec::new()),
        }
    }

    fn point_at_ms(millis: i64) -> NavPoint {
        NavPoint::new(
            TimePositionVelocity::builder()
                .time(gps_at_ms(millis))
                .lat(Latitude::new(55.0))
                .lon(Longitude::new(12.0))
                .build(),
            None,
        )
    }

    fn metadata_at(
        millis: i64,
        scope: SatelliteScope,
        input_order: u64,
    ) -> SatelliteReportMetadata {
        let time = gps_at_ms(millis);
        SatelliteReportMetadata {
            gps_time: Some(time),
            sys_time: None,
            normalized_time: time,
            input_order,
            scope,
            coverage: SatelliteCoverage::Complete,
            reported_count: None,
        }
    }

    fn observation_report(
        millis: i64,
        scope: SatelliteScope,
        input_order: u64,
        geometry: SkyGeometry,
    ) -> SatelliteObservationReport {
        let (elevation, azimuth) = match geometry {
            SkyGeometry::Identities => (None, None),
            SkyGeometry::Azimuth => (None, Some(90.0)),
            SkyGeometry::Position => (Some(45.0), Some(90.0)),
        };
        SatelliteObservationReport {
            metadata: metadata_at(millis, scope, input_order),
            satellites: vec![SatelliteObservation {
                identity: SatelliteIdentity {
                    constellation: Constellation::Gps,
                    prn: Prn::new(1),
                },
                measurements: SatSample {
                    elevation,
                    azimuth,
                    snr: None,
                },
            }],
        }
    }

    fn usage_report(millis: i64, scope: SatelliteScope, input_order: u64) -> SatelliteUsageReport {
        SatelliteUsageReport {
            metadata: metadata_at(millis, scope, input_order),
            satellites: vec![SatelliteUsage {
                identity: SatelliteIdentity {
                    constellation: Constellation::Gps,
                    prn: Prn::new(1),
                },
                membership: SatelliteMembership::Used,
            }],
        }
    }

    fn nearby_signature(
        found: Option<NearbySkyEvidence<'_>>,
    ) -> Option<(PointIdx, SignedDuration, Option<usize>, Option<usize>)> {
        found.map(|entry| {
            (
                entry.point_index,
                entry.age,
                entry.evidence.observation.map(|(index, _)| index),
                entry.evidence.usage_context.map(|(index, _)| index),
            )
        })
    }

    #[test]
    fn narrower_scope_on_neighbor_beats_global_at_equal_timestamp() {
        let mut first = point_at_ms(10_000);
        first
            .satellite_evidence
            .observations
            .push(observation_report(
                10_000,
                SatelliteScope::Constellations(ConstellationSet::single(Constellation::Gps)),
                5,
                SkyGeometry::Position,
            ));
        let mut second = point_at_ms(12_000);
        second
            .satellite_evidence
            .observations
            .push(observation_report(
                10_000,
                SatelliteScope::Global,
                0,
                SkyGeometry::Position,
            ));
        let bounded = track_from_points(vec![first.clone(), second.clone()], true);
        let unbounded = track_from_points(vec![first, second], false);

        assert!(bounded.metadata.sky_evidence_bounds.is_some());
        let expected = Some((
            PointIdx::new(0),
            SignedDuration::from_secs(2),
            Some(0),
            None,
        ));
        assert_eq!(
            nearby_signature(bounded.nearest_sky_evidence(PointIdx::new(1), SkyGeometry::Position)),
            expected
        );
        assert_eq!(
            nearby_signature(
                unbounded.nearest_sky_evidence(PointIdx::new(1), SkyGeometry::Position)
            ),
            expected
        );
    }

    #[test]
    fn position_geometry_skips_closer_usage_only_reports() {
        let mut first = point_at_ms(10_000);
        first
            .satellite_evidence
            .observations
            .push(observation_report(
                10_000,
                SatelliteScope::Global,
                0,
                SkyGeometry::Position,
            ));
        let mut second = point_at_ms(12_000);
        second
            .satellite_evidence
            .usage
            .push(usage_report(12_000, SatelliteScope::Global, 0));
        let track = track_from_points(vec![first, second], true);

        assert_eq!(
            nearby_signature(track.nearest_sky_evidence(PointIdx::new(1), SkyGeometry::Position)),
            Some((
                PointIdx::new(0),
                SignedDuration::from_secs(2),
                Some(0),
                None
            ))
        );
        assert_eq!(
            nearby_signature(track.nearest_sky_evidence(PointIdx::new(1), SkyGeometry::Identities)),
            Some((PointIdx::new(1), SignedDuration::ZERO, None, Some(0)))
        );
    }

    #[test]
    fn non_monotonic_track_falls_back_to_full_scan() {
        let first = point_at_ms(10_000);
        let second = point_at_ms(40_000);
        let mut third = point_at_ms(11_000);
        third
            .satellite_evidence
            .observations
            .push(observation_report(
                11_000,
                SatelliteScope::Global,
                0,
                SkyGeometry::Position,
            ));
        let points = vec![first, second, third];
        assert_eq!(SkyEvidenceTimeBounds::from_points(&points), None);

        let track = track_from_points(points, true);
        assert_eq!(
            nearby_signature(track.nearest_sky_evidence(PointIdx::new(0), SkyGeometry::Position)),
            Some((
                PointIdx::new(2),
                SignedDuration::from_secs(-1),
                Some(0),
                None
            ))
        );
    }

    fn arb_scope() -> impl Strategy<Value = SatelliteScope> {
        prop_oneof![
            Just(SatelliteScope::Global),
            Just(SatelliteScope::Constellations(ConstellationSet::single(
                Constellation::Gps
            ))),
            Just(SatelliteScope::Constellations(
                ConstellationSet::single(Constellation::Gps).with(Constellation::Galileo)
            )),
        ]
    }

    fn arb_geometry() -> impl Strategy<Value = SkyGeometry> {
        prop_oneof![
            Just(SkyGeometry::Identities),
            Just(SkyGeometry::Azimuth),
            Just(SkyGeometry::Position),
        ]
    }

    proptest! {
        #[test]
        fn bounded_monotonic_search_matches_full_scan(
            steps_ms in collection::vec(0i64..=3_000, 1..24),
            report_specs in collection::vec(
                (
                    any::<bool>(),
                    -4_000i64..=4_000,
                    arb_scope(),
                    0u64..=3,
                    arb_geometry(),
                ),
                0..24,
            ),
            geometry in arb_geometry(),
        ) {
            let mut fix_ms = 50_000i64;
            let mut points: Vec<NavPoint> = steps_ms
                .into_iter()
                .map(|step| {
                    fix_ms += step;
                    point_at_ms(fix_ms)
                })
                .collect();
            for (index, (is_usage, offset_ms, scope, input_order, report_geometry)) in
                report_specs.into_iter().enumerate()
            {
                let target = index % points.len();
                let Some(point) = points.get_mut(target) else {
                    continue;
                };
                let report_ms = point.tpv.time().utc().as_millisecond() + offset_ms;
                if is_usage {
                    point
                        .satellite_evidence
                        .usage
                        .push(usage_report(report_ms, scope, input_order));
                } else {
                    point.satellite_evidence.observations.push(observation_report(
                        report_ms,
                        scope,
                        input_order,
                        report_geometry,
                    ));
                }
            }

            let bounded = track_from_points(points.clone(), true);
            let unbounded = track_from_points(points, false);
            prop_assert!(bounded.metadata.sky_evidence_bounds.is_some());

            for index in 0..bounded.points.len() {
                let point_idx = PointIdx::new(index);
                prop_assert_eq!(
                    nearby_signature(bounded.nearest_sky_evidence(point_idx, geometry)),
                    nearby_signature(unbounded.nearest_sky_evidence(point_idx, geometry)),
                );
            }
        }
    }
}
