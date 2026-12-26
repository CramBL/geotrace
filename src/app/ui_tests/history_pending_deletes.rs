use egui::{Key, Role};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use egui_phosphor::regular::{PENCIL_SIMPLE as ICON_PENCIL_SIMPLE, TRASH as ICON_TRASH};
use gt_pending_writes::WriteRejection;
use gt_store::{
    DatabaseRef, DbError, HistoryAccess, HistoryDatabase as _, Recordings, Store, TrackRange,
    TrackState,
};
use gt_test_utils::{By, HarnessInteraction as _};
use jiff::Timestamp;
use rstest::rstest;
use tempfile::TempDir;

use super::App;
use crate::app::history::{
    DELETE_PRUNE_CONFIRM_LABEL, DELETE_RECORDING_CONFIRM_LABEL, DELETE_RECORDING_LABEL,
    DELETE_RECORDING_WINDOW_TITLE, DELETE_SHELVED_TRACKS_ACTION_LABEL, DELETE_SHELVED_TRACKS_LABEL,
    DELETE_SHELVED_WINDOW_TITLE, DELETING_RECORDING_DISABLED_HOVER, DELETING_RECORDING_LABEL,
    DELETING_SHELVED_TRACKS_HOVER, DETAILS_LABEL, OPEN_RECORDING_LABEL,
    PENDING_DELETE_SHELVED_LABEL, PRUNE_LABEL, PRUNE_WINDOW_TITLE, RECORDING_ACTIONS_LABEL,
    RECORDING_DETAILS_WINDOW_TITLE, RENAME_IDENTITY_LABEL, SHOW_SHELVED_TRACKS_LABEL,
    STORAGE_SETTINGS_LABEL, UNSHELVE_ALL_LABEL, UNSHELVE_LABEL,
};
use crate::app::history_db::{
    DbOp, DeleteReason, DeleteShelvedTracksScope, Response, ShelfGeneration,
    UNAVAILABLE_DATABASE_MESSAGE,
};
use crate::app::test_util::{harness, recordings};

fn insert_recording_with_tracks(
    db: &mut Recordings,
    identity: &str,
    start_secs: i64,
    tracks: &[TrackRange],
) -> DatabaseRef {
    let total_points = tracks
        .iter()
        .map(|track| track.end)
        .max()
        .unwrap_or(12)
        .max(12) as usize;
    let bytes = recordings::bytes_starting_at(start_secs, total_points);
    let meta = gt_store::extract_meta(&bytes).expect("recording metadata");
    db.insert(identity, &meta, tracks, recordings::segmentation(), &bytes)
        .expect("insert recording")
}

fn live_and_shelved_tracks() -> [TrackRange; 2] {
    [
        TrackRange {
            start: 0,
            end: 8,
            state: TrackState::Live,
        },
        TrackRange {
            start: 8,
            end: 16,
            state: TrackState::Shelved,
        },
    ]
}

struct RecordingStartTimes {
    alpha_secs: i64,
    beta_secs: i64,
}

fn seed_two_shelved_recordings_app(
    RecordingStartTimes {
        alpha_secs,
        beta_secs,
    }: RecordingStartTimes,
) -> (Harness<'static, App>, TempDir, DatabaseRef, DatabaseRef) {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = Store::open_in(dir.path());
    let mut db = Recordings::open_or_create(&store.recordings_path()).expect("open db");
    let tracks = live_and_shelved_tracks();
    let alpha_ref = insert_recording_with_tracks(&mut db, "auto:alpha.gtd", alpha_secs, &tracks);
    let beta_ref = insert_recording_with_tracks(&mut db, "auto:beta.gtd", beta_secs, &tracks);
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

fn pause_history_worker(app: &Harness<'_, App>, blocker_ref: &DatabaseRef) -> HistoryAccess {
    let lock = HistoryAccess::lock();
    assert!(
        app.state()
            .history
            .load_stored_track_table(ShelfGeneration::default(), blocker_ref.clone())
            .is_some(),
        "expected active worker to accept blocking read"
    );
    lock
}

fn open_row_details(app: &mut Harness<'_, App>, row_label: &str) {
    app.get_by_role_and_label(Role::Window, "History")
        .get_by_label(row_label)
        .click();
    app.run_steps(2);
    app.key_press(Key::I);
    assert!(app.step_until(|app| {
        app.query_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE)
            .is_some()
    }));
    app.run_steps(3);
}

