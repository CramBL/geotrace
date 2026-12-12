use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use gt_session_bridge::test_util::TestSessionReply;
use gt_session_bridge::{
    ErrorCode, ListRecordings, MAX_DEFERRED_OPERATION_REPLIES, ManageRecordings, OpenedFile,
    OpenedFileState, RecordingReference, Reply, Request,
};
use gt_store::{HistoryAccess, ReadOnlyHistoryDatabase as _, RecordingsHandle, Store};
use uuid::Uuid;

use crate::app::history_db::HistoryWorker;
use crate::app::session_bridge::SessionBridge;
use crate::app::test_util::{harness, recordings, session};
use crate::app::{App, ui_tests};

#[test]
fn session_files_use_the_desktop_loader_and_keep_recording_history() {
    let dir = tempfile::tempdir().unwrap();
    let recording = dir.path().join("ride.GTD");
    let log = dir.path().join("service.LoG");
    fs::write(&recording, recordings::sample_bytes()).unwrap();
    fs::write(&log, "2026-02-01 14:00:01 host service[1]: ready\n").unwrap();
    let store = Store::open_in(dir.path());
    let (mut harness, databases) = harness::app_with_the_databases_still_opening(&[]);
    let opened = harness::storage_opened_in_without_archives(
        &store,
        &harness.ctx,
        &harness.state().pending_writes,
    );

    let open = self::open_paths(vec![recording.clone(), log.clone(), recording.clone()]);
    let mut reply = session::begin(&mut harness, open);
    assert_eq!(reply.try_recv().unwrap(), None);
    assert!(harness.state().loader.loading_jobs.is_empty());
    databases.send(opened).unwrap();
    let Reply::FilesOpened { files } = self::wait_for_reply(&mut harness, &mut reply) else {
        panic!("expected opened file outcomes");
    };
    let [recording_outcome, log_outcome] = files.as_slice() else {
        panic!("expected one outcome per opened file, got {files:?}");
    };
    assert_eq!(recording_outcome.path, recording);
    assert_eq!(log_outcome.path, log);
    assert!(
        files
            .iter()
            .all(|outcome| !matches!(outcome.state, OpenedFileState::Failed { .. })),
        "one of the files failed to load: {files:?}"
    );
    // A file still loading when the open's wait expired reports `Pending`, and
    // the app finishes loading it afterwards.
    let reference = self::loaded_recording_reference_once_the_open_finished(&mut harness);
    self::assert_the_final_state_or_pending(
        recording_outcome,
        OpenedFileState::Loaded {
            recording: Some(reference),
        },
    );
    self::assert_the_final_state_or_pending(
        log_outcome,
        OpenedFileState::Loaded { recording: None },
    );
    assert_eq!(harness.state().logs.len(), 1);
    assert!(harness.state().log_viewer.open);
    assert_eq!(
        session::execute(&mut harness, self::unload(vec![reference, reference])),
        Reply::RecordingsUnloaded {
            unloaded_recordings: 1
        }
    );
    assert!(self::loaded_recordings(&mut harness).is_empty());
    {
        let _access = HistoryAccess::lock();
        let db = store.open_recordings_read_only().unwrap().unwrap();
        assert_eq!(db.list_recordings().unwrap().len(), 1);
    }
    assert!(recording.is_file());

    self::assert_the_reopened_recording_awaits_the_history_decision(&mut harness, &recording);
}

#[test]
fn invalid_file_batches_admit_no_loads_and_shutdown_rejects_new_commands() {
    let mut harness = ui_tests::app_with_a_recording();
    let dir = tempfile::tempdir().unwrap();
    let valid = dir.path().join("ride.gtd");
    let original_notices = harness.state().toasts.len();
    for (invalid, error) in [
        (
            PathBuf::from("relative.log"),
            ErrorCode::InvalidLocalFilePath,
        ),
        #[cfg(windows)]
        (
            PathBuf::from(r"\\host\share\receiver.log"),
            ErrorCode::InvalidLocalFilePath,
        ),
        #[cfg(windows)]
        (
            PathBuf::from(r"\\.\receiver.log"),
            ErrorCode::InvalidLocalFilePath,
        ),
        (
            dir.path().join("invalid\0.log"),
            ErrorCode::InvalidLocalFilePath,
        ),
        (
            dir.path().join("notes.txt"),
            ErrorCode::UnsupportedFileExtension,
        ),
    ] {
        let request = self::open_paths(vec![valid.clone(), invalid]);
        assert_eq!(session::execute(&mut harness, request), Reply::from(error));
        assert!(harness.state().loader.loading_jobs.is_empty());
        assert_eq!(harness.state().toasts.len(), original_notices);
    }
    let reference = self::loaded_recordings(&mut harness)[0];
    harness.state_mut().begin_shutdown();
    for request in [self::open_paths(vec![valid]), self::unload(vec![reference])] {
        assert_eq!(
            session::execute(&mut harness, request),
            Reply::from(ErrorCode::ShuttingDown)
        );
    }
    assert_eq!(self::loaded_recordings(&mut harness), [reference]);
}

