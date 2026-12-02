//! The map's own parts of the drawing of the callouts the session tools left
//! in the store.

use egui::{Color32, Pos2, Rect, Stroke, Vec2};
use gt_callout::layout::FocusTarget;
use gt_callout::renderer::CalloutDrawing;
use gt_types::{LoadedFile, PlacedPoints, mercator};
use gt_ui_types::{Callout, CalloutTarget};

use crate::transform::MercTransform;

/// The marker on the edge of the viewport that points at a callout outside it.
struct EdgeMarker {
    /// The point on the edge of the viewport where the marker sits.
    at: Pos2,
    /// The direction the marker points in.
    direction: Vec2,
}

/// Draws the callouts on the map.
pub(crate) fn paint(ui: &egui::Ui, map_rect: Rect, drawings: &[CalloutDrawing]) {
    let painter = ui
        .painter()
        .with_clip_rect(ui.clip_rect().intersect(map_rect));
    gt_callout::renderer::paint(ui, map_rect, drawings);
    for drawing in drawings {
        let centre = drawing.focus_rect.center();
        if !map_rect.contains(centre) {
            paint_edge_marker(&painter, &edge_marker(map_rect, centre));
        }
    }
}

/// The target a callout frames, in the map's screen coordinates.
pub(crate) fn focus_target_of(
    callout: &Callout,
    files: &[LoadedFile],
    transform: &MercTransform,
) -> Option<FocusTarget> {
    match callout.target() {
        CalloutTarget::MapPoint(fix) => {
            let track = fix.track.resolve(files)?;
            let point = track.placed_points()?.get(fix.point.as_usize())?;
            Some(FocusTarget::Point(transform.to_screen(point.merc())))
        }
        CalloutTarget::MapRange { track, start, end } => {
            let loaded = track.resolve(files)?;
            let points = loaded.placed_points()?.range(*start..*end)?;
            Some(FocusTarget::Bounds(screen_bounds(points, transform)?))
        }
        CalloutTarget::MapPosition {
            latitude,
            longitude,
        } => Some(FocusTarget::Point(
            transform.to_screen(mercator::normalize(*latitude, *longitude)),
        )),
        CalloutTarget::PlotPoint { .. } | CalloutTarget::PlotRange { .. } => None,
    }
}

/// The bounds the points of a track take on the screen.
fn screen_bounds(points: PlacedPoints<'_>, transform: &MercTransform) -> Option<Rect> {
    let mut bounds: Option<Rect> = None;
    for point in points.iter() {
        let screen = transform.to_screen(point.merc());
        let at = Rect::from_min_max(screen, screen);
        bounds = Some(match bounds {
            None => at,
            Some(bounds) => bounds.union(at),
        });
    }
    bounds
}

/// The marker on the edge of the viewport that points at a target outside it.
fn edge_marker(map_rect: Rect, target: Pos2) -> EdgeMarker {
    let at = Pos2::new(
        target.x.clamp(map_rect.min.x, map_rect.max.x),
        target.y.clamp(map_rect.min.y, map_rect.max.y),
    );
    EdgeMarker {
        at,
        direction: (target - at).normalized(),
    }
}

/// Draws the marker that points at a callout outside the viewport.
fn paint_edge_marker(painter: &egui::Painter, marker: &EdgeMarker) {
    let perpendicular = Vec2::new(-marker.direction.y, marker.direction.x);
    let tip = marker.at;
    let base = marker.at - marker.direction * EDGE_MARKER_LENGTH_PX;
    let right = base + perpendicular * EDGE_MARKER_WIDTH_PX;
    let left = base - perpendicular * EDGE_MARKER_WIDTH_PX;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, right, left],
        Color32::WHITE,
        Stroke::new(EDGE_MARKER_OUTLINE_WIDTH_PX, Color32::BLACK),
    ));
}

/// The rectangles the map's overlay controls took on the last frame.
pub(crate) fn overlay_control_rects(ui: &egui::Ui) -> Vec<Rect> {
    ui.ctx().memory(|memory| {
        [
            crate::LAYER_TOGGLE_AREA_ID,
            crate::display_toggle::DISPLAY_TOGGLE_BUTTON_AREA_ID,
            crate::display_toggle::DISPLAY_TOGGLE_POPUP_AREA_ID,
            crate::space_weather_indicator::SPACE_WEATHER_WARNING_AREA_ID,
            crate::space_weather_indicator::SPACE_WEATHER_DETAILS_AREA_ID,
        ]
        .into_iter()
        .filter_map(|id| memory.area_rect(egui::Id::unique(id)))
        .collect()
    })
}

/// How far the marker on the edge of the viewport reaches, in pixels.
const EDGE_MARKER_LENGTH_PX: f32 = 9.0;

/// How wide the marker on the edge of the viewport is, in pixels.
const EDGE_MARKER_WIDTH_PX: f32 = 5.0;

/// The width of the line around the marker on the edge of the viewport, in
/// pixels.
const EDGE_MARKER_OUTLINE_WIDTH_PX: f32 = 1.5;
