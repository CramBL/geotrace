use egui::epaint::Shape;
use egui_kittest::{Harness, kittest::Queryable as _};
use egui_phosphor::regular::ARROW_LINE_UP_LEFT as ICON_ARROW_LINE_UP_LEFT;
use egui_phosphor::regular::DOTS_SIX as ICON_DOTS_SIX;
use geotrace_sdk::{
    Angle, NavFileBuilder, NavFix, NavFixTime, SatelliteCoverage, SatelliteScope,
    SatelliteUsageReport, SignedDuration, SolutionState,
};
use gt_test_utils::{HarnessInteraction as _, recording_fixtures};
use gt_types::{FileIdx, FixRef, MetricKind, PointIdx, TrackIdx, TrackRef};
use gt_ui_types::{MapElementRef, MapEligibility};
use rstest::rstest;
use strum::IntoEnumIterator as _;

use crate::app::App;
use crate::app::test_util;
use crate::app::test_util::harness::TestDroppedFile;
use crate::app::ui_tests;

/// The map reports the time range of the fixes it drew, and the plot takes
/// that range as the range it follows while Sync to map is on.
#[rstest]
#[case::synced_to_the_map(true)]
#[case::not_synced_to_the_map(false)]
fn the_plot_takes_a_range_from_the_map_only_while_sync_to_map_is_on(#[case] sync_to_map: bool) {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    harness.state().shared.borrow_mut().plot_state.sync_to_map = sync_to_map;
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        TestDroppedFile::bytes(recording_fixtures::minimal_gtd_bytes(), "test.gtd"),
    );
    settle_the_camera(&mut harness);

    let shared = harness.state().shared.borrow();
    let range = shared
        .map_drawn_time_range
        .expect("the map reported the range of the fixes it drew");
    let applied = shared.plot_state.applied_map_x_range();
    if sync_to_map {
        assert_eq!(
            applied,
            Some(range.start.as_second() as f64..=range.end.as_second() as f64)
        );
    } else {
        assert_eq!(applied, None);
    }
}

/// The frames the camera gets to stop moving.
const MAX_SETTLE_FRAMES: u32 = 30;

/// Runs the frames the camera needs to settle.
fn step_until_the_camera_settles(harness: &mut Harness<App>) {
    for _ in 0..MAX_SETTLE_FRAMES {
        harness.step();
        if !harness.state().map.is_camera_transitioning() {
            break;
        }
    }
}

/// Runs the frames the camera needs to settle, and two more frames for the
/// map to report the fixes it drew and the plot to take them.
fn settle_the_camera(harness: &mut Harness<App>) {
    step_until_the_camera_settles(harness);
    harness.run_steps(2);
}

#[test]
fn sync_to_map_pauses_during_camera_transition_and_syncs_after_settling() {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_step_dt(0.05)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    harness.state().shared.borrow_mut().plot_state.sync_to_map = true;
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        TestDroppedFile::bytes(recording_fixtures::minimal_gtd_bytes(), "test.gtd"),
    );
    settle_the_camera(&mut harness);
    let initial_range = harness
        .state()
        .shared
        .borrow()
        .map_drawn_time_range
        .expect("the map reported the range of the fixes it drew");
    let framed = harness
        .state()
        .map
        .viewport_geo_bounds()
        .expect("the map framed the recording");
    let centre = (
        (framed.lat_min + framed.lat_max) / 2.0,
        (framed.lon_min + framed.lon_max) / 2.0,
    );

    harness
        .ctx
        .all_styles_mut(|style| style.animation_time = 0.2);
    harness.state().shared.borrow_mut().map_center_request = Some((0.0, 0.0));
    harness.run_steps(2);
    assert!(harness.state().map.is_camera_transitioning());
    // The camera moves, so the plot drops the range it took from the map.
    assert_eq!(
        harness
            .state()
            .shared
            .borrow()
            .plot_state
            .applied_map_x_range(),
        None
    );

    step_until_the_camera_settles(&mut harness);
    assert!(!harness.state().map.is_camera_transitioning());
    harness.step();
    // The camera settled where the recording is not, so the map has no fix
    // in view.
    assert_eq!(harness.state().shared.borrow().map_drawn_time_range, None);
    assert_eq!(
        harness
            .state()
            .shared
            .borrow()
            .plot_state
            .applied_map_x_range(),
        None
    );

    // The camera returns to the recording, and the plot takes the range of
    // the fixes the map draws there.
    harness.state().shared.borrow_mut().map_center_request = Some(centre);
    settle_the_camera(&mut harness);
    assert_eq!(
        harness.state().shared.borrow().map_drawn_time_range,
        Some(initial_range)
    );
    assert_eq!(
        harness
            .state()
            .shared
            .borrow()
            .plot_state
            .applied_map_x_range(),
        Some(initial_range.start.as_second() as f64..=initial_range.end.as_second() as f64)
    );
}

