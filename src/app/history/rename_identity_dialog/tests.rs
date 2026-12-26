use egui::{Event, Key, Role};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use gt_pending_writes::WriteAccess;
use gt_store::{DatabaseRef, RecordingEntry};
use gt_test_utils::{HarnessInteraction as _, TestHarness};
use rstest::rstest;

use super::{
    MERGE_IDENTITIES_CONFIRM_LABEL, NEW_IDENTITY_FIELD_LABEL, ParsedIdentityRename,
    RENAME_IDENTITY_CONFIRM_LABEL, RENAME_IDENTITY_WINDOW_TITLE, RENAME_PENDING_CANCEL_HOVER,
    RenameDialogOutcome, RenameDraftIssue, RenameIdentityAnchor, RenameIdentityDialog,
    RenameIdentityFrame, RenameLifecycle,
};
use crate::app::history_db::{HistoryWorker, RenameIdentityRequestId};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;
use crate::app::test_util::listing;

fn entry(identity: &str, group_name: &str) -> RecordingEntry {
    let mut entry = listing::entry_with_identity(identity);
    entry.db_ref.group_name = group_name.to_owned();
    entry
}

#[rstest]
#[case::trimmed_new_destination("auto:ride.gtd", "  commute  ", Ok("commute"))]
#[case::empty_draft("auto:ride.gtd", "", Err(RenameDraftIssue::Empty))]
#[case::whitespace_only_draft("auto:ride.gtd", "   \t  ", Err(RenameDraftIssue::Empty))]
#[case::unchanged_auto_display_form("auto:ride.gtd", "ride.gtd", Err(RenameDraftIssue::Unchanged))]
#[case::unchanged_auto_display_form_padded(
    "auto:ride.gtd",
    "  ride.gtd  ",
    Err(RenameDraftIssue::Unchanged)
)]
#[case::unchanged_auto_raw_key("auto:ride.gtd", "auto:ride.gtd", Err(RenameDraftIssue::Unchanged))]
#[case::unchanged_explicit_key("commute", "commute", Err(RenameDraftIssue::Unchanged))]
#[case::case_change_is_distinct("Alpha", "alpha", Ok("alpha"))]
#[case::unicode_preserved("commute", "東京/2026 Café", Ok("東京/2026 Café"))]
#[case::path_like_preserved("auto:ride.gtd", "trips/2026/day1", Ok("trips/2026/day1"))]
fn parse_destination_trims_rejects_empty_and_preserves_exact_identity(
    #[case] source: &str,
    #[case] draft: &str,
    #[case] expected: Result<&str, RenameDraftIssue>,
) {
    let anchor = RenameIdentityAnchor::from_recording(DatabaseRef {
        identity: source.to_owned(),
        group_name: "rec_1".to_owned(),
    });
    let expected = expected.map(|destination| ParsedIdentityRename {
        source: source.to_owned(),
        destination: destination.to_owned(),
    });
    assert_eq!(anchor.parse_destination(draft), expected);
}

struct DialogUnderTest {
    dialog: RenameIdentityDialog,
    entries: Vec<RecordingEntry>,
    visible_affected_count: Option<usize>,
    worker: HistoryWorker,
    write_access: WriteAccess,
    cancelled_count: usize,
}

fn dialog_ui(ui: &mut egui::Ui, state: &mut DialogUnderTest) {
    let outcome = state.dialog.show(
        ui.ctx(),
        RenameIdentityFrame {
            complete_entries: Some(&state.entries),
            visible_affected_count: state.visible_affected_count,
            worker: &state.worker,
            write_access: state.write_access,
        },
    );
    if outcome == RenameDialogOutcome::Cancelled {
        state.cancelled_count += 1;
    }
}

fn open_dialog_harness(
    entries: Vec<RecordingEntry>,
    visible_affected_count: usize,
) -> TestHarness<'static, DialogUnderTest> {
    let target = entries[0].db_ref.clone();
    let mut dialog = RenameIdentityDialog::default();
    dialog.open(target, &entries, visible_affected_count, WriteAccess::Owner);
    let mut harness = TestHarness::builder().size(VIEWPORT).ui_state(
        dialog_ui,
        DialogUnderTest {
            dialog,
            entries,
            visible_affected_count: Some(visible_affected_count),
            worker: HistoryWorker::disabled(),
            write_access: WriteAccess::Owner,
            cancelled_count: 0,
        },
    );
    harness.inner.run_steps(4);
    harness
}

