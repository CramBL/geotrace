use std::ptr;
use std::sync::Arc;

use super::*;
use crate::app::log_viewer::line_table::SourceRequest;

#[test]
fn physical_line_numbers_align_before_timestamps_and_select_for_copying() {
    let text = format!("{}\n\n\n2026-05-29 18:48:40 navsyncd: last\n", long_log(8));
    let mut harness = harness_of(Vec::new(), &[("numbered.log", &text)]);
    let number = harness.bottommost_matching(By::new().label("1")).rect();
    let largest = harness.get_by_label("12").rect();
    let first_time = harness
        .get_by_label(long_log_entry_timestamp(0).as_str())
        .rect();
    let last_time = harness.get_by_label(" 2026-05-29 18:48:40").rect();
    assert!((number.right() - largest.right()).abs() < 0.1);
    assert!((first_time.left() - last_time.left()).abs() < 0.1);
    assert!(largest.right() < last_time.left());
    assert!(number.width() < largest.width());
    harness.press_drag_release(largest.left_center(), egui::vec2(largest.width(), 0.0), 4);
    harness.input_mut().events.push(egui::Event::Copy);
    harness.step();
    assert_eq!(
        harness
            .copied_text()
            .expect("the drag selected text to copy")
            .trim(),
        "12"
    );
}

#[rstest]
#[case::physical_line_number("1")]
#[case::timestamp("2026")]
fn message_filters_exclude_physical_numbers_and_timestamps(#[case] text: &str) {
    let mut harness = harness_of(
        Vec::new(),
        &[("messages.log", "2026-05-29 18:48:25 navsyncd: unique\n")],
    );
    type_into_live_filter(&mut harness, text);
    assert_eq!(match_count(&harness), "0 of 1");
}

#[test]
fn structural_source_rows_show_exact_text_and_boot_context_in_source_order() {
    let mut harness = harness_of(Vec::new(), &[("source.log", SOURCE_LOG)]);
    assert!(!harness.state().viewer.show_structural_lines);
    assert!(harness.query_by_label("--- Device reboot ---").is_none());
    harness.get_by_label("View").click();
    harness.run_steps(2);
    let option = harness.get_by_label("Show structural source lines");
    assert_eq!(option.accesskit_node().toggled(), Some(Toggled::False));
    let center = option.rect().center();
    harness.hover_at_and_settle(center, TOOLTIP_DELAY_FRAMES);
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.get_by_label("Show recognized source lines between log entries");
    harness.get_by_label("View").click();
    harness.run_steps(2);
    super::set_display_option(&mut harness, "Show structural source lines", true);
    assert!(harness.state().viewer.show_structural_lines);
    let separator = harness.get_by_label("--- Device reboot ---").rect();
    let second_boot = harness.get_by_label("Boot 2 · up 10s · 2 entries").rect();
    assert!((separator.center().y - second_boot.center().y).abs() < 0.1);
    let first = harness.get_by_label("navsyncd: first").rect();
    let second = harness.get_by_label("navsyncd: second").rect();
    let last = harness.get_by_label("navsyncd: last").rect();
    let summary = harness
        .get_by_label("----------- Journal summary -----------")
        .rect();
    let tail = harness.get_by_label("trailing source text").rect();
    assert!(first.top() < separator.top());
    assert!(separator.top() < second.top());
    assert!(last.top() < summary.top());
    assert!(summary.top() < tail.top());
    assert_eq!(
        harness
            .get_all_by_label("Boot 2 · up 10s · 2 entries")
            .count(),
        1
    );
    harness.get_by_label("Boot 1 · up 0s · 1 entry");
    super::set_display_option(&mut harness, "Show structural source lines", false);
    assert!(harness.query_by_label("--- Device reboot ---").is_none());
    assert!(harness.query_by_label("trailing source text").is_none());
    harness.get_by_label("navsyncd: first");
    harness.get_by_label("navsyncd: last");
}

