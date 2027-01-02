use std::ops::{Range, RangeInclusive};

use egui::Tooltip;
use egui_plot::{Line, PlotItem as _, PlotPoint, PlotPoints};
use gt_types::{FixRef, TrackRef};

use super::backward_time_step::BackwardTimeStepHover;
use super::clock_offset::ClockOffsetHover;
use super::flares::SolarFlareHover;
use super::geomagnetic::GeomagneticHover;
use super::jamming::JammingHover;
use super::metric_hover::{MetricHover, MetricHoverSelection};
use super::snap_error::SnapErrorHover;
use super::tec::TecHover;
use super::utilization::AnomalyHover;

pub(super) enum PlotHoverLabel {
    Anomaly(AnomalyHover),
    BackwardTimeStep(BackwardTimeStepHover),
    ClockOffset(ClockOffsetHover),
    Geomagnetic(GeomagneticHover),
    Jamming(JammingHover),
    Metric(MetricHover),
    SnapError(SnapErrorHover),
    SolarFlare(SolarFlareHover),
    Tec(TecHover),
}

impl PlotHoverLabel {
    pub(super) fn track_hover(&self) -> Option<PlotTrackHover> {
        match self {
            Self::Metric(hover) => hover.selection().map(PlotTrackHover::ExactMetric),
            Self::Anomaly(hover) => Some(PlotTrackHover::Fix(hover.fix())),
            Self::ClockOffset(hover) => Some(PlotTrackHover::Fix(hover.fix())),
            Self::SnapError(hover) => Some(PlotTrackHover::Fix(hover.fix())),
            Self::BackwardTimeStep(hover) => Some(PlotTrackHover::Track(hover.track())),
            Self::Geomagnetic(_) | Self::Jamming(_) | Self::SolarFlare(_) | Self::Tec(_) => None,
        }
    }

