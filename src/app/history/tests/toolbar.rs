use egui::{Event, Key, Popup, Role};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use gt_pending_writes::WriteAccess;
use gt_store::{NavPointTimeRange, RecordingEntry};
use gt_test_utils::window_fit::{CRAMPED_VIEWPORT, NARROW_VIEWPORT};
use gt_test_utils::{
    AuditedWindow, By, HarnessInteraction as _, TestHarness, WindowFitAssertions as _,
};
use gt_ui_theme::MIDDLE_DOT;
use rstest::rstest;
use strum::IntoEnumIterator as _;

use super::super::delete_shelved_prompt::DELETE_SHELVED_WINDOW_TITLE;
use super::super::filters::RangeBound;
use super::super::prune_dialog::PRUNE_WINDOW_TITLE;
use super::{
    AUTO_STORE_LABEL, CLEAR_RANGE_FILTERS_LABEL, CLEAR_SEARCH_LABEL, DATE_FROM_LABEL,
    FILTERS_LABEL, HistoryHarness, MIN_POINTS_LABEL, NO_RECORDINGS_TO_FILTER_HOVER,
    OPEN_RECORDING_LABEL, PRUNE_LABEL, READ_ONLY_STATUS_LABEL, SEARCH_RECORDINGS_LABEL,
    SORT_BY_LABEL, SORT_DIRECTION_LABEL, STORAGE_SETTINGS_LABEL, ShelvedTracks, SortColumn,
    SortDirection, TotalTracks, listing,
};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

fn toolbar_test_entries() -> Vec<RecordingEntry> {
    let mut alpha =
        listing::entry_with_shelved_tracks("auto:alpha.gtd", TotalTracks(3), ShelvedTracks(1));
    alpha.meta.time_range =
        NavPointTimeRange::covering(&[1_700_000_000_000_000, 1_700_000_600_000_000]);
    alpha.meta.nav_point_count = 100;
    alpha.meta.gtd_size_bytes = 1_024;

    let mut beta = listing::entry_with_identity("auto:beta.gtd");
    beta.meta.time_range =
        NavPointTimeRange::covering(&[1_700_010_000_000_000, 1_700_010_600_000_000]);
    beta.meta.nav_point_count = 200;
    beta.meta.gtd_size_bytes = 2_048;

    let mut gamma = listing::entry_with_identity("auto:gamma.gtd");
    gamma.meta.time_range =
        NavPointTimeRange::covering(&[1_700_100_000_000_000, 1_700_100_600_000_000]);
    gamma.meta.nav_point_count = 300;
    gamma.meta.gtd_size_bytes = 3_072;

    vec![alpha, beta, gamma]
}

fn settled_toolbar_harness(
    entries: Vec<RecordingEntry>,
    size: egui::Vec2,
    write_access: WriteAccess,
) -> TestHarness<'static, HistoryHarness> {
    let mut state = super::history_harness(entries);
    state.write_access = write_access;
    let mut harness = TestHarness::builder()
        .size(size)
        .ui_state(super::show_history, state);
    for _ in 0..6 {
        harness.run();
    }
    harness
}

#[rstest]
#[case::wide(egui::vec2(1200.0, 600.0), 1.0)]
#[case::normal(egui::vec2(850.0, 500.0), 1.0)]
#[case::scaled(egui::vec2(900.0, 600.0), 1.5)]
#[case::narrow(NARROW_VIEWPORT, 1.0)]
#[case::cramped(CRAMPED_VIEWPORT, 1.0)]
fn compact_toolbar_wraps_without_horizontal_scroll_across_viewports(
    #[case] size: egui::Vec2,
    #[case] scale: f32,
) {
    let mut state = super::history_harness(toolbar_test_entries());
    state.write_access = WriteAccess::ReadOnly;
    let mut h = TestHarness::builder()
        .size(size)
        .ui_state(super::show_history, state);
    h.inner.set_pixels_per_point(scale);
    h.inner.run_steps(8);

    h.inner
        .assert_window_fits_the_viewport(AuditedWindow::titled("History"));
    let win = super::window_rect(&h);

    for label in [
        SEARCH_RECORDINGS_LABEL,
        FILTERS_LABEL,
        "3 recordings",
        READ_ONLY_STATUS_LABEL,
        STORAGE_SETTINGS_LABEL,
    ] {
        let rect = h.inner.get_by_label(label).rect();
        assert!(
            win.contains_rect(rect),
            "control {label:?} ({rect:?}) outside History window ({win:?})"
        );
    }

    assert!(h.inner.query_by_label(MIN_POINTS_LABEL).is_none());
    assert!(h.inner.query_by_label(AUTO_STORE_LABEL).is_none());
    assert!(h.inner.query_by_label(PRUNE_LABEL).is_none());
}

