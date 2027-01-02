//! The off-scale clock offset overlay: an indicator for each sample the plot
//! holds off its clock offset line, plus its hover text.
//!
//! A sample is held off the line (see
//! [`crate::series::TrackSeries::clock_delta_ms`]) when its offset departed
//! from the track's baseline, or when the track's baseline itself lies outside
//! [`gt_analysis::clock_offset::MAX_PLOTTED_OFFSET_S`]. Either
//! offset would set the auto-bounds of the y-axis every metric shares. Each
//! held-back sample is marked here at the edge it ran off, with its true offset
//! on hover, and drawn in place once the view is zoomed out far enough to hold
//! it.
//!
//! A connector joins each run of held-back samples to the clock offset line:
//! from the line point before the run up to the base of the first marker, from
//! marker to marker along the edge, and from the last marker back down to the
//! line point after the run.  At the end of a recording, and for a track whose
//! baseline is off-scale over its whole length, the markers join to each other
//! alone.  The plot draws a connector only between two points the view holds.
//!
//! The line itself stops at a held-back run and opens again after it: this
//! module submits one line per stretch of the emitted points with no held-back
//! sample between two consecutive ones, and a point for a stretch of one
//! sample.

use std::ops::{Range, RangeInclusive};

use egui::epaint::{Shape, Stroke};
use egui::{Color32, Pos2, Vec2};
use egui_plot::{PlotPoint, PlotPoints, PlotTransform, Points};
use gt_analysis::clock_offset::{ClockOffsetExcursion, ClockOffsetPlacement, ExcursionSample};
use gt_types::{FixRef, MetricKind, PointIdx, TrackRef};
use jiff::Timestamp;

use super::chips::{MetricAvailability, MetricVisibility};
use super::hover::{self, ANOMALY_HOVER_RADIUS_PX, NearestHoverLabel, PlotHoverLabel};
use super::metric_paint::{self, ANOMALY_MARKER_RADIUS, LineStroke};
use super::overlay::{EDGE_MARKER_INSET, OverlayItem, OverlayPainter};
use crate::series::{FixMetricRun, TrackSeries};

/// The y range the plot currently shows.
#[derive(Debug, Clone, Copy, PartialEq)]
struct VisibleYRange {
    min: f64,
    max: f64,
}

/// Where an excursion sample is drawn, once the current view is taken into
/// account.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Placement {
    /// Inside the visible range, so the sample is drawn where it belongs.
    InView,
    /// Above the visible range - the marker points up at the top edge.
    OffScaleAbove,
    /// Below the visible range - the marker points down at the bottom edge.
    OffScaleBelow,
}

impl Placement {
    fn resolve(value: f64, y: VisibleYRange) -> Self {
        if value < y.min {
            Self::OffScaleBelow
        } else if value > y.max {
            Self::OffScaleAbove
        } else {
            Self::InView
        }
    }

    /// Y in plot coordinates for a sample worth `value`, given the visible
    /// range: the near edge when it runs off, the value itself when it fits.
    fn place(self, value: f64, y: VisibleYRange) -> f64 {
        let inset = (y.max - y.min) * EDGE_MARKER_INSET;
        match self {
            Self::OffScaleBelow => y.min + inset,
            Self::OffScaleAbove => y.max - inset,
            Self::InView => value,
        }
    }

    /// The glyph, centred on `at`: a triangle pointing the way the value ran
    /// off, or a diamond where the value sits in view.
    fn glyph(self, at: Pos2) -> Vec<Pos2> {
        let w = MARKER_HALF_WIDTH;
        match self {
            Self::OffScaleBelow => vec![
                at + Vec2::new(-w, -w),
                at + Vec2::new(w, -w),
                at + Vec2::new(0.0, w),
            ],
            Self::OffScaleAbove => vec![
                at + Vec2::new(-w, w),
                at + Vec2::new(w, w),
                at + Vec2::new(0.0, -w),
            ],
            Self::InView => vec![
                at + Vec2::new(0.0, -w),
                at + Vec2::new(w, 0.0),
                at + Vec2::new(0.0, w),
                at + Vec2::new(-w, 0.0),
            ],
        }
    }

    /// Where a connector meets the glyph drawn at `center`: the flat base of
    /// the triangle, or the centre of the diamond drawn at a real value.
    fn connector_base(self, center: Pos2) -> Pos2 {
        match self {
            Self::OffScaleBelow => center + Vec2::new(0.0, -MARKER_HALF_WIDTH),
            Self::OffScaleAbove => center + Vec2::new(0.0, MARKER_HALF_WIDTH),
            Self::InView => center,
        }
    }
}

/// What put one sample off the shared y-axis.
#[derive(Clone, Copy)]
enum OffScaleCause<'a> {
    /// The track's baseline lies outside
    /// [`gt_analysis::clock_offset::MAX_PLOTTED_OFFSET_S`].
    Baseline,
    /// The offset departed from the track's baseline.
    Excursion(&'a ClockOffsetExcursion),
}

/// One run of consecutive held-back samples against the view the plot draws
/// this frame, and the clock offset line beside it.
struct RunPlacement<'a> {
    /// Every sample of the run, in ascending index order.
    samples: &'a [ExcursionSample],
    /// The part of [`Self::samples`] inside the visible x range.
    visible: Range<usize>,
    /// The track's clock offset line points, ascending by x.
    line: &'a [PlotPoint],
    y: VisibleYRange,
}

