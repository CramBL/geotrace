//! The drawing of the callouts of a pane, and the parts of it every pane
//! shares.

use egui::{FontId, Pos2, Rect, Vec2};
use gt_filter::GlobalFilter;
use gt_types::LoadedFile;
use gt_ui_theme::CALLOUT_TEXT;
use gt_ui_types::{
    Callout, CalloutBadge, CalloutId, CalloutPane, CalloutStore, TrackDataVisibility,
};
use rustc_hash::FxHashMap;

use crate::layout::{
    self, BadgeCanvas, BadgeContent, BadgePlacement, CalloutMotion, DISMISS_BUTTON_PX, FocusTarget,
};
use crate::painting::{self, BADGE_FONT_PX, BadgeLabel};

/// The callouts of a pane, and the scope they are drawn in.
#[derive(Clone, Copy)]
pub struct CalloutScope<'a> {
    /// The pane the callouts are drawn in.
    pub pane: CalloutPane,
    /// The callouts the session tools left in the store.
    pub callouts: &'a CalloutStore,
    /// The recordings the pane draws.
    pub files: &'a [LoadedFile],
    /// The tracks on show.
    pub visibility: &'a TrackDataVisibility,
    /// The global filter.
    pub filter: &'a GlobalFilter,
}

impl CalloutScope<'_> {
    /// The callouts of the pane whose track is loaded, on show, and within the
    /// global filter.
    pub fn visible(&self) -> impl Iterator<Item = &Callout> {
        self.callouts
            .visible(self.pane, self.files, self.visibility, self.filter)
    }
}

/// The state of the frame the callouts are drawn in.
#[derive(Clone, Copy)]
pub struct CalloutFrame {
    /// The rectangle the pane's canvas took.
    pub canvas_rect: Rect,
    /// The instant of the frame.
    pub now: f64,
    /// Whether the panes draw without motion.
    pub reduce_motion: bool,
    /// Whether the view of the pane is moving.
    pub view_moving: bool,
    /// What the pane draws for a callout whose target lies outside its
    /// canvas.
    pub outside: OutsideTarget,
}

/// What a pane draws for a callout whose target lies outside its canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutsideTarget {
    /// The pane leaves the callout out.
    Omitted,
    /// The pane points at the callout from the edge of its canvas.
    EdgePointer,
}

/// The callouts a pane draws, and when each of them landed.
#[derive(Debug, Clone, Default)]
pub struct CalloutRenderer {
    /// The instant each callout landed, and whether it was on the pane this
    /// frame.
    landings: FxHashMap<CalloutId, Landing>,
    /// The badges the last frame drew, which take the pointer before the pane
    /// does.
    badge_rects: Vec<Rect>,
    /// The buttons that hold the crosses that dismiss the callouts, as the
    /// last frame drew them.
    dismiss_rects: Vec<Rect>,
}

/// When a callout landed on the pane.
#[derive(Debug, Clone)]
struct Landing {
    /// The instant it landed.
    time: f64,
    /// Whether it was on the pane this frame.
    seen: bool,
}

/// A callout a pane drew, with the parts a pointer can reach.
pub struct CalloutDrawing {
    /// Which callout this is.
    pub id: CalloutId,
    /// The box that frames the callout's target.
    pub focus_rect: Rect,
    /// The badge the callout shows, `None` while the callout draws its focus
    /// box alone or its target lies outside the canvas of the pane.
    pub badge: Option<BadgePlacement>,
    /// The label on the badge.
    pub label: BadgeLabel,
    /// The arrival ping, while it runs.
    pub ping: Option<Ping>,
    /// How opaque the focus box is.
    pub alpha: f32,
    /// Whether the callout still moves.
    pub animating: bool,
}

impl CalloutDrawing {
    /// The button that holds the cross that dismisses the callout, `None`
    /// while the callout draws its focus box alone or its target lies outside
    /// the canvas of the pane.
    pub fn dismiss_target(&self) -> Option<DismissTarget> {
        let badge = self.badge.as_ref()?;
        Some(DismissTarget {
            id: self.id,
            rect: badge.dismiss_button,
        })
    }
}

/// The arrival ping around a callout's focus box.
#[derive(Debug, Clone, Copy)]
pub struct Ping {
    /// The box the ping is drawn in.
    pub rect: Rect,
    /// How opaque the ping is.
    pub alpha: f32,
}

