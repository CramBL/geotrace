//! Query evaluation over per-point metric providers.
//!
//! Values flow in base units (see `crate::unit`). Missing values poison the
//! surrounding point or window to "no match" and are reported per metric in
//! the run summary - nothing is interpolated or silently skipped.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::iter;
use std::mem;
use std::ops::{ControlFlow, Range};

use gt_types::{TrackRef, VelocitySample, channel};
use strum::{EnumCount as _, VariantArray as _};

use crate::ast::{Func, ParamName};
use crate::check::{
    AggSource, AggregateColumn, ArithOp, CExpr, CheckedQuery, CheckedSource, CmpOp, TableColumn,
    Window,
};
use crate::metric::QueryMetric;
use crate::wrap::{CircularStdFold, DeltaEndpoints, WrapPeriod};

/// A channel's samples over a time span: row-major values in the evaluator's
/// base units, `columns` per row. A scalar channel has one column. A vector
/// channel has one column per component (`@accel.x` is column 0). Empty when
/// the channel is unknown or has no samples in the span.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChannelSamples {
    /// Row-major values, `columns` per row.
    pub values: Vec<f64>,
    /// Values per row: 1 for a scalar channel, the component count otherwise.
    pub columns: usize,
}

impl ChannelSamples {
    fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The rows, each a slice of `columns` component values.
    fn rows(&self) -> impl Iterator<Item = &[f64]> {
        // `chunks_exact` panics on a zero size and silently drops a trailing
        // partial row, so guard the size and assert the row-major contract
        // (mirrors `Channel::slice_time_range`).
        let columns = self.columns.max(1);
        debug_assert_eq!(
            self.values.len() % columns,
            0,
            "channel samples must be a whole number of rows"
        );
        self.values.chunks_exact(columns)
    }
}

/// A channel's sample timeline, for a query whose source is that channel: each
/// sample's time (seconds) and its row of component values, in base units.
/// `times.len()` is the sample count. `values` is row-major with `columns` per
/// row (one for a scalar channel). Empty when the channel is unknown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChannelTimeline {
    pub times: Vec<f64>,
    pub values: Vec<f64>,
    pub columns: usize,
}

impl ChannelTimeline {
    /// The `index`-th sample's row of component values, or `None` past the end.
    fn row(&self, index: usize) -> Option<&[f64]> {
        let columns = self.columns.max(1);
        self.values.get(index * columns..(index + 1) * columns)
    }

    /// One sample's value for one component, or `None` past either end.
    pub fn value(&self, sample: usize, component: usize) -> Option<f64> {
        self.row(sample)?.get(component).copied()
    }

    /// The samples in `rows` as a timeline of their own, empty for a range that
    /// runs past the end. The samples an aggregate reduced over a match of a
    /// channel source are this range of its source timeline.
    pub fn slice_rows(&self, rows: Range<usize>) -> Self {
        let columns = self.columns.max(1);
        let values = self
            .values
            .get(rows.start * columns..rows.end * columns)
            .unwrap_or_default();
        Self {
            times: self.times.get(rows).unwrap_or_default().to_vec(),
            values: values.to_vec(),
            columns: self.columns,
        }
    }
}

/// Per-point metric access for one track.
///
/// Values are in the evaluator's base units: degrees, meters, m/s, m/s2,
/// seconds (timestamps as Unix seconds), 0-1 fractions for ratios, and
/// events per second for rates. `None` means the point has no value for the
/// metric. `accel` is derived by the evaluator itself and never requested
/// from a provider.
pub trait MetricProvider {
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn value(&self, metric: QueryMetric, index: usize) -> Option<f64>;

    /// Whether `index` may fall in a match. A provider that filters points out
    /// of the run returns `false` for one it filtered: a window marks only the
    /// points this returns `true` for, whatever the window's predicate read.
    /// Providers that filter nothing use the default.
    fn point_can_match(&self, _index: usize) -> bool {
        true
    }

    /// A channel's own samples whose timestamp lands in the closed span
    /// `[t_lo, t_hi]` (seconds), in timestamp order, as row-major values with
    /// one column per component (one column for a scalar channel). A provider
    /// whose samples are stored in another order orders them here, since
    /// `first`, `last` and `delta` read the order this returns. Values are in the evaluator's
    /// base units, like [`value`](Self::value) - the provider converts from the
    /// channel's stored unit. An unknown channel or a span with no samples
    /// yields empty samples. Providers with no channels use the default.
    fn channel_span(&self, _name: &str, _t_lo: f64, _t_hi: f64) -> ChannelSamples {
        ChannelSamples::default()
    }

    /// Stream each sample row of channel `name` inside `span` in timestamp
    /// order, stopping when `visit` breaks. Returns `true` when at least one
    /// sample fell in `span`.
    ///
    /// The default reads from [`channel_span`](Self::channel_span).
    fn visit_channel_span(
        &self,
        name: &str,
        span: TimeSpan,
        mut visit: impl FnMut(&[f64]) -> ControlFlow<()>,
    ) -> bool {
        let (lo, hi) = span.bounds();
        let samples = self.channel_span(name, lo, hi);
        if samples.is_empty() {
            return false;
        }
        for row in samples.rows() {
            if visit(row).is_break() {
                break;
            }
        }
        true
    }

    /// The samples of channel `name` that a channel-source query evaluates
    /// over. A provider that filters samples out of the run leaves them out
    /// here. Values are in base units. An unknown channel yields an empty
    /// timeline. Providers with no channels use the default.
    fn channel_timeline(&self, _name: &str) -> ChannelTimeline {
        ChannelTimeline::default()
    }
}

/// One track to run a query over.
pub struct TrackInput<'a, P: MetricProvider> {
    pub track: TrackRef,
    pub provider: &'a P,
}

// Hand-written so `Clone`/`Copy` hold for any `P`: the provider is a shared
// reference (always `Copy`), so neither needs `P: Clone`/`P: Copy`.
impl<P: MetricProvider> Clone for TrackInput<'_, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<P: MetricProvider> Copy for TrackInput<'_, P> {}