/// Moves the legend overlay away from its docked position and expands it,
/// for tests that exercise dragging it back.
fn detach_legend(harness: &mut Harness<App>, offset: egui::Vec2) {
    {
        let mut shared = harness.state_mut().shared.borrow_mut();
        shared.plot_state.file_legend_offset = offset;
        shared.plot_state.file_legend_collapsed = false;
    }
    harness.run_steps(2);
}

#[test]
fn legend_redock_icon_resets_offset_to_default() {
    let mut harness = ui_tests::harness_with_three_files_loaded();
    detach_legend(&mut harness, egui::vec2(220.0, 120.0));

    harness.get_by_label(ICON_ARROW_LINE_UP_LEFT).click();
    harness.step();

    let offset = harness
        .state()
        .shared
        .borrow()
        .plot_state
        .file_legend_offset;
    assert!(
        gt_plot::legend_is_docked(offset),
        "expected legend to re-dock at {:?}, got ({:.2},{:.2})",
        gt_plot::LEGEND_DOCK_OFFSET,
        offset.x,
        offset.y
    );
}

#[test]
fn dragging_files_header_far_across_many_frames_does_not_snap_back() {
    let mut harness = ui_tests::harness_with_three_files_loaded();

    let start = harness.get_by_label(ICON_DOTS_SIX).rect().center();
    harness.press_drag_release(start, egui::vec2(200.0, 150.0), 10);

    let offset = harness
        .state()
        .shared
        .borrow()
        .plot_state
        .file_legend_offset;
    assert!(
        !gt_plot::legend_is_docked(offset),
        "expected legend dragged far away to stay detached, got ({:.2},{:.2})",
        offset.x,
        offset.y
    );
}

/// Only the snap can dock the legend from this release point: it is 21 points
/// from the dock, inside the snap radius and past the tolerance
/// `gt_plot::legend_is_docked` allows.
#[test]
fn a_legend_drag_released_short_of_the_dock_snaps_to_it() {
    let mut harness = ui_tests::harness_with_three_files_loaded();
    detach_legend(&mut harness, egui::vec2(220.0, 120.0));

    let start = harness.get_by_label(ICON_DOTS_SIX).rect().center();
    harness.press_drag_release(start, egui::vec2(-195.0, -95.0), 1);

    let offset = harness
        .state()
        .shared
        .borrow()
        .plot_state
        .file_legend_offset;
    assert!(
        gt_plot::legend_is_docked(offset),
        "expected the legend released near the dock to snap to {:?}, got ({:.2},{:.2})",
        gt_plot::LEGEND_DOCK_OFFSET,
        offset.x,
        offset.y
    );
}

#[derive(Clone, Copy)]
enum CountSampleFixture {
    Isolated,
    Decimated,
}

