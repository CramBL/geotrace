use std::mem;

use gt_store::{
    DatabaseRef, DbError, RecordingEntry, StoredTrackKey, StoredTrackRowIndex,
    StoredTrackTableSummary,
};

use crate::app::history_db::{
    HistoryWorker, IdentityRenameTargets, ShelfGeneration, ShelfTrackTableRequestId,
    ShelfUnshelveGeneration, TrackShelveRequestId, UNAVAILABLE_DATABASE_MESSAGE,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum UnshelveTarget {
    All {
        recording: DatabaseRef,
        rows: Vec<StoredTrackRowIndex>,
    },
    Single(StoredTrackKey),
}

impl UnshelveTarget {
    pub(super) fn recording(&self) -> &DatabaseRef {
        match self {
            Self::All { recording, .. } => recording,
            Self::Single(key) => key.recording(),
        }
    }

    pub(super) fn rows(&self) -> Vec<StoredTrackRowIndex> {
        match self {
            Self::All { rows, .. } => rows.clone(),
            Self::Single(key) => vec![key.row()],
        }
    }

    pub(super) fn covers_row(&self, row: StoredTrackRowIndex) -> bool {
        match self {
            Self::All { rows, .. } => rows.contains(&row),
            Self::Single(key) => key.row() == row,
        }
    }

    pub(super) fn is_all(&self) -> bool {
        matches!(self, Self::All { .. })
    }

    pub(super) fn failure_prefix(&self) -> String {
        match self {
            Self::Single(key) => {
                format!("Failed to unshelve track #{}", key.row().display_number())
            }
            Self::All { .. } => "Failed to unshelve all tracks".to_owned(),
        }
    }

    pub(super) fn retry_hover(&self) -> String {
        match self {
            Self::Single(key) => {
                format!("Retry unshelving track #{}", key.row().display_number())
            }
            Self::All { .. } => "Retry unshelving all shelved tracks".to_owned(),
        }
    }

    fn retarget_recording(&mut self, targets: IdentityRenameTargets<'_>) {
        match self {
            Self::All { recording, .. } => {
                targets.retarget_ref_in_place(recording);
            }
            Self::Single(key) => {
                if let Some(updated) = targets.retarget_ref(key.recording()) {
                    *key = key.clone().with_recording(updated);
                }
            }
        }
    }

    fn reconcile_with_summary(&mut self, summary: &StoredTrackTableSummary) -> bool {
        if self.recording() != summary.recording() {
            return false;
        }
        match self {
            Self::Single(key) => summary.is_row_shelved(key.row()),
            Self::All { rows, .. } => {
                rows.retain(|row| summary.is_row_shelved(*row));
                !rows.is_empty()
            }
        }
    }

    fn sort_key(&self) -> (u8, usize) {
        match self {
            Self::Single(key) => (0, key.row().index()),
            Self::All { .. } => (1, 0),
        }
    }

    fn same_scope(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::All { recording: a, .. }, Self::All { recording: b, .. }) => a == b,
            (Self::Single(a), Self::Single(b)) => a == b,
            (Self::All { .. }, Self::Single(_)) | (Self::Single(_), Self::All { .. }) => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FailedUnshelve {
    pub(super) target: UnshelveTarget,
    pub(super) message: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TrackUnshelveStatus {
    Available,
    CompletedAwaitingRefresh,
    PendingAll,
    PendingThisTrack,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GroupUnshelveStatus {
    Available,
    CompletedAwaitingRefresh,
    PendingAll,
    PendingTrack,
}

#[derive(Clone, Debug)]
struct PendingUnshelve {
    request: TrackShelveRequestId,
    target: UnshelveTarget,
}

#[derive(Default)]
pub(super) struct ShelfState {
    generation: ShelfGeneration,
    unshelve_generation: ShelfUnshelveGeneration,
    open: Option<OpenShelf>,
}

impl ShelfState {
    pub(super) fn open(&mut self, recording: DatabaseRef) {
        self.generation = self.generation.next();
        if let Some(shelf) = &mut self.open
            && shelf.recording == recording
        {
            shelf.tracks.mark_needs_refresh();
            return;
        }
        self.unshelve_generation = self.unshelve_generation.next();
        self.open = Some(OpenShelf {
            recording,
            tracks: ShelfTracks::Initial(InitialShelfTracks::Unrequested),
            unshelve_pending: Vec::new(),
            unshelve_completed: Vec::new(),
            unshelve_failures: Vec::new(),
        });
    }

    pub(super) fn close(&mut self) {
        if self.open.is_some() {
            self.generation = self.generation.next();
            self.unshelve_generation = self.unshelve_generation.next();
            self.open = None;
        }
    }

    pub(super) fn toggle(&mut self, recording: DatabaseRef) {
        if self.is_open_on(&recording) {
            self.close();
        } else {
            self.open(recording);
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.generation = self.generation.next();
        if let Some(shelf) = &mut self.open {
            shelf.tracks.mark_needs_refresh();
        }
    }

    pub(super) fn apply_identity_rename(&mut self, targets: IdentityRenameTargets<'_>) {
        let Some(shelf) = &mut self.open else {
            return;
        };
        if !targets.retarget_ref_in_place(&mut shelf.recording) {
            return;
        }
        self.generation = self.generation.next();
        for pending in &mut shelf.unshelve_pending {
            pending.target.retarget_recording(targets);
        }
        for failure in &mut shelf.unshelve_failures {
            failure.target.retarget_recording(targets);
        }
        match &mut shelf.tracks {
            ShelfTracks::Loaded { summary, refresh } => {
                if let Some(updated) = targets.retarget_snapshot(summary.snapshot()) {
                    *summary = summary.with_retargeted_snapshot(updated);
                    *refresh = ShelfRefreshState::NeedsRefresh;
                } else {
                    shelf.tracks = ShelfTracks::Initial(InitialShelfTracks::Unrequested);
                }
            }
            ShelfTracks::Initial(_) => {
                shelf.tracks = ShelfTracks::Initial(InitialShelfTracks::Unrequested);
            }
        }
    }

    pub(super) fn request_if_needed(&mut self, worker: &HistoryWorker) {
        let Some(shelf) = &mut self.open else {
            return;
        };
        if matches!(
            &shelf.tracks,
            ShelfTracks::Loaded {
                summary,
                refresh: ShelfRefreshState::Idle,
            } if !summary.snapshot().is_current()
        ) {
            self.generation = self.generation.next();
            shelf.tracks.mark_needs_refresh();
        }
        if !worker.available() {
            return;
        }
        match &mut shelf.tracks {
            ShelfTracks::Initial(initial @ InitialShelfTracks::Unrequested) => {
                *initial = InitialShelfTracks::request(self.generation, &shelf.recording, worker);
            }
            ShelfTracks::Loaded {
                refresh: refresh @ ShelfRefreshState::NeedsRefresh,
                ..
            } => {
                *refresh = ShelfRefreshState::request(self.generation, &shelf.recording, worker);
            }
            ShelfTracks::Initial(
                InitialShelfTracks::Failed(_) | InitialShelfTracks::Loading(_),
            )
            | ShelfTracks::Loaded {
                refresh:
                    ShelfRefreshState::Failed(_)
                    | ShelfRefreshState::Idle
                    | ShelfRefreshState::Refreshing(_),
                ..
            } => {}
        }
    }

    pub(super) fn retry_read(&mut self, worker: &HistoryWorker) {
        let Some(shelf) = &mut self.open else {
            return;
        };
        self.generation = self.generation.next();
        match &mut shelf.tracks {
            ShelfTracks::Initial(initial) => {
                *initial = InitialShelfTracks::request(self.generation, &shelf.recording, worker);
            }
            ShelfTracks::Loaded { refresh, .. } => {
                *refresh = ShelfRefreshState::request(self.generation, &shelf.recording, worker);
            }
        }
    }

    pub(super) fn start_unshelve_track(&mut self, key: &StoredTrackKey, worker: &HistoryWorker) {
        let Some(shelf) = &mut self.open else {
            return;
        };
        if shelf.recording != *key.recording() {
            return;
        }
        let ShelfTracks::Loaded { summary, .. } = &shelf.tracks else {
            return;
        };
        if !summary.is_row_shelved(key.row())
            || shelf.track_unshelve_status(key.row()) != TrackUnshelveStatus::Available
        {
            return;
        }
        let snapshot = summary.snapshot().clone();
        let target = UnshelveTarget::Single(key.clone());
        shelf.clear_failure(&target);
        match worker.request_unshelve_tracks(self.unshelve_generation, snapshot, vec![key.row()]) {
            Ok(request) => {
                shelf
                    .unshelve_pending
                    .push(PendingUnshelve { request, target });
            }
            Err(message) => {
                log::error!(
                    "Failed to unshelve track #{} for {}: {message}",
                    key.row().display_number(),
                    shelf.recording
                );
                shelf.record_failure(target, message);
            }
        }
    }

    pub(super) fn start_unshelve_all(&mut self, worker: &HistoryWorker) {
        let Some(shelf) = &mut self.open else {
            return;
        };
        if shelf.group_unshelve_status() != GroupUnshelveStatus::Available {
            return;
        }
        let ShelfTracks::Loaded { summary, .. } = &shelf.tracks else {
            return;
        };
        let rows: Vec<StoredTrackRowIndex> = summary
            .shelved_tracks()
            .map(|track| track.row())
            .filter(|row| !shelf.unshelve_completed.contains(row))
            .collect();
        if rows.is_empty() {
            return;
        }
        let snapshot = summary.snapshot().clone();
        let target = UnshelveTarget::All {
            recording: shelf.recording.clone(),
            rows: rows.clone(),
        };
        shelf.unshelve_failures.retain(|failure| {
            !failure.target.is_all() && !rows.iter().any(|r| failure.target.covers_row(*r))
        });
        match worker.request_unshelve_tracks(self.unshelve_generation, snapshot, rows) {
            Ok(request) => {
                shelf
                    .unshelve_pending
                    .push(PendingUnshelve { request, target });
            }
            Err(message) => {
                log::error!(
                    "Failed to unshelve all tracks for {}: {message}",
                    shelf.recording
                );
                shelf.record_failure(target, message);
            }
        }
    }

    pub(super) fn retry_unshelve(&mut self, target: &UnshelveTarget, worker: &HistoryWorker) {
        match target {
            UnshelveTarget::Single(key) => self.start_unshelve_track(key, worker),
            UnshelveTarget::All { .. } => self.start_unshelve_all(worker),
        }
    }

    pub(super) fn finish_unshelve(
        &mut self,
        request: TrackShelveRequestId,
        result: Result<(), String>,
    ) {
        if request.generation() != self.unshelve_generation {
            return;
        }
        let Some(shelf) = &mut self.open else {
            return;
        };
        let Some(position) = shelf
            .unshelve_pending
            .iter()
            .position(|pending| pending.request == request)
        else {
            return;
        };
        let pending = shelf.unshelve_pending.remove(position);
        match result {
            Ok(()) => {
                shelf.clear_failure(&pending.target);
                for row in pending.target.rows() {
                    if !shelf.unshelve_completed.contains(&row) {
                        shelf.unshelve_completed.push(row);
                    }
                }
            }
            Err(message) => {
                shelf.record_failure(pending.target, message);
            }
        }
    }

    pub(super) fn fail_pending_requests(&mut self, message: &str) {
        let Some(shelf) = &mut self.open else {
            return;
        };
        if shelf.tracks.active_request_id().is_some() {
            self.generation = self.generation.next();
            match &mut shelf.tracks {
                ShelfTracks::Initial(initial) => {
                    *initial = InitialShelfTracks::Failed(message.to_owned());
                }
                ShelfTracks::Loaded { refresh, .. } => {
                    *refresh = ShelfRefreshState::Failed(message.to_owned());
                }
            }
        }
        if !shelf.unshelve_pending.is_empty() {
            self.unshelve_generation = self.unshelve_generation.next();
            let pending = mem::take(&mut shelf.unshelve_pending);
            for item in pending {
                shelf.record_failure(item.target, message.to_owned());
            }
        }
    }

    pub(super) fn apply_track_table(
        &mut self,
        request: ShelfTrackTableRequestId,
        db_ref: &DatabaseRef,
        tracks: Result<StoredTrackTableSummary, DbError>,
    ) {
        if request.generation() != self.generation {
            return;
        }
        let Some(shelf) = &mut self.open else {
            return;
        };
        if shelf.recording != *db_ref || shelf.tracks.active_request_id() != Some(request) {
            return;
        }
        match tracks {
            Ok(summary) => {
                shelf.unshelve_completed.clear();
                shelf.reconcile_unshelves_with_summary(&summary);
                shelf.tracks = ShelfTracks::Loaded {
                    summary,
                    refresh: ShelfRefreshState::Idle,
                };
            }
            Err(error) => {
                let message = format!("{error:#}");
                match &mut shelf.tracks {
                    ShelfTracks::Initial(initial) => {
                        log::error!(
                            "Failed to read stored tracks for {}: {error:#}",
                            shelf.recording
                        );
                        *initial = InitialShelfTracks::Failed(message);
                    }
                    ShelfTracks::Loaded { refresh, .. } => {
                        log::error!(
                            "Failed to refresh stored tracks for {}: {error:#}",
                            shelf.recording
                        );
                        *refresh = ShelfRefreshState::Failed(message);
                    }
                }
            }
        }
    }

    pub(super) fn reconcile_with_listing(&mut self, entries: &[RecordingEntry]) {
        if let Some(shelf) = &self.open
            && !entries
                .iter()
                .any(|entry| entry.db_ref == shelf.recording && entry.shelved_tracks > 0)
        {
            self.close();
        }
    }

    #[cfg(test)]
    pub(super) fn set_loaded_for_test(
        &mut self,
        recording: DatabaseRef,
        summary: StoredTrackTableSummary,
    ) {
        self.generation = self.generation.next();
        self.unshelve_generation = self.unshelve_generation.next();
        self.open = Some(OpenShelf {
            recording,
            tracks: ShelfTracks::Loaded {
                summary,
                refresh: ShelfRefreshState::Idle,
            },
            unshelve_pending: Vec::new(),
            unshelve_completed: Vec::new(),
            unshelve_failures: Vec::new(),
        });
    }

    pub(super) fn is_open_on(&self, recording: &DatabaseRef) -> bool {
        self.open
            .as_ref()
            .is_some_and(|shelf| shelf.recording == *recording)
    }

    pub(super) fn open_for(&self, recording: &DatabaseRef) -> Option<&OpenShelf> {
        self.open
            .as_ref()
            .filter(|shelf| shelf.recording == *recording)
    }

    pub(super) fn recording(&self) -> Option<&DatabaseRef> {
        self.open.as_ref().map(|shelf| &shelf.recording)
    }

    pub(super) fn error_message(&self) -> Option<&str> {
        match &self.open.as_ref()?.tracks {
            ShelfTracks::Initial(InitialShelfTracks::Failed(message))
            | ShelfTracks::Loaded {
                refresh: ShelfRefreshState::Failed(message),
                ..
            } => Some(message),
            ShelfTracks::Initial(
                InitialShelfTracks::Loading(_) | InitialShelfTracks::Unrequested,
            )
            | ShelfTracks::Loaded {
                refresh:
                    ShelfRefreshState::Idle
                    | ShelfRefreshState::NeedsRefresh
                    | ShelfRefreshState::Refreshing(_),
                ..
            } => None,
        }
    }

    #[cfg(test)]
    pub(super) fn has_loaded_tracks(&self) -> bool {
        matches!(
            self.open.as_ref().map(|shelf| &shelf.tracks),
            Some(ShelfTracks::Loaded { .. })
        )
    }

    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    #[cfg(test)]
    pub(super) fn active_request(&self) -> Option<ShelfTrackTableRequestId> {
        self.open.as_ref()?.tracks.active_request_id()
    }

    #[cfg(test)]
    pub(super) fn unshelve_generation(&self) -> ShelfUnshelveGeneration {
        self.unshelve_generation
    }

    #[cfg(test)]
    pub(super) fn pending_unshelve_requests(&self) -> Vec<TrackShelveRequestId> {
        self.open
            .as_ref()
            .map(|shelf| {
                shelf
                    .unshelve_pending
                    .iter()
                    .map(|pending| pending.request)
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn unshelve_failures(&self) -> &[FailedUnshelve] {
        self.open.as_ref().map_or(&[], OpenShelf::unshelve_failures)
    }
}

pub(super) struct OpenShelf {
    pub(super) recording: DatabaseRef,
    pub(super) tracks: ShelfTracks,
    unshelve_pending: Vec<PendingUnshelve>,
    unshelve_completed: Vec<StoredTrackRowIndex>,
    unshelve_failures: Vec<FailedUnshelve>,
}

impl OpenShelf {
    pub(super) fn track_unshelve_status(&self, row: StoredTrackRowIndex) -> TrackUnshelveStatus {
        if self
            .unshelve_pending
            .iter()
            .any(|pending| pending.target.is_all() && pending.target.covers_row(row))
        {
            return TrackUnshelveStatus::PendingAll;
        }
        if self
            .unshelve_pending
            .iter()
            .any(|pending| !pending.target.is_all() && pending.target.covers_row(row))
        {
            return TrackUnshelveStatus::PendingThisTrack;
        }
        if self.unshelve_completed.contains(&row) {
            return TrackUnshelveStatus::CompletedAwaitingRefresh;
        }
        TrackUnshelveStatus::Available
    }

    pub(super) fn group_unshelve_status(&self) -> GroupUnshelveStatus {
        if self
            .unshelve_pending
            .iter()
            .any(|pending| pending.target.is_all())
        {
            return GroupUnshelveStatus::PendingAll;
        }
        if !self.unshelve_pending.is_empty() {
            return GroupUnshelveStatus::PendingTrack;
        }
        if let ShelfTracks::Loaded { summary, .. } = &self.tracks
            && !self.unshelve_completed.is_empty()
            && summary
                .shelved_tracks()
                .all(|track| self.unshelve_completed.contains(&track.row()))
        {
            return GroupUnshelveStatus::CompletedAwaitingRefresh;
        }
        GroupUnshelveStatus::Available
    }

    pub(super) fn unshelve_failures(&self) -> &[FailedUnshelve] {
        &self.unshelve_failures
    }

    fn clear_failure(&mut self, target: &UnshelveTarget) {
        self.unshelve_failures
            .retain(|failure| !failure.target.same_scope(target));
    }

    fn record_failure(&mut self, target: UnshelveTarget, message: String) {
        self.clear_failure(&target);
        self.unshelve_failures
            .push(FailedUnshelve { target, message });
        self.unshelve_failures
            .sort_by_key(|failure| failure.target.sort_key());
    }

    fn reconcile_unshelves_with_summary(&mut self, summary: &StoredTrackTableSummary) {
        self.unshelve_pending
            .retain_mut(|pending| pending.target.reconcile_with_summary(summary));
        self.unshelve_failures
            .retain_mut(|failure| failure.target.reconcile_with_summary(summary));
        self.unshelve_failures
            .sort_by_key(|failure| failure.target.sort_key());
    }
}

pub(super) enum ShelfTracks {
    Initial(InitialShelfTracks),
    Loaded {
        summary: StoredTrackTableSummary,
        refresh: ShelfRefreshState,
    },
}

impl ShelfTracks {
    fn mark_needs_refresh(&mut self) {
        match self {
            Self::Initial(initial) => *initial = InitialShelfTracks::Unrequested,
            Self::Loaded { refresh, .. } => *refresh = ShelfRefreshState::NeedsRefresh,
        }
    }

    fn active_request_id(&self) -> Option<ShelfTrackTableRequestId> {
        match self {
            Self::Initial(InitialShelfTracks::Loading(request))
            | Self::Loaded {
                refresh: ShelfRefreshState::Refreshing(request),
                ..
            } => Some(*request),
            Self::Initial(InitialShelfTracks::Failed(_) | InitialShelfTracks::Unrequested)
            | Self::Loaded {
                refresh:
                    ShelfRefreshState::Failed(_)
                    | ShelfRefreshState::Idle
                    | ShelfRefreshState::NeedsRefresh,
                ..
            } => None,
        }
    }
}

pub(super) enum InitialShelfTracks {
    Failed(String),
    Loading(ShelfTrackTableRequestId),
    Unrequested,
}

impl InitialShelfTracks {
    fn request(
        generation: ShelfGeneration,
        recording: &DatabaseRef,
        worker: &HistoryWorker,
    ) -> Self {
        match worker.load_stored_track_table(generation, recording.clone()) {
            Some(request) => Self::Loading(request),
            None => {
                log::error!(
                    "Failed to read stored tracks for {recording}: history database is unavailable"
                );
                Self::Failed(UNAVAILABLE_DATABASE_MESSAGE.to_owned())
            }
        }
    }
}

pub(super) enum ShelfRefreshState {
    Failed(String),
    Idle,
    NeedsRefresh,
    Refreshing(ShelfTrackTableRequestId),
}

impl ShelfRefreshState {
    fn request(
        generation: ShelfGeneration,
        recording: &DatabaseRef,
        worker: &HistoryWorker,
    ) -> Self {
        match worker.load_stored_track_table(generation, recording.clone()) {
            Some(request) => Self::Refreshing(request),
            None => {
                log::error!(
                    "Failed to refresh stored tracks for {recording}: history database is unavailable"
                );
                Self::Failed(UNAVAILABLE_DATABASE_MESSAGE.to_owned())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gt_store::{
        DatabaseRef, IdentityRename, StoredTrackKey, StoredTrackRowIndex, TrackRange, TrackState,
    };
    use tempfile::TempDir;

    use super::{GroupUnshelveStatus, ShelfState, TrackUnshelveStatus, UnshelveTarget};
    use crate::app::history_db::{
        DbOp, HistoryWorker, IdentityRenameTargets, Response, TrackShelveRequestId,
    };
    use crate::app::test_util::listing::{self, ShelvedTracks, TotalTracks};
    use crate::app::test_util::recordings;

    fn tracks_with_tombstone() -> [TrackRange; 4] {
        [
            TrackRange {
                start: 0,
                end: 10,
                state: TrackState::Live,
            },
            TrackRange {
                start: 10,
                end: 10,
                state: TrackState::Deleted,
            },
            TrackRange {
                start: 10,
                end: 25,
                state: TrackState::Shelved,
            },
            TrackRange {
                start: 25,
                end: 40,
                state: TrackState::Shelved,
            },
        ]
    }

    fn worker_with_tombstone_tracks() -> (TempDir, HistoryWorker, DatabaseRef, ShelfState) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("history.h5");
        let bytes = recordings::bytes_starting_at(1_715_351_520, 45);
        let recording = recordings::store_recording(&path, &bytes, &tracks_with_tombstone());
        let worker = recordings::worker_on(&path);
        let mut shelf = ShelfState::default();
        shelf.open(recording.clone());
        shelf.request_if_needed(&worker);
        let Response::StoredTrackTableLoaded {
            request,
            db_ref,
            tracks,
        } = recordings::next_response(&worker)
        else {
            panic!("expected initial shelf read");
        };
        shelf.apply_track_table(request, &db_ref, tracks);
        (dir, worker, recording, shelf)
    }

    #[test]
    fn duplicate_unshelve_activation_is_blocked_while_pending_and_awaiting_refresh() {
        let (_dir, worker, recording, mut shelf) = worker_with_tombstone_tracks();
        let row2 = StoredTrackRowIndex::new(2);
        let row3 = StoredTrackRowIndex::new(3);
        let key2 = StoredTrackKey::new(recording.clone(), row2);

        shelf.start_unshelve_track(&key2, &worker);
        let pending = shelf.pending_unshelve_requests();
        assert_eq!(pending.len(), 1);
        let open = shelf.open_for(&recording).expect("open shelf");
        assert_eq!(
            open.track_unshelve_status(row2),
            TrackUnshelveStatus::PendingThisTrack
        );
        assert_eq!(
            open.track_unshelve_status(row3),
            TrackUnshelveStatus::Available
        );
        assert_eq!(
            open.group_unshelve_status(),
            GroupUnshelveStatus::PendingTrack
        );

        shelf.start_unshelve_track(&key2, &worker);
        shelf.start_unshelve_all(&worker);
        assert_eq!(shelf.pending_unshelve_requests(), pending);

        let Response::Mutated {
            op:
                DbOp::TracksUnshelved {
                    request: Some(reply_req),
                    rows,
                    ..
                },
            result,
        } = recordings::next_response(&worker)
        else {
            panic!("expected TracksUnshelved response");
        };
        assert_eq!(reply_req, pending[0]);
        assert_eq!(rows, vec![row2]);
        result.expect("unshelve succeeds");

        shelf.finish_unshelve(reply_req, Ok(()));
        assert!(shelf.pending_unshelve_requests().is_empty());
        assert_eq!(
            shelf
                .open_for(&recording)
                .expect("open shelf")
                .track_unshelve_status(row2),
            TrackUnshelveStatus::CompletedAwaitingRefresh
        );

        shelf.start_unshelve_track(&key2, &worker);
        assert!(shelf.pending_unshelve_requests().is_empty());
    }

    #[test]
    fn stale_unshelve_reply_is_ignored_and_failure_recovers_on_retry() {
        let (_dir, worker, recording, mut shelf) = worker_with_tombstone_tracks();
        let row2 = StoredTrackRowIndex::new(2);
        let key2 = StoredTrackKey::new(recording.clone(), row2);

        let stale_generation = shelf.unshelve_generation();
        shelf.start_unshelve_track(&key2, &worker);
        let active_req = shelf.pending_unshelve_requests()[0];

        let wrong_req = TrackShelveRequestId::for_test(stale_generation);
        shelf.finish_unshelve(wrong_req, Ok(()));
        assert_eq!(shelf.pending_unshelve_requests(), vec![active_req]);

        let _ = recordings::next_response(&worker);
        shelf.finish_unshelve(active_req, Err("database busy".to_owned()));
        assert!(shelf.pending_unshelve_requests().is_empty());
        assert_eq!(shelf.unshelve_failures().len(), 1);
        assert_eq!(
            shelf.unshelve_failures()[0].target,
            UnshelveTarget::Single(key2.clone())
        );

        let failed_target = shelf.unshelve_failures()[0].target.clone();
        shelf.retry_unshelve(&failed_target, &worker);
        assert!(shelf.unshelve_failures().is_empty());
        assert_eq!(shelf.pending_unshelve_requests().len(), 1);

        let retry_req = shelf.pending_unshelve_requests()[0];
        shelf.close();
        shelf.finish_unshelve(retry_req, Err("late error".to_owned()));
        assert!(!shelf.is_open());
    }

    #[test]
    fn unshelve_failure_retires_when_track_or_recording_disappears_and_retargets_on_rename() {
        let (_dir, worker, recording, mut shelf) = worker_with_tombstone_tracks();
        let row2 = StoredTrackRowIndex::new(2);
        let key2 = StoredTrackKey::new(recording.clone(), row2);

        shelf.start_unshelve_track(&key2, &worker);
        let req = shelf.pending_unshelve_requests()[0];
        let _ = recordings::next_response(&worker);
        shelf.finish_unshelve(req, Err("temporary error".to_owned()));
        assert_eq!(shelf.unshelve_failures().len(), 1);

        let renamed_identity = "renamed-device";
        let targets = IdentityRenameTargets::new(
            IdentityRename {
                source: &recording.identity,
                destination: renamed_identity,
            },
            None,
        );
        shelf.apply_identity_rename(targets);
        let renamed_ref = DatabaseRef {
            identity: renamed_identity.to_owned(),
            group_name: recording.group_name.clone(),
        };
        assert_eq!(shelf.recording(), Some(&renamed_ref));
        assert_eq!(
            shelf.unshelve_failures()[0].target,
            UnshelveTarget::Single(StoredTrackKey::new(renamed_ref.clone(), row2))
        );

        let mut updated_rows = tracks_with_tombstone();
        updated_rows[2].state = TrackState::Live;
        let updated_summary =
            recordings::synthetic_track_table_summary(&renamed_ref, &updated_rows, None);
        shelf.request_if_needed(&worker);
        let read_req = shelf.active_request().expect("refresh read requested");
        shelf.apply_track_table(read_req, &renamed_ref, Ok(updated_summary));
        assert!(shelf.unshelve_failures().is_empty());

        let other = listing::entry_with_shelved_tracks("other", TotalTracks(2), ShelvedTracks(1));
        shelf.reconcile_with_listing(&[other]);
        assert!(!shelf.is_open());
    }

    #[test]
    fn fail_pending_requests_fails_in_flight_unshelve_and_shelf_read() {
        let (_dir, worker, _recording, mut shelf) = worker_with_tombstone_tracks();
        shelf.start_unshelve_all(&worker);
        shelf.invalidate();
        shelf.request_if_needed(&worker);
        assert!(shelf.active_request().is_some());
        assert_eq!(shelf.pending_unshelve_requests().len(), 1);

        shelf.fail_pending_requests("worker unavailable");
        assert!(shelf.active_request().is_none());
        assert!(shelf.pending_unshelve_requests().is_empty());
        assert_eq!(shelf.error_message(), Some("worker unavailable"));
        assert_eq!(shelf.unshelve_failures().len(), 1);
        assert!(shelf.unshelve_failures()[0].target.is_all());
    }

    #[test]
    fn group_status_waits_for_refresh_after_unshelve_all_completes() {
        let (_dir, worker, recording, mut shelf) = worker_with_tombstone_tracks();
        shelf.start_unshelve_all(&worker);
        let req = shelf.pending_unshelve_requests()[0];
        let Response::Mutated { result, .. } = recordings::next_response(&worker) else {
            panic!("expected TracksUnshelved response");
        };
        result.expect("unshelve all succeeds");

        shelf.finish_unshelve(req, Ok(()));
        let open = shelf.open_for(&recording).expect("open shelf");
        assert_eq!(
            open.group_unshelve_status(),
            GroupUnshelveStatus::CompletedAwaitingRefresh
        );
        shelf.start_unshelve_all(&worker);
        assert!(shelf.pending_unshelve_requests().is_empty());
    }
}
