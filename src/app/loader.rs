use std::{
    collections::BTreeMap,
    fs,
    ops::Range,
    path::PathBuf,
    sync::{Arc, mpsc},
};

use egui::Context;
use gt_loaded_files::{FileHistory, LoadedFileId, RecordingLoadOrigin};
use gt_loader::{BundledLog, StoredGtdBytes};
use gt_log_view::LogAttachmentRef;
use gt_logfile::{LogText, ParsedLog, YearResolution};
use gt_pending_writes::{PendingWrites, WriteKind};
use gt_plot::{AnalysisConfig, PreparedSeries};
use gt_store::{
    AttachedLog, DatabaseRef, DbError, HistoryAccess, ReadOnlyRecordings, RecordingDebugTag,
    RecordingInsert, Recordings, StoredFixPlacementRule, StoredLayoutRevision, StoredLogSettings,
    StoredRecording, StoredTrackSnapshot, StoredTrackSplitRule, StoredTrackTable,
    TrackLayoutVisibility, TrackRange, TrackState,
};
use gt_track_builder::{
    FixPlacementRule, GeneratedMarkerConfig, SegmentationConfig, TrackLayoutConfig, TrackSplitRule,
};
use gt_types::{LoadedFile, TrackAggregates};
use jiff::{SignedDuration, Timestamp};

use super::association_batches::{LogArrival, RecordingOperationOrigin};
use super::history_db::IdentityRenameTargets;
use super::load_failures::{
    LoadFailure, LoadFailureCause, LoadReadRequest, LoadRetryAttempt, LoadSource, RecordingFileRead,
};
use crate::app::background_thread;

/// State for a single in-flight background load job, shown in the progress UI.
pub struct LoadingJob {
    pub id: u64,
    pub filename: String,
    pub progress: f32,
    pub stage: &'static str,
    /// egui frame time (`Context::input().time`, seconds) when the job was
    /// enqueued, used to display elapsed time. Must stay on the same clock as
    /// [`FinishedJob::completed_at`]. A wall-clock read leaks into snapshots
    /// and makes them racy.
    pub started_at: f64,
}

/// A load job that has finished and is waiting to be dismissed from the UI.
///
/// Shown for a few seconds with a fade-out so the user can see how long the
/// load took even if it completed quickly.
pub struct FinishedJob {
    pub filename: String,
    /// Total wall-clock time the job took, frozen at the moment of completion.
    pub elapsed_secs: f32,
    /// egui frame time (`Context::input().time`, seconds) when the job
    /// completed, used to drive the fade-out animation. Frame time keeps the
    /// animation a pure function of the deterministic clock the test harness
    /// advances - a wall-clock read here leaks into snapshots and makes them
    /// racy.
    pub completed_at: f64,
}

pub(super) struct ParsedBundledLog {
    pub name: String,
    pub parsed: ParsedLog,
}

pub(super) struct LoadedRecordingResult {
    pub file: LoadedFile,
    pub series: PreparedSeries,
    pub history: FileHistory,
    pub history_write_attempted: bool,
    pub applied_current_marker_settings: bool,
    pub placement: LoadedRecordingPlacement,
    pub bundled_logs: Vec<ParsedBundledLog>,
}

pub(super) struct LooseLogResult {
    pub filename: Option<String>,
    pub parsed: ParsedLog,
}

pub(super) struct SavedLogResult {
    pub filename: Option<String>,
    pub parsed: ParsedLog,
    pub restored: AttachedLogRestore,
}

pub(super) enum LoadCompletion {
    LooseLog {
        arrival: LogArrival,
        result: Result<LooseLogResult, LoadFailure>,
    },
    Recording {
        origin: RecordingOperationOrigin,
        result: Result<LoadedRecordingResult, LoadFailure>,
    },
    SavedLog {
        result: Result<SavedLogResult, LoadFailure>,
    },
}

impl LoadCompletion {
    pub(super) fn into_retry_result(self) -> Result<Self, LoadFailure> {
        match self {
            Self::LooseLog {
                result: Err(failure),
                ..
            }
            | Self::Recording {
                result: Err(failure),
                ..
            }
            | Self::SavedLog {
                result: Err(failure),
            } => Err(failure),
            completion => Ok(completion),
        }
    }

    #[cfg(test)]
    fn failure(self) -> Option<LoadFailure> {
        self.into_retry_result().err()
    }
}

pub(super) struct AttachedLogRestore {
    pub attachment: LogAttachmentRef,
    pub settings: StoredLogSettings,
    pub requested_by: AttachedLogRequester,
    pub parse_year_reference: Timestamp,
}

/// What requested an attachment to be read back. The app opens the viewer on
/// the log it loads only for [`AttachedLogRequester::UserOpenedTheAttachment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttachedLogRequester {
    /// The load of the recording holding the attachment, which reads back
    /// every log that recording holds.
    RecordingLoad,

    SessionHistoryRecording(LoadedFileId),

    /// The user, on the attachment's row in the log viewer's list or in the
    /// history window.
    UserOpenedTheAttachment,
}

/// Messages sent from background load threads to the UI thread via `mpsc`.
#[expect(
    clippy::large_enum_variant,
    reason = "Recording results include plot series"
)]
enum LoadMessage {
    Completed {
        id: u64,
        completion: LoadCompletion,
    },
    Progress {
        id: u64,
        fraction: f32,
        stage: &'static str,
    },
}

#[derive(Clone, Copy)]
pub struct StoredHistoryLoadSettings {
    pub config: SegmentationConfig,
    pub mode: GtdLoadMode,
    pub applied_current_marker_settings: bool,
}

pub(super) struct StoredHistoryLoad {
    pub target_recording: DatabaseRef,
    pub layout: Option<StoredLayoutRevision>,
    pub settings: Option<StoredHistoryLoadSettings>,
    rename_updates: Vec<(StoredTrackSnapshot, StoredTrackSnapshot)>,
}

impl StoredHistoryLoad {
    fn apply_to_completion(&mut self, completion: &mut LoadCompletion) {
        let LoadCompletion::Recording { result, .. } = completion else {
            return;
        };
        match result {
            Ok(loaded) => {
                let FileHistory::Recording {
                    identity,
                    db_ref,
                    track_snapshot,
                    ..
                } = &mut loaded.history
                else {
                    return;
                };
                if let Some(snapshot) = track_snapshot.as_deref_mut() {
                    let mut adopted = false;
                    for (before, after) in &self.rename_updates {
                        if snapshot.recording() == before.recording()
                            && snapshot.same_layout_and_payload(before)
                            && snapshot.rows() == after.rows()
                        {
                            *snapshot = after.clone();
                            adopted = true;
                        }
                    }
                    if adopted {
                        let recording = snapshot.recording();
                        identity.clone_from(&recording.identity);
                        *db_ref = Some(recording.clone());
                        self.layout = Some(snapshot.layout().clone());
                    }
                } else if db_ref.as_ref() != Some(&self.target_recording) {
                    identity.clone_from(&self.target_recording.identity);
                    *db_ref = Some(self.target_recording.clone());
                }
            }
            Err(failure) => {
                if let Some(LoadReadRequest::OpenStoredRecording { recording, .. }) =
                    failure.original_read_mut()
                {
                    *recording = self.target_recording.clone();
                }
            }
        }
    }
}

/// The result of a single completed background load, returned by `LoadJobs::drain`.
pub(super) struct CompletedLoad {
    pub filename: String,
    pub elapsed_secs: f32,
    pub completion: LoadCompletion,
    pub retry: Option<LoadRetryAttempt>,
    pub stored_history: Option<StoredHistoryLoad>,
}

/// Where the app puts a recording a load finished: in an entry of its own, or
/// over the entry the view already holds for that recording.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoadedRecordingPlacement {
    AddAnEntry,
    ReplaceTheLoadedEntry,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GtdLoadMode {
    DebugTimeRepair {
        backward_jump_threshold: SignedDuration,
    },
    Regular,
}

pub const DEBUG_TIME_REPAIR_DEFAULT_THRESHOLD_SECONDS: u32 =
    crate::settings::DEFAULT_DEBUG_TIME_REPAIR_BACKWARD_JUMP_THRESHOLD_SECONDS;
pub const DEBUG_TIME_REPAIR_MIN_THRESHOLD_SECONDS: u32 = 1;
pub const DEBUG_TIME_REPAIR_MAX_THRESHOLD_SECONDS: u32 = 86_400;

impl GtdLoadMode {
    pub(super) fn for_stored_recording(stored: &StoredRecording) -> Self {
        match stored.debug_tag {
            Some(RecordingDebugTag::TimeRepair) => {
                let backward_jump_threshold = stored.segmentation.map_or_else(
                    || {
                        SignedDuration::from_secs(i64::from(
                            DEBUG_TIME_REPAIR_DEFAULT_THRESHOLD_SECONDS,
                        ))
                    },
                    |settings| SignedDuration::from_micros(settings.track_split_gap_us),
                );
                Self::DebugTimeRepair {
                    backward_jump_threshold,
                }
            }
            Some(debug_tag) => {
                log::warn!(
                    "History recording has an unknown debug tag {}",
                    debug_tag.attribute_value()
                );
                Self::Regular
            }
            None => Self::Regular,
        }
    }

    pub fn debug_tag(self) -> Option<RecordingDebugTag> {
        match self {
            Self::DebugTimeRepair { .. } => Some(RecordingDebugTag::TimeRepair),
            Self::Regular => None,
        }
    }

    pub(super) fn time_repair_config(self) -> Option<gt_loader::DebugTimeRepairConfig> {
        match self {
            Self::DebugTimeRepair {
                backward_jump_threshold,
            } => Some(gt_loader::DebugTimeRepairConfig {
                backward_jump_threshold,
            }),
            Self::Regular => None,
        }
    }

    fn config_for_load(self, config: SegmentationConfig) -> SegmentationConfig {
        match self {
            Self::DebugTimeRepair {
                backward_jump_threshold,
            } => SegmentationConfig {
                track_layout: TrackLayoutConfig {
                    track_split_gap: backward_jump_threshold,
                    track_split_rule: TrackSplitRule::StepInEitherDirection,
                },
                ..config
            },
            Self::Regular => config,
        }
    }
}

