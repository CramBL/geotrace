//! Background worker for all history-database reads and edits.
//!
//! Every history operation - listing, loading a recording, shelving tracks,
//! deleting recordings, prune previews, auto-prune - runs on a dedicated thread
//! that owns the [`RecordingsHandle`]. The UI thread sends [`Request`]s and drains
//! [`Response`]s once per frame (see [`HistoryWorker::poll`]), so a slow disk
//! or a large recording never stalls a render. Inserts still happen on the load
//! threads, which open the database by path. The global database lock keeps the
//! two paths safe.
//!
use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;

use egui::Context;
use gt_loaded_files::LoadedFileId;
use gt_loader::StoredGtdBytes;
use gt_log_view::{
    AttachmentSettingsCompletion, AttachmentSettingsWrite, LogAttachmentRef, LogSaveCompletion,
    LogSaveReceipt, LogSaveRequest,
};
use gt_pending_writes::{PendingWriteGuard, PendingWrites, WriteAccess, WriteKind, WriteRejection};
use gt_side_panel::VisibilityStoreReceipt;
use gt_store::{
    AttachedLog, DatabaseRef, DbError, HistoryAccess, HistoryDatabase, HistoryEntries,
    HistoryOpenSelection, HistoryRenameOutcome, IdentityRename, LogAttachmentEntry,
    LogAttachmentError, LogAttachmentId, LogAttachmentListingEntry, LogAttachments as _,
    LogContentHash, LogToAttach, PruneMode, ReadOnlyHistoryDatabase, ReadOnlyLogAttachments as _,
    ReadOnlyRecordings, RecordingIdentityMove, RecordingUiState, Recordings, RecordingsHandle,
    StoredLayoutRevision, StoredLogSettings, StoredRecording, StoredTrackRowIndex,
    StoredTrackSnapshot, StoredTrackSnapshotUpdate, StoredTrackTable, StoredTrackTableSummary,
    TrackRange, TrackState, UiStateVersionReporter, UiStateVersionTooNew,
};
use gt_track_builder::SegmentationConfig;
use gt_ui_types::LoadedLogId;
use uuid::Uuid;

use super::association_batches::RecordingOperationOrigin;
use super::load_failures::LoadRetryAttempt;
use crate::app::auto_prune::{self, AutoPruneOutcome};
use crate::app::background_thread;
use crate::app::loader::{self, GtdLoadMode, LoadedRecordingPlacement, StoredHistoryLoadSettings};
use crate::app::recording_from_disk::{self, RecordingFromDisk, ScreenedRecordings};

/// Why recordings are being deleted - selects the completion toast.
#[derive(Clone, Copy)]
pub enum DeleteReason {
    /// Auto-prune (after the user confirmed, or when confirmation is off).
    AutoPrune,
    /// A recording deleted from the History list.
    Manual,
    /// The manual prune dialog.
    Prune,
}

/// Which recordings a delete of shelved data covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteShelvedTracksScope {
    /// Every recording the database holds, which the History window's toolbar
    /// button raises.
    EveryRecording,
    /// The one recording whose shelf the delete was raised from.
    OneRecording(DatabaseRef),
}

impl DeleteShelvedTracksScope {
    pub fn covers(&self, db_ref: &DatabaseRef) -> bool {
        match self {
            Self::EveryRecording => true,
            Self::OneRecording(one) => one == db_ref,
        }
    }
}

pub struct RecordingTrackRemoval {
    snapshot: StoredTrackSnapshot,
    track_rows: Vec<usize>,
    loaded_tracks: Vec<LoadedTrackRemoval>,
}

pub struct LoadedTrackRemoval {
    file: LoadedFileId,
    rows: Vec<usize>,
}

impl LoadedTrackRemoval {
    pub fn new(file: LoadedFileId, mut rows: Vec<usize>) -> Self {
        rows.sort_unstable();
        rows.dedup();
        Self { file, rows }
    }

    pub fn file(&self) -> LoadedFileId {
        self.file
    }

    pub fn contains_row(&self, row: usize) -> bool {
        self.rows.binary_search(&row).is_ok()
    }
}

impl RecordingTrackRemoval {
    fn stored_rows(snapshot: StoredTrackSnapshot, track_rows: Vec<usize>) -> Self {
        Self {
            snapshot,
            track_rows,
            loaded_tracks: Vec::new(),
        }
    }

    pub fn from_loaded(
        snapshot: StoredTrackSnapshot,
        loaded_tracks: Vec<LoadedTrackRemoval>,
    ) -> Self {
        let mut track_rows: Vec<_> = loaded_tracks
            .iter()
            .flat_map(|target| target.rows.iter().copied())
            .collect();
        track_rows.sort_unstable();
        track_rows.dedup();
        Self {
            snapshot,
            track_rows,
            loaded_tracks,
        }
    }

    pub fn snapshot(&self) -> &StoredTrackSnapshot {
        &self.snapshot
    }

    pub fn track_rows(&self) -> &[usize] {
        &self.track_rows
    }

