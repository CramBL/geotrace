//! Throughput of SDK satellite projection, validation, recorder finish, codec I/O, and loader
//! conversion.

use std::hint;

use criterion::{BatchSize, Criterion, Throughput};
use geotrace_sdk::{
    Angle, Constellation, NavFile, NavFileBuilder, NavFix, NavFixTime, NavRecorder, Satellite,
    SatelliteCoverage, SatelliteEvidence, SatelliteReport, SatelliteScope,
};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use hdf5_pure::{AttrValue, FileBuilder};
use jiff::{SignedDuration, Timestamp};

#[derive(Clone, Copy)]
enum EvidenceLayout {
    PairedCounted,
    PairedUncounted,
    UnpairedCounted,
}

impl EvidenceLayout {
    fn evidence(self) -> SatelliteEvidence {
        let mut evidence =
            SatelliteEvidence::from(&satellite_report(NavFixTime::Receiver(base_time()), false));
        match self {
            Self::PairedUncounted => {}
            Self::PairedCounted => {
                for usage in &mut evidence.usage {
                    usage.reported_count = Some(TYPICAL_USED_SATELLITES as u32);
                }
                for observations in &mut evidence.observations {
                    observations.reported_count = Some(TYPICAL_SATELLITES as u32);
                }
            }
            Self::UnpairedCounted => {
                for usage in &mut evidence.usage {
                    usage.satellites.reverse();
                    usage.reported_count = Some(TYPICAL_USED_SATELLITES as u32);
                }
                for observations in &mut evidence.observations {
                    observations.reported_count = Some(TYPICAL_SATELLITES as u32);
                }
            }
        }
        evidence
    }
}

impl WorkloadAxis for EvidenceLayout {
    const VARIANTS: &'static [Self] = &[
        Self::PairedUncounted,
        Self::PairedCounted,
        Self::UnpairedCounted,
    ];

    fn case_label(self) -> &'static str {
        match self {
            Self::PairedCounted => "paired_counted",
            Self::PairedUncounted => "paired_uncounted",
            Self::UnpairedCounted => "unpaired_counted",
        }
    }
}

#[derive(Clone, Copy)]
enum ReportQuality {
    Clean,
    WithDuplicates,
}

impl ReportQuality {
    fn reports(self) -> Vec<SatelliteReport> {
        let start = base_time();
        let with_duplicates = matches!(self, Self::WithDuplicates);
        (0..WARNING_REPORTS)
            .map(|second| {
                satellite_report(
                    NavFixTime::Receiver(start + SignedDuration::from_secs(second as i64)),
                    with_duplicates,
                )
            })
            .collect()
    }

    const fn expected_warnings(self) -> usize {
        match self {
            Self::Clean => 0,
            Self::WithDuplicates => 1,
        }
    }
}

impl WorkloadAxis for ReportQuality {
    const VARIANTS: &'static [Self] = &[Self::Clean, Self::WithDuplicates];

    fn case_label(self) -> &'static str {
        match self {
            Self::Clean => "clean_32",
            Self::WithDuplicates => "duplicates_32",
        }
    }
}

#[derive(Clone, Copy)]
enum RecordingWorkload {
    FixesOnly,
    HostReports,
    ReceiverReports,
}

impl RecordingWorkload {
    fn populate_recorder(fixes: &[NavFix], reports: &[SatelliteReport]) -> NavRecorder {
        let mut recorder = NavFileBuilder::new().open();
        for &fix in fixes {
            recorder.add_nav_fix(fix);
        }
        for report in reports {
            recorder.add_satellite_report(report.clone());
        }
        recorder
    }

