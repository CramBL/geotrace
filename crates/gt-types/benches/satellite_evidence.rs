//! Latency of satellite count resolution and nearest sky-evidence lookup.

use std::hint;
use std::sync::Arc;

use criterion::{Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_types::satellites::{Constellation, Prn, SatSample, Snr};
use gt_types::{
    GeoBounds, GpsTime, Latitude, LoadedTrack, Longitude, MeasuredTrackGeometry, MercBounds,
    NavPoint, PointIdx, SatelliteCoverage, SatelliteEvidence, SatelliteIdentity,
    SatelliteMembership, SatelliteObservation, SatelliteObservationReport, SatelliteQueryScope,
    SatelliteReportMetadata, SatelliteScope, SatelliteUsage, SatelliteUsageReport,
    SkyEvidenceTimeBounds, SkyGeometry, TimePositionVelocity, TimeRange, TrackGeometry, TrackLod,
    TrackMetadata,
};
use jiff::{SignedDuration, Timestamp};
use uom::si::f64::Length;
use uom::si::length::{kilometer, meter};

#[derive(Clone, Copy)]
enum CountKind {
    Seen,
    Used,
}

impl WorkloadAxis for CountKind {
    const VARIANTS: &'static [Self] = &[Self::Used, Self::Seen];

    fn case_label(self) -> &'static str {
        match self {
            Self::Used => "used",
            Self::Seen => "seen",
        }
    }
}

#[derive(Clone, Copy)]
enum QueryScope {
    Constellation,
    Global,
}

impl QueryScope {
    const fn scope(self) -> SatelliteQueryScope {
        match self {
            Self::Global => SatelliteQueryScope::Global,
            Self::Constellation => SatelliteQueryScope::Constellation(Constellation::Gps),
        }
    }
}

impl WorkloadAxis for QueryScope {
    const VARIANTS: &'static [Self] = &[Self::Global, Self::Constellation];

    fn case_label(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Constellation => "gps",
        }
    }
}

#[derive(Clone, Copy)]
enum ReportShape {
    HighPrnOverflow,
    StandardWithDuplicates,
    TypicalMultiConstellation,
}

impl ReportShape {
    const fn expected_count(self, kind: CountKind, scope: QueryScope) -> u32 {
        let (global_used, gps_used, global_seen, gps_seen) = match self {
            Self::TypicalMultiConstellation => (21, 7, 32, 10),
            Self::StandardWithDuplicates => (23, 8, 34, 10),
            Self::HighPrnOverflow => (23, 8, 34, 11),
        };
        match (kind, scope) {
            (CountKind::Used, QueryScope::Global) => global_used,
            (CountKind::Used, QueryScope::Constellation) => gps_used,
            (CountKind::Seen, QueryScope::Global) => global_seen,
            (CountKind::Seen, QueryScope::Constellation) => gps_seen,
        }
    }

    fn nav_point(self) -> NavPoint {
        let time = GpsTime::from_utc(base_time());
        let tpv = TimePositionVelocity::builder()
            .time(time)
            .lat(Latitude::new(55.0))
            .lon(Longitude::new(12.0))
            .build();
        let usage_rows = self.usage_rows();
        let observation_rows = observations_from_usage(&usage_rows);
        let metadata = report_metadata(time, 0);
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
        point
    }

    fn usage_rows(self) -> Vec<SatelliteUsage> {
        let mut rows = typical_usage_rows();
        match self {
            Self::TypicalMultiConstellation => {}
            Self::StandardWithDuplicates => {
                rows.push(SatelliteUsage {
                    identity: SatelliteIdentity {
                        constellation: Constellation::Gps,
                        prn: Prn::new(8),
                    },
                    membership: SatelliteMembership::Used,
                });
                rows.push(SatelliteUsage {
                    identity: SatelliteIdentity {
                        constellation: Constellation::Qzss,
                        prn: Prn::new(202),
                    },
                    membership: SatelliteMembership::Unknown,
                });
                rows.push(SatelliteUsage {
                    identity: SatelliteIdentity {
                        constellation: Constellation::Qzss,
                        prn: Prn::new(202),
                    },
                    membership: SatelliteMembership::Unused,
                });
                rows.push(SatelliteUsage {
                    identity: SatelliteIdentity {
                        constellation: Constellation::Qzss,
                        prn: Prn::new(255),
                    },
                    membership: SatelliteMembership::Used,
                });
            }
            Self::HighPrnOverflow => {
                rows.push(SatelliteUsage {
                    identity: SatelliteIdentity {
                        constellation: Constellation::Gps,
                        prn: Prn::new(256),
                    },
                    membership: SatelliteMembership::Used,
                });
                rows.push(SatelliteUsage {
                    identity: SatelliteIdentity {
                        constellation: Constellation::Qzss,
                        prn: Prn::new(300),
                    },
                    membership: SatelliteMembership::Unknown,
                });
                rows.push(SatelliteUsage {
                    identity: SatelliteIdentity {
                        constellation: Constellation::Qzss,
                        prn: Prn::new(300),
                    },
                    membership: SatelliteMembership::Used,
                });
            }
        }
        rows
    }
}