/// Matches of one track: maximal runs of consecutive matched point indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackMatches {
    pub track: TrackRef,
    pub ranges: Vec<Range<usize>>,
}

/// Counts reported after a run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSummary {
    pub match_count: usize,
    pub tracks_with_matches: usize,
    /// Points that fell inside a match, summed over tracks.
    pub matched_points: usize,
    /// Timeline entries evaluated, summed over tracks: nav points for a points
    /// source, samples for a channel source - the denominator for the keep/hide
    /// "N of M points" summary.
    pub total_points: usize,
    /// Windows (or points, without a window) skipped per missing metric.
    pub skipped: BTreeMap<QueryMetric, usize>,
    /// Windows skipped per channel that had no samples in the window's span.
    pub skipped_channels: BTreeMap<String, usize>,
    /// Skips from a value that is NaN or infinite: undefined arithmetic, or a
    /// channel sample the file recorded that way. Counted apart from
    /// [`Self::skipped`]: no metric can be blamed for them.
    pub skipped_non_finite: usize,
    /// Tracks with no value at all for a referenced metric (no snap run, a run
    /// that left every point unsnapped, an eph-less receiver). Point-level
    /// skips land in [`Self::skipped`]. Counted by value, not by cause: the
    /// summary must not claim "never snapped" for a run that produced nothing.
    pub tracks_without: BTreeMap<QueryMetric, usize>,
    /// Tracks whose provider served a timeline with no room for one full
    /// window.
    pub tracks_with_no_room_for_the_window: usize,
    /// Declared `with` parameters no referenced metric needs.
    pub unused_params: Vec<ParamName>,
}

/// Everything a run produces. Rendering is the caller's job.
#[derive(Debug, Clone, PartialEq)]
pub struct RunOutput {
    pub matches: Vec<TrackMatches>,
    /// The match table's columns, in table order.
    /// [`AggregateColumn::value_over_match`] values an aggregate column.
    pub columns: Vec<TableColumn>,
    pub summary: RunSummary,
}