    pub fn loaded_tracks(&self) -> &[LoadedTrackRemoval] {
        &self.loaded_tracks
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredTrackAction {
    DeletePermanently,
    Shelve,
}

/// A completed mutation, carried back so the UI can show the right toast.
pub enum DbOp {
    IdentityRenamed {
        request: Option<RenameIdentityRequestId>,
        old: String,
        new: String,
        rename_epoch: Option<RenameEpoch>,
        outcome: Option<HistoryRenameOutcome>,
    },
    RecordingsDeleted {
        request: Option<DeleteRecordingsRequestId>,
        count: usize,
        reason: DeleteReason,
    },
    TracksDeleted {
        shelved_delete_request: Option<DeleteShelvedTracksRequestId>,
        count: usize,
        view_removal: Option<Box<RecordingTrackRemoval>>,
        snapshot_updates: Vec<StoredTrackSnapshotUpdate>,
    },
    TracksShelved {
        count: usize,
        view_removal: Option<Box<RecordingTrackRemoval>>,
    },
    /// Tracks went back into a recording's working set. The app requests the
    /// recording `db_ref` from this worker again where the view holds it.
    TracksUnshelved {
        request: Option<TrackShelveRequestId>,
        db_ref: DatabaseRef,
        rows: Vec<StoredTrackRowIndex>,
        count: usize,
    },
}

/// A unit of work for the worker thread.
enum Request {
    Read(ReadRequest),
    ShutdownBarrier(HistoryShutdownBarrier),
    Write {
        request: WriteRequest,
        admission: Option<PendingWriteGuard>,
    },
}

#[derive(Clone, Copy)]
pub enum HistoryShutdownBarrier {
    ExistingRequests,
    VisibilityReads,
}

/// A request served from the read methods, which [`RecordingsHandle::read`]
/// gives for either variant.
enum ReadRequest {
    /// Whether a recording already holds this exact log.
    FindDuplicateAttachment {
        db_ref: DatabaseRef,
        log: LoadedLogId,
        text: Arc<str>,
    },
    List(ListRequestId),
    /// Read back the one log `attachment` names, which the log viewer requests
    /// when the user loads it from the list.
    LoadAttachedLog {
        attachment: LogAttachmentRef,
        name: String,
        retry: Option<LoadRetryAttempt>,
    },
    /// Read back every log attached to a recording that just opened.
    LoadAttachedLogs(DatabaseRef),
    /// Read the UI state stored with a recording the user loaded from disk.
    /// Opening a recording from history reads its UI state in that same
    /// request instead.
    LoadRecordingUiState(DatabaseRef),
    /// Fetch a recording's stored snap runs, if any.
    LoadSnapRuns(DatabaseRef),
    LoadStoredTrackTable {
        request: ShelfTrackTableRequestId,
        db_ref: DatabaseRef,
    },
    Open {
        origin: RecordingOperationOrigin,
        target: OpenTarget,
        placement: LoadedRecordingPlacement,
        settings: Option<Box<StoredHistoryLoadSettings>>,
        known_rename_epoch: RenameEpoch,
    },
    PrunePreview {
        request: PrunePreviewRequestId,
        mode: PruneMode,
    },
    RestoreSessionRecording {
        file: LoadedFileId,
        observation: StoredTrackSnapshot,
    },
    /// Look each of the recordings that arrived from disk up in the database.
    ScreenRecordingsFromDisk(Vec<RecordingFromDisk>),
}

struct CheckedOpenRead {
    selection: HistoryOpenSelection,
    reuse_bytes: Option<Arc<[u8]>>,
}

enum OpenTarget {
    Address(DatabaseRef),
    Checked(CheckedOpenRead),
}

impl OpenTarget {
    fn recording(&self) -> &DatabaseRef {
        match self {
            Self::Address(recording) => recording,
            Self::Checked(read) => read.selection.recording(),
        }
    }
}

/// A request that changes the database, which only [`RecordingsHandle::writer`]
/// can run.
enum WriteRequest {
    AutoPrune {
        max_bytes: u64,
        confirm: bool,
    },
    DeleteRecordings {
        request: Option<DeleteRecordingsRequestId>,
        refs: Vec<DatabaseRef>,
        reason: DeleteReason,
    },
    /// Permanently remove the shelved tracks of every recording the scope
    /// covers (re-encode).
    DeleteShelvedTracks {
        request: Option<DeleteShelvedTracksRequestId>,
        scope: DeleteShelvedTracksScope,
    },
    /// Permanently remove the nav points of the tracks in these stored table
    /// rows from one recording (re-encode).
    DeleteTracks(Box<RecordingTrackRemoval>),
    /// Remove one attachment: its attribute, and the log stored with it.
    DetachLog {
        attachment: LogAttachmentRef,
        log: LoadedLogId,
        name: String,
    },
    RenameIdentity {
        request: Option<RenameIdentityRequestId>,
        old: String,
        new: String,
    },
    SaveLog(LogSaveRequest),
    SetTracksShelved {
        request: Option<TrackShelveRequestId>,
        removal: Box<RecordingTrackRemoval>,
        shelved: bool,
    },
    StoreAttachedLogSettings(AttachmentSettingsWrite),
    /// Store the UI state of a recording, which holds its hidden tracks.
    StoreRecordingUiState {
        target: RecordingUiStateTarget,
        ui_state: RecordingUiState,
    },
    /// Store a recording's serialized snap runs (opaque to the database).
    StoreSnapRuns {
        db_ref: DatabaseRef,
        blob: Vec<u8>,
    },
}

enum RecordingUiStateTarget {
    Observed {
        layout: StoredLayoutRevision,
        admission: VisibilityWriteAdmission,
        receipt: Option<VisibilityStoreReceipt>,
    },
    SettingsFile(DatabaseRef),
}

#[derive(Debug)]
pub enum RecordingUiStateError {
    Database(DbError),
    NewerVersion(UiStateVersionTooNew),
}

impl RecordingUiStateError {
    pub(super) fn report_newer_visibility_write_failure(&self) {
        if let Self::NewerVersion(version) = self {
            log::error!(
                "Could not save track visibility for {}: UI state version {} is newer than this build",
                version.db_ref,
                version.found,
            );
        }
    }
}

impl RecordingUiStateTarget {
    fn store(
        self,
        db: &mut Recordings,
        ui_state: &RecordingUiState,
        ui_state_versions: &UiStateVersionReporter,
    ) -> Response {
        let access = HistoryAccess::lock();
        let result = match self {
            Self::Observed {
                layout,
                admission,
                receipt,
            } => {
                let write = access
                    .verify_layout_revision(db, &layout)
                    .map_err(RecordingUiStateError::Database)
                    .and_then(|()| {
                        self::with_ui_state_version_check(ui_state_versions, |versions| {
                            db.set_recording_ui_state(layout.recording(), ui_state, versions)
                        })
                    });
                if let Err(error) = &write
                    && receipt.is_some()
                {
                    error.report_newer_visibility_write_failure();
                }
                let expired = matches!(
                    write,
                    Err(RecordingUiStateError::Database(
                        DbError::StoredTrackLayoutChanged
                    ))
                );
                let during_shutdown = matches!(admission, VisibilityWriteAdmission::Shutdown);
                if expired && during_shutdown {
                    log::error!(
                        "Could not save track visibility for {}: the stored layout changed",
                        layout.recording()
                    );
                }
                if let Some(receipt) = receipt {
                    receipt.settle(expired && !during_shutdown);
                }
                write
            }
            Self::SettingsFile(recording) => {
                self::with_ui_state_version_check(ui_state_versions, |versions| {
                    db.set_recording_ui_state(&recording, ui_state, versions)
                })
            }
        };
        if let Err(RecordingUiStateError::Database(error)) = &result
            && !matches!(error, DbError::StoredTrackLayoutChanged)
        {
            log::warn!("Storing the display settings of a recording failed: {error}");
        }
        Response::RecordingUiStateStored(result)
    }
}

// Both backends report newer UI state separately from their operation result.
fn with_ui_state_version_check<T>(
    session_versions: &UiStateVersionReporter,
    operation: impl FnOnce(&UiStateVersionReporter) -> Result<T, DbError>,
) -> Result<T, RecordingUiStateError> {
    let versions = UiStateVersionReporter::default();
    let value = operation(&versions).map_err(RecordingUiStateError::Database)?;
    if let Some(version) = versions.versions_too_new().into_iter().next() {
        session_versions.report_too_new(&version.db_ref, version.found);
        return Err(RecordingUiStateError::NewerVersion(version));
    }
    Ok(value)
}

impl WriteRequest {
    fn reject(self, rejection: WriteRejection) -> Response {
        match self {
            Self::DeleteRecordings {
                request: Some(request),
                ..
            } => Response::DeleteRecordingsRejected { request, rejection },
            Self::DeleteShelvedTracks {
                request: Some(request),
                ..
            } => Response::DeleteShelvedTracksRejected { request, rejection },
            Self::RenameIdentity {
                request: Some(request),
                ..
            } => Response::IdentityRenameRejected { request, rejection },
            Self::SetTracksShelved {
                request: Some(request),
                ..
            } => Response::TracksShelveRejected { request, rejection },
            Self::SaveLog(save) => Response::LogSaved(save.complete(Err(rejection.to_string()))),
            Self::StoreAttachedLogSettings(write) => {
                Response::AttachedLogSettingsStored(write.complete(Err(rejection.to_string())))
            }
            request => Response::WriteRejected {
                label: request.database_write_label(),
                rejection,
            },
        }
    }

    /// The label the write registry lists this request under.
    fn database_write_label(&self) -> &'static str {
        match self {
            Self::SetTracksShelved { shelved: true, .. } => "Shelving tracks in recording history",
            Self::SetTracksShelved { shelved: false, .. } => {
                "Unshelving tracks in recording history"
            }
            Self::DeleteTracks(_) => "Deleting tracks from recording history",
            Self::DeleteShelvedTracks { .. } => "Deleting shelved tracks from recording history",
            Self::DeleteRecordings { .. } => "Deleting recordings from recording history",
            Self::RenameIdentity { .. } => "Renaming an identity in recording history",
            Self::AutoPrune { .. } => "Auto-pruning recording history",
            Self::StoreSnapRuns { .. } => "Storing snap runs in recording history",
            Self::StoreRecordingUiState { .. } => {
                "Storing the display settings of a recording in recording history"
            }
            Self::SaveLog(_) => "Storing a log with a recording",
            Self::StoreAttachedLogSettings(_) => "Saving log settings in recording history",
            Self::DetachLog { .. } => "Removing a log from recording history",
        }
    }
}

pub struct RestoredLogAttachment {
    pub entry: LogAttachmentListingEntry,
    pub log: Result<AttachedLog, LogAttachmentError>,
}

/// The attachment a recording already holds a log as, found by content hash.
pub struct ExistingLogAttachment {
    pub id: LogAttachmentId,
    pub name: String,
    pub settings: StoredLogSettings,
}

/// A recording as the worker read it back: its stored form, and the UI state
/// stored with it, which the same request reads.
pub struct OpenedRecording {
    pub stored: StoredRecording,
    pub track_snapshot: StoredTrackSnapshot,
    pub ui_state: Option<Result<RecordingUiState, RecordingUiStateError>>,
    pub matches_reuse_payload: bool,
}

pub struct SessionRestoration {
    pub file: LoadedFileId,
    pub observation: StoredTrackSnapshot,
    pub snap: Result<Option<Vec<u8>>, DbError>,
    pub attachments: Result<Vec<RestoredLogAttachment>, DbError>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ListGeneration(u64);

impl ListGeneration {
    pub fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListRequestId {
    generation: ListGeneration,
    id: Uuid,
}

impl ListRequestId {
    pub fn generation(self) -> ListGeneration {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ShelfGeneration(u64);

impl ShelfGeneration {
    pub fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShelfTrackTableRequestId {
    generation: ShelfGeneration,
    id: Uuid,
}

impl ShelfTrackTableRequestId {
    pub fn generation(self) -> ShelfGeneration {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ShelfUnshelveGeneration(u64);

impl ShelfUnshelveGeneration {
    pub fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrackShelveRequestId {
    generation: ShelfUnshelveGeneration,
    id: Uuid,
}

impl TrackShelveRequestId {
    #[cfg(test)]
    pub(super) fn for_test(generation: ShelfUnshelveGeneration) -> Self {
        Self {
            generation,
            id: Uuid::new_v4(),
        }
    }

    pub fn generation(self) -> ShelfUnshelveGeneration {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HistoryOpenGeneration(u64);

impl HistoryOpenGeneration {
    pub fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryOpenRequestId {
    generation: HistoryOpenGeneration,
    id: Uuid,
}

impl HistoryOpenRequestId {
    #[cfg(test)]
    pub(super) fn for_test(generation: HistoryOpenGeneration) -> Self {
        Self {
            generation,
            id: Uuid::new_v4(),
        }
    }

    pub fn generation(self) -> HistoryOpenGeneration {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PruneDialogGeneration(u64);

impl PruneDialogGeneration {
    pub fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrunePreviewRequestId {
    generation: PruneDialogGeneration,
    id: Uuid,
}

impl PrunePreviewRequestId {
    pub fn generation(self) -> PruneDialogGeneration {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HistoryDeleteGeneration(u64);

impl HistoryDeleteGeneration {
    pub fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeleteRecordingsRequestId {
    generation: HistoryDeleteGeneration,
    id: Uuid,
}

impl DeleteRecordingsRequestId {
    #[cfg(test)]
    pub(super) fn for_test(generation: HistoryDeleteGeneration) -> Self {
        Self {
            generation,
            id: Uuid::new_v4(),
        }
    }

    pub fn generation(self) -> HistoryDeleteGeneration {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeleteShelvedTracksRequestId {
    generation: HistoryDeleteGeneration,
    id: Uuid,
}

impl DeleteShelvedTracksRequestId {
    #[cfg(test)]
    pub(super) fn for_test(generation: HistoryDeleteGeneration) -> Self {
        Self {
            generation,
            id: Uuid::new_v4(),
        }
    }

    pub fn generation(self) -> HistoryDeleteGeneration {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RenameIdentityGeneration(u64);

impl RenameIdentityGeneration {
    pub fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RenameIdentityRequestId {
    generation: RenameIdentityGeneration,
    id: Uuid,
}

impl RenameIdentityRequestId {
    #[cfg(test)]
    pub(super) fn for_test(generation: RenameIdentityGeneration) -> Self {
        Self {
            generation,
            id: Uuid::new_v4(),
        }
    }

    pub fn generation(self) -> RenameIdentityGeneration {
        self.generation
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct RenameEpoch(u64);

impl RenameEpoch {
    fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy)]
pub(super) struct IdentityRenameTargets<'a> {
    rename: IdentityRename<'a>,
    outcome: Option<&'a HistoryRenameOutcome>,
}

impl<'a> IdentityRenameTargets<'a> {
    pub(super) fn new(
        rename: IdentityRename<'a>,
        outcome: Option<&'a HistoryRenameOutcome>,
    ) -> Self {
        Self { rename, outcome }
    }

    pub(super) fn retarget_ref(self, db_ref: &DatabaseRef) -> Option<DatabaseRef> {
        if let Some(moves) = self.outcome.and_then(HistoryRenameOutcome::moves) {
            return moves
                .iter()
                .find(|movement| movement.before() == db_ref)
                .map(|movement| movement.after().clone());
        }
        if self.rename.source != self.rename.destination
            && !self.rename.destination.trim().is_empty()
            && db_ref.identity == self.rename.source
        {
            return Some(DatabaseRef {
                identity: self.rename.destination.to_owned(),
                group_name: db_ref.group_name.clone(),
            });
        }
        None
    }

    pub(super) fn retarget_ref_in_place(self, db_ref: &mut DatabaseRef) -> bool {
        if let Some(after) = self.retarget_ref(db_ref) {
            *db_ref = after;
            true
        } else {
            false
        }
    }

    pub(super) fn snapshot_updates(self) -> &'a [StoredTrackSnapshotUpdate] {
        self.outcome
            .map_or(&[], HistoryRenameOutcome::snapshot_updates)
    }

    pub(super) fn retarget_snapshot(
        self,
        snapshot: &StoredTrackSnapshot,
    ) -> Option<StoredTrackSnapshot> {
        self.snapshot_updates()
            .iter()
            .find(|update| {
                update.before().recording() == snapshot.recording()
                    && snapshot.same_layout_and_payload(update.before())
            })
            .map(|update| update.after().clone())
    }
}

/// A result delivered back to the UI thread, drained via [`HistoryWorker::poll`].
pub enum Response {
    /// The one log the viewer requested out of a recording.
    AttachedLogLoaded {
        attachment: LogAttachmentRef,
        name: String,
        retry: Option<LoadRetryAttempt>,
        log: Result<AttachedLog, LogAttachmentError>,
    },
    AttachedLogSettingsStored(AttachmentSettingsCompletion),
    /// The logs a recording carries, one entry per attachment it holds.
    AttachedLogsLoaded {
        db_ref: DatabaseRef,
        attachments: Result<Vec<RestoredLogAttachment>, DbError>,
    },
    AutoPruned(Result<AutoPruneOutcome, DbError>),
    DeleteRecordingsRejected {
        request: DeleteRecordingsRequestId,
        rejection: WriteRejection,
    },
    DeleteShelvedTracksRejected {
        request: DeleteShelvedTracksRequestId,
        rejection: WriteRejection,
    },
    /// What `recording` already holds the dialog's log as, if anything.
    DuplicateAttachmentFound {
        log: LoadedLogId,
        recording: DatabaseRef,
        existing: Result<Option<ExistingLogAttachment>, DbError>,
    },
    IdentityRenameRejected {
        request: RenameIdentityRequestId,
        rejection: WriteRejection,
    },
    Listed {
        request: ListRequestId,
        entries: Result<HistoryEntries, DbError>,
    },
    /// Outcome of removing an attachment.
    LogDetached {
        attachment: LogAttachmentRef,
        log: LoadedLogId,
        name: String,
        result: Result<(), LogAttachmentError>,
    },
    LogSaved(LogSaveCompletion),
    Mutated {
        op: DbOp,
        result: Result<(), DbError>,
    },
    Opened {
        origin: RecordingOperationOrigin,
        db_ref: DatabaseRef,
        /// Where the app puts the recording once it is loaded, as the request
        /// set it.
        placement: LoadedRecordingPlacement,
        settings: Option<Box<StoredHistoryLoadSettings>>,
        result: Result<OpenedRecording, DbError>,
    },
    PrunePreview {
        request: PrunePreviewRequestId,
        mode: PruneMode,
        result: Result<Vec<DatabaseRef>, DbError>,
    },
    /// The UI state stored with a recording the user loaded from disk.
    RecordingUiStateLoaded(Result<(StoredLayoutRevision, RecordingUiState), DbError>),
    /// Outcome of a UI state store. The app logs a failure: the hidden tracks
    /// the session shows stay as they are.
    RecordingUiStateStored(Result<(), RecordingUiStateError>),
    RecordingUiStateVersionUnsupported {
        layout: StoredLayoutRevision,
        version: UiStateVersionTooNew,
    },
    /// Which of the recordings that arrived from disk the database already
    /// holds.
    RecordingsFromDiskScreened(ScreenedRecordings),
    SessionRecordingRestored(Option<Box<SessionRestoration>>),
    ShutdownBarrier(HistoryShutdownBarrier),
    /// A recording's stored snap runs, `None` when it has no stored runs.
    SnapRunsLoaded {
        db_ref: DatabaseRef,
        blob: Result<Option<Vec<u8>>, DbError>,
    },
    /// Outcome of a snap-run store. Failures cost only the cache entry
    /// (the session stores keep working), so the app logs them.
    SnapRunsStored(Result<(), DbError>),
    /// Every row of a recording's stored track table, tombstones and all, with
    /// checked navigation point counts and UTC time ranges.
    StoredTrackTableLoaded {
        request: ShelfTrackTableRequestId,
        db_ref: DatabaseRef,
        tracks: Result<StoredTrackTableSummary, DbError>,
    },
    TracksShelveRejected {
        request: TrackShelveRequestId,
        rejection: WriteRejection,
    },
    /// The registry rejected the write, and the worker returned without
    /// touching the database.
    WriteRejected {
        label: &'static str,
        rejection: WriteRejection,
    },
}

impl Response {
    pub(super) fn invalidates_recording_list(&self) -> bool {
        matches!(
            self,
            Self::AutoPruned(Ok(AutoPruneOutcome::DeleteAttempt(_))) | Self::Mutated { .. }
        )
    }
}

pub(super) struct HistoryResponses {
    pub completed: Vec<Response>,
    pub disconnected: bool,
}

#[derive(Clone, Copy)]
enum VisibilityWriteAdmission {
    Normal,
    Shutdown,
}

/// Owns the history-database worker thread and the request and response
/// channels to it.
pub struct HistoryWorker {
    req_tx: Option<Sender<Request>>,
    resp_rx: Receiver<Response>,
    handle: Option<JoinHandle<()>>,
    path: Option<PathBuf>,
    ui_state_versions: Arc<UiStateVersionReporter>,
    writable_registry: Option<PendingWrites>,
    acknowledged_rename_epoch: Cell<RenameEpoch>,
    #[cfg(test)]
    session_restore_count: Cell<usize>,
}

impl HistoryWorker {
    /// A worker with no backing database (history unavailable, or test builds).
    /// All requests are dropped and [`HistoryWorker::poll`] never yields anything.
    pub fn disabled() -> Self {
        // The sender is dropped immediately, so the receiver is always empty.
        let (_, resp_rx) = mpsc::channel::<Response>();
        Self {
            req_tx: None,
            resp_rx,
            handle: None,
            path: None,
            ui_state_versions: Arc::default(),
            writable_registry: None,
            acknowledged_rename_epoch: Cell::new(RenameEpoch::default()),
            #[cfg(test)]
            session_restore_count: Cell::new(0),
        }
    }

    /// Spawn the worker thread, moving `db` onto it.
    pub fn spawn(db: RecordingsHandle, ctx: Context, pending_writes: PendingWrites) -> Self {
        let writable_registry =
            matches!(&db, RecordingsHandle::Owner(_)).then(|| pending_writes.clone());
        let path = Some(db.read().path().to_owned());
        let (req_tx, req_rx) = mpsc::channel::<Request>();
        let (resp_tx, resp_rx) = mpsc::channel::<Response>();
        let ui_state_versions = Arc::new(UiStateVersionReporter::default());
        let reporter = Arc::clone(&ui_state_versions);
        let handle = background_thread::spawn_or_panic("history-db", move || {
            worker_loop(db, &req_rx, &resp_tx, &ctx, &pending_writes, &reporter);
        });
        Self {
            req_tx: Some(req_tx),
            resp_rx,
            handle: Some(handle),
            path,
            ui_state_versions,
            writable_registry,
            acknowledged_rename_epoch: Cell::new(RenameEpoch::default()),
            #[cfg(test)]
            session_restore_count: Cell::new(0),
        }
    }

    /// A second sender on this worker's request channel, wrapped by
    /// `HeldOpenWorkerThread`.
    #[cfg(test)]
    pub(super) fn second_request_sender(&self) -> impl Send + 'static {
        self.req_tx
            .clone()
            .expect("a spawned worker holds a request sender")
    }

    #[cfg(test)]
    pub(super) fn disconnect_requests_for_test(&mut self) {
        let (sender, receiver) = mpsc::channel();
        drop(receiver);
        self.req_tx = Some(sender);
    }

    /// Whether a backing database is available (the worker is running).
    pub fn available(&self) -> bool {
        self.req_tx.is_some()
    }

    /// The recordings whose UI state a newer version of GeoTrace wrote, which
    /// this worker collects over the whole session.
    pub fn ui_state_versions(&self) -> &UiStateVersionReporter {
        &self.ui_state_versions
    }

    /// Path of the database file, for display.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Hide the display path - for snapshot tests, whose temporary database
    /// path differs every run and would flake the image.
    #[cfg(test)]
    pub fn hide_path(&mut self) {
        self.path = None;
    }

    pub fn save_log(&self, save: LogSaveRequest) -> Option<LogSaveCompletion> {
        self.submit_acknowledged_log_write(WriteRequest::SaveLog(save.clone()))
            .err()
            .map(|error| save.complete(Err(error)))
    }

    pub fn store_attached_log_settings(
        &self,
        write: AttachmentSettingsWrite,
    ) -> Option<AttachmentSettingsCompletion> {
        self.submit_acknowledged_log_write(WriteRequest::StoreAttachedLogSettings(write.clone()))
            .err()
            .map(|error| write.complete(Err(error)))
    }

    pub fn attachment_settings_write_access(&self) -> WriteAccess {
        if self.req_tx.is_some()
            && self
                .writable_registry
                .as_ref()
                .is_some_and(|registry| registry.rejection().is_none())
        {
            WriteAccess::Owner
        } else {
            WriteAccess::ReadOnly
        }
    }

    fn send(&self, req: Request) {
        if let Some(tx) = &self.req_tx {
            // A send error only happens once the worker has gone during teardown.
            tx.send(req).ok();
        }
    }

    fn send_read(&self, req: ReadRequest) {
        self.send(Request::Read(req));
    }

    fn send_write(&self, req: WriteRequest) {
        self.send(Request::Write {
            request: req,
            admission: None,
        });
    }

    pub fn list(&self, generation: ListGeneration) -> Option<ListRequestId> {
        let request = ListRequestId {
            generation,
            id: Uuid::new_v4(),
        };
        self.req_tx
            .as_ref()?
            .send(Request::Read(ReadRequest::List(request)))
            .ok()?;
        Some(request)
    }

    pub fn open(&self, db_ref: DatabaseRef) {
        self.open_with_origin(db_ref, RecordingOperationOrigin::Independent);
    }

    pub fn open_history_recording(
        &self,
        generation: HistoryOpenGeneration,
        db_ref: DatabaseRef,
    ) -> Option<HistoryOpenRequestId> {
        let request = HistoryOpenRequestId {
            generation,
            id: Uuid::new_v4(),
        };
        self.req_tx
            .as_ref()?
            .send(Request::Read(ReadRequest::Open {
                origin: RecordingOperationOrigin::HistoryWindow(request),
                target: OpenTarget::Address(db_ref),
                placement: LoadedRecordingPlacement::AddAnEntry,
                settings: None,
                known_rename_epoch: self.acknowledged_rename_epoch.get(),
            }))
            .ok()?;
        Some(request)
    }

    pub(super) fn open_with_origin(&self, db_ref: DatabaseRef, origin: RecordingOperationOrigin) {
        self.send_read(ReadRequest::Open {
            origin,
            target: OpenTarget::Address(db_ref),
            placement: LoadedRecordingPlacement::AddAnEntry,
            settings: None,
            known_rename_epoch: self.acknowledged_rename_epoch.get(),
        });
    }

    pub(super) fn open_checked_recording(
        &self,
        origin: RecordingOperationOrigin,
        selection: HistoryOpenSelection,
        reuse_bytes: Option<Arc<[u8]>>,
    ) -> bool {
        self.req_tx.as_ref().is_some_and(|tx| {
            tx.send(Request::Read(ReadRequest::Open {
                origin,
                target: OpenTarget::Checked(CheckedOpenRead {
                    selection,
                    reuse_bytes,
                }),
                placement: LoadedRecordingPlacement::AddAnEntry,
                settings: None,
                known_rename_epoch: self.acknowledged_rename_epoch.get(),
            }))
            .is_ok()
        })
    }

    pub(super) fn restore_session_recording(
        &self,
        file: LoadedFileId,
        observation: StoredTrackSnapshot,
    ) {
        if self.writable_registry.is_some()
            && let Some(tx) = &self.req_tx
        {
            let sent = tx.send(Request::Read(ReadRequest::RestoreSessionRecording {
                file,
                observation,
            }));
            #[cfg(test)]
            if sent.is_ok() {
                self.session_restore_count
                    .set(self.session_restore_count.get() + 1);
            }
            sent.ok();
        }
    }

    #[cfg(test)]
    pub(super) fn restoring_session_recordings(&self) -> bool {
        self.session_restore_count.get() != 0
    }

    /// Read a recording back to put it over the entry the view already holds
    /// for it, which an unshelve of a loaded recording requests.
    pub fn open_over_the_loaded_entry(&self, db_ref: DatabaseRef) {
        self.send_read(ReadRequest::Open {
            origin: RecordingOperationOrigin::Independent,
            target: OpenTarget::Address(db_ref),
            placement: LoadedRecordingPlacement::ReplaceTheLoadedEntry,
            settings: None,
            known_rename_epoch: self.acknowledged_rename_epoch.get(),
        });
    }

    pub(super) fn refresh_stored_open(
        &self,
        recording: DatabaseRef,
        origin: RecordingOperationOrigin,
        placement: LoadedRecordingPlacement,
        settings: StoredHistoryLoadSettings,
    ) -> bool {
        self.req_tx.as_ref().is_some_and(|tx| {
            tx.send(Request::Read(ReadRequest::Open {
                origin,
                target: OpenTarget::Address(recording),
                placement,
                settings: Some(Box::new(settings)),
                known_rename_epoch: self.acknowledged_rename_epoch.get(),
            }))
            .is_ok()
        })
    }

    /// Shelve the tracks in the stored table rows `rows` of a recording, or
    /// unshelve them when `shelved` is false.
    pub fn set_tracks_shelved(
        &self,
        snapshot: StoredTrackSnapshot,
        rows: Vec<usize>,
        shelved: bool,
    ) {
        self.send_write(WriteRequest::SetTracksShelved {
            request: None,
            removal: Box::new(RecordingTrackRemoval::stored_rows(snapshot, rows)),
            shelved,
        });
    }

    pub(super) fn request_unshelve_tracks(
        &self,
        generation: ShelfUnshelveGeneration,
        snapshot: StoredTrackSnapshot,
        rows: Vec<StoredTrackRowIndex>,
    ) -> Result<TrackShelveRequestId, String> {
        let sender = self
            .req_tx
            .as_ref()
            .ok_or_else(|| UNAVAILABLE_DATABASE_MESSAGE.to_owned())?;
        let request = TrackShelveRequestId {
            generation,
            id: Uuid::new_v4(),
        };
        let mut raw_rows: Vec<usize> = rows.into_iter().map(StoredTrackRowIndex::index).collect();
        raw_rows.sort_unstable();
        raw_rows.dedup();
        sender
            .send(Request::Write {
                request: WriteRequest::SetTracksShelved {
                    request: Some(request),
                    removal: Box::new(RecordingTrackRemoval::stored_rows(snapshot, raw_rows)),
                    shelved: false,
                },
                admission: None,
            })
            .map_err(|_send_error| UNAVAILABLE_DATABASE_MESSAGE.to_owned())?;
        Ok(request)
    }

    #[cfg(test)]
    pub fn delete_tracks(&self, snapshot: StoredTrackSnapshot, rows: Vec<usize>) {
        self.send_write(WriteRequest::DeleteTracks(Box::new(
            RecordingTrackRemoval::stored_rows(snapshot, rows),
        )));
    }

    pub fn remove_loaded_tracks(&self, action: StoredTrackAction, removal: RecordingTrackRemoval) {
        let removal = Box::new(removal);
        let write = match action {
            StoredTrackAction::Shelve => WriteRequest::SetTracksShelved {
                request: None,
                removal,
                shelved: true,
            },
            StoredTrackAction::DeletePermanently => WriteRequest::DeleteTracks(removal),
        };
        self.send_write(write);
    }

    /// Permanently delete the shelved tracks of every recording `scope`
    /// covers.
    pub fn delete_shelved_tracks(&self, scope: DeleteShelvedTracksScope) {
        self.send_write(WriteRequest::DeleteShelvedTracks {
            request: None,
            scope,
        });
    }

    pub(super) fn request_delete_shelved_tracks(
        &self,
        generation: HistoryDeleteGeneration,
        scope: DeleteShelvedTracksScope,
    ) -> Result<DeleteShelvedTracksRequestId, String> {
        let sender = self
            .req_tx
            .as_ref()
            .ok_or_else(|| UNAVAILABLE_DATABASE_MESSAGE.to_owned())?;
        let request = DeleteShelvedTracksRequestId {
            generation,
            id: Uuid::new_v4(),
        };
        sender
            .send(Request::Write {
                request: WriteRequest::DeleteShelvedTracks {
                    request: Some(request),
                    scope,
                },
                admission: None,
            })
            .map_err(|_send_error| UNAVAILABLE_DATABASE_MESSAGE.to_owned())?;
        Ok(request)
    }

    pub fn delete_recordings(&self, refs: Vec<DatabaseRef>, reason: DeleteReason) {
        self.send_write(WriteRequest::DeleteRecordings {
            request: None,
            refs,
            reason,
        });
    }

    pub(super) fn request_delete_recordings(
        &self,
        generation: HistoryDeleteGeneration,
        refs: Vec<DatabaseRef>,
        reason: DeleteReason,
    ) -> Result<DeleteRecordingsRequestId, String> {
        let sender = self
            .req_tx
            .as_ref()
            .ok_or_else(|| UNAVAILABLE_DATABASE_MESSAGE.to_owned())?;
        let request = DeleteRecordingsRequestId {
            generation,
            id: Uuid::new_v4(),
        };
        sender
            .send(Request::Write {
                request: WriteRequest::DeleteRecordings {
                    request: Some(request),
                    refs,
                    reason,
                },
                admission: None,
            })
            .map_err(|_send_error| UNAVAILABLE_DATABASE_MESSAGE.to_owned())?;
        Ok(request)
    }

    pub(super) fn acknowledge_rename_epoch(&self, epoch: RenameEpoch) {
        if epoch > self.acknowledged_rename_epoch.get() {
            self.acknowledged_rename_epoch.set(epoch);
        }
    }

    pub fn rename_identity(&self, old: String, new: String) {
        self.send_write(WriteRequest::RenameIdentity {
            request: None,
            old,
            new,
        });
    }

    pub(super) fn request_identity_rename(
        &self,
        generation: RenameIdentityGeneration,
        IdentityRename {
            source,
            destination,
        }: IdentityRename<'_>,
    ) -> Result<RenameIdentityRequestId, String> {
        let sender = self
            .req_tx
            .as_ref()
            .ok_or_else(|| UNAVAILABLE_DATABASE_MESSAGE.to_owned())?;
        let request = RenameIdentityRequestId {
            generation,
            id: Uuid::new_v4(),
        };
        sender
            .send(Request::Write {
                request: WriteRequest::RenameIdentity {
                    request: Some(request),
                    old: source.to_owned(),
                    new: destination.to_owned(),
                },
                admission: None,
            })
            .map_err(|_send_error| UNAVAILABLE_DATABASE_MESSAGE.to_owned())?;
        Ok(request)
    }

    pub fn prune_preview(
        &self,
        generation: PruneDialogGeneration,
        mode: PruneMode,
    ) -> Option<PrunePreviewRequestId> {
        let request = PrunePreviewRequestId {
            generation,
            id: Uuid::new_v4(),
        };
        self.req_tx
            .as_ref()?
            .send(Request::Read(ReadRequest::PrunePreview { request, mode }))
            .ok()?;
        Some(request)
    }

    pub fn store_snap_runs(&self, db_ref: DatabaseRef, blob: Vec<u8>) {
        self.send_write(WriteRequest::StoreSnapRuns { db_ref, blob });
    }

    pub fn load_snap_runs(&self, db_ref: DatabaseRef) {
        self.send_read(ReadRequest::LoadSnapRuns(db_ref));
    }

    /// Read a recording's stored track table, which arrives as
    /// [`Response::StoredTrackTableLoaded`].
    pub fn load_stored_track_table(
        &self,
        generation: ShelfGeneration,
        db_ref: DatabaseRef,
    ) -> Option<ShelfTrackTableRequestId> {
        let request = ShelfTrackTableRequestId {
            generation,
            id: Uuid::new_v4(),
        };
        self.req_tx
            .as_ref()?
            .send(Request::Read(ReadRequest::LoadStoredTrackTable {
                request,
                db_ref,
            }))
            .ok()?;
        Some(request)
    }

    /// Read the UI state stored with a recording, which arrives as
    /// [`Response::RecordingUiStateLoaded`].
    pub fn load_recording_ui_state(&self, db_ref: DatabaseRef) {
        self.send_read(ReadRequest::LoadRecordingUiState(db_ref));
    }

    pub fn store_recording_ui_state(
        &self,
        observation: StoredLayoutRevision,
        ui_state: RecordingUiState,
        receipt: Option<VisibilityStoreReceipt>,
    ) {
        self.enqueue_recording_ui_state(
            observation,
            ui_state,
            receipt,
            VisibilityWriteAdmission::Normal,
        );
    }

    pub(super) fn store_reconciled_ui_state_during_shutdown(
        &self,
        observation: StoredLayoutRevision,
        ui_state: RecordingUiState,
        receipt: Option<VisibilityStoreReceipt>,
    ) {
        self.enqueue_recording_ui_state(
            observation,
            ui_state,
            receipt,
            VisibilityWriteAdmission::Shutdown,
        );
    }

    pub fn migrate_recording_ui_state(&self, recording: DatabaseRef, ui_state: RecordingUiState) {
        self.send_write(WriteRequest::StoreRecordingUiState {
            target: RecordingUiStateTarget::SettingsFile(recording),
            ui_state,
        });
    }

    pub fn load_attached_logs(&self, db_ref: DatabaseRef) {
        self.send_read(ReadRequest::LoadAttachedLogs(db_ref));
    }

    pub fn load_attached_log(&self, attachment: LogAttachmentRef, name: String) {
        self.send_read(ReadRequest::LoadAttachedLog {
            attachment,
            name,
            retry: None,
        });
    }

    pub(super) fn retry_attached_log(
        &self,
        attachment: LogAttachmentRef,
        name: String,
        attempt: LoadRetryAttempt,
    ) -> bool {
        self.req_tx.as_ref().is_some_and(|tx| {
            tx.send(Request::Read(ReadRequest::LoadAttachedLog {
                attachment,
                name,
                retry: Some(attempt),
            }))
            .is_ok()
        })
    }

    pub(super) fn retry_recording(
        &self,
        recording: DatabaseRef,
        placement: LoadedRecordingPlacement,
        attempt: LoadRetryAttempt,
    ) -> bool {
        self.req_tx.as_ref().is_some_and(|tx| {
            tx.send(Request::Read(ReadRequest::Open {
                origin: RecordingOperationOrigin::Retry(attempt),
                target: OpenTarget::Address(recording),
                placement,
                settings: None,
                known_rename_epoch: self.acknowledged_rename_epoch.get(),
            }))
            .is_ok()
        })
    }

    pub fn detach_log(&self, attachment: LogAttachmentRef, log: LoadedLogId, name: String) {
        self.send_write(WriteRequest::DetachLog {
            attachment,
            log,
            name,
        });
    }

    /// Look each of `recordings` up in the database, which comes back as a
    /// [`Response::RecordingsFromDiskScreened`].
    pub fn screen_recordings_from_disk(&self, recordings: Vec<RecordingFromDisk>) {
        self.send_read(ReadRequest::ScreenRecordingsFromDisk(recordings));
    }

    pub fn find_duplicate_attachment(&self, db_ref: DatabaseRef, log: LoadedLogId, text: Arc<str>) {
        self.send_read(ReadRequest::FindDuplicateAttachment { db_ref, log, text });
    }

    pub fn auto_prune(&self, max_bytes: u64, confirm: bool) {
        self.send_write(WriteRequest::AutoPrune { max_bytes, confirm });
    }

    /// Drain every response that has arrived since the last call.
    pub fn poll(&self) -> Vec<Response> {
        self.poll_responses().completed
    }

    pub(super) fn poll_responses(&self) -> HistoryResponses {
        let mut completed = Vec::new();
        loop {
            match self.resp_rx.try_recv() {
                Ok(response) => {
                    #[cfg(test)]
                    if matches!(response, Response::SessionRecordingRestored(_)) {
                        self.session_restore_count
                            .set(self.session_restore_count.get().saturating_sub(1));
                    }
                    completed.push(response);
                }
                Err(error) => {
                    return HistoryResponses {
                        completed,
                        disconnected: error == TryRecvError::Disconnected,
                    };
                }
            }
        }
    }

    pub(super) fn has_writable_database(&self) -> bool {
        self.available() && self.writable_registry.is_some()
    }

    pub(super) fn send_shutdown_barrier(&self, barrier: HistoryShutdownBarrier) -> bool {
        self.req_tx
            .as_ref()
            .is_some_and(|tx| tx.send(Request::ShutdownBarrier(barrier)).is_ok())
    }

    /// End the worker and wait for the request it is on to finish. A worker
    /// from [`HistoryWorker::disabled`] has no thread and returns at once.
    pub fn shutdown(mut self) {
        self.end_and_join_worker_thread();
    }

    /// Ends the worker on a thread of its own, which holds `write` until the
    /// database is closed. The caller returns as soon as that thread is
    /// spawned. A read-only session has no write to hold: it closes a
    /// database it never wrote to.
    ///
    /// Where the thread cannot be spawned the worker is left detached: its
    /// `history-db` thread ends by itself once the request sender drops, and
    /// `write` is released because nothing waits for it.
    pub fn shutdown_on_a_thread_of_its_own(mut self, write: Option<PendingWriteGuard>) {
        let req_tx = self.req_tx.take();
        let handle = self.handle.take();
        let spawned = std::thread::Builder::new()
            .name("history-db-shutdown".to_owned())
            .spawn(move || {
                drop(req_tx);
                if let Some(handle) = handle {
                    handle.join().ok();
                }
                drop(write);
            });
        if let Err(error) = spawned {
            log::error!("Failed to spawn the history shutdown thread: {error:#}");
        }
    }

    /// Dropping the request sender disconnects the worker's `recv`, ending its
    /// loop. Then join so the thread is gone before we return.
    fn end_and_join_worker_thread(&mut self) {
        self.req_tx = None;
        if let Some(handle) = self.handle.take() {
            handle.join().ok();
        }
    }

    fn enqueue_recording_ui_state(
        &self,
        observation: StoredLayoutRevision,
        ui_state: RecordingUiState,
        receipt: Option<VisibilityStoreReceipt>,
        admission: VisibilityWriteAdmission,
    ) {
        let Some(sender) = &self.req_tx else {
            if let Some(receipt) = receipt {
                receipt.settle(false);
            }
            return;
        };
        let request = WriteRequest::StoreRecordingUiState {
            target: RecordingUiStateTarget::Observed {
                layout: observation,
                admission,
                receipt: receipt.clone(),
            },
            ui_state,
        };
        let label = request.database_write_label();
        let write = self
            .writable_registry
            .as_ref()
            .ok_or(WriteRejection::ReadOnlySession)
            .and_then(|registry| match admission {
                VisibilityWriteAdmission::Normal => {
                    registry.try_begin(label, WriteKind::RecordingDatabase)
                }
                VisibilityWriteAdmission::Shutdown => registry
                    .try_begin_shutdown_write(label, WriteKind::RecordingDatabase)
                    .ok_or(WriteRejection::ReadOnlySession),
            });
        let queued = match write {
            Ok(write) => {
                if sender
                    .send(Request::Write {
                        request,
                        admission: Some(write),
                    })
                    .is_err()
                {
                    log::error!("Could not run {label:?}: the History worker stopped");
                    false
                } else {
                    true
                }
            }
            Err(rejection) => {
                log::debug!("Did not run {label:?}: {rejection}");
                false
            }
        };
        if !queued && let Some(receipt) = receipt {
            receipt.settle(false);
        }
    }

    fn submit_acknowledged_log_write(&self, request: WriteRequest) -> Result<(), String> {
        let sender = self
            .req_tx
            .as_ref()
            .ok_or_else(|| "Recording history is unavailable".to_owned())?;
        if !self.attachment_settings_write_access().allows_writing() {
            let rejection = self
                .writable_registry
                .as_ref()
                .and_then(PendingWrites::rejection)
                .unwrap_or(WriteRejection::ReadOnlySession);
            return Err(rejection.to_string());
        }
        sender
            .send(Request::Write {
                request,
                admission: None,
            })
            .map_err(|_send_error| "The recording history worker stopped".to_owned())
    }
}

impl Drop for HistoryWorker {
    fn drop(&mut self) {
        self.end_and_join_worker_thread();
    }
}

struct AppliedRename {
    epoch: RenameEpoch,
    mapping: WorkerRenameMapping,
}

enum WorkerRenameMapping {
    ExactMoves(Vec<RecordingIdentityMove>),
    IdentityFallback { source: String, destination: String },
}

impl AppliedRename {
    fn from_outcome(
        epoch: RenameEpoch,
        IdentityRename {
            source,
            destination,
        }: IdentityRename<'_>,
        outcome: &HistoryRenameOutcome,
    ) -> Option<Self> {
        let mapping = match outcome.moves() {
            Some([]) => return None,
            Some(moves) => WorkerRenameMapping::ExactMoves(moves.to_vec()),
            None if source != destination && !destination.trim().is_empty() => {
                WorkerRenameMapping::IdentityFallback {
                    source: source.to_owned(),
                    destination: destination.to_owned(),
                }
            }
            None => return None,
        };
        Some(Self { epoch, mapping })
    }

    fn apply_to_ref(&self, db_ref: &mut DatabaseRef) {
        match &self.mapping {
            WorkerRenameMapping::ExactMoves(moves) => {
                if let Some(movement) = moves.iter().find(|movement| movement.before() == db_ref) {
                    *db_ref = movement.after().clone();
                }
            }
            WorkerRenameMapping::IdentityFallback {
                source,
                destination,
            } => {
                if db_ref.identity == *source {
                    db_ref.identity.clone_from(destination);
                }
            }
        }
    }
}

struct WorkerRenameLog {
    next_epoch: RenameEpoch,
    applied: Vec<AppliedRename>,
}

impl WorkerRenameLog {
    fn new() -> Self {
        Self {
            next_epoch: RenameEpoch::default(),
            applied: Vec::new(),
        }
    }

    fn record(
        &mut self,
        rename: IdentityRename<'_>,
        outcome: &HistoryRenameOutcome,
    ) -> Option<RenameEpoch> {
        let epoch = self.next_epoch.next();
        let applied = AppliedRename::from_outcome(epoch, rename, outcome)?;
        self.next_epoch = epoch;
        self.applied.push(applied);
        Some(epoch)
    }

    fn apply_since(&self, known_epoch: RenameEpoch, db_ref: &mut DatabaseRef) {
        for rename in self
            .applied
            .iter()
            .filter(|rename| rename.epoch > known_epoch)
        {
            rename.apply_to_ref(db_ref);
        }
    }
}

fn worker_loop(
    mut db: RecordingsHandle,
    req_rx: &Receiver<Request>,
    resp_tx: &Sender<Response>,
    ctx: &Context,
    pending_writes: &PendingWrites,
    ui_state_versions: &UiStateVersionReporter,
) {
    let mut ui_connected = true;
    let mut rename_log = WorkerRenameLog::new();
    while let Ok(req) = req_rx.recv() {
        let resp = match req {
            Request::Read(req) if ui_connected => {
                handle_read_request(&db, req, ui_state_versions, &rename_log)
            }
            Request::Write { request, admission } if ui_connected || admission.is_some() => {
                run_write_request(
                    &mut db,
                    request,
                    admission,
                    pending_writes,
                    ui_state_versions,
                    &mut rename_log,
                )
            }
            Request::ShutdownBarrier(barrier) if ui_connected => Response::ShutdownBarrier(barrier),
            Request::Read(_) | Request::ShutdownBarrier(_) | Request::Write { .. } => continue,
        };
        if resp_tx.send(resp).is_ok() {
            ctx.request_repaint();
        } else {
            ui_connected = false;
        }
    }
}

fn run_write_request(
    db: &mut RecordingsHandle,
    req: WriteRequest,
    admission: Option<PendingWriteGuard>,
    pending_writes: &PendingWrites,
    ui_state_versions: &UiStateVersionReporter,
    rename_log: &mut WorkerRenameLog,
) -> Response {
    let label = req.database_write_label();
    let Some(db) = db.writer() else {
        return req.reject(WriteRejection::ReadOnlySession);
    };
    let admission = admission.map_or_else(
        || pending_writes.try_begin(label, WriteKind::RecordingDatabase),
        Ok,
    );
    match admission {
        Ok(_write) => handle_write_request(db, req, ui_state_versions, rename_log),
        Err(rejection) => req.reject(rejection),
    }
}

fn handle_read_request(
    history: &RecordingsHandle,
    req: ReadRequest,
    ui_state_versions: &UiStateVersionReporter,
    rename_log: &WorkerRenameLog,
) -> Response {
    let db = history.read();
    match req {
        ReadRequest::List(request) => Response::Listed {
            request,
            entries: db.list_recordings().map(HistoryEntries::new),
        },
        ReadRequest::Open {
            target,
            placement,
            origin,
            settings,
            known_rename_epoch,
        } => {
            let mut db_ref = target.recording().clone();
            let result = (|| {
                let access = HistoryAccess::lock();
                let checked = match target {
                    OpenTarget::Checked(read) => Some(read),
                    OpenTarget::Address(_) => None,
                };
                if checked.is_none() && !db.contains(&db_ref)? {
                    rename_log.apply_since(known_rename_epoch, &mut db_ref);
                }
                if checked.is_some() && !db.contains(&db_ref)? {
                    return Err(DbError::StoredTrackLayoutChanged);
                }
                let (stored, track_snapshot) = access.load_recording_with_snapshot(db, &db_ref)?;
                if let Some(read) = &checked {
                    if !read.selection.matches_read_metadata(stored.meta) {
                        return Err(DbError::StoredTrackLayoutChanged);
                    }
                    if matches!(stored.track_table, StoredTrackTable::Damaged) {
                        return Err(DbError::StoredTrackTableDamaged);
                    }
                }
                let ui_state = (checked.is_none() || matches!(history, RecordingsHandle::Owner(_)))
                    .then(|| {
                        self::with_ui_state_version_check(ui_state_versions, |versions| {
                            db.recording_ui_state(&db_ref, versions)
                        })
                    });
                drop(access);
                let matches_reuse_payload = checked
                    .and_then(|read| read.reuse_bytes)
                    .is_some_and(|bytes| {
                        bytes.as_ref() == stored.bytes
                            || match gt_loader::same_recorded_payload(&bytes, StoredGtdBytes(&stored.bytes)) {
                                Ok(matches) => matches,
                                Err(error) => {
                                    log::warn!("Could not compare the loaded and stored recordings: {error}");
                                    false
                                }
                            }
                    });
                Ok(OpenedRecording {
                    track_snapshot,
                    stored,
                    ui_state,
                    matches_reuse_payload,
                })
            })();
            Response::Opened {
                origin,
                db_ref,
                placement,
                settings,
                result,
            }
        }
        ReadRequest::PrunePreview { request, mode } => Response::PrunePreview {
            request,
            mode,
            result: db.prune_candidates(&mode),
        },
        ReadRequest::LoadSnapRuns(db_ref) => {
            let blob = db.snap_blob(&db_ref);
            Response::SnapRunsLoaded { db_ref, blob }
        }
        ReadRequest::LoadStoredTrackTable { request, db_ref } => {
            let access = HistoryAccess::lock();
            let tracks = access.read_track_table_summary(db, &db_ref);
            Response::StoredTrackTableLoaded {
                request,
                db_ref,
                tracks,
            }
        }
        ReadRequest::LoadRecordingUiState(db_ref) => {
            let access = HistoryAccess::lock();
            let layout = match access.read_track_snapshot(db, &db_ref) {
                Ok(observation) => observation.layout().clone(),
                Err(error) => return Response::RecordingUiStateLoaded(Err(error)),
            };
            match self::with_ui_state_version_check(ui_state_versions, |versions| {
                db.recording_ui_state(&db_ref, versions)
            }) {
                Ok(state) => Response::RecordingUiStateLoaded(Ok((layout, state))),
                Err(RecordingUiStateError::Database(error)) => {
                    Response::RecordingUiStateLoaded(Err(error))
                }
                Err(RecordingUiStateError::NewerVersion(version)) => {
                    Response::RecordingUiStateVersionUnsupported { layout, version }
                }
            }
        }
        ReadRequest::LoadAttachedLogs(db_ref) => {
            let attachments = self::read_attached_logs(db, &db_ref);
            Response::AttachedLogsLoaded {
                db_ref,
                attachments,
            }
        }
        ReadRequest::RestoreSessionRecording { file, observation } => {
            let _access = HistoryAccess::lock();
            let restoration = observation.is_current_with_membership().then(|| {
                let db_ref = observation.recording();
                Box::new(SessionRestoration {
                    file,
                    snap: db.snap_blob(db_ref),
                    attachments: self::read_attached_logs(db, db_ref),
                    observation,
                })
            });
            Response::SessionRecordingRestored(restoration)
        }
        ReadRequest::LoadAttachedLog {
            attachment,
            name,
            retry,
        } => {
            let log = db.load_attached_log(&attachment.recording, attachment.id);
            Response::AttachedLogLoaded {
                attachment,
                name,
                retry,
                log,
            }
        }
        ReadRequest::ScreenRecordingsFromDisk(recordings) => Response::RecordingsFromDiskScreened(
            recording_from_disk::screen_against_history(db, recordings),
        ),
        ReadRequest::FindDuplicateAttachment { db_ref, log, text } => {
            let existing = db
                .log_attachment_with_content(&db_ref, LogContentHash::of_log_bytes(text.as_bytes()))
                .map(|entry| {
                    entry.map(|entry| ExistingLogAttachment {
                        id: entry.id,
                        name: entry.attachment.name,
                        settings: entry.attachment.settings,
                    })
                });
            Response::DuplicateAttachmentFound {
                log,
                recording: db_ref,
                existing,
            }
        }
    }
}

fn read_attached_logs(
    db: &ReadOnlyRecordings,
    db_ref: &DatabaseRef,
) -> Result<Vec<RestoredLogAttachment>, DbError> {
    db.log_attachments(db_ref).map(|entries| {
        entries
            .into_iter()
            .map(|entry| RestoredLogAttachment {
                log: db.load_attached_log(db_ref, entry.id),
                entry,
            })
            .collect()
    })
}

fn handle_write_request(
    db: &mut Recordings,
    req: WriteRequest,
    ui_state_versions: &UiStateVersionReporter,
    rename_log: &mut WorkerRenameLog,
) -> Response {
    match req {
        WriteRequest::SetTracksShelved {
            request,
            removal,
            shelved,
        } => {
            let access = HistoryAccess::lock();
            let db_ref = removal.snapshot.recording().clone();
            let rows: Vec<StoredTrackRowIndex> = removal
                .track_rows
                .iter()
                .copied()
                .map(StoredTrackRowIndex::new)
                .collect();
            let count = rows.len();
            let result = access.read_track_snapshot(db, &db_ref).and_then(|current| {
                access.verify_track_snapshot(&removal.snapshot, &current)?;
                db.set_tracks_shelved(&db_ref, &removal.track_rows, shelved)
            });
            let op = if shelved {
                DbOp::TracksShelved {
                    count,
                    view_removal: result.is_ok().then_some(removal),
                }
            } else {
                DbOp::TracksUnshelved {
                    request,
                    db_ref,
                    rows,
                    count,
                }
            };
            Response::Mutated { op, result }
        }
        WriteRequest::DeleteTracks(removal) => {
            let mut deleted = DeletedTracks::default();
            let access = HistoryAccess::lock();
            let result = access
                .load_recording_with_snapshot(db, removal.snapshot.recording())
                .and_then(|(stored, current)| {
                    access.verify_track_snapshot(&removal.snapshot, &current)?;
                    deleted.purge_recording_tracks(
                        db,
                        &access,
                        current,
                        &stored,
                        &removal.track_rows,
                    )
                });
            let view_removal = result.is_ok().then_some(removal);
            deleted.into_response(result, None, view_removal)
        }
        WriteRequest::DeleteShelvedTracks { request, scope } => {
            let mut deleted = DeletedTracks::default();
            let result = deleted.purge_shelved_tracks(db, &scope);
            deleted.into_response(result, request, None)
        }
        WriteRequest::DeleteRecordings {
            request,
            refs,
            reason,
        } => {
            let count = refs.len();
            let result = db.delete_batch(&refs);
            Response::Mutated {
                op: DbOp::RecordingsDeleted {
                    request,
                    count,
                    reason,
                },
                result,
            }
        }
        WriteRequest::RenameIdentity { request, old, new } => {
            let access = HistoryAccess::lock();
            let rename = IdentityRename {
                source: &old,
                destination: &new,
            };
            let (outcome, rename_epoch, result) = match access.rename_identity(db, rename) {
                Ok(outcome) => {
                    let rename_epoch = rename_log.record(rename, &outcome);
                    (Some(outcome), rename_epoch, Ok(()))
                }
                Err(error) => (None, None, Err(error)),
            };
            Response::Mutated {
                op: DbOp::IdentityRenamed {
                    request,
                    old,
                    new,
                    rename_epoch,
                    outcome,
                },
                result,
            }
        }
        WriteRequest::AutoPrune { max_bytes, confirm } => {
            Response::AutoPruned(auto_prune::run(db, max_bytes, confirm))
        }
        WriteRequest::StoreSnapRuns { db_ref, blob } => {
            Response::SnapRunsStored(db.set_snap_blob(&db_ref, &blob))
        }
        WriteRequest::StoreRecordingUiState { target, ui_state } => {
            target.store(db, &ui_state, ui_state_versions)
        }
        WriteRequest::SaveLog(save) => {
            let result = RecordingLogSave {
                recording: save.recording(),
                log: LogToAttach {
                    name: save.name(),
                    text: save.text(),
                    settings: save.settings().clone(),
                },
            }
            .store_or_reuse(db)
            .map(|entry| LogSaveReceipt { entry })
            .map_err(|error| error.to_string());
            Response::LogSaved(save.complete(result))
        }
        WriteRequest::StoreAttachedLogSettings(write) => {
            let result = db
                .set_attached_log_settings(
                    &write.attachment().recording,
                    write.attachment().id,
                    write.settings().clone(),
                )
                .map_err(|error| error.to_string());
            Response::AttachedLogSettingsStored(write.complete(result))
        }
        WriteRequest::DetachLog {
            attachment,
            log,
            name,
        } => {
            let result = db.detach_log(&attachment.recording, attachment.id);
            Response::LogDetached {
                attachment,
                log,
                name,
                result,
            }
        }
    }
}

struct RecordingLogSave<'a> {
    recording: &'a DatabaseRef,
    log: LogToAttach<'a>,
}

impl RecordingLogSave<'_> {
    fn store_or_reuse(self, db: &mut Recordings) -> Result<LogAttachmentEntry, LogAttachmentError> {
        match db.log_attachment_with_content(
            self.recording,
            LogContentHash::of_log_bytes(self.log.text.as_bytes()),
        )? {
            Some(entry) => Ok(entry),
            None => db.attach_log(self.recording, &self.log),
        }
    }
}

#[derive(Default)]
struct DeletedTracks {
    count: usize,
    snapshot_updates: Vec<StoredTrackSnapshotUpdate>,
}

impl DeletedTracks {
    fn into_response(
        self,
        result: Result<(), DbError>,
        shelved_delete_request: Option<DeleteShelvedTracksRequestId>,
        view_removal: Option<Box<RecordingTrackRemoval>>,
    ) -> Response {
        Response::Mutated {
            op: DbOp::TracksDeleted {
                shelved_delete_request,
                count: self.count,
                view_removal,
                snapshot_updates: self.snapshot_updates,
            },
            result,
        }
    }

    fn purge_shelved_tracks(
        &mut self,
        db: &mut Recordings,
        scope: &DeleteShelvedTracksScope,
    ) -> Result<(), DbError> {
        if let DeleteShelvedTracksScope::OneRecording(recording) = scope {
            return self.purge_shelved_tracks_of_recording(db, recording);
        }
        for entry in db.list_recordings()? {
            if entry.shelved_tracks > 0 {
                self.purge_shelved_tracks_of_recording(db, &entry.db_ref)?;
            }
        }
        Ok(())
    }

    fn purge_shelved_tracks_of_recording(
        &mut self,
        db: &mut Recordings,
        recording: &DatabaseRef,
    ) -> Result<(), DbError> {
        let access = HistoryAccess::lock();
        let (stored, snapshot) = access.load_recording_with_snapshot(db, recording)?;
        let shelved_rows: Vec<usize> = stored
            .track_rows()
            .iter()
            .enumerate()
            .filter(|(_, track)| track.state == TrackState::Shelved)
            .map(|(row, _)| row)
            .collect();
        self.purge_recording_tracks(db, &access, snapshot, &stored, &shelved_rows)
    }

    fn purge_recording_tracks(
        &mut self,
        db: &mut Recordings,
        access: &HistoryAccess,
        before: StoredTrackSnapshot,
        stored: &StoredRecording,
        rows: &[usize],
    ) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        self.snapshot_updates
            .extend(purge_tracks_with_stored(db, access, before, stored, rows)?);
        self.count += rows.len();
        Ok(())
    }
}

/// Re-encode `db_ref` with the nav points of the tracks in the stored table rows
/// `drop_rows` removed, and store the new bytes under the same reference.
///
/// A row keeps its place for the life of the recording. A dropped row becomes
/// a [`TrackState::Deleted`] tombstone, and the rows after it stay where they
/// are. The surviving rows range-shift onto the compacted nav point sequence,
/// and each tombstone takes the empty range at the offset where its nav points
/// began.
/// When no row survives, the whole recording is deleted instead (an empty
/// re-encode would fail).
///
/// Returns [`DbError::TrackIndexOutOfRange`] or [`DbError::TrackAlreadyDeleted`]
/// and leaves the recording as it is when `drop_rows` holds a row past the end
/// of the table or a row that already holds a tombstone.
///
/// The replacement drops the stored snap run because the nav point indices change.
fn purge_tracks_with_stored(
    db: &mut Recordings,
    access: &HistoryAccess,
    before: StoredTrackSnapshot,
    stored: &StoredRecording,
    drop_rows: &[usize],
) -> Result<Option<StoredTrackSnapshotUpdate>, DbError> {
    // One unusable row rejects the whole request. The caller numbered the
    // tracks against another table, and the rows that do hold a track may hold
    // tracks other than the ones that the user chose.
    for &row in drop_rows {
        match stored.track_rows().get(row) {
            None => {
                return Err(DbError::TrackIndexOutOfRange {
                    index: row,
                    stored_track_count: stored.track_rows().len(),
                });
            }
            Some(track) if track.state == TrackState::Deleted => {
                return Err(DbError::TrackAlreadyDeleted { index: row });
            }
            Some(_) => {}
        }
    }

    let drop: HashSet<usize> = drop_rows.iter().copied().collect();

    let a_track_survives = stored
        .track_rows()
        .iter()
        .enumerate()
        .any(|(row, t)| !drop.contains(&row) && t.state != TrackState::Deleted);
    if !a_track_survives {
        db.delete_batch(std::slice::from_ref(before.recording()))?;
        return Ok(None);
    }

    let drop_ranges: Vec<Range<usize>> = stored
        .track_rows()
        .iter()
        .enumerate()
        .filter(|(row, _)| drop.contains(row))
        .map(|(_, t)| {
            let start = usize::try_from(t.start).unwrap_or(usize::MAX);
            let end = usize::try_from(t.end).unwrap_or(usize::MAX);
            start..end
        })
        .collect();
    if drop_ranges.is_empty() {
        return Ok(None);
    }

    let mode = GtdLoadMode::for_stored_recording(stored);
    let new_bytes =
        gt_loader::reencode_dropping_ranges(&stored.bytes, &drop_ranges, mode.time_repair_config())
            .map_err(|e| DbError::Backend(e.to_string()))?;

    // Range-shift the table onto the compacted nav points. A surviving row
    // keeps its length and starts where the previous row ended, and a tombstone
    // takes the empty range there.
    let mut cursor = 0;
    let mut new_tracks = Vec::with_capacity(stored.track_rows().len());
    for (row, t) in stored.track_rows().iter().enumerate() {
        let deleted = drop.contains(&row) || t.state == TrackState::Deleted;
        let len = if deleted {
            0
        } else {
            t.end.saturating_sub(t.start)
        };
        new_tracks.push(TrackRange {
            start: cursor,
            end: cursor + len,
            state: if deleted {
                TrackState::Deleted
            } else {
                t.state
            },
        });
        cursor += len;
    }

    let settings = stored
        .segmentation
        .unwrap_or_else(|| loader::stored_segmentation_from_config(&SegmentationConfig::default()));
    let meta = gt_store::extract_meta(&new_bytes)?;

    access.replace_recording_after_track_purge(db, before, &meta, &new_tracks, settings, &new_bytes)
}

pub(super) const UNAVAILABLE_DATABASE_MESSAGE: &str = "History database is unavailable";

#[cfg(test)]
mod tests {
    use std::sync::mpsc::TryRecvError;

    use geotrace_sdk::{DebugTimeRepair, NavFile, NavFileOpenMode, SignedDuration};
    use gt_loaded_files::{FileHistory, LoadedFiles};
    use gt_log_view::{AttachmentSettingsState, AttachmentSettingsStatus, LoadedLog, LoadedLogs};
    use gt_pending_writes::WriteAccess;
    use gt_store::{StoredYearResolution, TrackRange};
    use gt_test_utils::pending_writes;
    use gt_types::AssociationWindow;
    use jiff::Timestamp;
    use rstest::rstest;

    use crate::app::test_util::recordings;

    use super::*;

    mod log_saves;

    #[derive(Clone, Copy)]
    enum TrackWrite {
        Delete,
        Shelve,
        Unshelve,
    }

    #[rstest]
    #[case::shelve(TrackWrite::Shelve)]
    #[case::unshelve(TrackWrite::Unshelve)]
    #[case::delete(TrackWrite::Delete)]
    fn a_queued_track_write_rejects_a_new_layout_for_the_same_recording(#[case] write: TrackWrite) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let worker = recordings::worker_on(&path);
        let recording = recordings::only_recording(&worker).db_ref;
        assert!(
            worker
                .load_stored_track_table(ShelfGeneration::default(), recording.clone())
                .is_some()
        );
        let Response::StoredTrackTableLoaded { tracks, .. } = recordings::next_response(&worker)
        else {
            panic!("expected a stored track table");
        };
        let previous = tracks.expect("original track table").snapshot().clone();

        let mut db = Recordings::open_or_create(&path).expect("open database");
        let mut replacement = previous.rows().to_vec();
        replacement[0].end += 1;
        replacement[1].start += 1;
        replacement[1].state = TrackState::Shelved;
        db.set_tracks(&recording, &replacement, recordings::segmentation())
            .expect("change the track layout");

        match write {
            TrackWrite::Delete => worker.delete_tracks(previous, vec![0, 1]),
            TrackWrite::Shelve => worker.set_tracks_shelved(previous, vec![0, 1], true),
            TrackWrite::Unshelve => worker.set_tracks_shelved(previous, vec![0, 1], false),
        }
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected mutation outcome");
        };
        assert!(matches!(result, Err(DbError::StoredTrackLayoutChanged)));
        assert_eq!(
            db.stored_track_table(&recording).expect("read stored rows"),
            replacement
        );
    }

    #[test]
    fn worker_round_trips_every_operation() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");

        recordings::seed_two_track_recording(&path);

        let worker = recordings::worker_on(&path);
        assert!(worker.available());
        assert_eq!(worker.path(), Some(path.as_path()));

        // List
        let entries = recordings::listed_recordings(&worker);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].total_tracks, 2);
        let db_ref = entries[0].db_ref.clone();

        // Open returns the stored recording (bytes + tracks).
        worker.open(db_ref.clone());
        let Response::Opened { result, .. } = recordings::next_response(&worker) else {
            panic!("expected an Opened response");
        };
        let stored = result.expect("open ok").stored;
        assert!(!stored.bytes.is_empty());
        assert_eq!(stored.track_rows().len(), 2);

        // Shelve one track.
        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &db_ref),
            vec![0],
            true,
        );
        let Response::Mutated {
            op: DbOp::TracksShelved { count, .. },
            result,
        } = recordings::next_response(&worker)
        else {
            panic!("expected a TracksShelved mutation");
        };
        assert_eq!(count, 1);
        result.expect("the shelve runs");

        // Prune preview reports candidates without deleting.
        let generation = PruneDialogGeneration::default().next();
        let expected_mode = PruneMode::ByCount { keep: 0 };
        let expected_request = worker
            .prune_preview(generation, expected_mode)
            .expect("prune preview request queued");
        assert_eq!(expected_request.generation(), generation);
        let Response::PrunePreview {
            request,
            mode,
            result: Ok(candidates),
        } = recordings::next_response(&worker)
        else {
            panic!("expected a PrunePreview response");
        };
        assert_eq!(request, expected_request);
        assert_eq!(mode, expected_mode);
        assert_eq!(candidates.len(), 1);

        // Auto-prune with an enormous budget leaves everything in place.
        worker.auto_prune(u64::MAX, false);
        let Response::AutoPruned(Ok(AutoPruneOutcome::NotNeeded)) =
            recordings::next_response(&worker)
        else {
            panic!("expected AutoPruned(NotNeeded)");
        };

        // Delete the recording.
        worker.delete_recordings(vec![db_ref], DeleteReason::Manual);
        let Response::Mutated {
            op: DbOp::RecordingsDeleted { count, .. },
            result,
        } = recordings::next_response(&worker)
        else {
            panic!("expected a RecordingsDeleted mutation");
        };
        assert_eq!(count, 1);
        result.expect("delete ok");

        let entries = recordings::listed_recordings(&worker);
        assert!(entries.is_empty(), "recording should be gone after delete");
    }

    #[test]
    fn worker_reports_the_completed_recording_move_and_track_layout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let worker = recordings::worker_on(&path);
        let db_ref = recordings::only_recording(&worker).db_ref;
        let predecessor = recordings::worker_track_snapshot(&worker, &db_ref);
        worker.rename_identity(db_ref.identity.clone(), "renamed".to_owned());
        let Response::Mutated {
            op:
                DbOp::IdentityRenamed {
                    outcome: Some(outcome),
                    ..
                },
            result: Ok(()),
        } = recordings::next_response(&worker)
        else {
            panic!("expected a completed rename");
        };
        let [moved] = outcome.moves().unwrap() else {
            panic!("expected one moved recording");
        };
        assert_eq!(moved.before(), &db_ref);
        assert_eq!(moved.after().identity, "renamed");
        assert_eq!(moved.after().group_name, db_ref.group_name);
        let [update] = outcome.snapshot_updates() else {
            panic!("expected one verified track layout update");
        };
        assert!(update.before().same_observation(&predecessor));
        assert!(update.after().is_current_with_membership());
        assert_eq!(update.after().recording(), moved.after());
        assert_eq!(update.after().rows(), predecessor.rows());
        assert_eq!(recordings::only_recording(&worker).db_ref, *moved.after());
    }

    #[test]
    fn worker_permanently_deletes_shelved_tracks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");

        recordings::seed_two_track_recording(&path);

        let worker = recordings::worker_on(&path);

        // Shelve the first track, then permanently delete every shelved track.
        let db_ref = recordings::only_recording(&worker).db_ref;
        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &db_ref),
            vec![0],
            true,
        );
        recordings::next_response(&worker);

        worker.delete_shelved_tracks(DeleteShelvedTracksScope::EveryRecording);
        let Response::Mutated {
            op: DbOp::TracksDeleted { count, .. },
            result,
        } = recordings::next_response(&worker)
        else {
            panic!("expected TracksDeleted");
        };
        assert_eq!(count, 1, "one shelved track removed");
        result.expect("delete ok");

        // The recording now has a single ten-point track, every one of them live.
        let entries = recordings::listed_recordings(&worker);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].total_tracks, 1);
        assert_eq!(entries[0].shelved_tracks, 0);
        assert_eq!(entries[0].meta.nav_point_count, 10);

        let new_ref = entries[0].db_ref.clone();
        worker.open(new_ref);
        let Response::Opened { result, .. } = recordings::next_response(&worker) else {
            panic!("expected Opened");
        };
        let stored = result.expect("open ok").stored;
        assert_eq!(
            stored.track_rows(),
            vec![
                TrackRange {
                    start: 0,
                    end: 0,
                    state: TrackState::Deleted,
                },
                TrackRange {
                    start: 0,
                    end: 10,
                    state: TrackState::Live,
                }
            ],
            "the deleted track leaves a tombstone, and the track that stays keeps its row"
        );
    }

    /// Store two recordings of two ten-point tracks each and shelve the first
    /// track of each. Returns their references in listing order.
    fn seed_two_recordings_with_a_shelved_track(
        worker: &HistoryWorker,
        path: &Path,
    ) -> (DatabaseRef, DatabaseRef) {
        for start_secs in [1_748_000_000, 1_749_000_000] {
            recordings::store_recording(
                path,
                &recordings::bytes_starting_at(start_secs, recordings::SAMPLE_POINT_COUNT as usize),
                &[
                    TrackRange {
                        start: 0,
                        end: 10,
                        state: TrackState::Live,
                    },
                    TrackRange {
                        start: 10,
                        end: 20,
                        state: TrackState::Live,
                    },
                ],
            );
        }
        for entry in recordings::listed_recordings(worker) {
            worker.set_tracks_shelved(
                recordings::worker_track_snapshot(worker, &entry.db_ref),
                vec![0],
                true,
            );
            let Response::Mutated { result, .. } = recordings::next_response(worker) else {
                panic!("expected a mutation response");
            };
            result.expect("the shelve runs");
        }
        let shelved = shelved_tracks_per_recording(worker);
        let [(first, _), (second, _)] = shelved.as_slice() else {
            panic!("expected two recordings, each with a shelved track");
        };
        (first.clone(), second.clone())
    }

    /// The recordings the worker's database holds, keyed by reference, with
    /// how many of each one's tracks are shelved.
    fn shelved_tracks_per_recording(worker: &HistoryWorker) -> Vec<(DatabaseRef, usize)> {
        recordings::listed_recordings(worker)
            .into_iter()
            .map(|entry| (entry.db_ref, entry.shelved_tracks))
            .collect()
    }

    #[test]
    fn deleting_one_recordings_shelved_tracks_leaves_the_other_recordings_alone() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        let worker = recordings::worker_on(&path);
        let (first, second) = seed_two_recordings_with_a_shelved_track(&worker, &path);

        worker.delete_shelved_tracks(DeleteShelvedTracksScope::OneRecording(first.clone()));
        let Response::Mutated {
            op: DbOp::TracksDeleted { count, .. },
            result,
        } = recordings::next_response(&worker)
        else {
            panic!("expected a TracksDeleted mutation");
        };
        result.expect("the delete runs");
        assert_eq!(count, 1);

        assert_eq!(
            shelved_tracks_per_recording(&worker),
            vec![(first, 0), (second, 1)]
        );
        worker.shutdown();
    }

    /// A recording whose every track is shelved is deleted from history with
    /// them, because an empty re-encode would fail.
    #[rstest]
    #[case::one_recording(false)]
    #[case::every_recording(true)]
    fn deleting_shelved_tracks_removes_recordings_with_no_live_track(#[case] bulk: bool) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        let worker = recordings::worker_on(&path);
        let (first, second) = seed_two_recordings_with_a_shelved_track(&worker, &path);
        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &first),
            vec![1],
            true,
        );
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the second shelve runs");

        let hidden = RecordingUiState::with_hidden_track_numbers([2]);
        let snapshot = recordings::worker_track_snapshot(&worker, &second);
        worker.store_recording_ui_state(snapshot.layout().clone(), hidden.clone(), None);
        assert!(matches!(
            recordings::next_response(&worker),
            Response::RecordingUiStateStored(Ok(()))
        ));

        let scope = if bulk {
            DeleteShelvedTracksScope::EveryRecording
        } else {
            DeleteShelvedTracksScope::OneRecording(first)
        };
        worker.delete_shelved_tracks(scope);
        let Response::Mutated {
            op: DbOp::TracksDeleted { count, .. },
            result,
        } = recordings::next_response(&worker)
        else {
            panic!("expected a TracksDeleted mutation");
        };
        result.expect("the delete runs");
        assert_eq!(count, if bulk { 3 } else { 2 });
        assert_eq!(
            shelved_tracks_per_recording(&worker),
            vec![(second.clone(), usize::from(!bulk))]
        );
        let db = ReadOnlyRecordings::open_existing_read_only(&path).unwrap();
        assert_eq!(
            db.recording_ui_state(&second, &UiStateVersionReporter::default())
                .unwrap(),
            hidden
        );
        worker.shutdown();
    }

