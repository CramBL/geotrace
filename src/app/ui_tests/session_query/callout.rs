use egui_kittest::Harness;
use gt_session_bridge::{
    CalloutScope, ClearCallouts, ErrorCode, OpenPoint, Ping, PingTarget, Reply, Request,
};
use gt_types::{FileIdx, FixRef, GpsTime, Latitude, Longitude, PointIdx, TrackIdx, TrackRef};
use gt_ui_types::{CalloutBadge, CalloutLifetime, CalloutPane, CalloutTarget};
use jiff::SignedDuration;
use rstest::rstest;

use crate::app::test_util::session;
use crate::app::{App, ui_tests};

fn ping_of(target: PingTarget) -> Ping {
    Ping {
        target,
        label: None,
        move_camera: false,
        persistent: None,
        keep_existing: None,
    }
}

fn ping(harness: &mut Harness<'_, App>, target: PingTarget) -> Reply {
    session::execute(harness, Request::Ping(ping_of(target)))
}

#[test]
fn the_pinned_point_of_an_opened_point_gets_a_callout_without_a_badge() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    session::execute(
        &mut harness,
        Request::OpenPoint(OpenPoint { track, point: 4 }),
    );
    harness.run_steps(2);

    assert_eq!(
        super::callouts(&harness, CalloutPane::Map),
        [CalloutTarget::MapPoint(FixRef::new(
            TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
            PointIdx::new(4),
        ))]
    );
    assert_eq!(
        super::callout_badges(&harness, CalloutPane::Map),
        [CalloutBadge::Absent]
    );
}

#[test]
fn a_ping_marks_a_point_of_the_map() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    assert_eq!(
        ping(&mut harness, PingTarget::MapPoint { track, point: 4 }),
        Reply::CalloutPlaced {
            pane: CalloutPane::Map
        }
    );
    let callouts = super::callouts(&harness, CalloutPane::Map);
    assert_eq!(callouts.len(), 1);
    assert!(matches!(callouts[0], CalloutTarget::MapPoint(_)));
}

#[rstest]
#[case::a_label_makes_the_callout_stay(None, Some("Ping"), CalloutLifetime::Persistent)]
#[case::an_unlabeled_callout_arrives_and_leaves(None, None, CalloutLifetime::Transient)]
#[case::the_flag_keeps_an_unlabeled_callout(Some(true), None, CalloutLifetime::Persistent)]
#[case::the_flag_releases_a_labeled_callout(Some(false), Some("Ping"), CalloutLifetime::Transient)]
fn a_ping_stays_when_it_carries_a_label_and_leaves_otherwise(
    #[case] persistent: Option<bool>,
    #[case] label: Option<&str>,
    #[case] expected: CalloutLifetime,
) {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    session::execute(
        &mut harness,
        Request::Ping(Ping {
            label: label.map(str::to_owned),
            persistent,
            ..ping_of(PingTarget::MapPoint { track, point: 4 })
        }),
    );
    assert_eq!(
        super::callout_lifetimes(&harness, CalloutPane::Map),
        [expected]
    );
}

#[test]
fn a_ping_leaves_the_camera_where_it_is_by_default() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    ping(&mut harness, PingTarget::MapPoint { track, point: 4 });
    let shared = harness.state().shared.borrow();
    assert!(shared.map_center_request.is_none());
    assert!(shared.frame_bounds_request.is_none());
    assert!(shared.pending_plot_view.is_none());
}

#[test]
fn a_ping_tells_the_desktop_user_that_a_callout_placed() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    ping(&mut harness, PingTarget::MapPoint { track, point: 4 });
    harness.run_steps(3);
    assert!(
        session::visible_action_notices(&harness).contains(&"MCP placed a callout"),
        "the desktop user learns that a callout placed"
    );
}

#[test]
fn clearing_the_callouts_tells_the_desktop_user_that_they_are_gone() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    ping(&mut harness, PingTarget::MapPoint { track, point: 4 });
    session::execute(
        &mut harness,
        Request::ClearCallouts(ClearCallouts {
            pane: CalloutScope::Pane(CalloutPane::Map),
        }),
    );
    harness.run_steps(3);
    assert!(
        session::visible_action_notices(&harness).contains(&"MCP removed the callouts"),
        "the desktop user learns that the callouts went away"
    );
}

#[test]
fn a_ping_marks_a_position_that_no_track_owns() {
    let mut harness = ui_tests::app_with_a_recording();
    assert_eq!(
        ping(
            &mut harness,
            PingTarget::MapPosition {
                latitude_deg: 55.0,
                longitude_deg: 12.0,
            }
        ),
        Reply::CalloutPlaced {
            pane: CalloutPane::Map
        }
    );
    assert_eq!(
        super::callouts(&harness, CalloutPane::Map),
        [CalloutTarget::MapPosition {
            latitude: Latitude::new(55.0),
            longitude: Longitude::new(12.0),
        }]
    );
}

#[test]
fn a_position_outside_the_globe_is_rejected() {
    let mut harness = ui_tests::app_with_a_recording();
    assert_eq!(
        ping(
            &mut harness,
            PingTarget::MapPosition {
                latitude_deg: 95.0,
                longitude_deg: 12.0,
            }
        ),
        ErrorCode::InvalidPosition.into()
    );
    assert_eq!(super::callouts(&harness, CalloutPane::Map), []);
}