#[rstest]
#[case::message(FilterScope::Message)]
#[case::service(FilterScope::Service)]
#[case::hostname(FilterScope::Hostname)]
fn structural_source_rows_remain_visible_when_entry_conditions_hide_every_entry(
    #[case] scope: FilterScope,
) {
    let mut harness = harness_of(
        vec![recording("walk.gtd", 55.0)],
        &[("source.log", SOURCE_LOG)],
    );
    super::set_display_option(&mut harness, "Show structural source lines", true);
    let shown = harness.state().first_loaded_log();
    let (stack, _) = harness
        .state_mut()
        .logs
        .filter_stack_mut_by_id(shown)
        .unwrap();
    stack.set_live_filter_scope(scope);
    stack.set_live_filter_text("no entry matches");
    stack.add_live_filter_as_chip();
    let second = stack.create_group();
    stack.select_group(second);
    stack.set_group_operator(second, FilterGroupOperator::Any);
    stack.set_live_filter_text("no other entry matches");
    stack.wait_for_queries();
    harness.run_steps(2);
    assert_eq!(match_count(&harness), "0 of 3");
    harness.get_by_label("--- Device reboot ---");
    harness.get_by_label("Boot 2 · up 10s · 2 entries");
    harness.get_by_label("----------- Journal summary -----------");
    let tail = harness.get_by_label("trailing source text").rect();
    harness.hover_at(tail.center());
    harness.step();
    assert_eq!(harness.state().log_hover.row_placement, None);
    harness.click_at(tail.center());
    harness.step();
    assert_eq!(harness.state().map_center, None);
    assert_eq!(harness.state_mut().map_matches().match_count(), 0);
}

#[rstest]
#[case::anomaly("Line 6", ORDER_ANOMALY_ENTRY_TIMESTAMP, 4)]
#[case::boot("Boot 2", "Boot 2 · up 10s · 3 entries", 3)]
fn hidden_diagnostics_reveal_exact_entries_without_changing_filters_or_map_matches(
    #[case] button: &str,
    #[case] target: &str,
    #[case] expected_entry: usize,
) {
    let mut harness = harness_with(vec![recording("walk.gtd", 55.0)]);
    type_into_live_filter(&mut harness, "0x0000");
    unfold_the_summary_panel(&mut harness);
    let stack = harness.state().shown_log().unwrap().filters();
    let visible = stack.visible_entries().clone();
    let stored = stack.to_stored_stack();
    let map = harness.state_mut().map_matches().clone();
    let node = harness.get_by_label(button);
    assert!(!node.accesskit_node().is_disabled());
    click_inspector_control(&mut harness, button);
    harness.get_by_label(target);
    let state = harness.state();
    let reveal = state.viewer.active_state().source_reveal.unwrap();
    assert_eq!(reveal.entry_index().unwrap(), expected_entry);
    let stack = state.shown_log().unwrap().filters();
    assert_eq!(*stack.visible_entries(), visible);
    assert_eq!(stack.to_stored_stack(), stored);
    assert_eq!(match_count(&harness), "1 of 6");
    assert_eq!(harness.state_mut().map_matches().layers(), map.layers());
    assert_eq!(
        harness.state_mut().map_matches().match_count(),
        map.match_count()
    );
    for show_source in [true, false] {
        super::set_display_option(&mut harness, "Show structural source lines", show_source);
        harness.get_by_label(target);
        assert_eq!(harness.state().viewer.selected_log(), Some(reveal.log()));
        assert_eq!(
            harness.state().viewer.active_state().source_reveal,
            Some(reveal)
        );
        assert_eq!(super::match_count(&harness), "1 of 6");
        assert_eq!(harness.state_mut().map_matches().layers(), map.layers());
    }
}

