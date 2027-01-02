//! The track plot widget: [`PlotState`], the frame loop
//! ([`show_track_plot`]), and the submodules it orchestrates.

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::{Range, RangeInclusive};

use egui::{Align2, Color32, PointerButton, RichText, Stroke, TextStyle};
use egui_plot::{AxisHints, LineStyle, PlotTransform, Span, VLine};
use gt_analysis::clock_offset::ClockOffsetPlacement;
use gt_callout::renderer::{CalloutFrame, CalloutRenderer, CalloutScope, OutsideTarget};
use gt_egui_mipmap::KeyBounds;
use gt_filter::{GlobalFilter, TimeWindow};
use gt_flare::MarkedFlare;
use gt_loaded_files::RecordingNames;
use gt_types::satellites::ConstellationSet;
use gt_types::{
    FileIdx, FixRef, GpsTime, LoadedFile, LoadedTrack, LodChunk, MetricKind, NavPoint, PointIdx,
    TimeRange, TrackIdx, TrackRef,
};
use gt_ui_types::{
    CalloutId, CalloutPane, CalloutStore, ContextLines, GeomagneticSeries, HighlightScope,
    JammingSeries, SeriesValue, SnapErrorSeries, TecSeries, TrackDataVisibility,
};
use jiff::{SignedDuration, Timestamp};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use strum::IntoEnumIterator as _;

use crate::AnalysisConfig;
use crate::series::{self, PlacedTrackSeries};
use crate::series_value::{self, SeriesState};

use self::backward_time_step::BackwardTimeStepViewport;
use self::callout_renderer::CalloutTargets;
use self::chips::{
    FlareChipState, HoveredChip, MetricAvailability, MetricChipState, MetricKindUi as _,
    SectionGates,
};
use self::clock_offset::ClockOffsetViewport;
use self::context::{ContextLineGates, ContextPlotCaches};
use self::flares::{FlareSpanMarking, FlareViewport};
use self::hover::{HoveredPlotTarget, NearestHoverLabel, PlotTrackHover};
use self::levels::{LineViewport, TrackLevelCache};
use self::metric_paint::LineStroke;
use self::snap_error::SnapErrorPlotCache;
use self::time_axis::{BandUnit, TimeAxisBandRow, TimeAxisFrame, TimeAxisLabeling};
use self::viewport_transition::{
    TargetYInputs, TargetYScope, ViewportStepInputs, ViewportTransitionState,
};

pub use chips::{ChannelVisibility, MetricVisibility};
pub use legend::{LEGEND_DOCK_OFFSET, legend_is_docked};
pub use overlay::EDGE_MARKER_INSET;

mod backward_time_step;
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub mod benchmark_support;
mod callout_renderer;
mod chips;
mod clock_offset;
mod context;
mod flares;
mod geomagnetic;
mod hover;
mod jamming;
mod legend;
mod levels;
mod lines;
mod metric_hover;
mod metric_paint;
mod overlay;
#[cfg(test)]
mod reference_illustration;
mod snap_error;
mod style;
mod tec;
mod time_axis;
mod utilization;
mod viewport_transition;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct FilterTimeWindow(TimeWindow);

impl From<&GlobalFilter> for FilterTimeWindow {
    fn from(filter: &GlobalFilter) -> Self {
        Self(filter.time_window())
    }
}

impl FilterTimeWindow {
    /// Plot coordinates for viewport geometry and context lines.
    fn hard_bound(self) -> RangeInclusive<f64> {
        let Some((start, end)) = self.0.bounds() else {
            return f64::INFINITY..=f64::NEG_INFINITY;
        };
        let plot_x = |time| GpsTime::from_utc(time).as_secs_f64_with_subseconds();
        start.map_or(f64::NEG_INFINITY, plot_x)..=end.map_or(f64::INFINITY, plot_x)
    }

    fn key_bounds(self) -> KeyBounds<Timestamp> {
        KeyBounds::from_bounds(self.0.bounds())
    }

    /// The part of `seconds` inside the window, empty when the two do not
    /// overlap.
    fn intersection(self, seconds: RangeInclusive<f64>) -> RangeInclusive<f64> {
        let bound = self.hard_bound();
        let start = seconds.start().max(*bound.start());
        let end = seconds.end().min(*bound.end());
        start..=end
    }
}

/// What one fill of [`PlotState::level_cache`] read.
///
/// The cache allows small changes in plot coordinates and compares [TimeWindow] exactly.
#[derive(Debug, Clone, Copy)]
struct LevelCacheInputs {
    effective_x_min: f64,
    effective_x_max: f64,
    plot_x: [f64; 2],
    time_window: FilterTimeWindow,
    available_width_bits: u32,
    sample_cap: usize,
}

/// The series the plot draws: those of a track the visibility and the filter
/// both keep. `visible` is the per-series flag [`show_track_plot`] computes
/// once a frame, in the order of `series_cache`.
fn visible_series<'a>(
    series_cache: &'a [PlacedTrackSeries],
    visible: &'a [bool],
) -> impl Iterator<Item = &'a PlacedTrackSeries> {
    series_cache
        .iter()
        .zip(visible)
        .filter_map(|(series, &is_vis)| is_vis.then_some(series))
}

/// The clock offset baseline furthest from zero among the visible tracks whose
/// baseline lies off the shared y-axis, formatted. [`None`] while every visible
/// track's baseline fits on the axis.
fn off_scale_clock_baseline(
    series_cache: &[PlacedTrackSeries],
    visible: &[bool],
) -> Option<String> {
    visible_series(series_cache, visible)
        .filter_map(|series| match &series.series.clock_offset_placement {
            ClockOffsetPlacement::BaselineOffScale(off_scale) => Some(off_scale.baseline_ms),
            ClockOffsetPlacement::BaselineOnScale(_) => None,
        })
        .max_by_key(|baseline_ms| baseline_ms.saturating_abs())
        .map(gt_fmt::format_signed_delta)
}

/// The x range in Unix seconds a double-click resets the view to: the fixes
/// of every visible series that the time window keeps, which is what the plot
/// draws. [`None`] when the window excludes every fix of every series.
///
/// Reads the precomputed [`crate::series::TrackSeries::x_range`] field - O(1)
/// per series.
fn reset_extent(
    series_cache: &[PlacedTrackSeries],
    visible: &[bool],
    time_window: FilterTimeWindow,
) -> Option<RangeInclusive<f64>> {
    visible_series(series_cache, visible)
        .filter_map(|series| series.series.x_range)
        .map(|(lo, hi)| time_window.intersection(lo..=hi))
        .filter(|inside_window| !inside_window.is_empty())
        .reduce(|left, right| left.start().min(*right.start())..=left.end().max(*right.end()))
}

/// The recording's display name, as the side panel shows it.
fn recording_name(names: &RecordingNames, fi: usize) -> &str {
    names.get(FileIdx::new(fi)).unwrap_or(UNKNOWN_RECORDING)
}

/// The plot's cursor label: the hovered line's name, the time, and the value.
///
/// Suppressed entirely while a custom hover label draws
/// (see [`hover::show_nearest_hover_label`]): both sit at the cursor.
fn cursor_label(
    custom_hover_label_shown: &Cell<bool>,
    pos: &egui_plot::HoverPosition<'_>,
) -> Option<String> {
    if custom_hover_label_shown.get() {
        return None;
    }
    let (name, point) = match pos {
        egui_plot::HoverPosition::NearDataPoint {
            plot_name,
            position,
            ..
        } => (*plot_name, position),
        egui_plot::HoverPosition::Elsewhere { position } => ("", position),
    };
    let time = Timestamp::from_second(point.x as i64)
        .map(|dt| dt.strftime("%H:%M:%S").to_string())
        .unwrap_or_default();
    let reading = format!("{time}\n{:.2}", point.y);
    if name.is_empty() {
        Some(reading)
    } else {
        Some(format!("{name}\n{reading}"))
    }
}

/// One track's plot label: the recording's display `name`, with the track
/// number appended when the recording split into several tracks.
fn track_label(name: &str, ti: usize, track_count: usize) -> String {
    if track_count > 1 {
        format!("{name} T{}", ti + 1)
    } else {
        name.to_owned()
    }
}

/// What the plot draws from the archives over the span it shows: the context
/// metric lines and the solar flare markers.
#[derive(Clone, Copy)]
pub struct ArchiveOverlays<'a> {
    /// Resolved by the app over the span the plot reported last frame (see
    /// [`PlotState::visible_x_range`]).
    pub context_lines: &'a ContextLines,
    /// The flares of the archived days in that span, in the order the archive
    /// holds them.
    pub solar_flares: &'a [MarkedFlare],
}

pub struct PlotViewRequest {
    extent: RangeInclusive<f64>,
    metrics: Vec<MetricKind>,
    channels: Vec<String>,
    /// The point the request points at, in the series' own unit.
    target: Option<SeriesValue>,
}

/// What the plot did with the view request it waited for.
#[derive(Clone, Copy)]
pub enum PlotRequestOutcome {
    Framed,
    Superseded,
    Unchanged,
}

/// What the plot did in the frame it drew.
#[derive(Clone, Copy)]
pub struct PlotFrameOutcome {
    /// What the plot did with the view request it waited for.
    pub request: PlotRequestOutcome,
    /// The callout whose dismiss button the pointer clicked.
    pub dismissed_callout: Option<CalloutId>,
}

impl PlotViewRequest {
    pub fn new(
        times: impl IntoIterator<Item = f64>,
        metrics: Vec<MetricKind>,
        channels: Vec<String>,
    ) -> Option<Self> {
        let mut times = times.into_iter().filter(|time| time.is_finite());
        let first = times.next()?;
        let (start, end) = times.fold((first, first), |(start, end), time| {
            (start.min(time), end.max(time))
        });
        Some(Self {
            extent: start..=end,
            metrics,
            channels,
            target: None,
        })
    }

    /// The request points at a point of a series.
    pub fn with_target(mut self, target: SeriesValue) -> Self {
        self.target = Some(target);
        self
    }

    pub fn target(&self) -> Option<&SeriesValue> {
        self.target.as_ref()
    }

    pub fn framed_x_range(&self) -> RangeInclusive<f64> {
        self::padded_time_range(&self.extent)
    }

    pub fn extent(&self) -> &RangeInclusive<f64> {
        &self.extent
    }

    /// Enables the series the request names on the plot and marks the point
    /// it points at.
    pub fn enable_series_and_mark_the_target(&self, state: &mut PlotState) {
        for &metric in &self.metrics {
            state.metric_vis.set(metric, true);
            state.show_advanced_metrics |= metric.is_advanced();
        }
        if !self.channels.is_empty() {
            state.show_channels = true;
            for channel in &self.channels {
                state.channel_vis.set(channel, true);
            }
        }
        state.target = self.target;
    }

