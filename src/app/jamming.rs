//! Interference fetch worker and archive ingest.
//!
//! Follows [`super::snap`]: owned by the app, a background thread per
//! request reporting over an mpsc channel, `request_repaint` on every
//! message.
//!
//! Loading a track queues the UTC days it spans. A day already in the
//! archive is never requested, so the queue shrinks to nothing as the
//! archive fills. One request is in flight at a time.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{NaiveDate, NaiveTime, TimeDelta};
use egui::Context;
use gt_fetch::{Transport, TransportSource};
use gt_jam::calendar::{self, DayOutlook};
use gt_jam::dataset::JamDataset;
use gt_jam::day_selection::{DaySelection, EmptyReason};
use gt_jam::transport::{self, FetchOutcome, REQUEST_INTERVAL};
use gt_jam::wire::{self, ParseWarningReporter};
use gt_loaded_files::LoadedFilesView;
use gt_pending_writes::PendingWrites;
use gt_query_run::JammingValues;
#[cfg(test)]
use gt_store::Store;
use gt_store::{
    ArchiveUsage, EnvironmentArchive, InterferenceArchive, JamStore, JamStoreError,
    ReadOnlyJamStore, WritableArchive,
};
use gt_types::{Generation, TimeRange, TrackRef};
use gt_ui_types::{ArcIdentity, JammingContextSample, JammingPoint, JammingSeries};
use jiff::Timestamp;
use jiff::civil::Date;
use rustc_hash::{FxHashMap, FxHashSet};

use super::civil_date;
use super::context_line::{self, ContextSampleCache, ContextSource, ContextSpan};
use super::day_fetch_dispatch::{self, DayFetch};
use super::day_fetch_queue::DayFetchQueue;
use super::day_fetch_transport::DayFetchTransport;
use super::day_index_read_retry::DayIndexReadRetry;
use super::environment_storage::PrunedDays;
use super::fix_positions::FixPositionTimeline;
use super::tec;
use super::track_day_values::{ArchivedTrackValues, TrackValuesByArchivedDays};
use super::unarchived_day::UnarchivedDay;

/// What one day's fetch produced.
enum JamMessage {
    /// The host has no dataset for the day.
    Missing {
        day: Date,
        pending: bool,
    },
    Stored {
        day: Date,
        cells: usize,
    },
    Unarchived(UnarchivedDay),
}

impl JamMessage {
    fn day(&self) -> Date {
        match self {
            Self::Stored { day, .. } | Self::Missing { day, .. } => *day,
            Self::Unarchived(unarchived) => civil_date::to_jiff(unarchived.day()),
        }
    }
}

impl From<UnarchivedDay> for JamMessage {
    fn from(unarchived: UnarchivedDay) -> Self {
        Self::Unarchived(unarchived)
    }
}

/// One track's interference, resolved from a set of archived days.
struct ResolvedTrackInterference {
    plot_points: Arc<Vec<JammingPoint>>,
    /// Absent when the archive valued none of the track's fixes, which is
    /// also when the track has no line on the plot.
    query_values: Option<Arc<Vec<Option<f64>>>>,
}

impl ResolvedTrackInterference {
    /// The points the plot draws for the track, absent when the archive
    /// valued none of its fixes.
    fn valued_plot_points(&self) -> Option<Arc<Vec<JammingPoint>>> {
        self.query_values
            .is_some()
            .then(|| Arc::clone(&self.plot_points))
    }

    /// One point per fix, valued from the dataset of the fix's own day.
    fn resolve(
        store: Option<&ReadOnlyJamStore>,
        datasets: &mut FxHashMap<Date, Option<JamDataset>>,
        track: &gt_types::LoadedTrack,
    ) -> Self {
        let plot_points: Vec<JammingPoint> = track
            .points
            .iter()
            .enumerate()
            .map(|(index, point)| {
                let time = point.tpv.time().utc();
                let day = civil_date::to_jiff(time.date_naive());
                let dataset = datasets.entry(day).or_insert_with(|| {
                    store.and_then(|store| {
                        store
                            .dataset(day)
                            .inspect_err(|err| {
                                log::error!("Reading interference cells for {day}: {err}");
                            })
                            .ok()
                            .flatten()
                    })
                });
                // A fix of a track with no geometry is nowhere: no cell of the
                // archive covers it.
                let observation = dataset
                    .as_ref()
                    .zip(track.resolved_position_at(index))
                    .and_then(|(dataset, (lat, lon))| dataset.observation_at(lat, lon));
                let rate = observation.and_then(gt_jam::wire::HexObservation::rate);
                JammingPoint {
                    x_secs: time.timestamp() as f64,
                    percent: rate.map(gt_jam::wire::InterferenceRate::percent),
                    aircraft: rate.map_or(0, |rate| rate.aircraft),
                    bad: observation.map_or(0, |observation| observation.bad),
                }
            })
            .collect();
        let query_values = plot_points
            .iter()
            .any(|point| point.percent.is_some())
            .then(|| {
                Arc::new(
                    plot_points
                        .iter()
                        .map(|point| point.percent)
                        .collect::<Vec<_>>(),
                )
            });
        Self {
            plot_points: Arc::new(plot_points),
            query_values,
        }
    }
}

/// Queues interference days and ingests them into the archive.
pub struct JammingScheduler {
    ctx: Context,
    tx: mpsc::Sender<JamMessage>,
    rx: mpsc::Receiver<JamMessage>,
    base_url: String,
    /// `None` disables fetching: no archive was opened. A read-only session
    /// has one here, and [`Self::writable_archive`] is [`None`].
    store: Option<InterferenceArchive>,
    /// Built by [`DayFetchTransport::unpaced`]: [`dispatch_delay`] spaces this
    /// scheduler's requests.
    transport: DayFetchTransport,
    days: DayFetchQueue,
    /// Cells archived per day, read from the archive's day index and updated
    /// on ingest, so the display toggle does not open the archive per frame.
    /// Ordered so the days a plot span holds are a range query. Assumes this
    /// process is the archive's only writer.
    archived_cells: BTreeMap<Date, u32>,
    day_index_read: DayIndexReadRetry,
    /// The day the overlay draws, and its cells, loaded from the archive on
    /// demand and kept until the shown day changes. A day is never
    /// re-ingested - `insert_day` rejects one already stored - so a loaded
    /// day cannot go out of date.
    shown: Option<(Date, JamDataset)>,
    /// Which day the overlay shows, and the stepper's bounds.
    selection: DaySelection,
    /// Days the host has no dataset for, which the legend distinguishes from
    /// a day nothing was downloaded for.
    refused: FxHashSet<Date>,
    interference_by_track: TrackValuesByArchivedDays<ResolvedTrackInterference>,
    /// The line drawn across the plot's whole span, one sample per archived
    /// day.
    context: ContextSampleCache<JammingContextSample>,
    /// When the last request was handed to a worker, so [`REQUEST_INTERVAL`]
    /// is honoured across days.
    last_request: Option<Instant>,
    /// Registers every archive insert, and rejects the ones that would start
    /// after shutdown began.
    pending_writes: PendingWrites,
}