#[test]
fn search_field_shows_inline_clear_button_when_non_empty_and_updates_matching_count() {
    let mut h = settled_toolbar_harness(
        toolbar_test_entries(),
        egui::vec2(960.0, 500.0),
        WriteAccess::Owner,
    );

    h.inner.get_by_label("3 recordings");
    assert!(h.inner.query_by_label(CLEAR_SEARCH_LABEL).is_none());

    let search = h.inner.get_by_label(SEARCH_RECORDINGS_LABEL);
    let search_center = search.rect().center();
    h.inner.hover_at_and_settle(search_center, 4);
    h.inner
        .get_by_label("Match recording titles, identities, or devices");

    h.inner.get_by_label(SEARCH_RECORDINGS_LABEL).click();
    h.inner.run_steps(2);
    h.inner.event(Event::Text("beta".to_owned()));
    h.inner.run_steps(2);

    h.inner.get_by_label("1 of 3 recordings");
    h.inner.get_by_label("beta.gtd");
    assert!(h.inner.query_by_label("alpha.gtd").is_none());
    assert!(h.inner.query_by_label("gamma.gtd").is_none());
    assert!(h.inner.query_by_label_contains("shown").is_none());
    h.inner.get_by_label(
        format!("3 recordings {MIDDLE_DOT} 6.0 KB {MIDDLE_DOT} 1 shelved track").as_str(),
    );

    h.inner.get_by_label(CLEAR_SEARCH_LABEL).click();
    h.inner.run_steps(2);

    assert!(h.state().window.filters.search().is_empty());
    assert!(h.inner.query_by_label(CLEAR_SEARCH_LABEL).is_none());
    h.inner.get_by_label("3 recordings");
    h.inner.get_by_label("alpha.gtd");
    h.inner.get_by_label("beta.gtd");
    h.inner.get_by_label("gamma.gtd");
}