    fn target_y_scope(&self) -> TargetYScope<'_> {
        if self.metrics.is_empty() && self.channels.is_empty() {
            TargetYScope::AllVisible
        } else {
            TargetYScope::Requested {
                metrics: &self.metrics,
                channels: &self.channels,
            }
        }
    }
}

/// Persistent state for the track plot panel.
///
/// Plot panel visibility is managed externally (via the tiles tree in the app),
/// so this struct only tracks the cursor hover time and the mipmap series cache.
#[derive(Debug, Clone)]
pub struct PlotState {
    /// Time currently hovered by the plot cursor, written each frame.
    /// `None` when the cursor is outside the plot area.
    pub hovered_time: Option<Timestamp>,
    /// Global per-metric visibility - toggled via the chip row above the plot.
    pub metric_vis: MetricVisibility,
    /// Whether the plot grid lines are visible.
    pub show_grid: bool,
    /// Whether the solar flare markers are drawn - toggled via their chip in
    /// the row above the plot.
    pub show_solar_flares: bool,
    /// Whether every flare's span is shaded without hovering it - toggled via
    /// the flare chip's context menu. Off by default: the spans are context
    /// for the peaks, and shading them all at once crowds the plot.
    pub always_show_solar_flare_spans: bool,
    /// Stroke width of the metric and channel lines, adjusted via the plot
    /// display popup (the gear button in the chip row).
    pub line_width: f32,
    /// When true, the plot x-range tracks the map viewport.
    pub sync_to_map: bool,
    /// Whether to draw the masked-satellite anomaly markers (a used satellite
    /// below the elevation mask).  Toggled in Settings.
    pub mark_masked_fix: bool,
    /// Whether to draw a mark wherever a channel's sample timestamps step
    /// backwards.  Toggled in Settings.  The marks show with the channel
    /// lines.
    pub mark_backward_time_steps: bool,
    /// Whether the advanced analysis chips (satellite utilization) are revealed.
    /// Off by default - these metrics are hidden until the user opts in.
    pub show_advanced_metrics: bool,
    /// Whether the ad-hoc channel chips and lines are revealed. Off by
    /// default, like the advanced section. The toggle only renders when a
    /// loaded track has channels.
    pub show_channels: bool,
    /// Global per-channel visibility - toggled via the channel chips.
    pub channel_vis: ChannelVisibility,
    /// Analysis parameters the cached series were built with (elevation mask).
    /// Changing it via [`PlotState::set_analysis`] re-derives the affected series.
    pub analysis: AnalysisConfig,
    /// Whether the file-style legend body is collapsed.
    pub file_legend_collapsed: bool,
    /// Legend overlay position offset from the plot's top-left corner.
    pub file_legend_offset: egui::Vec2,
    /// Legend overlay size measured on the previous frame.
    /// Used to size this frame's drag-sensing background before the
    /// legend's content is laid out.
    file_legend_size: egui::Vec2,
    /// The area the file legend took on the plot on the last frame.
    file_legend_rect: Option<egui::Rect>,
    /// File index currently hovered in the legend overlay.
    pub legend_hover_file: Option<usize>,
    /// Mipmap cascade for every track in every loaded file.
    pub(crate) series_cache: Vec<PlacedTrackSeries>,
    /// Cached level selections, one entry per series, filled from
    /// [`LevelCacheInputs`].
    level_cache: Vec<TrackLevelCache>,
    /// What the current `level_cache` was computed from.  `None` forces a
    /// recompute on the next frame.
    last_level_cache_inputs: Option<LevelCacheInputs>,
    /// The map x range most recently applied or superseded by a view request.
    /// The plot clears the key when the map viewport has no fixes.
    applied_map_x_range: Option<(u64, u64)>,
    /// Per-track snap error mipmaps and marker lists, rebuilt only when a
    /// track's series `Arc` changes (see [`snap_error::sync_snap_error_cache`]).
    snap_error_cache: FxHashMap<TrackRef, SnapErrorPlotCache>,
    /// The context metric lines, rebuilt when the app resolves new samples
    /// for them (see [`ContextPlotCaches::sync`]).
    context_caches: ContextPlotCaches,
    /// The x range in Unix seconds the plot drew on the last frame, which the
    /// app resolves the context lines over.
    last_visible_x_range: Option<RangeInclusive<f64>>,
    last_visible_y_range: Option<RangeInclusive<f64>>,
    /// The point the last view request pointed at, in the series' own unit.
    target: Option<SeriesValue>,
    viewport_transition: ViewportTransitionState,
    /// User-chosen component colors, keyed by channel name: one optional
    /// override per component, `None` = the derived hue. Edited through the
    /// chip's right-click menu. Persisted with the plot settings.
    pub channel_component_colors: FxHashMap<String, Vec<Option<Color32>>>,
    /// Whether the plot cursor was snapped close to a data point on the most
    /// recently rendered frame.
    ///
    /// Set by [`show_track_plot`] using a 2-D screen-space distance check
    /// against every enabled metric line.  The app layer forwards this to
    /// [`gt_ui_types::MapHighlight::plot_hover_snapped`] so the map overlay
    /// activates only when the cursor is genuinely near a plotted value, not
    /// just anywhere inside the plot area.
    pub plot_cursor_snapped: bool,
    /// Associated fix of the selected metric or track-associated hover.
    pub hovered_metric_fix: Option<FixRef>,
    /// Track of the hovered plot line or marker.
    ///
    /// The app skips the empty-space nearby-fix highlight while this is `Some`
    /// and [`Self::hovered_metric_fix`] is `None`.
    pub hovered_track: Option<TrackRef>,
    pub hovered_context_overlay: bool,
    /// The callouts the plot draws, and when each of them landed.
    callout_renderer: CalloutRenderer,
    /// The vertical extent of every range callout on the plot.
    callout_targets: CalloutTargets,
}

impl Default for PlotState {
    fn default() -> Self {
        Self {
            hovered_time: None,
            metric_vis: MetricVisibility::default(),
            show_grid: true,
            show_solar_flares: true,
            always_show_solar_flare_spans: false,
            line_width: DEFAULT_PLOT_LINE_WIDTH,
            sync_to_map: true,
            mark_masked_fix: true,
            mark_backward_time_steps: true,
            show_advanced_metrics: false,
            show_channels: false,
            channel_vis: ChannelVisibility::default(),
            analysis: AnalysisConfig::default(),
            file_legend_collapsed: false,
            file_legend_offset: LEGEND_DOCK_OFFSET,
            file_legend_size: egui::Vec2::ZERO,
            file_legend_rect: None,
            legend_hover_file: None,
            series_cache: Vec::new(),
            level_cache: Vec::new(),
            last_level_cache_inputs: None,
            applied_map_x_range: None,
            snap_error_cache: FxHashMap::default(),
            context_caches: ContextPlotCaches::default(),
            last_visible_x_range: None,
            last_visible_y_range: None,
            target: None,
            viewport_transition: ViewportTransitionState::default(),
            channel_component_colors: FxHashMap::default(),
            plot_cursor_snapped: false,
            hovered_metric_fix: None,
            hovered_track: None,
            hovered_context_overlay: false,
            callout_renderer: CalloutRenderer::default(),
            callout_targets: CalloutTargets::default(),
        }
    }
}

impl PlotState {
    /// Incorporate pre-built mipmap series for file `fi`.
    ///
    /// Replaces any existing series for that file index and invalidates the
    /// level cache so the next frame recomputes level selections.
    pub fn integrate_file(&mut self, fi: usize, prepared: crate::PreparedSeries) {
        self.series_cache.retain(|s| s.fi != fi);
        // Re-insert at a stable position: find where `fi` would sit among
        // existing file indices so the ordering stays consistent with
        // `loaded_files`.
        let insert_pos = self
            .series_cache
            .iter()
            .position(|s| s.fi > fi)
            .unwrap_or(self.series_cache.len());
        for (offset, series) in prepared.0.into_iter().enumerate() {
            self.series_cache
                .insert(insert_pos + offset, PlacedTrackSeries { fi, series });
        }
        self.invalidate_level_cache();
    }

    /// Rebuild series for all currently loaded files from scratch.
    ///
    /// Called after file deletion - runs on the UI thread since deletion is
    /// cheap (files already parsed, just re-indexing the surviving files).
    pub fn rebuild_all(&mut self, files: &[LoadedFile]) {
        self.series_cache = series::build_all_series(files, self.analysis);
        self.invalidate_level_cache();
    }

    pub fn clear_hover(&mut self) {
        self.hovered_time = None;
        self.hovered_metric_fix = None;
        self.hovered_track = None;
        self.hovered_context_overlay = false;
        self.plot_cursor_snapped = false;
    }

    /// Drop the point the last view request pointed at.
    ///
    /// The app calls this when the loaded tracks change identity, so the plot
    /// stops marking a point of a recording that is no longer loaded.
    pub fn clear_target(&mut self) {
        self.target = None;
    }

    /// Apply new analysis parameters (elevation mask), re-deriving only the
    /// mask-dependent series in place.  A no-op when `analysis` is unchanged, so
    /// it is cheap to call every frame while a settings control is open.
    pub fn set_analysis(&mut self, files: &[LoadedFile], analysis: AnalysisConfig) {
        if self.analysis == analysis {
            return;
        }
        self.analysis = analysis;
        for series in &mut self.series_cache {
            if let Some(track) = files
                .get(series.fi)
                .and_then(|file| file.tracks.get(series.series.ti))
            {
                series.series.apply_analysis(track, analysis);
            }
        }
        self.invalidate_level_cache();
    }

    pub fn take_viewport_settled(&mut self) -> bool {
        self.viewport_transition.take_settled()
    }

    pub fn is_viewport_transitioning(&self) -> bool {
        self.viewport_transition.is_active()
    }

    /// The x range in Unix seconds the plot drew on the last frame, which is
    /// the span the context lines are resolved over. [`None`] until the plot
    /// has drawn once.
    pub fn visible_x_range(&self) -> Option<RangeInclusive<f64>> {
        self.last_visible_x_range.clone()
    }

    /// The x range in Unix seconds the plot took from the map, which is the
    /// range of the fixes the map drew. [`None`] while the map has no range.
    pub fn applied_map_x_range(&self) -> Option<RangeInclusive<f64>> {
        self.applied_map_x_range
            .map(|(start, end)| f64::from_bits(start)..=f64::from_bits(end))
    }

    pub fn visible_y_range(&self) -> Option<RangeInclusive<f64>> {
        self.last_visible_y_range.clone()
    }

    /// The point the last view request pointed at, in the series' own unit.
    /// [`None`] when no request named a series to point at.
    pub fn target_value(&self) -> Option<SeriesValue> {
        self.target
    }

