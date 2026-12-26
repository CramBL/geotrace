use std::io;
use std::sync::Arc;

use egui::{Event, Key, Role, Shape};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use egui_phosphor::regular::{PENCIL_SIMPLE as ICON_PENCIL_SIMPLE, WARNING as ICON_WARNING};
use gt_loader::LoadError;
use gt_side_panel::NodeKey;
use gt_store::{
    DatabaseRef, DbError, HistoryAccess, HistoryDatabase as _, Recordings, Store,
    StoredSegmentation, TrackRange, TrackState,
};
use gt_test_utils::{By, HarnessInteraction as _};
use gt_types::FileIdx;
use rstest::rstest;
use tempfile::TempDir;

use super::App;
use crate::app::association_batches::RecordingOperationOrigin;
use crate::app::history::{
    self, ALREADY_LOADED_HOVER, AWAITING_CHOICE_LABEL, DELETE_RECORDING_WINDOW_TITLE,
    HISTORY_TABLE_FOCUS_ID, HISTORY_TABLE_LABEL, LOADED_LABEL, OPEN_FAILED_ACCESSIBLE_PREFIX,
    OPEN_RECORDING_LABEL, OPENING_RECORDING_LABEL, RENAME_IDENTITY_LABEL, RETRY_LABEL,
};
use crate::app::history_db::{HistoryWorker, Response, UNAVAILABLE_DATABASE_MESSAGE};
use crate::app::load_failures::{LoadFailure, LoadFailureCause, LoadSource};
use crate::app::loader::LoadedRecordingPlacement;
use crate::app::recording_from_disk::LOAD_FROM_DISK_LABEL;
use crate::app::test_util::harness::TestDroppedFile;
use crate::app::test_util::{harness, recordings};

fn insert_recording(
    db: &mut Recordings,
    identity: &str,
    bytes: &[u8],
    segmentation: StoredSegmentation,
) -> DatabaseRef {
    let meta = gt_store::extract_meta(bytes).expect("recording metadata");
    let tracks = [TrackRange {
        start: 0,
        end: meta.nav_point_count,
        state: TrackState::Live,
    }];
    db.insert(identity, &meta, &tracks, segmentation, bytes)
        .expect("insert recording")
}

fn seed_two_recordings_app(
    segmentation: StoredSegmentation,
) -> (Harness<'static, App>, TempDir, DatabaseRef, DatabaseRef) {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = Store::open_in(dir.path());
    let mut db = Recordings::open_or_create(&store.recordings_path()).expect("open db");
    let alpha_ref = insert_recording(
        &mut db,
        "auto:alpha.gtd",
        &recordings::bytes_starting_at(1_748_000_000, 12),
        segmentation,
    );
    let beta_ref = insert_recording(
        &mut db,
        "auto:beta.gtd",
        &recordings::bytes_starting_at(1_748_005_000, 14),
        segmentation,
    );
    drop(db);

    let (mut app, databases) = harness::app_with_the_databases_still_opening(&[]);
    app.step();
    harness::send_open_storage_and_step(&mut app, &databases, &store);
    open_history_and_wait_for_rows(&mut app, &["alpha.gtd", "beta.gtd"]);
    (app, dir, alpha_ref, beta_ref)
}

fn open_history_and_wait_for_rows(app: &mut Harness<'_, App>, names: &[&str]) {
    app.state_mut().set_history_window_open(true);
    let listed = app.step_until(|app| {
        let Some(window) = app.query_by_role_and_label(Role::Window, "History") else {
            return false;
        };
        names
            .iter()
            .all(|name| window.query_by_label_contains(name).is_some())
    });
    assert!(listed, "expected History rows {names:?} to appear");
    app.run_steps(4);
}

fn history_open_buttons_in_row_order(app: &Harness<'_, App>) -> Vec<egui::Pos2> {
    let window = app.get_by_role_and_label(Role::Window, "History");
    let mut centers: Vec<egui::Pos2> = window
        .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
        .map(|node| node.rect().center())
        .collect();
    centers.sort_by(|a, b| a.y.total_cmp(&b.y));
    centers
}

