use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gt_query::{
    AggregateColumn, ChannelTimeline, CheckedQuery, DrawContribution, MetricProvider as _, Params,
    PipelineOutput, QueryOutput, RunSummary, TableColumn, TrackInput, TrackMatches,
};
use gt_types::{Channel, DisplayMode, LoadedFile, NavPoint, TrackRef};
use gt_ui_types::QueryMatches;
use rustc_hash::FxHashMap;

use crate::check::QueryChunk;
use crate::dependencies::RunDependencies;
use crate::fingerprint::{RunFingerprint, RunInputs};
use crate::provider::{
    CapturedTrackValues, SliceProvider, TimeFilteredPoints, TrackProvider, TrackQueryData,
};
use crate::results::{self, ChannelTrackResult, MatchValues, MatchedTrackPoints, TrackMatchValues};

/// Per-track derived series of one run, keyed by the track they came from.
pub(crate) type RunTrackData = FxHashMap<TrackRef, TrackQueryData>;

/// How a run dispatches, determined from the checked queries' sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunKind {
    /// A single channel-source query: run it standalone over its samples.
    Channel,
    /// A channel source mixed with other queries - not allowed, since a channel
    /// has its own timeline and cannot compose in one pipeline.
    MixedChannel,
    /// Every query is points-source: run the composing pipeline.
    Points,
}

impl RunKind {
    pub fn of_checked_chunks(chunks: &[QueryChunk]) -> Self {
        let sources = chunks
            .iter()
            .filter_map(|chunk| chunk.result.as_ref().ok())
            .map(CheckedQuery::is_channel_source);
        let (channel_count, total) = sources.fold((0, 0), |(channels, total), is_channel| {
            (channels + usize::from(is_channel), total + 1)
        });
        match channel_count {
            0 => Self::Points,
            1 if total == 1 => Self::Channel,
            _ => Self::MixedChannel,
        }
    }
}

/// The handle shared between a run and its driver: the driver's cancel flag and
/// the run's progress counter.
///
/// [`QuerySession`](crate::QuerySession) keeps one so the UI can cancel and
/// report progress while the run evaluates elsewhere.
#[derive(Clone, Default)]
pub struct RunHandle {
    cancel: Arc<AtomicBool>,
    tracks_prepared: Arc<AtomicUsize>,
}

impl RunHandle {
    /// Request that the run stop. It finishes with a cancelled [`RunOutcome`],
    /// which leaves the previous results in place.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Whether cancellation was requested.
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Tracks whose derived series are ready, for the progress line.
    pub fn tracks_prepared(&self) -> usize {
        self.tracks_prepared.load(Ordering::Relaxed)
    }

    fn note_track_prepared(&self) {
        self.tracks_prepared.fetch_add(1, Ordering::Relaxed);
    }
}

struct TrackSnapshot {
    track_ref: TrackRef,
    points: Arc<Vec<NavPoint>>,
    channels: Arc<Vec<Channel>>,
    filtered_points: TimeFilteredPoints,
    /// The series captured when the run was prepared - queries stay
    /// synchronous over already-computed data and never trigger an upload.
    captured: CapturedTrackValues,
}

impl TrackSnapshot {
    fn collect(fingerprint: &RunFingerprint, inputs: RunInputs<'_>) -> Vec<Self> {
        let files: &[LoadedFile] = inputs.loaded_files.files();
        fingerprint
            .tracks()
            .iter()
            .filter_map(|&track_ref| {
                let track = track_ref.resolve(files)?;
                Some(Self {
                    track_ref,
                    filtered_points: TimeFilteredPoints::of(&track.points, inputs.filter),
                    points: Arc::clone(&track.points),
                    channels: Arc::clone(&track.channels),
                    captured: inputs.values(track_ref, fingerprint.dependencies).capture(),
                })
            })
            .collect()
    }

    fn slice_provider<'a>(&'a self, data: Option<&'a TrackQueryData>) -> SliceProvider<'a> {
        SliceProvider::new(
            TrackProvider::new(&self.points, &self.channels, data),
            self.filtered_points.clone(),
        )
    }
}

