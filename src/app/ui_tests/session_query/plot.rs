use std::ops::Range;

use egui::accesskit::Role;
use egui_kittest::Harness;
use gt_loaded_files::FileHistory;
use gt_plot::SeriesValue;
use gt_session_bridge::{
    DataSpaceTarget, ErrorCode, QueryJobState, QueryMatchPosition, RangeTarget, Reply, Request,
    ShowOnPlot, TimeRange, TrackReference,
};
use gt_test_utils::{Queryable as _, fixtures};
use gt_types::{FileIdx, MetricKind, TimeRange as LoadedTimeRange, TrackIdx, TrackRef};
use gt_ui_types::{CalloutBadge, CalloutPane, CalloutTarget};
use jiff::SignedDuration;
use rstest::rstest;

use crate::app::test_util::{harness, recordings, session};
use crate::app::{App, SharedAppState, ui_tests};

#[test]
fn the_plot_frames_filtered_fix_times_across_a_clock_reversal() {
    let mut harness = ui_tests::app_with_a_recording();
    let base = ui_tests::sdk_base_time();
    let fraction = SignedDuration::from_nanos(123);
    let points = [23_500, 40_000, 21_250, 24_750, 22_500]
        .into_iter()
        .flat_map(|offset| {
            fixtures::nav_points_from(
                gt_types::chrono_timestamp(base + SignedDuration::from_millis(offset) + fraction),
                1,
                1,
            )
        })
        .collect();
    let mut track = gt_test_utils::loaded_track_with_points(points);
    track.metadata.index = 1;
    let mut recording = gt_test_utils::loaded_file_with_tracks(vec![track]);
    recording.metadata.filename = "reversal.gtd".to_owned();
    let app = harness.state_mut();
    app.tiles_tree.tiles.set_visible(app.plot_tile_id, false);
    {
        let mut shared = app.shared.borrow_mut();
        shared
            .loaded_files
            .replace_file(0, recording, FileHistory::None);
        shared.filter.set_time_bounds(
            Some(gt_types::chrono_timestamp(
                base + SignedDuration::from_secs(21),
            )),
            Some(gt_types::chrono_timestamp(
                base + SignedDuration::from_secs(30),
            )),
        );
        let SharedAppState {
            loaded_files,
            plot_state,
            ..
        } = &mut *shared;
        plot_state.rebuild_all(loaded_files.files());
        plot_state.sync_to_map = true;
        plot_state.metric_vis.set(MetricKind::Eph, false);
        plot_state.metric_vis.set(MetricKind::Velocity, false);
    }
    let track = session::first_track_reference(&mut harness);
    let target = RangeTarget::Track {
        track,
        start: Some(0),
        end: Some(5),
    };
    let request = Request::ShowOnPlot(session::show_on_plot(
        target,
        vec!["eph".to_owned(), "util_all".to_owned()],
    ));
    assert_eq!(
        session::execute(&mut harness, request),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_millis(21_250) + fraction,
                end: base + SignedDuration::from_millis(24_750) + fraction,
            },
        }
    );
    assert!(harness.state().plot_is_visible());
    harness.run_steps(3);
    harness.get_by_label("reversal.gtd / Track 1 / Points 0 to 4");
    harness
        .get_by_role_and_label(Role::Button, "Dismiss plot presentation")
        .click();
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label("Dismiss plot presentation")
            .is_none()
    );
    let shared = harness.state().shared.borrow();
    let state = &shared.plot_state;
    let base = base.as_second() as f64 + fraction.as_secs_f64();
    assert_eq!(state.visible_x_range(), Some(base + 20.25..=base + 25.75));
    assert!(state.sync_to_map);
    assert!(state.show_advanced_metrics);
    assert!(state.metric_vis.field(MetricKind::Eph));
    assert!(!state.metric_vis.field(MetricKind::Velocity));
    assert!(shared.pending_session_plot.is_none());
}