#[test]
fn repeated_open_activation_queues_one_request_per_recording_while_other_rows_stay_usable() {
    let (mut app, _dir, alpha_ref, beta_ref) = seed_two_recordings_app(recordings::segmentation());
    let open_buttons = history_open_buttons_in_row_order(&app);
    assert_eq!(open_buttons.len(), 2);

    {
        let _lock = HistoryAccess::lock();
        app.click_at(open_buttons[0]);
        app.run_steps(2);

        let first_request = app
            .state()
            .history_opens
            .active_request_for(&beta_ref)
            .expect("newest row entered Opening");
        assert_eq!(
            app.get_by_role_and_label(Role::Window, "History")
                .query_all(
                    By::new()
                        .role(Role::ProgressIndicator)
                        .label(OPENING_RECORDING_LABEL)
                )
                .count(),
            1
        );

        app.state_mut()
            .open_history_recording_from_window(beta_ref.clone());
        assert_eq!(
            app.state().history_opens.active_request_for(&beta_ref),
            Some(first_request)
        );

        app.get_by_role_and_label(Role::Window, "History")
            .get_by_role_and_label(Role::Button, OPEN_RECORDING_LABEL)
            .click();
        app.run_steps(2);
        assert!(
            app.state()
                .history_opens
                .active_request_for(&alpha_ref)
                .is_some()
        );
        assert_eq!(
            app.get_by_role_and_label(Role::Window, "History")
                .query_all(
                    By::new()
                        .role(Role::ProgressIndicator)
                        .label(OPENING_RECORDING_LABEL)
                )
                .count(),
            2
        );
    }

    assert!(app.step_until(|app| app.state().shared.borrow().loaded_files.len() == 2));
    app.run_steps(4);

    let history = app.get_by_role_and_label(Role::Window, "History");
    assert_eq!(
        history
            .query_all(By::new().role(Role::Button).label(LOADED_LABEL))
            .count(),
        2
    );
    let first_loaded = history
        .query_all(By::new().role(Role::Button).label(LOADED_LABEL))
        .next()
        .expect("loaded button");
    assert!(first_loaded.accesskit_node().is_disabled());
    let loaded_center = first_loaded.rect().center();
    app.hover_at_and_settle(loaded_center, 4);
    app.get_by_label(ALREADY_LOADED_HOVER);

    app.state_mut()
        .open_history_recording_from_window(alpha_ref);
    app.run_steps(2);
    assert_eq!(app.state().shared.borrow().loaded_files.len(), 2);
}

