//! Throughput of query run snapshotting, channel-source, windowed point, and
//! skip-heavy query evaluation.

#![expect(
    clippy::expect_used,
    reason = "benchmark setup and pre-measurement checks verify synthetic queries prepare and evaluate"
)]

use std::hint;
use std::sync::Arc;

use criterion::{BatchSize, Criterion, Throughput};
use geotrace_sdk_units::ChannelUnit;
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_query::{ChannelSchema, QueryMetric, TrackInput};
use gt_query_run::test_util::LoadedState;
use gt_query_run::{PreparedRun, QuerySession, RunResults, TrackProvider};
use gt_types::coordinates::{Latitude, Longitude};
use gt_types::satellites::{Constellation, Satellite, Satellites};
use gt_types::time_types::GpsTime;
use gt_types::tpv::TimePositionVelocity;
use gt_types::{Channel, FileIdx, LoadedFile, NavPoint, TrackIdx, TrackRef};
use jiff::{SignedDuration, Timestamp};
use uom::si::angle::degree;
use uom::si::f64::{Angle, Velocity};
use uom::si::velocity::meter_per_second;

#[derive(Clone, Copy)]
enum ChannelSampleCount {
    Samples10000,
    Samples2000,
}

impl ChannelSampleCount {
    const fn count(self) -> usize {
        match self {
            Self::Samples10000 => 10_000,
            Self::Samples2000 => 2_000,
        }
    }
}

impl WorkloadAxis for ChannelSampleCount {
    const VARIANTS: &'static [Self] = &[Self::Samples2000, Self::Samples10000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Samples10000 => "10000",
            Self::Samples2000 => "2000",
        }
    }
}

#[derive(Clone, Copy)]
enum WindowWorkload {
    CountChannel,
    CountMetric,
    DurationChannel,
    DurationMetric,
}

impl WindowWorkload {
    const fn query(self) -> &'static str {
        match self {
            Self::CountChannel => {
                "points | window 50 | where avg(norm(@accel)) > 0.5 g and max(@accel.x) > 0.5 g"
            }
            Self::CountMetric => {
                "points | window 100 | where avg(velocity) > 5 m/s and spread(velocity) < 20 m/s and std(velocity) < 10 m/s"
            }
            Self::DurationChannel => {
                "points | window 5 s | where avg(norm(@accel)) > 0.5 g and max(@accel.x) > 0.5 g"
            }
            Self::DurationMetric => {
                "points | window 10 s | where avg(velocity) > 5 m/s and spread(heading) < 90 deg and std(heading) < 45 deg"
            }
        }
    }
}

impl WorkloadAxis for WindowWorkload {
    const VARIANTS: &'static [Self] = &[
        Self::CountMetric,
        Self::DurationMetric,
        Self::CountChannel,
        Self::DurationChannel,
    ];

    fn case_label(self) -> &'static str {
        match self {
            Self::CountChannel => "count_channel",
            Self::CountMetric => "count_metric",
            Self::DurationChannel => "duration_channel",
            Self::DurationMetric => "duration_metric",
        }
    }
}

#[derive(Clone, Copy)]
enum SkipWorkload {
    MissingChannel,
    MissingMetrics,
}

impl WorkloadAxis for SkipWorkload {
    const VARIANTS: &'static [Self] = &[Self::MissingMetrics, Self::MissingChannel];

    fn case_label(self) -> &'static str {
        match self {
            Self::MissingChannel => "missing_channel",
            Self::MissingMetrics => "missing_metrics",
        }
    }
}

#[derive(Clone, Copy)]
enum SnapshotPointCount {
    Points10000,
    Points50000,
}

impl SnapshotPointCount {
    const fn count(self) -> usize {
        match self {
            Self::Points10000 => 10_000,
            Self::Points50000 => 50_000,
        }
    }
}

impl WorkloadAxis for SnapshotPointCount {
    const VARIANTS: &'static [Self] = &[Self::Points10000, Self::Points50000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Points10000 => "10000",
            Self::Points50000 => "50000",
        }
    }
}

fn benchmark_timestamp(offset_millis: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH
        + SignedDuration::from_secs(BASE_UNIX_SECS)
        + SignedDuration::from_millis(offset_millis)
}