/// What a load thread does with the recording the history database holds for
/// the file it loads, beyond storing that file.
#[derive(Clone, Debug)]
pub(super) enum HistoryOpen {
    /// Apply the recording's stored track table to the loaded view: number each
    /// track by the stored row from which it was reproduced, and leave the
    /// shelved ones out. The stored table is left unchanged.
    ApplyShelved {
        track_table: OpenTrackTable,
        applied_current_marker_settings: bool,
        placement: LoadedRecordingPlacement,
    },
    /// Overwrite the recording's stored track table and segmentation settings with
    /// a fresh segmentation under the load config (recalculation), which makes
    /// every track of the new table live.
    Recalculate {
        authority: RecalculationAuthority,
        snapshot: StoredTrackSnapshot,
        applied_current_marker_settings: bool,
        placement: LoadedRecordingPlacement,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum RecalculationAuthority {
    SelectedLayout,
    StoredPayload,
}

#[derive(Clone, Debug)]
pub(super) enum OpenTrackTable {
    DamagedStored(DatabaseRef),
    DiskMatch {
        database_path: PathBuf,
        snapshot: StoredTrackSnapshot,
    },
    Stored(StoredTrackSnapshot),
}

impl OpenTrackTable {
    pub(super) fn from_stored_recording(
        table: &StoredTrackTable,
        snapshot: StoredTrackSnapshot,
    ) -> Self {
        match table {
            StoredTrackTable::Damaged => Self::DamagedStored(snapshot.recording().clone()),
            StoredTrackTable::Missing | StoredTrackTable::Present(_) => Self::Stored(snapshot),
        }
    }

    fn recording(&self) -> &DatabaseRef {
        match self {
            Self::DamagedStored(recording) => recording,
            Self::DiskMatch { snapshot, .. } | Self::Stored(snapshot) => snapshot.recording(),
        }
    }
}

impl HistoryOpen {
    fn applied_current_marker_settings(&self) -> bool {
        match self {
            Self::ApplyShelved {
                applied_current_marker_settings,
                ..
            }
            | Self::Recalculate {
                applied_current_marker_settings,
                ..
            } => *applied_current_marker_settings,
        }
    }

    fn db_ref(&self) -> &DatabaseRef {
        match self {
            Self::ApplyShelved { track_table, .. } => track_table.recording(),
            Self::Recalculate { snapshot, .. } => snapshot.recording(),
        }
    }

    fn placement(&self) -> LoadedRecordingPlacement {
        match self {
            Self::ApplyShelved { placement, .. } | Self::Recalculate { placement, .. } => {
                *placement
            }
        }
    }
}

pub(super) struct FileDialogResult {
    pub selection: Option<(PathBuf, GtdLoadMode)>,
    pub recovery: Option<LoadRetryAttempt>,
}

struct PendingFileDialog {
    receiver: mpsc::Receiver<Option<(PathBuf, GtdLoadMode)>>,
    recovery: Option<LoadRetryAttempt>,
}

/// Manages the file-loading channel and all background load threads.
///
/// `loading_jobs` and `finishing_jobs` are public for the progress overlay UI.
pub(super) struct LoadJobs {
    ctx: Context,
    load_tx: mpsc::Sender<LoadMessage>,
    load_rx: mpsc::Receiver<LoadMessage>,
    pub loading_jobs: Vec<LoadingJob>,
    pub finishing_jobs: Vec<FinishedJob>,
    next_id: u64,
    retries: BTreeMap<u64, LoadRetryAttempt>,
    stored_history_loads: BTreeMap<u64, StoredHistoryLoad>,
    file_dialogs: Vec<PendingFileDialog>,
    /// Path to the history database file, forwarded to background load threads
    /// so they can insert recordings after parsing.  `None` when storage is
    /// unavailable (DB failed to open at startup).
    pub db_path: Option<PathBuf>,
    /// Analysis parameters (elevation mask) forwarded to background load threads
    /// so freshly built plot series match the rest of the plot.  Kept in sync
    /// with the plot state's analysis config by the app.
    pub analysis_config: AnalysisConfig,
    /// Registers every recording-database write a load thread makes, and
    /// rejects the ones that would start after shutdown began.
    pending_writes: PendingWrites,
}

impl LoadJobs {
    pub fn new(ctx: Context, pending_writes: PendingWrites) -> Self {
        let (load_tx, load_rx) = mpsc::channel::<LoadMessage>();
        Self {
            ctx,
            load_tx,
            load_rx,
            loading_jobs: Vec::new(),
            finishing_jobs: Vec::new(),
            next_id: 0,
            retries: BTreeMap::new(),
            stored_history_loads: BTreeMap::new(),
            file_dialogs: Vec::new(),
            db_path: None,
            analysis_config: AnalysisConfig::default(),
            pending_writes,
        }
    }

    #[cfg(test)]
    pub(super) fn controlled_recording_load_for_test(
        &mut self,
        filename: &str,
        origin: RecordingOperationOrigin,
    ) -> impl FnOnce(Result<LoadedRecordingResult, LoadFailure>) + use<> {
        let (id, tx) = self.controlled_job_for_test(filename);
        move |result| {
            tx.send(LoadMessage::Completed {
                id,
                completion: LoadCompletion::Recording { origin, result },
            })
            .expect("the app receives recording completions");
        }
    }

    #[cfg(test)]
    pub(super) fn controlled_loose_log_load_for_test(
        &mut self,
        filename: &str,
        arrival: LogArrival,
    ) -> impl FnOnce(Result<LooseLogResult, LoadFailure>) + use<> {
        let (id, tx) = self.controlled_job_for_test(filename);
        move |result| {
            tx.send(LoadMessage::Completed {
                id,
                completion: LoadCompletion::LooseLog { arrival, result },
            })
            .expect("the app receives loose log completions");
        }
    }

    #[cfg(test)]
    pub(super) fn controlled_saved_log_load_for_test(
        &mut self,
        filename: &str,
    ) -> impl FnOnce(Result<SavedLogResult, LoadFailure>) + use<> {
        let (id, tx) = self.controlled_job_for_test(filename);
        move |result| {
            tx.send(LoadMessage::Completed {
                id,
                completion: LoadCompletion::SavedLog { result },
            })
            .expect("the app receives attachment completions");
        }
    }

    /// Load a `.gtd` from a path, applying `open` to what the history database
    /// holds for it once it is parsed.
    pub fn spawn_gtd_path(
        &mut self,
        path: PathBuf,
        config: SegmentationConfig,
        mode: GtdLoadMode,
        open: Option<HistoryOpen>,
        origin: RecordingOperationOrigin,
    ) {
        let request = RecordingFileRead {
            path,
            config,
            mode,
            open,
        };
        let RecordingFileRead {
            path,
            config,
            mode,
            open,
        } = request.clone();
        let id = self.alloc_id();
        if let RecordingOperationOrigin::Retry(attempt) = &origin {
            self.retries.insert(id, *attempt);
        }
        let started_at = self.frame_time();
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_owned();
        self.loading_jobs.push(LoadingJob {
            id,
            filename: filename.clone(),
            progress: 0.0,
            stage: STAGE_STARTING,
            started_at,
        });
        let tx = self.load_tx.clone();
        let ctx = self.ctx.clone();
        let db_path = self.db_path.clone();
        let analysis = self.analysis_config;
        let pending_writes = self.pending_writes.clone();
        let config = mode.config_for_load(config);
        let log_name = filename.clone();
        log::info!("Loading file '{filename}'");
        background_thread::spawn_or_panic(format!("load-{filename}"), move || {
            let r_tx = tx.clone();
            let r_ctx = ctx.clone();
            let r_name = log_name.clone();
            let report = move |fraction: f32, stage: &'static str| {
                log::debug!("'{r_name}': {stage} ({:.0}%)", fraction * 100.0);
                r_tx.send(LoadMessage::Progress {
                    id,
                    fraction,
                    stage,
                })
                .ok();
                r_ctx.request_repaint();
            };
            report(0.05, STAGE_READING);
            let loaded = std::fs::read(&path)
                .map_err(gt_loader::LoadError::from)
                .and_then(|bytes| {
                    gt_loader::load_gtd_path_contents(
                        &bytes,
                        &path,
                        filename,
                        report,
                        &config,
                        mode.time_repair_config(),
                    )
                    .map(|loaded| (loaded, bytes))
                });
            let outcome = loaded
                .map(|(loaded, bytes)| {
                    ParsedRecording {
                        loaded,
                        db_path: db_path.as_deref(),
                        bytes: &bytes,
                        config: &config,
                        filename: &log_name,
                        pending_writes: &pending_writes,
                        open,
                        analysis,
                        mode,
                    }
                    .into_recording_result(|| {
                        tx.send(LoadMessage::Progress {
                            id,
                            fraction: PLOTTING_FRACTION,
                            stage: STAGE_PLOTTING,
                        })
                        .ok();
                        ctx.request_repaint();
                    })
                })
                .map_err(|e| {
                    LoadFailure::new(
                        LoadSource::Filename(log_name),
                        LoadFailureCause::LoadRecording(Box::new(e)),
                    )
                    .with_original_read(Some(LoadReadRequest::ReadRecordingFile(Box::new(request))))
                });
            tx.send(LoadMessage::Completed {
                id,
                completion: LoadCompletion::Recording {
                    origin,
                    result: outcome,
                },
            })
            .ok();
            ctx.request_repaint();
        });
    }

    /// Load a `.gtd` from the bytes a drop carried or the history database
    /// reconstructed, applying `open` to what the database holds for it once it
    /// is parsed.
    pub fn spawn_gtd_bytes(
        &mut self,
        bytes: Arc<[u8]>,
        filename: String,
        config: SegmentationConfig,
        mode: GtdLoadMode,
        open: Option<HistoryOpen>,
        origin: RecordingOperationOrigin,
    ) {
        let request = open
            .as_ref()
            .map(|open| LoadReadRequest::OpenStoredRecording {
                recording: open.db_ref().clone(),
                placement: open.placement(),
            });
        let id = self.alloc_id();
        if let RecordingOperationOrigin::Retry(attempt) = &origin {
            self.retries.insert(id, *attempt);
        }
        if let Some(history_open) = &open
            && origin.session_history().is_none()
        {
            let (layout, settings) = match history_open {
                HistoryOpen::ApplyShelved {
                    track_table: OpenTrackTable::Stored(snapshot),
                    applied_current_marker_settings,
                    ..
                } => (
                    Some(snapshot.layout().clone()),
                    Some(StoredHistoryLoadSettings {
                        config,
                        mode,
                        applied_current_marker_settings: *applied_current_marker_settings,
                    }),
                ),
                HistoryOpen::ApplyShelved { .. } | HistoryOpen::Recalculate { .. } => (None, None),
            };
            self.stored_history_loads.insert(
                id,
                StoredHistoryLoad {
                    target_recording: history_open.db_ref().clone(),
                    layout,
                    settings,
                    rename_updates: Vec::new(),
                },
            );
        }
        let started_at = self.frame_time();
        self.loading_jobs.push(LoadingJob {
            id,
            filename: filename.clone(),
            progress: 0.0,
            stage: STAGE_STARTING,
            started_at,
        });
        let tx = self.load_tx.clone();
        let ctx = self.ctx.clone();
        let db_path = self.db_path.clone();
        let analysis = self.analysis_config;
        let pending_writes = self.pending_writes.clone();
        let config = mode.config_for_load(config);
        let log_name = filename.clone();
        log::info!("Loading file '{filename}'");
        background_thread::spawn_or_panic(format!("load-{filename}"), move || {
            let r_tx = tx.clone();
            let r_ctx = ctx.clone();
            let r_name = log_name.clone();
            let report = move |frac: f32, stage: &'static str| {
                log::debug!("'{r_name}': {stage} ({:.0}%)", frac * 100.0);
                r_tx.send(LoadMessage::Progress {
                    id,
                    fraction: frac,
                    stage,
                })
                .ok();
                r_ctx.request_repaint();
            };
            let stored_ranges = match &open {
                Some(HistoryOpen::ApplyShelved {
                    track_table: OpenTrackTable::Stored(snapshot),
                    ..
                }) if !snapshot.rows().is_empty() => self::stored_fix_ranges(snapshot.rows())
                    .and_then(|ranges| {
                        ranges
                            .map(|range| {
                                Some(
                                    usize::try_from(range.start).ok()?
                                        ..usize::try_from(range.end).ok()?,
                                )
                            })
                            .collect()
                    }),
                _ => None,
            };
            let loaded = match (stored_ranges, mode.time_repair_config()) {
                (Some(ranges), time_repair) => gt_loader::load_stored_gtd_bytes_with_progress(
                    StoredGtdBytes(&bytes),
                    filename,
                    report,
                    &config,
                    time_repair,
                    ranges,
                ),
                (None, Some(time_repair)) => {
                    gt_loader::load_gtd_bytes_with_debug_time_repair_progress(
                        &bytes,
                        filename,
                        report,
                        &config,
                        time_repair,
                    )
                }
                (None, None) => {
                    gt_loader::load_gtd_bytes_with_progress(&bytes, filename, report, &config)
                }
            };
            let outcome = loaded
                .map(|loaded| {
                    ParsedRecording {
                        loaded,
                        db_path: db_path.as_deref(),
                        bytes: &bytes,
                        config: &config,
                        filename: &log_name,
                        pending_writes: &pending_writes,
                        open,
                        analysis,
                        mode,
                    }
                    .into_recording_result(|| {
                        tx.send(LoadMessage::Progress {
                            id,
                            fraction: PLOTTING_FRACTION,
                            stage: STAGE_PLOTTING,
                        })
                        .ok();
                        ctx.request_repaint();
                    })
                })
                .map_err(|e| {
                    LoadFailure::new(
                        LoadSource::Filename(log_name),
                        LoadFailureCause::LoadRecording(Box::new(e)),
                    )
                    .with_original_read(request)
                });
            tx.send(LoadMessage::Completed {
                id,
                completion: LoadCompletion::Recording {
                    origin,
                    result: outcome,
                },
            })
            .ok();
            ctx.request_repaint();
        });
    }

