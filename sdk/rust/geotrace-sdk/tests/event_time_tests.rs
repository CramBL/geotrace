use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local, Utc};
use geotrace_sdk::{EventKind, EventTime};
use geotrace_sdk_test_util::{self as test_util, Lat, Lon};

#[derive(EventKind)]
#[event_kind(note = none)]
enum PowerEvent {
    Boot,
}

/// A local timestamp at a fixed instant.
#[expect(clippy::expect_used, reason = "the fixed timestamp is in range")]
fn local_time() -> DateTime<Local> {
    DateTime::<Utc>::from_timestamp(1_700_000_000, 0)
        .expect("the timestamp is in range")
        .with_timezone(&Local)
}

#[test]
fn a_local_timestamp_converts_into_an_event_time() {
    let local = local_time();
    let event_time = EventTime::from(local);
    assert_eq!(event_time.sys_time, local.with_timezone(&Utc));
    assert_eq!(event_time.boot_time, None);
}

#[test]
fn the_event_time_builder_accepts_a_local_timestamp() {
    let local = local_time();
    let event_time = EventTime::builder().sys_time(local).build();
    assert_eq!(event_time.sys_time, local.with_timezone(&Utc));
}

#[test]
fn a_typed_event_recorded_with_a_system_time_keeps_the_utc_instant() {
    let mut recorder = test_util::recorder_with_one_fix();
    recorder.add_nav_fix(test_util::fix_at(1_000, Lat(55.0), Lon(12.0)));
    let sys_time = test_util::t_ms(500);
    let system_time = SystemTime::UNIX_EPOCH
        + Duration::from_millis(
            u64::try_from(sys_time.timestamp_millis()).expect("the timestamp is positive"),
        );
    recorder.add_event(&PowerEvent::Boot, system_time);

    let file = recorder.finish().expect("the file builds");
    let decoded = test_util::round_trip(&file).expect("the file reads back");
    assert_eq!(decoded.event_markers()[0].time.sys_time, sys_time);
}
