use std::mem;
use std::ops::RangeInclusive;

use egui_plot::PlotPoint;
use gt_egui_mipmap::{KeyBounds, KeyedMipMap, MipMap, SelectionRange};
use gt_types::satellites::ConstellationSet;
use gt_types::{MetricKind, TrackRef};
use jiff::Timestamp;
use rustc_hash::FxHashMap;
use strum::IntoEnumIterator as _;

use super::FilterTimeWindow;
use super::chips::{self, ChannelVisibility, MetricAvailability, MetricVisibility, SectionGates};
use super::context::ContextPlotCaches;
use super::snap_error::SnapErrorPlotCache;
use crate::series::PlacedTrackSeries;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct AxisBounds {
    pub(super) min: f64,
    pub(super) max: f64,
}

impl AxisBounds {
    pub(super) fn from_range(range: &RangeInclusive<f64>) -> Option<Self> {
        let min = *range.start();
        let max = *range.end();
        (min.is_finite() && max.is_finite() && min <= max).then_some(Self { min, max })
    }

    pub(super) fn to_range(self) -> RangeInclusive<f64> {
        self.min..=self.max
    }

    pub(super) fn center(self) -> f64 {
        0.5 * (self.min + self.max)
    }

    pub(super) fn span(self) -> f64 {
        (self.max - self.min).max(0.0)
    }

    pub(super) fn approx_eq(self, other: Self) -> bool {
        let scale = self.span().max(other.span()).max(1.0);
        let tolerance = BOUNDS_EPSILON * scale;
        (self.min - other.min).abs() <= tolerance && (self.max - other.max).abs() <= tolerance
    }

    fn interpolate_to(
        self,
        target: Self,
        SpanInterpolation {
            eased,
            arc_ln_boost,
        }: SpanInterpolation,
    ) -> Self {
        if eased <= 0.0 {
            return self;
        }
        let s0 = self.span().max(MIN_AXIS_SPAN);
        let s1 = target.span().max(MIN_AXIS_SPAN);
        let center = self.center() + (target.center() - self.center()) * eased;
        let bump = 4.0 * eased * (1.0 - eased);
        let ln_span = s0.ln() + (s1.ln() - s0.ln()) * eased + arc_ln_boost * bump;
        let half_span = 0.5 * ln_span.exp();
        Self {
            min: center - half_span,
            max: center + half_span,
        }
    }