impl WorkloadAxis for ReportShape {
    const VARIANTS: &'static [Self] = &[
        Self::TypicalMultiConstellation,
        Self::StandardWithDuplicates,
        Self::HighPrnOverflow,
    ];

    fn case_label(self) -> &'static str {
        match self {
            Self::TypicalMultiConstellation => "typical_32",
            Self::StandardWithDuplicates => "duplicates_32",
            Self::HighPrnOverflow => "high_prn_overflow",
        }
    }
}

#[derive(Clone, Copy)]
enum GeometryAxis {
    Identities,
    Position,
}

impl GeometryAxis {
    const fn geometry(self) -> SkyGeometry {
        match self {
            Self::Position => SkyGeometry::Position,
            Self::Identities => SkyGeometry::Identities,
        }
    }
}

impl WorkloadAxis for GeometryAxis {
    const VARIANTS: &'static [Self] = &[Self::Position, Self::Identities];

    fn case_label(self) -> &'static str {
        match self {
            Self::Position => "position",
            Self::Identities => "identities",
        }
    }
}

#[derive(Clone, Copy)]
enum EvidencePlacement {
    AbsentNearby,
    Nearby,
}

impl EvidencePlacement {
    fn monotonic_track(self) -> LoadedTrack {
        let start = base_time();
        let usage_template = typical_usage_rows();
        let observation_template = observations_from_usage(&usage_template);
        let mut satellite_report_count = 0usize;
        let points: Vec<NavPoint> = (0..TRACK_POINTS)
            .map(|index| {
                let fix_instant = start + SignedDuration::from_secs(index as i64);
                let fix_time = GpsTime::from_utc(fix_instant);
                let tpv = TimePositionVelocity::builder()
                    .time(fix_time)
                    .lat(Latitude::new(55.0))
                    .lon(Longitude::new(12.0))
                    .build();
                let mut point = NavPoint::new(tpv, None);
                let attach_report = match self {
                    Self::Nearby => index % REPORT_STRIDE == 0,
                    Self::AbsentNearby => index == 0 || index + 1 == TRACK_POINTS,
                };
                if attach_report {
                    let report_time = GpsTime::from_utc(
                        fix_instant + SignedDuration::from_millis(REPORT_OFFSET_MS),
                    );
                    let metadata = report_metadata(report_time, index as u64);
                    point.satellite_evidence = SatelliteEvidence {
                        usage: vec![SatelliteUsageReport {
                            metadata,
                            satellites: usage_template.clone(),
                        }],
                        observations: vec![SatelliteObservationReport {
                            metadata,
                            satellites: observation_template.clone(),
                        }],
                    };
                    satellite_report_count += 1;
                }
                point
            })
            .collect();

        let end = start + SignedDuration::from_secs((TRACK_POINTS - 1) as i64);
        let bounding_box = GeoBounds::single_position(Latitude::new(55.0), Longitude::new(12.0));
        let sky_evidence_bounds = SkyEvidenceTimeBounds::from_points(&points);
        LoadedTrack {
            metadata: TrackMetadata {
                index: 1,
                duration: end.duration_since(start),
                time_range: TimeRange::new(start, end),
                has_custom_markers: false,
                tpv_count: points.len(),
                invalid_position_count: 0,
                satellite_report_count,
                custom_marker_count: 0,
                generated_marker_count: 0,
                event_marker_count: 0,
                fix_stats: None,
                sky_evidence_bounds,
            },
            points: Arc::new(points),
            geometry: TrackGeometry::Measured(MeasuredTrackGeometry {
                resolved_positions: Vec::new(),
                bounding_box,
                merc_bounds: MercBounds::from(bounding_box),
                distance_km: Length::new::<kilometer>(0.0),
                point_set_diameter_m: Length::new::<meter>(0.0),
                segment_length_range: None,
            }),
            lod: TrackLod::default(),
            sat_label_anchors: Vec::new(),
            custom_markers: Vec::new(),
            generated_markers: Vec::new(),
            event_markers: Vec::new(),
            channels: Arc::new(Vec::new()),
        }
    }
}

impl WorkloadAxis for EvidencePlacement {
    const VARIANTS: &'static [Self] = &[Self::Nearby, Self::AbsentNearby];

    fn case_label(self) -> &'static str {
        match self {
            Self::Nearby => "nearby",
            Self::AbsentNearby => "absent_nearby",
        }
    }
}

fn base_time() -> Timestamp {
    Timestamp::from_second(BASE_UNIX_SECS).unwrap_or(Timestamp::UNIX_EPOCH)
}

fn report_metadata(normalized_time: GpsTime, input_order: u64) -> SatelliteReportMetadata {
    SatelliteReportMetadata {
        gps_time: Some(normalized_time),
        sys_time: None,
        normalized_time,
        input_order,
        scope: SatelliteScope::Global,
        coverage: SatelliteCoverage::Complete,
        reported_count: None,
    }
}

