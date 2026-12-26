use std::mem;
use std::num::NonZeroUsize;
use std::thread;
use std::time::{Duration, Instant};

use egui::collapsing_header::CollapsingState;
use egui::{Event, Key, LayerId, Modifiers, Order, Role, Window};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use egui_phosphor::regular::{
    NOTE as ICON_NOTE, PAPERCLIP as ICON_PAPERCLIP, PENCIL_SIMPLE as ICON_PENCIL_SIMPLE,
    TRASH as ICON_TRASH, WARNING as ICON_WARNING,
};
use gt_pending_writes::{PendingWrites, WriteAccess};
use gt_store::{
    ChannelSummary, DatabaseRef, DbError, HistoryAccess, HistoryDatabase as _, HistoryEntries,
    IdentityRename, NavPointTimeRange, PruneMode, RecordingEntry, RecordingMeta, Recordings,
    RecordingsHandle, StoredLogSettings, StoredYearResolution, TrackRange, TrackState,
};
use gt_test_utils::window_fit::{
    CRAMPED_VIEWPORT, NARROW_VIEWPORT, OVERSIZED_ROW_COUNT, SHORT_VIEWPORT,
};
use gt_test_utils::{
    AuditedWindow, By, ControlLabel, HarnessInteraction as _, TestHarness, WindowFitAssertions as _,
};
use gt_ui_components::ToolWindow;
use gt_ui_theme::buttons::SortCaret;
use gt_ui_theme::{EM_DASH, MIDDLE_DOT};
use strum::{EnumCount as _, IntoEnumIterator as _};

use super::delete_recording_prompt::{
    DELETE_RECORDING_CONFIRM_LABEL, DELETE_RECORDING_WINDOW_TITLE, DeleteRecordingTarget,
};
use super::delete_shelved_prompt::{DELETE_SHELVED_TRACKS_LABEL, DELETE_SHELVED_WINDOW_TITLE};
use super::filters::RangeBound;
use super::presentation::{PresentedRecording, RecordingPresentation};
use super::prune_dialog::{
    DELETE_PRUNE_CONFIRM_LABEL, PRUNE_MODE_AGE_HOVER, PRUNE_MODE_COUNT_HOVER,
    PRUNE_MODE_SIZE_HOVER, PRUNE_WINDOW_ORDER, PRUNE_WINDOW_TITLE, PruneDialog,
    STALE_PREVIEW_NOTICE,
};
use super::rename_identity_dialog::{
    MERGE_IDENTITIES_CONFIRM_LABEL, NEW_IDENTITY_FIELD_LABEL, RENAME_IDENTITY_CONFIRM_LABEL,
    RENAME_IDENTITY_WINDOW_TITLE,
};
use super::row_actions::{
    ATTACHED_LOGS_LABEL, DELETE_RECORDING_LABEL, DETAILS_LABEL, OPEN_LOG_LABEL,
    RECORDING_ACTIONS_LABEL, RENAME_IDENTITY_LABEL,
};
use super::selection::ResolvedSelection;
use super::shelf_ui::{
    DELETE_SHELVED_TRACKS_ACTION_LABEL, SHOW_SHELVED_TRACKS_LABEL, UNSHELVE_ALL_LABEL,
    UNSHELVE_LABEL,
};
use super::table::{
    self, ALREADY_LOADED_HOVER, AWAITING_CHOICE_HOVER, AWAITING_CHOICE_LABEL,
    DOUBLE_CLICK_TO_OPEN_HOVER, DOUBLE_CLICK_TO_RETRY_OPEN_HOVER, HAS_NOTES_ACCESSIBLE_LABEL,
    LOADED_LABEL, MAX_HOVER_CHANNELS, OPEN_FAILED_ACCESSIBLE_PREFIX, OPEN_RECORDING_LABEL,
    OPENING_RECORDING_HOVER, OPENING_RECORDING_LABEL,
};
use super::{
    CLEAR_RANGE_FILTERS_LABEL, CLEAR_SEARCH_AND_FILTERS_LABEL, CLEAR_SEARCH_LABEL, DATE_FROM_LABEL,
    DATE_FROM_PICKER_LABEL, DATE_TO_LABEL, DATE_TO_PICKER_LABEL, DeleteOutcome,
    EMPTY_HISTORY_LABEL, FILTERS_LABEL, HISTORY_WINDOW_SIZING, HistorySort, HistoryWindow,
    HistoryWindowAction, HistoryWindowFrame, LOADING_HISTORY_LABEL, MAX_POINTS_LABEL,
    MIN_POINTS_LABEL, NO_MATCHING_RECORDINGS_LABEL, NO_RECORDINGS_TO_FILTER_HOVER, PRUNE_LABEL,
    READ_ONLY_STATUS_LABEL, REFRESHING_LABEL, RETRY_LABEL, SEARCH_RECORDINGS_LABEL, SORT_BY_LABEL,
    SORT_DIRECTION_LABEL, STORAGE_SETTINGS_LABEL, SortColumn, SortDirection,
};
use crate::app::history_db::{
    DbOp, DeleteReason, DeleteShelvedTracksScope, HistoryWorker, IdentityRenameTargets,
    ListRequestId, PrunePreviewRequestId, Response,
};
use crate::app::history_list::{HistoryListCache, RecordingListing};
use crate::app::history_row_opens::{HistoryRowOpens, RowOpenTestState};
use crate::app::keyboard_scope::KeyboardAccess;
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;
use crate::app::storage_controls::AUTO_STORE_LABEL;
use crate::app::test_util::listing;
use crate::app::test_util::listing::{ShelvedTracks, TotalTracks};
use crate::app::test_util::recordings;
use crate::settings::StorageSettings;

mod details;
mod filters;
mod name_hierarchy;
mod selection_and_keyboard;
mod shelved_group;
mod toolbar;

/// Harness state for driving the History window: the window, a live (empty)
/// worker so the list branch renders, and the settings toggles `show` needs.
struct HistoryHarness {
    window: HistoryWindow,
    listing: HistoryListCache,
    loaded_metas: Vec<RecordingMeta>,
    row_opens: HistoryRowOpens,
    /// The frame's instant, held still so a confirmation counting down to its
    /// own close keeps the count it opened at.
    now: Instant,
    worker: HistoryWorker,
    storage: crate::settings::StorageSettings,
    /// What the app reports while its startup open runs.
    databases_opening: bool,
    /// What the session may write, which is what grays the controls that do.
    write_access: WriteAccess,
    keyboard_access: KeyboardAccess,
    /// The log the worker last read back for the Logs menu's "Open log".
    opened_log: Option<gt_store::AttachedLog>,
    opened_recordings: Vec<DatabaseRef>,
    _dir: tempfile::TempDir,
}

impl HistoryHarness {
    fn load_recordings_before_first_frame(&mut self) {
        self.listing.request_if_needed(&self.worker);
        let Response::Listed { request, entries } = recordings::next_response(&self.worker) else {
            panic!("expected the recording list");
        };
        self.accept_listing_response(request, entries);
    }

    fn accept_listing_response(
        &mut self,
        request: ListRequestId,
        entries: Result<HistoryEntries, DbError>,
    ) {
        if let Some(entries) = self.listing.accept_response(request, entries) {
            self.window.reconcile_listing(entries);
        }
    }

    fn set_entries(&mut self, entries: Vec<RecordingEntry>) {
        let entries = self.listing.set_entries_for_test(entries);
        self.window.reconcile_listing(entries);
    }

    fn entries(&self) -> Option<&[RecordingEntry]> {
        match self.listing.view() {
            RecordingListing::Ready { entries, .. }
            | RecordingListing::Refreshing { entries, .. }
            | RecordingListing::RefreshFailed { entries, .. } => Some(entries),
            RecordingListing::Failed { .. } | RecordingListing::Pending => None,
        }
    }
}

fn history_harness(entries: Vec<RecordingEntry>) -> HistoryHarness {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = gt_store::Recordings::open_or_create(&dir.path().join("history.h5")).expect("open db");
    let worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(db),
        egui::Context::default(),
        PendingWrites::default(),
    );
    let mut window = HistoryWindow::new();
    window.open = true;
    let mut harness = HistoryHarness {
        window,
        listing: HistoryListCache::default(),
        loaded_metas: Vec::new(),
        row_opens: HistoryRowOpens::default(),
        now: Instant::now(),
        worker,
        storage: crate::settings::StorageSettings {
            auto_prune_max_bytes: 0,
            ..crate::settings::StorageSettings::default()
        },
        databases_opening: false,
        write_access: WriteAccess::Owner,
        keyboard_access: KeyboardAccess::Permit,
        opened_log: None,
        opened_recordings: Vec::new(),
        _dir: dir,
    };
    harness.set_entries(entries);
    harness
}

fn show_history(ui: &mut egui::Ui, s: &mut HistoryHarness) {
    if s.window.open {
        s.listing.request_if_needed(&s.worker);
    }
    match s.window.show(
        ui.ctx(),
        HistoryWindowFrame {
            now: s.now,
            worker: &s.worker,
            listing: s.listing.view(),
            loaded_metas: &s.loaded_metas,
            row_opens: &s.row_opens,
            storage: &mut s.storage,
            databases_opening: s.databases_opening,
            write_access: s.write_access,
            keyboard_access: s.keyboard_access,
        },
    ) {
        Some(HistoryWindowAction::DeleteFailed(_)) | None => {}
        Some(HistoryWindowAction::OpenRecording(db_ref)) => {
            s.opened_recordings.push(db_ref.clone());
            s.row_opens.begin(&s.worker, db_ref);
        }
        Some(HistoryWindowAction::RetryListing) => {
            s.listing.retry(&s.worker);
        }
    }
}

/// A harness backed by a real database holding one recording with `stored_logs`
/// attached to it, and no pre-seeded entries - the list arrives from the worker
/// (see [`pump_history`]).
fn history_harness_with_recording(identity: &str, stored_logs: &[&str]) -> HistoryHarness {
    use gt_store::{LogAttachments as _, LogToAttach};

    let dir = tempfile::tempdir().expect("temp dir");
    let mut db =
        gt_store::Recordings::open_or_create(&dir.path().join("history.h5")).expect("open db");
    let bytes = recordings::bytes_starting_at(1_700_000_000, 209);
    let db_ref = recordings::insert_recording_as_one_whole_file_track(&mut db, identity, &bytes);
    for name in stored_logs {
        db.attach_log(
            &db_ref,
            &LogToAttach {
                name,
                text: &stored_log_text(name),
                settings: StoredLogSettings {
                    association_window: None,
                    filters: Default::default(),
                    year_reference: None,
                    year_resolution: StoredYearResolution::Infer,
                },
            },
        )
        .expect("attach a log to the recording");
    }
    let worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(db),
        egui::Context::default(),
        PendingWrites::default(),
    );
    let mut window = HistoryWindow::new();
    window.open = true;
    HistoryHarness {
        window,
        listing: HistoryListCache::default(),
        loaded_metas: Vec::new(),
        row_opens: HistoryRowOpens::default(),
        now: Instant::now(),
        worker,
        storage: crate::settings::StorageSettings {
            auto_prune_max_bytes: 0,
            ..crate::settings::StorageSettings::default()
        },
        databases_opening: false,
        write_access: WriteAccess::Owner,
        keyboard_access: KeyboardAccess::Permit,
        opened_log: None,
        opened_recordings: Vec::new(),
        _dir: dir,
    }
}

/// A log read back is recognizable as the one that was opened: the one line it
/// is stored with holds its name.
fn stored_log_text(name: &str) -> String {
    format!("2026-05-29 18:48:25 {name}: starting\n")
}

fn pump_history(ui: &mut egui::Ui, s: &mut HistoryHarness) {
    for resp in s.worker.poll() {
        let invalidates_listing = resp.invalidates_recording_list();
        match resp {
            Response::Listed { request, entries } => {
                s.accept_listing_response(request, entries);
            }
            Response::Mutated {
                op:
                    DbOp::IdentityRenamed {
                        request,
                        old,
                        new,
                        rename_epoch,
                        outcome,
                    },
                result,
            } => match result {
                Ok(()) => {
                    if let Some(epoch) = rename_epoch {
                        s.worker.acknowledge_rename_epoch(epoch);
                    }
                    let targets = IdentityRenameTargets::new(
                        IdentityRename {
                            source: &old,
                            destination: &new,
                        },
                        outcome.as_ref(),
                    );
                    s.row_opens.apply_identity_rename(targets);
                    s.window.apply_identity_rename(targets);
                    if let Some(request) = request {
                        s.window.finish_identity_rename(request, Ok(()));
                    }
                }
                Err(error) => {
                    if let Some(request) = request {
                        s.window
                            .finish_identity_rename(request, Err(format!("{error:#}")));
                    }
                }
            },
            Response::IdentityRenameRejected { request, rejection } => {
                s.window
                    .finish_identity_rename(request, Err(rejection.to_string()));
            }
            Response::Mutated {
                op:
                    DbOp::TracksUnshelved {
                        request: Some(request),
                        ..
                    },
                result,
            } => {
                s.window
                    .finish_shelf_unshelve(request, result.map_err(|error| format!("{error:#}")));
            }
            Response::TracksShelveRejected { request, rejection } => {
                s.window
                    .finish_shelf_unshelve(request, Err(rejection.to_string()));
            }
            Response::Mutated {
                op:
                    DbOp::RecordingsDeleted {
                        request: Some(request),
                        ..
                    },
                result,
            } => {
                let outcome = if result.is_ok() {
                    DeleteOutcome::Succeeded
                } else {
                    DeleteOutcome::Failed
                };
                s.window.finish_recording_delete(request, outcome);
            }
            Response::Mutated {
                op:
                    DbOp::TracksDeleted {
                        shelved_delete_request: Some(request),
                        ..
                    },
                result,
            } => {
                let outcome = if result.is_ok() {
                    DeleteOutcome::Succeeded
                } else {
                    DeleteOutcome::Failed
                };
                s.window.finish_shelved_tracks_delete(request, outcome);
            }
            Response::DeleteRecordingsRejected { request, .. } => {
                s.window
                    .finish_recording_delete(request, DeleteOutcome::Failed);
            }
            Response::DeleteShelvedTracksRejected { request, .. } => {
                s.window
                    .finish_shelved_tracks_delete(request, DeleteOutcome::Failed);
            }
            Response::AttachedLogLoaded { log: Ok(log), .. } => s.opened_log = Some(log),
            Response::PrunePreview {
                request,
                mode,
                result,
            } => {
                s.window.apply_prune_preview(request, mode, result);
            }
            Response::StoredTrackTableLoaded {
                request,
                db_ref,
                tracks,
            } => {
                s.window.set_shelf_track_table(request, &db_ref, tracks);
            }
            _ => {}
        }
        if invalidates_listing {
            s.listing.invalidate();
            s.window.invalidate_shelf_track_table();
        }
    }
    show_history(ui, s);
}

#[test]
fn rename_workflow_updates_the_listed_identity_end_to_end() {
    let harness = history_harness_with_recording("auto:ride.gtd", &[]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);

    assert!(
        h.inner
            .step_until(|h| h.query_by_label_contains("ride.gtd").is_some()),
        "recording should appear in the History list"
    );

    h.inner.run_steps(2);
    h.inner.get_by_label_contains("ride.gtd").click_secondary();
    h.inner.run_steps(2);
    h.inner
        .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
        .click_accesskit();
    h.inner.run_steps(3);
    assert!(h.state().window.has_open_dialog());
    let dialog = h
        .inner
        .get_by_role_and_label(Role::Window, RENAME_IDENTITY_WINDOW_TITLE);
    dialog.get_by_label("auto:ride.gtd");
    dialog.get_by_label("1 recording in history");
    assert_eq!(
        dialog
            .get_by_label(NEW_IDENTITY_FIELD_LABEL)
            .accesskit_node()
            .value(),
        Some("ride.gtd".to_owned())
    );

    h.inner.event(Event::Text(" v2".to_owned()));
    h.inner.run_steps(2);
    h.inner.key_press(Key::Enter);
    h.step();

    assert!(
        h.inner
            .step_until(|h| h.query_by_label_contains("ride.gtd v2").is_some()
                && !h.state().window.has_open_dialog()),
        "the renamed identity should appear in the refreshed list and close the dialog"
    );
}

#[test]
fn rename_dialog_keeps_draft_on_worker_failure_and_allows_retry() {
    let (mut harness, refs) = history_harness_with_recordings(&[
        ("auto:alpha.gtd", 1_748_000_000),
        ("beta", 1_748_005_000),
    ]);
    harness.load_recordings_before_first_frame();
    assert_eq!(refs.len(), 2);
    harness.worker.disconnect_requests_for_test();
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    h.inner.run_steps(4);

    h.inner.get_by_label_contains("alpha.gtd").click_secondary();
    h.inner.run_steps(2);
    h.inner
        .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
        .click_accesskit();
    h.inner.run_steps(3);
    h.inner.event(Event::Text(" v2".to_owned()));
    h.inner.run_steps(2);
    h.inner
        .get_by_role_and_label(Role::Button, RENAME_IDENTITY_CONFIRM_LABEL)
        .click();
    h.inner.run_steps(3);

    assert!(h.state().window.has_open_dialog());
    h.inner.get_by_label_contains("Rename failed:");
    assert_eq!(
        h.inner
            .get_by_label(NEW_IDENTITY_FIELD_LABEL)
            .accesskit_node()
            .value(),
        Some("alpha.gtd v2".to_owned())
    );

    h.inner.get_by_label(NEW_IDENTITY_FIELD_LABEL).click();
    h.inner.run_steps(2);
    h.inner.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.inner.event(Event::Text("beta".to_owned()));
    h.inner.run_steps(2);
    assert!(h.inner.query_by_label_contains("Rename failed:").is_none());
    h.inner.get_by_label(MERGE_IDENTITIES_CONFIRM_LABEL);

    let db_path = h.state().worker.path().unwrap().to_owned();
    let previous = mem::replace(&mut h.state_mut().worker, HistoryWorker::disabled());
    previous.shutdown();
    let reopened = Recordings::open_or_create(&db_path).expect("reopen history");
    h.state_mut().worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(reopened),
        h.inner.ctx.clone(),
        PendingWrites::default(),
    );
    h.inner
        .get_by_role_and_label(Role::Button, MERGE_IDENTITIES_CONFIRM_LABEL)
        .click();
    assert!(h.inner.step_until(|h| {
        !h.state().window.has_open_dialog()
            && h.state().entries().is_some_and(|entries| {
                entries.len() == 2 && entries.iter().all(|entry| entry.db_ref.identity == "beta")
            })
    }));
}

