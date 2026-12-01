//! The callout the session tools leave on the map, the box that frames the
//! fix it marks, and the cross that dismisses it.

use gt_callout::layout::MIN_FOCUS_BOX_PX;
use gt_map::test_util::{self, CENTRE_FIX, MapScene};
use gt_types::{FileIdx, FixRef, PointIdx, TrackIdx, TrackRef};
use gt_ui_types::{CalloutLifetime, CalloutTarget};

/// The track of the walking recording.
fn the_track() -> TrackRef {
    TrackRef::new(FileIdx::new(0), TrackIdx::new(0))
}

/// The fix the walking recording puts in the middle of the viewport.
fn the_centre_fix() -> FixRef {
    FixRef::new(the_track(), PointIdx::new(CENTRE_FIX))
}

#[test]
fn a_callout_frames_the_fix_it_marks_with_a_square_box() {
    let files = test_util::a_walking_recording();
    let mut map = MapScene::of(files)
        .centred_on_fix(CENTRE_FIX)
        .draw_state(|state| {
            state.callouts.add(
                CalloutTarget::MapPoint(the_centre_fix()),
                None,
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
        "no square box frames the fix at {centre:?}: {boxes:?}"
    );
}

#[test]
fn a_callout_of_a_range_of_fixes_frames_a_box_wider_than_it_is_high() {
    let files = test_util::a_walking_recording();
    let mut map = MapScene::of(files)
        .centred_on_fix(CENTRE_FIX)
        .draw_state(|state| {
            state.callouts.add(
                CalloutTarget::MapRange {
                    track: the_track(),
                    start: CENTRE_FIX,
                    end: CENTRE_FIX + 4,
                },
                None,
                CalloutLifetime::Persistent,
            );
        })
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
fn snapshot_a_callout_on_the_map() {
    let files = test_util::a_walking_recording();
    let mut map = MapScene::of(files)
        .centred_on_fix(CENTRE_FIX)
        .without_motion()
        .draw_state(|state| {
            state.callouts.add(
                CalloutTarget::MapPoint(the_centre_fix()),
                Some(String::from("Fix 12")),
                CalloutLifetime::Persistent,
            );
        })
        .render();
    map.render_one_more_frame();

    map.snapshot("callout_on_the_map");
}

#[test]
fn a_click_on_the_cross_of_a_callout_dismisses_it_and_pins_nothing() {
    let files = test_util::a_walking_recording();
    let mut map = MapScene::of(files)
        .centred_on_fix(CENTRE_FIX)
        .draw_state(|state| {
            state.callouts.add(
                CalloutTarget::MapPoint(the_centre_fix()),
                Some(String::from("Fix 12")),
                CalloutLifetime::Persistent,
            );
        })
        .render();
    map.render_one_more_frame();

    let cross = map
        .map()
        .and_then(|map| map.callout_dismiss_rects().first().copied())
        .expect("the callout draws no cross");
    map.click_at(cross.center());
    map.finish_primary_click();

    assert!(
        map.dismissed_callout().is_some(),
        "the click on the cross dismissed no callout"
    );
    assert!(
        map.draw_state().highlight.sticky().is_none(),
        "the click on the cross pinned a point"
    );
}
