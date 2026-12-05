//! The callout the session tools leave on the map, the box that frames the
//! fix it marks, and the button that dismisses it.

use gt_callout::layout::MIN_FOCUS_BOX_PX;
use gt_map::test_util::{self, CENTRE_FIX, MapScene};
use gt_test_utils::HarnessInteraction as _;
use gt_types::{FileIdx, FixRef, Latitude, LoadedFile, Longitude, PointIdx, TrackIdx, TrackRef};
use gt_ui_types::{CalloutBadge, CalloutLifetime, CalloutTarget};

/// The track of the walking recording.
fn the_track() -> TrackRef {
    TrackRef::new(FileIdx::new(0), TrackIdx::new(0))
}

/// The fix the walking recording puts in the middle of the viewport.
fn the_centre_fix() -> FixRef {
    FixRef::new(the_track(), PointIdx::new(CENTRE_FIX))
}

/// The fix next to the centre of the viewport, which the zoom of the scene
/// puts outside it.
fn the_fix_next_to_the_centre() -> FixRef {
    FixRef::new(the_track(), PointIdx::new(CENTRE_FIX - 1))
}

/// A recording whose fixes stand far enough apart for the one beside the
/// centre of the viewport to lie outside it.
fn a_recording_with_its_fixes_far_apart() -> Vec<LoadedFile> {
    test_util::a_recording_of(30, 0.05)
}

/// A scene with the walking recording centred on the middle fix, and a
/// callout on `target` that shows `badge`.
fn a_scene_with_a_callout(target: CalloutTarget, badge: CalloutBadge) -> MapScene {
    MapScene::of(test_util::a_walking_recording())
        .centred_on_fix(CENTRE_FIX)
        .draw_state(move |state| {
            state
                .callouts
                .add(target, badge, CalloutLifetime::Persistent);
        })
}

/// A scene with the walking recording centred on the middle fix, and a
/// labelled callout on the fix in the middle of the viewport.
fn a_scene_with_a_labelled_callout() -> MapScene {
    a_scene_with_a_callout(
        CalloutTarget::MapPoint(the_centre_fix()),
        CalloutBadge::WithLabel(String::from("Fix 12")),
    )
}

/// A scene centred on the middle of the recording, with a callout on the fix
/// next to the centre.
fn a_scene_with_a_callout_outside_the_viewport() -> MapScene {
    MapScene::of(a_recording_with_its_fixes_far_apart())
        .centred_on_fix(CENTRE_FIX)
        .zoomed_to(16.0)
        .draw_state(|state| {
            state.callouts.add(
                CalloutTarget::MapPoint(the_fix_next_to_the_centre()),
                CalloutBadge::DismissOnly,
                CalloutLifetime::Persistent,
            );
        })
}

#[test]
fn a_callout_frames_the_fix_it_marks_with_a_square_box() {
    let mut map = a_scene_with_a_callout(
        CalloutTarget::MapPoint(the_centre_fix()),
        CalloutBadge::DismissOnly,
    )
    .render();
    map.render_one_more_frame();

    let centre = test_util::viewport_center();
    let boxes = map.stroked_rects();
    assert!(
        boxes.iter().any(|rect| {
            (rect.width() - MIN_FOCUS_BOX_PX).abs() < 0.001
                && (rect.height() - MIN_FOCUS_BOX_PX).abs() < 0.001
                && (rect.center() - centre).length() < 1.0
        }),
        "no square box frames the fix at {centre:?}: {boxes:?}"
    );
}

#[test]
fn a_callout_of_a_range_of_fixes_frames_a_box_wider_than_it_is_high() {
    let mut map = a_scene_with_a_callout(
        CalloutTarget::MapRange {
            track: the_track(),
            start: CENTRE_FIX,
            end: CENTRE_FIX + 4,
        },
        CalloutBadge::DismissOnly,
    )
    .render();
    map.render_one_more_frame();

    let boxes = map.stroked_rects();
    assert!(
        boxes
            .iter()
            .any(|rect| { rect.width() > MIN_FOCUS_BOX_PX && rect.height() >= MIN_FOCUS_BOX_PX }),
        "no box frames the stretch of the track: {boxes:?}"
    );
}

#[test]
fn a_callout_of_a_position_frames_the_position_with_a_square_box() {
    let files = test_util::a_walking_recording();
    let (latitude, longitude) = test_util::fix_position(&files, CENTRE_FIX);
    let mut map = MapScene::of(files)
        .centred_on_fix(CENTRE_FIX)
        .draw_state(|state| {
            state.callouts.add(
                CalloutTarget::MapPosition {
                    latitude: Latitude::new(latitude),
                    longitude: Longitude::new(longitude),
                },
                CalloutBadge::DismissOnly,
                CalloutLifetime::Persistent,
            );
        })
        .render();
    map.render_one_more_frame();

    let centre = test_util::viewport_center();
    let boxes = map.stroked_rects();
    assert!(
        boxes.iter().any(|rect| {
            (rect.width() - MIN_FOCUS_BOX_PX).abs() < 0.001
                && (rect.height() - MIN_FOCUS_BOX_PX).abs() < 0.001
                && (rect.center() - centre).length() < 1.0
        }),
        "no square box frames the position at {centre:?}: {boxes:?}"
    );
}