#[rstest]
#[case::case_sensitive_non_match("alpha", false, 0)]
#[case::case_sensitive_exact_match("Alpha", true, 2)]
#[case::unicode_non_match("Cafe", false, 0)]
#[case::unicode_exact_match("Café", true, 1)]
#[case::path_like_exact_match("trips/2026/day1", true, 1)]
#[case::display_name_only_not_merge("ride.gtd", false, 0)]
#[case::exact_auto_key_matches("auto:ride.gtd", true, 1)]
fn merge_detection_matches_exact_stored_identities(
    #[case] typed_destination: &str,
    #[case] expects_merge: bool,
    #[case] expected_existing_count: usize,
) {
    let entries = vec![
        entry("source/run", "rec_1"),
        entry("source/run", "rec_2"),
        entry("source/run", "rec_3"),
        entry("Alpha", "rec_4"),
        entry("Alpha", "rec_5"),
        entry("Café", "rec_6"),
        entry("trips/2026/day1", "rec_7"),
        entry("auto:ride.gtd", "rec_8"),
    ];
    let mut harness = open_dialog_harness(entries, 1);

    let dialog = harness
        .inner
        .get_by_role_and_label(Role::Window, RENAME_IDENTITY_WINDOW_TITLE);
    dialog.get_by_label("source/run");
    dialog.get_by_label("3 recordings in history (2 hidden by filters)");

    harness.state_mut().dialog.session.as_mut().unwrap().draft = format!("  {typed_destination}  ");
    harness.inner.run_steps(3);

    if expects_merge {
        let confirm = harness.inner.get_by_label(MERGE_IDENTITIES_CONFIRM_LABEL);
        assert!(!confirm.accesskit_node().is_disabled());
        let rec_word = gt_fmt::pluralize(expected_existing_count, "recording", "recordings");
        harness.inner.get_by_label_contains(
            format!("Matches existing identity \"{typed_destination}\" ({expected_existing_count} {rec_word}).")
                .as_str(),
        );
        harness
            .inner
            .get_by_label_contains("Confirming merges 3 recordings into it.");
    } else {
        let confirm = harness
            .inner
            .get_by_role_and_label(Role::Button, RENAME_IDENTITY_CONFIRM_LABEL);
        assert!(!confirm.accesskit_node().is_disabled());
        assert!(
            harness
                .inner
                .query_by_role_and_label(Role::Button, MERGE_IDENTITIES_CONFIRM_LABEL)
                .is_none()
        );
    }
}