    /// The buttons that dismiss the callouts on the plot, as the last frame
    /// drew them.
    pub fn callout_dismiss_rects(&self) -> &[egui::Rect] {
        self.callout_renderer.dismiss_rects()
    }

    /// The badges of the callouts on the plot, as the last frame drew them.
    pub fn callout_badge_rects(&self) -> &[egui::Rect] {
        self.callout_renderer.badge_rects()
    }

    /// The area the file legend took on the plot, as the last frame drew it.
    pub fn file_legend_rect(&self) -> Option<egui::Rect> {
        self.file_legend_rect
    }

    pub fn is_track_visible(
        &self,
        files: &[LoadedFile],
        visibility: &TrackDataVisibility,
        filter: &GlobalFilter,
        track: TrackRef,
    ) -> bool {
        self.series_cache
            .iter()
            .find(|series| series.track_ref() == track)
            .is_some_and(|series| self::track_is_visible(visibility, filter, files, series))
    }

    /// The state of a built-in metric's series in the track.
    ///
    /// [`SeriesState::SeriesAbsent`] when the track has no metric of that
    /// kind, and [`SeriesState::NoSamples`] when the track has the metric
    /// and the metric has no samples.
    pub fn resolve_metric_state(&self, track: TrackRef, kind: MetricKind) -> SeriesState {
        let Some(series) = self.track_series(track) else {
            return SeriesState::SeriesAbsent;
        };
        if let Some(metric) = series.metrics.get(&kind) {
            return series_value::state_of_runs(metric.runs.iter().map(|run| &run.mipmap));
        }
        let fix_runs = series.fix_mipmaps_for(kind);
        if fix_runs.is_empty() {
            return SeriesState::SeriesAbsent;
        }
        series_value::state_of_runs(fix_runs.iter().map(|run| &run.mipmap))
    }

    /// The value of a built-in metric at a moment.
    ///
    /// [`None`] when the track has no metric of that kind, or when the metric
    /// has no samples. [`Self::resolve_metric_state`] tells the two apart.
    pub fn resolve_metric_value(
        &self,
        track: TrackRef,
        kind: MetricKind,
        moment: Timestamp,
    ) -> Option<SeriesValue> {
        let series = self.track_series(track)?;
        if let Some(metric) = series.metrics.get(&kind) {
            let runs: Vec<_> = metric.runs.iter().map(|run| &run.mipmap).collect();
            return series_value::value_at_runs(&runs, moment);
        }
        let fix_runs = series.fix_mipmaps_for(kind);
        if fix_runs.is_empty() {
            return None;
        }
        let runs: Vec<_> = fix_runs.iter().map(|run| &run.mipmap).collect();
        series_value::value_at_runs(&runs, moment)
    }

    /// The state of a channel's series in the track, or of one of the
    /// channel's components.
    ///
    /// [`SeriesState::SeriesAbsent`] when the track has no channel with the
    /// identifier, or when the channel has no component with the label, and
    /// [`SeriesState::NoSamples`] when the track has the series and the
    /// series has no samples.
    pub fn resolve_channel_state(
        &self,
        track: TrackRef,
        channel: &str,
        component: Option<&str>,
    ) -> SeriesState {
        let Some(series) = self.track_series(track) else {
            return SeriesState::SeriesAbsent;
        };
        let Some(channel) = series.channels.iter().find(|c| c.name == channel) else {
            return SeriesState::SeriesAbsent;
        };
        match component {
            Some(label) => {
                let Some(index) = channel
                    .component_labels
                    .iter()
                    .position(|component| component == label)
                else {
                    return SeriesState::SeriesAbsent;
                };
                let Some(component) = channel.components.get(index) else {
                    return SeriesState::SeriesAbsent;
                };
                series_value::state_of_runs(component.runs.iter())
            }
            None => series_value::state_of_channel(channel),
        }
    }

    /// The value of a channel of the loaded recordings at a moment, or the
    /// value of one of its components.
    ///
    /// [`None`] when the track has no channel with the identifier, or when
    /// the channel has no component with the label, or when the series has
    /// no samples. [`Self::resolve_channel_state`] tells the cases apart.
    pub fn resolve_channel_value(
        &self,
        track: TrackRef,
        channel: &str,
        component: Option<&str>,
        moment: Timestamp,
    ) -> Option<SeriesValue> {
        let series = self.track_series(track)?;
        let channel = series.channels.iter().find(|c| c.name == channel)?;
        match component {
            Some(label) => {
                let index = channel
                    .component_labels
                    .iter()
                    .position(|component| component == label)?;
                let component = channel.components.get(index)?;
                let runs: Vec<_> = component.runs.iter().collect();
                series_value::value_at_runs(&runs, moment)
            }
            None => series_value::channel_value_at(channel, moment),
        }
    }

    fn track_series(&self, track: TrackRef) -> Option<&series::TrackSeries> {
        self.series_cache
            .iter()
            .find(|series| series.track_ref() == track)
            .map(|series| &series.series)
    }

    fn invalidate_level_cache(&mut self) {
        self.last_level_cache_inputs = None;
        self.level_cache.clear();
    }
}