impl RunPlacement<'_> {
    /// The samples of the run that the plot marks this frame.
    fn visible_samples(&self) -> &[ExcursionSample] {
        self.samples.get(self.visible.clone()).unwrap_or_default()
    }

    /// Where the connector into the run's first marker starts: the run's own
    /// sample left of the visible x range, or the line point that the run
    /// departed from.
    fn entry(&self) -> Option<PlotPoint> {
        let first = self.visible_samples().first()?;
        if let Some(index) = self.visible.start.checked_sub(1)
            && let Some(before) = self.samples.get(index)
        {
            let (_, at) = placed_point(before, self.y);
            return Some(at);
        }
        let index = self.line.partition_point(|p| p.x <= first.t);
        self.shown(*self.line.get(index.checked_sub(1)?)?)
    }

    /// Where the connector out of the run's last marker ends: the run's own
    /// sample right of the visible x range, or the line point that the run
    /// returned to.
    fn exit(&self) -> Option<PlotPoint> {
        let last = self.visible_samples().last()?;
        if let Some(after) = self.samples.get(self.visible.end) {
            let (_, at) = placed_point(after, self.y);
            return Some(at);
        }
        let index = self.line.partition_point(|p| p.x < last.t);
        self.shown(*self.line.get(index)?)
    }

    /// `point` where the visible y range holds it, and [`None`] where it lies
    /// outside, which leaves out the connector to it.
    fn shown(&self, point: PlotPoint) -> Option<PlotPoint> {
        (self.y.min..=self.y.max)
            .contains(&point.y)
            .then_some(point)
    }
}

/// What the plot draws for one run of held-back samples: its markers, and the
/// two points its connectors reach beyond them.
struct DrawnRun {
    /// The markers the plot draws, in ascending x, spaced by
    /// [`MARKER_MIN_SPACING_PX`].
    markers: Vec<(Placement, PlotPoint)>,
    /// Where the connector into the first marker starts, from
    /// [`RunPlacement::entry`].
    entry: Option<PlotPoint>,
    /// Where the connector out of the last marker ends, from
    /// [`RunPlacement::exit`].
    exit: Option<PlotPoint>,
}

/// The off-scale indicators of one track, one entry per run of consecutive
/// held-back samples.
struct OffScaleMarkers {
    runs: Vec<DrawnRun>,
    color: Color32,
}

impl OffScaleMarkers {
    /// Draw one run: its connectors first, then the glyphs over them.
    fn paint_run(&self, run: &DrawnRun, transform: &PlotTransform, shapes: &mut Vec<Shape>) {
        let drawn: Vec<(Placement, Pos2)> = run
            .markers
            .iter()
            .map(|&(placement, at)| (placement, glyph_center(transform, at)))
            .collect();
        if drawn.is_empty() {
            return;
        }

        let mut connected: Vec<Pos2> = Vec::with_capacity(drawn.len() + 2);
        connected.extend(run.entry.map(|at| transform.position_from_point(&at)));
        connected.extend(
            drawn
                .iter()
                .map(|&(placement, center)| placement.connector_base(center)),
        );
        connected.extend(run.exit.map(|at| transform.position_from_point(&at)));
        let stroke = Stroke::new(CONNECTOR_WIDTH, self.color);
        for pair in connected.windows(2) {
            if let [from, to] = *pair {
                shapes.push(Shape::line_segment([from, to], stroke));
            }
        }

        for (placement, center) in drawn {
            shapes.push(Shape::convex_polygon(
                placement.glyph(center),
                self.color,
                Stroke::NONE,
            ));
        }
    }
}

impl OverlayPainter for OffScaleMarkers {
    fn legend_color(&self) -> Color32 {
        self.color
    }

    fn paint(&self, transform: &PlotTransform, shapes: &mut Vec<Shape>) {
        for run in &self.runs {
            self.paint_run(run, transform, shapes);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ClockOffsetLine<'a, 'b> {
    pub(super) track_ref: TrackRef,
    pub(super) run: &'b FixMetricRun,
    pub(super) points: &'a [PlotPoint],
    pub(super) placement: &'b ClockOffsetPlacement,
    pub(super) name: &'b str,
    pub(super) stroke: LineStroke,
}

/// Submit the clock offset line of one track, cut where the plot holds samples
/// off it: one line per stretch of `points` with no held-back sample between
/// two consecutive ones, and a point where a stretch holds a single sample.
///
/// Every stretch draws under `name`, which is what the metric's chip gates and
/// what egui_plot's hover label states.
pub(super) fn add_clock_offset_line<'a>(
    plot_ui: &mut egui_plot::PlotUi<'a>,
    line: ClockOffsetLine<'a, '_>,
    pointer: Option<egui::Pos2>,
    nearest: &mut NearestHoverLabel,
) {
    let ClockOffsetLine {
        track_ref,
        run,
        points,
        placement,
        name,
        stroke,
    } = line;
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return;
    };
    let held_back = held_back_times_within(placement, &run.fix_range, first.x..=last.x);
    for stretch in stretches_between_held_back_samples(points, held_back) {
        nearest.offer_native_line(plot_ui, track_ref, stretch, pointer);
        match stretch {
            [_] => plot_ui.points(
                Points::new(name, PlotPoints::Borrowed(stretch))
                    .color(stroke.color)
                    .radius(stroke.width * LONE_SAMPLE_RADIUS_MULTIPLE)
                    .highlight(stroke.highlighted),
            ),
            _ => metric_paint::add_line(plot_ui, stretch, name.to_owned(), stroke),
        }
    }
}

/// The frame-level inputs the off-scale overlay needs beyond the track itself:
/// the visible x range it clips to, the metric visibility it gates on, and the
/// theme.
#[derive(Clone, Copy)]
pub(super) struct ClockOffsetViewport<'v> {
    pub(super) x_min: f64,
    pub(super) x_max: f64,
    pub(super) available: MetricAvailability,
    pub(super) metric_vis: &'v MetricVisibility,
    pub(super) dark_mode: bool,
}