#[test]
fn the_plot_syncs_again_when_the_map_time_range_changes() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let target = RangeTarget::Track {
        track,
        start: Some(20),
        end: Some(24),
    };
    let frame = Request::ShowOnPlot(session::show_on_plot(target, Vec::new()));
    let time = ui_tests::sdk_base_time();
    let reply = Reply::PlotFramed {
        track,
        time_range: TimeRange {
            start: time + SignedDuration::from_secs(20),
            end: time + SignedDuration::from_secs(23),
        },
    };
    assert_eq!(session::execute(&mut harness, frame.clone()), reply);
    harness.run_steps(3);
    let base = ui_tests::sdk_base_time().as_second() as f64;
    let framed = base + 19.0..=base + 24.0;
    assert_eq!(
        harness.state().shared.borrow().plot_state.visible_x_range(),
        Some(framed.clone())
    );
    harness.get_by_label_contains("Track 1 / Points 20 to 23");

    let target = RangeTarget::Track {
        track,
        start: Some(40),
        end: Some(45),
    };
    let map = Request::ShowOnMap(session::show_on_map(target));
    assert_eq!(
        session::execute(&mut harness, map.clone()),
        Reply::MapRangeFramed {
            track,
            start: 40,
            end: 45
        }
    );
    harness.run_steps(3);
    let shared = harness.state().shared.borrow();
    let range = shared
        .map_drawn_time_range
        .expect("the map reported the range of the fixes it drew");
    let map_range = range.start.timestamp() as f64..=range.end.timestamp() as f64;
    assert_ne!(map_range, framed);
    assert_eq!(shared.plot_state.visible_x_range(), Some(map_range.clone()));
    assert!(shared.plot_state.sync_to_map);
    drop(shared);
    harness.get_by_role_and_label(Role::Button, "Dismiss plot presentation");

    assert_eq!(session::execute(&mut harness, frame), reply);
    harness.step();
    harness.state().shared.borrow_mut().map_center_request = Some((0.0, 0.0));
    harness.run_steps(3);
    {
        let shared = harness.state().shared.borrow();
        assert_eq!(shared.map_drawn_time_range, None);
        assert_eq!(shared.plot_state.visible_x_range(), Some(framed));
    }

    assert_eq!(
        session::execute(&mut harness, map),
        Reply::MapRangeFramed {
            track,
            start: 40,
            end: 45
        }
    );
    harness.run_steps(3);
    let shared = harness.state().shared.borrow();
    assert_eq!(shared.map_drawn_time_range, Some(range));
    assert_eq!(shared.plot_state.visible_x_range(), Some(map_range));
}

#[rstest]
#[case::current_job(false)]
#[case::replaced_job(true)]
fn a_query_plot_request_waits_for_a_drawable_pane(#[case] replace_job: bool) {
    let mut harness = ui_tests::app_with_a_recording();
    let point_at = ui_tests::sdk_base_time() + SignedDuration::from_secs(20);
    {
        let mut shared = harness.state_mut().shared.borrow_mut();
        let chrono_point_at = gt_types::chrono_timestamp(point_at);
        shared
            .filter
            .set_time_bounds(Some(chrono_point_at), Some(chrono_point_at));
        shared.plot_state.metric_vis.set(MetricKind::Eph, false);
    }
    let job = session::start_query(&mut harness, "points | where velocity > 1 km/h");
    assert!(matches!(
        session::wait_for_query_to_stop(&mut harness, job),
        QueryJobState::Completed { .. }
    ));
    let target = RangeTarget::QueryMatch {
        job,
        query: 0,
        matched: QueryMatchPosition::default(),
    };
    let track = session::first_track_reference(&mut harness);
    harness.set_size(egui::vec2(100.0, 60.0));
    let mut reply = session::begin(
        &mut harness,
        Request::ShowOnPlot(session::show_on_plot(target, vec!["eph".to_owned()])),
    );
    harness.step();
    assert_eq!(reply.try_recv().unwrap(), None);
    assert!(!session::visible_action_notices(&harness).contains(&"MCP framed the plot"));
    assert!(
        harness
            .query_by_label("Dismiss plot presentation")
            .is_none()
    );
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .pending_session_plot
            .is_some()
    );
    if replace_job {
        assert_ne!(session::start_query(&mut harness, "points"), job);
        harness.step();
        assert!(
            harness
                .state()
                .shared
                .borrow()
                .pending_session_plot
                .is_none()
        );
    }
    harness.set_size(egui::vec2(1024.0, 700.0));
    harness.run_steps(3);
    let expected = if replace_job {
        ErrorCode::PlotPresentationStale.into()
    } else {
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: point_at,
                end: point_at,
            },
        }
    };
    assert_eq!(reply.try_recv().unwrap(), Some(expected));
    assert_eq!(
        session::visible_action_notices(&harness).contains(&"MCP framed the plot"),
        !replace_job
    );
    assert_eq!(
        harness
            .query_by_label_contains("Track 1 / Query 1 match 1")
            .is_some(),
        !replace_job
    );
    let shared = harness.state().shared.borrow();
    let point = point_at.as_second() as f64;
    let extent = point - 1.0..=point + 1.0;
    assert_eq!(
        shared.plot_state.metric_vis.field(MetricKind::Eph),
        !replace_job
    );
    if !replace_job {
        assert_eq!(shared.plot_state.visible_x_range(), Some(extent));
    }
    assert!(shared.pending_session_plot.is_none());
    drop(shared);
    if !replace_job {
        assert_ne!(session::start_query(&mut harness, "points"), job);
        harness.run_steps(2);
        assert!(
            harness
                .query_by_label("Dismiss plot presentation")
                .is_none()
        );
    }
}