/// One run of the editor's checked queries over an owned snapshot of the
/// tracks it evaluates.
///
/// Prepared by [`QuerySession::start_run`](crate::QuerySession::start_run) and
/// evaluated by [`execute`](Self::execute), which is synchronous and free of
/// threads: the app runs it on a worker thread, a test runs it inline.
pub struct PreparedRun {
    queries: Vec<CheckedQuery>,
    dependencies: RunDependencies,
    tracks: Vec<TrackSnapshot>,
    handle: RunHandle,
}

impl PreparedRun {
    pub(crate) fn new(
        queries: Vec<CheckedQuery>,
        fingerprint: &RunFingerprint,
        inputs: RunInputs<'_>,
    ) -> Self {
        Self {
            queries,
            dependencies: fingerprint.dependencies,
            tracks: TrackSnapshot::collect(fingerprint, inputs),
            handle: RunHandle::default(),
        }
    }

    /// The handle for cancelling this run and watching its progress.
    pub fn handle(&self) -> RunHandle {
        self.handle.clone()
    }

    /// How many tracks the run evaluates, the denominator of its progress.
    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Evaluate the run: derived series per track, then the sequential pipeline
    /// evaluation, with cancellation checks between tracks (gt-query checks
    /// within them).
    pub fn execute(&self) -> RunOutcome {
        RunOutcome {
            evaluation: self.evaluate(),
            handle: self.handle(),
        }
    }

