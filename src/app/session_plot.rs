use std::iter;
use std::ops::Range;
use std::time::{Duration, Instant};

use egui_notify::Toasts;
use gt_filter::GlobalFilter;
use gt_loaded_files::RecordingData;
use gt_plot::{PlotViewRequest, SeriesState, SeriesValue};
use gt_query_run::MatchExtent;
use gt_session_bridge::{
    DataSpaceSpan, ErrorCode, PlotSeries, QueryJobId, RangeTarget, Reply, SessionReply, TimeRange,
    TrackReference,
};
use gt_types::{Generation, GpsTime, MetricKind, TimeRange as LoadedTimeRange, TrackRef};
use gt_ui_types::{CalloutPane, CalloutTarget};
use uuid::Uuid;

use super::mcp_action_notice::McpActionNotice;
use super::pane_presentation::{PanePresentation, PresentationDetail, PresentationQueryMatch};
use super::query_run::BackgroundQuery;
use super::session_callout::CalloutOptions;
use super::{App, SharedAppState};

pub(super) struct PlotPresentation {
    pub(super) id: Uuid,
    pub(super) view: PlotViewRequest,
    pub(super) target: PanePresentation,
    track: TrackReference,
    pub(super) time_range: TimeRange,
    generation: Generation<RecordingData>,
    filter: GlobalFilter,
    job: Option<QueryJobId>,
}

pub(super) struct QueuedPlotPresentation {
    presentation: PlotPresentation,
    callout: CalloutOptions,
    reply: SessionReply,
    expires: Instant,
}

impl QueuedPlotPresentation {
    pub(super) fn waiting_view(&self) -> Option<&PlotViewRequest> {
        (self.reply.client_is_waiting() && Instant::now() < self.expires)
            .then_some(&self.presentation.view)
    }

    #[cfg(test)]
    pub(super) fn expire(&mut self) {
        self.expires = Instant::now();
    }
}

/// The series a request identifies, with the metrics and the channels the
/// plot enables.
#[derive(Default)]
struct PlotSeriesSelection {
    metrics: Vec<MetricKind>,
    channels: Vec<String>,
}

/// What a plot presentation points at: the detail of its label and the query
/// run it came from.
#[derive(Clone, Copy)]
struct PlotPresentationTarget {
    detail: PresentationDetail,
    job: Option<QueryJobId>,
}

impl PlotSeriesSelection {
    fn push(&mut self, series: PlotSeries) {
        match series {
            PlotSeries::Metric(kind) => {
                if !self.metrics.contains(&kind) {
                    self.metrics.push(kind);
                }
            }
            // The plot's channel chip toggles a whole channel, so a reference
            // to one component enables the channel the component belongs to.
            PlotSeries::Channel { name, .. } => {
                if !self.channels.contains(&name) {
                    self.channels.push(name);
                }
            }
        }
    }
}

impl PlotPresentation {
    /// The callout the plot marks for this presentation.
    fn callout_target(&self) -> CalloutTarget {
        match self.view.target() {
            Some(series_value) => CalloutTarget::PlotPoint {
                track: self.target.track,
                series_value: *series_value,
            },
            None => CalloutTarget::PlotRange {
                track: self.target.track,
                time: LoadedTimeRange::new(
                    gt_types::chrono_timestamp(self.time_range.start),
                    gt_types::chrono_timestamp(self.time_range.end),
                ),
            },
        }
    }

    fn new(
        shared: &SharedAppState,
        session: Uuid,
        target: PanePresentation,
        job: Option<QueryJobId>,
        prepare_view: impl FnOnce() -> Result<(PlotViewRequest, TimeRange), ErrorCode>,
    ) -> Result<Self, ErrorCode> {
        let track = shared
            .loaded_files
            .view()
            .session_track_ref(target.track)
            .ok_or(ErrorCode::StaleTrack)?;
        if !shared.plot_state.is_track_visible(
            shared.loaded_files.files(),
            shared.tree.visibility(),
            &shared.filter,
            target.track,
        ) {
            return Err(ErrorCode::NoVisiblePlotTime);
        }
        let (view, time_range) = prepare_view()?;
        Ok(Self {
            id: Uuid::new_v4(),
            view,
            target,
            track: TrackReference::new(session, track),
            time_range,
            generation: shared.loaded_files.data_generation(),
            filter: shared.filter,
            job,
        })
    }