#[test]
fn hiding_the_plot_clears_its_applied_presentation() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let target = RangeTarget::Track {
        track,
        start: Some(20),
        end: Some(24),
    };
    assert!(matches!(
        session::execute(
            &mut harness,
            Request::ShowOnPlot(session::show_on_plot(target, Vec::new()))
        ),
        Reply::PlotFramed { track: framed, .. } if framed == track
    ));
    harness.run_steps(3);
    harness.get_by_role_and_label(Role::Button, "Dismiss plot presentation");
    let hide = harness
        .get_by_role_and_label(Role::Button, "Hide plot")
        .rect()
        .center();
    harness.hover_at(hide);
    harness.step();
    let mut pending = session::begin(&mut harness, self::request(track, 25..28, &["eph"]));
    for pressed in [true, false] {
        harness.input_mut().events.push(egui::Event::PointerButton {
            pos: hide,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        harness.step();
        if pressed {
            assert_eq!(pending.try_recv().unwrap(), None);
        }
    }
    assert_eq!(
        pending.try_recv().unwrap(),
        Some(ErrorCode::PlotPresentationSuperseded.into())
    );
    harness.step();
    assert!(!harness.state().plot_is_visible());
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .presented_session_plot
            .is_none()
    );
    assert!(
        harness
            .query_by_label("Dismiss plot presentation")
            .is_none()
    );
}

#[rstest]
#[case::expired(false)]
#[case::cancelled(true)]
fn an_offscreen_plot_request_leaves_the_previous_view(#[case] cancel: bool) {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .plot_state
        .sync_to_map = false;
    assert!(matches!(
        session::execute(&mut harness, self::request(track, 20..24, &[])),
        Reply::PlotFramed { .. }
    ));
    harness.run_steps(2);
    let old_view = harness.state().shared.borrow().plot_state.visible_x_range();
    let app = harness.state_mut();
    app.tiles_tree.tiles.set_visible(app.plot_tile_id, false);
    app.shared
        .borrow_mut()
        .plot_state
        .metric_vis
        .set(MetricKind::Eph, false);
    let mut reply = session::begin(&mut harness, self::request(track, 40..44, &["eph"]));
    assert!(harness.state().plot_is_visible());
    let _ = harness::step_minimized_logic(&mut harness);
    assert_eq!(reply.try_recv().unwrap(), None);
    assert!(matches!(
        session::execute(&mut harness, Request::GetSessionState),
        Reply::SessionState { .. }
    ));
    let receive = if cancel {
        drop(reply);
        None
    } else {
        harness
            .state_mut()
            .shared
            .borrow_mut()
            .pending_session_plot
            .as_mut()
            .unwrap()
            .expire();
        Some(reply)
    };
    let _ = harness::step_minimized_logic(&mut harness);
    if let Some(mut reply) = receive {
        assert_eq!(
            reply.try_recv().unwrap(),
            Some(ErrorCode::PlotPresentationTimedOut.into())
        );
    }
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .pending_session_plot
            .is_none()
    );
    harness.run_steps(2);
    harness.get_by_label_contains("Track 1 / Points 20 to 23");
    let shared = harness.state().shared.borrow();
    assert!(!shared.plot_state.metric_vis.field(MetricKind::Eph));
    assert_eq!(shared.plot_state.visible_x_range(), old_view);
}

