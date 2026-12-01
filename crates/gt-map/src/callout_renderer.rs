//! The map's drawing of the callouts the session tools left in the store.

use egui::{Color32, FontId, Pos2, Rect, Stroke, Vec2};
use gt_callout::layout::{
    self, BadgeCanvas, BadgeContent, BadgePlacement, CalloutMotion, DISMISS_CROSS_PX, FocusTarget,
};
use gt_callout::paint::{self, BADGE_FONT_PX, BADGE_TEXT_COLOR, BadgeLabel};
use gt_filter::GlobalFilter;
use gt_types::{LoadedFile, PlacedPoints};
use gt_ui_types::{
    Callout, CalloutId, CalloutPane, CalloutStore, CalloutTarget, TrackDataVisibility,
};
use rustc_hash::FxHashMap;

use crate::transform::MercTransform;

/// The callouts of the map pane, and the scope they are drawn in.
#[derive(Clone, Copy)]
pub(crate) struct CalloutScope<'a> {
    /// The callouts the session tools left in the store.
    pub(crate) callouts: &'a CalloutStore,
    /// The recordings the map draws.
    pub(crate) files: &'a [LoadedFile],
    /// The tracks on show.
    pub(crate) visibility: &'a TrackDataVisibility,
    /// The global filter.
    pub(crate) filter: &'a GlobalFilter,
}

/// The state of the frame the callouts are drawn in.
#[derive(Clone, Copy)]
pub(crate) struct CalloutFrame {
    /// The rectangle the map took.
    pub(crate) map_rect: Rect,
    /// The instant of the frame.
    pub(crate) now: f64,
    /// Whether the panes draw without motion.
    pub(crate) reduce_motion: bool,
    /// Whether the camera is moving.
    pub(crate) camera_busy: bool,
}

/// The callouts the map draws, and when each of them landed.
pub(crate) struct CalloutRenderer {
    /// The instant each callout landed, and whether it was on the map this
    /// frame.
    landings: FxHashMap<CalloutId, Landing>,
}

/// When a callout landed on the map.
struct Landing {
    /// The instant it landed.
    time: f64,
    /// Whether it was on the map this frame.
    seen: bool,
}

/// A callout the map drew, with the parts a pointer can reach.
pub(crate) struct CalloutDrawing {
    /// Which callout this is.
    pub(crate) id: CalloutId,
    /// The box that frames the callout's target.
    pub(crate) focus_rect: Rect,
    /// The badge the callout shows, `None` while the target is off the map.
    pub(crate) badge: Option<BadgePlacement>,
    /// The label on the badge.
    pub(crate) label: BadgeLabel,
    /// The arrival ping, while it runs.
    pub(crate) ping: Option<Ping>,
    /// How opaque the focus box is.
    pub(crate) alpha: f32,
    /// The marker on the edge of the viewport, while the target is outside it.
    pub(crate) edge: Option<EdgeMarker>,
    /// Whether the callout still moves.
    pub(crate) animating: bool,
}

impl CalloutDrawing {
    /// The cross that dismisses the callout, `None` while the target is off
    /// the map.
    pub(crate) fn dismiss_target(&self) -> Option<DismissTarget> {
        self.badge.as_ref().map(|badge| DismissTarget {
            id: self.id,
            rect: badge.dismiss_rect,
        })
    }
}

/// The arrival ping around a callout's focus box.
pub(crate) struct Ping {
    /// The box the ping is drawn in.
    pub(crate) rect: Rect,
    /// How opaque the ping is.
    pub(crate) alpha: f32,
}

/// The marker on the edge of the viewport that points at a callout outside it.
pub(crate) struct EdgeMarker {
    /// The point on the edge of the viewport where the marker sits.
    pub(crate) at: Pos2,
    /// The direction the marker points in.
    pub(crate) direction: Vec2,
}

/// The cross that dismisses a callout.
pub(crate) struct DismissTarget {
    /// Which callout the cross dismisses.
    pub(crate) id: CalloutId,
    /// Where the cross sits.
    pub(crate) rect: Rect,
}

impl CalloutRenderer {
    pub(crate) fn new() -> Self {
        Self {
            landings: FxHashMap::default(),
        }
    }

    /// The callouts to draw this frame, with the boxes and the badges they
    /// take.
    ///
    /// The callouts are placed in the order they were added, and each one
    /// avoids the badges of the ones before it.
    pub(crate) fn layout(
        &mut self,
        ui: &egui::Ui,
        scope: CalloutScope<'_>,
        transform: &MercTransform,
        frame: CalloutFrame,
    ) -> Vec<CalloutDrawing> {
        let mut drawings = Vec::new();
        let mut occupied = overlay_control_rects(ui);
        for callout in scope.callouts.visible(
            CalloutPane::Map,
            scope.files,
            scope.visibility,
            scope.filter,
        ) {
            let Some(target) = focus_target_of(callout, scope.files, transform) else {
                continue;
            };
            drawings.push(self.drawing_of(ui, callout, target, &mut occupied, frame));
        }
        self.landings.retain(|_, landing| landing.seen);
        drawings
    }