    #[rstest]
    #[case::ordinary(None)]
    #[case::debug_time_repair(Some(SignedDuration::from_secs(150)))]
    fn purging_a_middle_track_keeps_the_fixes_of_each_surviving_row(
        #[case] debug_time_repair_threshold: Option<SignedDuration>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.h5");
        let recording = recordings::store_recording_with_shelved_middle_track(
            &path,
            debug_time_repair_threshold,
        );
        let worker = recordings::worker_on(&path);
        let db = ReadOnlyRecordings::open_existing_read_only(&path).unwrap();
        let (original, _) = HistoryAccess::lock()
            .load_recording_with_snapshot(&db, &recording)
            .unwrap();
        let repair =
            debug_time_repair_threshold.map(|threshold| DebugTimeRepair::new(threshold).unwrap());
        let mode = repair.map_or(NavFileOpenMode::Regular, NavFileOpenMode::DebugTimeRepair);
        let original_file = NavFile::read_with_mode(original.bytes.as_slice(), mode).unwrap();

        worker.delete_shelved_tracks(DeleteShelvedTracksScope::OneRecording(recording.clone()));
        let Response::Mutated {
            op: DbOp::TracksDeleted { count: 1, .. },
            result,
        } = recordings::next_response(&worker)
        else {
            panic!("expected the purge of one track");
        };
        result.unwrap();

        let (compacted, snapshot) = HistoryAccess::lock()
            .load_recording_with_snapshot(&db, &recording)
            .unwrap();
        let compacted_file = NavFile::read(compacted.bytes.as_slice()).unwrap();
        assert_eq!(compacted_file.debug_time_repair_tag(), repair);
        let rows = snapshot.rows();
        assert_eq!(rows[1].state, TrackState::Deleted);
        assert_eq!((rows[1].start, rows[1].end), (5, 5));
        for index in [0, 2] {
            let before = original.track_rows()[index];
            let after = rows[index];
            assert_eq!(after.state, TrackState::Live);
            assert_eq!(
                compacted_file.nav_points()[after.start as usize..after.end as usize],
                original_file.nav_points()[before.start as usize..before.end as usize],
            );
        }
        worker.shutdown();
    }