#[test]
fn only_the_newer_pending_plot_request_is_framed() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .plot_state
        .metric_vis
        .set(MetricKind::Eph, false);
    let mut first = session::begin(&mut harness, self::request(track, 20..24, &["eph"]));
    let mut second = session::begin(&mut harness, self::request(track, 40..44, &["velocity"]));
    assert_eq!(
        first.try_recv().unwrap(),
        Some(ErrorCode::PlotPresentationSuperseded.into())
    );
    assert_eq!(second.try_recv().unwrap(), None);
    harness.step();
    let time = ui_tests::sdk_base_time();
    assert_eq!(
        second.try_recv().unwrap(),
        Some(Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: time + SignedDuration::from_secs(40),
                end: time + SignedDuration::from_secs(43),
            },
        })
    );
    let shared = harness.state().shared.borrow();
    assert!(!shared.plot_state.metric_vis.field(MetricKind::Eph));
    assert!(shared.plot_state.metric_vis.field(MetricKind::Velocity));
}

#[derive(Clone, Copy)]
enum CompetingPlotInput {
    AxisDrag,
    MapWheel,
    PlotWheel,
}

#[rstest]
#[case::plot_wheel(CompetingPlotInput::PlotWheel)]
#[case::axis_drag(CompetingPlotInput::AxisDrag)]
#[case::map_wheel(CompetingPlotInput::MapWheel)]
fn plot_navigation_supersedes_framing_with_plot_owned_input(#[case] input: CompetingPlotInput) {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    {
        let mut shared = harness.state_mut().shared.borrow_mut();
        shared.plot_state.sync_to_map = false;
        shared.plot_state.metric_vis.set(MetricKind::Eph, false);
    }
    assert!(matches!(
        session::execute(&mut harness, self::request(track, 20..24, &[])),
        Reply::PlotFramed { .. }
    ));
    harness.run_steps(2);
    let in_plot = !matches!(input, CompetingPlotInput::MapWheel);
    let app = harness.state();
    let tile = if in_plot {
        app.plot_tile_id
    } else {
        app.map_tile_id
    };
    let pane = app.tiles_tree.tiles.rect(tile).unwrap();
    let y = if matches!(input, CompetingPlotInput::AxisDrag) {
        pane.bottom() - 12.0
    } else {
        egui::lerp(pane.y_range(), 0.75)
    };
    let pos = egui::pos2(pane.center().x, y);
    harness.hover_at(pos);
    harness.step();
    if matches!(input, CompetingPlotInput::AxisDrag) {
        harness.input_mut().events.push(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        harness.step();
    }
    let mut reply = session::begin(&mut harness, self::request(track, 40..44, &["eph"]));
    let event = match input {
        CompetingPlotInput::AxisDrag => egui::Event::PointerMoved(pos + egui::vec2(12.0, 0.0)),
        CompetingPlotInput::PlotWheel | CompetingPlotInput::MapWheel => egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Wheel,
            delta: egui::vec2(-60.0, 0.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        },
    };
    harness.input_mut().events.push(event);
    harness.step();
    let time = ui_tests::sdk_base_time();
    let expected = if in_plot {
        ErrorCode::PlotPresentationSuperseded.into()
    } else {
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: time + SignedDuration::from_secs(40),
                end: time + SignedDuration::from_secs(43),
            },
        }
    };
    assert_eq!(reply.try_recv().unwrap(), Some(expected));
    let shared = harness.state().shared.borrow();
    let range = shared.plot_state.visible_x_range().unwrap();
    let start = time.as_second() as f64;
    if in_plot {
        assert_ne!(range, start + 19.0..=start + 24.0);
        assert!(*range.end() < start + 30.0);
    } else {
        assert_eq!(range, start + 39.0..=start + 44.0);
    }
    assert_eq!(
        shared.plot_state.metric_vis.field(MetricKind::Eph),
        !in_plot
    );
}

fn request(track: TrackReference, points: Range<usize>, metrics: &[&str]) -> Request {
    Request::ShowOnPlot(session::show_on_plot(
        RangeTarget::Track {
            track,
            start: Some(points.start),
            end: Some(points.end),
        },
        metrics.iter().map(|metric| (*metric).to_owned()).collect(),
    ))
}

#[test]
fn a_plot_presentation_marks_a_callout() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(&mut harness, self::request(track, 1..5, &[])),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(1),
                end: base + SignedDuration::from_secs(4),
            },
        }
    );
    assert_eq!(
        super::callouts(&harness, CalloutPane::Plot),
        [CalloutTarget::PlotRange {
            track: TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
            time: LoadedTimeRange::new(
                gt_types::chrono_timestamp(base + SignedDuration::from_secs(1)),
                gt_types::chrono_timestamp(base + SignedDuration::from_secs(4)),
            ),
        }]
    );
}