    fn evaluate(&self) -> Evaluation {
        let cancelled = || self.handle.cancelled();
        // A channel-source query runs standalone (the session gates a mix), on
        // its own sample timeline.
        if let Some(query) = self.queries.first().filter(|q| q.is_channel_source()) {
            return self.execute_channel(query, &cancelled);
        }
        let params = merge_params(&self.queries);

        let mut track_data = RunTrackData::default();
        for snapshot in &self.tracks {
            if cancelled() {
                return Evaluation::Cancelled;
            }
            track_data.insert(
                snapshot.track_ref,
                TrackQueryData::derive(
                    &snapshot.points,
                    params,
                    self.dependencies.util,
                    self.dependencies.slip,
                    snapshot.filtered_points.clone(),
                    snapshot.captured.clone(),
                ),
            );
            self.handle.note_track_prepared();
        }

        let providers: Vec<(TrackRef, SliceProvider<'_>)> = self
            .tracks
            .iter()
            .map(|snapshot| {
                (
                    snapshot.track_ref,
                    snapshot.slice_provider(track_data.get(&snapshot.track_ref)),
                )
            })
            .collect();
        let inputs = track_inputs(&providers);

        match gt_query::run_pipeline(&self.queries, &inputs, &cancelled) {
            Some(pipeline) => Evaluation::Completed {
                product: RunProduct::Points(PointsRun::with_aggregates_valued(
                    pipeline, &providers,
                )),
                track_data,
            },
            None => Evaluation::Cancelled,
        }
    }

    /// Evaluate one channel-source `query` over each track's sample timeline.
    /// Nav metrics are rejected on a channel source, so no derived series are
    /// needed.
    fn execute_channel(&self, query: &CheckedQuery, cancelled: &impl Fn() -> bool) -> Evaluation {
        let providers: Vec<(TrackRef, SliceProvider<'_>)> = self
            .tracks
            .iter()
            .map(|snapshot| {
                self.handle.note_track_prepared();
                (snapshot.track_ref, snapshot.slice_provider(None))
            })
            .collect();
        let inputs = track_inputs(&providers);

        let Some(output) = gt_query::run_cancellable(query, &inputs, cancelled) else {
            return Evaluation::Cancelled;
        };
        // The source channel is present (the query checked as a channel source).
        let name = query.source_channel().unwrap_or_default();
        // Component labels for the table headers, from any track carrying the
        // channel. Components are structural (the channel's shape), not per-track
        // content, so the first compatible definition is sufficient. Incompatible
        // definitions are rejected while checking the query.
        let components = self
            .tracks
            .iter()
            .flat_map(|s| s.channels.iter())
            .find(|c| c.name == name)
            .map(|c| c.components.clone())
            .unwrap_or_default();
        // Pair each track's matched sample ranges with its timeline, for the table.
        let track_results: Vec<ChannelTrackResult> = output
            .matches
            .iter()
            .filter_map(|tm| {
                let provider = providers.iter().find(|(tr, _)| *tr == tm.track)?;
                let timeline = provider.1.channel_timeline(name);
                let matches =
                    channel_matches_with_aggregates_valued(&tm.ranges, &output.columns, &timeline);
                Some(ChannelTrackResult {
                    track: tm.track,
                    matches,
                    timeline,
                    unit: self
                        .tracks
                        .iter()
                        .find(|snapshot| snapshot.track_ref == tm.track)
                        .and_then(|snapshot| snapshot.channels.iter().find(|c| c.name == name))
                        .and_then(|channel| channel.unit.clone()),
                })
            })
            .collect();

        // Project each track's matched sample spans onto its nav points, for the
        // map halos: a matched span bands the track segments it covers. Every
        // track the run read is here, including one that matched nothing.
        let per_track: FxHashMap<TrackRef, MatchedTrackPoints> = self
            .tracks
            .iter()
            .map(|snapshot| {
                let matched = track_results
                    .iter()
                    .find(|result| result.track == snapshot.track_ref)
                    .map(|result| {
                        results::matched_point_ranges(
                            &snapshot.points,
                            &result.timeline,
                            &result.matches,
                        )
                    })
                    .unwrap_or_default();
                (
                    snapshot.track_ref,
                    MatchedTrackPoints {
                        matched,
                        point_count: snapshot.points.len(),
                    },
                )
            })
            .collect();
        let matches = results::channel_query_matches(query.mode(), &per_track);

        Evaluation::Completed {
            product: RunProduct::Channel(Box::new(ChannelRun {
                channel: name.to_owned(),
                components,
                aggregate_columns: gt_query::aggregate_columns(&output.columns)
                    .cloned()
                    .collect(),
                summary: output.summary,
                tracks: track_results,
                matches,
            })),
            track_data: RunTrackData::default(),
        }
    }
}

fn track_inputs<'a>(
    providers: &'a [(TrackRef, SliceProvider<'a>)],
) -> Vec<TrackInput<'a, SliceProvider<'a>>> {
    providers
        .iter()
        .map(|(track_ref, provider)| TrackInput {
            track: *track_ref,
            provider,
        })
        .collect()
}

/// Merge the `with` parameters of every query, taking the first value set for
/// each. The derived util/slip series are computed once per track, so a later
/// query that declares a different mask reuses the first (a rare conflict).
fn merge_params(queries: &[CheckedQuery]) -> Params {
    let mut merged = Params::default();
    for query in queries {
        let params = query.params();
        merged.mask_deg = merged.mask_deg.or(params.mask_deg);
        merged.snr_drop_db_hz = merged.snr_drop_db_hz.or(params.snr_drop_db_hz);
        merged.slip_window_s = merged.slip_window_s.or(params.slip_window_s);
    }
    merged
}

/// What a [`PreparedRun`] produced, on its way back to
/// [`QuerySession::finish_run`](crate::QuerySession::finish_run).
///
/// Opaque: the session turns it into [`RunResults`](crate::RunResults). A
/// cancelled run carries no partial output - the previous results stand.
pub struct RunOutcome {
    evaluation: Evaluation,
    handle: RunHandle,
}

enum Evaluation {
    Cancelled,
    Completed {
        product: RunProduct,
        track_data: RunTrackData,
    },
}

impl RunOutcome {
    pub(crate) fn belongs_to(&self, handle: &RunHandle) -> bool {
        Arc::ptr_eq(&self.handle.cancel, &handle.cancel)
    }

