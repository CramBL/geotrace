//! The viewer driven on its own: the rows the table draws for one log, what a
//! row click requests of the map, and the footer's association controls.

use std::path::PathBuf;
use std::sync::Arc;

use egui::accesskit::{Role, Toggled};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use egui_phosphor::regular::PAPERCLIP as ICON_PAPERCLIP;
use gt_loaded_files::{FileHistory, LoadedFiles, RecordingLoadOrigin, RecordingNames};
use gt_log_view::{
    FilterEffect, FilterGroupId, FilterGroupOperator, FilterScope, LayerColorSlot, LiveFilterDraft,
    LoadedLog, LoadedLogs, LogAttachmentRef, SessionLogAttachments,
};
use gt_logfile::{LogLevelKind, RecordingAssociationIndex, YearResolution};
use gt_pending_writes::WriteAccess;
use gt_store::{StoredLogSettings, StoredYearResolution};
use gt_test_utils::window_fit::{
    CRAMPED_VIEWPORT, NARROW_VIEWPORT, OVERSIZED_ROW_COUNT, SHORT_VIEWPORT,
};
use gt_test_utils::{
    AuditedWindow, By, ControlLabel, HarnessInteraction as _, TestHarness,
    WindowFitAssertions as _, snapshot_harness,
};
use gt_track_builder::{FileMeta, SegmentationConfig};
use gt_types::{AssociationWindow, FileSource, Latitude, Longitude};
use gt_ui_theme::EM_DASH;
use gt_ui_types::{LoadedLogId, LogMatchColor, LogMatchGlyph, LogMatchHover, LogMatches};
use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use strum::IntoEnumIterator as _;

use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

use super::{
    AssociationWindowUnit, InspectorSection, LOG_VIEWER_TITLE, LogViewerContext, LogViewerRequests,
    LogViewerState, LogViewerWindow, YearsToResolve, filters, line_table, log_list,
    source_navigation_ui, unresolved_years,
};

impl LogViewerWindow {
    pub(super) fn active_state_mut(&mut self) -> &mut LogViewerState {
        let selected = self.selected.expect("a fixture log is selected");
        self.log_state_mut(selected)
    }

    pub(super) fn active_state(&self) -> &LogViewerState {
        let selected = self.selected.expect("a fixture log is selected");
        self.log_states
            .get(&selected)
            .expect("the fixture log has viewer state")
    }
}

fn log_start() -> Timestamp {
    Offset::UTC
        .to_timestamp(Date::constant(2026, 5, 29).at(18, 48, 25, 0))
        .expect("valid timestamp")
}

struct ViewerState {
    viewer: LogViewerWindow,
    logs: LoadedLogs,
    recordings: LoadedFiles,
    /// What the loaded recordings hold in history, as a recording load lists
    /// it.
    attachments: SessionLogAttachments,
    map_center: Option<(f64, f64)>,
    log_hover: LogMatchHover,
    /// The hexagon the map was clicked on, which the viewer opens on.
    clicked_glyph: Option<LogMatchGlyph>,
    requests: LogViewerRequests,
    /// What the session may write, which is what grays the attachment
    /// controls.
    write_access: WriteAccess,
    /// Whether the recordings database is open, which is what grays the
    /// footer's "Load recording".
    history_available: bool,
}

impl ViewerState {
    fn map_matches(&mut self) -> &LogMatches {
        let names = RecordingNames::resolve(self.recordings.view(), "{filename}");
        self.logs.map_matches(self.recordings.view(), &names)
    }

    fn shown_log(&self) -> Option<&LoadedLog> {
        self.viewer
            .selected_log()
            .and_then(|id| self.logs.get_by_id(id))
    }

    /// The log that loaded first, which every single-log fixture is.
    fn first_loaded_log(&self) -> LoadedLogId {
        self.logs.first_id().expect("a fixture log is loaded")
    }
}

/// A log of `count` entries, one per second from [`log_start`].
fn long_log(count: usize) -> String {
    (0..count)
        .map(|second| {
            format!(
                "{} navsyncd: entry {second}\n",
                (log_start() + SignedDuration::from_secs(second as i64))
                    .strftime(super::TIMESTAMP_FORMAT)
            )
        })
        .collect()
}

/// The timestamp column of entry `index` of [`long_log`], as the table writes
/// it: an anchored timestamp is prefixed with a space.
fn long_log_entry_timestamp(index: usize) -> String {
    format!(
        " {}",
        (log_start() + SignedDuration::from_secs(index as i64)).strftime(super::TIMESTAMP_FORMAT)
    )
}

/// A recording of ten minutes of walking from `first_lat_deg`, starting the
/// moment the fixture log does.
fn recording(filename: &str, first_lat_deg: f64) -> gt_types::LoadedFile {
    let points = gt_test_utils::fixtures::nav_points_walking_from(
        gt_types::chrono_timestamp(log_start()),
        600,
        1,
        Latitude::new(first_lat_deg),
        Longitude::new(12.0),
    );
    gt_track_builder::build_loaded_file(
        filename.to_owned(),
        &points,
        &[],
        Vec::new(),
        Vec::new(),
        &[],
        &SegmentationConfig::default(),
        FileSource::GtdPath(PathBuf::from(filename)),
        FileMeta::default(),
        Vec::new(),
    )
}

/// The viewer open on the fixture log, associated against `recordings` when any
/// of them unambiguously covers it.
fn harness_with(recordings: Vec<gt_types::LoadedFile>) -> Harness<'static, ViewerState> {
    harness_of(recordings, &[("navsyncd.log", LOG_WITH_EVERY_ROW_KIND)])
}

/// The viewer open on the last of `logs`, each of them named and parsed from
/// its own text.
fn harness_of(
    recordings: Vec<gt_types::LoadedFile>,
    logs: &[(&str, &str)],
) -> Harness<'static, ViewerState> {
    harness_from(viewer_state(recordings, logs))
}

fn harness_from(state: ViewerState) -> Harness<'static, ViewerState> {
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_size(VIEWER_SIZE)
        .build_ui_state(viewer_ui, state);
    harness.run_steps(3);
    harness
}

/// [`harness_with`] on a rendering harness, for the tests that read the pixels
/// of the rows back.
fn rendering_harness_with(
    recordings: Vec<gt_types::LoadedFile>,
) -> TestHarness<'static, ViewerState> {
    rendering_harness_of(recordings, &[("navsyncd.log", LOG_WITH_EVERY_ROW_KIND)])
}

/// [`harness_of`] on a rendering harness.
fn rendering_harness_of(
    recordings: Vec<gt_types::LoadedFile>,
    logs: &[(&str, &str)],
) -> TestHarness<'static, ViewerState> {
    let mut harness = TestHarness::builder()
        .size(VIEWER_SIZE)
        .ui_state(viewer_ui, viewer_state(recordings, logs));
    harness.inner.run_steps(3);
    harness
}

fn colouring_harness() -> TestHarness<'static, ViewerState> {
    rendering_harness_of(
        vec![recording("walk.gtd", 55.0)],
        &[("navsyncd.log", LOG_WITH_A_SERVICE_AND_A_LEVEL)],
    )
}

fn choose_first_group_operator(harness: &mut Harness<ViewerState>, operator: FilterGroupOperator) {
    let group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .groups()
        .first()
        .unwrap()
        .id();
    if harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .groups()
        .first()
        .unwrap()
        .operator()
        != operator
    {
        harness
            .get(group_control(group, filters::GroupControl::Operator))
            .click();
        harness.run_steps(2);
    }
}

#[rstest]
#[case::message(FilterScope::Message, "gamma")]
#[case::invalid_regex(FilterScope::Message, "[")]
#[case::service(FilterScope::Service, "navsyncd")]
#[case::hostname(FilterScope::Hostname, "host")]
#[case::level(FilterScope::Level, "")]
fn creating_a_group_requires_adding_or_cancelling_the_current_draft(
    #[case] scope: FilterScope,
    #[case] text: &str,
) {
    let mut harness = harness_of(Vec::new(), &[("boolean.log", BOOLEAN_FILTER_LOG)]);
    add_filter(&mut harness, "alpha");
    add_filter(&mut harness, "beta");
    choose_first_group_operator(&mut harness, FilterGroupOperator::Any);
    open_live_editor(&mut harness);
    let shown = harness.state().first_loaded_log();
    let (stack, _) = harness
        .state_mut()
        .logs
        .filter_stack_mut_by_id(shown)
        .unwrap();
    let destination = stack.selected_group();
    stack.set_live_filter_scope(scope);
    if scope == FilterScope::Level {
        stack.set_live_filter_level(LogLevelKind::Error);
    } else {
        stack.set_live_filter_regex(text == "[");
        stack.set_live_filter_text(text);
    }
    run_until_the_scans_land(&mut harness);
    let before = match_count(&harness);
    assert!(
        harness
            .get_by_label(filters::NEW_GROUP_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.groups().len(), 1);
    assert_eq!(stack.selected_group(), destination);
    assert_eq!(match_count(&harness), before);
    harness.get_by_label("Cancel").click();
    run_until_the_scans_land(&mut harness);
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    let added = stack.groups().last().unwrap().id();
    assert_ne!(added, destination);
    assert_eq!(stack.selected_group(), added);
    assert_eq!(stack.live_filter_effect(), FilterEffect::Table);
    harness.get(group_control(added, filters::GroupControl::Editor));
}

#[test]
fn table_drafts_filter_rows_without_creating_live_map_layers() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    type_into_live_filter(&mut harness, "fix");
    assert_eq!(match_count(&harness), "2 of 6");
    assert_eq!(
        harness
            .state()
            .shown_log()
            .unwrap()
            .filters()
            .live_filter_effect(),
        FilterEffect::Table
    );
    assert!(harness.state_mut().map_matches().layers().is_empty());
    assert_eq!(harness.state_mut().map_matches().match_count(), 0);
}

enum LiveEditorGroup {
    Other,
    Selected,
}

#[rstest]
#[case::selected(LiveEditorGroup::Selected)]
#[case::other(LiveEditorGroup::Other)]
fn adding_a_condition_to_a_group_focuses_its_inline_editor(#[case] destination: LiveEditorGroup) {
    let mut harness = harness_with(Vec::new());
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    let group = match destination {
        LiveEditorGroup::Other => stack.groups().first().unwrap().id(),
        LiveEditorGroup::Selected => stack.selected_group(),
    };
    harness
        .get(group_control(group, filters::GroupControl::Add))
        .click();
    harness.run_steps(2);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("fix".to_owned()));
    run_until_the_scans_land(&mut harness);
    assert_eq!(live_filter_text(&harness), "fix");
    assert_eq!(match_count(&harness), "2 of 6");
    let editor = filters::GroupControl::Editor.identity(group);
    harness
        .get(group_control(group, filters::GroupControl::Row))
        .get(By::new().predicate(move |node| node.author_id() == Some(editor.as_str())));
}

#[test]
fn opening_and_cancelling_the_editor_clears_the_preview_and_preserves_saved_conditions() {
    let mut harness = harness_with(Vec::new());
    let group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .selected_group();
    harness.get_by_label("Table filters");
    harness.get(group_control(group, filters::GroupControl::Operator));
    assert!(harness.query_by_label("Group 1").is_none());
    assert!(harness.query_by_label("Match").is_none());
    assert!(harness.query_by_label(filters::ADD_FILTER_LABEL).is_none());
    harness.get(group_control(group, filters::GroupControl::Overflow));
    open_live_editor(&mut harness);
    harness.get_by_label("Cancel").click();
    run_until_the_scans_land(&mut harness);
    assert!(harness.query_by_label(filters::ADD_FILTER_LABEL).is_none());
    assert_eq!(match_count(&harness), "6 of 6");
    type_into_live_filter(&mut harness, "fix");
    assert_eq!(match_count(&harness), "2 of 6");
    harness.get_by_label("Cancel").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "6 of 6");
    assert_eq!(live_filter_text(&harness), "");
    assert!(harness.query_by_label(filters::ADD_FILTER_LABEL).is_none());
    add_filter(&mut harness, "fix");
    open_chip_actions(&mut harness, 0, FilterEffect::Table);
    harness.get(chip_effect_control(
        &harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::OtherEffect,
    ));
    harness.get(chip_effect_control(
        &harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::Remove,
    ));
    assert!(
        harness
            .query(chip_effect_control(
                &harness,
                0,
                FilterEffect::Table,
                filters::ChipControl::MoveToGroup
            ))
            .is_none()
    );
    open_live_editor(&mut harness);
    harness.get_by_label("Cancel").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "2 of 6");
    assert_eq!(chips(&harness).len(), 1);
}

#[test]
fn returning_to_a_log_with_a_live_condition_displays_its_editor() {
    let mut harness = harness_of(
        Vec::new(),
        &[
            ("first.log", LOG_WITH_EVERY_ROW_KIND),
            ("second.log", SECOND_LOG),
        ],
    );
    select_log(&mut harness, "first.log");
    let shown = harness.state().viewer.selected_log().unwrap();
    harness
        .state_mut()
        .logs
        .filter_stack_mut_by_id(shown)
        .unwrap()
        .0
        .set_live_filter_text("fix");
    run_until_the_scans_land(&mut harness);
    harness.get_by_label(filters::ADD_FILTER_LABEL);
    select_log(&mut harness, "second.log");
    assert!(harness.query_by_label(filters::ADD_FILTER_LABEL).is_none());
    assert_eq!(match_count(&harness), "2 of 2");
    select_log(&mut harness, "first.log");
    harness.get_by_label(filters::ADD_FILTER_LABEL);
    assert_eq!(match_count(&harness), "2 of 6");
    assert_eq!(live_filter_text(&harness), "fix");
    harness.get_by_label("Clear condition").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "6 of 6");
    harness.get_by_label(filters::ADD_FILTER_LABEL);
}

#[test]
fn choosing_any_displays_either_condition_without_starting_a_scan() {
    let mut harness = harness_of(Vec::new(), &[("boolean.log", BOOLEAN_FILTER_LOG)]);
    add_filter(&mut harness, "alpha");
    add_filter(&mut harness, "beta");
    assert_eq!(match_count(&harness), "1 of 4");
    harness.get_by_label("Table filters");
    assert!(harness.query_by_label("Group 1").is_none());
    choose_first_group_operator(&mut harness, FilterGroupOperator::Any);
    assert_eq!(match_count(&harness), "3 of 4");
    assert!(
        !harness
            .state()
            .shown_log()
            .unwrap()
            .filters()
            .is_query_pending()
    );
    choose_first_group_operator(&mut harness, FilterGroupOperator::All);
    assert_eq!(match_count(&harness), "1 of 4");
}

#[test]
fn an_any_group_and_an_all_group_display_their_shared_entries() {
    let mut harness = harness_of(Vec::new(), &[("boolean.log", BOOLEAN_FILTER_LOG)]);
    add_filter(&mut harness, "alpha");
    add_filter(&mut harness, "beta");
    choose_first_group_operator(&mut harness, FilterGroupOperator::Any);
    assert_eq!(match_count(&harness), "3 of 4");
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    harness.get_by_label("AND");
    let second_group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .groups()
        .get(1)
        .unwrap()
        .id();
    harness
        .get(group_control(second_group, filters::GroupControl::Add))
        .click();
    harness.run_steps(2);
    let identity = filters::GroupControl::Editor.identity(second_group);
    harness
        .get(group_control(second_group, filters::GroupControl::Row))
        .get(By::new().predicate(move |node| node.author_id() == Some(identity.as_str())));
    add_filter(&mut harness, "gamma");
    assert_eq!(match_count(&harness), "2 of 4");
    let second_group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .groups()
        .get(1)
        .unwrap()
        .id();
    harness
        .get(group_control(second_group, filters::GroupControl::Row))
        .get_by_label("gamma");
    assert_eq!(harness.get_all_by_label("AND").count(), 1);
    assert!(harness.query_by_label("Group 2").is_none());
    set_other_chip_effect_only(&mut harness, 2);
    assert_eq!(match_count(&harness), "3 of 4");
    open_chip_actions(&mut harness, 2, FilterEffect::Map);
    harness.get(chip_effect_control(
        &harness,
        2,
        FilterEffect::Map,
        filters::ChipControl::OtherEffect,
    ));
    assert!(
        harness
            .query(chip_effect_control(
                &harness,
                2,
                FilterEffect::Map,
                filters::ChipControl::MoveToGroup
            ))
            .is_none()
    );
    let first_group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .groups()
        .first()
        .unwrap()
        .id();
    harness
        .get(group_control(first_group, filters::GroupControl::Add))
        .click();
    harness.run_steps(2);
    set_other_chip_effect_only(&mut harness, 2);
    assert_eq!(match_count(&harness), "2 of 4");
    harness
        .get(group_control(second_group, filters::GroupControl::Row))
        .get_by_label("gamma");
}

#[test]
fn group_controls_select_live_destination_and_move_conditions() {
    let mut harness = harness_with(Vec::new());
    add_filter(&mut harness, "gnss");
    let first_group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .selected_group();
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    let second_group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .selected_group();
    assert_ne!(first_group, second_group);
    add_filter(&mut harness, "lost");
    let stack = harness.state().shown_log().unwrap().filters();
    let first_chip = stack.chips().first().unwrap().id();
    let second_chip = stack.chips().get(1).unwrap().id();
    assert_eq!(stack.chip(first_chip).unwrap().group(), first_group);
    assert_eq!(stack.chip(second_chip).unwrap().group(), second_group);
    let first_group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .groups()
        .first()
        .unwrap()
        .id();
    harness
        .get(group_control(first_group, filters::GroupControl::Add))
        .click();
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .shown_log()
            .unwrap()
            .filters()
            .selected_group(),
        first_group
    );
    open_chip_actions(&mut harness, 1, FilterEffect::Table);
    harness
        .get(chip_effect_control(
            &harness,
            1,
            FilterEffect::Table,
            filters::ChipControl::MoveToGroup,
        ))
        .click();
    harness.run_steps(2);
    harness
        .get(chip_effect_control(
            &harness,
            1,
            FilterEffect::Table,
            filters::ChipControl::Destination(first_group),
        ))
        .click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.chip(second_chip).unwrap().group(), first_group);
    assert!(!stack.is_query_pending());
}