    fn build_inputs(self) -> (Vec<NavFix>, Vec<SatelliteReport>) {
        let start = base_time();
        let mut fixes = Vec::with_capacity(RECORDING_FIXES);
        let mut reports = Vec::new();
        if !matches!(self, Self::FixesOnly) {
            reports.reserve(RECORDING_FIXES);
        }
        for second in 0..RECORDING_FIXES {
            let gps = start + SignedDuration::from_secs(second as i64);
            let sys = gps + SignedDuration::from_secs(HOST_CLOCK_OFFSET_SECS);
            let fix_time = match self {
                Self::FixesOnly | Self::ReceiverReports => NavFixTime::Receiver(gps),
                Self::HostReports => NavFixTime::Both { gps, sys },
            };
            fixes.push(
                NavFix::builder()
                    .time(fix_time)
                    .lat(Angle::degrees(55.0 + second as f64 * 1e-5))
                    .lon(Angle::degrees(12.0 + second as f64 * 1e-5))
                    .heading(Angle::degrees(45.0))
                    .build(),
            );
            match self {
                Self::FixesOnly => {}
                Self::ReceiverReports => {
                    reports.push(satellite_report(NavFixTime::Receiver(gps), false));
                }
                Self::HostReports => {
                    reports.push(satellite_report(NavFixTime::Host(sys), false));
                }
            }
        }
        (fixes, reports)
    }
}

impl WorkloadAxis for RecordingWorkload {
    const VARIANTS: &'static [Self] = &[Self::FixesOnly, Self::ReceiverReports, Self::HostReports];

    fn case_label(self) -> &'static str {
        match self {
            Self::FixesOnly => "fixes_only",
            Self::HostReports => "host_reports",
            Self::ReceiverReports => "receiver_reports",
        }
    }
}

#[derive(Clone, Copy)]
enum CodecOperation {
    ReadV2,
    ReadV3,
    WriteV3,
}

impl WorkloadAxis for CodecOperation {
    const VARIANTS: &'static [Self] = &[Self::WriteV3, Self::ReadV3, Self::ReadV2];

    fn case_label(self) -> &'static str {
        match self {
            Self::ReadV2 => "read_v2",
            Self::ReadV3 => "read_v3",
            Self::WriteV3 => "write_v3",
        }
    }
}

#[derive(Clone, Copy)]
enum LoaderInput {
    CleanV3,
    RepeatedRowsV3,
}

impl LoaderInput {
    #[expect(
        clippy::expect_used,
        reason = "benchmark setup fails immediately if synthetic v3 bytes fail to encode"
    )]
    fn gtd_bytes(self) -> Vec<u8> {
        let nav_file = build_nav_file(CODEC_FIXES, matches!(self, Self::RepeatedRowsV3));
        let mut bytes = Vec::new();
        nav_file
            .write(&mut bytes)
            .expect("synthetic v3 recording writes");
        bytes
    }

    const fn expected_warning_count(self) -> usize {
        match self {
            Self::CleanV3 => 0,
            Self::RepeatedRowsV3 => 2,
        }
    }
}

impl WorkloadAxis for LoaderInput {
    const VARIANTS: &'static [Self] = &[Self::CleanV3, Self::RepeatedRowsV3];

    fn case_label(self) -> &'static str {
        match self {
            Self::CleanV3 => "clean_v3",
            Self::RepeatedRowsV3 => "repeated_rows_v3",
        }
    }
}

fn base_time() -> Timestamp {
    Timestamp::from_second(BASE_UNIX_SECS).unwrap_or(Timestamp::UNIX_EPOCH)
}

