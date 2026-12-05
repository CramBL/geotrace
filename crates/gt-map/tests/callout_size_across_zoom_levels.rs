//! The callout the map draws at several zoom levels: the box that frames its
//! target and the badge beside it.

use egui::{Rect, Vec2};
use gt_callout::layout::{BADGE_PLATE_GAP_PX, MIN_FOCUS_BOX_PX, PING_MAX_PX};
use gt_callout::{BADGE_ACCENT_RIM_WIDTH_PX, FOCUS_BOX_OUTER_WIDTH_PX};
use gt_map::test_util::{self, CENTRE_FIX, MapScene, RenderedMap};
use gt_types::{FixRef, PointIdx};
use gt_ui_theme::{CALLOUT_ACCENT, CALLOUT_FOCUS_OUTER};
use gt_ui_types::{CalloutBadge, CalloutLifetime, CalloutTarget};

/// The zoom levels the callout is drawn at.
const THE_ZOOMS: [f64; 4] = [2.0, 8.0, 14.0, 18.0];

/// The room two measured lengths of pixels may differ by.
const PIXEL_TOLERANCE_PX: f32 = 0.01;

/// The fix the walking recording puts in the middle of the viewport.
fn the_centre_fix() -> FixRef {
    FixRef::new(test_util::track0(), PointIdx::new(CENTRE_FIX))
}

/// The stretch of the walking recording that a callout frames.
fn the_stretch() -> CalloutTarget {
    CalloutTarget::MapRange {
        track: test_util::track0(),
        start: CENTRE_FIX,
        end: CENTRE_FIX + 4,
    }
}

/// A map at `zoom` with a callout on `target`.
fn a_map_with_a_callout(zoom: f64, target: CalloutTarget) -> RenderedMap {
    MapScene::of(test_util::a_walking_recording())
        .centred_on_fix(CENTRE_FIX)
        .zoomed_to(zoom)
        .draw_state(|state| {
            state.callouts.add(
                target,
                CalloutBadge::WithLabel(String::from("Fix 15")),
                CalloutLifetime::Persistent,
            );
        })
        .render()
}

/// The box that frames the target of the callout, which the map strokes with a
/// dark line of the shared crate.
fn the_focus_box(map: &RenderedMap) -> Option<Rect> {
    let boxes: Vec<Rect> = map
        .stroked_rects_with_their_strokes()
        .into_iter()
        .filter(|(_, width, color)| {
            (width - FOCUS_BOX_OUTER_WIDTH_PX).abs() < PIXEL_TOLERANCE_PX
                && *color == CALLOUT_FOCUS_OUTER
        })
        .map(|(rect, _, _)| rect)
        .collect();
    match boxes.len() {
        1 => boxes.into_iter().next(),
        _ => None,
    }
}

/// The plate of the badge of the callout, which the map strokes with the
/// accent rim of the shared crate.
fn the_badge_plate(map: &RenderedMap) -> Option<Rect> {
    let button = map
        .map()
        .and_then(|map| map.callout_dismiss_rects().first().copied())?;
    let plates: Vec<Rect> = map
        .stroked_rects_with_their_strokes()
        .into_iter()
        .filter(|(rect, width, color)| {
            (width - BADGE_ACCENT_RIM_WIDTH_PX).abs() < PIXEL_TOLERANCE_PX
                && *color == CALLOUT_ACCENT
                && rect.contains_rect(button)
        })
        .map(|(rect, _, _)| rect)
        .collect();
    plates.into_iter().next()
}

#[test]
fn the_box_of_a_point_keeps_its_size_at_every_zoom() {
    for zoom in THE_ZOOMS {
        let map = a_map_with_a_callout(zoom, CalloutTarget::MapPoint(the_centre_fix()));

        let focus = the_focus_box(&map).expect("the map drew no box around the target");
        assert!(
            (focus.width() - MIN_FOCUS_BOX_PX).abs() < PIXEL_TOLERANCE_PX,
            "the box of the point is {} pixels wide at zoom {zoom}",
            focus.width()
        );
        assert!(
            (focus.height() - MIN_FOCUS_BOX_PX).abs() < PIXEL_TOLERANCE_PX,
            "the box of the point is {} pixels high at zoom {zoom}",
            focus.height()
        );
    }
}

#[test]
fn the_badge_keeps_its_size_at_every_zoom() {
    let mut sizes: Vec<Vec2> = Vec::new();
    for zoom in THE_ZOOMS {
        let map = a_map_with_a_callout(zoom, CalloutTarget::MapPoint(the_centre_fix()));

        let plate = the_badge_plate(&map).expect("the map drew no plate around the badge");
        sizes.push(plate.size());
    }

    let first = sizes.first().expect("the map drew no badge");
    for size in &sizes {
        assert_eq!(
            size, first,
            "the plate of the badge changed its size with the zoom: {sizes:?}"
        );
    }
}

#[test]
fn the_badge_keeps_its_distance_from_the_box_at_every_zoom() {
    for zoom in THE_ZOOMS {
        let map = a_map_with_a_callout(zoom, CalloutTarget::MapPoint(the_centre_fix()));

        let focus = the_focus_box(&map).expect("the map drew no box around the target");
        let plate = the_badge_plate(&map).expect("the map drew no plate around the badge");
        let gap = focus.top() - plate.bottom();
        assert!(
            (gap - BADGE_PLATE_GAP_PX).abs() < PIXEL_TOLERANCE_PX,
            "the badge sits {gap} pixels from the box at zoom {zoom}"
        );
    }
}

#[test]
fn the_box_of_a_stretch_widens_with_the_zoom() {
    let mut widths: Vec<f32> = Vec::new();
    for zoom in THE_ZOOMS {
        let map = a_map_with_a_callout(zoom, the_stretch());

        let focus = the_focus_box(&map).expect("the map drew no box around the stretch");
        widths.push(focus.width());
    }

    for pair in widths.windows(2) {
        assert!(
            pair[1] >= pair[0],
            "the box of the stretch narrowed with the zoom: {widths:?}"
        );
    }
    let first = widths.first().expect("the map drew no box");
    let last = widths.last().expect("the map drew no box");
    assert!(
        *last > *first,
        "the box of the stretch did not widen with the zoom: {widths:?}"
    );
    assert!(
        widths.iter().all(|width| *width >= MIN_FOCUS_BOX_PX),
        "the box of the stretch is smaller than the smallest box: {widths:?}"
    );
}

#[test]
fn the_box_of_a_stretch_passes_the_largest_side_the_ping_starts_at() {
    let zoom = THE_ZOOMS.last().expect("the file names the zoom levels");
    let map = a_map_with_a_callout(*zoom, the_stretch());

    let focus = the_focus_box(&map).expect("the map drew no box around the stretch");
    assert!(
        focus.width() >= PING_MAX_PX,
        "the box of the stretch is {} pixels wide and stays below the largest side the ping starts at",
        focus.width()
    );
}