#[test]
fn another_diagnostic_replaces_the_reveal_and_a_visible_target_clears_it() {
    let mut harness = harness_with(Vec::new());
    type_into_live_filter(&mut harness, "0x0000");
    unfold_the_summary_panel(&mut harness);
    click_inspector_control(&mut harness, "Line 6");
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .viewer
            .active_state()
            .source_reveal
            .unwrap()
            .entry_index()
            .unwrap(),
        4
    );
    click_inspector_control(&mut harness, "Boot 2");
    harness.run_steps(2);
    assert_eq!(
        harness
            .state()
            .viewer
            .active_state()
            .source_reveal
            .unwrap()
            .entry_index()
            .unwrap(),
        3
    );
    assert!(
        harness
            .query_by_label(ORDER_ANOMALY_ENTRY_TIMESTAMP)
            .is_none()
    );
    let state = harness.state_mut();
    let id = state.first_loaded_log();
    state.viewer.navigate_to_source(
        state.logs.get_by_id(id).unwrap(),
        id,
        SourceRequest::NavigateToEntry(1),
    );
    harness.run_steps(2);
    assert_eq!(harness.state().viewer.active_state().source_reveal, None);
}

#[test]
fn idle_frames_and_scan_landing_preserve_reveals_and_cached_rows() {
    let mut state = viewer_state(Vec::new(), &[("nav.log", LOG_WITH_EVERY_ROW_KIND)]);
    let shown = state.first_loaded_log();
    let (stack, _) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    stack.set_live_filter_text("0x0000");
    stack.wait_for_queries();
    stack.set_live_filter_text("starting");
    let log = state.logs.get_by_id(shown).unwrap();
    state
        .viewer
        .navigate_to_source(log, shown, SourceRequest::NavigateToEntry(4));
    let reveal = state.viewer.active_state().source_reveal;
    let rows = state.viewer.table_rows(log, shown);
    for _ in 0..3 {
        assert!(Arc::ptr_eq(&rows, &state.viewer.table_rows(log, shown)));
    }
    let (stack, _) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    let revision = stack.table_semantic_revision();
    stack.set_live_filter_text("starting");
    assert_eq!(stack.table_semantic_revision(), revision);
    stack.wait_for_queries();
    let log = state.logs.get_by_id(shown).unwrap();
    let landed = state.viewer.table_rows(log, shown);
    assert!(!Arc::ptr_eq(&rows, &landed));
    assert_eq!(state.viewer.active_state().source_reveal, reveal);
    assert!(landed.row_of_exact_entry(4).is_some());
    assert!(Arc::ptr_eq(&landed, &state.viewer.table_rows(log, shown)));
}

#[derive(Clone, Copy, Debug)]
enum SemanticEdit {
    Clear,
    Enabled,
    Level,
    Membership,
    Operator,
    Refine,
    Regex,
    Remove,
    RemoveGroup,
    Scope,
    SelectGroup,
    Text,
}

