use std::collections::BTreeMap;

use gt_store::{DatabaseRef, RecordingEntry, RecordingMeta};

use super::history_db::{
    HistoryOpenGeneration, HistoryOpenRequestId, HistoryWorker, IdentityRenameTargets,
    UNAVAILABLE_DATABASE_MESSAGE,
};

#[derive(Default)]
pub struct HistoryRowOpens {
    generation: HistoryOpenGeneration,
    operations: BTreeMap<DatabaseRef, TrackedOpen>,
}

impl HistoryRowOpens {
    pub(super) fn begin(&mut self, worker: &HistoryWorker, db_ref: DatabaseRef) -> BeginRowOpen {
        if self.has_active(&db_ref) {
            return BeginRowOpen::AlreadyActive;
        }
        match worker.open_history_recording(self.generation, db_ref.clone()) {
            Some(request) => {
                self.operations
                    .insert(db_ref, TrackedOpen::Reading(request));
                BeginRowOpen::Started(request)
            }
            None => {
                log::error!(
                    "Failed to open recording {db_ref} from history: history database is unavailable"
                );
                self.operations.insert(
                    db_ref.clone(),
                    TrackedOpen::Failed(UNAVAILABLE_DATABASE_MESSAGE.to_owned()),
                );
                BeginRowOpen::Unavailable(db_ref)
            }
        }
    }

    pub(super) fn await_choice(&mut self, request: HistoryOpenRequestId) {
        if let Some(state) = self.active_state_mut(request) {
            *state = TrackedOpen::AwaitingChoice(request);
        }
    }

    pub(super) fn begin_loading(&mut self, request: HistoryOpenRequestId) {
        if let Some(state) = self.active_state_mut(request) {
            *state = TrackedOpen::Loading(request);
        }
    }

    pub(super) fn mark_reading(&mut self, request: HistoryOpenRequestId) {
        if let Some(state) = self.active_state_mut(request) {
            *state = TrackedOpen::Reading(request);
        }
    }

    pub(super) fn cancel(&mut self, request: HistoryOpenRequestId) {
        self.remove_active(request);
    }

    pub(super) fn complete(&mut self, request: HistoryOpenRequestId) {
        self.remove_active(request);
    }

    pub(super) fn fail(
        &mut self,
        request: HistoryOpenRequestId,
        message: String,
    ) -> Option<DatabaseRef> {
        if request.generation() != self.generation {
            return None;
        }
        let (db_ref, state) = self
            .operations
            .iter_mut()
            .find(|(_, state)| state.active_request() == Some(request))?;
        *state = TrackedOpen::Failed(message);
        Some(db_ref.clone())
    }

    pub(super) fn fail_pending_reads(&mut self) -> Vec<DatabaseRef> {
        let mut failed = Vec::new();
        for (db_ref, state) in &mut self.operations {
            if matches!(state, TrackedOpen::Reading(_)) {
                log::error!(
                    "Failed to open recording {db_ref} from history: history database is unavailable"
                );
                *state = TrackedOpen::Failed(UNAVAILABLE_DATABASE_MESSAGE.to_owned());
                failed.push(db_ref.clone());
            }
        }
        failed
    }

    pub(super) fn clear_failed_for(&mut self, db_ref: &DatabaseRef) {
        if matches!(self.operations.get(db_ref), Some(TrackedOpen::Failed(_))) {
            self.operations.remove(db_ref);
        }
    }

    pub(super) fn clear_failed_matching(
        &mut self,
        meta: &RecordingMeta,
        entries: &[RecordingEntry],
    ) {
        self.operations.retain(|db_ref, state| {
            !matches!(state, TrackedOpen::Failed(_))
                || !entries
                    .iter()
                    .any(|entry| entry.db_ref == *db_ref && meta.same_recording(&entry.meta))
        });
    }

    pub(super) fn reset_for_worker_replacement(&mut self) {
        self.generation = self.generation.next();
        self.operations.clear();
    }