#[rstest]
#[case::use_stored("Use stored tracks")]
#[case::recalculate("Recalculate with current settings")]
fn history_open_tracks_resegment_prompts_cancellation_and_completion(#[case] choice_button: &str) {
    let (mut app, _dir, alpha_ref, beta_ref) = seed_two_recordings_app(StoredSegmentation {
        track_split_gap_us: 60_000_000,
        ..recordings::segmentation()
    });

    app.state_mut()
        .open_history_recording_from_window(alpha_ref.clone());
    app.state_mut()
        .open_history_recording_from_window(beta_ref.clone());

    assert!(app.step_until(|app| {
        app.state().pending_resegment.is_some() && app.state().queued_resegments.len() == 1
    }));
    app.run_steps(2);

    let history = app.get_by_role_and_label(Role::Window, "History");
    assert_eq!(
        history
            .query_all(By::new().role(Role::Button).label(AWAITING_CHOICE_LABEL))
            .count(),
        2
    );

    let first_prompt_ref = app
        .state()
        .pending_resegment
        .as_ref()
        .expect("first prompt")
        .track_snapshot
        .recording()
        .clone();
    let second_prompt_ref = if first_prompt_ref == alpha_ref {
        beta_ref.clone()
    } else {
        alpha_ref.clone()
    };

    app.get_by_role_and_label(Role::Window, "Track settings differ")
        .get_by_role_and_label(Role::Button, "Cancel")
        .click();
    app.run_steps(3);

    assert!(
        app.state()
            .history_opens
            .active_request_for(&first_prompt_ref)
            .is_none()
    );
    assert!(
        app.state()
            .history_opens
            .active_request_for(&second_prompt_ref)
            .is_some()
    );
    let history = app.get_by_role_and_label(Role::Window, "History");
    assert_eq!(
        history
            .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
            .count(),
        1
    );
    assert_eq!(
        history
            .query_all(By::new().role(Role::Button).label(AWAITING_CHOICE_LABEL))
            .count(),
        1
    );

    app.get_by_role_and_label(Role::Window, "Track settings differ")
        .get_by_role_and_label(Role::Button, choice_button)
        .click();
    app.step();

    assert!(app.step_until(|app| app.state().shared.borrow().loaded_files.len() == 1));
    app.run_steps(3);

    let history = app.get_by_role_and_label(Role::Window, "History");
    assert_eq!(
        history
            .query_all(By::new().role(Role::Button).label(LOADED_LABEL))
            .count(),
        1
    );
    assert_eq!(
        history
            .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
            .count(),
        1
    );

    history
        .get_by_role_and_label(Role::Button, OPEN_RECORDING_LABEL)
        .click();
    assert!(app.step_until(|app| app.state().pending_resegment.is_some()));
    app.get_by_role_and_label(Role::Window, "Track settings differ")
        .get_by_role_and_label(Role::Button, "Use stored tracks")
        .click();
    assert!(app.step_until(|app| app.state().shared.borrow().loaded_files.len() == 2));
}

#[derive(Clone, Copy)]
enum OpenFailureMode {
    DbRead,
    Loader,
    UnavailableWorker,
}