impl JammingScheduler {
    pub fn new(
        ctx: Context,
        store: Option<InterferenceArchive>,
        base_url: String,
        transport_source: TransportSource,
        pending_writes: PendingWrites,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut scheduler = Self {
            archived_cells: BTreeMap::new(),
            day_index_read: DayIndexReadRetry::for_archive(
                EnvironmentArchive::AircraftInterference,
            ),
            shown: None,
            selection: DaySelection::new(None, calendar::today_utc()),
            refused: FxHashSet::default(),
            interference_by_track: TrackValuesByArchivedDays::default(),
            context: ContextSampleCache::default(),
            ctx,
            tx,
            rx,
            base_url,
            store: None,
            transport: DayFetchTransport::unpaced(
                transport_source,
                EnvironmentArchive::AircraftInterference,
            ),
            days: DayFetchQueue::default(),
            last_request: None,
            pending_writes,
        };
        scheduler.adopt_store(store);
        scheduler
    }

    /// Take an opened archive, reading how many cells it holds for each day.
    pub fn adopt_store(&mut self, store: Option<InterferenceArchive>) {
        self.store = store;
        self.interference_by_track = TrackValuesByArchivedDays::default();
        self.archived_cells = BTreeMap::new();
        self.read_the_day_index();
    }

    /// Reads how many cells the archive holds for each day it holds, keeping
    /// the counts already read when another process has the file open.
    fn read_the_day_index(&mut self) {
        if let Some(cells) = self.day_index_read.read_the_day_index_of(
            &self.ctx,
            self.store.as_ref(),
            archived_cells_of,
        ) {
            self.archived_cells = cells;
        }
    }

    fn reread_the_day_index_when_due(&mut self, now: Instant) {
        if self.day_index_read.is_due(now) {
            self.read_the_day_index();
        }
    }

    /// A scheduler with no archive to write to, so it fetches nothing.
    #[cfg(test)]
    fn disabled(ctx: Context) -> Self {
        Self::new(
            ctx,
            None,
            gt_jam::DEFAULT_BASE_URL.to_owned(),
            TransportSource::Offline,
            PendingWrites::default(),
        )
    }

