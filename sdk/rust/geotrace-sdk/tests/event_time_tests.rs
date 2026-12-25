use std::time::{Duration, SystemTime};

use geotrace_sdk::jiff::tz::{Offset, TimeZone};
use geotrace_sdk::jiff::{Timestamp as JiffTimestamp, ZonedDateTime};
use geotrace_sdk::{EventKind, EventTime, Timestamp};
use geotrace_sdk_test_util::{self as test_util, Lat, Lon};

#[derive(EventKind)]
#[event_kind(note = none)]
enum PowerEvent {
    Boot,
}

/// The second every timestamp in this file is derived from.
const FIXED_INSTANT_SECS: i64 = 1_700_000_000;

/// The fixed instant as a UTC timestamp.
#[expect(clippy::expect_used, reason = "the fixed timestamp is in range")]
fn utc_time() -> JiffTimestamp {
    JiffTimestamp::from_second(FIXED_INSTANT_SECS).expect("the timestamp is in range")
}

fn system_zoned_time() -> ZonedDateTime {
    utc_time().to_zoned_datetime(TimeZone::system())
}

#[test]
fn a_zoned_timestamp_converts_into_an_event_time() {
    let zoned = system_zoned_time();
    let event_time = EventTime::from(zoned.clone());
    assert_eq!(event_time.sys_time, zoned.timestamp());
    assert_eq!(event_time.boot_time, None);
}

#[test]
fn the_event_time_builder_accepts_a_zoned_timestamp() {
    let zoned = system_zoned_time();
    let event_time = EventTime::builder().sys_time(&zoned).build();
    assert_eq!(event_time.sys_time, zoned.timestamp());
}

#[test]
fn a_fixed_offset_zoned_timestamp_converts_into_an_event_time() {
    let fixed = utc_time().to_zoned_datetime(TimeZone::fixed(Offset::constant(2)));
    let event_time = EventTime::from(&fixed);
    assert_eq!(event_time.sys_time, fixed.timestamp());
    assert_eq!(event_time.boot_time, None);
}

#[test]
fn an_sdk_timestamp_converts_into_an_event_time() {
    let timestamp =
        Timestamp::try_from_unix_seconds(FIXED_INSTANT_SECS).expect("the count is in range");
    let event_time = EventTime::from(timestamp);
    assert_eq!(event_time.sys_time, JiffTimestamp::from(timestamp));
    assert_eq!(event_time.boot_time, None);
}

#[test]
fn a_typed_event_recorded_with_a_system_time_keeps_the_utc_instant() {
    let mut recorder = test_util::recorder_with_one_fix();
    recorder.add_nav_fix(test_util::fix_at(1_000, Lat(55.0), Lon(12.0)));
    let sys_time = test_util::t_ms(500);
    let system_time = SystemTime::UNIX_EPOCH
        + Duration::from_millis(
            u64::try_from(sys_time.as_millisecond()).expect("the timestamp is positive"),
        );
    let event_time = EventTime::try_from(system_time).expect("system time is in range");
    recorder.add_event(&PowerEvent::Boot, event_time);

    let file = recorder.finish().expect("the file builds");
    let decoded = test_util::round_trip(&file).expect("the file reads back");
    assert_eq!(decoded.event_markers()[0].time.sys_time, sys_time);
}