#[test]
fn the_pings_of_a_pane_stay_beside_each_other() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    for point in [4, 8] {
        assert_eq!(
            ping(&mut harness, PingTarget::MapPoint { track, point }),
            Reply::CalloutPlaced {
                pane: CalloutPane::Map
            }
        );
    }
    assert_eq!(super::callouts(&harness, CalloutPane::Map).len(), 2);
}

#[test]
fn a_ping_without_the_existing_pings_replaces_them() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    for point in [4, 8] {
        session::execute(
            &mut harness,
            Request::Ping(Ping {
                keep_existing: Some(false),
                ..ping_of(PingTarget::MapPoint { track, point })
            }),
        );
    }
    assert_eq!(super::callouts(&harness, CalloutPane::Map).len(), 1);
}

#[test]
fn clearing_the_callouts_removes_the_pings_of_the_pane() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    ping(&mut harness, PingTarget::MapPoint { track, point: 4 });
    assert_eq!(
        session::execute(
            &mut harness,
            Request::ClearCallouts(ClearCallouts {
                pane: CalloutScope::Pane(CalloutPane::Map),
            }),
        ),
        Reply::CalloutsCleared {
            pane: CalloutScope::Pane(CalloutPane::Map),
            cleared: 1,
        }
    );
    assert_eq!(super::callouts(&harness, CalloutPane::Map), []);
}

#[test]
fn a_ping_for_a_hidden_track_reports_the_missing_geometry() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .tree
        .set_all_enabled(false);
    assert_eq!(
        ping(&mut harness, PingTarget::MapPoint { track, point: 4 }),
        ErrorCode::NoVisibleMapGeometry.into()
    );
    assert_eq!(super::callouts(&harness, CalloutPane::Map), []);
}

#[test]
fn a_ping_on_the_plot_marks_the_span_of_the_track_and_reveals_the_plot() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let app = harness.state_mut();
    app.tiles_tree.tiles.set_visible(app.plot_tile_id, false);
    let time = ui_tests::sdk_base_time() + SignedDuration::from_secs(10);
    assert_eq!(
        ping(
            &mut harness,
            PingTarget::PlotTime {
                track,
                time,
                series: None,
            }
        ),
        Reply::CalloutPlaced {
            pane: CalloutPane::Plot
        }
    );
    assert!(
        harness
            .state()
            .tiles_tree
            .tiles
            .is_visible(harness.state().plot_tile_id)
    );
    let callouts = super::callouts(&harness, CalloutPane::Plot);
    assert_eq!(callouts.len(), 1);
    let CalloutTarget::PlotRange { time: range, .. } = callouts[0] else {
        panic!("expected a plot range");
    };
    let expected = gt_types::chrono_timestamp(time);
    assert_eq!(range.start, expected);
    assert_eq!(range.end, expected);
}

#[test]
fn a_ping_on_the_plot_for_a_hidden_track_reports_the_track_not_on_show() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .tree
        .set_all_enabled(false);
    let time = ui_tests::sdk_base_time() + SignedDuration::from_secs(10);
    assert_eq!(
        ping(
            &mut harness,
            PingTarget::PlotTime {
                track,
                time,
                series: None,
            }
        ),
        ErrorCode::TrackNotOnShow.into()
    );
    assert_eq!(super::callouts(&harness, CalloutPane::Plot), []);
}

#[test]
fn a_ping_asks_the_map_to_center_on_its_target() {
    let mut harness = ui_tests::app_with_a_recording();
    session::execute(
        &mut harness,
        Request::Ping(Ping {
            move_camera: true,
            ..ping_of(PingTarget::MapPosition {
                latitude_deg: 55.0,
                longitude_deg: 12.0,
            })
        }),
    );
    let shared = harness.state().shared.borrow();
    assert_eq!(shared.map_center_request, Some((55.0, 12.0)));
    drop(shared);
    assert_eq!(
        super::callouts(&harness, CalloutPane::Map),
        [CalloutTarget::MapPosition {
            latitude: Latitude::new(55.0),
            longitude: Longitude::new(12.0),
        }]
    );
}

#[test]
fn a_ping_with_a_camera_move_frames_the_span_on_the_plot() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let time = ui_tests::sdk_base_time() + SignedDuration::from_secs(10);
    session::execute(
        &mut harness,
        Request::Ping(Ping {
            move_camera: true,
            ..ping_of(PingTarget::PlotTime {
                track,
                time,
                series: None,
            })
        }),
    );
    harness.run_steps(3);
    let shared = harness.state().shared.borrow();
    assert!(shared.pending_plot_view.is_none());
    let seconds = GpsTime::from_utc(gt_types::chrono_timestamp(time)).as_secs_f64_with_subseconds();
    let range = shared.plot_state.visible_x_range().unwrap();
    assert!(range.contains(&seconds));
}

#[test]
fn a_ping_with_a_camera_move_asks_the_map_to_frame_the_range() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    session::execute(
        &mut harness,
        Request::Ping(Ping {
            move_camera: true,
            ..ping_of(PingTarget::MapPointRange {
                track,
                start: Some(2),
                end: Some(6),
            })
        }),
    );
    let shared = harness.state().shared.borrow();
    let bounds = shared.frame_bounds_request.unwrap();
    let files = shared.loaded_files.view();
    let track_ref = track.resolve(files, session::SESSION_ID).unwrap();
    let loaded = track_ref.resolve(files.files()).unwrap();
    let (latitude, longitude) = loaded.resolved_position_at(3).unwrap();
    assert!(bounds.contains(latitude, longitude));
}