#[rstest]
#[case::text(SemanticEdit::Text)]
#[case::regex(SemanticEdit::Regex)]
#[case::scope(SemanticEdit::Scope)]
#[case::level(SemanticEdit::Level)]
#[case::clear(SemanticEdit::Clear)]
#[case::remove(SemanticEdit::Remove)]
#[case::enabled(SemanticEdit::Enabled)]
#[case::refine(SemanticEdit::Refine)]
#[case::operator(SemanticEdit::Operator)]
#[case::membership(SemanticEdit::Membership)]
#[case::remove_group(SemanticEdit::RemoveGroup)]
#[case::select_group(SemanticEdit::SelectGroup)]
fn filter_semantic_edits_clear_reveals_before_scan_landing(#[case] edit: SemanticEdit) {
    let mut state = viewer_state(Vec::new(), &[("nav.log", LOG_WITH_EVERY_ROW_KIND)]);
    let shown = state.first_loaded_log();
    let (stack, slots) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    stack.set_live_filter_text("starting");
    let chip = stack.add_live_filter_as_chip().unwrap();
    let other_group = stack.create_group();
    let first_group = stack.groups().first().unwrap().id();
    stack.select_group(first_group);
    stack.set_live_filter_text("fix");
    if matches!(edit, SemanticEdit::Refine) {
        stack.add_chip_effect(chip, FilterEffect::Map, slots);
        stack.remove_chip_effect(chip, FilterEffect::Table, slots);
    }
    if matches!(edit, SemanticEdit::Level) {
        stack.set_live_filter_scope(FilterScope::Level);
    }
    stack.wait_for_queries();
    let log = state.logs.get_by_id(shown).unwrap();
    state
        .viewer
        .navigate_to_source(log, shown, SourceRequest::NavigateToEntry(4));
    assert!(state.viewer.active_state().source_reveal.is_some());
    let (stack, slots) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    match edit {
        SemanticEdit::Text => stack.set_live_filter_text("starting"),
        SemanticEdit::Regex => stack.set_live_filter_regex(true),
        SemanticEdit::Scope => stack.set_live_filter_scope(FilterScope::Service),
        SemanticEdit::Level => stack.set_live_filter_level(LogLevelKind::Error),
        SemanticEdit::Clear => stack.clear_live_filter(),
        SemanticEdit::Remove => stack.remove_chip(chip, slots),
        SemanticEdit::Enabled => stack.set_chip_effect_enabled(chip, FilterEffect::Table, false),
        SemanticEdit::Refine => stack.add_chip_effect(chip, FilterEffect::Table, slots),
        SemanticEdit::Operator => stack.set_group_operator(first_group, FilterGroupOperator::Any),
        SemanticEdit::Membership => stack.move_chip_to_group(chip, other_group),
        SemanticEdit::RemoveGroup => stack.remove_group(first_group),
        SemanticEdit::SelectGroup => stack.select_group(other_group),
    }
    let pending = stack.is_query_pending();
    let log = state.logs.get_by_id(shown).unwrap();
    state.viewer.table_rows(log, shown);
    assert_eq!(state.viewer.active_state().source_reveal, None);
    assert_eq!(state.viewer.active_state().scroll_to_row, None);
    assert_eq!(log.filters().is_query_pending(), pending);
}

#[test]
fn adding_a_live_table_condition_preserves_source_reveal_and_cached_rows() {
    let mut harness = harness_of(Vec::new(), &[("nav.log", LOG_WITH_EVERY_ROW_KIND)]);
    type_into_live_filter(&mut harness, "starting");
    let state = harness.state_mut();
    let shown = state.first_loaded_log();
    let log = state.logs.get_by_id(shown).unwrap();
    state
        .viewer
        .navigate_to_source(log, shown, SourceRequest::NavigateToEntry(4));
    let reveal = state.viewer.active_state().source_reveal;
    assert!(reveal.is_some());
    let rows = state.viewer.table_rows(log, shown);
    let revision = log.filters().table_semantic_revision();
    let visible = log.filters().shared_visible_entries();
    let matches = ptr::from_ref(log.filters().live_filter_matches());
    harness.run_steps(3);
    harness.get_by_label(filters::ADD_FILTER_LABEL).click();
    harness.run_steps(2);
    let state = harness.state_mut();
    let log = state.logs.get_by_id(shown).unwrap();
    let stack = log.filters();
    assert_eq!(stack.table_semantic_revision(), revision);
    assert!(Arc::ptr_eq(&visible, &stack.shared_visible_entries()));
    assert_eq!(
        ptr::from_ref(stack.chips().first().unwrap().matches()),
        matches
    );
    assert!(!stack.is_query_pending());
    assert_eq!(state.viewer.active_state().source_reveal, reveal);
    assert!(Arc::ptr_eq(&rows, &state.viewer.table_rows(log, shown)));
}

#[derive(Clone, Copy, Debug)]
enum ConditionEdit {
    Move,
    Operator,
    Remove,
    RemoveEffect,
    RemoveGroup,
}

