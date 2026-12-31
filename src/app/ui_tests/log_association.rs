//! The dialog every loaded log raises while a recording is open, and what
//! confirming it does.

use std::fs;
use std::path::Path;

use egui::accesskit::{Role, Toggled};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use egui_phosphor::regular::{ARTICLE as ICON_ARTICLE, WARNING as ICON_WARNING};
use geotrace_sdk::{Angle, BundledLog, NavFileBuilder, NavFix, NavFixTime};
use gt_loaded_files::{FileHistory, LoadedFiles};
use gt_log_view::{
    AttachmentSettingsStatus, FilterEffect, FilterGroupOperator, FilterPattern, LoadedLog,
    LogAttachmentRef, LogContextOrigin, LogSaveReceipt, PositionSourceState, RecordingKey,
};
use gt_logfile::{LogChronology, YearResolution};
use gt_pending_writes::WriteAccess;
use gt_side_panel::NodeKey;
use gt_store::{
    AttachedLog, DatabaseRef, HistoryDatabase as _, LoadedAttachedLog, LogAttachment,
    LogAttachmentEntry, LogAttachmentError, LogAttachmentId, LogAttachmentListingEntry,
    LogAttachments as _, LogContentHash, LogToAttach, ReadOnlyHistoryDatabase as _,
    ReadOnlyLogAttachments as _, ReadOnlyRecordings, Recordings, RecordingsHandle, StoredLogFilter,
    StoredLogFilterCondition, StoredLogFilterEffects, StoredLogFilterOperator,
    StoredLogFilterStack, StoredLogSettings, StoredYearResolution, TrackRange, TrackState,
};
use gt_test_utils::{
    By, HarnessInteraction as _, SyntheticGtdSpec, SyntheticLogSpec, SyntheticLogTimestamps,
    recording_fixtures,
};
use gt_track_builder::SegmentationConfig;
use gt_types::{AssociationWindow, FileIdx, Latitude, Longitude};
use jiff::{SignedDuration, Timestamp};

use crate::app::App;
use crate::app::history_db::HistoryWorker;
use crate::app::loader::{self, AttachedLogRequester, AttachedLogRestore};
use crate::app::log_viewer::association_dialog::LogAssociationRequest;
use crate::app::log_viewer::{self, association_dialog, filters};
use crate::app::modals::{DELETE_PERMANENTLY_BUTTON_LABEL, SHELVE_BUTTON_LABEL};
use crate::app::settings_ui;
use crate::app::test_util;
use crate::app::test_util::harness::TestDroppedFile;
use crate::app::ui_tests;
use crate::settings::InitialPositionSourcePolicy;

/// An app whose history worker owns a database of its own, so a log can be
/// stored with a recording and read back.
fn app_over_a_history_database(db_path: &std::path::Path) -> Harness<'static, App> {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    harness.step();
    harness.state_mut().history = HistoryWorker::spawn(
        RecordingsHandle::Owner(ui_tests::open_temporary_history_database(db_path)),
        egui::Context::default(),
        gt_pending_writes::PendingWrites::default(),
    );
    harness.state_mut().sync_db_path();
    harness
}

fn drop_the_log(harness: &mut Harness<App>) {
    drop_a_log(harness, FIXTURE_LOG_SEED);
}

fn drop_a_log(harness: &mut Harness<App>, seed: u64) {
    ui_tests::drop_log_and_wait_for_load(harness, &fixture_log_text(seed), FIXTURE_LOG_NAME);
    harness.run_steps(3);
}

fn fixture_log_text(seed: u64) -> String {
    gt_test_utils::synthetic_journald_log(SyntheticLogSpec {
        approx_bytes: 8 * 1024,
        seed,
        timestamps: SyntheticLogTimestamps::Iso8601Space,
    })
}

fn dialog_is_open(harness: &Harness<App>) -> bool {
    harness.state().association_dialog.is_some()
}

fn confirm(harness: &mut Harness<App>) {
    let label = if harness
        .query_by_label(association_dialog::SAVE_CONFIRM_LABEL)
        .is_some()
    {
        association_dialog::SAVE_CONFIRM_LABEL
    } else {
        association_dialog::CONFIRM_LABEL
    };
    harness.get_by_label(label).click();
    harness.run_steps(3);
}

fn cancel(harness: &mut Harness<App>) {
    let label = if harness.query_by_label("Later").is_some() {
        "Later"
    } else {
        "Cancel"
    };
    harness.get_by_label(label).click();
    harness.run_steps(3);
}

fn shown_log_target(harness: &Harness<App>) -> Option<gt_loaded_files::LoadedFileId> {
    harness
        .state()
        .first_log()
        .and_then(gt_log_view::LoadedLog::associated_recording)
}

/// Every attachment the recording carries, as the database holds it.
fn stored_attachments(
    db_path: &std::path::Path,
    db_ref: &gt_store::DatabaseRef,
) -> Vec<LogAttachmentEntry> {
    Recordings::open_or_create(db_path)
        .ok()
        .and_then(|db| db.log_attachments(db_ref).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            entry
                .into_attachment(db_ref)
                .expect("readable test attachment")
        })
        .collect()
}

/// An app over a database of its own, holding the fixture recording and
/// the fixture log with its association dialog open. Returns the recording
/// the database stored.
fn harness_over_a_recording_and_its_log(
    db_path: &std::path::Path,
) -> (Harness<'static, App>, gt_store::DatabaseRef) {
    let mut harness = app_over_a_history_database(db_path);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );
    let db_ref = stored_recording(&harness);
    drop_the_log(&mut harness);
    (harness, db_ref)
}

fn open_save_dialog(harness: &mut Harness<App>) {
    if harness
        .query_by_label(association_dialog::SAVE_CONFIRM_LABEL)
        .is_some()
    {
        return;
    }
    if dialog_is_open(harness) {
        cancel(harness);
    }
    harness.get_by_label(log_viewer::ATTACH_LABEL).click();
    harness.run_steps(3);
    harness.get_by_label(association_dialog::SAVE_TITLE);
}

fn attach_the_log(
    harness: &mut Harness<App>,
    db_path: &std::path::Path,
    db_ref: &gt_store::DatabaseRef,
) {
    open_save_dialog(harness);
    confirm(harness);
    assert!(
        harness.step_until(|_| !stored_attachments(db_path, db_ref).is_empty()),
        "the worker stored the log with the recording"
    );
    assert!(
        harness.step_until(|harness| harness
            .state()
            .first_log()
            .is_some_and(|log| log.attachment().is_some())),
        "the viewer noted the attachment the worker stored"
    );
}

/// The recording the app stored when the fixture recording was dropped.
fn stored_recording(harness: &Harness<App>) -> gt_store::DatabaseRef {
    let state = harness.state();
    let shared = state.shared.borrow();
    let entry = shared
        .loaded_files
        .view()
        .get(0)
        .expect("the recording is loaded");
    entry
        .history()
        .db_ref()
        .cloned()
        .expect("the dropped recording was stored in history")
}

/// The one recording the log overlaps is preselected, and confirming takes
/// the log's positions from it.
#[test]
fn confirming_the_dialog_associates_the_log_with_the_preselected_recording() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("geotrace.h5");
    let (mut harness, recording) = harness_over_a_recording_and_its_log(&path);

    assert!(dialog_is_open(&harness), "a loaded log raises the dialog");
    harness.get_by_label(association_dialog::TITLE);
    assert_eq!(
        shown_log_target(&harness),
        None,
        "the log takes no position until the choice is made"
    );

    confirm(&mut harness);
    assert!(
        harness
            .get_by_label("Log table")
            .accesskit_node()
            .is_focused()
    );

    assert!(!dialog_is_open(&harness));
    assert!(
        harness
            .state()
            .first_log()
            .is_some_and(|log| log.associated_entry_count() > 0),
        "the preselected recording is what the log associates against"
    );
    assert!(stored_attachments(&path, &recording).is_empty());
}

#[test]
fn cancelling_save_preserves_pending_initial_source_selection() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("geotrace.h5");
    let (mut harness, recording) = harness_over_a_recording_and_its_log(&path);
    let id = harness.state().logs.first_id().unwrap();
    let before = harness
        .state()
        .logs
        .get_by_id(id)
        .unwrap()
        .position_source_state();
    assert_eq!(before, PositionSourceState::PendingInitialSelection);
    harness
        .state_mut()
        .log_viewer_requests
        .open_association_dialog = Some(LogAssociationRequest::Save(id));
    harness.state_mut().apply_log_viewer_requests();
    harness.run_steps(3);
    harness.get_by_label(association_dialog::SAVE_TITLE);
    cancel(&mut harness);
    assert_eq!(
        harness
            .state()
            .logs
            .get_by_id(id)
            .unwrap()
            .position_source_state(),
        before
    );
    assert!(stored_attachments(&path, &recording).is_empty());
}

/// Several overlapping recordings leave the choice to the user: confirming
/// without making one leaves the log untargeted.
#[test]
fn several_overlapping_recordings_leave_the_dialog_without_a_preselection() {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk_a.gtd", 55.0),
    );
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk_b.gtd", 60.0),
    );
    drop_the_log(&mut harness);
    assert!(dialog_is_open(&harness));

    confirm(&mut harness);

    assert_eq!(shown_log_target(&harness), None);
    assert_eq!(
        harness
            .state()
            .first_log()
            .map(gt_log_view::LoadedLog::associated_entry_count),
        Some(0)
    );
}

#[test]
fn a_log_with_unresolved_years_raises_no_dialog_and_takes_no_position() {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );

    drop_the_log_with_unresolved_years(&mut harness);

    assert!(!dialog_is_open(&harness));
    assert_eq!(shown_log_target(&harness), None);
    assert_eq!(
        harness
            .state()
            .first_log()
            .map(LoadedLog::associated_entry_count),
        Some(0)
    );
}

#[test]
fn a_log_with_unresolved_years_saved_with_a_recording_reopens_unresolved() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut harness = app_over_a_history_database(&db_path);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );
    let db_ref = stored_recording(&harness);
    drop_the_log_with_unresolved_years(&mut harness);
    harness
        .state_mut()
        .log_viewer_requests
        .open_association_dialog = harness
        .state()
        .logs
        .first_id()
        .map(LogAssociationRequest::Save);
    harness.state_mut().apply_log_viewer_requests();
    harness.run_steps(3);
    harness
        .get(By::new().role(Role::Button).label("walk.gtd"))
        .click();
    harness.run_steps(2);
    attach_the_log(&mut harness, &db_path, &db_ref);
    assert_eq!(
        harness.state().first_log().map(|log| (
            log.associated_recording().is_some(),
            log.associated_entry_count()
        )),
        Some((true, 0)),
        "the anchored log takes no position"
    );
    let stored = stored_attachments(&db_path, &db_ref)
        .first()
        .map(|entry| entry.id)
        .expect("the attachment was stored");

    unload_the_log(&mut harness);
    open_the_stored_log(&harness, &db_ref, stored);

    assert!(harness.step_until(|harness| harness.state().logs.len() == 1));
    let log = harness
        .state()
        .first_log()
        .expect("the stored log is loaded");
    assert!(matches!(
        log.parsed().chronology(),
        LogChronology::Unresolved(_)
    ));
    assert_eq!(
        log.parsed().text().as_ref(),
        gt_test_utils::UNRESOLVED_YEARS_LOG
    );
    assert_eq!(log.associated_entry_count(), 0);
    harness.run_steps(3);
    harness.get_by_label("Dates unresolved");
}