/// The Logs column over a real database: the count the row shows, the names
/// listed in the menu, and the log the database reads back for the row that
/// was opened.
#[test]
fn the_logs_column_counts_the_stored_logs_and_opens_the_one_that_was_chosen() {
    let harness =
        history_harness_with_recording("auto:ride.gtd", &["navsyncd.log", "hal-powerd.log"]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    let count = format!("{ICON_PAPERCLIP} 2");
    assert!(
        h.inner
            .step_until(|h| h.query_by_label(count.as_str()).is_some()),
        "the row should count the two logs the recording stores"
    );

    // The count sits where it is clicked once the table's columns settle over
    // the frames after the list arrives.
    for _ in 0..4 {
        h.run();
    }

    h.inner.get_by_label(count.as_str()).click();
    h.inner.run_steps(2);
    h.inner.get_by_label("hal-powerd.log");
    h.inner.get_by_label("navsyncd.log");
    // The first row is "hal-powerd.log": the menu lists the attachments by
    // name.
    h.inner
        .nth_matching(By::new().label(OPEN_LOG_LABEL), 0)
        .click_accesskit();

    assert!(
        h.inner.step_until(|h| h.state().opened_log.is_some()),
        "the row should ask the database for the log it names"
    );
    assert_eq!(
        h.state()
            .opened_log
            .as_ref()
            .map(|log| (log.name.as_str(), log.text.as_str())),
        Some(("hal-powerd.log", stored_log_text("hal-powerd.log").as_str()))
    );
}

/// A recording storing no log leaves its Logs cell empty: a count of zero is
/// noise on every row of a database nobody attached a log in.
#[test]
fn a_recording_storing_no_log_shows_no_count() {
    let harness = history_harness(vec![listing::entry_with_identity("auto:ride.gtd")]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.run();

    assert!(h.inner.query_by_label_contains(ICON_PAPERCLIP).is_none());
}

/// Never hidden, per DESIGN.md: in a read-only session the row's actions that
/// write are grayed and say the recording history is left as it is, while
/// opening a recording - which writes nothing - stays live.
#[test]
fn the_row_actions_that_write_are_grayed_in_a_read_only_session() {
    let mut harness = history_harness(vec![listing::entry_with_identity("auto:ride.gtd")]);
    harness.write_access = WriteAccess::ReadOnly;
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.step();

    assert!(
        !h.inner.get_by_label("Open").accesskit_node().is_disabled(),
        "opening a stored recording stays live: it writes nothing"
    );
    open_storage_menu(&mut h);
    assert!(
        h.inner
            .get_by_label(PRUNE_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    h.inner.key_press(egui::Key::Escape);
    h.inner.run_steps(2);
    assert!(h.inner.query_by_label("Delete").is_none());

    h.inner.get_by_label(RECORDING_ACTIONS_LABEL).click();
    h.inner.run_steps(2);

    let rename_label = format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}");
    let delete_label = format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}");
    assert!(
        h.inner
            .get_by_label(rename_label.as_str())
            .accesskit_node()
            .is_disabled()
    );
    let delete = h.inner.get_by_label(delete_label.as_str());
    assert!(delete.accesskit_node().is_disabled());
    let delete_center = delete.rect().center();

    h.inner.hover_at_and_settle(delete_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);

    h.inner
        .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);
}

#[test]
fn no_rename_editor_opens_in_a_read_only_session() {
    let mut harness = history_harness(vec![listing::entry_with_identity("auto:ride.gtd")]);
    harness.write_access = WriteAccess::ReadOnly;
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .step_dt(1.0 / 60.0)
        .ui_state(show_history, harness);
    h.run();

    h.inner.get_by_label_contains("ride.gtd").click();
    h.inner.get_by_label_contains("ride.gtd").click();
    h.inner.run_steps(2);
    h.inner.event(egui::Event::Text(" v2".to_owned()));
    h.step();
    h.step();

    assert!(
        h.inner.query_all_by_value("ride.gtd v2").next().is_none(),
        "the read-only session opened the rename editor and typing reached it"
    );
    h.inner.run_steps(2);
    h.inner.get_by_label_contains("ride.gtd").click_secondary();
    h.inner.run_steps(2);
    assert!(
        h.inner
            .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
            .accesskit_node()
            .is_disabled(),
        "the read-only session offers a rename that would be rejected"
    );
}

/// The window opened during startup says the database is opening: it is not
/// unavailable, it is not open yet.
#[test]
fn the_window_reports_the_databases_still_opening() {
    let mut harness = history_harness(vec![listing::entry_with_identity("auto:ride.gtd")]);
    harness.databases_opening = true;
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    // The spinner repaints every frame, so the harness is stepped.
    h.inner.run_steps(2);

    h.inner
        .get_by_label_contains(crate::app::history::OPENING_RECORDINGS_DATABASE);
    assert!(
        h.inner.query_by_label_contains("ride.gtd").is_none(),
        "the list waits for the database"
    );
}

/// The recordings table: identity takes the remaining width (long names
/// get the room), the value columns stay compact, headers carry the
/// resize handles.
#[test]
fn snapshot_history_window_table() {
    let mut harness = history_harness(vec![
        listing::with_stored_logs(listing::entry_with_identity("auto:ride.gtd"), 2),
        listing::entry_with_identity("a much longer recording identity that needs the room"),
        listing::entry_with_identity("survey_flight_2026_07_15.gtd"),
    ]);
    // The temporary database path differs every run, so keep it out of the
    // image.
    harness.worker.hide_path();
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    // Auto columns measure their content over the first frames, so settle
    // before snapshotting.
    for _ in 0..4 {
        h.run();
    }
    h.snapshot("history_window_table");
}

#[test]
fn rename_menu_item_opens_scoped_dialog() {
    let mut first = listing::entry_with_identity("auto:ride.gtd");
    first.db_ref.group_name = "rec_1".to_owned();
    let mut second = listing::entry_with_identity("auto:ride.gtd");
    second.db_ref.group_name = "rec_2".to_owned();
    let harness = history_harness(vec![first, second]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.run();
    h.inner
        .nth_matching(By::new().label(RECORDING_ACTIONS_LABEL), 0)
        .click();
    h.inner.run_steps(2);
    h.inner
        .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
        .click_accesskit();
    h.inner.run_steps(3);
    assert!(h.state().window.has_open_dialog());
    let dialog = h
        .inner
        .get_by_role_and_label(Role::Window, RENAME_IDENTITY_WINDOW_TITLE);
    dialog.get_by_label("auto:ride.gtd");
    dialog.get_by_label("2 recordings in history");
    assert_eq!(
        dialog
            .get_by_label(NEW_IDENTITY_FIELD_LABEL)
            .accesskit_node()
            .value(),
        Some("ride.gtd".to_owned())
    );
    assert_eq!(
        h.inner
            .query_all(By::new().role(Role::TextInput).value("ride.gtd"))
            .count(),
        1
    );
    h.inner.event(Event::Text(" v2".to_owned()));
    h.inner.run_steps(2);
    assert_eq!(
        h.inner
            .get_by_label(NEW_IDENTITY_FIELD_LABEL)
            .accesskit_node()
            .value(),
        Some("ride.gtd v2".to_owned())
    );
}

/// A harness backed by a real database holding one recording whose stored track
/// table is `tracks`, which is what the shelf reads back through the worker.
///
/// The recording is stored with every track live, and the states are written
/// after through the API that takes them.
fn history_harness_with_stored_tracks(tracks: &[TrackRange]) -> HistoryHarness {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db =
        gt_store::Recordings::open_or_create(&dir.path().join("history.h5")).expect("open db");
    let bytes = recordings::bytes_starting_at(1_700_000_000, 209);
    let meta = gt_store::extract_meta(&bytes).expect("meta");
    let live: Vec<TrackRange> = tracks
        .iter()
        .map(|track| TrackRange {
            state: TrackState::Live,
            ..*track
        })
        .collect();
    let db_ref = db
        .insert(
            "auto:ride.gtd",
            &meta,
            &live,
            recordings::segmentation(),
            &bytes,
        )
        .expect("insert recording");
    db.set_tracks(&db_ref, tracks, recordings::segmentation())
        .expect("write the stored track states");

    let worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(db),
        egui::Context::default(),
        PendingWrites::default(),
    );
    let mut window = HistoryWindow::new();
    window.open = true;
    HistoryHarness {
        window,
        listing: HistoryListCache::default(),
        loaded_metas: Vec::new(),
        row_opens: HistoryRowOpens::default(),
        now: Instant::now(),
        worker,
        storage: crate::settings::StorageSettings {
            auto_prune_max_bytes: 0,
            ..crate::settings::StorageSettings::default()
        },
        databases_opening: false,
        write_access: WriteAccess::Owner,
        keyboard_access: KeyboardAccess::Permit,
        opened_log: None,
        opened_recordings: Vec::new(),
        _dir: dir,
    }
}

/// A four-row stored track table: a live track, the tombstone of a track
/// deleted permanently, and two shelved tracks.
fn one_live_a_tombstone_and_two_shelved_tracks() -> Vec<TrackRange> {
    vec![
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

/// Drag the window tall enough for the shelf's lines and the footer, then open
/// the shelf of the only listed recording.
fn open_the_shelf(h: &mut TestHarness<HistoryHarness>) {
    assert!(
        h.inner
            .step_until(|h| h.query_by_label_contains("ride.gtd").is_some()),
        "the recording should appear in the History list"
    );
    let window = h.inner.window_rect("History").expect("the window is shown");
    h.inner
        .press_drag_release(window.max, SHELF_WINDOW_GROWN_BY, 8);
    open_the_shelf_at_the_window_size_it_is_shown_at(h);
}

/// Open the shelf of the only listed recording and wait for its stored track
/// table to arrive.
fn open_the_shelf_at_the_window_size_it_is_shown_at(h: &mut TestHarness<HistoryHarness>) {
    assert!(
        h.inner
            .step_until(|h| h.query_by_label_contains("ride.gtd").is_some()),
        "the recording should appear in the History list"
    );
    // The caret's column position moves for a few frames after the list
    // arrives, until the table settles.
    for _ in 0..4 {
        h.run();
    }
    h.inner.get_by_label(SHOW_SHELVED_TRACKS_LABEL).click();
    assert!(
        h.inner
            .step_until(|h| h.state().window.shelf.has_loaded_tracks()),
        "the shelf should list the recording's shelved tracks"
    );
}

/// What the side panel's shelved-track mark requests: the window opens on that
/// recording's shelf. The recording has a row for the shelf to open under: the
/// listing's filters are cleared.
#[test]
fn open_shelf_opens_the_window_on_the_recordings_shelved_tracks() {
    let harness =
        history_harness_with_stored_tracks(&one_live_a_tombstone_and_two_shelved_tracks());
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    assert!(
        h.inner
            .step_until(|h| h.query_by_label_contains("ride.gtd").is_some()),
        "the recording should appear in the History list"
    );
    let db_ref = h
        .state()
        .entries()
        .and_then(<[_]>::first)
        .map(|entry| entry.db_ref.clone())
        .expect("the listed recording");
    h.state_mut().window.open = false;
    h.state_mut().window.filters.set_search("another recording");

    h.state_mut().listing.invalidate();
    h.state_mut().window.open_shelf(db_ref);

    assert!(h.state().window.open, "the window should open on the shelf");
    assert!(
        h.inner.step_until(|h| h.query_by_label("#3").is_some()),
        "the shelf should list the recording's shelved tracks"
    );
    assert!(h.state().window.filters.search().is_empty());
}

/// A shelved track keeps the number it had before an earlier track was deleted
/// permanently: a track's number is its stored row plus one.
#[test]
fn the_shelf_numbers_a_shelved_track_by_its_stored_row() {
    let harness =
        history_harness_with_stored_tracks(&one_live_a_tombstone_and_two_shelved_tracks());
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    open_the_shelf(&mut h);

    h.inner.get_by_label("#3");
    h.inner.get_by_label("#4");
    assert!(
        h.inner.query_all_by_label("#2").next().is_none(),
        "the tombstone row is a track the shelf leaves out"
    );
}

/// What the listing does with the open shelf once the unshelve lands.
enum ShelfAfterTheUnshelve {
    Closes,
    StaysOpen,
}

/// Unshelving through the shelf writes the stored track states, which the
/// refreshed listing reports.
#[rstest::rstest]
#[case::one_track(
    UNSHELVE_LABEL,
    "3 (1 shelved)",
    ShelfAfterTheUnshelve::StaysOpen,
    900.0,
    false
)]
#[case::every_track(UNSHELVE_ALL_LABEL, "3", ShelfAfterTheUnshelve::Closes, 900.0, false)]
#[case::compact_one_track(
    UNSHELVE_LABEL,
    "3 (1 shelved)",
    ShelfAfterTheUnshelve::StaysOpen,
    600.0,
    true
)]
#[case::compact_every_track(UNSHELVE_ALL_LABEL, "3", ShelfAfterTheUnshelve::Closes, 600.0, true)]
fn unshelving_from_the_shelf_leaves_the_tracks_live(
    #[case] button: &str,
    #[case] expected_track_count: &str,
    #[case] expected_shelf: ShelfAfterTheUnshelve,
    #[case] viewport_width: f32,
    #[case] compact: bool,
) {
    let harness =
        history_harness_with_stored_tracks(&one_live_a_tombstone_and_two_shelved_tracks());
    let mut h = TestHarness::builder()
        .size(egui::vec2(viewport_width, 500.0))
        .ui_state(pump_history, harness);
    if compact {
        h.inner.ctx.all_styles_mut(|style| {
            for font in style.text_styles.values_mut() {
                font.size *= 1.1;
            }
        });
    }
    open_the_shelf(&mut h);
    h.inner.run_steps(8);

    h.inner.nth_matching(By::new().label(button), 0).click();

    assert!(
        h.inner.step_until(|h| {
            h.state()
                .entries()
                .and_then(|entries| entries.first())
                .is_some_and(|entry| table::track_count_text(entry) == expected_track_count)
        }),
        "the refreshed listing should report the unshelved tracks as live"
    );
    match expected_shelf {
        ShelfAfterTheUnshelve::StaysOpen => assert!(
            h.state().window.shelf.is_open(),
            "the shelf should stay open on a recording with a shelved track left"
        ),
        ShelfAfterTheUnshelve::Closes => assert!(
            !h.state().window.shelf.is_open(),
            "the shelf should close once the recording has no shelved track to list"
        ),
    }
}

/// Never hidden, per DESIGN.md: a read-only session still opens the shelf and
/// reads its tracks. Its three write controls stay grayed out.
#[test]
fn the_write_controls_of_the_shelf_are_grayed_in_a_read_only_session() {
    let mut harness =
        history_harness_with_stored_tracks(&one_live_a_tombstone_and_two_shelved_tracks());
    harness.write_access = WriteAccess::ReadOnly;
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    open_the_shelf(&mut h);

    let unshelve = h.inner.nth_matching(By::new().label(UNSHELVE_LABEL), 0);
    assert!(unshelve.accesskit_node().is_disabled());
    let unshelve_center = unshelve.rect().center();
    assert!(
        h.inner
            .get_by_label(UNSHELVE_ALL_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    let delete_shelved = h.inner.get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL);
    assert!(delete_shelved.accesskit_node().is_disabled());
    let delete_shelved_center = delete_shelved.rect().center();

    h.inner.hover_at_and_settle(unshelve_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    h.inner
        .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);

    h.inner.hover_at_and_settle(delete_shelved_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    h.inner
        .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);
}

/// The recording stays in history with the live track it keeps: the shelf's
/// delete takes the shelved tracks of its own recording only.
#[rstest::rstest]
#[case::full(900.0, false)]
#[case::compact(600.0, true)]
fn deleting_the_shelved_tracks_from_the_shelf_leaves_the_recording_its_live_track(
    #[case] viewport_width: f32,
    #[case] compact: bool,
) {
    let harness =
        history_harness_with_stored_tracks(&one_live_a_tombstone_and_two_shelved_tracks());
    let mut h = TestHarness::builder()
        .size(egui::vec2(viewport_width, 500.0))
        .ui_state(pump_history, harness);
    if compact {
        h.inner.ctx.all_styles_mut(|style| {
            for font in style.text_styles.values_mut() {
                font.size *= 1.1;
            }
        });
    }
    open_the_shelf(&mut h);
    h.inner.run_steps(8);

    h.inner
        .get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL)
        .click();
    // The confirmation is laid out over two passes, and egui reports a click
    // on its buttons from the second pass on.
    for _ in 0..4 {
        h.run();
    }
    h.inner.get_by_label(DELETE_SHELVED_TRACKS_LABEL).click();

    // Wait for invalidation before checking the refreshed recording list.
    assert!(
        h.inner.step_until(|h| matches!(
            h.state().listing.view(),
            RecordingListing::Refreshing { entries, .. } if entries.len() == 1
        )),
        "expected the mutation to start refreshing while retaining the recording list"
    );
    assert!(
        h.inner.step_until(|h| {
            h.state()
                .entries()
                .and_then(|entries| entries.first())
                .is_some_and(|entry| table::track_count_text(entry) == "1")
        }),
        "the refreshed listing should report the one live track the recording keeps"
    );
    assert!(
        !h.state().window.shelf.is_open(),
        "the shelf should close once the recording has no shelved track to list"
    );
}

/// A stored track table of one live track followed by `shelved` shelved
/// tracks.
fn one_live_track_and_shelved_tracks(shelved: usize) -> Vec<TrackRange> {
    let mut tracks = vec![TrackRange {
        start: 0,
        end: NAV_POINTS_PER_TRACK,
        state: TrackState::Live,
    }];
    for _ in 0..shelved {
        let start = tracks.last().map_or(0, |track| track.end);
        tracks.push(TrackRange {
            start,
            end: start.saturating_add(NAV_POINTS_PER_TRACK),
            state: TrackState::Shelved,
        });
    }
    tracks
}

/// The action column reserves the width of the shelf's closing line, which
/// holds its widest controls. Every column keeps its width as the user scrolls
/// down to that line, and the window keeps the size it had.
#[test]
fn scrolling_to_the_closing_line_of_the_shelf_keeps_every_column_width() {
    let harness = history_harness_with_stored_tracks(&one_live_track_and_shelved_tracks(
        SHELVED_TRACKS_PAST_THE_FOLD,
    ));
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    open_the_shelf_at_the_window_size_it_is_shown_at(&mut h);
    for _ in 0..6 {
        h.run();
    }
    let over_the_listing = h
        .inner
        .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
        .rect()
        .center();

    // Scroll into the shelf, where the rows in view are shelved tracks alone.
    h.inner.scroll_wheel_at(
        over_the_listing,
        -LISTING_SCROLL_STEP_PX,
        LISTING_SETTLE_FRAMES,
    );
    assert!(
        h.inner.query_by_label_contains("ride.gtd").is_none(),
        "the recording's own row should have scrolled out of view"
    );
    assert!(
        h.inner.query_by_label(UNSHELVE_ALL_LABEL).is_none(),
        "the shelf's closing line should still be below the fold"
    );
    let window = window_rect(&h);
    let settled = SettledListing::read(&h);
    let shelf_action_left = h
        .inner
        .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
        .rect()
        .left();

    for _ in 0..LISTING_SCROLL_STEPS {
        if h.inner.query_by_label(UNSHELVE_ALL_LABEL).is_some() {
            break;
        }
        h.inner.scroll_wheel_at(
            over_the_listing,
            -LISTING_SCROLL_STEP_PX,
            LISTING_SETTLE_FRAMES,
        );
    }
    h.inner.get_by_label(UNSHELVE_ALL_LABEL);

    settled
        .assert_the_columns_stand_where_they_settled(&h, "with the shelf's closing line in view");
    let shelf_action_left_with_closing_line = h
        .inner
        .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
        .rect()
        .left();
    assert!(
        (shelf_action_left_with_closing_line - shelf_action_left).abs() < 1.0,
        "the shelf action starts at {shelf_action_left_with_closing_line:.1}px with the \
         shelf's closing line in view, where it started at {shelf_action_left:.1}px with the \
         line below the fold",
    );
    let window_with_the_closing_line = window_rect(&h);
    assert!(
        (window_with_the_closing_line.width() - window.width()).abs() < 1.0
            && (window_with_the_closing_line.height() - window.height()).abs() < 1.0,
        "the History window is {:.1}x{:.1}px with the shelf's closing line in view, where it \
         was {:.1}x{:.1}px with the line below the fold",
        window_with_the_closing_line.width(),
        window_with_the_closing_line.height(),
        window.width(),
        window.height(),
    );
}

/// What one recording of [`LISTED_FIGURES`] holds.
struct ListedFigures {
    nav_points: usize,
    stored_logs: usize,
}

/// The identity of the recording listed at `index`, counting from the top of
/// the listing.
fn listed_identity(index: usize) -> String {
    format!("ride{index:02}.gtd")
}

/// Where the recording listed at `index` starts, a day earlier for each row
/// down the listing, which the newest-first sort puts them in.
fn listed_start_secs(index: usize) -> i64 {
    const SECONDS_PER_DAY: i64 = 86_400;
    1_700_000_000 - i64::try_from(index).unwrap_or(0) * SECONDS_PER_DAY
}

/// A harness backed by a real database holding [`LISTED_RECORDING_COUNT`]
/// recordings, the first of them with [`SHELVED_TRACKS_OVER_A_WINDOW`] shelved
/// tracks.
fn history_harness_with_a_shelf_over_more_recordings() -> HistoryHarness {
    use gt_store::{LogAttachments as _, LogToAttach};

    let dir = tempfile::tempdir().expect("temp dir");
    let mut db =
        gt_store::Recordings::open_or_create(&dir.path().join("history.h5")).expect("open db");
    let mut stored = Vec::new();
    for (index, figures) in LISTED_FIGURES
        .iter()
        .cycle()
        .take(LISTED_RECORDING_COUNT)
        .enumerate()
    {
        let identity = listed_identity(index);
        let bytes = recordings::bytes_starting_at(listed_start_secs(index), figures.nav_points);
        let meta = gt_store::extract_meta(&bytes).expect("meta");
        let whole_file = [TrackRange {
            start: 0,
            end: meta.nav_point_count,
            state: TrackState::Live,
        }];
        let db_ref = db
            .insert(
                &identity,
                &meta,
                &whole_file,
                recordings::segmentation(),
                &bytes,
            )
            .expect("insert recording");
        for log in 0..figures.stored_logs {
            let name = format!("{identity}-log{log}");
            db.attach_log(
                &db_ref,
                &LogToAttach {
                    name: &name,
                    text: &stored_log_text(&name),
                    settings: StoredLogSettings {
                        association_window: None,
                        filters: Default::default(),
                        year_reference: None,
                        year_resolution: StoredYearResolution::Infer,
                    },
                },
            )
            .expect("attach a log to the recording");
        }
        stored.push(db_ref);
    }
    let shelf_recording = stored.first().expect("the first recording is stored");
    db.set_tracks(
        shelf_recording,
        &one_live_track_and_shelved_tracks(SHELVED_TRACKS_OVER_A_WINDOW),
        recordings::segmentation(),
    )
    .expect("write the stored track states");

    let worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(db),
        egui::Context::default(),
        PendingWrites::default(),
    );
    let mut window = HistoryWindow::new();
    window.open = true;
    HistoryHarness {
        window,
        listing: HistoryListCache::default(),
        loaded_metas: Vec::new(),
        row_opens: HistoryRowOpens::default(),
        now: Instant::now(),
        worker,
        storage: crate::settings::StorageSettings {
            auto_prune_max_bytes: 0,
            ..crate::settings::StorageSettings::default()
        },
        databases_opening: false,
        write_access: WriteAccess::Owner,
        keyboard_access: KeyboardAccess::Permit,
        opened_log: None,
        opened_recordings: Vec::new(),
        _dir: dir,
    }
}

/// Where the listing's columns and the History window itself stood once the
/// listing settled.
struct SettledListing {
    /// Each column's title and the left edge it starts at, the action column
    /// last under the title the failure message names it by.
    column_lefts: Vec<(&'static str, f32)>,
    window: egui::Rect,
}

impl SettledListing {
    fn read(h: &TestHarness<HistoryHarness>) -> Self {
        Self {
            column_lefts: column_lefts(h),
            window: window_rect(h),
        }
    }

    /// Assert the listing stands where it settled, naming `moment` in what a
    /// failure reports.
    fn assert_the_listing_stands_where_it_settled(
        &self,
        h: &TestHarness<HistoryHarness>,
        moment: &str,
    ) {
        self.assert_the_columns_stand_where_they_settled(h, moment);
        let window = window_rect(h);
        assert!(
            (window.width() - self.window.width()).abs() < 1.0
                && (window.height() - self.window.height()).abs() < 1.0,
            "the History window is {:.1}x{:.1}px {moment}, where it settled at {:.1}x{:.1}px",
            window.width(),
            window.height(),
            self.window.width(),
            self.window.height(),
        );
    }