#[test]
fn a_plot_callout_without_a_camera_move_keeps_the_viewport() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let app = harness.state_mut();
    app.tiles_tree.set_visible(app.plot_tile_id, true);
    harness.run_steps(2);
    let before = harness.state().shared.borrow().plot_state.visible_x_range();
    assert_eq!(
        session::execute(
            &mut harness,
            Request::ShowOnPlot(ShowOnPlot {
                target: RangeTarget::Track {
                    track,
                    start: Some(1),
                    end: Some(5),
                },
                metrics: Vec::new(),
                label: Some("the span".to_owned()),
                move_camera: false,
                keep_existing: false,
            }),
        ),
        Reply::CalloutPlaced {
            pane: CalloutPane::Plot,
        }
    );
    harness.run_steps(2);
    assert_eq!(
        harness.state().shared.borrow().plot_state.visible_x_range(),
        before
    );
    assert_eq!(
        super::callout_badges(&harness, CalloutPane::Plot),
        [CalloutBadge::WithLabel("the span".to_owned())]
    );
}

#[test]
fn a_plot_callout_reveals_the_hidden_plot() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let app = harness.state_mut();
    app.tiles_tree.set_visible(app.plot_tile_id, false);
    assert_eq!(
        session::execute(
            &mut harness,
            Request::ShowOnPlot(ShowOnPlot {
                target: RangeTarget::Track {
                    track,
                    start: Some(1),
                    end: Some(5),
                },
                metrics: Vec::new(),
                label: None,
                move_camera: false,
                keep_existing: false,
            }),
        ),
        Reply::CalloutPlaced {
            pane: CalloutPane::Plot,
        }
    );
    assert!(harness.state().plot_is_visible());
}

#[rstest]
#[case::the_new_callout_replaces_the_earlier_one(false, 1)]
#[case::the_pane_keeps_both_callouts(true, 2)]
fn a_plot_callout_keeps_the_earlier_one_only_when_the_request_asks(
    #[case] keep_existing: bool,
    #[case] expected: usize,
) {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    for (start, end) in [(1, 5), (10, 20)] {
        assert_eq!(
            session::execute(
                &mut harness,
                Request::ShowOnPlot(ShowOnPlot {
                    target: RangeTarget::Track {
                        track,
                        start: Some(start),
                        end: Some(end),
                    },
                    metrics: Vec::new(),
                    label: None,
                    move_camera: true,
                    keep_existing,
                }),
            ),
            Reply::PlotFramed {
                track,
                time_range: TimeRange {
                    start: ui_tests::sdk_base_time() + SignedDuration::from_secs(start as i64),
                    end: ui_tests::sdk_base_time() + SignedDuration::from_secs(end as i64 - 1),
                },
            }
        );
    }
    assert_eq!(super::callouts(&harness, CalloutPane::Plot).len(), expected);
}

#[test]
fn a_plot_request_requires_plot_metrics_and_visible_times() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let target = RangeTarget::Track {
        track,
        start: Some(3),
        end: Some(4),
    };
    let app = harness.state_mut();
    app.tiles_tree.tiles.set_visible(app.plot_tile_id, false);
    assert_eq!(
        session::execute(
            &mut harness,
            Request::ShowOnPlot(session::show_on_plot(
                target.clone(),
                vec!["time".to_owned()]
            )),
        ),
        ErrorCode::InvalidPlotMetric.into()
    );
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .tree
        .toggle_file_check(FileIdx::new(0));
    assert_eq!(
        session::execute(
            &mut harness,
            Request::ShowOnPlot(session::show_on_plot(target, Vec::new())),
        ),
        ErrorCode::NoVisiblePlotTime.into()
    );
    assert!(!harness.state().plot_is_visible());
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .pending_session_plot
            .is_none()
    );
}

#[test]
fn show_on_plot_enables_and_frames_derived_accel() {
    let mut harness = ui_tests::app_with_a_recording();
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .plot_state
        .metric_vis
        .set(MetricKind::Accel, false);
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(&mut harness, self::request(track, 1..5, &["accel"])),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(1),
                end: base + SignedDuration::from_secs(4),
            },
        }
    );
    let shared = harness.state().shared.borrow();
    assert!(shared.plot_state.metric_vis.field(MetricKind::Accel));
    assert!(shared.pending_session_plot.is_none());
}