fn typical_usage_rows() -> Vec<SatelliteUsage> {
    let mut rows = Vec::with_capacity(32);
    for prn in 1..=10 {
        rows.push(SatelliteUsage {
            identity: SatelliteIdentity {
                constellation: Constellation::Gps,
                prn: Prn::new(prn),
            },
            membership: if prn <= 7 {
                SatelliteMembership::Used
            } else {
                SatelliteMembership::Unused
            },
        });
    }
    for prn in 1..=8 {
        rows.push(SatelliteUsage {
            identity: SatelliteIdentity {
                constellation: Constellation::Glonass,
                prn: Prn::new(prn),
            },
            membership: if prn <= 5 {
                SatelliteMembership::Used
            } else {
                SatelliteMembership::Unused
            },
        });
    }
    for prn in 1..=8 {
        rows.push(SatelliteUsage {
            identity: SatelliteIdentity {
                constellation: Constellation::Galileo,
                prn: Prn::new(prn),
            },
            membership: if prn <= 6 {
                SatelliteMembership::Used
            } else {
                SatelliteMembership::Unused
            },
        });
    }
    for prn in 1..=4 {
        rows.push(SatelliteUsage {
            identity: SatelliteIdentity {
                constellation: Constellation::Beidou,
                prn: Prn::new(prn),
            },
            membership: if prn <= 2 {
                SatelliteMembership::Used
            } else {
                SatelliteMembership::Unused
            },
        });
    }
    for prn in [193_u32, 194] {
        rows.push(SatelliteUsage {
            identity: SatelliteIdentity {
                constellation: Constellation::Qzss,
                prn: Prn::new(prn),
            },
            membership: if prn == 193 {
                SatelliteMembership::Used
            } else {
                SatelliteMembership::Unused
            },
        });
    }
    rows
}

fn observations_from_usage(rows: &[SatelliteUsage]) -> Vec<SatelliteObservation> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| SatelliteObservation {
            identity: row.identity,
            measurements: SatSample {
                elevation: Some(15.0 + (index % 60) as f32),
                azimuth: Some(((index * 11) % 360) as f32),
                snr: Some(Snr::new(38.0)),
            },
        })
        .collect()
}

fn bench_satellite_counts(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("satellite_counts");
    group.throughput(Throughput::Elements(1));

    for &shape in ReportShape::VARIANTS {
        let point = shape.nav_point();
        for &kind in CountKind::VARIANTS {
            for &scope in QueryScope::VARIANTS {
                let case = benchmark_case_name!("resolve", kind, scope, shape);
                let query_scope = scope.scope();
                let actual = match kind {
                    CountKind::Used => point.resolved_used_count(query_scope),
                    CountKind::Seen => point.resolved_seen_count(query_scope),
                };
                assert_eq!(
                    actual.map(|resolved| resolved.count),
                    Some(shape.expected_count(kind, scope)),
                    "{case} resolved count",
                );

                group.bench_function(&case, |bencher| match kind {
                    CountKind::Used => {
                        bencher.iter(|| hint::black_box(&point).resolved_used_count(query_scope))
                    }
                    CountKind::Seen => {
                        bencher.iter(|| hint::black_box(&point).resolved_seen_count(query_scope))
                    }
                });
            }
        }
    }

    group.finish();
}

fn bench_nearest_sky_evidence(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("nearest_sky_evidence");
    group.throughput(Throughput::Elements(1));
    let query_index = PointIdx::new(TRACK_POINTS / 2 + 2);

    for &placement in EvidencePlacement::VARIANTS {
        let track = placement.monotonic_track();
        for &geometry in GeometryAxis::VARIANTS {
            let case = benchmark_case_name!("nearest", geometry, placement);
            let checked = track.nearest_sky_evidence(query_index, geometry.geometry());
            match placement {
                EvidencePlacement::Nearby => {
                    let expected_point = PointIdx::new(TRACK_POINTS / 2);
                    assert_eq!(
                        checked.map(|found| found.point_index),
                        Some(expected_point),
                        "{case} matched point",
                    );
                    assert_eq!(
                        checked.map(|found| found.age.as_millis()),
                        Some(2_000 - i128::from(REPORT_OFFSET_MS)),
                        "{case} report age",
                    );
                }
                EvidencePlacement::AbsentNearby => {
                    assert!(checked.is_none(), "{case} has no report within max age");
                }
            }

            group.bench_function(&case, |bencher| {
                bencher.iter(|| {
                    hint::black_box(&track).nearest_sky_evidence(query_index, geometry.geometry())
                });
            });
        }
    }

    group.finish();
}

const BASE_UNIX_SECS: i64 = 1_748_000_000;
const TRACK_POINTS: usize = 50_000;
const REPORT_STRIDE: usize = 5;
const REPORT_OFFSET_MS: i64 = 200;

benchmark_entry_point!(bench_satellite_counts, bench_nearest_sky_evidence);
