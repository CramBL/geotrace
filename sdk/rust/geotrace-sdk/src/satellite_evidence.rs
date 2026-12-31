use std::collections::HashSet;

use jiff::Timestamp;
use strum::IntoEnumIterator as _;

use crate::{BootTime, Constellation, NavFixTime, Satellite, SatelliteReport};

/// Constellation and PRN identify one satellite within a report.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[non_exhaustive]
pub struct SatelliteIdentity {
    /// GNSS constellation.
    pub constellation: Constellation,
    /// Satellite identifier within the constellation.
    pub prn: u32,
}

impl SatelliteIdentity {
    /// Construct an identity without imposing a PRN range.
    pub const fn new(constellation: Constellation, prn: u32) -> Self {
        Self { constellation, prn }
    }
}

/// Membership in the navigation solution, independent of observation measurements.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumIter)]
#[non_exhaustive]
pub enum SatelliteMembership {
    /// The source did not establish membership.
    Unknown,
    /// The source reported that the satellite was unused.
    Unused,
    /// The source reported that the satellite contributed to the solution.
    Used,
}

/// Completeness applies to the identity list within the report's declared scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumIter)]
#[non_exhaustive]
pub enum SatelliteCoverage {
    /// The list covers every identity within the declared scope.
    Complete,
    /// Omitted identities have unreported evidence.
    Partial,
}

/// A nonempty set in constellation declaration order, with repeated entries removed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConstellationSet {
    constellations: Vec<Constellation>,
}

impl ConstellationSet {
    /// Repeated constellations are removed and sorted in declaration order.
    pub fn new(first: Constellation, additional: impl IntoIterator<Item = Constellation>) -> Self {
        let mut constellations: Vec<_> = additional.into_iter().collect();
        constellations.push(first);
        Self {
            constellations: Constellation::iter()
                .filter(|constellation| constellations.contains(constellation))
                .collect(),
        }
    }

    /// Whether the constellation belongs to this set.
    pub fn contains(&self, constellation: Constellation) -> bool {
        self.constellations.contains(&constellation)
    }

    /// Constellations in declaration order.
    pub fn as_slice(&self) -> &[Constellation] {
        &self.constellations
    }
}

/// A set of every supported constellation remains distinct from global scope.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SatelliteScope {
    /// An explicit set of one or more constellations.
    Constellations(ConstellationSet),
    /// All constellations, including identities omitted from a complete list.
    Global,
}

impl SatelliteScope {
    /// Whether the declared scope includes this constellation.
    pub fn contains(&self, constellation: Constellation) -> bool {
        match self {
            Self::Global => true,
            Self::Constellations(constellations) => constellations.contains(constellation),
        }
    }
}

/// One identity's reported membership, including explicit uncertainty.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct SatelliteUsage {
    /// Constellation and PRN.
    pub identity: SatelliteIdentity,
    /// Source-reported membership.
    pub membership: SatelliteMembership,
}

impl SatelliteUsage {
    /// Construct a row with explicit membership.
    pub const fn new(identity: SatelliteIdentity, membership: SatelliteMembership) -> Self {
        Self {
            identity,
            membership,
        }
    }
}

/// Measurements are optional independently of identity and membership.
#[derive(Clone, Copy, Debug, PartialEq, bon::Builder)]
#[non_exhaustive]
pub struct SatelliteObservation {
    /// Constellation and PRN.
    pub identity: SatelliteIdentity,
    /// Degrees above the horizon, when reported.
    pub elevation: Option<f32>,
    /// Degrees clockwise from true north, when reported.
    pub azimuth: Option<f32>,
    /// Measured dB-Hz, including zero. An unreported signal is `None`.
    pub snr: Option<f32>,
}

impl From<&Satellite> for SatelliteObservation {
    fn from(satellite: &Satellite) -> Self {
        Self {
            identity: SatelliteIdentity::new(satellite.constellation, satellite.prn),
            elevation: satellite.elevation,
            azimuth: satellite.azimuth,
            snr: satellite.snr,
        }
    }
}