    fn points(
        shared: &SharedAppState,
        session: Uuid,
        track: TrackRef,
        points: Range<usize>,
        target: PlotPresentationTarget,
        series: PlotSeriesSelection,
        target_value: Option<SeriesValue>,
    ) -> Result<Self, ErrorCode> {
        let loaded = track
            .resolve(shared.loaded_files.files())
            .ok_or(ErrorCode::StaleTrack)?;
        let mut times = loaded
            .points
            .get(points)
            .ok_or(ErrorCode::InvalidRange)?
            .iter()
            .map(|point| point.tpv.time().utc())
            .filter(|&time| shared.filter.contains_time(time));
        Self::new(
            shared,
            session,
            PanePresentation {
                track,
                detail: target.detail,
            },
            target.job,
            || {
                let first = times.next().ok_or(ErrorCode::NoVisiblePlotTime)?;
                let mut sample_range = LoadedTimeRange::new(first, first);
                let times = iter::once(first).chain(times.inspect(|&at| {
                    sample_range = sample_range.union(LoadedTimeRange::new(at, at));
                }));
                let seconds = times.map(|utc| GpsTime::from_utc(utc).as_secs_f64_with_subseconds());
                let mut view = PlotViewRequest::new(seconds, series.metrics, series.channels)
                    .ok_or(ErrorCode::NoVisiblePlotTime)?;
                if let Some(value) = target_value {
                    view = view.with_target(value);
                }
                let time_range = TimeRange::from_loaded_rfc3339(sample_range)
                    .ok_or(ErrorCode::PlotTimeUnrepresentable)?;
                Ok((view, time_range))
            },
        )
    }

    fn is_current(&self, shared: &SharedAppState, queries: &BackgroundQuery) -> bool {
        self.generation == shared.loaded_files.data_generation()
            && self.filter == shared.filter
            && shared.tree.visibility().track_enabled(self.target.track)
            && self
                .job
                .is_none_or(|id| queries.has_current_results(id, shared.loaded_files.view()))
    }
}

impl App {
    /// Places the callout of a request in the plot and enables the series the
    /// request names, without moving the viewport.
    pub(super) fn place_plot_callout(
        &mut self,
        presentation: &PlotPresentation,
        callout: &CalloutOptions,
    ) {
        let target = presentation.callout_target();
        {
            let mut shared = self.shared.borrow_mut();
            callout.place(target, &mut shared.callouts);
            presentation
                .view
                .enable_series_and_mark_the_target(&mut shared.plot_state);
        }
        self.tiles_tree.tiles.set_visible(self.plot_tile_id, true);
        McpActionNotice::PlaceCallout.enqueue(&mut self.toasts);
    }

    /// Resolves the target of a plot request into the view the plot shows.
    pub(super) fn resolve_show_on_plot(
        &mut self,
        session: Uuid,
        target: &RangeTarget,
        metrics: &[String],
    ) -> Result<PlotPresentation, ErrorCode> {
        let schema = {
            let shared = self.shared.borrow();
            gt_query_run::schema_from_files(shared.loaded_files.files())
        };
        let mut series = PlotSeriesSelection::default();
        for reference in metrics {
            series.push(PlotSeries::resolve(reference, &schema)?);
        }
        match target {
            RangeTarget::Track { track, start, end } => {
                let shared = self.shared.borrow();
                let (resolved, points) =
                    track.resolve_range(shared.loaded_files.view(), session, *start..*end)?;
                let target = PlotPresentationTarget {
                    detail: PresentationDetail::Points {
                        start: points.start,
                        end: points.end,
                    },
                    job: None,
                };
                PlotPresentation::points(&shared, session, resolved, points, target, series, None)
            }
            RangeTarget::QueryMatch {
                job,
                query,
                matched: position,
            } => {
                self.require_completed_query(session, *job)?;
                let shared = self.shared.borrow();
                let results = self
                    .editor_query
                    .session()
                    .retained_results(shared.loaded_files.view())?;
                let matched = results.query(*query)?.match_at((*position).into())?;
                let source = PresentationQueryMatch {
                    job: *job,
                    query: *query,
                    match_ordinal: position.match_ordinal,
                };
                match matched.extent() {
                    MatchExtent::Points(points) => PlotPresentation::points(
                        &shared,
                        session,
                        matched.track(),
                        points.clone(),
                        PlotPresentationTarget {
                            detail: source.detail(),
                            job: Some(source.job),
                        },
                        series,
                        None,
                    ),
                    MatchExtent::Channel { name, times } => {
                        let target = PanePresentation {
                            track: matched.track(),
                            detail: source.detail(),
                        };
                        PlotPresentation::new(&shared, session, target, Some(*job), || {
                            let mut channels = vec![(*name).to_owned()];
                            channels.extend(series.channels);
                            let view = PlotViewRequest::new(
                                times.iter().copied(),
                                series.metrics,
                                channels,
                            )
                            .ok_or(ErrorCode::NoVisiblePlotTime)?;
                            let time_range = TimeRange::from_unix_seconds(view.extent())
                                .ok_or(ErrorCode::PlotTimeUnrepresentable)?;
                            Ok((view, time_range))
                        })
                    }
                }
            }
            RangeTarget::DataSpace(target) => {
                let span = target.span()?;
                let named_series = match &target.series {
                    Some(reference) => Some(PlotSeries::resolve(reference, &schema)?),
                    None => None,
                };
                if let Some(named) = &named_series {
                    series.push(named.clone());
                }
                let shared = self.shared.borrow();
                let (resolved, points) =
                    target
                        .track
                        .resolve_data_space(shared.loaded_files.view(), session, span)?;
                let detail = match span {
                    DataSpaceSpan::Time(time) => PresentationDetail::Times {
                        start: time,
                        end: time,
                    },
                    DataSpaceSpan::Range { start, end } => PresentationDetail::Times { start, end },
                };
                if let Some(named) = &named_series {
                    let state = match named {
                        PlotSeries::Metric(kind) => {
                            shared.plot_state.resolve_metric_state(resolved, *kind)
                        }
                        PlotSeries::Channel { name, component } => shared
                            .plot_state
                            .resolve_channel_state(resolved, name, component.as_deref()),
                    };
                    match state {
                        SeriesState::SeriesAbsent => {
                            return Err(ErrorCode::NoPlotSeriesInTrack);
                        }
                        SeriesState::NoSamples => {
                            return Err(ErrorCode::NoPlotSeriesSamples);
                        }
                        SeriesState::Present => {}
                    }
                }
                let target_value = match (named_series.as_ref(), span) {
                    (Some(PlotSeries::Metric(kind)), DataSpaceSpan::Time(moment)) => shared
                        .plot_state
                        .resolve_metric_value(resolved, *kind, gt_types::chrono_timestamp(moment)),
                    (
                        Some(PlotSeries::Channel { name, component }),
                        DataSpaceSpan::Time(moment),
                    ) => shared.plot_state.resolve_channel_value(
                        resolved,
                        name,
                        component.as_deref(),
                        gt_types::chrono_timestamp(moment),
                    ),
                    _ => None,
                };
                PlotPresentation::points(
                    &shared,
                    session,
                    resolved,
                    points,
                    PlotPresentationTarget { detail, job: None },
                    series,
                    target_value,
                )
            }
        }
    }