    /// Assert every column starts where it settled, naming `moment` in what a
    /// failure reports.
    fn assert_the_columns_stand_where_they_settled(
        &self,
        h: &TestHarness<HistoryHarness>,
        moment: &str,
    ) {
        let current = column_lefts(h);
        for (column, settled) in &self.column_lefts {
            let Some((_, now)) = current.iter().find(|(name, _)| name == column) else {
                continue;
            };
            assert!(
                (now - settled).abs() < 1.0,
                "the {column} column starts at {now:.1}px {moment}, where it settled at \
                 {settled:.1}px",
            );
        }
    }
}

/// Where every column of the listing starts: the sortable columns from their
/// header cells, and the action column from a recording row's Open control when
/// a recording row is visible.
fn column_lefts(h: &TestHarness<HistoryHarness>) -> Vec<(&'static str, f32)> {
    let mut lefts: Vec<_> = SortColumn::iter()
        .map(|column| (column.title(), header_node(h, column.title()).rect().left()))
        .collect();
    if let Some(open_left) = h
        .inner
        .query_all_by_label(table::OPEN_RECORDING_LABEL)
        .next()
        .map(|button| button.rect().left())
    {
        lefts.push((ACTION_COLUMN, open_left));
    }
    lefts
}

/// Scroll the listing one wheel step at a time until `reached` holds, and
/// report whether it did within [`LISTING_SCROLL_STEPS`].
#[must_use]
fn scroll_the_listing_until(
    h: &mut TestHarness<HistoryHarness>,
    reached: impl Fn(&TestHarness<HistoryHarness>) -> bool,
) -> bool {
    let over_the_listing = h
        .inner
        .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
        .rect()
        .center();
    for _ in 0..LISTING_SCROLL_STEPS {
        if reached(h) {
            return true;
        }
        h.inner.scroll_wheel_at(
            over_the_listing,
            -LISTING_SCROLL_STEP_PX,
            LISTING_SETTLE_FRAMES,
        );
    }
    reached(h)
}

/// Every column of the listing keeps the width the stored recordings need,
/// whichever rows the user has scrolled into view and whichever column the list
/// is ordered by: opening a shelf, scrolling through lines of that shelf alone,
/// scrolling on to the next recording, and ordering the list by another column
/// all leave every column edge and the window where they settled.
#[test]
fn every_column_keeps_its_width_through_the_shelf_the_scroll_and_the_sort() {
    let mut h = TestHarness::builder()
        .size(egui::vec2(1200.0, 500.0))
        .ui_state(
            pump_history,
            history_harness_with_a_shelf_over_more_recordings(),
        );
    let first_listed = listed_identity(0);
    assert!(
        h.inner
            .step_until(|h| h.query_by_label_contains(&first_listed).is_some()),
        "the recordings should appear in the History list"
    );
    for _ in 0..6 {
        h.run();
    }
    let settled = SettledListing::read(&h);

    // The listing's first row is the recording with the shelved tracks.
    h.inner
        .topmost_matching(By::new().label(SHOW_SHELVED_TRACKS_LABEL))
        .click();
    assert!(
        h.inner
            .step_until(|h| h.state().window.shelf.has_loaded_tracks()),
        "the shelf should list the recording's shelved tracks"
    );
    for _ in 0..4 {
        h.run();
    }
    settled.assert_the_listing_stands_where_it_settled(&h, "with the shelf open");

    assert!(
        scroll_the_listing_until(&mut h, |h| {
            h.inner.query_by_label_contains(".gtd").is_none()
        }),
        "the listing should scroll to lines of the shelf alone"
    );
    settled.assert_the_listing_stands_where_it_settled(&h, "with the shelf's lines alone in view");

    let listed_under_the_shelf = listed_identity(1);
    assert!(
        scroll_the_listing_until(&mut h, |h| {
            h.inner
                .query_by_label_contains(&listed_under_the_shelf)
                .is_some()
        }),
        "the listing should scroll past the shelf to the recordings under it"
    );
    settled.assert_the_listing_stands_where_it_settled(
        &h,
        "with the next recording rows back in view",
    );

    // The sort moves from Date, which the list opens ordered by, to Duration,
    // and the second click reverses it. Duration's caret is what a column sized
    // on its header alone would grow by: its header is wider than the durations
    // under it.
    click_header(&h, SortColumn::Duration.title());
    for _ in 0..4 {
        h.run();
    }
    settled.assert_the_listing_stands_where_it_settled(&h, "with the list ordered by Duration");

    click_header(&h, SortColumn::Duration.title());
    for _ in 0..4 {
        h.run();
    }
    settled
        .assert_the_listing_stands_where_it_settled(&h, "with the order of Duration turned around");
}

/// The columns hold what the database holds, not what the filters left: typing
/// an identity filter that leaves one recording moves no column.
///
/// The window is not part of this: it follows the height of what it lists, and
/// the filtered listing is shorter.
#[test]
fn every_column_keeps_its_width_while_a_filter_narrows_the_listing() {
    let mut h = TestHarness::builder()
        .size(egui::vec2(1200.0, 500.0))
        .ui_state(
            pump_history,
            history_harness_with_a_shelf_over_more_recordings(),
        );
    let narrowest_listed = listed_identity(1);
    assert!(
        h.inner
            .step_until(|h| h.query_by_label_contains(&narrowest_listed).is_some()),
        "the recordings should appear in the History list"
    );
    for _ in 0..6 {
        h.run();
    }
    let settled = SettledListing::read(&h);

    // The identity filter is the listing's first text field. The recording it
    // leaves is the one with the narrowest cells: two nav points, no log.
    let filter_field = h
        .inner
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .next()
        .expect("the identity filter field");
    filter_field.focus();
    filter_field.type_text(&narrowest_listed);
    for _ in 0..6 {
        h.run();
    }

    assert!(
        h.inner
            .query_by_label_contains(&listed_identity(0))
            .is_none(),
        "the filter should leave the listing one recording"
    );
    settled.assert_the_columns_stand_where_they_settled(&h, "with a filter on the listing");
}

/// The shelf open on a recording: one line per shelved track with its number
/// and nav-point count, and the closing line that unshelves all of them.
#[test]
fn snapshot_history_window_shelf_open() {
    let mut harness =
        history_harness_with_stored_tracks(&one_live_a_tombstone_and_two_shelved_tracks());
    harness.worker.hide_path();
    harness.load_recordings_before_first_frame();
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    open_the_shelf(&mut h);
    for _ in 0..4 {
        h.run();
    }

    h.snapshot("history_window_shelf_open");
}

/// The same shelf in a read-only session, both unshelve controls grayed.
#[test]
fn snapshot_history_window_shelf_open_read_only() {
    let mut harness =
        history_harness_with_stored_tracks(&one_live_a_tombstone_and_two_shelved_tracks());
    harness.worker.hide_path();
    harness.load_recordings_before_first_frame();
    harness.write_access = WriteAccess::ReadOnly;
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    open_the_shelf(&mut h);
    for _ in 0..4 {
        h.run();
    }

    h.snapshot("history_window_shelf_open_read_only");
}

/// A listing entry with the four sortable value columns set, for the
/// ordering tests. `duration_us` is added to `start_us` to give the entry
/// its time range.
fn sortable_entry(
    identity: &str,
    start_us: i64,
    duration_us: i64,
    nav_point_count: u64,
    gtd_size_bytes: u64,
) -> RecordingEntry {
    let mut entry = listing::entry_with_identity(identity);
    entry.meta.time_range = NavPointTimeRange::covering(&[start_us, start_us + duration_us]);
    entry.meta.nav_point_count = nav_point_count;
    entry.meta.gtd_size_bytes = gtd_size_bytes;
    entry
}

/// Three entries whose columns disagree about the order, so sorting by any
/// one of them produces a different sequence: `beta` is the oldest but the
/// longest and biggest, `alpha` the newest but the shortest and the only one
/// storing no log.
fn sortable_entries() -> Vec<RecordingEntry> {
    vec![
        sortable_entry("Alpha", 3_000, 10, 5, 50),
        listing::with_stored_logs(sortable_entry("beta", 1_000, 300, 100, 5_000), 2),
        listing::with_stored_logs(sortable_entry("Gamma", 2_000, 60, 40, 400), 1),
    ]
}

/// The identities the sort produces, in list order.
fn sorted_identities(sort: HistorySort, entries: &[RecordingEntry]) -> Vec<String> {
    let presentations: Vec<RecordingPresentation> = entries
        .iter()
        .map(RecordingPresentation::from_entry)
        .collect();
    let mut visible: Vec<PresentedRecording<'_>> = entries
        .iter()
        .zip(presentations.iter())
        .map(|(entry, presentation)| PresentedRecording {
            entry,
            presentation,
        })
        .collect();
    sort.apply(&mut visible);
    visible
        .iter()
        .map(|presented| presented.entry.db_ref.identity.clone())
        .collect()
}

/// Every column orders the list by its own value, in both directions.
/// Recording compares case-insensitively on the displayed primary name, so `beta`
/// sorts between `Alpha` and `Gamma`.
#[rstest::rstest]
#[case(SortColumn::Recording, SortDirection::Ascending, ["Alpha", "beta", "Gamma"])]
#[case(SortColumn::Recording, SortDirection::Descending, ["Gamma", "beta", "Alpha"])]
#[case(SortColumn::Started, SortDirection::Ascending, ["beta", "Gamma", "Alpha"])]
#[case(SortColumn::Started, SortDirection::Descending, ["Alpha", "Gamma", "beta"])]
#[case(SortColumn::Duration, SortDirection::Ascending, ["Alpha", "Gamma", "beta"])]
#[case(SortColumn::Duration, SortDirection::Descending, ["beta", "Gamma", "Alpha"])]
#[case(SortColumn::Points, SortDirection::Ascending, ["Alpha", "Gamma", "beta"])]
#[case(SortColumn::Points, SortDirection::Descending, ["beta", "Gamma", "Alpha"])]
#[case(SortColumn::Size, SortDirection::Ascending, ["Alpha", "Gamma", "beta"])]
#[case(SortColumn::Size, SortDirection::Descending, ["beta", "Gamma", "Alpha"])]
#[case(SortColumn::Logs, SortDirection::Ascending, ["Alpha", "Gamma", "beta"])]
#[case(SortColumn::Logs, SortDirection::Descending, ["beta", "Gamma", "Alpha"])]
fn sorting_orders_by_the_chosen_column(
    #[case] column: SortColumn,
    #[case] direction: SortDirection,
    #[case] expected: [&str; 3],
) {
    let entries = sortable_entries();
    let sort = HistorySort { column, direction };

    assert_eq!(sorted_identities(sort, &entries), expected.to_vec());
}

/// Entries that tie on the sorted column keep one stable order regardless of
/// direction, so equal rows do not shuffle when the sort is reversed.
#[test]
fn ties_break_stably_and_independently_of_direction() {
    // Same size, different identities - only the tie-break can separate them.
    let entries = vec![
        sortable_entry("charlie", 3_000, 10, 5, 100),
        sortable_entry("alpha", 1_000, 20, 9, 100),
        sortable_entry("bravo", 2_000, 30, 7, 100),
    ];
    let by_size = |direction| {
        sorted_identities(
            HistorySort {
                column: SortColumn::Size,
                direction,
            },
            &entries,
        )
    };

    assert_eq!(
        by_size(SortDirection::Ascending),
        ["alpha", "bravo", "charlie"]
    );
    assert_eq!(
        by_size(SortDirection::Descending),
        ["alpha", "bravo", "charlie"],
        "reversing the direction must not reshuffle rows that tie on the column",
    );
}

/// Clicking the active column reverses it. Clicking another switches to it
/// in that column's own natural direction.
#[test]
fn header_clicks_reverse_then_switch_columns() {
    let mut sort = HistorySort::default();
    assert_eq!(sort.column, SortColumn::Started);
    assert_eq!(sort.direction, SortDirection::Descending);

    sort.clicked(SortColumn::Started);
    assert_eq!(
        sort.direction,
        SortDirection::Ascending,
        "re-click reverses"
    );

    sort.clicked(SortColumn::Recording);
    assert_eq!(
        (sort.column, sort.direction),
        (SortColumn::Recording, SortDirection::Ascending),
        "recording starts A to Z",
    );

    sort.clicked(SortColumn::Size);
    assert_eq!(
        (sort.column, sort.direction),
        (SortColumn::Size, SortDirection::Descending),
        "size starts largest first, not carrying recording's ascending order",
    );
}

/// Every sortable column carries its own header title and a distinct hint
/// per direction, so no variant can be added without describing itself.
#[test]
fn every_sort_column_describes_itself() {
    let columns: Vec<SortColumn> = SortColumn::iter().collect();
    assert_eq!(
        columns.len(),
        SortColumn::COUNT,
        "the iterator must cover every variant",
    );

    let mut titles: Vec<&str> = columns.iter().map(|c| c.title()).collect();
    titles.sort_unstable();
    titles.dedup();
    assert_eq!(
        titles.len(),
        SortColumn::COUNT,
        "column titles must be unique"
    );

    for column in columns {
        assert_ne!(
            column.order_hint(SortDirection::Ascending),
            column.order_hint(SortDirection::Descending),
            "{column:?} must read differently in each direction",
        );
    }
}

#[rstest::rstest]
#[case("bicycle", Some("Bicycle"))]
#[case("hovercraft", Some("hovercraft"))]
#[case("   ", None)]
fn travel_mode_display_humanizes_the_wire_value(
    #[case] wire: &str,
    #[case] expected: Option<&str>,
) {
    let mut entry = listing::entry_with_identity("auto:ride.gtd");
    entry.travel_mode = Some(wire.to_owned());
    let presentation = RecordingPresentation::from_entry(&entry);
    assert_eq!(presentation.travel_mode(), expected);
}

#[test]
fn note_icon_appears_only_for_nonblank_notes() {
    let mut non_note_metadata = listing::entry_with_identity("auto:ride.gtd");
    non_note_metadata.title = Some("Morning ride".to_owned());
    non_note_metadata.device = Some("u-blox F9P".to_owned());
    non_note_metadata.travel_mode = Some("bicycle".to_owned());
    non_note_metadata.notes = Some("   \t\n  ".to_owned());

    let mut with_notes = listing::entry_with_identity("auto:walk.gtd");
    with_notes.notes = Some("Checked antenna gain".to_owned());

    let harness = history_harness(vec![non_note_metadata, with_notes]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.run();

    assert_eq!(
        h.inner
            .query_all_by_label(HAS_NOTES_ACCESSIBLE_LABEL)
            .count(),
        1
    );
    assert!(h.inner.query_by_label(ICON_NOTE).is_none());
}

/// Settled width of the History window, through the real rendering path
/// ([`HistoryWindow::show`]). A resizable window runs a sizing pass over
/// its content, the path where an un-clipped column would report its
/// full text width and stretch the window.
fn history_window_width(identity: &str) -> f32 {
    let harness = history_harness(vec![listing::entry_with_identity(identity)]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(1600.0, 500.0))
        .ui_state(show_history, harness);
    h.inner
        .settled_window_size("History", 6)
        .expect("the History window is shown")
        .x
}

/// A long recording identity truncates in the History window: a short, a long,
/// and a much longer identity all settle the resizable window at the same
/// width. Without the truncation the identity column would size to its full
/// text and the window would grow with it.
#[test]
fn long_identity_does_not_widen_history_window() {
    let short = history_window_width("auto:ride.gtd");
    let long = history_window_width(&"a/very/long/recording/identity/".repeat(4));
    let longer = history_window_width(&"a/very/long/recording/identity/".repeat(12));
    assert!(
        (long - short).abs() < 1.0 && (longer - short).abs() < 1.0,
        "identity length changed the history window width: \
         short={short}px long={long}px longer={longer}px",
    );
}

#[test]
fn fresh_history_window_uses_the_preferred_viewport_width() {
    let width = history_window_width("auto:ride.gtd");
    let preferred = 1600.0 * HISTORY_WINDOW_SIZING.preferred_fraction.x;
    assert!(
        (width - preferred).abs() < 1.0,
        "width={width} preferred={preferred}"
    );
}

#[rstest::rstest]
#[case::short_listing(SHORT_LIST_ROWS)]
#[case::scrolling_listing(OVERSIZED_ROW_COUNT)]
fn cold_history_placement_and_reopen_preserve_user_geometry(#[case] rows: usize) {
    let mut h = TestHarness::builder()
        .size(HEIGHT_AUDIT_VIEWPORT)
        .ui_state(show_history, history_harness_for_the_height_audit(rows));
    for _ in 0..4 {
        if h.inner.query_by_label(SEARCH_RECORDINGS_LABEL).is_some() {
            break;
        }
        h.step();
    }
    assert!(h.inner.query_by_label(SEARCH_RECORDINGS_LABEL).is_some());
    let first_visible = window_rect(&h);
    let viewport = h.inner.ctx.content_rect();
    assert!((first_visible.center() - viewport.center()).length() < 1.0);
    assert!(viewport.contains_rect(first_visible));
    h.inner.run_steps(8);
    let settled = window_rect(&h);
    h.inner.press_drag_release(
        settled.left_top() + egui::vec2(80.0, 12.0),
        egui::vec2(60.0, -40.0),
        8,
    );
    let moved = window_rect(&h);
    assert!((moved.min - settled.min).length() > 30.0);
    assert!(viewport.contains_rect(moved));
    h.inner.state_mut().window.open = false;
    h.step();
    h.inner.state_mut().window.open = true;
    h.inner.run_steps(8);
    let reopened = window_rect(&h);
    assert!((reopened.min - moved.min).length() < 1.0);
    assert!((reopened.size() - moved.size()).length() < 1.0);
}

#[test]
fn filter_field_does_not_overlap_the_toolbar_controls() {
    let harness = history_harness(vec![listing::entry_with_identity("auto:ride.gtd")]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(1200.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..8 {
        h.step();
    }
    // Shrink toward the window's minimum, where the overlap used to appear.
    let w = window_rect(&h);
    h.inner.press_drag_release(
        egui::pos2(w.right() - 1.0, w.bottom() - 1.0),
        egui::vec2(-500.0, 0.0),
        10,
    );
    for _ in 0..3 {
        h.step();
    }

    let filters_left = h.inner.get_by_label(FILTERS_LABEL).rect().left();
    let search_right = h.inner.get_by_label(SEARCH_RECORDINGS_LABEL).rect().right();
    assert!(
        search_right <= filters_left + 1.0,
        "the search field (right edge {search_right:.0}px) overlaps the \
         Filters button (left edge {filters_left:.0}px)",
    );
}

/// A History window sized to a wide screen, populated with long identities
/// (they clip in the identity column), settled so the auto columns have
/// measured their content.
fn resize_harness() -> TestHarness<'static, HistoryHarness> {
    let long = "a/very/long/recording/identity/that/needs/lots/of/room/".repeat(2);
    let harness = history_harness(vec![
        listing::entry_with_identity(&long),
        listing::entry_with_identity(&format!("{long}/2")),
        listing::entry_with_identity(&format!("{long}/3")),
    ]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(1400.0, 600.0))
        .ui_state(show_history, harness);
    // Settle the sizing pass and let the window finish auto-positioning.
    for _ in 0..10 {
        h.step();
    }
    h
}

/// The rightmost content (the overflow menu button) relative to the window's
/// right edge. Identity fills the leftover width, so this "gap" is only the
/// window's frame padding - at every window size.
fn content_gap_to_window_edge(h: &TestHarness<HistoryHarness>) -> f32 {
    window_rect(h).right() - last_row_action_button_rect(h).right()
}

fn last_row_action_button_rect(h: &TestHarness<HistoryHarness>) -> egui::Rect {
    h.inner
        .query_all_by_label(RECORDING_ACTIONS_LABEL)
        .last()
        .expect("last row action")
        .rect()
}

/// Identity fills the window at every size: the metadata columns keep their
/// content width and identity takes the rest. Growing or shrinking the
/// window keeps the table flush with the right edge and every column
/// on-screen - the table is always exactly as wide as the window.
#[test]
fn identity_fills_the_window_at_every_size() {
    let mut h = resize_harness();
    let settled_gap = content_gap_to_window_edge(&h);

    // Grow the window from its bottom-right corner.
    let before = window_rect(&h);
    h.inner.press_drag_release(
        egui::pos2(before.right() - 1.0, before.bottom() - 1.0),
        egui::vec2(300.0, 0.0),
        8,
    );
    for _ in 0..3 {
        h.step();
    }
    assert!(
        (window_rect(&h).width() - 1400.0 * HISTORY_WINDOW_SIZING.maximum_fraction.x).abs() < 1.0,
        "the window did not grow: {:.0}px -> {:.0}px",
        before.width(),
        window_rect(&h).width(),
    );
    assert!(
        (content_gap_to_window_edge(&h) - settled_gap).abs() < 4.0,
        "growing the window left a gap on the right - identity did not fill it",
    );

    // Shrink it back down. egui clamps the drag at the content's minimum
    // width (measured by a sizing pass when the drag starts), so stay well
    // above that floor: the identity-fill invariant is what matters here.
    let grown = window_rect(&h);
    h.inner.press_drag_release(
        egui::pos2(grown.right() - 1.0, grown.bottom() - 1.0),
        egui::vec2(-80.0, 0.0),
        8,
    );
    for _ in 0..3 {
        h.step();
    }
    assert!(
        window_rect(&h).width() < grown.width() - 40.0,
        "the window did not shrink: {:.0}px -> {:.0}px",
        grown.width(),
        window_rect(&h).width(),
    );
    assert!(
        (content_gap_to_window_edge(&h) - settled_gap).abs() < 4.0,
        "shrinking the window left a gap on the right - identity did not fill it",
    );
}

/// The figures a listing row states in its metadata columns.
struct RowFigures {
    nav_points: u64,
    total_tracks: usize,
    shelved_tracks: usize,
    gtd_size_bytes: u64,
}

/// A listing entry filling every metadata column at once: a date and a
/// duration from its time range, a nav-point count with the shelved-track
/// suffix beside it, and a size.
fn row_filling_every_metadata_column(
    RowFigures {
        nav_points,
        total_tracks,
        shelved_tracks,
        gtd_size_bytes,
    }: RowFigures,
) -> RecordingEntry {
    let mut entry = listing::entry_with_shelved_tracks(
        "auto:ride.gtd",
        TotalTracks(total_tracks),
        ShelvedTracks(shelved_tracks),
    );
    entry.meta.time_range =
        NavPointTimeRange::covering(&[1_700_000_000_000_000, 1_700_003_660_000_000]);
    entry.meta.nav_point_count = nav_points;
    entry.meta.gtd_size_bytes = gtd_size_bytes;
    entry
}

#[rstest::rstest]
#[case::hundreds_of_points(RowFigures {
    nav_points: 199,
    total_tracks: 3,
    shelved_tracks: 2,
    gtd_size_bytes: 17_306,
})]
#[case::millions_of_points(RowFigures {
    nav_points: 12_300_000,
    total_tracks: 333,
    shelved_tracks: 222,
    gtd_size_bytes: 132_746_444,
})]
fn the_action_column_stays_inside_the_window_at_the_width_it_opens_at(#[case] figures: RowFigures) {
    let harness = history_harness(vec![row_filling_every_metadata_column(figures)]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    // The metadata columns measure their content over the first frames, and
    // identity takes what they leave on the frame after.
    for _ in 0..6 {
        h.run();
    }

    let window = window_rect(&h);
    let preferred_width = 900.0 * HISTORY_WINDOW_SIZING.preferred_fraction.x;
    assert!((window.width() - preferred_width).abs() < 1.0);
    let delete = last_row_action_button_rect(&h);
    // The window lays its content out inside the frame margin.
    let ctx = &h.inner.ctx;
    let margin = ctx.style_of(ctx.theme()).spacing.window_margin.right;
    let content_right = window.right() - f32::from(margin);
    assert!(
        delete.right() <= content_right + 1.0,
        "Delete ends at {:.1}px, past the window's content edge at {content_right:.1}px: \
         the listing scrolls sideways and cuts the button off",
        delete.right(),
    );
}

#[test]
fn a_window_narrower_than_the_metadata_columns_keeps_the_shelf_caret() {
    let harness = history_harness(vec![row_filling_every_metadata_column(RowFigures {
        nav_points: 199,
        total_tracks: 3,
        shelved_tracks: 2,
        gtd_size_bytes: 17_306,
    })]);
    let mut h = TestHarness::builder()
        .size(NARROW_VIEWPORT)
        .ui_state(show_history, harness);
    for _ in 0..6 {
        h.run();
    }

    let caret = h.inner.get_by_label(SHOW_SHELVED_TRACKS_LABEL).rect();
    // The Recording column ends where the Started UTC column starts.
    let recording_right = header_node(&h, SortColumn::Started.title()).rect().left();
    assert!(
        caret.right() <= recording_right,
        "the shelf caret ends at {:.1}px, past the Recording column's right edge at \
         {recording_right:.1}px in a {:.0}px viewport: the column clips the caret",
        caret.right(),
        NARROW_VIEWPORT.x,
    );
}

fn window_rect(h: &TestHarness<HistoryHarness>) -> egui::Rect {
    h.inner
        .window_rect("History")
        .expect("the History window is shown")
}

/// The window can be dragged narrower than its settled width. Identity
/// yields as the window shrinks, so the table follows the window down.
#[test]
fn the_window_can_be_shrunk_narrower() {
    let mut h = resize_harness();
    let before = window_rect(&h);
    // Drag the bottom-right resize corner inward.
    let corner = egui::pos2(before.right() - 1.0, before.bottom() - 1.0);
    h.inner
        .press_drag_release(corner, egui::vec2(-200.0, 0.0), 8);
    for _ in 0..3 {
        h.step();
    }
    let after = window_rect(&h);
    assert!(
        after.width() < before.width() - 50.0,
        "the window did not shrink: {:.1}px -> {:.1}px",
        before.width(),
        after.width(),
    );
}

/// The identities the table currently lists, top to bottom, read off the
/// rendered row positions.
fn listed_order(h: &TestHarness<HistoryHarness>, identities: &[&str]) -> Vec<String> {
    let mut rows: Vec<(f32, String)> = identities
        .iter()
        .map(|identity| {
            let top = h.inner.get_by_label_contains(identity).rect().top();
            (top, (*identity).to_owned())
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, identity)| identity).collect()
}

/// Click the table's header for `title`. The toolbar carries an "Identity"
/// label of its own, so match on the lowest node on screen - the header row
/// sits below the toolbar.
fn click_header(h: &TestHarness<HistoryHarness>, title: &str) {
    header_node(h, title).click();
}

/// The table header labelled exactly `title`.
///
/// Takes the lowest matching node: the toolbar and filter row carry labels
/// with the same words ("Identity", "Points") and sit above the table.
fn header_node<'t>(h: &'t TestHarness<HistoryHarness>, title: &'t str) -> egui_kittest::Node<'t> {
    h.inner.bottommost_matching(By::new().label(title))
}

/// Clicking a column header reorders the rendered table, and clicking the
/// same header again reverses it - the sort reaching the actual list, not
/// just the state struct.
#[test]
fn clicking_a_header_reorders_the_rendered_rows() {
    let harness = history_harness(sortable_entries());
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }

    let identities = ["Alpha", "beta", "Gamma"];
    assert_eq!(
        listed_order(&h, &identities),
        ["Alpha", "Gamma", "beta"],
        "the default order is newest first",
    );

    // Sort by Recording: a first click on a new column sorts it A to Z.
    click_header(&h, SortColumn::Recording.title());
    h.run();
    assert_eq!(listed_order(&h, &identities), ["Alpha", "beta", "Gamma"]);

    // Clicking the active column reverses it.
    click_header(&h, SortColumn::Recording.title());
    h.run();
    assert_eq!(listed_order(&h, &identities), ["Gamma", "beta", "Alpha"]);

    // Switching to Points sorts largest first.
    click_header(&h, SortColumn::Points.title());
    h.run();
    assert_eq!(listed_order(&h, &identities), ["beta", "Gamma", "Alpha"]);
}

/// The active column is the only one showing a caret, and the caret follows
/// the direction - so the header always says how the list is ordered.
#[test]
fn only_the_active_column_shows_a_direction_caret() {
    let harness = history_harness(sortable_entries());
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }

    // Default sort is Started descending: exactly one caret, pointing down.
    let carets = |h: &TestHarness<HistoryHarness>, caret: SortCaret| {
        h.inner.query_all_by_label(caret.glyph()).count()
    };
    assert_eq!(carets(&h, SortCaret::Descending), 1);
    assert_eq!(carets(&h, SortCaret::Ascending), 0);

    // Reversing it flips the caret without adding a second one.
    click_header(&h, SortColumn::Started.title());
    h.run();
    assert_eq!(carets(&h, SortCaret::Descending), 0);
    assert_eq!(carets(&h, SortCaret::Ascending), 1);
}