/// Render the track plot panel.
///
/// - `map_hover_time`: the timestamp of the TPV point currently hovered on
///   the map (if any).  The plot draws a vertical cursor line at this time so
///   the user can see the map-selected moment in context.
/// - `state.hovered_time` is written with the plot cursor's current time each
///   frame.  The caller should forward this to `MapHighlight::plot_hover_time`
///   before drawing the map so the renderer can cross-highlight the nearest
///   TPV arrow.
/// - Returns whether the plot applied the view request.
#[expect(
    clippy::too_many_arguments,
    reason = "plot rendering needs files, visibility/filter state, cross-highlight inputs, map-sync range, and mutable plot state"
)]
pub fn show_track_plot<'view>(
    ui: &mut egui::Ui,
    files: &[LoadedFile],
    // Per-file display names, resolved from the user's recording-name template
    // (see [`RecordingNames`]) so the legend, line names and hover labels all
    // read the same name the side panel shows.
    names: &RecordingNames,
    visibility: &TrackDataVisibility,
    filter: &GlobalFilter,
    // The callouts the session tools left for the panes. The plot draws the
    // ones that frame a value of a track's series.
    callouts: &CalloutStore,
    hover_scope: Option<HighlightScope>,
    map_hover_time: Option<Timestamp>,
    // Time span of the match hovered in the query results table, drawn as a
    // shaded band beneath the series so the match shows in metric context.
    match_hover_time_range: Option<(Timestamp, Timestamp)>,
    // When map→plot sync is enabled, this carries the Unix-second x range
    // of the fixes the map drew. The plot takes the range as its x bounds
    // whenever it changes.
    map_sync_x_range: Option<RangeInclusive<f64>>,
    // Snap error per track, resolved by the app from completed snap runs
    // (see `gt_ui_types::SnapErrorSeries`).
    snap_error: &SnapErrorSeries,
    // Interference per fix, resolved by the app from the archive
    // (see `gt_ui_types::JammingSeries`).
    jamming: &JammingSeries,
    // Geomagnetic index values per fix, resolved by the app from the archive
    // (see `gt_ui_types::GeomagneticSeries`).
    geomagnetic: &GeomagneticSeries,
    // TEC per fix, resolved by the app from the archive
    // (see `gt_ui_types::TecSeries`).
    tec: &TecSeries,
    // What the app resolved from the archives over the span the plot shows.
    archive: ArchiveOverlays<'_>,
    waiting_view: impl FnOnce() -> Option<&'view PlotViewRequest>,
    state: &mut PlotState,
) -> PlotFrameOutcome {
    if state.sync_to_map && map_sync_x_range.is_none() {
        state.applied_map_x_range = None;
    }
    // Computed once, shared by `visible_count`, the full-x-range loop and the
    // render loop.
    let visible: Vec<bool> = state
        .series_cache
        .iter()
        .map(|series| self::track_is_visible(visibility, filter, files, series))
        .collect();
    let visible_count = visible.iter().filter(|&&v| v).count();

    if visible_count == 0 {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Load a .gtd file to see track metrics")
                    .weak()
                    .italics(),
            );
        });
        state.viewport_transition.abort();
        state.clear_hover();
        return PlotFrameOutcome {
            request: PlotRequestOutcome::Unchanged,
            dismissed_callout: None,
        };
    }

    // Per-series count, for the line-name prefix.  Distinct from the
    // per-file count below, which gates the file legend overlay.
    let multi_track = visible_count > 1;
    let series_labels: Vec<Option<String>> = state
        .series_cache
        .iter()
        .map(|s| {
            multi_track.then(|| {
                let track_count = files.get(s.fi).map_or(1, |file| file.tracks.len());
                track_label(recording_name(names, s.fi), s.series.ti, track_count)
            })
        })
        .collect();
    let visible_files: Vec<usize> = visible_series(&state.series_cache, &visible)
        .map(|series| series.fi)
        .collect::<BTreeSet<usize>>()
        .into_iter()
        .collect();

    // A constellation with no data on the plot (e.g. NavIC or QZSS in a
    // GPS-only recording) never clutters the UI: the per-constellation chips
    // and lines are gated on the constellations present anywhere on the plot.
    let present = visible_series(&state.series_cache, &visible)
        .fold(ConstellationSet::empty(), |acc, series| {
            acc.union(series.series.present)
        });

    // Channels present anywhere on the plot, unioned like the constellations:
    // the Channels toggle and chips render only when a track the plot draws
    // carries channels.
    let channels = chips::loaded_channels(
        visible_series(&state.series_cache, &visible)
            .flat_map(|series| series.series.channels.iter()),
    );

    // Whether any visible track has a completed snap run: gates the snap
    // error chip (disabled with hover text until a run completes) and the
    // per-point hover hit-testing.
    let snap_error_available =
        snap_error::snap_error_available(&state.series_cache, &visible, snap_error);
    let jamming_available = jamming::jamming_available(&state.series_cache, &visible, jamming);
    let geomagnetic_available = geomagnetic::geomagnetic_availability(
        visible_series(&state.series_cache, &visible).map(|series| series.track_ref()),
        geomagnetic,
    );
    let tec_available = tec::tec_available(
        visible_series(&state.series_cache, &visible).map(|series| series.track_ref()),
        tec,
    );

    let time_window = FilterTimeWindow::from(filter);
    let samples = MetricKind::iter()
        .filter(|&kind| {
            visible_series(&state.series_cache, &visible)
                .any(|placed| placed.series.has_samples_in(kind, time_window))
        })
        .collect();
    let off_scale_clock_baseline = off_scale_clock_baseline(&state.series_cache, &visible);
    let chip_state = MetricChipState {
        available: MetricAvailability {
            samples,
            snap_error: snap_error_available,
            jamming: jamming_available,
            hp30: geomagnetic_available.hp30,
            kp: geomagnetic_available.kp,
            tec: tec_available,
        },
        off_scale_clock_baseline: off_scale_clock_baseline.as_deref(),
    };

    // Draw the per-metric filter row before the plot so it consumes vertical
    // space first.  `ui.available_height()` below then gives the remainder.
    let hovered_chip = chips::metric_filter_row(
        ui,
        &mut state.metric_vis,
        present,
        &channels,
        &mut state.channel_vis,
        &mut state.channel_component_colors,
        &mut state.show_grid,
        &mut state.line_width,
        &mut state.sync_to_map,
        &mut state.show_advanced_metrics,
        &mut state.show_channels,
        chip_state,
        FlareChipState {
            visible: &mut state.show_solar_flares,
            always_show_spans: &mut state.always_show_solar_flare_spans,
            available: !archive.solar_flares.is_empty(),
        },
    );

    let plot_area = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    let can_frame =
        ui.is_enabled() && ui.is_visible() && !ui.is_sizing_pass() && plot_area.is_positive();
    let available_width = ui.available_width();
    let sample_cap = levels::budget_cap(available_width, visible_count);

    // Read by the tick formatter, and by the band row after `Plot::show` returns, both of
    // which run after the x-axis spacer. See [`TimeAxisFrame`].
    let time_axis_labeling = Cell::new(TimeAxisLabeling::default());
    let axis_row_height = ui.text_style_height(&TextStyle::Body);

    let reset_extent = reset_extent(&state.series_cache, &visible, time_window);

    snap_error::sync_snap_error_cache(&mut state.snap_error_cache, snap_error);
    state.context_caches.sync(archive.context_lines);

    // Split borrows: extract immutable refs to the caches and metric visibility
    // before the closure so the borrow checker can see they are disjoint from
    // the mutable fields written after the closure (`hovered_time`, `level_cache`,
    // `last_level_cache_inputs`).
    let series_cache = &state.series_cache;
    let snap_error_cache = &state.snap_error_cache;
    let context_caches = &state.context_caches;
    let channel_component_colors = &state.channel_component_colors;
    let level_cache = &state.level_cache;
    let last_level_cache_inputs = state.last_level_cache_inputs;
    let metric_vis = &state.metric_vis;
    let channel_vis = &state.channel_vis;
    let show_channels = state.show_channels;
    let show_solar_flares = state.show_solar_flares;
    let flare_span_marking =
        if state.always_show_solar_flare_spans || hovered_chip == Some(HoveredChip::SolarFlare) {
            FlareSpanMarking::EveryFlareInView
        } else {
            FlareSpanMarking::OnlyTheHoveredFlare
        };
    let line_width = state.line_width;
    // Anomaly markers are drawn on the [`MetricKind::UtilAll`] line.
    let show_advanced = state.show_advanced_metrics;
    let show_anomalies =
        show_advanced && state.mark_masked_fix && state.metric_vis.field(MetricKind::UtilAll);
    // The backward time step marks follow the same Channels-section gate as the
    // chips and lines they annotate.
    let show_backward_time_step_marks = show_channels && state.mark_backward_time_steps;
    let effective_hover_scope = state
        .legend_hover_file
        .map(|fi| HighlightScope::File {
            file_index: FileIdx::new(fi),
        })
        .or(hover_scope);

    // The plot takes the map's range with its ends in order. A range whose
    // ends arrive swapped spans the times between them.
    let map_sync_x_range = map_sync_x_range.map(|range| {
        let (first, second) = (*range.start(), *range.end());
        first.min(second)..=first.max(second)
    });
    // Encode the incoming map sync range as bit patterns so we can compare
    // without float equality warnings.
    let map_x_key = map_sync_x_range
        .as_ref()
        .map(|range| (range.start().to_bits(), range.end().to_bits()));
    let need_map_sync = map_x_key.is_some_and(|k| state.applied_map_x_range != Some(k));
    let map_x_range = map_sync_x_range.filter(|_| need_map_sync);
    let had_previous_frame = state.last_visible_x_range.is_some();
    let now = ui.input(|input| input.time);
    let reduce_motion = ui.style().animation_time <= 0.0;
    let viewport_transition = &mut state.viewport_transition;
    let target_y_inputs = TargetYInputs {
        series_cache,
        visible: &visible,
        snap_error_cache,
        context_caches,
        metric_vis,
        available: chip_state.available,
        channel_vis,
        present,
        sections: SectionGates {
            show_advanced,
            show_channels,
        },
        time_window,
    };

    let mut new_hovered_time: Option<Timestamp> = None;
    let mut new_cursor_x_secs: Option<f64> = None;
    let mut new_level_cache_inputs: Option<LevelCacheInputs> = None;
    let mut new_level_cache: Option<Vec<TrackLevelCache>> = None;
    // The custom hover label to draw: the closest candidate offered by any
    // series of any recording inside the plot closure, turned into a tooltip
    // after it returns.
    let mut hovered_label = NearestHoverLabel::default();
    // The custom label and the cursor label never draw in the same frame:
    // egui_plot runs the plot closure before it formats the cursor label, and
    // this flag is raised at the end of that closure.
    let custom_hover_label_shown = Cell::new(false);

    // The marker at the point a view request pointed at. The plot keeps the
    // points it draws for as long as it lives, so the point is built before
    // the plot is.
    let target_point = state.target.map(|target| {
        egui_plot::PlotPoint::new(
            GpsTime::from_utc(target.time).as_secs_f64_with_subseconds(),
            target.value,
        )
    });
    let mut plot = egui_plot::Plot::new(TRACK_PLOT_ID_SALT)
        .height(ui.available_height())
        .show_grid(state.show_grid)
        .grid_color(
            ui.visuals()
                .text_color()
                .gamma_multiply(GRID_COLOR_STRENGTH),
        )
        .x_grid_spacer(|input| {
            let frame = TimeAxisFrame::new(&input, available_width);
            time_axis_labeling.set(frame.labeling);
            frame.marks
        })
        .custom_x_axes(vec![
            AxisHints::new_x()
                .formatter(|mark, _range| time_axis_labeling.get().tick_label(mark))
                // The axis draws every label at full strength. The formatter leaves a mark
                // finer than the label step unlabelled, and a labelled mark spans at least
                // `MIN_LABEL_SPACING_POINTS`, the top of this range.
                .label_spacing(0.0..=time_axis::MIN_LABEL_SPACING_POINTS)
                // `min_thickness` reserves the tick row and the band row under it before
                // either draws. The plot area then keeps its height across a pan.
                .min_thickness(2.0 * axis_row_height),
        ])
        .label_formatter(|pos| cursor_label(&custom_hover_label_shown, pos));

    // Set as the plot's fixed x bounds so the context lines, which span
    // whatever the plot shows, cannot feed their own extent back into the fit
    // and widen the view further every frame.
    if let Some(extent) = reset_extent {
        let range = self::padded_time_range(&extent);
        plot = plot.default_x_bounds(*range.start(), *range.end());
    }

    let pointer_on_badge = state.callout_renderer.pointer_on_badge(ui);
    plot = plot_without_navigation(plot, pointer_on_badge);

    // The vertical extent of a range callout is read from the series the plot
    // shows, before the plot draws them.
    let callout_scope = CalloutScope {
        pane: CalloutPane::Plot,
        callouts,
        files,
        visibility,
        filter,
    };
    state
        .callout_targets
        .update_range_envelopes(callout_scope, &target_y_inputs);

    let dark_mode = ui.visuals().dark_mode;
    // A context line belongs to no recording, so its stroke follows the chip
    // hover alone: full color while its own chip is hovered, dimmed while
    // another one is.
    let context_stroke = |kind: MetricKind| {
        let base = style::metric_line_color(kind, 0, dark_mode);
        let (color, highlighted) = match hovered_chip.as_ref() {
            Some(HoveredChip::Metric(hovered)) if *hovered == kind => (base, true),
            Some(_) => (base.gamma_multiply(0.2), false),
            None => (base, false),
        };
        LineStroke {
            color,
            style: LineStyle::Solid,
            width: line_width,
            highlighted,
        }
    };
    // On a light theme, a faint-grey canvas keeps the deepened light-variant
    // series lines separated from the background. Restored after this plot.
    let saved_extreme_bg = ui.visuals().extreme_bg_color;
    if !dark_mode {
        ui.visuals_mut().extreme_bg_color = gt_ui_theme::PLOT_CANVAS_LIGHT;
    }
    let plot_response = plot.show(ui, |plot_ui| {
        let bounds = plot_ui.plot_bounds();
        let auto_bounds = plot_ui.auto_bounds();
        let response = plot_ui.response();
        let user_navigated = self::plot_navigation_pending(response, plot_area, pointer_on_badge);
        let view =
            (can_frame && !response.ctx.will_discard() && response.interact_rect.is_positive())
                .then(waiting_view)
                .flatten();
        let superseded = view.is_some() && user_navigated;
        let view = view.filter(|_| !superseded && !response.is_pointer_button_down_on());
        let (transition_outcome, applied_x_range) = viewport_transition.step_frame(
            ViewportStepInputs {
                user_navigated,
                auto_bounds_y: auto_bounds.y,
                had_previous_frame,
                bounds_x: bounds.range_x(),
                bounds_y: bounds.range_y(),
                view: view.map(|request| (request.framed_x_range(), request.target_y_scope())),
                map_x_range,
                now,
                reduce_motion,
            },
            &target_y_inputs,
        );
        let transition_frame = transition_outcome.frame();
        let x_range = transition_frame.map_or_else(|| bounds.range_x(), |frame| frame.x.to_range());

        // Intersect the visible plot range with the active time filter.
        //
        // `eff_x_min`/`eff_x_max` may end up inverted when the active filter
        // and the visible viewport don't overlap.  `MipMap` normalizes that
        // into an empty-range query (see `SelectionRange::counted_span`).
        let plot_x = [*x_range.start(), *x_range.end()];
        let effective = time_window.intersection(x_range);
        let eff_x_min = *effective.start();
        let eff_x_max = *effective.end();
        let inputs = LevelCacheInputs {
            effective_x_min: eff_x_min,
            effective_x_max: eff_x_max,
            plot_x,
            time_window,
            available_width_bits: available_width.to_bits(),
            sample_cap,
        };
        let line_viewport = LineViewport {
            plot_x,
            x_min: eff_x_min,
            x_max: eff_x_max,
            time_window,
            width: available_width,
            cap: sample_cap,
        };

        // Hysteresis: skip recompute when the view has moved less than ~10 px
        // since the last cache fill.  Converting to data space:
        //   10 px × (`data_range` / `plot_width_px`) = 20 × `data_range` / single
        // (single ≈ 2 × `plot_width_px`, always ≥ 400).  The cache also depends
        // on the plot width and visible count (both feed the per-track targets),
        // so those are part of the validity check, not just the view bounds.
        let single = levels::single_target(available_width);
        let threshold = 20.0 * (eff_x_max - eff_x_min) / single as f64;
        let cache_valid = transition_frame.is_none()
            && last_level_cache_inputs.is_some_and(|last| {
                last.available_width_bits == inputs.available_width_bits
                    && last.sample_cap == inputs.sample_cap
                    && last.time_window == inputs.time_window
                    && level_cache.len() == series_cache.len()
                    && (inputs.effective_x_min - last.effective_x_min).abs() <= threshold
                    && (inputs.effective_x_max - last.effective_x_max).abs() <= threshold
                    && inputs
                        .plot_x
                        .iter()
                        .zip(last.plot_x)
                        .all(|(current, previous)| (current - previous).abs() <= threshold)
            });

        // Recompute if the view changed enough since the last frame.
        // Uses rayon to parallelise across series - each is independent.
        let resolved: std::borrow::Cow<[TrackLevelCache]> = if cache_valid {
            std::borrow::Cow::Borrowed(level_cache)
        } else {
            let fresh: Vec<TrackLevelCache> = series_cache
                .par_iter()
                .map(|placed| levels::compute_level_cache(&placed.series, line_viewport))
                .collect();
            new_level_cache_inputs = Some(inputs);
            std::borrow::Cow::Owned(fresh)
        };

        if let Some(frame) = transition_frame {
            plot_ui.set_plot_bounds_x(frame.x.to_range());
            if let Some(y) = frame.y {
                plot_ui.set_plot_bounds_y(y.to_range());
            }
        }

        // Pointer position for anomaly-marker hit-testing, sampled once.
        let anomaly_pointer = if show_anomalies {
            plot_ui.response().hover_pos()
        } else {
            None
        };
        // Unconditional: every per-fix line gates itself on its own metric's
        // chip, and reading the hover position is a field access.
        let series_pointer = plot_ui.response().hover_pos();

        // The hovered match's time band, before the series so the lines stay
        // on top. A `Span` fills the plot's full height on its own and
        // contributes nothing to the auto-bounds: the view never re-fits to
        // the band. A polygon sized to the current bounds would feed its own
        // size back into the next frame's bounds and make the plot oscillate.
        // A single-point match has no width. A cursor line marks it.
        if let Some((start, end)) = match_hover_time_range {
            let (x0, x1) = (
                gt_types::floored_unix_second(start) as f64,
                gt_types::floored_unix_second(end) as f64,
            );
            if x0 < x1 {
                // Unnamed: the span draws its name inside the band, and the
                // highlight needs no caption.
                plot_ui.span(Span::new("", x0..=x1).fill(gt_ui_theme::HIGHLIGHT_BLUE_BAND));
            } else {
                plot_ui.vline(
                    VLine::new("Hovered match", x0)
                        .color(gt_ui_theme::HIGHLIGHT_BLUE_SEEK)
                        .width(SEEK_LINE_WIDTH),
                );
            }
        }

        // Before the recordings' own lines, so a track's metrics stay on
        // top of the archive's context.
        context::add_context_lines(
            plot_ui,
            context_caches,
            ContextLineGates {
                metric_vis,
                available: chip_state.available,
            },
            context_stroke,
            line_viewport,
            series_pointer,
            &mut hovered_label,
        );

        // Full-height lines, drawn before the recordings' own so a track's
        // metrics stay on top of them.
        if show_solar_flares {
            flares::add_flare_markers(
                plot_ui,
                archive.solar_flares,
                FlareViewport {
                    x_min: eff_x_min,
                    x_max: eff_x_max,
                    span_marking: flare_span_marking,
                    dark_mode,
                },
                series_pointer,
                &mut hovered_label,
            );
        }

        debug_assert_eq!(visible.len(), series_cache.len());
        for (si, (vis, series)) in visible.iter().zip(series_cache.iter()).enumerate() {
            if !vis {
                continue;
            }
            // `resolved` has the same length as `series_cache` by construction.
            let Some(cache) = resolved.get(si) else {
                continue;
            };
            let Some(track) = files
                .get(series.fi)
                .and_then(|file| file.tracks.get(series.series.ti))
            else {
                continue;
            };
            let track_label = series_labels.get(si).and_then(Option::as_deref);
            lines::add_series_lines(
                plot_ui,
                series,
                track,
                track_label,
                cache,
                metric_vis,
                chip_state.available,
                channel_vis,
                channel_component_colors,
                present,
                &channels,
                hovered_chip.as_ref(),
                effective_hover_scope,
                SectionGates {
                    show_advanced,
                    show_channels,
                },
                line_width,
                dark_mode,
                snap_error_cache.get(&series.track_ref()),
                series_pointer,
                line_viewport,
                &mut hovered_label,
            );
            clock_offset::add_off_scale_clock_offsets(
                plot_ui,
                series.track_ref(),
                &series.series,
                track_label,
                ClockOffsetViewport {
                    x_min: eff_x_min,
                    x_max: eff_x_max,
                    metric_vis,
                    available: chip_state.available,
                    dark_mode,
                },
                series_pointer,
                &mut hovered_label,
            );
            backward_time_step::add_backward_time_steps(
                plot_ui,
                series.track_ref(),
                &series.series.channels,
                track_label,
                BackwardTimeStepViewport {
                    x_min: eff_x_min,
                    x_max: eff_x_max,
                    marks_shown: show_backward_time_step_marks,
                    channel_vis,
                    dark_mode,
                },
                series_pointer,
                &mut hovered_label,
            );
            if show_anomalies {
                utilization::add_util_anomalies(
                    plot_ui,
                    series.track_ref(),
                    &series.series,
                    track_label,
                    utilization::AnomalyViewport {
                        x_range: eff_x_min..=eff_x_max,
                        dark_mode,
                    },
                    anomaly_pointer,
                    &mut hovered_label,
                );
            }
        }

        draw_target_marker(plot_ui, target_point.as_ref());

        if let std::borrow::Cow::Owned(owned) = resolved {
            new_level_cache = Some(owned);
        }
        if let Some(t) = map_hover_time {
            let x = gt_types::floored_unix_second(t) as f64;
            plot_ui.vline(
                VLine::new("Map position", x)
                    .color(gt_ui_theme::HIGHLIGHT_BLUE_SEEK)
                    .width(SEEK_LINE_WIDTH),
            );
        }

        custom_hover_label_shown.set(hovered_label.has_candidate());
        new_cursor_x_secs = plot_ui.pointer_coordinate().map(|c| c.x);
        new_hovered_time = new_cursor_x_secs.and_then(timestamp_from_unix_secs);
        (view, applied_x_range, superseded, transition_outcome)
    });
    if !dark_mode {
        ui.visuals_mut().extreme_bg_color = saved_extreme_bg;
    }
    if let Some(unit) = time_axis_labeling.get().band_unit() {
        paint_time_axis_band_row(ui, &plot_response.transform, axis_row_height, unit);
    }

    // Persist the newly computed level cache (only when a recompute happened).
    if let Some(inputs) = new_level_cache_inputs {
        state.last_level_cache_inputs = Some(inputs);
    }
    if let Some(cache) = new_level_cache {
        state.level_cache = cache;
    }
    let (applied_view, applied_x_range, superseded, transition_outcome) = plot_response.inner;
    if applied_x_range {
        state.applied_map_x_range = map_x_key;
    }
    if transition_outcome.needs_repaint() {
        ui.ctx().request_repaint();
    }
    let actual_bounds = plot_response.transform.bounds();
    let actual_x = actual_bounds.range_x();
    let actual_y = actual_bounds.range_y();
    let request = if let Some(view) = applied_view {
        view.enable_series_and_mark_the_target(state);
        ui.ctx().request_repaint();
        PlotRequestOutcome::Framed
    } else if superseded {
        PlotRequestOutcome::Superseded
    } else {
        PlotRequestOutcome::Unchanged
    };
    state.last_visible_x_range = Some(actual_x);
    state.last_visible_y_range = Some(actual_y);
    apply_hover_state(
        state,
        files,
        plot_response.response.hovered(),
        hovered_label.selected_target(),
        new_cursor_x_secs,
        new_hovered_time,
    );

    hover::show_nearest_hover_label(ui, &plot_response.response, hovered_label);

    let legend = legend::show_file_legend_overlay(
        ui,
        names,
        &visible_files,
        plot_response.response.rect,
        state,
    );
    state.legend_hover_file = legend.hovered_file;
    state.file_legend_rect = legend.rect;

    let occupied_areas = legend.rect.as_slice();
    let dismissed_callout = draw_callouts(
        ui,
        &mut state.callout_renderer,
        &state.callout_targets,
        &CalloutPlacement {
            scope: callout_scope,
            transform: &plot_response.transform,
            frame: CalloutFrame {
                canvas_rect: *plot_response.transform.frame(),
                now,
                reduce_motion,
                view_moving: state.viewport_transition.is_active(),
                outside: OutsideTarget::Omitted,
            },
        },
        occupied_areas,
        &plot_response.response,
    );

    PlotFrameOutcome {
        request,
        dismissed_callout,
    }
}