#[test]
fn removing_a_group_through_its_menu_preserves_map_conditions_and_clears_its_draft() {
    let mut harness = harness_with(Vec::new());
    add_filter(&mut harness, "gnss");
    add_filter(&mut harness, "lost");
    let stack = harness.state().shown_log().unwrap().filters();
    let first_group = stack.selected_group();
    let first_chip = stack.chips().first().unwrap().id();
    let second_chip = stack.chips().get(1).unwrap().id();
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    let second_group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .selected_group();
    harness
        .get(group_control(first_group, filters::GroupControl::Add))
        .click();
    harness.run_steps(2);
    choose_first_group_operator(&mut harness, FilterGroupOperator::Any);
    set_other_chip_effect_only(&mut harness, 1);
    type_into_live_filter(&mut harness, "fix");
    harness
        .get(group_control(first_group, filters::GroupControl::Overflow))
        .click();
    harness.run_steps(2);
    harness
        .get(group_control(first_group, filters::GroupControl::Remove))
        .click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.groups().len(), 1);
    assert_eq!(stack.selected_group(), second_group);
    assert!(stack.chip(first_chip).is_none());
    assert_eq!(stack.chip(second_chip).unwrap().group(), second_group);
    assert!(
        !stack
            .chip(second_chip)
            .unwrap()
            .has_effect(FilterEffect::Table)
    );
    assert!(!harness.state().viewer.active_state().filter_editor_open);
    assert_eq!(match_count(&harness), "6 of 6");
    set_other_chip_effect_only(&mut harness, 0);
    let stack = harness.state().shown_log().unwrap().filters();
    assert!(
        stack
            .chip(second_chip)
            .unwrap()
            .has_effect(FilterEffect::Table)
    );
    assert!(!stack.is_query_pending());
    assert!(
        harness
            .query_by_label(filters::REMOVE_GROUP_LABEL)
            .is_none()
    );
    harness
        .get(group_control(second_group, filters::GroupControl::Overflow))
        .click();
    harness.run_steps(2);
    harness.get_by_label(filters::REMOVE_GROUP_LABEL).click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.groups().len(), 1);
    assert!(stack.chips().is_empty());
    assert_eq!(match_count(&harness), "6 of 6");
}

#[rstest]
#[case::empty(None, FilterGroupOperator::All)]
#[case::any(Some("alpha, beta"), FilterGroupOperator::Any)]
#[case::long(
    Some(
        "long condition with extended Unicode text äöå repeated many times beyond the menu width limit"
    ),
    FilterGroupOperator::All
)]
fn group_move_destinations_show_bounded_operator_and_condition_summaries(
    #[case] text: Option<&str>,
    #[case] operator: FilterGroupOperator,
) {
    let mut harness = harness_with(Vec::new());
    add_filter(&mut harness, "fix");
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    let destination = stack.selected_group();
    if let Some(text) = text {
        add_filter(&mut harness, text);
    }
    let shown = harness.state().first_loaded_log();
    harness
        .state_mut()
        .logs
        .filter_stack_mut_by_id(shown)
        .unwrap()
        .0
        .set_group_operator(destination, operator);
    harness.run_steps(2);
    open_chip_actions(&mut harness, 0, FilterEffect::Table);
    harness
        .get(chip_effect_control(
            &harness,
            0,
            FilterEffect::Table,
            filters::ChipControl::MoveToGroup,
        ))
        .click();
    harness.run_steps(2);
    assert!(harness.query_by_label("Group 1").is_none());
    assert!(harness.query_by_label("Group 2").is_none());
    let choice = harness.get(chip_effect_control(
        &harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::Destination(destination),
    ));
    let label = choice.accesskit_node().label().unwrap();
    let (display_operator, summary) = label.split_once(" — ").unwrap();
    assert_eq!(display_operator, operator.to_string());
    assert!(summary.chars().count() <= filters::GROUP_SUMMARY_MAX_CHARACTERS.get() + 1);
    match text {
        None => assert_eq!(summary, "empty group"),
        Some(text) if text.chars().count() > filters::GROUP_SUMMARY_MAX_CHARACTERS.get() => {
            assert!(summary.ends_with('…'))
        }
        Some(text) => assert!(summary.contains(text)),
    }
    choice.click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.chips().first().unwrap().group(), destination);
    assert!(!stack.is_query_pending());
}

#[rstest]
#[case::committed(false)]
#[case::live_draft(true)]
fn group_move_destinations_identify_scopes_and_active_table_drafts(#[case] live_destination: bool) {
    let mut harness = harness_with(Vec::new());
    add_filter(&mut harness, "fix");
    let shown = harness.state().first_loaded_log();
    let (stack, _) = harness
        .state_mut()
        .logs
        .filter_stack_mut_by_id(shown)
        .unwrap();
    let message_group = stack.create_group();
    stack.select_group(message_group);
    stack.set_live_filter_text("gpsd");
    stack.add_live_filter_as_chip();
    let service_group = stack.create_group();
    stack.select_group(service_group);
    stack.set_live_filter_scope(FilterScope::Service);
    stack.set_live_filter_text("gpsd");
    if !live_destination {
        stack.add_live_filter_as_chip();
    }
    stack.wait_for_queries();
    harness.run_steps(2);
    open_chip_actions(&mut harness, 0, FilterEffect::Table);
    harness
        .get(chip_effect_control(
            &harness,
            0,
            FilterEffect::Table,
            filters::ChipControl::MoveToGroup,
        ))
        .click();
    harness.run_steps(2);
    let message = harness.get(chip_effect_control(
        &harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::Destination(message_group),
    ));
    let service = harness.get(chip_effect_control(
        &harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::Destination(service_group),
    ));
    assert_eq!(
        message.accesskit_node().label().as_deref(),
        Some("All — Message: gpsd")
    );
    assert_eq!(
        service.accesskit_node().label().as_deref(),
        Some("All — Service: gpsd")
    );
    service.click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.chips().first().unwrap().group(), service_group);
    assert!(!stack.is_query_pending());
}

#[rstest]
#[case::invalid_regex(
    LiveFilterDraft::Message { text: "navsyncd(".into(), regex: true },
    "All — Message: navsyncd("
)]
#[case::empty_message(LiveFilterDraft::empty(FilterScope::Message), "All — empty group")]
#[case::empty_service(LiveFilterDraft::empty(FilterScope::Service), "All — empty group")]
#[case::empty_hostname(LiveFilterDraft::empty(FilterScope::Hostname), "All — empty group")]
#[case::empty_level(LiveFilterDraft::Level(None), "All — empty group")]
#[case::level(
    LiveFilterDraft::Level(Some(LogLevelKind::Error)),
    "All — Level: Error"
)]
#[case::hostname(LiveFilterDraft::Hostname("receiver".into()), "All — Hostname: receiver")]
fn group_move_destinations_include_written_table_drafts(
    #[case] draft: LiveFilterDraft,
    #[case] expected: &str,
) {
    let mut harness = harness_with(Vec::new());
    add_filter(&mut harness, "fix");
    harness.get_by_label(filters::NEW_GROUP_LABEL).click();
    harness.run_steps(2);
    let destination = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .selected_group();
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::LIVE_FILTER_SCOPE_ID)))
        .click();
    harness.run_steps(2);
    harness.get_by_label(&draft.scope().to_string()).click();
    harness.run_steps(2);
    match &draft {
        LiveFilterDraft::Level(Some(level)) => {
            harness.get_by_label("Choose level…").click();
            harness.run_steps(2);
            harness.get_by_label(level.as_ref()).click();
        }
        LiveFilterDraft::Level(None) => {}
        _ => {
            if draft.is_regex() {
                harness.get_by_label(filters::REGEX_TOGGLE_LABEL).click();
                harness.run_steps(2);
            }
            type_into_live_filter(&mut harness, draft.text());
        }
    }
    run_until_the_scans_land(&mut harness);
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.live_filter_draft(), &draft);
    assert_eq!(stack.chips().len(), 1);
    if draft.is_regex() {
        assert!(stack.live_filter_error().is_some());
        assert!(!stack.can_add_live_filter_as_chip());
        assert!(
            harness
                .get_by_label(filters::ADD_FILTER_LABEL)
                .accesskit_node()
                .is_disabled()
        );
    }
    let revision = stack.table_semantic_revision();
    let visible = stack.visible_entries().clone();
    assert!(!stack.is_query_pending());
    open_chip_actions(&mut harness, 0, FilterEffect::Table);
    harness
        .get(chip_effect_control(
            &harness,
            0,
            FilterEffect::Table,
            filters::ChipControl::MoveToGroup,
        ))
        .click();
    harness.run_steps(2);
    let choice = harness.get(chip_effect_control(
        &harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::Destination(destination),
    ));
    assert_eq!(choice.accesskit_node().label().as_deref(), Some(expected));
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.table_semantic_revision(), revision);
    assert_eq!(stack.visible_entries(), &visible);
    assert!(!stack.is_query_pending());
}

fn set_display_option(harness: &mut Harness<'static, ViewerState>, label: &str, enabled: bool) {
    let stack = harness.state().shown_log().unwrap().filters();
    let visible = stack.visible_entries().clone();
    let stored = stack.to_stored_stack();
    harness.get_by_label(filters::DISPLAY_OPTIONS_LABEL).click();
    harness.run_steps(2);
    let expected = Some(if enabled {
        Toggled::True
    } else {
        Toggled::False
    });
    let option = harness.get_by_label(label);
    if option.accesskit_node().toggled() != expected {
        option.click();
        harness.run_steps(2);
    }
    if let Some(option) = harness.query_by_label(label) {
        assert_eq!(option.accesskit_node().toggled(), expected);
        harness.get_by_label(filters::DISPLAY_OPTIONS_LABEL).click();
        harness.run_steps(2);
    }
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(*stack.visible_entries(), visible);
    assert_eq!(stack.to_stored_stack(), stored);
    assert!(harness.query_by_label(label).is_none());
}

/// One frame of the viewer, as the app draws it.
fn viewer_ui(ui: &mut egui::Ui, state: &mut ViewerState) {
    let names = RecordingNames::resolve(state.recordings.view(), "{filename}");
    state.viewer.show(
        ui.ctx(),
        &mut state.logs,
        LogViewerContext {
            write_access: state.write_access,
            recordings: state.recordings.view(),
            recording_names: &names,
            attachments: &state.attachments,
            map_center_request: &mut state.map_center,
            log_hover: &mut state.log_hover,
            clicked_glyph: &mut state.clicked_glyph,
            requests: &mut state.requests,
            history_available: state.history_available,
            dialog_open: false,
        },
    );
}

/// The recordings and logs the viewer opens on, the viewer showing the log
/// that loaded last.
fn viewer_state(recordings: Vec<gt_types::LoadedFile>, logs: &[(&str, &str)]) -> ViewerState {
    let mut loaded_recordings = LoadedFiles::new();
    for file in recordings {
        loaded_recordings.push(file, FileHistory::None);
    }
    let mut loaded_logs = LoadedLogs::default();
    let mut last_loaded = None;
    for (name, text) in logs {
        let parsed = gt_logfile::parse_log((*text).into(), log_start())
            .unwrap_or_else(|error| panic!("the fixture log parses: {error}"));
        let mut log = LoadedLog::new(
            Some((*name).to_owned()),
            parsed,
            AssociationWindow::try_from_seconds(ASSOCIATION_WINDOW_SECS as u64).unwrap(),
        );
        let recordings = loaded_recordings.view();
        let unambiguous = log
            .rank_association_candidates(&recordings)
            .unambiguous_target();
        log.anchor_to_loaded_recording(unambiguous, &recordings);
        last_loaded = Some(loaded_logs.push(log).id());
    }

    let logs = loaded_logs;
    let mut viewer = LogViewerWindow::new();
    if let Some(id) = last_loaded {
        viewer.open_on_log(id);
    }

    ViewerState {
        viewer,
        logs,
        recordings: loaded_recordings,
        attachments: SessionLogAttachments::default(),
        map_center: None,
        log_hover: LogMatchHover::default(),
        clicked_glyph: None,
        requests: LogViewerRequests::default(),
        write_access: WriteAccess::Owner,
        history_available: true,
    }
}

/// Clicks the table row whose timestamp column reads `timestamp`.
fn click_line(harness: &mut Harness<ViewerState>, timestamp: &str) {
    let row = harness.get_by_label(timestamp).rect().center();
    harness.press_drag_release(row, egui::Vec2::ZERO, 1);
    harness.run_steps(2);
}

/// Parks the cursor on the table row whose timestamp column reads `timestamp`,
/// and holds it there past egui's tooltip delay.
fn hover_line(harness: &mut Harness<ViewerState>, timestamp: &str) {
    let row = harness.get_by_label(timestamp).rect().center();
    harness.hover_at_and_settle(row, TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
}

/// A recording in the history database, standing in for one this session's
/// log was stored with.
fn attachment_ref() -> gt_log_view::LogAttachmentRef {
    gt_log_view::LogAttachmentRef {
        recording: gt_store::DatabaseRef {
            identity: "nav-devkit-mk2".to_owned(),
            group_name: "2026-05-29T18-48-25".to_owned(),
        },
        id: gt_store::LogAttachmentId::new_random(),
    }
}

fn attachment_settings() -> StoredLogSettings {
    StoredLogSettings {
        association_window: None,
        filters: Default::default(),
        year_reference: Some(log_start()),
        year_resolution: StoredYearResolution::Infer,
    }
}

/// Stores the shown log with the recording [`attachment_ref`] identifies, as
/// the app notes it once the database has written it.
fn attach_the_shown_log(harness: &mut Harness<ViewerState>) {
    let shown = harness.state().first_loaded_log();
    let state = harness.state_mut();
    let recordings = state.recordings.view();
    let settings = state.logs.get_by_id(shown).unwrap().settings_snapshot();
    state
        .logs
        .save_attachment(shown, attachment_ref(), settings, &recordings);
    harness.run_steps(2);
}

/// The position the map draws its cross-highlight ring at.
fn ringed_position(harness: &Harness<ViewerState>) -> Option<gt_types::MercPoint> {
    harness
        .state()
        .log_hover
        .row_placement
        .map(|placement| placement.merc)
}

#[test]
fn the_table_opens_each_boot_with_a_divider_and_marks_an_interpolated_timestamp() {
    let harness = harness_with(Vec::new());

    harness.get_by_label("Boot 1 · up 2s · 3 entries");
    harness.get_by_label("Boot 2 · up 10s · 3 entries");
    // The line between 18:48:25 and 18:48:27 carries no timestamp of its own.
    harness.get_by_label("≈2026-05-29 18:48:26");
}

#[test]
fn the_table_opens_a_new_day_with_a_divider_naming_its_date() {
    let harness = harness_of(Vec::new(), &[("navsyncd.log", LOG_ACROSS_MIDNIGHT)]);

    harness.get_by_label(SECOND_DAY_DIVIDER_LABEL);
    assert!(
        harness.query_by_label(FIRST_DAY_LABEL).is_none(),
        "the day the log opens on has no line above it to differ from"
    );
}

/// As choosing "no recording" in the footer does.
fn take_the_recording_off_the_shown_log(harness: &mut Harness<ViewerState>) {
    let shown = harness.state().first_loaded_log();
    let state = harness.state_mut();
    let recordings = state.recordings.view();
    if let Some(mut log) = state.logs.get_mut_by_id(shown) {
        log.anchor_to_loaded_recording(None, &recordings);
    }
    harness.run_steps(2);
}

/// Association is the stronger signal: a line left without a position draws its
/// timestamp no brighter than a line whose minute is the one above it.
#[test]
fn a_line_that_loses_its_position_takes_its_timestamp_down_from_strong() {
    let mut harness = rendering_harness_with(vec![recording("walk.gtd", 55.0)]);
    let pixels_per_point = harness.inner.ctx.pixels_per_point();
    let opening_line = harness.inner.get_by_label(FIRST_ENTRY_TIMESTAMP).rect();
    let quiet_line = harness
        .inner
        .get_by_label(SAME_MINUTE_ENTRY_TIMESTAMP)
        .rect();
    let before = harness.inner.render().expect("the harness renders a frame");

    take_the_recording_off_the_shown_log(&mut harness.inner);

    let after = harness.inner.render().expect("the harness renders a frame");
    assert!(
        snapshot_harness::pixels_differ(&before, &after, opening_line, pixels_per_point),
        "the line that opens the table drew strong while it had a position"
    );
    assert!(
        !snapshot_harness::pixels_differ(&before, &after, quiet_line, pixels_per_point),
        "a line already at the quiet level is drawn as it was"
    );
}

#[rstest]
#[case::service_first(filters::COLOR_SERVICES_LABEL, filters::COLOR_LEVELS_LABEL, (false, true))]
#[case::level_first(filters::COLOR_LEVELS_LABEL, filters::COLOR_SERVICES_LABEL, (true, false))]
fn display_colour_options_toggle_independently(
    #[case] first_option: &str,
    #[case] second_option: &str,
    #[case] expected_colours: (bool, bool),
) {
    let mut harness = colouring_harness();
    assert!(harness.state().viewer.color_services);
    assert!(harness.state().viewer.color_levels);
    assert!(
        harness
            .inner
            .query_by_label(filters::COLOR_SERVICES_LABEL)
            .is_none()
    );
    assert!(
        harness
            .inner
            .query_by_label(filters::COLOR_LEVELS_LABEL)
            .is_none()
    );
    add_filter(&mut harness.inner, "signal");
    let pixels_per_point = harness.inner.ctx.pixels_per_point();
    let message = harness
        .inner
        .topmost_matching(By::new().label(SERVICE_AND_LEVEL_MESSAGE))
        .rect();

    set_display_option(&mut harness.inner, first_option, false);
    assert_eq!(
        (
            harness.state().viewer.color_services,
            harness.state().viewer.color_levels
        ),
        expected_colours
    );
    let remaining_colour = harness.inner.render().expect("the harness renders a frame");

    set_display_option(&mut harness.inner, second_option, false);
    assert_eq!(
        (
            harness.state().viewer.color_services,
            harness.state().viewer.color_levels
        ),
        (false, false)
    );
    let neither = harness.inner.render().expect("the harness renders a frame");
    assert!(snapshot_harness::pixels_differ(
        &remaining_colour,
        &neither,
        message,
        pixels_per_point
    ));
}

/// The order-anomaly section is drawn only for a log the parse found one in,
/// stating the line the unexplained backwards step lands on.
#[test]
fn the_summary_panel_lists_the_line_an_unexplained_backwards_step_lands_on() {
    let mut harness = harness_with(Vec::new());
    assert!(
        harness.query_by_label("Order anomalies").is_none(),
        "the summary panel starts folded away"
    );

    unfold_the_summary_panel(&mut harness);

    harness.get_by_label("Order anomalies");
    harness.get_by_label("Line 6");
    harness.get_by_label("steps back 4m");
}

#[test]
fn the_summary_panel_of_a_log_without_an_exporter_block_shows_the_derived_figures_alone() {
    let mut harness = self::harness_with(Vec::new());

    self::unfold_the_summary_panel(&mut harness);

    harness.get_by_label("Format");
    harness.get_by_label("Boots");
    assert!(
        harness
            .query_by_label("Exporter-reported service totals")
            .is_none(),
        "nothing in this log states a service table"
    );
}

#[test]
fn the_table_of_a_log_with_unresolved_years_shows_its_timestamps_as_written() {
    let harness = harness_of(
        Vec::new(),
        &[("journal.log", gt_test_utils::UNRESOLVED_YEARS_LOG)],
    );

    harness.get_by_label("    --05-20 12:00:00");
    harness.get_by_label("    --05-20 11:00:00");
    let blank_timestamp = " ".repeat(" 2026-05-20 12:00:00".len());
    harness.get_by_label(blank_timestamp.as_str());
    for dated_label in ["2026-05-20", " 2026-05-20 12:00:00", " 2026-05-20 11:00:00"] {
        assert!(
            harness.query_by_label(dated_label).is_none(),
            "no row or day divider reads {dated_label:?}"
        );
    }
}

#[test]
fn the_time_controls_of_a_log_with_unresolved_years_are_disabled_with_their_reason() {
    let mut harness = harness_of(
        vec![recording("walk.gtd", 55.0)],
        &[("journal.log", gt_test_utils::UNRESOLVED_YEARS_LOG)],
    );
    let controls = [
        By::new().role(Role::ComboBox).value(EM_DASH),
        By::new().role(Role::SpinButton).predicate(|node| {
            node.author_id() != Some(super::unresolved_years::LAST_ENTRY_YEAR_ID)
        }),
        By::new()
            .role(Role::ComboBox)
            .value(AssociationWindowUnit::Seconds.label()),
        By::new().predicate(|node| node.author_id() == Some(filters::MAP_HIGHLIGHT_ADD_ID)),
    ];

    for control in controls {
        let node = harness.get(control);
        assert!(
            node.accesskit_node().is_disabled(),
            "{:?}",
            node.accesskit_node().role()
        );
        let center = node.rect().center();
        harness.hover_at_and_settle(center, TOOLTIP_DELAY_FRAMES);
        harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
        assert!(
            harness
                .query_all_by_label(super::UNRESOLVED_YEARS_HOVER)
                .next()
                .is_some(),
            "the hover text states the unresolved years"
        );
    }
}

#[test]
fn hovering_a_line_of_a_log_with_unresolved_years_states_that_it_takes_no_position() {
    let mut harness = harness_of(
        vec![recording("walk.gtd", 55.0)],
        &[("journal.log", gt_test_utils::UNRESOLVED_YEARS_LOG)],
    );

    hover_line(&mut harness, "    --05-20 12:00:00");

    harness.get(
        By::new()
            .role(Role::Label)
            .label(line_table::UNRESOLVED_YEARS_ROW_HOVER),
    );
}

#[rstest]
#[case::apply_year(
    unresolved_years::SET_YEAR_LABEL,
    YearResolution::PlaceLastEntryInYear(2026)
)]
#[case::ignore_summary_bounds(
    unresolved_years::IGNORE_SUMMARY_BOUNDS_LABEL,
    YearResolution::IgnoreSummaryBounds
)]
fn a_year_resolution_control_requests_its_year_resolution_for_the_shown_log(
    #[case] control_label: &str,
    #[case] year_resolution: YearResolution,
) {
    let mut harness = harness_of(
        Vec::new(),
        &[("journal.log", gt_test_utils::UNRESOLVED_YEARS_LOG)],
    );
    let shown = harness.state().first_loaded_log();

    open_date_inspector(&mut harness);
    select_date_policy(&mut harness, control_label);
    click_inspector_control(&mut harness, unresolved_years::APPLY_YEAR_LABEL);

    assert_eq!(
        harness.state().requests.resolve_years,
        Some(YearsToResolve {
            log: shown,
            year_resolution,
        })
    );
}

