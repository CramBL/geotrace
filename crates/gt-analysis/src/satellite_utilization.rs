//! Satellite utilization rate: the share of in-view satellites (above an
//! elevation mask) that the receiver actually used in the fix, combined and per
//! constellation, plus the satellites it used *below* the mask (surfaced as
//! anomalies).

use std::cmp::Ordering;

use gt_types::nav_point::NavPoint;
use gt_types::satellites::{Constellation, ConstellationSet, PerConstellation, Prn, Satellites};
use gt_types::{
    SatelliteCoverage, SatelliteIdentity, SatelliteMembership, SatelliteObservationReport,
    SatelliteQueryScope, SatelliteReportMetadata, SatelliteUsageIndex, SatelliteUsageReport,
};

use crate::{DiagnosticRates, ObservationEpoch};

/// The masked "in view" baseline - denominator of the utilization rate.
///
/// Satellites with no reported elevation are excluded: their position above the
/// mask cannot be confirmed.  Pass `constellation = None` to count across every
/// constellation, or `Some(c)` to restrict to one.
pub fn in_view_above_mask(
    sats: &Satellites,
    constellation: Option<Constellation>,
    mask_deg: f32,
) -> usize {
    sats.satellites()
        .filter(|s| constellation.is_none_or(|c| s.constellation() == c))
        .filter(|s| s.elevation().is_some_and(|e| e >= mask_deg))
        .count()
}

/// In-fix satellites at or above the elevation mask - numerator of the
/// utilization rate.
///
/// Shares the mask predicate with [`in_view_above_mask`], so the result is
/// always a subset of that denominator: the rate stays within [0, 1] by
/// construction, without clamping.  A satellite used below the mask is excluded
/// here and surfaced via [`masked_out_in_fix`] instead.
pub fn in_fix_above_mask(
    sats: &Satellites,
    constellation: Option<Constellation>,
    mask_deg: f32,
) -> usize {
    sats.satellites()
        .filter(|s| constellation.is_none_or(|c| s.constellation() == c))
        .filter(|s| s.in_fix() && s.elevation().is_some_and(|e| e >= mask_deg))
        .count()
}

/// Satellites in the fix yet below the elevation mask - used by the receiver but
/// excluded from the utilization rate by the mask.
///
/// Surfaced as plot anomaly markers so this exclusion stays visible.  Satellites
/// without a reported elevation are not included (their elevation can be neither
/// shown nor compared against the mask).
pub fn masked_out_in_fix(sats: &Satellites, mask_deg: f32) -> impl Iterator<Item = MaskedSat> {
    sats.satellites().filter_map(move |s| {
        let elevation = s.elevation().filter(|&e| e < mask_deg)?;
        s.in_fix().then(|| MaskedSat {
            constellation: s.constellation(),
            prn: s.prn(),
            elevation,
        })
    })
}

/// A satellite that was used in the fix while sitting below the elevation mask.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskedSat {
    pub constellation: Constellation,
    pub prn: Prn,
    pub elevation: f32,
}

/// One epoch at which at least one [`MaskedSat`] was used in the fix.
#[derive(Debug, Clone, PartialEq)]
pub struct UtilAnomaly {
    /// Index of the epoch's nav point within the track.
    pub point_index: usize,
    /// Epoch, in Unix seconds (the marker's x-position).
    pub t: f64,
    /// All-constellations utilization-rate percentage at this epoch, used as the
    /// marker's y-position. An unavailable rate uses the 0% line.
    pub value: f64,
    /// The used sub-mask satellites, sorted by ascending elevation.
    pub masked: Vec<MaskedSat>,
}

/// Per-track utilization point series plus the masked-satellite anomalies, all
/// derived together from one pass over the track at a given elevation mask.
///
/// Each series is `[unix_seconds, percent]` points at the epochs that have a
/// satellite report and a non-empty masked baseline.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UtilPoints {
    pub all: Vec<[f64; 2]>,
    pub gps: Vec<[f64; 2]>,
    pub glonass: Vec<[f64; 2]>,
    pub galileo: Vec<[f64; 2]>,
    pub beidou: Vec<[f64; 2]>,
    pub navic: Vec<[f64; 2]>,
    pub qzss: Vec<[f64; 2]>,
    pub anomalies: Vec<UtilAnomaly>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UtilizationEpoch {
    pub source: ObservationEpoch,
    pub rates: DiagnosticRates,
    pub masked: Vec<MaskedSat>,
}

