//! The boot-clock readings of a recording's event markers and channel
//! samples, as they reach the loader's model and the re-encoded file.

#![expect(
    clippy::expect_used,
    reason = "a test building a fixture recording fails loudly when it cannot"
)]

use chrono::{DateTime, Utc};
use geotrace_sdk::jiff::Timestamp;
use geotrace_sdk::{
    Angle, BootTime, Channel as SdkChannel, EventMarker as SdkEventMarker,
    EventTime as SdkEventTime, NavFile, NavFileBuilder, NavFix, NavFixTime,
};
use gt_types::{Channel, EventMarker, LoadedFile};

const BASE_SECONDS: i64 = 1_700_000_000;

fn at(offset_secs: i64) -> Timestamp {
    Timestamp::from_second(BASE_SECONDS + offset_secs).expect("valid timestamp")
}

fn chrono_at(offset_secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(BASE_SECONDS + offset_secs, 0).expect("valid timestamp")
}

fn fix_at(offset_secs: i64) -> NavFix {
    NavFix::builder()
        .time(NavFixTime::Receiver(at(offset_secs)))
        .lat(Angle::degrees(55.0))
        .lon(Angle::degrees(12.0))
        .build()
}

/// An event marker at `offset_secs`, whose boot reading is `boot_micros`
/// microseconds. A marker with `None` has no reading.
fn event_marker_at(offset_secs: i64, boot_micros: Option<u64>) -> SdkEventMarker {
    let time = SdkEventTime::builder()
        .sys_time(at(offset_secs))
        .maybe_boot_time(boot_micros.and_then(|micros| BootTime::from_micros(micros).ok()))
        .build();
    SdkEventMarker::builder()
        .variant_path("power/boot")
        .time(time)
        .build()
        .expect("the event marker is well formed")
}

/// A channel with one sample per reading, each sample one second after the
/// one before it.
fn channel_with_boot_readings(name: &str, readings: &[Option<u64>]) -> SdkChannel {
    let samples = readings.len();
    SdkChannel::builder()
        .name(name)
        .times((0..samples).map(|index| at(index as i64)).collect())
        .boot_times(
            readings
                .iter()
                .map(|reading| reading.and_then(|micros| BootTime::from_micros(micros).ok()))
                .collect(),
        )
        .values((0..samples).map(|index| index as f64).collect())
        .build()
        .expect("the channel is well formed")
}

/// A channel whose samples have no boot reading.
fn channel_without_boot_readings(name: &str) -> SdkChannel {
    SdkChannel::builder()
        .name(name)
        .times(vec![at(0), at(1)])
        .values(vec![1.0, 2.0])
        .build()
        .expect("the channel is well formed")
}

/// A recording of two fixes, an event marker with a boot reading, an event
/// marker without one, a channel whose first and third samples have a boot
/// reading and a channel whose samples have none.
fn recording_with_boot_readings() -> Vec<u8> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add_nav_fix(fix_at(0));
    recorder.add_nav_fix(fix_at(10));
    recorder.add_event_marker(event_marker_at(2, Some(700)));
    recorder.add_event_marker(event_marker_at(4, None));
    recorder.add_channel(channel_with_boot_readings(
        "accel",
        &[Some(10), None, Some(0)],
    ));
    recorder.add_channel(channel_without_boot_readings("incline"));
    let file = recorder.finish().expect("the recording is well formed");
    let mut bytes = Vec::new();
    file.write(&mut bytes).expect("the recording writes");
    bytes
}

/// A recording whose event marker and channel samples have no boot reading.
fn recording_without_boot_readings() -> Vec<u8> {
    let mut recorder = NavFileBuilder::new().open();
    recorder.add_nav_fix(fix_at(0));
    recorder.add_nav_fix(fix_at(10));
    recorder.add_event_marker(event_marker_at(2, None));
    recorder.add_channel(channel_without_boot_readings("incline"));
    let file = recorder.finish().expect("the recording is well formed");
    let mut bytes = Vec::new();
    file.write(&mut bytes).expect("the recording writes");
    bytes
}

fn load_recording(bytes: &[u8]) -> LoadedFile {
    gt_loader::load_bytes(bytes, "readings.gtd".to_owned()).expect("the recording loads")
}

fn loaded_event_markers(file: &LoadedFile) -> Vec<&EventMarker> {
    file.tracks
        .iter()
        .flat_map(|track| &track.event_markers)
        .collect()
}

fn loaded_channel<'a>(file: &'a LoadedFile, name: &str) -> &'a Channel {
    file.tracks
        .iter()
        .flat_map(|track| &track.channels)
        .find(|channel| channel.name == name)
        .expect("the channel is in the loaded model")
}

fn boot_readings_of(readings: &[Option<BootTime>]) -> Vec<Option<u64>> {
    readings
        .iter()
        .map(|reading| reading.map(BootTime::as_micros))
        .collect()
}

fn sdk_channel_named<'a>(file: &'a NavFile, name: &str) -> &'a SdkChannel {
    file.channels()
        .iter()
        .find(|channel| channel.name() == name)
        .expect("the channel is in the recording")
}

#[test]
fn an_event_marker_keeps_the_time_it_was_written_with() {
    let file = load_recording(&recording_with_boot_readings());

    let markers = loaded_event_markers(&file);

    assert_eq!(markers.len(), 2);
    assert_eq!(markers[0].time.utc(), chrono_at(2));
    assert_eq!(
        markers[0].time.boot_time.map(BootTime::as_micros),
        Some(700)
    );
    assert_eq!(markers[1].time.utc(), chrono_at(4));
    assert_eq!(markers[1].time.boot_time, None);
}

#[test]
fn a_channel_keeps_one_boot_reading_per_sample() {
    let file = load_recording(&recording_with_boot_readings());

    let accel = loaded_channel(&file, "accel");

    assert_eq!(accel.times.len(), 3);
    assert_eq!(
        boot_readings_of(&accel.boot_times),
        vec![Some(10), None, Some(0)]
    );
    assert_eq!(
        boot_readings_of(&loaded_channel(&file, "incline").boot_times),
        vec![None, None]
    );
}

#[test]
fn a_re_encode_preserves_the_boot_readings_of_the_recording() {
    let bytes = recording_with_boot_readings();

    let reencoded =
        gt_loader::reencode_dropping_ranges(&bytes, &[], None).expect("the recording re-encodes");
    let decoded = NavFile::read(reencoded.as_slice()).expect("the re-encoded recording reads");

    assert_eq!(
        decoded.event_markers()[0]
            .time
            .boot_time
            .map(BootTime::as_micros),
        Some(700)
    );
    assert_eq!(decoded.event_markers()[1].time.boot_time, None);
    assert_eq!(
        boot_readings_of(sdk_channel_named(&decoded, "accel").boot_times()),
        vec![Some(10), None, Some(0)]
    );
}

#[test]
fn a_recording_without_boot_readings_has_none_after_a_re_encode() {
    let bytes = recording_without_boot_readings();

    let reencoded =
        gt_loader::reencode_dropping_ranges(&bytes, &[], None).expect("the recording re-encodes");
    let decoded = NavFile::read(reencoded.as_slice()).expect("the re-encoded recording reads");

    assert_eq!(decoded.event_markers()[0].time.boot_time, None);
    assert_eq!(
        boot_readings_of(sdk_channel_named(&decoded, "incline").boot_times()),
        vec![None, None]
    );
}