#[test]
fn unchanged_and_empty_drafts_do_not_submit_and_escape_cancels() {
    let entries = vec![entry("auto:ride.gtd", "rec_1")];
    let mut harness = open_dialog_harness(entries, 1);

    let confirm = harness
        .inner
        .get_by_role_and_label(Role::Button, RENAME_IDENTITY_CONFIRM_LABEL);
    assert!(confirm.accesskit_node().is_disabled());
    assert_eq!(
        harness
            .inner
            .get_by_label(NEW_IDENTITY_FIELD_LABEL)
            .accesskit_node()
            .value(),
        Some("ride.gtd".to_owned())
    );

    harness.inner.key_press(Key::Enter);
    harness.inner.run_steps(2);
    assert!(harness.state().dialog.is_up());
    assert_eq!(
        harness.state().dialog.session.as_ref().unwrap().lifecycle,
        RenameLifecycle::Editing
    );

    harness.state_mut().dialog.session.as_mut().unwrap().draft = "   ".to_owned();
    harness.inner.run_steps(2);
    assert!(
        harness
            .inner
            .get_by_role_and_label(Role::Button, RENAME_IDENTITY_CONFIRM_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    harness.inner.key_press(Key::Enter);
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().dialog.session.as_ref().unwrap().lifecycle,
        RenameLifecycle::Editing
    );

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(2);
    assert!(!harness.state().dialog.is_up());
    assert_eq!(harness.state().cancelled_count, 1);
}

#[test]
fn unavailable_worker_and_stale_replies_keep_draft_and_correlate_requests() {
    let entries = vec![entry("auto:ride.gtd", "rec_1")];
    let mut harness = open_dialog_harness(entries, 1);
    harness.inner.event(Event::Text(" v2".to_owned()));
    harness.inner.run_steps(2);

    harness.inner.key_press(Key::Enter);
    harness.inner.run_steps(2);
    assert!(harness.state().dialog.is_up());
    assert_eq!(
        harness.state().dialog.session.as_ref().unwrap().draft,
        "ride.gtd v2"
    );
    harness
        .inner
        .get_by_label_contains("Rename failed: History database is unavailable");

    let stale_request = RenameIdentityRequestId::for_test(harness.state().dialog.generation);
    let current_gen = harness.state().dialog.generation.next();
    let active_request = RenameIdentityRequestId::for_test(current_gen);
    harness.state_mut().dialog.generation = current_gen;
    harness
        .state_mut()
        .dialog
        .session
        .as_mut()
        .unwrap()
        .lifecycle = RenameLifecycle::Pending {
        request: active_request,
        submitted: ParsedIdentityRename {
            source: "auto:ride.gtd".to_owned(),
            destination: "ride.gtd v2".to_owned(),
        },
        merging: false,
    };
    harness.inner.run_steps(2);
    harness
        .inner
        .get_by_label_contains("Renaming to \"ride.gtd v2\"");
    assert!(
        harness
            .inner
            .get_by_role_and_label(Role::Button, RENAME_IDENTITY_CONFIRM_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    let pending_input = harness.inner.get_by_label(NEW_IDENTITY_FIELD_LABEL);
    assert!(pending_input.accesskit_node().is_disabled());
    let pending_input_center = pending_input.rect().center();
    harness.inner.hover_at_and_settle(pending_input_center, 3);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness
        .inner
        .get_by_label_contains("Identity rename is in progress");

    let cancel_center = {
        let cancel = harness.inner.get_by_role_and_label(Role::Button, "Cancel");
        assert!(cancel.accesskit_node().is_disabled());
        cancel.rect().center()
    };
    harness.inner.hover_at_and_settle(cancel_center, 3);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.inner.get_by_label(RENAME_PENDING_CANCEL_HOVER);

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(2);
    assert!(harness.state().dialog.is_up());
    assert_eq!(harness.state().cancelled_count, 0);
    assert_eq!(
        harness.state().dialog.session.as_ref().unwrap().draft,
        "ride.gtd v2"
    );

    assert!(
        !harness
            .state_mut()
            .dialog
            .finish_request(stale_request, Ok(()))
    );
    assert!(harness.state().dialog.is_up());

    assert!(
        !harness
            .state_mut()
            .dialog
            .finish_request(active_request, Err("conflict in destination".to_owned()))
    );
    harness.inner.run_steps(2);
    harness
        .inner
        .get_by_label_contains("Rename failed: conflict in destination");
    assert_eq!(
        harness.state().dialog.session.as_ref().unwrap().draft,
        "ride.gtd v2"
    );

    harness
        .state_mut()
        .dialog
        .session
        .as_mut()
        .unwrap()
        .lifecycle = RenameLifecycle::Pending {
        request: active_request,
        submitted: ParsedIdentityRename {
            source: "auto:ride.gtd".to_owned(),
            destination: "ride.gtd v2".to_owned(),
        },
        merging: false,
    };
    harness
        .state_mut()
        .dialog
        .fail_pending("History database was replaced".to_owned());
    harness.inner.run_steps(2);
    harness
        .inner
        .get_by_label_contains("Rename failed: History database was replaced");

    harness.inner.hover_at_and_settle(egui::pos2(0.0, 0.0), 2);
    harness.state_mut().write_access = WriteAccess::ReadOnly;
    harness.inner.run_steps(2);
    let confirm = harness
        .inner
        .get_by_role_and_label(Role::Button, RENAME_IDENTITY_CONFIRM_LABEL);
    assert!(confirm.accesskit_node().is_disabled());
    harness
        .inner
        .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);
    harness.inner.get_by_label("Close").click();
    harness.inner.run_steps(2);
    assert!(!harness.state().dialog.is_up());
}

const VIEWPORT: egui::Vec2 = egui::vec2(800.0, 600.0);