#[test]
fn filter_popover_counts_only_applied_filters_and_clears_range_filters() {
    let mut h = settled_toolbar_harness(
        toolbar_test_entries(),
        egui::vec2(960.0, 500.0),
        WriteAccess::Owner,
    );

    h.state_mut().window.filters.set_search("gtd");
    h.inner.run_steps(2);

    h.inner.get_by_label(FILTERS_LABEL).click();
    h.inner.run_steps(2);
    assert!(Popup::is_any_open(&h.inner.ctx));

    assert!(
        h.inner
            .get_by_label(CLEAR_RANGE_FILTERS_LABEL)
            .accesskit_node()
            .is_disabled()
    );

    h.inner.get_by_label(MIN_POINTS_LABEL).click();
    h.inner.run_steps(2);
    h.inner.event(Event::Text("abc".to_owned()));
    h.inner.run_steps(2);
    h.inner.get_by_label(DATE_FROM_LABEL).click();
    h.inner.run_steps(2);
    h.inner.event(Event::Text("not-a-date".to_owned()));
    h.inner.run_steps(2);

    h.inner.get_by_label(FILTERS_LABEL);
    assert!(h.inner.query_by_label("Filters (1)").is_none());
    assert!(h.inner.query_by_label("Filters (2)").is_none());
    assert!(
        !h.inner
            .get_by_label(CLEAR_RANGE_FILTERS_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    h.inner.get_by_label("3 of 3 recordings");

    h.inner.get_by_label(CLEAR_RANGE_FILTERS_LABEL).click();
    h.inner.run_steps(2);
    assert!(
        h.state()
            .window
            .filters
            .points()
            .draft(RangeBound::Lower)
            .is_empty()
    );
    assert!(
        h.state()
            .window
            .filters
            .dates()
            .draft(RangeBound::Lower)
            .is_empty()
    );
    assert_eq!(h.state().window.filters.search(), "gtd");

    h.inner.get_by_label(MIN_POINTS_LABEL).click();
    h.inner.run_steps(2);
    h.inner.event(Event::Text("150".to_owned()));
    h.inner.run_steps(2);
    h.inner.get_by_label(DATE_FROM_LABEL).click();
    h.inner.run_steps(2);
    h.inner.event(Event::Text("2023-11-16".to_owned()));
    h.inner.run_steps(2);

    h.inner.key_press(Key::Escape);
    h.inner.run_steps(2);
    assert!(!Popup::is_any_open(&h.inner.ctx));

    h.inner.get_by_label("Filters (2)");
    h.inner.get_by_label("1 of 3 recordings");
    h.inner.get_by_label("gamma.gtd");
    assert!(h.inner.query_by_label("alpha.gtd").is_none());
    assert!(h.inner.query_by_label("beta.gtd").is_none());

    h.inner.get_by_label("Filters (2)").click();
    h.inner.run_steps(2);
    h.inner.get_by_label(CLEAR_RANGE_FILTERS_LABEL).click();
    h.inner.run_steps(2);

    h.inner.get_by_label(FILTERS_LABEL);
    h.inner.get_by_label("3 of 3 recordings");
    assert_eq!(h.state().window.filters.search(), "gtd");
}

fn select_sort_dropdown_option(h: &mut TestHarness<HistoryHarness>, column: SortColumn) {
    h.inner.get_by_label(SORT_BY_LABEL).click();
    h.inner.run_steps(2);
    h.inner
        .get(
            By::new()
                .label(column.title())
                .predicate(|node| node.toggled().is_some()),
        )
        .click();
    h.inner.run_steps(2);
}

fn hidden_columns_entry() -> RecordingEntry {
    let mut entry = listing::entry_with_shelved_tracks(
        "auto:wide_metadata.gtd",
        TotalTracks(333),
        ShelvedTracks(222),
    );
    entry.meta.time_range =
        NavPointTimeRange::covering(&[1_700_000_000_000_000, 1_700_003_660_000_000]);
    entry.meta.nav_point_count = 12_300_000;
    entry.meta.gtd_size_bytes = 132_746_444;
    entry
}

#[test]
fn compact_sort_dropdown_selection_is_idempotent_while_direction_and_header_toggle() {
    let mut h = settled_toolbar_harness(
        vec![hidden_columns_entry()],
        egui::vec2(850.0, 500.0),
        WriteAccess::Owner,
    );
    assert!(h.inner.query_by_label("Logs").is_none());
    assert_eq!(h.state().window.sort.column, SortColumn::Started);
    assert_eq!(h.state().window.sort.direction, SortDirection::Descending);

    select_sort_dropdown_option(&mut h, SortColumn::Started);
    assert_eq!(h.state().window.sort.column, SortColumn::Started);
    assert_eq!(h.state().window.sort.direction, SortDirection::Descending);

    h.inner.get_by_label(SORT_DIRECTION_LABEL).click();
    h.inner.run_steps(2);
    assert_eq!(h.state().window.sort.column, SortColumn::Started);
    assert_eq!(h.state().window.sort.direction, SortDirection::Ascending);
    assert_eq!(
        h.inner
            .get_by_label(SORT_DIRECTION_LABEL)
            .accesskit_node()
            .value()
            .as_deref(),
        Some("oldest first")
    );

    select_sort_dropdown_option(&mut h, SortColumn::Started);
    assert_eq!(h.state().window.sort.direction, SortDirection::Ascending);

    super::click_header(&h, SortColumn::Recording.title());
    h.inner.run_steps(2);
    assert_eq!(h.state().window.sort.column, SortColumn::Recording);
    assert_eq!(h.state().window.sort.direction, SortDirection::Ascending);
    super::click_header(&h, SortColumn::Recording.title());
    h.inner.run_steps(2);
    assert_eq!(h.state().window.sort.direction, SortDirection::Descending);
}

#[test]
fn compact_sort_dropdown_reaches_all_six_columns() {
    let mut h = settled_toolbar_harness(
        vec![hidden_columns_entry()],
        egui::vec2(850.0, 500.0),
        WriteAccess::Owner,
    );
    assert!(h.inner.query_by_label("Logs").is_none());

    for column in SortColumn::iter() {
        select_sort_dropdown_option(&mut h, column);
        assert_eq!(h.state().window.sort.column, column);
        assert_eq!(
            h.inner
                .get_by_label(SORT_BY_LABEL)
                .accesskit_node()
                .value()
                .as_deref(),
            Some(column.title())
        );
    }
}

#[test]
fn storage_popover_exposes_settings_db_path_and_separated_destructive_actions() {
    let mut h = settled_toolbar_harness(
        toolbar_test_entries(),
        egui::vec2(960.0, 500.0),
        WriteAccess::Owner,
    );
    let db_path = h
        .state()
        .worker
        .path()
        .expect("worker database path")
        .display()
        .to_string();

    h.inner.get_by_label(
        format!("3 recordings {MIDDLE_DOT} 6.0 KB {MIDDLE_DOT} 1 shelved track").as_str(),
    );
    assert!(h.inner.query_by_label(db_path.as_str()).is_none());

    super::open_storage_menu(&mut h);
    assert!(Popup::is_any_open(&h.inner.ctx));

    h.inner.get_by_label(AUTO_STORE_LABEL);
    h.inner.get_by_label("Auto-prune when over");
    h.inner.get_by_label("Confirm before pruning");
    h.inner.get_by_label(db_path.as_str());

    let db_path_bottom = h.inner.get_by_label(db_path.as_str()).rect().bottom();
    let prune_rect = h.inner.get_by_label(PRUNE_LABEL).rect();
    let delete_shelved_rect = h.inner.get_by_label("Delete shelved tracks (1)…").rect();
    assert!(prune_rect.top() > db_path_bottom);
    assert!(delete_shelved_rect.top() > prune_rect.bottom());

    h.inner.get_by_label(PRUNE_LABEL).click();
    h.inner.run_steps(3);
    assert!(!Popup::is_any_open(&h.inner.ctx));
    h.inner
        .get_by_role_and_label(Role::Window, PRUNE_WINDOW_TITLE);
    h.inner.get_by_label("Cancel").click();
    h.inner.run_steps(3);

    super::open_storage_menu(&mut h);
    h.inner.get_by_label("Delete shelved tracks (1)…").click();
    h.inner.run_steps(3);
    assert!(!Popup::is_any_open(&h.inner.ctx));
    h.inner
        .get_by_role_and_label(Role::Window, DELETE_SHELVED_WINDOW_TITLE);
    h.inner.get_by_label("Cancel").click();
    h.inner.run_steps(3);

    h.state_mut()
        .set_entries(vec![listing::entry_with_identity("auto:plain.gtd")]);
    h.inner.run_steps(2);
    assert!(
        h.inner
            .query_by_label_contains(&format!("1 recording {MIDDLE_DOT}"))
            .is_none()
    );
    assert_eq!(
        h.inner.query_all(By::new().label("1 recording")).count(),
        2,
        "both the toolbar count and footer should read '1 recording' when total size is zero"
    );
    super::open_storage_menu(&mut h);
    let disabled_delete = h.inner.get_by_label("Delete shelved tracks…");
    assert!(disabled_delete.accesskit_node().is_disabled());
    let disabled_center = disabled_delete.rect().center();
    h.inner.hover_at_and_settle(disabled_center, 4);
    h.inner.get_by_label("No shelved tracks to delete");
}

#[test]
fn read_only_history_shows_local_lock_indicator_and_disables_storage_writes() {
    let owner = settled_toolbar_harness(
        toolbar_test_entries(),
        egui::vec2(960.0, 500.0),
        WriteAccess::Owner,
    );
    assert!(owner.inner.query_by_label(READ_ONLY_STATUS_LABEL).is_none());

    let mut h = settled_toolbar_harness(
        toolbar_test_entries(),
        egui::vec2(960.0, 500.0),
        WriteAccess::ReadOnly,
    );

    let indicator = h.inner.get_by_label(READ_ONLY_STATUS_LABEL);
    let indicator_center = indicator.rect().center();
    h.inner.hover_at_and_settle(indicator_center, 4);
    h.inner.get_by_label(READ_ONLY_RECORDING_HISTORY_HOVER);

    assert!(
        !h.inner
            .nth_matching(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL), 0)
            .accesskit_node()
            .is_disabled()
    );

    super::open_storage_menu(&mut h);
    for control in [
        AUTO_STORE_LABEL,
        "Auto-prune when over",
        "Confirm before pruning",
        PRUNE_LABEL,
        "Delete shelved tracks (1)…",
    ] {
        let node = h.inner.get_by_label(control);
        assert!(
            node.accesskit_node().is_disabled(),
            "{control:?} must be disabled in a read-only session"
        );
        let center = node.rect().center();
        h.inner.hover_at_and_settle(center, 4);
        h.inner
            .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);
    }
}

