use gt_store::DatabaseRef;

use crate::app::history_db::{
    DeleteReason, DeleteRecordingsRequestId, DeleteShelvedTracksRequestId,
    DeleteShelvedTracksScope, HistoryDeleteGeneration, HistoryWorker, IdentityRenameTargets,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ActiveShelfDelete {
    DeletingRecording,
    DeletingShelvedTracks,
}

impl ActiveShelfDelete {
    pub(super) fn progress_label(self) -> &'static str {
        match self {
            Self::DeletingRecording => DELETING_RECORDING_LABEL,
            Self::DeletingShelvedTracks => DELETING_SHELVED_TRACKS_LABEL,
        }
    }

    pub(super) fn disabled_hover(self) -> &'static str {
        match self {
            Self::DeletingRecording => DELETING_RECORDING_DISABLED_HOVER,
            Self::DeletingShelvedTracks => DELETING_SHELVED_TRACKS_HOVER,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum DeleteOutcome {
    Failed,
    Succeeded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecordingDeleteState {
    Deleting,
    Idle,
}

impl RecordingDeleteState {
    pub(super) fn is_deleting(self) -> bool {
        matches!(self, Self::Deleting)
    }
}

#[derive(Default)]
pub(super) struct PendingHistoryDeletes {
    generation: HistoryDeleteGeneration,
    recordings: Vec<PendingDelete<DeleteRecordingsRequestId, Vec<DatabaseRef>>>,
    shelved_tracks: Vec<PendingDelete<DeleteShelvedTracksRequestId, DeleteShelvedTracksScope>>,
}

impl PendingHistoryDeletes {
    pub(super) fn start_recordings_delete(
        &mut self,
        worker: &HistoryWorker,
        refs: Vec<DatabaseRef>,
        reason: DeleteReason,
    ) -> Result<Option<DeleteRecordingsRequestId>, String> {
        if refs.is_empty() {
            return Ok(None);
        }
        let request = worker.request_delete_recordings(self.generation, refs.clone(), reason)?;
        self.recordings.push(PendingDelete {
            request,
            target: refs,
            phase: PendingDeletePhase::InFlight,
        });
        Ok(Some(request))
    }

    pub(super) fn start_shelved_tracks_delete(
        &mut self,
        worker: &HistoryWorker,
        scope: DeleteShelvedTracksScope,
    ) -> Result<DeleteShelvedTracksRequestId, String> {
        let request = worker.request_delete_shelved_tracks(self.generation, scope.clone())?;
        self.shelved_tracks.push(PendingDelete {
            request,
            target: scope,
            phase: PendingDeletePhase::InFlight,
        });
        Ok(request)
    }

    pub(super) fn finish_recordings_delete(
        &mut self,
        request: DeleteRecordingsRequestId,
        outcome: DeleteOutcome,
    ) {
        if request.generation() != self.generation {
            return;
        }
        finish_pending(&mut self.recordings, &request, outcome);
    }

    pub(super) fn finish_shelved_tracks_delete(
        &mut self,
        request: DeleteShelvedTracksRequestId,
        outcome: DeleteOutcome,
    ) {
        if request.generation() != self.generation {
            return;
        }
        finish_pending(&mut self.shelved_tracks, &request, outcome);
    }

    pub(super) fn reconcile_listing(&mut self) {
        self.recordings
            .retain(|pending| pending.phase == PendingDeletePhase::InFlight);
        self.shelved_tracks
            .retain(|pending| pending.phase == PendingDeletePhase::InFlight);
    }

    pub(super) fn apply_identity_rename(&mut self, targets: IdentityRenameTargets<'_>) {
        for pending in &mut self.recordings {
            for target in &mut pending.target {
                targets.retarget_ref_in_place(target);
            }
        }
        for pending in &mut self.shelved_tracks {
            if let DeleteShelvedTracksScope::OneRecording(recording) = &mut pending.target {
                targets.retarget_ref_in_place(recording);
            }
        }
    }

    pub(super) fn reset(&mut self) {
        self.generation = self.generation.next();
        self.recordings.clear();
        self.shelved_tracks.clear();
    }

    pub(super) fn fail_disconnected(&mut self) -> bool {
        let had_in_flight = self.has_in_flight();
        self.reset();
        had_in_flight
    }

    #[cfg(test)]
    pub(super) fn track_recordings_for_test(
        &mut self,
        targets: Vec<DatabaseRef>,
    ) -> DeleteRecordingsRequestId {
        let request = DeleteRecordingsRequestId::for_test(self.generation);
        self.recordings.push(PendingDelete {
            request,
            target: targets,
            phase: PendingDeletePhase::InFlight,
        });
        request
    }

    #[cfg(test)]
    pub(super) fn track_shelved_for_test(
        &mut self,
        scope: DeleteShelvedTracksScope,
    ) -> DeleteShelvedTracksRequestId {
        let request = DeleteShelvedTracksRequestId::for_test(self.generation);
        self.shelved_tracks.push(PendingDelete {
            request,
            target: scope,
            phase: PendingDeletePhase::InFlight,
        });
        request
    }

    pub(super) fn recording_delete_state(&self, db_ref: &DatabaseRef) -> RecordingDeleteState {
        if self.is_recording_deleting(db_ref) {
            RecordingDeleteState::Deleting
        } else {
            RecordingDeleteState::Idle
        }
    }

    pub(super) fn is_recording_deleting(&self, db_ref: &DatabaseRef) -> bool {
        self.recordings
            .iter()
            .any(|pending| pending.target.iter().any(|target| target == db_ref))
    }

    pub(super) fn is_shelved_deleting(&self, db_ref: &DatabaseRef) -> bool {
        self.shelved_tracks
            .iter()
            .any(|pending| pending.target.covers(db_ref))
    }

    pub(super) fn shelf_delete(&self, db_ref: &DatabaseRef) -> Option<ActiveShelfDelete> {
        if self.is_recording_deleting(db_ref) {
            Some(ActiveShelfDelete::DeletingRecording)
        } else if self.is_shelved_deleting(db_ref) {
            Some(ActiveShelfDelete::DeletingShelvedTracks)
        } else {
            None
        }
    }

    pub(super) fn has_any_shelved_delete(&self) -> bool {
        !self.shelved_tracks.is_empty()
    }

    pub(super) fn blocks_shelved_delete_scope(&self, scope: &DeleteShelvedTracksScope) -> bool {
        match scope {
            DeleteShelvedTracksScope::EveryRecording => self.has_any_shelved_delete(),
            DeleteShelvedTracksScope::OneRecording(db_ref) => {
                self.is_recording_deleting(db_ref) || self.is_shelved_deleting(db_ref)
            }
        }
    }

    fn has_in_flight(&self) -> bool {
        self.recordings
            .iter()
            .any(|pending| pending.phase == PendingDeletePhase::InFlight)
            || self
                .shelved_tracks
                .iter()
                .any(|pending| pending.phase == PendingDeletePhase::InFlight)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingDeletePhase {
    AwaitingListingRefresh,
    InFlight,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingDelete<Request, Target> {
    request: Request,
    target: Target,
    phase: PendingDeletePhase,
}

fn finish_pending<Request: PartialEq, Target>(
    entries: &mut Vec<PendingDelete<Request, Target>>,
    request: &Request,
    outcome: DeleteOutcome,
) {
    let Some(position) = entries.iter().position(|pending| {
        pending.request == *request && pending.phase == PendingDeletePhase::InFlight
    }) else {
        return;
    };
    match outcome {
        DeleteOutcome::Succeeded => {
            if let Some(pending) = entries.get_mut(position) {
                pending.phase = PendingDeletePhase::AwaitingListingRefresh;
            }
        }
        DeleteOutcome::Failed => {
            entries.remove(position);
        }
    }
}

pub(super) const DELETING_LABEL: &str = "Deleting";

pub(in crate::app) const DELETING_RECORDING_LABEL: &str = "Deleting recording";

pub(super) const DELETING_RECORDING_HOVER: &str = "Deleting recording";

pub(in crate::app) const DELETING_RECORDING_DISABLED_HOVER: &str =
    "This recording is being deleted";

pub(in crate::app) const DELETING_SHELVED_TRACKS_LABEL: &str = "Deleting shelved tracks";

pub(in crate::app) const DELETING_SHELVED_TRACKS_HOVER: &str = "Deleting shelved tracks";

#[cfg(test)]
mod tests {
    use gt_store::{DatabaseRef, IdentityRename};

    use super::{ActiveShelfDelete, DeleteOutcome, PendingHistoryDeletes};
    use crate::app::history_db::{
        DeleteReason, DeleteRecordingsRequestId, DeleteShelvedTracksRequestId,
        DeleteShelvedTracksScope, HistoryWorker, IdentityRenameTargets,
        UNAVAILABLE_DATABASE_MESSAGE,
    };

    #[test]
    fn recording_delete_waits_for_listing_refresh_and_ignores_stale_or_unrelated_completions() {
        let mut pending = PendingHistoryDeletes::default();
        let alpha = DatabaseRef {
            identity: "auto:alpha.gtd".to_owned(),
            group_name: "rec0".to_owned(),
        };
        let beta = DatabaseRef {
            identity: "auto:beta.gtd".to_owned(),
            group_name: "rec1".to_owned(),
        };

        let req_alpha = pending.track_recordings_for_test(vec![alpha.clone()]);
        let req_beta = pending.track_recordings_for_test(vec![beta.clone()]);
        let unknown = DeleteRecordingsRequestId::for_test(pending.generation);

        pending.finish_recordings_delete(unknown, DeleteOutcome::Failed);
        assert!(pending.is_recording_deleting(&alpha));
        assert!(pending.is_recording_deleting(&beta));

        pending.finish_recordings_delete(req_alpha, DeleteOutcome::Succeeded);
        assert!(
            pending.is_recording_deleting(&alpha),
            "succeeded recording delete stays active until refreshed listing settles"
        );
        assert!(pending.is_recording_deleting(&beta));

        pending.reconcile_listing();
        assert!(!pending.is_recording_deleting(&alpha));
        assert!(
            pending.is_recording_deleting(&beta),
            "in-flight recording delete survives a listing refresh for an earlier delete"
        );

        pending.finish_recordings_delete(req_beta, DeleteOutcome::Failed);
        assert!(
            !pending.is_recording_deleting(&beta),
            "failed recording delete clears immediately"
        );
    }

    #[test]
    fn shelved_delete_tracks_overlapping_scopes_and_prioritizes_recording_delete_on_shelf() {
        let mut pending = PendingHistoryDeletes::default();
        let alpha = DatabaseRef {
            identity: "auto:alpha.gtd".to_owned(),
            group_name: "rec0".to_owned(),
        };
        let beta = DatabaseRef {
            identity: "auto:beta.gtd".to_owned(),
            group_name: "rec1".to_owned(),
        };

        let req_one =
            pending.track_shelved_for_test(DeleteShelvedTracksScope::OneRecording(alpha.clone()));
        let req_all = pending.track_shelved_for_test(DeleteShelvedTracksScope::EveryRecording);

        assert_eq!(
            pending.shelf_delete(&alpha),
            Some(ActiveShelfDelete::DeletingShelvedTracks)
        );
        assert_eq!(
            pending.shelf_delete(&beta),
            Some(ActiveShelfDelete::DeletingShelvedTracks)
        );

        pending.finish_shelved_tracks_delete(req_one, DeleteOutcome::Failed);
        assert!(
            pending.is_shelved_deleting(&alpha),
            "global shelved delete keeps alpha covered after single-recording delete settles"
        );

        let req_rec = pending.track_recordings_for_test(vec![alpha.clone()]);
        assert_eq!(
            pending.shelf_delete(&alpha),
            Some(ActiveShelfDelete::DeletingRecording)
        );

        pending.finish_recordings_delete(req_rec, DeleteOutcome::Failed);
        pending.finish_shelved_tracks_delete(req_all, DeleteOutcome::Succeeded);
        assert!(pending.is_shelved_deleting(&alpha));
        assert!(pending.is_shelved_deleting(&beta));

        pending.reconcile_listing();
        assert!(!pending.is_shelved_deleting(&alpha));
        assert!(!pending.is_shelved_deleting(&beta));
        assert!(!pending.has_any_shelved_delete());
    }

    #[test]
    fn reset_and_disconnect_invalidate_prior_generation_completions() {
        let mut pending = PendingHistoryDeletes::default();
        let alpha = DatabaseRef {
            identity: "auto:alpha.gtd".to_owned(),
            group_name: "rec0".to_owned(),
        };

        let old_rec = pending.track_recordings_for_test(vec![alpha.clone()]);
        let old_shelved =
            pending.track_shelved_for_test(DeleteShelvedTracksScope::OneRecording(alpha.clone()));

        assert!(pending.fail_disconnected());
        assert!(!pending.is_recording_deleting(&alpha));
        assert!(!pending.is_shelved_deleting(&alpha));
        assert!(!pending.fail_disconnected());

        let new_rec = pending.track_recordings_for_test(vec![alpha.clone()]);
        let new_shelved =
            pending.track_shelved_for_test(DeleteShelvedTracksScope::OneRecording(alpha.clone()));

        pending.finish_recordings_delete(old_rec, DeleteOutcome::Failed);
        pending.finish_shelved_tracks_delete(old_shelved, DeleteOutcome::Failed);
        assert!(pending.is_recording_deleting(&alpha));
        assert!(pending.is_shelved_deleting(&alpha));

        let stale_gen = DeleteShelvedTracksRequestId::for_test(old_shelved.generation());
        pending.finish_shelved_tracks_delete(stale_gen, DeleteOutcome::Succeeded);
        pending.reconcile_listing();
        assert!(pending.is_shelved_deleting(&alpha));

        pending.finish_recordings_delete(new_rec, DeleteOutcome::Succeeded);
        pending.finish_shelved_tracks_delete(new_shelved, DeleteOutcome::Succeeded);
        assert!(
            !pending.fail_disconnected(),
            "awaiting-refresh entries do not report lost in-flight writes on disconnect"
        );
    }

    #[test]
    fn identity_rename_retargets_active_recording_and_shelved_delete_targets() {
        let mut pending = PendingHistoryDeletes::default();
        let before_rec = DatabaseRef {
            identity: "auto:alpha.gtd".to_owned(),
            group_name: "rec0".to_owned(),
        };
        let after_rec = DatabaseRef {
            identity: "harbor".to_owned(),
            group_name: "rec0".to_owned(),
        };
        let before_shelved = DatabaseRef {
            identity: "auto:alpha.gtd".to_owned(),
            group_name: "rec1".to_owned(),
        };
        let after_shelved = DatabaseRef {
            identity: "harbor".to_owned(),
            group_name: "rec1".to_owned(),
        };

        pending.track_recordings_for_test(vec![before_rec.clone()]);
        pending.track_shelved_for_test(DeleteShelvedTracksScope::OneRecording(
            before_shelved.clone(),
        ));

        pending.apply_identity_rename(IdentityRenameTargets::new(
            IdentityRename {
                source: "auto:alpha.gtd",
                destination: "harbor",
            },
            None,
        ));

        assert!(!pending.is_recording_deleting(&before_rec));
        assert!(pending.is_recording_deleting(&after_rec));
        assert!(!pending.is_shelved_deleting(&before_shelved));
        assert!(pending.is_shelved_deleting(&after_shelved));
    }

    #[test]
    fn disabled_worker_rejects_delete_requests_without_leaving_pending_state() {
        let mut pending = PendingHistoryDeletes::default();
        let worker = HistoryWorker::disabled();
        let alpha = DatabaseRef {
            identity: "auto:alpha.gtd".to_owned(),
            group_name: "rec0".to_owned(),
        };

        assert_eq!(
            pending
                .start_recordings_delete(&worker, vec![alpha.clone()], DeleteReason::Manual)
                .unwrap_err(),
            UNAVAILABLE_DATABASE_MESSAGE
        );
        assert_eq!(
            pending
                .start_shelved_tracks_delete(
                    &worker,
                    DeleteShelvedTracksScope::OneRecording(alpha.clone())
                )
                .unwrap_err(),
            UNAVAILABLE_DATABASE_MESSAGE
        );
        assert!(!pending.is_recording_deleting(&alpha));
        assert!(!pending.is_shelved_deleting(&alpha));
    }
}
