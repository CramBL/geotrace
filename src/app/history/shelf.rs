use gt_store::{DatabaseRef, DbError, RecordingEntry, StoredTrackSnapshot};

use crate::app::history_db::{
    HistoryWorker, IdentityRenameTargets, ShelfGeneration, ShelfTrackTableRequestId,
    UNAVAILABLE_DATABASE_MESSAGE,
};

#[derive(Default)]
pub(super) struct ShelfState {
    generation: ShelfGeneration,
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
        self.open = Some(OpenShelf {
            recording,
            tracks: ShelfTracks::Initial(InitialShelfTracks::Unrequested),
        });
    }

    pub(super) fn close(&mut self) {
        if self.open.is_some() {
            self.generation = self.generation.next();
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
        match &mut shelf.tracks {
            ShelfTracks::Loaded { snapshot, refresh } => {
                if let Some(updated) = targets.retarget_snapshot(snapshot) {
                    *snapshot = updated;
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
                snapshot,
                refresh: ShelfRefreshState::Idle,
            } if !snapshot.is_current()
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

    pub(super) fn retry(&mut self, worker: &HistoryWorker) {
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

    pub(super) fn apply_track_table(
        &mut self,
        request: ShelfTrackTableRequestId,
        db_ref: &DatabaseRef,
        tracks: Result<StoredTrackSnapshot, DbError>,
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
            Ok(snapshot) => {
                shelf.tracks = ShelfTracks::Loaded {
                    snapshot,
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
        snapshot: StoredTrackSnapshot,
    ) {
        self.generation = self.generation.next();
        self.open = Some(OpenShelf {
            recording,
            tracks: ShelfTracks::Loaded {
                snapshot,
                refresh: ShelfRefreshState::Idle,
            },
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

    pub(super) fn snapshot(&self) -> Option<&StoredTrackSnapshot> {
        let ShelfTracks::Loaded { snapshot, .. } = &self.open.as_ref()?.tracks else {
            return None;
        };
        Some(snapshot)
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
        self.snapshot().is_some()
    }

    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    #[cfg(test)]
    pub(super) fn active_request(&self) -> Option<ShelfTrackTableRequestId> {
        self.open.as_ref()?.tracks.active_request_id()
    }
}

pub(super) struct OpenShelf {
    pub(super) recording: DatabaseRef,
    pub(super) tracks: ShelfTracks,
}

pub(super) enum ShelfTracks {
    Initial(InitialShelfTracks),
    Loaded {
        snapshot: StoredTrackSnapshot,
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