/// Recorder association metadata on the common navigation clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct SatelliteReportPlacement {
    /// Report time after clock normalization and orphan placement.
    pub normalized_time: Timestamp,
    /// Zero-based report insertion order across both report kinds.
    pub input_order: u64,
}

impl SatelliteReportPlacement {
    /// Record normalized time and insertion order without changing the source clocks.
    pub const fn new(normalized_time: Timestamp, input_order: u64) -> Self {
        Self {
            normalized_time,
            input_order,
        }
    }
}

/// Complete coverage makes omitted identities known-unused within `scope`.
/// An explicit unknown membership remains unknown under complete coverage.
#[derive(Clone, Debug, PartialEq, bon::Builder)]
#[non_exhaustive]
pub struct SatelliteUsageReport {
    /// Original receiver and host timestamps.
    pub time: NavFixTime,
    /// Paired with the host timestamp by the producer, independently of receiver time.
    pub boot_time: Option<BootTime>,
    /// Absent for evidence without recorder association metadata.
    pub placement: Option<SatelliteReportPlacement>,
    /// Explicit global or constellation-set scope.
    pub scope: SatelliteScope,
    /// Completeness of the identity list within the scope.
    pub coverage: SatelliteCoverage,
    /// Exact for `scope`, independent of list coverage or conflicting rows.
    pub reported_count: Option<u32>,
    /// Source rows in input order, including repeated identities.
    pub satellites: Vec<SatelliteUsage>,
}

/// Observation coverage and aggregate counts are independent recorded facts.
#[derive(Clone, Debug, PartialEq, bon::Builder)]
#[non_exhaustive]
pub struct SatelliteObservationReport {
    /// Original receiver and host timestamps.
    pub time: NavFixTime,
    /// Paired with the host timestamp by the producer, independently of receiver time.
    pub boot_time: Option<BootTime>,
    /// Absent for evidence without recorder association metadata.
    pub placement: Option<SatelliteReportPlacement>,
    /// Explicit global or constellation-set scope.
    pub scope: SatelliteScope,
    /// Completeness of the identity list within the scope.
    pub coverage: SatelliteCoverage,
    /// Exact for `scope`, independent of list coverage or conflicting rows.
    pub reported_count: Option<u32>,
    /// Source rows in input order, including repeated identities.
    pub satellites: Vec<SatelliteObservation>,
}

/// Usage and observation samples in input order, with independent timestamps.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct SatelliteEvidence {
    /// Independent usage samples in input order.
    pub usage: Vec<SatelliteUsageReport>,
    /// Independent observation samples in input order.
    pub observations: Vec<SatelliteObservationReport>,
}

impl SatelliteEvidence {
    /// Preserve all source samples without merging timestamps or repeated identities.
    pub fn new(
        usage: Vec<SatelliteUsageReport>,
        observations: Vec<SatelliteObservationReport>,
    ) -> Self {
        Self {
            usage,
            observations,
        }
    }

    /// Projection requires one complete global pair with identical recorded timestamps.
    /// Unknown membership, conflicting aggregates and unobserved used identities prevent projection.
    pub fn legacy_report(&self) -> Option<SatelliteReport> {
        let ([usage], [observations]) = (self.usage.as_slice(), self.observations.as_slice())
        else {
            return None;
        };
        if usage.time != observations.time
            || usage.boot_time != observations.boot_time
            || usage.placement.map(|placement| placement.normalized_time)
                != observations
                    .placement
                    .map(|placement| placement.normalized_time)
            || usage.scope != SatelliteScope::Global
            || observations.scope != SatelliteScope::Global
            || usage.coverage != SatelliteCoverage::Complete
            || observations.coverage != SatelliteCoverage::Complete
        {
            return None;
        }

        let mut paired_rows = usage.satellites.len() == observations.satellites.len();
        for (row, satellite) in usage.satellites.iter().enumerate() {
            if satellite.membership == SatelliteMembership::Unknown {
                return None;
            }
            if paired_rows
                && observations
                    .satellites
                    .get(row)
                    .is_none_or(|observation| observation.identity != satellite.identity)
            {
                paired_rows = false;
            }
        }

        let tracked = if paired_rows {
            project_paired_rows(usage, observations)?
        } else {
            project_unpaired_rows(usage, observations)?
        };
        Some(SatelliteReport {
            time: observations.time,
            boot_time: observations.boot_time,
            tracked,
        })
    }
}