impl CountSampleFixture {
    fn recording(self) -> Vec<u8> {
        let count = match self {
            Self::Isolated => 3,
            Self::Decimated => 12_000,
        };
        let mut recorder = NavFileBuilder::new().open();
        for index in 0..count {
            let time = ui_tests::base_time() + SignedDuration::from_millis(i64::from(index) * 200);
            recorder.add_nav_fix(
                NavFix::builder()
                    .time(NavFixTime::Receiver(time))
                    .lat(Angle::degrees(
                        51.5 + f64::from(index) * FIX_LATITUDE_STEP_DEG,
                    ))
                    .lon(Angle::degrees(-0.1))
                    .heading(Angle::degrees(0.0))
                    .state(SolutionState::Fix)
                    .build(),
            );
            if matches!(self, Self::Decimated) || index == 1 {
                recorder.add_satellite_usage_report(
                    SatelliteUsageReport::builder()
                        .time(NavFixTime::Receiver(time + SignedDuration::from_millis(50)))
                        .scope(SatelliteScope::Global)
                        .coverage(SatelliteCoverage::Partial)
                        .reported_count(8 + index % 5)
                        .satellites(Vec::new())
                        .build(),
                );
            }
        }
        let mut bytes = Vec::new();
        recorder
            .finish()
            .expect("valid recording")
            .write(&mut bytes)
            .expect("write to memory");
        bytes
    }

    fn drawn_sample(self, harness: &Harness<'_, App>) -> egui::Pos2 {
        let app = harness.state();
        let pane = app
            .tiles_tree
            .tiles
            .rect(app.plot_tile_id)
            .expect("plot pane");
        let mut shapes = Vec::new();
        let mut pending: Vec<_> = harness
            .output()
            .shapes
            .iter()
            .map(|clipped| &clipped.shape)
            .collect();
        while let Some(shape) = pending.pop() {
            match shape {
                Shape::Vec(children) => pending.extend(children),
                shape => shapes.push(shape),
            }
        }
        match self {
            Self::Isolated => shapes
                .iter()
                .find_map(|shape| match shape {
                    Shape::Circle(circle)
                        if pane.contains(circle.center) && (circle.radius - 3.0).abs() < 0.001 =>
                    {
                        Some(circle.center)
                    }
                    _ => None,
                })
                .expect("isolated count dot"),
            Self::Decimated => {
                let line = shapes
                    .iter()
                    .filter_map(|shape| match shape {
                        Shape::Path(path)
                            if !path.closed
                                && (path.stroke.width - gt_plot::DEFAULT_PLOT_LINE_WIDTH).abs()
                                    < 0.001
                                && path.points.iter().all(|point| pane.contains(*point)) =>
                        {
                            Some(path)
                        }
                        _ => None,
                    })
                    .max_by_key(|path| path.points.len())
                    .expect("count line");
                assert!(
                    line.points.len() < 12_000,
                    "the renderer selected a coarse mipmap level"
                );
                assert!(line.points.len() > 2);
                *line
                    .points
                    .get(line.points.len() / 2)
                    .expect("middle rendered sample")
            }
        }
    }
}