fn open_shelf_for_row(app: &mut Harness<'_, App>, row_label: &str) {
    let history = app.get_by_role_and_label(Role::Window, "History");
    let row_y = history.get_by_label(row_label).rect().center().y;
    let caret = history
        .query_all(
            By::new()
                .role(Role::Button)
                .label(SHOW_SHELVED_TRACKS_LABEL),
        )
        .find(|node| (node.rect().center().y - row_y).abs() < 16.0)
        .expect("shelf caret for target row");
    caret.click_accesskit();
    assert!(app.step_until(|app| {
        app.query_by_role_and_label(Role::Window, "History")
            .is_some_and(|window| window.query_by_label("#2").is_some())
    }));
    app.run_steps(3);
}

#[derive(Clone, Copy)]
enum RecordingDeleteRoute {
    DetailsDialog,
    RowOverflowMenu,
}

#[rstest]
#[case::row_menu(RecordingDeleteRoute::RowOverflowMenu)]
#[case::details(RecordingDeleteRoute::DetailsDialog)]
fn recording_delete_disables_row_and_details_controls_until_refresh_settles(
    #[case] route: RecordingDeleteRoute,
) {
    let (mut app, _dir, alpha_ref, beta_ref) =
        seed_two_shelved_recordings_app(RecordingStartTimes {
            alpha_secs: 1_748_000_000,
            beta_secs: 1_748_005_000,
        });
    open_row_details(&mut app, "beta.gtd");

    match route {
        RecordingDeleteRoute::RowOverflowMenu => {
            let history = app.get_by_role_and_label(Role::Window, "History");
            let beta_y = history.get_by_label("beta.gtd").rect().center().y;
            let overflow = history
                .query_all(By::new().role(Role::Button).label(RECORDING_ACTIONS_LABEL))
                .find(|node| (node.rect().center().y - beta_y).abs() < 16.0)
                .expect("beta actions menu");
            overflow.click_accesskit();
            app.run_steps(2);
            let details_rect = app
                .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE)
                .rect();
            let delete_label = format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}");
            app.query_all(By::new().label(delete_label.as_str()))
                .find(|node| !details_rect.contains(node.rect().center()))
                .expect("row overflow menu delete item")
                .click_accesskit();
        }
        RecordingDeleteRoute::DetailsDialog => {
            let delete_label = format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}");
            app.get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE)
                .get_by_label(delete_label.as_str())
                .click();
        }
    }
    app.run_steps(3);
    app.get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE);

    {
        let _lock = pause_history_worker(&app, &alpha_ref);
        app.get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE)
            .get_by_role_and_label(Role::Button, DELETE_RECORDING_CONFIRM_LABEL)
            .click();
        app.run_steps(4);

        assert!(app.state().history_window.is_recording_deleting(&beta_ref));

        let history = app.get_by_role_and_label(Role::Window, "History");
        history.get_by_role_and_label(Role::ProgressIndicator, DELETING_RECORDING_LABEL);
        assert_eq!(
            history
                .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
                .count(),
            1,
            "only the unaffected alpha row should keep an Open button"
        );

        let beta_pos = history.get_by_label("beta.gtd").rect().center();
        let beta_caret = history
            .query_all(
                By::new()
                    .role(Role::Button)
                    .label(SHOW_SHELVED_TRACKS_LABEL),
            )
            .find(|node| (node.rect().center().y - beta_pos.y).abs() < 16.0)
            .expect("beta shelf caret");
        assert!(beta_caret.accesskit_node().is_disabled());
        let beta_badge = history
            .query_all(By::new().role(Role::Button).label("1 shelved track"))
            .find(|node| (node.rect().center().y - beta_pos.y).abs() < 16.0)
            .expect("beta shelved badge");
        assert!(beta_badge.accesskit_node().is_disabled());

        let details = app.get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
        details.get_by_role_and_label(Role::ProgressIndicator, DELETING_RECORDING_LABEL);
        let rename_label = format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}");
        let delete_label = format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}");
        let details_rename = details.get_by_label(rename_label.as_str());
        assert!(details_rename.accesskit_node().is_disabled());
        let details_delete = details.get_by_label(delete_label.as_str());
        assert!(details_delete.accesskit_node().is_disabled());
        let details_delete_center = details_delete.rect().center();
        app.hover_at_and_settle(details_delete_center, 4);
        app.get_by_label(DELETING_RECORDING_DISABLED_HOVER);

        app.double_click_at(beta_pos);
        app.run_steps(2);
        app.key_press(Key::Enter);
        app.key_press(Key::F2);
        app.key_press(Key::Delete);
        app.key_press(Key::Space);
        app.run_steps(3);
        assert!(
            app.state()
                .history_opens
                .active_request_for(&beta_ref)
                .is_none(),
            "deleting row must not start an open on double-click or Enter"
        );
        assert!(
            app.query_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE)
                .is_none(),
            "deleting row must not reopen delete confirmation"
        );
        assert!(
            app.get_by_role_and_label(Role::Window, "History")
                .query_by_label("#2")
                .is_none(),
            "deleting row must not expand its shelf"
        );

        let history = app.get_by_role_and_label(Role::Window, "History");
        let beta_y = history.get_by_label("beta.gtd").rect().center().y;
        let overflow = history
            .query_all(By::new().role(Role::Button).label(RECORDING_ACTIONS_LABEL))
            .find(|node| (node.rect().center().y - beta_y).abs() < 16.0)
            .expect("beta overflow button");
        overflow.click_accesskit();
        app.run_steps(2);
        assert!(
            app.query_all(By::new().label(rename_label.as_str()))
                .all(|node| node.accesskit_node().is_disabled())
        );
        assert!(
            app.query_all(By::new().label(delete_label.as_str()))
                .all(|node| node.accesskit_node().is_disabled())
        );
        assert!(
            !app.get_by_label_contains(DETAILS_LABEL)
                .accesskit_node()
                .is_disabled()
        );
    }

    assert!(app.step_until(|app| {
        !app.state().history_window.is_recording_deleting(&beta_ref)
            && app
                .query_by_role_and_label(Role::Window, "History")
                .is_some_and(|window| window.query_by_label("beta.gtd").is_none())
    }));
    app.run_steps(3);
    let history = app.get_by_role_and_label(Role::Window, "History");
    assert!(
        history
            .query_by_role_and_label(Role::ProgressIndicator, DELETING_RECORDING_LABEL)
            .is_none()
    );
    app.get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE)
        .get_by_label("This recording is no longer in history");
}