#[rstest]
#[case::db_read(OpenFailureMode::DbRead)]
#[case::loader(OpenFailureMode::Loader)]
#[case::unavailable_worker(OpenFailureMode::UnavailableWorker)]
fn history_open_failures_expose_retry_and_recover(#[case] mode: OpenFailureMode) {
    let (mut app, dir, alpha_ref, _beta_ref) = seed_two_recordings_app(recordings::segmentation());
    let store = Store::open_in(dir.path());

    let expected_error = match mode {
        OpenFailureMode::DbRead => {
            let _lock = HistoryAccess::lock();
            app.state_mut()
                .open_history_recording_from_window(alpha_ref.clone());
            let request = app
                .state()
                .history_opens
                .active_request_for(&alpha_ref)
                .expect("active db read");
            app.state_mut().handle_history_response(Response::Opened {
                origin: RecordingOperationOrigin::HistoryWindow(request),
                db_ref: alpha_ref.clone(),
                placement: LoadedRecordingPlacement::AddAnEntry,
                settings: None,
                result: Err(DbError::Busy),
            });
            DbError::Busy.to_string()
        }
        OpenFailureMode::Loader => {
            let _lock = HistoryAccess::lock();
            app.state_mut()
                .open_history_recording_from_window(alpha_ref.clone());
            let request = app
                .state()
                .history_opens
                .active_request_for(&alpha_ref)
                .expect("active read");
            app.state_mut().history_opens.begin_loading(request);
            let controlled = app.state_mut().loader.controlled_recording_load_for_test(
                "alpha.gtd",
                RecordingOperationOrigin::HistoryWindow(request),
            );
            app.state_mut()
                .open_history_recording_from_window(alpha_ref.clone());
            assert_eq!(
                app.state().history_opens.active_request_for(&alpha_ref),
                Some(request)
            );
            let failure = LoadFailure::new(
                LoadSource::StoredRecording(alpha_ref.clone()),
                LoadFailureCause::LoadRecording(Box::new(LoadError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "corrupt recording payload",
                )))),
            );
            let message = failure.cause.to_string();
            controlled(Err(failure));
            app.run_steps(2);
            message
        }
        OpenFailureMode::UnavailableWorker => {
            app.state_mut().history.disconnect_requests_for_test();
            app.state_mut()
                .open_history_recording_from_window(alpha_ref.clone());
            UNAVAILABLE_DATABASE_MESSAGE.to_owned()
        }
    };

    app.run_steps(3);
    assert!(app.state().load_failures.is_empty());
    assert_eq!(app.state().toasts.len(), 1);
    let expected_toast = format!("Failed to open alpha.gtd: {expected_error}");
    assert!(
        app.output().shapes.iter().any(|clipped| matches!(
            &clipped.shape,
            Shape::Text(text) if text.galley.text() == expected_toast
        )),
        "expected failure toast {expected_toast:?} in rendered shapes"
    );

    let history = app.get_by_role_and_label(Role::Window, "History");
    let failed_label = format!("{OPEN_FAILED_ACCESSIBLE_PREFIX}: {expected_error}");
    let failed_indicator = history.get_by_role_and_label(Role::Label, failed_label.as_str());
    let failed_center = failed_indicator.rect().center();
    app.hover_at_and_settle(failed_center, 4);
    app.get_by_label(expected_error.as_str());

    let retry_center = app
        .get_by_role_and_label(Role::Window, "History")
        .get_by_role_and_label(Role::Button, RETRY_LABEL)
        .rect()
        .center();
    app.hover_at_and_settle(retry_center, 4);
    app.get_by_label(history::retry_open_hover(&expected_error).as_str());

    let alpha_row_center = app
        .get_by_role_and_label(Role::Window, "History")
        .get_by_label("alpha.gtd")
        .rect()
        .center();
    app.hover_at_and_settle(alpha_row_center, 4);
    app.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    app.get_by_label(format!("{ICON_WARNING} {failed_label}").as_str());

    if matches!(mode, OpenFailureMode::UnavailableWorker) {
        let replacement = recordings::worker_on(&store.recordings_path());
        app.state_mut().history = replacement;
    }

    app.get_by_role_and_label(Role::Window, "History")
        .get_by_role_and_label(Role::Button, RETRY_LABEL)
        .click();
    assert!(app.step_until(|app| app.state().shared.borrow().loaded_files.len() == 1));
    app.run_steps(3);
    assert_eq!(
        app.get_by_role_and_label(Role::Window, "History")
            .query_all(By::new().role(Role::Button).label(LOADED_LABEL))
            .count(),
        1
    );
}

#[test]
fn replacing_history_worker_clears_inflight_opens_and_ignores_stale_results() {
    let (mut app, dir, alpha_ref, beta_ref) = seed_two_recordings_app(StoredSegmentation {
        track_split_gap_us: 60_000_000,
        ..recordings::segmentation()
    });
    let store = Store::open_in(dir.path());

    app.state_mut()
        .open_history_recording_from_window(beta_ref.clone());
    assert!(app.step_until(|app| app.state().pending_resegment.is_some()));

    let stale_request = {
        let _lock = HistoryAccess::lock();
        app.state_mut()
            .open_history_recording_from_window(alpha_ref.clone());
        app.run_steps(2);
        app.state()
            .history_opens
            .active_request_for(&alpha_ref)
            .expect("alpha opening")
    };

    let stale_load = app.state_mut().loader.controlled_recording_load_for_test(
        "alpha.gtd",
        RecordingOperationOrigin::HistoryWindow(stale_request),
    );

    let replacement = recordings::worker_on(&store.recordings_path());
    app.state_mut().install_history_worker(replacement);

    assert!(app.state().pending_resegment.is_none());
    assert!(app.state().queued_resegments.is_empty());
    assert!(
        app.state()
            .history_opens
            .active_request_for(&alpha_ref)
            .is_none()
    );
    assert!(
        app.state()
            .history_opens
            .active_request_for(&beta_ref)
            .is_none()
    );

    app.state_mut().handle_history_response(Response::Opened {
        origin: RecordingOperationOrigin::HistoryWindow(stale_request),
        db_ref: alpha_ref.clone(),
        placement: LoadedRecordingPlacement::AddAnEntry,
        settings: None,
        result: Err(DbError::Busy),
    });
    stale_load(Ok(recordings::recording_outcome("alpha.gtd")));
    app.run_steps(3);
    assert_eq!(app.state().shared.borrow().loaded_files.len(), 0);

    open_history_and_wait_for_rows(&mut app, &["alpha.gtd", "beta.gtd"]);
    let history = app.get_by_role_and_label(Role::Window, "History");
    assert_eq!(
        history
            .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
            .count(),
        2
    );

    app.state_mut()
        .install_history_worker(HistoryWorker::disabled());
    app.state_mut()
        .open_history_recording_from_window(alpha_ref);
    assert!(app.state().shared.borrow().loaded_files.is_empty());
}

