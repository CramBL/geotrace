#![expect(
    clippy::panic_in_result_fn,
    reason = "test functions mix ? propagation with assertions"
)]

use std::error::Error as StdError;

use geotrace_sdk::{
    Angle, BootTime, Constellation, DebugTimeRepair, Error, NavFile, NavFileBuilder,
    NavFileOpenMode, NavFix, NavFixTime, Satellite, SatelliteCoverage, SatelliteEvidence,
    SatelliteIdentity, SatelliteMembership, SatelliteObservation, SatelliteObservationReport,
    SatelliteReport, SatelliteScope, SatelliteUsage, SatelliteUsageReport, SignedDuration,
};
use geotrace_sdk_test_util::{self as test_util, BootColumnFixture};
use hdf5_pure::{AttrValue, DatatypeByteOrder, File, FileBuilder};
use proptest::prelude::*;
use rstest::rstest;

#[derive(Clone, Copy)]
enum ReportTable {
    Observation,
    Usage,
}

impl ReportTable {
    const fn group_name(self) -> &'static str {
        match self {
            Self::Usage => "satellite_usage_reports",
            Self::Observation => "satellite_observation_reports",
        }
    }

    const fn rows_group_name(self) -> &'static str {
        match self {
            Self::Usage => "satellite_usage",
            Self::Observation => "satellite_observations",
        }
    }
}

fn fix_at(offset_secs: i64) -> NavFix {
    NavFix::builder()
        .time(NavFixTime::Receiver(test_util::t_s(offset_secs)))
        .lat(Angle::degrees(55.0))
        .lon(Angle::degrees(12.0))
        .build()
}

fn usage_report(time: NavFixTime, boot_micros: u64) -> SatelliteUsageReport {
    SatelliteUsageReport::builder()
        .time(time)
        .maybe_boot_time(BootTime::from_micros(boot_micros).ok())
        .scope(SatelliteScope::Global)
        .coverage(SatelliteCoverage::Complete)
        .satellites(vec![SatelliteUsage::new(
            SatelliteIdentity::new(Constellation::Gps, 7),
            SatelliteMembership::Used,
        )])
        .build()
}

fn observation_report(time: NavFixTime, boot_micros: u64) -> SatelliteObservationReport {
    SatelliteObservationReport::builder()
        .time(time)
        .maybe_boot_time(BootTime::from_micros(boot_micros).ok())
        .scope(SatelliteScope::Global)
        .coverage(SatelliteCoverage::Complete)
        .satellites(vec![
            SatelliteObservation::builder()
                .identity(SatelliteIdentity::new(Constellation::Gps, 7))
                .snr(42.0)
                .build(),
        ])
        .build()
}

#[derive(Clone, Copy)]
enum BootColumnEntry<'a> {
    Absent,
    Dataset(&'a BootColumnFixture),
    Subgroup,
}