#[test]
fn prune_delete_marks_candidate_rows_deleting_until_refresh_settles() {
    let now_secs = Timestamp::now().as_second();
    let old_secs = now_secs - 120 * 86_400;
    let recent_secs = now_secs - 3_600;
    let (mut app, _dir, old_ref, recent_ref) =
        seed_two_shelved_recordings_app(RecordingStartTimes {
            alpha_secs: old_secs,
            beta_secs: recent_secs,
        });

    app.get_by_role_and_label(Role::Window, "History")
        .get_by_role_and_label(Role::Button, STORAGE_SETTINGS_LABEL)
        .click();
    app.run_steps(2);
    app.get_by_role_and_label(Role::Button, PRUNE_LABEL)
        .click_accesskit();
    app.run_steps(3);
    app.get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE)
        .get_by_role_and_label(Role::Button, "Preview")
        .click();
    assert!(app.step_until(|app| {
        app.query_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE)
            .is_some_and(|window| {
                window
                    .query_by_role_and_label(Role::Button, DELETE_PRUNE_CONFIRM_LABEL)
                    .is_some()
            })
    }));
    app.run_steps(2);

    {
        let _lock = pause_history_worker(&app, &recent_ref);
        app.get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE)
            .get_by_role_and_label(Role::Button, DELETE_PRUNE_CONFIRM_LABEL)
            .click();
        app.run_steps(4);

        assert!(app.state().history_window.is_recording_deleting(&old_ref));
        assert!(
            !app.state()
                .history_window
                .is_recording_deleting(&recent_ref)
        );
        let history = app.get_by_role_and_label(Role::Window, "History");
        history.get_by_role_and_label(Role::ProgressIndicator, DELETING_RECORDING_LABEL);
        assert_eq!(
            history
                .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
                .count(),
            1
        );
        let old_pos = history.get_by_label("alpha.gtd").rect().center();
        app.double_click_at(old_pos);
        app.run_steps(2);
        assert!(
            app.state()
                .history_opens
                .active_request_for(&old_ref)
                .is_none()
        );
    }

    assert!(app.step_until(|app| {
        !app.state().history_window.is_recording_deleting(&old_ref)
            && app
                .query_by_role_and_label(Role::Window, "History")
                .is_some_and(|window| window.query_by_label("alpha.gtd").is_none())
    }));
}