#[test]
fn applying_a_year_to_a_log_with_unresolved_years_raises_the_dialog_and_saves_the_year() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut harness = app_over_a_history_database(&db_path);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        recording_alongside_the_unresolved_years_log(),
    );
    let db_ref = stored_recording(&harness);
    drop_the_log_with_unresolved_years(&mut harness);
    assert!(!dialog_is_open(&harness));

    apply_the_year_of_the_last_line(&mut harness, 2026);

    assert!(
        harness
            .state()
            .first_log()
            .is_some_and(|log| log.parsed().chronology().is_resolved())
    );
    assert!(
        dialog_is_open(&harness),
        "a log whose years resolve raises the dialog"
    );
    attach_the_log(&mut harness, &db_path, &db_ref);
    assert!(
        harness
            .state()
            .first_log()
            .is_some_and(|log| log.associated_entry_count() > 0)
    );
    assert!(
        !harness
            .get(
                By::new()
                    .role(Role::SpinButton)
                    .predicate(|node| node.author_id()
                        != Some(log_viewer::unresolved_years::LAST_ENTRY_YEAR_ID))
            )
            .accesskit_node()
            .is_disabled(),
        "the association window is enabled"
    );
    assert_eq!(
        stored_attachments(&db_path, &db_ref)
            .first()
            .map(|entry| entry.attachment.settings.year_resolution),
        Some(StoredYearResolution::PlaceLastEntryInYear { year: 2026 })
    );
}

#[test]
fn a_year_applied_to_a_saved_log_with_unresolved_years_resolves_it_when_it_reopens() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut harness = app_over_a_history_database(&db_path);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        recording_alongside_the_unresolved_years_log(),
    );
    let db_ref = stored_recording(&harness);
    drop_the_log_with_unresolved_years(&mut harness);
    harness
        .state_mut()
        .log_viewer_requests
        .open_association_dialog = harness
        .state()
        .logs
        .first_id()
        .map(LogAssociationRequest::Save);
    harness.state_mut().apply_log_viewer_requests();
    harness.run_steps(3);
    harness
        .get(By::new().role(Role::Button).label("walk.gtd"))
        .click();
    harness.run_steps(2);
    attach_the_log(&mut harness, &db_path, &db_ref);
    apply_the_year_of_the_last_line(&mut harness, 2026);
    assert!(
        harness.step_until(|_| stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| entry.attachment.settings.year_resolution
                == StoredYearResolution::PlaceLastEntryInYear { year: 2026 })),
        "the worker stored the year with the attachment"
    );
    let stored = stored_attachments(&db_path, &db_ref)
        .first()
        .map(|entry| entry.id)
        .expect("the attachment was stored");

    unload_the_log(&mut harness);
    open_the_stored_log(&harness, &db_ref, stored);

    assert!(harness.step_until(|harness| harness.state().logs.len() == 1));
    let log = harness
        .state()
        .first_log()
        .expect("the stored log is loaded");
    assert_eq!(
        log.parsed().year_resolution(),
        YearResolution::PlaceLastEntryInYear(2026)
    );
    assert!(log.parsed().chronology().is_resolved());
    assert!(log.associated_entry_count() > 0);
    harness
        .get(
            By::new()
                .predicate(|node| node.author_id() == Some(log_viewer::inspector::DATE_STATUS_ID)),
        )
        .click();
    harness.run_steps(3);
    let year_field = By::new().predicate(|node| {
        node.author_id() == Some(log_viewer::unresolved_years::LAST_ENTRY_YEAR_ID)
    });
    assert_eq!(
        harness.get(year_field).accesskit_node().numeric_value(),
        Some(2026.0)
    );
    harness.get_by_label("Current policy");
}

/// A fix every second from 10:59:00 to 12:00:39 on May 20, 2026, the day
/// [`gt_test_utils::UNRESOLVED_YEARS_LOG`] writes.
fn recording_alongside_the_unresolved_years_log() -> TestDroppedFile {
    let start: Timestamp = "2026-05-20T10:59:00Z".parse().expect("start time");
    TestDroppedFile::bytes(
        gt_test_utils::synthetic_gtd_bytes(SyntheticGtdSpec {
            start,
            point_count: 3700,
            step_secs: 1,
            start_lat_deg: 55.0,
            start_lon_deg: 12.0,
            lat_step_deg: 0.000_05,
            lon_step_deg: 0.000_08,
            heading_deg: 20.0,
            speed_kmh: 28.0,
            eph_m: 1.8,
            sats_seen: 14,
            sats_in_fix: 11,
        }),
        "walk.gtd",
    )
}

/// Enters `year` for the last timestamped line of the shown log and applies it.
fn apply_the_year_of_the_last_line(harness: &mut Harness<App>, year: i32) {
    if harness
        .query(
            By::new().predicate(|node| {
                node.author_id() == Some(log_viewer::unresolved_years::POLICY_ID)
            }),
        )
        .is_none()
    {
        harness
            .get(
                By::new().predicate(|node| {
                    node.author_id() == Some(log_viewer::inspector::DATE_STATUS_ID)
                }),
            )
            .click();
        harness.run_steps(3);
    }
    harness
        .get(
            By::new().predicate(|node| {
                node.author_id() == Some(log_viewer::unresolved_years::POLICY_ID)
            }),
        )
        .click();
    harness.run_steps(2);
    harness
        .get_by_label(log_viewer::unresolved_years::SET_YEAR_LABEL)
        .click();
    harness.run_steps(3);
    let year_field = By::new().predicate(|node| {
        node.author_id() == Some(log_viewer::unresolved_years::LAST_ENTRY_YEAR_ID)
    });
    harness.get(year_field).scroll_to_me();
    harness.run_steps(3);
    harness
        .get(By::new().predicate(|node| {
            node.author_id() == Some(log_viewer::unresolved_years::LAST_ENTRY_YEAR_ID)
        }))
        .click();
    harness.run_steps(2);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text(year.to_string()));
    harness.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run_steps(2);
    harness
        .get_by_label(log_viewer::unresolved_years::APPLY_YEAR_LABEL)
        .scroll_to_me();
    harness.run_steps(3);
    harness
        .get_by_label(log_viewer::unresolved_years::APPLY_YEAR_LABEL)
        .click();
    harness.run_steps(3);
}

fn drop_the_log_with_unresolved_years(harness: &mut Harness<App>) {
    ui_tests::drop_log_and_wait_for_load(
        harness,
        gt_test_utils::UNRESOLVED_YEARS_LOG,
        "journal.log",
    );
    harness.run_steps(3);
}

/// Cancelling loads the log as text: no target, and the viewer's footer
/// left as the way to pick one.
#[test]
fn cancelling_the_dialog_loads_the_log_untargeted() {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );
    drop_the_log(&mut harness);

    cancel(&mut harness);

    assert!(!dialog_is_open(&harness));
    assert_eq!(shown_log_target(&harness), None);
    assert_eq!(
        harness.state().logs.len(),
        1,
        "the log is loaded either way"
    );
    assert!(harness.state().log_viewer.open);
}

/// Escape belongs to the dialog while it is open: the viewer it stands over
/// stays open.
#[test]
fn escape_cancels_the_dialog_and_leaves_the_viewer_open() {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );
    drop_the_log(&mut harness);
    assert!(dialog_is_open(&harness));

    ui_tests::press_escape(&mut harness);
    harness.run_steps(3);

    assert!(
        harness
            .get_by_label("Log table")
            .accesskit_node()
            .is_focused()
    );
    assert!(!dialog_is_open(&harness));
    assert!(harness.state().log_viewer.open, "the viewer stays open");
    assert_eq!(shown_log_target(&harness), None);

    ui_tests::press_escape(&mut harness);
    harness.run_steps(3);

    assert!(
        !harness.state().log_viewer.open,
        "with the dialog gone, Escape closes the viewer"
    );
}

#[test]
fn a_changed_attachment_log_has_a_disclosed_hash_diagnostic() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);

    let stored = stored_attachments(&db_path, &db_ref);
    let entry = stored.first().expect("the attachment was stored");
    let mut db = ui_tests::open_temporary_history_database(&db_path);
    db.write_log_attachment_attribute(
        &db_ref,
        entry.id,
        &gt_store::LogAttachment::new(
            entry.attachment.name.clone(),
            gt_store::LogContentHash::of_log_bytes(b"a different log"),
            Default::default(),
        ),
    )
    .expect("the attribute is writable");
    drop(db);

    test_util::harness::drop_a_stored_recording_and_load_it_from_disk(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );

    assert!(harness.step_until(|harness| harness.state().load_failures.iter().count() == 1));
    harness.run_steps(2);
    harness.get_by_role_and_label(Role::Window, "Load problems");
    harness.get_by_label_contains("Unsupported attachment");
    harness.get_by_label("Details").click_accesskit();
    harness.run_steps(2);
    assert!(
        harness
            .query(By::new().role(Role::Label).predicate(|node| {
                node.value()
                    .is_some_and(|value| value.contains("is not the log it was stored as"))
            }))
            .is_some()
    );
    assert_eq!(
        harness.state().logs.len(),
        1,
        "nothing was restored from the attachment"
    );
}

/// Clicks the tickbox of the settings row headed `label`.
///
/// A settings row is its label beside its control, and the tickbox carries no
/// label of its own: it is the one drawn across the label's row.
fn click_settings_row_tickbox(harness: &mut Harness<App>, label: &str) {
    let row = harness.get_by_label_contains(label).rect();
    let tickbox = harness
        .query_all(By::new().role(egui::accesskit::Role::CheckBox))
        .find(|node| row.y_range().contains(node.rect().center().y));
    match tickbox {
        Some(tickbox) => tickbox.click(),
        None => panic!("the settings row {label:?} draws a tickbox"),
    }
    harness.run_steps(2);
}

#[test]
fn enabling_automatic_position_source_in_the_dialog_and_disabling_in_settings_restores_dialogs() {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );
    drop_the_log(&mut harness);

    harness
        .get_by_label(association_dialog::AUTOMATIC_POSITION_SOURCE_LABEL)
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().initial_position_source_policy,
        InitialPositionSourcePolicy::AutomaticallyUseUnambiguous
    );
    assert_eq!(
        harness
            .state()
            .collect_settings_for_flush()
            .processing
            .initial_position_source_policy,
        InitialPositionSourcePolicy::AutomaticallyUseUnambiguous
    );
    cancel(&mut harness);
    assert_eq!(
        harness.state().initial_position_source_policy,
        InitialPositionSourcePolicy::AutomaticallyUseUnambiguous
    );

    drop_a_log(&mut harness, FIXTURE_LOG_SEED + 1);

    assert!(!dialog_is_open(&harness));
    assert!(
        harness
            .state()
            .last_log()
            .is_some_and(|log| log.associated_entry_count() > 0),
        "the only overlapping recording is selected automatically"
    );

    harness.state_mut().settings_open = true;
    harness.state_mut().settings_page = settings_ui::SettingsPage::Processing;
    harness.run_steps(2);
    let row = harness
        .get_by_label_contains(settings_ui::processing::AUTOMATIC_LOG_POSITION_SOURCE_LABEL)
        .rect();
    let tickbox = harness
        .query_all(By::new().role(Role::CheckBox))
        .find(|node| row.y_range().contains(node.rect().center().y))
        .expect("automatic position source checkbox");
    assert_eq!(tickbox.accesskit_node().toggled(), Some(Toggled::True));
    click_settings_row_tickbox(
        &mut harness,
        settings_ui::processing::AUTOMATIC_LOG_POSITION_SOURCE_LABEL,
    );
    harness.run_steps(2);
    harness.state_mut().settings_open = false;
    harness.run_steps(2);
    assert_eq!(
        harness.state().initial_position_source_policy,
        InitialPositionSourcePolicy::Ask
    );

    drop_a_log(&mut harness, FIXTURE_LOG_SEED + 2);

    assert!(dialog_is_open(&harness));
    assert_eq!(
        harness
            .get_by_label(association_dialog::AUTOMATIC_POSITION_SOURCE_LABEL)
            .accesskit_node()
            .toggled(),
        Some(Toggled::False)
    );
}