#[test]
fn show_on_plot_enables_and_frames_a_channel_of_the_recording() {
    let mut harness = ui_tests::app_with_recording_bytes(recordings::accel_channel_gtd_bytes(28.0));
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .plot_state
        .channel_vis
        .set("accel", false);
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(&mut harness, self::request(track, 1..5, &["@accel"])),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(1),
                end: base + SignedDuration::from_secs(4),
            },
        }
    );
    let shared = harness.state().shared.borrow();
    assert!(shared.plot_state.show_channels);
    assert!(shared.plot_state.channel_vis.is_visible("accel"));
}

fn data_space_request(target: DataSpaceTarget, metrics: &[&str]) -> Request {
    Request::ShowOnPlot(session::show_on_plot(
        RangeTarget::DataSpace(target),
        metrics.iter().map(|metric| (*metric).to_owned()).collect(),
    ))
}

#[test]
fn show_on_plot_frames_a_moment_of_the_recording() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: Some(base + SignedDuration::from_secs(2)),
                    start: None,
                    end: None,
                    series: None,
                },
                &[],
            ),
        ),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(2),
                end: base + SignedDuration::from_secs(2),
            },
        }
    );
}

#[test]
fn show_on_plot_frames_a_span_of_the_recording() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: None,
                    start: Some(base + SignedDuration::from_secs(2)),
                    end: Some(base + SignedDuration::from_secs(4)),
                    series: None,
                },
                &[],
            ),
        ),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(2),
                end: base + SignedDuration::from_secs(4),
            },
        }
    );
}

#[test]
fn show_on_plot_frames_the_fixes_that_enclose_a_moment_between_them() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: Some(base + SignedDuration::from_millis(2_500)),
                    start: None,
                    end: None,
                    series: None,
                },
                &[],
            ),
        ),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(2),
                end: base + SignedDuration::from_secs(3),
            },
        }
    );
}

#[test]
fn show_on_plot_enables_the_series_a_data_space_target_points_at() {
    let mut harness = ui_tests::app_with_recording_bytes(recordings::accel_channel_gtd_bytes(28.0));
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .plot_state
        .channel_vis
        .set("accel", false);
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: Some(base + SignedDuration::from_secs(2)),
                    start: None,
                    end: None,
                    series: Some("@accel".to_owned()),
                },
                &[],
            ),
        ),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(2),
                end: base + SignedDuration::from_secs(2),
            },
        }
    );
    let shared = harness.state().shared.borrow();
    assert!(shared.plot_state.show_channels);
    assert!(shared.plot_state.channel_vis.is_visible("accel"));
}

#[test]
fn show_on_plot_enables_the_metric_and_the_series_of_a_data_space_target() {
    let mut harness = ui_tests::app_with_recording_bytes(recordings::accel_channel_gtd_bytes(28.0));
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .plot_state
        .channel_vis
        .set("accel", false);
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: Some(base + SignedDuration::from_secs(2)),
                    start: None,
                    end: None,
                    series: Some("@accel".to_owned()),
                },
                &["velocity"],
            ),
        ),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(2),
                end: base + SignedDuration::from_secs(2),
            },
        }
    );
    let shared = harness.state().shared.borrow();
    assert!(shared.plot_state.metric_vis.field(MetricKind::Velocity));
    assert!(shared.plot_state.channel_vis.is_visible("accel"));
}

#[rstest]
#[case::a_metric("heading", 20.0)]
#[case::a_channel_component("@accel.x", 0.2)]
fn show_on_plot_marks_the_value_of_the_series_a_data_space_target_points_at(
    #[case] series: &str,
    #[case] expected: f64,
) {
    let mut harness = ui_tests::app_with_recording_bytes(recordings::accel_channel_gtd_bytes(28.0));
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: Some(base + SignedDuration::from_secs(2)),
                    start: None,
                    end: None,
                    series: Some(series.to_owned()),
                },
                &[],
            ),
        ),
        Reply::PlotFramed {
            track,
            time_range: TimeRange {
                start: base + SignedDuration::from_secs(2),
                end: base + SignedDuration::from_secs(2),
            },
        }
    );
    let expected_time = gt_types::chrono_timestamp(base + SignedDuration::from_secs(2));
    {
        let shared = harness.state().shared.borrow();
        let target = shared
            .plot_state
            .target_value()
            .expect("the value the target points at");
        assert_eq!(target.value, expected);
        assert_eq!(target.time, expected_time);
    }
    assert_eq!(
        super::callouts(&harness, CalloutPane::Plot),
        [CalloutTarget::PlotPoint {
            track: TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
            series_value: SeriesValue {
                time: expected_time,
                value: expected,
            },
        }]
    );
}

