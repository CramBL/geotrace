//! Narrow entry points used by Criterion benchmarks in `gt-plot`.

use std::iter;
use std::ops::RangeInclusive;
use std::sync::Arc;

use egui::{Color32, Pos2, RawInput, Vec2};
use egui_plot::{LineStyle, Plot, PlotPoint};
use gt_filter::GlobalFilter;
use gt_types::{FileIdx, LoadedFile, MetricKind, PointIdx, TrackIdx, TrackRef};
use gt_ui_types::{
    GeomagneticPoint, GeomagneticSeries, SnapErrorKind, SnapErrorPoint, SnapErrorSeries,
    TrackGeomagneticSeries,
};
use rustc_hash::FxHashMap;

use super::FilterTimeWindow;
use super::chips::{MetricAvailability, MetricVisibility};
use super::clock_offset::{self, ClockOffsetViewport};
use super::geomagnetic;
use super::hover::{self, ANOMALY_HOVER_RADIUS_PX, NearestHoverLabel};
use super::levels::LineViewport;
use super::metric_paint::LineStroke;
use super::overlay::EDGE_MARKER_INSET;
use super::snap_error::{self, SnapErrorPlotCache, SnapErrorStyle};
use super::utilization;
use crate::AnalysisConfig;
use crate::series::{self, TrackSeries};

pub struct PlotTrackSeriesBench {
    series: TrackSeries,
}

impl PlotTrackSeriesBench {
    pub fn from_file(file: &LoadedFile) -> Option<Self> {
        let mut all = series::build_file_series(file, AnalysisConfig::default());
        let series = all.drain(..).next()?;
        Some(Self { series })
    }

    pub fn has_clock_delta_in(&self, filter: &GlobalFilter) -> bool {
        self.series
            .has_samples_in(MetricKind::ClockDeltaMs, FilterTimeWindow::from(filter))
    }

    pub fn anomaly_count(&self) -> usize {
        self.series.util_anomalies.len()
    }
}

pub struct SnapErrorBench {
    cache: SnapErrorPlotCache,
}

impl SnapErrorBench {
    pub fn unsnapped_series(track: TrackRef, start_secs: f64, count: usize) -> Option<Self> {
        let points: Vec<SnapErrorPoint> = (0..count)
            .map(|index| SnapErrorPoint {
                point: PointIdx::new(index),
                x_secs: start_secs + index as f64,
                error_m: None,
                kind: SnapErrorKind::Unsnapped,
                follows_gap: false,
            })
            .collect();
        let mut series = SnapErrorSeries::default();
        series.points_by_track.insert(track, Arc::new(points));
        let mut cache = FxHashMap::default();
        snap_error::sync_snap_error_cache(&mut cache, &series);
        Some(Self {
            cache: cache.remove(&track)?,
        })
    }
}

pub struct PlotBoundsBench {
    pub x: RangeInclusive<f64>,
    pub y: RangeInclusive<f64>,
}

pub struct OverlayFrameBench {
    ctx: egui::Context,
    raw_input: RawInput,
    x_range: RangeInclusive<f64>,
    y_range: RangeInclusive<f64>,
}

