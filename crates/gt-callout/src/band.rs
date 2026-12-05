//! The widths of the bands around the plate of the badge of a callout, and
//! the room the bands outside the plate take.

/// The width of the accent rim around the plate of a badge, in pixels.
pub(crate) const BADGE_ACCENT_RIM_WIDTH_PX: f32 = 2.0;

/// The width of the black band between the accent rim of a badge and its
/// white outline, in pixels.
pub(crate) const BADGE_SEPARATOR_WIDTH_PX: f32 = 2.0;

/// The width of the white outline around a badge, in pixels.
pub(crate) const BADGE_OUTLINE_WIDTH_PX: f32 = 1.5;

/// The room the bands outside the plate of a badge take, in pixels.
///
/// A badge keeps the room of the bands outside its plate inside the canvas
/// of its pane and away from the focus box beside it. The black band and the
/// white outline draw outside the plate, so they take that room.
///
/// A stroke drawn outside a path covers its full width beyond the path.
pub(crate) const BADGE_OUTER_BAND_PX: f32 = BADGE_SEPARATOR_WIDTH_PX + BADGE_OUTLINE_WIDTH_PX;