impl UtilizationEpoch {
    pub fn into_anomaly(self) -> Option<UtilAnomaly> {
        if self.masked.is_empty() {
            return None;
        }
        Some(UtilAnomaly {
            point_index: self.source.point_index,
            t: self
                .source
                .metadata
                .normalized_time
                .as_secs_f64_with_subseconds(),
            value: self.rates.all.unwrap_or(ANOMALY_FALLBACK_RATE),
            masked: self.masked,
        })
    }
}

pub fn utilization_epochs(points: &[NavPoint], mask_deg: f32) -> Vec<UtilizationEpoch> {
    let capacity = points
        .iter()
        .map(|point| point.satellite_evidence.observations.len())
        .sum();
    let mut out = Vec::with_capacity(capacity);
    let mut usage_scratch = UsageIndexScratch::default();

    for (point_index, point) in points.iter().enumerate() {
        if point.satellite_evidence.observations.is_empty() {
            continue;
        }
        usage_scratch.prepare(point);
        for (observation_index, observation) in
            point.satellite_evidence.observations.iter().enumerate()
        {
            let (rates, masked) = usage_scratch.evaluate_observation(observation, mask_deg);
            out.push(UtilizationEpoch {
                source: ObservationEpoch {
                    point_index,
                    observation_index,
                    metadata: observation.metadata,
                },
                rates,
                masked,
            });
        }
    }

    out
}

/// Per-point utilization rates (percent), aligned with `points` by index.
///
/// Missing evidence and an empty above-mask baseline produce `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UtilPerPoint {
    pub all: Vec<Option<f64>>,
    pub gps: Vec<Option<f64>>,
    pub glonass: Vec<Option<f64>>,
    pub galileo: Vec<Option<f64>>,
    pub beidou: Vec<Option<f64>>,
    pub navic: Vec<Option<f64>>,
    pub qzss: Vec<Option<f64>>,
}

/// Select eligible attached evidence for each point and requested scope.
pub fn util_per_point(points: &[NavPoint], mask_deg: f32) -> UtilPerPoint {
    let mut out = UtilPerPoint {
        all: Vec::with_capacity(points.len()),
        gps: Vec::with_capacity(points.len()),
        glonass: Vec::with_capacity(points.len()),
        galileo: Vec::with_capacity(points.len()),
        beidou: Vec::with_capacity(points.len()),
        navic: Vec::with_capacity(points.len()),
        qzss: Vec::with_capacity(points.len()),
    };
    let mut usage_scratch = UsageIndexScratch::default();
    let mut observation_order = Vec::new();
    for point in points {
        let rates = usage_scratch.point_rates(point, mask_deg, &mut observation_order);
        out.all.push(rates.all);
        out.gps
            .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Gps)));
        out.glonass
            .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Glonass)));
        out.galileo
            .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Galileo)));
        out.beidou
            .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Beidou)));
        out.navic
            .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Navic)));
        out.qzss
            .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Qzss)));
    }
    out
}