#[test]
fn ignoring_the_summary_bounds_is_disabled_for_a_log_without_them() {
    let mut harness = harness_of(
        Vec::new(),
        &[("journal.log", gt_test_utils::UNRESOLVED_LEAP_DAYS_LOG)],
    );
    open_date_inspector(&mut harness);
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(unresolved_years::POLICY_ID)))
        .click();
    harness.run_steps(2);
    let button = harness.get_by_label(unresolved_years::IGNORE_SUMMARY_BOUNDS_LABEL);
    assert!(button.accesskit_node().is_disabled());
    let center = button.rect().center();

    harness.hover_at_and_settle(center, TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);

    harness.get_by_label(unresolved_years::NO_SUMMARY_BOUNDS_HOVER);
}

#[test]
fn the_summary_panel_of_a_log_with_unresolved_years_draws_em_dashes_for_its_times() {
    let mut harness = harness_of(
        Vec::new(),
        &[("journal.log", gt_test_utils::UNRESOLVED_YEARS_LOG)],
    );

    unfold_the_summary_panel(&mut harness);

    let em_dashes_on_the_row_of = |caption: &str| {
        let row = harness.get_by_label(caption).rect();
        harness
            .query_all_by_label(EM_DASH)
            .filter(|dash| row.y_range().contains(dash.rect().center().y))
            .count()
    };
    for (caption, em_dashes) in [("Time span", 1), ("Interpolated entries", 1), ("Boot 1", 2)] {
        assert_eq!(em_dashes_on_the_row_of(caption), em_dashes, "{caption}");
    }
}

fn click_inspector_control(harness: &mut Harness<ViewerState>, label: &str) {
    harness.get_by_label(label).scroll_to_me();
    harness.run_steps(WHEEL_SETTLE_FRAMES);
    harness.get_by_label(label).click();
    harness.run_steps(3);
}

fn select_date_policy(harness: &mut Harness<ViewerState>, label: &str) {
    let policy = By::new().predicate(|node| node.author_id() == Some(unresolved_years::POLICY_ID));
    harness.get(policy.clone()).scroll_to_me();
    harness.run_steps(3);
    harness.get(policy).click();
    harness.run_steps(2);
    harness.get_by_label(label).click();
    harness.run_steps(3);
}

fn open_date_inspector(harness: &mut Harness<ViewerState>) {
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(super::inspector::DATE_STATUS_ID)))
        .click();
    harness.run_steps(3);
}

/// Clicks the parse summary, which unfolds the panel beneath it.
fn unfold_the_summary_panel(harness: &mut Harness<ViewerState>) {
    let summary = harness
        .state()
        .shown_log()
        .map(LoadedLog::parse_summary_line)
        .unwrap_or_default();
    harness
        .get_by_label(format!("{} {summary}", super::ICON_CARET_RIGHT).as_str())
        .click();
    harness.run_steps(3);
}

#[test]
fn clicking_a_line_with_a_position_asks_the_map_to_centre_on_it() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    assert!(
        harness
            .state()
            .shown_log()
            .is_some_and(|log| log.associated_entry_count() > 0),
        "the log is anchored to the one overlapping recording"
    );

    click_line(&mut harness, FIRST_ENTRY_TIMESTAMP);

    let centred = harness.state().map_center;
    assert!(
        centred.is_some_and(|(lat, _)| (lat - 55.0).abs() < 0.1),
        "the map centres on the line's position, got {centred:?}"
    );
}

#[test]
fn clicking_a_line_with_no_fix_within_the_window_leaves_the_map_where_it_was() {
    let mut harness = harness_with(Vec::new());
    assert_eq!(
        harness
            .state()
            .shown_log()
            .map(LoadedLog::associated_entry_count),
        Some(0),
        "no recording is loaded, so no line has a position"
    );

    click_line(&mut harness, FIRST_ENTRY_TIMESTAMP);

    assert_eq!(harness.state().map_center, None);
}

/// A drag across a line selects its text for the clipboard. The row keeps the
/// map where it was: the pointer travelled, so it never registers a click.
#[test]
fn dragging_across_a_line_copies_its_text_and_leaves_the_map_where_it_was() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    let timestamp = harness.get_by_label(FIRST_ENTRY_TIMESTAMP).rect();
    let message = harness
        .topmost_matching(By::new().label(FIRST_ENTRY_MESSAGE))
        .rect();

    let from = timestamp.left_center() + egui::vec2(2.0, 0.0);
    let to = message.right_center() - egui::vec2(2.0, 0.0);
    harness.press_drag_release(from, to - from, 4);
    harness.input_mut().events.push(egui::Event::Copy);
    harness.step();

    // The assertion is on the words the copy states: egui spaces one copied
    // galley from the next by how far apart they sat.
    let copied = harness
        .copied_text()
        .expect("the drag selected text to copy");
    let words: Vec<&str> = copied.split_whitespace().collect();
    assert_eq!(words, ["2026-05-29", "18:48:25", "navsyncd:", "starting"]);
    table_focus::assert_table_focused(&harness);
    assert_eq!(
        harness.state().map_center,
        None,
        "the drag selects text: the row reports no click"
    );
}

/// The figures the parse derived are quoted elsewhere: their values select
/// and copy.
#[test]
fn dragging_across_a_parse_figure_copies_its_value() {
    let mut harness = harness_with(Vec::new());
    unfold_the_summary_panel(&mut harness);
    let format = harness.get_by_label(FIXTURE_LOG_FORMAT).rect();

    let from = format.left_center();
    let to = format.right_center();
    harness.press_drag_release(from, to - from, 4);
    harness.input_mut().events.push(egui::Event::Copy);
    harness.step();

    assert_eq!(
        harness
            .copied_text()
            .expect("the drag selected text to copy")
            .trim(),
        FIXTURE_LOG_FORMAT
    );
}

#[test]
fn hovering_a_line_with_a_position_rings_it_on_the_map() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);

    hover_line(&mut harness, FIRST_ENTRY_TIMESTAMP);

    let position = harness
        .state()
        .shown_log()
        .and_then(|log| log.entry_placement(0))
        .map(|placement| {
            let (latitude, longitude) = placement.position;
            gt_types::mercator::normalize(latitude, longitude)
        });
    assert!(
        position.is_some(),
        "the one overlapping recording gave the line a position"
    );
    assert_eq!(ringed_position(&harness), position);
}

/// A selectable label senses the pointer, and the hover text of an
/// interpolated timestamp still reaches the reader over that label.
#[test]
fn hovering_an_interpolated_timestamp_shows_its_hover_text() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);

    hover_line(&mut harness, INTERPOLATED_ENTRY_TIMESTAMP);

    harness.get_by_label(line_table::INTERPOLATED_TIMESTAMP_HOVER);
}

/// The hover texts the table opens as soon as egui's tooltip delay passes.
/// Only [`line_table::ASSOCIATED_ROW_HOVER`] waits out a dwell of its own.
#[rstest]
#[case::no_fix(
    FIRST_ENTRY_TIMESTAMP,
    format!("No GPS fix within {ASSOCIATION_WINDOW_SECS}s of this line")
)]
#[case::order_anomaly(
    ORDER_ANOMALY_ENTRY_TIMESTAMP,
    format!(
        "Timestamp steps back 4m here with no recorded clock change {} the log may have been \
         edited or spliced",
        gt_ui_theme::EM_DASH
    )
)]
fn hovering_a_line_shows_its_hover_text_at_the_tooltip_delay(
    #[case] timestamp: &str,
    #[case] expected: String,
) {
    let mut harness = harness_with(Vec::new());

    hover_line(&mut harness, timestamp);

    harness.get(By::new().role(Role::Label).label(&expected));
}

#[test]
fn the_hover_text_of_an_associated_line_opens_once_the_pointer_has_rested_on_it() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    let row = harness.get_by_label(FIRST_ENTRY_TIMESTAMP).rect().center();

    harness.hover_at_and_settle(row, TOOLTIP_DELAY_FRAMES);
    assert!(
        harness
            .query(
                By::new()
                    .role(Role::Label)
                    .label(line_table::ASSOCIATED_ROW_HOVER)
            )
            .is_none(),
        "the table keeps the row's hover text closed past egui's tooltip delay"
    );

    harness.run_steps(ASSOCIATED_ROW_DWELL_FRAMES - TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);

    harness.get(
        By::new()
            .role(Role::Label)
            .label(line_table::ASSOCIATED_ROW_HOVER),
    );
}

#[test]
fn moving_to_another_line_restarts_the_dwell() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    let dwelt_on = harness
        .get_by_label(SAME_MINUTE_ENTRY_TIMESTAMP)
        .rect()
        .center();
    let moved_to = harness.get_by_label(FIRST_ENTRY_TIMESTAMP).rect().center();

    harness.hover_at_and_settle(dwelt_on, ASSOCIATED_ROW_DWELL_FRAMES);
    harness.hover_at_and_settle(moved_to, TOOLTIP_DELAY_FRAMES);
    assert!(
        harness
            .query(
                By::new()
                    .role(Role::Label)
                    .label(line_table::ASSOCIATED_ROW_HOVER)
            )
            .is_none(),
        "the table keeps the second line's hover text closed until its own dwell passes"
    );

    harness.run_steps(ASSOCIATED_ROW_DWELL_FRAMES - TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);

    harness.get(
        By::new()
            .role(Role::Label)
            .label(line_table::ASSOCIATED_ROW_HOVER),
    );
}

#[test]
fn hovering_a_line_with_no_fix_within_the_window_rings_nothing() {
    let mut harness = harness_with(Vec::new());

    hover_line(&mut harness, FIRST_ENTRY_TIMESTAMP);

    assert_eq!(ringed_position(&harness), None);
}

/// The hexagon the cursor is on over the map marks the rows of the lines it
/// stands for, and leaves the rest of the table as it was.
#[test]
fn a_hovered_hexagon_marks_its_own_lines_in_the_table() {
    let mut harness = rendering_harness_with(vec![recording("walk.gtd", 55.0)]);
    let pixels_per_point = harness.inner.ctx.pixels_per_point();
    let marked_row = harness.inner.get_by_label(FIRST_ENTRY_TIMESTAMP).rect();
    let other_row = harness
        .inner
        .get_by_label(INTERPOLATED_ENTRY_TIMESTAMP)
        .rect();
    let before = harness.inner.render().expect("the harness renders a frame");
    let shown_log = harness.state().first_loaded_log();

    harness.state_mut().log_hover.glyph = Some(LogMatchGlyph {
        log: shown_log,
        color: LogMatchColor::LiveFilter,
        entry_indices: vec![0],
    });
    harness.inner.run_steps(2);

    let after = harness.inner.render().expect("the harness renders a frame");
    assert!(
        snapshot_harness::pixels_differ(&before, &after, marked_row, pixels_per_point),
        "the line the hexagon stands for takes a background"
    );
    assert!(
        !snapshot_harness::pixels_differ(&before, &after, other_row, pixels_per_point),
        "a line it does not stand for is left alone"
    );
}

/// A hexagon of a log the viewer is not showing marks nothing: stacks are per
/// log, and the viewer never switches logs on its own.
#[test]
fn a_hovered_hexagon_of_another_log_leaves_the_shown_one_alone() {
    let mut harness = rendering_harness_with(vec![recording("walk.gtd", 55.0)]);
    let pixels_per_point = harness.inner.ctx.pixels_per_point();
    let first_row = harness.inner.get_by_label(FIRST_ENTRY_TIMESTAMP).rect();
    let before = harness.inner.render().expect("the harness renders a frame");

    harness.state_mut().log_hover.glyph = Some(LogMatchGlyph {
        log: UNLOADED_LOG,
        color: LogMatchColor::LiveFilter,
        entry_indices: vec![0],
    });
    harness.inner.run_steps(2);

    let after = harness.inner.render().expect("the harness renders a frame");
    assert!(!snapshot_harness::pixels_differ(
        &before,
        &after,
        first_row,
        pixels_per_point
    ));
    assert_eq!(
        harness.state().viewer.selected_log(),
        Some(harness.state().first_loaded_log()),
        "the viewer stays on the log it was showing"
    );
}

/// A click on a hexagon of a log the viewer is not showing switches to that
/// log, opens the window, and scrolls the table to that hexagon's first line.
#[test]
fn clicking_a_hexagon_shows_its_log_at_the_first_line_it_groups() {
    let long = long_log(LONG_LOG_ENTRIES);
    let mut harness = harness_of(
        vec![recording("walk.gtd", 55.0)],
        &[
            ("navsyncd.log", long.as_str()),
            ("hal-powerd.log", SECOND_LOG),
        ],
    );
    let clicked_log = harness.state().first_loaded_log();
    harness.state_mut().viewer.open = false;
    harness.run_steps(2);

    harness.state_mut().clicked_glyph = Some(LogMatchGlyph {
        log: clicked_log,
        color: LogMatchColor::LiveFilter,
        entry_indices: vec![CLICKED_ENTRY, CLICKED_ENTRY + 1],
    });
    harness.run_steps(3);

    assert_eq!(harness.state().viewer.selected_log(), Some(clicked_log));
    assert!(harness.state().viewer.open, "the click opens the window");
    harness.get_by_label(long_log_entry_timestamp(CLICKED_ENTRY).as_str());
    assert!(
        harness.query_by_label(FIRST_ENTRY_TIMESTAMP).is_none(),
        "the table scrolled away from the head of the log"
    );
}