fn synthetic_points(count: usize, step_millis: i64) -> Vec<NavPoint> {
    (0..count)
        .map(|index| {
            let phase = index as f64;
            let speed_mps = 12.0 + 3.0 * (phase * 0.05).sin();
            let heading_deg = (350.0 + phase * 0.5) % 360.0;
            let tpv = TimePositionVelocity::builder()
                .time(GpsTime::from_utc(benchmark_timestamp(
                    index as i64 * step_millis,
                )))
                .lat(Latitude::new(55.5 + phase * 1e-5))
                .lon(Longitude::new(12.25 + phase * 1e-5))
                .velocity(Velocity::new::<meter_per_second>(speed_mps))
                .heading(Angle::new::<degree>(heading_deg))
                .build();
            NavPoint::new(tpv, None)
        })
        .collect()
}

fn synthetic_accel_channel(count: usize, start: Timestamp, step: SignedDuration) -> Channel {
    let mut times = Vec::with_capacity(count);
    let mut values = Vec::with_capacity(count * 3);
    for index in 0..count {
        times.push(start + step * (index as i32));
        let burst = index % 5 == 0;
        let x = if burst { 1.6 } else { 0.2 };
        let y = 0.3 + 0.1 * ((index % 7) as f64);
        let z = 1.0;
        values.extend_from_slice(&[x, y, z]);
    }
    Channel {
        name: "accel".to_owned(),
        unit: Some(ChannelUnit::from_file_label("g")),
        period: None,
        description: None,
        components: vec!["x".to_owned(), "y".to_owned(), "z".to_owned()],
        times,
        boot_times: vec![None; count],
        values,
    }
}

fn synthetic_multi_constellation_points(
    count: usize,
    start: Timestamp,
    step: SignedDuration,
) -> Vec<NavPoint> {
    const CONSTELLATIONS: [Constellation; 4] = [
        Constellation::Gps,
        Constellation::Glonass,
        Constellation::Galileo,
        Constellation::Beidou,
    ];
    (0..count)
        .map(|index| {
            let phase = index as f64;
            let time = GpsTime::from_utc(start + step * (index as i32));
            let speed_mps = 12.0 + 3.0 * (phase * 0.05).sin();
            let heading_deg = (350.0 + phase * 0.5) % 360.0;
            let tpv = TimePositionVelocity::builder()
                .time(time)
                .lat(Latitude::new(55.5 + phase * 1e-5))
                .lon(Longitude::new(12.25 + phase * 1e-5))
                .velocity(Velocity::new::<meter_per_second>(speed_mps))
                .heading(Angle::new::<degree>(heading_deg))
                .build();
            let mut satellites = Vec::with_capacity(CONSTELLATIONS.len() * 6);
            for (constellation_idx, &constellation) in CONSTELLATIONS.iter().enumerate() {
                for slot in 0..6_u32 {
                    let prn = slot + 1;
                    let elevation = 15.0 + (slot as f32) * 11.0;
                    let azimuth =
                        ((constellation_idx as f32) * 90.0 + (slot as f32) * 14.0) % 360.0;
                    let snr = 32.0 + ((index as u32 + slot) % 12) as f32;
                    satellites.push(Satellite::new(
                        constellation,
                        prn,
                        Some(elevation),
                        Some(azimuth),
                        Some(snr),
                        slot < 4,
                    ));
                }
            }
            NavPoint::new(tpv, Some(Satellites::new(Some(time), None, satellites)))
        })
        .collect()
}

fn file_with_track_and_channel(points: Vec<NavPoint>, channel: Channel) -> LoadedFile {
    let mut track = gt_test_utils::loaded_track_with_points(points);
    track.channels = Arc::new(vec![channel]);
    gt_test_utils::loaded_file_with_tracks(vec![track])
}

fn prepare_run(state: &LoadedState, query: &str) -> (QuerySession, PreparedRun) {
    let mut session = QuerySession::new();
    session.set_text(query.to_owned());
    session.sync_checks(&state.schema());
    let prepared = session
        .start_run(state.inputs())
        .expect("benchmark query prepares");
    (session, prepared)
}

