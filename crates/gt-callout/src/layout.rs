//! Where a callout's focus box and its badge sit on a pane's canvas.

use egui::{Pos2, Rect, Vec2};

use crate::band::BADGE_OUTER_BAND_PX;

/// The target a callout frames, in the pane's screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FocusTarget {
    /// The bounds of a stretch of a track.
    Bounds(Rect),
    /// A single point of a track.
    Point(Pos2),
}

impl FocusTarget {
    /// The box the callout frames the target with.
    ///
    /// A point gets a square box centred on the point, a stretch a padded box
    /// around its bounds. Both are at least [`MIN_FOCUS_BOX_PX`] on each axis,
    /// so a narrow stretch never ends up a sliver.
    pub fn focus_box(self) -> Rect {
        match self {
            Self::Bounds(bounds) => {
                let padded = bounds.expand(FOCUS_BOX_PADDING_PX);
                let size = Vec2::new(
                    padded.width().max(MIN_FOCUS_BOX_PX),
                    padded.height().max(MIN_FOCUS_BOX_PX),
                );
                Rect::from_center_size(padded.center(), size)
            }
            Self::Point(center) => Rect::from_center_size(center, Vec2::splat(MIN_FOCUS_BOX_PX)),
        }
    }
}

/// The side of the focus box a badge sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeAnchor {
    Above,
    Below,
    Left,
    Right,
}

/// The parts a badge is drawn from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BadgeContent {
    /// The size of the label, `None` for a badge without one.
    pub label_size: Option<Vec2>,
    /// The size of the button that holds the cross that dismisses the callout.
    pub dismiss_button_size: Vec2,
}

impl BadgeContent {
    /// The size of the badge's plate.
    pub fn plate_size(self) -> Vec2 {
        let width = match self.label_size {
            Some(label) => {
                BADGE_PADDING_PX * 2.0 + label.x + BADGE_LABEL_GAP_PX + self.dismiss_button_size.x
            }
            None => BADGE_PADDING_PX * 2.0 + self.dismiss_button_size.x,
        };
        Vec2::new(width, self.content_height() + BADGE_PADDING_PX * 2.0)
    }

    fn content_height(self) -> f32 {
        match self.label_size {
            Some(label) => label.y + BADGE_CORNER_ROW_PX,
            None => self.dismiss_button_size.y,
        }
    }
}

/// The area a badge has to stay inside.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BadgeCanvas {
    rect: Rect,
}

impl BadgeCanvas {
    pub fn new(rect: Rect) -> Self {
        Self { rect }
    }

    /// The bounds of the canvas.
    pub fn rect(self) -> Rect {
        self.rect
    }
}

/// A badge placed beside a focus box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BadgePlacement {
    /// The badge's plate.
    pub rect: Rect,
    /// The button that holds the cross that dismisses the callout.
    pub dismiss_button: Rect,
}

impl BadgePlacement {
    /// The plate of the badge with the bands that draw outside the plate.
    pub fn plate_with_its_bands(&self) -> Rect {
        self.rect.expand(BADGE_OUTER_BAND_PX)
    }

    /// The position of the badge's label, which follows the corner button and
    /// sits below it.
    pub fn label_position(&self, label_height: f32) -> Pos2 {
        Pos2::new(
            self.dismiss_button.max.x + BADGE_LABEL_GAP_PX,
            self.rect.max.y - BADGE_PADDING_PX - label_height,
        )
    }
}

/// Places the badge of a callout beside its focus box.
///
/// The badge is tried on the anchors above, below, right and left, in that
/// order, and takes the first whose plate and the bands outside it fit inside
/// the canvas without covering one of the areas in `occupied`. Each area in
/// `occupied` is a region a badge and the bands outside its plate must keep
/// clear. A badge that fits nowhere takes the anchor above, clamped into the
/// canvas.
pub fn place_badge(
    focus: Rect,
    content: BadgeContent,
    canvas: BadgeCanvas,
    occupied: &[Rect],
) -> BadgePlacement {
    let plate = content.plate_size();
    let anchor = BADGE_ANCHOR_ORDER.into_iter().find(|anchor| {
        let rect = badge_rect(focus, plate, *anchor, canvas);
        let framed = rect.expand(BADGE_OUTER_BAND_PX);
        canvas.rect().contains_rect(framed) && !covers_an_occupied_area(framed, occupied)
    });
    let rect = clamp_into_canvas(
        badge_rect(focus, plate, anchor.unwrap_or(BadgeAnchor::Above), canvas),
        canvas.rect(),
    );
    BadgePlacement {
        rect,
        dismiss_button: dismiss_button_rect(rect, content),
    }
}