    fn padded(self) -> Self {
        let span = self.span();
        let margin = if span > 0.0 {
            span * TARGET_Y_MARGIN_FRACTION
        } else {
            (self.min.abs() * TARGET_Y_MARGIN_FRACTION).max(TARGET_Y_MARGIN_MIN)
        };
        Self {
            min: self.min - margin,
            max: self.max + margin,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SpanInterpolation {
    eased: f64,
    arc_ln_boost: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ViewportFrame {
    pub(super) x: AxisBounds,
    pub(super) y: Option<AxisBounds>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TargetSource {
    MapRange,
    ViewRequest,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ViewportTransitionRequest {
    pub(super) start_x: Option<AxisBounds>,
    pub(super) start_y: Option<AxisBounds>,
    pub(super) target_x: AxisBounds,
    pub(super) target_y: Option<AxisBounds>,
    pub(super) target_source: TargetSource,
    pub(super) now: f64,
    pub(super) reduce_motion: bool,
}

pub(super) struct ViewportStepInputs<'a> {
    pub(super) user_navigated: bool,
    pub(super) auto_bounds_y: bool,
    pub(super) had_previous_frame: bool,
    pub(super) bounds_x: RangeInclusive<f64>,
    pub(super) bounds_y: RangeInclusive<f64>,
    pub(super) view: Option<(RangeInclusive<f64>, TargetYScope<'a>)>,
    pub(super) map_x_range: Option<RangeInclusive<f64>>,
    pub(super) now: f64,
    pub(super) reduce_motion: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum TickOutcome {
    Idle,
    Running(ViewportFrame),
    Settled(ViewportFrame),
}

impl TickOutcome {
    pub(super) fn frame(self) -> Option<ViewportFrame> {
        match self {
            Self::Idle => None,
            Self::Running(frame) | Self::Settled(frame) => Some(frame),
        }
    }

    pub(super) fn needs_repaint(self) -> bool {
        matches!(self, Self::Running(_) | Self::Settled(_))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ViewportTransitionState {
    active: Option<ActiveTransition>,
    settled: bool,
    last_applied_y: Option<AxisBounds>,
}

impl ViewportTransitionState {
    pub(super) fn abort(&mut self) {
        self.active = None;
        self.settled = false;
        self.last_applied_y = None;
    }

    pub(super) fn step_frame(
        &mut self,
        ViewportStepInputs {
            user_navigated,
            auto_bounds_y,
            had_previous_frame,
            bounds_x,
            bounds_y,
            view,
            map_x_range,
            now,
            reduce_motion,
        }: ViewportStepInputs<'_>,
        target_y_inputs: &TargetYInputs<'_>,
    ) -> (TickOutcome, bool) {
        if user_navigated {
            self.abort();
            return (TickOutcome::Idle, false);
        }
        if auto_bounds_y {
            self.last_applied_y = None;
        }
        let current_x = had_previous_frame
            .then(|| AxisBounds::from_range(&bounds_x))
            .flatten();
        let current_y = had_previous_frame
            .then(|| AxisBounds::from_range(&bounds_y))
            .flatten();
        let y_locked = self.is_y_manually_locked(auto_bounds_y, current_y);
        let target = if let Some((range, scope)) = view {
            AxisBounds::from_range(&range)
                .map(|target_x| (target_x, scope, TargetSource::ViewRequest))
        } else if let Some(range) = map_x_range {
            AxisBounds::from_range(&range)
                .map(|target_x| (target_x, TargetYScope::AllVisible, TargetSource::MapRange))
        } else {
            None
        };
        let Some((target_x, scope, target_source)) = target else {
            return (self.tick(now, reduce_motion), false);
        };
        let compute_y =
            !y_locked && (had_previous_frame || !matches!(scope, TargetYScope::AllVisible));
        let target_y = compute_y
            .then(|| target_y_inputs.target_y_bounds(target_x, scope))
            .flatten();
        let outcome = self.start_or_snap(ViewportTransitionRequest {
            start_x: current_x,
            start_y: current_y,
            target_x,
            target_y,
            target_source,
            now,
            reduce_motion,
        });
        (outcome, true)
    }

    pub(super) fn start_or_snap(
        &mut self,
        ViewportTransitionRequest {
            start_x,
            start_y,
            target_x,
            target_y,
            target_source,
            now,
            reduce_motion,
        }: ViewportTransitionRequest,
    ) -> TickOutcome {
        let Some(start_x) = start_x.filter(|_| !reduce_motion) else {
            return self.snap(ViewportFrame {
                x: target_x,
                y: target_y,
            });
        };
        if let Some(active) = self.active {
            if active.matches_target(target_x, target_y) {
                return self.tick(now, false);
            }
            // A running transition follows the range of the map while that
            // range moves.
            if active.target_source == TargetSource::MapRange
                && target_source == TargetSource::MapRange
            {
                let active = active.aimed_at(target_x, target_y);
                return self.running_frame(active, now);
            }
        }
        let y_already_at_target =
            target_y.is_none_or(|target| start_y.is_some_and(|start| start.approx_eq(target)));
        if start_x.approx_eq(target_x) && y_already_at_target {
            return self.snap(ViewportFrame {
                x: target_x,
                y: target_y,
            });
        }
        let active = ActiveTransition::new(ActiveTransitionSpec {
            start_x,
            start_y,
            target_x,
            target_y,
            target_source,
            now,
        });
        let initial = active.sample(0.0);
        self.settled = false;
        self.active = Some(active);
        if let Some(y) = initial.y {
            self.last_applied_y = Some(y);
        }
        TickOutcome::Running(initial)
    }

    pub(super) fn tick(&mut self, now: f64, reduce_motion: bool) -> TickOutcome {
        let Some(active) = self.active else {
            return TickOutcome::Idle;
        };
        if reduce_motion || active.has_finished(now) {
            return self.snap(active.target_frame());
        }
        self.running_frame(active, now)
    }

    pub(super) fn take_settled(&mut self) -> bool {
        mem::take(&mut self.settled)
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn is_y_manually_locked(
        &self,
        auto_bounds_y: bool,
        current_y: Option<AxisBounds>,
    ) -> bool {
        if auto_bounds_y || self.active.is_some_and(|active| active.target_y.is_some()) {
            return false;
        }
        if let (Some(applied), Some(current)) = (self.last_applied_y, current_y)
            && applied.approx_eq(current)
        {
            return false;
        }
        true
    }

    fn snap(&mut self, frame: ViewportFrame) -> TickOutcome {
        self.active = None;
        self.settled = true;
        if let Some(y) = frame.y {
            self.last_applied_y = Some(y);
        }
        TickOutcome::Settled(frame)
    }

    fn running_frame(&mut self, active: ActiveTransition, now: f64) -> TickOutcome {
        let frame = active.sample(active.progress(now));
        if let Some(y) = frame.y {
            self.last_applied_y = Some(y);
        }
        self.active = Some(active);
        TickOutcome::Running(frame)
    }
}

#[derive(Clone, Copy, Debug)]
struct ActiveTransitionSpec {
    start_x: AxisBounds,
    start_y: Option<AxisBounds>,
    target_x: AxisBounds,
    target_y: Option<AxisBounds>,
    target_source: TargetSource,
    now: f64,
}

#[derive(Clone, Copy, Debug)]
struct ActiveTransition {
    start_x: AxisBounds,
    target_x: AxisBounds,
    start_y: Option<AxisBounds>,
    target_y: Option<AxisBounds>,
    target_source: TargetSource,
    arc_ln_boost: f64,
    start_time: f64,
    duration: f64,
}

impl ActiveTransition {
    fn new(
        ActiveTransitionSpec {
            start_x,
            start_y,
            target_x,
            target_y,
            target_source,
            now,
        }: ActiveTransitionSpec,
    ) -> Self {
        let s0 = start_x.span().max(MIN_AXIS_SPAN);
        let s1 = target_x.span().max(MIN_AXIS_SPAN);
        let ref_span = s0.max(s1);
        let pan_ratio = (target_x.center() - start_x.center()).abs() / ref_span;
        let zoom_delta = (s1.ln() - s0.ln()).abs();
        let magnitude = pan_ratio.hypot(zoom_delta);
        let duration_fraction = (magnitude / DURATION_SCALE_MAGNITUDE).clamp(0.0, 1.0);
        let duration =
            MIN_DURATION_SECS + (MAX_DURATION_SECS - MIN_DURATION_SECS) * duration_fraction;
        let arc_ln_boost = if pan_ratio > WIDE_JUMP_PAN_THRESHOLD {
            ((pan_ratio - WIDE_JUMP_PAN_THRESHOLD) * SPAN_WIDEN_GAIN)
                .ln_1p()
                .min(MAX_SPAN_WIDEN_LN)
        } else {
            0.0
        };
        Self {
            start_x,
            target_x,
            start_y,
            target_y,
            target_source,
            arc_ln_boost,
            start_time: now,
            duration,
        }
    }

    fn target_frame(self) -> ViewportFrame {
        ViewportFrame {
            x: self.target_x,
            y: self.target_y,
        }
    }

    /// A copy of the transition that aims at a range of the map that moved,
    /// keeping the base bounds, the arc of the span, the duration and the
    /// moment the movement started.
    fn aimed_at(self, target_x: AxisBounds, target_y: Option<AxisBounds>) -> Self {
        Self {
            target_x,
            target_y,
            ..self
        }
    }

    fn progress(self, now: f64) -> f64 {
        let elapsed = (now - self.start_time).max(0.0);
        (elapsed / self.duration).clamp(0.0, 1.0)
    }

    fn has_finished(self, now: f64) -> bool {
        self.progress(now) >= 1.0
    }

    fn matches_target(self, target_x: AxisBounds, target_y: Option<AxisBounds>) -> bool {
        self.target_x.approx_eq(target_x)
            && match (self.target_y, target_y) {
                (Some(a), Some(b)) => a.approx_eq(b),
                (None, None) => true,
                _ => false,
            }
    }

    fn sample(self, progress: f64) -> ViewportFrame {
        let t = progress.clamp(0.0, 1.0);
        if t >= 1.0 {
            return self.target_frame();
        }
        let eased = ease_in_out_cubic(t);
        let x = self.start_x.interpolate_to(
            self.target_x,
            SpanInterpolation {
                eased,
                arc_ln_boost: self.arc_ln_boost,
            },
        );
        let y = self.target_y.map(|target_y| {
            self.start_y.map_or(target_y, |start_y| {
                start_y.interpolate_to(
                    target_y,
                    SpanInterpolation {
                        eased,
                        arc_ln_boost: 0.0,
                    },
                )
            })
        });
        ViewportFrame { x, y }
    }
}

#[derive(Clone, Copy)]
pub(super) enum TargetYScope<'a> {
    AllVisible,
    Requested {
        metrics: &'a [MetricKind],
        channels: &'a [String],
    },
}

pub(super) struct TargetYInputs<'a> {
    pub(super) series_cache: &'a [PlacedTrackSeries],
    pub(super) visible: &'a [bool],
    pub(super) snap_error_cache: &'a FxHashMap<TrackRef, SnapErrorPlotCache>,
    pub(super) context_caches: &'a ContextPlotCaches,
    pub(super) metric_vis: &'a MetricVisibility,
    pub(super) available: MetricAvailability,
    pub(super) channel_vis: &'a ChannelVisibility,
    pub(super) present: ConstellationSet,
    pub(super) sections: SectionGates,
    pub(super) time_window: FilterTimeWindow,
}

impl TargetYInputs<'_> {
    pub(super) fn target_y_bounds(
        &self,
        target_x: AxisBounds,
        scope: TargetYScope<'_>,
    ) -> Option<AxisBounds> {
        let primary = self.scan_y_bounds(target_x, scope);
        match scope {
            TargetYScope::AllVisible => primary,
            TargetYScope::Requested { .. } => {
                primary.or_else(|| self.scan_y_bounds(target_x, TargetYScope::AllVisible))
            }
        }
    }

    fn scan_y_bounds(&self, target_x: AxisBounds, scope: TargetYScope<'_>) -> Option<AxisBounds> {
        let effective = self.time_window.intersection(target_x.to_range());
        let effective_x = AxisBounds::from_range(&effective)?;
        let selection_range = SelectionRange::within_viewport(effective_x.to_range())
            .bounded_by(self.time_window.hard_bound());
        let mut acc = YRangeAccumulator::default();

        for kind in CONTEXT_METRICS {
            if self.context_metric_included(kind, scope) {
                for run in self.context_caches.runs_for(kind) {
                    acc.observe_mipmap(run, selection_range, effective_x);
                }
            }
        }

        for placed in super::visible_series(self.series_cache, self.visible) {
            self.scan_track_y_bounds(placed, effective_x, selection_range, scope, &mut acc);
        }

        acc.finish()
    }

    fn scan_track_y_bounds(
        &self,
        placed: &PlacedTrackSeries,
        effective_x: AxisBounds,
        selection_range: SelectionRange,
        scope: TargetYScope<'_>,
        acc: &mut YRangeAccumulator,
    ) {
        let key_bounds = self.time_window.key_bounds();
        for kind in MetricKind::iter() {
            if !self.track_metric_included(kind, scope) {
                continue;
            }
            if let Some(metric) = placed.series.metrics.get(&kind) {
                for run in &metric.runs {
                    acc.observe_keyed_mipmap(&run.mipmap, effective_x, key_bounds);
                }
                continue;
            }
            for run in placed.series.fix_mipmaps_for(kind) {
                acc.observe_keyed_mipmap(&run.mipmap, effective_x, key_bounds);
            }
        }

        if self.snap_error_included(scope)
            && let Some(cache) = self.snap_error_cache.get(&placed.track_ref())
        {
            for run in cache.runs() {
                acc.observe_mipmap(run, selection_range, effective_x);
            }
        }

        for channel in &placed.series.channels {
            if !self.channel_included(&channel.name, scope) {
                continue;
            }
            for component in &channel.components {
                for run in &component.runs {
                    acc.observe_keyed_mipmap(run, effective_x, key_bounds);
                }
            }
        }
    }

    fn track_metric_included(&self, kind: MetricKind, scope: TargetYScope<'_>) -> bool {
        if !self.available.has_data(kind) {
            return false;
        }
        match scope {
            TargetYScope::AllVisible => {
                chips::metric_is_shown(kind, self.present, self.sections.show_advanced)
                    && self.metric_vis.field(kind)
            }
            TargetYScope::Requested { metrics, .. } => metrics.contains(&kind),
        }
    }

    fn snap_error_included(&self, scope: TargetYScope<'_>) -> bool {
        if !self.available.has_data(MetricKind::SnapError) {
            return false;
        }
        match scope {
            TargetYScope::AllVisible => self.metric_vis.field(MetricKind::SnapError),
            TargetYScope::Requested { metrics, .. } => metrics.contains(&MetricKind::SnapError),
        }
    }

    fn context_metric_included(&self, kind: MetricKind, scope: TargetYScope<'_>) -> bool {
        if !self.available.has_data(kind) {
            return false;
        }
        match scope {
            TargetYScope::AllVisible => self.metric_vis.field(kind),
            TargetYScope::Requested { metrics, .. } => metrics.contains(&kind),
        }
    }

    fn channel_included(&self, name: &str, scope: TargetYScope<'_>) -> bool {
        match scope {
            TargetYScope::AllVisible => {
                self.sections.show_channels && self.channel_vis.is_visible(name)
            }
            TargetYScope::Requested { channels, .. } => {
                channels.iter().any(|channel| channel == name)
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct YRangeAccumulator {
    min: f64,
    max: f64,
    fallback_min: f64,
    fallback_max: f64,
}

impl Default for YRangeAccumulator {
    fn default() -> Self {
        Self {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            fallback_min: f64::INFINITY,
            fallback_max: f64::NEG_INFINITY,
        }
    }
}

impl YRangeAccumulator {
    fn observe_mipmap(
        &mut self,
        run: &MipMap,
        selection_range: SelectionRange,
        target_x: AxisBounds,
    ) {
        let slice = run.select_slice(selection_range, Y_BOUNDS_SCAN_TARGET);
        self.observe_slice(slice, target_x);
    }

    fn observe_keyed_mipmap<M>(
        &mut self,
        run: &KeyedMipMap<Timestamp, M>,
        target_x: AxisBounds,
        key_bounds: KeyBounds<Timestamp>,
    ) {
        let slice = run.select_slice(target_x.to_range(), key_bounds, Y_BOUNDS_SCAN_TARGET);
        self.observe_slice(slice, target_x);
    }

    fn observe_slice(&mut self, points: &[PlotPoint], target_x: AxisBounds) {
        let mut previous: Option<PlotPoint> = None;
        for &point in points {
            if !point.x.is_finite() || !point.y.is_finite() {
                previous = None;
                continue;
            }
            if point.x >= target_x.min && point.x <= target_x.max {
                self.min = self.min.min(point.y);
                self.max = self.max.max(point.y);
            }
            if let Some(prev) = previous
                && prev.x < point.x
            {
                for boundary in [target_x.min, target_x.max] {
                    if prev.x < boundary && point.x > boundary {
                        let fraction = (boundary - prev.x) / (point.x - prev.x);
                        let interpolated = prev.y + (point.y - prev.y) * fraction;
                        self.fallback_min = self.fallback_min.min(interpolated);
                        self.fallback_max = self.fallback_max.max(interpolated);
                    }
                }
            }
            previous = Some(point);
        }
    }

    fn finish(self) -> Option<AxisBounds> {
        let (y_min, y_max) = if self.min <= self.max {
            (self.min, self.max)
        } else if self.fallback_min <= self.fallback_max {
            (self.fallback_min, self.fallback_max)
        } else {
            return None;
        };
        AxisBounds::from_range(&(y_min..=y_max)).map(AxisBounds::padded)
    }
}

fn ease_in_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

const MIN_DURATION_SECS: f64 = 0.35;
const MAX_DURATION_SECS: f64 = 0.50;
const DURATION_SCALE_MAGNITUDE: f64 = 3.0;
const WIDE_JUMP_PAN_THRESHOLD: f64 = 1.0;
const SPAN_WIDEN_GAIN: f64 = 0.35;
const MAX_SPAN_WIDEN_LN: f64 = 1.2;
const MIN_AXIS_SPAN: f64 = 1e-6;
const BOUNDS_EPSILON: f64 = 1e-9;
const TARGET_Y_MARGIN_FRACTION: f64 = 0.05;
const TARGET_Y_MARGIN_MIN: f64 = 0.5;
const Y_BOUNDS_SCAN_TARGET: usize = 256;
const CONTEXT_METRICS: [MetricKind; 4] = [
    MetricKind::Jamming,
    MetricKind::Hp30,
    MetricKind::Kp,
    MetricKind::Tec,
];

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gt_types::{
        Channel, GpsTime, Latitude, Longitude, MetricKind, NavPoint, TimePositionVelocity,
    };
    use jiff::{SignedDuration, Timestamp};
    use uom::si::f64::Velocity;
    use uom::si::velocity::kilometer_per_hour;

    use crate::{AnalysisConfig, series};

    use super::*;

    #[test]
    fn logarithmic_x_zoom_reaches_geometric_mean_span_at_midpoint() {
        let start = AxisBounds {
            min: 90.0,
            max: 110.0,
        };
        let target = AxisBounds {
            min: 60.0,
            max: 140.0,
        };
        let active = ActiveTransition::new(ActiveTransitionSpec {
            start_x: start,
            start_y: None,
            target_x: target,
            target_y: None,
            target_source: TargetSource::MapRange,
            now: 0.0,
        });

        let mid = active.sample(0.5).x;

        assert!((mid.center() - 100.0).abs() < 1e-9);
        assert!((mid.span() - 40.0).abs() < 1e-9);
        assert_eq!(active.sample(0.0).x, start);
        assert_eq!(active.sample(1.0).x, target);
    }

    #[test]
    fn wide_cross_timeline_jump_widens_span_mid_flight() {
        let start = AxisBounds {
            min: 0.0,
            max: 10.0,
        };
        let target = AxisBounds {
            min: 200.0,
            max: 210.0,
        };
        let active = ActiveTransition::new(ActiveTransitionSpec {
            start_x: start,
            start_y: None,
            target_x: target,
            target_y: None,
            target_source: TargetSource::MapRange,
            now: 0.0,
        });

        let mid = active.sample(0.5).x;

        assert!(mid.span() > start.span() * 1.5);
        assert!((mid.center() - 105.0).abs() < 1e-9);
        assert_eq!(active.sample(0.0).x, start);
        assert_eq!(active.sample(1.0).x, target);
    }

    #[test]
    fn duration_stays_within_target_bounds() {
        let small = ActiveTransition::new(ActiveTransitionSpec {
            start_x: AxisBounds {
                min: 0.0,
                max: 10.0,
            },
            start_y: None,
            target_x: AxisBounds {
                min: 1.0,
                max: 11.0,
            },
            target_y: None,
            target_source: TargetSource::MapRange,
            now: 0.0,
        });
        let large = ActiveTransition::new(ActiveTransitionSpec {
            start_x: AxisBounds {
                min: 0.0,
                max: 10.0,
            },
            start_y: None,
            target_x: AxisBounds {
                min: 1000.0,
                max: 1010.0,
            },
            target_y: None,
            target_source: TargetSource::MapRange,
            now: 0.0,
        });

        assert!(small.duration >= MIN_DURATION_SECS && small.duration <= MAX_DURATION_SECS);
        assert!(large.duration >= MIN_DURATION_SECS && large.duration <= MAX_DURATION_SECS);
        assert!(large.duration > small.duration);
    }

    #[test]
    fn reduce_motion_snaps_immediately_and_marks_settled() {
        let mut state = ViewportTransitionState::default();
        let target_x = AxisBounds {
            min: 20.0,
            max: 30.0,
        };
        let target_y = Some(AxisBounds {
            min: 0.0,
            max: 12.0,
        });

        let outcome = state.start_or_snap(ViewportTransitionRequest {
            start_x: Some(AxisBounds {
                min: 0.0,
                max: 10.0,
            }),
            start_y: Some(AxisBounds {
                min: 0.0,
                max: 50.0,
            }),
            target_x,
            target_y,
            target_source: TargetSource::MapRange,
            now: 1.0,
            reduce_motion: true,
        });

        assert_eq!(
            outcome,
            TickOutcome::Settled(ViewportFrame {
                x: target_x,
                y: target_y,
            })
        );
        assert!(!state.is_active());
        assert!(state.take_settled());
        assert!(!state.take_settled());
    }

    #[test]
    fn abort_clears_active_transition_without_marking_settled() {
        let mut state = ViewportTransitionState::default();
        let outcome = state.start_or_snap(ViewportTransitionRequest {
            start_x: Some(AxisBounds {
                min: 0.0,
                max: 10.0,
            }),
            start_y: Some(AxisBounds {
                min: 0.0,
                max: 50.0,
            }),
            target_x: AxisBounds {
                min: 100.0,
                max: 120.0,
            },
            target_y: Some(AxisBounds {
                min: 0.0,
                max: 10.0,
            }),
            target_source: TargetSource::MapRange,
            now: 0.0,
            reduce_motion: false,
        });
        assert!(matches!(outcome, TickOutcome::Running(_)));
        assert!(state.is_active());

        state.abort();

        assert!(!state.is_active());
        assert!(!state.take_settled());
        assert_eq!(state.tick(1.0, false), TickOutcome::Idle);
    }

    #[test]
    fn manual_y_lock_detection_distinguishes_programmatic_and_user_bounds() {
        let mut state = ViewportTransitionState::default();
        let target_y = AxisBounds {
            min: 1.0,
            max: 11.0,
        };
        state.start_or_snap(ViewportTransitionRequest {
            start_x: None,
            start_y: None,
            target_x: AxisBounds {
                min: 0.0,
                max: 10.0,
            },
            target_y: Some(target_y),
            target_source: TargetSource::MapRange,
            now: 0.0,
            reduce_motion: true,
        });

        assert!(!state.is_y_manually_locked(false, Some(target_y)));
        assert!(state.is_y_manually_locked(false, Some(AxisBounds { min: 3.0, max: 6.0 })));
        assert!(!state.is_y_manually_locked(true, Some(AxisBounds { min: 3.0, max: 6.0 })));

        state.abort();
        assert!(state.is_y_manually_locked(false, Some(target_y)));
    }

    /// A recording of twenty fixes a second apart, with an optional channel of
    /// the same span, and the y-bounds inputs that read it.
    fn with_y_bounds_inputs<R>(
        channel: Option<&str>,
        body: impl for<'a> FnOnce(TargetYInputs<'a>, AxisBounds) -> R,
    ) -> R {
        let base = Timestamp::from_second(1_705_320_000).unwrap_or(Timestamp::UNIX_EPOCH);
        let points: Vec<_> = (0..20)
            .map(|index| {
                let time = base + SignedDuration::from_secs(index);
                let tpv = TimePositionVelocity::builder()
                    .time(GpsTime::from_utc(time))
                    .lat(Latitude::new(55.0))
                    .lon(Longitude::new(12.0))
                    .velocity(Velocity::new::<kilometer_per_hour>(80.0 + index as f64))
                    .eph_m(2.0 + (index % 3) as f32)
                    .build();
                NavPoint::new(tpv, None)
            })
            .collect();
        let mut track = gt_test_utils::loaded_track_with_points(points);
        if let Some(name) = channel {
            track.channels = Arc::new(vec![Channel {
                name: name.to_owned(),
                unit: None,
                period: None,
                description: None,
                components: vec![],
                times: (0..20)
                    .map(|index| base + SignedDuration::from_secs(index))
                    .collect(),
                boot_times: vec![None; 20],
                values: (0..20).map(|index| 500.0 + index as f64).collect(),
            }]);
        }
        let file = gt_test_utils::loaded_file_with_tracks(vec![track]);
        let series_cache = series::build_all_series(&[file], AnalysisConfig::default());
        let visible = vec![true];
        let mut metric_vis = MetricVisibility::default();
        metric_vis.set(MetricKind::Velocity, true);
        metric_vis.set(MetricKind::Eph, true);
        let snap_error_cache = FxHashMap::default();
        let context_caches = ContextPlotCaches::default();
        let channel_vis = ChannelVisibility::default();
        let inputs = TargetYInputs {
            series_cache: &series_cache,
            visible: &visible,
            snap_error_cache: &snap_error_cache,
            context_caches: &context_caches,
            metric_vis: &metric_vis,
            available: MetricAvailability {
                samples: [MetricKind::Velocity, MetricKind::Eph]
                    .into_iter()
                    .collect(),
                snap_error: false,
                jamming: false,
                hp30: false,
                kp: false,
                tec: false,
            },
            channel_vis: &channel_vis,
            present: ConstellationSet::empty(),
            sections: SectionGates {
                show_advanced: false,
                show_channels: channel.is_some(),
            },
            time_window: FilterTimeWindow::default(),
        };
        let target_x = AxisBounds {
            min: base.as_second() as f64 + 5.0,
            max: base.as_second() as f64 + 10.0,
        };

        body(inputs, target_x)
    }

    #[test]
    fn target_y_bounds_fits_requested_metric_or_all_visible_with_padding() {
        with_y_bounds_inputs(None, |inputs, target_x| {
            let eph_only = inputs
                .target_y_bounds(
                    target_x,
                    TargetYScope::Requested {
                        metrics: &[MetricKind::Eph],
                        channels: &[],
                    },
                )
                .unwrap();
            let all_visible = inputs
                .target_y_bounds(target_x, TargetYScope::AllVisible)
                .unwrap();

            assert!(eph_only.min < 2.0);
            assert!(eph_only.max > 4.0 && eph_only.max < 6.0);
            assert!(all_visible.max > 90.0);
        });
    }

    #[test]
    fn target_y_bounds_fits_the_channel_a_request_identifies() {
        with_y_bounds_inputs(Some("incline"), |inputs, target_x| {
            let channel_only = inputs
                .target_y_bounds(
                    target_x,
                    TargetYScope::Requested {
                        metrics: &[],
                        channels: &["incline".to_owned()],
                    },
                )
                .unwrap();

            assert!(channel_only.min > 500.0 && channel_only.min < 505.0);
            assert!(channel_only.max > 510.0 && channel_only.max < 515.0);
        });
    }
}