fn bench_channel_source(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("query_channel_source");
    group.sample_size(10);
    let query = "@accel | window 2 | where max(@accel.x) > 1 g | table max(@accel.x), min(@accel.y), avg(norm(@accel))";

    for &size in ChannelSampleCount::VARIANTS {
        let count = size.count();
        let points = synthetic_points(count / 10, 1_000);
        let channel = synthetic_accel_channel(
            count,
            benchmark_timestamp(0),
            SignedDuration::from_millis(100),
        );
        let state = LoadedState::of(file_with_track_and_channel(points, channel));
        let (mut session, prepared) = prepare_run(&state, query);

        let case = benchmark_case_name!("execute_channel", size);
        let outcome = prepared.execute();
        session.finish_run(outcome);
        let expected_matches = count / 5;
        assert!(
            matches!(
                session.results(),
                Some(RunResults::Channel(results))
                    if results.summary.match_count == expected_matches
                        && results.tracks.len() == 1
                        && results.tracks.first().is_some_and(|track| {
                            track.matches.len() == expected_matches
                                && track.matches.iter().all(|row| {
                                    row.aggregates.len() == 3
                                        && row.aggregates.iter().all(Option::is_some)
                                })
                        })
            ),
            "{case} returns expected channel matches and aggregates"
        );

        group.throughput(Throughput::Elements(count as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| hint::black_box(&prepared).execute());
        });
    }

    group.finish();
}

fn bench_windowed_points(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("query_windowed_points");
    group.sample_size(20);
    let points = synthetic_points(WINDOWED_POINT_COUNT, 100);
    let channel = synthetic_accel_channel(
        WINDOWED_POINT_COUNT,
        benchmark_timestamp(0),
        SignedDuration::from_millis(100),
    );
    let state = LoadedState::of(file_with_track_and_channel(points, channel));

    for &workload in WindowWorkload::VARIANTS {
        let (mut session, prepared) = prepare_run(&state, workload.query());
        let case = benchmark_case_name!("execute_windowed", workload);
        let outcome = prepared.execute();
        session.finish_run(outcome);
        assert!(
            matches!(
                session.results(),
                Some(RunResults::Points(results))
                    if results.queries.first().is_some_and(|panel_query| {
                        panel_query.summary.match_count > 0 && panel_query.summary.skipped == 0
                    })
            ),
            "{case} produces matches with zero skips"
        );

        group.throughput(Throughput::Elements(WINDOWED_POINT_COUNT as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| hint::black_box(&prepared).execute());
        });
    }

    group.finish();
}

fn bench_skip_heavy(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("query_skip_heavy");
    group.sample_size(20);
    let track_ref = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));

    for &workload in SkipWorkload::VARIANTS {
        let case = benchmark_case_name!("evaluate_skips", workload);
        match workload {
            SkipWorkload::MissingMetrics => {
                let points = synthetic_points(SKIP_METRIC_POINT_COUNT, 1_000);
                let provider = TrackProvider::new(&points, &[], None);
                let parsed = gt_query::parse("points | where eph < 5 m and hdop < 2 and pdop < 3")
                    .expect("missing-metrics query parses");
                let query = gt_query::check(&parsed, &ChannelSchema::new())
                    .expect("missing-metrics query checks");
                let inputs = [TrackInput {
                    track: track_ref,
                    provider: &provider,
                }];
                let output = gt_query::run(&query, &inputs);
                assert_eq!(output.summary.match_count, 0, "{case} zero matches");
                for metric in [QueryMetric::Eph, QueryMetric::Hdop, QueryMetric::Pdop] {
                    assert_eq!(
                        output.summary.skipped.get(&metric),
                        Some(&SKIP_METRIC_POINT_COUNT),
                        "{case} skip count for {metric}"
                    );
                }
                drop(output);

                group.throughput(Throughput::Elements(SKIP_METRIC_POINT_COUNT as u64));
                group.bench_function(&case, |bencher| {
                    bencher.iter_with_large_drop(|| {
                        gt_query::run(hint::black_box(&query), hint::black_box(&inputs))
                    });
                });
            }
            SkipWorkload::MissingChannel => {
                let points = synthetic_points(SKIP_CHANNEL_POINT_COUNT, 1_000);
                let channel = synthetic_accel_channel(
                    1,
                    benchmark_timestamp((SKIP_CHANNEL_POINT_COUNT as i64 + 10_000) * 1_000),
                    SignedDuration::from_secs(1),
                );
                let file = file_with_track_and_channel(points.clone(), channel.clone());
                let schema = gt_query_run::schema_from_files(&[file]);
                let channels = [channel];
                let provider = TrackProvider::new(&points, &channels, None);
                let parsed = gt_query::parse("points | window 10 | where max(@accel.x) > 1 g")
                    .expect("missing-channel query parses");
                let query =
                    gt_query::check(&parsed, &schema).expect("missing-channel query checks");
                let inputs = [TrackInput {
                    track: track_ref,
                    provider: &provider,
                }];
                let expected_skips = SKIP_CHANNEL_POINT_COUNT - 10 + 1;
                let output = gt_query::run(&query, &inputs);
                assert_eq!(output.summary.match_count, 0, "{case} zero matches");
                assert_eq!(
                    output.summary.skipped_channels.get("accel"),
                    Some(&expected_skips),
                    "{case} missing channel skip count"
                );
                drop(output);

                group.throughput(Throughput::Elements(SKIP_CHANNEL_POINT_COUNT as u64));
                group.bench_function(&case, |bencher| {
                    bencher.iter_with_large_drop(|| {
                        gt_query::run(hint::black_box(&query), hint::black_box(&inputs))
                    });
                });
            }
        }
    }

    group.finish();
}