    pub(super) fn apply_identity_rename(&mut self, targets: IdentityRenameTargets<'_>) {
        let mut relocated = Vec::new();
        let keys: Vec<DatabaseRef> = self.operations.keys().cloned().collect();
        for before in keys {
            if let Some(after) = targets.retarget_ref(&before)
                && let Some(state) = self.operations.remove(&before)
            {
                relocated.push((after, state));
            }
        }
        for (after, state) in relocated {
            self.operations.insert(after, state);
        }
    }

    pub(super) fn reconcile_listing(&mut self, entries: &[RecordingEntry]) {
        self.operations.retain(|db_ref, state| {
            state.active_request().is_some() || entries.iter().any(|entry| entry.db_ref == *db_ref)
        });
    }

    #[cfg(test)]
    pub(super) fn set_state_for_test(&mut self, db_ref: DatabaseRef, state: RowOpenTestState) {
        let tracked = match state {
            RowOpenTestState::AwaitingChoice => {
                TrackedOpen::AwaitingChoice(HistoryOpenRequestId::for_test(self.generation))
            }
            RowOpenTestState::Failed(message) => TrackedOpen::Failed(message),
            RowOpenTestState::Opening => {
                TrackedOpen::Reading(HistoryOpenRequestId::for_test(self.generation))
            }
        };
        self.operations.insert(db_ref, tracked);
    }

    pub(super) fn is_active(&self, request: HistoryOpenRequestId) -> bool {
        request.generation() == self.generation
            && self
                .operations
                .values()
                .any(|state| state.active_request() == Some(request))
    }

    pub(super) fn has_active(&self, db_ref: &DatabaseRef) -> bool {
        self.operations
            .get(db_ref)
            .is_some_and(|state| state.active_request().is_some())
    }

    pub(super) fn state_for(&self, db_ref: &DatabaseRef, already_loaded: bool) -> RowOpenState<'_> {
        match self.operations.get(db_ref) {
            Some(TrackedOpen::Loading(_) | TrackedOpen::Reading(_)) => RowOpenState::Opening,
            Some(TrackedOpen::AwaitingChoice(_)) => RowOpenState::AwaitingChoice,
            _ if already_loaded => RowOpenState::Loaded,
            Some(TrackedOpen::Failed(message)) => RowOpenState::Failed(message),
            None => RowOpenState::Available,
        }
    }

    #[cfg(test)]
    pub(super) fn active_request_for(&self, db_ref: &DatabaseRef) -> Option<HistoryOpenRequestId> {
        self.operations.get(db_ref)?.active_request()
    }

    fn active_state_mut(&mut self, request: HistoryOpenRequestId) -> Option<&mut TrackedOpen> {
        if request.generation() != self.generation {
            return None;
        }
        self.operations
            .values_mut()
            .find(|state| state.active_request() == Some(request))
    }

    fn remove_active(&mut self, request: HistoryOpenRequestId) {
        if request.generation() != self.generation {
            return;
        }
        self.operations
            .retain(|_, state| state.active_request() != Some(request));
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum BeginRowOpen {
    AlreadyActive,
    Started(HistoryOpenRequestId),
    Unavailable(DatabaseRef),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RowOpenState<'a> {
    Available,
    AwaitingChoice,
    Failed(&'a str),
    Loaded,
    Opening,
}

impl RowOpenState<'_> {
    pub(super) fn allows_open(self) -> bool {
        matches!(self, Self::Available | Self::Failed(_))
    }
}

#[cfg(test)]
pub(super) enum RowOpenTestState {
    AwaitingChoice,
    Failed(String),
    Opening,
}

#[derive(Debug, Eq, PartialEq)]
enum TrackedOpen {
    AwaitingChoice(HistoryOpenRequestId),
    Failed(String),
    Loading(HistoryOpenRequestId),
    Reading(HistoryOpenRequestId),
}

impl TrackedOpen {
    fn active_request(&self) -> Option<HistoryOpenRequestId> {
        match self {
            Self::AwaitingChoice(request) | Self::Loading(request) | Self::Reading(request) => {
                Some(*request)
            }
            Self::Failed(_) => None,
        }
    }
}