/// A hexagon of a log that unloaded before the viewer read the click leaves
/// the window closed and the selection where it was.
#[test]
fn a_click_on_a_hexagon_of_an_unloaded_log_leaves_the_window_closed() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    let shown = harness.state().first_loaded_log();
    harness.state_mut().viewer.open = false;
    harness.run_steps(2);

    harness.state_mut().clicked_glyph = Some(LogMatchGlyph {
        log: UNLOADED_LOG,
        color: LogMatchColor::LiveFilter,
        entry_indices: vec![0],
    });
    harness.run_steps(3);

    assert!(!harness.state().viewer.open);
    assert_eq!(harness.state().viewer.selected_log(), Some(shown));
    harness.get_by_label(source_navigation_ui::UNAVAILABLE_SOURCE_LABEL);
}

/// The lines of the clicked hexagon stay marked once the cursor has left the
/// map, which is where the reader looks for them.
#[test]
fn the_lines_of_a_clicked_hexagon_stay_marked_in_the_table() {
    let mut harness = rendering_harness_with(vec![recording("walk.gtd", 55.0)]);
    let pixels_per_point = harness.inner.ctx.pixels_per_point();
    let marked_row = harness.inner.get_by_label(FIRST_ENTRY_TIMESTAMP).rect();
    let other_row = harness
        .inner
        .get_by_label(INTERPOLATED_ENTRY_TIMESTAMP)
        .rect();
    let before = harness.inner.render().expect("the harness renders a frame");
    let shown_log = harness.state().first_loaded_log();

    harness.state_mut().clicked_glyph = Some(LogMatchGlyph {
        log: shown_log,
        color: LogMatchColor::LiveFilter,
        entry_indices: vec![0],
    });
    harness.inner.run_steps(2);

    let after = harness.inner.render().expect("the harness renders a frame");
    assert!(
        snapshot_harness::pixels_differ(&before, &after, marked_row, pixels_per_point),
        "the clicked hexagon's line takes a background"
    );
    assert!(
        !snapshot_harness::pixels_differ(&before, &after, other_row, pixels_per_point),
        "a line the clicked hexagon does not group is left alone"
    );
}

#[rstest]
#[case::zero(SignedDuration::ZERO)]
#[case::subsecond(SignedDuration::from_millis(1_500))]
#[case::maximum_minus_one_nanosecond(
    SignedDuration::from_hours(365 * 24) - SignedDuration::from_nanos(1)
)]
fn changing_display_units_preserves_the_exact_saved_window(#[case] duration: SignedDuration) {
    let window = AssociationWindow::try_from(duration).unwrap();
    let attachment = stored_attachment();
    let mut state = viewer_state_over_a_stored_recording(attachment.clone());
    load_the_stored_log(&mut state, &attachment);
    let id = state.first_loaded_log();
    state
        .logs
        .get_mut_by_id(id)
        .unwrap()
        .set_association_window(window, &state.recordings.view());
    let write = state
        .logs
        .prepare_settings_writes(WriteAccess::Owner)
        .pop()
        .unwrap();
    assert!(state.logs.acknowledge_settings(write.complete(Ok(()))));
    let mut harness = harness_from(state);
    for unit in [
        AssociationWindowUnit::Minutes,
        AssociationWindowUnit::Days,
        AssociationWindowUnit::Nanoseconds,
    ] {
        let current = harness
            .state()
            .viewer
            .active_state()
            .association_window_unit;
        harness.get(By::new().value(current.label())).click();
        harness.run_steps(4);
        harness.get_by_label(unit.label()).click();
        harness.run_steps(4);
        assert_eq!(
            harness
                .state()
                .logs
                .get_by_id(id)
                .unwrap()
                .association_window(),
            window
        );
        assert_eq!(harness.state().viewer.association_window_commits, 0);
        assert!(
            harness
                .state_mut()
                .logs
                .prepare_settings_writes(WriteAccess::Owner)
                .is_empty()
        );
    }
}

/// The value field and the unit dropdown together name the window a log
/// associates under.
#[test]
fn the_footer_reads_the_association_window_in_the_unit_its_dropdown_shows() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    assert_eq!(
        harness
            .state()
            .shown_log()
            .map(LoadedLog::association_window),
        Some(AssociationWindow::try_from_seconds(ASSOCIATION_WINDOW_SECS as u64).unwrap())
    );

    harness
        .get(By::new().value(AssociationWindowUnit::Seconds.label()))
        .click();
    harness.run_steps(2);
    harness
        .get_by_label(AssociationWindowUnit::Minutes.label())
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().viewer.association_window_commits, 0);

    // Clicking the drag value selects its text for typing. egui keeps reporting
    // the field as the spin button while it is edited: the keys go to the
    // focused widget.
    harness
        .get(By::new().role(egui::accesskit::Role::SpinButton))
        .click();
    harness.run_steps(2);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("2".to_owned()));
    harness.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run_steps(3);

    assert_eq!(
        harness
            .state()
            .shown_log()
            .map(LoadedLog::association_window),
        Some(AssociationWindow::try_from_seconds(120).unwrap()),
        "the value is read as minutes, the unit the dropdown was switched to"
    );
}

#[test]
fn dragging_the_association_window_commits_one_pass_with_the_final_placements() {
    let text = format!(
        "{}{} navsyncd: after recording\n",
        long_log(1),
        (log_start() + SignedDuration::from_secs(690)).strftime(super::TIMESTAMP_FORMAT)
    );
    let mut harness = harness_of(vec![recording("walk.gtd", 55.0)], &[("nav.log", &text)]);
    type_into_map_draft(&mut harness, "navsyncd");
    let cached = harness.state_mut().map_matches();
    assert_eq!(cached.match_count(), 1);
    let generation = harness.state().logs.map_matches_generation();
    let from = harness
        .get(By::new().role(Role::SpinButton))
        .rect()
        .center();
    harness.hover_at(from);
    harness.step();
    harness.drag_at(from);
    harness.step();
    let mut previous = AssociationWindow::try_from_seconds(ASSOCIATION_WINDOW_SECS as u64).unwrap();
    for offset in [20.0, 40.0, 100.0] {
        harness.hover_at(from + egui::vec2(offset, 0.0));
        harness.step();
        let state = harness.state();
        let draft = state
            .viewer
            .active_state()
            .association_window_edit
            .as_ref()
            .unwrap()
            .window;
        assert!(SignedDuration::from(draft) > SignedDuration::from(previous));
        previous = draft;
        assert_eq!(state.viewer.association_window_commits, 0);
        let log = state.shown_log().unwrap();
        assert_eq!(
            log.association_window(),
            AssociationWindow::try_from_seconds(ASSOCIATION_WINDOW_SECS as u64).unwrap()
        );
        assert_eq!(log.entry_placement(1), None);
        harness.state_mut().map_matches();
        assert_eq!(harness.state().logs.map_matches_generation(), generation);
    }
    harness.drop_at(from + egui::vec2(100.0, 0.0));
    harness.step();
    let state = harness.state();
    let log = state.shown_log().unwrap();
    assert_eq!(state.viewer.association_window_commits, 1);
    assert_eq!(log.association_window(), previous);
    let recording = state.recordings.view().entries().next().unwrap();
    let expected = RecordingAssociationIndex::from_recording(recording)
        .associate_chronology(log.parsed().chronology().resolved().unwrap(), previous);
    assert!(expected.get(1).is_some_and(Option::is_some));
    for (index, placement) in expected.into_iter().enumerate() {
        assert_eq!(log.entry_placement(index), placement);
    }
    assert_eq!(
        (
            harness.state_mut().map_matches().match_count(),
            harness.state().logs.map_matches_generation()
        ),
        (2, generation + 1)
    );
    harness.run_steps(3);
    assert_eq!(harness.state().viewer.association_window_commits, 1);
}

#[rstest]
#[case::enter(egui::Key::Enter, 120)]
#[case::focus_loss(egui::Key::Tab, 120)]
#[case::escape(egui::Key::Escape, ASSOCIATION_WINDOW_SECS)]
fn keyboard_association_window_edits_commit_on_completion(
    #[case] completion: egui::Key,
    #[case] expected_seconds: i64,
) {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    harness.get(By::new().role(Role::SpinButton)).click();
    harness.run_steps(2);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("120".to_owned()));
    harness.run_steps(2);
    assert_eq!(harness.state().viewer.association_window_commits, 0);
    assert_eq!(
        harness.state().shown_log().unwrap().association_window(),
        AssociationWindow::try_from_seconds(ASSOCIATION_WINDOW_SECS as u64).unwrap()
    );
    harness.key_press(completion);
    harness.run_steps(3);
    assert_eq!(
        harness.state().shown_log().unwrap().association_window(),
        AssociationWindow::try_from(SignedDuration::from_secs(expected_seconds)).unwrap()
    );
    assert_eq!(
        harness.state().viewer.association_window_commits,
        usize::from(expected_seconds != ASSOCIATION_WINDOW_SECS)
    );
}

#[derive(Debug)]
enum AssociationWindowEditTransition {
    ChangePositionSource,
    CloseViewer,
    SelectOtherLog,
    UnloadLog,
}

#[rstest]
#[case::selection(AssociationWindowEditTransition::SelectOtherLog, false)]
#[case::unload(AssociationWindowEditTransition::UnloadLog, false)]
#[case::close(AssociationWindowEditTransition::CloseViewer, true)]
#[case::source(AssociationWindowEditTransition::ChangePositionSource, true)]
fn association_window_drafts_apply_to_the_edited_log(
    #[case] transition: AssociationWindowEditTransition,
    #[case] committed: bool,
) {
    let mut harness = harness_of(
        vec![recording("walk.gtd", 55.0), recording("other.gtd", 56.0)],
        &[
            ("first.log", &long_log(1)),
            ("second.log", LOG_WITH_EVERY_ROW_KIND),
        ],
    );
    let edited = harness.state().viewer.selected_log().unwrap();
    let other = harness.state().logs.first_id().unwrap();
    let from = harness
        .get(By::new().role(Role::SpinButton))
        .rect()
        .center();
    harness.hover_at(from);
    harness.step();
    harness.drag_at(from);
    harness.step();
    harness.hover_at(from + egui::vec2(30.0, 0.0));
    harness.step();
    let draft = harness
        .state()
        .viewer
        .active_state()
        .association_window_edit
        .as_ref()
        .unwrap()
        .window;
    {
        let state = harness.state_mut();
        match transition {
            AssociationWindowEditTransition::SelectOtherLog => state.viewer.open_on_log(other),
            AssociationWindowEditTransition::UnloadLog => {
                state.logs.remove_by_id(edited);
            }
            AssociationWindowEditTransition::CloseViewer => state.viewer.open = false,
            AssociationWindowEditTransition::ChangePositionSource => {
                let source = state.recordings.view().entries().nth(1).unwrap().id();
                state
                    .logs
                    .get_mut_by_id(edited)
                    .unwrap()
                    .anchor_to_loaded_recording(Some(source), &state.recordings.view());
            }
        }
    }
    harness.step();
    harness.drop_at(from + egui::vec2(30.0, 0.0));
    harness.run_steps(3);
    let state = harness.state();
    assert!(
        state
            .viewer
            .active_state()
            .association_window_edit
            .is_none()
    );
    assert_eq!(
        state.logs.get_by_id(other).unwrap().association_window(),
        AssociationWindow::try_from_seconds(ASSOCIATION_WINDOW_SECS as u64).unwrap()
    );
    if let Some(log) = state.logs.get_by_id(edited) {
        let expected = if committed {
            draft
        } else {
            AssociationWindow::try_from_seconds(ASSOCIATION_WINDOW_SECS as u64).unwrap()
        };
        assert_eq!(log.association_window(), expected);
        assert_eq!(
            state.viewer.association_window_commits,
            usize::from(committed)
        );
        if matches!(
            transition,
            AssociationWindowEditTransition::ChangePositionSource
        ) {
            assert_eq!(
                log.associated_recording(),
                state
                    .recordings
                    .view()
                    .entries()
                    .nth(1)
                    .map(|entry| entry.id())
            );
            assert_eq!(
                log.entry_placement(0).unwrap().position.0,
                Latitude::new(56.0)
            );
        }
    } else {
        assert_eq!(state.viewer.association_window_commits, 0);
    }
    if matches!(transition, AssociationWindowEditTransition::SelectOtherLog) {
        harness.state_mut().viewer.open_on_log(edited);
        harness.run_steps(2);
        assert_eq!(
            harness
                .state()
                .viewer
                .active_state()
                .association_window_edit
                .as_ref()
                .map(|edit| edit.window),
            Some(draft)
        );
    }
}

/// The manual path to the association dialog, which the app opens on the log
/// the footer names.
#[test]
fn the_footer_requests_the_association_dialog_for_the_shown_log() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    let shown = harness.state().first_loaded_log();

    harness.get_by_label(super::ATTACH_LABEL).click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().requests.open_association_dialog,
        Some(super::association_dialog::LogAssociationRequest::Save(
            shown
        ))
    );
}

#[test]
fn an_attachment_is_shown_and_removable_only_while_the_log_has_one() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    assert!(
        harness
            .get_by_label(super::DETACH_LABEL)
            .accesskit_node()
            .is_disabled(),
        "a log stored nowhere has no attachment to remove"
    );
    assert!(harness.query_by_label(ICON_PAPERCLIP).is_none());

    let shown = harness.state().first_loaded_log();
    attach_the_shown_log(&mut harness);

    harness.get_by_label(ICON_PAPERCLIP);
    harness.get_by_label(super::DETACH_LABEL).click();
    harness.run_steps(2);

    assert_eq!(harness.state().requests.detach, Some(shown));
}

/// The recording an attached log is stored with is the recording it takes its
/// positions from: the footer offers "no recording" only once the attachment is
/// removed.
#[test]
fn the_footer_takes_no_recording_off_an_attached_log() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    attach_the_shown_log(&mut harness);

    let no_recording = harness.get(By::new().value(gt_ui_theme::EM_DASH));
    let position = no_recording.rect().center();

    assert!(no_recording.accesskit_node().is_disabled());
    harness.hover_at_and_settle(position, TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.get_by_label_contains(super::association_dialog::OPERATION_UNAVAILABLE_HOVER);
    assert!(
        harness
            .state()
            .shown_log()
            .is_some_and(|log| log.anchor_key().is_some()),
        "the log stays anchored to the recording it is stored with"
    );
}

/// Attaching a log to a recording and taking it back out both write to the
/// recording history: a read-only session offers neither, and says why.
#[test]
fn the_attachment_controls_are_grayed_in_a_read_only_session() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    attach_the_shown_log(&mut harness);
    harness.state_mut().write_access = WriteAccess::ReadOnly;
    harness.run_steps(2);

    let attach = harness.get_by_label(super::ATTACH_LABEL);
    assert!(attach.accesskit_node().is_disabled());
    let attach_center = attach.rect().center();
    assert!(
        harness
            .get_by_label(super::DETACH_LABEL)
            .accesskit_node()
            .is_disabled(),
        "a read-only session takes no attachment out of the recording history"
    );

    harness.hover_at_and_settle(attach_center, 3);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);

    harness.get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);
}

#[test]
fn unloading_the_shown_log_leaves_the_viewer_on_its_empty_state() {
    let mut harness = harness_with(Vec::new());
    let shown = harness.state().viewer.selected_log().unwrap();
    close_log_tab(&mut harness, shown);

    assert_eq!(harness.state().logs.len(), 0);
    harness.get_by_label(super::LOG_LOAD_HINT);
}

#[test]
fn closing_an_inactive_log_preserves_the_active_reading_context_with_equal_filenames() {
    const REVEALED_ENTRY: usize = 60;
    let text = long_log(LONG_LOG_ENTRIES).replace("entry 60\n", "context\n");
    let mut harness = harness_of(
        Vec::new(),
        &[
            ("navsyncd.log", THIRD_LOG),
            ("hal-powerd.log", SECOND_LOG),
            ("navsyncd.log", &text),
        ],
    );
    let shown = harness.state().viewer.selected_log().unwrap();
    let other = harness.state().first_loaded_log();
    type_into_live_filter(&mut harness, "entry");
    {
        let state = harness.state_mut();
        let log = state.logs.get_by_id(shown).unwrap();
        state.viewer.navigate_to_source(
            log,
            shown,
            line_table::SourceRequest::NavigateToEntry(REVEALED_ENTRY),
        );
    }
    harness.run_steps(3);
    let reveal = harness.state().viewer.active_state().source_reveal;
    let filters = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .to_stored_stack();
    let first_visible = (0..LONG_LOG_ENTRIES)
        .find(|&index| {
            harness
                .query_by_label(&long_log_entry_timestamp(index))
                .is_some()
        })
        .unwrap();
    assert!(first_visible > 0);

    close_log_tab(&mut harness, other);

    assert!(harness.state().logs.get_by_id(other).is_none());
    assert_eq!(harness.state().viewer.selected_log(), Some(shown));
    assert_eq!(harness.state().viewer.active_state().source_reveal, reveal);
    assert!(harness.state().viewer.active_state().filter_editor_open);
    assert_eq!(live_filter_text(&harness), "entry");
    assert_eq!(
        harness
            .state()
            .shown_log()
            .unwrap()
            .filters()
            .to_stored_stack(),
        filters
    );
    assert_eq!(
        (0..LONG_LOG_ENTRIES).find(|&index| harness
            .query_by_label(&long_log_entry_timestamp(index))
            .is_some()),
        Some(first_visible)
    );
}