/// The recording ran, rebooted to a clock an hour behind and ran on: its
/// earliest and latest nav point times are neither the first nor the last nav
/// point in file order.
#[test]
fn a_row_reads_its_date_duration_and_time_range_from_the_earliest_and_latest_nav_point() {
    let time_range = NavPointTimeRange::covering(&[
        1_700_003_600_000_000,
        1_700_003_660_000_000,
        1_700_000_000_000_000,
        1_700_000_060_000_000,
    ]);

    assert_eq!(table::started_at_text(time_range), "2023-11-14 22:13");
    assert_eq!(table::duration_text(time_range), "1h 01m");
    assert_eq!(
        table::time_range_text(time_range),
        "2023-11-14 22:13:20 – 23:14:20 UTC"
    );
}

/// The three texts are the row's date cell, its duration cell and the time
/// range line of its breakdown.
#[test]
fn a_row_of_a_recording_with_no_time_range_reads_em_dashes() {
    assert_eq!(table::started_at_text(None), EM_DASH);
    assert_eq!(table::duration_text(None), EM_DASH);
    assert_eq!(table::time_range_text(None), EM_DASH);
}

/// A recording with no time range has no date and no duration to order on, and
/// sorts before every recording that has them.
#[rstest::rstest]
#[case(SortColumn::Started)]
#[case(SortColumn::Duration)]
fn a_recording_with_no_time_range_sorts_first_ascending(#[case] column: SortColumn) {
    let mut entries = sortable_entries();
    entries.push(listing::entry_with_identity("no_time_range"));
    let sort = HistorySort {
        column,
        direction: SortDirection::Ascending,
    };

    assert_eq!(
        sorted_identities(sort, &entries)
            .first()
            .map(String::as_str),
        Some("no_time_range")
    );
}

#[rstest::rstest]
#[case::from("2023-01-01", "")]
#[case::to("", "2099-01-01")]
fn a_date_filter_leaves_out_a_recording_with_no_time_range(
    #[case] filter_date_from: &str,
    #[case] filter_date_to: &str,
) {
    let dated = sortable_entry(
        "auto:ride.gtd",
        1_700_000_000_000_000,
        60_000_000,
        10,
        1_024,
    );
    let mut harness = history_harness(vec![dated, listing::entry_with_identity("auto:blank.gtd")]);
    harness
        .window
        .filters
        .dates_mut()
        .set_draft(RangeBound::Lower, filter_date_from);
    harness
        .window
        .filters
        .dates_mut()
        .set_draft(RangeBound::Upper, filter_date_to);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }

    h.inner.get_by_label_contains("ride.gtd");
    assert!(
        h.inner.query_by_label_contains("blank.gtd").is_none(),
        "a recording with no start date must not pass a date filter"
    );
}

/// A recording carrying ad-hoc sensor channels: two of them, one vector and
/// one scalar, plus counts for every data kind the breakdown reports.
fn entry_with_channels() -> RecordingEntry {
    let mut entry = sortable_entry(
        "auto:sensors.gtd",
        1_700_000_000_000_000,
        3_600_000_000,
        8_940,
        4_096,
    );
    entry.meta.sat_report_count = 1_234;
    entry.meta.marker_count = 12;
    entry.meta.event_marker_count = 3;
    entry.total_tracks = 4;
    entry.channels = vec![
        ChannelSummary {
            name: "accel".to_owned(),
            unit: Some("g".to_owned()),
            description: Some("Frame IMU".to_owned()),
            components: vec!["x".to_owned(), "y".to_owned(), "z".to_owned()],
            sample_count: 12_000,
        },
        ChannelSummary {
            name: "temperature".to_owned(),
            unit: None,
            description: None,
            components: Vec::new(),
            sample_count: 512,
        },
    ];
    entry
}

/// Park the pointer on the widget labelled `label` and hold it there until
/// the hover turns into a tooltip.
fn hover_widget(h: &mut TestHarness<HistoryHarness>, label: &str) {
    let target = topmost_labelled(h, label);
    h.inner.hover_at_and_settle(target, 4);
}

/// Point at the widget labelled `label` and stop before its tooltip opens.
///
/// For reading the cursor a widget requests. A tooltip is its own layer and a
/// big one lands over the pointer, which takes the hover off the widget
/// underneath and resets the cursor - so the cursor has to be read while
/// the widget is still the thing being pointed at.
fn point_at_widget(h: &mut TestHarness<HistoryHarness>, label: &str) {
    let target = topmost_labelled(h, label);
    h.inner.hover_at_and_settle(target, 1);
}

/// Like [`point_at_widget`] for a table header (see [`header_node`]).
fn point_at_header(h: &mut TestHarness<HistoryHarness>, title: &str) {
    let target = header_node(h, title).rect().center();
    h.inner.hover_at_and_settle(target, 1);
}

/// Centre of the topmost widget whose label contains `label`. The table row
/// sits above the footer summary when both hold the same text.
fn topmost_labelled(h: &TestHarness<HistoryHarness>, label: &str) -> egui::Pos2 {
    h.inner
        .topmost_matching(By::new().label_contains(label))
        .rect()
        .center()
}

/// Snapshot the hover breakdown for `entry`, rendered through the same
/// function the tooltip calls.
///
/// Called directly, so the image is just the breakdown: what it covers is
/// everything the breakdown itself determines - which rows appear, how the
/// channels lay out, and where it truncates.
/// That the hover actually reaches it is covered separately, by the tests
/// that hover a real row.
fn snapshot_breakdown(entry: &RecordingEntry, name: &str) {
    let mut h = TestHarness::builder()
        .size(egui::vec2(420.0, 560.0))
        .ui(|ui| table::data_breakdown_ui(ui, entry));
    for _ in 0..3 {
        h.run();
    }
    h.snapshot(name);
}

/// The breakdown of a recording carrying ad-hoc sensor channels: its span,
/// its shape on disk, a count per kind of data, and the channels - vector
/// components, units, and sample counts included.
#[test]
fn snapshot_history_row_breakdown() {
    snapshot_breakdown(&entry_with_channels(), "history_row_breakdown");
}

/// A recording with no channels states that in its breakdown. Its shelved
/// tracks also get the note explaining where they came from.
#[test]
fn snapshot_history_row_breakdown_without_channels() {
    let mut entry = sortable_entry(
        "auto:plain.gtd",
        1_700_000_000_000_000,
        900_000_000,
        42,
        4_096,
    );
    entry.total_tracks = 3;
    entry.shelved_tracks = 1;
    snapshot_breakdown(&entry, "history_row_breakdown_no_channels");
}

/// A recording with more channels than the hover lists shows the first
/// [`MAX_HOVER_CHANNELS`] and counts the rest, so the tooltip cannot grow
/// past the screen.
#[test]
fn snapshot_history_row_breakdown_truncates_long_channel_list() {
    let mut entry = entry_with_channels();
    entry.channels = (0..MAX_HOVER_CHANNELS + 3)
        .map(|i| ChannelSummary {
            // Zero-padded so the name order matches the numeric order.
            name: format!("channel_{i:02}"),
            unit: None,
            description: None,
            components: Vec::new(),
            sample_count: 10,
        })
        .collect();
    snapshot_breakdown(&entry, "history_row_breakdown_many_channels");
}

/// A vector channel shows its component labels. A scalar one is just its
/// name.
#[rstest::rstest]
#[case(&[], "accel")]
#[case(&["x", "y", "z"], "accel (x, y, z)")]
fn channel_title_appends_vector_components(#[case] components: &[&str], #[case] expected: &str) {
    let channel = ChannelSummary {
        name: "accel".to_owned(),
        unit: None,
        description: None,
        components: components.iter().map(|s| (*s).to_owned()).collect(),
        sample_count: 0,
    };

    assert_eq!(table::channel_title(&channel), expected);
}

/// The cursor the window requests right now.
fn cursor_icon(h: &TestHarness<HistoryHarness>) -> egui::CursorIcon {
    h.inner.output().platform_output.cursor_icon
}

/// Each part of the window requests the cursor that matches what it does:
/// only real text entry shows the I-beam, so a column header that sorts on
/// click shows the pointing hand.
#[rstest::rstest]
// Sortable headers act on click.
#[case::points_header(point_at_header, "Points", egui::CursorIcon::PointingHand)]
#[case::recording_header(point_at_header, "Recording", egui::CursorIcon::PointingHand)]
#[case::started_header(point_at_header, "Started UTC", egui::CursorIcon::PointingHand)]
#[case::identity_cell(point_at_widget, "sensors.gtd", egui::CursorIcon::Default)]
// Values and captions do nothing on click.
#[case::date_cell(point_at_widget, "2023-11-14 22:13", egui::CursorIcon::Default)]
#[case::duration_cell(point_at_widget, "1h 00m", egui::CursorIcon::Default)]
#[case::points_cell(point_at_widget, "8.9k", egui::CursorIcon::Default)]
#[case::static_caption(point_at_widget, "1 recording", egui::CursorIcon::Default)]
#[case::filters_button(point_at_widget, FILTERS_LABEL, egui::CursorIcon::Default)]
#[case::storage_button(point_at_widget, STORAGE_SETTINGS_LABEL, egui::CursorIcon::Default)]
fn elements_request_a_cursor_that_matches_what_they_do(
    #[case] hover: fn(&mut TestHarness<HistoryHarness>, &str),
    #[case] label: &str,
    #[case] expected: egui::CursorIcon,
) {
    let mut h = channel_row_harness();

    hover(&mut h, label);

    assert_eq!(
        cursor_icon(&h),
        expected,
        "hovering {label:?} should request {expected:?}",
    );
}

/// The identity filter is real text entry, so it does get the I-beam - the
/// contrast that makes the cursor meaningful everywhere else.
#[test]
fn the_filter_field_still_shows_a_text_cursor() {
    let mut h = channel_row_harness();
    let field = h
        .inner
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .map(|n| n.rect())
        .next()
        .expect("identity filter field");

    h.inner.hover_at_and_settle(field.center(), 1);

    assert_eq!(cursor_icon(&h), egui::CursorIcon::Text);
}

/// A History window showing one recording that carries channels, settled so
/// the auto columns have measured their content.
fn channel_row_harness() -> TestHarness<'static, HistoryHarness> {
    let harness = history_harness(vec![entry_with_channels()]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }
    h
}

/// Hovering *any* of a row's value cells brings up the breakdown, not just
/// the one column whose value is being pointed at - the cells are wired up
/// individually, so each one has to be checked.
#[rstest::rstest]
#[case::date("2023-11-14 22:13")]
#[case::duration("1h 00m")]
#[case::points("8.9k")]
#[case::size("4.0 KB")]
fn hovering_any_value_cell_reveals_the_breakdown(#[case] cell_text: &str) {
    let mut h = channel_row_harness();
    assert!(
        h.inner.query_by_label_contains("custom channel").is_none(),
        "probe: the breakdown must not be visible before the hover",
    );

    hover_widget(&mut h, cell_text);

    assert!(
        h.inner
            .query_by_label_contains("2 custom channels")
            .is_some(),
        "hovering the {cell_text:?} cell should reveal the row's breakdown",
    );
}

/// The breakdown lists the recording's ad-hoc sensor channels - their
/// component labels, units, and sample counts - which no table column
/// shows. This is the whole point of the hover.
#[test]
fn the_breakdown_names_the_recordings_channels() {
    let mut h = channel_row_harness();

    hover_widget(&mut h, "8.9k");

    for expected in [
        "2 custom channels",
        "accel (x, y, z)",
        "Frame IMU",
        "temperature",
        "12,000 samples",
        "512 samples",
        "Satellite reports",
        "1,234",
    ] {
        assert!(
            h.inner.query_by_label_contains(expected).is_some(),
            "the breakdown should mention {expected:?}",
        );
    }
}

/// The identity cell keeps its own metadata hover and gains the breakdown,
/// so the tooltip shows the same content wherever along the row it opens.
#[test]
fn hovering_the_identity_cell_shows_metadata_and_the_breakdown() {
    let mut entry = entry_with_channels();
    entry.title = Some("Morning ride".to_owned());
    let harness = history_harness(vec![entry]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }

    hover_widget(&mut h, "Morning ride");

    assert!(
        h.inner.query_all_by_label_contains("Morning ride").count() >= 2,
        "Morning ride should appear in both the row and its tooltip",
    );
    for expected in [
        "auto:sensors.gtd (auto-generated)",
        "2 custom channels",
        DOUBLE_CLICK_TO_OPEN_HOVER,
    ] {
        assert!(
            h.inner.query_by_label_contains(expected).is_some(),
            "the recording hover should mention {expected:?}",
        );
    }
    assert!(
        h.inner
            .query_by_label_contains("Double-click to rename")
            .is_none()
    );
}

#[rstest::rstest]
#[case::normal(1.0)]
#[case::scaled(1.5)]
fn identity_tooltip_first_hover_matches_reopen_with_long_metadata(#[case] pixels_per_point: f32) {
    let mut entry = entry_with_channels();
    entry.title =
        Some("A long recording title with enough words to wrap across several lines".to_owned());
    entry.device =
        Some("A receiver with a descriptive device name and firmware version".to_owned());
    entry.notes = Some("Recording notes with several observations about the route and reception.\nA second line with further details about the recording.".to_owned());
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 900.0))
        .ui_state(show_history, history_harness(vec![entry]));
    h.inner.set_pixels_per_point(pixels_per_point);
    h.inner
        .ctx
        .options_mut(|options| options.max_passes = NonZeroUsize::MIN);
    h.inner.ctx.all_styles_mut(|style| {
        style.interaction.tooltip_delay = 0.0;
        style.interaction.show_tooltips_only_when_still = false;
    });
    h.run();
    let target = topmost_labelled(&h, "A long recording title");
    h.inner.hover_at(target);
    let mut first_rect = None;
    let mut last_rect = None;
    for _ in 0..5 {
        h.inner.step();
        let layer = h.inner.ctx.memory(|memory| {
            memory
                .areas()
                .visible_layer_ids()
                .iter()
                .find(|layer| layer.order == egui::Order::Tooltip)
                .copied()
        });
        if let Some(rect) = layer
            .and_then(|layer| egui::AreaState::load(&h.inner.ctx, layer.id))
            .map(|area| area.rect())
        {
            first_rect.get_or_insert(rect);
            last_rect = Some(rect);
        }
    }
    let first = first_rect.expect("first tooltip geometry");
    let stable = last_rect.expect("stable tooltip geometry");
    assert!(first.width() >= 320.0 && first.width() <= 900.0);
    assert!(first.height() < 650.0, "first tooltip rectangle: {first:?}");
    assert!((first.width() - stable.width()).abs() <= 1.0);
    assert!((first.height() - stable.height()).abs() <= 1.0);
    assert!(
        h.inner
            .query_by_label_contains("2 custom channels")
            .is_some()
    );
    assert!(
        h.inner
            .query_by_label_contains(DOUBLE_CLICK_TO_OPEN_HOVER)
            .is_some()
    );

    h.inner.hover_at_and_settle(egui::pos2(890.0, 890.0), 4);
    assert_eq!(visible_tooltips(&h), 0);
    h.inner.hover_at_and_settle(target, 4);
    let layer = h
        .inner
        .ctx
        .memory(|memory| {
            memory
                .areas()
                .visible_layer_ids()
                .iter()
                .find(|layer| layer.order == egui::Order::Tooltip)
                .copied()
        })
        .expect("reopened tooltip layer");
    let reopened = egui::AreaState::load(&h.inner.ctx, layer.id)
        .expect("reopened tooltip geometry")
        .rect();
    assert!((first.width() - reopened.width()).abs() <= 1.0);
    assert!((first.height() - reopened.height()).abs() <= 1.0);
}

/// An identity too long for its column opens one tooltip, not two: egui
/// offers the elided text its own tooltip, and the cell's hover already
/// leads with the full identity.
#[test]
fn hovering_a_truncated_identity_opens_a_single_tooltip() {
    let long = "auto:a-recording-identity-far-too-long-for-the-identity-column.gtd";
    let harness = history_harness(vec![listing::entry_with_identity(long)]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(520.0, 300.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }

    hover_widget(&mut h, "a-recording-identity");

    assert!(
        h.inner
            .query_by_label_contains(DOUBLE_CLICK_TO_OPEN_HOVER)
            .is_some(),
        "probe: the identity hover should be open",
    );
    assert_eq!(
        visible_tooltips(&h),
        1,
        "a truncated identity should not stack egui's elided-text tooltip \
         on top of the cell's own hover",
    );
}

/// How many tooltip layers are on screen.
fn visible_tooltips(h: &TestHarness<HistoryHarness>) -> usize {
    h.inner.ctx.memory(|m| {
        m.areas()
            .visible_layer_ids()
            .iter()
            .filter(|layer| layer.order == egui::Order::Tooltip)
            .count()
    })
}

/// A recording with no channels says so on hover.
#[test]
fn hovering_a_channel_free_row_says_it_has_none() {
    let harness = history_harness(vec![sortable_entry(
        "auto:plain.gtd",
        1_700_000_000_000_000,
        900_000_000,
        42,
        4_096,
    )]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }

    hover_widget(&mut h, "42");

    assert!(
        h.inner
            .query_by_label_contains("No custom channels")
            .is_some(),
        "the breakdown should state that the recording carries no channels",
    );
}

/// Every value cell of a row gets its own breakdown widget id: one per
/// column, and different between rows. Dropping either part of the salt
/// would silently merge neighbouring cells' interaction state.
#[test]
fn breakdown_cell_ids_are_distinct_per_cell() {
    let entries = sortable_entries();
    let first = entries.first().expect("first entry");
    let second = entries.get(1).expect("second entry");

    let cells: Vec<egui::Id> = SortColumn::iter()
        .flat_map(|column| {
            [
                table::breakdown_cell_id(first, column),
                table::breakdown_cell_id(second, column),
            ]
        })
        .collect();
    let unique: std::collections::HashSet<egui::Id> = cells.iter().copied().collect();

    assert_eq!(
        unique.len(),
        cells.len(),
        "two breakdown cells share a widget id: {} cells produced {} ids",
        cells.len(),
        unique.len(),
    );
}

/// The track row calls out shelved tracks, and stays quiet when there are
/// none - it is the only place the breakdown mentions them.
#[rstest::rstest]
#[case(4, 0, "4")]
#[case(4, 1, "4 (1 shelved)")]
#[case(0, 0, "0")]
fn track_count_text_states_the_shelved_tracks(
    #[case] total_tracks: usize,
    #[case] shelved_tracks: usize,
    #[case] expected: &str,
) {
    let mut entry = listing::entry_with_identity("auto:ride.gtd");
    entry.total_tracks = total_tracks;
    entry.shelved_tracks = shelved_tracks;

    assert_eq!(table::track_count_text(&entry), expected);
}

/// A History window filled with more recordings than any screen shows at once,
/// each under a long identity, so both axes overflow.
fn crowded_history_harness() -> HistoryHarness {
    let identity = gt_test_utils::oversized_text('r');
    let entries = (0..OVERSIZED_ROW_COUNT)
        .map(|index| {
            let mut entry = listing::entry_with_identity(&format!("{identity}/{index}"));
            entry.meta.gtd_size_bytes = CROWDED_RECORDING_BYTES;
            entry
        })
        .collect();
    history_harness(entries)
}

/// The History window keeps its footer reachable at any viewport: the listing
/// takes the room that is left and scrolls its own rows.
#[rstest::rstest]
fn history_window_fits_every_viewport(
    #[values(CRAMPED_VIEWPORT, NARROW_VIEWPORT, SHORT_VIEWPORT)] viewport: egui::Vec2,
) {
    let mut h = TestHarness::builder()
        .size(viewport)
        .ui_state(show_history, crowded_history_harness());
    for _ in 0..8 {
        h.step();
    }
    h.inner
        .assert_window_fits_the_viewport(AuditedWindow::titled("History"));
    h.inner.assert_control_is_reachable(
        AuditedWindow::titled("History"),
        ControlLabel(CROWDED_FOOTER_STATS),
    );
}

/// The prune dialog with a preview of far more recordings than any viewport
/// lists, each named at length.
fn crowded_prune_harness() -> HistoryHarness {
    let identity = gt_test_utils::oversized_text('r');
    let mut harness = history_harness(Vec::new());
    harness.window.prune.open(WriteAccess::Owner);
    harness.window.prune.request_preview(&harness.worker);
    let (request, mode) = harness
        .window
        .prune
        .active_preview_request()
        .expect("preview request should be active");
    harness.window.apply_prune_preview(
        request,
        mode,
        Ok((0..OVERSIZED_ROW_COUNT)
            .map(|index| DatabaseRef {
                identity: format!("{identity}/{index}"),
                group_name: format!("rec{index}"),
            })
            .collect()),
    );
    harness
}

/// The prune dialog keeps its destructive action reachable at any viewport: the
/// preview list scrolls its own rows.
#[rstest::rstest]
fn prune_dialog_fits_every_viewport(
    #[values(CRAMPED_VIEWPORT, NARROW_VIEWPORT, SHORT_VIEWPORT)] viewport: egui::Vec2,
) {
    let mut h = TestHarness::builder()
        .size(viewport)
        .ui_state(show_history, crowded_prune_harness());
    for _ in 0..8 {
        h.step();
    }
    h.inner
        .assert_window_fits_the_viewport(AuditedWindow::titled(PRUNE_WINDOW_TITLE));
    h.inner.assert_control_is_reachable(
        AuditedWindow::titled(PRUNE_WINDOW_TITLE),
        ControlLabel("Cancel"),
    );
}

#[derive(Clone, Copy)]
enum StalePruneReply {
    Failure,
    Success,
}

#[derive(Clone, Copy)]
enum PruneDialogAuditState {
    Deletable,
    Empty,
    Failed,
    Idle,
    Loading,
    Stale,
}

fn history_harness_with_recordings(
    recordings_to_insert: &[(&str, i64)],
) -> (HistoryHarness, Vec<DatabaseRef>) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Recordings::open_or_create(&dir.path().join("history.h5")).expect("open db");
    let mut refs = Vec::with_capacity(recordings_to_insert.len());
    for &(identity, start_secs) in recordings_to_insert {
        let bytes = recordings::bytes_starting_at(start_secs, 4);
        refs.push(recordings::insert_recording_as_one_whole_file_track(
            &mut db, identity, &bytes,
        ));
    }
    let worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(db),
        egui::Context::default(),
        PendingWrites::default(),
    );
    let mut window = HistoryWindow::new();
    window.open = true;
    (
        HistoryHarness {
            window,
            listing: HistoryListCache::default(),
            loaded_metas: Vec::new(),
            row_opens: HistoryRowOpens::default(),
            now: Instant::now(),
            worker,
            storage: StorageSettings {
                auto_prune_max_bytes: 0,
                ..StorageSettings::default()
            },
            databases_opening: false,
            write_access: WriteAccess::Owner,
            keyboard_access: KeyboardAccess::Permit,
            opened_log: None,
            opened_recordings: Vec::new(),
            _dir: dir,
        },
        refs,
    )
}

fn open_storage_menu(h: &mut TestHarness<HistoryHarness>) {
    h.inner.get_by_label(STORAGE_SETTINGS_LABEL).click();
    h.inner.run_steps(2);
}

fn open_prune_dialog(h: &mut TestHarness<HistoryHarness>) {
    open_storage_menu(h);
    h.inner.get_by_label(PRUNE_LABEL).click();
    h.inner.run_steps(3);
}