fn bench_start_run(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("query_start_run");
    group.sample_size(20);
    let query = "points | where velocity > 5 m/s";

    for &size in SnapshotPointCount::VARIANTS {
        let total_points = size.count();
        let points_per_track = total_points / SNAPSHOT_TRACK_COUNT;
        let tracks = (0..SNAPSHOT_TRACK_COUNT)
            .map(|track_idx| {
                let start =
                    benchmark_timestamp(track_idx as i64 * (points_per_track as i64 + 600) * 1_000);
                let step = SignedDuration::from_secs(1);
                let points = synthetic_multi_constellation_points(points_per_track, start, step);
                let channel = synthetic_accel_channel(points_per_track, start, step);
                let mut track = gt_test_utils::loaded_track_with_points(points);
                track.channels = Arc::new(vec![channel]);
                track
            })
            .collect();
        let state = LoadedState::of(gt_test_utils::loaded_file_with_tracks(tracks));
        let schema = state.schema();
        let case = benchmark_case_name!("start_run", size);

        let mut check_session = QuerySession::new();
        check_session.set_text(query.to_owned());
        check_session.sync_checks(&schema);
        let prepared = check_session
            .start_run(state.inputs())
            .expect("benchmark query prepares");
        assert_eq!(
            prepared.track_count(),
            SNAPSHOT_TRACK_COUNT,
            "{case} snapshots every track"
        );
        let outcome = prepared.execute();
        check_session.finish_run(outcome);
        assert!(
            matches!(
                check_session.results(),
                Some(RunResults::Points(results))
                    if results.queries.first().is_some_and(|panel_query| {
                        panel_query.summary.match_count > 0 && panel_query.summary.skipped == 0
                    })
            ),
            "{case} evaluates snapshot with matches and zero skips"
        );

        group.throughput(Throughput::Elements(total_points as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_batched(
                || {
                    let mut session = QuerySession::new();
                    session.set_text(query.to_owned());
                    session.sync_checks(&schema);
                    session
                },
                |mut session| {
                    let prepared = session
                        .start_run(hint::black_box(state.inputs()))
                        .expect("benchmark query prepares");
                    (session, prepared)
                },
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

const BASE_UNIX_SECS: i64 = 1_748_000_000;
const SNAPSHOT_TRACK_COUNT: usize = 2;
const WINDOWED_POINT_COUNT: usize = 20_000;
const SKIP_METRIC_POINT_COUNT: usize = 50_000;
const SKIP_CHANNEL_POINT_COUNT: usize = 20_000;

benchmark_entry_point!(
    bench_channel_source,
    bench_windowed_points,
    bench_skip_heavy,
    bench_start_run
);
