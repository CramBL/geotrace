use std::collections::VecDeque;
use std::collections::hash_map::Entry;

use gt_types::nav_point::NavPoint;
use gt_types::satellites::{
    Constellation, ConstellationSet, PerConstellation, SatSample, Satellites, Slip, SlipCause,
};
use gt_types::{
    SatelliteCoverage, SatelliteIdentity, SatelliteObservationReport, SatelliteQueryScope,
    SatelliteReportMetadata, SatelliteScope,
};
use rustc_hash::FxHashMap;

use crate::{DiagnosticRates, ObservationEpoch, SlipAnalysisConfig, SlipEpoch, SlipThresholds};

/// Detect the slips at the current report `curr` relative to the previous one
/// `prev`, under the elevation mask and SNR-drop threshold.
pub fn slips_between(
    prev: &Satellites,
    curr: &Satellites,
    mask_deg: f32,
    snr_drop_db: f32,
) -> Vec<Slip> {
    let thresholds = SlipThresholds {
        elevation_mask_deg: mask_deg,
        snr_drop_db,
    };
    prev.satellites()
        .filter_map(|previous| {
            let current = curr.satellites().find(|current| {
                current.constellation() == previous.constellation()
                    && current.prn() == previous.prn()
            });
            let transition = SatelliteTransition {
                from: SatSample::of(previous),
                to: current.map(SatSample::of),
                absence_is_known: true,
            };
            let SlipComparison::Slip(cause) = transition.compare(thresholds) else {
                return None;
            };
            Some(Slip {
                constellation: previous.constellation(),
                prn: previous.prn(),
                cause,
                from: transition.from,
                to: transition.to,
            })
        })
        .collect()
}

pub fn slip_epochs(points: &[NavPoint], config: SlipAnalysisConfig) -> Vec<SlipEpoch> {
    let capacity = points
        .iter()
        .map(|point| point.satellite_evidence.observations.len())
        .sum();
    let mut history = ObservationHistory::default();
    let mut out = Vec::with_capacity(capacity);
    let mut previous_time = None;
    let mut previous_fix_time = None;
    for (point_index, point) in points.iter().enumerate() {
        if previous_fix_time.is_some_and(|time| point.tpv.time() < time) {
            history.clear();
            previous_time = None;
        }
        previous_fix_time = Some(point.tpv.time());
        for (observation_index, report) in point.satellite_evidence.observations.iter().enumerate()
        {
            let time = report.metadata.normalized_time;
            if previous_time.is_some_and(|previous| time < previous) {
                history.clear();
            }
            previous_time = Some(time);
            let (slips, rates) = history.advance(report, config);
            out.push(SlipEpoch {
                source: ObservationEpoch {
                    point_index,
                    observation_index,
                    metadata: report.metadata,
                },
                slips,
                rates,
            });
        }
    }
    out
}

pub fn detect_slip_events(
    points: &[NavPoint],
    mask_deg: f32,
    snr_drop_db: f32,
) -> Vec<(usize, Vec<Slip>)> {
    slip_epochs(
        points,
        SlipAnalysisConfig {
            thresholds: SlipThresholds {
                elevation_mask_deg: mask_deg,
                snr_drop_db,
            },
            rate_window_min: None,
        },
    )
    .into_iter()
    .filter(|epoch| !epoch.slips.is_empty())
    .map(|epoch| (epoch.source.point_index, epoch.slips))
    .collect()
}

/// Slip-rate-per-minute point series, combined and per constellation.  Each
/// series is `[unix_seconds, slips_per_minute]` at eligible report epochs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlipSeries {
    pub all: Vec<[f64; 2]>,
    pub gps: Vec<[f64; 2]>,
    pub glonass: Vec<[f64; 2]>,
    pub galileo: Vec<[f64; 2]>,
    pub beidou: Vec<[f64; 2]>,
    pub navic: Vec<[f64; 2]>,
    pub qzss: Vec<[f64; 2]>,
}