#[test]
fn prune_preview_ignores_stale_success_after_criteria_change() {
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, history_harness(Vec::new()));
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(3);

    let (req_a, mode_a) = h
        .inner
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("criteria A request should be active");
    assert_eq!(
        mode_a,
        PruneMode::ByAge {
            max_age_secs: 90 * 86_400,
        }
    );

    h.inner.get_by_label("By count").click();
    h.inner.run_steps(3);
    assert!(
        h.inner
            .state()
            .window
            .prune
            .active_preview_request()
            .is_none()
    );

    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(3);
    let (req_b, mode_b) = h
        .inner
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("criteria B request should be active");
    assert_ne!(req_a, req_b);
    assert_eq!(mode_b, PruneMode::ByCount { keep: 10 });

    let stale_candidate = DatabaseRef {
        identity: "device-a".to_owned(),
        group_name: "stale_rec".to_owned(),
    };
    h.inner
        .state_mut()
        .window
        .apply_prune_preview(req_a, mode_a, Ok(vec![stale_candidate]));
    h.inner.run_steps(3);

    assert!(h.inner.query_by_label("Computing prune preview").is_some());
    assert!(h.inner.query_by_label("Delete these recordings").is_none());
    assert!(h.inner.query_by_label_contains("device-a").is_none());

    let current_candidate = DatabaseRef {
        identity: "device-b".to_owned(),
        group_name: "current_rec".to_owned(),
    };
    h.inner
        .state_mut()
        .window
        .apply_prune_preview(req_b, mode_b, Ok(vec![current_candidate]));
    h.inner.run_steps(3);

    assert!(h.inner.query_by_label_contains("device-b").is_some());
    assert!(h.inner.query_by_label("Delete these recordings").is_some());

    h.inner
        .get_by_role_and_label(Role::SpinButton, "Keep at most")
        .set_value_accesskit(2.0);
    h.inner.run_steps(3);
    assert!(h.inner.query_by_label("Delete these recordings").is_none());
    assert!(h.inner.query_by_label("Preview").is_some());
}

#[rstest::rstest]
#[case::stale_success(StalePruneReply::Success)]
#[case::stale_failure(StalePruneReply::Failure)]
fn prune_preview_ignores_stale_reply_after_close_and_reopen(#[case] stale: StalePruneReply) {
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, history_harness(Vec::new()));
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(3);

    let (old_request, old_mode) = h
        .inner
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("initial preview request should be active");

    h.inner.get_by_label("Cancel").click();
    h.inner.run_steps(3);
    assert!(!h.inner.state().window.prune.is_open());

    let make_stale_result = || match stale {
        StalePruneReply::Success => Ok(vec![DatabaseRef {
            identity: "device-old".to_owned(),
            group_name: "old_rec".to_owned(),
        }]),
        StalePruneReply::Failure => Err(DbError::Backend("stale failure".to_owned())),
    };

    h.inner
        .state_mut()
        .window
        .apply_prune_preview(old_request, old_mode, make_stale_result());
    h.inner.run_steps(3);
    assert!(!h.inner.state().window.prune.is_open());

    open_prune_dialog(&mut h);
    h.inner
        .state_mut()
        .window
        .apply_prune_preview(old_request, old_mode, make_stale_result());
    h.inner.run_steps(3);
    assert!(h.inner.query_by_label("Preview").is_some());
    assert!(h.inner.query_by_label("Delete these recordings").is_none());
    assert!(
        h.inner
            .query_by_label_contains("Prune preview failed")
            .is_none()
    );

    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(3);
    let (new_request, new_mode) = h
        .inner
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("reopened preview request should be active");
    assert_ne!(old_request.generation(), new_request.generation());
    assert_ne!(old_request, new_request);

    h.inner
        .state_mut()
        .window
        .apply_prune_preview(old_request, old_mode, make_stale_result());
    h.inner.run_steps(3);
    assert!(h.inner.query_by_label("Computing prune preview").is_some());
    assert!(h.inner.query_by_label("Delete these recordings").is_none());
    assert!(
        h.inner
            .query_by_label_contains("Prune preview failed")
            .is_none()
    );
    assert!(h.inner.query_by_label_contains("device-old").is_none());

    h.inner.state_mut().window.apply_prune_preview(
        new_request,
        new_mode,
        Ok(vec![DatabaseRef {
            identity: "device-fresh".to_owned(),
            group_name: "fresh_rec".to_owned(),
        }]),
    );
    h.inner.run_steps(3);
    assert!(h.inner.query_by_label_contains("device-fresh").is_some());
    assert!(h.inner.query_by_label("Delete these recordings").is_some());
}

#[test]
fn prune_preview_failure_exposes_error_and_retry_preserves_inputs() {
    let (harness, refs) = history_harness_with_recordings(&[
        ("auto:ride.gtd", 1_700_000_000),
        ("auto:ride.gtd", 1_700_010_000),
    ]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.inner.state_mut().load_recordings_before_first_frame();
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("By count").click();
    h.inner.run_steps(3);
    h.inner
        .get_by_role_and_label(Role::SpinButton, "Keep at most")
        .set_value_accesskit(1.0);
    h.inner.run_steps(3);

    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(3);
    let (failed_request, failed_mode) = h
        .inner
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("preview request should be active");
    assert_eq!(failed_mode, PruneMode::ByCount { keep: 1 });

    h.inner.state_mut().window.apply_prune_preview(
        failed_request,
        failed_mode,
        Err(DbError::Backend("disk read failed".to_owned())),
    );
    h.inner.run_steps(3);

    assert!(h.inner.query_by_label("Computing prune preview").is_none());
    assert!(
        h.inner
            .query_by_label("Prune preview failed: Backend error: disk read failed")
            .is_some()
    );
    assert!(h.inner.query_by_label("Retry").is_some());
    assert!(h.inner.query_by_label("Cancel").is_some());
    assert!(h.inner.query_by_label("Delete these recordings").is_none());

    h.inner.get_by_label("Retry").click();
    h.inner.run_steps(3);

    let (retry_request, retry_mode) = h
        .inner
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("retry request should be active");
    assert_ne!(retry_request, failed_request);
    assert_eq!(retry_mode, PruneMode::ByCount { keep: 1 });

    let (request, mode, result) =
        wait_for_prune_preview_response(&h.inner.state().worker, retry_request);
    h.inner
        .state_mut()
        .window
        .apply_prune_preview(request, mode, result);
    h.inner.run_steps(3);

    let oldest_size = h
        .state()
        .entries()
        .expect("listing ready")
        .iter()
        .find(|entry| entry.db_ref == refs[0])
        .expect("oldest recording entry")
        .meta
        .gtd_size_bytes;
    let expected_header = format!(
        "1 recording ({}) will be deleted",
        gt_fmt::format_bytes(oldest_size)
    );
    assert!(h.inner.query_by_label(&expected_header).is_some());
    let prune_window = h
        .inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
    assert!(prune_window.query_by_label_contains("ride.gtd").is_some());
    assert!(
        prune_window
            .query_by_label_contains(&refs[0].to_string())
            .is_none()
    );
    assert!(h.inner.query_by_label("Delete these recordings").is_some());
}

fn wait_for_prune_preview_response(
    worker: &HistoryWorker,
    expected: PrunePreviewRequestId,
) -> (
    PrunePreviewRequestId,
    PruneMode,
    Result<Vec<DatabaseRef>, DbError>,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for response in worker.poll() {
            if let Response::PrunePreview {
                request,
                mode,
                result,
            } = response
                && request == expected
            {
                return (request, mode, result);
            }
        }
        assert!(
            Instant::now() < deadline,
            "worker should reply to the retry request"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn prune_preview_with_unavailable_worker_fails_instead_of_spinning() {
    let mut harness = history_harness(Vec::new());
    harness.worker = HistoryWorker::disabled();
    harness.window.prune.open(WriteAccess::Owner);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.inner.run_steps(3);

    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(3);

    assert!(h.inner.query_by_label("Computing prune preview").is_none());
    assert!(
        h.inner
            .query_by_label("Prune preview failed: History database is unavailable")
            .is_some()
    );
    assert!(h.inner.query_by_label("Retry").is_some());
    assert!(h.inner.query_by_label("Cancel").is_some());
}

#[test]
fn prune_confirm_deletes_exact_previewed_candidates_once() {
    let (harness, refs) = history_harness_with_recordings(&[
        ("auto:ride.gtd", 1_700_000_000),
        ("auto:ride.gtd", 1_700_010_000),
        ("auto:walk.gtd", 1_700_005_000),
    ]);
    let oldest_ride = refs[0].clone();
    let newest_ride = refs[1].clone();
    let walk = refs[2].clone();

    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    assert!(
        h.inner.step_until(|h| h
            .state()
            .entries()
            .is_some_and(|entries| entries.len() == 3)),
        "all three recordings should list before pruning"
    );
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("By count").click();
    h.inner.run_steps(3);
    h.inner
        .get_by_role_and_label(Role::SpinButton, "Keep at most")
        .set_value_accesskit(1.0);
    h.inner.run_steps(3);
    h.inner.get_by_label("Preview").click();

    let oldest_size = h
        .state()
        .entries()
        .expect("listing ready")
        .iter()
        .find(|entry| entry.db_ref == oldest_ride)
        .expect("oldest recording entry")
        .meta
        .gtd_size_bytes;
    let expected_header = format!(
        "1 recording ({}) will be deleted",
        gt_fmt::format_bytes(oldest_size)
    );
    assert!(
        h.inner
            .step_until(|h| h.query_by_label(&expected_header).is_some()),
        "preview should list the single oldest ride recording with its reclaimed size"
    );
    let candidate_center = {
        let prune_window = h
            .inner
            .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
        let candidate = prune_window.get_by_label_contains("ride.gtd");
        assert!(
            prune_window
                .query_by_label_contains(&oldest_ride.to_string())
                .is_none()
        );
        candidate.rect().center()
    };
    h.inner.hover_at_and_settle(candidate_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    h.inner.get_by_label(&oldest_ride.to_string());

    h.inner.get_by_label("Delete these recordings").click();
    h.inner.run_steps(3);
    assert!(!h.inner.state().window.prune.is_open());

    assert!(
        h.inner.step_until(|h| h
            .state()
            .entries()
            .is_some_and(|entries| entries.len() == 2)),
        "listing should refresh to the two surviving recordings"
    );
    let remaining: Vec<DatabaseRef> = h
        .inner
        .state()
        .entries()
        .expect("listing ready")
        .iter()
        .map(|entry| entry.db_ref.clone())
        .collect();
    assert!(!remaining.contains(&oldest_ride));
    assert!(remaining.contains(&newest_ride));
    assert!(remaining.contains(&walk));

    open_prune_dialog(&mut h);
    assert!(h.inner.query_by_label("Preview").is_some());
    assert!(h.inner.query_by_label("Delete these recordings").is_none());
}

#[test]
fn prune_empty_preview_is_non_destructive_and_close_dismisses() {
    let (harness, _) = history_harness_with_recordings(&[("auto:ride.gtd", 1_700_000_000)]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(pump_history, harness);
    assert!(
        h.inner.step_until(|h| h
            .state()
            .entries()
            .is_some_and(|entries| entries.len() == 1)),
        "recording should list before pruning"
    );
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("By count").click();
    h.inner.run_steps(3);
    h.inner.get_by_label("Preview").click();

    assert!(
        h.inner
            .step_until(|h| h.query_by_label("Nothing to prune").is_some()),
        "empty preview should report Nothing to prune"
    );
    assert!(h.inner.query_by_label("Delete these recordings").is_none());
    assert!(h.inner.query_by_label("Close").is_some());

    h.inner.get_by_label("Close").click();
    h.inner.run_steps(3);
    assert!(!h.inner.state().window.prune.is_open());
    assert_eq!(h.inner.state().entries().expect("listing ready").len(), 1);
}

#[rstest::rstest]
#[case::idle_cramped(PruneDialogAuditState::Idle, CRAMPED_VIEWPORT, "Cancel")]
#[case::loading_cramped(PruneDialogAuditState::Loading, CRAMPED_VIEWPORT, "Cancel")]
#[case::empty_cramped(PruneDialogAuditState::Empty, CRAMPED_VIEWPORT, "Close")]
#[case::deletable_cramped(PruneDialogAuditState::Deletable, CRAMPED_VIEWPORT, "Cancel")]
#[case::failed_cramped(PruneDialogAuditState::Failed, CRAMPED_VIEWPORT, "Cancel")]
#[case::stale_cramped(PruneDialogAuditState::Stale, CRAMPED_VIEWPORT, "Cancel")]
#[case::stale_narrow(PruneDialogAuditState::Stale, NARROW_VIEWPORT, "Cancel")]
#[case::deletable_narrow(PruneDialogAuditState::Deletable, NARROW_VIEWPORT, "Cancel")]
fn prune_dialog_keeps_action_row_reachable_in_every_state(
    #[case] state: PruneDialogAuditState,
    #[case] viewport: egui::Vec2,
    #[case] dismiss_label: &str,
) {
    let mut harness = history_harness(Vec::new());
    harness.window.prune.open(WriteAccess::Owner);
    match state {
        PruneDialogAuditState::Idle => {}
        PruneDialogAuditState::Loading => {
            harness.window.prune.request_preview(&harness.worker);
        }
        PruneDialogAuditState::Empty => {
            harness.window.prune.request_preview(&harness.worker);
            let (request, mode) = harness
                .window
                .prune
                .active_preview_request()
                .expect("preview request active");
            harness
                .window
                .apply_prune_preview(request, mode, Ok(Vec::new()));
        }
        PruneDialogAuditState::Deletable => {
            harness.window.prune.request_preview(&harness.worker);
            let (request, mode) = harness
                .window
                .prune
                .active_preview_request()
                .expect("preview request active");
            harness.window.apply_prune_preview(
                request,
                mode,
                Ok(vec![DatabaseRef {
                    identity: "auto:ride.gtd".to_owned(),
                    group_name: "rec0".to_owned(),
                }]),
            );
        }
        PruneDialogAuditState::Failed => {
            harness.window.prune.request_preview(&harness.worker);
            let (request, mode) = harness
                .window
                .prune
                .active_preview_request()
                .expect("preview request active");
            harness.window.apply_prune_preview(
                request,
                mode,
                Err(DbError::Backend("disk read failed".to_owned())),
            );
        }
        PruneDialogAuditState::Stale => {
            harness.window.prune.request_preview(&harness.worker);
            harness.set_entries(vec![listing::entry_with_identity("auto:added.gtd")]);
        }
    }

    let mut h = TestHarness::builder()
        .size(viewport)
        .ui_state(show_history, harness);
    for _ in 0..8 {
        h.step();
    }
    h.inner
        .assert_window_fits_the_viewport(AuditedWindow::titled(PRUNE_WINDOW_TITLE));
    h.inner.assert_control_is_reachable(
        AuditedWindow::titled(PRUNE_WINDOW_TITLE),
        ControlLabel(dismiss_label),
    );
}

/// Raise the confirmation over `scope`, at what the harness's own listing
/// reports the delete would take.
fn open_the_delete_shelved_confirmation(
    harness: &mut HistoryHarness,
    scope: DeleteShelvedTracksScope,
) {
    let listing = match harness.listing.view() {
        RecordingListing::Ready { entries, .. }
        | RecordingListing::Refreshing { entries, .. }
        | RecordingListing::RefreshFailed { entries, .. } => &**entries,
        RecordingListing::Failed { .. } | RecordingListing::Pending => &[],
    };
    harness
        .window
        .delete_shelved_prompt
        .open(scope, listing, harness.write_access);
}

#[test]
fn closing_and_reopening_history_clears_delete_shelved_confirmation() {
    let mut harness = history_harness(vec![listing::entry_with_shelved_tracks(
        "auto:ride.gtd",
        TotalTracks(4),
        ShelvedTracks(2),
    )]);
    open_the_delete_shelved_confirmation(&mut harness, DeleteShelvedTracksScope::EveryRecording);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.inner.run_steps(3);
    assert!(h.state().window.delete_shelved_prompt.is_up());
    h.inner.get_by_label(DELETE_SHELVED_WINDOW_TITLE);

    h.state_mut().window.open = false;
    h.inner.run_steps(2);
    assert!(!h.state().window.delete_shelved_prompt.is_up());
    assert!(
        h.inner
            .query_by_label(DELETE_SHELVED_WINDOW_TITLE)
            .is_none()
    );

    h.state_mut().window.open = true;
    h.inner.run_steps(3);
    assert!(!h.state().window.delete_shelved_prompt.is_up());
    assert!(
        h.inner
            .query_by_label(DELETE_SHELVED_WINDOW_TITLE)
            .is_none()
    );
}

#[test]
fn prune_dialog_blocks_read_only_open_and_disables_delete_when_write_access_drops() {
    let mut blocked = history_harness(Vec::new());
    blocked.window.prune.open(WriteAccess::ReadOnly);
    assert!(!blocked.window.prune.is_open());

    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, history_harness(Vec::new()));
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(3);
    let (request, mode) = h
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("preview request active");
    h.state_mut().window.apply_prune_preview(
        request,
        mode,
        Ok(vec![DatabaseRef {
            identity: "auto:ride.gtd".to_owned(),
            group_name: "rec0".to_owned(),
        }]),
    );
    h.inner.run_steps(3);

    h.state_mut().write_access = WriteAccess::ReadOnly;
    h.inner.run_steps(3);

    let delete_center = {
        let prune_window = h
            .inner
            .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
        let delete_button = prune_window.get_by_label(DELETE_PRUNE_CONFIRM_LABEL);
        assert!(delete_button.accesskit_node().is_disabled());
        assert_eq!(
            prune_window
                .query_all(By::new().label_contains(READ_ONLY_RECORDING_HISTORY_HOVER))
                .count(),
            1,
            "read-only notice should appear in the Prune dialog body"
        );
        delete_button.rect().center()
    };
    h.inner.hover_at_and_settle(delete_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    assert_eq!(
        h.inner
            .query_all(By::new().label_contains(READ_ONLY_RECORDING_HISTORY_HOVER))
            .count(),
        2,
        "hovering the disabled prune button should also show the read-only tooltip"
    );

    h.inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE)
        .get_by_label("Close")
        .click();
    h.inner.run_steps(2);
    assert!(!h.state().window.prune.is_open());
}

#[test]
fn prune_dialog_formats_titled_candidates_with_utc_start_time_and_fallback_display_identity() {
    let mut titled = listing::entry_with_identity("auto:survey.gtd");
    titled.title = Some("Harbor survey".to_owned());
    titled.meta.time_range =
        NavPointTimeRange::covering(&[1_715_351_520_000_000, 1_715_355_120_000_000]);
    let titled_ref = titled.db_ref.clone();
    let missing_ref = DatabaseRef {
        identity: "auto:unlisted.gtd".to_owned(),
        group_name: "rec9".to_owned(),
    };

    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, history_harness(vec![titled]));
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(3);
    let (request, mode) = h
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("preview request active");
    h.state_mut().window.apply_prune_preview(
        request,
        mode,
        Ok(vec![titled_ref.clone(), missing_ref.clone()]),
    );
    h.inner.run_steps(3);

    let titled_center = {
        let prune_window = h
            .inner
            .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
        let row = prune_window.get_by_label("Harbor survey (2024-05-10 14:32 UTC)");
        prune_window.get_by_label("unlisted.gtd");
        assert!(
            prune_window
                .query_by_label_contains(&titled_ref.to_string())
                .is_none()
        );
        assert!(
            prune_window
                .query_by_label_contains(&missing_ref.to_string())
                .is_none()
        );
        row.rect().center()
    };
    h.inner.hover_at_and_settle(titled_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    h.inner.get_by_label(&titled_ref.to_string());
}

#[derive(Clone, Copy)]
enum PruneInvalidationTrigger {
    IdentityRename,
    ListingAdded,
    ListingModified,
    ListingRemoved,
}

#[derive(Clone, Copy)]
enum PrunePreviewPhase {
    Empty,
    Loading,
    Ready,
}

#[rstest::rstest]
#[case::ready_listing_added(PrunePreviewPhase::Ready, PruneInvalidationTrigger::ListingAdded)]
#[case::ready_listing_removed(PrunePreviewPhase::Ready, PruneInvalidationTrigger::ListingRemoved)]
#[case::ready_listing_modified(PrunePreviewPhase::Ready, PruneInvalidationTrigger::ListingModified)]
#[case::ready_identity_rename(PrunePreviewPhase::Ready, PruneInvalidationTrigger::IdentityRename)]
#[case::loading_listing_added(PrunePreviewPhase::Loading, PruneInvalidationTrigger::ListingAdded)]
#[case::loading_identity_rename(
    PrunePreviewPhase::Loading,
    PruneInvalidationTrigger::IdentityRename
)]
#[case::empty_listing_added(PrunePreviewPhase::Empty, PruneInvalidationTrigger::ListingAdded)]
fn prune_preview_invalidates_on_listing_change_and_identity_rename_while_preserving_inputs(
    #[case] phase: PrunePreviewPhase,
    #[case] trigger: PruneInvalidationTrigger,
) {
    let make_alpha = |size_bytes| {
        let mut entry = listing::entry_with_identity("auto:alpha.gtd");
        entry.meta.gtd_size_bytes = size_bytes;
        entry
    };
    let make_beta = || {
        let mut entry = listing::entry_with_identity("auto:beta.gtd");
        entry.db_ref.group_name = "rec1".to_owned();
        entry.meta.gtd_size_bytes = 4_096;
        entry
    };
    let alpha_ref = make_alpha(2_048).db_ref;
    let beta_ref = make_beta().db_ref;

    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(
            show_history,
            history_harness(vec![make_alpha(2_048), make_beta()]),
        );
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("By count").click();
    h.inner.run_steps(2);
    h.inner
        .get_by_role_and_label(Role::SpinButton, "Keep at most")
        .set_value_accesskit(3.0);
    h.inner.run_steps(2);
    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(2);

    let (initial_request, initial_mode) = h
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("initial preview request active");
    assert_eq!(initial_mode, PruneMode::ByCount { keep: 3 });

    match phase {
        PrunePreviewPhase::Loading => {}
        PrunePreviewPhase::Ready => {
            h.state_mut().window.apply_prune_preview(
                initial_request,
                initial_mode,
                Ok(vec![alpha_ref.clone()]),
            );
            h.inner.run_steps(2);
            h.inner.get_by_label(DELETE_PRUNE_CONFIRM_LABEL);
        }
        PrunePreviewPhase::Empty => {
            h.state_mut()
                .window
                .apply_prune_preview(initial_request, initial_mode, Ok(Vec::new()));
            h.inner.run_steps(2);
            h.inner.get_by_label("Nothing to prune");
        }
    }

    match trigger {
        PruneInvalidationTrigger::ListingAdded => {
            let mut gamma = listing::entry_with_identity("auto:gamma.gtd");
            gamma.db_ref.group_name = "rec2".to_owned();
            h.state_mut()
                .set_entries(vec![make_alpha(2_048), make_beta(), gamma]);
        }
        PruneInvalidationTrigger::ListingRemoved => {
            h.state_mut().set_entries(vec![make_beta()]);
        }
        PruneInvalidationTrigger::ListingModified => {
            h.state_mut()
                .set_entries(vec![make_alpha(8_192), make_beta()]);
        }
        PruneInvalidationTrigger::IdentityRename => {
            let targets = IdentityRenameTargets::new(
                IdentityRename {
                    source: "auto:alpha.gtd",
                    destination: "commute",
                },
                None,
            );
            h.state_mut().window.apply_identity_rename(targets);
        }
    }
    h.inner.run_steps(3);

    if matches!(phase, PrunePreviewPhase::Loading) {
        h.state_mut().window.apply_prune_preview(
            initial_request,
            initial_mode,
            Ok(vec![alpha_ref]),
        );
        h.inner.run_steps(2);
    }

    let prune_window = h
        .inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
    prune_window.get_by_label(STALE_PREVIEW_NOTICE);
    assert!(
        prune_window
            .query_by_label(DELETE_PRUNE_CONFIRM_LABEL)
            .is_none()
    );
    assert!(prune_window.query_by_label("Preview").is_some());
    assert_eq!(
        prune_window
            .get_by_role_and_label(Role::SpinButton, "Keep at most")
            .accesskit_node()
            .numeric_value(),
        Some(3.0)
    );

    prune_window.get_by_label("Preview").click();
    h.inner.run_steps(2);
    let (fresh_request, fresh_mode) = h
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("fresh preview request active");
    assert_ne!(fresh_request.generation(), initial_request.generation());
    assert_eq!(fresh_mode, PruneMode::ByCount { keep: 3 });

    h.state_mut()
        .window
        .apply_prune_preview(fresh_request, fresh_mode, Ok(vec![beta_ref]));
    h.inner.run_steps(3);

    let prune_window = h
        .inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
    assert!(prune_window.query_by_label(STALE_PREVIEW_NOTICE).is_none());
    prune_window.get_by_label("1 recording (4.0 KB) will be deleted");
    prune_window.get_by_label(DELETE_PRUNE_CONFIRM_LABEL);
}

#[test]
fn prune_preview_keeps_ready_state_on_unchanged_listing_refresh() {
    let make_alpha = || {
        let mut entry = listing::entry_with_identity("auto:alpha.gtd");
        entry.meta.gtd_size_bytes = 2_048;
        entry
    };
    let alpha_ref = make_alpha().db_ref;

    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, history_harness(vec![make_alpha()]));
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(2);
    let (request, mode) = h
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("preview request active");
    h.state_mut()
        .window
        .apply_prune_preview(request, mode, Ok(vec![alpha_ref]));
    h.inner.run_steps(2);

    h.state_mut().set_entries(vec![make_alpha()]);
    h.inner.run_steps(3);

    let prune_window = h
        .inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
    assert!(prune_window.query_by_label(STALE_PREVIEW_NOTICE).is_none());
    prune_window.get_by_label("1 recording (2.0 KB) will be deleted");
    prune_window.get_by_label(DELETE_PRUNE_CONFIRM_LABEL);
}

#[derive(Clone, Copy)]
enum ReclaimedSizeCase {
    AllKnown,
    AllZero,
    PartiallyMissing,
    PartiallyZero,
}

#[rstest::rstest]
#[case::all_known(ReclaimedSizeCase::AllKnown, "2 recordings (3.5 KB) will be deleted")]
#[case::all_zero(ReclaimedSizeCase::AllZero, "2 recordings will be deleted")]
#[case::partially_zero(ReclaimedSizeCase::PartiallyZero, "2 recordings will be deleted")]
#[case::partially_missing(ReclaimedSizeCase::PartiallyMissing, "2 recordings will be deleted")]
fn prune_preview_displays_total_reclaimed_bytes_and_omits_absent_or_unmatched_sizes(
    #[case] case: ReclaimedSizeCase,
    #[case] expected_header: &str,
) {
    let mut first = listing::entry_with_identity("auto:survey.gtd");
    first.title = Some("Harbor survey".to_owned());
    first.meta.time_range =
        NavPointTimeRange::covering(&[1_715_351_520_000_000, 1_715_355_120_000_000]);

    let mut second = listing::entry_with_identity("auto:commute.gtd");
    second.db_ref.group_name = "rec1".to_owned();

    let (entries, candidates) = match case {
        ReclaimedSizeCase::AllKnown => {
            first.meta.gtd_size_bytes = 2_048;
            second.meta.gtd_size_bytes = 1_536;
            let refs = vec![first.db_ref.clone(), second.db_ref.clone()];
            (vec![first, second], refs)
        }
        ReclaimedSizeCase::AllZero => {
            let refs = vec![first.db_ref.clone(), second.db_ref.clone()];
            (vec![first, second], refs)
        }
        ReclaimedSizeCase::PartiallyZero => {
            first.meta.gtd_size_bytes = 2_048;
            let refs = vec![first.db_ref.clone(), second.db_ref.clone()];
            (vec![first, second], refs)
        }
        ReclaimedSizeCase::PartiallyMissing => {
            first.meta.gtd_size_bytes = 2_048;
            let refs = vec![first.db_ref.clone(), second.db_ref.clone()];
            (vec![first], refs)
        }
    };

    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, history_harness(entries));
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(2);
    let (request, mode) = h
        .state()
        .window
        .prune
        .active_preview_request()
        .expect("preview request active");
    h.state_mut()
        .window
        .apply_prune_preview(request, mode, Ok(candidates));
    h.inner.run_steps(3);

    let prune_window = h
        .inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
    prune_window.get_by_label(expected_header);
    prune_window.get_by_label("Harbor survey (2024-05-10 14:32 UTC)");
    prune_window.get_by_label("commute.gtd");
    assert!(prune_window.query_by_label_contains(EM_DASH).is_none());
    assert!(prune_window.query_by_label_contains("0 B").is_none());
}