/// Draw the off-scale clock offset indicators for one track and, when the
/// pointer is within [`ANOMALY_HOVER_RADIUS_PX`] of one, record the nearest in
/// `nearest` so the caller can show its tooltip.
///
/// The indicators follow the clock offset line's chip: with the metric hidden,
/// this draws nothing.
pub(super) fn add_off_scale_clock_offsets(
    plot_ui: &mut egui_plot::PlotUi<'_>,
    track_ref: TrackRef,
    series: &TrackSeries,
    track_label: Option<&str>,
    viewport: ClockOffsetViewport<'_>,
    pointer: Option<egui::Pos2>,
    nearest: &mut NearestHoverLabel,
) {
    if !viewport.metric_vis.field(MetricKind::ClockDeltaMs)
        || !viewport.available.has_data(MetricKind::ClockDeltaMs)
    {
        return;
    }
    let bounds = plot_ui.plot_bounds();
    let y = VisibleYRange {
        min: bounds.min()[1],
        max: bounds.max()[1],
    };
    let mut runs: Vec<DrawnRun> = Vec::new();
    let mut add_run = |cause: OffScaleCause<'_>,
                       samples: &[ExcursionSample],
                       line: &[PlotPoint]| {
        let run = RunPlacement {
            samples,
            visible: hover::visible_x_range(
                samples,
                |s: &ExcursionSample| s.t,
                viewport.x_min..=viewport.x_max,
            ),
            line,
            y,
        };
        let visible = run.visible_samples();
        if visible.is_empty() {
            return;
        }
        runs.push(DrawnRun {
            markers: spaced_markers(visible, y, |t| plot_ui.transform().position_from_point_x(t)),
            entry: run.entry(),
            exit: run.exit(),
        });
        if let Some(pointer) = pointer
            && let Some((distance, sample)) = hover::nearest_sorted_fix_under_pointer(
                plot_ui,
                visible,
                |sample| placed_point(sample, y).1,
                pointer,
                ANOMALY_HOVER_RADIUS_PX,
            )
        {
            nearest.offer(distance, || {
                PlotHoverLabel::ClockOffset(ClockOffsetHover::new(
                    FixRef::new(track_ref, PointIdx::new(sample.index)),
                    track_label,
                    *sample,
                    cause,
                ))
            });
        }
    };

    let title = match &series.clock_offset_placement {
        ClockOffsetPlacement::BaselineOffScale(off_scale) => {
            for (_, run_samples) in
                samples_by_fix_run(off_scale.samples.as_slice(), &series.clock_delta_ms)
            {
                add_run(OffScaleCause::Baseline, run_samples, &[]);
            }
            OFF_SCALE_BASELINE_TITLE
        }
        ClockOffsetPlacement::BaselineOnScale(excursions) => {
            for excursion in excursions {
                for (run, run_samples) in
                    samples_by_fix_run(excursion.samples.as_slice(), &series.clock_delta_ms)
                {
                    add_run(
                        OffScaleCause::Excursion(excursion),
                        run_samples,
                        run.mipmap.finest_level(),
                    );
                }
            }
            EXCURSION_TITLE
        }
    };
    if runs.is_empty() {
        return;
    }

    plot_ui.add(OverlayItem::new(
        title,
        OffScaleMarkers {
            runs,
            color: gt_ui_theme::warning_amber(viewport.dark_mode),
        },
    ));
}

/// Pre-formatted tooltip contents for one off-scale clock offset sample.
pub(super) struct ClockOffsetHover {
    fix: FixRef,
    /// Track label, shown only when more than one track is visible.
    track: Option<String>,
    gps_time: String,
    sys_time: String,
    offset: String,
    cause: FormattedCause,
}

/// What put the sample off the shared y-axis.
#[derive(Debug, PartialEq)]
enum FormattedCause {
    /// The track's baseline lies outside what the shared y-axis shows.
    Baseline,
    /// The offset departed from the track's baseline.
    Excursion {
        /// The track's baseline offset.
        baseline: String,
        /// How many samples the excursion this sample belongs to spans.
        samples: usize,
        /// `true` where a later sample came back to the baseline, `false`
        /// where the recording ends inside the excursion.
        returned_to_baseline: bool,
    },
}

impl ClockOffsetHover {
    fn new(
        fix: FixRef,
        track_label: Option<&str>,
        sample: ExcursionSample,
        cause: OffScaleCause<'_>,
    ) -> Self {
        // The time of day alone does not say which instant either clock
        // stamped: the two clocks of an off-scale baseline are a day or more
        // apart.
        let (gps_format, sys_format) = match cause {
            OffScaleCause::Baseline => ("%Y-%m-%d %H:%M:%S UTC", "%Y-%m-%d %H:%M:%S%.3f UTC"),
            OffScaleCause::Excursion(_) => ("%H:%M:%S", "%H:%M:%S%.3f"),
        };
        let gps_ms = (sample.t * 1000.0) as i64;
        Self {
            fix,
            track: track_label.map(ToOwned::to_owned),
            gps_time: format_ms(gps_ms, gps_format),
            // The offset is GPS−system, so the host stamp is the GPS epoch
            // less the offset.
            sys_time: format_ms(gps_ms.saturating_sub(sample.offset_ms), sys_format),
            offset: gt_fmt::format_signed_delta(sample.offset_ms),
            cause: match cause {
                OffScaleCause::Baseline => FormattedCause::Baseline,
                OffScaleCause::Excursion(excursion) => FormattedCause::Excursion {
                    baseline: gt_fmt::format_signed_delta(excursion.baseline_ms),
                    samples: excursion.samples.len(),
                    returned_to_baseline: excursion.returned_to_baseline,
                },
            },
        }
    }