#[test]
fn closing_the_active_log_selects_its_next_or_preceding_log_in_display_order() {
    let mut harness = harness_of(
        vec![recording("walk.gtd", 55.0), recording("drive.gtd", 56.0)],
        &[
            ("first.log", LOG_WITH_EVERY_ROW_KIND),
            ("second.log", SECOND_LOG),
            ("third.log", THIRD_LOG),
        ],
    );
    anchor_log_to_recording(&mut harness, "third.log", 0);
    anchor_log_to_recording(&mut harness, "first.log", 1);
    let ids: Vec<_> = harness
        .state()
        .logs
        .iter_with_ids()
        .map(|(id, _)| id)
        .collect();
    harness.get_by_label("first.log").click();
    harness.run_steps(3);

    close_log_tab(&mut harness, ids[0]);
    assert_eq!(harness.state().viewer.selected_log(), ids.get(1).copied());

    close_log_tab(&mut harness, ids[1]);
    assert_eq!(harness.state().logs.len(), 1);
    assert_eq!(harness.state().viewer.selected_log(), ids.get(2).copied());
    assert_eq!(
        harness.state().shown_log().map(LoadedLog::name),
        Some("third.log")
    );
}

#[test]
fn closing_a_saved_log_preserves_its_available_attachment() {
    let attachment = stored_attachment();
    let mut state = viewer_state_over_a_stored_recording(attachment.clone());
    load_the_stored_log(&mut state, &attachment);
    let mut harness = harness_from(state);

    let shown = harness.state().viewer.selected_log().unwrap();
    close_log_tab(&mut harness, shown);

    assert!(harness.state().logs.is_empty());
    assert_eq!(harness.state().viewer.selected_log(), None);
    let saved = harness
        .state()
        .attachments
        .of_recording(&stored_recording_ref());
    assert_eq!(saved.len(), 1);
    assert_eq!(saved.first().map(|entry| entry.id), Some(attachment.id));
    assert!(harness.state().requests.detach.is_none());
    harness.get_by_label(super::LOG_LOAD_HINT);
    harness
        .get_by_label_contains(log_list::OPEN_LOG_LABEL)
        .click();
    harness.run_steps(2);
    harness
        .get_by_label(log_list::LOAD_ATTACHMENT_LABEL)
        .click();
    harness.run_steps(2);
    assert!(harness.state().requests.load_attachment.is_some());
}

/// The recording in the history database the fixture attachments belong to.
fn stored_recording_ref() -> gt_store::DatabaseRef {
    gt_store::DatabaseRef {
        identity: "nav-devkit-mk2".to_owned(),
        group_name: "2026-05-29T18-48-25".to_owned(),
    }
}

/// The session sidecar of a recording the history database holds, which is
/// what lets a log anchored to that database entry resolve to it.
fn stored_in_history() -> FileHistory {
    FileHistory::recording(
        stored_recording_ref().identity,
        gt_store::RecordingMeta {
            time_range: None,
            nav_point_count: 0,
            sat_report_count: 0,
            marker_count: 0,
            event_marker_count: 0,
            gtd_size_bytes: 0,
            debug_tag: None,
        },
        Some(stored_recording_ref()),
    )
}

/// The fixture log as the history database holds it with the fixture
/// recording.
fn stored_attachment() -> gt_store::LogAttachmentEntry {
    gt_store::LogAttachmentEntry {
        id: gt_store::LogAttachmentId::new_random(),
        attachment: gt_store::LogAttachment::new(
            "navsyncd.log".to_owned(),
            gt_store::LogContentHash::of_log_bytes(LOG_WITH_EVERY_ROW_KIND.as_bytes()),
            Default::default(),
        ),
    }
}

/// The viewer over one recording of the history database, which holds
/// `attachment` as its one stored log, and over no loaded log.
fn viewer_state_over_a_stored_recording(attachment: gt_store::LogAttachmentEntry) -> ViewerState {
    let mut state = viewer_state(Vec::new(), &[]);
    state
        .recordings
        .push(recording("walk.gtd", 55.0), stored_in_history());
    state
        .attachments
        .set_attachments_of(stored_recording_ref(), vec![attachment.into()]);
    state.viewer.open = true;
    state
}

/// Loads the fixture log into `state` holding `attachment`, as a log read back
/// out of the recording arrives.
fn load_the_stored_log(state: &mut ViewerState, attachment: &gt_store::LogAttachmentEntry) {
    let parsed = gt_logfile::parse_log(LOG_WITH_EVERY_ROW_KIND.into(), log_start())
        .unwrap_or_else(|error| panic!("the fixture log parses: {error}"));
    let log = LoadedLog::new(
        Some("navsyncd.log".to_owned()),
        parsed,
        AssociationWindow::try_from_seconds(ASSOCIATION_WINDOW_SECS as u64).unwrap(),
    );
    let id = state
        .logs
        .restore_attachment(
            log,
            LogAttachmentRef {
                recording: stored_recording_ref(),
                id: attachment.id,
            },
            attachment_settings(),
            &state.recordings.view(),
        )
        .id();
    state.viewer.open_on_log(id);
}

/// Anchors the log named `log` to the recording at `index`, as choosing that
/// recording in the footer does.
fn anchor_log_to_recording(harness: &mut Harness<ViewerState>, log: &str, index: usize) {
    let state = harness.state_mut();
    let chosen: Option<LoadedLogId> = state
        .logs
        .iter_with_ids()
        .find(|(_, loaded)| loaded.name() == log)
        .map(|(id, _)| id);
    let recordings = state.recordings.view();
    let recording = recordings.get(index).map(|entry| entry.id());
    if let Some(mut loaded) = chosen.and_then(|id| state.logs.get_mut_by_id(id)) {
        loaded.anchor_to_loaded_recording(recording, &recordings);
    }
    harness.run_steps(2);
}

/// Every group of the list: its heading, and the name each of its rows shows.
fn listed_rows(state: &ViewerState) -> Vec<(String, Vec<String>)> {
    let names = RecordingNames::resolve(state.recordings.view(), "{filename}");
    log_list::group_logs_by_recording(
        &state.logs,
        state.recordings.view(),
        &names,
        &state.attachments,
    )
    .into_iter()
    .map(|group| {
        let rows = group
            .rows
            .iter()
            .map(|row| match row {
                log_list::LogRow::Loaded(loaded) => loaded.name.clone(),
                log_list::LogRow::Available(available) => available.name.clone(),
            })
            .collect();
        (group.heading.text(), rows)
    })
    .collect()
}

fn close_log_tab(harness: &mut Harness<ViewerState>, id: LoadedLogId) {
    let identity = format!("{}{id}", log_list::CLOSE_TAB_ID_PREFIX);
    harness
        .get(By::new().predicate(move |node| node.author_id() == Some(identity.as_str())))
        .click_accesskit();
    harness.run_steps(3);
}

/// Two recordings with a log each, and a third log that takes its positions
/// from neither.
#[test]
fn the_list_groups_every_log_under_the_recording_it_is_anchored_to() {
    let mut harness = harness_of(
        vec![recording("walk.gtd", 55.0), recording("drive.gtd", 60.0)],
        &[
            ("navsyncd.log", LOG_WITH_EVERY_ROW_KIND),
            ("hal-powerd.log", SECOND_LOG),
            ("kernel.log", THIRD_LOG),
        ],
    );

    anchor_log_to_recording(&mut harness, "navsyncd.log", 0);
    anchor_log_to_recording(&mut harness, "hal-powerd.log", 1);

    assert_eq!(
        listed_rows(harness.state()),
        [
            ("walk.gtd".to_owned(), vec!["navsyncd.log".to_owned()]),
            ("drive.gtd".to_owned(), vec!["hal-powerd.log".to_owned()]),
            (
                log_list::NOT_ANCHORED_HEADING.to_owned(),
                vec!["kernel.log".to_owned()]
            ),
        ]
    );
    harness
        .get_by_label_contains(log_list::OPEN_LOG_LABEL)
        .click();
    harness.run_steps(2);
    harness.get_by_label("walk.gtd");
    harness.get_by_label("drive.gtd");
    harness.get_by_label(log_list::NOT_ANCHORED_HEADING);
}

/// One log alone stands on its own row: there is nothing to group it against.
#[test]
fn a_session_holding_one_log_lists_it_without_a_heading() {
    let harness = harness_with(vec![recording("walk.gtd", 55.0)]);

    harness.get_by_label("navsyncd.log");
    assert!(harness.query_by_label("walk.gtd").is_none());
}

#[test]
fn the_active_map_toggle_and_tab_selection_are_independent() {
    let mut harness = harness_of(
        Vec::new(),
        &[
            ("navsyncd.log", LOG_WITH_EVERY_ROW_KIND),
            ("hal-powerd.log", SECOND_LOG),
        ],
    );
    let shown = harness.state().viewer.selected_log();
    let first = harness.state().first_loaded_log();
    assert_ne!(shown, Some(first), "the viewer shows the log loaded last");

    harness.get_by_label("Show matches on map").click();
    harness.run_steps(2);

    assert_eq!(
        harness
            .state()
            .logs
            .get_by_id(shown.unwrap())
            .map(LoadedLog::is_visible),
        Some(false),
        "the toggle changes the active log"
    );
    assert_eq!(harness.state().viewer.selected_log(), shown);
    harness.get_by_label("navsyncd.log").click();
    harness.run_steps(2);
    assert!(harness.state().logs.get_by_id(first).unwrap().is_visible());
}

/// What the unload button says it leaves behind: an attached log stays stored
/// with its recording.
#[rstest]
#[case::attached(
    ShownLogStorage::StoredWithTheRecording,
    "Unload this log while keeping it saved with walk.gtd"
)]
#[case::stored_nowhere(ShownLogStorage::StoredNowhere, log_list::UNLOAD_HOVER)]
fn the_unload_hover_says_whether_the_log_stays_attached(
    #[case] storage: ShownLogStorage,
    #[case] expected: &str,
) {
    let mut harness = match storage {
        ShownLogStorage::StoredWithTheRecording => {
            let attachment = stored_attachment();
            let mut state = viewer_state_over_a_stored_recording(attachment.clone());
            load_the_stored_log(&mut state, &attachment);
            harness_from(state)
        }
        ShownLogStorage::StoredNowhere => harness_with(vec![recording("walk.gtd", 55.0)]),
    };
    let unload = harness.get_by_label("Close navsyncd.log").rect().center();

    harness.hover_at_and_settle(unload, TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);

    harness.get_by_label_contains(expected);
}

/// Whether the shown log is stored with the recording it is anchored to.
#[derive(Debug, Clone, Copy)]
enum ShownLogStorage {
    StoredNowhere,
    StoredWithTheRecording,
}

/// A stored log that is not loaded is listed under its recording, and the row
/// requests that the app read it back.
#[test]
fn an_attachment_that_is_not_loaded_is_listed_with_a_load_button() {
    let attachment = stored_attachment();
    let mut harness = harness_from(viewer_state_over_a_stored_recording(attachment.clone()));
    assert_eq!(
        listed_rows(harness.state()),
        [("walk.gtd".to_owned(), vec!["navsyncd.log".to_owned()])]
    );

    harness
        .get_by_label_contains(log_list::OPEN_LOG_LABEL)
        .click();
    harness.run_steps(2);
    harness
        .get_by_label(log_list::LOAD_ATTACHMENT_LABEL)
        .click();
    harness.run_steps(2);

    let requested = harness
        .state()
        .requests
        .load_attachment
        .as_ref()
        .expect("the row requested that the app read the attachment back");
    assert_eq!(requested.attachment.id, attachment.id);
    assert_eq!(requested.attachment.recording, stored_recording_ref());
    assert_eq!(requested.name, "navsyncd.log");
}

/// The viewer over the fixture log stored with a recording the session has not
/// loaded, as opening that log from the history window leaves it.
fn harness_over_a_log_whose_recording_is_not_loaded() -> Harness<'static, ViewerState> {
    let mut state = viewer_state(Vec::new(), &[]);
    load_the_stored_log(&mut state, &stored_attachment());
    harness_from(state)
}

/// A log whose recording is not loaded is listed under that recording, and the
/// footer states the anchor and offers to open the recording from history.
#[test]
fn the_footer_offers_the_recording_of_a_log_that_is_not_loaded() {
    let mut harness = harness_over_a_log_whose_recording_is_not_loaded();
    assert_eq!(
        listed_rows(harness.state()),
        [(
            NOT_LOADED_RECORDING.to_owned(),
            vec!["navsyncd.log".to_owned()]
        )]
    );
    harness.get_by_label(format!("Positions from {NOT_LOADED_RECORDING}").as_str());

    harness.get_by_label(super::LOAD_RECORDING_LABEL).click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().requests.open_recording,
        Some(stored_recording_ref())
    );
}

#[test]
fn the_footer_offers_explicit_selection_for_a_loaded_legacy_source() {
    let mut state = viewer_state(Vec::new(), &[]);
    let stored = stored_attachment();
    load_the_stored_log(&mut state, &stored);
    state.logs.forget_attachment(
        &LogAttachmentRef {
            recording: stored_recording_ref(),
            id: stored.id,
        },
        &state.recordings.view(),
    );
    state.recordings.push(
        recording("walk.gtd", 55.0),
        stored_in_history().with_load_origin(RecordingLoadOrigin::History),
    );
    state.logs.reassociate_all(&state.recordings.view());
    let mut harness = harness_from(state);

    harness.get_by_label(super::CHOOSE_POSITION_SOURCE);
    assert_eq!(
        listed_rows(harness.state()),
        [(
            "nav-devkit-mk2 (choose position source)".to_owned(),
            vec!["navsyncd.log".to_owned()]
        )]
    );
    let load = harness.get_by_label(super::LOAD_RECORDING_LABEL);
    assert!(load.accesskit_node().is_disabled());
    load.click();
    harness.run_steps(2);
    assert_eq!(harness.state().requests.open_recording, None);

    harness
        .get(By::new().role(Role::ComboBox).value(EM_DASH))
        .click();
    harness.run_steps(2);
    harness
        .get_by_role(Role::ListBox)
        .get_by_label("walk.gtd")
        .click();
    harness.run_steps(2);
    let state = harness.state();
    let selected = state
        .recordings
        .view()
        .get(0)
        .expect("loaded recording")
        .id();
    assert_eq!(
        state
            .shown_log()
            .expect("detached log")
            .associated_recording(),
        Some(selected)
    );
}

/// Opening the recording reads it from the recordings database: with no
/// database open there is nothing to read it from, and the button says so.
#[test]
fn loading_the_recording_is_grayed_while_no_recordings_database_is_open() {
    let mut harness = harness_over_a_log_whose_recording_is_not_loaded();
    harness.state_mut().history_available = false;
    harness.run_steps(2);

    let load = harness.get_by_label(super::LOAD_RECORDING_LABEL);
    assert!(load.accesskit_node().is_disabled());
    let position = load.rect().center();
    harness.hover_at_and_settle(position, TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);

    harness.get_by_label_contains(super::LOAD_RECORDING_NO_DATABASE_HOVER);
    assert_eq!(harness.state().requests.open_recording, None);
}

/// Runs until every scan the shown log's filters started has landed: they run
/// on worker threads, and the table draws the matches that have arrived.
fn run_until_the_scans_land(harness: &mut Harness<ViewerState>) {
    // The frame that reads the click or the keystroke is the one that starts
    // the scan: the wait below is only meaningful after it.
    harness.run_steps(1);
    let landed = harness.step_until(|harness| {
        harness
            .state()
            .shown_log()
            .is_some_and(|log| !log.filters().is_query_pending())
    });
    assert!(landed, "the filter scans landed");
    harness.run_steps(2);
}

/// Types `text` into the live filter, then runs the frames its scan needs to
/// land. The field is focused by its own id: the viewer renders further text
/// inputs of its own.
fn type_into_live_filter(harness: &mut Harness<ViewerState>, text: &str) {
    open_live_editor(harness);
    harness.ctx.memory_mut(|memory| {
        memory.request_focus(egui::Id::unique((
            filters::LIVE_FILTER_FIELD_ID,
            harness.state().viewer.selected_log().unwrap(),
        )));
    });
    harness.run_steps(2);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text(text.to_owned()));
    run_until_the_scans_land(harness);
}

#[test]
fn idle_viewer_frames_preserve_cached_map_layers() {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    add_map_highlight(&mut harness, "starting");
    type_into_map_draft(&mut harness, "fix");
    let cached = harness.state_mut().map_matches();
    assert_eq!(cached.layers().len(), 2);
    assert_eq!(cached.match_count(), 4);
    let expected = cached.clone();
    let generation = harness.state().logs.map_matches_generation();

    for _ in 0..3 {
        harness.step();
        let cached = harness.state_mut().map_matches();
        assert_eq!(*cached, expected);
        assert_eq!(harness.state().logs.map_matches_generation(), generation);
    }
}

#[derive(Debug)]
enum MapLayerEdit {
    DisableChip,
    RemovePositionSource,
    WriteLiveFilter,
}

#[rstest]
#[case::live_filter(MapLayerEdit::WriteLiveFilter, Some(LogMatchColor::LayerSlot { index: 0, shared: false }))]
#[case::chip(MapLayerEdit::DisableChip, Some(LogMatchColor::LiveFilter))]
#[case::position_source(MapLayerEdit::RemovePositionSource, None)]
fn viewer_edits_refresh_cached_map_layers(
    #[case] edit: MapLayerEdit,
    #[case] remaining_color: Option<LogMatchColor>,
) {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    add_map_highlight(&mut harness, "starting");
    type_into_map_draft(&mut harness, "fix");
    assert_eq!(harness.state_mut().map_matches().match_count(), 4);
    let generation = harness.state().logs.map_matches_generation();

    match edit {
        MapLayerEdit::DisableChip => toggle_chip(&mut harness, 0, FilterEffect::Map),
        MapLayerEdit::RemovePositionSource => {
            harness.get(By::new().value("walk.gtd")).click();
            harness.run_steps(2);
            harness
                .bottommost_matching(By::new().label(gt_ui_theme::EM_DASH))
                .click();
            harness.run_steps(2);
            assert_eq!(
                harness.state().shown_log().unwrap().associated_recording(),
                None
            );
        }
        MapLayerEdit::WriteLiveFilter => type_into_map_draft(&mut harness, " impossible"),
    }

    let cached = harness.state_mut().map_matches();
    assert_eq!(
        cached.match_count(),
        if remaining_color.is_some() { 2 } else { 0 }
    );
    assert_eq!(
        cached
            .layers()
            .iter()
            .map(|layer| layer.color)
            .collect::<Vec<_>>(),
        remaining_color.into_iter().collect::<Vec<_>>()
    );
    assert_eq!(
        harness.state().logs.map_matches_generation(),
        generation + 1
    );
    harness.state_mut().map_matches();
    assert_eq!(
        harness.state().logs.map_matches_generation(),
        generation + 1
    );
}