#[test]
fn reopening_open_prune_dialog_expands_and_raises_without_clearing_preview() {
    assert_eq!(PRUNE_WINDOW_TITLE, "Prune history");

    let mut entry =
        listing::entry_with_shelved_tracks("auto:alpha.gtd", TotalTracks(3), ShelvedTracks(1));
    entry.meta.gtd_size_bytes = 4_096;
    let entry_ref = entry.db_ref.clone();

    struct PruneWithOverlay {
        history: HistoryHarness,
        show_foreground_overlay: bool,
    }

    let mut h = TestHarness::builder()
        .size(egui::vec2(1024.0, 640.0))
        .ui_state(
            |ui, state: &mut PruneWithOverlay| {
                show_history(ui, &mut state.history);
                if state.show_foreground_overlay {
                    Window::new("Foreground overlay")
                        .order(PRUNE_WINDOW_ORDER)
                        .show(ui.ctx(), |ui| {
                            ui.label("Overlay body");
                        });
                }
            },
            PruneWithOverlay {
                history: history_harness(vec![entry]),
                show_foreground_overlay: false,
            },
        );
    h.inner.run_steps(3);

    h.inner.get_by_label(STORAGE_SETTINGS_LABEL).click();
    h.inner.run_steps(2);
    h.inner.get_by_label(PRUNE_LABEL).click();
    h.inner.run_steps(3);

    h.inner.get_by_label("Preview").click();
    h.inner.run_steps(2);
    let (request, mode) = h
        .state()
        .history
        .window
        .prune
        .active_preview_request()
        .expect("preview request active");
    h.state_mut()
        .history
        .window
        .apply_prune_preview(request, mode, Ok(vec![entry_ref]));
    h.inner.run_steps(3);

    let collapse_id = PruneDialog::window_id().with("collapsing");
    let mut collapsing = CollapsingState::load(&h.inner.ctx, collapse_id)
        .expect("prune tool window collapsing state");
    collapsing.set_open(false);
    collapsing.store(&h.inner.ctx);
    h.state_mut().show_foreground_overlay = true;
    h.inner.run_steps(4);

    assert_eq!(
        ToolWindow::is_frontmost_after_layout_in_order(
            &h.inner.ctx,
            PRUNE_WINDOW_ORDER,
            PruneDialog::window_id(),
        ),
        Some(false)
    );
    assert!(h.inner.query_by_label(DELETE_PRUNE_CONFIRM_LABEL).is_none());

    h.inner
        .get_by_label(STORAGE_SETTINGS_LABEL)
        .click_accesskit();
    h.inner.run_steps(2);
    assert!(
        h.inner
            .get_by_label("Delete shelved tracks (1)…")
            .accesskit_node()
            .is_disabled()
    );
    h.inner.get_by_label(PRUNE_LABEL).click_accesskit();
    h.inner.run_steps(5);

    assert_eq!(
        ToolWindow::is_frontmost_after_layout_in_order(
            &h.inner.ctx,
            PRUNE_WINDOW_ORDER,
            PruneDialog::window_id(),
        ),
        Some(true)
    );
    let prune_window = h
        .inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
    prune_window.get_by_label("1 recording (4.0 KB) will be deleted");
    prune_window.get_by_label("alpha.gtd");
    prune_window.get_by_label(DELETE_PRUNE_CONFIRM_LABEL);
}

#[rstest::rstest]
#[case::by_age("By age", PRUNE_MODE_AGE_HOVER)]
#[case::by_total_size("By total size", PRUNE_MODE_SIZE_HOVER)]
#[case::by_count("By count", PRUNE_MODE_COUNT_HOVER)]
fn prune_mode_selectors_explain_pruning_semantics_on_hover(
    #[case] mode_label: &str,
    #[case] expected_hover: &str,
) {
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, history_harness(Vec::new()));
    h.inner.run_steps(3);

    open_prune_dialog(&mut h);
    let selector_center = h
        .inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE)
        .get_by_label(mode_label)
        .rect()
        .center();
    h.inner.hover_at_and_settle(selector_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    h.inner.get_by_label(expected_hover);
}

#[test]
fn snapshot_delete_shelved_confirmation() {
    let mut harness = history_harness(vec![listing::entry_with_shelved_tracks(
        "auto:ride.gtd",
        TotalTracks(12),
        ShelvedTracks(3),
    )]);
    // The temporary database path differs every run.
    harness.worker.hide_path();
    open_the_delete_shelved_confirmation(&mut harness, DeleteShelvedTracksScope::EveryRecording);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }
    h.snapshot("delete_shelved_confirmation");
}

/// The confirmation states which recordings the delete removes from history
/// entirely, and writes them out under that line. A recording is one of them
/// when it holds only shelved tracks.
#[test]
fn snapshot_delete_shelved_confirmation_deleting_recordings_whole() {
    let entries = vec![
        listing::entry_with_shelved_tracks("auto:ride.gtd", TotalTracks(4), ShelvedTracks(1)),
        listing::entry_with_shelved_tracks("auto:walk.gtd", TotalTracks(2), ShelvedTracks(2)),
        listing::entry_with_shelved_tracks("auto:sail.gtd", TotalTracks(3), ShelvedTracks(3)),
    ];
    let mut harness = history_harness(entries);
    harness.worker.hide_path();
    open_the_delete_shelved_confirmation(&mut harness, DeleteShelvedTracksScope::EveryRecording);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }
    h.snapshot("delete_shelved_confirmation_deleting_recordings_whole");
}

/// The confirmation the shelf raises: it states the one recording it takes the
/// tracks from, and that the delete removes this recording entirely.
#[test]
fn snapshot_delete_shelved_confirmation_for_one_recording() {
    let entries = vec![
        listing::entry_with_shelved_tracks("auto:ride.gtd", TotalTracks(4), ShelvedTracks(1)),
        listing::entry_with_shelved_tracks("auto:walk.gtd", TotalTracks(2), ShelvedTracks(2)),
    ];
    let walk = DatabaseRef {
        identity: "auto:walk.gtd".to_owned(),
        group_name: "rec0".to_owned(),
    };
    let mut harness = history_harness(entries);
    harness.worker.hide_path();
    open_the_delete_shelved_confirmation(
        &mut harness,
        DeleteShelvedTracksScope::OneRecording(walk),
    );
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }
    h.snapshot("delete_shelved_confirmation_for_one_recording");
}

/// The confirmation once the last shelved track has gone from the recording
/// list: it stays up, states that there is nothing left to delete, grays the
/// delete out, and counts down on its Close button.
#[test]
fn snapshot_delete_shelved_confirmation_with_every_track_live() {
    let mut harness = history_harness(vec![listing::entry_with_shelved_tracks(
        "auto:ride.gtd",
        TotalTracks(12),
        ShelvedTracks(3),
    )]);
    // The temporary database path differs every run.
    harness.worker.hide_path();
    open_the_delete_shelved_confirmation(&mut harness, DeleteShelvedTracksScope::EveryRecording);
    // The last shelved track goes while the confirmation is up.
    harness.set_entries(vec![listing::entry_with_shelved_tracks(
        "auto:ride.gtd",
        TotalTracks(12),
        ShelvedTracks(0),
    )]);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    // The test steps through the frames. The confirmation requests a repaint
    // every frame it counts down, and `h.run()` never settles while it does.
    for _ in 0..6 {
        h.step();
    }
    h.snapshot("delete_shelved_confirmation_every_track_live");
}

/// The delete-shelved confirmation stays inside the screen and keeps its
/// buttons reachable however many tracks it lists and however many recordings
/// it removes entirely.
#[rstest::rstest]
fn delete_shelved_confirmation_fits_every_viewport(
    #[values(CRAMPED_VIEWPORT, NARROW_VIEWPORT, SHORT_VIEWPORT)] viewport: egui::Vec2,
) {
    let identity = gt_test_utils::oversized_text('r');
    let entries: Vec<RecordingEntry> = (0..OVERSIZED_ROW_COUNT)
        .map(|index| {
            listing::entry_with_shelved_tracks(
                &format!("{identity}/{index}"),
                TotalTracks(OVERSIZED_ROW_COUNT),
                ShelvedTracks(OVERSIZED_ROW_COUNT),
            )
        })
        .collect();
    let mut harness = history_harness(entries);
    open_the_delete_shelved_confirmation(&mut harness, DeleteShelvedTracksScope::EveryRecording);
    let mut h = TestHarness::builder()
        .size(viewport)
        .ui_state(show_history, harness);
    for _ in 0..8 {
        h.step();
    }
    h.inner
        .assert_window_fits_the_viewport(AuditedWindow::titled(DELETE_SHELVED_WINDOW_TITLE));
    h.inner.assert_control_is_reachable(
        AuditedWindow::titled(DELETE_SHELVED_WINDOW_TITLE),
        ControlLabel("Cancel"),
    );
}

/// Settled height of the History window listing `rows` recordings, through the
/// real rendering path ([`HistoryWindow::show`]).
fn settled_history_window_height(rows: usize) -> f32 {
    let mut h = TestHarness::builder()
        .size(HEIGHT_AUDIT_VIEWPORT)
        .ui_state(show_history, history_harness_for_the_height_audit(rows));
    h.inner
        .settled_window_size("History", 10)
        .expect("the History window is shown")
        .y
}

/// A short listing leaves the History window at the height of its rows, well
/// under the height it opens at.
#[test]
fn a_short_list_settles_the_window_at_its_content_height() {
    let height = settled_history_window_height(SHORT_LIST_ROWS);
    assert!(
        height < 350.0,
        "the History window settled at {height:.0}px listing {SHORT_LIST_ROWS} \
         recordings, far more than three rows and the footer need: it stopped tracking \
         its content",
    );
}

/// More recordings than the window shows leave it at the height it opened at,
/// the rows scrolling inside it from there on.
#[test]
fn a_list_longer_than_the_window_leaves_it_at_the_height_it_opened_at() {
    let height = settled_history_window_height(OVERSIZED_ROW_COUNT);
    let preferred_height = HEIGHT_AUDIT_VIEWPORT.y * HISTORY_WINDOW_SIZING.preferred_fraction.y;
    assert!((height - preferred_height).abs() < 1.0);
}

/// A window that grew for a long listing fits a short one again: its height
/// matches the rows it draws now.
#[test]
fn a_window_that_listed_more_rows_than_it_shows_fits_a_short_list_again() {
    let mut h = TestHarness::builder().size(HEIGHT_AUDIT_VIEWPORT).ui_state(
        show_history,
        history_harness_for_the_height_audit(OVERSIZED_ROW_COUNT),
    );
    h.inner.run_steps(8);
    let grown = h.inner.window_rect("History").expect("the window is shown");

    h.inner.state_mut().set_entries(
        (0..SHORT_LIST_ROWS)
            .map(|index| listing::entry_with_identity(&format!("auto:ride{index}.gtd")))
            .collect(),
    );
    h.inner.run_steps(8);
    let shrunk = h.inner.window_rect("History").expect("the window is shown");

    let opened_on_three = settled_history_window_height(SHORT_LIST_ROWS);
    assert!(
        (shrunk.height() - opened_on_three).abs() < 1.0,
        "the History window is {:.0}px tall listing {SHORT_LIST_ROWS} recordings, where a \
         window opened on the same {SHORT_LIST_ROWS} is {opened_on_three:.0}px: the \
         {OVERSIZED_ROW_COUNT} it listed before left it {:.0}px tall and it stayed there",
        shrunk.height(),
        grown.height(),
    );
}

/// A drag on the bottom edge shortens the window, and the listing scrolls in
/// what is left.
#[test]
fn a_drag_on_the_bottom_edge_shortens_the_window_for_good() {
    let mut h = TestHarness::builder().size(HEIGHT_AUDIT_VIEWPORT).ui_state(
        show_history,
        history_harness_for_the_height_audit(OVERSIZED_ROW_COUNT),
    );
    h.inner.run_steps(8);
    let before = h.inner.window_rect("History").expect("the window is shown");

    h.inner.press_drag_release(
        egui::pos2(before.center().x, before.bottom()),
        egui::vec2(0.0, -DRAGGED_UP_BY_PX),
        8,
    );
    h.inner.run_steps(8);
    let after = h.inner.window_rect("History").expect("the window is shown");

    assert!(
        (after.height() - (before.height() - DRAGGED_UP_BY_PX)).abs() < 1.0,
        "the History window is {:.0}px tall after a {DRAGGED_UP_BY_PX:.0}px drag up from \
         {:.0}px: the drag was undone by its rows",
        after.height(),
        before.height(),
    );
}

/// A harness listing `rows` recordings under names sorting in the order they
/// are built, with the database path kept out of the image.
fn history_harness_for_the_height_audit(rows: usize) -> HistoryHarness {
    let entries = (0..rows)
        .map(|index| {
            let mut entry = listing::entry_with_identity(&format!("auto:ride{index:03}.gtd"));
            entry.meta.gtd_size_bytes = CROWDED_RECORDING_BYTES;
            entry
        })
        .collect();
    let mut harness = history_harness(entries);
    harness.worker.hide_path();
    harness
}

/// The History window listing more recordings than the screen holds.
#[test]
fn snapshot_listing_longer_than_the_screen() {
    let mut h = TestHarness::builder().size(HEIGHT_AUDIT_VIEWPORT).ui_state(
        show_history,
        history_harness_for_the_height_audit(OVERSIZED_ROW_COUNT),
    );
    for _ in 0..8 {
        h.run();
    }
    h.snapshot_with_color_tolerance("history_listing_longer_than_the_screen");
}

/// The History window after the user drags its bottom edge up while it lists
/// more recordings than the screen holds.
#[test]
fn snapshot_window_dragged_shorter_than_its_listing() {
    let mut h = TestHarness::builder().size(HEIGHT_AUDIT_VIEWPORT).ui_state(
        show_history,
        history_harness_for_the_height_audit(OVERSIZED_ROW_COUNT),
    );
    for _ in 0..8 {
        h.run();
    }
    let window = h.inner.window_rect("History").expect("the window is shown");
    h.inner.press_drag_release(
        egui::pos2(window.center().x, window.bottom()),
        egui::vec2(0.0, -DRAGGED_UP_BY_PX),
        8,
    );
    // No hover highlight or scrollbar is drawn over the listing: the hover
    // point is away from the rows.
    h.inner
        .hover_at_and_settle(egui::pos2(HEIGHT_AUDIT_VIEWPORT.x - 1.0, 1.0), 8);
    h.snapshot_with_color_tolerance("history_window_dragged_shorter");
}

#[derive(Clone, Copy)]
enum ExpectedOptionalColumns {
    All,
    DurationAndSizeOnly,
    WithoutSizeOrLogs,
}

#[rstest::rstest]
#[case::wide(1400.0, 1.0, 1.0, ExpectedOptionalColumns::All)]
#[case::normal(850.0, 1.0, 1.0, ExpectedOptionalColumns::DurationAndSizeOnly)]
#[case::scaled(900.0, 1.5, 1.0, ExpectedOptionalColumns::WithoutSizeOrLogs)]
#[case::narrow(500.0, 1.0, 1.0, ExpectedOptionalColumns::WithoutSizeOrLogs)]
#[case::larger_font(1200.0, 1.0, 1.25, ExpectedOptionalColumns::All)]
fn responsive_columns_preserve_identity_and_header_row_alignment(
    #[case] viewport_width: f32,
    #[case] scale: f32,
    #[case] font_scale: f32,
    #[case] optional_columns: ExpectedOptionalColumns,
) {
    let entry = row_filling_every_metadata_column(RowFigures {
        nav_points: 12_300_000,
        total_tracks: 333,
        shelved_tracks: 222,
        gtd_size_bytes: 132_746_444,
    });
    let started_id = table::breakdown_cell_id(&entry, SortColumn::Started);
    let points_id = table::breakdown_cell_id(&entry, SortColumn::Points);
    let recording = entry.db_ref.clone();
    let mut harness = history_harness(vec![entry]);
    harness.window.shelf.set_loaded_for_test(
        recording.clone(),
        recordings::synthetic_track_table_summary(
            &recording,
            &one_live_a_tombstone_and_two_shelved_tracks(),
            None,
        ),
    );
    let mut h = TestHarness::builder()
        .size(egui::vec2(viewport_width, 700.0))
        .ui_state(show_history, harness);
    h.inner.set_pixels_per_point(scale);
    h.inner.ctx.all_styles_mut(|style| {
        for font in style.text_styles.values_mut() {
            font.size *= font_scale;
        }
    });
    h.inner.run_steps(8);
    let started = h
        .inner
        .ctx
        .read_response(started_id)
        .expect("recording started cell")
        .rect;
    let recording_start = header_node(&h, SortColumn::Recording.title()).rect().left();
    let minimum_recording = h
        .inner
        .ctx
        .style_of(h.inner.ctx.theme())
        .text_styles
        .get(&egui::TextStyle::Body)
        .expect("body font")
        .size
        * 14.0;
    assert!(started.left() - recording_start >= minimum_recording - 2.0);
    let points = h
        .inner
        .ctx
        .read_response(points_id)
        .expect("recording points cell")
        .rect;
    let header_points = header_node(&h, "Points").rect();
    assert!((header_points.right() - points.right()).abs() < 2.0);
    h.inner
        .get_all_by_label("15 points")
        .next()
        .expect("shelf count");
    h.inner.get_by_label("Open");
    match optional_columns {
        ExpectedOptionalColumns::All => {
            h.inner.get_by_label("Duration");
            h.inner.get_by_label("Size");
            h.inner.get_by_label("Logs");
        }
        ExpectedOptionalColumns::DurationAndSizeOnly => {
            h.inner.get_by_label("Duration");
            h.inner.get_by_label("Size");
            assert!(h.inner.query_by_label("Logs").is_none());
            h.inner.get_by_label("Sort by");
        }
        ExpectedOptionalColumns::WithoutSizeOrLogs => {
            assert!(h.inner.query_by_label("Size").is_none());
            assert!(h.inner.query_by_label("Logs").is_none());
            h.inner.get_by_label("Sort by");
        }
    }
    let logical_width = viewport_width / scale;
    if (800.0..1000.0).contains(&logical_width) {
        let window = window_rect(&h);
        let action = last_row_action_button_rect(&h);
        assert!(
            window.contains_rect(action),
            "action {action:?} outside window {window:?}",
        );
    }
}

#[test]
fn resizing_restores_optional_columns_and_preserves_the_active_sort() {
    let entry = row_filling_every_metadata_column(RowFigures {
        nav_points: 12_300_000,
        total_tracks: 333,
        shelved_tracks: 222,
        gtd_size_bytes: 132_746_444,
    });
    let mut h = TestHarness::builder()
        .size(egui::vec2(1400.0, 700.0))
        .ui_state(show_history, history_harness(vec![entry]));
    h.inner.run_steps(8);
    header_node(&h, "Logs").click();
    h.inner.run_steps(2);
    let wide = window_rect(&h);
    h.inner.press_drag_release(
        egui::pos2(wide.right() - 1.0, wide.bottom() - 1.0),
        egui::vec2(-500.0, 0.0),
        8,
    );
    h.inner.run_steps(4);
    assert!(h.inner.query_by_label("Logs").is_none());
    h.inner.get_by_label("Size");
    assert_eq!(h.state().window.sort.column, SortColumn::Logs);
    assert_eq!(
        h.inner
            .get_by_label("Sort by")
            .accesskit_node()
            .value()
            .as_deref(),
        Some("Logs")
    );
    let narrow = window_rect(&h);
    assert!(narrow.width() < wide.width() - 300.0);
    h.inner.press_drag_release(
        egui::pos2(narrow.right() - 1.0, narrow.bottom() - 1.0),
        egui::vec2(500.0, 0.0),
        8,
    );
    h.inner.run_steps(4);
    header_node(&h, "Logs");
    assert!(h.inner.query_by_label("Sort by").is_none());
    assert_eq!(h.state().window.sort.column, SortColumn::Logs);
    assert_eq!(h.state().window.sort.direction, SortDirection::Descending);
}

