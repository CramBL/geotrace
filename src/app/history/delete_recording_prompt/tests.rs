use egui_kittest::kittest::{NodeT as _, Queryable as _};
use gt_pending_writes::WriteAccess;
use gt_store::{DatabaseRef, NavPointTimeRange, RecordingEntry};
use gt_test_utils::{By, HarnessInteraction as _, TestHarness};
use rstest::rstest;
use uuid::Builder;

use super::{
    DELETE_RECORDING_CONFIRM_LABEL, DELETE_RECORDING_WINDOW_TITLE, DeleteRecordingChoice,
    DeleteRecordingPrompt, DeleteRecordingResolution, DeleteRecordingTarget,
};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;
use crate::app::test_util::listing;

fn timed_entry(identity: &str, group_seed: u128, start_us: i64) -> RecordingEntry {
    let mut entry = listing::entry_with_identity(identity);
    entry.db_ref.group_name = format!(
        "rec_{}",
        Builder::from_random_bytes(group_seed.to_be_bytes()).into_uuid()
    );
    entry.meta.time_range = NavPointTimeRange::covering(&[start_us, start_us + 60_000_000]);
    entry.meta.nav_point_count = 42;
    entry
}

#[test]
fn opening_in_read_only_mode_stays_closed() {
    let entry = timed_entry("auto:ride.gtd", 1, 1_715_351_520_000_000);
    let mut prompt = DeleteRecordingPrompt::default();

    prompt.open(
        DeleteRecordingTarget::from_entry(&entry),
        WriteAccess::ReadOnly,
    );

    assert_eq!(prompt, DeleteRecordingPrompt::Closed);
    assert!(!prompt.is_up());
}

#[rstest]
#[case::confirm(DeleteRecordingChoice::Delete, true)]
#[case::dismiss(DeleteRecordingChoice::Dismiss, false)]
fn recording_choice_closes_prompt_and_returns_target_only_on_delete(
    #[case] choice: DeleteRecordingChoice,
    #[case] expects_target: bool,
) {
    let entry = timed_entry("auto:ride.gtd", 1, 1_715_351_520_000_000);
    let expected = expects_target.then(|| entry.db_ref.clone());
    let mut prompt = DeleteRecordingPrompt::default();
    prompt.open(
        DeleteRecordingTarget::from_entry(&entry),
        WriteAccess::Owner,
    );

    assert_eq!(prompt.record_choice(choice), expected);
    assert!(!prompt.is_up());
    assert_eq!(prompt.record_choice(DeleteRecordingChoice::Delete), None);
}

#[test]
fn unchanged_listing_updates_and_reordering_preserve_confirming_state() {
    let target = timed_entry("auto:ride.gtd", 1, 1_715_351_520_000_000);
    let snapshot = DeleteRecordingTarget::from_entry(&target);
    let other = timed_entry("auto:walk.gtd", 2, 1_715_437_920_000_000);
    let mut prompt = DeleteRecordingPrompt::default();
    prompt.open(snapshot.clone(), WriteAccess::Owner);

    prompt.reconcile_listing(&[other, target]);

    assert_eq!(prompt, DeleteRecordingPrompt::Confirming(snapshot));
}

enum StaleUpdate {
    AttachedLogsChanged,
    MetaChanged,
    Missing,
    ReadOnly,
    Renamed,
}

#[rstest]
#[case::missing(StaleUpdate::Missing, DeleteRecordingResolution::Missing)]
#[case::renamed(StaleUpdate::Renamed, DeleteRecordingResolution::Changed)]
#[case::meta_changed(StaleUpdate::MetaChanged, DeleteRecordingResolution::Changed)]
#[case::logs_changed(StaleUpdate::AttachedLogsChanged, DeleteRecordingResolution::Changed)]
#[case::read_only(StaleUpdate::ReadOnly, DeleteRecordingResolution::ReadOnly)]
fn stale_updates_resolve_prompt_monotonically_and_block_deletion(
    #[case] update: StaleUpdate,
    #[case] expected_reason: DeleteRecordingResolution,
) {
    let make_target = || timed_entry("auto:ride.gtd", 10, 1_715_351_520_000_000);
    let target_snapshot = DeleteRecordingTarget::from_entry(&make_target());
    let mut prompt = DeleteRecordingPrompt::default();
    prompt.open(target_snapshot.clone(), WriteAccess::Owner);

    match update {
        StaleUpdate::Missing => {
            let unrelated = timed_entry("auto:other.gtd", 11, 1_715_400_000_000_000);
            prompt.reconcile_listing(&[unrelated]);
        }
        StaleUpdate::Renamed => {
            let mut renamed = make_target();
            renamed.db_ref.identity = "commute".to_owned();
            prompt.reconcile_listing(&[renamed]);
        }
        StaleUpdate::MetaChanged => {
            let mut mutated = make_target();
            mutated.meta.nav_point_count = 99;
            prompt.reconcile_listing(&[mutated]);
        }
        StaleUpdate::AttachedLogsChanged => {
            prompt.reconcile_listing(&[listing::with_stored_logs(make_target(), 1)]);
        }
        StaleUpdate::ReadOnly => {
            prompt.reconcile_write_access(WriteAccess::ReadOnly);
        }
    }

    assert_eq!(
        prompt,
        DeleteRecordingPrompt::Resolved {
            target: target_snapshot.clone(),
            reason: expected_reason,
        }
    );

    // Restoring the original entry and write access keeps the resolved state.
    prompt.reconcile_write_access(WriteAccess::Owner);
    prompt.reconcile_listing(&[make_target()]);
    assert_eq!(
        prompt,
        DeleteRecordingPrompt::Resolved {
            target: target_snapshot,
            reason: expected_reason,
        }
    );
    assert_eq!(prompt.record_choice(DeleteRecordingChoice::Delete), None);
}