/// The count the filter row shows: the lines the table draws, of the log's
/// entries.
fn match_count(harness: &Harness<ViewerState>) -> String {
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::MATCH_COUNT_ID)))
        .accesskit_node()
        .value()
        .unwrap()
}

fn live_filter_text(harness: &Harness<ViewerState>) -> String {
    harness
        .state()
        .shown_log()
        .map(|log| log.filters().live_filter_text().to_owned())
        .unwrap_or_default()
}

fn chips(harness: &Harness<ViewerState>) -> Vec<(String, Vec<FilterEffect>, Option<usize>)> {
    harness
        .state()
        .shown_log()
        .map(|log| {
            log.filters()
                .chips()
                .iter()
                .map(|chip| {
                    (
                        chip.pattern().text().to_owned(),
                        FilterEffect::iter()
                            .filter(|effect| chip.has_effect(*effect))
                            .collect(),
                        chip.layer_slot().map(LayerColorSlot::index),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn type_into_map_draft(harness: &mut Harness<ViewerState>, text: &str) {
    if harness
        .query(
            By::new().predicate(|node| node.author_id() == Some(filters::MAP_HIGHLIGHT_EDITOR_ID)),
        )
        .is_none()
    {
        harness
            .get(
                By::new().predicate(|node| node.author_id() == Some(filters::MAP_HIGHLIGHT_ADD_ID)),
            )
            .click();
        harness.run_steps(2);
    }
    harness.ctx.memory_mut(|memory| {
        memory.request_focus(egui::Id::unique((
            filters::LIVE_FILTER_FIELD_ID,
            harness.state().viewer.selected_log().unwrap(),
        )));
    });
    harness.run_steps(2);
    harness
        .input_mut()
        .events
        .push(egui::Event::Text(text.to_owned()));
    run_until_the_scans_land(harness);
}

fn add_map_highlight(harness: &mut Harness<ViewerState>, text: &str) {
    type_into_map_draft(harness, text);
    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    run_until_the_scans_land(harness);
}

fn add_filter(harness: &mut Harness<ViewerState>, text: &str) {
    type_into_live_filter(harness, text);
    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    run_until_the_scans_land(harness);
}

fn chip_effect_control(
    harness: &Harness<ViewerState>,
    index: usize,
    effect: FilterEffect,
    control: filters::ChipControl,
) -> By<'static> {
    let chip = harness.state().shown_log().unwrap().filters().chips()[index].id();
    let identity = control.identity(chip, effect);
    By::new().predicate(move |node| node.author_id() == Some(identity.as_str()))
}

fn click_chip_effect_action(
    harness: &mut Harness<ViewerState>,
    index: usize,
    effect: FilterEffect,
    action: filters::ChipControl,
) {
    harness
        .get(chip_effect_control(
            harness,
            index,
            effect,
            filters::ChipControl::Overflow,
        ))
        .click();
    harness.run_steps(2);
    harness
        .get(chip_effect_control(harness, index, effect, action))
        .click();
    run_until_the_scans_land(harness);
}

fn group_control(group: FilterGroupId, control: filters::GroupControl) -> By<'static> {
    let identity = control.identity(group);
    By::new().predicate(move |node| node.author_id() == Some(identity.as_str()))
}

fn open_live_editor(harness: &mut Harness<ViewerState>) {
    let group = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .selected_group();
    if harness
        .query(group_control(group, filters::GroupControl::Editor))
        .is_none()
    {
        harness
            .get(group_control(group, filters::GroupControl::Add))
            .scroll_to_me();
        harness.run_steps(2);
        harness
            .get(group_control(group, filters::GroupControl::Add))
            .click_accesskit();
        harness.run_steps(2);
    }
}

fn open_chip_actions(harness: &mut Harness<ViewerState>, index: usize, effect: FilterEffect) {
    if harness
        .query(chip_effect_control(
            harness,
            index,
            effect,
            filters::ChipControl::OtherEffect,
        ))
        .is_none()
    {
        harness
            .get(chip_effect_control(
                harness,
                index,
                effect,
                filters::ChipControl::Overflow,
            ))
            .scroll_to_me();
        harness.run_steps(2);
        harness
            .get(chip_effect_control(
                harness,
                index,
                effect,
                filters::ChipControl::Overflow,
            ))
            .click();
        harness.run_steps(2);
    }
}

fn set_other_chip_effect_only(harness: &mut Harness<ViewerState>, index: usize) {
    let effect = if harness.state().shown_log().unwrap().filters().chips()[index]
        .has_effect(FilterEffect::Table)
    {
        FilterEffect::Table
    } else {
        FilterEffect::Map
    };
    open_chip_actions(harness, index, effect);
    harness
        .get(chip_effect_control(
            harness,
            index,
            effect,
            filters::ChipControl::OtherEffect,
        ))
        .click();
    harness.run_steps(2);
    let chip = harness.state().shown_log().unwrap().filters().chips()[index].id();
    for control in [filters::ChipControl::Overflow, filters::ChipControl::Remove] {
        let identity = control.identity(chip, effect);
        harness
            .get(By::new().predicate(move |node| node.author_id() == Some(identity.as_str())))
            .click();
        harness.run_steps(2);
    }
    run_until_the_scans_land(harness);
}

fn toggle_chip(harness: &mut Harness<ViewerState>, index: usize, effect: FilterEffect) {
    harness
        .get(chip_effect_control(
            harness,
            index,
            effect,
            filters::ChipControl::Enable,
        ))
        .click();
    run_until_the_scans_land(harness);
}

fn remove_chip(harness: &mut Harness<ViewerState>, index: usize, effect: FilterEffect) {
    open_chip_actions(harness, index, effect);
    harness
        .get(chip_effect_control(
            harness,
            index,
            effect,
            filters::ChipControl::Remove,
        ))
        .click();
    run_until_the_scans_land(harness);
}

/// Shows the log named `name`, by clicking its row in the list.
fn select_log(harness: &mut Harness<ViewerState>, name: &str) {
    harness.get_by_label(name).click();
    run_until_the_scans_land(harness);
}

#[test]
fn structured_scope_controls_select_typed_values_and_show_matching_modes() {
    let mut harness = harness_of(
        Vec::new(),
        &[(
            "structured.log",
            "2026-01-01 00:00:00 receiver navsyncd: ERROR: failed\n\
         2026-01-01 00:00:01 receiver navsyncd[123]: INFO: started\n\
         2026-01-01 00:00:02 other kernel: INFO: navsyncd receiver\n",
        )],
    );
    open_live_editor(&mut harness);
    harness.get_by_label(filters::REGEX_TOGGLE_LABEL);
    open_live_editor(&mut harness);
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::LIVE_FILTER_SCOPE_ID)))
        .click();
    harness.run_steps(2);
    for scope in ["Message", "Service", "Level", "Hostname"] {
        harness.get_by_label(scope);
    }
    harness.get_by_label("Service").click();
    run_until_the_scans_land(&mut harness);
    assert!(
        harness
            .query_by_label(filters::REGEX_TOGGLE_LABEL)
            .is_none()
    );
    harness.get_by_label(egui_phosphor::regular::LIST).click();
    harness.run_steps(2);
    harness.get_by_label("navsyncd").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(live_filter_text(&harness), "navsyncd");
    assert_eq!(match_count(&harness), "2 of 3");
    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(harness.get_all_by_label("Exact service").count(), 1);
    assert_eq!(
        harness
            .state()
            .shown_log()
            .unwrap()
            .filters()
            .live_filter_draft()
            .scope(),
        FilterScope::Service
    );
    open_live_editor(&mut harness);
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::LIVE_FILTER_SCOPE_ID)))
        .click();
    harness.run_steps(2);
    harness.get_by_label("Level").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "2 of 3");
    assert!(
        harness
            .get_by_label(filters::ADD_FILTER_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    harness.get_by_label("Choose level…").click();
    harness.run_steps(2);
    for level in ["Debug", "Info", "Warning", "Error"] {
        assert!(harness.get_all_by_label(level).count() >= 1);
    }
    harness.get_by_label("Error").click();
    run_until_the_scans_land(&mut harness);
    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "1 of 3");
    open_live_editor(&mut harness);
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::LIVE_FILTER_SCOPE_ID)))
        .click();
    harness.run_steps(2);
    harness.get_by_label("Hostname").click();
    run_until_the_scans_land(&mut harness);
    type_into_live_filter(&mut harness, "RECEIVER");
    assert_eq!(match_count(&harness), "1 of 3");
    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(harness.get_all_by_label("Exact hostname").count(), 1);
    assert!(
        harness
            .query_by_label(filters::REGEX_TOGGLE_LABEL)
            .is_none()
    );
}

#[test]
fn choosing_and_clearing_a_level_preserves_an_inactive_level_editor() {
    let mut harness = harness_of(
        Vec::new(),
        &[(
            "levels.log",
            "2026-01-01 00:00:00 receiver navsyncd: ERROR: failed\n\
         2026-01-01 00:00:01 receiver navsyncd: INFO: started\n",
        )],
    );
    open_live_editor(&mut harness);
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::LIVE_FILTER_SCOPE_ID)))
        .click();
    harness.run_steps(2);
    harness.get_by_label("Level").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "2 of 2");
    assert!(
        harness
            .get_by_label(filters::ADD_FILTER_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    harness.get_by_label("Choose level…").click();
    harness.run_steps(2);
    harness.get_by_label("Error").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "1 of 2");
    harness.get_by_label("Clear condition").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "2 of 2");
    harness.get_by_label("Choose level…");
    assert!(
        harness
            .get_by_label(filters::ADD_FILTER_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    harness.get_by_label("Choose level…").click();
    harness.run_steps(2);
    harness.get_by_label("Info").click();
    run_until_the_scans_land(&mut harness);
    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "1 of 2");
    harness.get_by_label("Info");
    assert!(harness.query_by_label("Choose level…").is_none());
    open_live_editor(&mut harness);
    harness.get_by_label("Choose level…");
    assert!(
        harness
            .get_by_label(filters::ADD_FILTER_LABEL)
            .accesskit_node()
            .is_disabled()
    );
}

#[rstest]
#[case::service(
    "Service",
    "Match the recognized service identity exactly, ignoring case"
)]
#[case::hostname("Hostname", "Match the recognized hostname exactly, ignoring case")]
fn structured_editor_help_describes_exact_field_matching(#[case] scope: &str, #[case] help: &str) {
    let mut harness = harness_with(Vec::new());
    open_live_editor(&mut harness);
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::LIVE_FILTER_SCOPE_ID)))
        .click();
    harness.run_steps(2);
    harness.get_by_label(scope).click();
    run_until_the_scans_land(&mut harness);
    harness.hover_and_settle(By::new().role(Role::TextInput), TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.get(By::new().role(Role::Label).label(help));
}

#[test]
fn typing_a_filter_leaves_the_table_showing_the_lines_it_matches() {
    let mut harness = harness_with(Vec::new());
    assert_eq!(match_count(&harness), "6 of 6");

    type_into_live_filter(&mut harness, "fix");

    assert_eq!(match_count(&harness), "2 of 6");
    harness.get_by_label("2 of 6");
    assert!(
        harness.query_by_label(FIRST_ENTRY_TIMESTAMP).is_none(),
        "a line the filter misses leaves the table"
    );
    harness.get_by_label("Boot 1 · up 2s · 3 entries");
    harness.get_by_label("Boot 2 · up 10s · 3 entries");
}

/// A boot session the filter leaves nothing of takes its divider with it.
#[test]
fn a_boot_the_filter_empties_loses_its_divider() {
    let mut harness = harness_with(Vec::new());

    type_into_live_filter(&mut harness, "telemetry");

    assert_eq!(match_count(&harness), "1 of 6");
    harness.get_by_label("Boot 2 · up 10s · 3 entries");
    assert!(
        harness
            .query_by_label("Boot 1 · up 2s · 3 entries")
            .is_none(),
        "the first boot has no line the filter matched"
    );
}

/// The terms of a plain filter match in any order. A regex matches the message
/// as one pattern.
#[test]
fn the_regex_toggle_switches_what_the_field_means() {
    let mut harness = harness_with(Vec::new());
    type_into_live_filter(&mut harness, "acquired fix");
    assert_eq!(match_count(&harness), "2 of 6");

    harness.get_by_label(filters::REGEX_TOGGLE_LABEL).click();
    run_until_the_scans_land(&mut harness);

    assert_eq!(
        match_count(&harness),
        "0 of 6",
        "no message holds the terms in the order the regex demands"
    );
    assert!(
        harness
            .state()
            .shown_log()
            .is_some_and(|log| log.filters().live_filter_is_regex()),
        "the toggle belongs to the field, and stays on for the next filter"
    );
}

#[test]
fn an_invalid_regex_is_reported_under_the_field_and_leaves_the_table_whole() {
    let mut harness = harness_with(Vec::new());
    open_live_editor(&mut harness);
    harness.get_by_label(filters::REGEX_TOGGLE_LABEL).click();
    harness.run_steps(2);

    type_into_live_filter(&mut harness, "navsyncd(");

    harness.get_by_label_contains("unclosed group");
    assert_eq!(match_count(&harness), "6 of 6");
    harness.get_by_label(FIRST_ENTRY_TIMESTAMP);
    assert!(
        harness
            .get_by_label(filters::ADD_FILTER_LABEL)
            .accesskit_node()
            .is_disabled(),
        "there is nothing to add while the pattern does not compile"
    );
}

#[test]
fn adding_a_filter_grays_out_while_the_field_is_empty() {
    let mut harness = harness_with(Vec::new());
    open_live_editor(&mut harness);
    assert!(
        harness
            .get_by_label(filters::ADD_FILTER_LABEL)
            .accesskit_node()
            .is_disabled()
    );

    type_into_live_filter(&mut harness, "fix");

    assert!(
        !harness
            .get_by_label(filters::ADD_FILTER_LABEL)
            .accesskit_node()
            .is_disabled(),
        "a written filter can become a chip"
    );
}

#[test]
fn adding_a_filter_preserves_the_visible_entries_and_empties_the_field() {
    let mut harness = harness_with(Vec::new());
    type_into_live_filter(&mut harness, "fix");
    let visible = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .visible_entries()
        .clone();
    harness.hover_and_settle(
        By::new().label(filters::ADD_FILTER_LABEL),
        TOOLTIP_DELAY_FRAMES,
    );
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.get_by_label("Add this as a table filter");
    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    harness.run_steps(2);
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(*stack.visible_entries(), visible);
    assert_eq!(match_count(&harness), "2 of 6");
    assert!(
        stack
            .chips()
            .first()
            .unwrap()
            .is_enabled(FilterEffect::Table)
    );

    assert_eq!(
        chips(&harness),
        [("fix".to_owned(), vec![FilterEffect::Table], None)]
    );
    assert_eq!(live_filter_text(&harness), "");
    harness.get_by_label("fix");
    assert!(harness.query_by_label(filters::ADD_FILTER_LABEL).is_none());
    assert!(harness.query_by_label("Clear condition").is_none());
}

#[test]
fn additive_chip_actions_preserve_table_results_and_independent_map_matches() {
    let log = LOG_WITH_EVERY_ROW_KIND.replacen("fix acquired", "fix lost", 1);
    let mut harness = harness_of(vec![recording("walk.gtd", 55.0)], &[("nav.log", &log)]);
    add_filter(&mut harness, "fix");
    assert_eq!(match_count(&harness), "2 of 6");
    assert_eq!(harness.state_mut().map_matches().match_count(), 0);
    assert!(harness.query_by_label("Also highlight on map").is_none());
    click_chip_effect_action(
        &mut harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::OtherEffect,
    );
    assert_eq!(match_count(&harness), "2 of 6");
    assert_eq!(
        chips(&harness),
        [(
            "fix".to_owned(),
            vec![FilterEffect::Map, FilterEffect::Table],
            Some(0)
        )]
    );
    assert_eq!(harness.query_all(By::new().label("fix")).count(), 2);
    assert_eq!(harness.state_mut().map_matches().match_count(), 2);
    let map_identity =
        chip_effect_control(&harness, 0, FilterEffect::Map, filters::ChipControl::Enable);
    let table_identity = chip_effect_control(
        &harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::Enable,
    );
    assert!(
        harness.get(table_identity.clone()).rect().bottom()
            < harness.get(map_identity.clone()).rect().top()
    );
    add_filter(&mut harness, "acquired");
    assert_eq!(match_count(&harness), "1 of 6");
    assert_eq!(harness.state_mut().map_matches().match_count(), 2);
}

#[rstest]
#[case::message(FilterScope::Message, "fix", 2)]
#[case::service(FilterScope::Service, "navsyncd", 4)]
fn map_condition_entry_previews_and_commits_without_filtering_table(
    #[case] scope: FilterScope,
    #[case] text: &str,
    #[case] matches: usize,
) {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    let id = harness.state().first_loaded_log();
    let cached_rows = {
        let state = harness.state_mut();
        state
            .viewer
            .table_rows(state.logs.get_by_id(id).unwrap(), id)
    };
    harness.get_by_label("Map highlights");
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::MAP_HIGHLIGHT_ADD_ID)))
        .click();
    harness.run_steps(2);
    let editor =
        By::new().predicate(|node| node.author_id() == Some(filters::MAP_HIGHLIGHT_EDITOR_ID));
    assert!(harness.get(editor.clone()).accesskit_node().is_focused());
    if scope != FilterScope::Message {
        harness
            .get(
                By::new().predicate(|node| node.author_id() == Some(filters::LIVE_FILTER_SCOPE_ID)),
            )
            .click();
        harness.run_steps(2);
        harness.get_by_label(scope.to_string().as_str()).click();
        run_until_the_scans_land(&mut harness);
        harness.ctx.memory_mut(|memory| {
            memory.request_focus(egui::Id::unique((
                filters::LIVE_FILTER_FIELD_ID,
                harness.state().viewer.selected_log().unwrap(),
            )))
        });
        harness.run_steps(2);
    }
    harness
        .input_mut()
        .events
        .push(egui::Event::Text(text.to_owned()));
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "6 of 6");
    assert_eq!(harness.state_mut().map_matches().match_count(), matches);
    let state = harness.state_mut();
    assert!(Arc::ptr_eq(
        &cached_rows,
        &state
            .viewer
            .table_rows(state.logs.get_by_id(id).unwrap(), id)
    ));

    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    run_until_the_scans_land(&mut harness);
    assert!(harness.query(editor).is_none());
    let stack = harness.state().shown_log().unwrap().filters();
    assert_eq!(stack.chips().len(), 1);
    let chip = stack.chips().first().unwrap();
    assert!(chip.has_effect(FilterEffect::Map));
    assert!(!chip.has_effect(FilterEffect::Table));
    assert_eq!(match_count(&harness), "6 of 6");
    assert_eq!(harness.state_mut().map_matches().match_count(), matches);
    let state = harness.state_mut();
    assert!(Arc::ptr_eq(
        &cached_rows,
        &state
            .viewer
            .table_rows(state.logs.get_by_id(id).unwrap(), id)
    ));
}