#[rstest]
#[case::move_condition(ConditionEdit::Move)]
#[case::remove_condition(ConditionEdit::Remove)]
#[case::operator(ConditionEdit::Operator)]
#[case::remove_effect(ConditionEdit::RemoveEffect)]
#[case::remove_group(ConditionEdit::RemoveGroup)]
fn condition_edits_invalidate_source_reveals_only_with_enabled_table_participation(
    #[case] edit: ConditionEdit,
    #[values(false, true)] enabled: bool,
) {
    let mut state = viewer_state(Vec::new(), &[("nav.log", LOG_WITH_EVERY_ROW_KIND)]);
    let shown = state.first_loaded_log();
    let (stack, slots) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    stack.set_live_filter_text("starting");
    stack.add_live_filter_as_chip();
    let group = stack.create_group();
    stack.select_group(group);
    stack.set_live_filter_text("fix");
    let chip = stack.add_live_filter_as_chip().unwrap();
    stack.add_chip_effect(chip, FilterEffect::Map, slots);
    stack.set_chip_effect_enabled(chip, FilterEffect::Table, enabled);
    let destination = stack.create_group();
    stack.wait_for_queries();
    let revision = stack.table_semantic_revision();
    let matches = ptr::from_ref(stack.chip(chip).unwrap().matches());
    let log = state.logs.get_by_id(shown).unwrap();
    state
        .viewer
        .navigate_to_source(log, shown, SourceRequest::NavigateToEntry(4));
    let reveal = state.viewer.active_state().source_reveal;
    assert!(reveal.is_some());
    let rows = state.viewer.table_rows(log, shown);
    let (stack, slots) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    match edit {
        ConditionEdit::Move => stack.move_chip_to_group(chip, destination),
        ConditionEdit::Operator => stack.set_group_operator(group, FilterGroupOperator::Any),
        ConditionEdit::Remove => stack.remove_chip(chip, slots),
        ConditionEdit::RemoveEffect => stack.remove_chip_effect(chip, FilterEffect::Table, slots),
        ConditionEdit::RemoveGroup => stack.remove_group(group),
    }
    assert_eq!(
        stack.table_semantic_revision(),
        revision + u64::from(enabled)
    );
    if let Some(chip) = stack.chip(chip) {
        assert_eq!(ptr::from_ref(chip.matches()), matches);
    }
    assert!(!stack.is_query_pending());
    let log = state.logs.get_by_id(shown).unwrap();
    let current_rows = state.viewer.table_rows(log, shown);
    assert_eq!(
        state.viewer.active_state().source_reveal,
        if enabled { None } else { reveal }
    );
    assert_eq!(Arc::ptr_eq(&rows, &current_rows), !enabled);
}

#[derive(Clone, Copy, Debug)]
enum MapOnlyEdit {
    AddDraft,
    AddEffect,
    CancelDraft,
    CreateGroup,
    Disable,
    Draft,
    EmptyDestination,
    Enable,
    MoveRememberedGroup,
    RemoveChip,
    RemoveEffect,
}