fn file_with_report_boot_column(
    table: ReportTable,
    entry: BootColumnEntry<'_>,
) -> Result<Vec<u8>, Box<dyn StdError>> {
    let source = File::from_bytes(test_util::to_bytes(
        &test_util::recorder_with_one_fix().finish()?,
    )?)?;
    let mut file = FileBuilder::new();
    file.set_attr("geotrace_version", AttrValue::String("3".into()));
    let source_nav = source.group("nav_points")?;
    let mut nav = file.create_group("nav_points");
    for name in source_nav.datasets()? {
        let column = source_nav.dataset(&name)?;
        nav.create_dataset(&name)
            .with_raw_data(column.datatype()?, column.read_raw()?, 1)
            .with_shape(&[1]);
    }
    file.add_group(nav.finish());

    let time_us = test_util::base().as_microsecond().cast_unsigned();
    let mut reports = file.create_group(table.group_name());
    for (name, data) in [
        ("nav_point_idx", vec![0_u64]),
        ("gps_time_us", vec![time_us]),
        ("sys_time_us", vec![u64::MAX]),
    ] {
        reports
            .create_dataset(name)
            .with_data::<u64>(&data)
            .with_shape(&[1]);
    }
    for (name, data) in [("scope", vec![0_u32]), ("reported_count", vec![0_u32])] {
        reports
            .create_dataset(name)
            .with_data::<u32>(&data)
            .with_shape(&[1]);
    }
    for (name, data) in [
        ("coverage", vec![0_u8]),
        ("reported_count_present", vec![0_u8]),
    ] {
        reports
            .create_dataset(name)
            .with_data::<u8>(&data)
            .with_shape(&[1]);
    }
    match entry {
        BootColumnEntry::Absent => {}
        BootColumnEntry::Dataset(fixture) => fixture.write_into(&mut reports)?,
        BootColumnEntry::Subgroup => {
            let subgroup = reports.create_group("boot_time_us");
            reports.add_group(subgroup.finish());
        }
    }
    file.add_group(reports.finish());

    let mut rows = file.create_group(table.rows_group_name());
    rows.create_dataset("report_idx")
        .with_data::<u64>(&[])
        .with_shape(&[0]);
    rows.create_dataset("constellation")
        .with_data::<u8>(&[])
        .with_shape(&[0]);
    rows.create_dataset("prn")
        .with_data::<u32>(&[])
        .with_shape(&[0]);
    match table {
        ReportTable::Usage => {
            rows.create_dataset("membership")
                .with_data::<u8>(&[])
                .with_shape(&[0]);
        }
        ReportTable::Observation => {
            for name in ["elevation", "azimuth", "snr"] {
                rows.create_dataset(name)
                    .with_data::<f32>(&[])
                    .with_shape(&[0]);
            }
        }
    }
    file.add_group(rows.finish());

    Ok(file.finish()?)
}

#[test]
fn satellite_report_boot_readings_round_trip() -> Result<(), Box<dyn StdError>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add(fix_at(10));
    recorder.add(usage_report(NavFixTime::Receiver(test_util::t_s(0)), 0));
    recorder.add(usage_report(
        NavFixTime::Receiver(test_util::t_s(0)),
        u64::MAX - 1,
    ));
    recorder.add(usage_report(
        NavFixTime::Receiver(test_util::t_s(0)),
        u64::MAX,
    ));
    recorder.add(observation_report(
        NavFixTime::Receiver(test_util::t_s(0)),
        u64::MAX,
    ));
    recorder.add(observation_report(
        NavFixTime::Receiver(test_util::t_s(0)),
        0,
    ));
    recorder.add(observation_report(
        NavFixTime::Receiver(test_util::t_s(0)),
        u64::MAX - 1,
    ));
    recorder.add(
        SatelliteReport::builder()
            .time(NavFixTime::Receiver(test_util::t_s(10)))
            .boot_time(BootTime::from_micros(55_000)?)
            .tracked(vec![
                Satellite::builder()
                    .constellation(Constellation::Gps)
                    .prn(7)
                    .in_fix(true)
                    .snr(42.0)
                    .build(),
            ])
            .build(),
    );

    let original = recorder.finish()?;
    let bytes = test_util::to_bytes(&original)?;
    let decoded = NavFile::read(bytes.as_slice())?;
    assert!(original.equals_ignoring_build_provenance(&decoded));

    let first = decoded.nav_points()[0].satellite_evidence();
    let usage_readings: Vec<_> = first
        .usage
        .iter()
        .map(|report| report.boot_time.map(BootTime::as_micros))
        .collect();
    let obs_readings: Vec<_> = first
        .observations
        .iter()
        .map(|report| report.boot_time.map(BootTime::as_micros))
        .collect();
    assert_eq!(usage_readings, vec![Some(0), Some(u64::MAX - 1), None]);
    assert_eq!(obs_readings, vec![None, Some(0), Some(u64::MAX - 1)]);

    let second = &decoded.nav_points()[1];
    assert_eq!(
        second
            .satellites()
            .as_ref()
            .and_then(|report| report.boot_time)
            .map(BootTime::as_micros),
        Some(55_000)
    );
    assert_eq!(
        second.satellite_evidence().usage[0]
            .boot_time
            .map(BootTime::as_micros),
        Some(55_000)
    );
    assert_eq!(
        second.satellite_evidence().observations[0]
            .boot_time
            .map(BootTime::as_micros),
        Some(55_000)
    );

    let file = File::from_bytes(bytes)?;
    for (group_name, expected) in [
        (
            "satellite_usage_reports",
            vec![0, u64::MAX - 1, u64::MAX, 55_000],
        ),
        (
            "satellite_observation_reports",
            vec![u64::MAX, 0, u64::MAX - 1, 55_000],
        ),
    ] {
        let column = file.group(group_name)?.dataset("boot_time_us")?;
        assert_eq!(column.read::<u64>()?, expected);
        assert_eq!(column.shape()?, vec![4]);
        assert_eq!(
            column.attrs()?.get("units").and_then(AttrValue::as_str),
            Some("microseconds since boot")
        );
        assert_eq!(
            column
                .attrs()?
                .get("absent_sentinel")
                .and_then(AttrValue::as_str),
            Some("u64::MAX")
        );
    }
    Ok(())
}