fn satellite_report(time: NavFixTime, with_duplicates: bool) -> SatelliteReport {
    let mut tracked = Vec::with_capacity(TYPICAL_SATELLITES + usize::from(with_duplicates) * 2);
    for prn in 1..=10 {
        tracked.push(
            Satellite::builder()
                .constellation(Constellation::Gps)
                .prn(prn)
                .in_fix(prn <= 7)
                .elevation(15.0 + prn as f32 * 5.0)
                .azimuth(prn as f32 * 30.0)
                .snr(38.0 + (prn % 5) as f32)
                .build(),
        );
    }
    for prn in 1..=8 {
        tracked.push(
            Satellite::builder()
                .constellation(Constellation::Glonass)
                .prn(prn)
                .in_fix(prn <= 5)
                .elevation(20.0 + prn as f32 * 5.0)
                .azimuth(prn as f32 * 35.0)
                .snr(35.0 + (prn % 4) as f32)
                .build(),
        );
    }
    for prn in 1..=8 {
        tracked.push(
            Satellite::builder()
                .constellation(Constellation::Galileo)
                .prn(prn)
                .in_fix(prn <= 6)
                .elevation(18.0 + prn as f32 * 6.0)
                .azimuth(prn as f32 * 40.0)
                .snr(36.0 + (prn % 6) as f32)
                .build(),
        );
    }
    for prn in 1..=4 {
        tracked.push(
            Satellite::builder()
                .constellation(Constellation::Beidou)
                .prn(prn)
                .in_fix(prn <= 2)
                .elevation(25.0 + prn as f32 * 7.0)
                .azimuth(prn as f32 * 50.0)
                .snr(34.0 + prn as f32)
                .build(),
        );
    }
    for prn in 1..=2 {
        tracked.push(
            Satellite::builder()
                .constellation(Constellation::Qzss)
                .prn(prn)
                .in_fix(prn == 1)
                .elevation(45.0 + prn as f32 * 5.0)
                .azimuth(170.0 + prn as f32 * 10.0)
                .snr(40.0)
                .build(),
        );
    }
    if with_duplicates {
        tracked.push(
            Satellite::builder()
                .constellation(Constellation::Gps)
                .prn(7)
                .in_fix(true)
                .elevation(50.0)
                .azimuth(210.0)
                .snr(41.0)
                .build(),
        );
        tracked.push(
            Satellite::builder()
                .constellation(Constellation::Galileo)
                .prn(3)
                .in_fix(false)
                .elevation(36.0)
                .azimuth(120.0)
                .snr(32.0)
                .build(),
        );
    }
    SatelliteReport {
        time,
        boot_time: None,
        tracked,
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if synthetic recordings fail to build"
)]
fn build_nav_file(fix_count: usize, with_duplicates: bool) -> NavFile {
    let start = base_time();
    let mut recorder = NavFileBuilder::new().with_scrubbed_provenance().open();
    for second in 0..fix_count {
        let time = start + SignedDuration::from_secs(second as i64);
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Receiver(time))
                .lat(Angle::degrees(55.0 + second as f64 * 1e-5))
                .lon(Angle::degrees(12.0 + second as f64 * 1e-5))
                .heading(Angle::degrees(45.0))
                .build(),
        );
        recorder.add_satellite_report(satellite_report(
            NavFixTime::Receiver(time),
            with_duplicates,
        ));
    }
    recorder
        .finish()
        .expect("synthetic recording finishes cleanly")
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if synthetic v2 bytes fail to encode"
)]
fn build_v2_gtd_bytes(fix_count: usize) -> Vec<u8> {
    let start = base_time();
    let template = satellite_report(NavFixTime::Receiver(start), false);
    let total_rows = fix_count * template.tracked.len();
    let mut times_i64 = Vec::with_capacity(fix_count);
    let mut gps_times_u64 = Vec::with_capacity(fix_count);
    let mut lats = Vec::with_capacity(fix_count);
    let mut lons = Vec::with_capacity(fix_count);
    let mut nav_point_indices = Vec::with_capacity(fix_count);
    let mut sat_report_indices = Vec::with_capacity(total_rows);
    let mut constellations = Vec::with_capacity(total_rows);
    let mut prns = Vec::with_capacity(total_rows);
    let mut in_fix = Vec::with_capacity(total_rows);
    let mut elevations = Vec::with_capacity(total_rows);
    let mut azimuths = Vec::with_capacity(total_rows);
    let mut snrs = Vec::with_capacity(total_rows);

    for second in 0..fix_count {
        let micros = (start + SignedDuration::from_secs(second as i64)).as_microsecond();
        times_i64.push(micros);
        gps_times_u64.push(micros.cast_unsigned());
        lats.push(55.0 + second as f64 * 1e-5);
        lons.push(12.0 + second as f64 * 1e-5);
        nav_point_indices.push(second as u64);
        for sat in &template.tracked {
            sat_report_indices.push(second as u64);
            constellations.push(sat.constellation.wire_code());
            prns.push(sat.prn);
            in_fix.push(u8::from(sat.in_fix));
            elevations.push(sat.elevation.unwrap_or(f32::NAN));
            azimuths.push(sat.azimuth.unwrap_or(f32::NAN));
            snrs.push(sat.snr.unwrap_or(f32::NAN));
        }
    }

    let point_shape = [fix_count as u64];
    let row_shape = [total_rows as u64];
    let mut builder = FileBuilder::new();
    builder.set_attr("geotrace_version", AttrValue::String("2".to_owned()));

    let mut nav_points = builder.create_group("nav_points");
    nav_points
        .create_dataset("time")
        .with_data::<i64>(&times_i64)
        .with_shape(&point_shape);
    nav_points
        .create_dataset("gps_time_us")
        .with_data::<u64>(&gps_times_u64)
        .with_shape(&point_shape);
    nav_points
        .create_dataset("sys_time_us")
        .with_data::<u64>(&vec![u64::MAX; fix_count])
        .with_shape(&point_shape);
    nav_points
        .create_dataset("lat")
        .with_data::<f64>(&lats)
        .with_shape(&point_shape);
    nav_points
        .create_dataset("lon")
        .with_data::<f64>(&lons)
        .with_shape(&point_shape);
    nav_points
        .create_dataset("heading")
        .with_data::<f64>(&vec![45.0; fix_count])
        .with_shape(&point_shape);
    nav_points
        .create_dataset("speed_mps")
        .with_data::<f64>(&vec![f64::NAN; fix_count])
        .with_shape(&point_shape);
    nav_points
        .create_dataset("eph_m")
        .with_data::<f64>(&vec![f64::NAN; fix_count])
        .with_shape(&point_shape);
    builder.add_group(nav_points.finish());

    let mut sat_reports = builder.create_group("sat_reports");
    sat_reports
        .create_dataset("nav_point_idx")
        .with_data::<u64>(&nav_point_indices)
        .with_shape(&point_shape);
    sat_reports
        .create_dataset("gps_time_us")
        .with_data::<u64>(&gps_times_u64)
        .with_shape(&point_shape);
    sat_reports
        .create_dataset("sys_time_us")
        .with_data::<u64>(&vec![u64::MAX; fix_count])
        .with_shape(&point_shape);
    builder.add_group(sat_reports.finish());

    let mut tracked_sats = builder.create_group("tracked_sats");
    tracked_sats
        .create_dataset("sat_report_idx")
        .with_data::<u64>(&sat_report_indices)
        .with_shape(&row_shape);
    tracked_sats
        .create_dataset("constellation")
        .with_data::<u8>(&constellations)
        .with_shape(&row_shape);
    tracked_sats
        .create_dataset("prn")
        .with_data::<u32>(&prns)
        .with_shape(&row_shape);
    tracked_sats
        .create_dataset("in_fix")
        .with_data::<u8>(&in_fix)
        .with_shape(&row_shape);
    tracked_sats
        .create_dataset("elevation")
        .with_data::<f32>(&elevations)
        .with_shape(&row_shape);
    tracked_sats
        .create_dataset("azimuth")
        .with_data::<f32>(&azimuths)
        .with_shape(&row_shape);
    tracked_sats
        .create_dataset("snr")
        .with_data::<f32>(&snrs)
        .with_shape(&row_shape);
    builder.add_group(tracked_sats.finish());

    builder.finish().expect("synthetic v2 file encodes")
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies legacy_report projection"
)]
fn bench_legacy_report(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("sdk_legacy_report");
    group.throughput(Throughput::Elements(1));

    for &layout in EvidenceLayout::VARIANTS {
        let evidence = layout.evidence();
        let case = benchmark_case_name!("legacy_report", layout);
        let projected = evidence
            .legacy_report()
            .expect("complete global pair projects to legacy report");
        assert_eq!(
            projected.tracked.len(),
            TYPICAL_SATELLITES,
            "{case} tracked count"
        );
        assert_eq!(
            projected.tracked.iter().filter(|sat| sat.in_fix).count(),
            TYPICAL_USED_SATELLITES,
            "{case} used count"
        );

        group.bench_function(&case, |bencher| {
            bencher.iter(|| hint::black_box(&evidence).legacy_report());
        });
    }

    group.finish();
}