#[test]
fn search_trims_whitespace_and_keeps_clear_button_visible_for_whitespace_input() {
    let mut h = settled_toolbar_harness(
        toolbar_test_entries(),
        egui::vec2(960.0, 500.0),
        WriteAccess::Owner,
    );

    h.state_mut().window.filters.set_search("   ");
    h.inner.run_steps(2);
    assert!(!h.state().window.filters.applied().is_active());
    h.inner.get_by_label("3 recordings");
    h.inner.get_by_label(CLEAR_SEARCH_LABEL);
    h.inner.get_by_label("alpha.gtd");
    h.inner.get_by_label("beta.gtd");
    h.inner.get_by_label("gamma.gtd");

    h.state_mut().window.filters.set_search("  beta  ");
    h.inner.run_steps(2);
    assert_eq!(
        h.state().window.filters.applied().search_query.as_deref(),
        Some("beta")
    );
    h.inner.get_by_label("1 of 3 recordings");
    h.inner.get_by_label("beta.gtd");
    assert!(h.inner.query_by_label("alpha.gtd").is_none());

    h.inner.get_by_label(CLEAR_SEARCH_LABEL).click();
    h.inner.run_steps(2);
    assert!(h.state().window.filters.search().is_empty());
    assert!(h.inner.query_by_label(CLEAR_SEARCH_LABEL).is_none());
}