struct PromptUnderTest {
    prompt: DeleteRecordingPrompt,
    listing: Option<Vec<RecordingEntry>>,
    write_access: WriteAccess,
    deleted: Vec<DatabaseRef>,
}

fn prompt_ui(ui: &mut egui::Ui, state: &mut PromptUnderTest) {
    if let Some(target) = state
        .prompt
        .show(ui.ctx(), state.listing.as_deref(), state.write_access)
    {
        state.deleted.push(target);
    }
}

fn open_prompt_harness(entry: RecordingEntry) -> TestHarness<'static, PromptUnderTest> {
    let mut prompt = DeleteRecordingPrompt::default();
    prompt.open(
        DeleteRecordingTarget::from_entry(&entry),
        WriteAccess::Owner,
    );
    let mut harness = TestHarness::builder().size(VIEWPORT).ui_state(
        prompt_ui,
        PromptUnderTest {
            prompt,
            listing: Some(vec![entry]),
            write_access: WriteAccess::Owner,
            deleted: Vec::new(),
        },
    );
    harness.inner.run_steps(4);
    harness
}

#[rstest]
#[case::without_logs(0, "any attached logs")]
#[case::with_two_logs(2, "its 2 attached logs")]
fn confirmation_dialog_identifies_recording_and_dispatches_once_on_confirm(
    #[case] attached_logs: usize,
    #[case] expected_logs_phrase: &str,
) {
    let entry = listing::with_stored_logs(
        timed_entry("auto:ride.gtd", 20, 1_715_351_520_000_000),
        attached_logs,
    );
    let expected_ref = entry.db_ref.clone();
    let mut harness = open_prompt_harness(entry);

    harness.inner.get_by_label(DELETE_RECORDING_WINDOW_TITLE);
    harness.inner.get_by_label("ride.gtd");
    harness.inner.get_by_label("2024-05-10 14:32 UTC");
    harness.inner.get_by_label_contains(expected_logs_phrase);
    harness
        .inner
        .get_by_label_contains("Original source files and the loaded workspace remain intact.");

    harness
        .inner
        .get(By::new().label(DELETE_RECORDING_CONFIRM_LABEL))
        .click();
    harness.inner.run_steps(2);

    assert_eq!(harness.state().deleted, vec![expected_ref]);
    assert!(!harness.state().prompt.is_up());
}

#[test]
fn resolved_dialog_disables_confirm_shows_reason_and_closes_on_dismiss() {
    let entry = timed_entry("auto:ride.gtd", 30, 1_715_351_520_000_000);
    let mut harness = open_prompt_harness(entry);

    harness.state_mut().write_access = WriteAccess::ReadOnly;
    harness.inner.run_steps(3);

    let confirm = harness.inner.get_by_label(DELETE_RECORDING_CONFIRM_LABEL);
    assert!(confirm.accesskit_node().is_disabled());
    let confirm_center = confirm.rect().center();
    harness.inner.hover_at_and_settle(confirm_center, 3);
    harness
        .inner
        .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);

    harness.inner.get_by_label("Close").click();
    harness.inner.run_steps(2);
    assert!(!harness.state().prompt.is_up());
    assert!(harness.state().deleted.is_empty());
}

#[test]
fn confirmation_dialog_shows_title_alongside_stripped_identity_and_raw_ref_on_hover() {
    let mut entry = timed_entry("auto:survey-2026.gtd", 40, 1_715_351_520_000_000);
    entry.title = Some("Harbor survey".to_owned());
    let expected_raw_ref = entry.db_ref.to_string();
    let mut harness = open_prompt_harness(entry);

    harness.inner.get_by_label("Title");
    let title_center = harness.inner.get_by_label("Harbor survey").rect().center();
    harness.inner.get_by_label("Identity");
    harness.inner.get_by_label("survey-2026.gtd");
    harness.inner.get_by_label("Start time");
    harness.inner.get_by_label("2024-05-10 14:32 UTC");
    assert!(
        harness
            .inner
            .query_by_label_contains(&expected_raw_ref)
            .is_none()
    );

    harness.inner.hover_at_and_settle(title_center, 3);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.inner.get_by_label(&expected_raw_ref);
}

const VIEWPORT: egui::Vec2 = egui::vec2(800.0, 600.0);