fn plot_navigation_pending(
    response: &egui::Response,
    plot_area: egui::Rect,
    pointer_on_badge: bool,
) -> bool {
    if pointer_on_badge {
        return false;
    }
    if response.dragged_by(PointerButton::Primary)
        || response.dragged_by(PointerButton::Secondary)
        || response.drag_stopped_by(PointerButton::Secondary)
        || response.double_clicked()
    {
        return true;
    }
    // egui_plot allocates separate drag responses in the axis area around the plot.
    if response
        .ctx
        .dragged_id()
        .and_then(|id| response.ctx.read_response(id))
        .is_some_and(|dragged| {
            dragged.layer_id == response.layer_id
                && dragged.dragged_by(PointerButton::Primary)
                && plot_area.contains_rect(dragged.interact_rect)
                && !response.rect.intersect(dragged.interact_rect).is_positive()
        })
    {
        return true;
    }
    response.contains_pointer()
        && response.ctx.input(|input| {
            input.zoom_delta_2d() != egui::Vec2::splat(1.0)
                || input.smooth_scroll_delta() != egui::Vec2::ZERO
        })
}

/// The plot as it draws while the pointer rests on the badge of a callout.
fn plot_without_navigation<'a>(
    plot: egui_plot::Plot<'a>,
    pointer_on_badge: bool,
) -> egui_plot::Plot<'a> {
    if !pointer_on_badge {
        return plot;
    }
    plot.allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .show_crosshair(false)
}

/// The scope, the transform and the frame the plot draws the callouts of the
/// store in.
struct CalloutPlacement<'a> {
    /// The callouts the session tools left in the store, and the scope they
    /// are drawn in.
    scope: CalloutScope<'a>,
    /// The transform of the plot.
    transform: &'a PlotTransform,
    /// The state of the frame the callouts are drawn in.
    frame: CalloutFrame,
}

