use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gt_loaded_files::LoadedFileId;
use gt_session_bridge::{
    ErrorCode, HistoryOpenId, OpenedFile, OpenedFileState, RecordingReference,
};
use gt_ui_types::LoadedLogId;
use uuid::Uuid;

use super::history_db::HistoryOpenRequestId;
use super::load_failures::LoadRetryAttempt;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct AssociationBatchId(u64);

#[derive(Debug, Default)]
struct BatchProgress {
    recordings: AtomicUsize,
    logs: AtomicUsize,
    submitted: AtomicBool,
    session_waiting: AtomicBool,
}

#[derive(Debug)]
pub(super) struct AssociationSubmission {
    id: AssociationBatchId,
    progress: Arc<BatchProgress>,
    next_input_ordinal: Cell<usize>,
}

impl AssociationSubmission {
    pub(super) fn recording(&self) -> RecordingArrival {
        self.progress.recordings.fetch_add(1, Ordering::Relaxed);
        let ordinal = self.next_ordinal();
        RecordingArrival {
            batch: self.id,
            ordinal,
            progress: Arc::clone(&self.progress),
        }
    }

    pub(super) fn log(&self) -> LogArrival {
        self.progress.logs.fetch_add(1, Ordering::Relaxed);
        let ordinal = self.next_ordinal();
        LogArrival {
            batch: self.id,
            ordinal,
            progress: Arc::clone(&self.progress),
        }
    }

    fn next_ordinal(&self) -> ArrivalOrdinal {
        let ordinal = self.next_input_ordinal.get();
        self.next_input_ordinal.set(ordinal + 1);
        ArrivalOrdinal(ordinal)
    }
}

impl Drop for AssociationSubmission {
    fn drop(&mut self) {
        self.progress.submitted.store(true, Ordering::Release);
    }
}

pub(super) struct SessionOpenWait {
    batch: AssociationBatchId,
    progress: Arc<BatchProgress>,
}