#[rstest::rstest]
#[case::zero_overlaps(0)]
#[case::one_overlap(1)]
#[case::multiple_overlaps(2)]
fn enabling_automatic_position_source_in_settings_and_disabling_in_the_dialog(
    #[case] overlaps: usize,
) {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_wait_for_pending_images(false)
        .build_eframe(test_util::harness::transient_app);
    if overlaps == 0 {
        test_util::harness::drop_file_and_wait_for_load(
            &mut harness,
            TestDroppedFile::bytes(recording_fixtures::minimal_gtd_bytes(), "earlier.gtd"),
        );
    }
    for index in 0..overlaps {
        test_util::harness::drop_file_and_wait_for_load(
            &mut harness,
            ui_tests::recording_alongside_the_log(&format!("walk{index}.gtd"), 55.0 + index as f64),
        );
    }
    harness.state_mut().settings_open = true;
    harness.state_mut().settings_page = settings_ui::SettingsPage::Processing;
    harness.run_steps(2);
    click_settings_row_tickbox(
        &mut harness,
        settings_ui::processing::AUTOMATIC_LOG_POSITION_SOURCE_LABEL,
    );
    let persisted = harness.state().collect_settings_for_flush();
    assert_eq!(
        persisted.processing.initial_position_source_policy,
        InitialPositionSourcePolicy::AutomaticallyUseUnambiguous
    );
    harness.state_mut().initial_position_source_policy = InitialPositionSourcePolicy::Ask;
    harness.state_mut().apply_startup_settings(&persisted);
    assert_eq!(
        harness.state().initial_position_source_policy,
        InitialPositionSourcePolicy::AutomaticallyUseUnambiguous
    );
    harness.state_mut().settings_open = false;
    harness.run_steps(2);

    drop_the_log(&mut harness);
    assert!(!dialog_is_open(&harness));
    assert_eq!(
        harness
            .state()
            .first_log()
            .and_then(LoadedLog::associated_recording)
            .is_some(),
        overlaps == 1
    );
    let log_id = harness.state().logs.first_id().expect("loaded log");
    harness
        .state_mut()
        .log_viewer_requests
        .open_association_dialog = Some(LogAssociationRequest::SelectSource(log_id));
    harness.state_mut().apply_log_viewer_requests();
    harness.run_steps(3);
    let checkbox = harness.get_by_label(association_dialog::AUTOMATIC_POSITION_SOURCE_LABEL);
    assert_eq!(checkbox.accesskit_node().toggled(), Some(Toggled::True));
    checkbox.click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().initial_position_source_policy,
        InitialPositionSourcePolicy::Ask
    );
    assert_eq!(
        harness
            .state()
            .collect_settings_for_flush()
            .processing
            .initial_position_source_policy,
        InitialPositionSourcePolicy::Ask
    );
    confirm(&mut harness);

    drop_a_log(&mut harness, FIXTURE_LOG_SEED + 1);
    assert!(dialog_is_open(&harness));
}

/// The whole attachment path over a real database: the dialog stores the
/// log with the recording, chip edits follow it, and opening that recording
/// again brings the log back with its filter stack.
#[test]
fn an_attached_log_comes_back_with_its_filters_when_the_recording_opens_again() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);

    attach_the_log(&mut harness, &db_path, &db_ref);

    let attachments = stored_attachments(&db_path, &db_ref);
    assert_eq!(
        attachments
            .iter()
            .map(|entry| entry.attachment.name.as_str())
            .collect::<Vec<_>>(),
        ["navsyncd.log"]
    );

    // A chip added after the attachment was stored is written to it.
    ui_tests::add_log_filter_in(&mut harness, "kernel");
    ui_tests::set_other_log_filter_effect_only(&mut harness, 0);
    ui_tests::run_until_the_log_filter_scans_land(&mut harness);
    let expected = harness
        .state()
        .first_log()
        .unwrap()
        .filters()
        .to_stored_stack();
    assert!(
        harness.step_until(|_| stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| entry.attachment.settings.filters == expected)),
        "the chip reached the stored attachment"
    );

    // With the session copy unloaded, the attachment is what brings the
    // log back.
    unload_the_log(&mut harness);
    assert_eq!(harness.state().logs.len(), 0);
    // Opening the recording again restores the log it carries.
    test_util::harness::drop_a_stored_recording_and_load_it_from_disk(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    let restored = harness
        .state()
        .first_log()
        .map(|log| {
            log.filters()
                .chips()
                .iter()
                .map(|chip| {
                    (
                        chip.pattern().text().to_owned(),
                        chip.has_effect(FilterEffect::Map),
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert_eq!(
        restored,
        [("kernel".to_owned(), true)],
        "the restored log carries the stack it was stored with"
    );
    assert!(
        harness
            .state()
            .first_log()
            .is_some_and(|log| log.associated_recording().is_some()),
        "a restored log is associated with the recording that carried it"
    );
}

/// A log the recording holds is listed under it as soon as it is unloaded,
/// and its load button reads it back with its anchor, its attachment and
/// the filters it was stored with.
#[test]
fn an_unloaded_attachment_is_listed_under_its_recording_and_loads_back() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);
    ui_tests::add_log_filter_in(&mut harness, "kernel");
    assert!(
        harness.step_until(|_| stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| entry.attachment.settings.filters.chips().len() == 1)),
        "the chip reached the stored attachment"
    );
    let stored = stored_attachments(&db_path, &db_ref)
        .first()
        .map(|entry| entry.id)
        .expect("the attachment was stored");
    assert!(
        harness
            .query_by_label(log_viewer::log_list::LOAD_ATTACHMENT_LABEL)
            .is_none(),
        "a log that is loaded is listed as the loaded log it is"
    );

    unload_the_log(&mut harness);
    assert_eq!(harness.state().logs.len(), 0);

    harness
        .get_by_label_contains(log_viewer::log_list::OPEN_LOG_LABEL)
        .click();
    harness.run_steps(2);
    harness
        .get_by_label(log_viewer::log_list::LOAD_ATTACHMENT_LABEL)
        .click();
    test_util::harness::step_until_a_log_is_loaded(&mut harness);

    assert_eq!(
        harness
            .state()
            .first_log()
            .and_then(LoadedLog::attachment)
            .map(|attachment| attachment.id),
        Some(stored),
        "the log that came back is the one the recording holds"
    );
    assert!(
        harness
            .state()
            .first_log()
            .is_some_and(|log| log.associated_recording().is_some()),
        "the log takes its positions from the recording that holds it"
    );
    assert_eq!(
        harness
            .state()
            .first_log()
            .map(|log| log
                .filters()
                .chips()
                .iter()
                .map(|chip| chip.pattern().text().to_owned())
                .collect::<Vec<_>>())
            .unwrap_or_default(),
        ["kernel".to_owned()],
        "the log came back under the stack it was stored with"
    );
    assert!(
        harness
            .query_by_label(log_viewer::log_list::LOAD_ATTACHMENT_LABEL)
            .is_none(),
        "the attachment is the loaded log's now"
    );
}

/// A recording leaving the session takes the logs it holds off the list
/// with it.
#[test]
fn the_unloaded_attachments_of_a_removed_recording_leave_the_list() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);
    unload_the_log(&mut harness);
    harness
        .get_by_label_contains(log_viewer::log_list::OPEN_LOG_LABEL)
        .click();
    harness.run_steps(2);
    assert!(
        harness
            .query_by_label(log_viewer::log_list::LOAD_ATTACHMENT_LABEL)
            .is_some()
    );

    open_the_shelve_confirmation(&mut harness, false);
    harness.get_by_label(SHELVE_BUTTON_LABEL).click();
    assert!(harness.step_until(|harness| harness.state().shared.borrow().loaded_files.is_empty()));

    assert!(
        harness
            .query_by_label(log_viewer::log_list::LOAD_ATTACHMENT_LABEL)
            .is_none(),
        "the recording that held the log is gone from the session"
    );
    assert!(
        harness
            .state()
            .log_attachments
            .of_recording(&db_ref)
            .is_empty()
    );
}

/// Opens the shelve confirmation on the recording the session loaded
/// first, with the permanent-delete box ticked when `permanently`.
fn open_the_shelve_confirmation(harness: &mut Harness<App>, permanently: bool) {
    harness.state_mut().shared.borrow_mut().tree.shelve_confirm =
        Some(gt_side_panel::ShelveConfirmState {
            items: vec![gt_side_panel::NodeKey::File(FileIdx::new(0))],
            delete_permanently: permanently,
        });
    harness.run_steps(3);
}

/// A recording leaving the session takes its attached logs with it, and the
/// dialog states that before the user confirms.
#[test]
fn shelving_every_track_of_a_recording_unloads_the_logs_it_holds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);

    open_the_shelve_confirmation(&mut harness, false);
    harness.get_by_label_contains("Unloads 1 attached log");

    harness.get_by_label(SHELVE_BUTTON_LABEL).click();
    assert!(harness.step_until(|harness| harness.state().shared.borrow().loaded_files.is_empty()));

    assert_eq!(harness.state().logs.len(), 0);
    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 0);
}

/// Deleting the recording permanently takes its attached logs out of the
/// session with it, and the dialog counts them before the user confirms.
#[test]
fn permanently_deleting_a_recording_states_the_attached_logs_it_deletes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);

    open_the_shelve_confirmation(&mut harness, true);
    harness.get_by_label_contains("Deletes 1 attached log with them");

    harness
        .get_by_label(DELETE_PERMANENTLY_BUTTON_LABEL)
        .click();
    assert!(harness.step_until(|harness| harness.state().shared.borrow().loaded_files.is_empty()));

    assert_eq!(harness.state().logs.len(), 0);
    assert!(
        harness.step_until(|_| stored_attachments(&db_path, &db_ref).is_empty()),
        "the deleted recording took its attachment with it"
    );
}

/// The recording is opened again while its log is still loaded: the
/// session keeps the one log, which keeps the attachment it holds.
#[test]
fn a_recording_opened_again_restores_no_attachment_that_is_already_loaded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);
    let loaded = harness.state().logs.first_id();

    restore_the_stored_attachment(&mut harness, &db_path, &db_ref);

    assert_eq!(harness.state().logs.len(), 1, "no second copy was loaded");
    assert_eq!(
        harness.state().logs.first_id(),
        loaded,
        "the loaded log kept its identity"
    );
}

#[test]
fn a_restored_attachment_keeps_a_separate_context_from_a_loose_log_with_the_same_source() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);
    let stored = stored_attachments(&db_path, &db_ref)
        .first()
        .map(|entry| entry.id)
        .expect("the attachment was stored");

    // The same text, loaded by itself and anchored to the recording that
    // holds the attachment in the database.
    unload_the_log(&mut harness);
    drop_the_log(&mut harness);
    confirm(&mut harness);
    let loaded = harness.state().logs.first_id();
    assert_eq!(
        harness.state().first_log().and_then(LoadedLog::attachment),
        None,
        "a log the user loaded is stored nowhere"
    );

    restore_the_stored_attachment(&mut harness, &db_path, &db_ref);

    assert_eq!(harness.state().logs.len(), 2);
    assert_eq!(harness.state().logs.first_id(), loaded);
    assert_eq!(
        harness.state().first_log().and_then(LoadedLog::attachment),
        None
    );
    let attachment = LogAttachmentRef {
        recording: db_ref,
        id: stored,
    };
    let saved = harness
        .state()
        .logs
        .id_of_attachment(&attachment)
        .expect("saved context");
    assert_ne!(Some(saved), loaded);
}