/// Draws the callouts of the store on the plot, and identifies the one whose
/// dismiss button the pointer clicked.
fn draw_callouts(
    ui: &egui::Ui,
    renderer: &mut CalloutRenderer,
    targets: &CalloutTargets,
    drawing: &CalloutPlacement<'_>,
    occupied: &[egui::Rect],
    response: &egui::Response,
) -> Option<CalloutId> {
    let drawings = gt_callout::renderer::draw_callouts(
        ui,
        renderer,
        drawing.scope,
        drawing.frame,
        occupied,
        |callout| targets.focus_target_of(callout, drawing.transform),
    );
    gt_callout::renderer::dismissed_callout(
        response,
        &drawings,
        ui.input(|input| input.pointer.interact_pos()),
    )
}

fn padded_time_range(extent: &RangeInclusive<f64>) -> RangeInclusive<f64> {
    let span = extent.end() - extent.start();
    let margin = (span * RESET_X_MARGIN_FRACTION).max(RESET_X_MARGIN_MIN_SECS);
    extent.start() - margin..=extent.end() + margin
}

/// Draws the band row under the plot's tick labels: a divider at each band edge in view, and
/// each band's label centred in the band's visible part.
///
/// The band row starts one row below the plot frame's bottom edge: egui_plot draws a
/// bottom-placed tick label from the top of the axis rect, which is that edge.
fn paint_time_axis_band_row(
    ui: &egui::Ui,
    transform: &PlotTransform,
    row_height: f32,
    unit: BandUnit,
) {
    let frame = *transform.frame();
    let row_top = frame.bottom() + row_height;
    let font_id = TextStyle::Body.resolve(ui.style());
    let text_color = ui.visuals().text_color();
    let painter = ui.painter();
    let band_row = TimeAxisBandRow::new(
        (transform.bounds().min()[0], transform.bounds().max()[0]),
        frame.width(),
        unit,
        |text| {
            painter
                .layout_no_wrap(text.to_owned(), font_id.clone(), text_color)
                .size()
                .x
        },
    );

    let divider_stroke = Stroke::new(
        BAND_DIVIDER_WIDTH,
        text_color.gamma_multiply(GRID_COLOR_STRENGTH),
    );
    for divider_secs in band_row.divider_positions_secs {
        painter.vline(
            transform.position_from_point_x(divider_secs),
            row_top..=(row_top + row_height),
            divider_stroke,
        );
    }
    for label in band_row.labels {
        painter.text(
            egui::pos2(transform.position_from_point_x(label.center_secs), row_top),
            Align2::CENTER_TOP,
            label.text,
            font_id.clone(),
            text_color,
        );
    }
}

/// Returns `true` when the track at `(fi, ti)` passes visibility and filter checks.
fn track_is_visible(
    visibility: &TrackDataVisibility,
    global_filter: &GlobalFilter,
    files: &[LoadedFile],
    series: &PlacedTrackSeries,
) -> bool {
    gt_ui_types::visibility::track_in_scope(
        files,
        visibility,
        &global_filter.with_time_bounds(None, None),
        series.track_ref(),
    )
    .is_some()
        && series.series.x_range.is_some_and(|(lo, hi)| {
            !FilterTimeWindow::from(global_filter)
                .intersection(lo..=hi)
                .is_empty()
        })
}

/// Given a set of visible tracks and a plot-hovered time (in seconds since
/// epoch), find the `(file_index, track_index, point_index)` of the closest
/// TPV point across all visible tracks.
///
/// Called by the app to set `MapHighlight::plot_hover_time` after the plot renders.
pub fn find_closest_tpv(
    files: &[LoadedFile],
    visibility: &TrackDataVisibility,
    filter: &GlobalFilter,
    target: Timestamp,
) -> Option<(FileIdx, TrackIdx, PointIdx)> {
    find_closest_tpv_matching(files, target, |track_ref| {
        gt_ui_types::visibility::track_in_scope(files, visibility, filter, track_ref)?;
        let track = track_ref.resolve(files)?;
        Some(move |point: PointIdx| {
            point.get(&track.points).is_some_and(|point| {
                gt_filter::point_passes_time_filter(point.tpv.time().utc(), filter)
            })
        })
    })
}

pub fn find_closest_tpv_matching<P>(
    files: &[LoadedFile],
    target: Timestamp,
    mut prepare_track: impl FnMut(TrackRef) -> Option<P>,
) -> Option<(FileIdx, TrackIdx, PointIdx)>
where
    P: FnMut(PointIdx) -> bool,
{
    let target_secs = gt_types::floored_unix_second(target) as f64;
    let mut best: Option<(FileIdx, TrackIdx, PointIdx, f64)> = None;
    for (fi, file) in files.iter().enumerate() {
        let fi = FileIdx::new(fi);
        for (ti, track) in file.tracks.iter().enumerate() {
            let ti = TrackIdx::new(ti);
            let Some(mut accepts_point) = prepare_track(TrackRef::new(fi, ti)) else {
                continue;
            };
            let global_best_distance = best.map(|(_, _, _, distance)| distance);
            if let Some((point, distance)) =
                ClosestTrackSearch::new(target_secs, global_best_distance)
                    .search_track(track, &mut accepts_point)
                && best.is_none_or(|(_, _, _, previous)| distance < previous)
            {
                best = Some((fi, ti, point, distance));
                if distance == 0.0 {
                    return Some((fi, ti, point));
                }
            }
        }
    }
    best.map(|(fi, ti, point, _)| (fi, ti, point))
}

pub fn find_tpvs_in_window_matching<P>(
    files: &[LoadedFile],
    target: Timestamp,
    radius: SignedDuration,
    mut prepare_track: impl FnMut(TrackRef) -> Option<P>,
    out: &mut Vec<FixRef>,
) where
    P: FnMut(PointIdx) -> bool,
{
    out.clear();
    if radius.is_negative() {
        return;
    }
    let window = TimeRange::new(
        target.checked_sub(radius).unwrap_or(Timestamp::MIN),
        target.checked_add(radius).unwrap_or(Timestamp::MAX),
    );
    for (fi, file) in files.iter().enumerate() {
        let fi = FileIdx::new(fi);
        for (ti, track) in file.tracks.iter().enumerate() {
            let ti = TrackIdx::new(ti);
            let track_ref = TrackRef::new(fi, ti);
            let Some(mut accepts_point) = prepare_track(track_ref) else {
                continue;
            };
            collect_track_fixes_in_window(track, track_ref, window, &mut accepts_point, out);
        }
    }
}

fn collect_track_fixes_in_window(
    track: &LoadedTrack,
    track_ref: TrackRef,
    window: TimeRange,
    accepts_point: &mut impl FnMut(PointIdx) -> bool,
    out: &mut Vec<FixRef>,
) {
    let chunks = track.lod.full_point_chunks();
    if chunks.is_empty() {
        collect_range_fixes_in_window(
            &track.points,
            track_ref,
            0..track.points.len(),
            window,
            false,
            accepts_point,
            out,
        );
        return;
    }
    for chunk in chunks {
        let chunk_time = chunk.extent().time();
        if chunk_time.intersection(window).is_none() {
            continue;
        }
        let fully_inside = window.start <= chunk_time.start && chunk_time.end <= window.end;
        collect_range_fixes_in_window(
            &track.points,
            track_ref,
            chunk.slots(),
            window,
            fully_inside,
            accepts_point,
            out,
        );
    }
}

fn collect_range_fixes_in_window(
    points: &[NavPoint],
    track_ref: TrackRef,
    range: Range<usize>,
    window: TimeRange,
    skip_time_check: bool,
    accepts_point: &mut impl FnMut(PointIdx) -> bool,
    out: &mut Vec<FixRef>,
) {
    let Some(slice) = points.get(range.clone()) else {
        return;
    };
    for (offset, point) in slice.iter().enumerate() {
        if !skip_time_check && !window.contains(point.tpv.time().utc()) {
            continue;
        }
        let point_idx = PointIdx::new(range.start + offset);
        if accepts_point(point_idx) {
            out.push(FixRef::new(track_ref, point_idx));
        }
    }
}

fn timestamp_from_unix_secs(secs: f64) -> Option<Timestamp> {
    if !secs.is_finite() {
        return None;
    }
    let whole_secs = secs.floor();
    let nanos = ((secs - whole_secs) * NANOS_PER_SEC).round() as i64;
    Timestamp::from_second(whole_secs as i64)
        .ok()?
        .checked_add(SignedDuration::from_nanos(nanos))
        .ok()
}

fn apply_hover_state(
    state: &mut PlotState,
    files: &[LoadedFile],
    hovered: bool,
    target: HoveredPlotTarget,
    cursor_x_secs: Option<f64>,
    fallback_time: Option<Timestamp>,
) {
    if !hovered {
        state.clear_hover();
        return;
    }
    match target {
        HoveredPlotTarget::ContextOverlay => {
            state.hovered_track = None;
            state.hovered_metric_fix = None;
            state.hovered_context_overlay = true;
            state.hovered_time = fallback_time;
            state.plot_cursor_snapped = false;
        }
        HoveredPlotTarget::Empty => {
            state.hovered_track = None;
            state.hovered_metric_fix = None;
            state.hovered_context_overlay = false;
            state.hovered_time = fallback_time;
            state.plot_cursor_snapped = false;
        }
        HoveredPlotTarget::Track(track_hover) => {
            state.hovered_context_overlay = false;
            let resolved = resolve_track_hover(files, track_hover, cursor_x_secs);
            state.hovered_track = Some(resolved.track);
            match resolved.fix {
                Some((fix, time)) => {
                    state.hovered_metric_fix = Some(fix);
                    state.hovered_time = Some(time);
                    state.plot_cursor_snapped = true;
                }
                None => {
                    state.hovered_metric_fix = None;
                    state.hovered_time = fallback_time;
                    state.plot_cursor_snapped = false;
                }
            }
        }
    }
}

struct ResolvedTrackHover {
    track: TrackRef,
    fix: Option<(FixRef, Timestamp)>,
}

fn resolve_track_hover(
    files: &[LoadedFile],
    hover: PlotTrackHover,
    cursor_x_secs: Option<f64>,
) -> ResolvedTrackHover {
    match hover {
        PlotTrackHover::ExactMetric(selection) => ResolvedTrackHover {
            track: selection.fix.track,
            fix: Some((selection.fix, selection.time)),
        },
        PlotTrackHover::Fix(fix) => {
            let Some(cursor_x) = cursor_x_secs else {
                return ResolvedTrackHover {
                    track: fix.track,
                    fix: None,
                };
            };
            let exact = fix
                .track
                .resolve(files)
                .and_then(|track| fix.point.get(&track.points))
                .map(|point| point.tpv.time())
                .filter(|time| {
                    (time.as_secs_f64_with_subseconds() - cursor_x).abs()
                        <= MAX_FIX_TIME_DISTANCE_SECS
                })
                .map(|time| (fix, time.utc()));
            ResolvedTrackHover {
                track: fix.track,
                fix: exact,
            }
        }
        PlotTrackHover::Track(track) => ResolvedTrackHover {
            track,
            fix: cursor_x_secs
                .and_then(|cursor_x| closest_fix_in_track_within(files, track, cursor_x)),
        },
    }
}

