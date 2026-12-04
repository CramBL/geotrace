//! The painting of a callout's focus box and its badge.

use std::sync::Arc;

use egui::text::{LayoutJob, TextWrapping};
use egui::{Color32, FontId, Galley, Painter, Rect, Stroke, StrokeKind, Vec2};

use crate::layout::{BadgePlacement, MAX_BADGE_LABEL_PX};

/// The label a callout's badge shows.
#[derive(Debug, Clone, Default)]
pub struct BadgeLabel {
    /// The text on the badge, shortened to fit it.
    pub shown: Option<Arc<Galley>>,
    /// The whole label, which the tooltip shows when the badge shows only part
    /// of it.
    pub whole: Option<String>,
}

impl BadgeLabel {
    /// The label of a badge, shortened to [`MAX_BADGE_LABEL_PX`].
    pub fn new(painter: &Painter, label: Option<&str>, font: FontId, color: Color32) -> Self {
        match label {
            None => Self::default(),
            Some(label) => Self {
                shown: Some(layout_label(painter, label, font, color)),
                whole: Some(label.to_owned()),
            },
        }
    }

    /// The size of the text on the badge.
    pub fn size(&self) -> Option<Vec2> {
        self.shown.as_ref().map(|galley| galley.size())
    }

    /// Whether the badge shows only part of the label.
    pub fn is_shortened(&self) -> bool {
        self.shown.as_ref().is_some_and(|galley| galley.elided)
    }
}

/// Draws the double outline around a callout's focus box.
///
/// The dark line frames the light one, so the box reads on a light map and on
/// a dark one alike.
pub fn paint_focus_box(painter: &Painter, rect: Rect, alpha: f32) {
    let alpha = alpha_byte(alpha);
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(
            FOCUS_BOX_OUTER_WIDTH_PX,
            Color32::from_rgba_unmultiplied(0, 0, 0, alpha),
        ),
        StrokeKind::Middle,
    );
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(
            FOCUS_BOX_INNER_WIDTH_PX,
            Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
        ),
        StrokeKind::Middle,
    );
}

/// Draws the badge of a callout, with its cross and its label.
pub fn paint_badge(
    painter: &Painter,
    placement: &BadgePlacement,
    label: Option<&Arc<Galley>>,
    cross_hovered: bool,
) {
    painter.rect_filled(placement.rect, BADGE_CORNER_RADIUS_PX, BADGE_FILL);
    paint_cross(painter, placement.dismiss_rect, cross_hovered);
    if let Some(galley) = label {
        let pos = placement.label_position(galley.size().y);
        painter.galley(pos, galley.clone(), BADGE_TEXT_COLOR);
    }
}

/// Draws the cross that dismisses a callout, inside its corner button.
fn paint_cross(painter: &Painter, rect: Rect, hovered: bool) {
    if hovered {
        painter.rect_filled(rect, CROSS_HOVER_CORNER_RADIUS_PX, CROSS_HOVER_FILL);
    }
    let strokes = rect.shrink(CROSS_INSET_PX);
    let stroke = Stroke::new(CROSS_WIDTH_PX, CROSS_COLOR);
    painter.line_segment([strokes.left_top(), strokes.right_bottom()], stroke);
    painter.line_segment([strokes.right_top(), strokes.left_bottom()], stroke);
}

/// The text of a badge's label, shortened to [`MAX_BADGE_LABEL_PX`].
fn layout_label(painter: &Painter, label: &str, font: FontId, color: Color32) -> Arc<Galley> {
    let mut job = LayoutJob::simple(label.to_owned(), font, color, MAX_BADGE_LABEL_PX);
    job.wrap = TextWrapping::truncate_at_width(MAX_BADGE_LABEL_PX);
    painter.layout_job(job)
}

fn alpha_byte(alpha: f32) -> u8 {
    #[expect(clippy::cast_sign_loss, reason = "the clamped alpha is never negative")]
    let byte = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    byte
}

/// The width of the dark line of a focus box's double outline, in pixels.
pub const FOCUS_BOX_OUTER_WIDTH_PX: f32 = 3.0;

/// The width of the light line of a focus box's double outline, in pixels.
pub const FOCUS_BOX_INNER_WIDTH_PX: f32 = 1.0;

/// The radius of a badge's corners, in pixels.
pub const BADGE_CORNER_RADIUS_PX: f32 = 4.0;

/// The size of the text on a badge, in pixels.
pub const BADGE_FONT_PX: f32 = 12.0;

/// The plate behind a badge's text and its cross.
pub const BADGE_FILL: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 160);

/// The colour of a badge's text.
pub const BADGE_TEXT_COLOR: Color32 = Color32::WHITE;

/// The colour of the cross that dismisses a callout.
pub const CROSS_COLOR: Color32 = Color32::WHITE;

/// The width of the cross that dismisses a callout, in pixels.
pub const CROSS_WIDTH_PX: f32 = 1.5;

/// The room between the cross and the edge of its button, in pixels.
pub const CROSS_INSET_PX: f32 = 4.0;

/// The plate of the corner button while the pointer is on it.
pub const CROSS_HOVER_FILL: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 56);

/// The radius of the corners of the plate behind the cross, in pixels.
pub const CROSS_HOVER_CORNER_RADIUS_PX: f32 = 3.0;

#[cfg(test)]
mod tests;
