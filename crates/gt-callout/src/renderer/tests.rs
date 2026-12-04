use egui::{Pos2, RawInput, Rect, Vec2};
use gt_filter::GlobalFilter;
use gt_types::{Latitude, Longitude};
use gt_ui_types::{
    CalloutBadge, CalloutLifetime, CalloutPane, CalloutStore, CalloutTarget, TrackDataVisibility,
};

use super::*;

/// The canvas the callout is drawn in.
fn the_canvas() -> Rect {
    Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 400.0))
}

/// A store with one callout that draws its focus box alone.
fn a_store_with_a_callout_without_a_badge() -> CalloutStore {
    let mut store = CalloutStore::default();
    store.add(
        CalloutTarget::MapPosition {
            latitude: Latitude::new(0.0),
            longitude: Longitude::new(0.0),
        },
        CalloutBadge::Absent,
        CalloutLifetime::Persistent,
    );
    store
}

/// The drawing of the callout of a store, drawn in a frame of its own.
fn the_drawing_of(store: &CalloutStore, frame: CalloutFrame) -> CalloutDrawing {
    let visibility = TrackDataVisibility::from_loaded(&[]);
    let filter = GlobalFilter::default();
    let scope = CalloutScope {
        pane: CalloutPane::Map,
        callouts: store,
        files: &[],
        visibility: &visibility,
        filter: &filter,
    };
    let mut renderer = CalloutRenderer::default();
    let mut drawings = Vec::new();
    let mut output = egui::Context::default().run_ui(RawInput::default(), |ui| {
        drawings = renderer.layout(ui, scope, frame, &[], |_| {
            Some(FocusTarget::Point(Pos2::new(200.0, 200.0)))
        });
    });
    output.textures_delta.clear();
    drawings
        .into_iter()
        .next()
        .expect("the store holds one callout")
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