#[test]
fn hidden_sort_columns_remain_selectable_and_show_the_active_order() {
    let entry = row_filling_every_metadata_column(RowFigures {
        nav_points: 12_300_000,
        total_tracks: 333,
        shelved_tracks: 222,
        gtd_size_bytes: 132_746_444,
    });
    let mut h = TestHarness::builder()
        .size(egui::vec2(850.0, 600.0))
        .ui_state(show_history, history_harness(vec![entry]));
    h.inner.run_steps(6);
    assert!(h.inner.query_by_label("Logs").is_none());
    h.inner.get_by_label("Duration");
    h.inner.get_by_label("Size");
    h.inner.get_by_label("Sort by").click();
    h.inner.run_steps(2);
    h.inner.get_by_label("Logs").click();
    h.inner.run_steps(2);
    assert_eq!(h.state().window.sort.column, SortColumn::Logs);
    assert_eq!(h.state().window.sort.direction, SortDirection::Descending);
    assert_eq!(
        h.inner
            .get_by_label("Sort by")
            .accesskit_node()
            .value()
            .as_deref(),
        Some("Logs")
    );
    assert_eq!(
        h.inner
            .get_by_label(SORT_DIRECTION_LABEL)
            .accesskit_node()
            .value()
            .as_deref(),
        Some("largest first")
    );
    h.inner.get_by_label(SORT_DIRECTION_LABEL).click();
    h.inner.run_steps(2);
    assert_eq!(h.state().window.sort.direction, SortDirection::Ascending);
    assert_eq!(
        h.inner
            .get_by_label(SORT_DIRECTION_LABEL)
            .accesskit_node()
            .value()
            .as_deref(),
        Some("smallest first")
    );
}

#[test]
fn compact_recording_actions_open_logs_when_the_logs_column_is_hidden() {
    let mut harness = history_harness_with_recording("auto:ride.gtd", &["receiver.log"]);
    harness.load_recordings_before_first_frame();
    let mut h = TestHarness::builder()
        .size(egui::vec2(500.0, 600.0))
        .ui_state(pump_history, harness);
    h.inner.run_steps(8);
    assert!(h.inner.query_by_label("Logs").is_none());
    h.inner
        .get_by_label(RECORDING_ACTIONS_LABEL)
        .click_accesskit();
    h.inner.run_steps(2);
    h.inner
        .get_by_label(format!("{ICON_PAPERCLIP} {ATTACHED_LOGS_LABEL} (1)").as_str())
        .click_accesskit();
    h.inner.run_steps(2);
    h.inner.get_by_label("receiver.log");
    h.inner.get_by_label(OPEN_LOG_LABEL).click_accesskit();
    assert!(h.inner.step_until(|h| h.state().opened_log.is_some()));
    assert_eq!(
        h.state().opened_log.as_ref().map(|log| log.name.as_str()),
        Some("receiver.log")
    );
}

#[test]
fn compact_shelf_actions_preserve_read_only_recovery_and_delete_controls() {
    let entry = row_filling_every_metadata_column(RowFigures {
        nav_points: 12_300_000,
        total_tracks: 333,
        shelved_tracks: 222,
        gtd_size_bytes: 132_746_444,
    });
    let recording = entry.db_ref.clone();
    let mut harness = history_harness(vec![entry]);
    harness.write_access = WriteAccess::ReadOnly;
    harness.window.shelf.set_loaded_for_test(
        recording.clone(),
        recordings::synthetic_track_table_summary(
            &recording,
            &one_live_a_tombstone_and_two_shelved_tracks(),
            None,
        ),
    );
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 700.0))
        .ui_state(show_history, harness);
    h.inner.run_steps(8);
    let unshelve = h.inner.get_by_label(UNSHELVE_ALL_LABEL);
    assert!(unshelve.accesskit_node().is_disabled());
    let delete = h.inner.get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL);
    assert!(delete.accesskit_node().is_disabled());
    let center = delete.rect().center();
    h.inner.hover_at_and_settle(center, 4);
    h.inner
        .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);
}

struct RetainedHistoryView {
    sort: HistorySort,
    focused: Option<egui::Id>,
    visible_shelf_row: String,
    visible_shelf_row_top: f32,
}

impl RetainedHistoryView {
    fn assert_preserved(&self, h: &TestHarness<HistoryHarness>) {
        assert_eq!(h.state().window.sort, self.sort);
        assert_eq!(h.state().window.filters.search(), "ride");
        assert_eq!(h.inner.ctx.memory(|memory| memory.focused()), self.focused);
        assert!(h.inner.query_by_label_contains(".gtd").is_none());
        let row_top = h.inner.get_by_label(&self.visible_shelf_row).rect().top();
        assert!((row_top - self.visible_shelf_row_top).abs() < 1.0);
    }
}

#[test]
fn invalidation_retains_content_expanded_shelf_scroll_sort_filter_and_focus_during_refresh() {
    let mut h = TestHarness::builder()
        .size(egui::vec2(1200.0, 500.0))
        .ui_state(
            pump_history,
            history_harness_with_a_shelf_over_more_recordings(),
        );
    let first_listed = listed_identity(0);
    assert!(
        h.inner
            .step_until(|h| h.query_by_label_contains(&first_listed).is_some())
    );
    h.inner.run_steps(4);

    h.inner
        .topmost_matching(By::new().label(SHOW_SHELVED_TRACKS_LABEL))
        .click();
    assert!(
        h.inner
            .step_until(|h| h.state().window.shelf.has_loaded_tracks())
    );
    h.inner.run_steps(2);

    click_header(&h, SortColumn::Duration.title());
    h.inner.run_steps(2);

    assert!(scroll_the_listing_until(&mut h, |h| {
        h.inner.query_by_label_contains(".gtd").is_none()
    }));
    h.inner.get_by_label(SEARCH_RECORDINGS_LABEL).focus();
    h.inner.run_steps(2);
    h.inner.event(egui::Event::Text("ride".to_owned()));
    h.inner.run_steps(2);
    let visible_shelf_row = (2..=SHELVED_TRACKS_OVER_A_WINDOW + 1)
        .map(|track| format!("#{track}"))
        .find(|label| h.inner.query_by_label(label).is_some())
        .expect("a scrolled shelf row should be in view");
    let visible_shelf_row_top = h.inner.get_by_label(&visible_shelf_row).rect().top();
    let before = RetainedHistoryView {
        sort: h.state().window.sort,
        focused: h.inner.ctx.memory(|memory| memory.focused()),
        visible_shelf_row,
        visible_shelf_row_top,
    };
    assert!(before.focused.is_some());

    {
        let _access = HistoryAccess::lock();
        h.state_mut().listing.invalidate();
        h.state_mut().window.invalidate_shelf_track_table();
        h.inner.run_steps(3);

        assert!(matches!(
            h.state().listing.view(),
            RecordingListing::Refreshing { .. }
        ));
        assert!(h.inner.query_by_label(LOADING_HISTORY_LABEL).is_none());
        h.inner.get_by_label(STORAGE_SETTINGS_LABEL);
        h.inner.get_by_label("12 of 12 recordings");
        h.inner
            .get_by_label_contains(&format!("12 recordings {MIDDLE_DOT} "));
        h.inner.get_by_label(REFRESHING_LABEL);
        before.assert_preserved(&h);
    }

    assert!(h.inner.step_until(|h| {
        matches!(h.state().listing.view(), RecordingListing::Ready { .. })
            && h.state().window.shelf.active_request().is_none()
            && h.query_by_label(REFRESHING_LABEL).is_none()
    }));
    assert!(h.state().window.shelf.has_loaded_tracks());
    before.assert_preserved(&h);
}

#[test]
fn stale_listing_response_from_before_invalidation_is_ignored() {
    let mut harness = history_harness_with_recording("auto:first.gtd", &[]);
    harness.load_recordings_before_first_frame();
    let db_path = harness
        .worker
        .path()
        .expect("worker database path")
        .to_owned();
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.inner.run_steps(2);
    h.inner.get_by_label_contains("first.gtd");

    h.state_mut().listing.invalidate();
    h.inner.step();
    let stale_response = recordings::next_response(&h.state().worker);
    let Response::Listed {
        request: stale_request,
        entries: stale_entries,
    } = stale_response
    else {
        panic!("expected a Listed response");
    };
    let stale_entries = stale_entries.expect("first listing");

    {
        let mut db = Recordings::open_or_create(&db_path).expect("open db");
        recordings::insert_recording_as_one_whole_file_track(
            &mut db,
            "auto:second.gtd",
            &recordings::bytes_starting_at(2_000_000, 2),
        );
    }

    h.state_mut().listing.invalidate();
    h.state_mut()
        .accept_listing_response(stale_request, Ok(HistoryEntries::new(Vec::new())));
    assert!(matches!(
        h.state().listing.view(),
        RecordingListing::Refreshing { entries, .. } if entries.len() == 1
    ));

    {
        let _access = HistoryAccess::lock();
        h.inner.step();
        let fresh_request = h
            .state()
            .listing
            .active_request()
            .expect("refresh request sent");
        assert_ne!(fresh_request, stale_request);
        assert_ne!(fresh_request.generation(), stale_request.generation());

        h.state_mut()
            .accept_listing_response(stale_request, Ok(stale_entries));
        assert!(matches!(
            h.state().listing.view(),
            RecordingListing::Refreshing { entries, .. } if entries.len() == 1
        ));
        assert_eq!(h.state().listing.active_request(), Some(fresh_request));
    }

    let Response::Listed { request, entries } = recordings::next_response(&h.state().worker) else {
        panic!("expected the fresh Listed response");
    };
    h.state_mut().accept_listing_response(request, entries);
    h.inner.run_steps(2);
    assert!(matches!(
        h.state().listing.view(),
        RecordingListing::Ready { entries, .. } if entries.len() == 2
    ));
    h.inner.get_by_label_contains("first.gtd");
    h.inner.get_by_label_contains("second.gtd");
}

#[rstest::rstest]
#[case::initial(false)]
#[case::refresh(true)]
fn listing_failure_shows_error_with_retry_without_retrying_automatically(
    #[case] had_cached_entries: bool,
) {
    let mut harness = history_harness_with_recording("auto:ride.gtd", &[]);
    if had_cached_entries {
        harness.load_recordings_before_first_frame();
    }
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    if had_cached_entries {
        h.inner.run_steps(2);
        h.inner.get_by_label_contains("ride.gtd");
        h.state_mut().listing.invalidate();
    }

    h.inner.step();
    let Response::Listed { request, .. } = recordings::next_response(&h.state().worker) else {
        panic!("expected a Listed response");
    };
    h.state_mut()
        .accept_listing_response(request, Err(DbError::Busy));
    h.inner.run_steps(4);

    assert!(h.state().listing.active_request().is_none());
    assert!(h.state().worker.poll().is_empty());
    let expected_prefix = if had_cached_entries {
        h.inner.get_by_label_contains("ride.gtd");
        h.inner.get_by_label(STORAGE_SETTINGS_LABEL);
        h.inner.get_by_label("1 recording");
        h.inner
            .get_by_label_contains(&format!("1 recording {MIDDLE_DOT} "));
        "Failed to refresh history"
    } else {
        assert!(h.inner.query_by_label(LOADING_HISTORY_LABEL).is_none());
        "Failed to load history"
    };
    h.inner.get_by_label_contains(expected_prefix);
    h.inner.get_by_label(RETRY_LABEL).click();
    h.inner.step();
    assert!(h.state().listing.active_request().is_some());

    let Response::Listed { request, entries } = recordings::next_response(&h.state().worker) else {
        panic!("expected the retried Listed response");
    };
    h.state_mut().accept_listing_response(request, entries);
    h.inner.run_steps(2);

    assert!(matches!(
        h.state().listing.view(),
        RecordingListing::Ready { entries, .. } if entries.len() == 1
    ));
    h.inner.get_by_label_contains("ride.gtd");
    assert!(h.inner.query_by_label_contains(expected_prefix).is_none());
    assert!(h.inner.query_by_label(RETRY_LABEL).is_none());
}

#[test]
fn stale_shelf_track_table_replies_from_earlier_opens_and_generations_are_ignored() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Recordings::open_or_create(&dir.path().join("history.h5")).expect("open db");
    let bytes = recordings::bytes_starting_at(1_700_000_000, 209);
    let first_ref =
        recordings::insert_recording_as_one_whole_file_track(&mut db, "auto:first.gtd", &bytes);
    db.set_tracks(
        &first_ref,
        &one_live_a_tombstone_and_two_shelved_tracks(),
        recordings::segmentation(),
    )
    .expect("seed first shelved tracks");
    let second_ref =
        recordings::insert_recording_as_one_whole_file_track(&mut db, "auto:second.gtd", &bytes);
    db.set_tracks(
        &second_ref,
        &one_live_track_and_shelved_tracks(1),
        recordings::segmentation(),
    )
    .expect("seed second shelved tracks");

    let worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(db),
        egui::Context::default(),
        PendingWrites::default(),
    );
    let mut window = HistoryWindow::new();
    window.open = true;
    let mut harness = HistoryHarness {
        window,
        listing: HistoryListCache::default(),
        loaded_metas: Vec::new(),
        row_opens: HistoryRowOpens::default(),
        now: Instant::now(),
        worker,
        storage: StorageSettings {
            auto_prune_max_bytes: 0,
            ..StorageSettings::default()
        },
        databases_opening: false,
        write_access: WriteAccess::Owner,
        keyboard_access: KeyboardAccess::Permit,
        opened_log: None,
        opened_recordings: Vec::new(),
        _dir: dir,
    };
    harness.load_recordings_before_first_frame();
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);

    h.state_mut().window.open_shelf(first_ref.clone());
    h.inner.step();
    let Response::StoredTrackTableLoaded {
        request: first_open_req,
        db_ref: first_open_ref,
        tracks: first_open_tracks,
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected the first shelf read");
    };
    let first_snapshot = first_open_tracks.expect("first shelf tracks");

    h.state_mut().window.shelf.close();
    h.state_mut().window.open_shelf(first_ref.clone());
    h.inner.step();
    let reopen_req = h
        .state()
        .window
        .shelf
        .active_request()
        .expect("reopened shelf request");
    assert_ne!(reopen_req.generation(), first_open_req.generation());

    h.state_mut().window.set_shelf_track_table(
        first_open_req,
        &first_open_ref,
        Ok(first_snapshot.clone()),
    );
    assert!(!h.state().window.shelf.has_loaded_tracks());
    assert_eq!(h.state().window.shelf.active_request(), Some(reopen_req));
    let Response::StoredTrackTableLoaded {
        request: reopen_reply_req,
        tracks: reopen_tracks,
        ..
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected the reopened shelf read");
    };
    assert_eq!(reopen_reply_req, reopen_req);
    let _ = reopen_tracks.expect("reopened shelf tracks");

    h.state_mut().window.open_shelf(second_ref.clone());
    h.inner.step();
    let second_req = h
        .state()
        .window
        .shelf
        .active_request()
        .expect("second shelf request");
    h.state_mut()
        .window
        .set_shelf_track_table(first_open_req, &first_open_ref, Ok(first_snapshot));
    assert!(!h.state().window.shelf.has_loaded_tracks());

    let Response::StoredTrackTableLoaded {
        request,
        db_ref,
        tracks,
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected the second shelf read");
    };
    assert_eq!(request, second_req);
    h.state_mut()
        .window
        .set_shelf_track_table(request, &db_ref, tracks);
    assert!(h.state().window.shelf.has_loaded_tracks());

    h.state_mut().window.invalidate_shelf_track_table();
    h.inner.step();
    let Response::StoredTrackTableLoaded {
        request: stale_refresh_req,
        db_ref: stale_refresh_ref,
        tracks: stale_refresh_tracks,
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected the first refresh shelf read");
    };
    h.state_mut().window.invalidate_shelf_track_table();
    h.inner.step();
    let current_refresh_req = h
        .state()
        .window
        .shelf
        .active_request()
        .expect("latest refresh request");
    assert_ne!(
        current_refresh_req.generation(),
        stale_refresh_req.generation()
    );
    h.state_mut().window.set_shelf_track_table(
        stale_refresh_req,
        &stale_refresh_ref,
        stale_refresh_tracks,
    );
    assert_eq!(
        h.state().window.shelf.active_request(),
        Some(current_refresh_req)
    );

    let Response::StoredTrackTableLoaded {
        request,
        db_ref,
        tracks,
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected the latest refresh shelf read");
    };
    assert_eq!(request, current_refresh_req);
    h.state_mut()
        .window
        .set_shelf_track_table(request, &db_ref, tracks);
    assert!(h.state().window.shelf.active_request().is_none());
}

#[rstest::rstest]
#[case::initial(false)]
#[case::refresh(true)]
fn shelf_read_failure_stays_open_with_retry_without_retrying_automatically(
    #[case] had_cached_tracks: bool,
) {
    let mut harness =
        history_harness_with_stored_tracks(&one_live_a_tombstone_and_two_shelved_tracks());
    harness.load_recordings_before_first_frame();
    let db_ref = harness
        .entries()
        .and_then(<[_]>::first)
        .expect("seeded recording")
        .db_ref
        .clone();
    harness.window.open_shelf(db_ref);

    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);

    if had_cached_tracks {
        h.inner.step();
        let Response::StoredTrackTableLoaded {
            request,
            db_ref,
            tracks,
        } = recordings::next_response(&h.state().worker)
        else {
            panic!("expected the initial shelf read");
        };
        h.state_mut()
            .window
            .set_shelf_track_table(request, &db_ref, tracks);
        h.inner.run_steps(2);
        h.inner.get_by_label("#3");
        h.inner.get_by_label("#4");
        h.state_mut().window.invalidate_shelf_track_table();
    }

    h.inner.step();
    if had_cached_tracks {
        h.inner.get_by_label("#3");
        h.inner.get_by_label(REFRESHING_LABEL);
    }
    let Response::StoredTrackTableLoaded {
        request, db_ref, ..
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected the shelf read");
    };
    h.state_mut()
        .window
        .set_shelf_track_table(request, &db_ref, Err(DbError::Busy));
    h.inner.run_steps(4);

    assert!(h.state().window.shelf.is_open());
    assert!(h.state().window.shelf.active_request().is_none());
    assert!(h.state().worker.poll().is_empty());
    let expected_prefix = if had_cached_tracks {
        h.inner.get_by_label("#3");
        h.inner.get_by_label("#4");
        "Failed to refresh shelved tracks"
    } else {
        "Failed to read shelved tracks"
    };
    h.inner.get_by_label_contains(expected_prefix);
    h.inner.get_by_label(RETRY_LABEL).click();
    h.inner.step();
    assert!(h.state().window.shelf.active_request().is_some());

    let Response::StoredTrackTableLoaded {
        request,
        db_ref,
        tracks,
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected the retried shelf read");
    };
    h.state_mut()
        .window
        .set_shelf_track_table(request, &db_ref, tracks);
    h.inner.run_steps(2);

    assert!(h.state().window.shelf.has_loaded_tracks());
    h.inner.get_by_label("#3");
    h.inner.get_by_label("#4");
    assert!(h.inner.query_by_label_contains(expected_prefix).is_none());
    assert!(h.inner.query_by_label(RETRY_LABEL).is_none());
}

#[derive(Clone, Copy)]
enum ShelfRefreshOutcome {
    AllLive,
    RecordingRemoved,
    ShelvedRemain,
}

#[rstest::rstest]
#[case::shelved_remain(ShelfRefreshOutcome::ShelvedRemain, true)]
#[case::all_live(ShelfRefreshOutcome::AllLive, false)]
#[case::recording_removed(ShelfRefreshOutcome::RecordingRemoved, false)]
fn expanded_shelf_reconciles_with_refreshed_listing(
    #[case] outcome: ShelfRefreshOutcome,
    #[case] expected_open: bool,
) {
    let entry =
        listing::entry_with_shelved_tracks("auto:ride.gtd", TotalTracks(3), ShelvedTracks(2));
    let recording = entry.db_ref.clone();
    let mut harness = history_harness(vec![entry]);
    harness.window.shelf.set_loaded_for_test(
        recording.clone(),
        recordings::synthetic_track_table_summary(
            &recording,
            &one_live_a_tombstone_and_two_shelved_tracks(),
            None,
        ),
    );
    harness.listing.invalidate();
    harness.listing.request_if_needed(&harness.worker);
    let request = harness
        .listing
        .active_request()
        .expect("refresh request sent");

    let refreshed_entries = match outcome {
        ShelfRefreshOutcome::ShelvedRemain => vec![listing::entry_with_shelved_tracks(
            "auto:ride.gtd",
            TotalTracks(3),
            ShelvedTracks(1),
        )],
        ShelfRefreshOutcome::AllLive => vec![listing::entry_with_shelved_tracks(
            "auto:ride.gtd",
            TotalTracks(3),
            ShelvedTracks(0),
        )],
        ShelfRefreshOutcome::RecordingRemoved => Vec::new(),
    };
    harness.accept_listing_response(request, Ok(HistoryEntries::new(refreshed_entries)));

    assert_eq!(harness.window.shelf.is_open(), expected_open);
}

#[test]
fn row_open_states_present_accessible_controls_and_hover_details() {
    let entries: Vec<RecordingEntry> = [
        "auto:available.gtd",
        "auto:opening.gtd",
        "auto:awaiting.gtd",
        "auto:loaded.gtd",
        "auto:failed.gtd",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, identity)| {
        let mut entry = listing::entry_with_identity(identity);
        entry.meta.nav_point_count = (index as u64) + 1;
        entry
    })
    .collect();
    let available_ref = entries[0].db_ref.clone();
    let opening_ref = entries[1].db_ref.clone();
    let awaiting_ref = entries[2].db_ref.clone();
    let loaded_meta = entries[3].meta;
    let failed_ref = entries[4].db_ref.clone();
    let failure_message = "disk read failed";

    let mut harness = history_harness(entries);
    harness
        .row_opens
        .set_state_for_test(opening_ref.clone(), RowOpenTestState::Opening);
    harness
        .row_opens
        .set_state_for_test(awaiting_ref, RowOpenTestState::AwaitingChoice);
    harness.loaded_metas.push(loaded_meta);
    harness.row_opens.set_state_for_test(
        failed_ref.clone(),
        RowOpenTestState::Failed(failure_message.to_owned()),
    );

    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    h.inner.run_steps(4);

    let open_button = h
        .inner
        .get_by_role_and_label(Role::Button, OPEN_RECORDING_LABEL);
    assert!(!open_button.accesskit_node().is_disabled());

    let opening = h
        .inner
        .get_by_role_and_label(Role::ProgressIndicator, OPENING_RECORDING_LABEL);
    let opening_center = opening.rect().center();
    h.inner.hover_at_and_settle(opening_center, 4);
    h.inner
        .get_by_role_and_label(Role::Label, OPENING_RECORDING_HOVER);

    let awaiting = h
        .inner
        .get_by_role_and_label(Role::Button, AWAITING_CHOICE_LABEL);
    assert!(awaiting.accesskit_node().is_disabled());
    let awaiting_center = awaiting.rect().center();
    h.inner.hover_at_and_settle(awaiting_center, 4);
    h.inner.get_by_label(AWAITING_CHOICE_HOVER);

    let loaded = h.inner.get_by_role_and_label(Role::Button, LOADED_LABEL);
    assert!(loaded.accesskit_node().is_disabled());
    let loaded_center = loaded.rect().center();
    h.inner.hover_at_and_settle(loaded_center, 4);
    h.inner.get_by_label(ALREADY_LOADED_HOVER);

    let failed_label = format!("{OPEN_FAILED_ACCESSIBLE_PREFIX}: {failure_message}");
    let failed_indicator = h
        .inner
        .get_by_role_and_label(Role::Label, failed_label.as_str());
    let failed_center = failed_indicator.rect().center();
    h.inner.hover_at_and_settle(failed_center, 4);
    h.inner.get_by_label(failure_message);

    let retry = h.inner.get_by_role_and_label(Role::Button, RETRY_LABEL);
    assert!(!retry.accesskit_node().is_disabled());
    let retry_center = retry.rect().center();
    h.inner.hover_at_and_settle(retry_center, 4);
    h.inner
        .get_by_label(table::retry_open_hover(failure_message).as_str());

    let failed_row_center = h.inner.get_by_label("failed.gtd").rect().center();
    h.inner.hover_at_and_settle(failed_row_center, 4);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    h.inner
        .get_by_label(format!("{ICON_WARNING} {failed_label}").as_str());
    h.inner.get_by_label(DOUBLE_CLICK_TO_RETRY_OPEN_HOVER);

    let opening_before = h.state().row_opens.active_request_for(&opening_ref);
    h.inner.click_at(opening_center);
    h.inner.step();
    assert_eq!(
        h.state().row_opens.active_request_for(&opening_ref),
        opening_before,
        "clicking an in-flight opening indicator must not start another open"
    );

    h.inner
        .get_by_role_and_label(Role::Button, RETRY_LABEL)
        .click();
    h.inner.step();
    assert!(
        h.state()
            .row_opens
            .active_request_for(&failed_ref)
            .is_some()
    );

    h.inner
        .get_by_role_and_label(Role::Button, OPEN_RECORDING_LABEL)
        .click();
    h.inner.step();
    assert!(
        h.state()
            .row_opens
            .active_request_for(&available_ref)
            .is_some()
    );
}