pub fn run<P: MetricProvider>(query: &CheckedQuery, tracks: &[TrackInput<'_, P>]) -> RunOutput {
    let never = || false;
    run_cancellable(query, tracks, &never).unwrap_or_else(|| RunOutput {
        // Unreachable: the cancel check above never fires.
        matches: Vec::new(),
        columns: query.columns().to_vec(),
        summary: RunSummary::default(),
    })
}

/// Like [`run`], stopping early when `should_cancel` returns true. Returns
/// `None` on cancellation: partial results are never returned.
pub fn run_cancellable<P: MetricProvider>(
    query: &CheckedQuery,
    tracks: &[TrackInput<'_, P>],
    should_cancel: &impl Fn() -> bool,
) -> Option<RunOutput> {
    run_with_interval(query, tracks, should_cancel, CANCEL_CHECK_INTERVAL)
}

/// [`run_cancellable`] with the check interval exposed, so tests can cross
/// the interval boundary without a 4096-point fixture.
pub(crate) fn run_with_interval<P: MetricProvider>(
    query: &CheckedQuery,
    tracks: &[TrackInput<'_, P>],
    should_cancel: &impl Fn() -> bool,
    check_interval: usize,
) -> Option<RunOutput> {
    let mut summary = RunSummary {
        unused_params: query.unused_params().to_vec(),
        ..RunSummary::default()
    };
    let mut matches = Vec::new();

    for input in tracks {
        if should_cancel() {
            return None;
        }
        let eval = evaluate_track(query, input.provider, should_cancel, check_interval)?;
        for metric in absent_metrics(query.referenced_metrics(), input.provider) {
            *summary.tracks_without.entry(metric).or_insert(0) += 1;
        }
        // The timeline length is the matched mask's length: nav points for a
        // points source, samples for a channel source.
        summary.total_points += eval.matched.len();
        summary.absorb(&eval);
        let ranges = ranges_from(&eval.matched);
        if !ranges.is_empty() {
            summary.tracks_with_matches += 1;
            summary.match_count += ranges.len();
            matches.push(TrackMatches {
                track: input.track,
                ranges,
            });
        }
    }

    Some(RunOutput {
        matches,
        columns: query.columns().to_vec(),
        summary,
    })
}

impl AggregateColumn {
    /// This column's value over one match, reduced over the match's own extent.
    /// On a points source that extent is the nav points in `rows`. On a channel
    /// source it is the channel samples in `rows`.
    ///
    /// `None` for an empty match. `None` too when the aggregate reduces a
    /// missing or non-finite value.
    pub fn value_over_match<P: MetricProvider>(
        &self,
        provider: &P,
        rows: Range<usize>,
    ) -> Option<f64> {
        if rows.is_empty() {
            return None;
        }
        match &self.source {
            CheckedSource::Points => {
                let mut ctx = Ctx::new(provider);
                // The channel span is the closed time extent of the match's
                // points, as a count window's is.
                let span = if self.expr.references_channel() {
                    TimeSpan::covering(
                        rows.clone()
                            .filter_map(|index| ctx.raw(QueryMetric::Time, index)),
                    )
                } else {
                    None
                };
                let window = WindowScope {
                    start: rows.start,
                    end: rows.end,
                    span,
                };
                eval_num(&mut ctx, &self.expr, Scope::Window(window))
            }
            CheckedSource::Channel(name) => {
                let timeline = provider.channel_timeline(name);
                self.value_over_channel_match(&timeline, rows)
            }
        }
    }

    /// This column's value over one channel-source match, reducing `rows` of
    /// `timeline`. Returns `None` when `rows` is empty or out of bounds, when
    /// this column is not a channel-source aggregate, or when the aggregate
    /// reduces a non-finite value.
    pub fn value_over_channel_match(
        &self,
        timeline: &ChannelTimeline,
        rows: Range<usize>,
    ) -> Option<f64> {
        if rows.is_empty() || !matches!(self.source, CheckedSource::Channel(_)) {
            return None;
        }
        let columns = timeline.columns.max(1);
        let start = rows.start.checked_mul(columns)?;
        let end = rows.end.checked_mul(columns)?;
        let values = timeline.values.get(start..end)?;
        let mut ctx = Ctx::new(&NoProvider);
        eval_num(
            &mut ctx,
            &self.expr,
            Scope::SampleWindow {
                rows: values,
                columns,
            },
        )
    }
}

struct NoProvider;

impl MetricProvider for NoProvider {
    fn len(&self) -> usize {
        0
    }

    fn value(&self, _metric: QueryMetric, _index: usize) -> Option<f64> {
        None
    }
}

/// One track's evaluation: which points matched, plus the skip counts. The
/// shared core of both the single-query [`run`] and the multi-query
/// [`crate::run_pipeline`], which runs it over each visible run.
pub(crate) struct TrackEval {
    /// One flag per provider point.
    pub matched: Vec<bool>,
    /// Windows (or points) skipped per missing metric.
    pub skipped: BTreeMap<QueryMetric, usize>,
    /// Windows skipped per channel with no samples in the span.
    pub skipped_channels: BTreeMap<String, usize>,
    pub skipped_non_finite: usize,
    pub no_room_for_the_window: bool,
}

impl RunSummary {
    /// Fold one track's evaluation into the running totals.
    fn absorb(&mut self, eval: &TrackEval) {
        self.matched_points += eval.matched.iter().filter(|m| **m).count();
        for (metric, count) in &eval.skipped {
            *self.skipped.entry(*metric).or_insert(0) += count;
        }
        for (channel, count) in &eval.skipped_channels {
            *self.skipped_channels.entry(channel.clone()).or_insert(0) += count;
        }
        self.skipped_non_finite += eval.skipped_non_finite;
        self.tracks_with_no_room_for_the_window += usize::from(eval.no_room_for_the_window);
    }
}

/// The referenced metrics `provider` has no value for at any point.
///
/// `accel` derives from velocity, so its presence is probed through velocity.
/// An empty provider reports nothing: there are no points the metric could
/// have been missing on.
pub(crate) fn absent_metrics(
    metrics: &[QueryMetric],
    provider: &impl MetricProvider,
) -> Vec<QueryMetric> {
    metrics
        .iter()
        .filter(|&&metric| {
            let probe = match metric {
                QueryMetric::Accel => QueryMetric::Velocity,
                other => other,
            };
            provider.len() > 0
                && (0..provider.len()).all(|index| provider.value(probe, index).is_none())
        })
        .copied()
        .collect()
}

/// Evaluate `query` over one provider, returning the matched mask and skips.
/// `None` only on cancellation. Windows and derived metrics are relative to
/// this provider, so running it over a [`crate::RunView`] gives gap-aware
/// evaluation for the pipeline.
pub(crate) fn evaluate_track(
    query: &CheckedQuery,
    provider: &impl MetricProvider,
    should_cancel: &impl Fn() -> bool,
    check_interval: usize,
) -> Option<TrackEval> {
    match query.source() {
        // The nav points are the timeline: iterate points, windows group points.
        CheckedSource::Points => evaluate_points(query, provider, should_cancel, check_interval),
        // A channel's own samples are the timeline: iterate samples, windows
        // group samples, and a match is a range of sample indices.
        CheckedSource::Channel(name) => {
            evaluate_channel_source(query, provider, name, should_cancel, check_interval)
        }
    }
}

/// Evaluate a points-source query: the timeline is the provider's nav points.
fn evaluate_points(
    query: &CheckedQuery,
    provider: &impl MetricProvider,
    should_cancel: &impl Fn() -> bool,
    check_interval: usize,
) -> Option<TrackEval> {
    let len = provider.len();
    let mut ctx = Ctx::new(provider);
    let mut matched = vec![false; len];
    let mut skips = Skips::default();
    let mut no_room_for_the_window = false;

    match query.window() {
        // A count window at anchor `start` spans the points `[start, start+n)`.
        // Too few points for even one full window means nothing can match.
        Some(Window::Count(n)) if len < n.get() => {
            no_room_for_the_window = true;
        }
        Some(Window::Count(n)) => {
            let needs_span = query.predicates.iter().any(CExpr::references_channel);
            // A backward time step moves a bound inside a window: each point's
            // time bounds the channel span of every window that holds it.
            let times: Vec<Option<f64>> = if needs_span {
                (0..len).map(|i| ctx.raw(QueryMetric::Time, i)).collect()
            } else {
                Vec::new()
            };
            for start in 0..=(len - n.get()) {
                if start % check_interval == 0 && should_cancel() {
                    return None;
                }
                let end = start + n.get();
                let span = if needs_span {
                    TimeSpan::covering(
                        times
                            .get(start..end)
                            .unwrap_or_default()
                            .iter()
                            .flatten()
                            .copied(),
                    )
                } else {
                    None
                };
                let window = WindowScope { start, end, span };
                apply_window(query, &mut ctx, &mut matched, &mut skips, window);
            }
        }
        Some(Window::Duration(secs)) => {
            no_room_for_the_window = duration_windows(
                query,
                &mut ctx,
                &mut matched,
                &mut skips,
                secs,
                should_cancel,
                check_interval,
            )?;
        }
        None => {
            for (index, slot) in matched.iter_mut().enumerate() {
                if index % check_interval == 0 && should_cancel() {
                    return None;
                }
                match verdict(query, &mut ctx, Scope::Point(index)) {
                    Some(true) => *slot = true,
                    Some(false) => {}
                    None => skips.record(&ctx),
                }
            }
        }
    }
    Some(skips.into_track_eval(matched, no_room_for_the_window))
}

/// Evaluate one window: mark the points of a match its provider offers, record
/// a skip on a poisoned window, do nothing on no-match.
fn apply_window<'a, P: MetricProvider>(
    query: &'a CheckedQuery,
    ctx: &mut Ctx<'a, P>,
    matched: &mut [bool],
    skips: &mut Skips<'a>,
    window: WindowScope,
) {
    match verdict(query, ctx, Scope::Window(window)) {
        Some(true) => {
            for index in window.start..window.end {
                if !ctx.provider.point_can_match(index) {
                    continue;
                }
                if let Some(slot) = matched.get_mut(index) {
                    *slot = true;
                }
            }
        }
        Some(false) => {}
        None => skips.record(ctx),
    }
}

/// Evaluate every `secs`-long duration window: at each anchor the contiguous
/// points whose time lands in `[t, t + secs)`, within the anchor's own
/// chronological run and requiring the full duration to fit in that run.
/// Returns `None` on cancellation, else whether no window fit.
fn duration_windows<'a, P: MetricProvider>(
    query: &'a CheckedQuery,
    ctx: &mut Ctx<'a, P>,
    matched: &mut [bool],
    skips: &mut Skips<'a>,
    secs: f64,
    should_cancel: &impl Fn() -> bool,
    check_interval: usize,
) -> Option<bool> {
    let len = matched.len();
    // Each point's time places a window's span. A nav point always has one.
    let times: Vec<Option<f64>> = (0..len).map(|i| ctx.raw(QueryMetric::Time, i)).collect();
    let mut any_fit = false;
    for run in channel::chronological_runs(times.iter().copied()) {
        // A run's last point is how far it reaches, and how far a window
        // anchored in it may reach: times never step backwards inside a run.
        let Some(run_reach) = run
            .end
            .checked_sub(1)
            .and_then(|last| times.get(last).copied().flatten())
        else {
            continue;
        };
        let mut end = run.start;
        for start in run.clone() {
            if start % check_interval == 0 && should_cancel() {
                return None;
            }
            let Some(t_start) = times.get(start).copied().flatten() else {
                continue;
            };
            // The full duration must fit inside the run: the points past a
            // backward time step are stamped in another stretch of wall clock,
            // and a window that declared a span reaching into them would hold
            // none of them.
            if t_start + secs > run_reach {
                continue;
            }
            any_fit = true;
            // `end` advances monotonically across anchors because timestamps
            // never decrease inside a run.
            let end_time = t_start + secs;
            end = end.max(start);
            while end < run.end
                && times
                    .get(end)
                    .copied()
                    .flatten()
                    .is_some_and(|t| t < end_time)
            {
                end += 1;
            }
            // The channel span is the window's declared time extent `[t_start,
            // t_start + secs]`. Gathering is closed at the top, differing from
            // the half-open point rule only at an exact-float boundary.
            let window = WindowScope {
                start,
                end,
                span: Some(TimeSpan {
                    lo: t_start,
                    hi: end_time,
                }),
            };
            apply_window(query, ctx, matched, skips, window);
        }
    }
    Some(!any_fit)
}

/// Evaluate a channel-source query: `name`'s own samples are the timeline, so a
/// match is a range of sample indices. Without a window each sample is judged on
/// its own row. A count window groups consecutive samples and a duration window
/// a time span, for the aggregates to reduce over.
fn evaluate_channel_source(
    query: &CheckedQuery,
    provider: &impl MetricProvider,
    name: &str,
    should_cancel: &impl Fn() -> bool,
    check_interval: usize,
) -> Option<TrackEval> {
    let timeline = provider.channel_timeline(name);
    let len = timeline.times.len();
    let mut ctx = Ctx::new(provider);
    let mut matched = vec![false; len];
    let mut skips = Skips::default();
    let mut no_room_for_the_window = false;

    match query.window() {
        Some(Window::Count(n)) if len < n.get() => no_room_for_the_window = true,
        Some(Window::Count(n)) => {
            for start in 0..=(len - n.get()) {
                if start % check_interval == 0 && should_cancel() {
                    return None;
                }
                apply_sample_window(
                    query,
                    &mut ctx,
                    &mut matched,
                    &mut skips,
                    &timeline,
                    start..start + n.get(),
                );
            }
        }
        Some(Window::Duration(secs)) => {
            no_room_for_the_window = sample_duration_windows(
                query,
                &mut ctx,
                &mut matched,
                &mut skips,
                &timeline,
                secs,
                should_cancel,
                check_interval,
            )?;
        }
        None => {
            for start in 0..len {
                if start % check_interval == 0 && should_cancel() {
                    return None;
                }
                let Some(row) = timeline.row(start) else {
                    continue;
                };
                match verdict(query, &mut ctx, Scope::Sample(row)) {
                    Some(true) => {
                        if let Some(slot) = matched.get_mut(start) {
                            *slot = true;
                        }
                    }
                    Some(false) => {}
                    None => skips.record(&ctx),
                }
            }
        }
    }
    Some(skips.into_track_eval(matched, no_room_for_the_window))
}

/// Evaluate one channel-source window over the `samples` index range: mark them
/// on a match, record a skip on a poisoned window, do nothing on no-match.
fn apply_sample_window<'a, P: MetricProvider>(
    query: &'a CheckedQuery,
    ctx: &mut Ctx<'a, P>,
    matched: &mut [bool],
    skips: &mut Skips<'a>,
    timeline: &ChannelTimeline,
    samples: Range<usize>,
) {
    let columns = timeline.columns.max(1);
    let Some(rows) = timeline
        .values
        .get(samples.start * columns..samples.end * columns)
    else {
        return;
    };
    match verdict(query, ctx, Scope::SampleWindow { rows, columns }) {
        Some(true) => {
            for slot in matched.iter_mut().skip(samples.start).take(samples.len()) {
                *slot = true;
            }
        }
        Some(false) => {}
        None => skips.record(ctx),
    }
}

