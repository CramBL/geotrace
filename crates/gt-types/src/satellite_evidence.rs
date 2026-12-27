use std::cmp::Ordering;

use rustc_hash::{FxHashMap, FxHashSet};
use strum::{Display, IntoEnumIterator as _};

use crate::NavPoint;
use crate::satellites::{
    Constellation, ConstellationSet, PerConstellation, Prn, SatSample, Satellites, Snr,
};
use crate::time_types::{GpsTime, SysTime};
use crate::tpv::TimePositionVelocity;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SatelliteIdentity {
    pub constellation: Constellation,
    pub prn: Prn,
}

/// Declaration order defines repeated-row membership precedence.
#[derive(Clone, Copy, Debug, Display, Eq, Ord, PartialEq, PartialOrd)]
pub enum SatelliteMembership {
    Unknown,
    Unused,
    Used,
}

#[derive(Clone, Copy, Debug, Display, Eq, PartialEq)]
pub enum SatelliteCoverage {
    Complete,
    Partial,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SatelliteScope {
    Constellations(ConstellationSet),
    Global,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SatelliteQueryScope {
    Constellation(Constellation),
    Global,
}

impl SatelliteQueryScope {
    pub fn includes(self, identity: SatelliteIdentity) -> bool {
        self.includes_constellation(identity.constellation)
    }

    pub fn includes_constellation(self, constellation: Constellation) -> bool {
        match self {
            Self::Global => true,
            Self::Constellation(requested) => constellation == requested,
        }
    }
}

impl SatelliteScope {
    pub fn covers(self, scope: SatelliteQueryScope) -> bool {
        match (self, scope) {
            (Self::Global, _) => true,
            (Self::Constellations(set), SatelliteQueryScope::Constellation(constellation)) => {
                set.contains(constellation)
            }
            (Self::Constellations(_), SatelliteQueryScope::Global) => false,
        }
    }

    pub fn matches_aggregate(self, scope: SatelliteQueryScope) -> bool {
        match (self, scope) {
            (Self::Global, SatelliteQueryScope::Global) => true,
            (Self::Constellations(set), SatelliteQueryScope::Constellation(constellation)) => {
                set == ConstellationSet::single(constellation)
            }
            _ => false,
        }
    }

    fn specificity(self) -> usize {
        match self {
            Self::Global => usize::MAX,
            Self::Constellations(set) => Constellation::iter()
                .filter(|constellation| set.contains(*constellation))
                .count(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SatelliteReportMetadata {
    pub gps_time: Option<GpsTime>,
    pub sys_time: Option<SysTime>,
    /// Report time on the common track clock, independent of the associated fix time.
    pub normalized_time: GpsTime,
    /// Recorded insertion order, or collection order without association metadata.
    pub input_order: u64,
    pub scope: SatelliteScope,
    pub coverage: SatelliteCoverage,
    pub reported_count: Option<u32>,
}

impl SatelliteReportMetadata {
    pub fn compare_for_fix(&self, other: &Self, fix_time: GpsTime) -> Ordering {
        (self.normalized_time - fix_time)
            .unsigned_abs()
            .cmp(&(other.normalized_time - fix_time).unsigned_abs())
            .then_with(|| self.scope.specificity().cmp(&other.scope.specificity()))
            .then_with(|| self.normalized_time.cmp(&other.normalized_time))
            .then_with(|| self.input_order.cmp(&other.input_order))
    }

    pub fn complete_for(&self, scope: SatelliteQueryScope) -> bool {
        self.coverage == SatelliteCoverage::Complete && self.scope.covers(scope)
    }

    pub fn aggregate_count(&self, scope: SatelliteQueryScope) -> Option<u32> {
        if self.scope.matches_aggregate(scope) {
            self.reported_count
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReportSatelliteCount {
    pub count: u32,
    pub is_aggregate: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SatelliteUsage {
    pub identity: SatelliteIdentity,
    pub membership: SatelliteMembership,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SatelliteUsageReport {
    pub metadata: SatelliteReportMetadata,
    pub satellites: Vec<SatelliteUsage>,
}

impl SatelliteUsageReport {
    pub fn resolved_used_count(&self, scope: SatelliteQueryScope) -> Option<ReportSatelliteCount> {
        if let Some(count) = self.metadata.aggregate_count(scope) {
            return Some(ReportSatelliteCount {
                count,
                is_aggregate: true,
            });
        }
        Some(ReportSatelliteCount {
            count: self.list_used_count(scope)?,
            is_aggregate: false,
        })
    }

    pub fn membership(&self, identity: SatelliteIdentity) -> SatelliteMembership {
        if !self
            .metadata
            .scope
            .covers(SatelliteQueryScope::Constellation(identity.constellation))
        {
            return SatelliteMembership::Unknown;
        }
        self.satellites
            .iter()
            .filter(|satellite| satellite.identity == identity)
            .map(|satellite| satellite.membership)
            .max()
            .unwrap_or(if self.metadata.coverage == SatelliteCoverage::Complete {
                SatelliteMembership::Unused
            } else {
                SatelliteMembership::Unknown
            })
    }

    pub fn list_used_count(&self, scope: SatelliteQueryScope) -> Option<u32> {
        if !self.metadata.complete_for(scope) {
            return None;
        }
        if self.satellites.is_empty() {
            return Some(0);
        }
        let mut overflow = OverflowMemberships::default();
        let stack_used = match scope {
            SatelliteQueryScope::Constellation(requested) => {
                let mut memberships = PrnMemberships::default();
                for satellite in self
                    .satellites
                    .iter()
                    .filter(|satellite| satellite.identity.constellation == requested)
                {
                    if !memberships.record(satellite.identity.prn, satellite.membership) {
                        overflow.record(satellite);
                    }
                }
                if memberships.has_unresolved_unknown() {
                    return None;
                }
                memberships.used_count()
            }
            SatelliteQueryScope::Global => {
                let mut memberships = PerConstellation::<PrnMemberships>::default();
                for satellite in &self.satellites {
                    if !memberships
                        .get_mut(satellite.identity.constellation)
                        .record(satellite.identity.prn, satellite.membership)
                    {
                        overflow.record(satellite);
                    }
                }
                let mut used = 0u32;
                for constellation_memberships in memberships.into_array() {
                    if constellation_memberships.has_unresolved_unknown() {
                        return None;
                    }
                    used += constellation_memberships.used_count();
                }
                used
            }
        };
        stack_used.checked_add(overflow.used_count()?)
    }

    pub fn has_known_used(&self) -> bool {
        self.satellites
            .iter()
            .any(|satellite| satellite.membership == SatelliteMembership::Used)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SatelliteObservation {
    pub identity: SatelliteIdentity,
    pub measurements: SatSample,
}

impl SatelliteObservation {
    pub fn absorb_repeated_row(&mut self, row: Self) {
        self.measurements.absorb_repeated_row(row.measurements);
    }

    pub fn measured_snr(&self) -> Option<Snr> {
        self.measurements.measured_snr()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SatelliteObservationReport {
    pub metadata: SatelliteReportMetadata,
    pub satellites: Vec<SatelliteObservation>,
}

impl SatelliteObservationReport {
    pub fn resolved_seen_count(&self, scope: SatelliteQueryScope) -> Option<ReportSatelliteCount> {
        if let Some(count) = self.metadata.aggregate_count(scope) {
            return Some(ReportSatelliteCount {
                count,
                is_aggregate: true,
            });
        }
        Some(ReportSatelliteCount {
            count: self.list_seen_count(scope)?,
            is_aggregate: false,
        })
    }

    pub fn list_seen_count(&self, scope: SatelliteQueryScope) -> Option<u32> {
        if !self.metadata.complete_for(scope) {
            return None;
        }
        if self.satellites.is_empty() {
            return Some(0);
        }
        let mut overflow = OverflowIdentities::default();
        let stack_seen = match scope {
            SatelliteQueryScope::Constellation(requested) => {
                let mut seen = PrnBitSet::default();
                for satellite in self
                    .satellites
                    .iter()
                    .filter(|satellite| satellite.identity.constellation == requested)
                {
                    if seen.insert(satellite.identity.prn).is_none() {
                        overflow.insert(satellite.identity);
                    }
                }
                seen.count_ones()
            }
            SatelliteQueryScope::Global => {
                let mut seen = PerConstellation::<PrnBitSet>::default();
                for satellite in &self.satellites {
                    if seen
                        .get_mut(satellite.identity.constellation)
                        .insert(satellite.identity.prn)
                        .is_none()
                    {
                        overflow.insert(satellite.identity);
                    }
                }
                seen.into_array()
                    .into_iter()
                    .map(PrnBitSet::count_ones)
                    .sum()
            }
        };
        stack_seen.checked_add(overflow.count()?)
    }

    pub fn has_azimuth(&self) -> bool {
        self.satellites
            .iter()
            .any(|satellite| satellite.measurements.azimuth.is_some())
    }

    pub fn has_sky_position(&self) -> bool {
        self.satellites.iter().any(|satellite| {
            satellite.measurements.azimuth.is_some() && satellite.measurements.elevation.is_some()
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct SatelliteEvidence {
    pub usage: Vec<SatelliteUsageReport>,
    pub observations: Vec<SatelliteObservationReport>,
}

impl SatelliteEvidence {
    pub fn from_legacy(report: &Satellites, fix: &TimePositionVelocity) -> Self {
        let normalized_time = match (report.gps_time(), report.sys_time(), fix.sys_time()) {
            (Some(receiver), _, _) => receiver,
            (None, Some(host), Some(fix_host)) => GpsTime::from_utc(
                fix.time()
                    .utc()
                    .checked_add(host.signed_duration_since(fix_host))
                    .unwrap_or(host.utc()),
            ),
            (None, Some(host), None) => GpsTime::from_utc(host.utc()),
            (None, None, _) => fix.time(),
        };
        let metadata = SatelliteReportMetadata {
            gps_time: report.gps_time(),
            sys_time: report.sys_time(),
            normalized_time,
            input_order: 0,
            scope: SatelliteScope::Global,
            coverage: SatelliteCoverage::Complete,
            reported_count: None,
        };
        Self {
            usage: vec![SatelliteUsageReport {
                metadata,
                satellites: report
                    .satellites()
                    .map(|satellite| SatelliteUsage {
                        identity: SatelliteIdentity {
                            constellation: satellite.constellation(),
                            prn: satellite.prn(),
                        },
                        membership: if satellite.in_fix() {
                            SatelliteMembership::Used
                        } else {
                            SatelliteMembership::Unused
                        },
                    })
                    .collect(),
            }],
            observations: vec![SatelliteObservationReport {
                metadata,
                satellites: report
                    .satellites()
                    .map(|satellite| SatelliteObservation {
                        identity: SatelliteIdentity {
                            constellation: satellite.constellation(),
                            prn: satellite.prn(),
                        },
                        measurements: SatSample::of(satellite),
                    })
                    .collect(),
            }],
        }
    }

    pub fn select_usage_report(
        &self,
        fix_time: GpsTime,
        eligible: impl Fn(&SatelliteUsageReport) -> bool,
    ) -> Option<(usize, &SatelliteUsageReport)> {
        self.usage
            .iter()
            .enumerate()
            .filter(|(_, report)| eligible(report))
            .min_by(|(_, left), (_, right)| {
                left.metadata.compare_for_fix(&right.metadata, fix_time)
            })
    }

    pub fn select_observation_report(
        &self,
        fix_time: GpsTime,
        eligible: impl Fn(&SatelliteObservationReport) -> bool,
    ) -> Option<(usize, &SatelliteObservationReport)> {
        self.observations
            .iter()
            .enumerate()
            .filter(|(_, report)| eligible(report))
            .min_by(|(_, left), (_, right)| {
                left.metadata.compare_for_fix(&right.metadata, fix_time)
            })
    }

    pub(crate) fn select_usage_value<T>(
        &self,
        fix_time: GpsTime,
        value_of: impl FnMut(&SatelliteUsageReport) -> Option<T>,
    ) -> Option<(usize, T)> {
        select_report_value(&self.usage, fix_time, |report| &report.metadata, value_of)
    }

    pub(crate) fn select_observation_value<T>(
        &self,
        fix_time: GpsTime,
        value_of: impl FnMut(&SatelliteObservationReport) -> Option<T>,
    ) -> Option<(usize, T)> {
        select_report_value(
            &self.observations,
            fix_time,
            |report| &report.metadata,
            value_of,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedSatelliteMembership {
    pub membership: SatelliteMembership,
    pub usage_report_index: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub struct UtilizationEvidence<'a> {
    pub observation_index: usize,
    pub observation: &'a SatelliteObservationReport,
    pub usage_index: usize,
    pub usage: &'a SatelliteUsageReport,
}

impl NavPoint {
    pub fn utilization_evidence(
        &self,
        scope: SatelliteQueryScope,
        mask_deg: f32,
    ) -> Option<UtilizationEvidence<'_>> {
        let (index, _) = self
            .satellite_evidence
            .observations
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                self.utilization_evidence_at(*index, scope, mask_deg)
                    .is_some()
            })
            .min_by(|(_, left), (_, right)| {
                left.metadata
                    .compare_for_fix(&right.metadata, self.tpv.time())
            })?;
        self.utilization_evidence_at(index, scope, mask_deg)
    }

    pub fn utilization_evidence_at(
        &self,
        observation_index: usize,
        scope: SatelliteQueryScope,
        mask_deg: f32,
    ) -> Option<UtilizationEvidence<'_>> {
        let observation = self
            .satellite_evidence
            .observations
            .get(observation_index)?;
        if !observation.metadata.complete_for(scope) {
            return None;
        }
        let satellites = || {
            observation
                .satellites
                .iter()
                .filter(|satellite| scope.includes(satellite.identity))
        };
        if satellites().any(|satellite| satellite.measurements.elevation.is_none()) {
            return None;
        }
        if !satellites().any(|satellite| {
            satellite
                .measurements
                .elevation
                .is_some_and(|elevation| elevation >= mask_deg)
        }) {
            return None;
        }
        let (usage_index, usage) =
            self.satellite_evidence
                .select_usage_report(self.tpv.time(), |usage| {
                    let index = SatelliteUsageIndex::from_report(usage);
                    satellites()
                        .filter(|satellite| {
                            satellite
                                .measurements
                                .elevation
                                .is_some_and(|elevation| elevation >= mask_deg)
                        })
                        .all(|satellite| {
                            index.membership(satellite.identity) != SatelliteMembership::Unknown
                        })
                })?;
        Some(UtilizationEvidence {
            observation_index,
            observation,
            usage_index,
            usage,
        })
    }

    pub fn resolved_satellite_membership(
        &self,
        identity: SatelliteIdentity,
    ) -> ResolvedSatelliteMembership {
        let selected = self
            .satellite_evidence
            .select_usage_report(self.tpv.time(), |report| {
                report
                    .metadata
                    .scope
                    .covers(SatelliteQueryScope::Constellation(identity.constellation))
                    && (report.metadata.coverage == SatelliteCoverage::Complete
                        || report
                            .satellites
                            .iter()
                            .any(|satellite| satellite.identity == identity))
            });
        ResolvedSatelliteMembership {
            membership: selected.map_or(SatelliteMembership::Unknown, |(_, report)| {
                report.membership(identity)
            }),
            usage_report_index: selected.map(|(index, _)| index),
        }
    }

    pub fn reported_membership(&self, identity: SatelliteIdentity) -> SatelliteMembership {
        self.resolved_satellite_membership(identity).membership
    }
}

#[derive(Default)]
pub struct SatelliteIdentitySet {
    bits: PerConstellation<PrnBitSet>,
    overflow: OverflowIdentities,
}

impl SatelliteIdentitySet {
    pub fn clear(&mut self) {
        let Self { bits, overflow } = self;
        *bits = PerConstellation::default();
        overflow.clear();
    }

    pub fn insert(&mut self, identity: SatelliteIdentity) -> bool {
        self.bits
            .get_mut(identity.constellation)
            .insert(identity.prn)
            .unwrap_or_else(|| self.overflow.insert(identity))
    }
}

pub struct SatelliteUsageIndex {
    scope: SatelliteScope,
    coverage: SatelliteCoverage,
    memberships: PerConstellation<PrnMemberships>,
    overflow: OverflowMemberships,
}

impl SatelliteUsageIndex {
    pub fn from_report(report: &SatelliteUsageReport) -> Self {
        let mut index = Self {
            scope: report.metadata.scope,
            coverage: report.metadata.coverage,
            memberships: PerConstellation::default(),
            overflow: OverflowMemberships::default(),
        };
        index.populate(report);
        index
    }

    pub fn reset(&mut self, report: &SatelliteUsageReport) {
        self.scope = report.metadata.scope;
        self.coverage = report.metadata.coverage;
        self.memberships = PerConstellation::default();
        self.overflow.clear();
        self.populate(report);
    }

    pub fn scope(&self) -> SatelliteScope {
        self.scope
    }

    pub fn coverage(&self) -> SatelliteCoverage {
        self.coverage
    }

    pub fn contains_identity(&self, identity: SatelliteIdentity) -> bool {
        match self
            .memberships
            .get(identity.constellation)
            .membership(identity.prn)
        {
            PrnLookup::Found(_) => true,
            PrnLookup::Absent => false,
            PrnLookup::OutOfRange => self.overflow.contains(identity),
        }
    }

    pub fn membership(&self, identity: SatelliteIdentity) -> SatelliteMembership {
        if !self
            .scope
            .covers(SatelliteQueryScope::Constellation(identity.constellation))
        {
            return SatelliteMembership::Unknown;
        }
        let explicit = match self
            .memberships
            .get(identity.constellation)
            .membership(identity.prn)
        {
            PrnLookup::Found(membership) => Some(membership),
            PrnLookup::Absent => None,
            PrnLookup::OutOfRange => self.overflow.get(identity),
        };
        explicit.unwrap_or(if self.coverage == SatelliteCoverage::Complete {
            SatelliteMembership::Unused
        } else {
            SatelliteMembership::Unknown
        })
    }

    fn populate(&mut self, report: &SatelliteUsageReport) {
        for satellite in &report.satellites {
            if !self
                .memberships
                .get_mut(satellite.identity.constellation)
                .record(satellite.identity.prn, satellite.membership)
            {
                self.overflow.record(satellite);
            }
        }
    }
}

fn select_report_value<R, T>(
    reports: &[R],
    fix_time: GpsTime,
    metadata_of: impl Fn(&R) -> &SatelliteReportMetadata,
    mut value_of: impl FnMut(&R) -> Option<T>,
) -> Option<(usize, T)> {
    let mut best: Option<(usize, &SatelliteReportMetadata, T)> = None;
    for (index, report) in reports.iter().enumerate() {
        let metadata = metadata_of(report);
        if best
            .as_ref()
            .is_some_and(|(_, current, _)| metadata.compare_for_fix(current, fix_time).is_ge())
        {
            continue;
        }
        if let Some(value) = value_of(report) {
            best = Some((index, metadata, value));
        }
    }
    best.map(|(index, _, value)| (index, value))
}

// Covers PRNs 0..=255 on the stack, including QZSS NMEA PRNs 193..=202.
#[derive(Clone, Copy, Default)]
struct PrnBitSet {
    word_0: u64,
    word_1: u64,
    word_2: u64,
    word_3: u64,
}

impl PrnBitSet {
    fn insert(&mut self, prn: Prn) -> Option<bool> {
        let word = self.word_mut(prn)?;
        let mask = 1u64 << (prn.value() % u64::BITS);
        let is_new = *word & mask == 0;
        *word |= mask;
        Some(is_new)
    }

    fn word_mut(&mut self, prn: Prn) -> Option<&mut u64> {
        match prn.value() / u64::BITS {
            0 => Some(&mut self.word_0),
            1 => Some(&mut self.word_1),
            2 => Some(&mut self.word_2),
            3 => Some(&mut self.word_3),
            _ => None,
        }
    }

    fn contains(&self, prn: Prn) -> Option<bool> {
        let word = self.word(prn)?;
        Some((word & (1u64 << (prn.value() % u64::BITS))) != 0)
    }

    fn word(&self, prn: Prn) -> Option<u64> {
        match prn.value() / u64::BITS {
            0 => Some(self.word_0),
            1 => Some(self.word_1),
            2 => Some(self.word_2),
            3 => Some(self.word_3),
            _ => None,
        }
    }

    fn union(self, other: Self) -> Self {
        let Self {
            word_0,
            word_1,
            word_2,
            word_3,
        } = self;
        Self {
            word_0: word_0 | other.word_0,
            word_1: word_1 | other.word_1,
            word_2: word_2 | other.word_2,
            word_3: word_3 | other.word_3,
        }
    }

    fn difference(self, other: Self) -> Self {
        let Self {
            word_0,
            word_1,
            word_2,
            word_3,
        } = self;
        Self {
            word_0: word_0 & !other.word_0,
            word_1: word_1 & !other.word_1,
            word_2: word_2 & !other.word_2,
            word_3: word_3 & !other.word_3,
        }
    }

    fn is_empty(self) -> bool {
        let Self {
            word_0,
            word_1,
            word_2,
            word_3,
        } = self;
        (word_0 | word_1 | word_2 | word_3) == 0
    }

    fn count_ones(self) -> u32 {
        let Self {
            word_0,
            word_1,
            word_2,
            word_3,
        } = self;
        word_0.count_ones() + word_1.count_ones() + word_2.count_ones() + word_3.count_ones()
    }
}

enum PrnLookup {
    Absent,
    Found(SatelliteMembership),
    OutOfRange,
}

#[derive(Clone, Copy, Default)]
struct PrnMemberships {
    unknown: PrnBitSet,
    unused: PrnBitSet,
    used: PrnBitSet,
}

impl PrnMemberships {
    fn record(&mut self, prn: Prn, membership: SatelliteMembership) -> bool {
        match membership {
            SatelliteMembership::Unknown => self.unknown.insert(prn).is_some(),
            SatelliteMembership::Unused => self.unused.insert(prn).is_some(),
            SatelliteMembership::Used => self.used.insert(prn).is_some(),
        }
    }

    fn membership(&self, prn: Prn) -> PrnLookup {
        let Some(used) = self.used.contains(prn) else {
            return PrnLookup::OutOfRange;
        };
        if used {
            return PrnLookup::Found(SatelliteMembership::Used);
        }
        if self.unused.contains(prn) == Some(true) {
            return PrnLookup::Found(SatelliteMembership::Unused);
        }
        if self.unknown.contains(prn) == Some(true) {
            return PrnLookup::Found(SatelliteMembership::Unknown);
        }
        PrnLookup::Absent
    }

    fn has_unresolved_unknown(self) -> bool {
        !self
            .unknown
            .difference(self.unused.union(self.used))
            .is_empty()
    }

    fn used_count(self) -> u32 {
        self.used.count_ones()
    }
}

#[derive(Default)]
struct OverflowMemberships(Option<FxHashMap<SatelliteIdentity, SatelliteMembership>>);

impl OverflowMemberships {
    fn clear(&mut self) {
        if let Some(map) = &mut self.0 {
            map.clear();
        }
    }

    fn record(&mut self, satellite: &SatelliteUsage) {
        self.0
            .get_or_insert_with(FxHashMap::default)
            .entry(satellite.identity)
            .and_modify(|membership| *membership = (*membership).max(satellite.membership))
            .or_insert(satellite.membership);
    }

    fn contains(&self, identity: SatelliteIdentity) -> bool {
        self.0
            .as_ref()
            .is_some_and(|map| map.contains_key(&identity))
    }

    fn get(&self, identity: SatelliteIdentity) -> Option<SatelliteMembership> {
        self.0.as_ref()?.get(&identity).copied()
    }

    fn used_count(&self) -> Option<u32> {
        let Some(map) = &self.0 else {
            return Some(0);
        };
        if map
            .values()
            .any(|membership| *membership == SatelliteMembership::Unknown)
        {
            return None;
        }
        u32::try_from(
            map.values()
                .filter(|membership| **membership == SatelliteMembership::Used)
                .count(),
        )
        .ok()
    }
}

#[derive(Default)]
struct OverflowIdentities(Option<FxHashSet<SatelliteIdentity>>);

impl OverflowIdentities {
    fn clear(&mut self) {
        if let Some(set) = &mut self.0 {
            set.clear();
        }
    }

    fn insert(&mut self, identity: SatelliteIdentity) -> bool {
        self.0
            .get_or_insert_with(FxHashSet::default)
            .insert(identity)
    }

    fn count(&self) -> Option<u32> {
        let Some(set) = &self.0 else {
            return Some(0);
        };
        u32::try_from(set.len()).ok()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use jiff::Timestamp;
    use proptest::prelude::*;
    use proptest::{collection, sample};
    use rstest::rstest;

    use super::*;
    use crate::{Latitude, Longitude};

    fn complete_metadata(scope: SatelliteScope) -> SatelliteReportMetadata {
        let time = GpsTime::from_utc(Timestamp::UNIX_EPOCH);
        SatelliteReportMetadata {
            gps_time: Some(time),
            sys_time: None,
            normalized_time: time,
            input_order: 0,
            scope,
            coverage: SatelliteCoverage::Complete,
            reported_count: None,
        }
    }

    fn usage_row(
        constellation: Constellation,
        prn: u32,
        membership: SatelliteMembership,
    ) -> SatelliteUsage {
        SatelliteUsage {
            identity: SatelliteIdentity {
                constellation,
                prn: Prn::new(prn),
            },
            membership,
        }
    }

    fn observation_row(constellation: Constellation, prn: u32) -> SatelliteObservation {
        SatelliteObservation {
            identity: SatelliteIdentity {
                constellation,
                prn: Prn::new(prn),
            },
            measurements: SatSample {
                elevation: None,
                azimuth: None,
                snr: None,
            },
        }
    }

    fn reference_used_count(
        report: &SatelliteUsageReport,
        scope: SatelliteQueryScope,
    ) -> Option<u32> {
        if !report.metadata.complete_for(scope) {
            return None;
        }
        let mut memberships = BTreeMap::new();
        for satellite in report
            .satellites
            .iter()
            .filter(|satellite| scope.includes(satellite.identity))
        {
            memberships
                .entry((satellite.identity.constellation, satellite.identity.prn))
                .and_modify(|membership: &mut SatelliteMembership| {
                    *membership = (*membership).max(satellite.membership);
                })
                .or_insert(satellite.membership);
        }
        if memberships
            .values()
            .any(|membership| *membership == SatelliteMembership::Unknown)
        {
            return None;
        }
        u32::try_from(
            memberships
                .values()
                .filter(|membership| **membership == SatelliteMembership::Used)
                .count(),
        )
        .ok()
    }

    fn reference_seen_count(
        report: &SatelliteObservationReport,
        scope: SatelliteQueryScope,
    ) -> Option<u32> {
        if !report.metadata.complete_for(scope) {
            return None;
        }
        let identities: BTreeSet<_> = report
            .satellites
            .iter()
            .map(|satellite| (satellite.identity.constellation, satellite.identity.prn))
            .filter(|(constellation, _)| scope.includes_constellation(*constellation))
            .collect();
        u32::try_from(identities.len()).ok()
    }

    #[rstest]
    #[case::word_0_low(0)]
    #[case::word_0_high(63)]
    #[case::word_1_low(64)]
    #[case::word_1_high(127)]
    #[case::word_2_low(128)]
    #[case::qzss_nmea(193)]
    #[case::qzss_nmea_upper(202)]
    #[case::word_3_high(255)]
    #[case::overflow_boundary(256)]
    #[case::overflow_max(u32::MAX)]
    fn list_counts_deduplicate_prn_word_and_overflow_boundaries(#[case] prn: u32) {
        let metadata = complete_metadata(SatelliteScope::Global);
        let usage = SatelliteUsageReport {
            metadata,
            satellites: vec![
                usage_row(Constellation::Qzss, prn, SatelliteMembership::Unknown),
                usage_row(Constellation::Qzss, prn, SatelliteMembership::Used),
                usage_row(Constellation::Qzss, prn, SatelliteMembership::Unused),
            ],
        };
        let observation = SatelliteObservationReport {
            metadata,
            satellites: vec![
                observation_row(Constellation::Qzss, prn),
                observation_row(Constellation::Qzss, prn),
            ],
        };

        assert_eq!(usage.list_used_count(SatelliteQueryScope::Global), Some(1));
        assert_eq!(
            usage.list_used_count(SatelliteQueryScope::Constellation(Constellation::Qzss)),
            Some(1)
        );
        assert_eq!(
            usage.list_used_count(SatelliteQueryScope::Constellation(Constellation::Gps)),
            Some(0)
        );
        assert_eq!(
            observation.list_seen_count(SatelliteQueryScope::Global),
            Some(1)
        );
        assert_eq!(
            observation.list_seen_count(SatelliteQueryScope::Constellation(Constellation::Qzss)),
            Some(1)
        );
        assert_eq!(
            observation.list_seen_count(SatelliteQueryScope::Constellation(Constellation::Gps)),
            Some(0)
        );
    }

    #[test]
    fn resolved_counts_do_not_allocate_for_standard_and_qzss_prns() {
        let time = GpsTime::from_utc(Timestamp::UNIX_EPOCH);
        let tpv = TimePositionVelocity::builder()
            .time(time)
            .lat(Latitude::new(55.0))
            .lon(Longitude::new(12.0))
            .build();
        let metadata = complete_metadata(SatelliteScope::Global);
        let usage_rows = vec![
            usage_row(Constellation::Gps, 0, SatelliteMembership::Used),
            usage_row(Constellation::Gps, 12, SatelliteMembership::Unused),
            usage_row(Constellation::Glonass, 64, SatelliteMembership::Used),
            usage_row(Constellation::Galileo, 127, SatelliteMembership::Used),
            usage_row(Constellation::Beidou, 128, SatelliteMembership::Used),
            usage_row(Constellation::Qzss, 193, SatelliteMembership::Unknown),
            usage_row(Constellation::Qzss, 193, SatelliteMembership::Used),
            usage_row(Constellation::Qzss, 202, SatelliteMembership::Unused),
            usage_row(Constellation::Navic, 255, SatelliteMembership::Used),
        ];
        let observation_rows = usage_rows
            .iter()
            .map(|row| observation_row(row.identity.constellation, row.identity.prn.value()))
            .collect();
        let mut point = NavPoint::new(tpv, None);
        point.satellite_evidence = SatelliteEvidence {
            usage: vec![SatelliteUsageReport {
                metadata,
                satellites: usage_rows,
            }],
            observations: vec![SatelliteObservationReport {
                metadata,
                satellites: observation_rows,
            }],
        };

        let mut global_used = None;
        let mut qzss_used = None;
        let mut global_seen = None;
        let mut navic_seen = None;
        let allocations = allocation_counter::measure(|| {
            global_used = point.resolved_used_count(SatelliteQueryScope::Global);
            qzss_used =
                point.resolved_used_count(SatelliteQueryScope::Constellation(Constellation::Qzss));
            global_seen = point.resolved_seen_count(SatelliteQueryScope::Global);
            navic_seen =
                point.resolved_seen_count(SatelliteQueryScope::Constellation(Constellation::Navic));
        });

        assert_eq!(allocations.count_total, 0);
        assert_eq!(global_used.map(|resolved| resolved.count), Some(6));
        assert_eq!(qzss_used.map(|resolved| resolved.count), Some(1));
        assert_eq!(global_seen.map(|resolved| resolved.count), Some(8));
        assert_eq!(navic_seen.map(|resolved| resolved.count), Some(1));
    }

    fn arb_constellation() -> impl Strategy<Value = Constellation> {
        sample::select(Constellation::iter().collect::<Vec<_>>())
    }

    fn arb_prn() -> impl Strategy<Value = u32> {
        prop_oneof![
            0u32..=260,
            Just(0),
            Just(63),
            Just(64),
            Just(127),
            Just(128),
            193u32..=202,
            Just(255),
            Just(256),
            Just(1_000),
            Just(u32::MAX),
        ]
    }

    fn arb_membership() -> impl Strategy<Value = SatelliteMembership> {
        prop_oneof![
            Just(SatelliteMembership::Unknown),
            Just(SatelliteMembership::Unused),
            Just(SatelliteMembership::Used),
        ]
    }

    fn arb_query_scope() -> impl Strategy<Value = SatelliteQueryScope> {
        prop_oneof![
            Just(SatelliteQueryScope::Global),
            arb_constellation().prop_map(SatelliteQueryScope::Constellation),
        ]
    }

    proptest! {
        #[test]
        fn list_counts_match_reference_oracle(
            rows in collection::vec((arb_constellation(), arb_prn(), arb_membership()), 0..48),
            scope in arb_query_scope(),
        ) {
            let metadata = complete_metadata(SatelliteScope::Global);
            let usage = SatelliteUsageReport {
                metadata,
                satellites: rows
                    .iter()
                    .map(|&(constellation, prn, membership)| usage_row(constellation, prn, membership))
                    .collect(),
            };
            let observation = SatelliteObservationReport {
                metadata,
                satellites: rows
                    .iter()
                    .map(|&(constellation, prn, _)| observation_row(constellation, prn))
                    .collect(),
            };

            prop_assert_eq!(
                usage.list_used_count(scope),
                reference_used_count(&usage, scope)
            );
            prop_assert_eq!(
                observation.list_seen_count(scope),
                reference_seen_count(&observation, scope)
            );
        }

        #[test]
        fn usage_index_matches_report_membership_across_reset_and_scopes(
            first_rows in collection::vec((arb_constellation(), arb_prn(), arb_membership()), 0..32),
            second_rows in collection::vec((arb_constellation(), arb_prn(), arb_membership()), 0..32),
            queries in collection::vec((arb_constellation(), arb_prn()), 1..24),
            first_coverage in prop_oneof![Just(SatelliteCoverage::Complete), Just(SatelliteCoverage::Partial)],
            first_scope in prop_oneof![
                Just(SatelliteScope::Global),
                arb_constellation().prop_map(|c| SatelliteScope::Constellations(ConstellationSet::single(c))),
            ],
            second_coverage in prop_oneof![Just(SatelliteCoverage::Complete), Just(SatelliteCoverage::Partial)],
            second_scope in prop_oneof![
                Just(SatelliteScope::Global),
                arb_constellation().prop_map(|c| SatelliteScope::Constellations(ConstellationSet::single(c))),
            ],
        ) {
            let first = SatelliteUsageReport {
                metadata: SatelliteReportMetadata {
                    coverage: first_coverage,
                    ..complete_metadata(first_scope)
                },
                satellites: first_rows
                    .iter()
                    .map(|&(constellation, prn, membership)| usage_row(constellation, prn, membership))
                    .collect(),
            };
            let second = SatelliteUsageReport {
                metadata: SatelliteReportMetadata {
                    coverage: second_coverage,
                    ..complete_metadata(second_scope)
                },
                satellites: second_rows
                    .iter()
                    .map(|&(constellation, prn, membership)| usage_row(constellation, prn, membership))
                    .collect(),
            };

            let mut index = SatelliteUsageIndex::from_report(&first);
            prop_assert_eq!(index.scope(), first_scope);
            prop_assert_eq!(index.coverage(), first_coverage);
            for &(constellation, prn) in &queries {
                let identity = SatelliteIdentity {
                    constellation,
                    prn: Prn::new(prn),
                };
                prop_assert_eq!(index.membership(identity), first.membership(identity));
                prop_assert_eq!(
                    index.contains_identity(identity),
                    first.satellites.iter().any(|sat| sat.identity == identity)
                );
            }

            index.reset(&second);
            prop_assert_eq!(index.scope(), second_scope);
            prop_assert_eq!(index.coverage(), second_coverage);
            for &(constellation, prn) in &queries {
                let identity = SatelliteIdentity {
                    constellation,
                    prn: Prn::new(prn),
                };
                prop_assert_eq!(index.membership(identity), second.membership(identity));
                prop_assert_eq!(
                    index.contains_identity(identity),
                    second.satellites.iter().any(|sat| sat.identity == identity)
                );
            }
        }
    }

    #[test]
    fn usage_index_does_not_allocate_for_standard_and_qzss_prns() {
        let first = SatelliteUsageReport {
            metadata: complete_metadata(SatelliteScope::Global),
            satellites: vec![
                usage_row(Constellation::Gps, 0, SatelliteMembership::Used),
                usage_row(Constellation::Qzss, 193, SatelliteMembership::Unknown),
                usage_row(Constellation::Qzss, 193, SatelliteMembership::Used),
                usage_row(Constellation::Navic, 255, SatelliteMembership::Unused),
            ],
        };
        let second = SatelliteUsageReport {
            metadata: complete_metadata(SatelliteScope::Global),
            satellites: vec![usage_row(
                Constellation::Galileo,
                127,
                SatelliteMembership::Used,
            )],
        };
        let mut first_qzss = SatelliteMembership::Unknown;
        let mut second_galileo = SatelliteMembership::Unknown;
        let mut second_qzss = SatelliteMembership::Unknown;
        let allocations = allocation_counter::measure(|| {
            let mut index = SatelliteUsageIndex::from_report(&first);
            first_qzss = index.membership(SatelliteIdentity {
                constellation: Constellation::Qzss,
                prn: Prn::new(193),
            });
            index.reset(&second);
            second_galileo = index.membership(SatelliteIdentity {
                constellation: Constellation::Galileo,
                prn: Prn::new(127),
            });
            second_qzss = index.membership(SatelliteIdentity {
                constellation: Constellation::Qzss,
                prn: Prn::new(193),
            });
        });

        assert_eq!(allocations.count_total, 0);
        assert_eq!(first_qzss, SatelliteMembership::Used);
        assert_eq!(second_galileo, SatelliteMembership::Used);
        assert_eq!(second_qzss, SatelliteMembership::Unused);
    }
}