#[test]
fn history_open_state_survives_closing_and_reopening_history() {
    let (mut app, _dir, alpha_ref, _beta_ref) = seed_two_recordings_app(StoredSegmentation {
        track_split_gap_us: 60_000_000,
        ..recordings::segmentation()
    });

    {
        let _lock = HistoryAccess::lock();
        app.state_mut()
            .open_history_recording_from_window(alpha_ref.clone());
        app.run_steps(2);
        app.state_mut().set_history_window_open(false);
        app.run_steps(2);
        open_history_and_wait_for_rows(&mut app, &["alpha.gtd", "beta.gtd"]);
        let history = app.get_by_role_and_label(Role::Window, "History");
        assert_eq!(
            history
                .query_all(
                    By::new()
                        .role(Role::ProgressIndicator)
                        .label(OPENING_RECORDING_LABEL)
                )
                .count(),
            1
        );
        app.state_mut().set_history_window_open(false);
        app.run_steps(2);
    }

    assert!(app.step_until(|app| app.state().pending_resegment.is_some()));
    open_history_and_wait_for_rows(&mut app, &["alpha.gtd", "beta.gtd"]);
    assert_eq!(
        app.get_by_role_and_label(Role::Window, "History")
            .query_all(By::new().role(Role::Button).label(AWAITING_CHOICE_LABEL))
            .count(),
        1
    );

    app.get_by_role_and_label(Role::Window, "Track settings differ")
        .get_by_role_and_label(Role::Button, "Use stored tracks")
        .click();
    app.state_mut().set_history_window_open(false);
    assert!(app.step_until(|app| app.state().shared.borrow().loaded_files.len() == 1));

    open_history_and_wait_for_rows(&mut app, &["alpha.gtd", "beta.gtd"]);
    assert_eq!(
        app.get_by_role_and_label(Role::Window, "History")
            .query_all(By::new().role(Role::Button).label(LOADED_LABEL))
            .count(),
        1
    );
}

#[test]
fn disk_load_matching_same_recording_marks_failed_row_loaded() {
    let (mut app, _dir, alpha_ref, _beta_ref) = seed_two_recordings_app(recordings::segmentation());
    let alpha_bytes = recordings::bytes_starting_at(1_748_000_000, 12);

    {
        let _lock = HistoryAccess::lock();
        app.state_mut()
            .open_history_recording_from_window(alpha_ref.clone());
        let request = app
            .state()
            .history_opens
            .active_request_for(&alpha_ref)
            .expect("active request");
        app.state_mut().handle_history_response(Response::Opened {
            origin: RecordingOperationOrigin::HistoryWindow(request),
            db_ref: alpha_ref.clone(),
            placement: LoadedRecordingPlacement::AddAnEntry,
            settings: None,
            result: Err(DbError::Busy),
        });
    }
    app.run_steps(3);
    app.get_by_role_and_label(Role::Window, "History")
        .get_by_role_and_label(Role::Button, RETRY_LABEL);

    app.state_mut().storage_settings.enabled = false;
    app.state_mut().sync_db_path();
    app.input_mut()
        .dropped_files
        .push(Arc::new(TestDroppedFile::bytes(
            alpha_bytes,
            "alpha_copy.gtd",
        )));
    assert!(app.step_until(|app| app.query_by_label(LOAD_FROM_DISK_LABEL).is_some()));
    app.get_by_role_and_label(Role::Button, LOAD_FROM_DISK_LABEL)
        .click();
    assert!(app.step_until(|app| app.state().shared.borrow().loaded_files.len() == 1));
    app.run_steps(3);

    let history = app.get_by_role_and_label(Role::Window, "History");
    let loaded = history.get_by_role_and_label(Role::Button, LOADED_LABEL);
    assert!(loaded.accesskit_node().is_disabled());
    let center = loaded.rect().center();
    app.hover_at_and_settle(center, 4);
    app.get_by_label(ALREADY_LOADED_HOVER);

    app.state_mut()
        .open_history_recording_from_window(alpha_ref);
    assert_eq!(app.state().shared.borrow().loaded_files.len(), 1);

    app.state_mut()
        .unload_items_from_view(&[NodeKey::File(FileIdx::new(0))]);
    app.run_steps(3);

    let history = app.get_by_role_and_label(Role::Window, "History");
    assert_eq!(
        history
            .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
            .count(),
        2
    );
    assert!(
        history
            .query_by_role_and_label(Role::Button, RETRY_LABEL)
            .is_none()
    );
}