/// Every `secs`-long duration window over a channel-source timeline: at each
/// anchor the contiguous samples whose time lands in `[t, t + secs)`, within the
/// anchor's own chronological run and requiring the full duration to fit in that
/// run. Mirrors [`duration_windows`] over the channel's sample times. Returns
/// `None` on cancellation, else whether no window fit.
#[expect(
    clippy::too_many_arguments,
    reason = "the channel-source window loop threads the same evaluation state as duration_windows, plus the sample timeline; a struct would not group anything meaningfully reusable"
)]
fn sample_duration_windows<'a, P: MetricProvider>(
    query: &'a CheckedQuery,
    ctx: &mut Ctx<'a, P>,
    matched: &mut [bool],
    skips: &mut Skips<'a>,
    timeline: &ChannelTimeline,
    secs: f64,
    should_cancel: &impl Fn() -> bool,
    check_interval: usize,
) -> Option<bool> {
    let mut any_fit = false;
    for run in channel::chronological_runs(timeline.times.iter().copied().map(Some)) {
        let Some(run_reach) = run
            .end
            .checked_sub(1)
            .and_then(|last| timeline.times.get(last).copied())
        else {
            continue;
        };
        let mut end = run.start;
        for start in run.clone() {
            if start % check_interval == 0 && should_cancel() {
                return None;
            }
            let Some(&t_start) = timeline.times.get(start) else {
                continue;
            };
            if t_start + secs > run_reach {
                continue;
            }
            any_fit = true;
            let end_time = t_start + secs;
            end = end.max(start);
            while end < run.end && timeline.times.get(end).is_some_and(|&t| t < end_time) {
                end += 1;
            }
            apply_sample_window(query, ctx, matched, skips, timeline, start..end);
        }
    }
    Some(!any_fit)
}