#[derive(Clone, Copy)]
enum ShelvedDeleteRoute {
    EveryRecordingToolbar,
    OneRecordingShelf,
}

#[rstest]
#[case::one_recording(ShelvedDeleteRoute::OneRecordingShelf)]
#[case::every_recording(ShelvedDeleteRoute::EveryRecordingToolbar)]
fn shelved_track_delete_disables_affected_shelf_mutations_until_refresh_settles(
    #[case] route: ShelvedDeleteRoute,
) {
    let (mut app, _dir, alpha_ref, _beta_ref) =
        seed_two_shelved_recordings_app(RecordingStartTimes {
            alpha_secs: 1_748_000_000,
            beta_secs: 1_748_005_000,
        });
    open_shelf_for_row(&mut app, "beta.gtd");

    match route {
        ShelvedDeleteRoute::OneRecordingShelf => {
            app.get_by_role_and_label(Role::Window, "History")
                .get_by_role_and_label(Role::Button, DELETE_SHELVED_TRACKS_ACTION_LABEL)
                .click();
        }
        ShelvedDeleteRoute::EveryRecordingToolbar => {
            app.get_by_role_and_label(Role::Window, "History")
                .get_by_role_and_label(Role::Button, STORAGE_SETTINGS_LABEL)
                .click();
            app.run_steps(2);
            app.get_by_label("Delete shelved tracks (2)…")
                .click_accesskit();
        }
    }
    app.run_steps(3);
    app.get_by_role_and_label(Role::Window, DELETE_SHELVED_WINDOW_TITLE);

    {
        let _lock = pause_history_worker(&app, &alpha_ref);
        app.get_by_role_and_label(Role::Window, DELETE_SHELVED_WINDOW_TITLE)
            .get_by_role_and_label(Role::Button, DELETE_SHELVED_TRACKS_LABEL)
            .click();
        app.run_steps(4);

        let history = app.get_by_role_and_label(Role::Window, "History");
        history.get_by_role_and_label(Role::ProgressIndicator, PENDING_DELETE_SHELVED_LABEL);
        let unshelve = history.get_by_role_and_label(Role::Button, UNSHELVE_LABEL);
        assert!(unshelve.accesskit_node().is_disabled());
        let unshelve_all = history.get_by_role_and_label(Role::Button, UNSHELVE_ALL_LABEL);
        assert!(unshelve_all.accesskit_node().is_disabled());
        let shelf_delete =
            history.get_by_role_and_label(Role::Button, DELETE_SHELVED_TRACKS_ACTION_LABEL);
        assert!(shelf_delete.accesskit_node().is_disabled());
        let shelf_delete_center = shelf_delete.rect().center();
        app.hover_at_and_settle(shelf_delete_center, 4);
        app.get_by_role_and_label(Role::Label, DELETING_SHELVED_TRACKS_HOVER);

        app.get_by_role_and_label(Role::Window, "History")
            .get_by_role_and_label(Role::Button, STORAGE_SETTINGS_LABEL)
            .click();
        app.run_steps(2);
        let toolbar_delete = app.get_by_label("Delete shelved tracks (2)…");
        assert!(toolbar_delete.accesskit_node().is_disabled());
        app.key_press(Key::Escape);
        app.run_steps(2);
    }

    assert!(app.step_until(|app| {
        let Some(history) = app.query_by_role_and_label(Role::Window, "History") else {
            return false;
        };
        let expected_badges = match route {
            ShelvedDeleteRoute::OneRecordingShelf => 1,
            ShelvedDeleteRoute::EveryRecordingToolbar => 0,
        };
        history
            .query_by_role_and_label(Role::ProgressIndicator, PENDING_DELETE_SHELVED_LABEL)
            .is_none()
            && history
                .query_all(By::new().role(Role::Button).label("1 shelved track"))
                .count()
                == expected_badges
    }));
}