#[rstest]
#[case::isolated(CountSampleFixture::Isolated)]
#[case::decimated(CountSampleFixture::Decimated)]
fn count_sample_hover_highlights_its_associated_fix_through_map_policy(
    #[case] fixture: CountSampleFixture,
) {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    {
        let mut shared = harness.state().shared.borrow_mut();
        shared.plot_state.sync_to_map = false;
        for kind in MetricKind::iter() {
            shared
                .plot_state
                .metric_vis
                .set(kind, kind == MetricKind::SatsFix);
        }
    }
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        TestDroppedFile::bytes(fixture.recording(), "counts.gtd"),
    );
    harness.run_steps(3);
    let position = fixture.drawn_sample(&harness);
    harness.hover_at_and_settle(position, 3);
    let (source_fix, source_latitude) = {
        let app = harness.state();
        let shared = app.shared.borrow();
        let fix = shared
            .plot_state
            .hovered_metric_fix
            .expect("selected count source");
        assert!(shared.plot_state.plot_cursor_snapped);
        assert!(shared.highlight.plot_hover_snapped);
        assert_eq!(shared.highlight.plot_hover_point, Some(fix));
        let point = fix
            .track
            .resolve(&shared.loaded_files)
            .expect("loaded track")
            .points
            .get(fix.point.as_usize())
            .expect("source point");
        let report = point
            .satellite_evidence
            .usage
            .first()
            .expect("source report");
        assert_eq!(
            shared.highlight.plot_hover_time,
            Some(report.metadata.normalized_time.utc())
        );
        assert_eq!(
            report.metadata.normalized_time.utc() - point.tpv.time().utc(),
            SignedDuration::from_millis(50)
        );
        if matches!(fixture, CountSampleFixture::Isolated) {
            assert_eq!(fix.point, PointIdx::new(1));
            assert_eq!(
                shared.highlight.plot_hover_time,
                Some(ui_tests::base_time() + SignedDuration::from_millis(250))
            );
        }
        (fix, point.tpv.lat().as_written())
    };
    harness.state_mut().query_window.open = true;
    harness.run_steps(3);
    ui_tests::run_query(
        &mut harness,
        &format!(
            "points | where {} deg < lat and lat < {} deg | hide",
            source_latitude - FIX_LATITUDE_STEP_DEG / 2.0,
            source_latitude + FIX_LATITUDE_STEP_DEG / 2.0,
        ),
    );
    harness.state_mut().query_window.open = false;
    harness.run_steps(3);
    harness.hover_at_and_settle(position, 3);
    {
        let app = harness.state();
        let shared = app.shared.borrow();
        assert!(shared.plot_state.plot_cursor_snapped);
        assert_eq!(shared.plot_state.hovered_metric_fix, Some(source_fix));
        assert_eq!(shared.highlight.plot_hover_point, None);
        assert!(!shared.highlight.plot_hover_snapped);
        let scope = MapEligibility::new(
            shared.loaded_files.files(),
            shared.tree.visibility(),
            &shared.filter,
            app.editor_query.session().matches(),
            shared.tree.generated_marker_visibility(),
            shared.tree.event_marker_visibility(),
        )
        .with_display_mask(shared.display_mask);
        assert!(!scope.draws(MapElementRef::Fix(source_fix)));
        let next = FixRef::new(
            source_fix.track,
            PointIdx::new(source_fix.point.as_usize() + 1),
        );
        assert!(scope.draws(MapElementRef::Fix(next)));
    }
    harness
        .state()
        .shared
        .borrow_mut()
        .plot_state
        .metric_vis
        .set(MetricKind::SatsFix, false);
    harness.run_steps(3);
    {
        let shared = harness.state().shared.borrow();
        assert_eq!(shared.plot_state.hovered_metric_fix, None);
        assert!(!shared.plot_state.plot_cursor_snapped);
    }
    harness.hover_at_and_settle(egui::pos2(2.0, 2.0), 3);
    let shared = harness.state().shared.borrow();
    assert!(!shared.plot_state.plot_cursor_snapped);
    assert_eq!(shared.plot_state.hovered_time, None);
    assert_eq!(shared.plot_state.hovered_metric_fix, None);
    assert_eq!(shared.highlight.plot_hover_point, None);
    assert!(!shared.highlight.plot_hover_snapped);
}

fn recording_with_clock_delta(latitude_base: f64, delta_ms: i64) -> Vec<u8> {
    let mut recorder = NavFileBuilder::new().open();
    for index in 0..20 {
        let time = ui_tests::base_time() + SignedDuration::from_secs(index);
        let sys_time = time - SignedDuration::from_millis(delta_ms);
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Both {
                    gps: time,
                    sys: sys_time,
                })
                .lat(Angle::degrees(
                    latitude_base + index as f64 * FIX_LATITUDE_STEP_DEG,
                ))
                .lon(Angle::degrees(-0.1))
                .heading(Angle::degrees(0.0))
                .state(SolutionState::Fix)
                .build(),
        );
    }
    let mut bytes = Vec::new();
    recorder
        .finish()
        .expect("valid recording")
        .write(&mut bytes)
        .expect("write to memory");
    bytes
}