    pub fn spawn_log_path(&mut self, path: PathBuf, arrival: LogArrival) -> u64 {
        let id = self.alloc_id();
        let started_at = self.frame_time();
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_owned();
        self.loading_jobs.push(LoadingJob {
            id,
            filename: filename.clone(),
            progress: 0.0,
            stage: STAGE_STARTING,
            started_at,
        });
        let tx = self.load_tx.clone();
        let ctx = self.ctx.clone();
        background_thread::spawn_or_panic(format!("load-log-{filename}"), move || {
            let report = progress_reporter(id, tx.clone(), ctx.clone());
            report(0.20, STAGE_READING);
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(e) => {
                    tx.send(LoadMessage::Completed {
                        id,
                        completion: LoadCompletion::LooseLog {
                            arrival,
                            result: Err(LoadFailure::new(
                                LoadSource::Filename(filename),
                                LoadFailureCause::ReadLogFile(e),
                            )
                            .with_original_read(Some(LoadReadRequest::ReadLogFile(path)))),
                        },
                    })
                    .ok();
                    ctx.request_repaint();
                    return;
                }
            };
            let text = LogText::decode_lossy(&bytes);
            let result = parse_loaded_log(
                LoadSource::Filename(filename),
                text,
                Timestamp::now(),
                YearResolution::Infer,
                report,
            )
            .map_err(|failure| {
                failure.with_original_read(Some(LoadReadRequest::ReadLogFile(path)))
            });
            tx.send(LoadMessage::Completed {
                id,
                completion: LoadCompletion::LooseLog { arrival, result },
            })
            .ok();
            ctx.request_repaint();
        });
        id
    }

    /// Loads the bytes of a dropped log, which need not be valid UTF-8.
    /// `filename` is `None` when the drop carried no name.
    pub fn spawn_log_bytes(
        &mut self,
        bytes: Arc<[u8]>,
        filename: Option<String>,
        arrival: LogArrival,
    ) {
        let source = filename.map_or(LoadSource::UnnamedDrop, LoadSource::Filename);
        self.spawn_log_load(source, arrival, move || LogText::decode_lossy(&bytes));
    }

    /// Loads pasted log text. Pasted text has no name of its own, so the log
    /// takes its name from its first entry.
    pub fn spawn_pasted_log_text(&mut self, text: String, arrival: LogArrival) {
        log::info!("Loading {} bytes of pasted log text", text.len());
        self.spawn_log_load(LoadSource::PastedText, arrival, move || LogText::from(text));
    }

    /// Parses a log stored with a recording, so it loads with the attachment
    /// and the filter stack it was stored with.
    pub fn spawn_attached_log(
        &mut self,
        AttachedLog {
            name,
            text,
            settings,
            parse_year_reference,
        }: AttachedLog,
        attachment: LogAttachmentRef,
        requested_by: AttachedLogRequester,
    ) -> u64 {
        let id = self.alloc_id();
        let started_at = self.frame_time();
        self.loading_jobs.push(LoadingJob {
            id,
            filename: name.clone(),
            progress: 0.0,
            stage: STAGE_STARTING,
            started_at,
        });
        let tx = self.load_tx.clone();
        let ctx = self.ctx.clone();
        let text = LogText::from(text);
        let restored = AttachedLogRestore {
            attachment,
            settings,
            requested_by,
            parse_year_reference,
        };
        log::info!("Loading the log {name:?} stored with a recording in history");
        background_thread::spawn_or_panic(format!("load-log-{name}"), move || {
            let report = progress_reporter(id, tx.clone(), ctx.clone());
            let request = LoadReadRequest::ReadAttachment(restored.attachment.clone());
            let source = LoadSource::Attachment {
                attachment: restored.attachment.clone(),
                name,
            };
            let result = parse_loaded_log(
                source,
                text,
                restored.parse_year_reference,
                gt_log_view::year_resolution_of_stored(restored.settings.year_resolution),
                report,
            )
            .map_err(|failure| failure.with_original_read(Some(request)))
            .map(|LooseLogResult { filename, parsed }| SavedLogResult {
                filename,
                parsed,
                restored,
            });
            tx.send(LoadMessage::Completed {
                id,
                completion: LoadCompletion::SavedLog { result },
            })
            .ok();
            ctx.request_repaint();
        });
        id
    }

    pub fn open_file_dialog(&mut self, mode: GtdLoadMode) {
        self.spawn_file_dialog(mode, None);
    }

    pub(super) fn open_recovery_file_dialog(&mut self, attempt: LoadRetryAttempt) {
        self.spawn_file_dialog(GtdLoadMode::Regular, Some(attempt));
    }

    pub(super) fn spawn_recovery_text(
        &mut self,
        text: String,
        arrival: LogArrival,
        attempt: LoadRetryAttempt,
    ) {
        let job = self.spawn_log_load(LoadSource::PastedText, arrival, move || LogText::from(text));
        self.mark_retry(job, attempt);
    }

    pub(super) fn drain_file_dialogs(&mut self) -> Vec<FileDialogResult> {
        let mut completed = Vec::new();
        self.file_dialogs.retain(|dialog| {
            let selection = match dialog.receiver.try_recv() {
                Ok(selection) => selection,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            completed.push(FileDialogResult {
                selection,
                recovery: dialog.recovery,
            });
            false
        });
        completed
    }

    #[cfg(test)]
    pub(super) fn controlled_file_dialog_for_test(
        &mut self,
        recovery: Option<LoadRetryAttempt>,
    ) -> mpsc::Sender<Option<(PathBuf, GtdLoadMode)>> {
        let (sender, receiver) = mpsc::channel();
        self.file_dialogs
            .push(PendingFileDialog { receiver, recovery });
        sender
    }

    pub(super) fn mark_retry(&mut self, job: u64, attempt: LoadRetryAttempt) {
        debug_assert!(self.loading_jobs.iter().any(|loading| loading.id == job));
        let previous = self.retries.insert(job, attempt);
        debug_assert!(previous.is_none());
    }

    pub(super) fn apply_identity_rename(&mut self, targets: IdentityRenameTargets<'_>) {
        for (&job_id, load) in &mut self.stored_history_loads {
            let before_ref = load.target_recording.clone();
            for update in targets.snapshot_updates() {
                if update.before().recording() == &before_ref {
                    load.rename_updates
                        .push((update.before().clone(), update.after().clone()));
                }
            }
            if targets.retarget_ref_in_place(&mut load.target_recording)
                && let Some(job) = self.loading_jobs.iter_mut().find(|job| job.id == job_id)
            {
                job.filename = gt_loaded_files::display_identity(&load.target_recording.identity)
                    .0
                    .to_owned();
            }
        }
    }

    /// Drain all pending channel messages. Updates `loading_jobs` for progress
    /// messages, returns one `CompletedLoad` per finished job.
    pub fn drain(&mut self) -> Vec<CompletedLoad> {
        let frame_time = self.frame_time();
        let mut completed = Vec::new();
        while let Ok(msg) = self.load_rx.try_recv() {
            match msg {
                LoadMessage::Progress {
                    id,
                    fraction,
                    stage,
                } => {
                    if let Some(job) = self.loading_jobs.iter_mut().find(|j| j.id == id) {
                        job.progress = fraction;
                        job.stage = stage;
                    }
                }
                LoadMessage::Completed { id, mut completion } => {
                    let Some(index) = self.loading_jobs.iter().position(|job| job.id == id) else {
                        log::warn!("Completed load {id} has no registered job");
                        continue;
                    };
                    let job = self.loading_jobs.remove(index);
                    let mut stored_history = self.stored_history_loads.remove(&id);
                    if let Some(stored) = stored_history.as_mut() {
                        stored.apply_to_completion(&mut completion);
                    }
                    completed.push(CompletedLoad {
                        filename: job.filename,
                        elapsed_secs: (frame_time - job.started_at) as f32,
                        completion,
                        retry: self.retries.remove(&id),
                        stored_history,
                    });
                }
            }
        }
        completed
    }

    /// Remove the entries from `finishing_jobs` that have fully faded. `now` is
    /// the current egui frame time (`Context::input().time`).
    pub fn expire_finished(&mut self, now: f64) {
        self.finishing_jobs
            .retain(|j| now - j.completed_at < f64::from(FINISHED_JOB_EXPIRE_SECS));
    }

    fn spawn_file_dialog(&mut self, mode: GtdLoadMode, recovery: Option<LoadRetryAttempt>) {
        let (tx, receiver) = mpsc::channel();
        self.file_dialogs
            .push(PendingFileDialog { receiver, recovery });
        let ctx = self.ctx.clone();
        background_thread::spawn_or_panic("file-dialog", move || {
            let path = rfd::FileDialog::new()
                .add_filter("GeoTrace data", &["gtd"])
                .add_filter("Log files", &["log", "txt"])
                .add_filter("All files", &["*"])
                .pick_file();
            tx.send(path.map(|path| (path, mode))).ok();
            ctx.request_repaint();
        });
    }

    fn spawn_log_load(
        &mut self,
        source: LoadSource,
        arrival: LogArrival,
        decode: impl FnOnce() -> LogText + Send + 'static,
    ) -> u64 {
        let id = self.alloc_id();
        let started_at = self.frame_time();
        let job_name = source.to_string();
        self.loading_jobs.push(LoadingJob {
            id,
            filename: job_name.clone(),
            progress: 0.0,
            stage: STAGE_STARTING,
            started_at,
        });
        let tx = self.load_tx.clone();
        let ctx = self.ctx.clone();
        background_thread::spawn_or_panic(format!("load-log-{job_name}"), move || {
            let report = progress_reporter(id, tx.clone(), ctx.clone());
            report(0.20, STAGE_READING);
            let text = decode();
            let result = parse_loaded_log(
                source,
                text,
                Timestamp::now(),
                YearResolution::Infer,
                report,
            );
            tx.send(LoadMessage::Completed {
                id,
                completion: LoadCompletion::LooseLog { arrival, result },
            })
            .ok();
            ctx.request_repaint();
        });
        id
    }

    #[cfg(test)]
    fn controlled_job_for_test(&mut self, filename: &str) -> (u64, mpsc::Sender<LoadMessage>) {
        let id = self.alloc_id();
        self.loading_jobs.push(LoadingJob {
            id,
            filename: filename.to_owned(),
            progress: 0.0,
            stage: STAGE_STARTING,
            started_at: self.frame_time(),
        });
        (id, self.load_tx.clone())
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn frame_time(&self) -> f64 {
        self.ctx.input(|input| input.time)
    }
}

/// Reports a load job's progress to the UI thread and wakes it to draw it.
fn progress_reporter(
    id: u64,
    tx: mpsc::Sender<LoadMessage>,
    ctx: Context,
) -> impl Fn(f32, &'static str) {
    move |fraction: f32, stage: &'static str| {
        tx.send(LoadMessage::Progress {
            id,
            fraction,
            stage,
        })
        .ok();
        ctx.request_repaint();
    }
}

