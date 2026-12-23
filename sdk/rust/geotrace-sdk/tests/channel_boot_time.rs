#![expect(
    clippy::panic_in_result_fn,
    reason = "test functions mix ? propagation with assertions"
)]

use geotrace_sdk::{
    Angle, BootTime, Channel, ChannelError, Error, NavFile, NavFileBuilder, NavFix, NavFixTime,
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

/// A channel with one sample per reading, where the absent-reading encoding
/// `u64::MAX` gives the sample no reading.
fn channel_with_boot_readings(readings: &[u64]) -> Result<Channel, Box<dyn std::error::Error>> {
    let samples = readings.len();
    Ok(Channel::builder()
        .name("accel")
        .times(
            (0..samples)
                .map(|index| test_util::t_s(index as i64))
                .collect(),
        )
        .boot_times(
            readings
                .iter()
                .map(|reading| BootTime::from_micros(*reading).ok())
                .collect(),
        )
        .values((0..samples).map(|index| index as f64).collect())
        .build()?)
}

/// A file of one channel whose boot column holds `fixture`.
fn file_with_a_boot_column(
    fixture: &test_util::BootColumnFixture,
    samples: usize,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut file = FileBuilder::new();
    file.set_attr("geotrace_version", AttrValue::String("2".into()));
    test_util::add_nav_points_group_of_one_fix(&mut file);

    let mut channels = file.create_group("channels");
    let mut group = channels.create_group("accel");
    group
        .create_dataset("time")
        .with_data::<i64>(
            &(0..samples)
                .map(|index| test_util::base().timestamp_micros() + index as i64)
                .collect::<Vec<_>>(),
        )
        .with_shape(&[samples as u64]);
    group
        .create_dataset("value")
        .with_data::<f64>(&vec![1.0; samples])
        .with_shape(&[samples as u64]);
    fixture.write_into(&mut group)?;

    channels.add_group(group.finish());
    file.add_group(channels.finish());
    Ok(file.finish()?)
}

#[test]
fn channel_boot_readings_align_with_the_samples() -> Result<(), Box<dyn std::error::Error>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add_channel(channel_with_boot_readings(&[0, u64::MAX, u64::MAX - 1])?);

    let original = recorder.finish()?;
    let bytes = test_util::to_bytes(&original)?;
    let decoded = NavFile::read(bytes.as_slice())?;
    assert!(original.equals_ignoring_build_provenance(&decoded));

    let channel = &decoded.channels()[0];
    assert_eq!(channel.times().len(), 3);
    assert_eq!(channel.values().len(), 3);
    let readings: Vec<_> = channel
        .boot_times()
        .iter()
        .map(|reading| reading.map(BootTime::as_micros))
        .collect();
    assert_eq!(readings, vec![Some(0), None, Some(u64::MAX - 1)]);

    let file = File::from_bytes(bytes)?;
    let group = file.group("channels")?.group("accel")?;
    let column = group.dataset("boot_time_us")?;
    assert_eq!(column.read::<u64>()?, vec![0, u64::MAX, u64::MAX - 1]);
    assert_eq!(column.shape()?, group.dataset("time")?.shape()?);
    assert_eq!(column.shape()?, group.dataset("value")?.shape()?);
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
fn a_channel_without_boot_readings_omits_the_column() -> Result<(), Box<dyn std::error::Error>> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(fix_at(0));
    recorder.add_channel(channel_with_boot_readings(&[u64::MAX, u64::MAX])?);

    let file = recorder.finish()?;
    let bytes = test_util::to_bytes(&file)?;
    assert!(
        !File::from_bytes(bytes)?
            .group("channels")?
            .group("accel")?
            .datasets()?
            .contains(&"boot_time_us".to_owned())
    );
    assert!(
        test_util::round_trip(&file)?
            .channels()
            .iter()
            .all(|channel| channel.boot_times().iter().all(Option::is_none))
    );
    Ok(())
}

#[test]
fn a_channel_rejects_boot_readings_that_do_not_match_its_samples()
-> Result<(), Box<dyn std::error::Error>> {
    let error = Channel::builder()
        .name("accel")
        .times(vec![test_util::t_s(0)])
        .boot_times(vec![Some(BootTime::from_micros(0)?), None])
        .values(vec![1.0])
        .build()
        .expect_err("two boot readings but one sample");
    assert!(matches!(
        error,
        ChannelError::BootTimeLengthMismatch {
            expected: 1,
            actual: 2,
            ..
        }
    ));
    Ok(())
}

#[rstest]
#[case::rank(test_util::BootColumnFixture { shape: vec![1, 1], ..Default::default() }, 1)]
#[case::too_few(test_util::BootColumnFixture { shape: vec![1], values: vec![0], ..Default::default() }, 2)]
#[case::too_many(test_util::BootColumnFixture { shape: vec![3], values: vec![0, 1, 2], ..Default::default() }, 2)]
fn a_malformed_channel_boot_column_has_context(
    #[case] fixture: test_util::BootColumnFixture,
    #[case] samples: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = file_with_a_boot_column(&fixture, samples)?;
    let error = NavFile::read(bytes.as_slice()).unwrap_err();
    assert!(
        matches!(error, Error::InvalidDatasetShape { group, dataset: "boot_time_us", expected, actual } if group == "channels/accel" && expected == vec![samples as u64] && actual == fixture.shape)
    );
    Ok(())
}

#[test]
fn a_signed_channel_boot_column_is_rejected_with_context() -> Result<(), Box<dyn std::error::Error>>
{
    let bytes = file_with_a_boot_column(
        &test_util::BootColumnFixture {
            signed: true,
            ..Default::default()
        },
        1,
    )?;
    let error = NavFile::read(bytes.as_slice()).unwrap_err();
    assert!(matches!(
        error,
        Error::InvalidColumnType {
            group,
            dataset: "boot_time_us",
            ..
        } if group == "channels/accel"
    ));
    Ok(())
}

#[rstest]
#[case::little_endian(DatatypeByteOrder::LittleEndian)]
#[case::big_endian(DatatypeByteOrder::BigEndian)]
fn the_decoder_accepts_an_unsigned_64_bit_channel_boot_column(
    #[case] byte_order: DatatypeByteOrder,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = file_with_a_boot_column(
        &test_util::BootColumnFixture {
            values: vec![u64::MAX - 1],
            byte_order,
            ..Default::default()
        },
        1,
    )?;
    let file = NavFile::read(bytes.as_slice())?;
    assert_eq!(
        file.channels()[0].boot_times()[0].map(BootTime::as_micros),
        Some(u64::MAX - 1)
    );
    Ok(())
}

proptest! {
    #[test]
    fn arbitrary_channel_boot_readings_round_trip(
        values in prop::collection::vec(any::<u64>(), 1..20)
    ) {
        let mut recorder = NavFileBuilder::new().open();
        recorder.add(fix_at(0));
        recorder.add_channel(channel_with_boot_readings(&values).unwrap());
        let original = recorder.finish().unwrap();
        let decoded = test_util::round_trip(&original).unwrap();
        let actual: Vec<_> = decoded.channels()[0]
            .boot_times()
            .iter()
            .map(|reading| reading.map_or(u64::MAX, BootTime::as_micros))
            .collect();
        prop_assert_eq!(actual, values);
    }
}