/// The toolbar's log button counts a log that comes back with a recording,
/// and the viewer stays closed on the log it was showing.
#[test]
fn the_toolbar_counts_a_restored_log_until_its_tab_is_activated() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);
    unload_the_log(&mut harness);
    drop_a_log(&mut harness, FIXTURE_LOG_SEED + 1);
    cancel(&mut harness);
    let shown = harness.state().log_viewer.selected_log();
    harness.state_mut().log_viewer.open = false;
    harness.run_steps(2);

    restore_the_stored_attachment(&mut harness, &db_path, &db_ref);

    assert_eq!(harness.state().logs.len(), 2, "the attachment came back");
    assert!(!harness.state().log_viewer.open, "the viewer stays closed");
    assert_eq!(
        harness.state().log_viewer.selected_log(),
        shown,
        "the viewer still shows the log the user was reading"
    );
    assert_eq!(harness.state().log_viewer.restored_logs.count(), 1);
    assert!(harness.state().log_viewer.restored_logs.is_pulsing());
    harness.get_by_label(format!("{ICON_ARTICLE} 1").as_str());

    // The harness clock ticks a quarter second per frame, past the two
    // seconds the pulse runs for.
    harness.run_steps(12);

    assert!(
        !harness.state().log_viewer.restored_logs.is_pulsing(),
        "the pulse ends by itself"
    );
    assert_eq!(
        harness.state().log_viewer.restored_logs.count(),
        1,
        "the count remains until the log is activated"
    );

    harness
        .get_by_label(format!("{ICON_ARTICLE} 1").as_str())
        .click();
    harness.run_steps(3);

    assert!(harness.state().log_viewer.open);
    assert_eq!(harness.state().log_viewer.restored_logs.count(), 1);
    let restored = harness
        .state()
        .logs
        .iter_with_ids()
        .find(|(_, log)| log.attachment().is_some())
        .map(|(id, _)| id)
        .unwrap();
    harness.state_mut().log_viewer.open_on_log(restored);
    harness.run_steps(2);
    assert_eq!(harness.state().log_viewer.restored_logs.count(), 0);
    harness.get_by_label(ICON_ARTICLE);
}

#[test]
fn saving_a_duplicate_log_preserves_attachment_identity_and_updates_complete_settings() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);
    ui_tests::add_log_filter_in(&mut harness, "kernel");
    assert!(
        harness.step_until(|_| stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| entry.attachment.settings.filters.chips().len() == 1)),
        "the chip reached the stored attachment"
    );
    let stored = stored_attachments(&db_path, &db_ref)
        .first()
        .map(|entry| entry.id)
        .expect("the attachment was stored");

    // The same text loaded again, filtered by none of the chips the stored
    // attachment holds.
    unload_the_log(&mut harness);
    let mut persisted = stored_attachments(&db_path, &db_ref)
        .into_iter()
        .next()
        .unwrap()
        .attachment
        .settings;
    persisted.year_reference = Some(Timestamp::UNIX_EPOCH);
    persisted.year_resolution = StoredYearResolution::IgnoreSummaryBounds;
    Recordings::open_or_create(&db_path)
        .unwrap()
        .set_attached_log_settings(&db_ref, stored, persisted)
        .unwrap();
    drop_the_log(&mut harness);
    open_save_dialog(&mut harness);
    let desired = harness.state().first_log().unwrap().settings_snapshot();
    assert!(
        harness.step_until(|harness| harness
            .query_by_label_contains("Saving reuses this attachment")
            .is_some()),
        "the dialog states what the recording already holds"
    );
    open_save_dialog(&mut harness);
    harness.state_mut().toasts.dismiss_all_toasts();
    confirm(&mut harness);

    assert!(
        harness.step_until(|_| stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| entry.attachment.settings == desired)),
        "the stack of the loaded log reached the attachment it took"
    );
    assert_eq!(
        stored_attachments(&db_path, &db_ref)
            .iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>(),
        [stored],
        "the recording holds the one attachment it held before"
    );
    assert_eq!(
        harness
            .state()
            .first_log()
            .and_then(LoadedLog::attachment)
            .map(|attachment| attachment.id),
        Some(stored)
    );
    assert!(harness.step_until(|harness| {
        harness
            .state()
            .first_log()
            .unwrap()
            .settings_save_status(WriteAccess::Owner)
            == AttachmentSettingsStatus::Saved
    }));
}

#[rstest::rstest]
#[case::retry(false)]
#[case::read_only(true)]
fn settings_save_failure_remains_visible_until_retry_acknowledgement(#[case] read_only: bool) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("history.h5");
    let (recording, _) = seed_a_recording_and_the_log_stored_with_it(&path);
    let mut harness = app_over_a_history_database(&path);
    let parsed = gt_logfile::parse_log(
        gt_test_utils::UNRESOLVED_YEARS_LOG.into(),
        gt_test_utils::synthetic_log_start(),
    )
    .unwrap();
    let log = LoadedLog::new(
        Some("pending.log".to_owned()),
        parsed,
        AssociationWindow::try_from_seconds(60).unwrap(),
    );
    let initial = log.settings_snapshot();
    let id = harness.state_mut().logs.push(log).id();
    let entry = Recordings::open_or_create(&path)
        .unwrap()
        .attach_log(
            &recording,
            &LogToAttach {
                name: "pending.log",
                text: gt_test_utils::UNRESOLVED_YEARS_LOG,
                settings: initial.clone(),
            },
        )
        .unwrap();
    let attachment_id = entry.id;
    let shared = harness.state().shared.clone();
    shared.borrow_mut().loaded_files.push(
        gt_test_utils::loaded_file_with_tracks(Vec::new()),
        FileHistory::recording(
            recording.identity.clone(),
            Default::default(),
            Some(recording.clone()),
        ),
    );
    let target = shared
        .borrow()
        .loaded_files
        .view()
        .entries()
        .next()
        .unwrap()
        .id();
    let request = harness
        .state_mut()
        .logs
        .prepare_save(
            id,
            target,
            &shared.borrow().loaded_files.view(),
            WriteAccess::Owner,
        )
        .unwrap();

    let files = LoadedFiles::new();
    assert!(
        harness
            .state_mut()
            .logs
            .get_mut_by_id(id)
            .unwrap()
            .resolve_years_as(YearResolution::PlaceLastEntryInYear(2026), &files.view())
    );
    let stack = harness
        .state_mut()
        .logs
        .filter_stack_mut_by_id(id)
        .unwrap()
        .0;
    stack.set_live_filter_text("clock");
    stack.add_live_filter_as_chip().unwrap();
    harness
        .state_mut()
        .apply_initial_log_save_outcome(request.complete(Ok(LogSaveReceipt { entry })));
    assert_eq!(
        harness
            .state()
            .first_log()
            .unwrap()
            .settings_save_status(WriteAccess::Owner),
        AttachmentSettingsStatus::Dirty
    );
    harness
        .state_mut()
        .logs
        .get_mut_by_id(id)
        .unwrap()
        .set_association_window(
            AssociationWindow::try_from_seconds(5).unwrap(),
            &files.view(),
        );
    let pending = harness
        .state_mut()
        .logs
        .prepare_settings_writes(WriteAccess::Owner)
        .pop()
        .unwrap();
    harness
        .state_mut()
        .logs
        .get_mut_by_id(id)
        .unwrap()
        .set_association_window(
            AssociationWindow::try_from(SignedDuration::from_nanos(1_500_000_001)).unwrap(),
            &files.view(),
        );
    let stack = harness
        .state_mut()
        .logs
        .filter_stack_mut_by_id(id)
        .unwrap()
        .0;
    stack.set_live_filter_text("navsyncd");
    stack.add_live_filter_as_chip().unwrap();
    harness
        .state_mut()
        .apply_attached_log_settings_outcome(pending.complete(Err("Disk full".to_owned())));
    let other = LoadedLog::new(
        Some("other.log".to_owned()),
        gt_logfile::parse_log(
            "2026-01-01T00:00:00Z other".into(),
            gt_test_utils::synthetic_log_start(),
        )
        .unwrap(),
        AssociationWindow::try_from_seconds(60).unwrap(),
    );
    let other_id = harness.state_mut().logs.push(other).id();
    harness.state_mut().log_viewer.open_on_log(other_id);
    harness.run_steps(2);
    assert_eq!(harness.state().log_viewer.selected_log(), Some(other_id));
    harness.state_mut().log_viewer.open = false;
    if read_only {
        harness
            .state()
            .pending_writes
            .become_read_only_for_the_rest_of_the_run();
    }
    harness.run_steps(3);
    harness
        .get_by_label(&format!("Log saves {ICON_WARNING} 1"))
        .click();
    harness.run_steps(2);
    assert!(harness.query_by_label("pending.log").is_some());
    assert!(!harness.state().log_viewer.open);
    assert_eq!(harness.state().log_viewer.selected_log(), Some(other_id));
    let access = harness.state().attachment_settings_write_access();
    assert_eq!(
        harness.state().logs.get_by_id(id).unwrap().save_error(),
        Some("Disk full")
    );
    assert_eq!(
        harness
            .state()
            .logs
            .get_by_id(id)
            .unwrap()
            .settings_save_status(access),
        if read_only {
            AttachmentSettingsStatus::SessionOnly
        } else {
            AttachmentSettingsStatus::Failed("Disk full")
        }
    );
    assert_eq!(
        harness.get_by_label("Retry").accesskit_node().is_disabled(),
        read_only
    );
    assert_eq!(
        stored_attachments(&path, &recording)
            .into_iter()
            .find(|entry| entry.id == attachment_id)
            .unwrap()
            .attachment
            .settings,
        initial
    );
    let desired = harness
        .state()
        .logs
        .get_by_id(id)
        .unwrap()
        .settings_snapshot();
    assert_eq!(
        desired.association_window.map(SignedDuration::from),
        Some(SignedDuration::from_nanos(1_500_000_001))
    );
    if read_only {
        assert_eq!(
            harness.state().logs.get_by_id(id).unwrap().save_error(),
            Some("Disk full")
        );
        return;
    }
    assert!(
        harness
            .ctx
            .content_rect()
            .contains_rect(harness.get_by_label("Retry").rect())
    );
    harness.get_by_label("Retry").click();
    harness.run_steps(2);
    assert_ne!(
        harness
            .state()
            .logs
            .get_by_id(id)
            .unwrap()
            .settings_save_status(WriteAccess::Owner),
        AttachmentSettingsStatus::Failed("Disk full")
    );
    assert!(harness.step_until(|harness| {
        harness
            .state()
            .first_log()
            .unwrap()
            .settings_save_status(WriteAccess::Owner)
            == AttachmentSettingsStatus::Saved
    }));
    let reopened = ReadOnlyRecordings::open_existing_read_only(&path)
        .unwrap()
        .load_attached_log(&recording, attachment_id)
        .unwrap();
    assert_eq!(reopened.settings, desired);
    assert!(!harness.state().log_viewer.open);
    assert_eq!(harness.state().log_viewer.selected_log(), Some(other_id));
    assert!(harness.query_by_label("Retry").is_none());
    let parsed = gt_logfile::parse_log_with_year_resolution(
        reopened.text.into(),
        reopened.parse_year_reference,
        gt_log_view::year_resolution_of_stored(reopened.settings.year_resolution),
    )
    .unwrap();
    assert_eq!(&parsed, harness.state().first_log().unwrap().parsed());
}

#[rstest::rstest]
#[case::zero(SignedDuration::ZERO, false)]
#[case::subsecond(SignedDuration::from_millis(250), true)]
fn saved_window_edits_survive_reopening_with_a_different_global_default(
    #[case] duration: SignedDuration,
    #[case] initially_associated: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.h5");
    let (mut harness, recording) = harness_over_a_recording_and_its_log(&path);
    let loose = harness.state().logs.first_id().unwrap();
    harness.state_mut().logs.remove_by_id(loose);
    let text = format!(
        "{} fractional entry\n",
        gt_test_utils::synthetic_log_start() + SignedDuration::from_millis(250)
    );
    let window = AssociationWindow::try_from(duration).unwrap();
    let settings = StoredLogSettings {
        association_window: Some(window),
        filters: StoredLogFilterStack::default(),
        year_reference: Some(gt_test_utils::synthetic_log_start()),
        year_resolution: StoredYearResolution::Infer,
    };
    let entry = Recordings::open_or_create(&path)
        .unwrap()
        .attach_log(
            &recording,
            &LogToAttach {
                name: "fractional.log",
                text: &text,
                settings,
            },
        )
        .unwrap();
    open_the_stored_log(&harness, &recording, entry.id);
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    let log = harness.state().first_log().unwrap();
    assert_eq!(log.association_window(), window);
    assert_eq!(log.entry_placement(0).is_some(), initially_associated);
    assert!(!log.association_window_is_defaulted());
    let edited = AssociationWindow::try_from(SignedDuration::from_nanos(500_000_001)).unwrap();
    let id = harness.state().logs.first_id().unwrap();
    let shared = harness.state().shared.clone();
    harness
        .state_mut()
        .logs
        .get_mut_by_id(id)
        .unwrap()
        .set_association_window(edited, &shared.borrow().loaded_files.view());
    let placement = harness.state().first_log().unwrap().entry_placement(0);
    assert!(placement.is_some());
    assert!(harness.step_until(|_| {
        stored_attachments(&path, &recording)
            .first()
            .is_some_and(|entry| entry.attachment.settings.association_window == Some(edited))
    }));
    assert!(harness.step_until(|harness| {
        harness
            .state()
            .first_log()
            .unwrap()
            .settings_save_status(WriteAccess::Owner)
            == AttachmentSettingsStatus::Saved
    }));
    harness.state_mut().logs.remove_by_id(id);
    harness.state_mut().assoc_config.log_association_window = AssociationWindow::ZERO;
    open_the_stored_log(&harness, &recording, entry.id);
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    let reopened = harness.state().first_log().unwrap();
    assert_eq!(reopened.association_window(), edited);
    assert_eq!(reopened.entry_placement(0), placement);
}