#[test]
fn changing_editor_destination_and_switching_logs_preserves_visible_drafts() {
    let mut harness = harness_of(
        Vec::new(),
        &[
            ("first.log", LOG_WITH_EVERY_ROW_KIND),
            ("second.log", BOOLEAN_FILTER_LOG),
        ],
    );
    select_log(&mut harness, "first.log");
    type_into_live_filter(&mut harness, "fix");
    assert_eq!(match_count(&harness), "2 of 6");
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::MAP_HIGHLIGHT_ADD_ID)))
        .click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(live_filter_text(&harness), "fix");
    assert_eq!(match_count(&harness), "6 of 6");
    select_log(&mut harness, "second.log");
    assert!(harness.query_by_label(filters::ADD_FILTER_LABEL).is_none());
    select_log(&mut harness, "first.log");
    harness.get(
        By::new().predicate(|node| node.author_id() == Some(filters::MAP_HIGHLIGHT_EDITOR_ID)),
    );
    assert_eq!(match_count(&harness), "6 of 6");
    open_live_editor(&mut harness);
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "2 of 6");
    harness.get_by_label("Cancel").click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "6 of 6");
    assert_eq!(live_filter_text(&harness), "");
    assert!(harness.query_by_label(filters::ADD_FILTER_LABEL).is_none());
}

#[rstest]
#[case::dark(egui::Theme::Dark)]
#[case::light(egui::Theme::Light)]
fn disabled_chip_effects_mute_text_fill_border_and_map_swatch(#[case] theme: egui::Theme) {
    let mut harness = rendering_harness_with(Vec::new());
    harness.inner.ctx.set_theme(theme);
    harness.inner.run_steps(3);
    add_filter(&mut harness.inner, "fix");
    click_chip_effect_action(
        &mut harness.inner,
        0,
        FilterEffect::Table,
        filters::ChipControl::OtherEffect,
    );
    let palette = gt_ui_theme::log_layer_slot_color(0).resolve(theme == egui::Theme::Dark);
    for effect in [FilterEffect::Table, FilterEffect::Map] {
        toggle_chip(&mut harness.inner, 0, effect);
        assert_eq!(
            harness
                .inner
                .get(chip_effect_control(
                    &harness.inner,
                    0,
                    effect,
                    filters::ChipControl::Enable
                ))
                .accesskit_node()
                .data()
                .toggled(),
            Some(Toggled::False)
        );
        let value = harness
            .inner
            .get(chip_effect_control(
                &harness.inner,
                0,
                effect,
                filters::ChipControl::Value,
            ))
            .rect();
        let visuals = harness.inner.ctx.global_style().visuals.clone();
        let shapes = &harness.inner.output().shapes;
        let text = shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.visual_bounding_rect().intersects(value) => {
                    Some(text)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(
            text.galley.job.sections.first().unwrap().format.color,
            visuals.weak_text_color()
        );
        let frame = shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.rect.contains_rect(value)
                        && rect.rect.height() < value.height() * 2.0 =>
                {
                    Some(rect)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(frame.fill, visuals.faint_bg_color);
        let border_color = visuals.widgets.noninteractive.bg_stroke.color;
        assert!(shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Rect(rect) => rect.rect == frame.rect && rect.stroke.color == border_color,
            egui::Shape::LineSegment { points, stroke } =>
                frame.rect.contains(points[0])
                    && frame.rect.contains(points[1])
                    && stroke.color == border_color,
            _ => false,
        }));
        if effect == FilterEffect::Map {
            assert!(shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Rect(rect) =>
                    frame.rect.contains_rect(rect.rect) && rect.fill == border_color,
                _ => false,
            }));
            assert!(!shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Rect(rect) =>
                    frame.rect.contains_rect(rect.rect)
                        && (rect.fill == palette || rect.stroke.color == palette),
                _ => false,
            }));
        }
        let other = if effect == FilterEffect::Table {
            FilterEffect::Map
        } else {
            FilterEffect::Table
        };
        let other_value = harness
            .inner
            .get(chip_effect_control(
                &harness.inner,
                0,
                other,
                filters::ChipControl::Value,
            ))
            .rect();
        let other_text = shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.visual_bounding_rect().intersects(other_value) => {
                    Some(text)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(
            other_text.galley.job.sections.first().unwrap().format.color,
            visuals.text_color()
        );
        harness.snapshot_with_color_tolerance(
            &format!("log_viewer_disabled_{effect:?}_effect_{theme:?}").to_ascii_lowercase(),
        );
        toggle_chip(&mut harness.inner, 0, effect);
    }
}

#[test]
fn summary_disclosure_shows_expansion_state_and_details_action() {
    let mut harness = harness_with(Vec::new());
    let disclosure =
        By::new().predicate(|node| node.author_id() == Some(super::SUMMARY_DISCLOSURE_ID));
    let summary = harness.state().shown_log().unwrap().parse_summary_line();
    for (expanded, caret, action) in [
        (false, super::ICON_CARET_RIGHT, "Show log details"),
        (true, super::ICON_CARET_DOWN, "Hide log details"),
    ] {
        let node = harness.get(disclosure.clone());
        assert_eq!(node.accesskit_node().data().is_expanded(), Some(expanded));
        assert_eq!(node.accesskit_node().description().as_deref(), Some(action));
        harness.get_by_label(format!("{caret} {summary}").as_str());
        assert_eq!(harness.query_by_label("Boots").is_some(), expanded);
        node.click();
        harness.run_steps(2);
    }
    assert_eq!(harness.state().viewer.active_state().inspector, None);
}

#[test]
fn chip_effect_enable_and_remove_actions_preserve_the_other_effect() {
    let log = LOG_WITH_EVERY_ROW_KIND.replacen("fix acquired", "fix lost", 1);
    let mut harness = harness_of(vec![recording("walk.gtd", 55.0)], &[("nav.log", &log)]);
    add_filter(&mut harness, "fix");
    click_chip_effect_action(
        &mut harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::OtherEffect,
    );
    add_filter(&mut harness, "acquired");
    let map_identity =
        chip_effect_control(&harness, 0, FilterEffect::Map, filters::ChipControl::Enable);
    harness.get(map_identity.clone()).click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(match_count(&harness), "1 of 6");
    assert_eq!(harness.state_mut().map_matches().match_count(), 0);
    harness.get(map_identity).click();
    run_until_the_scans_land(&mut harness);
    click_chip_effect_action(
        &mut harness,
        0,
        FilterEffect::Table,
        filters::ChipControl::Remove,
    );
    assert_eq!(harness.state_mut().map_matches().match_count(), 2);
    assert_eq!(match_count(&harness), "1 of 6");
    open_chip_actions(&mut harness, 0, FilterEffect::Map);
    assert!(harness.query_by_label(filters::MOVE_FILTER_LABEL).is_none());
    harness
        .get(chip_effect_control(
            &harness,
            0,
            FilterEffect::Map,
            filters::ChipControl::OtherEffect,
        ))
        .click();
    run_until_the_scans_land(&mut harness);
    assert_eq!(harness.state_mut().map_matches().match_count(), 2);
    assert_eq!(match_count(&harness), "1 of 6");
    click_chip_effect_action(
        &mut harness,
        0,
        FilterEffect::Map,
        filters::ChipControl::Remove,
    );
    assert_eq!(match_count(&harness), "1 of 6");
    assert_eq!(harness.state_mut().map_matches().match_count(), 0);
}

#[test]
fn table_filters_and_map_highlights_use_separate_rows() {
    let mut harness = harness_with(Vec::new());
    add_map_highlight(&mut harness, "starting");
    add_filter(&mut harness, "fix");
    add_filter(&mut harness, "acquired");
    let table_row = harness.get_by_label("Table filters").rect();
    let highlight_row = harness.get_by_label("Map highlights").rect();
    assert!(table_row.bottom() < highlight_row.top());
    assert!(harness.get_by_label("fix").rect().center().y < highlight_row.top());
    assert!(harness.get_by_label("acquired").rect().center().y < highlight_row.top());
    assert!(harness.get_by_label("starting").rect().center().y > table_row.bottom());

    toggle_chip(&mut harness, 0, FilterEffect::Map);
    let stack_chips = harness.state().shown_log().unwrap().filters().chips();
    assert_eq!(
        stack_chips
            .iter()
            .map(
                |chip| chip.is_enabled(if chip.has_effect(FilterEffect::Table) {
                    FilterEffect::Table
                } else {
                    FilterEffect::Map
                })
            )
            .collect::<Vec<_>>(),
        [false, true, true]
    );
    remove_chip(&mut harness, 0, FilterEffect::Map);
    assert_eq!(
        chips(&harness),
        [
            ("fix".to_owned(), vec![FilterEffect::Table], None),
            ("acquired".to_owned(), vec![FilterEffect::Table], None),
        ]
    );
}

#[test]
fn unticking_a_chip_takes_it_out_of_the_table_and_ticking_it_puts_it_back() {
    let mut harness = harness_with(Vec::new());
    add_filter(&mut harness, "fix");
    assert_eq!(match_count(&harness), "2 of 6");

    toggle_chip(&mut harness, 0, FilterEffect::Table);
    assert_eq!(match_count(&harness), "6 of 6");

    toggle_chip(&mut harness, 0, FilterEffect::Table);
    assert_eq!(
        match_count(&harness),
        "2 of 6",
        "a chip ticked again filters as it did before"
    );
}

#[test]
fn removing_a_chip_frees_the_colour_it_drew_in() {
    let mut harness = harness_with(Vec::new());
    add_map_highlight(&mut harness, "fix");
    add_map_highlight(&mut harness, "starting");

    remove_chip(&mut harness, 0, FilterEffect::Map);
    add_map_highlight(&mut harness, "telemetry");

    assert_eq!(
        chips(&harness),
        [
            ("starting".to_owned(), vec![FilterEffect::Map], Some(1)),
            ("telemetry".to_owned(), vec![FilterEffect::Map], Some(0)),
        ],
        "the freed colour is the lowest one free again"
    );
}

/// Each log keeps the filter it was written for: the field switches with the
/// selector.
#[test]
fn the_live_filter_belongs_to_the_log_it_was_written_for() {
    let mut harness = harness_of(
        Vec::new(),
        &[
            ("navsyncd.log", LOG_WITH_EVERY_ROW_KIND),
            ("hal-powerd.log", SECOND_LOG),
        ],
    );
    assert_eq!(
        harness.state().shown_log().map(LoadedLog::name),
        Some("hal-powerd.log"),
        "the viewer opens on the log that loaded last"
    );

    type_into_live_filter(&mut harness, "battery low");
    assert_eq!(match_count(&harness), "1 of 2");

    select_log(&mut harness, "navsyncd.log");

    assert_eq!(match_count(&harness), "6 of 6");
    assert_eq!(
        live_filter_text(&harness),
        "",
        "the log that was filtered is the one holding the filter"
    );

    select_log(&mut harness, "hal-powerd.log");

    assert_eq!(match_count(&harness), "1 of 2");
    assert_eq!(live_filter_text(&harness), "battery low");
}

fn keyboard_scroll_harness() -> Harness<'static, ViewerState> {
    let log = long_log(LONG_LOG_ENTRIES);
    let mut harness = harness_of(Vec::new(), &[("navsyncd.log", log.as_str())]);
    table_focus::focus_table(&mut harness);
    harness
}

/// Presses `key` and runs the frames the step takes to show. The rows move on
/// the frame after the press: egui applies a scroll once the table has drawn.
fn press_scroll_key(harness: &mut Harness<ViewerState>, key: egui::Key) {
    harness.input_mut().events.push(egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run_steps(2);
}

/// How far the table has scrolled, read off the lines it draws. The index of a
/// drawn entry and the position of its timestamp give the offset: every entry
/// row's timestamp sits the same distance below the top of its row.
struct TableScroll {
    /// The step between two rows the table draws.
    row_height_px: f32,

    /// Where the first entry's timestamp sits while the table is at the top.
    first_entry_y: f32,
}

impl TableScroll {
    /// Measures `harness`, whose table is scrolled to the top.
    fn of(harness: &Harness<ViewerState>) -> Self {
        let first_entry_y = entry_timestamp_y(harness, 0);
        Self {
            row_height_px: entry_timestamp_y(harness, 1) - first_entry_y,
            first_entry_y,
        }
    }

    /// How far down the log the table is scrolled, in points.
    fn offset_px(&self, harness: &Harness<ViewerState>) -> f32 {
        let drawn = (0..LONG_LOG_ENTRIES)
            .find(|&index| {
                harness
                    .query_by_label(long_log_entry_timestamp(index).as_str())
                    .is_some()
            })
            .expect("the table draws an entry of the log");
        self.first_entry_y + drawn as f32 * self.row_height_px - entry_timestamp_y(harness, drawn)
    }
}

/// Where the timestamp of [`long_log`]'s entry `index` is drawn.
fn entry_timestamp_y(harness: &Harness<ViewerState>, index: usize) -> f32 {
    harness
        .get_by_label(long_log_entry_timestamp(index).as_str())
        .rect()
        .top()
}

/// The rows the table contains: one per visible entry, plus the divider the
/// boot session opens with.
fn table_row_count(harness: &Harness<ViewerState>) -> usize {
    harness
        .state()
        .shown_log()
        .map(|log| line_table::LineTableRows::of(log).len())
        .expect("a log is shown")
}

/// Pages to the end of the log and reads the furthest the table scrolled.
fn scroll_to_the_end(harness: &mut Harness<ViewerState>, scroll: &TableScroll) -> f32 {
    let mut furthest = scroll.offset_px(harness);
    for _ in 0..PAGE_STEPS_TO_THE_END {
        press_scroll_key(harness, egui::Key::PageDown);
        let reached = scroll.offset_px(harness);
        if reached <= furthest {
            return furthest;
        }
        furthest = reached;
    }
    panic!("the table reaches the end of the log within {PAGE_STEPS_TO_THE_END} page steps");
}

#[test]
fn arrow_down_scrolls_the_table_one_row_and_arrow_up_scrolls_it_back() {
    let mut harness = keyboard_scroll_harness();
    let scroll = TableScroll::of(&harness);

    press_scroll_key(&mut harness, egui::Key::ArrowDown);

    assert!(
        (scroll.offset_px(&harness) - scroll.row_height_px).abs() < SCROLL_READING_TOLERANCE_PX,
        "one press of Arrow Down scrolls the table by one row of {} points, and it scrolled {} \
         points",
        scroll.row_height_px,
        scroll.offset_px(&harness)
    );

    press_scroll_key(&mut harness, egui::Key::ArrowUp);

    assert!(
        scroll.offset_px(&harness).abs() < SCROLL_READING_TOLERANCE_PX,
        "Arrow Up scrolls the table back to the head of the log"
    );
}

#[test]
fn page_down_scrolls_the_table_by_the_height_it_shows() {
    let mut harness = keyboard_scroll_harness();
    let scroll = TableScroll::of(&harness);

    press_scroll_key(&mut harness, egui::Key::PageDown);
    let one_page_px = scroll.offset_px(&harness);

    // Where egui stops the scroll shows how much of the log the table draws at
    // once: at the end, the bottom of the last row meets the bottom of the
    // table.
    let furthest_px = scroll_to_the_end(&mut harness, &scroll);
    let shown_px = table_row_count(&harness) as f32 * scroll.row_height_px - furthest_px;
    assert!(
        (one_page_px - shown_px).abs() < SCROLL_READING_TOLERANCE_PX,
        "one press of Page Down scrolls the table by the {shown_px} points it shows, and it \
         scrolled {one_page_px} points"
    );
}

/// The virtualized rows step by the height a row draws at, which keeps a
/// scroll of any size on the distance it was sent.
#[test]
fn a_wheel_scroll_over_the_table_moves_its_lines_by_the_points_it_sends() {
    let mut harness = keyboard_scroll_harness();
    let scroll = TableScroll::of(&harness);
    let table = harness
        .window_rect(LOG_VIEWER_TITLE)
        .expect("the viewer window is shown")
        .center();

    harness.scroll_wheel_at(table, -WHEEL_SCROLL_PX, WHEEL_SETTLE_FRAMES);

    let scrolled_px = scroll.offset_px(&harness);
    assert!(
        (scrolled_px - WHEEL_SCROLL_PX).abs() < SCROLL_READING_TOLERANCE_PX,
        "a wheel scroll of {WHEEL_SCROLL_PX} points moved the lines {scrolled_px} points"
    );
}

#[derive(Clone, Copy)]
enum ViewerScrollRegion {
    Header,
    Summary,
    Table,
}

impl ViewerScrollRegion {
    fn anchor_label(self) -> String {
        match self {
            Self::Header => "Notice 4".to_owned(),
            Self::Table => long_log_entry_timestamp(5),
            Self::Summary => "Structural lines".to_owned(),
        }
    }
}

#[rstest]
fn switching_logs_restores_each_scroll_region_and_reloading_starts_at_the_top(
    #[values(
        ViewerScrollRegion::Header,
        ViewerScrollRegion::Table,
        ViewerScrollRegion::Summary
    )]
    region: ViewerScrollRegion,
) {
    const OVERFLOWING_BOOT_SESSION_COUNT: usize = 20;
    const OVERFLOWING_NOTICE_COUNT: usize = 20;

    let boots: String = (0..OVERFLOWING_BOOT_SESSION_COUNT)
        .map(|index| {
            format!("--- Device reboot ---\n2026-05-29 19:00:00 navsyncd: boot session {index}\n")
        })
        .collect();
    let first = format!("{}{boots}", long_log(LONG_LOG_ENTRIES));
    let second = first.replace("entry", "other");
    let mut state = viewer_state(
        Vec::new(),
        &[
            ("first.log", first.as_str()),
            ("second.log", second.as_str()),
        ],
    );
    match region {
        ViewerScrollRegion::Header => {
            state.viewer.notices = (0..OVERFLOWING_NOTICE_COUNT)
                .map(|index| format!("Notice {index}"))
                .collect();
        }
        ViewerScrollRegion::Summary => {
            let ids: Vec<_> = state.logs.iter_with_ids().map(|(id, _)| id).collect();
            for id in ids {
                state.viewer.log_state_mut(id).inspector = Some(InspectorSection::ShowSummary);
            }
        }
        ViewerScrollRegion::Table => {}
    }
    let first_id = state.first_loaded_log();
    let second_id = state
        .viewer
        .selected_log()
        .expect("the second log is selected");
    state.viewer.open_on_log(first_id);
    let mut harness = harness_from(state);
    let anchor = region.anchor_label();
    let initial_y = harness.get_by_label(&anchor).rect().top();
    let scroll_position = harness.get_by_label(&anchor).rect().center();

    harness.scroll_wheel_at(scroll_position, -WHEEL_SCROLL_PX, WHEEL_SETTLE_FRAMES);
    let first_y = harness.get_by_label(&anchor).rect().top();
    assert!((initial_y - first_y - WHEEL_SCROLL_PX).abs() < SCROLL_READING_TOLERANCE_PX);

    harness.state_mut().viewer.open_on_log(second_id);
    harness.run_steps(3);
    assert!(
        (harness.get_by_label(&anchor).rect().top() - initial_y).abs()
            < SCROLL_READING_TOLERANCE_PX
    );
    harness.scroll_wheel_at(scroll_position, -2.0 * WHEEL_SCROLL_PX, WHEEL_SETTLE_FRAMES);
    let second_y = harness.get_by_label(&anchor).rect().top();
    assert!((initial_y - second_y - 2.0 * WHEEL_SCROLL_PX).abs() < SCROLL_READING_TOLERANCE_PX);

    for (id, expected_y) in [(first_id, first_y), (second_id, second_y)] {
        harness.state_mut().viewer.open_on_log(id);
        harness.run_steps(3);
        assert!(
            (harness.get_by_label(&anchor).rect().top() - expected_y).abs()
                < SCROLL_READING_TOLERANCE_PX
        );
    }

    let unloaded = harness
        .state_mut()
        .logs
        .remove_by_id(second_id)
        .expect("the second log is loaded");
    harness.run_steps(3);
    let reloaded_id = harness.state_mut().logs.push(unloaded).id();
    assert_ne!(reloaded_id, second_id);
    harness.state_mut().viewer.open_on_log(reloaded_id);
    harness.run_steps(3);
    if matches!(region, ViewerScrollRegion::Summary) {
        unfold_the_summary_panel(&mut harness);
    }
    assert!(
        (harness.get_by_label(&anchor).rect().top() - initial_y).abs()
            < SCROLL_READING_TOLERANCE_PX
    );
}