#[test]
fn history_double_click_enter_rename_retarget_and_delete_scope_work_in_app() {
    let (mut app, _dir, _alpha_ref, _beta_ref) =
        seed_two_recordings_app(recordings::segmentation());

    let beta_pos = app
        .get_by_role_and_label(Role::Window, "History")
        .get_by_label("beta.gtd")
        .rect()
        .center();
    app.double_click_at(beta_pos);
    assert!(app.step_until(|app| app.state().shared.borrow().loaded_files.len() == 1));
    app.run_steps(3);

    app.double_click_at(beta_pos);
    app.run_steps(3);
    assert_eq!(app.state().shared.borrow().loaded_files.len(), 1);

    app.key_press(Key::ArrowDown);
    app.run_steps(2);
    assert_eq!(
        app.state()
            .history_window
            .selected_recording()
            .map(|db_ref| db_ref.identity.as_str()),
        Some("auto:alpha.gtd")
    );
    assert!(
        app.get_by_role_and_label(Role::Window, "History")
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
    );
    app.get_by_role_and_label(Role::Window, "History")
        .get_by_label("alpha.gtd")
        .click_secondary();
    app.run_steps(2);
    app.get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
        .click_accesskit();
    app.run_steps(3);
    app.event(Event::Text(" renamed".to_owned()));
    app.run_steps(2);
    app.key_press(Key::Enter);
    assert!(app.step_until(|app| {
        !app.state().history_window.has_open_dialog()
            && app
                .query_by_role_and_label(Role::Window, "History")
                .is_some_and(|window| window.query_by_label("alpha.gtd renamed").is_some())
    }));
    app.run_steps(3);
    assert_eq!(
        app.state()
            .history_window
            .selected_recording()
            .map(|db_ref| db_ref.identity.as_str()),
        Some("alpha.gtd renamed")
    );

    app.ctx.memory_mut(|memory| {
        memory.request_focus(egui::Id::unique(HISTORY_TABLE_FOCUS_ID));
    });
    app.run_steps(2);
    app.key_press(Key::Enter);
    assert!(app.step_until(|app| app.state().shared.borrow().loaded_files.len() == 2));
    app.run_steps(3);

    app.state_mut()
        .shared
        .borrow_mut()
        .tree
        .selection
        .insert(NodeKey::File(FileIdx::new(0)));
    app.key_press(Key::Delete);
    app.run_steps(2);
    assert_eq!(app.state().shared.borrow().loaded_files.len(), 2);
    assert!(app.state().history_window.has_open_dialog());
    app.get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE);

    app.key_press(Key::Escape);
    app.run_steps(2);
    assert!(!app.state().history_window.has_open_dialog());
    assert!(app.state().history_window.open);

    app.key_press(Key::Escape);
    app.run_steps(2);
    assert!(!app.state().history_window.open);
}