impl OverlayFrameBench {
    pub fn new(bounds: PlotBoundsBench) -> Self {
        let raw_input = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(PLOT_WIDTH_PX, PLOT_HEIGHT_PX),
            )),
            ..RawInput::default()
        };
        Self {
            ctx: egui::Context::default(),
            raw_input,
            x_range: bounds.x,
            y_range: bounds.y,
        }
    }

    pub fn run_clock_offset_overlay(
        &self,
        series: &PlotTrackSeriesBench,
        hover_x: f64,
    ) -> (bool, usize) {
        let mut metric_vis = MetricVisibility::default();
        metric_vis.set(MetricKind::ClockDeltaMs, true);
        let available = MetricAvailability {
            samples: iter::once(MetricKind::ClockDeltaMs).collect(),
            snap_error: false,
            jamming: false,
            hp30: false,
            kp: false,
            tec: false,
        };
        let y_min = *self.y_range.start();
        let y_max = *self.y_range.end();
        let hover_y = y_min + (y_max - y_min) * EDGE_MARKER_INSET;
        let viewport = ClockOffsetViewport {
            x_min: *self.x_range.start(),
            x_max: *self.x_range.end(),
            available,
            metric_vis: &metric_vis,
            dark_mode: false,
        };
        let (hovered, shapes) = self.run_plot(|plot, ui| {
            plot.show(ui, |plot_ui| {
                let mut nearest = NearestHoverLabel::default();
                let pointer = Some(plot_ui.screen_from_plot(PlotPoint::new(hover_x, hover_y)));
                clock_offset::add_off_scale_clock_offsets(
                    plot_ui,
                    TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                    &series.series,
                    None,
                    viewport,
                    pointer,
                    &mut nearest,
                );
                nearest.has_candidate()
            })
            .inner
        });
        (hovered.unwrap_or(false), shapes)
    }

    pub fn run_util_anomaly_overlay(
        &self,
        series: &PlotTrackSeriesBench,
        hover: PlotPoint,
    ) -> (bool, usize) {
        let (hovered, shapes) = self.run_plot(|plot, ui| {
            plot.show(ui, |plot_ui| {
                let mut nearest = NearestHoverLabel::default();
                let pointer = Some(plot_ui.screen_from_plot(hover));
                utilization::add_util_anomalies(
                    plot_ui,
                    TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                    &series.series,
                    None,
                    utilization::AnomalyViewport {
                        x_range: self.x_range.clone(),
                        dark_mode: false,
                    },
                    pointer,
                    &mut nearest,
                );
                nearest.has_candidate()
            })
            .inner
        });
        (hovered.unwrap_or(false), shapes)
    }

    pub fn run_snap_error_overlay(&self, snap: &SnapErrorBench, hover_x: f64) -> (bool, usize) {
        let x_min = *self.x_range.start();
        let x_max = *self.x_range.end();
        let viewport = LineViewport {
            plot_x: [x_min, x_max],
            x_min,
            x_max,
            time_window: FilterTimeWindow::default(),
            width: PLOT_WIDTH_PX,
            cap: SNAP_ERROR_SAMPLE_CAP,
        };
        let style = SnapErrorStyle {
            stroke: LineStroke {
                color: Color32::WHITE,
                style: LineStyle::Solid,
                width: 1.0,
                highlighted: false,
            },
            dark_mode: false,
        };
        let (hovered, shapes) = self.run_plot(|plot, ui| {
            plot.show(ui, |plot_ui| {
                let mut nearest = NearestHoverLabel::default();
                let pointer = Some(plot_ui.screen_from_plot(PlotPoint::new(hover_x, 0.0)));
                snap_error::add_snap_error_series(
                    plot_ui,
                    TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                    "",
                    None,
                    &snap.cache,
                    viewport,
                    pointer,
                    &mut nearest,
                    style,
                );
                nearest.has_candidate()
            })
            .inner
        });
        (hovered.unwrap_or(false), shapes)
    }

    pub fn run_sorted_hover_lookup(&self, points: &[PlotPoint], hover_x: f64) -> Option<f64> {
        let (matched_x, _) = self.run_plot(|plot, ui| {
            plot.show(ui, |plot_ui| {
                let pointer = plot_ui.screen_from_plot(PlotPoint::new(hover_x, 0.0));
                hover::nearest_sorted_fix_under_pointer(
                    plot_ui,
                    points,
                    |point| *point,
                    pointer,
                    ANOMALY_HOVER_RADIUS_PX,
                )
                .map(|(_, point)| point.x)
            })
            .inner
        });
        matched_x.flatten()
    }

    fn run_plot<R>(
        &self,
        mut show: impl FnMut(Plot<'_>, &mut egui::Ui) -> R,
    ) -> (Option<R>, usize) {
        let mut result = None;
        let mut output = self.ctx.run_ui(self.raw_input.clone(), |ui| {
            result = Some(show(self.plot(), ui));
        });
        output.textures_delta.clear();
        (result, output.shapes.len())
    }

    fn plot<'a>(&self) -> Plot<'a> {
        Plot::new("bench_plot")
            .width(PLOT_WIDTH_PX)
            .height(PLOT_HEIGHT_PX)
            .default_x_bounds(*self.x_range.start(), *self.x_range.end())
            .default_y_bounds(*self.y_range.start(), *self.y_range.end())
    }
}

pub fn hp30_only_geomagnetic_series(track: TrackRef, count: usize) -> GeomagneticSeries {
    let points: Vec<GeomagneticPoint> = (0..count)
        .map(|index| GeomagneticPoint {
            x_secs: index as f64,
            hp30: Some(3.0),
            kp: None,
        })
        .collect();
    let mut series = GeomagneticSeries::default();
    series
        .points_by_track
        .insert(track, TrackGeomagneticSeries::new(points));
    series
}

pub fn geomagnetic_availability(tracks: &[TrackRef], series: &GeomagneticSeries) -> (bool, bool) {
    let availability = geomagnetic::geomagnetic_availability(tracks.iter().copied(), series);
    (availability.hp30, availability.kp)
}

const PLOT_WIDTH_PX: f32 = 800.0;
const PLOT_HEIGHT_PX: f32 = 400.0;
const SNAP_ERROR_SAMPLE_CAP: usize = 1_600;
