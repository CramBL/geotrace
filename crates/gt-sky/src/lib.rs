//! Sky plot rendering for the polar satellite view: north up, azimuth
//! clockwise, horizon at the rim, zenith at the center.
//!
//! Shared by the hover badge, the sticky popup, and the map's sky glyphs so a
//! satellite always projects to the same spot regardless of surface.

pub use projection::{mark_position, unit_disc_position, unit_disc_radius};
pub use sky_plot::{SkyHighlight, SkyPlot, SkyPlotSize};
pub use style::{
    TRAIL_OPACITY_PERCENT_DEFAULT, TRAIL_OPACITY_PERCENT_MAX, TRAIL_OPACITY_PERCENT_MIN,
    trail_opacity_multiplier,
};
pub use trails::{
    EpochIdx, SkyTrail, SkyTrails, SlipMark, TrailDisplayCount, TrailEpoch, TrailMarker,
    TrailMembershipFilter, TrailSample, extract_trails,
};
pub use trails_plot::{SkyTrailsPlot, TrailRunCache};

mod grid;
mod heatmap;
mod plot_common;
mod projection;
mod sky_plot;
pub mod style;
#[cfg(test)]
mod test_util;
mod trails;
mod trails_plot;
