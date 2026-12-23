#![expect(
    clippy::panic_in_result_fn,
    reason = "test functions mix ? propagation with assertions"
)]

use geotrace_sdk::{
    Angle, BootTime, Error, EventKind, EventMarker, EventTime, NavFile, NavFileBuilder, NavFix,
    NavFixTime,
};
use geotrace_sdk_test_util as test_util;
use hdf5_pure::{AttrValue, DatatypeByteOrder, File, FileBuilder};
use proptest::prelude::*;
use rstest::rstest;

/// A fix at `offset_secs`, at the position the test recordings use.
fn fix_at(offset_secs: i64) -> NavFix {
    NavFix::builder()
        .time(NavFixTime::Receiver(test_util::t_s(offset_secs)))
        .lat(Angle::degrees(55.0))
        .lon(Angle::degrees(12.0))
        .build()
}

/// A marker at `offset_secs` with the boot reading `boot_micros`, where the
/// absent-reading encoding `u64::MAX` gives the marker no reading.
fn marker_at(
    offset_secs: i64,
    boot_micros: u64,
) -> Result<EventMarker, Box<dyn std::error::Error>> {
    let time = EventTime::builder()
        .sys_time(test_util::t_s(offset_secs))
        .maybe_boot_time(BootTime::from_micros(boot_micros).ok())
        .build();
    Ok(EventMarker::builder()
        .variant_path("power/boot")
        .time(time)
        .build()?)
}

/// A file of one event marker whose boot column holds `fixture`.
fn file_with_a_boot_column(
    fixture: &test_util::BootColumnFixture,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut file = FileBuilder::new();
    file.set_attr("geotrace_version", AttrValue::String("2".into()));
    test_util::add_nav_points_group_of_one_fix(&mut file);

    let mut group = file.create_group("event_markers");
    group
        .create_dataset("sys_time_us")
        .with_data::<u64>(&[test_util::base().timestamp_micros().cast_unsigned()])
        .with_shape(&[1]);
    group
        .create_dataset("lat")
        .with_data::<f64>(&[55.0])
        .with_shape(&[1]);
    group
        .create_dataset("lon")
        .with_data::<f64>(&[12.0])
        .with_shape(&[1]);
    group
        .create_dataset("variant_path")
        .with_data::<u8>(&test_util::nul_padded_row(
            b"power/boot",
            test_util::VARIANT_PATH_ROW_BYTES,
        ))
        .with_shape(&[1, test_util::VARIANT_PATH_ROW_BYTES as u64]);
    group
        .create_dataset("annotation")
        .with_data::<u8>(&test_util::nul_padded_row(
            b"",
            test_util::ANNOTATION_ROW_BYTES,
        ))
        .with_shape(&[1, test_util::ANNOTATION_ROW_BYTES as u64]);
    fixture.write_into(&mut group)?;

    file.add_group(group.finish());
    Ok(file.finish()?)
}

#[derive(Debug, EventKind)]
#[event_kind(note = none)]
enum PowerEvent {
    Boot,
}

#[test]
fn an_event_recorded_with_a_boot_reading_keeps_it() -> Result<(), Box<dyn std::error::Error>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add(fix_at(10));
    recorder.add_event(
        &PowerEvent::Boot,
        EventTime::builder()
            .sys_time(test_util::t_s(2))
            .boot_time(BootTime::from_micros(700)?)
            .build(),
    );

    let decoded = test_util::round_trip(&recorder.finish()?)?;
    assert_eq!(
        decoded.event_markers()[0]
            .time
            .boot_time
            .map(BootTime::as_micros),
        Some(700)
    );
    Ok(())
}

#[test]
fn a_typed_event_recorded_with_a_timestamp_has_no_boot_reading()
-> Result<(), Box<dyn std::error::Error>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add(fix_at(10));
    recorder.add_event(&PowerEvent::Boot, test_util::t_s(2));

    let decoded = test_util::round_trip(&recorder.finish()?)?;
    assert_eq!(decoded.event_markers()[0].time.boot_time, None);
    Ok(())
}

#[test]
fn event_marker_boot_readings_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add(fix_at(10));
    recorder.add_event_marker(marker_at(2, 0)?);
    recorder.add_event_marker(marker_at(4, u64::MAX - 1)?);
    recorder.add_event_marker(marker_at(6, u64::MAX)?);

    let original = recorder.finish()?;
    let bytes = test_util::to_bytes(&original)?;
    let decoded = NavFile::read(bytes.as_slice())?;
    assert!(original.equals_ignoring_build_provenance(&decoded));

    let readings: Vec<_> = decoded
        .event_markers()
        .iter()
        .map(|marker| marker.time.boot_time.map(BootTime::as_micros))
        .collect();
    assert_eq!(readings, vec![Some(0), Some(u64::MAX - 1), None]);

    let file = File::from_bytes(bytes)?;
    let column = file.group("event_markers")?.dataset("boot_time_us")?;
    assert_eq!(column.read::<u64>()?, vec![0, u64::MAX - 1, u64::MAX]);
    assert_eq!(column.shape()?, vec![3]);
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
    Ok(())
}