#[rstest]
#[case::both_absent(u64::MAX, u64::MAX, false, false)]
#[case::usage_only(123, u64::MAX, true, false)]
#[case::observations_only(u64::MAX, 456, false, true)]
fn all_absent_boot_column_is_omitted_per_report_table(
    #[case] usage_boot: u64,
    #[case] obs_boot: u64,
    #[case] expect_usage_dataset: bool,
    #[case] expect_obs_dataset: bool,
) -> Result<(), Box<dyn StdError>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add(usage_report(
        NavFixTime::Receiver(test_util::t_s(0)),
        usage_boot,
    ));
    recorder.add(observation_report(
        NavFixTime::Receiver(test_util::t_s(0)),
        obs_boot,
    ));

    let original = recorder.finish()?;
    let bytes = test_util::to_bytes(&original)?;
    let file = File::from_bytes(bytes.clone())?;
    assert_eq!(
        file.group("satellite_usage_reports")?
            .datasets()?
            .contains(&"boot_time_us".to_owned()),
        expect_usage_dataset
    );
    assert_eq!(
        file.group("satellite_observation_reports")?
            .datasets()?
            .contains(&"boot_time_us".to_owned()),
        expect_obs_dataset
    );

    let decoded = NavFile::read(bytes.as_slice())?;
    assert!(original.equals_ignoring_build_provenance(&decoded));
    Ok(())
}

#[rstest]
#[case::usage(ReportTable::Usage)]
#[case::observation(ReportTable::Observation)]
fn a_file_without_satellite_boot_column_decodes_as_absent(
    #[case] table: ReportTable,
) -> Result<(), Box<dyn StdError>> {
    let bytes = file_with_report_boot_column(table, BootColumnEntry::Absent)?;
    let decoded = NavFile::read(bytes.as_slice())?;
    let evidence = decoded.nav_points()[0].satellite_evidence();
    match table {
        ReportTable::Usage => {
            assert_eq!(evidence.usage.len(), 1);
            assert_eq!(evidence.usage[0].boot_time, None);
        }
        ReportTable::Observation => {
            assert_eq!(evidence.observations.len(), 1);
            assert_eq!(evidence.observations[0].boot_time, None);
        }
    }
    Ok(())
}

