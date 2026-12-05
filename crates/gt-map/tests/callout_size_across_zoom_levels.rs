//! The callout the map draws at several zoom levels: the box that frames its
//! target, the badge beside it, and the ping that lands on the box.

use egui::{Color32, Rect, Shape, Vec2};
use gt_callout::layout::{CalloutMotion, MIN_FOCUS_BOX_PX, motion_after};
use gt_map::test_util::{self, CENTRE_FIX, MapScene, RenderedMap};
use gt_types::{FileIdx, FixRef, PointIdx, TrackIdx, TrackRef};
use gt_ui_types::{CalloutBadge, CalloutLifetime, CalloutTarget};

/// The zoom levels the callout is drawn at.
const THE_ZOOMS: [f64; 4] = [2.0, 8.0, 14.0, 18.0];

/// The width of the dark line that frames the box of a callout, in pixels.
const FOCUS_BOX_OUTER_WIDTH_PX: f32 = 3.0;

/// The width of the accent line that frames the plate of a badge, in pixels.
const BADGE_RIM_WIDTH_PX: f32 = 2.0;

/// The room between the box of a callout and the bands outside the badge beside
/// it, in pixels.
const BADGE_GAP_PX: f32 = 9.5;

/// The room two measured lengths of pixels may differ by.
const PIXEL_TOLERANCE_PX: f32 = 0.01;

/// The track of the walking recording.
fn the_track() -> TrackRef {
    TrackRef::new(FileIdx::new(0), TrackIdx::new(0))
}

/// The fix the walking recording puts in the middle of the viewport.
fn the_centre_fix() -> FixRef {
    FixRef::new(the_track(), PointIdx::new(CENTRE_FIX))
}

/// The stretch of the walking recording that a callout frames.
fn the_stretch() -> CalloutTarget {
    CalloutTarget::MapRange {
        track: the_track(),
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

/// The rectangles the last frame stroked, with the width and the colour of
/// each stroke.
fn the_stroked_rects(map: &RenderedMap) -> Vec<(Rect, f32, Color32)> {
    fn collect(shape: &Shape, out: &mut Vec<(Rect, f32, Color32)>) {
        match shape {
            Shape::Rect(rect) => out.push((rect.rect, rect.stroke.width, rect.stroke.color)),
            Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &map.harness.inner.output().shapes {
        collect(&clipped.shape, &mut out);
    }
    out
}

/// The box that frames the target of the callout, which the map strokes with a
/// dark line of three pixels.
fn the_focus_box(map: &RenderedMap) -> Option<Rect> {
    let boxes: Vec<Rect> = the_stroked_rects(map)
        .into_iter()
        .filter(|(_, width, color)| {
            (width - FOCUS_BOX_OUTER_WIDTH_PX).abs() < PIXEL_TOLERANCE_PX
                && *color == Color32::BLACK
        })
        .map(|(rect, _, _)| rect)
        .collect();
    match boxes.len() {
        1 => boxes.into_iter().next(),
        _ => None,
    }
}

/// The plate of the badge of the callout, which the map strokes with a line of
/// two pixels.
fn the_badge_plate(map: &RenderedMap) -> Option<Rect> {
    let button = map
        .map()
        .and_then(|map| map.callout_dismiss_rects().first().copied())?;
    let plates: Vec<Rect> = the_stroked_rects(map)
        .into_iter()
        .filter(|(rect, width, _)| {
            (width - BADGE_RIM_WIDTH_PX).abs() < PIXEL_TOLERANCE_PX && rect.contains_rect(button)
        })
        .map(|(rect, _, _)| rect)
        .collect();
    match plates.len() {
        2 => plates.into_iter().next(),
        _ => None,
    }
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
            (gap - BADGE_GAP_PX).abs() < PIXEL_TOLERANCE_PX,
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
fn the_arrival_ping_of_a_stretch_covers_the_box_it_fades_over() {
    let map = a_map_with_a_callout(18.0, the_stretch());

    let focus = the_focus_box(&map).expect("the map drew no box around the stretch");
    let box_size = focus.width().max(focus.height());
    let motion = motion_after(0.0, focus, false);
    let (size, alpha) = match motion {
        CalloutMotion::Contracting { size, alpha } => (size, alpha),
        _ => panic!("the callout of the stretch arrives without a ping"),
    };
    assert!(
        size >= box_size,
        "the ping of the stretch starts at {size} pixels and covers the box of {box_size} pixels"
    );
    assert!(alpha > 0.0, "the ping of the stretch is not visible at its start");
}