#[rstest]
#[case::add_effect(MapOnlyEdit::AddEffect)]
#[case::remove_effect(MapOnlyEdit::RemoveEffect)]
#[case::disable(MapOnlyEdit::Disable)]
#[case::enable(MapOnlyEdit::Enable)]
#[case::draft(MapOnlyEdit::Draft)]
#[case::add_draft(MapOnlyEdit::AddDraft)]
#[case::cancel_draft(MapOnlyEdit::CancelDraft)]
#[case::remove_chip(MapOnlyEdit::RemoveChip)]
#[case::remembered_group(MapOnlyEdit::MoveRememberedGroup)]
#[case::create_group(MapOnlyEdit::CreateGroup)]
#[case::empty_destination(MapOnlyEdit::EmptyDestination)]
fn map_only_edits_preserve_source_reveals_and_cached_rows(#[case] edit: MapOnlyEdit) {
    let mut state = viewer_state(Vec::new(), &[("nav.log", LOG_WITH_EVERY_ROW_KIND)]);
    let shown = state.first_loaded_log();
    let (stack, slots) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    stack.set_live_filter_text("starting");
    let table = stack.add_live_filter_as_chip().unwrap();
    let other_group = stack.create_group();
    stack.set_live_filter_effect(FilterEffect::Map);
    stack.set_live_filter_text("fix");
    let map = stack.add_live_filter_as_map_highlight(slots).unwrap();
    if matches!(edit, MapOnlyEdit::RemoveEffect) {
        stack.add_chip_effect(table, FilterEffect::Map, slots);
    }
    if matches!(edit, MapOnlyEdit::Enable) {
        stack.set_chip_effect_enabled(map, FilterEffect::Map, false);
    }
    if matches!(edit, MapOnlyEdit::AddDraft | MapOnlyEdit::CancelDraft) {
        stack.set_live_filter_text("battery");
    }
    stack.wait_for_queries();
    let revision = stack.table_semantic_revision();
    let log = state.logs.get_by_id(shown).unwrap();
    state
        .viewer
        .navigate_to_source(log, shown, SourceRequest::NavigateToEntry(4));
    let reveal = state.viewer.active_state().source_reveal;
    assert!(reveal.is_some());
    let rows = state.viewer.table_rows(log, shown);
    let (stack, slots) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    match edit {
        MapOnlyEdit::AddEffect => stack.add_chip_effect(table, FilterEffect::Map, slots),
        MapOnlyEdit::RemoveEffect => stack.remove_chip_effect(table, FilterEffect::Map, slots),
        MapOnlyEdit::Disable => stack.set_chip_effect_enabled(map, FilterEffect::Map, false),
        MapOnlyEdit::Enable => stack.set_chip_effect_enabled(map, FilterEffect::Map, true),
        MapOnlyEdit::Draft => stack.set_live_filter_text("battery"),
        MapOnlyEdit::CancelDraft => stack.clear_live_filter(),
        MapOnlyEdit::AddDraft => {
            stack.add_live_filter_as_map_highlight(slots);
        }
        MapOnlyEdit::RemoveChip => stack.remove_chip(map, slots),
        MapOnlyEdit::MoveRememberedGroup => stack.move_chip_to_group(map, other_group),
        MapOnlyEdit::CreateGroup => {
            stack.create_group();
        }
        MapOnlyEdit::EmptyDestination => {
            stack.set_live_filter_effect(FilterEffect::Table);
            stack.select_group(other_group);
            stack.set_live_filter_effect(FilterEffect::Map);
        }
    }
    assert_eq!(stack.table_semantic_revision(), revision);
    stack.wait_for_queries();
    let log = state.logs.get_by_id(shown).unwrap();
    assert!(Arc::ptr_eq(&rows, &state.viewer.table_rows(log, shown)));
    assert_eq!(state.viewer.active_state().source_reveal, reveal);
    assert!(rows.row_of_exact_entry(4).is_some());
}

#[rstest]
#[case::table_to_map(FilterEffect::Table, FilterEffect::Map)]
#[case::map_to_table(FilterEffect::Map, FilterEffect::Table)]
fn changing_an_active_draft_table_effect_clears_source_reveals(
    #[case] before: FilterEffect,
    #[case] after: FilterEffect,
) {
    let mut state = viewer_state(Vec::new(), &[("nav.log", LOG_WITH_EVERY_ROW_KIND)]);
    let shown = state.first_loaded_log();
    let (stack, _) = state.logs.filter_stack_mut_by_id(shown).unwrap();
    stack.set_live_filter_text("starting");
    stack.add_live_filter_as_chip();
    stack.set_live_filter_effect(before);
    stack.set_live_filter_text("battery");
    stack.wait_for_queries();
    let log = state.logs.get_by_id(shown).unwrap();
    state
        .viewer
        .navigate_to_source(log, shown, SourceRequest::NavigateToEntry(4));
    assert!(state.viewer.active_state().source_reveal.is_some());
    state
        .logs
        .filter_stack_mut_by_id(shown)
        .unwrap()
        .0
        .set_live_filter_effect(after);
    let log = state.logs.get_by_id(shown).unwrap();
    state.viewer.table_rows(log, shown);
    assert_eq!(state.viewer.active_state().source_reveal, None);
}