/// The button that holds the cross that dismisses a callout.
#[derive(Debug, Clone, Copy)]
pub struct DismissTarget {
    /// Which callout the cross dismisses.
    pub id: CalloutId,
    /// Where the button sits.
    pub rect: Rect,
}

impl CalloutRenderer {
    /// The buttons that hold the crosses that dismiss the callouts, as the
    /// last frame drew them.
    pub fn dismiss_rects(&self) -> &[Rect] {
        &self.dismiss_rects
    }

    /// The badges the last frame drew.
    pub fn badge_rects(&self) -> &[Rect] {
        &self.badge_rects
    }

    /// Whether the pointer sits on a badge the last frame drew.
    ///
    /// The badge takes the pointer before the pane does, so a drag that starts
    /// on it neither pans nor zooms the view.
    pub fn pointer_on_badge(&self, ui: &egui::Ui) -> bool {
        let pointer = ui.input(|input| {
            input
                .pointer
                .press_origin()
                .or_else(|| input.pointer.hover_pos())
        });
        let Some(pointer) = pointer else {
            return false;
        };
        self.badge_rects.iter().any(|rect| rect.contains(pointer))
    }

    /// The callouts to draw this frame, with the boxes and the badges they
    /// take.
    ///
    /// The callouts are placed in the order they were added, and each one
    /// avoids the badges of the ones before it. A callout whose target lies
    /// outside the canvas has no badge, and the pane either leaves it out of
    /// the drawing or points at it from the edge of its canvas.
    pub fn layout(
        &mut self,
        ui: &egui::Ui,
        scope: CalloutScope<'_>,
        frame: CalloutFrame,
        occupied: &[Rect],
        focus_target: impl Fn(&Callout) -> Option<FocusTarget>,
    ) -> Vec<CalloutDrawing> {
        let mut drawings = Vec::new();
        let mut occupied = occupied.to_vec();
        for callout in scope.visible() {
            let Some(target) = focus_target(callout) else {
                continue;
            };
            let focus = target.focus_box();
            let on_canvas = frame.canvas_rect.intersects(focus);
            if !on_canvas && frame.outside == OutsideTarget::Omitted {
                continue;
            }
            drawings.push(self.drawing_of(ui, callout, focus, on_canvas, &mut occupied, frame));
        }
        self.landings.retain(|_, landing| landing.seen);
        self.badge_rects = drawings
            .iter()
            .filter_map(|drawing| drawing.badge.as_ref().map(|badge| badge.rect))
            .collect();
        self.dismiss_rects = drawings
            .iter()
            .filter_map(|drawing| drawing.dismiss_target().map(|target| target.rect))
            .collect();
        drawings
    }

    /// The drawing of one callout.
    fn drawing_of(
        &mut self,
        ui: &egui::Ui,
        callout: &Callout,
        focus: Rect,
        on_canvas: bool,
        occupied: &mut Vec<Rect>,
        frame: CalloutFrame,
    ) -> CalloutDrawing {
        let id = callout.id();
        let motion = self.motion_of(id, focus, frame);
        let (alpha, ping) = match motion {
            CalloutMotion::Contracting { size, alpha } | CalloutMotion::Fading { size, alpha } => {
                let ping = Ping {
                    rect: Rect::from_center_size(focus.center(), Vec2::splat(size)),
                    alpha,
                };
                (1.0, Some(ping))
            }
            CalloutMotion::Settled => (1.0, None),
            CalloutMotion::Throbbing { alpha } => (alpha, None),
        };
        let (label, shows_badge) = match callout.badge() {
            CalloutBadge::WithLabel(label) => (
                BadgeLabel::new(
                    ui.painter(),
                    label,
                    FontId::proportional(BADGE_FONT_PX),
                    CALLOUT_TEXT,
                ),
                true,
            ),
            CalloutBadge::DismissOnly => (BadgeLabel::default(), true),
            CalloutBadge::Absent => (BadgeLabel::default(), false),
        };
        let badge = if shows_badge && on_canvas {
            let content = BadgeContent {
                label_size: label.size(),
                dismiss_button_size: Vec2::splat(DISMISS_BUTTON_PX),
            };
            let placement = layout::place_badge(
                focus,
                content,
                BadgeCanvas::new(frame.canvas_rect),
                occupied,
            );
            occupied.push(placement.plate_with_its_bands());
            Some(placement)
        } else {
            None
        };
        CalloutDrawing {
            id,
            focus_rect: focus,
            badge,
            label,
            ping,
            alpha,
            animating: !matches!(motion, CalloutMotion::Settled),
        }
    }