fn closest_fix_in_track_within(
    files: &[LoadedFile],
    track_ref: TrackRef,
    cursor_x_secs: f64,
) -> Option<(FixRef, Timestamp)> {
    let track = track_ref.resolve(files)?;
    let (point_idx, distance) =
        ClosestTrackSearch::new_subsecond(cursor_x_secs).search_track(track, &mut |_| true)?;
    if distance > MAX_FIX_TIME_DISTANCE_SECS {
        return None;
    }
    let time = point_idx.get(&track.points)?.tpv.time().utc();
    Some((FixRef::new(track_ref, point_idx), time))
}

struct ClosestTrackSearch {
    target_secs: f64,
    global_best_distance: Option<f64>,
    best_in_track: Option<(PointIdx, f64)>,
    subsecond: bool,
}

impl ClosestTrackSearch {
    fn new(target_secs: f64, global_best_distance: Option<f64>) -> Self {
        Self {
            target_secs,
            global_best_distance,
            best_in_track: None,
            subsecond: false,
        }
    }

    fn new_subsecond(target_secs: f64) -> Self {
        Self {
            target_secs,
            global_best_distance: None,
            best_in_track: None,
            subsecond: true,
        }
    }

    fn search_track(
        mut self,
        track: &LoadedTrack,
        accepts_point: &mut impl FnMut(PointIdx) -> bool,
    ) -> Option<(PointIdx, f64)> {
        let chunks = track.lod.full_point_chunks();
        if chunks.is_empty() {
            self.scan_range(&track.points, 0..track.points.len(), accepts_point);
            return self.best_in_track;
        }
        let mut seed: Option<(usize, f64)> = None;
        for (idx, chunk) in chunks.iter().enumerate() {
            let min_distance = chunk_min_time_distance(chunk, self.target_secs, self.subsecond);
            if self
                .global_best_distance
                .is_some_and(|best| min_distance >= best)
            {
                continue;
            }
            if seed.is_none_or(|(_, best_min)| min_distance < best_min) {
                seed = Some((idx, min_distance));
                if min_distance == 0.0 {
                    break;
                }
            }
        }
        let (seed_idx, seed_min_distance) = seed?;
        if let Some(seed_chunk) = chunks.get(seed_idx) {
            self.scan_range(&track.points, seed_chunk.slots(), accepts_point);
        }
        if seed_min_distance == 0.0
            && self
                .best_in_track
                .is_some_and(|(_, distance)| distance == 0.0)
        {
            return self.best_in_track;
        }
        let mut candidates: Vec<(f64, usize)> = Vec::new();
        for (idx, chunk) in chunks.iter().enumerate() {
            if idx == seed_idx {
                continue;
            }
            let min_distance = chunk_min_time_distance(chunk, self.target_secs, self.subsecond);
            if self.chunk_can_improve(min_distance, chunk.slots().start) {
                candidates.push((min_distance, idx));
            }
        }
        candidates.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        for (min_distance, idx) in candidates {
            let Some(chunk) = chunks.get(idx) else {
                continue;
            };
            if !self.chunk_can_improve(min_distance, chunk.slots().start) {
                break;
            }
            self.scan_range(&track.points, chunk.slots(), accepts_point);
        }
        self.best_in_track
    }

    fn scan_range(
        &mut self,
        points: &[NavPoint],
        range: Range<usize>,
        accepts_point: &mut impl FnMut(PointIdx) -> bool,
    ) {
        let Some(slice) = points.get(range.clone()) else {
            return;
        };
        for (offset, point) in slice.iter().enumerate() {
            let index = PointIdx::new(range.start + offset);
            if !accepts_point(index) {
                continue;
            }
            let point_secs = if self.subsecond {
                point.tpv.time().as_secs_f64_with_subseconds()
            } else {
                point.tpv.time().as_secs_f64()
            };
            let distance = (point_secs - self.target_secs).abs();
            let improves = match self.best_in_track {
                None => true,
                Some((best_point, best_distance)) => match distance.total_cmp(&best_distance) {
                    Ordering::Less => true,
                    Ordering::Equal => index < best_point,
                    Ordering::Greater => false,
                },
            };
            if improves {
                self.best_in_track = Some((index, distance));
                if distance == 0.0 {
                    break;
                }
            }
        }
    }

    fn chunk_can_improve(&self, min_distance: f64, chunk_start: usize) -> bool {
        if self
            .global_best_distance
            .is_some_and(|best| min_distance >= best)
        {
            return false;
        }
        match self.best_in_track {
            None => true,
            Some((best_point, best_distance)) => match min_distance.total_cmp(&best_distance) {
                Ordering::Less => true,
                Ordering::Equal => chunk_start < best_point.as_usize(),
                Ordering::Greater => false,
            },
        }
    }
}

fn chunk_min_time_distance(chunk: &LodChunk, target_secs: f64, subsecond: bool) -> f64 {
    let range = chunk.extent().time();
    let start_secs = gt_types::floored_unix_second(range.start) as f64;
    let end_secs =
        gt_types::floored_unix_second(range.end) as f64 + if subsecond { 1.0 } else { 0.0 };
    if target_secs < start_secs {
        start_secs - target_secs
    } else if target_secs > end_secs {
        target_secs - end_secs
    } else {
        0.0
    }
}

/// Draw the marker at the point a view request points at.
fn draw_target_marker<'a>(
    plot_ui: &mut egui_plot::PlotUi<'a>,
    point: Option<&'a egui_plot::PlotPoint>,
) {
    let Some(point) = point else {
        return;
    };
    plot_ui.points(
        egui_plot::Points::new(
            "Target",
            egui_plot::PlotPoints::Borrowed(std::slice::from_ref(point)),
        )
        .color(gt_ui_theme::HIGHLIGHT_BLUE)
        .radius(TARGET_MARKER_RADIUS_PX)
        .allow_hover(false),
    );
}

/// Grid base-color intensity, as a multiplier on the theme text color.
/// egui_plot fixes the grid stroke width at 1.0, so brightness is the only way
/// to keep the grid from dominating the thinner data lines.
const GRID_COLOR_STRENGTH: f32 = 0.5;
/// Default stroke width of the metric and channel plot lines.  Slightly below
/// egui_plot's 1.0 default: many lines are enabled by default, and a thinner
/// stroke keeps overlapping lines readable.
pub const DEFAULT_PLOT_LINE_WIDTH: f32 = 0.75;
/// Allowed plot line width, shared by the display-settings slider and the
/// clamp applied to persisted settings on load.
pub const PLOT_LINE_WIDTH_RANGE: RangeInclusive<f32> = 0.5..=5.0;
/// Stroke width of the vertical seek lines (hovered match, map position). Above
/// the data lines so the marker stays findable across a crowded plot.
const SEEK_LINE_WIDTH: f32 = 1.5;

/// The radius of the marker at the point a view request points at.
const TARGET_MARKER_RADIUS_PX: f32 = 4.0;

/// Stroke width of a band-row divider. egui_plot fixes its grid stroke at 1.0,
/// and a divider continues the grid line above it.
const BAND_DIVIDER_WIDTH: f32 = 1.0;

/// The salt [`show_track_plot`] passes to its plot. `egui_plot` derives the
/// plot's memory id from it, which is how a test reads the transform of the
/// frame the plot last drew.
pub const TRACK_PLOT_ID_SALT: &str = "track_plot";

const MAX_FIX_TIME_DISTANCE_SECS: f64 = 1.0;
const NANOS_PER_SEC: f64 = 1_000_000_000.0;

/// Padding either side of the data when the view resets to fit it, as a
/// fraction of the data's own span.
const RESET_X_MARGIN_FRACTION: f64 = 0.05;
/// Floor on that padding, so a recording of a single instant still resets to
/// a view with width.
const RESET_X_MARGIN_MIN_SECS: f64 = 1.0;