    /// Queue the days a recording spans.
    ///
    /// Days outside the coverage window, already archived, or already
    /// queued are dropped. A recording spanning more than
    /// [`calendar::MAX_DAYS_PER_TRACK`] queues nothing.
    pub fn request_days_for(&mut self, range: TimeRange) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let Some(days) = calendar::days_spanned(
            tec::jiff_timestamp(range.start),
            tec::jiff_timestamp(range.end),
        ) else {
            log::info!(
                "A recording spanning {} is past the {}-day limit; no interference days queued",
                range.duration(),
                calendar::MAX_DAYS_PER_TRACK
            );
            return;
        };
        let today = calendar::today_utc();
        if let Some(first) = days.first() {
            self.selection.adopt_default(*first);
        }
        for day in days {
            if calendar::day_outlook(day, today) != DayOutlook::Fetchable {
                continue;
            }
            let needs_fetch = store.read().contains(day).map(|archived| !archived);
            self.days
                .request_recording_day(civil_date::to_chrono(day).unwrap_or_default(), needs_fetch);
        }
        self.start_next();
    }

    /// Queue every unarchived day in `from..=to`, as one backfill.
    ///
    /// Returns how many days were queued, or [`None`] when there is no
    /// archive to write them to.
    pub fn backfill(&mut self, from: NaiveDate, to: NaiveDate) -> Option<usize> {
        let store = self.store.clone()?;
        let total = self.days.start_backfill(
            calendar::fetchable_days(
                civil_date::to_jiff(from),
                civil_date::to_jiff(to),
                calendar::today_utc(),
            )
            .into_iter()
            .filter_map(civil_date::to_chrono),
            |day| {
                store
                    .read()
                    .contains(civil_date::to_jiff(day))
                    .map(|archived| !archived)
            },
        );
        log::info!("Backfilling interference for {total} days between {from} and {to}");
        self.start_next();
        Some(total)
    }

    /// Whether there is an archive to download into. Grays the backfill
    /// control when there is not.
    pub fn archive_available(&self) -> bool {
        self.store.is_some()
    }

    /// The archive to write to, for the settings page's delete and for the
    /// fetch workers. [`None`] in a read-only session, where the delete
    /// controls are grayed.
    pub fn writable_archive(&self) -> Option<WritableArchive<JamStore>> {
        self.store.as_ref()?.writer(&self.pending_writes)
    }

    /// What the archive holds, as the environment storage rows show it.
    pub fn archive_usage(&self) -> Option<ArchiveUsage> {
        let store = self.store.as_ref()?;
        Some(ArchiveUsage::measure(
            store.read().path(),
            self.archived_cells
                .keys()
                .copied()
                .filter_map(civil_date::to_chrono),
        ))
    }

    /// How many archived days a delete of `pruned` would remove.
    pub fn archived_days_covered(&self, pruned: PrunedDays) -> usize {
        pruned.count_covered(
            self.archived_cells
                .keys()
                .copied()
                .filter_map(civil_date::to_chrono),
        )
    }

    /// Drop what this scheduler holds for the days a delete removed from the
    /// archive.
    pub fn forget_pruned_days(&mut self, pruned: PrunedDays) {
        self.archived_cells
            .retain(|day, _| !pruned.covers(civil_date::to_chrono(*day).unwrap_or_default()));
        self.interference_by_track.forget_pruned_days(pruned);
        self.refused
            .retain(|day| !pruned.covers(civil_date::to_chrono(*day).unwrap_or_default()));
        self.context.forget_pruned_days(pruned);
        self.days.forget_pruned_days(pruned);
    }

    /// The queued, in-flight and failed days, as the settings page reports
    /// them and the download control drives them.
    pub fn fetch_queue(&self) -> &DayFetchQueue {
        &self.days
    }

    pub fn fetch_queue_mut(&mut self) -> &mut DayFetchQueue {
        &mut self.days
    }

    /// Apply finished fetches and start the next queued day.
    pub fn poll(&mut self) {
        self.reread_the_day_index_when_due(Instant::now());
        while let Ok(message) = self.rx.try_recv() {
            self.days
                .finish_day(civil_date::to_chrono(message.day()).unwrap_or_default());
            match message {
                JamMessage::Stored { day, cells } => {
                    log::info!("Archived {cells} interference cells for {day}");
                    self.archived_cells
                        .insert(day, u32::try_from(cells).unwrap_or(u32::MAX));
                    let chrono_day = civil_date::to_chrono(day).unwrap_or_default();
                    self.days.mark_archived(chrono_day);
                    self.context.forget(chrono_day);
                }
                JamMessage::Missing { day, pending } => {
                    log::info!(
                        "No interference data published for {day}{}",
                        if pending { " yet" } else { "" }
                    );
                    self.refused.insert(day);
                }
                JamMessage::Unarchived(unarchived) => {
                    unarchived.log_and_record_failure("interference data", &mut self.days);
                }
            }
        }
        self.start_next();
    }

    /// Why the overlay is drawing nothing, or [`None`] when it has cells.
    pub fn empty_reason(&self) -> Option<EmptyReason> {
        let archived = self
            .selection
            .day()
            .map_or(0, |day| self.archived_cells(day));
        let refused = self
            .selection
            .day()
            .is_some_and(|day| self.refused.contains(&day));
        self.selection.empty_reason(archived, refused)
    }

    /// Cells archived for `day`.
    fn archived_cells(&self, day: Date) -> usize {
        self.archived_cells
            .get(&day)
            .map_or(0, |&cells| cells as usize)
    }

    pub(super) fn track_values_generation(&self) -> Generation<ArchivedTrackValues> {
        self.interference_by_track.generation()
    }

    /// Interference values for the plot: one point per fix of every loaded
    /// track, from that fix's own UTC day.
    pub fn plot_series(&mut self, files: LoadedFilesView<'_>) -> JammingSeries {
        self.interference_by_track.sync_recordings(files);
        let mut series = JammingSeries::default();
        let mut live: FxHashSet<TrackRef> = FxHashSet::default();
        // Shared across tracks: recordings loaded together often span the same
        // day.
        let mut datasets: FxHashMap<Date, Option<JamDataset>> = FxHashMap::default();

        for (fi, file) in files.files().iter().enumerate() {
            for (ti, track) in file.tracks.iter().enumerate() {
                let track_ref =
                    TrackRef::new(gt_types::FileIdx::new(fi), gt_types::TrackIdx::new(ti));
                live.insert(track_ref);

                let archived_days = self.days_available_for(track);
                let resolved = self
                    .interference_by_track
                    .resolve(track_ref, archived_days, || {
                        ResolvedTrackInterference::resolve(
                            self.store.as_ref().map(InterferenceArchive::read),
                            &mut datasets,
                            track,
                        )
                    });
                if let Some(points) = resolved.valued_plot_points() {
                    series.points_by_track.insert(track_ref, points);
                }
            }
        }
        self.interference_by_track.retain_loaded_tracks(&live);
        series
    }

    /// The interference line across `span`: one sample per archived UTC day,
    /// read at the cell the receiver was in nearest that day's midpoint in
    /// time.
    ///
    /// Days the archive holds nothing for break the line, so what it draws is
    /// what has been downloaded.
    pub fn context_line(
        &mut self,
        span: ContextSpan,
        positions: &Arc<FixPositionTimeline>,
    ) -> Arc<Vec<JammingContextSample>> {
        let source = ContextSource {
            span,
            archived_days: self.archived_days_in(span),
            positions: Some(ArcIdentity::of(positions)),
        };
        let store = self.store.clone();
        let positions = Arc::clone(positions);
        self.context.resolve(
            source,
            |day| {
                context_day(
                    store.as_ref().map(InterferenceArchive::read),
                    &positions,
                    day,
                )
            },
            |day| {
                Some(JammingContextSample {
                    start_secs: context_line::midnight_secs(day),
                    percent: None,
                    aircraft: 0,
                    bad: 0,
                })
            },
        )
    }

    /// The days inside `span` the archive holds cells for, oldest first.
    fn archived_days_in(&self, span: ContextSpan) -> Vec<NaiveDate> {
        let span_days = span.days();
        self.archived_cells
            .range(civil_date::to_jiff(*span_days.start())..=civil_date::to_jiff(*span_days.end()))
            .filter(|&(_, &cells)| cells > 0)
            .filter_map(|(&day, _)| civil_date::to_chrono(day))
            .collect()
    }

    /// Dense per-fix interference percentages for the query providers, one
    /// entry per track the archive valued when [`Self::plot_series`] last
    /// resolved it.
    ///
    /// The `Arc` identities hold until the archive gains a day a track spans:
    /// the query fingerprint compares them to determine whether a run's results
    /// still describe the data on display. Shaped like the snap-error values
    /// so both reach the provider the same way.
    pub fn query_values(&self) -> JammingValues {
        self.interference_by_track
            .iter_unsorted()
            .filter_map(|(track, resolved)| {
                Some((track, Arc::clone(resolved.query_values.as_ref()?)))
            })
            .collect()
    }

    /// The archived days the track's fixes fall in, as the cache key: a
    /// track's points change exactly when this set does.
    fn days_available_for(&self, track: &gt_types::LoadedTrack) -> Vec<NaiveDate> {
        let range = track.metadata.time_range;
        calendar::days_spanned(
            tec::jiff_timestamp(range.start),
            tec::jiff_timestamp(range.end),
        )
        .unwrap_or_default()
        .into_iter()
        .filter(|day| self.archived_cells(*day) > 0)
        .filter_map(civil_date::to_chrono)
        .collect()
    }

    /// The selected day's cells and the day selection, borrowed apart so the
    /// map can draw one while the stepper mutates the other. Loads the day
    /// from the archive the first time it is shown.
    pub fn overlay_state(&mut self) -> (Option<&JamDataset>, &mut DaySelection) {
        let day = self.selection.day();
        if self
            .shown
            .as_ref()
            .is_none_or(|(shown, _)| Some(*shown) != day)
        {
            self.shown = day.and_then(|day| self.load_dataset(day).map(|dataset| (day, dataset)));
        }
        let dataset = self
            .shown
            .as_ref()
            .filter(|(shown, _)| Some(*shown) == day)
            .map(|(_, dataset)| dataset);
        (dataset, &mut self.selection)
    }

    fn load_dataset(&self, day: Date) -> Option<JamDataset> {
        if self
            .archived_cells
            .get(&day)
            .is_none_or(|&cells| cells == 0)
        {
            return None;
        }
        self.store
            .as_ref()?
            .read()
            .dataset(day)
            .inspect_err(|err| log::error!("Reading interference cells for {day}: {err}"))
            .ok()
            .flatten()
    }

    /// Point the scheduler at `base_url`.
    ///
    /// A changed host drops the queue, the days requested of the old host,
    /// its refusals, its failures and the running backfill. `archived_cells`
    /// is kept - a day already archived does not depend on which host served
    /// it.
    pub fn set_base_url(&mut self, base_url: &str) {
        if self.base_url == base_url {
            return;
        }
        base_url.clone_into(&mut self.base_url);
        self.transport.drop_the_connection();
        self.refused.clear();
        self.days.forget_host();
    }

    fn start_next(&mut self) {
        let Some(fetch) = DayFetch::take_next(
            self.writable_archive(),
            &self.pending_writes,
            &mut self.days,
            &mut self.transport,
        ) else {
            return;
        };
        let delay = dispatch_delay(self.last_request, Instant::now());
        self.last_request = Some(Instant::now() + delay);
        let base_url = self.base_url.clone();
        day_fetch_dispatch::spawn_fetch_thread(&self.ctx, &self.tx, "jam", fetch.day, move || {
            thread::sleep(delay);
            ingest(
                fetch.transport.as_ref(),
                &fetch.archive,
                &base_url,
                civil_date::to_jiff(fetch.day),
            )
        });
    }
}