#[test]
fn snapshot_a_callout_on_the_map() {
    let mut map = a_scene_with_a_labelled_callout().without_motion().render();
    map.render_one_more_frame();

    map.snapshot("callout_on_the_map");
}

#[test]
fn snapshot_the_button_of_a_callout_under_the_pointer() {
    let mut map = a_scene_with_a_labelled_callout().without_motion().render();
    map.render_one_more_frame();

    let button = map
        .map()
        .and_then(|map| map.callout_dismiss_rects().first().copied())
        .expect("the callout draws no button");
    map.hover_at_and_settle(button.center());

    map.snapshot("the_button_of_a_callout_under_the_pointer");
}

#[test]
fn a_click_on_the_button_of_a_callout_dismisses_it_and_pins_nothing() {
    let mut map = a_scene_with_a_labelled_callout().render();
    map.render_one_more_frame();

    let button = map
        .map()
        .and_then(|map| map.callout_dismiss_rects().first().copied())
        .expect("the callout draws no button");
    map.click_at(button.center());
    map.finish_primary_click();

    assert!(
        map.dismissed_callout().is_some(),
        "the click on the button dismissed no callout"
    );
    assert!(
        map.draw_state().highlight.sticky().is_none(),
        "the click on the button pinned a point"
    );
}

#[test]
fn a_drag_that_starts_on_the_button_of_a_callout_leaves_the_view_where_it_is() {
    let mut map = a_scene_with_a_labelled_callout().render();
    map.render_one_more_frame();
    map.release_camera_overrides();

    let before = map.map().and_then(|map| map.viewport_geo_bounds());
    let button = map
        .map()
        .and_then(|map| map.callout_dismiss_rects().first().copied())
        .expect("the callout draws no button");
    map.harness
        .inner
        .press_drag_release(button.center(), egui::vec2(60.0, 0.0), 4);

    let after = map.map().and_then(|map| map.viewport_geo_bounds());
    assert_eq!(
        before, after,
        "the drag on the button of the callout moved the view"
    );
}

#[test]
fn a_drag_that_starts_on_the_map_moves_the_view() {
    let files = test_util::a_walking_recording();
    let mut map = MapScene::of(files).centred_on_fix(CENTRE_FIX).render();
    map.render_one_more_frame();
    map.release_camera_overrides();

    let before = map.map().and_then(|map| map.viewport_geo_bounds());
    map.harness
        .inner
        .press_drag_release(test_util::viewport_center(), egui::vec2(60.0, 0.0), 4);
    let after = map.map().and_then(|map| map.viewport_geo_bounds());
    assert_ne!(
        before, after,
        "the drag on the map left the view where it was"
    );
}

#[test]
fn a_callout_outside_the_viewport_draws_a_marker_on_the_edge_of_the_map() {
    let mut map = a_scene_with_a_callout_outside_the_viewport().render();
    map.render_one_more_frame();

    let markers = map.outlined_triangles();
    assert!(
        markers.iter().any(|(area, points)| {
            let Some(tip) = points
                .iter()
                .min_by(|left, right| left.x.total_cmp(&right.x))
            else {
                return false;
            };
            (tip.x - area.min.x).abs() < 0.5 && points.iter().all(|point| area.contains(*point))
        }),
        "no marker on the edge of the map points at the callout: {markers:?}"
    );
}

#[test]
fn a_callout_outside_the_viewport_draws_no_button() {
    let mut map = a_scene_with_a_callout_outside_the_viewport().render();
    map.render_one_more_frame();

    let buttons = map
        .map()
        .map(|map| map.callout_dismiss_rects().to_vec())
        .unwrap_or_default();
    assert!(
        buttons.is_empty(),
        "the callout outside the viewport drew a button: {buttons:?}"
    );
}

#[test]
fn a_callout_without_a_badge_draws_its_box_and_no_button() {
    let mut map = a_scene_with_a_callout(
        CalloutTarget::MapPoint(the_centre_fix()),
        CalloutBadge::Absent,
    )
    .render();
    map.render_one_more_frame();

    let centre = test_util::viewport_center();
    let boxes = map.stroked_rects();
    assert!(
        boxes.iter().any(|rect| {
            (rect.width() - MIN_FOCUS_BOX_PX).abs() < 0.001
                && (rect.height() - MIN_FOCUS_BOX_PX).abs() < 0.001
                && (rect.center() - centre).length() < 1.0
        }),
        "no square box frames the fix at {centre:?}: {boxes:?}"
    );
    let buttons = map
        .map()
        .map(|map| map.callout_dismiss_rects().to_vec())
        .unwrap_or_default();
    assert!(
        buttons.is_empty(),
        "the callout without a badge drew a button: {buttons:?}"
    );
}

#[test]
fn snapshot_a_pinned_point_shows_a_box_without_a_badge() {
    let mut map = a_scene_with_a_callout(
        CalloutTarget::MapPoint(the_centre_fix()),
        CalloutBadge::Absent,
    )
    .without_motion()
    .render();
    map.render_one_more_frame();

    map.snapshot("a_pinned_point_shows_a_box_without_a_badge");
}