#[test]
fn switching_logs_preserves_reveals_and_reloading_clears_them() {
    let mut harness = harness_of(
        Vec::new(),
        &[
            ("first.log", SECOND_LOG),
            ("second.log", LOG_WITH_EVERY_ROW_KIND),
        ],
    );
    type_into_live_filter(&mut harness, "0x0000");
    unfold_the_summary_panel(&mut harness);
    click_inspector_control(&mut harness, "Line 6");
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .viewer
            .active_state()
            .source_reveal
            .is_some()
    );
    harness.get_by_label("first.log").click();
    harness.run_steps(2);
    assert_eq!(harness.state().viewer.active_state().source_reveal, None);
    harness.get_by_label("second.log").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .viewer
            .active_state()
            .source_reveal
            .is_some()
    );
    click_inspector_control(&mut harness, "Line 6");
    harness.run_steps(2);
    let old = harness.state().viewer.selected.unwrap();
    let state = harness.state_mut();
    state.logs.remove_by_id(old);
    let parsed = gt_logfile::parse_log(LOG_WITH_EVERY_ROW_KIND.into(), log_start()).unwrap();
    let replacement = state
        .logs
        .push(LoadedLog::new(
            Some("second.log".to_owned()),
            parsed,
            AssociationWindow::try_from_seconds(60).unwrap(),
        ))
        .id();
    assert_ne!(replacement, old);
    harness.run_steps(2);
    assert_eq!(harness.state().viewer.active_state().source_reveal, None);
}

#[test]
fn structural_source_table_snapshot() {
    let mut harness = rendering_harness_of(Vec::new(), &[("source.log", SOURCE_LOG)]);
    super::set_display_option(&mut harness.inner, "Show structural source lines", true);
    harness.snapshot("log_viewer_source_lines");
}

#[rstest]
#[case::anomaly(false)]
#[case::boot(true)]
fn diagnostic_navigation_scrolls_to_the_hidden_target_in_a_long_table(
    #[case] boot: bool,
    #[values(false, true)] structural: bool,
) {
    let text: String = (0..200)
        .map(|index| {
            let separator = if boot && matches!(index, 120 | 140) {
                "--- Device reboot ---\n"
            } else {
                ""
            };
            let hidden = if boot {
                (120..140).contains(&index)
            } else {
                index == 120
            };
            let second = if !boot && hidden { 60 } else { index };
            format!(
                "{separator}{} navsyncd: {} {index}\n",
                (log_start() + SignedDuration::from_secs(second))
                    .strftime(super::super::TIMESTAMP_FORMAT),
                if hidden { "hidden" } else { "keep" },
            )
        })
        .collect();
    let mut harness = harness_of(Vec::new(), &[("long.log", &text)]);
    if structural {
        super::set_display_option(&mut harness, "Show structural source lines", true);
    }
    type_into_live_filter(&mut harness, "keep");
    unfold_the_summary_panel(&mut harness);
    let button = if boot { "Boot 2" } else { "Line 121" };
    click_inspector_control(&mut harness, button);
    let target = if boot {
        "Boot 2 · up 19s · 20 entries"
    } else {
        "navsyncd: hidden 120"
    };
    harness.get_by_label(target);
    assert!(harness.query_by_label("navsyncd: keep 119").is_none());
    assert_eq!(
        harness
            .state()
            .viewer
            .active_state()
            .source_reveal
            .unwrap()
            .entry_index()
            .unwrap(),
        120
    );
    assert_eq!(
        match_count(&harness),
        if boot { "180 of 200" } else { "199 of 200" }
    );
}