impl From<&SatelliteReport> for SatelliteEvidence {
    /// Split every legacy row into complete global usage and observation reports.
    fn from(report: &SatelliteReport) -> Self {
        Self {
            usage: vec![SatelliteUsageReport {
                time: report.time,
                boot_time: report.boot_time,
                placement: None,
                scope: SatelliteScope::Global,
                coverage: SatelliteCoverage::Complete,
                reported_count: None,
                satellites: report
                    .tracked
                    .iter()
                    .map(|satellite| SatelliteUsage {
                        identity: SatelliteIdentity {
                            constellation: satellite.constellation,
                            prn: satellite.prn,
                        },
                        membership: if satellite.in_fix {
                            SatelliteMembership::Used
                        } else {
                            SatelliteMembership::Unused
                        },
                    })
                    .collect(),
            }],
            observations: vec![SatelliteObservationReport {
                time: report.time,
                boot_time: report.boot_time,
                placement: None,
                scope: SatelliteScope::Global,
                coverage: SatelliteCoverage::Complete,
                reported_count: None,
                satellites: report
                    .tracked
                    .iter()
                    .map(SatelliteObservation::from)
                    .collect(),
            }],
        }
    }
}

fn project_paired_rows(
    usage: &SatelliteUsageReport,
    observations: &SatelliteObservationReport,
) -> Option<Vec<Satellite>> {
    if let Some(count) = usage.reported_count {
        let mut used = SatelliteIdentitySet::default();
        for satellite in &usage.satellites {
            if satellite.membership == SatelliteMembership::Used {
                used.insert(satellite.identity);
            }
        }
        if usize::try_from(count).ok() != Some(used.len()) {
            return None;
        }
    }
    if let Some(count) = observations.reported_count {
        let mut seen = SatelliteIdentitySet::default();
        for observation in &observations.satellites {
            seen.insert(observation.identity);
        }
        if usize::try_from(count).ok() != Some(seen.len()) {
            return None;
        }
    }
    Some(
        observations
            .satellites
            .iter()
            .zip(&usage.satellites)
            .map(|(observation, satellite)| Satellite {
                constellation: observation.identity.constellation,
                prn: observation.identity.prn,
                in_fix: satellite.membership == SatelliteMembership::Used,
                elevation: observation.elevation,
                azimuth: observation.azimuth,
                snr: observation.snr,
            })
            .collect(),
    )
}

fn project_unpaired_rows(
    usage: &SatelliteUsageReport,
    observations: &SatelliteObservationReport,
) -> Option<Vec<Satellite>> {
    let mut seen = SatelliteIdentitySet::default();
    for observation in &observations.satellites {
        seen.insert(observation.identity);
    }
    if observations
        .reported_count
        .is_some_and(|count| usize::try_from(count).ok() != Some(seen.len()))
    {
        return None;
    }

    let mut used = SatelliteIdentitySet::default();
    let mut unused = SatelliteIdentitySet::default();
    for satellite in &usage.satellites {
        match satellite.membership {
            SatelliteMembership::Used => {
                if !seen.contains(satellite.identity) {
                    return None;
                }
                used.insert(satellite.identity);
            }
            SatelliteMembership::Unused => {
                unused.insert(satellite.identity);
            }
            SatelliteMembership::Unknown => return None,
        }
    }
    if usage
        .reported_count
        .is_some_and(|count| usize::try_from(count).ok() != Some(used.len()))
    {
        return None;
    }

    let mut tracked = Vec::with_capacity(observations.satellites.len());
    for observation in &observations.satellites {
        let is_used = used.contains(observation.identity);
        if is_used && unused.contains(observation.identity) {
            return None;
        }
        tracked.push(Satellite {
            constellation: observation.identity.constellation,
            prn: observation.identity.prn,
            in_fix: is_used,
            elevation: observation.elevation,
            azimuth: observation.azimuth,
            snr: observation.snr,
        });
    }
    Some(tracked)
}