#[test]
fn unloading_the_recording_takes_the_marked_point_with_it() {
    let mut harness = ui_tests::app_with_recording_bytes(recordings::accel_channel_gtd_bytes(28.0));
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    session::execute(
        &mut harness,
        data_space_request(
            DataSpaceTarget {
                track,
                time: Some(base + SignedDuration::from_secs(2)),
                start: None,
                end: None,
                series: Some("@accel.x".to_owned()),
            },
            &[],
        ),
    );
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .plot_state
            .target_value()
            .is_some(),
        "the request marked the point"
    );

    harness.state_mut().shared.borrow_mut().tree.pending_unload =
        Some(vec![gt_side_panel::NodeKey::File(FileIdx::new(0))]);
    harness.run_steps(3);

    assert!(
        harness
            .state()
            .shared
            .borrow()
            .plot_state
            .target_value()
            .is_none(),
        "the marker went with the recording"
    );
}

#[test]
fn show_on_plot_rejects_a_data_space_target_without_a_span() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: None,
                    start: Some(base + SignedDuration::from_secs(2)),
                    end: None,
                    series: None,
                },
                &[],
            ),
        ),
        ErrorCode::InvalidDataSpaceTarget.into()
    );
}

#[test]
fn show_on_plot_rejects_a_data_space_target_the_recording_does_not_cover() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: Some(base + SignedDuration::from_hours(1)),
                    start: None,
                    end: None,
                    series: None,
                },
                &[],
            ),
        ),
        ErrorCode::DataSpaceTargetOutsideTrack.into()
    );
}

#[test]
fn show_on_plot_rejects_a_data_space_target_naming_a_series_missing_from_the_track() {
    let mut harness = ui_tests::app_with_a_recording();
    harness::drop_file_and_wait_for_load(
        &mut harness,
        harness::TestDroppedFile::bytes(recordings::accel_channel_gtd_bytes(28.0), "accel.gtd"),
    );
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: Some(base + SignedDuration::from_secs(2)),
                    start: None,
                    end: None,
                    series: Some("@accel".to_owned()),
                },
                &[],
            ),
        ),
        ErrorCode::NoPlotSeriesInTrack.into()
    );
}

#[test]
fn show_on_plot_rejects_a_data_space_target_naming_a_series_without_samples() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: Some(base + SignedDuration::from_secs(2)),
                    start: None,
                    end: None,
                    series: Some("clock_delta".to_owned()),
                },
                &[],
            ),
        ),
        ErrorCode::NoPlotSeriesSamples.into()
    );
}

#[test]
fn show_on_plot_rejects_a_span_target_naming_a_series_missing_from_the_track() {
    let mut harness = ui_tests::app_with_a_recording();
    harness::drop_file_and_wait_for_load(
        &mut harness,
        harness::TestDroppedFile::bytes(recordings::accel_channel_gtd_bytes(28.0), "accel.gtd"),
    );
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time();
    assert_eq!(
        session::execute(
            &mut harness,
            data_space_request(
                DataSpaceTarget {
                    track,
                    time: None,
                    start: Some(base + SignedDuration::from_secs(2)),
                    end: Some(base + SignedDuration::from_secs(4)),
                    series: Some("@accel".to_owned()),
                },
                &[],
            ),
        ),
        ErrorCode::NoPlotSeriesInTrack.into()
    );
}

#[test]
fn show_on_plot_rejects_a_channel_the_recording_does_not_hold() {
    let mut harness = ui_tests::app_with_recording_bytes(recordings::accel_channel_gtd_bytes(28.0));
    let track = session::first_track_reference(&mut harness);
    assert_eq!(
        session::execute(&mut harness, self::request(track, 1..5, &["@motor"])),
        ErrorCode::UnknownPlotSeries.into()
    );
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .pending_session_plot
            .is_none()
    );
}