/// Compute the utilization-rate series and masked-satellite anomalies for one
/// track's `points` at elevation mask `mask_deg`.
pub fn compute_util(points: &[NavPoint], mask_deg: f32) -> UtilPoints {
    let mut out = UtilPoints::default();

    for epoch in utilization_epochs(points, mask_deg) {
        let t = epoch
            .source
            .metadata
            .normalized_time
            .as_secs_f64_with_subseconds();
        let rates = &epoch.rates;
        for (series, rate) in [
            (&mut out.all, rates.all),
            (
                &mut out.gps,
                rates.get(SatelliteQueryScope::Constellation(Constellation::Gps)),
            ),
            (
                &mut out.glonass,
                rates.get(SatelliteQueryScope::Constellation(Constellation::Glonass)),
            ),
            (
                &mut out.galileo,
                rates.get(SatelliteQueryScope::Constellation(Constellation::Galileo)),
            ),
            (
                &mut out.beidou,
                rates.get(SatelliteQueryScope::Constellation(Constellation::Beidou)),
            ),
            (
                &mut out.navic,
                rates.get(SatelliteQueryScope::Constellation(Constellation::Navic)),
            ),
            (
                &mut out.qzss,
                rates.get(SatelliteQueryScope::Constellation(Constellation::Qzss)),
            ),
        ] {
            if let Some(rate) = rate {
                series.push([t, rate]);
            }
        }
        if let Some(anomaly) = epoch.into_anomaly() {
            out.anomalies.push(anomaly);
        }
    }

    out
}

#[derive(Default)]
struct UsageIndexScratch {
    reports: Vec<SatelliteUsageIndex>,
    len: usize,
    order: Vec<usize>,
}

impl UsageIndexScratch {
    fn prepare(&mut self, point: &NavPoint) {
        let usage = &point.satellite_evidence.usage;
        self.len = usage.len();
        if self.len == 0 {
            return;
        }
        if let [single] = usage.as_slice() {
            self.set_slot(0, single);
            return;
        }
        self.order.clear();
        self.order.extend(0..usage.len());
        let fix_time = point.tpv.time();
        self.order
            .sort_by(|&left, &right| match (usage.get(left), usage.get(right)) {
                (Some(left), Some(right)) => {
                    left.metadata.compare_for_fix(&right.metadata, fix_time)
                }
                _ => Ordering::Equal,
            });
        for slot in 0..self.order.len() {
            if let Some(&report_index) = self.order.get(slot)
                && let Some(report) = usage.get(report_index)
            {
                self.set_slot(slot, report);
            }
        }
    }

    fn point_rates(
        &mut self,
        point: &NavPoint,
        mask_deg: f32,
        observation_order: &mut Vec<usize>,
    ) -> DiagnosticRates {
        let observations = &point.satellite_evidence.observations;
        if observations.is_empty() || point.satellite_evidence.usage.is_empty() {
            return DiagnosticRates::default();
        }
        self.prepare(point);
        if let [single] = observations.as_slice() {
            return self.evaluate_rates(single, mask_deg);
        }
        observation_order.clear();
        observation_order.extend(0..observations.len());
        let fix_time = point.tpv.time();
        observation_order.sort_by(|&left, &right| {
            match (observations.get(left), observations.get(right)) {
                (Some(left), Some(right)) => {
                    left.metadata.compare_for_fix(&right.metadata, fix_time)
                }
                _ => Ordering::Equal,
            }
        });

        let mut all = None;
        let mut constellations = PerConstellation::<Option<f64>>::default();
        let mut missing_constellations = ConstellationSet::all();
        for &obs_index in observation_order.iter() {
            if all.is_some() && missing_constellations.is_empty() {
                break;
            }
            let Some(observation) = observations.get(obs_index) else {
                continue;
            };
            let rates = self.evaluate_rates(observation, mask_deg);
            if all.is_none() {
                all = rates.all;
            }
            for (constellation, slot) in &mut constellations {
                if slot.is_some() {
                    continue;
                }
                if let Some(candidate) =
                    rates.get(SatelliteQueryScope::Constellation(constellation))
                {
                    *slot = Some(candidate);
                    missing_constellations.remove(constellation);
                }
            }
        }
        DiagnosticRates::from_parts(all, constellations)
    }

    fn set_slot(&mut self, slot: usize, report: &SatelliteUsageReport) {
        if let Some(existing) = self.reports.get_mut(slot) {
            existing.reset(report);
        } else {
            self.reports.push(SatelliteUsageIndex::from_report(report));
        }
    }

    fn evaluate_observation(
        &self,
        observation: &SatelliteObservationReport,
        mask_deg: f32,
    ) -> (DiagnosticRates, Vec<MaskedSat>) {
        self.evaluate(observation, mask_deg, MaskedCollection::Collect)
    }