// Tracks PRNs 0..=255 on the stack per constellation (covering QZSS 193..=202) and overflows
// higher PRNs to a lazily allocated set.
#[derive(Default)]
pub(crate) struct SatelliteIdentitySet {
    gps: PrnBitSet,
    glonass: PrnBitSet,
    galileo: PrnBitSet,
    beidou: PrnBitSet,
    navic: PrnBitSet,
    qzss: PrnBitSet,
    overflow: Option<HashSet<SatelliteIdentity>>,
    len: usize,
}

impl SatelliteIdentitySet {
    pub(crate) fn clear(&mut self) {
        let Self {
            gps,
            glonass,
            galileo,
            beidou,
            navic,
            qzss,
            overflow,
            len,
        } = self;
        *gps = PrnBitSet::default();
        *glonass = PrnBitSet::default();
        *galileo = PrnBitSet::default();
        *beidou = PrnBitSet::default();
        *navic = PrnBitSet::default();
        *qzss = PrnBitSet::default();
        if let Some(overflow) = overflow {
            overflow.clear();
        }
        *len = 0;
    }

    pub(crate) fn insert(&mut self, identity: SatelliteIdentity) -> bool {
        let inserted = self
            .bits_mut(identity.constellation)
            .insert(identity.prn)
            .unwrap_or_else(|| {
                self.overflow
                    .get_or_insert_with(HashSet::new)
                    .insert(identity)
            });
        if inserted {
            self.len += 1;
        }
        inserted
    }

    pub(crate) fn contains(&self, identity: SatelliteIdentity) -> bool {
        self.bits(identity.constellation)
            .contains(identity.prn)
            .unwrap_or_else(|| {
                self.overflow
                    .as_ref()
                    .is_some_and(|overflow| overflow.contains(&identity))
            })
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    fn bits_mut(&mut self, constellation: Constellation) -> &mut PrnBitSet {
        match constellation {
            Constellation::Gps => &mut self.gps,
            Constellation::Glonass => &mut self.glonass,
            Constellation::Galileo => &mut self.galileo,
            Constellation::Beidou => &mut self.beidou,
            Constellation::Navic => &mut self.navic,
            Constellation::Qzss => &mut self.qzss,
        }
    }

    fn bits(&self, constellation: Constellation) -> &PrnBitSet {
        match constellation {
            Constellation::Gps => &self.gps,
            Constellation::Glonass => &self.glonass,
            Constellation::Galileo => &self.galileo,
            Constellation::Beidou => &self.beidou,
            Constellation::Navic => &self.navic,
            Constellation::Qzss => &self.qzss,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct PrnBitSet {
    word_0: u64,
    word_1: u64,
    word_2: u64,
    word_3: u64,
}

impl PrnBitSet {
    fn insert(&mut self, prn: u32) -> Option<bool> {
        let word = match prn / u64::BITS {
            0 => &mut self.word_0,
            1 => &mut self.word_1,
            2 => &mut self.word_2,
            3 => &mut self.word_3,
            _ => return None,
        };
        let mask = 1_u64 << (prn % u64::BITS);
        let is_new = *word & mask == 0;
        *word |= mask;
        Some(is_new)
    }

    fn contains(&self, prn: u32) -> Option<bool> {
        let word = match prn / u64::BITS {
            0 => self.word_0,
            1 => self.word_1,
            2 => self.word_2,
            3 => self.word_3,
            _ => return None,
        };
        Some(word & (1_u64 << (prn % u64::BITS)) != 0)
    }
}