pub fn slip_rate_series(
    points: &[NavPoint],
    mask_deg: f32,
    snr_drop_db: f32,
    window_min: f32,
) -> SlipSeries {
    let mut out = SlipSeries::default();
    for epoch in slip_epochs(
        points,
        SlipAnalysisConfig {
            thresholds: SlipThresholds {
                elevation_mask_deg: mask_deg,
                snr_drop_db,
            },
            rate_window_min: Some(window_min),
        },
    ) {
        let t = epoch
            .source
            .metadata
            .normalized_time
            .as_secs_f64_with_subseconds();
        for (series, rate) in [
            (&mut out.all, epoch.rates.all),
            (
                &mut out.gps,
                epoch
                    .rates
                    .get(SatelliteQueryScope::Constellation(Constellation::Gps)),
            ),
            (
                &mut out.glonass,
                epoch
                    .rates
                    .get(SatelliteQueryScope::Constellation(Constellation::Glonass)),
            ),
            (
                &mut out.galileo,
                epoch
                    .rates
                    .get(SatelliteQueryScope::Constellation(Constellation::Galileo)),
            ),
            (
                &mut out.beidou,
                epoch
                    .rates
                    .get(SatelliteQueryScope::Constellation(Constellation::Beidou)),
            ),
            (
                &mut out.navic,
                epoch
                    .rates
                    .get(SatelliteQueryScope::Constellation(Constellation::Navic)),
            ),
            (
                &mut out.qzss,
                epoch
                    .rates
                    .get(SatelliteQueryScope::Constellation(Constellation::Qzss)),
            ),
        ] {
            if let Some(rate) = rate {
                series.push([t, rate]);
            }
        }
    }
    out
}

/// Per-point slip rates (slips per minute), aligned with `points` by index.
///
/// Insufficient comparison evidence produces `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlipRatePerPoint {
    pub all: Vec<Option<f64>>,
    pub gps: Vec<Option<f64>>,
    pub glonass: Vec<Option<f64>>,
    pub galileo: Vec<Option<f64>>,
    pub beidou: Vec<Option<f64>>,
    pub navic: Vec<Option<f64>>,
    pub qzss: Vec<Option<f64>>,
}

/// Select an eligible attached report for each point and requested scope.
pub fn slip_rate_per_point(
    points: &[NavPoint],
    mask_deg: f32,
    snr_drop_db: f32,
    window_min: f32,
) -> SlipRatePerPoint {
    let epochs = slip_epochs(
        points,
        SlipAnalysisConfig {
            thresholds: SlipThresholds {
                elevation_mask_deg: mask_deg,
                snr_drop_db,
            },
            rate_window_min: Some(window_min),
        },
    );
    let scatter = |scope| {
        let mut out = vec![None; points.len()];
        let mut selected = vec![None; points.len()];
        for epoch in &epochs {
            let index = epoch.source.point_index;
            let Some(value) = epoch.rates.get(scope) else {
                continue;
            };
            let Some(point) = points.get(index) else {
                continue;
            };
            let Some(previous) = selected.get_mut(index) else {
                continue;
            };
            if previous.is_none_or(|metadata: SatelliteReportMetadata| {
                epoch
                    .source
                    .metadata
                    .compare_for_fix(&metadata, point.tpv.time())
                    .is_lt()
            }) {
                *previous = Some(epoch.source.metadata);
                if let Some(slot) = out.get_mut(index) {
                    *slot = Some(value);
                }
            }
        }
        out
    };
    SlipRatePerPoint {
        all: scatter(SatelliteQueryScope::Global),
        gps: scatter(SatelliteQueryScope::Constellation(Constellation::Gps)),
        glonass: scatter(SatelliteQueryScope::Constellation(Constellation::Glonass)),
        galileo: scatter(SatelliteQueryScope::Constellation(Constellation::Galileo)),
        beidou: scatter(SatelliteQueryScope::Constellation(Constellation::Beidou)),
        navic: scatter(SatelliteQueryScope::Constellation(Constellation::Navic)),
        qzss: scatter(SatelliteQueryScope::Constellation(Constellation::Qzss)),
    }
}

#[derive(Default)]
struct ObservationHistory {
    satellites: FxHashMap<SatelliteIdentity, TrackedSatellite>,
    current_epoch: u64,
    has_complete_global: bool,
    complete_constellations: ConstellationSet,
    events: VecDeque<(f64, Constellation)>,
    event_counts: PerConstellation<usize>,
}

impl ObservationHistory {
    fn clear(&mut self) {
        self.satellites.clear();
        self.has_complete_global = false;
        self.complete_constellations = ConstellationSet::empty();
        self.events.clear();
        self.event_counts = PerConstellation::default();
    }

