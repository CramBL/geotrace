use std::ops::RangeInclusive;

use egui_plot::{MarkerShape, PlotPoint, PlotPoints, Points};
use gt_analysis::satellite_utilization::UtilAnomaly;
use gt_types::{FixRef, PointIdx, TrackRef};
use jiff::Timestamp;

use super::hover::{self, ANOMALY_HOVER_RADIUS_PX, NearestHoverLabel, PlotHoverLabel};
use super::metric_paint::ANOMALY_MARKER_RADIUS;
use crate::series::TrackSeries;

pub(super) struct AnomalyHover {
    fix: FixRef,
    /// Track label, shown only when more than one track is visible.
    track: Option<String>,
    time: String,
    sats: Vec<String>,
}

impl AnomalyHover {
    fn new(fix: FixRef, track_label: Option<&str>, anomaly: &UtilAnomaly) -> Self {
        let time = Timestamp::from_second(anomaly.t as i64)
            .map(|dt| dt.strftime("%H:%M:%S").to_string())
            .unwrap_or_default();
        let sats = anomaly
            .masked
            .iter()
            .map(|m| {
                format!(
                    "{} {:02} - {:.1}°",
                    m.constellation.display_name(),
                    m.prn,
                    m.elevation
                )
            })
            .collect();
        Self {
            fix,
            track: track_label.map(ToOwned::to_owned),
            time,
            sats,
        }
    }

    pub(super) fn fix(&self) -> FixRef {
        self.fix
    }

    pub(super) fn show(&self, ui: &mut egui::Ui) {
        ui.strong("Used satellites below the elevation mask");
        if let Some(track) = &self.track {
            ui.label(track);
        }
        ui.label(format!("at {}", self.time));
        ui.separator();
        for line in &self.sats {
            ui.label(line);
        }
    }
}

pub(super) struct AnomalyViewport {
    pub(super) x_range: RangeInclusive<f64>,
    pub(super) dark_mode: bool,
}

/// Markers use the all-constellation ratio at each report epoch.
pub(super) fn add_util_anomalies<'a>(
    plot_ui: &mut egui_plot::PlotUi<'a>,
    track_ref: TrackRef,
    series: &'a TrackSeries,
    track_label: Option<&str>,
    viewport: AnomalyViewport,
    pointer: Option<egui::Pos2>,
    nearest: &mut NearestHoverLabel,
) {
    debug_assert_eq!(
        series.util_anomalies.len(),
        series.util_anomaly_points.len()
    );
    let visible_range = hover::visible_x_range(&series.util_anomalies, |a| a.t, viewport.x_range);
    let visible = series
        .util_anomalies
        .get(visible_range.clone())
        .unwrap_or_default();
    let visible_points = series
        .util_anomaly_points
        .get(visible_range)
        .unwrap_or_default();
    if visible.is_empty() {
        return;
    }

    plot_ui.points(
        Points::new(
            "Masked-out used satellites",
            PlotPoints::Borrowed(visible_points),
        )
        .shape(MarkerShape::Cross)
        .color(gt_ui_theme::error_indicator(viewport.dark_mode))
        .radius(ANOMALY_MARKER_RADIUS)
        // Suppress native hover for the shared custom tooltip.
        .allow_hover(false),
    );

    let Some(pointer) = pointer else {
        return;
    };
    if let Some((distance, anomaly)) = hover::nearest_sorted_fix_under_pointer(
        plot_ui,
        visible,
        |anomaly| PlotPoint::new(anomaly.t, anomaly.value),
        pointer,
        ANOMALY_HOVER_RADIUS_PX,
    ) {
        nearest.offer(distance, || {
            PlotHoverLabel::Anomaly(AnomalyHover::new(
                FixRef::new(track_ref, PointIdx::new(anomaly.point_index)),
                track_label,
                anomaly,
            ))
        });
    }
}