/// Skip tallies accumulated during one track's evaluation, kept apart from the
/// matched mask so both can be mutated in the same loop.
struct Skips<'a> {
    per_metric: [usize; QueryMetric::COUNT],
    per_channel: BTreeMap<&'a str, usize>,
    non_finite: usize,
}

impl<'a> Skips<'a> {
    fn record<P: MetricProvider>(&mut self, ctx: &Ctx<'a, P>) {
        for index in ctx.missing.iter_indices() {
            if let Some(count) = self.per_metric.get_mut(index) {
                *count += 1;
            }
        }
        for &channel in &ctx.missing_channels {
            *self.per_channel.entry(channel).or_insert(0) += 1;
        }
        if ctx.non_finite {
            self.non_finite += 1;
        }
    }

    fn into_track_eval(self, matched: Vec<bool>, no_room_for_the_window: bool) -> TrackEval {
        let skipped = self
            .per_metric
            .into_iter()
            .enumerate()
            .filter(|&(_, count)| count > 0)
            .filter_map(|(index, count)| {
                QueryMetric::VARIANTS
                    .get(index)
                    .copied()
                    .map(|metric| (metric, count))
            })
            .collect();
        let skipped_channels = self
            .per_channel
            .into_iter()
            .map(|(name, count)| (name.to_owned(), count))
            .collect();
        TrackEval {
            matched,
            skipped,
            skipped_channels,
            skipped_non_finite: self.non_finite,
            no_room_for_the_window,
        }
    }
}

impl Default for Skips<'_> {
    fn default() -> Self {
        Self {
            per_metric: [0; QueryMetric::COUNT],
            per_channel: BTreeMap::new(),
            non_finite: 0,
        }
    }
}

/// All `where` stages must hold. A missing value in any of them poisons the
/// whole point or window to "skipped".
fn verdict<'a, P: MetricProvider>(
    query: &'a CheckedQuery,
    ctx: &mut Ctx<'a, P>,
    scope: Scope<'_>,
) -> Option<bool> {
    ctx.clear_skips();
    let mut all = true;
    let mut poisoned = false;
    for predicate in &query.predicates {
        match eval_bool(ctx, predicate, scope) {
            Some(b) => all &= b,
            None => poisoned = true,
        }
    }
    if poisoned { None } else { Some(all) }
}

/// The closed time span `[lo, hi]` (seconds) a window's channel samples are
/// gathered from.
#[derive(Clone, Copy)]
pub struct TimeSpan {
    lo: f64,
    hi: f64,
}

impl TimeSpan {
    /// The closed extent of the timestamps present in `point_times`, `None`
    /// when none of the points has one.
    pub fn covering(point_times: impl IntoIterator<Item = f64>) -> Option<Self> {
        let mut present = point_times.into_iter();
        let first = present.next()?;
        Some(present.fold(
            Self {
                lo: first,
                hi: first,
            },
            |span, time| Self {
                lo: span.lo.min(time),
                hi: span.hi.max(time),
            },
        ))
    }

    pub fn bounds(self) -> (f64, f64) {
        (self.lo, self.hi)
    }
}

/// A window over the points `start..end`, plus the time span its channel
/// samples come from. The span is absent only when no point of the window has a
/// timestamp (never for nav points). A channel aggregate then reports a missing
/// time.
#[derive(Clone, Copy)]
struct WindowScope {
    start: usize,
    end: usize,
    span: Option<TimeSpan>,
}

#[derive(Clone, Copy)]
enum Scope<'a> {
    Point(usize),
    /// One native channel sample: the row of component values (one for a scalar
    /// channel). A `@name.x` node reads its column. `norm` reads the whole row.
    Sample(&'a [f64]),
    /// A window of a channel-source timeline: the samples' rows, row-major with
    /// `columns` per row. An aggregate reduces its argument over these rows.
    SampleWindow {
        rows: &'a [f64],
        columns: usize,
    },
    /// A point aggregate reduces its metric over the window's points. A channel
    /// aggregate reduces the channel's samples over the window's time span.
    Window(WindowScope),
}

#[derive(Clone, Copy, Default)]
struct MissingMetrics(u64);

impl MissingMetrics {
    fn insert(&mut self, metric: QueryMetric) {
        const {
            assert!(QueryMetric::COUNT <= u64::BITS as usize);
        }
        self.0 |= 1_u64 << (metric as u32);
    }

    fn clear(&mut self) {
        self.0 = 0;
    }