    /// The evaluated product, or `None` when the run was cancelled.
    pub(crate) fn into_product(self) -> Option<(RunProduct, RunTrackData)> {
        match self.evaluation {
            Evaluation::Completed {
                product,
                track_data,
            } => Some((product, track_data)),
            Evaluation::Cancelled => None,
        }
    }
}

/// A run's product, dispatched on the source of its queries.
pub(crate) enum RunProduct {
    /// A standalone channel-source run. Boxed: several times the size of the
    /// pipeline variant.
    Channel(Box<ChannelRun>),
    /// A composed points pipeline.
    Points(PointsRun),
}

/// A points pipeline's output with every query's aggregate table columns
/// valued over each of its matches, still at the evaluator's own point indices.
pub(crate) struct PointsRun {
    pub(crate) queries: Vec<PointsQueryRun>,
    pub(crate) hidden: Vec<TrackMatches>,
    pub(crate) draws: Vec<DrawContribution>,
}

impl PointsRun {
    fn with_aggregates_valued(
        PipelineOutput {
            queries,
            hidden,
            draws,
        }: PipelineOutput,
        providers: &[(TrackRef, SliceProvider<'_>)],
    ) -> Self {
        Self {
            queries: queries
                .into_iter()
                .map(|query| PointsQueryRun::with_aggregates_valued(query, providers))
                .collect(),
            hidden,
            draws,
        }
    }
}

/// One query of a points pipeline: what it counted, how it changes the map, the
/// columns its match table lists, and its matches with their aggregate values.
pub(crate) struct PointsQueryRun {
    pub(crate) mode: DisplayMode,
    pub(crate) columns: Vec<TableColumn>,
    pub(crate) summary: RunSummary,
    pub(crate) matches: Vec<TrackMatchValues>,
}

impl PointsQueryRun {
    fn with_aggregates_valued(
        QueryOutput {
            mode,
            matches,
            columns,
            summary,
        }: QueryOutput,
        providers: &[(TrackRef, SliceProvider<'_>)],
    ) -> Self {
        Self {
            matches: matches
                .iter()
                .filter_map(|track_matches| {
                    let provider = providers
                        .iter()
                        .find(|(track, _)| *track == track_matches.track)?;
                    Some(TrackMatchValues {
                        track: track_matches.track,
                        matches: matches_with_aggregates_valued(
                            &track_matches.ranges,
                            &columns,
                            &provider.1,
                        ),
                    })
                })
                .collect(),
            mode,
            columns,
            summary,
        }
    }
}

/// Each of `ranges` as a match, with every aggregate column of `columns`
/// reduced over it.
fn matches_with_aggregates_valued(
    ranges: &[Range<usize>],
    columns: &[TableColumn],
    provider: &SliceProvider<'_>,
) -> Vec<MatchValues> {
    ranges
        .iter()
        .map(|rows| MatchValues {
            rows: rows.clone(),
            aggregates: gt_query::aggregate_columns(columns)
                .map(|column| column.value_over_match(provider, rows.clone()))
                .collect(),
        })
        .collect()
}

fn channel_matches_with_aggregates_valued(
    ranges: &[Range<usize>],
    columns: &[TableColumn],
    timeline: &ChannelTimeline,
) -> Vec<MatchValues> {
    let aggregates: Vec<&AggregateColumn> = gt_query::aggregate_columns(columns).collect();
    ranges
        .iter()
        .map(|rows| MatchValues {
            rows: rows.clone(),
            aggregates: aggregates
                .iter()
                .map(|column| column.value_over_channel_match(timeline, rows.clone()))
                .collect(),
        })
        .collect()
}

/// A channel-source run's raw output, before the panel projection.
pub(crate) struct ChannelRun {
    pub(crate) channel: String,
    /// Component labels for a vector channel (`["x","y","z"]`), empty for a
    /// scalar. Column headers for the sample table.
    pub(crate) components: Vec<String>,
    /// The query's aggregate `table` columns, in table order.
    pub(crate) aggregate_columns: Vec<AggregateColumn>,
    pub(crate) summary: RunSummary,
    pub(crate) tracks: Vec<ChannelTrackResult>,
    /// The map effect: matched sample spans projected onto the track as
    /// enclosing nav-point ranges, honoring the query's draw/keep/hide mode.
    pub(crate) matches: QueryMatches,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gt_types::satellites::{Constellation, Satellite, Satellites};
    use gt_types::time_types::GpsTime;
    use gt_types::tpv::TimePositionVelocity;
    use gt_types::{Latitude, LoadedFile, Longitude, NavPoint};
    use jiff::{SignedDuration, Timestamp};

    use crate::session::QuerySession;
    use crate::test_util::{self, LoadedState};

    fn recording_with_points_and_channel(point_count: usize) -> LoadedFile {
        let start = Timestamp::from_second(test_util::TEST_EPOCH).expect("valid epoch");
        let points: Vec<NavPoint> = (0..point_count)
            .map(|index| {
                let time = GpsTime::from_utc(start + SignedDuration::from_secs(index as i64));
                let tpv = TimePositionVelocity::builder()
                    .time(time)
                    .lat(Latitude::new(55.5 + index as f64 * 1e-5))
                    .lon(Longitude::new(12.25 + index as f64 * 1e-5))
                    .build();
                let satellites = (0..SATS_PER_POINT)
                    .map(|prn| {
                        Satellite::new(
                            Constellation::Gps,
                            prn + 1,
                            Some(45.0),
                            Some((prn * 30) as f32),
                            Some(40.0),
                            true,
                        )
                    })
                    .collect();
                NavPoint::new(tpv, Some(Satellites::new(Some(time), None, satellites)))
            })
            .collect();
        let samples: Vec<(i64, f64)> = (0..point_count)
            .map(|index| (index as i64, index as f64))
            .collect();
        let mut track = gt_test_utils::loaded_track_with_points(points);
        track.channels = Arc::new(vec![test_util::scalar_channel(
            "accel",
            Some("g"),
            &samples,
        )]);
        gt_test_utils::loaded_file_with_tracks(vec![track])
    }

    #[test]
    fn start_run_shares_track_points_and_channels_without_size_dependent_allocations() {
        let query = "points | where sats_fix > 0";

        let small_state = LoadedState::of(recording_with_points_and_channel(2));
        let mut small_session = QuerySession::new();
        small_session.set_text(query.to_owned());
        small_session.sync_checks(&small_state.schema());
        let mut small_prepared = None;
        let small_allocs = allocation_counter::measure(|| {
            small_prepared = small_session.start_run(small_state.inputs());
        });
        let small_prepared = small_prepared.expect("small query prepares");

        let large_state = LoadedState::of(recording_with_points_and_channel(200));
        let mut large_session = QuerySession::new();
        large_session.set_text(query.to_owned());
        large_session.sync_checks(&large_state.schema());
        let mut large_prepared = None;
        let large_allocs = allocation_counter::measure(|| {
            large_prepared = large_session.start_run(large_state.inputs());
        });
        let large_prepared = large_prepared.expect("large query prepares");

        let small_track = &small_state.inputs().loaded_files.files()[0].tracks[0];
        let large_track = &large_state.inputs().loaded_files.files()[0].tracks[0];
        assert!(Arc::ptr_eq(
            &small_prepared.tracks[0].points,
            &small_track.points
        ));
        assert!(Arc::ptr_eq(
            &small_prepared.tracks[0].channels,
            &small_track.channels
        ));
        assert!(Arc::ptr_eq(
            &large_prepared.tracks[0].points,
            &large_track.points
        ));
        assert!(Arc::ptr_eq(
            &large_prepared.tracks[0].channels,
            &large_track.channels
        ));
        assert_eq!(small_allocs.count_total, large_allocs.count_total);
        assert_eq!(small_allocs.bytes_total, large_allocs.bytes_total);
    }

    const SATS_PER_POINT: u32 = 12;
}