/// How a callout's arrival animation stands at a point in time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CalloutMotion {
    /// The arrival ping, contracting onto the focus box.
    Contracting {
        /// The side of the ping's box, in pixels.
        size: f32,
        /// How opaque the ping is.
        alpha: f32,
    },
    /// The arrival ping covering the focus box, fading out over it.
    Fading {
        /// The side of the ping's box, in pixels.
        size: f32,
        /// How opaque the ping is.
        alpha: f32,
    },
    /// The callout at rest.
    Settled,
    /// The pulse that follows the ping.
    Throbbing {
        /// How opaque the focus box is.
        alpha: f32,
    },
}

/// The state of a callout's arrival animation `elapsed_secs` seconds after it
/// landed.
///
/// A ping that starts larger than the focus box contracts onto it over
/// [`PING_DURATION_SECS`]. A focus box whose larger side is at least
/// [`PING_MAX_PX`] pixels is covered by the ping, which fades over it.
///
/// The focus box pulses for [`THROB_DURATION_SECS`], and the callout rests
/// after that. A callout drawn with the motion reduced never moves.
pub fn motion_after(elapsed_secs: f32, focus: Rect, reduce_motion: bool) -> CalloutMotion {
    if reduce_motion {
        return CalloutMotion::Settled;
    }
    let focus_size = focus.width().max(focus.height());
    if elapsed_secs < PING_DURATION_SECS {
        let progress = (elapsed_secs / PING_DURATION_SECS).clamp(0.0, 1.0);
        let start = (focus_size * PING_START_SCALE).clamp(PING_MIN_PX, PING_MAX_PX);
        if start <= focus_size {
            return CalloutMotion::Fading {
                size: focus_size,
                alpha: 1.0 - progress,
            };
        }
        let eased = 1.0 - (1.0 - progress) * (1.0 - progress);
        return CalloutMotion::Contracting {
            size: start + (focus_size - start) * eased,
            alpha: (std::f32::consts::PI * progress).sin(),
        };
    }
    let throb_elapsed = elapsed_secs - PING_DURATION_SECS;
    if throb_elapsed < THROB_DURATION_SECS {
        let progress = throb_elapsed / THROB_DURATION_SECS;
        return CalloutMotion::Throbbing {
            alpha: 1.0 - THROB_DEPTH * (std::f32::consts::PI * progress).sin(),
        };
    }
    CalloutMotion::Settled
}

/// The plate of a badge on an anchor, with its cross axis clamped
/// into the canvas.
fn badge_rect(focus: Rect, plate: Vec2, anchor: BadgeAnchor, canvas: BadgeCanvas) -> Rect {
    let rect = match anchor {
        BadgeAnchor::Above => Rect::from_center_size(
            Pos2::new(
                focus.center().x,
                focus.top() - BADGE_PLATE_GAP_PX - plate.y / 2.0,
            ),
            plate,
        ),
        BadgeAnchor::Below => Rect::from_center_size(
            Pos2::new(
                focus.center().x,
                focus.bottom() + BADGE_PLATE_GAP_PX + plate.y / 2.0,
            ),
            plate,
        ),
        BadgeAnchor::Left => Rect::from_center_size(
            Pos2::new(
                focus.left() - BADGE_PLATE_GAP_PX - plate.x / 2.0,
                focus.center().y,
            ),
            plate,
        ),
        BadgeAnchor::Right => Rect::from_center_size(
            Pos2::new(
                focus.right() + BADGE_PLATE_GAP_PX + plate.x / 2.0,
                focus.center().y,
            ),
            plate,
        ),
    };
    clamp_cross_axis(rect, anchor, canvas.rect())
}

/// Clamps the axis a badge runs along into the canvas, so a badge beside a
/// target at the edge of the canvas stays inside it.
fn clamp_cross_axis(rect: Rect, anchor: BadgeAnchor, canvas: Rect) -> Rect {
    match anchor {
        BadgeAnchor::Above | BadgeAnchor::Below => {
            let left = clamp_axis(
                AxisSpan {
                    start: rect.min.x,
                    size: rect.width(),
                },
                AxisRoom::horizontal(canvas),
            );
            Rect::from_min_size(Pos2::new(left, rect.min.y), rect.size())
        }
        BadgeAnchor::Left | BadgeAnchor::Right => {
            let top = clamp_axis(
                AxisSpan {
                    start: rect.min.y,
                    size: rect.height(),
                },
                AxisRoom::vertical(canvas),
            );
            Rect::from_min_size(Pos2::new(rect.min.x, top), rect.size())
        }
    }
}