    pub(super) fn fix(&self) -> FixRef {
        self.fix
    }

    pub(super) fn show(&self, ui: &mut egui::Ui) {
        ui.strong(match self.cause {
            FormattedCause::Baseline => OFF_SCALE_BASELINE_TITLE,
            FormattedCause::Excursion { .. } => EXCURSION_TITLE,
        });
        if let Some(track) = &self.track {
            ui.label(track);
        }
        ui.label(format!("GPS epoch {}", self.gps_time));
        ui.label(format!("System timestamp {}", self.sys_time));
        ui.separator();
        ui.label(format!("Offset {}", self.offset));
        let FormattedCause::Excursion {
            baseline,
            samples,
            returned_to_baseline,
        } = &self.cause
        else {
            ui.separator();
            ui.label(
                "Every fix of this recording is marked at the edge. Zoom the y-axis out to \
                 draw the offset in place.",
            );
            return;
        };
        ui.label(format!("Track baseline {baseline}"));
        ui.separator();
        let span = format!(
            "{samples} {}",
            gt_fmt::pluralize(*samples, "sample", "samples")
        );
        ui.label(if *returned_to_baseline {
            format!("The offset left the track's baseline for {span} and returned.")
        } else {
            format!(
                "The offset left the track's baseline for {span}, and the recording ends there."
            )
        });
    }
}

/// The maximal stretches of `points` with no held-back sample between two
/// consecutive ones.  `held_back` holds the times of the held-back samples in
/// ascending order, which this walks alongside `points` in one pass.
fn stretches_between_held_back_samples(
    points: &[PlotPoint],
    held_back: impl Iterator<Item = f64>,
) -> impl Iterator<Item = &[PlotPoint]> {
    let mut held_back = held_back.peekable();
    let mut pairs = points.iter().zip(points.iter().skip(1)).enumerate();
    let mut start = 0;
    std::iter::from_fn(move || {
        if start >= points.len() {
            return None;
        }
        for (index, (before, after)) in pairs.by_ref() {
            while held_back.peek().is_some_and(|&t| t <= before.x) {
                held_back.next();
            }
            if held_back.peek().is_some_and(|&t| t < after.x) {
                let stretch = points.get(start..=index);
                start = index + 1;
                return stretch;
            }
        }
        let stretch = points.get(start..);
        start = points.len();
        stretch
    })
}

/// The times of the samples the plot holds off the clock offset line over
/// `x_range`, ascending, from the first run reaching into it to the last run
/// starting inside it.
///
/// A run outside `x_range` cuts no line drawn over it, and the binary search
/// keeps the runs before the view out of the frame's work.
///
/// A track whose baseline is off-scale has no line to cut: every one of its
/// samples is held back, and [`TrackSeries::clock_delta_ms`] has no points at
/// all.
fn held_back_times_within<'a>(
    placement: &'a ClockOffsetPlacement,
    fix_range: &'a Range<usize>,
    x_range: RangeInclusive<f64>,
) -> impl Iterator<Item = f64> + 'a {
    let excursions = match placement {
        ClockOffsetPlacement::BaselineOnScale(excursions) => excursions.as_slice(),
        ClockOffsetPlacement::BaselineOffScale(_) => &[],
    };
    let start =
        excursions.partition_point(|excursion| excursion.samples.last().index < fix_range.start);
    let end =
        excursions.partition_point(|excursion| excursion.samples.first().index < fix_range.end);
    let excursions = excursions.get(start..end).unwrap_or_default();
    let (x_min, x_max) = (*x_range.start(), *x_range.end());
    let reaching_in = excursions.partition_point(|excursion| {
        samples_in_fix_range(&excursion.samples, fix_range)
            .last()
            .is_none_or(|sample| sample.t < x_min)
    });
    excursions
        .iter()
        .skip(reaching_in)
        .map(move |excursion| samples_in_fix_range(&excursion.samples, fix_range))
        .take_while(move |samples| samples.first().is_some_and(|sample| sample.t <= x_max))
        .flat_map(|samples| samples.iter().map(|sample| sample.t))
}

pub(super) fn samples_by_fix_run<'a>(
    samples: &'a [ExcursionSample],
    fix_runs: &'a [FixMetricRun],
) -> impl Iterator<Item = (&'a FixMetricRun, &'a [ExcursionSample])> {
    let range = samples
        .first()
        .zip(samples.last())
        .map(|(first, last)| (first.index, last.index));
    let start = range.map_or(fix_runs.len(), |(first_index, _)| {
        fix_runs.partition_point(|run| run.fix_range.end <= first_index)
    });
    let last_index = range.map_or(0, |(_, last)| last);
    fix_runs
        .iter()
        .skip(start)
        .take_while(move |run| run.fix_range.start <= last_index)
        .filter_map(move |run| {
            let slice = samples_in_fix_range(samples, &run.fix_range);
            (!slice.is_empty()).then_some((run, slice))
        })
}

fn samples_in_fix_range<'a>(
    samples: &'a [ExcursionSample],
    range: &Range<usize>,
) -> &'a [ExcursionSample] {
    if samples
        .first()
        .zip(samples.last())
        .is_some_and(|(first, last)| first.index >= range.start && last.index < range.end)
    {
        return samples;
    }
    let start = samples.partition_point(|sample| sample.index < range.start);
    let end = samples.partition_point(|sample| sample.index < range.end);
    samples.get(start..end).unwrap_or_default()
}