    fn evaluate_rates(
        &self,
        observation: &SatelliteObservationReport,
        mask_deg: f32,
    ) -> DiagnosticRates {
        self.evaluate(observation, mask_deg, MaskedCollection::Skip)
            .0
    }

    fn evaluate(
        &self,
        observation: &SatelliteObservationReport,
        mask_deg: f32,
        masked_collection: MaskedCollection,
    ) -> (DiagnosticRates, Vec<MaskedSat>) {
        let active = self.active();
        let Some((first_usage, remaining_usage)) = active.split_first() else {
            return (DiagnosticRates::default(), Vec::new());
        };

        let mut obs_stats = PerConstellation::<ConstellationObservationStats>::default();
        let mut first_usage_stats = PerConstellation::<ConstellationUsageStats>::default();
        let mut masked = Vec::new();

        for satellite in &observation.satellites {
            let constellation = satellite.identity.constellation;
            let stats = obs_stats.get_mut(constellation);
            match satellite.measurements.elevation {
                None => {
                    stats.has_missing_elevation = true;
                }
                Some(elevation) if elevation >= mask_deg => {
                    stats.above_mask_count += 1;
                    let usage_stats = first_usage_stats.get_mut(constellation);
                    match first_usage.membership(satellite.identity) {
                        SatelliteMembership::Unknown => usage_stats.has_unknown_above_mask = true,
                        SatelliteMembership::Unused => {}
                        SatelliteMembership::Used => usage_stats.used_above_mask += 1,
                    }
                }
                Some(elevation) if elevation < mask_deg => {
                    if masked_collection == MaskedCollection::Collect
                        && self.reported_membership(satellite.identity) == SatelliteMembership::Used
                    {
                        masked.push(MaskedSat {
                            constellation,
                            prn: satellite.identity.prn,
                            elevation,
                        });
                    }
                }
                Some(_) => {}
            }
        }
        if masked.len() > 1 {
            masked.sort_by(|left, right| left.elevation.total_cmp(&right.elevation));
        }

        let total_above_mask: u32 = obs_stats
            .into_array()
            .iter()
            .map(|stats| stats.above_mask_count)
            .sum();
        let mut pending = PendingUtilizationRates::for_observation(
            observation.metadata,
            &obs_stats,
            total_above_mask,
        );
        pending.apply_usage_stats(&obs_stats, total_above_mask, &first_usage_stats);

        for usage in remaining_usage {
            if pending.is_resolved() {
                break;
            }
            let usage_stats = collect_usage_stats(observation, usage, mask_deg);
            pending.apply_usage_stats(&obs_stats, total_above_mask, &usage_stats);
        }

        (pending.into_rates(), masked)
    }

    fn active(&self) -> &[SatelliteUsageIndex] {
        self.reports.get(..self.len).unwrap_or_default()
    }

    fn reported_membership(&self, identity: SatelliteIdentity) -> SatelliteMembership {
        let scope = SatelliteQueryScope::Constellation(identity.constellation);
        self.active()
            .iter()
            .find(|usage| {
                usage.scope().covers(scope)
                    && (usage.coverage() == SatelliteCoverage::Complete
                        || usage.contains_identity(identity))
            })
            .map_or(SatelliteMembership::Unknown, |usage| {
                usage.membership(identity)
            })
    }
}

struct PendingUtilizationRates {
    all: Option<f64>,
    constellations: PerConstellation<Option<f64>>,
    unresolved_global: bool,
    unresolved_constellations: ConstellationSet,
}

impl PendingUtilizationRates {
    fn for_observation(
        metadata: SatelliteReportMetadata,
        obs_stats: &PerConstellation<ConstellationObservationStats>,
        total_above_mask: u32,
    ) -> Self {
        let any_missing_elevation = obs_stats
            .into_array()
            .iter()
            .any(|stats| stats.has_missing_elevation);
        let unresolved_global = metadata.complete_for(SatelliteQueryScope::Global)
            && !any_missing_elevation
            && total_above_mask > 0;
        let mut unresolved_constellations = ConstellationSet::empty();
        for (constellation, obs) in obs_stats {
            if metadata.complete_for(SatelliteQueryScope::Constellation(constellation))
                && !obs.has_missing_elevation
                && obs.above_mask_count > 0
            {
                unresolved_constellations.insert(constellation);
            }
        }
        Self {
            all: None,
            constellations: PerConstellation::default(),
            unresolved_global,
            unresolved_constellations,
        }
    }

