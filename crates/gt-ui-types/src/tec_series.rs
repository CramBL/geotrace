use std::sync::Arc;

use gt_types::TrackRef;
use rustc_hash::FxHashMap;

/// One fix's ionospheric total electron content, resolved for plotting.
///
/// The value is interpolated from the archived maps of the fix's own UTC day,
/// over the fix's position and time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TecPoint {
    /// Plot x: the fix's time as Unix seconds (the plot's shared x-axis).
    pub x_secs: f64,
    /// Vertical TEC in TEC units. [`None`] where the fix's day is not
    /// archived, its position lies outside the grid, or a contributing node
    /// is a gap, which breaks the line.
    pub tecu: Option<f64>,
}

/// One track's TEC values together with availability computed once on
/// construction.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackTecSeries {
    points: Arc<Vec<TecPoint>>,
    has_samples: bool,
}

impl TrackTecSeries {
    pub fn new(points: Vec<TecPoint>) -> Self {
        let has_samples = points.iter().any(|point| point.tecu.is_some());
        Self {
            points: Arc::new(points),
            has_samples,
        }
    }

    pub fn points(&self) -> &Arc<Vec<TecPoint>> {
        &self.points
    }

    pub fn has_samples(&self) -> bool {
        self.has_samples
    }
}

/// TEC values for the plot: one entry per track, one point per fix,
/// pre-resolved by the app from the archive.
///
/// Mirrors [`crate::GeomagneticSeries`], including the per-track [`Arc`] whose
/// identity drives the plot's cache invalidation.
#[derive(Debug, Clone, Default)]
pub struct TecSeries {
    pub points_by_track: FxHashMap<TrackRef, TrackTecSeries>,
}

impl TecSeries {
    pub fn is_empty(&self) -> bool {
        self.points_by_track.is_empty()
    }
}