fn parse_loaded_log(
    source: LoadSource,
    text: LogText,
    year_reference: Timestamp,
    year_resolution: YearResolution,
    report: impl Fn(f32, &'static str),
) -> Result<LooseLogResult, LoadFailure> {
    report(0.55, STAGE_PARSING);
    let original_text = text.clone();
    let parsed = gt_logfile::parse_log_with_year_resolution(text, year_reference, year_resolution)
        .map_err(|err| {
            LoadFailure::new(source.clone(), LoadFailureCause::ParseLog(err))
                .with_decoded_text(original_text)
        })?;
    let unindexable_line_count = parsed.unindexable_line_count();
    if unindexable_line_count > 0 {
        let noun = gt_fmt::pluralize(unindexable_line_count, "line", "lines");
        let name = source.to_string();
        log::warn!(
            "Dropped {unindexable_line_count} {noun} of {name:?} that the log index cannot address"
        );
    }
    Ok(LooseLogResult {
        filename: source.into_filename(),
        parsed,
    })
}

/// Convert the live segmentation settings into the form persisted alongside a
/// recording, so that re-opening can detect when the app's current settings
/// differ from those the stored tracks were built with.
pub(crate) fn stored_segmentation_from_config(
    config: &SegmentationConfig,
) -> gt_store::StoredSegmentation {
    gt_store::StoredSegmentation {
        track_split_gap_us: track_split_gap_us(config.track_layout),
        track_split_rule: match config.track_layout.track_split_rule {
            TrackSplitRule::ForwardGapOnly => StoredTrackSplitRule::ForwardGapOnly,
            TrackSplitRule::StepInEitherDirection => StoredTrackSplitRule::StepInEitherDirection,
        },
        fix_placement_rule: match config.fix_placement_rule {
            FixPlacementRule::SynthesizedOrHeadinglessNoFix => {
                StoredFixPlacementRule::SynthesizedOrHeadinglessNoFix
            }
            FixPlacementRule::MissingHeading => StoredFixPlacementRule::MissingHeading,
            FixPlacementRule::MissingHeadingAndNothingInFix => {
                StoredFixPlacementRule::MissingHeadingAndNothingInFix
            }
        },
        detect_clock_discontinuities: config.generated_markers.detect_clock_discontinuities,
        clock_discontinuity_sigmas: config.generated_markers.clock_discontinuity_sigmas,
    }
}

fn track_split_gap_us(config: TrackLayoutConfig) -> i64 {
    i64::try_from(config.track_split_gap.as_micros()).unwrap_or(i64::MAX)
}

/// The track layout that reproduces a recording's stored track ranges, or
/// `None` when this build does not implement the rule they were split by.
pub(crate) fn stored_track_layout(
    settings: &gt_store::StoredSegmentation,
) -> Option<TrackLayoutConfig> {
    let track_split_rule = match settings.track_split_rule {
        StoredTrackSplitRule::ForwardGapOnly => TrackSplitRule::ForwardGapOnly,
        StoredTrackSplitRule::StepInEitherDirection => TrackSplitRule::StepInEitherDirection,
        StoredTrackSplitRule::Unrecognized(_) => return None,
    };
    Some(TrackLayoutConfig {
        track_split_gap: SignedDuration::from_micros(settings.track_split_gap_us),
        track_split_rule,
    })
}

/// The rule that reproduces the positions a recording's stored tracks are
/// drawn at, or `None` when this build does not implement it.
pub(crate) fn stored_fix_placement_rule(
    settings: &gt_store::StoredSegmentation,
) -> Option<FixPlacementRule> {
    match settings.fix_placement_rule {
        StoredFixPlacementRule::SynthesizedOrHeadinglessNoFix => {
            Some(FixPlacementRule::SynthesizedOrHeadinglessNoFix)
        }
        StoredFixPlacementRule::MissingHeading => Some(FixPlacementRule::MissingHeading),
        StoredFixPlacementRule::MissingHeadingAndNothingInFix => {
            Some(FixPlacementRule::MissingHeadingAndNothingInFix)
        }
        StoredFixPlacementRule::Unrecognized(_) => None,
    }
}

/// Whether this build implements both rules a recording was stored with, and
/// can therefore reproduce its stored tracks and their geometry.
pub(crate) fn stored_tracks_are_reproducible(settings: &gt_store::StoredSegmentation) -> bool {
    stored_track_layout(settings).is_some() && stored_fix_placement_rule(settings).is_some()
}

fn generated_markers_from_stored(settings: &gt_store::StoredSegmentation) -> GeneratedMarkerConfig {
    GeneratedMarkerConfig {
        detect_clock_discontinuities: settings.detect_clock_discontinuities,
        clock_discontinuity_sigmas: settings.clock_discontinuity_sigmas,
        ..GeneratedMarkerConfig::default()
    }
}

/// Returns `true` when the current app config's split gap, split rule and fix
/// placement rule reproduce the recording's stored track ranges and the
/// positions those tracks are drawn at. Generated-marker settings are excluded
/// because they change neither.
pub(crate) fn stored_tracks_match_config(
    settings: &gt_store::StoredSegmentation,
    config: &SegmentationConfig,
) -> bool {
    stored_track_layout(settings) == Some(config.track_layout)
        && stored_fix_placement_rule(settings) == Some(config.fix_placement_rule)
}

/// Rebuild a [`SegmentationConfig`] for opening stored history tracks.
///
/// Shelved-track indices still line up with the stored track table because the
/// stored track layout is kept, and the fixes land where they were stored
/// because the stored placement rule is kept. A history load takes the user's
/// current marker toggles and slip thresholds from `current`. A recording
/// stored by a rule this build does not implement takes that rule from
/// `current`, since what it produced cannot be reproduced. The re-segment
/// prompt then offers only recalculation for it.
pub(crate) fn config_from_stored_segmentation(
    settings: &gt_store::StoredSegmentation,
    current: SegmentationConfig,
) -> SegmentationConfig {
    SegmentationConfig {
        track_layout: stored_track_layout(settings).unwrap_or(current.track_layout),
        fix_placement_rule: stored_fix_placement_rule(settings)
            .unwrap_or(current.fix_placement_rule),
        generated_markers: current.generated_markers,
    }
}

/// Returns `true` when the marker settings implied by a stored recording match
/// the current app config. History did not persist every generated-marker field,
/// so missing fields are treated as the historical defaults for mismatch
/// detection only. Loading still uses [`config_from_stored_segmentation`].
pub(crate) fn marker_settings_match_config(
    settings: &gt_store::StoredSegmentation,
    current: &SegmentationConfig,
) -> bool {
    generated_markers_from_stored(settings) == current.generated_markers
}

/// Derive contiguous per-track index ranges from a loaded file's tracks.
///
/// Segmentation produces contiguous ranges and the loader builds nav points 1:1
/// with the original file, so the cumulative point counts reconstruct the exact
/// `[start, end)` ranges into the recording's nav points.
fn track_ranges_from_file(file: &LoadedFile) -> Vec<gt_store::TrackRange> {
    let mut start = 0_u64;
    file.tracks
        .iter()
        .map(|t| {
            let end = start + t.points.len() as u64;
            let range = gt_store::TrackRange {
                start,
                end,
                state: gt_store::TrackState::Live,
            };
            start = end;
            range
        })
        .collect()
}

fn stored_fix_ranges(rows: &[TrackRange]) -> Option<impl Iterator<Item = Range<u64>>> {
    rows.iter().try_fold(0, |start, row| {
        let valid_length = match row.state {
            TrackState::Deleted => row.start == row.end,
            TrackState::Live | TrackState::Shelved => row.start < row.end,
        };
        (row.start == start && valid_length).then_some(row.end)
    })?;
    Some(
        rows.iter()
            .filter(|row| row.state != TrackState::Deleted)
            .map(|row| row.start..row.end),
    )
}

fn track_rows_match(file: &LoadedFile, rows: &[TrackRange]) -> bool {
    self::stored_fix_ranges(rows).is_some_and(|stored| {
        track_ranges_from_file(file)
            .into_iter()
            .map(|row| row.start..row.end)
            .eq(stored)
    })
}

/// The loaded file has one track for each listed row, in row order.
/// Each live track keeps its stored number, including after a deleted row.
fn apply_stored_track_table(
    file: &mut LoadedFile,
    stored_tracks: &[gt_store::TrackRange],
) -> usize {
    let rows = gt_store::listed_track_rows(stored_tracks);
    if rows.len() != file.tracks.len() {
        log::warn!(
            "The recording lists {} stored track(s), and its nav points segment into {}",
            rows.len(),
            file.tracks.len()
        );
    }
    let mut shelved = 0;
    file.tracks = std::mem::take(&mut file.tracks)
        .into_iter()
        .enumerate()
        .filter_map(|(position, mut track)| {
            let Some(&row) = rows.get(position) else {
                return Some(track);
            };
            track.metadata.index = row + 1;
            if stored_tracks.get(row).map(|t| t.state) == Some(gt_store::TrackState::Shelved) {
                shelved += 1;
                return None;
            }
            Some(track)
        })
        .collect();
    log::debug!("Left {shelved} shelved track(s) out on open");
    file.metadata
        .set_track_aggregates(TrackAggregates::over_tracks(&file.tracks));
    shelved
}

/// Overwrite a recording's stored track table and segmentation settings with a
/// fresh segmentation of `file` under `config`. Returns whether GeoTrace
/// attempted a writable open of History.
fn recalculate_stored_tracks(
    db_path: &std::path::Path,
    expected: &StoredTrackSnapshot,
    file: &LoadedFile,
    config: &SegmentationConfig,
    filename: &str,
    pending_writes: &PendingWrites,
    authority: RecalculationAuthority,
) -> TrackRecalculation {
    use gt_store::HistoryDatabase;
    let _write = match pending_writes.try_begin(
        format!("Recalculating the stored tracks of {filename}"),
        WriteKind::RecordingDatabase,
    ) {
        Ok(write) => write,
        Err(rejection) => {
            log::debug!("Not recalculating the stored tracks of '{filename}': {rejection}");
            return TrackRecalculation::Skipped;
        }
    };
    let tracks = track_ranges_from_file(file);
    let settings = stored_segmentation_from_config(config);
    let access = HistoryAccess::lock();
    let db_ref = expected.recording();
    let requires_current_layout = matches!(authority, RecalculationAuthority::SelectedLayout);
    let result = if requires_current_layout
        && (!expected.is_current_with_membership() || !db_path.is_file())
    {
        Err(DbError::StoredTrackLayoutChanged)
    } else {
        Recordings::open_or_create(db_path).and_then(|mut db| {
            if requires_current_layout && !expected.is_current_with_membership() {
                return Err(DbError::StoredTrackLayoutChanged);
            }
            access.replace_track_layout(
                &mut db,
                expected,
                tracks,
                settings,
                TrackLayoutVisibility::Clear,
            )
        })
    };
    match result {
        Ok(snapshot) => {
            log::info!(
                "Recalculated stored tracks for {}/{} ({} track(s))",
                db_ref.identity,
                db_ref.group_name,
                snapshot.rows().len()
            );
            TrackRecalculation::Attempted(Some(snapshot))
        }
        Err(e) => {
            log::warn!(
                "Failed to recalculate stored tracks for {}/{}: {e}",
                db_ref.identity,
                db_ref.group_name
            );
            TrackRecalculation::Attempted(None)
        }
    }
}

enum TrackRecalculation {
    Attempted(Option<StoredTrackSnapshot>),
    Skipped,
}

/// One parsed recording on its load thread, with everything the thread needs
/// to file it in the recording history.
struct ParsedRecording<'a> {
    loaded: gt_loader::LoadedGtd,
    /// `None` when storage is unavailable: nothing is stored then.
    db_path: Option<&'a std::path::Path>,
    bytes: &'a [u8],
    config: &'a SegmentationConfig,
    filename: &'a str,
    pending_writes: &'a PendingWrites,
    open: Option<HistoryOpen>,
    analysis: AnalysisConfig,
    mode: GtdLoadMode,
}