    fn apply_usage_stats(
        &mut self,
        obs_stats: &PerConstellation<ConstellationObservationStats>,
        total_above_mask: u32,
        usage_stats: &PerConstellation<ConstellationUsageStats>,
    ) {
        if self.unresolved_global {
            let stats_array = usage_stats.into_array();
            if !stats_array.iter().any(|stats| stats.has_unknown_above_mask) {
                let total_used: u32 = stats_array.iter().map(|stats| stats.used_above_mask).sum();
                self.all = Some(
                    UtilizationRatio {
                        used: total_used,
                        observed: total_above_mask,
                    }
                    .percent(),
                );
                self.unresolved_global = false;
            }
        }
        if !self.unresolved_constellations.is_empty() {
            for (constellation, slot) in &mut self.constellations {
                if slot.is_some() || !self.unresolved_constellations.contains(constellation) {
                    continue;
                }
                let stats = usage_stats.get(constellation);
                if stats.has_unknown_above_mask {
                    continue;
                }
                self.unresolved_constellations.remove(constellation);
                *slot = Some(
                    UtilizationRatio {
                        used: stats.used_above_mask,
                        observed: obs_stats.get(constellation).above_mask_count,
                    }
                    .percent(),
                );
            }
        }
    }

    fn is_resolved(&self) -> bool {
        !self.unresolved_global && self.unresolved_constellations.is_empty()
    }

    fn into_rates(self) -> DiagnosticRates {
        DiagnosticRates::from_parts(self.all, self.constellations)
    }
}