    fn iter_indices(self) -> impl Iterator<Item = usize> {
        let mut bits = self.0;
        iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let index = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(index)
        })
    }
}

struct Ctx<'a, P: MetricProvider> {
    provider: &'a P,
    missing: MissingMetrics,
    missing_channels: Vec<&'a str>,
    non_finite: bool,
    aggregate_scratch: Vec<f64>,
}

impl<'a, P: MetricProvider> Ctx<'a, P> {
    fn new(provider: &'a P) -> Self {
        Self {
            provider,
            missing: MissingMetrics::default(),
            missing_channels: Vec::new(),
            non_finite: false,
            aggregate_scratch: Vec::new(),
        }
    }

    fn clear_skips(&mut self) {
        self.missing.clear();
        self.missing_channels.clear();
        self.non_finite = false;
    }

    fn record_missing_channel(&mut self, name: &'a str) {
        if !self.missing_channels.contains(&name) {
            self.missing_channels.push(name);
        }
    }

    /// Returns `None` for a value that is NaN or infinite, and counts the
    /// point as one non-finite skip. Such a value comes from undefined
    /// arithmetic (a negative radicand, a division by zero) or from a channel
    /// sample the file recorded as NaN or an infinity.
    fn finite_or_poison(&mut self, value: f64) -> Option<f64> {
        if value.is_finite() {
            Some(value)
        } else {
            self.non_finite = true;
            None
        }
    }

    fn metric_at(&mut self, metric: QueryMetric, index: usize) -> Option<f64> {
        let value = if metric == QueryMetric::Accel {
            derived_accel(self.provider, index)
        } else {
            self.raw(metric, index)
        };
        if value.is_none() {
            self.missing.insert(metric);
        }
        value
    }

    /// Provider value with NaN/inf treated as missing, without attribution.
    fn raw(&self, metric: QueryMetric, index: usize) -> Option<f64> {
        raw_value(self.provider, metric, index)
    }
}

/// Provider value with NaN/inf treated as missing.
fn raw_value(provider: &impl MetricProvider, metric: QueryMetric, index: usize) -> Option<f64> {
    provider.value(metric, index).filter(|v| v.is_finite())
}

/// The derived `accel` metric: backward difference of velocity over time, in
/// m/s2. Missing on the first point of a track, wherever velocity is missing,
/// and on non-increasing timestamps (a clock anomaly cannot yield a
/// meaningful accel).
///
/// Public so the UI can show the same value in match tables that the
/// evaluator used in predicates. The plot draws its acceleration series from
/// the same `gt_types::acceleration_at` derivation.
pub fn derived_accel(provider: &impl MetricProvider, index: usize) -> Option<f64> {
    gt_types::acceleration_at(
        |at| {
            Some(VelocitySample {
                time_secs: raw_value(provider, QueryMetric::Time, at)?,
                velocity_mps: raw_value(provider, QueryMetric::Velocity, at)?,
            })
        },
        index,
    )
}

/// Condition nodes. The checker guarantees which nodes are conditions: a value
/// node here is a checker bug and yields `None`.
fn eval_bool<'a, P: MetricProvider>(
    ctx: &mut Ctx<'a, P>,
    expr: &'a CExpr,
    scope: Scope<'_>,
) -> Option<bool> {
    match expr {
        CExpr::Not(inner) => eval_bool(ctx, inner, scope).map(|b| !b),
        CExpr::Cmp { op, lhs, rhs } => {
            let (l, r) = both_nums(ctx, lhs, rhs, scope)?;
            // The two sides always order: `raw_value` and `finite_or_poison`
            // filter NaN out of every value node. An unordered pair is a
            // poisoned point with no metric to blame.
            let Some(ordering) = l.partial_cmp(&r) else {
                ctx.non_finite = true;
                return None;
            };
            Some(match op {
                CmpOp::Lt => ordering == Ordering::Less,
                CmpOp::Le => ordering != Ordering::Greater,
                CmpOp::Gt => ordering == Ordering::Greater,
                CmpOp::Ge => ordering != Ordering::Less,
                CmpOp::Eq => ordering == Ordering::Equal,
                CmpOp::Ne => ordering != Ordering::Equal,
            })
        }
        CExpr::Logic { and, lhs, rhs } => {
            // Both sides always evaluate: short-circuiting would make the
            // missing-value skip counts depend on operand order.
            let l = eval_bool(ctx, lhs, scope);
            let r = eval_bool(ctx, rhs, scope);
            let (a, b) = (l?, r?);
            Some(if *and { a && b } else { a || b })
        }
        CExpr::Const(_)
        | CExpr::Metric(_)
        | CExpr::Channel(_)
        | CExpr::Norm(_)
        | CExpr::Agg { .. }
        | CExpr::Abs(_)
        | CExpr::Sqrt(_)
        | CExpr::Neg(_)
        | CExpr::Arith { .. }
        | CExpr::Power { .. } => None,
    }
}

