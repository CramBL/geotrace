//! The plot's own parts of the drawing of the callouts the session tools left
//! in the store.

use egui_plot::PlotTransform;
use gt_callout::layout::FocusTarget;
use gt_callout::renderer::CalloutScope;
use gt_types::{GpsTime, TimeRange};
use gt_ui_types::{Callout, CalloutId, CalloutTarget, SeriesValue};
use rustc_hash::FxHashMap;

use super::viewport_transition::{AxisBounds, TargetYInputs, TargetYScope};

/// The vertical extent of every range callout on the plot.
#[derive(Debug, Clone, Default)]
pub(super) struct CalloutTargets {
    /// The vertical extent of every range callout, as the visible series took
    /// it the first frame the callout was visible.
    envelopes: FxHashMap<CalloutId, AxisBounds>,
}

impl CalloutTargets {
    /// Reads the vertical extent of every range callout that has none yet.
    ///
    /// The extent is read the first frame the callout is visible, and dropped
    /// when the callout leaves the visible set.
    pub(super) fn update_range_envelopes(
        &mut self,
        scope: CalloutScope<'_>,
        inputs: &TargetYInputs<'_>,
    ) {
        let mut visible = Vec::new();
        for callout in scope.visible() {
            visible.push(callout.id());
            let CalloutTarget::PlotRange { time, .. } = callout.target() else {
                continue;
            };
            if self.envelopes.contains_key(&callout.id()) {
                continue;
            }
            let Some(span) = plot_seconds(*time) else {
                continue;
            };
            let Some(envelope) = inputs.target_y_bounds(span, TargetYScope::AllVisible) else {
                continue;
            };
            self.envelopes.insert(callout.id(), envelope);
        }
        self.envelopes.retain(|id, _| visible.contains(id));
    }

    /// The target a callout frames, in the plot's screen coordinates.
    pub(super) fn focus_target_of(
        &self,
        callout: &Callout,
        transform: &PlotTransform,
    ) -> Option<FocusTarget> {
        match callout.target() {
            CalloutTarget::PlotPoint { series_value, .. } => Some(FocusTarget::Point(
                point_position(transform, *series_value)?,
            )),
            CalloutTarget::PlotRange { time, .. } => Some(FocusTarget::Bounds(range_bounds(
                transform,
                self.envelopes.get(&callout.id()).copied(),
                *time,
            )?)),
            CalloutTarget::MapPoint(_)
            | CalloutTarget::MapRange { .. }
            | CalloutTarget::MapPosition { .. } => None,
        }
    }
}

/// The screen position of a series' value on the plot.
fn point_position(transform: &PlotTransform, series_value: SeriesValue) -> Option<egui::Pos2> {
    let x = GpsTime::from_utc(series_value.time).as_secs_f64_with_subseconds();
    if !x.is_finite() || !series_value.value.is_finite() {
        return None;
    }
    Some(egui::Pos2::new(
        transform.position_from_point_x(x),
        transform.position_from_point_y(series_value.value),
    ))
}

/// The screen bounds of a span of a track's time on the plot.
///
/// The vertical extent covers the values the visible series take in the span,
/// and the middle of the plot when none of them has a value there.
fn range_bounds(
    transform: &PlotTransform,
    envelope: Option<AxisBounds>,
    time: TimeRange,
) -> Option<egui::Rect> {
    let span = plot_seconds(time)?;
    let (first, last) = (span.min, span.max);
    let left = transform.position_from_point_x(first);
    let right = transform.position_from_point_x(last);
    let (top, bottom) = match envelope {
        Some(bounds) => (
            transform.position_from_point_y(bounds.max),
            transform.position_from_point_y(bounds.min),
        ),
        None => {
            let middle = transform.frame().center().y;
            (middle, middle)
        }
    };
    Some(egui::Rect::from_min_max(
        egui::Pos2::new(left.min(right), top.min(bottom)),
        egui::Pos2::new(left.max(right), top.max(bottom)),
    ))
}

/// The span of a track's time in the plot's own seconds.
fn plot_seconds(time: TimeRange) -> Option<AxisBounds> {
    let start = GpsTime::from_utc(time.start).as_secs_f64_with_subseconds();
    let end = GpsTime::from_utc(time.end).as_secs_f64_with_subseconds();
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    let (first, last) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    AxisBounds::from_range(&(first..=last))
}