impl ParsedRecording<'_> {
    /// Store the recording in history, apply [`HistoryOpen`] to the stored
    /// track table, and build the plot series over the tracks that stay.
    ///
    /// `report_plotting` runs once those tracks are settled, before the series
    /// is built.
    fn into_recording_result(self, report_plotting: impl FnOnce()) -> LoadedRecordingResult {
        let Self {
            loaded,
            db_path,
            bytes,
            config,
            filename,
            pending_writes,
            open,
            analysis,
            mode,
        } = self;
        let mut file = loaded.file;
        let bundled_log_year_reference = file
            .metadata
            .time_range
            .map_or_else(Timestamp::now, |range| range.end);
        let bundled_logs =
            parse_bundled_logs(loaded.bundled_logs, bundled_log_year_reference, filename);
        let meta = match gt_store::extract_meta(bytes) {
            Ok(mut meta) => {
                meta.debug_tag = mode.debug_tag();
                Some(meta)
            }
            Err(e) => {
                log::warn!("Could not extract history metadata from '{filename}': {e}");
                None
            }
        };
        log::debug!("Parsed '{filename}': {} track(s)", file.tracks.len());
        let load_origin = match &open {
            Some(
                HistoryOpen::Recalculate { .. }
                | HistoryOpen::ApplyShelved {
                    track_table: OpenTrackTable::Stored(_) | OpenTrackTable::DamagedStored(_),
                    ..
                },
            ) => RecordingLoadOrigin::History,
            _ => RecordingLoadOrigin::Import,
        };
        // Store first (de-duplicates against the existing recording, keeping
        // its stored track table) while the freshly segmented tracks are still
        // in stored order.
        let insertion = match load_origin {
            RecordingLoadOrigin::History => HistoryInsertOutcome::Skipped,
            RecordingLoadOrigin::Import => HistoryInsert {
                db_path,
                file: &file,
                identity: &loaded.identity,
                meta: meta.as_ref(),
                config,
                bytes,
                filename,
                pending_writes,
            }
            .store(),
        };
        let (stored_db_ref, inserted_snapshot, mut history_write_attempted) = match insertion {
            HistoryInsertOutcome::Attempted(recording) => (
                recording.as_ref().map(|stored| stored.recording.clone()),
                recording.and_then(|stored| stored.snapshot),
                true,
            ),
            HistoryInsertOutcome::Skipped => (None, None, false),
        };
        let db_ref = stored_db_ref.or_else(|| open.as_ref().map(HistoryOpen::db_ref).cloned());
        let mut shelved_tracks = 0;
        let track_snapshot = match &open {
            Some(HistoryOpen::Recalculate {
                authority,
                snapshot,
                ..
            }) => {
                match db_path.map_or(TrackRecalculation::Skipped, |path| {
                    recalculate_stored_tracks(
                        path,
                        snapshot,
                        &file,
                        config,
                        filename,
                        pending_writes,
                        *authority,
                    )
                }) {
                    TrackRecalculation::Attempted(snapshot) => {
                        history_write_attempted = true;
                        snapshot
                    }
                    TrackRecalculation::Skipped => None,
                }
            }
            Some(HistoryOpen::ApplyShelved { track_table, .. }) => {
                let snapshot = match track_table {
                    OpenTrackTable::DamagedStored(_) => None,
                    OpenTrackTable::Stored(snapshot) => Some(snapshot.clone()),
                    OpenTrackTable::DiskMatch {
                        database_path,
                        snapshot: screened,
                    } => {
                        let observed = if history_write_attempted {
                            inserted_snapshot
                        } else {
                            observe_read_only_recording(database_path, screened.recording(), bytes)
                        };
                        observed.filter(|snapshot| {
                            screened.same_observation(snapshot) && snapshot.is_current()
                        })
                    }
                }
                .filter(|snapshot| {
                    let matches_rows = track_rows_match(&file, snapshot.rows());
                    if !matches_rows
                        && matches!(track_table, OpenTrackTable::Stored(_))
                        && !snapshot.rows().is_empty()
                    {
                        log::warn!(
                            "Invalid stored track ranges for '{filename}'. Loaded segmented tracks."
                        );
                    }
                    matches_rows
                });
                if let Some(snapshot) = &snapshot {
                    shelved_tracks = apply_stored_track_table(&mut file, snapshot.rows());
                }
                snapshot
            }
            None => inserted_snapshot.filter(|snapshot| {
                snapshot
                    .rows()
                    .iter()
                    .all(|row| row.state != TrackState::Deleted)
                    && track_rows_match(&file, snapshot.rows())
            }),
        };
        // Build the plot series after any shelved track is dropped, so the
        // series matches the tracks the view holds.
        report_plotting();
        let series = gt_plot::prepare_file_series(&file, analysis);
        let history = meta.map_or(FileHistory::None, |meta| {
            FileHistory::recording_with_shelved_tracks(
                loaded.identity,
                meta,
                db_ref,
                shelved_tracks,
            )
            .with_load_origin(load_origin)
            .with_track_snapshot(track_snapshot)
        });
        LoadedRecordingResult {
            file,
            series,
            history,
            history_write_attempted,
            applied_current_marker_settings: open
                .as_ref()
                .is_some_and(HistoryOpen::applied_current_marker_settings),
            placement: open
                .as_ref()
                .map_or(LoadedRecordingPlacement::AddAnEntry, HistoryOpen::placement),
            bundled_logs,
        }
    }
}

fn parse_bundled_logs(
    bundled_logs: Vec<BundledLog>,
    year_reference: Timestamp,
    filename: &str,
) -> Vec<ParsedBundledLog> {
    bundled_logs
        .into_iter()
        .filter_map(|bundled| {
            let name = bundled.name().to_owned();
            match gt_logfile::parse_log(LogText::from(bundled.text()), year_reference) {
                Ok(parsed) => {
                    let unindexable_line_count = parsed.unindexable_line_count();
                    if unindexable_line_count > 0 {
                        let noun = gt_fmt::pluralize(unindexable_line_count, "line", "lines");
                        log::warn!(
                            "Dropped {unindexable_line_count} {noun} of bundled log {name:?} in {filename:?} that the log index cannot address"
                        );
                    }
                    Some(ParsedBundledLog { name, parsed })
                }
                Err(err) => {
                    log::warn!("Could not parse bundled log {name:?} in {filename:?}: {err}");
                    None
                }
            }
        })
        .collect()
}

/// One freshly loaded recording, and where it is to be stored.
struct HistoryInsert<'a> {
    /// `None` when storage is unavailable: nothing is stored then.
    db_path: Option<&'a std::path::Path>,
    file: &'a LoadedFile,
    identity: &'a str,
    meta: Option<&'a gt_store::RecordingMeta>,
    config: &'a SegmentationConfig,
    bytes: &'a [u8],
    filename: &'a str,
    pending_writes: &'a PendingWrites,
}

enum HistoryInsertOutcome {
    /// The backend can repair recordings during a writable open.
    Attempted(Option<InsertedRecording>),
    Skipped,
}

struct InsertedRecording {
    recording: DatabaseRef,
    snapshot: Option<StoredTrackSnapshot>,
}

impl HistoryInsert<'_> {
    fn store(self) -> HistoryInsertOutcome {
        use gt_store::HistoryDatabase as _;

        let Self {
            db_path,
            file,
            identity,
            meta,
            config,
            bytes,
            filename,
            pending_writes,
        } = self;

        let Some(path) = db_path else {
            log::debug!("Storage disabled; not storing '{filename}' in history");
            return HistoryInsertOutcome::Skipped;
        };
        let Some(meta) = meta else {
            log::warn!("No recording metadata for '{filename}'; not storing in history");
            return HistoryInsertOutcome::Skipped;
        };
        let _write = match pending_writes.try_begin(
            format!("Storing {filename} in recording history"),
            WriteKind::RecordingDatabase,
        ) {
            Ok(write) => write,
            Err(rejection) => {
                log::debug!("Not storing '{filename}' in history: {rejection}");
                return HistoryInsertOutcome::Skipped;
            }
        };

        let tracks = track_ranges_from_file(file);
        // The cumulative end must cover exactly the recording's nav points (tracks
        // are a contiguous 1:1 partition), otherwise the derivation is unsound.
        debug_assert_eq!(
            tracks.last().map_or(0, |t| t.end),
            meta.nav_point_count,
            "track ranges must cover all nav points"
        );
        let settings = stored_segmentation_from_config(config);

        let mut db = match Recordings::open_or_create(path) {
            Ok(db) => db,
            Err(e) => {
                log::warn!("Could not open history database at {}: {e}", path.display());
                return HistoryInsertOutcome::Attempted(None);
            }
        };
        log::debug!(
            "Storing '{filename}' in history at {} with identity={identity:?}, start_us={}, nav_points={}, tracks={}",
            path.display(),
            meta.stored_start_us(),
            meta.nav_point_count,
            tracks.len()
        );
        let access = HistoryAccess::lock();
        let (recording, snapshot, stored) = match db
            .insert_with_outcome(identity, meta, &tracks, settings, bytes)
        {
            Ok(RecordingInsert::Created(recording)) => {
                let snapshot = access.read_track_snapshot(&db, &recording);
                (recording, snapshot, None)
            }
            Ok(RecordingInsert::Existing(recording)) => {
                match access.load_recording_with_snapshot(&db, &recording) {
                    Ok((stored, snapshot)) => (recording, Ok(snapshot), Some(stored)),
                    Err(error) => (recording, Err(error), None),
                }
            }
            Err(e) => {
                log::warn!(
                    "Failed to store '{filename}' in history at {} with identity={identity:?}: {e}",
                    path.display()
                );
                return HistoryInsertOutcome::Attempted(None);
            }
        };
        drop(access);
        let snapshot = match (snapshot, stored) {
            (Ok(snapshot), Some(stored)) => verify_disk_payload(bytes, (stored, snapshot)),
            (Ok(snapshot), None) => Some(snapshot),
            (Err(error), _) => {
                log::warn!(
                    "Could not read the stored recording at {recording} after importing '{filename}': {error}"
                );
                None
            }
        };
        let recording = Some(InsertedRecording {
            recording,
            snapshot,
        });
        HistoryInsertOutcome::Attempted(recording)
    }
}

fn observe_read_only_recording(
    path: &std::path::Path,
    recording: &DatabaseRef,
    bytes: &[u8],
) -> Option<StoredTrackSnapshot> {
    let access = HistoryAccess::lock();
    let observation = ReadOnlyRecordings::open_existing_read_only(path)
        .and_then(|db| access.load_recording_with_snapshot(&db, recording));
    drop(access);
    match observation {
        Ok(observation) => verify_disk_payload(bytes, observation),
        Err(error) => {
            log::warn!("Could not read the stored recording at {recording}: {error}");
            None
        }
    }
}

fn verify_disk_payload(
    bytes: &[u8],
    (stored, snapshot): (StoredRecording, StoredTrackSnapshot),
) -> Option<StoredTrackSnapshot> {
    if matches!(stored.track_table, StoredTrackTable::Damaged) {
        return None;
    }
    match gt_loader::same_recorded_payload(bytes, StoredGtdBytes(&stored.bytes)) {
        Ok(true) => Some(snapshot),
        Ok(false) => None,
        Err(error) => {
            log::warn!(
                "Could not compare the imported recording with {}: {error}",
                snapshot.recording()
            );
            None
        }
    }
}

/// A finished load stays fully opaque in the status list this long before its
/// entry starts fading.
pub(super) const FINISHED_JOB_FADE_START_SECS: f32 = 2.0;
/// A finished load's entry reaches full transparency and is dropped from the
/// status list this long after it completed.
pub(super) const FINISHED_JOB_EXPIRE_SECS: f32 = 3.0;

pub(super) const STAGE_STARTING: &str = "Starting…";
pub(super) const STAGE_READING: &str = "Reading…";
pub(super) const STAGE_PARSING: &str = "Parsing…";
pub(super) const STAGE_PLOTTING: &str = "Building plot data…";