    #[test]
    fn deleting_a_track_index_the_stored_table_does_not_have_reports_the_tracks_it_removed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let worker = recordings::worker_on(&path);

        let recording = recordings::only_recording(&worker);
        let tracks_before = recording.total_tracks;
        worker.delete_tracks(
            recordings::worker_track_snapshot(&worker, &recording.db_ref),
            vec![2],
        );
        let Response::Mutated { op, result } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        // A failed mutation counts as zero here: only a successful one raises
        // a toast with a count.
        let reported = match (op, result) {
            (DbOp::TracksDeleted { count, .. }, Ok(())) => count,
            _ => 0,
        };

        let tracks_lost = tracks_before - recordings::only_recording(&worker).total_tracks;
        assert_eq!(
            reported, tracks_lost,
            "the delete reports the number of tracks it removed"
        );
        worker.shutdown();
    }

    /// One index of the request is in range and one is past the end, which is
    /// what a delete of two tracks looks like once the stored table is shorter
    /// than the session's numbering.
    #[test]
    fn deleting_a_track_index_the_stored_table_does_not_have_removes_no_track_at_all() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let worker = recordings::worker_on(&path);

        worker.delete_tracks(
            recordings::worker_track_snapshot(&worker, &recordings::only_recording(&worker).db_ref),
            vec![0, 2],
        );
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        let Err(DbError::TrackIndexOutOfRange {
            index,
            stored_track_count,
        }) = result
        else {
            panic!("expected the delete to name the index the table does not have");
        };
        assert_eq!((index, stored_track_count), (2, 2));