#[test]
fn failed_file_opens_report_per_input_error_codes_and_desktop_failures() {
    let mut harness = ui_tests::app_with_a_recording();
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.log");
    let corrupt_gtd = dir.path().join("corrupt.gtd");
    let empty_log = dir.path().join("empty.log");
    let unrecognized_log = dir.path().join("unrecognized.log");
    fs::write(&corrupt_gtd, b"not a gtd recording").unwrap();
    fs::write(&empty_log, "").unwrap();
    fs::write(&unrecognized_log, "plain text without timestamps\n").unwrap();

    let mut reply = session::begin(
        &mut harness,
        self::open_paths(vec![
            missing.clone(),
            corrupt_gtd.clone(),
            empty_log.clone(),
            unrecognized_log.clone(),
        ]),
    );
    assert_eq!(
        self::wait_for_reply(&mut harness, &mut reply),
        Reply::FilesOpened {
            files: vec![
                OpenedFile {
                    path: missing,
                    state: OpenedFileState::Failed {
                        code: ErrorCode::FileNotFound,
                    },
                },
                OpenedFile {
                    path: corrupt_gtd,
                    state: OpenedFileState::Failed {
                        code: ErrorCode::UnsupportedRecording,
                    },
                },
                OpenedFile {
                    path: empty_log,
                    state: OpenedFileState::Failed {
                        code: ErrorCode::EmptyLogFile,
                    },
                },
                OpenedFile {
                    path: unrecognized_log,
                    state: OpenedFileState::Failed {
                        code: ErrorCode::UnrecognizedLogFormat,
                    },
                },
            ],
        }
    );
    assert!(!harness.state().load_failures.is_empty());
    assert!(harness.state().logs.is_empty());
}

#[cfg(unix)]
#[test]
fn a_separator_spelling_does_not_skip_the_file_path() {
    let mut harness = ui_tests::app_with_a_recording();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("receiver.log");
    fs::write(&log, "2026-02-01 14:00:01 host service[1]: ready\n").unwrap();
    let mut with_separator = log.as_os_str().to_owned();
    with_separator.push("/");
    let with_separator = PathBuf::from(with_separator);
    let request = self::open_paths(vec![with_separator.clone(), log.clone()]);
    let mut reply = session::begin(&mut harness, request);
    assert_eq!(
        self::wait_for_reply(&mut harness, &mut reply),
        Reply::FilesOpened {
            files: vec![
                OpenedFile {
                    path: with_separator,
                    state: OpenedFileState::Failed {
                        code: ErrorCode::UnreadableFile,
                    },
                },
                OpenedFile {
                    path: log,
                    state: OpenedFileState::Loaded { recording: None },
                },
            ],
        }
    );
    assert_eq!(harness.state().logs.len(), 1);
    assert!(!harness.state().load_failures.is_empty());
}

#[test]
fn saturated_file_opens_reply_immediately_with_pending_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pending.gtd");
    let (mut harness, _databases) = harness::app_with_the_databases_still_opening(&[]);
    let request = self::open_paths(vec![path.clone()]);
    let waiting: [_; MAX_DEFERRED_OPERATION_REPLIES] = std::array::from_fn(|_| {
        let mut reply = session::begin(&mut harness, request.clone());
        assert_eq!(reply.try_recv().unwrap(), None);
        reply
    });
    assert_eq!(
        harness.state().session_operation_replies.waiting_count(),
        MAX_DEFERRED_OPERATION_REPLIES
    );
    let mut saturated = session::begin(&mut harness, request);
    assert_eq!(
        saturated.try_recv().unwrap(),
        Some(Reply::FilesOpened {
            files: vec![OpenedFile {
                path,
                state: OpenedFileState::Pending,
            }],
        })
    );
    drop(waiting);
}

#[test]
fn a_file_open_wait_publishes_completed_inputs_before_expiring_with_pending_ones() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("service.log");
    let recording = dir.path().join("slow.gtd");
    let bytes = recordings::sample_bytes();
    fs::write(&log, "2026-02-01 14:00:01 host service[1]: ready\n").unwrap();
    fs::write(&recording, &bytes).unwrap();
    let store = Store::open_in(dir.path());
    {
        let mut db = store.open_recordings().unwrap();
        recordings::insert_recording_as_one_whole_file_track(&mut db, "slow", &bytes);
    }
    let mut harness = ui_tests::app_with_a_recording();
    let worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(store.open_recordings().unwrap()),
        harness.ctx.clone(),
        harness.state().pending_writes.clone(),
    );
    harness.state_mut().install_history_worker(worker);
    let request = self::open_paths(vec![log.clone(), recording.clone()]);
    let mut admitted_at = None;
    let reply = {
        let _access = HistoryAccess::lock();
        session::exchange_queued_request(&mut harness, &request, |harness, _| {
            let app = harness.state_mut();
            let SessionBridge::Running(server) = &mut app.session_bridge else {
                panic!("expected a running bridge");
            };
            let exchange = server.receive().unwrap();
            admitted_at = Some(Instant::now());
            app.respond_to_session_exchange(exchange);
            self::wait_without_painting(harness, |app| app.logs.len() == 1);
            harness::step_minimized_logic(harness);
        })
    };
    assert!(admitted_at.unwrap().elapsed() >= Duration::from_secs(1));
    assert_eq!(
        reply,
        Reply::FilesOpened {
            files: vec![
                OpenedFile {
                    path: log,
                    state: OpenedFileState::Loaded { recording: None },
                },
                OpenedFile {
                    path: recording,
                    state: OpenedFileState::Pending,
                },
            ],
        }
    );
}