fn collect_usage_stats(
    observation: &SatelliteObservationReport,
    usage: &SatelliteUsageIndex,
    mask_deg: f32,
) -> PerConstellation<ConstellationUsageStats> {
    let mut usage_stats = PerConstellation::<ConstellationUsageStats>::default();
    for satellite in &observation.satellites {
        if satellite
            .measurements
            .elevation
            .is_some_and(|elevation| elevation >= mask_deg)
        {
            let stats = usage_stats.get_mut(satellite.identity.constellation);
            match usage.membership(satellite.identity) {
                SatelliteMembership::Unknown => stats.has_unknown_above_mask = true,
                SatelliteMembership::Unused => {}
                SatelliteMembership::Used => stats.used_above_mask += 1,
            }
        }
    }
    usage_stats
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum MaskedCollection {
    Collect,
    Skip,
}

#[derive(Clone, Copy, Default)]
struct ConstellationObservationStats {
    above_mask_count: u32,
    has_missing_elevation: bool,
}

#[derive(Clone, Copy, Default)]
struct ConstellationUsageStats {
    used_above_mask: u32,
    has_unknown_above_mask: bool,
}

#[derive(Clone, Copy)]
struct UtilizationRatio {
    used: u32,
    observed: u32,
}

impl UtilizationRatio {
    fn percent(self) -> f64 {
        f64::from(self.used) / f64::from(self.observed) * PERCENT_PER_UNIT
    }
}

const PERCENT_PER_UNIT: f64 = 100.0;

/// Anomaly position when the utilization rate is unavailable.
const ANOMALY_FALLBACK_RATE: f64 = 0.0;

#[cfg(test)]
mod tests {
    use gt_types::coordinates::{Latitude, Longitude};
    use gt_types::fixtures;
    use gt_types::satellites::{Prn, SatSample, Satellite};
    use gt_types::{
        GpsTime, SatelliteEvidence, SatelliteObservation, SatelliteReportMetadata, SatelliteUsage,
        UtilizationEvidence,
    };
    use jiff::{SignedDuration, Timestamp};
    use proptest::collection;
    use proptest::prelude::*;

    use super::*;
    use crate::test_util;

    /// One satellite of `constellation` at `elevation_deg`, in the fix or only
    /// in view, with a throwaway PRN and no signal quality: every rule below
    /// reads the elevation and the fix flag alone.
    fn sat(constellation: Constellation, elevation_deg: Option<f32>, in_fix: bool) -> Satellite {
        fixtures::satellite(constellation, 1, elevation_deg, None, in_fix)
    }

    #[test]
    fn in_view_above_mask_excludes_sub_mask_and_unknown_elevation() {
        let r = test_util::report(vec![
            sat(Constellation::Gps, Some(20.0), false),
            sat(Constellation::Gps, Some(15.0), false), // exactly at the mask counts
            sat(Constellation::Gps, Some(5.0), false),  // below mask
            sat(Constellation::Gps, None, false),       // unknown elevation
        ]);
        assert_eq!(in_view_above_mask(&r, None, 15.0), 2);
        assert_eq!(in_view_above_mask(&r, Some(Constellation::Gps), 15.0), 2);
        assert_eq!(
            in_view_above_mask(&r, Some(Constellation::Galileo), 15.0),
            0
        );
        // A 0 deg mask still drops unknown-elevation satellites.
        assert_eq!(in_view_above_mask(&r, None, 0.0), 3);
    }

    #[test]
    fn in_fix_above_mask_excludes_used_sub_mask_and_unknown_elevation() {
        let r = test_util::report(vec![
            sat(Constellation::Gps, Some(20.0), true), // used, above mask
            sat(Constellation::Gps, Some(5.0), true),  // used but below mask -> excluded
            sat(Constellation::Glonass, Some(40.0), true),
            sat(Constellation::Gps, Some(50.0), false), // seen, not used
            sat(Constellation::Gps, None, true),        // used, unknown elevation -> excluded
        ]);
        assert_eq!(in_fix_above_mask(&r, None, 15.0), 2);
        assert_eq!(in_fix_above_mask(&r, Some(Constellation::Gps), 15.0), 1);
        assert_eq!(in_fix_above_mask(&r, Some(Constellation::Glonass), 15.0), 1);
    }

    /// [`compute_util`] reports every satellite this flags as an anomaly.
    #[test]
    fn masked_out_in_fix_flags_used_sub_mask_satellites_only() {
        let r = test_util::report(vec![
            sat(Constellation::Gps, Some(5.0), true), // used and below mask -> flagged
            sat(Constellation::Gps, Some(20.0), true), // used, above mask
            sat(Constellation::Gps, Some(3.0), false), // below mask but not used
            sat(Constellation::Gps, None, true),      // used, unknown elevation -> not flagged
        ]);
        let flagged: Vec<f32> = masked_out_in_fix(&r, 15.0).map(|s| s.elevation).collect();
        assert_eq!(flagged, vec![5.0]);
    }

    /// The per-point form is index-aligned: reportless points hold `None`,
    /// and every value matches the time-keyed series.
    #[test]
    fn util_per_point_aligns_with_compute_util() {
        let point = |secs: i64, sats: Option<Satellites>| {
            let time = Timestamp::from_second(1_700_000_000 + secs).expect("valid timestamp");
            let position = fixtures::nav_point(
                time,
                Latitude::new(55.0),
                Longitude::new(12.0),
                fixtures::FixKind::GhostWithoutHeading,
            );
            NavPoint::new(position.tpv, sats)
        };
        let with_sats = |used: bool| {
            test_util::report(vec![
                sat(Constellation::Gps, Some(40.0), used),
                fixtures::satellite(Constellation::Gps, 2, Some(30.0), None, true),
            ])
        };
        let points = vec![
            point(0, Some(with_sats(true))),
            point(1, None),
            point(2, Some(with_sats(false))),
        ];

        let per_point = util_per_point(&points, 15.0);
        assert_eq!(per_point.all, vec![Some(100.0), None, Some(50.0)]);
        assert_eq!(per_point.gps.len(), points.len());

        // Same values as the time-keyed series, in order.
        let series = compute_util(&points, 15.0);
        let series_values: Vec<f64> = series.all.iter().map(|[_, v]| *v).collect();
        let aligned_values: Vec<f64> = per_point.all.iter().copied().flatten().collect();
        assert_eq!(series_values, aligned_values);
    }

    #[test]
    fn an_anomaly_without_an_above_mask_satellite_sits_at_zero_percent() {
        let points = [test_util::point_at(
            0,
            vec![sat(Constellation::Gps, Some(5.0), true)],
        )];

        let util = compute_util(&points, 15.0);

        assert_eq!(
            util.anomalies,
            [UtilAnomaly {
                point_index: 0,
                t: 0.0,
                value: 0.0,
                masked: vec![MaskedSat {
                    constellation: Constellation::Gps,
                    prn: Prn::new(1),
                    elevation: 5.0,
                }],
            }]
        );
        assert!(
            util.all.is_empty(),
            "an empty masked baseline contributes no rate point"
        );
    }

    fn reference_percent(
        evidence: UtilizationEvidence<'_>,
        scope: SatelliteQueryScope,
        mask_deg: f32,
    ) -> Option<f64> {
        if !evidence.observation.metadata.complete_for(scope) {
            return None;
        }
        let mut used = 0_u32;
        let mut observed = 0_u32;
        for satellite in evidence
            .observation
            .satellites
            .iter()
            .filter(|satellite| scope.includes(satellite.identity))
        {
            if satellite.measurements.elevation? >= mask_deg {
                observed += 1;
                match evidence.usage.membership(satellite.identity) {
                    SatelliteMembership::Unknown => return None,
                    SatelliteMembership::Unused => {}
                    SatelliteMembership::Used => used += 1,
                }
            }
        }
        (observed > 0).then(|| f64::from(used) / f64::from(observed) * PERCENT_PER_UNIT)
    }

    fn reference_utilization_epochs(points: &[NavPoint], mask_deg: f32) -> Vec<UtilizationEpoch> {
        points
            .iter()
            .enumerate()
            .flat_map(|(point_index, point)| {
                point
                    .satellite_evidence
                    .observations
                    .iter()
                    .enumerate()
                    .map(move |(observation_index, observation)| {
                        let rates = DiagnosticRates::for_scopes(|scope| {
                            let evidence = point.utilization_evidence_at(
                                observation_index,
                                scope,
                                mask_deg,
                            )?;
                            reference_percent(evidence, scope, mask_deg)
                        });
                        let mut masked: Vec<_> = observation
                            .satellites
                            .iter()
                            .filter_map(|satellite| {
                                let elevation = satellite
                                    .measurements
                                    .elevation
                                    .filter(|elevation| *elevation < mask_deg)?;
                                (point.reported_membership(satellite.identity)
                                    == SatelliteMembership::Used)
                                    .then_some(MaskedSat {
                                        constellation: satellite.identity.constellation,
                                        prn: satellite.identity.prn,
                                        elevation,
                                    })
                            })
                            .collect();
                        masked.sort_by(|left, right| left.elevation.total_cmp(&right.elevation));
                        UtilizationEpoch {
                            source: ObservationEpoch {
                                point_index,
                                observation_index,
                                metadata: observation.metadata,
                            },
                            rates,
                            masked,
                        }
                    })
            })
            .collect()
    }

    fn reference_util_per_point(points: &[NavPoint], mask_deg: f32) -> UtilPerPoint {
        let mut out = UtilPerPoint::default();
        for point in points {
            let rates = DiagnosticRates::for_scopes(|scope| {
                let evidence = point.utilization_evidence(scope, mask_deg)?;
                reference_percent(evidence, scope, mask_deg)
            });
            out.all.push(rates.all);
            out.gps
                .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Gps)));
            out.glonass
                .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Glonass)));
            out.galileo
                .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Galileo)));
            out.beidou
                .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Beidou)));
            out.navic
                .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Navic)));
            out.qzss
                .push(rates.get(SatelliteQueryScope::Constellation(Constellation::Qzss)));
        }
        out
    }

    fn arb_prn() -> impl Strategy<Value = u32> {
        prop_oneof![1_u32..=6, Just(193), Just(255), Just(256), Just(300)]
    }

    fn arb_membership() -> impl Strategy<Value = SatelliteMembership> {
        prop_oneof![
            Just(SatelliteMembership::Unknown),
            Just(SatelliteMembership::Unused),
            Just(SatelliteMembership::Used),
        ]
    }

    fn arb_elevation() -> impl Strategy<Value = Option<f32>> {
        prop_oneof![
            Just(None),
            Just(Some(f32::NAN)),
            Just(Some(5.0)),
            Just(Some(14.0)),
            Just(Some(15.0)),
            Just(Some(40.0)),
        ]
    }

    proptest! {
        #[test]
        fn utilization_matches_reference_across_multiple_reports_and_prn_boundaries(
            point_specs in collection::vec(
                (
                    collection::vec(
                        (
                            -500_i64..=500,
                            test_util::arb_scope(),
                            test_util::arb_coverage(),
                            collection::vec((test_util::arb_constellation(), arb_prn(), arb_elevation()), 0..10),
                        ),
                        0..3,
                    ),
                    collection::vec(
                        (
                            -500_i64..=500,
                            test_util::arb_scope(),
                            test_util::arb_coverage(),
                            collection::vec((test_util::arb_constellation(), arb_prn(), arb_membership()), 0..10),
                        ),
                        0..4,
                    ),
                ),
                1..5,
            )
        ) {
            let points: Vec<NavPoint> = point_specs
                .into_iter()
                .enumerate()
                .map(|(point_index, (obs_specs, usage_specs))| {
                    let fix_instant = Timestamp::UNIX_EPOCH + SignedDuration::from_secs(point_index as i64 * 10);
                    let mut point = fixtures::nav_point(
                        fix_instant,
                        Latitude::new(55.0),
                        Longitude::new(12.0),
                        fixtures::FixKind::Measured,
                    );
                    let observations = obs_specs
                        .into_iter()
                        .enumerate()
                        .map(|(order, (offset_ms, scope, coverage, rows))| {
                            let normalized_time = GpsTime::from_utc(
                                fix_instant + SignedDuration::from_millis(offset_ms),
                            );
                            SatelliteObservationReport {
                                metadata: SatelliteReportMetadata {
                                    gps_time: Some(normalized_time),
                                    sys_time: None,
                                    normalized_time,
                                    input_order: order as u64,
                                    scope,
                                    coverage,
                                    reported_count: None,
                                },
                                satellites: rows
                                    .into_iter()
                                    .map(|(constellation, prn, elevation)| SatelliteObservation {
                                        identity: SatelliteIdentity {
                                            constellation,
                                            prn: Prn::new(prn),
                                        },
                                        measurements: SatSample {
                                            elevation,
                                            azimuth: None,
                                            snr: None,
                                        },
                                    })
                                    .collect(),
                            }
                        })
                        .collect();
                    let usage = usage_specs
                        .into_iter()
                        .enumerate()
                        .map(|(order, (offset_ms, scope, coverage, rows))| {
                            let normalized_time = GpsTime::from_utc(
                                fix_instant + SignedDuration::from_millis(offset_ms),
                            );
                            SatelliteUsageReport {
                                metadata: SatelliteReportMetadata {
                                    gps_time: Some(normalized_time),
                                    sys_time: None,
                                    normalized_time,
                                    input_order: order as u64,
                                    scope,
                                    coverage,
                                    reported_count: None,
                                },
                                satellites: rows
                                    .into_iter()
                                    .map(|(constellation, prn, membership)| SatelliteUsage {
                                        identity: SatelliteIdentity {
                                            constellation,
                                            prn: Prn::new(prn),
                                        },
                                        membership,
                                    })
                                    .collect(),
                            }
                        })
                        .collect();
                    point.satellite_evidence = SatelliteEvidence { usage, observations };
                    point
                })
                .collect();

            prop_assert_eq!(
                utilization_epochs(&points, 15.0),
                reference_utilization_epochs(&points, 15.0)
            );
            prop_assert_eq!(
                util_per_point(&points, 15.0),
                reference_util_per_point(&points, 15.0)
            );
        }
    }
}