fn bench_collect_satellite_warnings(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("sdk_satellite_warnings");
    group.throughput(Throughput::Elements(WARNING_REPORTS as u64));

    for &quality in ReportQuality::VARIANTS {
        let reports = quality.reports();
        let case = benchmark_case_name!("warnings", quality);
        let warnings = geotrace_sdk::collect_satellite_warnings(&reports);
        assert_eq!(
            warnings.len(),
            quality.expected_warnings(),
            "{case} warning count"
        );
        if matches!(quality, ReportQuality::WithDuplicates) {
            assert_eq!(
                warnings.first().map(|warning| warning.count),
                Some(WARNING_REPORTS as u32),
                "{case} duplicate report count"
            );
        }

        group.bench_function(&case, |bencher| {
            bencher.iter(|| geotrace_sdk::collect_satellite_warnings(hint::black_box(&reports)));
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies recorder finish output"
)]
fn bench_recorder_finish(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("sdk_recorder_finish");
    group.sample_size(20);
    group.throughput(Throughput::Elements(RECORDING_FIXES as u64));

    for &workload in RecordingWorkload::VARIANTS {
        let (fixes, reports) = workload.build_inputs();
        let case = benchmark_case_name!("finish", workload);
        let nav_file = RecordingWorkload::populate_recorder(&fixes, &reports)
            .finish()
            .expect("synthetic recording finishes");
        assert_eq!(
            nav_file.nav_points().len(),
            RECORDING_FIXES,
            "{case} nav point count"
        );
        let expected_satellites = if matches!(workload, RecordingWorkload::FixesOnly) {
            0
        } else {
            TYPICAL_SATELLITES
        };
        assert_eq!(
            nav_file
                .nav_points()
                .first()
                .and_then(|point| point.satellites().as_ref())
                .map_or(0, |report| report.tracked.len()),
            expected_satellites,
            "{case} first point satellites"
        );
        drop(nav_file);

        group.bench_function(&case, |bencher| {
            bencher.iter_batched(
                || RecordingWorkload::populate_recorder(&fixes, &reports),
                |recorder| recorder.finish(),
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies codec round-trip output"
)]
fn bench_satellite_codec(criterion: &mut Criterion) {
    let v3_file = build_nav_file(CODEC_FIXES, false);
    let mut v3_bytes = Vec::new();
    v3_file
        .write(&mut v3_bytes)
        .expect("v3 fixture writes cleanly");
    let v2_bytes = build_v2_gtd_bytes(CODEC_FIXES);

    let mut group = criterion.benchmark_group("sdk_satellite_codec");
    group.sample_size(20);
    group.throughput(Throughput::Elements(CODEC_FIXES as u64));

    for &operation in CodecOperation::VARIANTS {
        let case = benchmark_case_name!("codec", operation);
        match operation {
            CodecOperation::WriteV3 => {
                let mut check = Vec::new();
                v3_file.write(&mut check).expect("v3 write succeeds");
                assert_eq!(check.len(), v3_bytes.len(), "{case} byte length");
                group.bench_function(&case, |bencher| {
                    bencher.iter_with_large_drop(|| {
                        let mut out = Vec::with_capacity(v3_bytes.len());
                        hint::black_box(&v3_file)
                            .write(&mut out)
                            .expect("v3 write succeeds");
                        out
                    });
                });
            }
            CodecOperation::ReadV3 => {
                let decoded = NavFile::read(v3_bytes.as_slice()).expect("v3 read succeeds");
                assert_eq!(decoded.nav_points().len(), CODEC_FIXES, "{case} points");
                assert_eq!(
                    decoded
                        .nav_points()
                        .first()
                        .and_then(|point| point.satellites().as_ref())
                        .map(|report| report.tracked.len()),
                    Some(TYPICAL_SATELLITES),
                    "{case} first report satellites"
                );
                assert_eq!(
                    decoded
                        .nav_points()
                        .first()
                        .and_then(|point| point.satellite_evidence().usage.first())
                        .map(|report| (&report.scope, report.coverage)),
                    Some((&SatelliteScope::Global, SatelliteCoverage::Complete)),
                    "{case} usage metadata"
                );
                drop(decoded);

                group.bench_function(&case, |bencher| {
                    bencher.iter_with_large_drop(|| {
                        NavFile::read(hint::black_box(v3_bytes.as_slice()))
                    });
                });
            }
            CodecOperation::ReadV2 => {
                let decoded = NavFile::read(v2_bytes.as_slice()).expect("v2 read succeeds");
                assert_eq!(decoded.nav_points().len(), CODEC_FIXES, "{case} points");
                assert_eq!(
                    decoded
                        .nav_points()
                        .first()
                        .and_then(|point| point.satellites().as_ref())
                        .map(|report| report.tracked.len()),
                    Some(TYPICAL_SATELLITES),
                    "{case} first report satellites"
                );
                drop(decoded);

                group.bench_function(&case, |bencher| {
                    bencher.iter_with_large_drop(|| {
                        NavFile::read(hint::black_box(v2_bytes.as_slice()))
                    });
                });
            }
        }
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies loader conversion output"
)]
fn bench_loader_satellites(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("loader_satellites");
    group.sample_size(20);
    group.throughput(Throughput::Elements(CODEC_FIXES as u64));

    for &input in LoaderInput::VARIANTS {
        let bytes = input.gtd_bytes();
        let case = benchmark_case_name!("load", input);
        let loaded =
            gt_loader::load_bytes(&bytes, "bench.gtd".to_owned()).expect("fixture bytes load");
        assert_eq!(loaded.tracks.len(), 1, "{case} track count");
        let track = loaded.tracks.first().expect("one loaded track");
        assert_eq!(track.points.len(), CODEC_FIXES, "{case} point count");
        assert_eq!(
            track
                .points
                .first()
                .and_then(|point| point.satellites.as_ref())
                .map(|satellites| satellites.satellite_count()),
            Some(TYPICAL_SATELLITES as u32),
            "{case} merged satellite count"
        );
        assert_eq!(
            loaded.load_warnings.len(),
            input.expected_warning_count(),
            "{case} warning count"
        );
        drop(loaded);

        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| {
                gt_loader::load_bytes(hint::black_box(&bytes), "bench.gtd".to_owned())
            });
        });
    }

    group.finish();
}

const BASE_UNIX_SECS: i64 = 1_748_000_000;
const HOST_CLOCK_OFFSET_SECS: i64 = 100;
const TYPICAL_SATELLITES: usize = 32;
const TYPICAL_USED_SATELLITES: usize = 21;
const WARNING_REPORTS: usize = 2_000;
const RECORDING_FIXES: usize = 2_000;
const CODEC_FIXES: usize = 2_000;

benchmark_entry_point!(
    bench_legacy_report,
    bench_collect_satellite_warnings,
    bench_recorder_finish,
    bench_satellite_codec,
    bench_loader_satellites,
);