/// How many cells the archive holds for each day it holds.
fn archived_cells_of(store: &ReadOnlyJamStore) -> Result<BTreeMap<Date, u32>, JamStoreError> {
    Ok(store
        .days()?
        .into_iter()
        .map(|stored| (stored.day, stored.cells))
        .collect())
}

/// One archived day's sample of the context line: the share over the cell the
/// receiver was in nearest the day's midpoint in time.
///
/// A day with no recording to place it at contributes nothing, and so breaks
/// the line like a day missing from the archive.
fn context_day(
    store: Option<&ReadOnlyJamStore>,
    positions: &FixPositionTimeline,
    day: NaiveDate,
) -> Vec<JammingContextSample> {
    let start = day.and_time(NaiveTime::MIN).and_utc();
    let Some((latitude, longitude)) = positions.nearest_position(start + TimeDelta::hours(12))
    else {
        return Vec::new();
    };
    let jam_day = civil_date::to_jiff(day);
    let Some(dataset) = store.and_then(|store| {
        store
            .dataset(jam_day)
            .inspect_err(|err| log::error!("Reading interference cells for {jam_day}: {err}"))
            .ok()
            .flatten()
    }) else {
        return Vec::new();
    };
    let observation = dataset.observation_at(latitude, longitude);
    let rate = observation.and_then(gt_jam::wire::HexObservation::rate);
    vec![JammingContextSample {
        start_secs: start.timestamp() as f64,
        percent: rate.map(gt_jam::wire::InterferenceRate::percent),
        aircraft: rate.map_or(0, |rate| rate.aircraft),
        bad: observation.map_or(0, |observation| observation.bad),
    }]
}

/// Delay before dispatching the next request, keeping requests to the host
/// [`REQUEST_INTERVAL`] apart.
///
/// `last_request` is when the previous request was scheduled to go out, which
/// is already in the future when that one is itself still waiting.
fn dispatch_delay(last_request: Option<Instant>, now: Instant) -> Duration {
    let Some(last) = last_request else {
        return Duration::ZERO;
    };
    (last + REQUEST_INTERVAL).saturating_duration_since(now)
}

/// Fetch `day`, parse it, and add it to the archive.
fn ingest(
    transport: &impl Transport,
    archive: &WritableArchive<JamStore>,
    base_url: &str,
    day: Date,
) -> JamMessage {
    let chrono_day = civil_date::to_chrono(day).unwrap_or_default();
    match transport::fetch_day(transport, base_url, day) {
        FetchOutcome::Served(csv) => {
            let reporter = ParseWarningReporter::default();
            let observations = match wire::parse_dataset(&csv, &reporter) {
                Ok(observations) => observations,
                Err(err) => {
                    return UnarchivedDay::failed(chrono_day, err.to_string()).into();
                }
            };
            let unusable = reporter.warnings().len() + reporter.suppressed();
            if unusable > 0 {
                log::warn!(
                    "{day}: {unusable} unusable interference rows: {:?}",
                    reporter.warnings()
                );
            }
            archive
                .write(
                    EnvironmentArchive::AircraftInterference.day_insert_registration(chrono_day),
                    |store| match store.insert_day(day, base_url, Timestamp::now(), &observations) {
                        Ok(()) => JamMessage::Stored {
                            day,
                            cells: observations.len(),
                        },
                        Err(err) => UnarchivedDay::failed(chrono_day, err.to_string()).into(),
                    },
                )
                .unwrap_or_else(|rejection| UnarchivedDay::rejected(chrono_day, rejection).into())
        }
        FetchOutcome::Missing => JamMessage::Missing {
            day,
            pending: calendar::awaiting_publication(day, calendar::today_utc()),
        },
        FetchOutcome::Failed(detail) => UnarchivedDay::failed(chrono_day, detail).into(),
    }
}

#[cfg(test)]
mod tests {
    use std::ops::RangeInclusive;

    use chrono::{DateTime, TimeDelta, Utc};
    use gt_fetch::HttpResponse;
    use gt_fetch::test_util::ScriptedTransport;
    use gt_jam::DEFAULT_BASE_URL;
    use gt_jam::dataset;
    use gt_jam::wire::HexObservation;
    use gt_loaded_files::{FileHistory, LoadedFiles};
    use gt_pending_writes::{WriteAccess, WriteRejection};
    use gt_store::WritableDayArchive as _;
    use gt_test_utils::pending_writes;
    use gt_types::{LoadedFile, LoadedTrack, fixtures};
    use rstest::rstest;
    use tempfile::TempDir;

    use crate::app::backfill::BackfillProgress;
    use crate::app::day_failures::DayFailure;
    use crate::app::day_fetch_status::{ArchivedDayCount, DayFetchStatus};
    use crate::app::fix_positions::FixPositions;

    use super::*;

    fn range(start: DateTime<Utc>, end: DateTime<Utc>) -> TimeRange {
        TimeRange::new(start, end)
    }

    fn scheduler() -> JammingScheduler {
        JammingScheduler::disabled(Context::default())
    }