fn track1_clock_delta_position(harness: &Harness<'_, App>) -> egui::Pos2 {
    let pane = harness
        .state()
        .tiles_tree
        .tiles
        .rect(harness.state().plot_tile_id)
        .expect("plot pane");
    let mut track0_path: Option<&egui::epaint::PathShape> = None;
    let mut dashed_points: Vec<egui::Pos2> = Vec::new();
    let mut pending: Vec<_> = harness
        .output()
        .shapes
        .iter()
        .map(|clipped| &clipped.shape)
        .collect();
    while let Some(shape) = pending.pop() {
        match shape {
            Shape::Vec(children) => pending.extend(children),
            Shape::Path(path)
                if !path.closed
                    && (path.stroke.width - gt_plot::DEFAULT_PLOT_LINE_WIDTH).abs() < 0.001
                    && path.points.iter().all(|point| pane.contains(*point)) =>
            {
                if path.points.len() == 20 {
                    track0_path = Some(path);
                } else {
                    dashed_points.extend(path.points.iter().copied());
                }
            }
            Shape::LineSegment { points, stroke }
                if (stroke.width - gt_plot::DEFAULT_PLOT_LINE_WIDTH).abs() < 0.001
                    && points.iter().all(|point| pane.contains(*point)) =>
            {
                dashed_points.push(egui::pos2(
                    (points[0].x + points[1].x) * 0.5,
                    (points[0].y + points[1].y) * 0.5,
                ));
            }
            _ => {}
        }
    }
    let track0_point = track0_path
        .expect("solid clock delta line for track 0")
        .points[10];
    dashed_points
        .into_iter()
        .filter(|point| (point.y - track0_point.y).abs() > 20.0)
        .min_by(|a, b| {
            (a.x - track0_point.x)
                .abs()
                .total_cmp(&(b.x - track0_point.x).abs())
        })
        .expect("dashed clock delta line for track 1")
}

fn two_track_clock_delta_harness() -> Harness<'static, App> {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    {
        let mut shared = harness.state().shared.borrow_mut();
        shared.plot_state.sync_to_map = false;
        for kind in MetricKind::iter() {
            shared
                .plot_state
                .metric_vis
                .set(kind, kind == MetricKind::ClockDeltaMs);
        }
    }
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        TestDroppedFile::bytes(recording_with_clock_delta(51.5, 100), "track0.gtd"),
    );
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        TestDroppedFile::bytes(recording_with_clock_delta(52.5, 500), "track1.gtd"),
    );
    harness.run_steps(3);
    harness
}

#[test]
fn clock_delta_hover_highlights_its_track_fix_and_never_falls_back_when_withheld() {
    let mut harness = two_track_clock_delta_harness();
    let track1_fix = FixRef::new(
        TrackRef::new(FileIdx::new(1), TrackIdx::new(0)),
        PointIdx::new(10),
    );
    let position = track1_clock_delta_position(&harness);
    harness.hover_at_and_settle(position, 3);
    {
        let shared = harness.state().shared.borrow();
        assert_eq!(shared.plot_state.hovered_track, Some(track1_fix.track));
        assert_eq!(shared.plot_state.hovered_metric_fix, Some(track1_fix));
        assert_eq!(shared.highlight.plot_hover_point, Some(track1_fix));
        assert!(shared.highlight.plot_hover_snapped);
    }

    harness.state_mut().query_window.open = true;
    harness.run_steps(3);
    ui_tests::run_query(&mut harness, "points | where lat > 52.0 deg | hide");
    harness.state_mut().query_window.open = false;
    harness.run_steps(3);
    harness.hover_at_and_settle(position, 3);
    let shared = harness.state().shared.borrow();
    assert_eq!(shared.plot_state.hovered_track, Some(track1_fix.track));
    assert_eq!(shared.plot_state.hovered_metric_fix, Some(track1_fix));
    assert_eq!(shared.highlight.plot_hover_point, None);
    assert!(!shared.highlight.plot_hover_snapped);
}