#[rstest::rstest]
#[case::writable(false)]
#[case::ownership_downgrade(true)]
fn legacy_defaults_are_persisted_only_after_a_writable_edit(#[case] read_only: bool) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("history.h5");
    let (recording, attachment) = seed_a_recording_and_the_log_stored_with_it(&path);
    let mut harness = app_over_a_history_database(&path);
    let resolved = AssociationWindow::try_from_seconds(17).unwrap();
    harness.state_mut().assoc_config.log_association_window = resolved;
    let before = fs::read(&path).unwrap();
    open_the_stored_log(&harness, &recording, attachment);
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    harness.run_steps(3);
    assert!(fs::read(&path).unwrap() == before);
    let log = harness.state().first_log().unwrap();
    assert_eq!(log.association_window(), resolved);
    assert!(log.association_window_is_defaulted());
    assert_eq!(log.settings_snapshot().association_window, None);
    harness.state_mut().assoc_config.log_association_window = AssociationWindow::ZERO;
    if read_only {
        harness
            .state()
            .pending_writes
            .become_read_only_for_the_rest_of_the_run();
    }
    let id = harness.state().logs.first_id().unwrap();
    let stack = harness
        .state_mut()
        .logs
        .filter_stack_mut_by_id(id)
        .unwrap()
        .0;
    stack.set_live_filter_text("kernel");
    stack.add_live_filter_as_chip().unwrap();
    harness.state_mut().log_viewer.open = false;
    harness.run_steps(3);
    if read_only {
        assert_eq!(
            harness
                .state()
                .first_log()
                .unwrap()
                .settings_save_status(harness.state().attachment_settings_write_access()),
            AttachmentSettingsStatus::SessionOnly
        );
        assert!(fs::read(&path).unwrap() == before);
    } else {
        let desired = harness.state().first_log().unwrap().settings_snapshot();
        assert_eq!(desired.association_window, Some(resolved));
        assert!(harness.step_until(|_| {
            stored_attachments(&path, &recording)
                .first()
                .is_some_and(|entry| entry.attachment.settings == desired)
        }));
        assert!(harness.step_until(|harness| {
            !harness
                .state()
                .first_log()
                .unwrap()
                .association_window_is_defaulted()
        }));
    }
    assert_eq!(
        harness.state().first_log().unwrap().association_window(),
        resolved
    );
}

/// A database holding the fixture recording and the fixture log stored
/// with it, as a session that attached the log left them.
fn seed_a_recording_and_the_log_stored_with_it(
    db_path: &std::path::Path,
) -> (gt_store::DatabaseRef, gt_store::LogAttachmentId) {
    let bytes = ui_tests::recording_bytes_alongside_the_log(55.0);
    let meta = gt_store::extract_meta(&bytes).expect("the fixture recording carries metadata");
    let tracks = [TrackRange {
        start: 0,
        end: meta.nav_point_count,
        state: TrackState::Live,
    }];
    let mut db = ui_tests::open_temporary_history_database(db_path);
    let db_ref = db
        .insert(
            "walk.gtd",
            &meta,
            &tracks,
            crate::app::loader::stored_segmentation_from_config(&SegmentationConfig::default()),
            &bytes,
        )
        .expect("the fixture recording is stored");
    let stored = db
        .attach_log(
            &db_ref,
            &LogToAttach {
                name: FIXTURE_LOG_NAME,
                text: &fixture_log_text(FIXTURE_LOG_SEED),
                settings: StoredLogSettings {
                    association_window: None,
                    filters: StoredLogFilterStack::single_all_group(vec![StoredLogFilter {
                        group_id: 0,
                        condition: StoredLogFilterCondition::Message {
                            text: "kernel".to_owned(),
                            regex: false,
                        },
                        effects: StoredLogFilterEffects::Map {
                            enabled: true,
                            color_slot: 0,
                        },
                    }]),
                    year_reference: None,
                    year_resolution: StoredYearResolution::Infer,
                },
            },
        )
        .expect("the fixture log is stored with the recording");
    (db_ref, stored.id)
}

/// Opens one of a recording's stored logs, as the history window's
/// "Open log" does.
fn open_the_stored_log(
    harness: &Harness<App>,
    db_ref: &gt_store::DatabaseRef,
    id: gt_store::LogAttachmentId,
) {
    harness.state().history.load_attached_log(
        LogAttachmentRef {
            recording: db_ref.clone(),
            id,
        },
        FIXTURE_LOG_NAME.to_owned(),
    );
}

/// The chips the shown log is filtered by, in stack order.
fn shown_log_chips(harness: &Harness<App>) -> Vec<String> {
    harness
        .state()
        .first_log()
        .map(|log| {
            log.filters()
                .chips()
                .iter()
                .map(|chip| chip.pattern().text().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// A log opened out of history while its recording is not loaded: it comes
/// back attached, anchored to that recording, under the stack it was
/// stored with, and no line of it has a position.
#[test]
fn opening_a_stored_log_alone_loads_it_anchored_and_without_positions() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (db_ref, stored) = seed_a_recording_and_the_log_stored_with_it(&db_path);
    let mut harness = app_over_a_history_database(&db_path);

    open_the_stored_log(&harness, &db_ref, stored);

    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    assert_eq!(
        harness
            .state()
            .first_log()
            .and_then(LoadedLog::attachment)
            .map(|attachment| attachment.id),
        Some(stored)
    );
    assert_eq!(
        harness.state().first_log().and_then(LoadedLog::anchor_key),
        Some(gt_log_view::RecordingKey::Stored(db_ref)),
        "the log is anchored to the recording that holds it"
    );
    assert_eq!(shown_log_chips(&harness), ["kernel".to_owned()]);
    assert_eq!(
        harness
            .state()
            .first_log()
            .map(|log| (log.associated_recording(), log.associated_entry_count())),
        Some((None, 0)),
        "no line has a position while the anchored recording is not loaded"
    );
    assert!(harness.state().log_viewer.open);
    assert_eq!(
        harness.state().log_viewer.selected_log(),
        harness.state().logs.first_id(),
        "the viewer opens on the log the user asked for"
    );
}

#[test]
fn opening_a_stored_log_that_is_already_loaded_loads_no_second_copy() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (db_ref, stored) = seed_a_recording_and_the_log_stored_with_it(&db_path);
    let mut harness = app_over_a_history_database(&db_path);
    open_the_stored_log(&harness, &db_ref, stored);
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    let loaded = harness.state().logs.first_id();
    harness.state_mut().toasts.dismiss_all_toasts();

    open_the_stored_log(&harness, &db_ref, stored);

    assert!(
        harness.step_until(|harness| harness.state().toasts.len() == 1),
        "the second copy raises a toast"
    );
    assert_eq!(harness.state().logs.len(), 1);
    assert_eq!(harness.state().logs.first_id(), loaded);
    assert_eq!(harness.state().log_viewer.selected_log(), loaded);
}

/// The footer's "Load recording" opens the anchored recording from
/// history, and the log takes its positions from it as soon as it loads.
#[test]
fn loading_the_recording_of_a_stored_log_gives_its_lines_positions() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (db_ref, stored) = seed_a_recording_and_the_log_stored_with_it(&db_path);
    let mut harness = app_over_a_history_database(&db_path);
    open_the_stored_log(&harness, &db_ref, stored);
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    harness.run_steps(3);
    harness.get_by_label("Positions from walk.gtd (not loaded)");

    harness
        .get_by_label(log_viewer::LOAD_RECORDING_LABEL)
        .click();

    test_util::harness::step_until_a_recording_is_loaded(&mut harness);
    assert!(
        harness.step_until(|harness| harness
            .state()
            .first_log()
            .is_some_and(|log| log.associated_entry_count() > 0)),
        "the lines take their positions from the recording that loaded"
    );
    assert!(
        harness
            .state()
            .first_log()
            .is_some_and(|log| log.associated_recording().is_some())
    );
    assert!(
        harness
            .query_by_label(log_viewer::LOAD_RECORDING_LABEL)
            .is_none(),
        "the footer states the loaded recording, with nothing left to open"
    );
}

/// Hands the app the attachment a recording load reads back, parsed as the
/// loader's worker parses it.
fn restore_the_stored_attachment(
    harness: &mut Harness<App>,
    db_path: &std::path::Path,
    db_ref: &gt_store::DatabaseRef,
) {
    let stored = stored_attachments(db_path, db_ref);
    let entry = stored.first().expect("the attachment was stored");
    let loaded = ReadOnlyRecordings::open_existing_read_only(db_path)
        .unwrap()
        .load_attached_log(db_ref, entry.id)
        .unwrap();
    let parsed = gt_logfile::parse_log_with_year_resolution(
        loaded.text.into(),
        loaded.parse_year_reference,
        gt_log_view::year_resolution_of_stored(loaded.settings.year_resolution),
    )
    .expect("the fixture log parses");
    let restore = AttachedLogRestore {
        attachment: LogAttachmentRef {
            recording: db_ref.clone(),
            id: entry.id,
        },
        settings: loaded.settings,
        requested_by: crate::app::loader::AttachedLogRequester::RecordingLoad,
        parse_year_reference: loaded.parse_year_reference,
    };
    harness
        .state_mut()
        .load_parsed_log(Some(entry.attachment.name.clone()), parsed, Some(restore));
    harness.run_steps(2);
}

/// Unloads the shown log through the viewer's own button, which the
/// selector row draws before any filter chip's.
fn unload_the_log(harness: &mut Harness<App>) {
    let shown = harness.state().log_viewer.selected_log().unwrap();
    let identity = format!("{}{shown}", log_viewer::log_list::CLOSE_TAB_ID_PREFIX);
    harness
        .get(By::new().predicate(move |node| node.author_id() == Some(identity.as_str())))
        .click_accesskit();
    harness.run_steps(3);
}

#[test]
fn unreadable_attachment_metadata_has_retained_source_feedback_and_readable_siblings_load() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, recording) = harness_over_a_recording_and_its_log(&db_path);
    unload_the_log(&mut harness);
    let text = fixture_log_text(FIXTURE_LOG_SEED);
    let mut metadata = LogAttachment::new(
        "readable.log".to_owned(),
        LogContentHash::of_log_bytes(text.as_bytes()),
        StoredLogFilterStack::default(),
    );
    metadata.settings.year_reference = Some(gt_test_utils::synthetic_log_start());
    let readable = LogAttachmentId::new_random();
    let mut entries = vec![LogAttachmentListingEntry::from(LogAttachmentEntry {
        id: readable,
        attachment: metadata,
    })];
    for json in [
        r#"{"format_version":7,"name":"invalid-window.log","content_hash":"0","filters":[],"association_window_ns":null}"#,
        r#"{"format_version":8,"name":"future.log"}"#,
        r#"{"format_version":6,"name":"unknown.log","content_hash":"0","filters":[],"year_resolution":{"kind":"future_policy"}}"#,
        r#"{"format_version":6,"name":"malformed.log","content_hash":"0","filters":[],"year_resolution":null}"#,
        "{",
    ] {
        entries.push(LogAttachmentListingEntry::from_attribute_json(
            LogAttachmentId::new_random(),
            json,
        ));
    }
    let restored = entries
        .iter()
        .cloned()
        .map(|entry| {
            let log = entry
                .clone()
                .into_attachment(&recording)
                .map(|entry| AttachedLog {
                    name: entry.attachment.name,
                    text: text.clone(),
                    parse_year_reference: entry
                        .attachment
                        .settings
                        .year_reference
                        .expect("reference"),
                    settings: entry.attachment.settings,
                })
                .map_err(LogAttachmentError::from);
            LoadedAttachedLog { entry, log }
        })
        .collect();
    harness.state_mut().restore_attached_logs(
        &recording,
        Ok(restored),
        AttachedLogRequester::RecordingLoad,
    );
    assert!(harness.step_until(|harness| harness.state().logs.len() == 1));
    harness.run_steps(3);
    assert_eq!(
        harness
            .state()
            .first_log()
            .and_then(LoadedLog::attachment)
            .expect("readable attachment")
            .id,
        readable
    );
    assert!(
        harness
            .state()
            .first_log()
            .expect("readable log")
            .parsed()
            .chronology()
            .is_resolved()
    );
    assert_eq!(
        harness
            .state()
            .log_attachments
            .of_recording(&recording)
            .len(),
        entries.len()
    );
    let failures: Vec<_> = harness
        .state()
        .load_failures
        .iter()
        .map(|failure| (failure.source.to_string(), failure.cause.to_string()))
        .collect();
    assert_eq!(failures.len(), entries.len() - 1);
    harness.run_steps(2);
    harness.get_by_role_and_label(Role::Window, "Load problems");
    for (entry, (source, diagnostic)) in entries.iter().skip(1).zip(failures) {
        assert!(source.contains(&recording.to_string()));
        assert!(source.contains(&entry.id.to_string()));
        assert!(source.contains(entry.display_name().as_ref()));
        harness.get_by_label(source.as_str()).scroll_to_me();
        harness.run_steps(2);
        harness.get_by_label(source.as_str()).click();
        harness.run_steps(2);
        assert!(
            harness
                .query(By::new().role(Role::Label).predicate(|node| {
                    node.value()
                        .is_some_and(|value| value.contains(&diagnostic))
                }))
                .is_some()
        );
    }
}