impl Drop for SessionOpenWait {
    fn drop(&mut self) {
        self.progress
            .session_waiting
            .store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ArrivalOrdinal(usize);

struct ArrivalCandidate {
    recording: LoadedFileId,
    ordinal: ArrivalOrdinal,
}

struct SessionOpenOutcomes {
    session: Uuid,
    files: Vec<OpenedFile>,
}

impl SessionOpenOutcomes {
    fn set_state(&mut self, ordinal: ArrivalOrdinal, state: OpenedFileState) {
        if let Some(file) = self.files.get_mut(ordinal.0) {
            file.state = state;
        }
    }
}

struct BatchState {
    initial_candidates: Vec<LoadedFileId>,
    arrival_candidates: Vec<ArrivalCandidate>,
    logs: Vec<LoadedLogId>,
    progress: Arc<BatchProgress>,
    session_outcomes: Option<SessionOpenOutcomes>,
}

impl BatchState {
    fn ordered_candidates(&self) -> Vec<LoadedFileId> {
        let mut arrivals: Vec<_> = self.arrival_candidates.iter().collect();
        arrivals.sort_by_key(|candidate| candidate.ordinal);
        let mut candidates = self.initial_candidates.clone();
        for candidate in arrivals {
            if !candidates.contains(&candidate.recording) {
                candidates.push(candidate.recording);
            }
        }
        candidates
    }
}

#[derive(Default)]
struct BatchRegistry {
    batches: BTreeMap<AssociationBatchId, BatchState>,
    next_id: u64,
}

#[derive(Default)]
pub(super) struct AssociationBatches(BatchRegistry);

#[derive(Debug)]
pub enum RecordingOperationOrigin {
    Arrival(RecordingArrival),
    HistoryWindow(HistoryOpenRequestId),
    Independent,
    Retry(LoadRetryAttempt),
    SessionHistory(HistoryOpenId),
}

impl RecordingOperationOrigin {
    pub(super) fn history_window(&self) -> Option<HistoryOpenRequestId> {
        match self {
            Self::HistoryWindow(id) => Some(*id),
            _ => None,
        }
    }

    pub(super) fn session_history(&self) -> Option<HistoryOpenId> {
        match self {
            Self::SessionHistory(id) => Some(*id),
            _ => None,
        }
    }
}

/// The app transfers each recording operation through screening, prompts and loading.
/// Dropping an operation completes it on success, failure or cancellation.
#[derive(Debug)]
pub struct RecordingArrival {
    batch: AssociationBatchId,
    ordinal: ArrivalOrdinal,
    progress: Arc<BatchProgress>,
}

impl Drop for RecordingArrival {
    fn drop(&mut self) {
        let previous = self.progress.recordings.fetch_sub(1, Ordering::Release);
        debug_assert!(previous > 0);
    }
}

#[derive(Debug)]
pub(super) struct LogArrival {
    batch: AssociationBatchId,
    ordinal: ArrivalOrdinal,
    progress: Arc<BatchProgress>,
}

impl Drop for LogArrival {
    fn drop(&mut self) {
        let previous = self.progress.logs.fetch_sub(1, Ordering::Release);
        debug_assert!(previous > 0);
    }
}

impl AssociationBatches {
    pub(super) fn begin_submission(
        &mut self,
        candidates: impl Iterator<Item = LoadedFileId>,
    ) -> AssociationSubmission {
        let progress = Arc::new(BatchProgress::default());
        self.insert_batch(candidates.collect(), progress, None)
    }

    pub(super) fn begin_session_submission(
        &mut self,
        session: Uuid,
        paths: Vec<PathBuf>,
    ) -> (AssociationSubmission, SessionOpenWait, Vec<OpenedFile>) {
        let progress = Arc::new(BatchProgress {
            session_waiting: AtomicBool::new(true),
            ..BatchProgress::default()
        });
        let files: Vec<OpenedFile> = paths
            .into_iter()
            .map(|path| OpenedFile {
                path,
                state: OpenedFileState::Pending,
            })
            .collect();
        let submission = self.insert_batch(
            Vec::new(),
            Arc::clone(&progress),
            Some(SessionOpenOutcomes {
                session,
                files: files.clone(),
            }),
        );
        let wait = SessionOpenWait {
            batch: submission.id,
            progress,
        };
        (submission, wait, files)
    }

    pub(super) fn set_initial_candidates(
        &mut self,
        submission: &AssociationSubmission,
        candidates: impl Iterator<Item = LoadedFileId>,
    ) {
        self.batch_for_live_arrival_mut(submission.id)
            .initial_candidates = candidates.collect();
    }

    pub(super) fn register_log(&mut self, arrival: &LogArrival, log: LoadedLogId) {
        let batch = self.batch_for_live_arrival_mut(arrival.batch);
        if !batch.logs.contains(&log) {
            batch.logs.push(log);
        }
    }

    pub(super) fn record_log_loaded(&mut self, arrival: &LogArrival) {
        self.set_session_outcome(
            arrival.batch,
            arrival.ordinal,
            OpenedFileState::Loaded { recording: None },
        );
    }

    pub(super) fn record_log_failed(&mut self, arrival: &LogArrival, code: ErrorCode) {
        self.set_session_outcome(
            arrival.batch,
            arrival.ordinal,
            OpenedFileState::Failed { code },
        );
    }

    pub(super) fn register_recording(&mut self, arrival: &RecordingArrival, id: LoadedFileId) {
        let batch = self.batch_for_live_arrival_mut(arrival.batch);
        batch.arrival_candidates.push(ArrivalCandidate {
            recording: id,
            ordinal: arrival.ordinal,
        });
        if let Some(outcomes) = &mut batch.session_outcomes {
            outcomes.set_state(
                arrival.ordinal,
                OpenedFileState::Loaded {
                    recording: Some(RecordingReference {
                        session: outcomes.session,
                        number: id.into(),
                    }),
                },
            );
        }
    }

    pub(super) fn record_recording_awaiting_history_decision(
        &mut self,
        arrival: &RecordingArrival,
    ) {
        self.set_session_outcome(
            arrival.batch,
            arrival.ordinal,
            OpenedFileState::AwaitingHistoryDecision,
        );
    }

    pub(super) fn record_recording_failed(&mut self, arrival: &RecordingArrival, code: ErrorCode) {
        self.set_session_outcome(
            arrival.batch,
            arrival.ordinal,
            OpenedFileState::Failed { code },
        );
    }

    pub(super) fn ready_logs(
        &mut self,
        pending: &[LoadedLogId],
    ) -> Vec<(LoadedLogId, Vec<LoadedFileId>)> {
        let registry = &mut self.0;
        let mut ready = Vec::new();
        for batch in registry.batches.values_mut() {
            batch.logs.retain(|id| pending.contains(id));
            if batch.progress.submitted.load(Ordering::Acquire)
                && batch.progress.recordings.load(Ordering::Acquire) == 0
            {
                for id in pending.iter().filter(|id| batch.logs.contains(id)) {
                    ready.push((*id, batch.ordered_candidates()));
                }
            }
        }
        registry.batches.retain(|_, batch| {
            !batch.progress.submitted.load(Ordering::Acquire)
                || batch.progress.session_waiting.load(Ordering::Acquire)
                || !batch.logs.is_empty()
                || batch.progress.recordings.load(Ordering::Acquire) > 0
                || batch.progress.logs.load(Ordering::Acquire) > 0
        });
        ready
    }

    pub(super) fn session_open_files(&self, wait: &SessionOpenWait) -> Vec<OpenedFile> {
        self.0
            .batches
            .get(&wait.batch)
            .and_then(|batch| batch.session_outcomes.as_ref())
            .map(|outcomes| outcomes.files.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn is_empty_for_test(&self) -> bool {
        self.0.batches.is_empty()
    }

    #[cfg(test)]
    pub(super) fn has_recording_work(&self) -> bool {
        self.0
            .batches
            .values()
            .any(|batch| batch.progress.recordings.load(Ordering::Acquire) > 0)
    }

    fn insert_batch(
        &mut self,
        initial_candidates: Vec<LoadedFileId>,
        progress: Arc<BatchProgress>,
        session_outcomes: Option<SessionOpenOutcomes>,
    ) -> AssociationSubmission {
        let id = AssociationBatchId(self.0.next_id);
        self.0.next_id += 1;
        self.0.batches.insert(
            id,
            BatchState {
                initial_candidates,
                arrival_candidates: Vec::new(),
                logs: Vec::new(),
                progress: Arc::clone(&progress),
                session_outcomes,
            },
        );
        AssociationSubmission {
            id,
            progress,
            next_input_ordinal: Cell::new(0),
        }
    }

    fn set_session_outcome(
        &mut self,
        batch: AssociationBatchId,
        ordinal: ArrivalOrdinal,
        state: OpenedFileState,
    ) {
        if let Some(outcomes) = &mut self.batch_for_live_arrival_mut(batch).session_outcomes {
            outcomes.set_state(ordinal, state);
        }
    }

    #[expect(
        clippy::panic,
        reason = "a missing batch for a live arrival token is an internal logic error"
    )]
    fn batch_for_live_arrival_mut(&mut self, id: AssociationBatchId) -> &mut BatchState {
        self.0
            .batches
            .get_mut(&id)
            .unwrap_or_else(|| panic!("a live arrival token must keep its association batch alive"))
    }
}

#[cfg(test)]
mod tests {
    use gt_loaded_files::{FileHistory, LoadedFiles};
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::loose_log(false)]
    #[case::recording(true)]
    #[should_panic(expected = "a live arrival token must keep its association batch alive")]
    fn registration_panics_when_a_live_arrival_has_no_batch(#[case] recording: bool) {
        let mut batches = AssociationBatches::default();
        let submission = batches.begin_submission(std::iter::empty());
        let log = submission.log();
        let arrival = submission.recording();
        drop(submission);
        batches.0.batches.clear();
        if recording {
            let mut files = LoadedFiles::new();
            files.push(
                gt_test_utils::loaded_file_with_tracks(Vec::new()),
                FileHistory::None,
            );
            let id = files
                .view()
                .entries()
                .next()
                .expect("loaded recording")
                .id();
            batches.register_recording(&arrival, id);
        } else {
            batches.register_log(&log, LoadedLogId::new(0));
        }
    }

    #[test]
    fn dropping_an_empty_submission_removes_its_registry_entry() {
        let mut batches = AssociationBatches::default();
        let batch = batches.begin_submission(std::iter::empty());
        assert!(batches.ready_logs(&[]).is_empty());
        assert_eq!(batches.0.batches.len(), 1);
        drop(batch);
        assert!(batches.ready_logs(&[]).is_empty());
        assert!(batches.0.batches.is_empty());
    }

    #[test]
    fn submitted_batches_resolve_after_recording_operations_complete() {
        let mut batches = AssociationBatches::default();
        let batch = batches.begin_submission(std::iter::empty());
        let log = batch.log();
        let recording = batch.recording();
        let id = LoadedLogId::new(0);
        batches.register_log(&log, id);
        assert_eq!(batches.ready_logs(&[id]), Vec::new());
        drop(batch);
        assert_eq!(batches.ready_logs(&[id]), Vec::new());
        drop(recording);
        assert_eq!(batches.ready_logs(&[id]), vec![(id, Vec::new())]);
        assert!(batches.ready_logs(&[]).is_empty());
        assert_eq!(batches.0.batches.len(), 1);
        drop(log);
        assert!(batches.ready_logs(&[]).is_empty());
        assert!(batches.0.batches.is_empty());
    }

    #[rstest]
    fn repeated_recording_results_use_the_first_submission_ordinal(
        #[values(true, false)] reverse_completions: bool,
    ) {
        let mut files = LoadedFiles::new();
        for _ in 0..3 {
            files.push(
                gt_test_utils::loaded_file_with_tracks(Vec::new()),
                FileHistory::None,
            );
        }
        let ids: Vec<_> = files.view().entries().map(|entry| entry.id()).collect();
        let initial = *ids.first().expect("initial file");
        let first_arrival = *ids.get(2).expect("first arriving file");
        let second_arrival = *ids.get(1).expect("second arriving file");
        let mut batches = AssociationBatches::default();
        let batch = batches.begin_submission(std::iter::once(initial));
        let log = batch.log();
        let id = LoadedLogId::new(0);
        batches.register_log(&log, id);
        let mut arrivals = vec![
            (batch.recording(), first_arrival),
            (batch.recording(), second_arrival),
            (batch.recording(), first_arrival),
            (batch.recording(), initial),
        ];
        drop(batch);
        if reverse_completions {
            arrivals.reverse();
        }
        for (arrival, recording) in arrivals {
            batches.register_recording(&arrival, recording);
        }
        assert_eq!(
            batches.ready_logs(&[id]),
            vec![(id, vec![initial, first_arrival, second_arrival])]
        );
    }

    #[test]
    fn a_completed_batch_resolves_while_another_batch_has_recording_work() {
        let mut batches = AssociationBatches::default();
        let first = batches.begin_submission(std::iter::empty());
        let first_log = first.log();
        let first_recording = first.recording();
        let later = batches.begin_submission(std::iter::empty());
        let later_log = later.log();
        let later_recording = later.recording();
        let first_id = LoadedLogId::new(0);
        let later_id = LoadedLogId::new(1);
        batches.register_log(&first_log, first_id);
        batches.register_log(&later_log, later_id);
        drop(first);
        drop(later);
        drop(first_log);
        drop(later_log);
        drop(first_recording);
        assert_eq!(
            batches.ready_logs(&[later_id, first_id]),
            vec![(first_id, Vec::new())]
        );
        drop(later_recording);
        assert_eq!(
            batches.ready_logs(&[later_id]),
            vec![(later_id, Vec::new())]
        );
        assert!(batches.ready_logs(&[]).is_empty());
        assert!(batches.0.batches.is_empty());
    }
}
