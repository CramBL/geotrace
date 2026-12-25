use std::cell::Cell;

use egui::{Pos2, RawInput, Rect, Vec2};
use gt_filter::GlobalFilter;
use gt_types::{FileIdx, FixRef, LoadedFile, PointIdx, TrackIdx, TrackRef};
use gt_ui_types::{
    CalloutBadge, CalloutLifetime, CalloutPane, CalloutStore, CalloutTarget, TrackDataVisibility,
};
use jiff::Timestamp;

use super::*;

/// The canvas the callout is drawn in.
fn the_canvas() -> Rect {
    Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0))
}

/// The recording the track of the callouts belongs to.
fn the_recording() -> Vec<LoadedFile> {
    let points = gt_test_utils::fixtures::nav_points_from(Timestamp::UNIX_EPOCH, 2, 1);
    vec![gt_test_utils::loaded_file_with_tracks(vec![
        gt_test_utils::loaded_track_with_points(points),
    ])]
}

/// The track the callouts frame.
fn the_track() -> TrackRef {
    TrackRef::new(FileIdx::new(0), TrackIdx::new(0))
}

/// The point of the track the callouts frame.
fn the_point() -> FixRef {
    FixRef::new(the_track(), PointIdx::new(0))
}

/// A store with one callout that draws its focus box alone.
fn a_store_with_a_callout_without_a_badge() -> CalloutStore {
    let mut store = CalloutStore::default();
    store.add(
        CalloutTarget::MapPoint(the_point()),
        CalloutBadge::Absent,
        CalloutLifetime::Persistent,
    );
    store
}

/// The drawing of the callout of a store, drawn in a frame of its own.
fn the_drawing_of(store: &CalloutStore, frame: CalloutFrame) -> CalloutDrawing {
    let drawings = the_drawings_of(store, frame, &[the_middle_of_the_canvas()]);
    drawings
        .into_iter()
        .next()
        .expect("the store holds one callout")
}

/// The drawings of the callouts of a store, drawn in a frame of its own.
///
/// Each callout frames the point of `frames` that its place in the store gives
/// it.
fn the_drawings_of(
    store: &CalloutStore,
    frame: CalloutFrame,
    frames: &[Pos2],
) -> Vec<CalloutDrawing> {
    let files = the_recording();
    let visibility = TrackDataVisibility::from_loaded(&files);
    let filter = GlobalFilter::default();
    let scope = CalloutScope {
        pane: CalloutPane::Map,
        callouts: store,
        files: &files,
        visibility: &visibility,
        filter: &filter,
    };
    let mut renderer = CalloutRenderer::default();
    let mut drawings = Vec::new();
    let framed = Cell::new(0);
    let mut output = egui::Context::default().run_ui(RawInput::default(), |ui| {
        drawings = renderer.layout(ui, scope, frame, &[], |_| {
            let point = frames.get(framed.get()).copied();
            framed.set(framed.get() + 1);
            Some(FocusTarget::Point(point?))
        });
    });
    output.textures_delta.clear();
    drawings
}

/// The middle of the canvas.
fn the_middle_of_the_canvas() -> Pos2 {
    Pos2::new(200.0, 200.0)
}

/// A store with two callouts that frame two points.
fn a_store_with_two_callouts() -> CalloutStore {
    let mut store = CalloutStore::default();
    for _ in 0..2 {
        store.add(
            CalloutTarget::MapPoint(the_point()),
            CalloutBadge::DismissOnly,
            CalloutLifetime::Persistent,
        );
    }
    store
}

#[test]
fn a_callout_without_a_badge_arrives_with_a_ping() {
    let store = a_store_with_a_callout_without_a_badge();
    let frame = CalloutFrame {
        canvas_rect: the_canvas(),
        now: 0.0,
        reduce_motion: false,
        view_moving: false,
        outside: OutsideTarget::Omitted,
    };

    let drawing = the_drawing_of(&store, frame);

    assert!(
        drawing.badge.is_none(),
        "the callout without a badge drew a badge"
    );
    let ping = drawing
        .ping
        .expect("the callout without a badge arrived without a ping");
    assert!(
        ping.rect.width() > drawing.focus_rect.width(),
        "the ping does not contract onto the box: {:?} and {:?}",
        ping.rect,
        drawing.focus_rect
    );
}

#[test]
fn the_bands_of_a_badge_keep_the_next_badge_clear_of_it() {
    let store = a_store_with_two_callouts();
    let frame = CalloutFrame {
        canvas_rect: the_canvas(),
        now: 0.0,
        reduce_motion: false,
        view_moving: false,
        outside: OutsideTarget::Omitted,
    };
    let frames = [Pos2::new(185.0, 200.0), Pos2::new(215.0, 200.0)];

    let drawings = the_drawings_of(&store, frame, &frames);

    let mut badges = drawings.iter().filter_map(|drawing| drawing.badge.as_ref());
    let first = badges.next().expect("the first callout drew no badge");
    let second = badges.next().expect("the second callout drew no badge");
    assert!(
        !second
            .plate_with_its_bands()
            .intersects(first.plate_with_its_bands()),
        "the bands of the second badge cross the bands of the first: {:?} and {:?}",
        second.plate_with_its_bands(),
        first.plate_with_its_bands()
    );
}