#[test]
fn legacy_sat_reports_file_decodes_boot_time_as_absent() -> Result<(), Box<dyn StdError>> {
    let mut file = FileBuilder::new();
    file.set_attr("geotrace_version", AttrValue::String("2".into()));
    test_util::add_nav_points_group_of_one_fix(&mut file);

    let time_us = test_util::base().as_microsecond().cast_unsigned();
    let mut reports = file.create_group("sat_reports");
    reports
        .create_dataset("nav_point_idx")
        .with_data::<u64>(&[0])
        .with_shape(&[1]);
    reports
        .create_dataset("gps_time_us")
        .with_data::<u64>(&[time_us])
        .with_shape(&[1]);
    reports
        .create_dataset("sys_time_us")
        .with_data::<u64>(&[u64::MAX])
        .with_shape(&[1]);
    file.add_group(reports.finish());

    let mut tracked = file.create_group("tracked_sats");
    tracked
        .create_dataset("sat_report_idx")
        .with_data::<u64>(&[0])
        .with_shape(&[1]);
    tracked
        .create_dataset("constellation")
        .with_data::<u8>(&[0])
        .with_shape(&[1]);
    tracked
        .create_dataset("prn")
        .with_data::<u32>(&[7])
        .with_shape(&[1]);
    tracked
        .create_dataset("in_fix")
        .with_data::<u8>(&[1])
        .with_shape(&[1]);
    for name in ["elevation", "azimuth", "snr"] {
        tracked
            .create_dataset(name)
            .with_data::<f32>(&[f32::NAN])
            .with_shape(&[1]);
    }
    file.add_group(tracked.finish());

    let bytes = file.finish()?;
    let decoded = NavFile::read(bytes.as_slice())?;
    let point = &decoded.nav_points()[0];
    assert_eq!(point.satellites().as_ref().and_then(|r| r.boot_time), None);
    assert_eq!(point.satellite_evidence().usage[0].boot_time, None);
    assert_eq!(point.satellite_evidence().observations[0].boot_time, None);
    Ok(())
}

#[rstest]
#[case::usage_rank(ReportTable::Usage, BootColumnFixture { shape: vec![1, 1], ..Default::default() })]
#[case::usage_length(ReportTable::Usage, BootColumnFixture { shape: vec![2], values: vec![0, 1], ..Default::default() })]
#[case::observation_rank(ReportTable::Observation, BootColumnFixture { shape: vec![1, 1], ..Default::default() })]
#[case::observation_length(ReportTable::Observation, BootColumnFixture { shape: vec![2], values: vec![0, 1], ..Default::default() })]
fn malformed_satellite_boot_column_shape_is_rejected(
    #[case] table: ReportTable,
    #[case] fixture: BootColumnFixture,
) -> Result<(), Box<dyn StdError>> {
    let bytes = file_with_report_boot_column(table, BootColumnEntry::Dataset(&fixture))?;
    let error = NavFile::read(bytes.as_slice()).unwrap_err();
    assert!(matches!(
        error,
        Error::InvalidDatasetShape {
            group,
            dataset: "boot_time_us",
            expected,
            actual,
        } if group == table.group_name() && expected == vec![1] && actual == fixture.shape
    ));
    Ok(())
}

#[rstest]
#[case::usage(ReportTable::Usage)]
#[case::observation(ReportTable::Observation)]
fn signed_satellite_boot_column_is_rejected(
    #[case] table: ReportTable,
) -> Result<(), Box<dyn StdError>> {
    let fixture = BootColumnFixture {
        signed: true,
        ..Default::default()
    };
    let bytes = file_with_report_boot_column(table, BootColumnEntry::Dataset(&fixture))?;
    let error = NavFile::read(bytes.as_slice()).unwrap_err();
    assert!(matches!(
        error,
        Error::InvalidSatelliteColumnType {
            group,
            dataset: "boot_time_us",
            ..
        } if group == table.group_name()
    ));
    Ok(())
}

#[rstest]
#[case::usage(ReportTable::Usage)]
#[case::observation(ReportTable::Observation)]
fn non_dataset_satellite_boot_entry_is_rejected(
    #[case] table: ReportTable,
) -> Result<(), Box<dyn StdError>> {
    let bytes = file_with_report_boot_column(table, BootColumnEntry::Subgroup)?;
    let error = NavFile::read(bytes.as_slice()).unwrap_err();
    assert!(matches!(error, Error::Hdf5(_)));
    Ok(())
}