    /// The drawing of one callout.
    fn drawing_of(
        &mut self,
        ui: &egui::Ui,
        callout: &Callout,
        target: FocusTarget,
        occupied: &mut Vec<Rect>,
        frame: CalloutFrame,
    ) -> CalloutDrawing {
        let id = callout.id();
        let focus = target.focus_box();
        let motion = self.motion_of(id, focus, frame);
        let (alpha, ping) = match motion {
            CalloutMotion::Contracting { size, alpha } => (
                1.0,
                Some(Ping {
                    rect: Rect::from_center_size(focus.center(), Vec2::splat(size)),
                    alpha,
                }),
            ),
            CalloutMotion::Settled => (1.0, None),
            CalloutMotion::Throbbing { alpha } => (alpha, None),
        };
        let label = BadgeLabel::new(
            ui.painter(),
            callout.label(),
            FontId::proportional(BADGE_FONT_PX),
            BADGE_TEXT_COLOR,
        );
        let on_map = frame.map_rect.intersects(focus);
        let badge = on_map.then(|| {
            let content = BadgeContent {
                label_size: label.size(),
                dismiss_size: Vec2::splat(DISMISS_CROSS_PX),
            };
            let placement =
                layout::place_badge(focus, content, BadgeCanvas::new(frame.map_rect), occupied);
            occupied.push(placement.rect);
            placement
        });
        let edge = (!frame.map_rect.contains(focus.center()))
            .then(|| edge_marker(frame.map_rect, focus.center()));
        CalloutDrawing {
            id,
            focus_rect: focus,
            badge,
            label,
            ping,
            alpha,
            edge,
            animating: !matches!(motion, CalloutMotion::Settled),
        }
    }

    /// The state of the arrival animation of a callout.
    ///
    /// A callout that arrives while the camera moves waits for the camera to
    /// come to rest before it pings.
    fn motion_of(&mut self, id: CalloutId, focus: Rect, frame: CalloutFrame) -> CalloutMotion {
        let elapsed = match self.landings.get_mut(&id) {
            Some(landing) => {
                landing.seen = true;
                Some((frame.now - landing.time) as f32)
            }
            None => None,
        };
        match elapsed {
            Some(elapsed) => layout::motion_after(elapsed, focus, frame.reduce_motion),
            None if frame.camera_busy => CalloutMotion::Settled,
            None => {
                self.landings.insert(
                    id,
                    Landing {
                        time: frame.now,
                        seen: true,
                    },
                );
                layout::motion_after(0.0, focus, frame.reduce_motion)
            }
        }
    }
}

/// Draws the callouts on the map.
pub(crate) fn paint(ui: &egui::Ui, map_rect: Rect, drawings: &[CalloutDrawing]) {
    let painter = ui
        .painter()
        .with_clip_rect(ui.clip_rect().intersect(map_rect));
    for drawing in drawings {
        if let Some(ping) = &drawing.ping {
            paint::paint_focus_box(&painter, ping.rect, ping.alpha);
        }
        paint::paint_focus_box(&painter, drawing.focus_rect, drawing.alpha);
        if let Some(edge) = &drawing.edge {
            paint_edge_marker(&painter, edge);
        }
        if let Some(badge) = &drawing.badge {
            paint::paint_badge(&painter, badge, drawing.label.shown.as_ref());
        }
    }
}

/// Shows the whole label of a callout whose badge shows only part of it.
pub(crate) fn show_shortened_label(
    ui: &egui::Ui,
    drawings: &[CalloutDrawing],
    pointer: Option<Pos2>,
) {
    let Some(pointer) = pointer else {
        return;
    };
    let Some(drawing) = drawings.iter().find(|drawing| {
        drawing.label.is_shortened()
            && drawing
                .badge
                .as_ref()
                .is_some_and(|badge| badge.rect.contains(pointer))
    }) else {
        return;
    };
    let Some(whole) = drawing.label.whole.as_deref() else {
        return;
    };
    let Some(badge) = drawing.badge.as_ref() else {
        return;
    };
    egui::Tooltip::always_open(
        ui.ctx().clone(),
        ui.layer_id(),
        egui::Id::unique((CALLOUT_LABEL_TOOLTIP_ID, drawing.id)),
        egui::PopupAnchor::ParentRect(badge.rect),
    )
    .show(|ui| {
        ui.label(whole);
    });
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

/// The target a callout frames, in the map's screen coordinates.
fn focus_target_of(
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

/// The rectangles the map's overlay controls took on the last frame.
fn overlay_control_rects(ui: &egui::Ui) -> Vec<Rect> {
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

/// The id of the tooltip that shows a callout's whole label.
const CALLOUT_LABEL_TOOLTIP_ID: &str = "callout_label";

/// How far the marker on the edge of the viewport reaches, in pixels.
const EDGE_MARKER_LENGTH_PX: f32 = 9.0;

/// How wide the marker on the edge of the viewport is, in pixels.
const EDGE_MARKER_WIDTH_PX: f32 = 5.0;

/// The width of the line around the marker on the edge of the viewport, in
/// pixels.
const EDGE_MARKER_OUTLINE_WIDTH_PX: f32 = 1.5;