#[test]
fn pending_deletes_retire_on_rejection_failure_replacement_and_retarget_on_rename() {
    let (mut app, dir, alpha_ref, beta_ref) =
        seed_two_shelved_recordings_app(RecordingStartTimes {
            alpha_secs: 1_748_000_000,
            beta_secs: 1_748_005_000,
        });
    let store = Store::open_in(dir.path());

    {
        let _lock = pause_history_worker(&app, &alpha_ref);
        let state = app.state_mut();
        state
            .history_window
            .start_recording_delete(&state.history, vec![beta_ref.clone()], DeleteReason::Manual)
            .expect("delete queued");
        app.run_steps(2);
        assert!(app.state().history_window.is_recording_deleting(&beta_ref));

        app.state_mut().handle_history_response(Response::Mutated {
            op: DbOp::IdentityRenamed {
                request: None,
                old: beta_ref.identity.clone(),
                new: "beta-renamed".to_owned(),
                rename_epoch: None,
                outcome: None,
            },
            result: Ok(()),
        });
        let renamed_beta = DatabaseRef {
            identity: "beta-renamed".to_owned(),
            group_name: beta_ref.group_name.clone(),
        };
        assert!(!app.state().history_window.is_recording_deleting(&beta_ref));
        assert!(
            app.state()
                .history_window
                .is_recording_deleting(&renamed_beta)
        );
    }

    let replacement = recordings::worker_on(&store.recordings_path());
    app.state_mut().install_history_worker(replacement);
    assert!(!app.state().history_window.is_recording_deleting(&beta_ref));
    let renamed_beta = DatabaseRef {
        identity: "beta-renamed".to_owned(),
        group_name: beta_ref.group_name.clone(),
    };
    assert!(
        !app.state()
            .history_window
            .is_recording_deleting(&renamed_beta)
    );

    open_history_and_wait_for_rows(&mut app, &["alpha.gtd", "beta.gtd"]);
    let stale_rec = app
        .state_mut()
        .history_window
        .track_recording_delete_for_test(vec![alpha_ref.clone()]);
    assert!(app.state().history_window.is_recording_deleting(&alpha_ref));
    app.state_mut()
        .handle_history_response(Response::DeleteRecordingsRejected {
            request: stale_rec,
            rejection: WriteRejection::ReadOnlySession,
        });
    assert!(!app.state().history_window.is_recording_deleting(&alpha_ref));

    let failed_shelved = app
        .state_mut()
        .history_window
        .track_shelved_delete_for_test(DeleteShelvedTracksScope::OneRecording(beta_ref));
    assert!(app.state().history_window.has_any_shelved_delete());
    app.state_mut().handle_history_response(Response::Mutated {
        op: DbOp::TracksDeleted {
            shelved_delete_request: Some(failed_shelved),
            count: 0,
            view_removal: None,
            snapshot_updates: Vec::new(),
        },
        result: Err(DbError::Busy),
    });
    assert!(!app.state().history_window.has_any_shelved_delete());
}

#[test]
fn prune_delete_send_failure_still_toasts_when_listing_refresh_failed() {
    let now_secs = Timestamp::now().as_second();
    let (mut app, _dir, _old_ref, _recent_ref) =
        seed_two_shelved_recordings_app(RecordingStartTimes {
            alpha_secs: now_secs - 120 * 86_400,
            beta_secs: now_secs - 3_600,
        });

    app.get_by_role_and_label(Role::Window, "History")
        .get_by_role_and_label(Role::Button, STORAGE_SETTINGS_LABEL)
        .click();
    app.run_steps(2);
    app.get_by_role_and_label(Role::Button, PRUNE_LABEL)
        .click_accesskit();
    app.run_steps(3);
    app.get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE)
        .get_by_role_and_label(Role::Button, "Preview")
        .click();
    assert!(app.step_until(|app| {
        app.query_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE)
            .is_some_and(|window| {
                window
                    .query_by_role_and_label(Role::Button, DELETE_PRUNE_CONFIRM_LABEL)
                    .is_some()
            })
    }));
    app.run_steps(2);

    app.state_mut().history.disconnect_requests_for_test();
    app.state_mut().invalidate_history_listing();
    app.run_steps(2);
    app.get_by_role_and_label(Role::Window, "History")
        .get_by_label_contains(UNAVAILABLE_DATABASE_MESSAGE);

    let toasts_before = app.state().toasts.len();
    app.get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE)
        .get_by_role_and_label(Role::Button, DELETE_PRUNE_CONFIRM_LABEL)
        .click();
    app.run_steps(3);
    assert_eq!(app.state().toasts.len(), toasts_before + 1);
}