    pub(super) fn queue_session_plot(
        &mut self,
        presentation: PlotPresentation,
        callout: CalloutOptions,
        reply: SessionReply,
    ) {
        if !reply.client_is_waiting() {
            return;
        }
        let mut shared = self.shared.borrow_mut();
        shared.poll_session_plot(&self.ctx, &self.editor_query);
        shared.reject_pending_session_plot(ErrorCode::PlotPresentationSuperseded);
        shared.pending_session_plot = Some(QueuedPlotPresentation {
            presentation,
            callout,
            reply,
            expires: Instant::now() + PLOT_PRESENTATION_WAIT,
        });
        self.tiles_tree.tiles.set_visible(self.plot_tile_id, true);
        self.ctx.request_repaint();
        self.ctx.request_repaint_after(PLOT_PRESENTATION_WAIT);
    }
}

impl SharedAppState {
    pub(super) fn poll_session_plot(&mut self, ctx: &egui::Context, queries: &BackgroundQuery) {
        if let Some(pending) = self.pending_session_plot.take()
            && pending.reply.client_is_waiting()
        {
            if Instant::now() >= pending.expires {
                pending.reply.send(ErrorCode::PlotPresentationTimedOut);
            } else if !pending.presentation.is_current(self, queries) {
                pending.reply.send(ErrorCode::PlotPresentationStale);
            } else {
                ctx.request_repaint_after(
                    pending.expires.saturating_duration_since(Instant::now()),
                );
                self.pending_session_plot = Some(pending);
            }
        }
        if self
            .presented_session_plot
            .as_ref()
            .is_some_and(|active| !active.is_current(self, queries))
        {
            self.clear_presented_session_plot();
        }
    }

    pub(super) fn clear_presented_session_plot(&mut self) {
        self.presented_session_plot = None;
        self.callouts.clear_framing_callout(CalloutPane::Plot);
    }

    pub(super) fn reject_pending_session_plot(&mut self, error: ErrorCode) {
        if let Some(pending) = self.pending_session_plot.take() {
            pending.reply.send(error);
        }
    }

    pub(super) fn confirm_session_plot(&mut self, toasts: &mut Toasts) {
        if let Some(pending) = self.pending_session_plot.take() {
            let presentation = pending.presentation;
            pending
                .callout
                .place(presentation.callout_target(), &mut self.callouts);
            let reply = Reply::PlotFramed {
                track: presentation.track,
                time_range: presentation.time_range,
            };
            self.presented_session_plot = Some(presentation);
            McpActionNotice::FramePlot.enqueue(toasts);
            pending.reply.send(reply);
        }
    }
}

const PLOT_PRESENTATION_WAIT: Duration = Duration::from_millis(500);
