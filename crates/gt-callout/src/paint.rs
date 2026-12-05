//! The painting of a callout's focus box and its badge.

use std::sync::Arc;

use egui::text::{LayoutJob, TextWrapping};
use egui::{Color32, FontId, Galley, Painter, Rect, Shape, Stroke, StrokeKind, Vec2};
use gt_ui_theme::{
    CALLOUT_ACCENT, CALLOUT_BUTTON_HOVER, CALLOUT_CROSS, CALLOUT_FOCUS_OUTER, CALLOUT_OUTLINE,
    CALLOUT_PLATE, CALLOUT_SEPARATOR, CALLOUT_TEXT,
};

use crate::band::{BADGE_ACCENT_RIM_WIDTH_PX, BADGE_OUTLINE_WIDTH_PX, BADGE_SEPARATOR_WIDTH_PX};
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
/// The dark line frames the accent one, so the box reads on a light map and
/// on a dark one alike.
pub fn paint_focus_box(painter: &Painter, rect: Rect, alpha: f32) {
    let alpha = gt_ui_theme::unit_to_u8(alpha);
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(
            FOCUS_BOX_OUTER_WIDTH_PX,
            gt_ui_theme::with_alpha(CALLOUT_FOCUS_OUTER, alpha),
        ),
        StrokeKind::Middle,
    );
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(
            FOCUS_BOX_INNER_WIDTH_PX,
            gt_ui_theme::with_alpha(CALLOUT_ACCENT, alpha),
        ),
        StrokeKind::Middle,
    );
}

/// Draws the badge of a callout, with the bands around its plate, its dismiss
/// button and its label.
pub fn paint_badge(
    painter: &Painter,
    placement: &BadgePlacement,
    label: Option<&Arc<Galley>>,
    button_hovered: bool,
) {
    painter.add(Shape::from(
        BADGE_SHADOW.as_shape(placement.rect, BADGE_CORNER_RADIUS_PX),
    ));
    painter.rect_filled(placement.rect, BADGE_CORNER_RADIUS_PX, CALLOUT_PLATE);
    painter.rect_stroke(
        placement.rect,
        BADGE_CORNER_RADIUS_PX,
        Stroke::new(BADGE_ACCENT_RIM_WIDTH_PX, CALLOUT_ACCENT),
        StrokeKind::Inside,
    );
    painter.rect_stroke(
        placement.rect,
        BADGE_CORNER_RADIUS_PX,
        Stroke::new(BADGE_SEPARATOR_WIDTH_PX, CALLOUT_SEPARATOR),
        StrokeKind::Outside,
    );
    painter.rect_stroke(
        placement.rect.expand(BADGE_SEPARATOR_WIDTH_PX),
        BADGE_CORNER_RADIUS_PX + BADGE_SEPARATOR_WIDTH_PX,
        Stroke::new(BADGE_OUTLINE_WIDTH_PX, CALLOUT_OUTLINE),
        StrokeKind::Outside,
    );
    paint_dismiss_button(painter, placement.dismiss_button, button_hovered);
    if let Some(galley) = label {
        let pos = placement.label_position(galley.size().y);
        painter.galley(pos, galley.clone(), CALLOUT_TEXT);
    }
}

/// Draws the button that holds the cross that dismisses a callout.
fn paint_dismiss_button(painter: &Painter, rect: Rect, hovered: bool) {
    // The ring around the button has the colour the fill does not use, so the
    // ring reads against the fill in either state.
    let (fill, ring) = if hovered {
        (CALLOUT_BUTTON_HOVER, CALLOUT_ACCENT)
    } else {
        (CALLOUT_ACCENT, CALLOUT_OUTLINE)
    };
    painter.rect_stroke(
        rect,
        CROSS_CORNER_RADIUS_PX,
        Stroke::new(BUTTON_RING_WIDTH_PX, ring),
        StrokeKind::Outside,
    );
    painter.rect_filled(rect, CROSS_CORNER_RADIUS_PX, fill);
    let strokes = rect.shrink(CROSS_INSET_PX);
    let stroke = Stroke::new(CROSS_WIDTH_PX, CALLOUT_CROSS);
    painter.line_segment([strokes.left_top(), strokes.right_bottom()], stroke);
    painter.line_segment([strokes.right_top(), strokes.left_bottom()], stroke);
}

/// The text of a badge's label, shortened to [`MAX_BADGE_LABEL_PX`].
fn layout_label(painter: &Painter, label: &str, font: FontId, color: Color32) -> Arc<Galley> {
    let mut job = LayoutJob::simple(label.to_owned(), font, color, MAX_BADGE_LABEL_PX);
    job.wrap = TextWrapping::truncate_at_width(MAX_BADGE_LABEL_PX);
    painter.layout_job(job)
}

/// The width of the dark line of a focus box's double outline, in pixels.
pub const FOCUS_BOX_OUTER_WIDTH_PX: f32 = 3.0;

/// The width of the accent line of a focus box's double outline, in pixels.
pub const FOCUS_BOX_INNER_WIDTH_PX: f32 = 1.0;

/// The radius of a badge's corners, in pixels.
pub const BADGE_CORNER_RADIUS_PX: f32 = 8.0;

/// The size of the text on a badge, in pixels.
pub const BADGE_FONT_PX: f32 = 13.0;

/// The shadow under the plate of a badge.
const BADGE_SHADOW: egui::epaint::Shadow = egui::epaint::Shadow {
    offset: [0, 2],
    blur: 6,
    spread: 0,
    color: Color32::from_rgba_unmultiplied_const(0, 0, 0, 120),
};

/// The radius of the corners of the button that holds the cross, in pixels.
pub const CROSS_CORNER_RADIUS_PX: f32 = 4.0;

/// The width of the ring around the button that holds the cross, in pixels.
pub const BUTTON_RING_WIDTH_PX: f32 = 1.5;

/// The width of the cross that dismisses a callout, in pixels.
pub const CROSS_WIDTH_PX: f32 = 1.5;

/// The room between the cross and the edge of its button, in pixels.
pub const CROSS_INSET_PX: f32 = 4.0;

#[cfg(test)]
mod tests;