    /// The state of the arrival animation of a callout.
    ///
    /// A callout that arrives while the view moves waits for the view to come
    /// to rest before it pings.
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
            None if frame.view_moving => CalloutMotion::Settled,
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

/// Draws the callouts on the canvas of a pane.
fn paint(ui: &egui::Ui, canvas_rect: Rect, drawings: &[CalloutDrawing]) {
    let painter = ui
        .painter()
        .with_clip_rect(ui.clip_rect().intersect(canvas_rect));
    let pointer = ui.input(|input| input.pointer.hover_pos());
    for drawing in drawings {
        if let Some(ping) = &drawing.ping {
            painting::paint_focus_box(&painter, ping.rect, ping.alpha);
        }
        painting::paint_focus_box(&painter, drawing.focus_rect, drawing.alpha);
        if let Some(badge) = &drawing.badge {
            let button_hovered =
                pointer.is_some_and(|pointer| badge.dismiss_button.contains(pointer));
            painting::paint_badge(
                &painter,
                badge,
                drawing.label.shown.as_ref(),
                button_hovered,
            );
        }
    }
}

/// Draws the callouts of a pane, and returns the drawings of the frame.
///
/// The pane paints the callouts and shows the shortened label of a badge, and
/// the frame requests a repaint while a callout still moves.
pub fn draw_callouts(
    ui: &egui::Ui,
    renderer: &mut CalloutRenderer,
    scope: CalloutScope<'_>,
    frame: CalloutFrame,
    occupied: &[Rect],
    focus_target: impl Fn(&Callout) -> Option<FocusTarget>,
) -> Vec<CalloutDrawing> {
    let drawings = renderer.layout(ui, scope, frame, occupied, focus_target);
    if drawings.iter().any(|drawing| drawing.animating) {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
    }
    paint(ui, frame.canvas_rect, &drawings);
    show_shortened_label(ui, &drawings, ui.input(|input| input.pointer.hover_pos()));
    drawings
}

/// The callout whose dismiss button the click landed on.
pub fn dismissed_callout(
    response: &egui::Response,
    drawings: &[CalloutDrawing],
    pointer: Option<Pos2>,
) -> Option<CalloutId> {
    if !response.clicked_by(egui::PointerButton::Primary) {
        return None;
    }
    let pointer = pointer
        .or_else(|| response.interact_pointer_pos())
        .or_else(|| response.hover_pos())?;
    dismiss_target_at(
        drawings.iter().filter_map(CalloutDrawing::dismiss_target),
        pointer,
    )
}

/// The callout whose dismiss button the position lies on.
pub fn dismiss_target_at(
    targets: impl IntoIterator<Item = DismissTarget>,
    position: Pos2,
) -> Option<CalloutId> {
    targets
        .into_iter()
        .find(|target| target.rect.contains(position))
        .map(|target| target.id)
}

/// Shows the whole label of a callout whose badge shows only part of it.
pub fn show_shortened_label(ui: &egui::Ui, drawings: &[CalloutDrawing], pointer: Option<Pos2>) {
    let Some(pointer) = pointer else {
        return;
    };
    let Some((badge, id, whole)) = drawings.iter().find_map(|drawing| {
        let badge = drawing.badge.as_ref()?;
        if !drawing.label.is_shortened() || !badge.rect.contains(pointer) {
            return None;
        }
        let whole = drawing.label.whole.as_deref()?;
        Some((badge, drawing.id, whole))
    }) else {
        return;
    };
    egui::Tooltip::always_open(
        ui.ctx().clone(),
        ui.layer_id(),
        egui::Id::unique((CALLOUT_LABEL_TOOLTIP_ID, id)),
        egui::PopupAnchor::ParentRect(badge.rect),
    )
    .show(|ui| {
        ui.label(whole);
    });
}

/// The id of the tooltip that shows a callout's whole label.
const CALLOUT_LABEL_TOOLTIP_ID: &str = "callout_label";

#[cfg(test)]
mod tests;