#[rstest]
#[case::usage_le(ReportTable::Usage, DatatypeByteOrder::LittleEndian)]
#[case::usage_be(ReportTable::Usage, DatatypeByteOrder::BigEndian)]
#[case::observation_le(ReportTable::Observation, DatatypeByteOrder::LittleEndian)]
#[case::observation_be(ReportTable::Observation, DatatypeByteOrder::BigEndian)]
fn decoder_accepts_unsigned_64_bit_satellite_boot_column(
    #[case] table: ReportTable,
    #[case] byte_order: DatatypeByteOrder,
) -> Result<(), Box<dyn StdError>> {
    let fixture = BootColumnFixture {
        values: vec![u64::MAX - 1],
        byte_order,
        ..Default::default()
    };
    let bytes = file_with_report_boot_column(table, BootColumnEntry::Dataset(&fixture))?;
    let decoded = NavFile::read(bytes.as_slice())?;
    let evidence = decoded.nav_points()[0].satellite_evidence();
    let boot_time = match table {
        ReportTable::Usage => evidence.usage[0].boot_time,
        ReportTable::Observation => evidence.observations[0].boot_time,
    };
    assert_eq!(boot_time.map(BootTime::as_micros), Some(u64::MAX - 1));
    Ok(())
}

#[test]
fn time_repair_preserves_satellite_report_boot_readings() -> Result<(), Box<dyn StdError>> {
    let mut recorder = NavFileBuilder::new().open();
    for second in [0, 10, 20, 30] {
        recorder.add(fix_at(second));
    }
    let mut original = recorder.finish()?;
    original.nav_points_mut()[2].fix.time = NavFixTime::Receiver(test_util::t_s(0));
    original.nav_points_mut()[3].fix.time = NavFixTime::Receiver(test_util::t_s(10));

    let repeated_time = NavFixTime::Both {
        gps: test_util::t_ms(400),
        sys: test_util::t_ms(10_400),
    };
    original.nav_points_mut()[2].set_satellite_evidence(SatelliteEvidence::new(
        vec![usage_report(repeated_time, 900_000)],
        vec![observation_report(repeated_time, 900_000)],
    ));
    original.nav_points_mut()[3].set_satellite_evidence(SatelliteEvidence::new(
        vec![
            usage_report(NavFixTime::Receiver(test_util::t_s(10)), 0),
            usage_report(NavFixTime::Receiver(test_util::t_s(10)), u64::MAX),
        ],
        vec![observation_report(
            NavFixTime::Receiver(test_util::t_s(10)),
            12_345,
        )],
    ));

    let bytes = test_util::to_bytes(&original)?;
    let repaired = NavFile::read_with_mode(
        bytes.as_slice(),
        NavFileOpenMode::DebugTimeRepair(DebugTimeRepair::new(SignedDuration::from_secs(5))?),
    )?;

    let point2 = &repaired.nav_points()[2];
    let shifted_time = NavFixTime::Both {
        gps: test_util::t_ms(15_400),
        sys: test_util::t_ms(25_400),
    };
    assert_eq!(point2.satellite_evidence().usage[0].time, shifted_time);
    assert_eq!(
        point2.satellite_evidence().observations[0].time,
        shifted_time
    );
    assert_eq!(
        point2.satellite_evidence().usage[0]
            .boot_time
            .map(BootTime::as_micros),
        Some(900_000)
    );
    assert_eq!(
        point2.satellite_evidence().observations[0]
            .boot_time
            .map(BootTime::as_micros),
        Some(900_000)
    );
    assert_eq!(
        point2
            .satellites()
            .as_ref()
            .and_then(|report| report.boot_time)
            .map(BootTime::as_micros),
        Some(900_000)
    );

    let point3 = repaired.nav_points()[3].satellite_evidence();
    assert_eq!(point3.usage[0].boot_time.map(BootTime::as_micros), Some(0));
    assert_eq!(point3.usage[1].boot_time, None);
    assert_eq!(
        point3.observations[0].boot_time.map(BootTime::as_micros),
        Some(12_345)
    );
    Ok(())
}