#[test]
fn show_on_plot_transitions_smoothly_over_sync_to_map_and_signals_settled() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time().as_second() as f64;
    let framed = base + 19.0..=base + 24.0;

    harness
        .ctx
        .all_styles_mut(|style| style.animation_time = 0.2);
    let mut reply = session::begin(&mut harness, self::request(track, 20..24, &[]));
    step_by(&mut harness, 0.05);
    assert!(matches!(
        reply.try_recv().unwrap(),
        Some(Reply::PlotFramed { track: framed_track, .. }) if framed_track == track
    ));
    {
        let mut shared = harness.state().shared.borrow_mut();
        assert!(shared.plot_state.sync_to_map);
        assert!(shared.plot_state.is_viewport_transitioning());
        assert!(!shared.plot_state.take_viewport_settled());
        assert_ne!(shared.plot_state.visible_x_range(), Some(framed.clone()));
    }

    for _ in 0..30 {
        step_by(&mut harness, 0.05);
        if !harness
            .state()
            .shared
            .borrow()
            .plot_state
            .is_viewport_transitioning()
        {
            break;
        }
    }
    let mut shared = harness.state().shared.borrow_mut();
    assert!(!shared.plot_state.is_viewport_transitioning());
    assert!(shared.plot_state.take_viewport_settled());
    assert!(!shared.plot_state.take_viewport_settled());
    assert_eq!(shared.plot_state.visible_x_range(), Some(framed.clone()));
    drop(shared);

    harness.run_steps(3);
    assert_eq!(
        harness.state().shared.borrow().plot_state.visible_x_range(),
        Some(framed)
    );
}

#[test]
fn user_scroll_aborts_active_transition_and_keeps_plot_presentation() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .plot_state
        .sync_to_map = false;
    harness
        .ctx
        .all_styles_mut(|style| style.animation_time = 0.2);

    let mut reply = session::begin(&mut harness, self::request(track, 20..24, &[]));
    step_by(&mut harness, 0.05);
    assert!(matches!(
        reply.try_recv().unwrap(),
        Some(Reply::PlotFramed { .. })
    ));
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .plot_state
            .is_viewport_transitioning()
    );

    let pane = harness
        .state()
        .tiles_tree
        .tiles
        .rect(harness.state().plot_tile_id)
        .unwrap();
    let pos = egui::pos2(pane.center().x, egui::lerp(pane.y_range(), 0.75));
    harness.hover_at(pos);
    step_by(&mut harness, 0.05);
    harness.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        source: egui::MouseWheelSource::Wheel,
        delta: egui::vec2(-60.0, 0.0),
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
    });
    step_by(&mut harness, 0.05);

    {
        let mut shared = harness.state().shared.borrow_mut();
        assert!(!shared.plot_state.is_viewport_transitioning());
        assert!(!shared.plot_state.take_viewport_settled());
        assert!(shared.presented_session_plot.is_some());
    }
    harness.get_by_role_and_label(Role::Button, "Dismiss plot presentation");
}

#[test]
fn zero_animation_time_snaps_plot_viewport_and_preserves_manual_y_lock() {
    let mut harness = ui_tests::app_with_a_recording();
    let track = session::first_track_reference(&mut harness);
    let base = ui_tests::sdk_base_time().as_second() as f64;
    let framed = base + 19.0..=base + 24.0;
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .plot_state
        .sync_to_map = false;
    harness
        .ctx
        .all_styles_mut(|style| style.animation_time = 0.0);

    assert!(matches!(
        session::execute(&mut harness, self::request(track, 20..24, &[])),
        Reply::PlotFramed { .. }
    ));
    {
        let mut shared = harness.state().shared.borrow_mut();
        assert!(!shared.plot_state.is_viewport_transitioning());
        assert!(shared.plot_state.take_viewport_settled());
        assert_eq!(shared.plot_state.visible_x_range(), Some(framed));
    }

    let pane = harness
        .state()
        .tiles_tree
        .tiles
        .rect(harness.state().plot_tile_id)
        .unwrap();
    let pos = egui::pos2(pane.center().x, egui::lerp(pane.y_range(), 0.75));
    harness.hover_at(pos);
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(pos + egui::vec2(0.0, 40.0)));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: pos + egui::vec2(0.0, 40.0),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();

    let locked_y = harness
        .state()
        .shared
        .borrow()
        .plot_state
        .visible_y_range()
        .expect("plot y range after drag");

    assert!(matches!(
        session::execute(&mut harness, self::request(track, 40..44, &["eph"])),
        Reply::PlotFramed { .. }
    ));
    let after_y = harness
        .state()
        .shared
        .borrow()
        .plot_state
        .visible_y_range()
        .expect("plot y range after framing");
    assert_eq!(after_y, locked_y);
}

fn step_by(harness: &mut Harness<'_, App>, dt: f64) {
    let time = harness.ctx.input(|input| input.time);
    harness.input_mut().time = Some(time + dt);
    harness.step();
}
