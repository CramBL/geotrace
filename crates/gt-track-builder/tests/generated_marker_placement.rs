//! Where the builder places a generated marker: on the point it marks, as the
//! map draws that point.

use std::path::PathBuf;

use chrono::{DateTime, Duration, Utc};
use gt_track_builder::{FileMeta, SegmentationConfig};
use gt_types::coordinates::{Latitude, Longitude};
use gt_types::fixtures::{self, FixKind};
use gt_types::markers::{GeneratedMarker, GeneratedMarkerKind};
use gt_types::nav_point::NavPoint;
use gt_types::track::FileSource;
use gt_types::{GpsTime, PositionProvenance};
use jiff::SignedDuration;

fn utc_time(secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH + Duration::seconds(secs)
}

/// A measured fix: heading present and a full solution behind it.
fn measured_fix(secs: i64, lon_degrees: f64, system_clock_ahead: SignedDuration) -> NavPoint {
    fixtures::nav_point_with_host_clock(
        utc_time(secs),
        system_clock_ahead,
        Latitude::new(LATITUDE_DEGREES),
        Longitude::new(lon_degrees),
        FixKind::Measured,
    )
}

fn dead_reckoned_fix_at_the_null_island(secs: i64, system_clock_ahead: SignedDuration) -> NavPoint {
    let mut point = fixtures::nav_point_with_host_clock(
        utc_time(secs),
        system_clock_ahead,
        Latitude::new(0.0),
        Longitude::new(0.0),
        FixKind::GhostWithoutHeading,
    );
    point.navigation.position_provenance = Some(PositionProvenance::SdkSynthesized);
    point
}

fn generated_markers(points: &[NavPoint]) -> Vec<GeneratedMarker> {
    let file = gt_track_builder::build_loaded_file(
        "markers.gtd".to_owned(),
        points,
        &[],
        vec![],
        vec![],
        &[],
        &SegmentationConfig::default(),
        FileSource::GtdPath(PathBuf::from("markers.gtd")),
        FileMeta::default(),
        vec![],
    );
    file.tracks
        .first()
        .map(|track| track.generated_markers.clone())
        .unwrap_or_default()
}

/// The system clock departs by an hour for the dead-reckoned epoch alone and
/// comes back, which the builder marks as a clock offset excursion at the
/// sample that departed furthest: the dead-reckoned one. That epoch is drawn
/// halfway between its neighbours at 12.003° E, and the marker belongs on it.
/// Placed where the receiver wrote the epoch, the marker sits at the null
/// island while the track it annotates is in Denmark.
#[test]
fn a_clock_excursion_marker_sits_where_its_fix_is_drawn() {
    let steady = SignedDuration::from_millis(234);
    let departed = SignedDuration::from_hours(1) + SignedDuration::from_mins(9);
    let points = vec![
        measured_fix(1000, 12.0, steady),
        measured_fix(1001, 12.001, steady),
        measured_fix(1002, 12.002, steady),
        dead_reckoned_fix_at_the_null_island(1003, departed),
        measured_fix(1004, 12.004, steady),
        measured_fix(1005, 12.005, steady),
        measured_fix(1006, 12.006, steady),
        measured_fix(1007, 12.007, steady),
    ];

    let markers = generated_markers(&points);

    let [marker] = markers
        .iter()
        .filter(|marker| {
            matches!(
                marker.kind,
                GeneratedMarkerKind::ClockOffsetExcursion { .. }
            )
        })
        .collect::<Vec<_>>()[..]
    else {
        panic!("expected one clock offset excursion, got {markers:?}");
    };
    assert!(
        (marker.lat.as_degrees() - LATITUDE_DEGREES).abs() < DEGREES_TOLERANCE
            && (marker.lon.as_degrees() - 12.003).abs() < DEGREES_TOLERANCE,
        "marker placed at ({}, {}), the fix it marks is drawn at ({LATITUDE_DEGREES}, 12.003)",
        marker.lat.as_degrees(),
        marker.lon.as_degrees()
    );
}

/// Every fix of the track shares this latitude.
const LATITUDE_DEGREES: f64 = 55.0;

/// 1e-7° is about 1 cm. The great circle between two fixes at one latitude
/// arcs a few 1e-9° poleward at its midpoint, so the drawn epoch does not sit
/// at exactly 55°.
const DEGREES_TOLERANCE: f64 = 1e-7;

#[test]
fn slip_marker_uses_report_time_and_associated_resolved_position() {
    let mut points = vec![
        measured_fix(1000, 12.0, SignedDuration::ZERO),
        measured_fix(1001, 12.001, SignedDuration::ZERO),
    ];
    for observation in &mut points
        .first_mut()
        .expect("fixture value")
        .satellite_evidence
        .observations
    {
        for satellite in &mut observation.satellites {
            satellite.measurements.elevation = Some(40.0);
        }
    }
    let time = utc_time(1001) + Duration::milliseconds(400);
    let report = points
        .get_mut(1)
        .expect("fixture value")
        .satellite_evidence
        .observations
        .first_mut()
        .expect("fixture value");
    report.metadata.normalized_time = GpsTime::from_utc(time);
    report.satellites.clear();
    let markers = generated_markers(&points);
    let marker = markers
        .iter()
        .find(|marker| matches!(marker.kind, GeneratedMarkerKind::Slip(_)))
        .expect("fixture value");
    assert_eq!(marker.time, time);
    assert_eq!(
        marker.lat,
        points
            .get(1)
            .expect("fixture value")
            .tpv
            .lat()
            .valid()
            .expect("fixture value")
    );
    assert_eq!(
        marker.lon,
        points
            .get(1)
            .expect("fixture value")
            .tpv
            .lon()
            .valid()
            .expect("fixture value")
    );
}