#[rstest]
#[case::min_points_only(Some("100"), None, None, None, "Filters (1)", "Points: ≥100")]
#[case::max_points_only(None, Some("300"), None, None, "Filters (1)", "Points: ≤300")]
#[case::equal_points(Some("200"), Some("200"), None, None, "Filters (2)", "Points: 200")]
#[case::points_range(Some("100"), Some("300"), None, None, "Filters (2)", "Points: 100–300")]
#[case::date_from_only(
    None,
    None,
    Some("2023-11-15"),
    None,
    "Filters (1)",
    "Started UTC: from 2023-11-15"
)]
#[case::date_to_only(
    None,
    None,
    None,
    Some("2023-11-16"),
    "Filters (1)",
    "Started UTC: through 2023-11-16"
)]
#[case::single_day(
    None,
    None,
    Some("2023-11-15"),
    Some("2023-11-15"),
    "Filters (2)",
    "Started UTC: 2023-11-15"
)]
#[case::combined_points_and_dates(
    Some("100"),
    Some("300"),
    Some("2023-11-14"),
    Some("2023-11-16"),
    "Filters (4)",
    "Points: 100–300\nStarted UTC: 2023-11-14 to 2023-11-16"
)]
fn filters_button_hover_summarizes_active_range_bounds(
    #[case] min_points: Option<&str>,
    #[case] max_points: Option<&str>,
    #[case] date_from: Option<&str>,
    #[case] date_to: Option<&str>,
    #[case] expected_button_label: &str,
    #[case] expected_summary: &str,
) {
    let mut h = settled_toolbar_harness(
        toolbar_test_entries(),
        egui::vec2(960.0, 500.0),
        WriteAccess::Owner,
    );
    {
        let filters = &mut h.state_mut().window.filters;
        if let Some(min) = min_points {
            filters.points_mut().set_draft(RangeBound::Lower, min);
        }
        if let Some(max) = max_points {
            filters.points_mut().set_draft(RangeBound::Upper, max);
        }
        if let Some(from) = date_from {
            filters.dates_mut().set_draft(RangeBound::Lower, from);
        }
        if let Some(to) = date_to {
            filters.dates_mut().set_draft(RangeBound::Upper, to);
        }
    }
    h.inner.run_steps(2);

    let button = h.inner.get_by_label(expected_button_label);
    assert_eq!(
        button.accesskit_node().description().as_deref(),
        Some(expected_summary)
    );
    let center = button.rect().center();
    h.inner.hover_at_and_settle(center, 4);
    h.inner.get_by_label(expected_summary);
}

#[test]
fn empty_history_disables_search_and_filters_keeps_storage_enabled_and_clears_trapped_filters() {
    let mut h = settled_toolbar_harness(
        toolbar_test_entries(),
        egui::vec2(960.0, 500.0),
        WriteAccess::Owner,
    );
    h.state_mut().window.filters.set_search("beta");
    h.state_mut()
        .window
        .filters
        .points_mut()
        .set_draft(RangeBound::Lower, "150");
    h.inner.run_steps(2);

    h.state_mut().set_entries(Vec::new());
    h.inner.run_steps(2);

    assert!(h.state().window.filters.search().is_empty());
    assert!(!h.state().window.filters.has_range_state());

    for label in [SEARCH_RECORDINGS_LABEL, FILTERS_LABEL] {
        let node = h.inner.get_by_label(label);
        assert!(
            node.accesskit_node().is_disabled(),
            "{label:?} should be disabled when history has zero recordings"
        );
        let center = node.rect().center();
        h.inner.hover_at_and_settle(center, 4);
        h.inner.get_by_label(NO_RECORDINGS_TO_FILTER_HOVER);
    }

    assert!(
        !h.inner
            .get_by_label(STORAGE_SETTINGS_LABEL)
            .accesskit_node()
            .is_disabled()
    );

    h.state_mut().set_entries(toolbar_test_entries());
    h.inner.run_steps(2);
    h.inner.get_by_label("3 recordings");
    h.inner.get_by_label("alpha.gtd");
    h.inner.get_by_label("beta.gtd");
    h.inner.get_by_label("gamma.gtd");
}