    fn advance(
        &mut self,
        report: &SatelliteObservationReport,
        config: SlipAnalysisConfig,
    ) -> (Vec<Slip>, DiagnosticRates) {
        let comparisons = self.compare_and_record_satellites(report, config.thresholds);
        let time = report
            .metadata
            .normalized_time
            .as_secs_f64_with_subseconds();
        let window_min = config
            .rate_window_min
            .filter(|window| window.is_finite() && *window > 0.0);
        if let Some(window_min) = window_min {
            self.update_event_window(&comparisons.slips, time, window_min);
        }
        let rates = DiagnosticRates::for_scopes(|scope| {
            let window_min = window_min?;
            let unavailable = match scope {
                SatelliteQueryScope::Global => !comparisons.unavailable.is_empty(),
                SatelliteQueryScope::Constellation(constellation) => {
                    comparisons.unavailable.contains(constellation)
                }
            };
            if !report.metadata.complete_for(scope)
                || !self.has_prior_coverage(scope)
                || unavailable
            {
                return None;
            }
            let count = match scope {
                SatelliteQueryScope::Global => self.events.len(),
                SatelliteQueryScope::Constellation(constellation) => {
                    *self.event_counts.get(constellation)
                }
            };
            Some(count as f64 / f64::from(window_min))
        });
        self.record_complete_scope(report.metadata);
        (comparisons.slips, rates)
    }

    fn compare_and_record_satellites(
        &mut self,
        report: &SatelliteObservationReport,
        thresholds: SlipThresholds,
    ) -> ReportComparisons {
        self.current_epoch += 1;
        let epoch = self.current_epoch;
        let is_complete = report.metadata.coverage == SatelliteCoverage::Complete;
        let mut comparisons = ReportComparisons::default();

        for satellite in &report.satellites {
            match self.satellites.entry(satellite.identity) {
                Entry::Occupied(mut entry) => {
                    let tracked = entry.get_mut();
                    if tracked.epoch != epoch {
                        let scope =
                            SatelliteQueryScope::Constellation(satellite.identity.constellation);
                        if report.metadata.scope.covers(scope) {
                            let transition = SatelliteTransition {
                                from: tracked.sample,
                                to: Some(satellite.measurements),
                                absence_is_known: is_complete,
                            };
                            comparisons.record_transition(
                                satellite.identity,
                                transition,
                                thresholds,
                            );
                        }
                        tracked.epoch = epoch;
                    }
                    tracked.sample = satellite.measurements;
                }
                Entry::Vacant(entry) => {
                    entry.insert(TrackedSatellite {
                        sample: satellite.measurements,
                        epoch,
                    });
                }
            }
        }

        self.satellites.retain(|&identity, tracked| {
            if tracked.epoch == epoch {
                return true;
            }
            let scope = SatelliteQueryScope::Constellation(identity.constellation);
            if !report.metadata.scope.covers(scope) {
                return true;
            }
            let transition = SatelliteTransition {
                from: tracked.sample,
                to: None,
                absence_is_known: is_complete,
            };
            comparisons.record_transition(identity, transition, thresholds);
            !is_complete
        });

        if comparisons.slips.len() > 1 {
            comparisons
                .slips
                .sort_unstable_by_key(|slip| (slip.constellation, slip.prn));
        }
        comparisons
    }

    fn update_event_window(&mut self, slips: &[Slip], time: f64, window_min: f32) {
        for slip in slips {
            self.events.push_back((time, slip.constellation));
            *self.event_counts.get_mut(slip.constellation) += 1;
        }
        let lower = time - f64::from(window_min) * SECS_PER_MIN;
        while self
            .events
            .front()
            .is_some_and(|(event_time, _)| *event_time <= lower)
        {
            if let Some((_, constellation)) = self.events.pop_front() {
                let count = self.event_counts.get_mut(constellation);
                debug_assert!(*count > 0);
                *count -= 1;
            }
        }
    }

    fn record_complete_scope(&mut self, metadata: SatelliteReportMetadata) {
        if metadata.coverage != SatelliteCoverage::Complete {
            return;
        }
        match metadata.scope {
            SatelliteScope::Global => {
                self.has_complete_global = true;
            }
            SatelliteScope::Constellations(set) => {
                self.complete_constellations = self.complete_constellations.union(set);
            }
        }
    }

    fn has_prior_coverage(&self, scope: SatelliteQueryScope) -> bool {
        match scope {
            SatelliteQueryScope::Global => self.has_complete_global,
            SatelliteQueryScope::Constellation(constellation) => {
                self.has_complete_global || self.complete_constellations.contains(constellation)
            }
        }
    }
}

#[derive(Clone, Copy)]
struct TrackedSatellite {
    sample: SatSample,
    epoch: u64,
}

#[derive(Default)]
struct ReportComparisons {
    slips: Vec<Slip>,
    unavailable: ConstellationSet,
}