    fn show(&self, ui: &mut egui::Ui) {
        match self {
            Self::Metric(hover) => hover.show(ui),
            Self::Anomaly(hover) => hover.show(ui),
            Self::SnapError(hover) => hover.show(ui),
            Self::Jamming(hover) => hover.show(ui),
            Self::Geomagnetic(hover) => hover.show(ui),
            Self::Tec(hover) => hover.show(ui),
            Self::ClockOffset(hover) => hover.show(ui),
            Self::BackwardTimeStep(hover) => hover.show(ui),
            Self::SolarFlare(hover) => hover.show(ui),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum PlotTrackHover {
    ExactMetric(MetricHoverSelection),
    Fix(FixRef),
    Track(TrackRef),
}

#[derive(Clone, Copy)]
pub(super) enum HoveredPlotTarget {
    ContextOverlay,
    Empty,
    Track(PlotTrackHover),
}

pub(super) struct NearestCandidate<T> {
    closest: Option<(f32, T)>,
}

impl<T> NearestCandidate<T> {
    /// The closure runs for the first candidate and for strictly closer replacements.
    pub(super) fn offer(&mut self, distance_px: f32, candidate: impl FnOnce() -> T) {
        if self
            .closest
            .as_ref()
            .is_none_or(|(closest, _)| distance_px < *closest)
        {
            self.closest = Some((distance_px, candidate()));
        }
    }

    pub(super) fn take(self) -> Option<T> {
        self.closest.map(|(_, candidate)| candidate)
    }
}

impl<T> Default for NearestCandidate<T> {
    fn default() -> Self {
        Self { closest: None }
    }
}

/// The plot displays one custom tooltip across all tracks and overlay types.
#[derive(Default)]
pub(super) struct NearestHoverLabel {
    labels: NearestCandidate<PlotHoverLabel>,
    native_lines: NearestCandidate<TrackRef>,
}

impl NearestHoverLabel {
    pub(super) fn offer(&mut self, distance_px: f32, candidate: impl FnOnce() -> PlotHoverLabel) {
        self.labels.offer(distance_px, candidate);
    }

    pub(super) fn offer_native_line(
        &mut self,
        plot_ui: &egui_plot::PlotUi<'_>,
        track_ref: TrackRef,
        points: &[PlotPoint],
        pointer: Option<egui::Pos2>,
    ) {
        if points.is_empty() {
            return;
        }
        let Some(pointer) = pointer else {
            return;
        };
        let line = Line::new("", PlotPoints::Borrowed(points));
        if let Some(closest) = line.find_closest(pointer, plot_ui.transform())
            && closest.dist_sq
                <= plot_ui
                    .ctx()
                    .global_style()
                    .interaction
                    .interact_radius
                    .powi(2)
        {
            self.native_lines
                .offer(closest.dist_sq.sqrt(), || track_ref);
        }
    }

    pub(super) fn offer_native_points(
        &mut self,
        plot_ui: &egui_plot::PlotUi<'_>,
        track_ref: TrackRef,
        points: &[PlotPoint],
        pointer: Option<egui::Pos2>,
    ) {
        let Some(pointer) = pointer else {
            return;
        };
        let radius = plot_ui.ctx().global_style().interaction.interact_radius;
        if let Some((distance, _)) =
            nearest_sorted_fix_index_under_pointer(plot_ui, points, |point| *point, pointer, radius)
        {
            self.native_lines.offer(distance, || track_ref);
        }
    }

    pub(super) fn selected(&self) -> Option<&PlotHoverLabel> {
        let (distance, label) = self.labels.closest.as_ref()?;
        if matches!(label, PlotHoverLabel::Metric(_))
            && self
                .native_lines
                .closest
                .as_ref()
                .is_some_and(|(native, _)| *native < *distance)
        {
            return None;
        }
        Some(label)
    }

    pub(super) fn selected_target(&self) -> HoveredPlotTarget {
        if let Some(label) = self.selected() {
            return match label.track_hover() {
                Some(track_hover) => HoveredPlotTarget::Track(track_hover),
                None => HoveredPlotTarget::ContextOverlay,
            };
        }
        match self.native_lines.closest {
            Some((_, track_ref)) => HoveredPlotTarget::Track(PlotTrackHover::Track(track_ref)),
            None => HoveredPlotTarget::Empty,
        }
    }

    pub(super) fn has_candidate(&self) -> bool {
        self.selected().is_some()
    }

    fn take(self) -> Option<PlotHoverLabel> {
        self.selected()?;
        self.labels.take()
    }
}

/// Marker inputs must be sorted by `key`. Both range endpoints are included.
pub(super) fn visible_by_x<T>(
    items: &[T],
    key: impl Fn(&T) -> f64,
    range: RangeInclusive<f64>,
) -> &[T] {
    items
        .get(visible_x_range(items, key, range))
        .unwrap_or_default()
}

pub(super) fn visible_x_range<T>(
    items: &[T],
    key: impl Fn(&T) -> f64,
    range: RangeInclusive<f64>,
) -> Range<usize> {
    let start = items.partition_point(|it| key(it) < *range.start());
    let end = items.partition_point(|it| key(it) <= *range.end());
    start..end
}

/// The distance callback may measure one axis for markers that span the other.
pub(super) fn nearest_under_pointer<T>(
    items: &[T],
    distance_px: impl Fn(&T) -> f32,
    radius_px: f32,
) -> Option<(f32, &T)> {
    items
        .iter()
        .map(|item| (distance_px(item), item))
        .filter(|&(distance, _)| distance <= radius_px)
        .min_by(|(left, _), (right, _)| left.total_cmp(right))
}

pub(super) fn nearest_sorted_fix_under_pointer<'a, T>(
    plot_ui: &egui_plot::PlotUi<'_>,
    fixes: &'a [T],
    at: impl Fn(&T) -> PlotPoint,
    pointer: egui::Pos2,
    radius_px: f32,
) -> Option<(f32, &'a T)> {
    let (distance, index) =
        nearest_sorted_fix_index_under_pointer(plot_ui, fixes, at, pointer, radius_px)?;
    Some((distance, fixes.get(index)?))
}

pub(super) fn nearest_sorted_fix_index_under_pointer<T>(
    plot_ui: &egui_plot::PlotUi<'_>,
    fixes: &[T],
    at: impl Fn(&T) -> PlotPoint,
    pointer: egui::Pos2,
    radius_px: f32,
) -> Option<(f32, usize)> {
    let search_radius = radius_px + HOVER_CLIP_PADDING_PX;
    let x0 = plot_ui
        .plot_from_screen(egui::Pos2::new(pointer.x - search_radius, pointer.y))
        .x;
    let x1 = plot_ui
        .plot_from_screen(egui::Pos2::new(pointer.x + search_radius, pointer.y))
        .x;
    let range = if x0.is_finite() && x1.is_finite() {
        visible_x_range(fixes, |fix| at(fix).x, x0.min(x1)..=x0.max(x1))
    } else {
        0..fixes.len()
    };
    let candidates = fixes.get(range.clone()).unwrap_or_default();
    candidates
        .iter()
        .enumerate()
        .map(|(offset, fix)| (plot_ui.screen_from_plot(at(fix)).distance(pointer), offset))
        .filter(|&(distance, _)| distance <= radius_px)
        .min_by(|(left, _), (right, _)| left.total_cmp(right))
        .map(|(distance, offset)| (distance, range.start + offset))
}
pub(super) fn show_nearest_hover_label(
    ui: &egui::Ui,
    response: &egui::Response,
    nearest: NearestHoverLabel,
) {
    if !response.hovered() {
        return;
    }
    let Some(label) = nearest.take() else {
        return;
    };
    Tooltip::always_open(
        ui.ctx().clone(),
        response.layer_id,
        egui::Id::unique("plot_hover_label"),
        egui::PopupAnchor::Pointer,
    )
    .gap(HOVER_LABEL_TOOLTIP_GAP)
    .show(|ui| label.show(ui));
}

pub(super) const ANOMALY_HOVER_RADIUS_PX: f32 = 7.0;
pub(super) const HOVER_RADIUS_PX: f32 = 12.0;
/// Pad the screen-space x clip so `f32` round-trip rounding at `radius_px`
/// cannot drop a boundary candidate before the exact distance check.
const HOVER_CLIP_PADDING_PX: f32 = 1.0;
const HOVER_LABEL_TOOLTIP_GAP: f32 = 12.0;

#[cfg(test)]
mod tests {
    use egui::{Pos2, RawInput, Vec2};
    use egui_plot::{Plot, PlotPoint};

    use super::NearestCandidate;

    #[test]
    fn only_the_closest_candidate_survives() {
        let mut nearest = NearestCandidate::default();
        nearest.offer(9.0, || "first recording's interference fix");
        nearest.offer(3.0, || "second recording's interference fix");
        nearest.offer(7.0, || "unsnapped point");
        assert_eq!(nearest.take(), Some("second recording's interference fix"));
    }

    #[test]
    fn nothing_offered_leaves_no_label() {
        assert_eq!(NearestCandidate::<&str>::default().take(), None);
    }

    #[test]
    fn a_losing_candidate_is_never_built() {
        let builds = std::cell::Cell::new(0_u32);
        let mut nearest = NearestCandidate::default();
        nearest.offer(3.0, || {
            builds.set(builds.get() + 1);
            "closest"
        });
        nearest.offer(8.0, || {
            builds.set(builds.get() + 1);
            "further away"
        });
        assert_eq!(builds.get(), 1);
        assert_eq!(nearest.take(), Some("closest"));
    }

    #[rstest::rstest]
    #[case::interior_inclusive(1.0, 3.0, vec![1.0, 2.0, 3.0])]
    #[case::fractional_window(0.5, 2.5, vec![1.0, 2.0])]
    #[case::whole_range(-10.0, 10.0, vec![0.0, 1.0, 2.0, 3.0, 4.0])]
    #[case::entirely_right(5.0, 9.0, vec![])]
    #[case::entirely_left(-9.0, -5.0, vec![])]
    fn visible_by_x_clips_to_the_closed_range(
        #[case] x_min: f64,
        #[case] x_max: f64,
        #[case] expected: Vec<f64>,
    ) {
        let xs = [0.0_f64, 1.0, 2.0, 3.0, 4.0];
        assert_eq!(
            super::visible_by_x(&xs, |&x| x, x_min..=x_max),
            expected.as_slice()
        );
    }

    #[test]
    fn nearest_sorted_fix_under_pointer_matches_full_scan_including_ties() {
        let points: Vec<PlotPoint> = (0..100)
            .map(|index| PlotPoint::new(index as f64, 0.0))
            .collect();
        let ctx = egui::Context::default();
        let raw_input = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(500.0, 200.0),
            )),
            ..RawInput::default()
        };
        let mut sorted_result = None;
        let mut linear_result = None;
        let mut output = ctx.run_ui(raw_input, |ui| {
            Plot::new("hover_test")
                .width(500.0)
                .height(200.0)
                .default_x_bounds(0.0, 100.0)
                .default_y_bounds(-10.0, 10.0)
                .show(ui, |plot_ui| {
                    // Midpoint between x = 50 and x = 51 forces a tie where the earlier point wins.
                    let pointer = plot_ui.screen_from_plot(PlotPoint::new(50.5, 0.0));
                    sorted_result = super::nearest_sorted_fix_under_pointer(
                        plot_ui,
                        &points,
                        |point| *point,
                        pointer,
                        super::ANOMALY_HOVER_RADIUS_PX,
                    )
                    .map(|(distance, point)| (distance, point.x));
                    linear_result = super::nearest_under_pointer(
                        &points,
                        |point| plot_ui.screen_from_plot(*point).distance(pointer),
                        super::ANOMALY_HOVER_RADIUS_PX,
                    )
                    .map(|(distance, point)| (distance, point.x));
                });
        });
        output.textures_delta.clear();
        assert_eq!(sorted_result, linear_result);
        assert_eq!(sorted_result.map(|(_, x)| x), Some(50.0));
    }
}