#[test]
fn an_attachment_whose_log_file_is_gone_is_retained_as_a_load_failure() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);

    for entry in std::fs::read_dir(dir.path().join(gt_store::LOGS_DIRECTORY))
        .expect("the logs directory exists")
        .flatten()
    {
        std::fs::remove_file(entry.path()).expect("the stored log is removable");
    }
    test_util::harness::drop_a_stored_recording_and_load_it_from_disk(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );

    assert!(
        harness.step_until(|harness| harness.state().load_failures.iter().count() == 1),
        "the attachment failure is retained"
    );
    assert_eq!(
        harness.state().shared.borrow().loaded_files.len(),
        2,
        "the recording loads either way"
    );
}

/// Removing the attachment takes it out of the database and leaves the log
/// loaded.
#[test]
fn removing_an_attachment_leaves_the_log_loaded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);

    harness.get_by_label(log_viewer::DETACH_LABEL).click();
    harness.run_steps(3);

    assert!(
        harness.step_until(|_| stored_attachments(&db_path, &db_ref).is_empty()),
        "the database no longer holds the log"
    );
    assert!(
        harness.step_until(|harness| harness
            .state()
            .first_log()
            .is_some_and(|log| log.attachment().is_none())),
        "the viewer noted the attachment the worker removed"
    );
    assert_eq!(harness.state().logs.len(), 1, "the session copy stays");
}

#[rstest::rstest]
#[case(true)]
#[case(false)]
fn the_footer_changes_a_saved_logs_recording_only_after_attachment_removal(
    #[case] attached_recording_loaded: bool,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = if attached_recording_loaded {
        let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
        attach_the_log(&mut harness, &db_path, &db_ref);
        (harness, db_ref)
    } else {
        let (db_ref, stored) = seed_a_recording_and_the_log_stored_with_it(&db_path);
        let mut harness = app_over_a_history_database(&db_path);
        open_the_stored_log(&harness, &db_ref, stored);
        test_util::harness::step_until_a_log_is_loaded(&mut harness);
        (harness, db_ref)
    };
    let attachment = harness
        .state()
        .first_log()
        .expect("the log is loaded")
        .attachment()
        .cloned();
    let target = shown_log_target(&harness);
    let next_day = gt_test_utils::synthetic_log_start() + SignedDuration::from_hours(24);
    let points = gt_test_utils::fixtures::nav_points_walking_from(
        next_day,
        600,
        1,
        Latitude::new(60.0),
        Longitude::new(12.0),
    );
    let bytes = test_util::recordings::bytes_starting_at(next_day.as_second(), 600);
    let meta = gt_store::extract_meta(&bytes).unwrap();
    let other_recording = test_util::recordings::store_recording(
        &db_path,
        &bytes,
        &[TrackRange {
            start: 0,
            end: meta.nav_point_count,
            state: TrackState::Live,
        }],
    );
    ui_tests::push_points_as(
        &mut harness,
        "walk_b.gtd",
        &points,
        None,
        FileHistory::recording(
            other_recording.identity.clone(),
            meta,
            Some(other_recording.clone()),
        ),
    );

    harness.run_steps(3);

    let current_source = if attached_recording_loaded {
        "walk.gtd"
    } else {
        gt_ui_theme::EM_DASH
    };
    let source = harness.get(By::new().role(Role::ComboBox).value(current_source));
    assert!(source.accesskit_node().is_disabled());
    let position = source.rect().center();
    harness.hover_at_and_settle(position, 3);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.get_by_label_contains(association_dialog::OPERATION_UNAVAILABLE_HOVER);

    assert!(
        harness
            .get_by_label(log_viewer::ATTACH_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    assert!(stored_attachments(&db_path, &other_recording).is_empty());
    let log = harness.state().first_log().expect("the log stays loaded");
    assert_eq!(
        log.anchor_key().as_ref(),
        Some(&RecordingKey::Stored(db_ref.clone()))
    );
    assert_eq!(log.attachment(), attachment.as_ref());
    assert_eq!(shown_log_target(&harness), target);

    harness.get_by_label("Positions from").click();
    harness.run_steps(2);
    harness.get_by_label(log_viewer::DETACH_LABEL).click();
    assert!(harness.step_until(|harness| {
        harness
            .state()
            .first_log()
            .is_some_and(|log| log.attachment().is_none())
    }));
    assert!(stored_attachments(&db_path, &db_ref).is_empty());

    harness
        .get(By::new().role(Role::ComboBox).value(current_source))
        .click();
    harness.run_steps(2);
    let other = harness.bottommost_matching(By::new().label("walk_b.gtd"));
    assert!(!other.accesskit_node().is_disabled());
    other.click();
    harness.run_steps(2);

    let state = harness.state();
    let log = state.first_log().expect("the log stays loaded");
    let shared = state.shared.borrow();
    let other = shared
        .loaded_files
        .view()
        .entries()
        .last()
        .expect("recording B is loaded");
    assert_eq!(
        log.anchor_key().as_ref(),
        Some(&RecordingKey::of_loaded_recording(other))
    );
    assert_eq!(log.associated_recording(), Some(other.id()));
    assert_eq!(log.attachment(), None);
}

/// The recording's database entry is gone by the time the attach runs: the
/// failure is reported and the loaded log is untouched.
#[test]
fn attaching_to_a_recording_deleted_mid_session_reports_the_failure() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut harness = app_over_a_history_database(&db_path);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        ui_tests::recording_alongside_the_log("walk.gtd", 55.0),
    );
    let db_ref = stored_recording(&harness);
    drop_the_log(&mut harness);

    let mut db = Recordings::open_or_create(&db_path).expect("the database opens");
    db.delete_batch(std::slice::from_ref(&db_ref))
        .expect("the recording is deletable");
    drop(db);

    open_save_dialog(&mut harness);
    harness.run_steps(2);
    confirm(&mut harness);

    assert!(
        harness.step_until(|harness| harness.state().first_log().unwrap().save_error().is_some())
    );
    harness.state_mut().log_viewer.open = false;
    harness.run_steps(2);
    harness
        .get_by_label(&format!("Log saves {ICON_WARNING} 1"))
        .click();
    harness.run_steps(2);
    harness.get_by_label(&format!("{ICON_WARNING} Log save failed"));
    harness.get_by_label("Error details").click();
    harness.run_steps(2);
    let error = harness
        .state()
        .first_log()
        .unwrap()
        .save_error()
        .unwrap()
        .to_owned();
    harness.get_by_label(&error);
    assert_eq!(harness.state().logs.len(), 1);
    assert!(
        harness
            .state()
            .first_log()
            .is_some_and(|log| log.attachment().is_none()),
        "the log remains unsaved"
    );
}

#[rstest::rstest]
#[case::empty_stack(false)]
#[case::table_conditions(true)]
fn operator_only_edits_restore_from_the_attachment(#[case] add_conditions: bool) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);
    if add_conditions {
        for pattern in ["kernel", "systemd"] {
            ui_tests::add_log_filter_in(&mut harness, pattern);
            ui_tests::run_until_the_log_filter_scans_land(&mut harness);
        }
    }
    harness
        .get_by_label(&FilterGroupOperator::All.to_string())
        .click();
    harness.run_steps(2);
    harness.get_by_label(&FilterGroupOperator::Any.to_string());
    assert!(harness.step_until(|_| {
        stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| {
                entry
                    .attachment
                    .settings
                    .filters
                    .groups()
                    .first()
                    .expect("default group")
                    .operator
                    == StoredLogFilterOperator::Any
            })
    }));
    let expected = harness
        .state()
        .first_log()
        .unwrap()
        .filters()
        .to_stored_stack();
    let expected_visible = harness
        .state()
        .first_log()
        .unwrap()
        .filters()
        .visible_entries()
        .clone();
    let saved = stored_attachments(&db_path, &db_ref)
        .into_iter()
        .next()
        .expect("saved attachment");
    assert_eq!(saved.attachment.settings.filters, expected);
    unload_the_log(&mut harness);
    open_the_stored_log(&harness, &db_ref, saved.id);
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    ui_tests::run_until_the_log_filter_scans_land(&mut harness);
    let restored = harness.state().first_log().unwrap().filters();
    assert_eq!(restored.to_stored_stack(), expected);
    assert_eq!(*restored.visible_entries(), expected_visible);
    assert!(!restored.is_query_pending());
    assert!(
        harness
            .query_by_label(&FilterGroupOperator::Any.to_string())
            .is_some()
    );
    harness
        .get_by_label(&FilterGroupOperator::Any.to_string())
        .click();
    harness.run_steps(2);
    harness.get_by_label(&FilterGroupOperator::All.to_string());
    assert!(harness.step_until(|_| {
        stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| {
                entry
                    .attachment
                    .settings
                    .filters
                    .groups()
                    .first()
                    .expect("default group")
                    .operator
                    == StoredLogFilterOperator::All
            })
    }));
    let rewritten = stored_attachments(&db_path, &db_ref)
        .into_iter()
        .next()
        .expect("saved attachment");
    assert_eq!(rewritten.attachment.name, saved.attachment.name);
    assert_eq!(
        rewritten.attachment.content_hash,
        saved.attachment.content_hash
    );
    assert_eq!(
        rewritten.attachment.settings.year_reference,
        saved.attachment.settings.year_reference
    );
    assert_eq!(
        rewritten.attachment.settings.filters.chips(),
        expected.chips()
    );
}