#[test]
fn column_widths_and_action_slot_stay_aligned_across_all_open_states() {
    let entries: Vec<RecordingEntry> = [
        "auto:row_0.gtd",
        "auto:row_1.gtd",
        "auto:row_2.gtd",
        "auto:row_3.gtd",
        "auto:row_4.gtd",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, identity)| {
        let mut entry = listing::entry_with_identity(identity);
        entry.meta.nav_point_count = (index as u64) + 1;
        entry
    })
    .collect();
    let refs: Vec<DatabaseRef> = entries.iter().map(|entry| entry.db_ref.clone()).collect();
    let loaded_meta = entries[3].meta;

    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 500.0))
        .ui_state(show_history, history_harness(entries));
    for _ in 0..6 {
        h.run();
    }

    let settled = SettledListing::read(&h);
    let actions_lefts_before: Vec<f32> = h
        .inner
        .get_all_by_label(RECORDING_ACTIONS_LABEL)
        .map(|button| button.rect().left())
        .collect();
    assert_eq!(actions_lefts_before.len(), 5);

    {
        let state = h.state_mut();
        state
            .row_opens
            .set_state_for_test(refs[1].clone(), RowOpenTestState::Opening);
        state
            .row_opens
            .set_state_for_test(refs[2].clone(), RowOpenTestState::AwaitingChoice);
        state.loaded_metas.push(loaded_meta);
        state.row_opens.set_state_for_test(
            refs[4].clone(),
            RowOpenTestState::Failed("failed to read recording".to_owned()),
        );
    }
    h.inner.run_steps(4);

    settled.assert_the_listing_stands_where_it_settled(&h, "across all five row states");
    let actions_lefts_after: Vec<f32> = h
        .inner
        .get_all_by_label(RECORDING_ACTIONS_LABEL)
        .map(|button| button.rect().left())
        .collect();
    assert_eq!(actions_lefts_after.len(), 5);
    for (row, (before, after)) in actions_lefts_before
        .iter()
        .zip(actions_lefts_after.iter())
        .enumerate()
    {
        assert!(
            (after - before).abs() < 1.0,
            "row {row} Recording actions moved from {before:.1}px to {after:.1}px",
        );
    }
}

#[derive(Clone, Copy)]
enum RecordingMenuTrigger {
    ContextMenu,
    OverflowMenu,
}

impl RecordingMenuTrigger {
    fn open(self, h: &mut TestHarness<HistoryHarness>, identity_label: &str) {
        match self {
            Self::OverflowMenu => h
                .inner
                .get_by_label(RECORDING_ACTIONS_LABEL)
                .click_accesskit(),
            Self::ContextMenu => h
                .inner
                .get_by_label_contains(identity_label)
                .click_secondary(),
        }
        h.inner.run_steps(2);
    }
}

#[rstest::rstest]
#[case::wide_writable_with_logs(1100.0, WriteAccess::Owner, 2)]
#[case::narrow_writable_with_logs(500.0, WriteAccess::Owner, 2)]
#[case::wide_writable_without_logs(1100.0, WriteAccess::Owner, 0)]
#[case::narrow_read_only_with_logs(500.0, WriteAccess::ReadOnly, 1)]
#[case::wide_read_only_without_logs(1100.0, WriteAccess::ReadOnly, 0)]
fn overflow_and_context_menus_expose_identical_secondary_actions(
    #[case] viewport_width: f32,
    #[case] write_access: WriteAccess,
    #[case] attached_logs: usize,
) {
    let mut entry = listing::entry_with_identity("auto:ride.gtd");
    if attached_logs > 0 {
        entry = listing::with_stored_logs(entry, attached_logs);
    }
    let mut harness = history_harness(vec![entry]);
    harness.write_access = write_access;
    let mut h = TestHarness::builder()
        .size(egui::vec2(viewport_width, 500.0))
        .ui_state(show_history, harness);
    h.inner.run_steps(8);

    assert!(h.inner.query_by_label("Delete").is_none());
    h.inner.get_by_label(OPEN_RECORDING_LABEL);
    h.inner.get_by_label(RECORDING_ACTIONS_LABEL);

    let rename_label = format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}");
    let delete_label = format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}");
    let logs_label = format!("{ICON_PAPERCLIP} {ATTACHED_LOGS_LABEL} ({attached_logs})");

    for trigger in [
        RecordingMenuTrigger::OverflowMenu,
        RecordingMenuTrigger::ContextMenu,
    ] {
        trigger.open(&mut h, "ride.gtd");

        let rename = h.inner.get_by_label(rename_label.as_str());
        let delete = h.inner.get_by_label(delete_label.as_str());
        let rename_top = rename.rect().top();
        let delete_top = delete.rect().top();
        assert_eq!(
            rename.accesskit_node().is_disabled(),
            !write_access.allows_writing()
        );
        assert_eq!(
            delete.accesskit_node().is_disabled(),
            !write_access.allows_writing()
        );
        assert!(rename_top < delete_top);

        if attached_logs > 0 {
            let logs = h.inner.get_by_label(logs_label.as_str());
            assert!(!logs.accesskit_node().is_disabled());
            assert!(rename_top < logs.rect().top());
            assert!(logs.rect().top() < delete_top);
        } else {
            assert!(
                h.inner
                    .query_by_label_contains(ATTACHED_LOGS_LABEL)
                    .is_none()
            );
        }

        if !write_access.allows_writing() {
            let rename_center = rename.rect().center();
            h.inner.hover_at_and_settle(rename_center, 3);
            h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
            h.inner
                .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);
        }

        h.inner.key_press(egui::Key::Escape);
        h.inner.run_steps(2);
    }
}

#[rstest::rstest]
#[case::overflow_menu(RecordingMenuTrigger::OverflowMenu)]
#[case::context_menu(RecordingMenuTrigger::ContextMenu)]
fn recording_delete_requires_confirmation_and_dispatches_once(
    #[case] trigger: RecordingMenuTrigger,
) {
    let mut harness = history_harness_with_recording("auto:ride.gtd", &["navsyncd.log"]);
    harness.load_recordings_before_first_frame();
    let expected_start = format!(
        "{} UTC",
        table::started_at_text(harness.entries().unwrap()[0].meta.time_range)
    );
    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 500.0))
        .ui_state(pump_history, harness);
    h.inner.run_steps(6);

    let delete_label = format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}");
    trigger.open(&mut h, "ride.gtd");
    h.inner
        .get_by_label(delete_label.as_str())
        .click_accesskit();
    h.inner.run_steps(4);

    assert!(h.state().window.has_open_dialog());
    let dialog = h
        .inner
        .get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE);
    dialog.get_by_label("ride.gtd");
    dialog.get_by_label(expected_start.as_str());
    dialog.get_by_label_contains("its 1 attached log");
    assert_eq!(h.state().entries().map(<[RecordingEntry]>::len), Some(1));

    h.inner.get_by_label("Cancel").click();
    h.inner.run_steps(4);
    assert!(!h.state().window.has_open_dialog());
    assert_eq!(h.state().entries().map(<[RecordingEntry]>::len), Some(1));

    trigger.open(&mut h, "ride.gtd");
    h.inner
        .get_by_label(delete_label.as_str())
        .click_accesskit();
    h.inner.run_steps(4);
    h.inner.get_by_label(DELETE_RECORDING_CONFIRM_LABEL).click();
    assert!(h.inner.step_until(|h| {
        h.state()
            .entries()
            .is_some_and(|entries| entries.is_empty())
    }));
    assert!(!h.state().window.has_open_dialog());
}

#[test]
fn filtering_sorting_and_refreshing_cannot_retarget_open_delete_confirmation() {
    let (mut harness, refs) = history_harness_with_recordings(&[
        ("auto:alpha.gtd", 1_748_000_000),
        ("auto:beta.gtd", 1_748_005_000),
    ]);
    harness.load_recordings_before_first_frame();
    let [alpha_ref, beta_ref]: [DatabaseRef; 2] = refs.try_into().expect("two stored recordings");
    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 500.0))
        .ui_state(pump_history, harness);
    h.inner.run_steps(6);

    h.inner.get_by_label_contains("alpha.gtd").click_secondary();
    h.inner.run_steps(2);
    h.inner
        .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str())
        .click_accesskit();
    h.inner.run_steps(4);
    assert!(h.state().window.has_open_dialog());

    // Reorder the rows, filter alpha out of the visible listing, and refresh.
    h.state_mut().window.sort = HistorySort {
        column: SortColumn::Recording,
        direction: SortDirection::Descending,
    };
    h.state_mut().window.filters.set_search("beta");
    h.state_mut().listing.invalidate();
    assert!(
        h.inner
            .step_until(|h| matches!(h.state().listing.view(), RecordingListing::Ready { .. }))
    );
    h.inner.run_steps(4);

    h.inner.get_by_label(DELETE_RECORDING_CONFIRM_LABEL).click();
    assert!(h.inner.step_until(|h| {
        h.state()
            .entries()
            .is_some_and(|entries| entries.len() == 1 && entries[0].db_ref == beta_ref)
    }));
    assert!(
        h.state()
            .entries()
            .unwrap()
            .iter()
            .all(|entry| entry.db_ref != alpha_ref)
    );
}

#[rstest::rstest]
#[case::deleted_elsewhere(false)]
#[case::renamed_while_open(true)]
fn stale_delete_confirmation_resolves_explicitly_without_deleting(#[case] rename: bool) {
    let (mut harness, refs) = history_harness_with_recordings(&[
        ("auto:alpha.gtd", 1_748_000_000),
        ("auto:beta.gtd", 1_748_005_000),
    ]);
    harness.load_recordings_before_first_frame();
    let [alpha_ref, beta_ref]: [DatabaseRef; 2] = refs.try_into().expect("two stored recordings");
    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 500.0))
        .ui_state(pump_history, harness);
    h.inner.run_steps(6);

    h.inner.get_by_label_contains("alpha.gtd").click_secondary();
    h.inner.run_steps(2);
    h.inner
        .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str())
        .click_accesskit();
    h.inner.run_steps(4);

    if rename {
        h.state()
            .worker
            .rename_identity(alpha_ref.identity.clone(), "renamed_alpha".to_owned());
    } else {
        h.state()
            .worker
            .delete_recordings(vec![alpha_ref.clone()], DeleteReason::Manual);
    }
    assert!(h.inner.step_until(|h| {
        h.state().entries().is_some_and(|entries| {
            entries.iter().all(|entry| entry.db_ref != alpha_ref)
                && entries.iter().any(|entry| entry.db_ref == beta_ref)
        })
    }));
    h.inner.run_steps(4);

    assert!(h.state().window.has_open_dialog());
    assert!(
        h.inner
            .get_by_label(DELETE_RECORDING_CONFIRM_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    if rename {
        h.inner
            .get_by_label_contains("This recording changed in history");
    } else {
        h.inner
            .get_by_label_contains("This recording is no longer in history");
    }

    h.inner.get_by_label("Close").click();
    h.inner.run_steps(2);
    assert!(!h.state().window.has_open_dialog());
    let expected_remaining = if rename { 2 } else { 1 };
    assert_eq!(
        h.state().entries().map(<[RecordingEntry]>::len),
        Some(expected_remaining)
    );
}

#[test]
fn snapshot_delete_recording_confirmation() {
    let mut entry = listing::with_stored_logs(listing::entry_with_identity("auto:ride.gtd"), 2);
    entry.meta.time_range =
        NavPointTimeRange::covering(&[1_715_351_520_000_000, 1_715_355_120_000_000]);
    let target = DeleteRecordingTarget::from_entry(&entry);
    let mut harness = history_harness(vec![entry]);
    harness.worker.hide_path();
    harness
        .window
        .delete_recording_prompt
        .open(target, WriteAccess::Owner);
    let mut h = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(show_history, harness);
    for _ in 0..4 {
        h.run();
    }
    h.snapshot("delete_recording_confirmation");
}

#[test]
fn child_modals_enforce_mutual_exclusion_across_toolbar_table_shelf_and_open_paths() {
    let make_entries = || {
        let alpha =
            listing::entry_with_shelved_tracks("auto:alpha.gtd", TotalTracks(3), ShelvedTracks(1));
        let mut beta =
            listing::entry_with_shelved_tracks("auto:beta.gtd", TotalTracks(3), ShelvedTracks(1));
        beta.db_ref.group_name = "rec1".to_owned();
        vec![alpha, beta]
    };
    let entries = make_entries();
    let beta_ref = entries[1].db_ref.clone();
    let alpha_target = DeleteRecordingTarget::from_entry(&entries[0]);
    let beta_target = DeleteRecordingTarget::from_entry(&entries[1]);

    let mut harness = history_harness(make_entries());
    harness.window.shelf.open(beta_ref.clone());
    let beta_summary = recordings::synthetic_track_table_summary(
        &beta_ref,
        &[
            TrackRange {
                start: 0,
                end: 10,
                state: TrackState::Live,
            },
            TrackRange {
                start: 10,
                end: 20,
                state: TrackState::Shelved,
            },
        ],
        None,
    );
    let mut h = TestHarness::builder()
        .size(egui::vec2(1024.0, 640.0))
        .ui_state(show_history, harness);
    h.inner.run_steps(4);
    let read_req = h
        .state()
        .window
        .shelf
        .active_request()
        .expect("shelf read requested");
    h.state_mut()
        .window
        .set_shelf_track_table(read_req, &beta_ref, Ok(beta_summary));
    h.inner.run_steps(4);

    h.state_mut()
        .window
        .open_delete_recording_prompt(alpha_target, WriteAccess::Owner);
    h.inner.run_steps(3);
    assert!(h.state().window.delete_recording_prompt.is_up());
    assert!(
        h.inner
            .get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL)
            .accesskit_node()
            .is_disabled()
    );

    h.state_mut()
        .window
        .open_delete_recording_prompt(beta_target, WriteAccess::Owner);
    let ctx = h.inner.ctx.clone();
    h.state_mut()
        .window
        .open_prune_dialog(&ctx, WriteAccess::Owner);
    h.state_mut().window.open_delete_shelved_prompt(
        DeleteShelvedTracksScope::EveryRecording,
        &entries,
        WriteAccess::Owner,
    );
    h.state_mut()
        .window
        .open_rename_dialog(beta_ref, &entries, 1, WriteAccess::Owner);
    h.inner.run_steps(3);

    assert!(h.state().window.delete_recording_prompt.is_up());
    assert!(!h.state().window.prune.is_open());
    assert!(!h.state().window.delete_shelved_prompt.is_up());
    assert!(!h.state().window.rename_identity_dialog.is_up());
    let prompt_window = h
        .inner
        .get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE);
    prompt_window.get_by_label("alpha.gtd");
    assert!(prompt_window.query_by_label("beta.gtd").is_none());

    h.inner
        .get_by_label(STORAGE_SETTINGS_LABEL)
        .click_accesskit();
    h.inner.run_steps(2);
    let prune_btn = h.inner.get_by_label(PRUNE_LABEL);
    assert!(prune_btn.accesskit_node().is_disabled());
    let shelved_btn = h.inner.get_by_label("Delete shelved tracks (2)…");
    assert!(shelved_btn.accesskit_node().is_disabled());

    h.inner
        .get_by_label(STORAGE_SETTINGS_LABEL)
        .click_accesskit();
    h.inner.run_steps(2);

    let history_window = h.inner.get_by_role_and_label(Role::Window, "History");
    let alpha_y = history_window.get_by_label("alpha.gtd").rect().center().y;
    let overflow_btn = history_window
        .query_all(By::new().role(Role::Button).label(RECORDING_ACTIONS_LABEL))
        .find(|node| (node.rect().center().y - alpha_y).abs() < 16.0)
        .expect("overflow menu on alpha row");
    overflow_btn.click_accesskit();
    h.inner.run_steps(2);
    assert!(
        h.inner
            .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
            .accesskit_node()
            .is_disabled()
    );
    assert!(
        h.inner
            .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str())
            .accesskit_node()
            .is_disabled()
    );

    h.inner
        .get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE)
        .get_by_label("Cancel")
        .click();
    h.inner.run_steps(3);
    assert!(!h.state().window.delete_recording_prompt.is_up());

    open_prune_dialog(&mut h);
    assert!(h.state().window.prune.is_open());
}

#[derive(Clone, Copy)]
enum ArmedChildDialog {
    DeleteRecording,
    DeleteShelvedTracks,
    Prune,
    RenameIdentity,
}

#[rstest::rstest]
#[case::delete_recording(ArmedChildDialog::DeleteRecording, DELETE_RECORDING_WINDOW_TITLE)]
#[case::delete_shelved(ArmedChildDialog::DeleteShelvedTracks, DELETE_SHELVED_WINDOW_TITLE)]
#[case::prune(ArmedChildDialog::Prune, PRUNE_WINDOW_TITLE)]
#[case::rename_identity(ArmedChildDialog::RenameIdentity, RENAME_IDENTITY_WINDOW_TITLE)]
fn clicking_history_never_buries_an_armed_confirmation_or_rename_dialog(
    #[case] dialog: ArmedChildDialog,
    #[case] title: &str,
) {
    let make_entries = || {
        vec![listing::entry_with_shelved_tracks(
            "auto:alpha.gtd",
            TotalTracks(3),
            ShelvedTracks(1),
        )]
    };
    let entries = make_entries();
    let db_ref = entries[0].db_ref.clone();
    let delete_target = DeleteRecordingTarget::from_entry(&entries[0]);

    let mut h = TestHarness::builder()
        .size(egui::vec2(1024.0, 640.0))
        .ui_state(show_history, history_harness(make_entries()));
    h.inner.run_steps(4);

    match dialog {
        ArmedChildDialog::DeleteRecording => {
            h.state_mut()
                .window
                .open_delete_recording_prompt(delete_target, WriteAccess::Owner);
        }
        ArmedChildDialog::DeleteShelvedTracks => {
            h.state_mut().window.open_delete_shelved_prompt(
                DeleteShelvedTracksScope::EveryRecording,
                &entries,
                WriteAccess::Owner,
            );
        }
        ArmedChildDialog::Prune => {
            let ctx = h.inner.ctx.clone();
            h.state_mut()
                .window
                .open_prune_dialog(&ctx, WriteAccess::Owner);
        }
        ArmedChildDialog::RenameIdentity => {
            h.state_mut()
                .window
                .open_rename_dialog(db_ref, &entries, 1, WriteAccess::Owner);
        }
    }
    h.inner.run_steps(4);

    let history_rect = h
        .inner
        .window_rect("History")
        .expect("History window shown");
    let dialog_rect = h.inner.window_rect(title).expect("child dialog shown");
    let exposed_history_point = egui::pos2(history_rect.left() + 20.0, history_rect.top() + 12.0);
    assert!(
        !dialog_rect.contains(exposed_history_point),
        "test point on History titlebar must lie outside the centered child dialog"
    );

    h.inner.click_at(exposed_history_point);
    h.inner.run_steps(3);

    let expected_layer = LayerId::new(Order::Foreground, egui::Id::unique(Some(title)));
    assert_eq!(
        h.inner.ctx.layer_id_at(dialog_rect.center()),
        Some(expected_layer),
        "clicking History must not bury {title} behind History"
    );

    h.inner
        .get_by_role_and_label(Role::Window, title)
        .get_by_label("Cancel")
        .click();
    h.inner.run_steps(3);
    assert!(!h.state().window.has_open_dialog());
}

/// How far the shelf tests drag the History window's bottom-right corner down:
/// enough to show the shelf's lines under the recording's row along with the
/// footer.
const SHELF_WINDOW_GROWN_BY: egui::Vec2 = egui::vec2(0.0, 140.0);

/// Nav points a track of [`one_live_track_and_shelved_tracks`] spans, few
/// enough that the whole table fits the gold recording's fixes.
const NAV_POINTS_PER_TRACK: u64 = 5;

/// Shelved tracks of a recording whose shelf is longer than the window it
/// opens in: the closing line starts below the fold.
const SHELVED_TRACKS_PAST_THE_FOLD: usize = 40;

const LISTING_SCROLL_STEP_PX: f32 = 200.0;

/// Wheel steps the scroll to the shelf's closing line takes before it gives
/// up.
const LISTING_SCROLL_STEPS: usize = 30;

/// Frames each wheel step runs for: the smooth scroll comes to rest, and the
/// column widths settle on the rows it left in view.
const LISTING_SETTLE_FRAMES: usize = 8;

/// The figures the listing's recordings take, laid down again and again until
/// the listing is longer than the window shows: a long recording, a two-fix
/// one, and a middling one with logs stored beside it. A column sized on the
/// rows in view alone changes width as the listing scrolls, because every
/// column draws a different width for each of the three.
const LISTED_FIGURES: [ListedFigures; 3] = [
    ListedFigures {
        nav_points: 200,
        stored_logs: 0,
    },
    ListedFigures {
        nav_points: 2,
        stored_logs: 0,
    },
    ListedFigures {
        nav_points: 60,
        stored_logs: 2,
    },
];

/// Recordings [`history_harness_with_a_shelf_over_more_recordings`] stores. The
/// window settles at the height it opens at and scrolls its rows: the listing is
/// longer than that.
const LISTED_RECORDING_COUNT: usize = 12;

/// Shelved tracks the first listed recording holds. The listing scrolls through
/// lines of the shelf alone before the next recording's row comes back into
/// view: the shelf is longer than the window shows at once.
const SHELVED_TRACKS_OVER_A_WINDOW: usize = 25;

/// What a failure calls the column of a row's actions, which has no header of
/// its own.
const ACTION_COLUMN: &str = "action";

/// Size given to each of [`crowded_history_harness`]'s recordings, so the footer
/// states a total.
const CROWDED_RECORDING_BYTES: u64 = 1024;

/// The stats line the footer ends on for [`crowded_history_harness`].
const CROWDED_FOOTER_STATS: &str = "200 recordings · 200.0 KB";

/// Screen the height audit runs against: taller than a handful of recordings
/// need, shorter than [`OVERSIZED_ROW_COUNT`] of them.
const HEIGHT_AUDIT_VIEWPORT: egui::Vec2 = egui::vec2(1000.0, 800.0);

/// How far the drag audits pull the window's bottom edge up.
const DRAGGED_UP_BY_PX: f32 = 200.0;

/// Recordings the height audits call a short listing: fewer than the window
/// shows at once.
const SHORT_LIST_ROWS: usize = 3;