#[test]
fn an_invalid_unload_batch_leaves_all_recordings_and_their_references_in_place() {
    let mut harness = ui_tests::harness_with_three_files_loaded();
    let original = self::loaded_recordings(&mut harness);
    let first = original[0];
    for (invalid, error) in [
        (
            RecordingReference {
                number: u64::MAX,
                ..first
            },
            ErrorCode::RecordingNotFound,
        ),
        (
            RecordingReference {
                session: Uuid::from_u128(99),
                ..first
            },
            ErrorCode::StaleSession,
        ),
    ] {
        assert_eq!(
            session::execute(&mut harness, self::unload(vec![first, invalid])),
            Reply::from(error)
        );
        assert_eq!(self::loaded_recordings(&mut harness), original);
    }
    assert_eq!(
        session::execute(&mut harness, self::unload(vec![first])),
        Reply::RecordingsUnloaded {
            unloaded_recordings: 1
        }
    );
    assert_eq!(self::loaded_recordings(&mut harness), original[1..]);
}

fn open_paths(paths: Vec<PathBuf>) -> Request {
    Request::ManageRecordings(ManageRecordings::Open {
        paths: paths.try_into().unwrap(),
    })
}

fn unload(recordings: Vec<RecordingReference>) -> Request {
    Request::ManageRecordings(ManageRecordings::Unload {
        recordings: recordings.try_into().unwrap(),
    })
}

fn loaded_recordings(harness: &mut Harness<'_, App>) -> Vec<RecordingReference> {
    let reply = session::execute(
        harness,
        Request::ListRecordings(ListRecordings {
            after: None,
            limit: None,
        }),
    );
    let Reply::Recordings { page } = reply else {
        panic!("expected loaded recordings, received {reply:?}");
    };
    page.recordings
        .into_iter()
        .map(|recording| recording.id)
        .collect()
}

fn assert_the_reopened_recording_awaits_the_history_decision(
    harness: &mut Harness<'_, App>,
    recording: &Path,
) {
    let mut reopen = session::begin(harness, self::open_paths(vec![recording.to_path_buf()]));
    let Reply::FilesOpened { files } = self::wait_for_reply(harness, &mut reopen) else {
        panic!("expected opened file outcomes");
    };
    let [reopened] = files.as_slice() else {
        panic!("expected one outcome for the reopened file, got {files:?}");
    };
    assert_eq!(reopened.path, recording);
    match reopened.state {
        OpenedFileState::AwaitingHistoryDecision => {}
        OpenedFileState::Pending => {
            self::wait_without_painting(harness, |app| {
                app.pending_recordings_already_in_history.is_some()
            });
        }
        state => panic!("the reopened recording reported {state:?}"),
    }
    assert!(
        harness
            .state()
            .pending_recordings_already_in_history
            .is_some()
    );
    assert!(self::loaded_recordings(harness).is_empty());
}

fn loaded_recording_reference_once_the_open_finished(
    harness: &mut Harness<'_, App>,
) -> RecordingReference {
    self::wait_without_painting(harness, |app| {
        app.loader.loading_jobs.is_empty()
            && app.logs.len() == 1
            && app.shared.borrow().loaded_files.len() == 1
    });
    let recordings = self::loaded_recordings(harness);
    let [reference] = recordings.as_slice() else {
        panic!("expected one loaded recording, got {recordings:?}");
    };
    *reference
}

fn assert_the_final_state_or_pending(outcome: &OpenedFile, expected: OpenedFileState) {
    match &outcome.state {
        OpenedFileState::Pending => {}
        state => assert_eq!(
            state,
            &expected,
            "the file {} reported {state:?}",
            outcome.path.display()
        ),
    }
}

fn wait_for_reply(harness: &mut Harness<'_, App>, reply: &mut TestSessionReply) -> Reply {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = reply.try_recv().unwrap() {
            return result;
        }
        assert!(Instant::now() < deadline, "recording operation timed out");
        harness::step_minimized_logic(harness);
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_without_painting(harness: &mut Harness<'_, App>, ready: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(harness.state()) {
        assert!(Instant::now() < deadline, "recording operation timed out");
        harness::step_minimized_logic(harness);
        thread::sleep(Duration::from_millis(5));
    }
}