/// Clamps a badge into the canvas on both axes.
fn clamp_into_canvas(rect: Rect, canvas: Rect) -> Rect {
    let left = clamp_axis(
        AxisSpan {
            start: rect.min.x,
            size: rect.width(),
        },
        AxisRoom::horizontal(canvas),
    );
    let top = clamp_axis(
        AxisSpan {
            start: rect.min.y,
            size: rect.height(),
        },
        AxisRoom::vertical(canvas),
    );
    Rect::from_min_size(Pos2::new(left, top), rect.size())
}

/// Clamps the start of a badge into the room of the canvas, so that the badge
/// and the bands outside it stay inside it.
fn clamp_axis(span: AxisSpan, room: AxisRoom) -> f32 {
    let lowest = room.low + BADGE_OUTER_BAND_PX;
    let highest = (room.high - BADGE_OUTER_BAND_PX - span.size).max(lowest);
    span.start.clamp(lowest, highest)
}

/// The place a badge of a size starts at, on one axis of the canvas.
#[derive(Debug, Clone, Copy)]
struct AxisSpan {
    /// The position of the badge on the axis.
    start: f32,
    /// How long the badge is on the axis.
    size: f32,
}

/// The room on one axis of the canvas that a badge has to sit in.
#[derive(Debug, Clone, Copy)]
struct AxisRoom {
    /// The lower edge of the canvas on this axis.
    low: f32,
    /// The higher edge of the canvas on this axis.
    high: f32,
}

impl AxisRoom {
    /// The room on the horizontal axis of a canvas.
    fn horizontal(canvas: Rect) -> Self {
        Self {
            low: canvas.min.x,
            high: canvas.max.x,
        }
    }

    /// The room on the vertical axis of a canvas.
    fn vertical(canvas: Rect) -> Self {
        Self {
            low: canvas.min.y,
            high: canvas.max.y,
        }
    }
}

fn covers_an_occupied_area(rect: Rect, occupied: &[Rect]) -> bool {
    occupied.iter().any(|other| rect.intersects(*other))
}

/// The button that holds the cross that dismisses the callout, in the top
/// left corner of the badge.
fn dismiss_button_rect(badge: Rect, content: BadgeContent) -> Rect {
    let size = content.dismiss_button_size;
    let min = Pos2::new(
        badge.min.x + BADGE_PADDING_PX,
        badge.min.y + BADGE_PADDING_PX,
    );
    Rect::from_min_size(min, size)
}

/// The smallest side a focus box has, in pixels.
pub const MIN_FOCUS_BOX_PX: f32 = 24.0;

/// The room between a focus box and the target it frames, in pixels.
pub const FOCUS_BOX_PADDING_PX: f32 = 4.0;

/// The room between a focus box and the bands outside the badge beside it, in
/// pixels.
pub const BADGE_GAP_PX: f32 = 6.0;

/// The room between a focus box and the plate of the badge beside it, in
/// pixels.
pub const BADGE_PLATE_GAP_PX: f32 = BADGE_GAP_PX + BADGE_OUTER_BAND_PX;

/// The room between a badge's edge and its content, in pixels.
pub const BADGE_PADDING_PX: f32 = 6.0;

/// The room between a badge's label and its dismiss button, in pixels.
pub const BADGE_LABEL_GAP_PX: f32 = 4.0;

/// The height that raises the dismiss button of a badge above the middle of
/// its label, in pixels.
pub const BADGE_CORNER_ROW_PX: f32 = 6.0;

/// The widest a badge's label gets before it is shortened, in pixels.
pub const MAX_BADGE_LABEL_PX: f32 = 160.0;

/// The side of the button that holds the cross that dismisses a callout, in
/// pixels.
pub const DISMISS_BUTTON_PX: f32 = 14.0;

/// How long the arrival ping contracts, in seconds.
pub const PING_DURATION_SECS: f32 = 0.6;

/// How long the focus box pulses after the ping, in seconds.
pub const THROB_DURATION_SECS: f32 = 4.0;

/// How much larger the ping starts than the focus box.
pub const PING_START_SCALE: f32 = 3.0;

/// The smallest side the ping starts at, in pixels.
pub const PING_MIN_PX: f32 = 72.0;

/// The largest side the ping starts at, in pixels.
pub const PING_MAX_PX: f32 = 240.0;

/// How much the focus box dims in the middle of its pulse.
pub const THROB_DEPTH: f32 = 0.2;

/// The anchors a badge is tried on, in the order it tries them.
const BADGE_ANCHOR_ORDER: [BadgeAnchor; 4] = [
    BadgeAnchor::Above,
    BadgeAnchor::Below,
    BadgeAnchor::Right,
    BadgeAnchor::Left,
];

#[cfg(test)]
mod tests;