/// Where the plot draws `sample`: at its own offset while the visible range
/// holds it, at the near edge while it does not.
fn placed_point(sample: &ExcursionSample, y: VisibleYRange) -> (Placement, PlotPoint) {
    let value = sample.offset_ms as f64;
    let placement = Placement::resolve(value, y);
    (
        placement,
        PlotPoint::new(sample.t, placement.place(value, y)),
    )
}

/// Where the glyph for a marker at `at` is drawn whole: the marker's own
/// position, held a half glyph inside the left and the right boundary of the
/// plot rect, as [`Placement::place`] insets one at the top or the bottom
/// edge.
///
/// Written as a maximum and then a minimum because `f32::clamp` panics where
/// the plot rect is narrower than a glyph.
fn glyph_center(transform: &PlotTransform, at: PlotPoint) -> Pos2 {
    let frame = transform.frame();
    let center = transform.position_from_point(&at);
    Pos2::new(
        center
            .x
            .max(frame.left() + MARKER_HALF_WIDTH)
            .min(frame.right() - MARKER_HALF_WIDTH),
        center.y,
    )
}

/// The first marker of every run of markers within [`MARKER_MIN_SPACING_PX`] of
/// each other, given `screen_x` for one sample's plot x. `samples` is in
/// ascending x and `screen_x` is monotonically non-decreasing in x.
fn spaced_markers(
    samples: &[ExcursionSample],
    y: VisibleYRange,
    screen_x: impl Fn(f64) -> f32,
) -> Vec<(Placement, PlotPoint)> {
    let mut drawn = Vec::new();
    let mut cursor = 0;
    while let Some(sample) = samples.get(cursor) {
        let (placement, at) = placed_point(sample, y);
        let last_x = screen_x(at.x);
        drawn.push((placement, at));
        let rest = samples.get(cursor + 1..).unwrap_or_default();
        let step = rest.partition_point(|next| screen_x(next.t) - last_x < MARKER_MIN_SPACING_PX);
        cursor += 1 + step;
    }
    drawn
}

/// Format a Unix-millisecond timestamp, or an empty string when it is out of
/// range for a date.
fn format_ms(ms: i64, fmt: &str) -> String {
    Timestamp::from_millisecond(ms)
        .map(|dt| dt.strftime(fmt).to_string())
        .unwrap_or_default()
}

/// Half-width of a marker glyph, in points.
const MARKER_HALF_WIDTH: f32 = ANOMALY_MARKER_RADIUS;

/// Width of a connector between a marker and what it joins.
const CONNECTOR_WIDTH: f32 = 1.0;

/// Radius of the dot drawn for a stretch of one sample, as a multiple of the
/// line width.  egui_plot draws a one-point line as a dot of half the line
/// width, which is under a pixel across at the widths this plot offers.
const LONE_SAMPLE_RADIUS_MULTIPLE: f32 = 1.5;

/// Screen distance below which two markers overlap into one glyph, in points.
/// The drawn markers are spaced by this much: a whole track goes off-scale at
/// once.  Every sample stays a hover target.
const MARKER_MIN_SPACING_PX: f32 = 2.0 * MARKER_HALF_WIDTH;

const EXCURSION_TITLE: &str = "Clock offset excursion";
const OFF_SCALE_BASELINE_TITLE: &str = "Clock offset off the plot's scale";

#[cfg(test)]
mod tests {
    use std::iter;

    use egui::{RawInput, Rect, Vec2};
    use egui_plot::{Plot, PlotBounds};
    use gt_types::{FileIdx, TrackIdx};
    use jiff::SignedDuration;
    use vec1::{Vec1, vec1};

    use super::*;
    use crate::{AnalysisConfig, series};

    /// The `gnss.h5.gtd` sample: a steady −234 ms offset, and this one carrying
    /// the whole 1 h 09 m recording gap.
    fn excursion() -> ClockOffsetExcursion {
        ClockOffsetExcursion {
            samples: vec1![ExcursionSample {
                index: 8207,
                t: T,
                offset_ms: -4_127_054,
            }],
            baseline_ms: -234,
            returned_to_baseline: true,
        }
    }

    /// A sample `index` seconds after [`T`], with `offset_ms` of clock offset.
    fn sample(index: usize, offset_ms: i64) -> ExcursionSample {
        ExcursionSample {
            index,
            t: T + index as f64,
            offset_ms,
        }
    }