#[test]
fn clicking_fixed_tabs_preserves_each_logs_header_offset() {
    const OVERFLOWING_NOTICE_COUNT: usize = 40;
    let first = long_log(LONG_LOG_ENTRIES);
    let second = first.replace("entry", "other");
    let mut state = viewer_state(
        Vec::new(),
        &[("first.log", &first), ("second.log", &second)],
    );
    state.viewer.notices = (0..OVERFLOWING_NOTICE_COUNT)
        .map(|index| format!("Notice {index}"))
        .collect();
    state.viewer.open_on_log(state.first_loaded_log());
    let mut harness = harness_from(state);
    let tab_y = harness.get_by_label("second.log").rect().top();
    let initial_y = harness.get_by_label("Notice 4").rect().top();
    let header = harness.get_by_label("Notice 4").rect().center();
    harness.scroll_wheel_at(header, -WHEEL_SCROLL_PX, WHEEL_SETTLE_FRAMES);
    let saved_y = harness.get_by_label("Notice 4").rect().top();
    assert!((initial_y - saved_y - WHEEL_SCROLL_PX).abs() < SCROLL_READING_TOLERANCE_PX);
    select_log(&mut harness, "second.log");
    assert!(
        (harness.get_by_label("Notice 4").rect().top() - initial_y).abs()
            < SCROLL_READING_TOLERANCE_PX
    );
    select_log(&mut harness, "first.log");
    assert!(
        (harness.get_by_label("Notice 4").rect().top() - saved_y).abs()
            < SCROLL_READING_TOLERANCE_PX
    );
    assert_eq!(harness.get_by_label("second.log").rect().top(), tab_y);
}

#[test]
fn map_navigation_overrides_the_target_logs_restored_table_offset() {
    let first = long_log(LONG_LOG_ENTRIES);
    let second = first.replace("entry", "other");
    let mut harness = harness_of(
        Vec::new(),
        &[
            ("first.log", first.as_str()),
            ("second.log", second.as_str()),
        ],
    );
    let first_id = harness.state().first_loaded_log();
    select_log(&mut harness, "first.log");
    let scroll = TableScroll::of(&harness);
    harness.state_mut().viewer.active_state_mut().scroll_to_row = Some(10);
    harness.run_steps(3);
    let previous_offset = scroll.offset_px(&harness);
    select_log(&mut harness, "second.log");

    harness.state_mut().clicked_glyph = Some(LogMatchGlyph {
        log: first_id,
        color: LogMatchColor::LiveFilter,
        entry_indices: vec![CLICKED_ENTRY],
    });
    harness.run_steps(3);

    assert_eq!(harness.state().viewer.selected_log(), Some(first_id));
    let expected_row = harness
        .state()
        .shown_log()
        .and_then(|log| line_table::LineTableRows::of(log).row_of_entry_at_or_after(CLICKED_ENTRY))
        .expect("the clicked entry has a table row");
    assert!(scroll.offset_px(&harness) > previous_offset);
    assert!(
        (scroll.offset_px(&harness) - expected_row as f32 * scroll.row_height_px).abs()
            < SCROLL_READING_TOLERANCE_PX
    );
    harness.get_by_label(long_log_entry_timestamp(CLICKED_ENTRY).as_str());
    select_log(&mut harness, "second.log");
    select_log(&mut harness, "first.log");
    harness.get_by_label(long_log_entry_timestamp(CLICKED_ENTRY).as_str());
}

#[test]
fn a_scrolling_key_leaves_the_table_where_it_is_while_the_live_filter_has_focus() {
    let mut harness = keyboard_scroll_harness();
    open_live_editor(&mut harness);
    let scroll = TableScroll::of(&harness);
    harness.ctx.memory_mut(|memory| {
        memory.request_focus(egui::Id::unique((
            filters::LIVE_FILTER_FIELD_ID,
            harness.state().viewer.selected_log().unwrap(),
        )));
    });
    harness.run_steps(2);

    press_scroll_key(&mut harness, egui::Key::ArrowDown);

    assert!(
        scroll.offset_px(&harness).abs() < SCROLL_READING_TOLERANCE_PX,
        "the arrow keys belong to the field being typed in"
    );
}

#[test]
fn a_focused_table_scrolls_while_the_pointer_rests_outside_the_window() {
    let mut harness = keyboard_scroll_harness();
    let scroll = TableScroll::of(&harness);
    harness.hover_at(POINTER_OFF_EVERY_WINDOW);
    harness.run_steps(2);

    press_scroll_key(&mut harness, egui::Key::ArrowDown);

    assert!(
        (scroll.offset_px(&harness) - scroll.row_height_px).abs() < SCROLL_READING_TOLERANCE_PX
    );
}

/// A log whose lines are longer and more numerous than any audit viewport
/// shows: an unbroken message stresses the width, the row count the height.
fn oversized_log_text() -> String {
    let unbroken = gt_test_utils::oversized_text('e');
    (0..OVERSIZED_ROW_COUNT)
        .map(|index| format!("2026-05-29 18:48:25 navsyncd[{index}]: {unbroken}\n"))
        .collect()
}

/// The log viewer keeps its footer controls reachable at any viewport, and an
/// unbroken log line scrolls inside the table.
#[rstest::rstest]
fn log_viewer_window_fits_every_viewport(
    #[values(CRAMPED_VIEWPORT, NARROW_VIEWPORT, SHORT_VIEWPORT)] viewport: egui::Vec2,
) {
    let mut state = viewer_state(Vec::new(), &[("navsyncd.log", &oversized_log_text())]);
    // Every part of the window at once: the notices, the parse summary the
    // header unfolds, and the table.
    state
        .viewer
        .report_warning(gt_test_utils::oversized_text('w'));
    state.viewer.active_state_mut().inspector = Some(InspectorSection::ShowSummary);
    let id = state.logs.first_id().expect("fixture log");
    let (stack, _) = state.logs.filter_stack_mut_by_id(id).unwrap();
    for group in 0..5 {
        if group > 0 {
            let next = stack.create_group();
            stack.select_group(next);
        }
        for condition in 0..3 {
            stack.set_live_filter_text(&format!(
                "group {group} condition {condition} with a long filter"
            ));
            stack.add_live_filter_as_chip();
        }
    }
    stack.wait_for_queries();
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_size(viewport)
        .build_ui_state(viewer_ui, state);
    harness.run_steps(8);

    harness.assert_window_fits_the_viewport(AuditedWindow::titled(LOG_VIEWER_TITLE));
    harness.assert_control_is_reachable(
        AuditedWindow::titled(LOG_VIEWER_TITLE),
        ControlLabel("Positions from"),
    );
    harness
        .get_by_label(filters::NEW_GROUP_LABEL)
        .scroll_to_me();
    harness.run_steps(WHEEL_SETTLE_FRAMES);
    harness.assert_control_is_reachable(
        AuditedWindow::titled(LOG_VIEWER_TITLE),
        ControlLabel(filters::NEW_GROUP_LABEL),
    );
    open_live_editor(&mut harness);
    harness.get_by_label("Cancel").scroll_to_me();
    harness.run_steps(WHEEL_SETTLE_FRAMES);
    harness.assert_control_is_reachable(
        AuditedWindow::titled(LOG_VIEWER_TITLE),
        ControlLabel("Cancel"),
    );
    harness
        .get(By::new().predicate(|node| node.author_id() == Some(filters::MAP_HIGHLIGHT_ADD_ID)))
        .click_accesskit();
    harness.run_steps(3);
    harness.assert_window_fits_the_viewport(AuditedWindow::titled(LOG_VIEWER_TITLE));
    harness.assert_control_is_reachable(
        AuditedWindow::titled(LOG_VIEWER_TITLE),
        ControlLabel("Cancel"),
    );
}

const BOOLEAN_FILTER_LOG: &str = "\
2026-01-01 00:00:00 receiver: alpha beta gamma
2026-01-01 00:00:01 receiver: alpha gamma
2026-01-01 00:00:02 receiver: beta
2026-01-01 00:00:03 receiver: gamma
";

const SOURCE_LOG: &str = "\
2026-05-29 18:48:25 navsyncd: first
--- Device reboot ---
2026-05-29 18:48:30 navsyncd: second
2026-05-29 18:48:40 navsyncd: last
----------- Journal summary -----------
trailing source text
";

/// One log holding every row kind the table draws: an entry timestamped from
/// its neighbours, a reboot separator, and a backwards timestamp step no clock
/// adjustment explains.
const LOG_WITH_EVERY_ROW_KIND: &str = "\
2026-05-29 18:48:25 navsyncd: starting
  at 0x0000c3f4 in gnss_task+0x54
2026-05-29 18:48:27 navsyncd: fix acquired
--- Device reboot ---
2026-05-29 18:48:30 navsyncd: starting
2026-05-29 18:44:00 navsyncd: telemetry queued
2026-05-29 18:48:40 navsyncd: fix acquired
";

/// A log whose two lines fall on either side of midnight, for the divider the
/// table opens the new day with.
const LOG_ACROSS_MIDNIGHT: &str = "\
2026-05-29 23:59:58 navsyncd: fix acquired
2026-05-30 00:00:03 navsyncd: fix lost
";

/// A second log sharing none of the first one's messages: switching the
/// selected row switches what the filter row shows.
const SECOND_LOG: &str = "\
2026-05-29 18:48:26 hal-powerd: battery low
2026-05-29 18:48:28 hal-powerd: battery critical
";

/// A third log, for the group of logs that take their positions from no
/// recording.
const THIRD_LOG: &str = "\
2026-05-29 18:48:29 kernel: usb 1-1 disconnect
";

/// The timestamp column of the log's first entry, as the table writes it: a
/// leading space where an interpolated entry carries its marker.
const FIRST_ENTRY_TIMESTAMP: &str = " 2026-05-29 18:48:25";

/// The message of the log's first entry, which its last boot repeats.
const FIRST_ENTRY_MESSAGE: &str = "navsyncd: starting";

/// A log whose one line states both a service and a level, for the two
/// colouring tickboxes.
const LOG_WITH_A_SERVICE_AND_A_LEVEL: &str = "\
2026-05-29 18:48:25 navsyncd: [WARN gnss::fix] signal lost
";

/// The message of [`LOG_WITH_A_SERVICE_AND_A_LEVEL`]'s one entry, as the table
/// writes it.
const SERVICE_AND_LEVEL_MESSAGE: &str = "navsyncd: [WARN gnss::fix] signal lost";

/// The timestamp column of the log's third entry, which follows the entry above
/// it inside the same minute.
const SAME_MINUTE_ENTRY_TIMESTAMP: &str = " 2026-05-29 18:48:27";

/// The timestamp column of the log's one order anomaly, whose line steps the
/// clock back with no adjustment to explain it.
const ORDER_ANOMALY_ENTRY_TIMESTAMP: &str = " 2026-05-29 18:44:00";

/// The format the parse read the fixture log in, as the summary panel names
/// it.
const FIXTURE_LOG_FORMAT: &str = "ISO 8601";

/// The second row of the fixture log, whose line carries no timestamp of its
/// own.
const INTERPOLATED_ENTRY_TIMESTAMP: &str = "≈2026-05-29 18:48:26";

/// A log that was never loaded here, standing in for one the viewer is not
/// showing.
const UNLOADED_LOG: LoadedLogId = LoadedLogId::new(7);

/// The association window a freshly loaded log starts with, matching the app's
/// default.
const ASSOCIATION_WINDOW_SECS: i64 = 60;

/// Frames the cursor rests on a row before egui opens its hover text: the
/// harness clock ticks a quarter second per frame, past the tooltip delay.
const TOOLTIP_DELAY_FRAMES: usize = 3;

/// Frames the harness clock takes to advance one second, at its quarter
/// second per frame.
const FRAMES_PER_SECOND: u32 = 4;

/// Frames the cursor rests on a line before the table opens
/// [`line_table::ASSOCIATED_ROW_HOVER`]: the table's own dwell in frames, and
/// the frame the pointer arrives on.
const ASSOCIATED_ROW_DWELL_FRAMES: usize =
    (line_table::ASSOCIATED_ROW_HOVER_DWELL_SECS * FRAMES_PER_SECOND) as usize + 1;

/// The window the viewer is driven in, wide enough for the footer's controls
/// to sit on one row.
const VIEWER_SIZE: egui::Vec2 = egui::vec2(760.0, 560.0);

/// A scroll to one of [`long_log`]'s entries leaves the head of the log off
/// screen: the log has more lines than the table draws at once.
const LONG_LOG_ENTRIES: usize = 200;

/// The first entry of [`long_log`] the map's clicked hexagon groups.
const CLICKED_ENTRY: usize = 120;

/// The date the table opens the second day of [`LOG_ACROSS_MIDNIGHT`] with.
const SECOND_DAY_DIVIDER_LABEL: &str = "2026-05-30";

/// The date the log's first line falls on, which no divider states: the table
/// opens on that day.
const FIRST_DAY_LABEL: &str = "2026-05-29";

/// The heading the list gives the group of a recording that is not loaded, and
/// the row the footer states it on.
const NOT_LOADED_RECORDING: &str = "nav-devkit-mk2 (not loaded)";

/// Tolerance for a scroll read off the screen, in points: the table's rows are
/// laid out at whole points, and a step is compared against a height measured
/// the same way.
const SCROLL_READING_TOLERANCE_PX: f32 = 0.5;

/// Points one wheel scroll sends, which falls between two rows: the lines
/// cannot land on that distance by rounding to a row.
const WHEEL_SCROLL_PX: f32 = 30.0;

/// Frames a wheel scroll takes to come to rest, which egui smooths over
/// several.
const WHEEL_SETTLE_FRAMES: usize = 4;

/// A pointer position off the viewer, which is where the pointer sits while
/// the user works on the map or on another window.
const POINTER_OFF_EVERY_WINDOW: egui::Pos2 = egui::Pos2::new(-10.0, -10.0);

/// Page steps [`scroll_to_the_end`] takes before it gives up, which covers
/// [`LONG_LOG_ENTRIES`] rows at any table height.
const PAGE_STEPS_TO_THE_END: usize = 60;

mod chronology_policies;
mod condition_editing;
mod exporter_totals;
mod find;
mod inspector_layout;
mod integration;
mod jump;
mod keyboard_routing;
mod map_navigation;
mod message_readability;
mod per_log_state;
mod reset_clock;
mod revealed_targets;
mod source_navigation;
mod table_filter_controls;
mod table_focus;
mod tabs;
mod text_selection;