#[rstest::rstest]
#[case::map_only(false)]
#[case::both_effects(true)]
fn grouped_filter_edits_restore_with_highlight_memberships_and_empty_groups(
    #[case] both_effects: bool,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);
    for pattern in ["kernel", "systemd"] {
        ui_tests::add_log_filter_in(&mut harness, pattern);
    }
    harness
        .get_by_label(&FilterGroupOperator::All.to_string())
        .click();
    harness.run_steps(2);
    harness.get_by_label(&FilterGroupOperator::Any.to_string());
    harness.run_steps(2);
    if both_effects {
        ui_tests::click_log_filter_effect_action(
            &mut harness,
            0,
            FilterEffect::Table,
            filters::ChipControl::OtherEffect,
        );
    } else {
        ui_tests::set_other_log_filter_effect_only(&mut harness, 0);
    }
    harness.run_steps(2);
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    ui_tests::add_log_filter_in(&mut harness, "timeout");
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    let group = harness
        .state()
        .first_log()
        .unwrap()
        .filters()
        .groups()
        .get(1)
        .unwrap()
        .id();
    ui_tests::open_log_filter_group_editor(&mut harness, group);
    ui_tests::run_until_the_log_filter_scans_land(&mut harness);
    let stack = harness.state().first_log().unwrap().filters();
    let expected = stack.to_stored_stack();
    let visible = stack.visible_entries().clone();
    assert_eq!(expected.groups().len(), 3);
    assert!(harness.step_until(|_| {
        stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| entry.attachment.settings.filters == expected)
    }));
    let saved = stored_attachments(&db_path, &db_ref)
        .into_iter()
        .next()
        .unwrap();
    unload_the_log(&mut harness);
    open_the_stored_log(&harness, &db_ref, saved.id);
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    ui_tests::run_until_the_log_filter_scans_land(&mut harness);
    let restored = harness.state().first_log().unwrap().filters();
    assert_eq!(restored.to_stored_stack(), expected);
    assert_eq!(*restored.visible_entries(), visible);
    assert!(!restored.is_query_pending());
    if both_effects {
        ui_tests::click_log_filter_effect_action(
            &mut harness,
            0,
            FilterEffect::Table,
            filters::ChipControl::OtherEffect,
        );
    } else {
        ui_tests::set_other_log_filter_effect_only(&mut harness, 0);
    }
    harness.run_steps(2);
    let restored = harness.state().first_log().unwrap().filters();
    assert_eq!(
        restored.chips().first().unwrap().group(),
        restored.groups().first().unwrap().id()
    );
    assert!(!restored.is_query_pending());
    let updated = restored.to_stored_stack();
    assert!(harness.step_until(|_| {
        stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| entry.attachment.settings.filters == updated)
    }));
    let rewritten = stored_attachments(&db_path, &db_ref)
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(rewritten.attachment.name, saved.attachment.name);
    assert_eq!(
        rewritten.attachment.content_hash,
        saved.attachment.content_hash
    );
    assert_eq!(
        rewritten.attachment.settings.year_reference,
        saved.attachment.settings.year_reference
    );
}

/// The stored stack is the chips, in the modes and colours they were in.
#[test]
fn the_stored_stack_holds_every_chips_mode_and_colour() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) = harness_over_a_recording_and_its_log(&db_path);
    attach_the_log(&mut harness, &db_path, &db_ref);

    for pattern in ["kernel", "rotated"] {
        ui_tests::add_log_filter_in(&mut harness, pattern);
        let index = harness.state().first_log().unwrap().filters().chips().len() - 1;
        ui_tests::set_other_log_filter_effect_only(&mut harness, index);
        ui_tests::run_until_the_log_filter_scans_land(&mut harness);
    }
    let expected = harness
        .state()
        .first_log()
        .unwrap()
        .filters()
        .to_stored_stack();
    assert!(
        harness.step_until(|_| stored_attachments(&db_path, &db_ref)
            .first()
            .is_some_and(|entry| entry.attachment.settings.filters == expected)),
        "both chips reached the stored attachment"
    );

    let stored = stored_attachments(&db_path, &db_ref);
    let filters = stored
        .first()
        .map(|entry| entry.attachment.settings.filters.clone())
        .unwrap_or_default();
    assert_eq!(
        filters
            .chips()
            .iter()
            .map(|filter| (
                FilterPattern::from(&filter.condition).text().to_owned(),
                filter.effects
            ))
            .collect::<Vec<_>>(),
        [
            (
                "kernel".to_owned(),
                StoredLogFilterEffects::Map {
                    enabled: true,
                    color_slot: 0
                }
            ),
            (
                "rotated".to_owned(),
                StoredLogFilterEffects::Map {
                    enabled: true,
                    color_slot: 1
                }
            ),
        ]
    );
}

#[rstest::rstest]
#[case(AttachedLogRequester::RecordingLoad)]
#[case(AttachedLogRequester::UserOpenedTheAttachment)]
fn identical_attachments_in_two_recordings_load_with_independent_sources_and_filters(
    #[case] requested_by: AttachedLogRequester,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (first_recording, first_attachment) = seed_a_recording_and_the_log_stored_with_it(&db_path);
    let bytes = gt_test_utils::synthetic_gtd_bytes(SyntheticGtdSpec {
        start: gt_test_utils::synthetic_log_start() + SignedDuration::from_hours(24),
        point_count: 600,
        step_secs: 1,
        start_lat_deg: 60.0,
        start_lon_deg: 12.0,
        lat_step_deg: 0.00005,
        lon_step_deg: 0.00008,
        heading_deg: 20.0,
        speed_kmh: 28.0,
        eph_m: 1.8,
        sats_seen: 14,
        sats_in_fix: 11,
    });
    let meta = gt_store::extract_meta(&bytes).expect("fixture metadata");
    let filters = StoredLogFilterStack::single_all_group(vec![StoredLogFilter {
        group_id: 0,
        condition: StoredLogFilterCondition::Message {
            text: "systemd".to_owned(),
            regex: false,
        },
        effects: StoredLogFilterEffects::Table { enabled: false },
    }]);
    let mut db = ui_tests::open_temporary_history_database(&db_path);
    let second_recording = db
        .insert(
            "drive.gtd",
            &meta,
            &[TrackRange {
                start: 0,
                end: meta.nav_point_count,
                state: TrackState::Live,
            }],
            loader::stored_segmentation_from_config(&SegmentationConfig::default()),
            &bytes,
        )
        .expect("second recording is stored");
    assert_ne!(first_recording, second_recording);
    let second_attachment = db
        .attach_log(
            &second_recording,
            &LogToAttach {
                name: FIXTURE_LOG_NAME,
                text: &fixture_log_text(FIXTURE_LOG_SEED),
                settings: StoredLogSettings {
                    association_window: None,
                    filters: filters.clone(),
                    year_reference: None,
                    year_resolution: StoredYearResolution::Infer,
                },
            },
        )
        .expect("second attachment is stored")
        .id;
    drop(db);
    let mut harness = app_over_a_history_database(&db_path);
    open_the_stored_log(&harness, &first_recording, first_attachment);
    test_util::harness::step_until_a_log_is_loaded(&mut harness);
    let first_id = harness
        .state()
        .logs
        .first_id()
        .expect("first log is loaded");
    let first_ref = LogAttachmentRef {
        recording: first_recording.clone(),
        id: first_attachment,
    };
    let second_ref = LogAttachmentRef {
        recording: second_recording.clone(),
        id: second_attachment,
    };
    let first_filters = harness
        .state()
        .logs
        .get_by_id(first_id)
        .expect("first log")
        .filters()
        .to_stored_stack();

    match requested_by {
        AttachedLogRequester::RecordingLoad | AttachedLogRequester::SessionHistoryRecording(_) => {
            restore_the_stored_attachment(&mut harness, &db_path, &second_recording)
        }
        AttachedLogRequester::UserOpenedTheAttachment => {
            open_the_stored_log(&harness, &second_recording, second_attachment);
            assert!(harness.step_until(|harness| harness.state().logs.len() == 2));
        }
    }

    assert_eq!(harness.state().logs.len(), 2);
    let second_id = harness
        .state()
        .logs
        .id_of_attachment(&second_ref)
        .expect("second attachment is loaded");
    assert_ne!(first_id, second_id);
    for (id, attachment, stored_filters) in [
        (first_id, &first_ref, &first_filters),
        (second_id, &second_ref, &filters),
    ] {
        let log = harness.state().logs.get_by_id(id).expect("saved log");
        assert_eq!(log.attachment(), Some(attachment));
        assert_eq!(
            log.anchor_key().as_ref(),
            Some(&RecordingKey::Stored(attachment.recording.clone()))
        );
        assert_eq!(log.filters().to_stored_stack(), *stored_filters);
        assert!(harness.state().logs.any_loaded_log_holds(attachment));
    }
    assert_eq!(
        harness.state().log_viewer.selected_log(),
        Some(match requested_by {
            AttachedLogRequester::RecordingLoad
            | AttachedLogRequester::SessionHistoryRecording(_) => {
                first_id
            }
            AttachedLogRequester::UserOpenedTheAttachment => second_id,
        })
    );
    harness.state_mut().toasts.dismiss_all_toasts();
    open_the_stored_log(&harness, &second_recording, second_attachment);
    assert!(harness.step_until(|harness| harness.state().toasts.len() == 1));
    assert_eq!(harness.state().logs.len(), 2);
    assert_eq!(harness.state().log_viewer.selected_log(), Some(second_id));

    let text = fixture_log_text(FIXTURE_LOG_SEED);
    let parsed = gt_logfile::parse_log(text.as_str().into(), gt_test_utils::synthetic_log_start())
        .expect("fixture log");
    harness
        .state_mut()
        .load_parsed_log(Some("loose.log".to_owned()), parsed, None);
    assert_eq!(harness.state().logs.len(), 3);
    let loose_id = harness
        .state()
        .log_viewer
        .selected_log()
        .expect("loose context");
    assert_ne!(loose_id, first_id);
    assert_ne!(loose_id, second_id);

    let app = harness.state_mut();
    app.logs
        .forget_attachment(&second_ref, &app.shared.borrow().loaded_files.view());
    harness.state_mut().toasts.dismiss_all_toasts();
    open_the_stored_log(&harness, &second_recording, second_attachment);
    assert!(harness.step_until(|harness| harness.state().logs.any_loaded_log_holds(&second_ref)));
    assert_eq!(harness.state().logs.len(), 4);
    let restored_id = harness
        .state()
        .logs
        .id_of_attachment(&second_ref)
        .expect("restored context");
    assert_ne!(restored_id, second_id);
    assert_eq!(
        harness
            .state()
            .logs
            .get_by_id(second_id)
            .expect("detached context")
            .filters()
            .to_stored_stack(),
        filters
    );
    assert_eq!(
        harness
            .state()
            .logs
            .get_by_id(restored_id)
            .expect("restored context")
            .filters()
            .to_stored_stack(),
        filters
    );
    assert_eq!(harness.state().log_viewer.selected_log(), Some(restored_id));
}