    /// A run of `samples`, all of it inside the visible x range, against a
    /// clock offset line of `line` points at the baseline, one per second
    /// from [`T`].
    fn run_over_a_line<'a>(
        samples: &'a [ExcursionSample],
        line: &'a [PlotPoint],
    ) -> RunPlacement<'a> {
        RunPlacement {
            samples,
            visible: 0..samples.len(),
            line,
            y: VISIBLE_Y,
        }
    }

    /// The line the tracks below hold at their baseline, one point per second
    /// from [`T`] over `secs`, skipping the seconds `run` covers.
    fn baseline_line(secs: Range<usize>, run: Range<usize>) -> Vec<PlotPoint> {
        secs.filter(|index| !run.contains(index))
            .map(|index| PlotPoint::new(T + index as f64, 0.0))
            .collect()
    }

    /// The view the paint cases draw under: [`FRAME`] points showing ten
    /// seconds from [`T`] over [`VISIBLE_Y`].
    fn paint_transform() -> PlotTransform {
        PlotTransform::new(
            Rect::from_min_size(Pos2::ZERO, FRAME),
            PlotBounds::from_min_max([T, VISIBLE_Y.min], [T + 10.0, VISIBLE_Y.max]),
            false,
        )
    }

    fn painted(runs: Vec<DrawnRun>) -> Vec<Shape> {
        let mut shapes = Vec::new();
        OffScaleMarkers {
            runs,
            color: Color32::WHITE,
        }
        .paint(&paint_transform(), &mut shapes);
        shapes
    }

    fn connectors(shapes: &[Shape]) -> Vec<[Pos2; 2]> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                Shape::LineSegment { points, .. } => Some(*points),
                _ => None,
            })
            .collect()
    }

    /// The bounding box of each glyph the paint drew, in the order it drew
    /// them.
    fn glyph_bounds(shapes: &[Shape]) -> Vec<Rect> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                Shape::Path(path) => Some(Rect::from_points(&path.points)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_run_is_joined_to_the_line_point_on_either_side_of_it() {
        let samples = [sample(2, 500_000), sample(3, 500_000)];
        let line = baseline_line(0..6, 2..4);

        let run = run_over_a_line(&samples, &line);

        assert_eq!(run.entry(), Some(PlotPoint::new(T + 1.0, 0.0)));
        assert_eq!(run.exit(), Some(PlotPoint::new(T + 4.0, 0.0)));
    }

    #[test]
    fn a_run_that_the_recording_ends_inside_has_no_connector_after_it() {
        let samples = [sample(4, 500_000), sample(5, 500_000)];
        let line = baseline_line(0..6, 4..6);

        let run = run_over_a_line(&samples, &line);

        assert_eq!(run.entry(), Some(PlotPoint::new(T + 3.0, 0.0)));
        assert_eq!(run.exit(), None);
    }

    /// Every sample of a track whose baseline is off-scale is a marker. Those
    /// markers join to each other alone.
    #[test]
    fn a_run_with_no_line_beside_it_has_no_connector_at_either_end() {
        let samples = [sample(0, 500_000), sample(1, 500_000)];

        let run = run_over_a_line(&samples, &[]);

        assert_eq!(run.entry(), None);
        assert_eq!(run.exit(), None);
    }

    #[test]
    fn no_connector_reaches_a_line_point_outside_the_visible_y_range() {
        let samples = [sample(2, 500_000)];
        let line = [
            PlotPoint::new(T + 1.0, -4_000.0),
            PlotPoint::new(T + 3.0, 0.0),
        ];

        let run = run_over_a_line(&samples, &line);

        assert_eq!(run.entry(), None);
        assert_eq!(run.exit(), Some(PlotPoint::new(T + 3.0, 0.0)));
    }

    /// The connectors reach the run's own samples beyond either boundary, each
    /// at the edge its markers sit at: the view starts and ends inside the
    /// run.
    #[test]
    fn a_run_wider_than_the_view_joins_its_own_samples_beyond_it() {
        let samples = [sample(0, 500_000), sample(1, 500_000), sample(2, 500_000)];
        let run = RunPlacement {
            samples: &samples,
            visible: 1..2,
            line: &[],
            y: VISIBLE_Y,
        };

        let edge = VISIBLE_Y.max - (VISIBLE_Y.max - VISIBLE_Y.min) * EDGE_MARKER_INSET;
        assert_eq!(run.entry(), Some(PlotPoint::new(T, edge)));
        assert_eq!(run.exit(), Some(PlotPoint::new(T + 2.0, edge)));
    }

    #[test]
    fn a_painted_run_connects_the_line_through_every_marker_of_the_run() {
        let markers = vec![
            (Placement::OffScaleAbove, PlotPoint::new(T + 2.0, 97.0)),
            (Placement::OffScaleAbove, PlotPoint::new(T + 3.0, 97.0)),
        ];

        let shapes = painted(vec![DrawnRun {
            markers,
            entry: Some(PlotPoint::new(T + 1.0, 0.0)),
            exit: Some(PlotPoint::new(T + 4.0, 0.0)),
        }]);

        let transform = paint_transform();
        let connectors = connectors(&shapes);
        let [entry, along, exit] = connectors.as_slice() else {
            panic!("expected three connectors, got {}", connectors.len());
        };
        assert_eq!(
            entry[0],
            transform.position_from_point(&PlotPoint::new(T + 1.0, 0.0)),
            "the first connector starts at the line point before the run"
        );
        assert_eq!(entry[1], along[0], "the entry ends at the first marker");
        assert_eq!(along[1], exit[0], "the exit starts at the last marker");
        assert_eq!(
            exit[1],
            transform.position_from_point(&PlotPoint::new(T + 4.0, 0.0)),
            "the last connector ends at the line point after the run"
        );
        assert!(
            entry[0].y > entry[1].y,
            "the connector runs up to the marker at the top edge, from {:?} to {:?}",
            entry[0],
            entry[1]
        );
    }

    #[test]
    fn a_marker_at_a_boundary_is_drawn_whole_inside_the_plot_area() {
        const EDGE_Y: f64 = 97.0;
        let transform = paint_transform();
        let frame = *transform.frame();

        let shapes = painted(vec![DrawnRun {
            markers: vec![
                (Placement::OffScaleAbove, PlotPoint::new(T, EDGE_Y)),
                (Placement::OffScaleAbove, PlotPoint::new(T + 10.0, EDGE_Y)),
            ],
            entry: None,
            exit: None,
        }]);

        let center_y = transform.position_from_point(&PlotPoint::new(T, EDGE_Y)).y;
        let glyph_around = |x: f32| {
            Rect::from_min_max(
                Pos2::new(x - MARKER_HALF_WIDTH, center_y - MARKER_HALF_WIDTH),
                Pos2::new(x + MARKER_HALF_WIDTH, center_y + MARKER_HALF_WIDTH),
            )
        };
        assert_eq!(
            glyph_bounds(&shapes),
            vec![
                glyph_around(frame.left() + MARKER_HALF_WIDTH),
                glyph_around(frame.right() - MARKER_HALF_WIDTH),
            ]
        );
    }

    #[rstest::rstest]
    #[case::below(-4_127_054.0, Placement::OffScaleBelow)]
    #[case::above(500.0, Placement::OffScaleAbove)]
    #[case::inside(-220.0, Placement::InView)]
    #[case::on_the_edge(-300.0, Placement::InView)]
    fn placement_follows_the_visible_range(#[case] value: f64, #[case] expected: Placement) {
        let y = VisibleYRange {
            min: -300.0,
            max: -100.0,
        };

        assert_eq!(Placement::resolve(value, y), expected);
    }

    #[test]
    fn markers_closer_than_a_glyph_width_draw_as_one() {
        let samples: Vec<ExcursionSample> = (0..10)
            .map(|index| ExcursionSample {
                index,
                t: T + index as f64,
                offset_ms: 0,
            })
            .collect();

        // Every third marker clears the spacing of eight, at three points of
        // screen per second.
        let drawn = spaced_markers(
            &samples,
            VisibleYRange {
                min: -1.0,
                max: 1.0,
            },
            |t| ((t - T) * 3.0) as f32,
        );

        assert_eq!(drawn.len(), 4);
    }

    #[test]
    fn off_scale_baseline_splits_runs_and_hovers_after_a_backward_time_step() {
        let base = Timestamp::from_second(T as i64).expect("valid timestamp");
        let host_ahead = SignedDuration::from_hours(48);
        let mut points = gt_test_utils::fixtures::nav_points_with_a_host_clock_from(
            base + SignedDuration::from_secs(100),
            5,
            1,
            host_ahead,
        );
        points.extend(gt_test_utils::fixtures::nav_points_with_a_host_clock_from(
            base + SignedDuration::from_secs(10),
            5,
            1,
            host_ahead,
        ));
        let file =
            gt_test_utils::loaded_file_with_tracks(vec![gt_test_utils::loaded_track_with_points(
                points,
            )]);
        let track_series = &series::build_file_series(&file, AnalysisConfig::default())[0];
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
        let viewport = ClockOffsetViewport {
            x_min: T,
            x_max: T + 120.0,
            available,
            metric_vis: &metric_vis,
            dark_mode: false,
        };
        let ctx = egui::Context::default();
        let raw_input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, FRAME)),
            ..RawInput::default()
        };
        let target_x = T + 12.0;
        let edge_y = VISIBLE_Y.min + (VISIBLE_Y.max - VISIBLE_Y.min) * EDGE_MARKER_INSET;
        let mut hovered = false;
        let mut split_x = 0.0_f32;
        let mut output = ctx.run_ui(raw_input, |ui| {
            Plot::new("clock_offset_backward_step")
                .width(FRAME.x)
                .height(FRAME.y)
                .default_x_bounds(T, T + 120.0)
                .default_y_bounds(VISIBLE_Y.min, VISIBLE_Y.max)
                .show(ui, |plot_ui| {
                    let mut nearest = NearestHoverLabel::default();
                    let pointer = Some(plot_ui.screen_from_plot(PlotPoint::new(target_x, edge_y)));
                    split_x = plot_ui.screen_from_plot(PlotPoint::new(T + 50.0, edge_y)).x;
                    add_off_scale_clock_offsets(
                        plot_ui,
                        TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                        track_series,
                        None,
                        viewport,
                        pointer,
                        &mut nearest,
                    );
                    hovered = nearest.has_candidate();
                });
        });
        output.textures_delta.clear();

        assert!(hovered, "hover must resolve samples after a backward step");
        let glyph_xs: Vec<f32> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Path(path) => Some(Rect::from_points(&path.points).center().x),
                _ => None,
            })
            .collect();
        assert!(
            glyph_xs.iter().any(|&x| x < split_x),
            "post-step run must draw glyphs left of {split_x}, got {glyph_xs:?}"
        );
        assert!(
            glyph_xs.iter().any(|&x| x > split_x),
            "pre-step run must draw glyphs right of {split_x}, got {glyph_xs:?}"
        );
    }

    /// The hover reports the sample's real offset and the host stamp it implies,
    /// not the clamped edge value the marker is drawn at.
    #[test]
    fn the_hover_reports_the_true_offset_and_system_stamp() {
        let excursion = excursion();
        let sample = *excursion.peak();
        let hover = ClockOffsetHover::new(
            FixRef::new(
                TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                PointIdx::new(sample.index),
            ),
            Some("ride.gtd"),
            sample,
            OffScaleCause::Excursion(&excursion),
        );
        assert_eq!(hover.gps_time, "12:00:00");
        assert_eq!(hover.sys_time, "13:08:47.054");
        assert_eq!(hover.offset, "\u{2212}1h8m47s");
        assert_eq!(
            hover.cause,
            FormattedCause::Excursion {
                baseline: "\u{2212}234ms".to_owned(),
                samples: 1,
                returned_to_baseline: true,
            }
        );
        assert_eq!(hover.track.as_deref(), Some("ride.gtd"));
    }

    /// The hover states the date of each clock: a host clock left at its
    /// power-on default stamps every fix decades from the receiver's epoch.
    #[test]
    fn the_hover_of_an_off_scale_baseline_dates_both_clocks() {
        const OFFSET_MS: i64 = 1_767_225_600_000;
        let sample = ExcursionSample {
            index: 0,
            t: T,
            offset_ms: OFFSET_MS,
        };

        let hover = ClockOffsetHover::new(
            FixRef::new(
                TrackRef::new(FileIdx::new(0), TrackIdx::new(0)),
                PointIdx::new(sample.index),
            ),
            None,
            sample,
            OffScaleCause::Baseline,
        );

        assert_eq!(hover.gps_time, "2024-01-15 12:00:00 UTC");
        assert_eq!(hover.sys_time, "1968-01-15 12:00:00.000 UTC");
        assert_eq!(hover.cause, FormattedCause::Baseline);
    }

    /// The clock offset line of a track whose samples at `held_back` seconds
    /// the plot holds off it, and the times of those samples.
    fn line_holding_back(held_back: &[usize]) -> (Vec<PlotPoint>, Vec<f64>) {
        let points = (0..LINE_SECONDS)
            .filter(|second| !held_back.contains(second))
            .map(line_point)
            .collect();
        let times = held_back.iter().map(|&second| T + second as f64).collect();
        (points, times)
    }

    /// The line point of the sample `second` seconds after [`T`].
    fn line_point(second: usize) -> PlotPoint {
        PlotPoint::new(T + second as f64, 0.0)
    }

    /// A run reaching into the drawn range of the line is walked whole, the
    /// samples it holds outside that range included. A run outside the range
    /// cuts nothing there and is skipped.
    #[rstest::rstest]
    #[case::a_run_before_the_range(&[&[1, 2][..]], vec![])]
    #[case::a_run_reaching_in_over_the_start(&[&[5, 6, 7, 8][..]], vec![5, 6, 7, 8])]
    #[case::a_run_inside_the_range(&[&[8, 9][..]], vec![8, 9])]
    #[case::a_run_reaching_out_over_the_end(&[&[11, 12, 13, 14][..]], vec![11, 12, 13, 14])]
    #[case::a_run_after_the_range(&[&[20, 21][..]], vec![])]
    #[case::a_range_between_two_runs(&[&[1, 2][..], &[8, 9], &[20, 21]], vec![8, 9])]
    fn every_run_reaching_into_the_drawn_range_is_walked(
        #[case] runs: &[&[usize]],
        #[case] expected_seconds: Vec<usize>,
    ) {
        let placement = ClockOffsetPlacement::BaselineOnScale(
            runs.iter()
                .map(|&seconds| excursion_over(seconds))
                .collect(),
        );
        let x_range = (T + DRAWN_RANGE_SECONDS.start as f64)..=(T + DRAWN_RANGE_SECONDS.end as f64);

        let times: Vec<f64> = held_back_times_within(&placement, &(0..30), x_range).collect();

        let expected: Vec<f64> = expected_seconds
            .iter()
            .map(|&second| T + second as f64)
            .collect();
        assert_eq!(times, expected);
    }

    #[test]
    fn a_clock_offset_line_uses_excursion_times_from_its_fix_run() {
        let mut excursion = excursion_over(&[5, 6, 7, 8]);
        excursion.samples[2].t = T + 4.0;
        excursion.samples[3].t = T + 5.0;
        let placement = ClockOffsetPlacement::BaselineOnScale(vec![excursion]);
        let window = T..=T + 9.0;
        let first: Vec<_> = held_back_times_within(&placement, &(0..7), window.clone()).collect();
        let second: Vec<_> = held_back_times_within(&placement, &(7..10), window).collect();
        assert_eq!(first, [T + 5.0, T + 6.0]);
        assert_eq!(second, [T + 4.0, T + 5.0]);
    }

    /// A run over the samples at `seconds`, each an hour off a baseline of
    /// nothing.
    fn excursion_over(seconds: &[usize]) -> ClockOffsetExcursion {
        const AN_HOUR_MS: i64 = 3_600_000;
        let samples: Vec<ExcursionSample> = seconds
            .iter()
            .map(|&second| sample(second, AN_HOUR_MS))
            .collect();
        ClockOffsetExcursion {
            samples: Vec1::try_from_vec(samples).expect("a run holds a sample"),
            baseline_ms: 0,
            returned_to_baseline: true,
        }
    }

    #[rstest::rstest]
    #[case::nothing_held_back(&[], vec![vec![0, 1, 2, 3, 4, 5]])]
    #[case::a_run_between_two_samples(&[2, 3], vec![vec![0, 1], vec![4, 5]])]
    #[case::one_sample_between_two_runs(&[1, 2, 4, 5], vec![vec![0], vec![3]])]
    #[case::a_run_the_track_opens_with(&[0, 1], vec![vec![2, 3, 4, 5]])]
    #[case::a_run_the_track_ends_with(&[4, 5], vec![vec![0, 1, 2, 3]])]
    fn the_line_is_cut_at_every_held_back_run(
        #[case] held_back: &[usize],
        #[case] expected_seconds: Vec<Vec<usize>>,
    ) {
        let (points, times) = line_holding_back(held_back);

        let stretches: Vec<Vec<PlotPoint>> =
            stretches_between_held_back_samples(&points, times.iter().copied())
                .map(<[PlotPoint]>::to_vec)
                .collect();

        let expected: Vec<Vec<PlotPoint>> = expected_seconds
            .iter()
            .map(|seconds| seconds.iter().map(|&second| line_point(second)).collect())
            .collect();
        assert_eq!(stretches, expected);
    }

    /// 2024-01-15 12:00:00 UTC, the x of the excursion sample.
    const T: f64 = 1_705_320_000.0;

    /// The plot area the paint cases draw into, in points.
    const FRAME: Vec2 = Vec2::new(700.0, 400.0);

    /// The y range the paint cases show, in milliseconds of offset.
    const VISIBLE_Y: VisibleYRange = VisibleYRange {
        min: -100.0,
        max: 100.0,
    };

    /// The line runs from [`T`] over this many seconds, one sample a second.
    const LINE_SECONDS: usize = 6;

    /// The drawn range of the line the cases walk against, in seconds
    /// from [`T`].
    const DRAWN_RANGE_SECONDS: Range<usize> = 7..13;
}