/// Value nodes, in base units.
fn eval_num<'a, P: MetricProvider>(
    ctx: &mut Ctx<'a, P>,
    expr: &'a CExpr,
    scope: Scope<'_>,
) -> Option<f64> {
    match expr {
        CExpr::Const(v) => Some(*v),
        CExpr::Metric(metric) => match scope {
            Scope::Point(index) => ctx.metric_at(*metric, index),
            // The checker forbids a bare metric in a windowed predicate, rejects
            // a nav-point metric inside a channel aggregate, and rejects metrics
            // on a channel source, so no window or sample scope reaches here.
            Scope::Window(_) | Scope::Sample(_) | Scope::SampleWindow { .. } => None,
        },
        // A channel node reads its component's column of the current sample row
        // inside a channel aggregate (or per sample on a channel source). In any
        // other scope it has no value. The checker keeps the column in range.
        CExpr::Channel(key) => match scope {
            Scope::Sample(row) => {
                let value = row.get(key.component.unwrap_or(0)).copied()?;
                ctx.finite_or_poison(value)
            }
            Scope::Point(_) | Scope::Window(_) | Scope::SampleWindow { .. } => None,
        },
        // norm is the Euclidean magnitude of the whole sample row.
        CExpr::Norm(_) => match scope {
            Scope::Sample(row) => {
                ctx.finite_or_poison(row.iter().map(|v| v * v).sum::<f64>().sqrt())
            }
            Scope::Point(_) | Scope::Window(_) | Scope::SampleWindow { .. } => None,
        },
        CExpr::Agg {
            func,
            wrap,
            source,
            arg,
        } => aggregate(ctx, *func, *wrap, source, arg, scope),
        CExpr::Abs(inner) => eval_num(ctx, inner, scope).map(f64::abs),
        CExpr::Sqrt(inner) => {
            let result = eval_num(ctx, inner, scope)?.sqrt();
            ctx.finite_or_poison(result)
        }
        CExpr::Neg(inner) => eval_num(ctx, inner, scope).map(|v| -v),
        CExpr::Arith { op, lhs, rhs } => {
            let (l, r) = both_nums(ctx, lhs, rhs, scope)?;
            let result = match op {
                ArithOp::Add => l + r,
                ArithOp::Sub => l - r,
                ArithOp::Mul => l * r,
                ArithOp::Div => l / r,
            };
            ctx.finite_or_poison(result)
        }
        CExpr::Power { base, exponent } => {
            let result = eval_num(ctx, base, scope)?.powi(i32::from(*exponent));
            ctx.finite_or_poison(result)
        }
        // Condition nodes never appear in value position.
        CExpr::Not(_) | CExpr::Cmp { .. } | CExpr::Logic { .. } => None,
    }
}

fn both_nums<'a, P: MetricProvider>(
    ctx: &mut Ctx<'a, P>,
    lhs: &'a CExpr,
    rhs: &'a CExpr,
    scope: Scope<'_>,
) -> Option<(f64, f64)> {
    let l = eval_num(ctx, lhs, scope);
    let r = eval_num(ctx, rhs, scope);
    Some((l?, r?))
}

enum AggregatePlan {
    Buffered(BufferedAggregate),
    Streaming(StreamingAggregate),
}

impl AggregatePlan {
    fn for_call(func: Func, wrap: Option<WrapPeriod>) -> Option<Self> {
        Some(match func {
            Func::Avg => Self::Streaming(StreamingAggregate::Avg { sum: 0.0, count: 0 }),
            Func::Min => Self::Streaming(StreamingAggregate::Min {
                min: f64::INFINITY,
                seen: false,
            }),
            Func::Max => Self::Streaming(StreamingAggregate::Max {
                max: f64::NEG_INFINITY,
                seen: false,
            }),
            Func::First => Self::Streaming(StreamingAggregate::First(None)),
            Func::Last => Self::Streaming(StreamingAggregate::Last(None)),
            Func::Delta => Self::Streaming(StreamingAggregate::Delta {
                wrap,
                first: None,
                last: 0.0,
            }),
            Func::Spread => match wrap {
                Some(period) => Self::Buffered(BufferedAggregate::CircularSpread(period)),
                None => Self::Streaming(StreamingAggregate::LinearSpread {
                    min: f64::INFINITY,
                    max: f64::NEG_INFINITY,
                    seen: false,
                }),
            },
            Func::Std => match wrap {
                Some(period) => {
                    Self::Streaming(StreamingAggregate::CircularStd(period.circular_std_fold()))
                }
                None => Self::Buffered(BufferedAggregate::LinearStd),
            },
            Func::Var => Self::Buffered(BufferedAggregate::LinearVar),
            // The checker never emits `abs`, `sqrt`, or `norm` as an
            // aggregate. They are scalar `CExpr` nodes.
            Func::Abs | Func::Sqrt | Func::Norm => return None,
        })
    }
}

enum BufferedAggregate {
    CircularSpread(WrapPeriod),
    LinearStd,
    LinearVar,
}

impl BufferedAggregate {
    fn reduce(self, values: &mut [f64]) -> Option<f64> {
        if values.is_empty() {
            return None;
        }
        Some(match self {
            Self::CircularSpread(period) => period.spread(values),
            Self::LinearStd => population_std(values),
            Self::LinearVar => population_variance(values),
        })
    }
}

enum StreamingAggregate {
    Avg {
        sum: f64,
        count: usize,
    },
    CircularStd(CircularStdFold),
    Delta {
        wrap: Option<WrapPeriod>,
        first: Option<f64>,
        last: f64,
    },
    First(Option<f64>),
    Last(Option<f64>),
    LinearSpread {
        min: f64,
        max: f64,
        seen: bool,
    },
    Max {
        max: f64,
        seen: bool,
    },
    Min {
        min: f64,
        seen: bool,
    },
}

impl StreamingAggregate {
    fn push(&mut self, value: f64) {
        match self {
            Self::Avg { sum, count } => {
                *sum += value;
                *count += 1;
            }
            Self::CircularStd(fold) => fold.push(value),
            Self::Delta { first, last, .. } => {
                if first.is_none() {
                    *first = Some(value);
                }
                *last = value;
            }
            Self::First(first) => {
                if first.is_none() {
                    *first = Some(value);
                }
            }
            Self::Last(last) => *last = Some(value),
            Self::LinearSpread { min, max, seen } => {
                *min = min.min(value);
                *max = max.max(value);
                *seen = true;
            }
            Self::Max { max, seen } => {
                *max = max.max(value);
                *seen = true;
            }
            Self::Min { min, seen } => {
                *min = min.min(value);
                *seen = true;
            }
        }
    }

    fn finish(self) -> Option<f64> {
        match self {
            Self::Avg { sum, count } => (count > 0).then(|| sum / count as f64),
            Self::CircularStd(fold) => fold.finish(),
            Self::Delta { wrap, first, last } => {
                let first = first?;
                Some(match wrap {
                    Some(period) => period.delta_endpoints(DeltaEndpoints { first, last }),
                    None => last - first,
                })
            }
            Self::First(first) => first,
            Self::Last(last) => last,
            Self::LinearSpread { min, max, seen } => seen.then_some(max - min),
            Self::Max { max, seen } => seen.then_some(max),
            Self::Min { min, seen } => seen.then_some(min),
        }
    }
}