    fn archive() -> (TempDir, InterferenceArchive) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = Store::open_in(dir.path())
            .open_or_create_archive::<JamStore>()
            .expect("archive");
        (dir, store)
    }

    /// The archive's writable side, registering its writes in a registry that
    /// takes them.
    fn writable(store: &InterferenceArchive) -> WritableArchive<JamStore> {
        store
            .writer(&PendingWrites::default())
            .expect("an owner session opens the archive writable")
    }

    /// Archive `day` as the fetch worker does, with the write registered.
    fn archive_day(store: &InterferenceArchive, day: Date, observations: &[HexObservation]) {
        let chrono_day = civil_date::to_chrono(day).expect("a calendar date");
        writable(store)
            .write(
                EnvironmentArchive::AircraftInterference.day_insert_registration(chrono_day),
                |archive| archive.insert_day(day, "host", Timestamp::now(), observations),
            )
            .expect("the registry takes the write")
            .expect("insert");
    }

    /// Archive-backed, and wired so no request leaves the machine.
    fn scheduler_with_archive() -> (TempDir, InterferenceArchive, JammingScheduler) {
        let (dir, store) = archive();
        let scheduler = JammingScheduler::new(
            Context::default(),
            Some(store.clone()),
            DEFAULT_BASE_URL.to_owned(),
            TransportSource::Offline,
            PendingWrites::default(),
        );
        (dir, store, scheduler)
    }

    /// Days the archive already holds are not queued.
    #[test]
    fn a_backfill_queues_only_the_unarchived_days_in_range() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        for archived in [Date::constant(2026, 7, 21), Date::constant(2026, 7, 22)] {
            archive_day(&store, archived, &[]);
        }

        let queued = scheduler.backfill(fixtures::date(2026, 7, 20), fixtures::date(2026, 7, 26));
        assert_eq!(queued, Some(5), "seven days in range, two already held");
    }

    /// A range entirely outside the coverage window requests nothing.
    #[test]
    fn a_backfill_outside_coverage_queues_nothing() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        assert_eq!(
            scheduler.backfill(fixtures::date(2019, 1, 1), fixtures::date(2020, 1, 1)),
            Some(0)
        );
        assert_eq!(scheduler.days.backfill_progress(), None);
    }

    /// No archive is distinct from an empty range.
    #[test]
    fn a_backfill_without_an_archive_reports_no_archive() {
        let mut scheduler = scheduler();
        assert!(!scheduler.archive_available());
        assert_eq!(
            scheduler.backfill(fixtures::date(2026, 7, 20), fixtures::date(2026, 7, 26)),
            None
        );
        assert_eq!(scheduler.days.backfill_progress(), None);
    }

    /// Every outcome retires its day, so a range of missing or failing days
    /// still reaches its total.
    #[rstest]
    #[case::stored(JamMessage::Stored { day: Date::constant(2026, 7, 20), cells: 1 })]
    #[case::missing(JamMessage::Missing { day: Date::constant(2026, 7, 20), pending: false })]
    #[case::failed(UnarchivedDay::failed(fixtures::date(2026, 7, 20), "boom".to_owned()).into())]
    #[case::rejected(
        UnarchivedDay::rejected(fixtures::date(2026, 7, 20), WriteRejection::ShuttingDown).into()
    )]
    fn progress_advances_on_every_outcome(#[case] message: JamMessage) {
        let mut scheduler = scheduler();
        let days = [fixtures::date(2026, 7, 20), fixtures::date(2026, 7, 21)];
        scheduler.days.queue_backfill_of(&days);
        assert_eq!(
            scheduler.days.backfill_progress(),
            Some(BackfillProgress { done: 0, total: 2 })
        );

        scheduler.tx.send(message).expect("send");
        scheduler.poll();
        assert_eq!(
            scheduler.days.backfill_progress(),
            Some(BackfillProgress { done: 1, total: 2 })
        );
    }

    #[rstest]
    #[case::the_first_request(None, Duration::ZERO)]
    #[case::right_after_one(Some(Duration::ZERO), REQUEST_INTERVAL)]
    #[case::part_way_through(Some(REQUEST_INTERVAL), Duration::ZERO)]
    #[case::long_after_one(Some(REQUEST_INTERVAL * 4), Duration::ZERO)]
    fn requests_are_spaced_by_the_host_interval(
        #[case] since_last: Option<Duration>,
        #[case] expected: Duration,
    ) {
        let now = Instant::now() + REQUEST_INTERVAL * 8;
        let last = since_last.and_then(|elapsed| now.checked_sub(elapsed));
        assert_eq!(dispatch_delay(last, now), expected);
    }

    /// A request still waiting pushes the one behind it out by a further
    /// interval, so a queue of days does not all fire at once.
    #[test]
    fn a_pending_request_delays_the_next_one_further() {
        let now = Instant::now();
        let scheduled = now + REQUEST_INTERVAL;
        assert_eq!(dispatch_delay(Some(scheduled), now), REQUEST_INTERVAL * 2);
    }

    /// With one, the day goes out and the backfill keeps running.
    #[test]
    fn a_backfill_dispatches_its_first_day() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        scheduler
            .days
            .queue_backfill_of(&[fixtures::date(2026, 7, 20), fixtures::date(2026, 7, 21)]);
        scheduler.start_next();

        assert!(scheduler.days.is_fetching());
        assert_eq!(
            scheduler.days.backfill_progress(),
            Some(BackfillProgress { done: 0, total: 2 })
        );
    }

    /// A failure reaches the settings page's list.
    #[test]
    fn a_failed_day_is_reported() {
        let mut scheduler = scheduler();
        scheduler
            .tx
            .send(
                UnarchivedDay::failed(
                    fixtures::date(2026, 7, 20),
                    "HTTP 500 Internal Server Error".to_owned(),
                )
                .into(),
            )
            .expect("send");
        scheduler.poll();

        assert_eq!(
            scheduler.days.failures(),
            [DayFailure {
                day: fixtures::date(2026, 7, 20),
                detail: "HTTP 500 Internal Server Error".to_owned(),
            }]
        );
    }

    /// A rejected insert is not a fetch failure: the day was downloaded and
    /// discarded, and the settings page has nothing to report about it.
    #[test]
    fn a_day_discarded_unarchived_is_not_reported_as_a_failure() {
        let mut scheduler = scheduler();
        scheduler
            .tx
            .send(
                UnarchivedDay::rejected(
                    fixtures::date(2026, 7, 20),
                    WriteRejection::ReadOnlySession,
                )
                .into(),
            )
            .expect("send");

        scheduler.poll();

        assert!(scheduler.days.failures().is_empty());
    }

    /// A day queued while the registry rejects writes stays queued: no worker
    /// starts a download whose archive insert would be rejected.
    #[rstest]
    #[case::shutting_down(pending_writes::shutting_down_registry())]
    #[case::read_only_session(PendingWrites::new(WriteAccess::ReadOnly))]
    fn no_day_is_dispatched_while_writes_are_rejected(#[case] pending_writes: PendingWrites) {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        scheduler.pending_writes = pending_writes;

        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 17, 0),
        ));

        assert_eq!(scheduler.days.queued(), 1);
        assert!(!scheduler.days.is_fetching());
    }

    /// A read-only session holds a [`ReadOnlyJamStore`], which has no
    /// `insert_day`, so its days stay queued whatever the write registry
    /// allows.
    #[test]
    fn no_day_is_dispatched_from_a_read_only_archive() {
        let (dir, _store) = archive();
        let read_only = Store::open_in(dir.path())
            .open_existing_archive_read_only::<JamStore>()
            .expect("read the archive");
        let mut scheduler = JammingScheduler::new(
            Context::default(),
            Some(read_only),
            DEFAULT_BASE_URL.to_owned(),
            TransportSource::Offline,
            PendingWrites::default(),
        );

        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 17, 0),
        ));

        assert_eq!(scheduler.days.queued(), 1);
        assert!(!scheduler.days.is_fetching());
    }

    /// A download that finishes where the insert is rejected is discarded, and
    /// says which rejection discarded it.
    #[rstest]
    #[case::shutting_down(pending_writes::shutting_down_registry(), WriteRejection::ShuttingDown)]
    #[case::read_only_session(
        PendingWrites::new(WriteAccess::ReadOnly),
        WriteRejection::ReadOnlySession
    )]
    fn a_day_downloaded_where_the_insert_is_rejected_is_discarded(
        #[case] pending_writes: PendingWrites,
        #[case] expected: WriteRejection,
    ) {
        let (_dir, store) = archive();
        let day = Date::constant(2026, 7, 20);
        let transport = ScriptedTransport::always(Ok(HttpResponse {
            status: 200,
            body: "hex,count_good_aircraft,count_bad_aircraft\n84005c7ffffffff,412,3\n".to_owned(),
        }));

        let message = ingest(
            &transport,
            &store
                .writer(&pending_writes)
                .expect("an owner session opens the archive writable"),
            DEFAULT_BASE_URL,
            day,
        );

        let JamMessage::Unarchived(UnarchivedDay::Rejected { rejection, .. }) = message else {
            panic!("the day was archived where the insert is rejected");
        };
        assert_eq!(rejection, expected);
        assert!(store.read().days().expect("days").is_empty());
    }

    /// The status reports the day in flight, the queue behind it, and how much
    /// of what is loaded the archive holds.
    #[test]
    fn the_status_reports_the_queue_and_the_archived_recording_days() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        archive_day(&store, Date::constant(2026, 7, 20), &[]);

        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 21, 17, 0),
        ));

        assert_eq!(
            scheduler.days.fetch_status(),
            DayFetchStatus {
                fetching: Some(fixtures::date(2026, 7, 21)),
                queued: 0,
                recording_days: ArchivedDayCount {
                    days: 2,
                    archived: 1,
                },
            }
        );
    }

    /// A recording made before the host's coverage begins leaves the count
    /// empty, which the settings page shows as an absent value.
    #[test]
    fn a_day_outside_coverage_is_no_recording_day() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        scheduler.request_days_for(range(
            fixtures::utc_instant(2020, 1, 1, 0, 0),
            fixtures::utc_instant(2020, 1, 1, 1, 0),
        ));

        assert_eq!(scheduler.days.fetch_status().recording_days.days, 0);
    }

    /// An archived day moves the loaded recording's coverage up.
    #[test]
    fn archiving_a_day_covers_the_recording_day_it_belongs_to() {
        let mut scheduler = scheduler();
        scheduler
            .days
            .await_recording_day(fixtures::date(2026, 7, 20));

        scheduler
            .tx
            .send(JamMessage::Stored {
                day: Date::constant(2026, 7, 20),
                cells: 1,
            })
            .expect("send");
        scheduler.poll();

        assert_eq!(scheduler.days.fetch_status().recording_days.archived, 1);
    }

    #[test]
    fn a_scheduler_without_an_archive_queues_nothing() {
        let mut scheduler = scheduler();
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 17, 0),
        ));
        assert_eq!(scheduler.days.queued(), 0);
        assert!(!scheduler.days.is_fetching());
        assert!(scheduler.days.failures().is_empty());
    }

    /// A store is needed to reach the queue at all, so this covers the
    /// day-selection rules through the archive-backed path.
    #[test]
    fn only_fetchable_unarchived_days_are_queued() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();

        // Before coverage: rejected by the calendar, never requested.
        scheduler.request_days_for(range(
            fixtures::utc_instant(2020, 1, 1, 0, 0),
            fixtures::utc_instant(2020, 1, 1, 1, 0),
        ));
        assert_eq!(scheduler.days.queued(), 0);

        // In the future: same.
        let ahead = Utc::now() + TimeDelta::days(3);
        scheduler.request_days_for(range(ahead, ahead));
        assert_eq!(scheduler.days.queued(), 0);

        // Already archived: skipped.
        let archived = Date::constant(2026, 7, 20);
        archive_day(&store, archived, &[]);
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 17, 0),
        ));
        assert_eq!(scheduler.days.queued(), 0);
    }

    /// A read-only session reads the day index beside the instance that owns
    /// the data directory, so the read at [`JammingScheduler::adopt_store`]
    /// can fail on that instance's open. Without a re-read the session stops
    /// drawing interference for the rest of its run.
    #[test]
    fn a_day_index_read_that_failed_on_another_process_is_run_again_and_finds_the_days() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        let archived = Date::constant(2026, 7, 20);
        archive_day(&store, archived, &[]);
        let failed = scheduler.day_index_read.record_read(
            &scheduler.ctx,
            Err::<BTreeMap<Date, u32>, _>(JamStoreError::HeldByAnotherProcess),
        );
        assert_eq!(failed, None);
        assert_eq!(scheduler.archived_days_covered(PrunedDays::All), 0);

        scheduler.reread_the_day_index_when_due(Instant::now() + Duration::from_secs(60));

        assert_eq!(scheduler.archived_days_covered(PrunedDays::All), 1);
    }

    /// A day the archive lost goes back on the queue for the recording that
    /// spans it, which is what a delete leaves the scheduler to do.
    #[test]
    fn a_deleted_day_a_recording_spans_is_requested_again() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        let archived = Date::constant(2026, 7, 20);
        archive_day(&store, archived, &[]);
        scheduler.archived_cells.insert(archived, 0);
        let recording = range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 17, 0),
        );
        scheduler.request_days_for(recording);
        assert_eq!(scheduler.days.queued(), 0, "an archived day is not fetched");
        assert_eq!(scheduler.days.fetch_status().recording_days.archived, 1);

        writable(&store)
            .write(
                EnvironmentArchive::AircraftInterference.day_delete_registration(),
                |archive| archive.delete_all_days(None),
            )
            .expect("the registry takes the write")
            .expect("delete");
        scheduler.forget_pruned_days(PrunedDays::All);
        scheduler.request_days_for(recording);

        assert_eq!(scheduler.archived_days_covered(PrunedDays::All), 0);
        assert!(
            scheduler.days.is_fetching() || scheduler.days.queued() == 1,
            "the deleted day was not requested again"
        );
        assert_eq!(scheduler.days.fetch_status().recording_days.archived, 0);
    }

    /// A queued day is always dispatched, offline included: the day leaves the
    /// queue and the transport declines the request.
    #[test]
    fn a_queued_day_is_dispatched() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 17, 0),
        ));

        assert_eq!(scheduler.days.queued(), 0);
        assert!(scheduler.days.is_fetching());
    }

    /// A track spanning more than the cap queues nothing: bulk fetching is
    /// the backfill feature's job.
    #[test]
    fn an_overlong_recording_queues_nothing() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 6, 1, 0, 0),
            fixtures::utc_instant(2026, 7, 20, 0, 0),
        ));
        assert_eq!(scheduler.days.queued(), 0);
        assert!(scheduler.days.requested_days().is_empty());
    }

    /// The archive records the host, not the day's own URL: a per-day string
    /// would make the column useless for spotting a mirror change.
    #[test]
    fn an_ingested_day_records_the_host_it_came_from() {
        let (_dir, store) = archive();
        let day = Date::constant(2026, 7, 20);
        let transport = ScriptedTransport::always(Ok(HttpResponse {
            status: 200,
            body: "hex,count_good_aircraft,count_bad_aircraft\n84005c7ffffffff,412,3\n".to_owned(),
        }));

        let message = ingest(&transport, &writable(&store), DEFAULT_BASE_URL, day);
        assert!(matches!(message, JamMessage::Stored { cells: 1, .. }));

        let stored = store.read().days().expect("days");
        assert_eq!(
            stored.first().map(|entry| entry.host.as_str()),
            Some(DEFAULT_BASE_URL)
        );
    }

    #[test]
    fn a_day_the_host_does_not_have_is_not_a_failure() {
        let (_dir, store) = archive();
        let day = Date::constant(2026, 7, 20);
        let transport = ScriptedTransport::always(Ok(HttpResponse {
            status: 404,
            body: r#"{"message":"File not found"}"#.to_owned(),
        }));

        let message = ingest(&transport, &writable(&store), DEFAULT_BASE_URL, day);
        assert!(matches!(message, JamMessage::Missing { .. }));
        assert!(store.read().days().expect("days").is_empty());
    }

    /// A body that is not a dataset is reported, not archived.
    #[test]
    fn an_unparsable_body_is_a_failure() {
        let (_dir, store) = archive();
        let day = Date::constant(2026, 7, 20);
        let transport = ScriptedTransport::always(Ok(HttpResponse {
            status: 200,
            body: "<html>captive portal</html>".to_owned(),
        }));

        let message = ingest(&transport, &writable(&store), DEFAULT_BASE_URL, day);
        assert!(matches!(
            message,
            JamMessage::Unarchived(UnarchivedDay::Failed { .. })
        ));
        assert!(store.read().days().expect("days").is_empty());
    }

    /// The overlay adopts the earliest day of the loaded tracks, whichever
    /// order the loads finish in.
    #[test]
    fn the_earliest_loaded_day_is_shown() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 25, 8, 0),
            fixtures::utc_instant(2026, 7, 25, 9, 0),
        ));
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 9, 0),
        ));

        let (_, selection) = scheduler.overlay_state();
        assert_eq!(selection.day(), Some(Date::constant(2026, 7, 20)));
    }

    /// Once stepped, a later load does not move the overlay.
    #[test]
    fn a_later_load_does_not_move_a_stepped_day() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 25, 8, 0),
            fixtures::utc_instant(2026, 7, 25, 9, 0),
        ));
        scheduler.overlay_state().1.step_back();

        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 9, 0),
        ));
        let (_, selection) = scheduler.overlay_state();
        assert_eq!(selection.day(), Some(Date::constant(2026, 7, 24)));
    }

    /// A day the host refused reads differently from one never downloaded.
    #[test]
    fn a_refused_day_is_not_reported_as_undownloaded() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        let day = Date::constant(2026, 7, 20);
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 9, 0),
        ));
        assert_eq!(scheduler.empty_reason(), Some(EmptyReason::NotFetched));

        scheduler.refused.insert(day);
        assert_eq!(scheduler.empty_reason(), Some(EmptyReason::NotPublished));
    }

    /// With no track loaded the legend says so.
    #[test]
    fn no_loaded_track_means_no_day() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        assert_eq!(scheduler.empty_reason(), Some(EmptyReason::NoTrack));
        assert_eq!(scheduler.overlay_state().1.day(), None);
    }

    /// The fixture track, with the time range a real load derives from its
    /// points. `days_spanned` reads that range, not the points.
    fn track_with_time_range() -> gt_types::LoadedTrack {
        let mut track = gt_test_utils::loaded_track_with_points(gt_test_utils::nav_test_data());
        let times: Vec<_> = track
            .points
            .iter()
            .map(|point| point.tpv.time().utc())
            .collect();
        if let (Some(&start), Some(&end)) = (times.iter().min(), times.iter().max()) {
            track.metadata.time_range = gt_types::TimeRange::new(start, end);
        }
        track
    }

    /// The one loaded file the plot series is resolved over.
    fn files_holding(track: LoadedTrack) -> LoadedFiles {
        let mut files = LoadedFiles::new();
        files.push(
            LoadedFile {
                metadata: gt_test_utils::empty_file_metadata(),
                tracks: vec![track],
                event_marker_styles: FxHashMap::default(),
                orphaned_event_markers: vec![],
                load_warnings: vec![],
                source: gt_types::FileSource::GtdBytes(std::sync::Arc::from(Vec::<u8>::new())),
            },
            FileHistory::None,
        );
        files
    }

    /// A track whose fixes fall in an archived cell gets a value per fix.
    /// One whose day is not archived breaks the line instead.
    #[test]
    fn plot_points_come_from_the_fixs_own_day() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        let track = track_with_time_range();
        let day = civil_date::to_jiff(track.metadata.time_range.start.date_naive());
        let (latitude, longitude) = track
            .resolved_position_at(0)
            .expect("the fixture track is placed");
        let cell = gt_jam::dataset::cell_at(latitude, longitude).expect("cell");
        archive_day(
            &store,
            day,
            &[gt_jam::wire::HexObservation {
                cell,
                good: 90,
                bad: 10,
            }],
        );
        scheduler.archived_cells.insert(day, 1);

        let files = files_holding(track);

        let series = scheduler.plot_series(files.view());
        let points = series
            .points_by_track
            .values()
            .next()
            .expect("the track has values");
        let valued: Vec<_> = points.iter().filter(|p| p.percent.is_some()).collect();
        assert!(
            !valued.is_empty(),
            "fixes in the archived cell carry a value"
        );
        for point in &valued {
            // The share is computed in f32 and widened, so 10 % is not exact.
            let percent = point.percent.unwrap_or_default();
            assert!((percent - 10.0).abs() < 1e-6, "{percent}");
            assert_eq!(point.aircraft, 100, "the count behind the share");
        }
        // The fixture track is about a kilometre across, well inside one
        // 22 km cell, so every fix takes that cell's value.
        assert_eq!(valued.len(), points.len());
    }

    #[test]
    fn query_values_keep_their_identity_until_an_archived_day_changes_them() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        let mut track = track_with_time_range();
        let recorded = civil_date::to_jiff(track.metadata.time_range.start.date_naive());
        let next = recorded.tomorrow().expect("the day after the recording");
        track.metadata.time_range = TimeRange::new(
            track.metadata.time_range.start,
            civil_date::to_chrono(next)
                .expect("a calendar date")
                .and_time(NaiveTime::MIN)
                .and_utc(),
        );
        let (latitude, longitude) = track
            .resolved_position_at(0)
            .expect("the fixture track is placed");
        let cell = gt_jam::dataset::cell_at(latitude, longitude).expect("cell");
        let observations = [gt_jam::wire::HexObservation {
            cell,
            good: 90,
            bad: 10,
        }];
        archive_day(&store, recorded, &observations);
        scheduler.archived_cells.insert(recorded, 1);
        let files = files_holding(track);
        let track_ref = TrackRef::new(gt_types::FileIdx::new(0), gt_types::TrackIdx::new(0));
        let values_of = |values: &JammingValues| {
            values
                .get(&track_ref)
                .map(Arc::clone)
                .expect("the archived track has values")
        };

        scheduler.plot_series(files.view());
        let first_frame = values_of(&scheduler.query_values());
        let first_generation = scheduler.track_values_generation();
        scheduler.plot_series(files.view());
        let second_frame = values_of(&scheduler.query_values());
        assert_eq!(scheduler.track_values_generation(), first_generation);

        assert!(
            Arc::ptr_eq(&first_frame, &second_frame),
            "an unchanged archive hands out the values it already resolved"
        );

        archive_day(&store, next, &observations);
        scheduler.archived_cells.insert(next, 1);
        scheduler.plot_series(files.view());
        let after_archiving = values_of(&scheduler.query_values());
        assert_ne!(scheduler.track_values_generation(), first_generation);

        assert!(
            !Arc::ptr_eq(&second_frame, &after_archiving),
            "archiving a day the track spans re-resolves its values"
        );
    }

    /// The context line over the UTC days `from..=to`.
    fn context_line_over(
        scheduler: &mut JammingScheduler,
        positions: &Arc<FixPositionTimeline>,
        days: std::ops::RangeInclusive<NaiveDate>,
    ) -> Arc<Vec<JammingContextSample>> {
        let midnight = |day: NaiveDate| day.and_time(NaiveTime::MIN).and_utc().timestamp() as f64;
        scheduler.context_line(
            ContextSpan::covering(midnight(*days.start())..=midnight(*days.end())),
            positions,
        )
    }

    /// A day outside every recording is still drawn, read at the cell of the
    /// fix nearest that day in time.
    #[test]
    fn the_context_line_values_a_day_no_recording_covers() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        let track = track_with_time_range();
        let (latitude, longitude) = track
            .resolved_position_at(0)
            .expect("the fixture track is placed");
        let cell = gt_jam::dataset::cell_at(latitude, longitude).expect("cell");
        let recorded = track.metadata.time_range.start.date_naive();
        let later = recorded
            .checked_add_days(chrono::Days::new(3))
            .expect("a later day");
        for archived in [civil_date::to_jiff(recorded), civil_date::to_jiff(later)] {
            archive_day(
                &store,
                archived,
                &[gt_jam::wire::HexObservation {
                    cell,
                    good: 90,
                    bad: 10,
                }],
            );
            scheduler.archived_cells.insert(archived, 1);
        }
        let mut positions = FixPositions::default();
        let files = files_holding(track);
        let timeline = Arc::clone(positions.timeline(&files));

        let line = context_line_over(&mut scheduler, &timeline, recorded..=later);

        let percents: Vec<Option<f64>> = line.iter().map(|sample| sample.percent).collect();
        assert_eq!(percents.len(), 3, "two archived days and the gap between");
        assert!(
            percents
                .first()
                .copied()
                .flatten()
                .is_some_and(|percent| (percent - 10.0).abs() < 1e-6),
            "{percents:?}"
        );
        assert_eq!(percents.get(1), Some(&None), "the days between are a break");
        assert!(
            percents
                .get(2)
                .copied()
                .flatten()
                .is_some_and(|percent| (percent - 10.0).abs() < 1e-6),
            "the day after the recording reads the nearest fix's cell"
        );
    }

    /// With no recording loaded there is no position to read a day at, so the
    /// line stays empty.
    #[test]
    fn the_context_line_needs_a_recording_to_place_a_day_at() {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        let archived = Date::constant(2026, 7, 20);
        archive_day(&store, archived, &[]);
        scheduler.archived_cells.insert(archived, 1);

        let timeline = Arc::new(FixPositionTimeline::default());
        let chrono_day = civil_date::to_chrono(archived).expect("a calendar date");
        let line = context_line_over(&mut scheduler, &timeline, chrono_day..=chrono_day);

        assert!(line.is_empty());
    }

    #[rstest]
    #[case::past_jiff_max(
        fixtures::utc_instant(2024, 5, 10, 0, 0).timestamp() as f64..=f64::MAX
    )]
    #[case::beyond_both_calendar_ends(f64::MIN..=f64::MAX)]
    fn context_line_keeps_archived_days_when_span_exceeds_jiff_date_bounds(
        #[case] x_range: RangeInclusive<f64>,
    ) {
        let (_dir, store, mut scheduler) = scheduler_with_archive();
        let track = track_with_time_range();
        let (latitude, longitude) = track
            .resolved_position_at(0)
            .expect("the fixture track is placed");
        let cell = dataset::cell_at(latitude, longitude).expect("cell");
        let archived = civil_date::to_jiff(track.metadata.time_range.start.date_naive());
        archive_day(
            &store,
            archived,
            &[HexObservation {
                cell,
                good: 90,
                bad: 10,
            }],
        );
        scheduler.archived_cells.insert(archived, 1);
        let mut positions = FixPositions::default();
        let files = files_holding(track);
        let timeline = Arc::clone(positions.timeline(&files));

        let line = scheduler.context_line(ContextSpan::covering(x_range), &timeline);

        assert_eq!(line.len(), 1);
    }

    /// With nothing archived, the track contributes no series at all.
    #[test]
    fn a_track_with_no_archived_day_has_no_plot_series() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        let track = track_with_time_range();
        let files = files_holding(track);

        assert!(scheduler.plot_series(files.view()).is_empty());
    }

    /// A changed host drops what belonged to the old one, and keeps what
    /// does not depend on it.
    #[test]
    fn changing_the_host_drops_only_the_hosts_own_state() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        let day = Date::constant(2026, 7, 20);
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 17, 0),
        ));
        scheduler.refused.insert(day);
        scheduler.archived_cells.insert(day, 44_546);

        scheduler.set_base_url("https://mirror.example");

        assert!(
            scheduler.days.requested_days().is_empty(),
            "the old host's requests"
        );
        assert!(scheduler.refused.is_empty(), "the old host's refusals");
        assert_eq!(scheduler.days.queued(), 0);
        assert_eq!(
            scheduler.archived_cells.get(&day),
            Some(&44_546),
            "archived days do not depend on the host"
        );
    }

    #[test]
    fn setting_the_same_host_changes_nothing() {
        let (_dir, _store, mut scheduler) = scheduler_with_archive();
        let day = Date::constant(2026, 7, 20);
        scheduler.refused.insert(day);
        scheduler.request_days_for(range(
            fixtures::utc_instant(2026, 7, 20, 8, 0),
            fixtures::utc_instant(2026, 7, 20, 17, 0),
        ));
        let seen = scheduler.days.requested_days().len();

        scheduler.set_base_url(DEFAULT_BASE_URL);

        assert_eq!(scheduler.days.requested_days().len(), seen);
        assert!(scheduler.refused.contains(&day));
    }
}