impl ReportComparisons {
    fn record_transition(
        &mut self,
        identity: SatelliteIdentity,
        transition: SatelliteTransition,
        thresholds: SlipThresholds,
    ) {
        match transition.compare(thresholds) {
            SlipComparison::Unavailable => {
                self.unavailable.insert(identity.constellation);
            }
            SlipComparison::Slip(cause) => {
                self.slips.push(Slip {
                    constellation: identity.constellation,
                    prn: identity.prn,
                    cause,
                    from: transition.from,
                    to: transition.to,
                });
            }
            SlipComparison::NoSlip => {}
        }
    }
}

enum SlipComparison {
    NoSlip,
    Slip(SlipCause),
    Unavailable,
}

#[derive(Clone, Copy)]
struct SatelliteTransition {
    from: SatSample,
    to: Option<SatSample>,
    absence_is_known: bool,
}

impl SatelliteTransition {
    fn compare(&self, thresholds: SlipThresholds) -> SlipComparison {
        let Some(elevation) = self.from.elevation else {
            return SlipComparison::Unavailable;
        };
        if elevation < thresholds.elevation_mask_deg {
            return SlipComparison::NoSlip;
        }
        let Some(current) = self.to else {
            return if self.absence_is_known {
                SlipComparison::Slip(SlipCause::LostLock)
            } else {
                SlipComparison::Unavailable
            };
        };
        let Some(elevation) = current.elevation else {
            return SlipComparison::Unavailable;
        };
        if elevation < thresholds.elevation_mask_deg {
            return SlipComparison::NoSlip;
        }
        let Some((previous, current)) = self.from.measured_snr().zip(current.measured_snr()) else {
            return SlipComparison::Unavailable;
        };
        if previous.value() - current.value() > thresholds.snr_drop_db {
            SlipComparison::Slip(SlipCause::SnrDrop)
        } else {
            SlipComparison::NoSlip
        }
    }
}