fn assert_plot_hover_cleared(harness: &Harness<'_, App>) {
    let shared = harness.state().shared.borrow();
    assert!(shared.highlight.plot_hover_points.is_empty());
    assert_eq!(shared.highlight.plot_hover_point, None);
    assert_eq!(shared.highlight.plot_hover_time, None);
    assert!(!shared.highlight.plot_hover_snapped);
}

fn assert_nearby_fixes_within_window(
    harness: &Harness<'_, App>,
    track0: TrackRef,
    track1: TrackRef,
) -> Vec<FixRef> {
    let shared = harness.state().shared.borrow();
    assert_eq!(shared.plot_state.hovered_track, None);
    assert_eq!(shared.plot_state.hovered_metric_fix, None);
    assert!(!shared.plot_state.hovered_context_overlay);
    assert_eq!(shared.highlight.plot_hover_point, None);
    assert!(!shared.highlight.plot_hover_snapped);
    let nearby = &shared.highlight.plot_hover_points;
    assert!(nearby.contains(&FixRef::new(track0, PointIdx::new(10))));
    assert!(nearby.contains(&FixRef::new(track1, PointIdx::new(10))));
    assert!(
        nearby
            .iter()
            .all(|fix| fix.track == track0 || fix.track == track1)
    );
    let cursor_time = shared.highlight.plot_hover_time.expect("cursor time");
    for fix in nearby {
        let point_time = fix
            .track
            .resolve(&shared.loaded_files)
            .expect("loaded track")
            .points
            .get(fix.point.as_usize())
            .expect("fix")
            .tpv
            .time()
            .utc();
        assert!((point_time - cursor_time).abs() <= SignedDuration::from_secs(1));
    }
    nearby.clone()
}

#[test]
fn empty_plot_space_hover_highlights_eligible_fixes_across_tracks_within_one_second() {
    let mut harness = two_track_clock_delta_harness();
    let track1_pos = track1_clock_delta_position(&harness);
    let empty_pos = egui::pos2(track1_pos.x, track1_pos.y + 60.0);
    harness.hover_at_and_settle(empty_pos, 3);
    let track0 = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));
    let track1 = TrackRef::new(FileIdx::new(1), TrackIdx::new(0));
    let initial_points = assert_nearby_fixes_within_window(&harness, track0, track1);

    harness.state_mut().query_window.open = true;
    harness.run_steps(3);
    ui_tests::run_query(&mut harness, "points | where lat > 52.0 deg | hide");
    harness.state_mut().query_window.open = false;
    harness.run_steps(3);
    harness.hover_at_and_settle(empty_pos, 3);
    {
        let shared = harness.state().shared.borrow();
        assert_eq!(shared.highlight.plot_hover_point, None);
        assert!(!shared.highlight.plot_hover_snapped);
        assert!(
            shared
                .highlight
                .plot_hover_points
                .iter()
                .all(|fix| fix.track == track0)
        );
        assert!(shared.highlight.plot_hover_points.len() < initial_points.len());
    }

    harness.hover_at_and_settle(egui::pos2(2.0, 2.0), 3);
    assert_plot_hover_cleared(&harness);

    harness.hover_at_and_settle(empty_pos, 3);
    assert!(
        !harness
            .state()
            .shared
            .borrow()
            .highlight
            .plot_hover_points
            .is_empty()
    );
    let plot_tile_id = harness.state().plot_tile_id;
    harness
        .state_mut()
        .tiles_tree
        .tiles
        .set_visible(plot_tile_id, false);
    harness.run_steps(2);
    assert_plot_hover_cleared(&harness);
}

const FIX_LATITUDE_STEP_DEG: f64 = 0.000_001;