/// Where [`STAGE_PLOTTING`] starts on a load job's progress bar.
const PLOTTING_FRACTION: f32 = 0.95;

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::LazyLock;
    use std::time::{Duration, Instant};

    use geotrace_sdk::{Angle, NavFileBuilder, NavFix, NavFixTime, SignedDuration};
    use gt_logfile::{LogChronology, LogParseError};
    use gt_store::{
        DatabaseRef, HistoryDatabase, LogAttachmentId, ReadOnlyHistoryDatabase, Recordings,
        StoredYearResolution,
    };
    use gt_test_utils::SyntheticGtdSpec;
    use jiff::Timestamp;
    use jiff::tz::Offset;
    use rstest::rstest;

    use super::*;
    use crate::app::association_batches::AssociationBatches;
    use crate::app::load_failures::LoadRecovery;

    #[test]
    fn stored_segmentation_records_persisted_fields() {
        let generated_markers = GeneratedMarkerConfig {
            detect_clock_discontinuities: false,
            clock_discontinuity_sigmas: 3.5,
            ..GeneratedMarkerConfig::default()
        };
        let config = SegmentationConfig {
            track_layout: TrackLayoutConfig {
                track_split_gap: SignedDuration::from_millis(42_500),
                track_split_rule: TrackSplitRule::ForwardGapOnly,
            },
            fix_placement_rule: FixPlacementRule::MissingHeading,
            generated_markers,
        };
        let stored = stored_segmentation_from_config(&config);
        assert_eq!(stored.track_split_gap_us, 42_500_000);
        assert_eq!(
            stored.track_split_rule,
            StoredTrackSplitRule::ForwardGapOnly
        );
        assert_eq!(
            stored.fix_placement_rule,
            StoredFixPlacementRule::MissingHeading
        );
        assert!(!stored.detect_clock_discontinuities);
        assert_eq!(
            stored.clock_discontinuity_sigmas.to_bits(),
            config
                .generated_markers
                .clock_discontinuity_sigmas
                .to_bits()
        );
    }

    #[test]
    fn history_open_config_keeps_the_stored_track_settings_and_the_current_marker_settings() {
        let stored_source = SegmentationConfig {
            track_layout: TrackLayoutConfig {
                track_split_gap: SignedDuration::from_millis(42_500),
                ..TrackLayoutConfig::default()
            },
            fix_placement_rule: FixPlacementRule::MissingHeading,
            generated_markers: GeneratedMarkerConfig {
                detect_clock_discontinuities: true,
                clock_discontinuity_sigmas: 7.0,
                ..GeneratedMarkerConfig::default()
            },
        };
        let current = SegmentationConfig {
            generated_markers: GeneratedMarkerConfig {
                detect_gnss_fix_lost: false,
                detect_gnss_fix_regained: false,
                detect_clock_discontinuities: false,
                clock_discontinuity_sigmas: 3.5,
                detect_clock_offset_excursions: false,
                clock_excursion_threshold_s: 30.0,
                detect_slips: false,
                slip_elevation_mask_deg: 30.0,
                slip_snr_drop_db: 20.0,
            },
            ..SegmentationConfig::default()
        };

        let stored = stored_segmentation_from_config(&stored_source);
        let back = config_from_stored_segmentation(&stored, current);

        assert_eq!(back.track_layout, stored_source.track_layout);
        assert_eq!(back.fix_placement_rule, stored_source.fix_placement_rule);
        assert_eq!(back.generated_markers, current.generated_markers);
    }

    /// Re-splitting under the stored rule reproduces the stored track ranges.
    /// A rule this build does not implement has no layout: those ranges cannot
    /// be reproduced.
    #[rstest]
    #[case::the_forward_gap_only_rule(
        StoredTrackSplitRule::ForwardGapOnly,
        Some(TrackSplitRule::ForwardGapOnly)
    )]
    #[case::the_current_rule(
        StoredTrackSplitRule::StepInEitherDirection,
        Some(TrackSplitRule::StepInEitherDirection)
    )]
    #[case::a_rule_this_build_does_not_implement(StoredTrackSplitRule::Unrecognized(7), None)]
    fn stored_track_layout_takes_the_rule_the_recording_was_split_by(
        #[case] stored_rule: StoredTrackSplitRule,
        #[case] expected_rule: Option<TrackSplitRule>,
    ) {
        let settings = gt_store::StoredSegmentation {
            track_split_rule: stored_rule,
            ..stored_segmentation_from_config(&SegmentationConfig::default())
        };

        let layout = stored_track_layout(&settings);

        assert_eq!(
            layout,
            expected_rule.map(|track_split_rule| TrackLayoutConfig {
                track_split_gap: SegmentationConfig::default().track_layout.track_split_gap,
                track_split_rule,
            })
        );
    }

    /// Re-placing under the stored rule reproduces the positions the stored
    /// tracks were drawn at. A rule this build does not implement has none:
    /// those positions cannot be reproduced.
    #[rstest]
    #[case::the_missing_heading_rule(
        StoredFixPlacementRule::MissingHeading,
        Some(FixPlacementRule::MissingHeading)
    )]
    #[case::the_current_rule(
        StoredFixPlacementRule::MissingHeadingAndNothingInFix,
        Some(FixPlacementRule::MissingHeadingAndNothingInFix)
    )]
    #[case::navigation_evidence(
        StoredFixPlacementRule::SynthesizedOrHeadinglessNoFix,
        Some(FixPlacementRule::SynthesizedOrHeadinglessNoFix)
    )]
    #[case::a_rule_this_build_does_not_implement(StoredFixPlacementRule::Unrecognized(7), None)]
    fn stored_fix_placement_rule_takes_the_rule_the_recording_was_placed_by(
        #[case] stored_rule: StoredFixPlacementRule,
        #[case] expected_rule: Option<FixPlacementRule>,
    ) {
        let settings = gt_store::StoredSegmentation {
            fix_placement_rule: stored_rule,
            ..stored_segmentation_from_config(&SegmentationConfig::default())
        };

        assert_eq!(stored_fix_placement_rule(&settings), expected_rule);
    }

    #[test]
    fn marker_settings_match_detects_unstored_slip_toggle() {
        let stored = stored_segmentation_from_config(&SegmentationConfig::default());

        assert!(marker_settings_match_config(
            &stored,
            &SegmentationConfig::default()
        ));

        let current = SegmentationConfig {
            generated_markers: GeneratedMarkerConfig {
                detect_slips: false,
                ..GeneratedMarkerConfig::default()
            },
            ..SegmentationConfig::default()
        };

        assert!(!marker_settings_match_config(&stored, &current));
    }

    #[test]
    fn marker_settings_match_uses_stored_clock_marker_fields() {
        let stored_config = SegmentationConfig {
            generated_markers: GeneratedMarkerConfig {
                detect_clock_discontinuities: false,
                clock_discontinuity_sigmas: 3.5,
                ..GeneratedMarkerConfig::default()
            },
            ..SegmentationConfig::default()
        };
        let stored = stored_segmentation_from_config(&stored_config);
        let current = SegmentationConfig {
            generated_markers: GeneratedMarkerConfig {
                detect_clock_discontinuities: false,
                clock_discontinuity_sigmas: 3.5,
                ..GeneratedMarkerConfig::default()
            },
            ..SegmentationConfig::default()
        };

        assert!(marker_settings_match_config(&stored, &current));
    }

    #[test]
    fn debug_time_repair_load_config_uses_the_debug_threshold_as_the_split_gap() {
        let current = SegmentationConfig {
            track_layout: TrackLayoutConfig {
                track_split_gap: SignedDuration::from_secs(900),
                track_split_rule: TrackSplitRule::ForwardGapOnly,
            },
            ..SegmentationConfig::default()
        };

        let config = GtdLoadMode::DebugTimeRepair {
            backward_jump_threshold: SignedDuration::from_secs(42),
        }
        .config_for_load(current);

        assert_eq!(
            config.track_layout.track_split_gap,
            SignedDuration::from_secs(42)
        );
        assert_eq!(
            config.track_layout.track_split_rule,
            TrackSplitRule::StepInEitherDirection
        );
    }

    fn write_sample_gtd(dir: &std::path::Path) -> PathBuf {
        let bytes = gt_test_utils::synthetic_gtd_bytes(SyntheticGtdSpec {
            start: Timestamp::from_second(1_748_000_000).expect("valid timestamp"),
            point_count: 20,
            step_secs: 1,
            start_lat_deg: 51.5,
            start_lon_deg: -0.1,
            lat_step_deg: 0.0002,
            lon_step_deg: -0.00015,
            heading_deg: 270.0,
            speed_kmh: 22.0,
            eph_m: 2.4,
            sats_seen: 10,
            sats_in_fix: 7,
        });
        let path = dir.join("sample.gtd");
        std::fs::write(&path, &bytes).expect("write gtd");
        path
    }

    /// Block until a background load finishes, or time out.
    fn drain_until_complete(jobs: &mut LoadJobs) -> CompletedLoad {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(done) = jobs.drain().into_iter().next() {
                return done;
            }
            assert!(Instant::now() < deadline, "load did not finish in time");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Pasted log text reaches the app as a parsed log, with no name of its
    /// own for the log to be named after its first entry.
    #[test]
    fn loading_pasted_log_text_completes_as_a_parsed_log() {
        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        let mut batches = AssociationBatches::default();
        let batch = batches.begin_submission(std::iter::empty());
        jobs.spawn_pasted_log_text(
            "2026-01-01 14:02:11 navsyncd: uploaded 2 recordings\n".to_owned(),
            batch.log(),
        );

        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::LooseLog {
            result: Ok(LooseLogResult {
                filename, parsed, ..
            }),
            ..
        } = completed.completion
        else {
            panic!("expected a Log outcome");
        };
        assert_eq!(filename, None);
        assert_eq!(parsed.entries().len(), 1);
    }

    #[rstest]
    #[case::resolved_years(
        "Dec 31 23:59:59 before\nJan  1 00:00:01 after\n",
        YearResolution::Infer,
        true
    )]
    #[case::unresolved_years(gt_test_utils::UNRESOLVED_YEARS_LOG, YearResolution::Infer, false)]
    #[case::years_from_a_chosen_year(
        gt_test_utils::UNRESOLVED_YEARS_LOG,
        YearResolution::PlaceLastEntryInYear(2026),
        true
    )]
    fn a_saved_log_restores_its_original_timestamp_reference_and_year_resolution(
        #[case] text: &str,
        #[case] year_resolution: YearResolution,
        #[case] years_resolve: bool,
        #[values(None, Some(Timestamp::UNIX_EPOCH))] stored_reference: Option<Timestamp>,
    ) {
        let reference: Timestamp = "2026-10-01T00:00:00Z".parse().expect("reference date");
        let reference = stored_reference.unwrap_or(reference);
        let settings = StoredLogSettings {
            association_window: None,
            filters: Default::default(),
            year_reference: stored_reference,
            year_resolution: gt_log_view::stored_year_resolution(year_resolution),
        };
        let original =
            gt_logfile::parse_log_with_year_resolution(text.into(), reference, year_resolution)
                .expect("parse the original log");
        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        jobs.spawn_attached_log(
            AttachedLog {
                name: "syslog.log".to_owned(),
                text: text.to_owned(),
                settings: settings.clone(),
                parse_year_reference: original.year_reference(),
            },
            LogAttachmentRef {
                recording: gt_store::DatabaseRef {
                    identity: "device".to_owned(),
                    group_name: "recording".to_owned(),
                },
                id: gt_store::LogAttachmentId::new_random(),
            },
            AttachedLogRequester::RecordingLoad,
        );
        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::SavedLog {
            result: Ok(SavedLogResult {
                parsed, restored, ..
            }),
            ..
        } = completed.completion
        else {
            panic!("expected a log outcome");
        };
        assert_eq!(parsed.chronology().is_resolved(), years_resolve);
        assert_eq!(parsed, original);
        assert_eq!(restored.settings, settings);
        assert_eq!(restored.parse_year_reference, reference);
    }

    /// A log opened from a path is named after the file it was read from.
    #[test]
    fn loading_a_log_path_completes_as_a_parsed_log_named_after_the_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("navsyncd.log");
        std::fs::write(&path, "2026-01-01 14:02:11 navsyncd: queue empty\n").expect("write log");

        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        let mut batches = AssociationBatches::default();
        let batch = batches.begin_submission(std::iter::empty());
        jobs.spawn_log_path(path, batch.log());

        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::LooseLog {
            result: Ok(LooseLogResult {
                filename, parsed, ..
            }),
            ..
        } = completed.completion
        else {
            panic!("expected a Log outcome");
        };
        assert_eq!(filename.as_deref(), Some("navsyncd.log"));
        assert_eq!(parsed.entries().len(), 1);
    }

    /// Log text with no recognised timestamp format fails the load.
    #[test]
    fn loading_log_text_without_a_recognised_timestamp_fails() {
        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        let mut batches = AssociationBatches::default();
        let batch = batches.begin_submission(std::iter::empty());
        jobs.spawn_pasted_log_text("kernel: no timestamp here\n".to_owned(), batch.log());

        let completed = drain_until_complete(&mut jobs);
        let Some(LoadFailure {
            cause: LoadFailureCause::ParseLog(error),
            ..
        }) = completed.completion.failure()
        else {
            panic!("expected a log parse failure");
        };
        assert_eq!(
            error,
            LogParseError::NoRecognisedFormat {
                first_line: "kernel: no timestamp here".to_owned()
            }
        );
    }

    #[derive(Clone, Copy, Debug)]
    enum FailingLoad {
        AttachedLog,
        GtdBytes,
        GtdPath,
        LogBytesWithAName,
        LogBytesWithoutAName,
        LogPathWithoutATimestamp,
        MissingLogPath,
        PastedText,
        StoredGtdBytes,
    }

    impl FailingLoad {
        fn spawn(self, jobs: &mut LoadJobs, dir: &Path, arrival: LogArrival) {
            let junk = "no recording and no timestamp";
            match self {
                Self::AttachedLog => {
                    jobs.spawn_attached_log(
                        AttachedLog {
                            name: "broken.log".to_owned(),
                            text: junk.to_owned(),
                            settings: StoredLogSettings {
                                association_window: None,
                                filters: Default::default(),
                                year_reference: None,
                                year_resolution: StoredYearResolution::Infer,
                            },
                            parse_year_reference: Timestamp::now(),
                        },
                        FAILING_ATTACHMENT.clone(),
                        AttachedLogRequester::RecordingLoad,
                    );
                }
                Self::GtdBytes => jobs.spawn_gtd_bytes(
                    Arc::from(junk.as_bytes()),
                    "broken.gtd".to_owned(),
                    SegmentationConfig::default(),
                    GtdLoadMode::Regular,
                    None,
                    RecordingOperationOrigin::Independent,
                ),
                Self::GtdPath => {
                    let path = dir.join("broken.gtd");
                    fs::write(&path, junk).expect("write the junk recording");
                    jobs.spawn_gtd_path(
                        path,
                        SegmentationConfig::default(),
                        GtdLoadMode::DebugTimeRepair {
                            backward_jump_threshold: SignedDuration::from_secs(5),
                        },
                        None,
                        RecordingOperationOrigin::Independent,
                    );
                }
                Self::LogBytesWithAName => {
                    jobs.spawn_log_bytes(
                        Arc::from(junk.as_bytes()),
                        Some("broken.log".to_owned()),
                        arrival,
                    );
                }
                Self::StoredGtdBytes => jobs.spawn_gtd_bytes(
                    Arc::from(junk.as_bytes()),
                    "broken.gtd".to_owned(),
                    SegmentationConfig::default(),
                    GtdLoadMode::Regular,
                    Some(HistoryOpen::ApplyShelved {
                        track_table: OpenTrackTable::Stored(
                            crate::app::test_util::recordings::synthetic_track_snapshot(
                                &FAILING_ATTACHMENT.recording,
                                &[],
                            ),
                        ),
                        applied_current_marker_settings: false,
                        placement: LoadedRecordingPlacement::ReplaceTheLoadedEntry,
                    }),
                    RecordingOperationOrigin::Independent,
                ),
                Self::LogBytesWithoutAName => {
                    jobs.spawn_log_bytes(Arc::from(junk.as_bytes()), None, arrival);
                }
                Self::LogPathWithoutATimestamp => {
                    let path = dir.join("broken.log");
                    fs::write(&path, junk).expect("write the junk log");
                    jobs.spawn_log_path(path, arrival);
                }
                Self::MissingLogPath => {
                    jobs.spawn_log_path(dir.join("broken.log"), arrival);
                }
                Self::PastedText => jobs.spawn_pasted_log_text(junk.to_owned(), arrival),
            }
        }

        fn source(self) -> LoadSource {
            match self {
                Self::GtdBytes | Self::GtdPath | Self::StoredGtdBytes => {
                    LoadSource::Filename("broken.gtd".to_owned())
                }
                Self::AttachedLog => LoadSource::Attachment {
                    attachment: FAILING_ATTACHMENT.clone(),
                    name: "broken.log".to_owned(),
                },
                Self::LogBytesWithAName | Self::LogPathWithoutATimestamp | Self::MissingLogPath => {
                    LoadSource::Filename("broken.log".to_owned())
                }
                Self::LogBytesWithoutAName => LoadSource::UnnamedDrop,
                Self::PastedText => LoadSource::PastedText,
            }
        }
    }

    #[rstest]
    fn failed_loads_retain_original_sources_and_recovery_capabilities(
        #[values(
            FailingLoad::AttachedLog,
            FailingLoad::GtdBytes,
            FailingLoad::GtdPath,
            FailingLoad::LogBytesWithAName,
            FailingLoad::LogBytesWithoutAName,
            FailingLoad::LogPathWithoutATimestamp,
            FailingLoad::MissingLogPath,
            FailingLoad::PastedText,
            FailingLoad::StoredGtdBytes
        )]
        load: FailingLoad,
    ) {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        let mut batches = AssociationBatches::default();
        let batch = batches.begin_submission(std::iter::empty());
        load.spawn(&mut jobs, dir.path(), batch.log());

        let completed = drain_until_complete(&mut jobs);
        let failure = completed.completion.failure().expect("the input fails");
        assert_eq!(failure.source, load.source());
        match (failure.original_read(), load) {
            (Some(LoadReadRequest::ReadAttachment(attachment)), FailingLoad::AttachedLog) => {
                assert_eq!(attachment, &*FAILING_ATTACHMENT)
            }
            (
                Some(LoadReadRequest::ReadLogFile(path)),
                FailingLoad::LogPathWithoutATimestamp | FailingLoad::MissingLogPath,
            ) => assert_eq!(path, &dir.path().join("broken.log")),
            (Some(LoadReadRequest::ReadRecordingFile(request)), FailingLoad::GtdPath) => {
                assert_eq!(request.path, dir.path().join("broken.gtd"));
                assert_eq!(request.config, SegmentationConfig::default());
                assert_eq!(
                    request.mode,
                    GtdLoadMode::DebugTimeRepair {
                        backward_jump_threshold: SignedDuration::from_secs(5)
                    }
                );
                assert!(request.open.is_none());
            }
            (
                Some(LoadReadRequest::OpenStoredRecording {
                    recording,
                    placement,
                }),
                FailingLoad::StoredGtdBytes,
            ) => {
                assert_eq!(recording, &FAILING_ATTACHMENT.recording);
                assert_eq!(*placement, LoadedRecordingPlacement::ReplaceTheLoadedEntry);
            }
            (
                None,
                FailingLoad::GtdBytes
                | FailingLoad::LogBytesWithAName
                | FailingLoad::LogBytesWithoutAName
                | FailingLoad::PastedText,
            ) => {}
            _ => panic!("the request matches the original input"),
        }
        match (failure.recovery(), load) {
            (
                LoadRecovery::Retry(LoadReadRequest::ReadLogFile(path)),
                FailingLoad::MissingLogPath,
            ) => assert_eq!(path, &dir.path().join("broken.log")),
            (
                LoadRecovery::EnterText(text),
                FailingLoad::AttachedLog
                | FailingLoad::LogBytesWithAName
                | FailingLoad::LogBytesWithoutAName
                | FailingLoad::LogPathWithoutATimestamp
                | FailingLoad::PastedText,
            ) => assert_eq!(text, "no recording and no timestamp"),
            (
                LoadRecovery::ChooseFile,
                FailingLoad::GtdBytes | FailingLoad::GtdPath | FailingLoad::StoredGtdBytes,
            ) => {}
            _ => panic!("the recovery matches the cause and input"),
        }
    }

    /// Regression: opening a `.gtd` file with storage enabled must insert it into
    /// the history database and report the resulting `db_ref`.
    #[test]
    fn loading_a_gtd_file_stores_it_in_history() {
        let dir = tempfile::tempdir().expect("temp dir");
        let gtd_path = write_sample_gtd(dir.path());
        let db_path = dir.path().join("history.h5");

        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        jobs.db_path = Some(db_path.clone());
        jobs.spawn_gtd_path(
            gtd_path,
            SegmentationConfig::default(),
            GtdLoadMode::Regular,
            None,
            RecordingOperationOrigin::Independent,
        );

        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::Recording {
            result:
                Ok(LoadedRecordingResult {
                    history,
                    history_write_attempted,
                    ..
                }),
            ..
        } = completed.completion
        else {
            panic!("expected a GtdFile outcome");
        };
        assert!(history_write_attempted);
        assert!(
            history.is_stored(),
            "loading with storage enabled must produce a history db_ref"
        );

        let db = Recordings::open_or_create(&db_path).expect("open history db");
        let entries = db.list_recordings().expect("list recordings");
        assert_eq!(
            entries.len(),
            1,
            "the loaded recording must be stored in history"
        );
    }

    #[test]
    fn debug_time_repair_load_stores_the_debug_tag_and_threshold() {
        let dir = tempfile::tempdir().expect("temp dir");
        let gtd_path = write_sample_gtd(dir.path());
        let original_meta = gt_store::extract_meta(&std::fs::read(&gtd_path).expect("read gtd"))
            .expect("read metadata");
        let db_path = dir.path().join("history.h5");

        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        jobs.db_path = Some(db_path.clone());
        jobs.spawn_gtd_path(
            gtd_path,
            SegmentationConfig::default(),
            GtdLoadMode::DebugTimeRepair {
                backward_jump_threshold: SignedDuration::from_millis(42_500),
            },
            None,
            RecordingOperationOrigin::Independent,
        );

        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::Recording {
            result: Ok(LoadedRecordingResult { history, .. }),
            ..
        } = completed.completion
        else {
            panic!("expected a GtdFile outcome");
        };
        let db_ref = history
            .db_ref()
            .expect("loaded file must be stored in history");
        let db = Recordings::open_or_create(&db_path).expect("open history db");
        let stored = db.load(db_ref).expect("load stored recording");
        let stored_meta = gt_store::extract_meta(&stored.bytes).expect("read stored metadata");

        assert!(original_meta.same_recording(&stored_meta));
        assert_eq!(stored.debug_tag, Some(RecordingDebugTag::TimeRepair));
        assert_eq!(
            stored
                .segmentation
                .expect("stored segmentation")
                .track_split_gap_us,
            42_500_000
        );
    }

    /// With no database path (storage disabled) the file still loads, but nothing
    /// is written to history.
    #[test]
    fn loading_without_db_path_does_not_store() {
        let dir = tempfile::tempdir().expect("temp dir");
        let gtd_path = write_sample_gtd(dir.path());

        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        jobs.db_path = None;
        jobs.spawn_gtd_path(
            gtd_path,
            SegmentationConfig::default(),
            GtdLoadMode::Regular,
            None,
            RecordingOperationOrigin::Independent,
        );

        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::Recording {
            result:
                Ok(LoadedRecordingResult {
                    history,
                    history_write_attempted,
                    ..
                }),
            ..
        } = completed.completion
        else {
            panic!("expected a GtdFile outcome");
        };
        assert!(!history_write_attempted);
        assert!(
            history.db_ref().is_none(),
            "no db_ref without a database path"
        );
    }

    /// A load finishing after shutdown began still reaches the view, and
    /// leaves the recording database as it was.
    #[test]
    fn loading_a_gtd_file_while_shutting_down_stores_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let gtd_path = write_sample_gtd(dir.path());
        let db_path = dir.path().join("history.h5");
        let pending_writes = PendingWrites::default();
        pending_writes.begin_shutdown();

        let mut jobs = LoadJobs::new(egui::Context::default(), pending_writes);
        jobs.db_path = Some(db_path.clone());
        jobs.spawn_gtd_path(
            gtd_path,
            SegmentationConfig::default(),
            GtdLoadMode::Regular,
            None,
            RecordingOperationOrigin::Independent,
        );

        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::Recording {
            result:
                Ok(LoadedRecordingResult {
                    file,
                    history,
                    history_write_attempted,
                    ..
                }),
            ..
        } = completed.completion
        else {
            panic!("expected a GtdFile outcome");
        };
        assert!(!history_write_attempted);
        assert!(!file.tracks.is_empty(), "the recording still loads");
        assert!(history.db_ref().is_none());
        assert!(!db_path.exists(), "the database was never opened");
    }

    /// A sample recording, loaded and stored in a fresh history database.
    fn load_and_store_sample(
        dir: &std::path::Path,
    ) -> (PathBuf, gt_store::DatabaseRef, LoadedFile) {
        let gtd_path = write_sample_gtd(dir);
        let db_path = dir.join("history.h5");
        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        jobs.db_path = Some(db_path.clone());
        jobs.spawn_gtd_path(
            gtd_path,
            SegmentationConfig::default(),
            GtdLoadMode::Regular,
            None,
            RecordingOperationOrigin::Independent,
        );

        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::Recording {
            result: Ok(LoadedRecordingResult { file, history, .. }),
            ..
        } = completed.completion
        else {
            panic!("expected a GtdFile outcome");
        };
        let db_ref = history
            .db_ref()
            .cloned()
            .expect("loaded file must be stored in history");
        (db_path, db_ref, file)
    }

    /// The stored track split gap of `db_ref`, as the database holds it now.
    fn stored_track_split_gap_us(db_path: &std::path::Path, db_ref: &gt_store::DatabaseRef) -> i64 {
        let db = Recordings::open_or_create(db_path).expect("open db");
        db.load(db_ref)
            .expect("load stored recording")
            .segmentation
            .expect("a stored segmentation")
            .track_split_gap_us
    }

    /// Recalculating overwrites the stored segmentation with the one the
    /// recording was opened under.
    #[test]
    fn recalculating_stored_tracks_writes_the_segmentation_it_ran_under() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (db_path, db_ref, file) = load_and_store_sample(dir.path());
        let config = SegmentationConfig {
            track_layout: TrackLayoutConfig {
                track_split_gap: SignedDuration::from_millis(42_500),
                ..TrackLayoutConfig::default()
            },
            ..SegmentationConfig::default()
        };

        let snapshot = crate::app::test_util::recordings::track_snapshot(&db_path, &db_ref);
        recalculate_stored_tracks(
            &db_path,
            &snapshot,
            &file,
            &config,
            "sample.gtd",
            &PendingWrites::default(),
            RecalculationAuthority::StoredPayload,
        );

        assert_eq!(stored_track_split_gap_us(&db_path, &db_ref), 42_500_000);
    }

    /// Recalculating after shutdown began leaves the stored segmentation as it
    /// was.
    #[test]
    fn recalculating_stored_tracks_while_shutting_down_writes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (db_path, db_ref, file) = load_and_store_sample(dir.path());
        let stored_before = stored_track_split_gap_us(&db_path, &db_ref);
        let config = SegmentationConfig {
            track_layout: TrackLayoutConfig {
                track_split_gap: SignedDuration::from_millis(42_500),
                ..TrackLayoutConfig::default()
            },
            ..SegmentationConfig::default()
        };
        let pending_writes = PendingWrites::default();
        pending_writes.begin_shutdown();

        let snapshot = crate::app::test_util::recordings::track_snapshot(&db_path, &db_ref);
        recalculate_stored_tracks(
            &db_path,
            &snapshot,
            &file,
            &config,
            "sample.gtd",
            &pending_writes,
            RecalculationAuthority::StoredPayload,
        );

        assert_eq!(stored_track_split_gap_us(&db_path, &db_ref), stored_before);
    }

    /// A stored track table whose rows hold `states`, with ten nav points in
    /// each live or shelved row and none in a tombstone.
    fn synthetic_stored_track_table(states: &[gt_store::TrackState]) -> Vec<gt_store::TrackRange> {
        let mut start = 0;
        states
            .iter()
            .map(|&state| {
                let len = if state == gt_store::TrackState::Deleted {
                    0
                } else {
                    10
                };
                let range = gt_store::TrackRange {
                    start,
                    end: start + len,
                    state,
                };
                start += len;
                range
            })
            .collect()
    }

    /// The number that each track of a recording opened from history takes, and
    /// the shelved tracks that the view is left without.
    #[rstest]
    #[case::a_shelved_track_between_two_live_ones(
        vec![
            gt_store::TrackState::Live,
            gt_store::TrackState::Shelved,
            gt_store::TrackState::Live,
        ],
        3,
        vec![1, 3]
    )]
    #[case::a_tombstone_before_the_tracks_that_stay(
        vec![
            gt_store::TrackState::Deleted,
            gt_store::TrackState::Live,
            gt_store::TrackState::Shelved,
            gt_store::TrackState::Live,
        ],
        3,
        vec![2, 4]
    )]
    #[case::more_tracks_than_the_table_lists(vec![gt_store::TrackState::Live], 2, vec![1, 2])]
    fn applying_a_stored_track_table_numbers_the_view_by_the_rows_it_came_from(
        #[case] states: Vec<gt_store::TrackState>,
        #[case] segmented_track_count: usize,
        #[case] expected_numbers: Vec<usize>,
    ) {
        let mut file = gt_test_utils::segmented_recording(segmented_track_count);

        apply_stored_track_table(&mut file, &synthetic_stored_track_table(&states));

        let numbers: Vec<usize> = file.tracks.iter().map(|t| t.metadata.index).collect();
        assert_eq!(numbers, expected_numbers);
    }

    /// The recorded time and the time range of a recording opened from history
    /// cover the tracks it shows.
    #[test]
    fn applying_a_stored_track_table_recomputes_the_figures_over_the_tracks_that_stay() {
        let mut file = gt_test_utils::segmented_recording(3);
        let first_track_start = Timestamp::UNIX_EPOCH;

        let shelved = apply_stored_track_table(
            &mut file,
            &synthetic_stored_track_table(&[
                gt_store::TrackState::Live,
                gt_store::TrackState::Live,
                gt_store::TrackState::Shelved,
            ]),
        );

        assert_eq!(shelved, 1);
        assert_eq!(file.metadata.total_duration, SignedDuration::from_mins(20));
        assert_eq!(
            file.metadata.time_range,
            Some(gt_types::TimeRange::new(
                first_track_start,
                first_track_start + SignedDuration::from_mins(30)
            ))
        );
    }

    /// A loaded recording is stored with a per-track table, and those tracks can
    /// be shelved (what "Shelve filtered data" does), surfacing in the listing
    /// so "Delete shelved data" enables.
    #[test]
    fn loaded_recording_stores_tracks_and_supports_shelving() {
        let dir = tempfile::tempdir().expect("temp dir");
        let gtd_path = write_sample_gtd(dir.path());
        let db_path = dir.path().join("history.h5");

        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        jobs.db_path = Some(db_path.clone());
        jobs.spawn_gtd_path(
            gtd_path,
            SegmentationConfig::default(),
            GtdLoadMode::Regular,
            None,
            RecordingOperationOrigin::Independent,
        );
        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::Recording {
            result: Ok(LoadedRecordingResult { history, .. }),
            ..
        } = completed.completion
        else {
            panic!("expected a GtdFile outcome");
        };
        let db_ref = history
            .db_ref()
            .cloned()
            .expect("loaded file must be stored in history");

        let mut db = Recordings::open_or_create(&db_path).expect("open db");
        let stored = db.load(&db_ref).expect("load stored recording");
        assert!(
            !stored.track_rows().is_empty(),
            "the loaded recording must store a track table"
        );

        // Shelve every track (as removing all filtered data would).
        let all: Vec<usize> = (0..stored.track_rows().len()).collect();
        db.set_tracks_shelved(&db_ref, &all, true).expect("shelve");
        let entries = db.list_recordings().expect("list");
        assert_eq!(
            entries.first().map(|e| e.shelved_tracks),
            Some(stored.track_rows().len()),
            "every track should now be shelved"
        );
    }

    #[test]
    fn bundled_logs_parse_with_recording_end_as_year_reference() {
        let start = "2025-05-23T10:00:00Z".parse::<Timestamp>().unwrap();
        let mut recorder = NavFileBuilder::new().open();
        for second in 0..5_i64 {
            recorder.add_nav_fix(
                NavFix::builder()
                    .time(NavFixTime::Receiver(
                        start + SignedDuration::from_secs(second),
                    ))
                    .lat(Angle::degrees(55.6761))
                    .lon(Angle::degrees(12.5683))
                    .heading(Angle::degrees(0.0))
                    .build(),
            );
        }
        recorder.add_bundled_log(
            BundledLog::new(
                "syslog.log",
                "May 23 10:00:02 device hal-gnss: fix acquired\n",
            )
            .expect("valid syslog bundled log"),
        );
        let mut bytes = Vec::new();
        recorder
            .finish()
            .expect("finish nav file")
            .write(&mut bytes)
            .expect("write gtd");

        let mut jobs = LoadJobs::new(egui::Context::default(), PendingWrites::default());
        jobs.spawn_gtd_bytes(
            bytes.into(),
            "bundled.gtd".to_owned(),
            SegmentationConfig::default(),
            GtdLoadMode::Regular,
            None,
            RecordingOperationOrigin::Independent,
        );
        let completed = drain_until_complete(&mut jobs);
        let LoadCompletion::Recording {
            result: Ok(LoadedRecordingResult {
                file, bundled_logs, ..
            }),
            ..
        } = completed.completion
        else {
            panic!("expected a recording completion");
        };

        let expected_end = start + SignedDuration::from_secs(4);
        assert_eq!(file.tracks.len(), 1);
        assert_eq!(bundled_logs.len(), 1);
        let parsed_bundled = bundled_logs.first().expect("one parsed bundled log");
        assert_eq!(parsed_bundled.name, "syslog.log");
        assert_eq!(parsed_bundled.parsed.year_reference(), expected_end);
        let LogChronology::Resolved(resolved) = parsed_bundled.parsed.chronology() else {
            panic!("expected resolved chronology for bundled syslog");
        };
        assert_eq!(
            Offset::UTC
                .to_datetime(resolved.first_anchored_timestamp())
                .year(),
            2025
        );
    }

    static FAILING_ATTACHMENT: LazyLock<LogAttachmentRef> = LazyLock::new(|| LogAttachmentRef {
        recording: DatabaseRef {
            identity: "device".to_owned(),
            group_name: "recording".to_owned(),
        },
        id: LogAttachmentId::new_random(),
    });
}