#[test]
fn a_boot_reading_follows_its_marker_through_the_interpolation()
-> Result<(), Box<dyn std::error::Error>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add(fix_at(10));
    recorder.add_event_marker(marker_at(8, 700)?);
    recorder.add_event_marker(marker_at(2, 200)?);

    let decoded = test_util::round_trip(&recorder.finish()?)?;
    let readings: Vec<_> = decoded
        .event_markers()
        .iter()
        .map(|marker| marker.time.boot_time.map(BootTime::as_micros))
        .collect();
    assert_eq!(readings, vec![Some(700), Some(200)]);
    Ok(())
}

#[test]
fn the_writer_omits_an_all_absent_event_marker_boot_column()
-> Result<(), Box<dyn std::error::Error>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add(fix_at(10));
    recorder.add_event_marker(marker_at(1, u64::MAX)?);

    let file = recorder.finish()?;
    let bytes = test_util::to_bytes(&file)?;
    assert!(
        !File::from_bytes(bytes)?
            .group("event_markers")?
            .datasets()?
            .contains(&"boot_time_us".to_owned())
    );
    assert!(
        test_util::round_trip(&file)?
            .event_markers()
            .iter()
            .all(|marker| marker.time.boot_time.is_none())
    );
    Ok(())
}

#[test]
fn a_file_without_the_event_marker_boot_column_decodes_as_absent()
-> Result<(), Box<dyn std::error::Error>> {
    let bytes = test_util::GtdFileContents {
        event_markers: vec![test_util::EventMarkerFieldRows {
            variant_path: test_util::nul_padded_row(
                b"power/boot",
                test_util::VARIANT_PATH_ROW_BYTES,
            ),
            annotation: test_util::nul_padded_row(b"", test_util::ANNOTATION_ROW_BYTES),
        }],
        ..Default::default()
    }
    .into_gtd_bytes();

    let file = NavFile::read(bytes.as_slice())?;
    assert_eq!(file.event_markers().len(), 1);
    assert_eq!(file.event_markers()[0].time.boot_time, None);
    Ok(())
}

#[rstest]
#[case::version_one("1")]
#[case::version_two("2")]
fn older_recordings_have_absent_event_marker_boot_readings(
    #[case] version: &'static str,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = test_util::GtdFileContents {
        attrs: vec![("geotrace_version", version)],
        event_markers: vec![test_util::EventMarkerFieldRows {
            variant_path: test_util::nul_padded_row(
                b"power/boot",
                test_util::VARIANT_PATH_ROW_BYTES,
            ),
            annotation: test_util::nul_padded_row(b"", test_util::ANNOTATION_ROW_BYTES),
        }],
        ..Default::default()
    }
    .into_gtd_bytes();

    let file = NavFile::read(bytes.as_slice())?;
    assert_eq!(file.event_markers()[0].time.boot_time, None);
    Ok(())
}

#[rstest]
#[case::rank(test_util::BootColumnFixture { shape: vec![1, 1], ..Default::default() })]
#[case::length(test_util::BootColumnFixture { shape: vec![2], values: vec![0, 1], ..Default::default() })]
fn a_malformed_event_marker_boot_column_has_context(
    #[case] fixture: test_util::BootColumnFixture,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = file_with_a_boot_column(&fixture)?;
    let error = NavFile::read(bytes.as_slice()).unwrap_err();
    assert!(
        matches!(error, Error::InvalidDatasetShape { group, dataset: "boot_time_us", expected, actual } if group == "event_markers" && expected == vec![1] && actual == fixture.shape)
    );
    Ok(())
}

#[test]
fn a_signed_event_marker_boot_column_is_rejected_with_context()
-> Result<(), Box<dyn std::error::Error>> {
    let bytes = file_with_a_boot_column(&test_util::BootColumnFixture {
        signed: true,
        ..Default::default()
    })?;
    let error = NavFile::read(bytes.as_slice()).unwrap_err();
    assert!(matches!(
        error,
        Error::InvalidColumnType {
            group,
            dataset: "boot_time_us",
            ..
        } if group == "event_markers"
    ));
    Ok(())
}

#[rstest]
#[case::little_endian(DatatypeByteOrder::LittleEndian)]
#[case::big_endian(DatatypeByteOrder::BigEndian)]
fn the_decoder_accepts_an_unsigned_64_bit_event_marker_boot_column(
    #[case] byte_order: DatatypeByteOrder,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = file_with_a_boot_column(&test_util::BootColumnFixture {
        values: vec![u64::MAX - 1],
        byte_order,
        ..Default::default()
    })?;
    let file = NavFile::read(bytes.as_slice())?;
    assert_eq!(
        file.event_markers()[0]
            .time
            .boot_time
            .map(BootTime::as_micros),
        Some(u64::MAX - 1)
    );
    Ok(())
}

proptest! {
    #[test]
    fn arbitrary_event_marker_boot_readings_round_trip(
        values in prop::collection::vec(any::<u64>(), 1..20)
    ) {
        let mut recorder = NavFileBuilder::new().open();
        recorder.add(fix_at(0));
        recorder.add(fix_at(values.len() as i64));
        for (index, value) in values.iter().enumerate() {
            recorder.add_event_marker(marker_at(index as i64, *value).unwrap());
        }
        let original = recorder.finish().unwrap();
        let decoded = test_util::round_trip(&original).unwrap();
        let actual: Vec<_> = decoded
            .event_markers()
            .iter()
            .map(|marker| marker.time.boot_time.map_or(u64::MAX, BootTime::as_micros))
            .collect();
        prop_assert_eq!(actual, values);
    }
}
