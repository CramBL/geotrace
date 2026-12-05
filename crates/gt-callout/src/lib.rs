//! The drawing of a callout, and the parts of it every pane shares.

mod band;
pub mod layout;
mod painting;
pub mod renderer;

pub use band::BADGE_ACCENT_RIM_WIDTH_PX;
pub use painting::{BadgeLabel, FOCUS_BOX_OUTER_WIDTH_PX};