        let recording = recordings::only_recording(&worker);
        assert_eq!(recording.total_tracks, 2);
        assert_eq!(recording.meta.nav_point_count, 20);
        worker.shutdown();
    }

    #[test]
    fn shelving_a_track_after_a_delete_re_encoded_the_recording_stores_the_shelve() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let worker = recordings::worker_on(&path);

        let session_ref = recordings::only_recording(&worker).db_ref;
        worker.delete_tracks(
            recordings::worker_track_snapshot(&worker, &session_ref),
            vec![0],
        );
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the delete runs");

        // The track that the session still holds sits in stored row 1, where
        // the delete left it.
        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &session_ref),
            vec![1],
            true,
        );
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the shelve runs");

        assert_eq!(
            recordings::only_recording(&worker).shelved_tracks,
            1,
            "the track the session shelved is shelved in history"
        );
        worker.shutdown();
    }

    /// The History window's "Delete shelved data" sweeps every recording,
    /// including the one this session has open.
    #[test]
    fn shelving_a_track_after_the_shelved_data_sweep_re_encoded_the_recording_stores_the_shelve() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let worker = recordings::worker_on(&path);

        let session_ref = recordings::only_recording(&worker).db_ref;
        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &session_ref),
            vec![0],
            true,
        );
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the first shelve runs");

        worker.delete_shelved_tracks(DeleteShelvedTracksScope::EveryRecording);
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the sweep runs");

        // The track that the session still holds sits in stored row 1, where
        // the sweep left it.
        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &session_ref),
            vec![1],
            true,
        );
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the second shelve runs");

        assert_eq!(
            recordings::only_recording(&worker).shelved_tracks,
            1,
            "the track the session shelved is shelved in history"
        );
        worker.shutdown();
    }

    #[test]
    fn deleting_a_stored_row_that_holds_a_tombstone_removes_no_track_at_all() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let worker = recordings::worker_on(&path);

        let db_ref = recordings::only_recording(&worker).db_ref;
        worker.delete_tracks(recordings::worker_track_snapshot(&worker, &db_ref), vec![0]);
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the first delete runs");

        worker.delete_tracks(recordings::worker_track_snapshot(&worker, &db_ref), vec![0]);
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        let Err(DbError::TrackAlreadyDeleted { index }) = result else {
            panic!("expected the delete to report the row that holds a tombstone");
        };
        assert_eq!(index, 0);

        let recording = recordings::only_recording(&worker);
        assert_eq!(recording.total_tracks, 1);
        assert_eq!(recording.meta.nav_point_count, 10);
        worker.shutdown();
    }

    /// The sweep addresses the stored rows too. A tombstone that an earlier
    /// delete left keeps its row, and the sweep reads the rows around it.
    #[test]
    fn the_shelved_data_sweep_of_a_recording_with_a_tombstone_deletes_the_shelved_track() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::store_recording(
            &path,
            &recordings::sample_bytes(),
            &[
                TrackRange {
                    start: 0,
                    end: 7,
                    state: TrackState::Live,
                },
                TrackRange {
                    start: 7,
                    end: 14,
                    state: TrackState::Live,
                },
                TrackRange {
                    start: 14,
                    end: 20,
                    state: TrackState::Live,
                },
            ],
        );
        let worker = recordings::worker_on(&path);

        let db_ref = recordings::only_recording(&worker).db_ref;
        worker.delete_tracks(recordings::worker_track_snapshot(&worker, &db_ref), vec![0]);
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the delete runs");

        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &db_ref),
            vec![1],
            true,
        );
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the shelve runs");

        worker.delete_shelved_tracks(DeleteShelvedTracksScope::EveryRecording);
        let Response::Mutated {
            op: DbOp::TracksDeleted { count, .. },
            result,
        } = recordings::next_response(&worker)
        else {
            panic!("expected a TracksDeleted mutation");
        };
        result.expect("the sweep runs");
        assert_eq!(count, 1);

        assert_eq!(
            recordings::only_recording(&worker).meta.nav_point_count,
            6,
            "the recording keeps the six points of its last track"
        );
        worker.open(db_ref);
        let Response::Opened { result, .. } = recordings::next_response(&worker) else {
            panic!("expected an Opened response");
        };
        assert_eq!(
            result.expect("the recording opens").stored.track_rows(),
            vec![
                TrackRange {
                    start: 0,
                    end: 0,
                    state: TrackState::Deleted,
                },
                TrackRange {
                    start: 0,
                    end: 0,
                    state: TrackState::Deleted,
                },
                TrackRange {
                    start: 0,
                    end: 6,
                    state: TrackState::Live,
                }
            ]
        );
        worker.shutdown();
    }

    /// The logs the user stored with a recording belong to the recording, not
    /// to one of its tracks.
    #[test]
    fn deleting_one_track_of_a_recording_keeps_the_logs_attached_to_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let worker = recordings::worker_on(&path);

        let db_ref = recordings::only_recording(&worker).db_ref;
        let mut files = LoadedFiles::new();
        files.push(
            gt_test_utils::loaded_file_with_tracks(Vec::new()),
            FileHistory::recording(
                db_ref.identity.clone(),
                Default::default(),
                Some(db_ref.clone()),
            ),
        );
        let target = files.view().entries().next().unwrap().id();
        let parsed =
            gt_logfile::parse_log("2026-01-01 00:00:00 one line".into(), Timestamp::UNIX_EPOCH)
                .unwrap();
        let mut logs = LoadedLogs::default();
        let id = logs
            .push(LoadedLog::new(
                Some("field-notes.log".to_owned()),
                parsed,
                AssociationWindow::try_from_seconds(60).unwrap(),
            ))
            .id();
        let request = logs
            .prepare_save(id, target, &files.view(), WriteAccess::Owner)
            .unwrap();
        assert!(worker.save_log(request).is_none());
        let Response::LogSaved(completion) = recordings::next_response(&worker) else {
            panic!("log save completion");
        };
        completion.result().unwrap();

        worker.delete_tracks(recordings::worker_track_snapshot(&worker, &db_ref), vec![0]);
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the delete runs");

        worker.load_attached_logs(recordings::only_recording(&worker).db_ref);
        let Response::AttachedLogsLoaded { attachments, .. } = recordings::next_response(&worker)
        else {
            panic!("expected an AttachedLogsLoaded response");
        };
        assert_eq!(
            attachments.expect("the attachments are read").len(),
            1,
            "the log stored with the recording survives the delete of one of its tracks"
        );
        worker.shutdown();
    }

    /// The duplicate check matches the re-encoded recording against the second
    /// stored one: both hold the same ten points.
    #[test]
    fn deleting_a_track_keeps_the_recording_when_a_stored_one_matches_what_is_left() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        recordings::store_recording(
            &path,
            &recordings::bytes_starting_at(1_748_000_010, 10),
            &[TrackRange {
                start: 0,
                end: 10,
                state: TrackState::Live,
            }],
        );

        let worker = recordings::worker_on(&path);
        let db_ref = recordings::listed_recordings(&worker)
            .iter()
            .find(|entry| entry.total_tracks == 2)
            .map(|entry| entry.db_ref.clone())
            .expect("the two-track recording is listed");

        worker.delete_tracks(recordings::worker_track_snapshot(&worker, &db_ref), vec![0]);
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };
        result.expect("the delete runs");

        assert_eq!(
            recordings::listed_recordings(&worker).len(),
            2,
            "the recording the delete re-encoded is still stored"
        );
        worker.shutdown();
    }

    #[test]
    fn disabled_worker_is_inert() {
        let worker = HistoryWorker::disabled();
        assert!(!worker.available());
        assert!(worker.path().is_none());
        assert!(worker.list(ListGeneration::default()).is_none());
        assert!(
            worker
                .load_stored_track_table(
                    ShelfGeneration::default(),
                    DatabaseRef {
                        identity: "auto:ride.gtd".to_owned(),
                        group_name: "2025-01-01".to_owned(),
                    }
                )
                .is_none()
        );
        assert!(worker.poll().is_empty());
        worker.shutdown();
    }

    #[test]
    fn a_mutation_registers_and_releases_its_write_guard() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let pending_writes = PendingWrites::default();
        let db = Recordings::open_or_create(&path).expect("reopen");
        let worker = HistoryWorker::spawn(
            RecordingsHandle::Owner(db),
            Context::default(),
            pending_writes.clone(),
        );
        let db_ref = recordings::only_recording(&worker).db_ref;

        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &db_ref),
            vec![0],
            true,
        );
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected a mutation response");
        };

        result.expect("the shelve runs");
        assert_eq!(
            pending_writes.snapshot().recently_finished,
            vec!["Shelving tracks in recording history"],
            "the listing before it registered nothing, the shelve registered while it ran"
        );
        assert!(pending_writes.is_idle());
        worker.shutdown();
    }

    #[rstest]
    #[case::shutting_down(pending_writes::shutting_down_registry(), WriteRejection::ShuttingDown)]
    #[case::read_only_session(
        PendingWrites::new(WriteAccess::ReadOnly),
        WriteRejection::ReadOnlySession
    )]
    fn a_rejected_mutation_returns_its_reason_and_leaves_the_database_alone(
        #[case] pending_writes: PendingWrites,
        #[case] expected: WriteRejection,
    ) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let db = Recordings::open_or_create(&path).expect("reopen");
        let worker = HistoryWorker::spawn(
            RecordingsHandle::Owner(db),
            Context::default(),
            pending_writes.clone(),
        );
        let db_ref = recordings::only_recording(&worker).db_ref;

        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &db_ref),
            vec![0],
            true,
        );

        let Response::WriteRejected { label, rejection } = recordings::next_response(&worker)
        else {
            panic!("expected the write to be rejected");
        };
        assert_eq!(rejection, expected);
        assert_eq!(label, "Shelving tracks in recording history");
        assert!(pending_writes.is_idle());

        // Reads still return, and report a database the rejected write left alone.
        let entries = recordings::listed_recordings(&worker);
        assert_eq!(entries.first().map(|entry| entry.shelved_tracks), Some(0));
        worker.shutdown();
    }

    /// The write registry allows this session's writes, and the read-only
    /// handle still has no [`RecordingsHandle::writer`] to run one on.
    #[test]
    fn a_write_on_a_read_only_handle_is_rejected_where_the_registry_allows_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let pending_writes = PendingWrites::default();
        let db = ReadOnlyRecordings::open_existing_read_only(&path).expect("open read-only");
        let worker = HistoryWorker::spawn(
            RecordingsHandle::ReadOnly(db),
            Context::default(),
            pending_writes.clone(),
        );
        let db_ref = recordings::only_recording(&worker).db_ref;

        worker.set_tracks_shelved(
            recordings::worker_track_snapshot(&worker, &db_ref),
            vec![0],
            true,
        );

        let Response::WriteRejected { label, rejection } = recordings::next_response(&worker)
        else {
            panic!("expected the write to be rejected");
        };
        assert_eq!(rejection, WriteRejection::ReadOnlySession);
        assert_eq!(label, "Shelving tracks in recording history");
        assert_eq!(
            pending_writes.snapshot().recently_finished,
            Vec::<String>::new(),
            "the rejected write registered with the write registry"
        );

        // Reads still return, and report a database the rejected write left alone.
        let entries = recordings::listed_recordings(&worker);
        assert_eq!(entries.first().map(|entry| entry.shelved_tracks), Some(0));
        worker.shutdown();
    }

    #[rstest]
    #[case::read_only_handle(SettingsWriteFailure::ReadOnlyHandle)]
    #[case::registry_downgrade(SettingsWriteFailure::RegistryDowngrade)]
    #[case::missing_recording(SettingsWriteFailure::MissingRecording)]
    fn settings_completions_match_the_submitted_revision_after_worker_failure(
        #[case] failure: SettingsWriteFailure,
    ) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        recordings::seed_two_track_recording(&path);
        let mut db = if matches!(failure, SettingsWriteFailure::ReadOnlyHandle) {
            RecordingsHandle::ReadOnly(
                ReadOnlyRecordings::open_existing_read_only(&path).expect("read-only database"),
            )
        } else {
            RecordingsHandle::Owner(Recordings::open_or_create(&path).expect("database"))
        };
        let before = std::fs::read(&path).expect("database");
        let registry = PendingWrites::default();
        let mut state = settings_state();
        let write = state.prepare_write(WriteAccess::Owner).expect("write");
        if matches!(failure, SettingsWriteFailure::RegistryDowngrade) {
            registry.become_read_only_for_the_rest_of_the_run();
        }
        let mut rename_log = WorkerRenameLog::new();
        let Response::AttachedLogSettingsStored(completion) = run_write_request(
            &mut db,
            WriteRequest::StoreAttachedLogSettings(write),
            None,
            &registry,
            &UiStateVersionReporter::default(),
            &mut rename_log,
        ) else {
            panic!("settings completion");
        };
        assert!(state.acknowledge(completion));
        assert!(matches!(
            state.status(WriteAccess::Owner),
            AttachmentSettingsStatus::Failed(_)
        ));
        assert!(std::fs::read(&path).expect("database after failure") == before);
        assert!(registry.is_idle());
    }

    #[rstest]
    #[case::unavailable(
        SettingsSubmissionFailure::Unavailable,
        "Recording history is unavailable"
    )]
    #[case::disconnected(
        SettingsSubmissionFailure::Disconnected,
        "The recording history worker stopped"
    )]
    #[case::read_only(SettingsSubmissionFailure::ReadOnly, "this session is read-only")]
    fn settings_completions_match_the_submitted_revision_after_submission_failure(
        #[case] failure: SettingsSubmissionFailure,
        #[case] error: &str,
    ) {
        let mut state = settings_state();
        let write = state.prepare_write(WriteAccess::Owner).expect("write");
        let mut worker = HistoryWorker::disabled();
        let mut readable_receiver = None;
        if !matches!(failure, SettingsSubmissionFailure::Unavailable) {
            let (sender, receiver) = mpsc::channel();
            worker.req_tx = Some(sender);
            worker.writable_registry = Some(PendingWrites::default());
            if matches!(failure, SettingsSubmissionFailure::Disconnected) {
                drop(receiver);
            } else {
                readable_receiver = Some(receiver);
                worker
                    .writable_registry
                    .as_ref()
                    .unwrap()
                    .become_read_only_for_the_rest_of_the_run();
            }
        }
        let completion = worker
            .store_attached_log_settings(write)
            .expect("failed submission");
        assert!(state.acknowledge(completion));
        assert_eq!(
            state.status(WriteAccess::Owner),
            AttachmentSettingsStatus::Failed(error)
        );
        assert!(worker.poll().is_empty());
        if let Some(receiver) = readable_receiver {
            assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));
        }
    }

    enum SettingsSubmissionFailure {
        Disconnected,
        ReadOnly,
        Unavailable,
    }

    enum SettingsWriteFailure {
        MissingRecording,
        ReadOnlyHandle,
        RegistryDowngrade,
    }

    fn db_ref() -> DatabaseRef {
        DatabaseRef {
            identity: "dev".to_owned(),
            group_name: "2025-05-23T12-53-20".to_owned(),
        }
    }

    fn attachment_ref() -> LogAttachmentRef {
        LogAttachmentRef {
            recording: db_ref(),
            id: LogAttachmentId::new_random(),
        }
    }

    fn settings_state() -> AttachmentSettingsState {
        let mut state = AttachmentSettingsState::new(
            attachment_ref(),
            StoredLogSettings {
                association_window: None,
                filters: Default::default(),
                year_reference: None,
                year_resolution: StoredYearResolution::Infer,
            },
        );
        let mut desired = state.desired().clone();
        desired.year_reference = Some(Timestamp::UNIX_EPOCH);
        state.set_desired(desired);
        state
    }

    #[rstest]
    #[case(
        WriteRequest::SetTracksShelved {
            request: None,
            removal: Box::new(RecordingTrackRemoval::stored_rows(recordings::synthetic_track_snapshot(&db_ref(), &[]), vec![0])),
            shelved: true,
        },
        "Shelving tracks in recording history"
    )]
    #[case(
        WriteRequest::SetTracksShelved {
            request: None,
            removal: Box::new(RecordingTrackRemoval::stored_rows(recordings::synthetic_track_snapshot(&db_ref(), &[]), vec![0])),
            shelved: false,
        },
        "Unshelving tracks in recording history"
    )]
    #[case(
        WriteRequest::DeleteTracks(Box::new(RecordingTrackRemoval::stored_rows(recordings::synthetic_track_snapshot(&db_ref(), &[]), vec![0]))),
        "Deleting tracks from recording history"
    )]
    #[case(
        WriteRequest::DeleteShelvedTracks {
            request: None,
            scope: DeleteShelvedTracksScope::EveryRecording,
        },
        "Deleting shelved tracks from recording history"
    )]
    #[case(
        WriteRequest::DeleteRecordings {
            request: None,
            refs: vec![db_ref()],
            reason: DeleteReason::Manual,
        },
        "Deleting recordings from recording history"
    )]
    #[case(
        WriteRequest::RenameIdentity {
            request: None,
            old: "dev".to_owned(),
            new: "rover".to_owned(),
        },
        "Renaming an identity in recording history"
    )]
    #[case(
        WriteRequest::AutoPrune {
            max_bytes: 0,
            confirm: false,
        },
        "Auto-pruning recording history"
    )]
    #[case(
        WriteRequest::StoreSnapRuns {
            db_ref: db_ref(),
            blob: Vec::new(),
        },
        "Storing snap runs in recording history"
    )]
    #[case(
        WriteRequest::StoreAttachedLogSettings(settings_state().prepare_write(WriteAccess::Owner).expect("settings write")),
        "Saving log settings in recording history"
    )]
    #[case(
        WriteRequest::DetachLog {
            attachment: attachment_ref(),
            log: LoadedLogId::new(1),
            name: "navsyncd.log".to_owned(),
        },
        "Removing a log from recording history"
    )]
    fn each_write_request_carries_the_label_the_registry_lists_it_under(
        #[case] request: WriteRequest,
        #[case] label: &str,
    ) {
        assert_eq!(request.database_write_label(), label);
    }
}