/// Fallback label for a file index with no loaded recording behind it, so a
/// stale index still shows something readable.
const UNKNOWN_RECORDING: &str = "Unknown file";

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use egui_plot::PlotPoint;
    use gt_test_utils::FileParts;
    use gt_test_utils::fixtures::FixKind;
    use gt_types::{Latitude, Longitude};
    use jiff::{SignedDuration, Timestamp};

    use super::{AnalysisConfig, FileIdx, FixRef, LoadedFile, PointIdx, TrackIdx, TrackRef};

    /// For the tests that are not about suppression, so they need no `Cell`
    /// of their own.
    fn cursor_label_alone(pos: &egui_plot::HoverPosition<'_>) -> Option<String> {
        super::cursor_label(&Cell::new(false), pos)
    }

    #[test]
    fn a_single_track_recording_is_labelled_by_name_alone() {
        assert_eq!(super::track_label("Morning ride", 0, 1), "Morning ride");
    }

    #[test]
    fn a_split_recording_numbers_its_tracks() {
        assert_eq!(super::track_label("Morning ride", 1, 3), "Morning ride T2");
    }

    #[test]
    fn a_snapped_point_is_captioned_by_its_line() {
        let pos = egui_plot::HoverPosition::NearDataPoint {
            plot_name: "Morning ride: Satellites seen",
            position: PlotPoint::new(T, 12.0),
            index: 0,
        };
        assert_eq!(
            cursor_label_alone(&pos).as_deref(),
            Some("Morning ride: Satellites seen\n12:00:00\n12.00")
        );
    }

    #[test]
    fn an_unsnapped_cursor_leaves_out_the_name_line() {
        let pos = egui_plot::HoverPosition::Elsewhere {
            position: PlotPoint::new(T, 12.0),
        };
        assert_eq!(
            cursor_label_alone(&pos).as_deref(),
            Some("12:00:00\n12.00"),
            "an empty name must not leave a blank first line"
        );
    }

    /// A custom hover label and the cursor label would both sit at the
    /// cursor, so the cursor label stays away while a custom one draws.
    #[test]
    fn the_cursor_label_yields_to_a_custom_hover_label() {
        let pos = egui_plot::HoverPosition::Elsewhere {
            position: PlotPoint::new(T, 12.0),
        };
        assert_eq!(super::cursor_label(&Cell::new(true), &pos), None);
    }

    /// One recording per entry, its host clock that far past its receiver's
    /// own on every fix.
    fn series_of_recordings_with_host_clocks(
        host_ahead: &[SignedDuration],
    ) -> Vec<crate::series::PlacedTrackSeries> {
        let start = Timestamp::from_second(T as i64).unwrap_or(Timestamp::UNIX_EPOCH);
        let files: Vec<LoadedFile> = host_ahead
            .iter()
            .map(|&ahead| {
                let points =
                    gt_test_utils::fixtures::nav_points_with_a_host_clock_from(start, 8, 1, ahead);
                gt_test_utils::loaded_file_with_tracks(vec![
                    gt_test_utils::loaded_track_with_points(points),
                ])
            })
            .collect();
        crate::series::build_all_series(&files, AnalysisConfig::default())
    }

    #[rstest::rstest]
    #[case::every_baseline_on_the_axis(&[ON_SCALE_HOURS], &[true], None)]
    #[case::one_baseline_off_it(&[-48], &[true], Some("+48h"))]
    #[case::the_baseline_furthest_from_zero(&[-48, 72], &[true, true], Some("\u{2212}72h"))]
    #[case::a_hidden_track_is_left_out(&[ON_SCALE_HOURS, -48], &[true, false], None)]
    fn the_chip_row_reads_the_off_scale_baseline_of_the_visible_tracks(
        #[case] host_ahead_hours: &[i64],
        #[case] visible: &[bool],
        #[case] expected: Option<&str>,
    ) {
        let host_ahead: Vec<SignedDuration> = host_ahead_hours
            .iter()
            .map(|&hours| SignedDuration::from_hours(hours))
            .collect();
        let series = series_of_recordings_with_host_clocks(&host_ahead);

        let baseline = super::off_scale_clock_baseline(&series, visible);

        assert_eq!(baseline.as_deref(), expected);
    }

    #[test]
    fn find_closest_tpv_matching_floors_pre_epoch_subsecond_target() {
        let start = Timestamp::from_second(-1).expect("valid timestamp");
        let points = gt_test_utils::fixtures::nav_points_from(start, 2, 1);
        let files = [gt_test_utils::loaded_file_with_tracks(vec![
            gt_test_utils::loaded_track_with_points(points),
        ])];
        let target = Timestamp::from_millisecond(-500).expect("valid timestamp");

        let closest = super::find_closest_tpv_matching(&files, target, |_| Some(|_| true));

        assert_eq!(
            closest,
            Some((FileIdx::new(0), TrackIdx::new(0), PointIdx::new(0)))
        );
    }

    #[test]
    fn find_closest_tpv_matching_prefers_lower_point_index_across_chunk_boundary_tie() {
        let start = Timestamp::from_second(T as i64).expect("valid timestamp");
        let points = gt_test_utils::fixtures::nav_points_from(start, 320, 1);
        let file = gt_test_utils::build_file("chunked.gtd", &points, FileParts::default());
        assert!(file.tracks[0].lod.full_point_chunks().len() >= 3);
        let boundary = file.tracks[0].lod.full_point_chunks()[1].slots().start;
        // Target sits inside chunk 1 at `boundary + 1`. Rejecting `boundary`,
        // `boundary + 1`, and `boundary + 2` leaves `boundary - 1` (chunk 0)
        // and `boundary + 3` (chunk 1) both 2 seconds away. Chunk 1 is searched
        // first as the seed chunk, and chunk 0 still wins at the lower index.
        let target = start + SignedDuration::from_secs((boundary + 1) as i64);
        let files = [file];

        let closest = super::find_closest_tpv_matching(&files, target, |_| {
            Some(move |point: PointIdx| {
                let idx = point.as_usize();
                idx != boundary && idx != boundary + 1 && idx != boundary + 2
            })
        });

        assert_eq!(
            closest,
            Some((
                FileIdx::new(0),
                TrackIdx::new(0),
                PointIdx::new(boundary - 1)
            ))
        );
    }

    #[test]
    fn find_closest_tpv_matching_handles_backward_time_steps_and_track_ties() {
        let start = Timestamp::from_second(T as i64).expect("valid timestamp");
        let mut points =
            gt_test_utils::fixtures::nav_points_from(start + SignedDuration::from_secs(50), 160, 1);
        points.extend(gt_test_utils::fixtures::nav_points_from(start, 160, 1));
        let non_monotonic =
            gt_test_utils::build_file("backward.gtd", &points, FileParts::default());
        assert_eq!(non_monotonic.tracks.len(), 1);
        assert!(non_monotonic.tracks[0].lod.full_point_chunks().len() >= 3);
        let target = start + SignedDuration::from_secs(10);

        let second_file = gt_test_utils::build_file(
            "later.gtd",
            &gt_test_utils::fixtures::nav_points_from(start, 160, 1),
            FileParts::default(),
        );
        let files = [non_monotonic, second_file];

        let closest = super::find_closest_tpv_matching(&files, target, |_| Some(|_| true));
        assert_eq!(
            closest,
            Some((FileIdx::new(0), TrackIdx::new(0), PointIdx::new(170)))
        );

        let rejected = super::find_closest_tpv_matching(&files, target, |_| Some(|_| false));
        assert_eq!(rejected, None);
    }

    #[test]
    fn find_tpvs_in_window_matching_uses_inclusive_subsecond_bounds_across_tracks() {
        let start = Timestamp::from_second(T as i64).expect("valid timestamp");
        let offsets_ms = [0, 499, 500, 1_500, 2_500, 2_501];
        let points_at = |offsets: &[i64]| {
            offsets
                .iter()
                .map(|&ms| {
                    gt_test_utils::fixtures::nav_point(
                        start + SignedDuration::from_millis(ms),
                        Latitude::new(55.0),
                        Longitude::new(12.0),
                        FixKind::Measured,
                    )
                })
                .collect::<Vec<_>>()
        };
        let files = [
            gt_test_utils::loaded_file_with_tracks(vec![gt_test_utils::loaded_track_with_points(
                points_at(&offsets_ms),
            )]),
            gt_test_utils::loaded_file_with_tracks(vec![gt_test_utils::loaded_track_with_points(
                points_at(&[500, 1_500, 2_500]),
            )]),
        ];
        let target = start + SignedDuration::from_millis(1_500);
        let mut out = vec![FixRef::new(
            TrackRef::new(FileIdx::new(9), TrackIdx::new(9)),
            PointIdx::new(9),
        )];

        super::find_tpvs_in_window_matching(
            &files,
            target,
            SignedDuration::from_secs(1),
            |track_ref| {
                Some(move |point: PointIdx| {
                    !(track_ref == TrackRef::new(FileIdx::new(0), TrackIdx::new(0))
                        && point == PointIdx::new(3))
                })
            },
            &mut out,
        );

        let track0 = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));
        let track1 = TrackRef::new(FileIdx::new(1), TrackIdx::new(0));
        assert_eq!(
            out,
            vec![
                FixRef::new(track0, PointIdx::new(2)),
                FixRef::new(track0, PointIdx::new(4)),
                FixRef::new(track1, PointIdx::new(0)),
                FixRef::new(track1, PointIdx::new(1)),
                FixRef::new(track1, PointIdx::new(2)),
            ]
        );

        super::find_tpvs_in_window_matching(
            &files,
            target,
            SignedDuration::from_secs(-1),
            |_| Some(|_| true),
            &mut out,
        );
        assert!(out.is_empty());
    }

    #[test]
    fn find_tpvs_in_window_matching_handles_chunks_and_backward_time_steps() {
        let start = Timestamp::from_second(T as i64).expect("valid timestamp");
        let mut points = gt_test_utils::fixtures::nav_points_from(
            start + SignedDuration::from_secs(100),
            160,
            1,
        );
        points.extend(gt_test_utils::fixtures::nav_points_from(start, 160, 1));
        let file = gt_test_utils::build_file("backward.gtd", &points, FileParts::default());
        assert!(file.tracks[0].lod.full_point_chunks().len() >= 3);
        let files = [file];
        let track0 = TrackRef::new(FileIdx::new(0), TrackIdx::new(0));
        let mut out = Vec::new();

        super::find_tpvs_in_window_matching(
            &files,
            start + SignedDuration::from_secs(10),
            SignedDuration::from_secs(1),
            |_| Some(|_| true),
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                FixRef::new(track0, PointIdx::new(169)),
                FixRef::new(track0, PointIdx::new(170)),
                FixRef::new(track0, PointIdx::new(171)),
            ]
        );

        // A window spanning an entire chunk exercises the `skip_time_check` fast path.
        let chunk = &files[0].tracks[0].lod.full_point_chunks()[0];
        let chunk_start = chunk.extent().time().start;
        let chunk_end = chunk.extent().time().end;
        super::find_tpvs_in_window_matching(
            &files,
            chunk_start + chunk_end.duration_since(chunk_start) / 2,
            SignedDuration::from_secs(100),
            |_| Some(|_| true),
            &mut out,
        );
        assert!(out.contains(&FixRef::new(track0, PointIdx::new(0))));
        assert!(out.contains(&FixRef::new(track0, PointIdx::new(chunk.slots().end - 1))));
    }

    #[test]
    fn find_tpvs_in_window_matching_clamps_extreme_timestamps() {
        let points = vec![gt_test_utils::fixtures::nav_point(
            Timestamp::MIN,
            Latitude::new(55.0),
            Longitude::new(12.0),
            FixKind::Measured,
        )];
        let files = [gt_test_utils::loaded_file_with_tracks(vec![
            gt_test_utils::loaded_track_with_points(points),
        ])];
        let mut out = Vec::new();
        super::find_tpvs_in_window_matching(
            &files,
            Timestamp::MIN,
            SignedDuration::from_secs(1),
            |_| Some(|_| true),
            &mut out,
        );
        assert_eq!(
            out,
            vec![FixRef::new(
                TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                PointIdx::new(0)
            )]
        );
    }

    #[rstest::rstest]
    #[case::positive_subsecond(1_705_320_005.25, Timestamp::from_millisecond(1_705_320_005_250).ok())]
    #[case::pre_epoch_subsecond(-0.25, Timestamp::from_millisecond(-250).ok())]
    #[case::carry_to_next_second(0.999_999_999_9, Timestamp::from_second(1).ok())]
    #[case::non_finite(f64::NAN, None)]
    #[case::out_of_range(1e20, None)]
    fn timestamp_from_unix_secs_preserves_subseconds_and_rejects_invalid_values(
        #[case] input: f64,
        #[case] expected: Option<Timestamp>,
    ) {
        assert_eq!(super::timestamp_from_unix_secs(input), expected);
    }

    /// 2024-01-15 12:00:00 UTC.
    const T: f64 = 1_705_320_000.0;

    /// A day is the widest offset the shared y-axis shows. This baseline still
    /// draws on the line.
    const ON_SCALE_HOURS: i64 = 20;
}