#[test]
fn source_backed_boot_dividers_fit_a_narrow_viewer_and_keep_navigation_on_one_row() {
    let mut state = viewer_state(Vec::new(), &[("source.log", SOURCE_LOG)]);
    state.viewer.show_structural_lines = true;
    state.viewer.active_state_mut().inspector = Some(InspectorSection::ShowSummary);
    let id = state.first_loaded_log();
    let (stack, _) = state.logs.filter_stack_mut_by_id(id).unwrap();
    stack.set_live_filter_text("first");
    stack.wait_for_queries();
    let mut harness = Harness::builder()
        .with_context_setup(gt_ui_theme::install_app_style)
        .with_size(NARROW_VIEWPORT)
        .build_ui_state(viewer_ui, state);
    gt_ui_theme::install_app_style(&harness.ctx);
    harness.run_steps(8);
    harness.assert_window_fits_the_viewport(AuditedWindow::titled(LOG_VIEWER_TITLE));
    click_inspector_control(&mut harness, "Boot 2");
    harness.run_steps(2);
    harness.assert_window_fits_the_viewport(AuditedWindow::titled(LOG_VIEWER_TITLE));
    let divider = harness.get_by_label("Boot 2 · up 10s · 2 entries").rect();
    let source = harness.get_by_label("--- Device reboot ---").rect();
    let entry = harness.get_by_label("navsyncd: second").rect();
    let window = harness
        .ctx
        .memory(|memory| memory.area_rect(egui::Id::unique(Some(LOG_VIEWER_TITLE))))
        .unwrap();
    assert!(divider.right() <= window.right() - 7.0);
    assert!(source.right() <= divider.left());
    assert!((source.center().y - divider.center().y).abs() < 0.1);
    let row_height = harness.ctx.global_style().spacing.interact_size.y;
    assert!(source.height() <= row_height);
    assert!(divider.height() <= row_height);
    assert!((entry.top() - divider.top() - row_height).abs() < 0.1);
    assert_eq!(
        harness
            .state()
            .viewer
            .active_state()
            .source_reveal
            .unwrap()
            .entry_index()
            .unwrap(),
        1
    );
    harness.hover_and_settle(
        By::new().label("Boot 2 · up 10s · 2 entries"),
        TOOLTIP_DELAY_FRAMES,
    );
    harness.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    assert!(
        harness
            .get_all_by_label("Boot 2 · up 10s · 2 entries")
            .count()
            >= 2
    );
}

#[rstest]
#[case::entry(SourceRequest::NavigateToEntry(usize::MAX))]
#[case::boot(SourceRequest::ShowBootSession(usize::MAX))]
#[case::physical_line(SourceRequest::NavigateToLine(9))]
fn unavailable_source_targets_preserve_active_navigation(#[case] target: SourceRequest) {
    let mut state = viewer_state(Vec::new(), &[("source.log", SOURCE_LOG)]);
    let id = state.first_loaded_log();
    let (stack, _) = state.logs.filter_stack_mut_by_id(id).unwrap();
    stack.set_live_filter_text("first");
    stack.wait_for_queries();
    let log = state.logs.get_by_id(id).unwrap();
    state
        .viewer
        .navigate_to_source(log, id, SourceRequest::ShowBootSession(1));
    let reveal = state.viewer.active_state().source_reveal;
    let scroll = state.viewer.active_state().scroll_to_source_line;
    let rows = state.viewer.table_rows(log, id);
    assert!(!state.viewer.navigate_to_source(log, id, target));
    assert_eq!(state.viewer.active_state().source_reveal, reveal);
    assert_eq!(state.viewer.active_state().scroll_to_source_line, scroll);
    assert!(Arc::ptr_eq(&rows, &state.viewer.table_rows(log, id)));
}