#[test]
fn boot_readings_do_not_change_satellite_association_or_clock_normalization()
-> Result<(), Box<dyn StdError>> {
    let build_recording = |boot_values: [u64; 3]| -> Result<NavFile, Box<dyn StdError>> {
        let mut recorder = NavFileBuilder::new().open();
        recorder.add(
            NavFix::builder()
                .time(NavFixTime::Both {
                    gps: test_util::t_s(0),
                    sys: test_util::t_s(10),
                })
                .lat(Angle::degrees(55.0))
                .lon(Angle::degrees(12.0))
                .build(),
        );
        recorder.add(
            NavFix::builder()
                .time(NavFixTime::Both {
                    gps: test_util::t_s(20),
                    sys: test_util::t_s(30),
                })
                .lat(Angle::degrees(55.1))
                .lon(Angle::degrees(12.1))
                .build(),
        );
        recorder.add(usage_report(
            NavFixTime::Host(test_util::t_ms(10_200)),
            boot_values[0],
        ));
        recorder.add(observation_report(
            NavFixTime::Host(test_util::t_s(20)),
            boot_values[1],
        ));
        recorder.add(observation_report(
            NavFixTime::Receiver(test_util::t_ms(19_800)),
            boot_values[2],
        ));
        Ok(recorder.finish()?)
    };

    let without_boot = build_recording([u64::MAX, u64::MAX, u64::MAX])?;
    let with_boot = build_recording([5_000_000, 100, 0])?;

    assert_eq!(
        without_boot.nav_points().len(),
        with_boot.nav_points().len()
    );
    for (plain, booted) in without_boot.nav_points().iter().zip(with_boot.nav_points()) {
        assert_eq!(plain.fix, booted.fix);
        assert_eq!(
            plain.satellite_evidence().usage.len(),
            booted.satellite_evidence().usage.len()
        );
        assert_eq!(
            plain.satellite_evidence().observations.len(),
            booted.satellite_evidence().observations.len()
        );
        for (a, b) in plain
            .satellite_evidence()
            .usage
            .iter()
            .zip(&booted.satellite_evidence().usage)
        {
            assert_eq!(a.time, b.time);
            assert_eq!(a.placement, b.placement);
        }
        for (a, b) in plain
            .satellite_evidence()
            .observations
            .iter()
            .zip(&booted.satellite_evidence().observations)
        {
            assert_eq!(a.time, b.time);
            assert_eq!(a.placement, b.placement);
        }
    }

    assert_eq!(
        with_boot.nav_points()[0].satellite_evidence().usage[0]
            .boot_time
            .map(BootTime::as_micros),
        Some(5_000_000)
    );
    assert_eq!(
        with_boot.nav_points()[1].satellite_evidence().observations[0]
            .boot_time
            .map(BootTime::as_micros),
        Some(100)
    );
    assert_eq!(
        with_boot.nav_points()[2].satellite_evidence().observations[0]
            .boot_time
            .map(BootTime::as_micros),
        Some(0)
    );
    Ok(())
}

proptest! {
    #[test]
    fn arbitrary_satellite_boot_readings_round_trip(
        usage_values in prop::collection::vec(any::<u64>(), 1..15),
        obs_values in prop::collection::vec(any::<u64>(), 1..15),
    ) {
        let mut recorder = NavFileBuilder::new().open();
        recorder.add(fix_at(0));
        for value in &usage_values {
            recorder.add(usage_report(NavFixTime::Receiver(test_util::t_s(0)), *value));
        }
        for value in &obs_values {
            recorder.add(observation_report(NavFixTime::Receiver(test_util::t_s(0)), *value));
        }
        let original = recorder.finish().unwrap();
        let decoded = test_util::round_trip(&original).unwrap();
        let evidence = decoded.nav_points()[0].satellite_evidence();
        let actual_usage: Vec<_> = evidence
            .usage
            .iter()
            .map(|report| report.boot_time.map_or(u64::MAX, BootTime::as_micros))
            .collect();
        let actual_obs: Vec<_> = evidence
            .observations
            .iter()
            .map(|report| report.boot_time.map_or(u64::MAX, BootTime::as_micros))
            .collect();
        prop_assert_eq!(actual_usage, usage_values);
        prop_assert_eq!(actual_obs, obs_values);
    }
}