/// Seconds per minute, for converting the slip window (minutes) to the seconds
/// the epoch timestamps are measured in. Public so callers converting in the
/// opposite direction share the same factor.
pub const SECS_PER_MIN: f64 = 60.0;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gt_types::coordinates::{Latitude, Longitude};
    use gt_types::fixtures::{self, FixKind};
    use gt_types::satellites::{NO_DATA_SENTINEL_DB_HZ, Prn, Satellite, Snr};
    use gt_types::{GpsTime, SatelliteEvidence, SatelliteObservation};
    use jiff::{SignedDuration, Timestamp};
    use proptest::collection;
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;
    use crate::test_util;

    /// A satellite of `constellation` the receiver tracked at
    /// `elevation_deg` with `snr`, without using it in the fix. Only
    /// [`slips_between`]'s previous-report gate reads the fix flag, and it
    /// reads the elevation instead.
    fn tracked(
        constellation: Constellation,
        prn: u32,
        elevation_deg: Option<f32>,
        snr: Option<Snr>,
    ) -> Satellite {
        fixtures::satellite(constellation, prn, elevation_deg, snr, false)
    }

    #[test]
    fn lost_lock_when_above_mask_satellite_disappears() {
        let prev = test_util::report(vec![tracked(
            Constellation::Gps,
            7,
            Some(40.0),
            Some(Snr::new(45.0)),
        )]);
        let curr = test_util::report(vec![]);
        let slips = slips_between(&prev, &curr, 15.0, 10.0);
        assert_eq!(slips.len(), 1);
        let slip = slips.first().expect("one slip");
        assert_eq!(slip.cause, SlipCause::LostLock);
        assert_eq!(slip.constellation, Constellation::Gps);
        assert_eq!(slip.prn, 7);
        assert_eq!(slip.from.elevation, Some(40.0));
        assert_eq!(slip.to, None);
    }

    #[test]
    fn no_lost_lock_for_satellite_below_mask_or_unknown_elevation() {
        // A satellite setting below the mask, then gone, is a natural set.
        let prev = test_util::report(vec![
            tracked(Constellation::Gps, 7, Some(5.0), Some(Snr::new(45.0))),
            tracked(Constellation::Gps, 8, None, Some(Snr::new(45.0))),
        ]);
        let curr = test_util::report(vec![]);
        assert!(slips_between(&prev, &curr, 15.0, 10.0).is_empty());
    }

    #[test]
    fn snr_drop_above_threshold_is_a_slip_and_records_from_to() {
        let prev = test_util::report(vec![tracked(
            Constellation::Galileo,
            3,
            Some(30.0),
            Some(Snr::new(45.0)),
        )]);
        let curr = test_util::report(vec![tracked(
            Constellation::Galileo,
            3,
            Some(28.0),
            Some(Snr::new(30.0)),
        )]);
        let slips = slips_between(&prev, &curr, 15.0, 10.0);
        assert_eq!(slips.len(), 1);
        let slip = slips.first().expect("one slip");
        assert_eq!(slip.cause, SlipCause::SnrDrop);
        assert_eq!(slip.from.snr.map(|s| s.value()), Some(45.0));
        assert_eq!(slip.to.and_then(|t| t.snr).map(|s| s.value()), Some(30.0));
        assert_eq!(slip.to.map(|t| t.elevation), Some(Some(28.0)));
    }

    #[test]
    fn snr_drop_at_or_below_threshold_is_not_a_slip() {
        // Exactly the threshold does not count (strictly greater required).
        let prev = test_util::report(vec![tracked(
            Constellation::Gps,
            1,
            Some(30.0),
            Some(Snr::new(45.0)),
        )]);
        let curr = test_util::report(vec![tracked(
            Constellation::Gps,
            1,
            Some(30.0),
            Some(Snr::new(35.0)),
        )]);
        assert!(slips_between(&prev, &curr, 15.0, 10.0).is_empty());
    }

    #[test]
    fn snr_drop_ignored_when_satellite_falls_below_mask() {
        let prev = test_util::report(vec![tracked(
            Constellation::Gps,
            1,
            Some(20.0),
            Some(Snr::new(45.0)),
        )]);
        let curr = test_util::report(vec![tracked(
            Constellation::Gps,
            1,
            Some(5.0),
            Some(Snr::new(20.0)),
        )]);
        assert!(slips_between(&prev, &curr, 15.0, 10.0).is_empty());
    }

    /// The fall from the no-data value to a measured reading is no signal
    /// loss: firmware reports about 99 dB-Hz for "no measurement".
    #[rstest]
    #[case::the_previous_epoch_holds_the_no_data_value(
        Some(Snr::new(NO_DATA_SENTINEL_DB_HZ)),
        Some(Snr::new(30.0))
    )]
    #[case::the_current_epoch_holds_the_no_data_value(
        Some(Snr::new(45.0)),
        Some(Snr::new(NO_DATA_SENTINEL_DB_HZ))
    )]
    fn the_no_data_snr_value_is_no_snr_drop(
        #[case] previous_snr: Option<Snr>,
        #[case] current_snr: Option<Snr>,
    ) {
        let prev = test_util::report(vec![tracked(
            Constellation::Gps,
            1,
            Some(30.0),
            previous_snr,
        )]);
        let curr = test_util::report(vec![tracked(
            Constellation::Gps,
            1,
            Some(30.0),
            current_snr,
        )]);
        assert!(slips_between(&prev, &curr, 15.0, 10.0).is_empty());
    }

    #[test]
    fn rising_snr_and_steady_lock_yield_no_slips() {
        let prev = test_util::report(vec![tracked(
            Constellation::Beidou,
            5,
            Some(40.0),
            Some(Snr::new(30.0)),
        )]);
        let curr = test_util::report(vec![tracked(
            Constellation::Beidou,
            5,
            Some(41.0),
            Some(Snr::new(48.0)),
        )]);
        assert!(slips_between(&prev, &curr, 15.0, 10.0).is_empty());
    }

    /// A GPS satellite in the fix at `elevation_deg` and `snr_db`.
    fn gps(prn: u32, elevation_deg: f32, snr_db: f32) -> Satellite {
        fixtures::satellite(
            Constellation::Gps,
            prn,
            Some(elevation_deg),
            Some(Snr::new(snr_db)),
            true,
        )
    }

    #[test]
    fn detect_slip_events_groups_all_slips_at_one_epoch() {
        // Sat 1 stays above the mask throughout. Sats 2 and 3 are both lost at
        // index 1 and produce one grouped event at that epoch.
        let points = vec![
            test_util::point_at(
                0,
                vec![gps(1, 40.0, 45.0), gps(2, 30.0, 40.0), gps(3, 25.0, 38.0)],
            ),
            test_util::point_at(1_000, vec![gps(1, 40.0, 45.0)]),
        ];
        let events = detect_slip_events(&points, MASK_DEG, SNR_DROP_DB);
        assert_eq!(events.len(), 1, "one grouped event, not one per satellite");
        let (index, slips) = events.first().expect("one event");
        assert_eq!(*index, 1);
        assert_eq!(slips.len(), 2);
        let mut prns: Vec<u32> = slips.iter().map(|s| s.prn.value()).collect();
        prns.sort_unstable();
        assert_eq!(prns, vec![2, 3]);
        assert!(slips.iter().all(|s| s.cause == SlipCause::LostLock));
    }

    #[rstest]
    #[case::a_second_between_the_fixes(1_000, vec![[1.0, 1.0]])]
    #[case::half_a_second_between_the_fixes(500, vec![[0.5, 1.0]])]
    fn slip_rate_series_counts_one_slip_per_minute_window(
        #[case] second_fix_millis: i64,
        #[case] expected: Vec<[f64; 2]>,
    ) {
        let points = vec![
            test_util::point_at(0, vec![gps(1, 40.0, 45.0), gps(2, 30.0, 40.0)]),
            test_util::point_at(second_fix_millis, vec![gps(1, 40.0, 45.0)]),
        ];
        let s = slip_rate_series(&points, MASK_DEG, SNR_DROP_DB, WINDOW_MIN);
        assert_eq!(s.all, expected);
        assert_eq!(s.gps, expected);
        assert!(s.glonass.iter().all(|p| p[1] == 0.0));
    }

    #[test]
    fn backward_time_steps_reset_comparisons_and_rates() {
        let points = vec![
            test_util::point_at(120_000, vec![gps(1, 40.0, 45.0), gps(2, 30.0, 40.0)]),
            test_util::point_at(60_000, vec![gps(1, 40.0, 45.0)]),
        ];
        assert!(detect_slip_events(&points, MASK_DEG, SNR_DROP_DB).is_empty());
        assert!(
            slip_rate_series(&points, MASK_DEG, SNR_DROP_DB, WINDOW_MIN)
                .all
                .is_empty()
        );
    }

    /// The per-point form is index-aligned: reportless points hold `None`,
    /// and every value matches the time-keyed series.
    #[test]
    fn slip_rate_per_point_aligns_with_series() {
        let reportless = fixtures::nav_point(
            Timestamp::UNIX_EPOCH + SignedDuration::from_secs(1),
            Latitude::new(55.0),
            Longitude::new(12.0),
            FixKind::GhostWithoutHeading,
        );
        let points = vec![
            test_util::point_at(0, vec![gps(1, 40.0, 45.0), gps(2, 30.0, 40.0)]),
            reportless,
            test_util::point_at(2_000, vec![gps(1, 40.0, 45.0)]),
        ];

        let per_point = slip_rate_per_point(&points, MASK_DEG, SNR_DROP_DB, WINDOW_MIN);
        assert_eq!(per_point.all, vec![None, None, Some(1.0)]);
        assert_eq!(per_point.gps, vec![None, None, Some(1.0)]);

        let series = slip_rate_series(&points, MASK_DEG, SNR_DROP_DB, WINDOW_MIN);
        let series_values: Vec<f64> = series.all.iter().map(|[_, v]| *v).collect();
        let aligned_values: Vec<f64> = per_point.all.iter().copied().flatten().collect();
        assert_eq!(series_values, aligned_values);
    }

    #[test]
    fn slip_rate_per_point_with_zero_window_is_all_none() {
        let points = vec![test_util::point_at(0, vec![gps(1, 40.0, 45.0)])];
        let per_point = slip_rate_per_point(&points, MASK_DEG, SNR_DROP_DB, 0.0);
        assert_eq!(per_point.all, vec![None]);
    }

    /// A NavIC slip lands in `s.navic`, a QZSS slip in `s.qzss`, and neither
    /// leaks into the GPS series - the new constellations get their own buckets.
    #[test]
    fn navic_and_qzss_slips_route_into_their_own_series() {
        let in_fix = |constellation, prn, elevation_deg, snr_db: f32| {
            fixtures::satellite(
                constellation,
                prn,
                Some(elevation_deg),
                Some(Snr::new(snr_db)),
                true,
            )
        };
        let points = vec![
            test_util::point_at(
                0,
                vec![
                    in_fix(Constellation::Navic, 3, 40.0, 45.0),
                    in_fix(Constellation::Qzss, 5, 35.0, 44.0),
                ],
            ),
            // Both lost at t=1 while above the mask -> one slip each.
            test_util::point_at(1_000, vec![]),
        ];
        let s = slip_rate_series(&points, MASK_DEG, SNR_DROP_DB, WINDOW_MIN);
        assert_eq!(s.navic, vec![[1.0, 1.0]]);
        assert_eq!(s.qzss, vec![[1.0, 1.0]]);
        assert!(s.gps.iter().all(|p| p[1] == 0.0));
        // Two slips total at the same epoch.
        assert_eq!(s.all, vec![[1.0, 2.0]]);
    }

    #[test]
    fn slips_are_emitted_in_constellation_then_prn_order() {
        let sat = |constellation, prn, snr_db: f32| {
            fixtures::satellite(constellation, prn, Some(40.0), Some(Snr::new(snr_db)), true)
        };
        let points = vec![
            test_util::point_at(
                0,
                vec![
                    sat(Constellation::Qzss, 194, 45.0),
                    sat(Constellation::Gps, 12, 45.0),
                    sat(Constellation::Galileo, 8, 45.0),
                    sat(Constellation::Gps, 3, 45.0),
                    sat(Constellation::Glonass, 5, 45.0),
                ],
            ),
            test_util::point_at(
                1_000,
                vec![
                    sat(Constellation::Galileo, 8, 25.0),
                    sat(Constellation::Gps, 12, 20.0),
                ],
            ),
        ];

        let epochs = slip_epochs(
            &points,
            SlipAnalysisConfig {
                thresholds: SlipThresholds {
                    elevation_mask_deg: MASK_DEG,
                    snr_drop_db: SNR_DROP_DB,
                },
                rate_window_min: Some(WINDOW_MIN),
            },
        );
        let keys: Vec<(Constellation, Prn)> = epochs
            .last()
            .expect("second epoch")
            .slips
            .iter()
            .map(|slip| (slip.constellation, slip.prn))
            .collect();
        assert_eq!(
            keys,
            vec![
                (Constellation::Gps, Prn::new(3)),
                (Constellation::Gps, Prn::new(12)),
                (Constellation::Glonass, Prn::new(5)),
                (Constellation::Galileo, Prn::new(8)),
                (Constellation::Qzss, Prn::new(194)),
            ]
        );
    }

    fn reference_slip_epochs(points: &[NavPoint], config: SlipAnalysisConfig) -> Vec<SlipEpoch> {
        let mut satellites: BTreeMap<(Constellation, Prn), SatSample> = BTreeMap::new();
        let mut complete_scopes: Vec<SatelliteScope> = Vec::new();
        let mut events: VecDeque<(f64, Constellation)> = VecDeque::new();
        let mut event_counts: BTreeMap<Constellation, usize> = BTreeMap::new();
        let mut out = Vec::new();
        let mut previous_time = None;
        let mut previous_fix_time = None;

        for (point_index, point) in points.iter().enumerate() {
            if previous_fix_time.is_some_and(|time| point.tpv.time() < time) {
                satellites.clear();
                complete_scopes.clear();
                events.clear();
                event_counts.clear();
                previous_time = None;
            }
            previous_fix_time = Some(point.tpv.time());
            for (observation_index, report) in
                point.satellite_evidence.observations.iter().enumerate()
            {
                let time = report.metadata.normalized_time;
                if previous_time.is_some_and(|previous| time < previous) {
                    satellites.clear();
                    complete_scopes.clear();
                    events.clear();
                    event_counts.clear();
                }
                previous_time = Some(time);

                let mut slips = Vec::new();
                let mut unavailable = ConstellationSet::empty();
                for (&(constellation, prn), previous) in &satellites {
                    let scope = SatelliteQueryScope::Constellation(constellation);
                    if !report.metadata.scope.covers(scope) {
                        continue;
                    }
                    let current = report.satellites.iter().find(|satellite| {
                        satellite.identity == SatelliteIdentity { constellation, prn }
                    });
                    let transition = SatelliteTransition {
                        from: *previous,
                        to: current.map(|satellite| satellite.measurements),
                        absence_is_known: report.metadata.complete_for(scope),
                    };
                    match transition.compare(config.thresholds) {
                        SlipComparison::Unavailable => unavailable.insert(constellation),
                        SlipComparison::Slip(cause) => slips.push(Slip {
                            constellation,
                            prn,
                            cause,
                            from: transition.from,
                            to: transition.to,
                        }),
                        SlipComparison::NoSlip => {}
                    }
                }

                let time_secs = report
                    .metadata
                    .normalized_time
                    .as_secs_f64_with_subseconds();
                let window_min = config
                    .rate_window_min
                    .filter(|window| window.is_finite() && *window > 0.0);
                if let Some(window_min) = window_min {
                    for slip in &slips {
                        events.push_back((time_secs, slip.constellation));
                        *event_counts.entry(slip.constellation).or_default() += 1;
                    }
                    let lower = time_secs - f64::from(window_min) * SECS_PER_MIN;
                    while events
                        .front()
                        .is_some_and(|(event_time, _)| *event_time <= lower)
                    {
                        if let Some((_, constellation)) = events.pop_front()
                            && let Some(count) = event_counts.get_mut(&constellation)
                        {
                            *count -= 1;
                        }
                    }
                }

                let rates = DiagnosticRates::for_scopes(|scope| {
                    let window_min = window_min?;
                    let scope_unavailable = match scope {
                        SatelliteQueryScope::Global => !unavailable.is_empty(),
                        SatelliteQueryScope::Constellation(constellation) => {
                            unavailable.contains(constellation)
                        }
                    };
                    let prior_coverage = complete_scopes
                        .iter()
                        .any(|previous| previous.covers(scope));
                    if !report.metadata.complete_for(scope) || !prior_coverage || scope_unavailable
                    {
                        return None;
                    }
                    let count = match scope {
                        SatelliteQueryScope::Global => events.len(),
                        SatelliteQueryScope::Constellation(constellation) => {
                            event_counts.get(&constellation).copied().unwrap_or(0)
                        }
                    };
                    Some(count as f64 / f64::from(window_min))
                });

                if report.metadata.coverage == SatelliteCoverage::Complete {
                    satellites.retain(|&(constellation, prn), _| {
                        !report
                            .metadata
                            .scope
                            .covers(SatelliteQueryScope::Constellation(constellation))
                            || report.satellites.iter().any(|satellite| {
                                satellite.identity == SatelliteIdentity { constellation, prn }
                            })
                    });
                    if !complete_scopes.contains(&report.metadata.scope) {
                        complete_scopes.push(report.metadata.scope);
                    }
                }
                for satellite in &report.satellites {
                    satellites.insert(
                        (satellite.identity.constellation, satellite.identity.prn),
                        satellite.measurements,
                    );
                }

                out.push(SlipEpoch {
                    source: ObservationEpoch {
                        point_index,
                        observation_index,
                        metadata: report.metadata,
                    },
                    slips,
                    rates,
                });
            }
        }
        out
    }

    fn arb_elevation() -> impl Strategy<Value = Option<f32>> {
        prop_oneof![Just(None), Just(Some(5.0)), Just(Some(35.0))]
    }

    fn arb_snr() -> impl Strategy<Value = Option<Snr>> {
        prop_oneof![
            Just(None),
            Just(Some(Snr::new(NO_DATA_SENTINEL_DB_HZ))),
            Just(Some(Snr::new(22.0))),
            Just(Some(Snr::new(42.0))),
        ]
    }

    proptest! {
        #[test]
        fn slip_epochs_match_reference_oracle_and_preserve_sorted_order(
            epoch_specs in collection::vec(
                (
                    0_i64..=8,
                    test_util::arb_scope(),
                    test_util::arb_coverage(),
                    collection::vec(
                        (test_util::arb_constellation(), 1_u32..=5, arb_elevation(), arb_snr()),
                        0..12,
                    ),
                ),
                1..12,
            )
        ) {
            let points: Vec<NavPoint> = epoch_specs
                .into_iter()
                .enumerate()
                .map(|(index, (time_secs, scope, coverage, rows))| {
                    let instant = Timestamp::UNIX_EPOCH + SignedDuration::from_secs(time_secs);
                    let normalized_time = GpsTime::from_utc(instant);
                    let mut point = fixtures::nav_point(
                        instant,
                        Latitude::new(55.0),
                        Longitude::new(12.0),
                        FixKind::Measured,
                    );
                    point.satellite_evidence = SatelliteEvidence {
                        usage: Vec::new(),
                        observations: vec![SatelliteObservationReport {
                            metadata: SatelliteReportMetadata {
                                gps_time: Some(normalized_time),
                                sys_time: None,
                                normalized_time,
                                input_order: index as u64,
                                scope,
                                coverage,
                                reported_count: None,
                            },
                            satellites: rows
                                .into_iter()
                                .map(|(constellation, prn, elevation, snr)| SatelliteObservation {
                                    identity: SatelliteIdentity {
                                        constellation,
                                        prn: Prn::new(prn),
                                    },
                                    measurements: SatSample {
                                        elevation,
                                        azimuth: None,
                                        snr,
                                    },
                                })
                                .collect(),
                        }],
                    };
                    point
                })
                .collect();
            let config = SlipAnalysisConfig {
                thresholds: SlipThresholds {
                    elevation_mask_deg: MASK_DEG,
                    snr_drop_db: SNR_DROP_DB,
                },
                rate_window_min: Some(WINDOW_MIN),
            };
            prop_assert_eq!(
                slip_epochs(&points, config),
                reference_slip_epochs(&points, config)
            );
        }
    }

    /// Elevation mask, in degrees.
    const MASK_DEG: f32 = 15.0;

    /// SNR fall that counts as a slip, in dB-Hz.
    const SNR_DROP_DB: f32 = 10.0;

    /// Trailing window of the rate, in minutes.
    const WINDOW_MIN: f32 = 1.0;
}