#[rstest::rstest]
#[case(None)]
#[case(Some(RecordingKey::Stored(DatabaseRef { identity: "other".to_owned(), group_name: "other".to_owned() })))]
fn a_saved_log_loads_separately_from_incompatible_loose_content(
    #[case] anchor: Option<RecordingKey>,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (recording, attachment_id) = seed_a_recording_and_the_log_stored_with_it(&db_path);
    let mut harness = app_over_a_history_database(&db_path);
    let text = fixture_log_text(FIXTURE_LOG_SEED);
    let parsed = gt_logfile::parse_log(text.as_str().into(), gt_test_utils::synthetic_log_start())
        .expect("fixture log");
    harness
        .state_mut()
        .load_parsed_log(Some("loose.log".to_owned()), parsed, None);
    let loose_id = harness
        .state()
        .logs
        .first_id()
        .expect("loose log is loaded");
    if let Some(key) = &anchor {
        let shared = harness.state().shared.clone();
        harness
            .state_mut()
            .logs
            .get_mut_by_id(loose_id)
            .expect("loose log")
            .anchor_to(key.clone(), &shared.borrow().loaded_files.view());
    }
    harness.state().history.open(recording.clone());
    test_util::harness::step_until_a_recording_is_loaded(&mut harness);
    assert!(harness.step_until(|harness| harness.state().logs.len() == 2));
    let loose = harness.state().logs.get_by_id(loose_id).expect("loose log");
    assert_eq!(loose.anchor_key().as_ref(), anchor.as_ref());
    assert_eq!(loose.attachment(), None);
    let attachment = LogAttachmentRef {
        recording,
        id: attachment_id,
    };
    let saved_id = harness
        .state()
        .logs
        .id_of_attachment(&attachment)
        .expect("saved log is loaded");
    assert_ne!(loose_id, saved_id);
    assert_eq!(harness.state().log_viewer.selected_log(), Some(loose_id));
    open_the_stored_log(&harness, &attachment.recording, attachment_id);
    assert!(
        harness
            .step_until(|harness| { harness.state().log_viewer.selected_log() == Some(saved_id) })
    );
    let entry = stored_attachments(&db_path, &attachment.recording)
        .into_iter()
        .next()
        .expect("saved attachment");
    let saved_filters = entry.attachment.settings.filters.clone();
    harness.state_mut().log_viewer.open_on_log(loose_id);

    harness
        .state_mut()
        .log_viewer_requests
        .open_association_dialog = Some(LogAssociationRequest::Save(loose_id));
    harness.state_mut().apply_log_viewer_requests();
    harness.run_steps(3);
    assert!(harness.step_until(|harness| {
        harness
            .query_by_label_contains("Saving reuses this attachment")
            .is_some()
    }));
    open_save_dialog(&mut harness);
    confirm(&mut harness);

    assert!(harness.step_until(|harness| {
        harness
            .state()
            .logs
            .get_by_id(loose_id)
            .unwrap()
            .save_error()
            .is_some()
    }));
    assert_eq!(harness.state().logs.len(), 2);
    assert_eq!(harness.state().log_viewer.selected_log(), Some(loose_id));
    assert_eq!(
        harness
            .state()
            .logs
            .get_by_id(loose_id)
            .expect("loose log")
            .attachment(),
        None
    );
    assert_eq!(
        harness
            .state()
            .logs
            .get_by_id(saved_id)
            .expect("saved log")
            .filters()
            .to_stored_stack(),
        saved_filters
    );
    assert_eq!(
        stored_attachments(&db_path, &attachment.recording)
            .first()
            .expect("saved attachment")
            .attachment
            .settings
            .filters,
        saved_filters
    );

    assert!(
        harness
            .state()
            .logs
            .get_by_id(loose_id)
            .unwrap()
            .save_error()
            .unwrap()
            .contains("Unload that log")
    );
    let desired = harness
        .state()
        .logs
        .get_by_id(loose_id)
        .unwrap()
        .settings_snapshot();
    harness.state_mut().logs.remove_by_id(saved_id);
    harness.state_mut().log_viewer_requests.retry_save = Some(loose_id);
    harness.state_mut().apply_log_viewer_requests();
    assert!(harness.step_until(|harness| {
        harness
            .state()
            .logs
            .get_by_id(loose_id)
            .unwrap()
            .attachment()
            .is_some()
            && harness
                .state()
                .logs
                .get_by_id(loose_id)
                .unwrap()
                .settings_save_status(WriteAccess::Owner)
                == AttachmentSettingsStatus::Saved
    }));
    assert_eq!(
        stored_attachments(&db_path, &attachment.recording)
            .first()
            .unwrap()
            .attachment
            .settings,
        desired
    );
}

#[rstest::rstest]
#[case::ask(InitialPositionSourcePolicy::Ask)]
#[case::automatic(InitialPositionSourcePolicy::AutomaticallyUseUnambiguous)]
fn date_resolution_preserves_applied_dates_when_position_selection_is_deferred(
    #[case] policy: InitialPositionSourcePolicy,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut harness = app_over_a_history_database(&dir.path().join("history.h5"));
    harness.state_mut().initial_position_source_policy = policy;
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        recording_alongside_the_unresolved_years_log(),
    );
    drop_the_log_with_unresolved_years(&mut harness);
    apply_the_year_of_the_last_line(&mut harness, 2026);
    let range = harness.state().first_log().unwrap().entry_time_range();
    if policy == InitialPositionSourcePolicy::Ask {
        assert!(dialog_is_open(&harness));
        harness.get_by_label("Dates applied");
        harness.get_by_label("Later").click();
        harness.run_steps(3);
        assert!(
            harness
                .get_by_label("Log table")
                .accesskit_node()
                .is_focused()
        );
        assert_eq!(shown_log_target(&harness), None);
    } else {
        assert!(shown_log_target(&harness).is_some());
    }
    assert!(!dialog_is_open(&harness));
    assert_eq!(
        harness.state().first_log().unwrap().entry_time_range(),
        range
    );
    assert_eq!(
        harness
            .state()
            .first_log()
            .unwrap()
            .parsed()
            .year_resolution(),
        YearResolution::PlaceLastEntryInYear(2026)
    );
}

fn recording_bytes_with_bundled_logs(bundled_logs: &[(&str, &str)]) -> Vec<u8> {
    let start = gt_test_utils::synthetic_log_start();
    let mut recorder = NavFileBuilder::new().open();
    for second in 0..600_i64 {
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Receiver(
                    start + SignedDuration::from_secs(second),
                ))
                .lat(Angle::degrees(55.0 + 0.00005 * second as f64))
                .lon(Angle::degrees(12.0 + 0.00008 * second as f64))
                .heading(Angle::degrees(20.0))
                .build(),
        );
    }
    for (name, text) in bundled_logs {
        recorder.add_bundled_log(BundledLog::new(*name, *text).expect("valid bundled log"));
    }
    let mut bytes = Vec::new();
    recorder
        .finish()
        .expect("finish nav file")
        .write(&mut bytes)
        .expect("write gtd");
    bytes
}

#[test]
fn bundled_logs_auto_anchor_without_dialog_and_unload_with_recording() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut harness = app_over_a_history_database(&dir.path().join("geotrace.h5"));
    harness.state_mut().initial_position_source_policy = InitialPositionSourcePolicy::Ask;

    let log_text = fixture_log_text(FIXTURE_LOG_SEED);
    let gtd_bytes = recording_bytes_with_bundled_logs(&[(FIXTURE_LOG_NAME, &log_text)]);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        TestDroppedFile::bytes(gtd_bytes, "bundled.gtd"),
    );
    harness.run_steps(3);

    let recording_id = harness
        .state()
        .shared
        .borrow()
        .loaded_files
        .view()
        .get(0)
        .expect("the recording loaded")
        .id();
    assert_eq!(harness.state().logs.len(), 1);
    assert!(!dialog_is_open(&harness));
    assert!(!harness.state().log_viewer.open);
    assert_eq!(harness.state().log_viewer.restored_logs.count(), 1);
    assert!(harness.state().log_viewer.restored_logs.is_pulsing());
    harness.get_by_label(format!("{ICON_ARTICLE} 1").as_str());

    let log = harness.state().first_log().expect("bundled log loaded");
    assert_eq!(log.name(), FIXTURE_LOG_NAME);
    assert_eq!(log.context_origin(), LogContextOrigin::Bundled);
    assert_eq!(log.associated_recording(), Some(recording_id));
    assert!(log.associated_entry_count() > 0);

    harness.state_mut().shared.borrow_mut().tree.pending_unload =
        Some(vec![NodeKey::File(FileIdx::new(0))]);
    harness.run_steps(3);

    assert!(harness.state().shared.borrow().loaded_files.is_empty());
    assert!(harness.state().logs.is_empty());
    assert_eq!(harness.state().log_viewer.restored_logs.count(), 0);
}

fn store_bundled_recording_with_matching_attachment(
    db_path: &Path,
    filters: StoredLogFilterStack,
) -> (Harness<'static, App>, DatabaseRef) {
    let mut harness = app_over_a_history_database(db_path);
    harness.state_mut().initial_position_source_policy = InitialPositionSourcePolicy::Ask;

    let log_text = fixture_log_text(FIXTURE_LOG_SEED);
    let gtd_bytes = recording_bytes_with_bundled_logs(&[(FIXTURE_LOG_NAME, &log_text)]);
    test_util::harness::drop_file_and_wait_for_load(
        &mut harness,
        TestDroppedFile::bytes(gtd_bytes, "bundled.gtd"),
    );
    harness.run_steps(3);
    let db_ref = stored_recording(&harness);
    Recordings::open_or_create(db_path)
        .expect("open db")
        .attach_log(
            &db_ref,
            &LogToAttach {
                name: FIXTURE_LOG_NAME,
                text: &log_text,
                settings: StoredLogSettings {
                    association_window: None,
                    filters,
                    year_reference: None,
                    year_resolution: StoredYearResolution::Infer,
                },
            },
        )
        .expect("attach matching log");

    harness.state_mut().shared.borrow_mut().tree.pending_unload =
        Some(vec![NodeKey::File(FileIdx::new(0))]);
    harness.run_steps(3);
    assert!(harness.state().shared.borrow().loaded_files.is_empty());
    assert!(harness.state().logs.is_empty());
    (harness, db_ref)
}

#[test]
fn bundled_log_deduplicates_with_history_attachment_when_restored_after_recording() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let saved_filters = StoredLogFilterStack::single_all_group(vec![StoredLogFilter {
        group_id: 0,
        condition: StoredLogFilterCondition::Message {
            text: "kernel".to_owned(),
            regex: false,
        },
        effects: StoredLogFilterEffects::Map {
            enabled: true,
            color_slot: 0,
        },
    }]);
    let (mut harness, db_ref) =
        store_bundled_recording_with_matching_attachment(&db_path, saved_filters);

    harness.state().history.open(db_ref.clone());
    assert!(
        harness.step_until(|harness| {
            !harness.state().shared.borrow().loaded_files.is_empty()
                && harness
                    .state()
                    .first_log()
                    .is_some_and(|log| log.attachment().is_some())
        }),
        "the recording reopened and the stored attachment restored over the bundled log"
    );
    harness.run_steps(4);

    assert_eq!(harness.state().logs.len(), 1);
    assert!(!dialog_is_open(&harness));
    assert!(!harness.state().log_viewer.open);
    assert_eq!(harness.state().log_viewer.restored_logs.count(), 1);
    let log = harness.state().first_log().expect("single loaded log");
    assert_eq!(
        log.attachment().map(|attachment| &attachment.recording),
        Some(&db_ref)
    );
    assert_eq!(log.filters().chips().len(), 1);
    assert!(log.associated_recording().is_some());
}

#[test]
fn bundled_log_deduplicates_with_already_loaded_history_attachment() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let (mut harness, db_ref) =
        store_bundled_recording_with_matching_attachment(&db_path, StoredLogFilterStack::default());

    restore_the_stored_attachment(&mut harness, &db_path, &db_ref);
    assert_eq!(harness.state().logs.len(), 1);
    assert!(harness.state().first_log().unwrap().attachment().is_some());

    harness.state().history.open(db_ref);
    assert!(
        harness.step_until(|harness| !harness.state().shared.borrow().loaded_files.is_empty()),
        "the recording reopened from history"
    );
    harness.run_steps(4);

    assert_eq!(harness.state().logs.len(), 1);
    assert!(!dialog_is_open(&harness));
    let log = harness.state().first_log().expect("single loaded log");
    assert!(log.attachment().is_some());
    assert!(log.associated_recording().is_some());
}

/// The seed [`drop_the_log`] writes its lines from.
const FIXTURE_LOG_SEED: u64 = 7;

/// The name the fixture log is loaded and stored under.
const FIXTURE_LOG_NAME: &str = "navsyncd.log";