fn try_for_each_window_value<'a, P: MetricProvider>(
    ctx: &mut Ctx<'a, P>,
    source: &'a AggSource,
    arg: &'a CExpr,
    scope: Scope<'_>,
    mut on_value: impl FnMut(f64),
) -> Option<()> {
    match scope {
        Scope::Window(window) => match source {
            AggSource::Channel(name) => {
                let Some(span) = window.span else {
                    ctx.missing.insert(QueryMetric::Time);
                    return None;
                };
                let provider = ctx.provider;
                let mut failed = false;
                let had_samples = provider.visit_channel_span(name, span, |row| {
                    if let Some(value) = eval_num(ctx, arg, Scope::Sample(row)) {
                        on_value(value);
                        ControlFlow::Continue(())
                    } else {
                        failed = true;
                        ControlFlow::Break(())
                    }
                });
                if !had_samples {
                    ctx.record_missing_channel(name.as_str());
                    return None;
                }
                if failed {
                    return None;
                }
            }
            AggSource::Points => {
                for index in window.start..window.end {
                    on_value(eval_num(ctx, arg, Scope::Point(index))?);
                }
            }
        },
        Scope::SampleWindow { rows, columns } => {
            for row in rows.chunks_exact(columns.max(1)) {
                on_value(eval_num(ctx, arg, Scope::Sample(row))?);
            }
        }
        Scope::Point(_) | Scope::Sample(_) => return None,
    }
    Some(())
}

/// Reduce the aggregate argument over the window: a channel's own samples in
/// the time span, or the metric's values over the window's points, per the
/// source the checker resolved. Any missing value poisons the whole aggregate.
fn aggregate<'a, P: MetricProvider>(
    ctx: &mut Ctx<'a, P>,
    func: Func,
    wrap: Option<WrapPeriod>,
    source: &'a AggSource,
    arg: &'a CExpr,
    scope: Scope<'_>,
) -> Option<f64> {
    match AggregatePlan::for_call(func, wrap)? {
        AggregatePlan::Streaming(mut fold) => {
            try_for_each_window_value(ctx, source, arg, scope, |value| fold.push(value))?;
            ctx.finite_or_poison(fold.finish()?)
        }
        AggregatePlan::Buffered(buffered) => {
            let mut values = mem::take(&mut ctx.aggregate_scratch);
            values.clear();
            let result =
                try_for_each_window_value(ctx, source, arg, scope, |value| values.push(value))
                    .and_then(|()| buffered.reduce(&mut values))
                    .and_then(|value| ctx.finite_or_poison(value));
            ctx.aggregate_scratch = values;
            result
        }
    }
}

/// Population standard deviation (divided by N) of the window's values.
///
/// Divided by N over the whole window, like `avg`/`min`/`max`/`spread`. A
/// single value has a deviation of 0.
fn population_std(values: &[f64]) -> f64 {
    population_variance(values).sqrt()
}

/// Population variance (divided by N): the mean squared deviation. Its unit is
/// the square of the values' unit, so a query compares it only to another
/// squared quantity or feeds it to `sqrt` (which is `std`).
fn population_variance(values: &[f64]) -> f64 {
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n
}

/// Maximal runs of `true`.
pub(crate) fn ranges_from(matched: &[bool]) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut run_start = None;
    for (index, &hit) in matched.iter().enumerate() {
        match (hit, run_start) {
            (true, None) => run_start = Some(index),
            (false, Some(start)) => {
                ranges.push(start..index);
                run_start = None;
            }
            _ => {}
        }
    }
    if let Some(start) = run_start {
        ranges.push(start..matched.len());
    }
    ranges
}

/// Points evaluated between cancellation checks. Small enough to stop within
/// a frame or two, large enough that the check never shows up in a profile.
pub(crate) const CANCEL_CHECK_INTERVAL: usize = 4096;

#[cfg(test)]
mod tests {
    use super::*;

    /// A component is addressed within the row of the sample it belongs to and
    /// never reaches into the next sample: a vector channel's values are
    /// row-major.
    #[test]
    fn a_timeline_addresses_one_sample_component() {
        let timeline = ChannelTimeline {
            times: vec![0.0, 1.0],
            values: vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
            columns: 3,
        };
        assert_eq!(timeline.value(0, 2), Some(3.0));
        assert_eq!(timeline.value(1, 0), Some(4.0));
        assert_eq!(timeline.value(1, 3), None, "the row holds three components");
        assert_eq!(timeline.value(2, 0), None, "the timeline holds two samples");
    }

    /// A scalar channel's rows are one value wide: it declares no components.
    #[test]
    fn a_scalar_timeline_has_one_value_per_sample() {
        let timeline = ChannelTimeline {
            times: vec![0.0, 1.0],
            values: vec![9.8, 9.9],
            columns: 0,
        };
        assert_eq!(timeline.value(1, 0), Some(9.9));
        assert_eq!(timeline.value(0, 1), None);
    }

    #[test]
    fn population_std_divides_by_n() {
        // 2,4,4,4,5,5,7,9: mean 5, population variance 4, so std 2.
        let values = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0];
        assert!((population_std(&values) - 2.0).abs() < 1e-12);
        assert!((population_variance(&values) - 4.0).abs() < 1e-12);
        // A single value has no spread.
        assert!(population_std(&[42.0]).abs() < 1e-12);
        assert!(population_variance(&[42.0]).abs() < 1e-12);
    }

    #[test]
    fn ranges_merge_consecutive_points() {
        assert_eq!(
            ranges_from(&[false, true, true, false, true]),
            vec![1..3, 4..5]
        );
        assert_eq!(ranges_from(&[true]), vec![0..1]);
        assert!(ranges_from(&[false, false]).is_empty());
    }
}
