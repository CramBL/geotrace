use egui::{Color32, Event, Key, Modifiers, PointerButton, Role, Shape, Visuals};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use egui_phosphor::regular::{
    INFO as ICON_INFO, PAPERCLIP as ICON_PAPERCLIP, PENCIL_SIMPLE as ICON_PENCIL_SIMPLE,
};
use gt_pending_writes::WriteAccess;
use gt_store::{DatabaseRef, NavPointTimeRange, RecordingEntry};
use gt_test_utils::{By, HarnessInteraction as _, TestHarness};
use rstest::rstest;

use super::super::presentation::{PresentedRecording, RecordingPresentation};
use super::super::row_actions::{
    DELETE_RECORDING_SHORTCUT, DETAILS_SHORTCUT, RENAME_IDENTITY_SHORTCUT,
};
use super::super::selection::{HISTORY_TABLE_FOCUS_ID, HISTORY_TABLE_LABEL};
use super::{
    DELETE_RECORDING_LABEL, DELETE_RECORDING_WINDOW_TITLE, DETAILS_LABEL, FILTERS_LABEL,
    HistoryHarness, ICON_TRASH, NEW_IDENTITY_FIELD_LABEL, OPEN_RECORDING_LABEL, PRUNE_LABEL,
    RECORDING_ACTIONS_LABEL, RENAME_IDENTITY_LABEL, RENAME_IDENTITY_WINDOW_TITLE, RETRY_LABEL,
    ResolvedSelection, RowOpenTestState, SEARCH_RECORDINGS_LABEL, SHOW_SHELVED_TRACKS_LABEL,
    STORAGE_SETTINGS_LABEL, ShelvedTracks, TotalTracks, UNSHELVE_ALL_LABEL, UNSHELVE_LABEL,
    listing,
};
use crate::app::keyboard_scope::KeyboardAccess;

struct DatedEntrySpec<'a> {
    identity: &'a str,
    start_us: i64,
    nav_points: u64,
    size_bytes: u64,
}

fn dated_entry(
    DatedEntrySpec {
        identity,
        start_us,
        nav_points,
        size_bytes,
    }: DatedEntrySpec<'_>,
) -> RecordingEntry {
    let mut entry = listing::entry_with_identity(identity);
    entry.meta.time_range = NavPointTimeRange::covering(&[start_us, start_us + 600_000_000]);
    entry.meta.nav_point_count = nav_points;
    entry.meta.gtd_size_bytes = size_bytes;
    entry
}

fn three_recordings() -> Vec<RecordingEntry> {
    let mut alpha =
        listing::entry_with_shelved_tracks("auto:alpha.gtd", TotalTracks(3), ShelvedTracks(1));
    alpha.meta.time_range =
        NavPointTimeRange::covering(&[1_700_000_000_000_000, 1_700_000_600_000_000]);
    alpha.meta.nav_point_count = 100;
    alpha.meta.gtd_size_bytes = 1024;
    vec![
        listing::with_stored_logs(alpha, 2),
        dated_entry(DatedEntrySpec {
            identity: "auto:beta.gtd",
            start_us: 1_700_010_000_000_000,
            nav_points: 200,
            size_bytes: 2048,
        }),
        dated_entry(DatedEntrySpec {
            identity: "auto:gamma.gtd",
            start_us: 1_700_020_000_000_000,
            nav_points: 300,
            size_bytes: 3072,
        }),
    ]
}

fn settled_harness(
    entries: Vec<RecordingEntry>,
    size: egui::Vec2,
) -> TestHarness<'static, HistoryHarness> {
    let mut harness = TestHarness::builder()
        .size(size)
        .step_dt(1.0 / 60.0)
        .ui_state(super::show_history, super::history_harness(entries));
    for _ in 0..4 {
        harness.run();
    }
    harness
}

fn fill_x_span_for_row(
    harness: &TestHarness<'_, HistoryHarness>,
    row_y: f32,
    fill: Color32,
) -> Option<(f32, f32)> {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for clipped in &harness.inner.output().shapes {
        if let Shape::Rect(rect_shape) = &clipped.shape
            && rect_shape.fill == fill
            && rect_shape.rect.top() <= row_y
            && rect_shape.rect.bottom() >= row_y
        {
            min_x = min_x.min(rect_shape.rect.left());
            max_x = max_x.max(rect_shape.rect.right());
        }
    }
    min_x.is_finite().then_some((min_x, max_x))
}

fn has_stroke_around_y(
    harness: &TestHarness<'_, HistoryHarness>,
    row_y: f32,
    stroke: egui::Stroke,
) -> bool {
    harness.inner.output().shapes.iter().any(|clipped| {
        matches!(
            &clipped.shape,
            Shape::Rect(rect_shape)
                if rect_shape.stroke == stroke
                    && rect_shape.rect.top() <= row_y
                    && rect_shape.rect.bottom() >= row_y
                    && rect_shape.rect.height() < 60.0
        )
    })
}

fn has_table_focus_stroke(harness: &TestHarness<'_, HistoryHarness>) -> bool {
    let table = harness.inner.get_by_label(HISTORY_TABLE_LABEL).rect();
    let stroke = harness.inner.ctx.global_style().visuals.selection.stroke;
    harness.inner.output().shapes.iter().any(|clipped| {
        matches!(
            &clipped.shape,
            Shape::Rect(rect_shape)
                if rect_shape.stroke == stroke
                    && (rect_shape.rect.left() - table.left()).abs() <= 2.0
                    && (rect_shape.rect.right() - table.right()).abs() <= 2.0
                    && rect_shape.rect.height() >= table.height() - 2.0
        )
    })
}

#[derive(Clone, Copy)]
enum HoverSpot {
    Action,
    Gap,
    Identity,
    Metadata,
}

#[rstest]
#[case::wide_identity(egui::vec2(960.0, 500.0), HoverSpot::Identity)]
#[case::wide_metadata(egui::vec2(960.0, 500.0), HoverSpot::Metadata)]
#[case::wide_gap(egui::vec2(960.0, 500.0), HoverSpot::Gap)]
#[case::wide_action(egui::vec2(960.0, 500.0), HoverSpot::Action)]
#[case::narrow_identity(egui::vec2(660.0, 500.0), HoverSpot::Identity)]
#[case::narrow_metadata(egui::vec2(660.0, 500.0), HoverSpot::Metadata)]
#[case::narrow_gap(egui::vec2(660.0, 500.0), HoverSpot::Gap)]
#[case::narrow_action(egui::vec2(660.0, 500.0), HoverSpot::Action)]
fn hovering_any_part_of_a_row_highlights_the_complete_row(
    #[case] size: egui::Vec2,
    #[case] spot: HoverSpot,
) {
    let mut harness = settled_harness(three_recordings(), size);
    let gamma_rect = harness.inner.get_by_label("gamma.gtd").rect();
    let row_y = gamma_rect.center().y;
    let open_rect = harness
        .inner
        .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
        .find(|node| (node.rect().center().y - row_y).abs() < 6.0)
        .expect("gamma Open button")
        .rect();
    let more_rect = harness
        .inner
        .query_all(By::new().role(Role::Button).label(RECORDING_ACTIONS_LABEL))
        .find(|node| (node.rect().center().y - row_y).abs() < 6.0)
        .expect("gamma overflow button")
        .rect();
    let points_rect = harness.inner.get_by_label("300").rect();

    let pointer = match spot {
        HoverSpot::Identity => gamma_rect.center(),
        HoverSpot::Metadata => points_rect.center(),
        HoverSpot::Gap => egui::pos2(gamma_rect.right() + 20.0, row_y),
        HoverSpot::Action => open_rect.center(),
    };
    harness.inner.hover_at_and_settle(pointer, 2);

    let hover_fill = harness
        .inner
        .ctx
        .global_style()
        .visuals
        .table_hovered_row_fill();
    let (left, right) =
        fill_x_span_for_row(&harness, row_y, hover_fill).expect("hovered row fill span");
    assert!(left < gamma_rect.left());
    assert!(right >= more_rect.right());

    let beta_y = harness.inner.get_by_label("beta.gtd").rect().center().y;
    assert_eq!(fill_x_span_for_row(&harness, beta_y, hover_fill), None);
}

#[rstest]
#[case::dark(true)]
#[case::light(false)]
fn hover_selected_and_focused_rows_have_distinct_theme_aware_visuals(#[case] dark_mode: bool) {
    let mut harness = settled_harness(three_recordings(), egui::vec2(960.0, 500.0));
    harness.inner.ctx.set_visuals(if dark_mode {
        Visuals::dark()
    } else {
        Visuals::light()
    });
    harness.inner.run_steps(2);

    let visuals = harness.inner.ctx.global_style().visuals.clone();
    let hover_fill = visuals.table_hovered_row_fill();
    let selected_fill = visuals.table_selected_row_fill();
    let stripe_fill = visuals.table_stripe_fill();
    assert_ne!(hover_fill, selected_fill);
    assert_ne!(hover_fill, stripe_fill);
    assert_ne!(selected_fill, stripe_fill);

    let gamma_pos = harness.inner.get_by_label("gamma.gtd").rect().center();
    let beta_pos = harness.inner.get_by_label("beta.gtd").rect().center();
    harness.inner.click_at(gamma_pos);
    harness.inner.run_steps(2);
    harness.inner.hover_at_and_settle(beta_pos, 2);

    assert!(fill_x_span_for_row(&harness, gamma_pos.y, selected_fill).is_some());
    assert!(has_stroke_around_y(
        &harness,
        gamma_pos.y,
        visuals.selection.stroke
    ));
    assert!(!has_table_focus_stroke(&harness));
    assert!(fill_x_span_for_row(&harness, beta_pos.y, hover_fill).is_some());
    assert!(!has_stroke_around_y(
        &harness,
        beta_pos.y,
        visuals.selection.stroke
    ));

    harness.inner.get_by_label(SEARCH_RECORDINGS_LABEL).click();
    harness.inner.run_steps(2);
    assert!(fill_x_span_for_row(&harness, gamma_pos.y, selected_fill).is_some());
    assert!(!has_stroke_around_y(
        &harness,
        gamma_pos.y,
        visuals.selection.stroke
    ));
    assert!(!has_table_focus_stroke(&harness));

    harness.state_mut().window.filters.set_search("beta");
    harness
        .inner
        .ctx
        .memory_mut(|memory| memory.request_focus(egui::Id::unique(HISTORY_TABLE_FOCUS_ID)));
    harness.inner.run_steps(2);
    assert!(has_table_focus_stroke(&harness));
}

#[test]
fn snapshot_history_window_selected_and_focused() {
    let entries = three_recordings();
    let loaded_meta = entries[0].meta;
    let mut state = super::history_harness(entries);
    state.loaded_metas.push(loaded_meta);
    state.worker.hide_path();
    let mut harness = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(super::show_history, state);
    for _ in 0..4 {
        harness.run();
    }
    let gamma_pos = harness.inner.get_by_label("gamma.gtd").rect().center();
    let beta_pos = harness.inner.get_by_label("beta.gtd").rect().center();
    harness.inner.click_at(gamma_pos);
    harness.inner.run_steps(2);
    harness.inner.hover_at_and_settle(beta_pos, 2);
    harness.snapshot("history_window_selected_and_focused");
}

#[derive(Clone, Copy)]
enum RowSurfaceSpot {
    Gap,
    Identity,
    Metadata,
}

#[rstest]
#[case::identity(RowSurfaceSpot::Identity)]
#[case::metadata(RowSurfaceSpot::Metadata)]
#[case::gap(RowSurfaceSpot::Gap)]
fn double_clicking_ordinary_row_surface_selects_and_opens_without_renaming(
    #[case] spot: RowSurfaceSpot,
) {
    let entries = three_recordings();
    let gamma_ref = entries[2].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));
    let gamma_rect = harness.inner.get_by_label("gamma.gtd").rect();
    let points_rect = harness.inner.get_by_label("300").rect();
    let target = match spot {
        RowSurfaceSpot::Identity => gamma_rect.center(),
        RowSurfaceSpot::Metadata => points_rect.center(),
        RowSurfaceSpot::Gap => egui::pos2(gamma_rect.right() + 20.0, gamma_rect.center().y),
    };

    harness.inner.double_click_at(target);
    harness.inner.run_steps(2);

    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );
    assert_eq!(harness.state().opened_recordings, vec![gamma_ref]);
    assert!(!harness.state().window.rename_identity_dialog.is_up());
    assert!(
        harness
            .inner
            .query_all(By::new().role(Role::TextInput).value("gamma.gtd"))
            .next()
            .is_none()
    );
}

#[derive(Clone, Copy)]
enum GuardedOpenState {
    AwaitingChoice,
    Failed,
    Loaded,
    Opening,
}

#[rstest]
#[case::loaded(GuardedOpenState::Loaded, false)]
#[case::opening(GuardedOpenState::Opening, false)]
#[case::awaiting_choice(GuardedOpenState::AwaitingChoice, false)]
#[case::failed(GuardedOpenState::Failed, true)]
fn double_click_and_enter_respect_row_open_state_guard(
    #[case] state: GuardedOpenState,
    #[case] expected_open: bool,
) {
    let entries = three_recordings();
    let gamma_ref = entries[2].db_ref.clone();
    let gamma_meta = entries[2].meta;
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));
    match state {
        GuardedOpenState::Loaded => harness.state_mut().loaded_metas.push(gamma_meta),
        GuardedOpenState::Opening => harness
            .state_mut()
            .row_opens
            .set_state_for_test(gamma_ref.clone(), RowOpenTestState::Opening),
        GuardedOpenState::AwaitingChoice => harness
            .state_mut()
            .row_opens
            .set_state_for_test(gamma_ref.clone(), RowOpenTestState::AwaitingChoice),
        GuardedOpenState::Failed => harness.state_mut().row_opens.set_state_for_test(
            gamma_ref.clone(),
            RowOpenTestState::Failed("boom".to_owned()),
        ),
    }
    harness.inner.run_steps(2);

    let gamma_pos = harness.inner.get_by_label("gamma.gtd").rect().center();
    harness.inner.double_click_at(gamma_pos);
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );
    if expected_open {
        assert_eq!(harness.state().opened_recordings, vec![gamma_ref.clone()]);
        harness.state_mut().opened_recordings.clear();
        harness.state_mut().row_opens.set_state_for_test(
            gamma_ref.clone(),
            RowOpenTestState::Failed("boom".to_owned()),
        );
        harness.inner.run_steps(2);
    } else {
        assert!(harness.state().opened_recordings.is_empty());
    }

    harness.inner.key_press(Key::Enter);
    harness.inner.run_steps(2);
    if expected_open {
        assert_eq!(harness.state().opened_recordings, vec![gamma_ref]);
    } else {
        assert!(harness.state().opened_recordings.is_empty());
    }
}

#[derive(Clone, Copy)]
enum NestedRowControl {
    AttachedLogs,
    EnabledShelfCaret,
    OpenButton,
    OverflowMenu,
    RetryButton,
}

#[rstest]
#[case::enabled_shelf_caret(NestedRowControl::EnabledShelfCaret, 0)]
#[case::attached_logs(NestedRowControl::AttachedLogs, 0)]
#[case::overflow_menu(NestedRowControl::OverflowMenu, 0)]
#[case::open_button(NestedRowControl::OpenButton, 1)]
#[case::retry_button(NestedRowControl::RetryButton, 1)]
fn double_clicking_nested_controls_does_not_also_open_via_row(
    #[case] control: NestedRowControl,
    #[case] expected_opens: usize,
) {
    let entries = three_recordings();
    let alpha_ref = entries[0].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));
    if matches!(control, NestedRowControl::RetryButton) {
        harness.state_mut().row_opens.set_state_for_test(
            alpha_ref.clone(),
            RowOpenTestState::Failed("boom".to_owned()),
        );
        harness.inner.run_steps(2);
    }

    let alpha_y = harness.inner.get_by_label("alpha.gtd").rect().center().y;
    let target = match control {
        NestedRowControl::EnabledShelfCaret => harness
            .inner
            .query_all(By::new().label(SHOW_SHELVED_TRACKS_LABEL))
            .find(|node| (node.rect().center().y - alpha_y).abs() < 6.0)
            .expect("enabled shelf caret")
            .rect()
            .center(),
        NestedRowControl::AttachedLogs => harness
            .inner
            .get_by_label(format!("{ICON_PAPERCLIP} 2").as_str())
            .rect()
            .center(),
        NestedRowControl::OverflowMenu => harness
            .inner
            .query_all(By::new().role(Role::Button).label(RECORDING_ACTIONS_LABEL))
            .find(|node| (node.rect().center().y - alpha_y).abs() < 6.0)
            .expect("alpha overflow menu")
            .rect()
            .center(),
        NestedRowControl::OpenButton => harness
            .inner
            .query_all(By::new().role(Role::Button).label(OPEN_RECORDING_LABEL))
            .find(|node| (node.rect().center().y - alpha_y).abs() < 6.0)
            .expect("alpha Open button")
            .rect()
            .center(),
        NestedRowControl::RetryButton => harness
            .inner
            .get_by_role_and_label(Role::Button, RETRY_LABEL)
            .rect()
            .center(),
    };

    harness.inner.double_click_at(target);
    harness.inner.run_steps(2);
    assert_eq!(harness.state().opened_recordings.len(), expected_opens);
}

#[test]
fn right_clicking_metadata_cell_opens_row_context_menu() {
    let mut harness = settled_harness(three_recordings(), egui::vec2(960.0, 500.0));
    harness.inner.get_by_label("300").click_secondary();
    harness.inner.run_steps(2);
    harness
        .inner
        .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str());
    harness
        .inner
        .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str());
}

#[test]
fn covered_rows_behind_menu_or_dialog_do_not_respond_to_hover_or_clicks() {
    let entries = three_recordings();
    let gamma_ref = entries[2].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));
    let gamma_pos = harness.inner.get_by_label("gamma.gtd").rect().center();
    let beta_y = harness.inner.get_by_label("beta.gtd").rect().center().y;
    let alpha_y = harness.inner.get_by_label("alpha.gtd").rect().center().y;

    harness.inner.get_by_label("gamma.gtd").click_secondary();
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );
    let rename_rect = harness
        .inner
        .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
        .rect();
    let delete_rect = harness
        .inner
        .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str())
        .rect();
    let covered_point = if (rename_rect.center().y - beta_y).abs() < 12.0 {
        rename_rect.center()
    } else {
        delete_rect.center()
    };
    harness.inner.hover_at_and_settle(covered_point, 2);
    let hover_fill = harness
        .inner
        .ctx
        .global_style()
        .visuals
        .table_hovered_row_fill();
    assert_eq!(fill_x_span_for_row(&harness, beta_y, hover_fill), None);
    assert_eq!(fill_x_span_for_row(&harness, alpha_y, hover_fill), None);

    harness.inner.click_at(delete_rect.center());
    harness.inner.run_steps(3);
    assert!(harness.state().window.has_open_dialog());

    let dialog_rect = harness
        .inner
        .get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE)
        .rect();
    let covered_row_point = [beta_y, alpha_y, gamma_pos.y]
        .into_iter()
        .map(|y| egui::pos2(dialog_rect.center().x, y))
        .find(|point| dialog_rect.contains(*point))
        .expect("dialog overlaps at least one row");
    harness.inner.hover_at_and_settle(covered_row_point, 2);
    assert_eq!(
        fill_x_span_for_row(&harness, covered_row_point.y, hover_fill),
        None
    );
    harness.inner.double_click_at(covered_row_point);
    harness.inner.run_steps(2);
    assert!(harness.state().opened_recordings.is_empty());
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );
}

#[test]
fn tab_traversal_reaches_history_table_and_open_shelf_controls() {
    let tracks = super::one_live_track_and_shelved_tracks(2);
    let state = super::history_harness_with_stored_tracks(&tracks);
    let mut harness = TestHarness::builder()
        .size(egui::vec2(900.0, 500.0))
        .ui_state(super::pump_history, state);
    assert!(
        harness
            .inner
            .step_until(|h| h.query_by_label_contains("ride.gtd").is_some())
    );
    for _ in 0..4 {
        harness.run();
    }

    harness
        .inner
        .get_by_label(SHOW_SHELVED_TRACKS_LABEL)
        .click();
    assert!(
        harness
            .inner
            .step_until(|h| h.query_by_label(UNSHELVE_ALL_LABEL).is_some())
    );
    harness.inner.run_steps(2);

    harness.inner.ctx.memory_mut(|memory| {
        if let Some(focused) = memory.focused() {
            memory.surrender_focus(focused);
        }
    });
    let mut reached_table = false;
    for _ in 0..40 {
        harness.inner.key_press(Key::Tab);
        harness.inner.run_steps(2);
        if harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
        {
            reached_table = true;
            break;
        }
    }
    assert!(reached_table, "Tab traversal should reach History table");

    let mut reached_shelf_control = false;
    for _ in 0..20 {
        harness.inner.key_press(Key::Tab);
        harness.inner.run_steps(2);
        let unshelve_focused = harness
            .inner
            .query_all(By::new().role(Role::Button).label(UNSHELVE_LABEL))
            .any(|node| node.accesskit_node().is_focused());
        let unshelve_all_focused = harness
            .inner
            .get_by_label(UNSHELVE_ALL_LABEL)
            .accesskit_node()
            .is_focused();
        if unshelve_focused || unshelve_all_focused {
            reached_shelf_control = true;
            break;
        }
    }
    assert!(
        reached_shelf_control,
        "Tab traversal from History table should reach open shelf controls"
    );
}

#[test]
fn keyboard_navigation_and_scroll_reveal_work_on_virtualized_list() {
    let entries: Vec<RecordingEntry> = (0_u32..40)
        .map(|index| {
            dated_entry(DatedEntrySpec {
                identity: &format!("auto:rec_{index:02}.gtd"),
                start_us: 1_700_000_000_000_000 + i64::from(index) * 60_000_000,
                nav_points: 100 + u64::from(index),
                size_bytes: 1024,
            })
        })
        .collect();
    // Default sort is Date descending: rec_39 first, rec_00 last.
    let expected_order: Vec<DatabaseRef> = entries
        .iter()
        .rev()
        .map(|entry| entry.db_ref.clone())
        .collect();

    let mut harness = settled_harness(entries, egui::vec2(900.0, 320.0));
    assert!(harness.inner.query_by_label("rec_00.gtd").is_none());

    harness.inner.get_by_label("rec_39.gtd").click();
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&expected_order[0])
    );

    harness.inner.key_press(Key::ArrowDown);
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&expected_order[1])
    );
    assert!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
    );

    harness.inner.key_press(Key::ArrowUp);
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&expected_order[0])
    );

    harness.inner.key_press(Key::PageDown);
    harness.inner.run_steps(3);
    let after_page_down = harness
        .state()
        .window
        .selection
        .selected()
        .cloned()
        .expect("selected after PageDown");
    let page_index = expected_order
        .iter()
        .position(|db_ref| *db_ref == after_page_down)
        .expect("page target in order");
    assert!(page_index >= 2, "PageDown should advance by visible rows");
    let page_name = format!("rec_{:02}.gtd", 39 - page_index);
    harness.inner.get_by_label(page_name.as_str());

    harness.inner.key_press(Key::PageUp);
    harness.inner.run_steps(3);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&expected_order[0])
    );

    harness.inner.key_press(Key::End);
    harness.inner.run_steps(3);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&expected_order[39])
    );
    harness.inner.get_by_label("rec_00.gtd");

    harness.inner.key_press(Key::Enter);
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().opened_recordings,
        vec![expected_order[39].clone()]
    );

    harness.inner.key_press(Key::Home);
    harness.inner.run_steps(3);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&expected_order[0])
    );
    harness.inner.get_by_label("rec_39.gtd");
}

#[derive(Clone, Copy)]
enum BlockedInputOwner {
    ContextMenu,
    DeleteRecordingDialog,
    DeleteShelvedDialog,
    DetailsDialog,
    FilterPopover,
    FilterTextEdit,
    ForegroundDialog,
    PruneDialog,
    RenameIdentityDialog,
    StoragePopover,
}

#[rstest]
#[case::filter_text_edit(BlockedInputOwner::FilterTextEdit)]
#[case::filter_popover(BlockedInputOwner::FilterPopover)]
#[case::storage_popover(BlockedInputOwner::StoragePopover)]
#[case::rename_identity_dialog(BlockedInputOwner::RenameIdentityDialog)]
#[case::context_menu(BlockedInputOwner::ContextMenu)]
#[case::prune_dialog(BlockedInputOwner::PruneDialog)]
#[case::delete_recording_dialog(BlockedInputOwner::DeleteRecordingDialog)]
#[case::delete_shelved_dialog(BlockedInputOwner::DeleteShelvedDialog)]
#[case::details_dialog(BlockedInputOwner::DetailsDialog)]
#[case::foreground_dialog(BlockedInputOwner::ForegroundDialog)]
fn listing_shortcuts_are_not_consumed_while_another_control_owns_input(
    #[case] owner: BlockedInputOwner,
) {
    let entries = three_recordings();
    let gamma_ref = entries[2].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));
    harness.inner.get_by_label("gamma.gtd").click();
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );

    match owner {
        BlockedInputOwner::FilterTextEdit => {
            harness.inner.get_by_label(SEARCH_RECORDINGS_LABEL).click();
            harness.inner.run_steps(2);
        }
        BlockedInputOwner::FilterPopover => {
            harness.inner.get_by_label(FILTERS_LABEL).click();
            harness.inner.run_steps(2);
        }
        BlockedInputOwner::StoragePopover => {
            harness.inner.get_by_label(STORAGE_SETTINGS_LABEL).click();
            harness.inner.run_steps(2);
        }
        BlockedInputOwner::RenameIdentityDialog => {
            harness.inner.get_by_label("gamma.gtd").click_secondary();
            harness.inner.run_steps(2);
            harness
                .inner
                .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
                .click_accesskit();
            harness.inner.run_steps(3);
            assert!(harness.state().window.has_open_dialog());
        }
        BlockedInputOwner::ContextMenu => {
            harness.inner.get_by_label("gamma.gtd").click_secondary();
            harness.inner.run_steps(2);
        }
        BlockedInputOwner::PruneDialog => {
            harness.inner.get_by_label(STORAGE_SETTINGS_LABEL).click();
            harness.inner.run_steps(2);
            harness.inner.get_by_label(PRUNE_LABEL).click();
            harness.inner.run_steps(2);
        }
        BlockedInputOwner::DeleteRecordingDialog => {
            harness.inner.get_by_label("gamma.gtd").click_secondary();
            harness.inner.run_steps(2);
            harness
                .inner
                .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str())
                .click_accesskit();
            harness.inner.run_steps(2);
        }
        BlockedInputOwner::DeleteShelvedDialog => {
            harness.inner.get_by_label(STORAGE_SETTINGS_LABEL).click();
            harness.inner.run_steps(2);
            harness
                .inner
                .get_by_label("Delete shelved tracks (1)…")
                .click();
            harness.inner.run_steps(2);
        }
        BlockedInputOwner::DetailsDialog => {
            harness.inner.get_by_label("gamma.gtd").click_secondary();
            harness.inner.run_steps(2);
            harness
                .inner
                .get_by_label(format!("{ICON_INFO} {DETAILS_LABEL}").as_str())
                .click_accesskit();
            harness.inner.run_steps(3);
            assert!(harness.state().window.has_open_dialog());
        }
        BlockedInputOwner::ForegroundDialog => {
            harness.state_mut().keyboard_access = KeyboardAccess::Block;
            harness.inner.run_steps(2);
        }
    }

    let keys: &[Key] = match owner {
        BlockedInputOwner::FilterTextEdit => {
            &[Key::PageDown, Key::End, Key::I, Key::F2, Key::Delete]
        }
        _ => &[Key::ArrowDown, Key::PageDown, Key::End, Key::Enter],
    };
    for &key in keys {
        harness.inner.input_mut().events.push(Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        harness.inner.run_steps(2);
    }

    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );
    assert!(harness.state().opened_recordings.is_empty());
    if matches!(owner, BlockedInputOwner::FilterTextEdit) {
        assert!(!harness.state().window.has_open_dialog());
    }
}

#[test]
fn selection_stays_on_database_ref_across_sort_shelf_filter_and_removal() {
    let entries = three_recordings();
    let alpha_ref = entries[0].db_ref.clone();
    let beta_ref = entries[1].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));

    harness.inner.get_by_label("beta.gtd").click();
    harness.inner.run_steps(2);
    assert_eq!(harness.state().window.selection.selected(), Some(&beta_ref));

    harness
        .inner
        .get_by_role_and_label(Role::Button, "Recording")
        .click();
    harness.inner.run_steps(2);
    assert_eq!(harness.state().window.selection.selected(), Some(&beta_ref));

    harness.state_mut().window.shelf.open(alpha_ref.clone());
    harness.inner.run_steps(2);
    assert_eq!(harness.state().window.selection.selected(), Some(&beta_ref));

    harness.state_mut().window.filters.set_search("gamma");
    harness.inner.run_steps(2);
    let gamma_only = three_recordings().remove(2);
    let gamma_presentation = RecordingPresentation::from_entry(&gamma_only);
    let visible_gamma = [PresentedRecording {
        entry: &gamma_only,
        presentation: &gamma_presentation,
    }];
    assert!(matches!(
        harness.state().window.selection.resolve(&visible_gamma),
        ResolvedSelection::Unresolved
    ));
    harness.inner.ctx.memory_mut(|memory| {
        memory.request_focus(egui::Id::unique(HISTORY_TABLE_FOCUS_ID));
    });
    harness.inner.run_steps(2);
    harness.inner.key_press(Key::Enter);
    harness.inner.run_steps(2);
    assert!(harness.state().opened_recordings.is_empty());

    harness.state_mut().window.filters.set_search("");
    harness.inner.run_steps(2);
    harness.inner.key_press(Key::Enter);
    harness.inner.run_steps(2);
    assert_eq!(harness.state().opened_recordings, vec![beta_ref.clone()]);

    harness.state_mut().opened_recordings.clear();
    let mut remaining = three_recordings();
    remaining.remove(1);
    harness.state_mut().set_entries(remaining);
    harness.inner.run_steps(2);
    assert_eq!(harness.state().window.selection.selected(), None);
    harness.inner.key_press(Key::Enter);
    harness.inner.run_steps(2);
    assert!(harness.state().opened_recordings.is_empty());
}

#[test]
fn cross_frame_click_after_removal_does_not_open_the_replacement_recording() {
    let entries = three_recordings();
    let beta_ref = entries[1].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));
    let first_row_pos = harness.inner.get_by_label("gamma.gtd").rect().center();

    harness.inner.click_at(first_row_pos);
    let mut remaining = three_recordings();
    remaining.remove(2);
    harness.state_mut().set_entries(remaining);
    harness.step();
    harness.inner.click_at(first_row_pos);
    assert!(
        harness
            .inner
            .ctx
            .input(|input| input.pointer.button_double_clicked(PointerButton::Primary))
    );
    harness.inner.run_steps(2);

    assert_eq!(harness.state().window.selection.selected(), Some(&beta_ref));
    assert!(harness.state().opened_recordings.is_empty());
}

#[test]
fn cross_frame_click_after_nested_control_does_not_open_recording() {
    let entries = three_recordings();
    let alpha_ref = entries[0].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));
    let alpha_y = harness.inner.get_by_label("alpha.gtd").rect().center().y;
    let caret_rect = harness
        .inner
        .query_all(By::new().label(SHOW_SHELVED_TRACKS_LABEL))
        .find(|node| (node.rect().center().y - alpha_y).abs() < 6.0)
        .expect("alpha shelf caret")
        .rect();

    let caret_edge = egui::pos2(caret_rect.right() - 1.0, caret_rect.center().y);
    let row_surface_near_caret = egui::pos2(caret_rect.right() + 2.0, caret_rect.center().y);
    harness.inner.click_at(caret_edge);
    assert!(harness.state().window.shelf.is_open_on(&alpha_ref));
    harness.inner.click_at(row_surface_near_caret);
    assert!(
        harness
            .inner
            .ctx
            .input(|input| input.pointer.button_double_clicked(PointerButton::Primary))
    );
    harness.inner.run_steps(2);

    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&alpha_ref)
    );
    assert!(harness.state().opened_recordings.is_empty());

    harness.inner.run_steps(25);
    let alpha_pos = harness.inner.get_by_label("alpha.gtd").rect().center();
    harness.inner.click_at(alpha_pos);
    harness.inner.click_at(alpha_pos);
    harness.inner.run_steps(2);
    assert_eq!(harness.state().opened_recordings, vec![alpha_ref]);
}

#[test]
fn f2_opens_rename_dialog_for_selected_row_and_escape_returns_focus_to_listing() {
    let entries = three_recordings();
    let gamma_ref = entries[2].db_ref.clone();
    let beta_ref = entries[1].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));

    harness.inner.ctx.memory_mut(|memory| {
        memory.request_focus(egui::Id::unique(HISTORY_TABLE_FOCUS_ID));
    });
    harness.inner.run_steps(2);
    harness.inner.key_press(Key::F2);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.has_open_dialog());

    harness.inner.get_by_label("gamma.gtd").click();
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );
    harness.inner.key_press(Key::F2);
    harness.inner.run_steps(3);
    assert!(harness.state().window.has_open_dialog());
    let dialog = harness
        .inner
        .get_by_role_and_label(Role::Window, RENAME_IDENTITY_WINDOW_TITLE);
    dialog.get_by_label("auto:gamma.gtd");
    assert_eq!(
        dialog
            .get_by_label(NEW_IDENTITY_FIELD_LABEL)
            .accesskit_node()
            .value(),
        Some("gamma.gtd".to_owned())
    );

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(3);
    assert!(!harness.state().window.has_open_dialog());
    assert!(harness.state().window.open);
    assert!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
    );
    harness.inner.key_press(Key::ArrowDown);
    harness.inner.run_steps(2);
    assert_eq!(harness.state().window.selection.selected(), Some(&beta_ref));

    harness.state_mut().write_access = WriteAccess::ReadOnly;
    harness.inner.run_steps(2);
    harness.inner.key_press(Key::F2);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.has_open_dialog());

    harness.state_mut().write_access = WriteAccess::Owner;
    harness.state_mut().window.filters.set_search("alpha");
    harness.inner.run_steps(2);
    harness.inner.ctx.memory_mut(|memory| {
        memory.request_focus(egui::Id::unique(HISTORY_TABLE_FOCUS_ID));
    });
    harness.inner.run_steps(2);
    harness.inner.key_press(Key::F2);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.has_open_dialog());
}

fn text_shape_rect_within(
    harness: &TestHarness<'_, HistoryHarness>,
    bounds: egui::Rect,
    exact_text: &str,
) -> Option<egui::Rect> {
    harness.inner.output().shapes.iter().find_map(|clipped| {
        let Shape::Text(text_shape) = &clipped.shape else {
            return None;
        };
        if text_shape.galley.text() != exact_text {
            return None;
        }
        let rect = egui::Rect::from_min_size(text_shape.pos, text_shape.galley.size());
        bounds.expand(2.0).contains_rect(rect).then_some(rect)
    })
}

#[test]
fn row_actions_menu_displays_right_aligned_keyboard_shortcut_hints() {
    let mut harness = settled_harness(three_recordings(), egui::vec2(960.0, 500.0));
    harness.inner.get_by_label("gamma.gtd").click_secondary();
    harness.inner.run_steps(2);

    let items = [
        (format!("{ICON_INFO} {DETAILS_LABEL}"), DETAILS_SHORTCUT),
        (
            format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}"),
            RENAME_IDENTITY_SHORTCUT,
        ),
        (
            format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}"),
            DELETE_RECORDING_SHORTCUT,
        ),
    ];

    let mut shortcut_right_edges = Vec::new();
    for (label, shortcut) in &items {
        let node = harness.inner.get_by_label(label.as_str());
        assert_eq!(
            node.accesskit_node().data().keyboard_shortcut(),
            Some(*shortcut),
            "menu item {label:?} should expose keyboard shortcut {shortcut:?}"
        );
        let button_rect = node.rect();
        let label_rect = text_shape_rect_within(&harness, button_rect, label)
            .expect("painted label text inside menu item");
        let shortcut_rect = text_shape_rect_within(&harness, button_rect, shortcut)
            .expect("painted shortcut hint inside menu item");
        assert!(
            shortcut_rect.left() > label_rect.right(),
            "shortcut {shortcut:?} should appear to the right of {label:?}"
        );
        shortcut_right_edges.push(shortcut_rect.right());
    }

    let min_right = shortcut_right_edges
        .iter()
        .copied()
        .fold(f32::INFINITY, f32::min);
    let max_right = shortcut_right_edges
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        (max_right - min_right) <= 2.0,
        "shortcut hints should share one right edge: {shortcut_right_edges:?}"
    );
}

#[test]
fn keyboard_shelf_controls_expand_collapse_and_toggle_selected_row_with_shelved_tracks() {
    let entries = three_recordings();
    let alpha_ref = entries[0].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));

    harness.inner.get_by_label("alpha.gtd").click();
    harness.inner.run_steps(2);
    assert!(!harness.state().window.shelf.is_open());

    harness.inner.key_press(Key::ArrowRight);
    harness.inner.run_steps(2);
    assert!(harness.state().window.shelf.is_open_on(&alpha_ref));
    assert!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
    );

    harness.inner.key_press(Key::ArrowLeft);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.shelf.is_open());

    harness.inner.key_press(Key::Space);
    harness.inner.run_steps(2);
    assert!(harness.state().window.shelf.is_open_on(&alpha_ref));

    harness.inner.key_press(Key::Space);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.shelf.is_open());

    harness.inner.get_by_label("gamma.gtd").click();
    harness.inner.run_steps(2);
    for key in [Key::ArrowRight, Key::Space, Key::ArrowLeft] {
        harness.inner.key_press(key);
        harness.inner.run_steps(2);
        assert!(!harness.state().window.shelf.is_open());
    }
}

#[test]
fn delete_key_opens_delete_prompt_when_writable_and_backspace_never_deletes() {
    let entries = three_recordings();
    let gamma_ref = entries[2].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));

    harness.inner.get_by_label("gamma.gtd").click();
    harness.inner.run_steps(2);
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );

    harness.inner.key_press(Key::Backspace);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.has_open_dialog());

    harness.inner.key_press(Key::Delete);
    harness.inner.run_steps(3);
    assert!(harness.state().window.has_open_dialog());
    harness
        .inner
        .get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE);

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(3);
    assert!(!harness.state().window.has_open_dialog());

    harness.state_mut().write_access = WriteAccess::ReadOnly;
    harness.inner.ctx.memory_mut(|memory| {
        memory.request_focus(egui::Id::unique(HISTORY_TABLE_FOCUS_ID));
    });
    harness.inner.run_steps(2);
    harness.inner.key_press(Key::Delete);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.has_open_dialog());
}

#[test]
fn history_table_accesskit_value_tracks_selected_row_and_shelf_state() {
    let mut harness = settled_harness(three_recordings(), egui::vec2(960.0, 500.0));
    assert_eq!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .value(),
        None
    );

    harness.inner.get_by_label("gamma.gtd").click();
    harness.inner.run_steps(2);
    assert_eq!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .value()
            .as_deref(),
        Some("gamma.gtd, 2023-11-15 03:46 UTC, row 1 of 3")
    );

    harness.inner.key_press(Key::ArrowDown);
    harness.inner.run_steps(2);
    assert_eq!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .value()
            .as_deref(),
        Some("beta.gtd, 2023-11-15 01:00 UTC, row 2 of 3")
    );

    harness.inner.key_press(Key::ArrowDown);
    harness.inner.run_steps(2);
    assert_eq!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .value()
            .as_deref(),
        Some("alpha.gtd, 2023-11-14 22:13 UTC, row 3 of 3, 1 shelved track, collapsed")
    );

    harness.inner.key_press(Key::ArrowRight);
    harness.inner.run_steps(2);
    assert_eq!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .value()
            .as_deref(),
        Some("alpha.gtd, 2023-11-14 22:13 UTC, row 3 of 3, 1 shelved track, expanded")
    );

    harness.state_mut().window.filters.set_search("gamma");
    harness.inner.run_steps(2);
    assert_eq!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .value(),
        None
    );
}

#[test]
fn right_clicking_unselected_row_selects_it_without_scrolling_or_priming_double_click() {
    let entries: Vec<RecordingEntry> = (0_u32..30)
        .map(|index| {
            dated_entry(DatedEntrySpec {
                identity: &format!("auto:rec_{index:02}.gtd"),
                start_us: 1_700_000_000_000_000 + i64::from(index) * 60_000_000,
                nav_points: 100 + u64::from(index),
                size_bytes: 1024,
            })
        })
        .collect();
    let target_ref = entries[27].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 260.0));

    let top_before = harness.inner.get_by_label("rec_29.gtd").rect().top();
    let target_pos = harness.inner.get_by_label("rec_27.gtd").rect().center();
    harness.inner.get_by_label("rec_27.gtd").click_secondary();
    harness.inner.run_steps(2);

    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&target_ref)
    );
    harness
        .inner
        .get_by_label(format!("{ICON_INFO} {DETAILS_LABEL}").as_str());
    let top_after = harness.inner.get_by_label("rec_29.gtd").rect().top();
    assert!(
        (top_after - top_before).abs() <= 1.0,
        "right-clicking a row should not scroll the listing (before={top_before}, after={top_after})"
    );

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(2);
    harness.inner.click_at(target_pos);
    harness.inner.run_steps(2);
    assert!(harness.state().opened_recordings.is_empty());
}

#[derive(Clone, Copy)]
enum FocusRestoringChildDialog {
    DeleteRecording,
    DeleteShelved,
    Prune,
}

#[derive(Clone, Copy)]
enum DialogDismissMethod {
    CancelButton,
    Escape,
}

#[rstest]
#[case::delete_recording_escape(
    FocusRestoringChildDialog::DeleteRecording,
    DialogDismissMethod::Escape
)]
#[case::delete_recording_cancel(
    FocusRestoringChildDialog::DeleteRecording,
    DialogDismissMethod::CancelButton
)]
#[case::delete_shelved_escape(
    FocusRestoringChildDialog::DeleteShelved,
    DialogDismissMethod::Escape
)]
#[case::delete_shelved_cancel(
    FocusRestoringChildDialog::DeleteShelved,
    DialogDismissMethod::CancelButton
)]
#[case::prune_escape(FocusRestoringChildDialog::Prune, DialogDismissMethod::Escape)]
#[case::prune_cancel(FocusRestoringChildDialog::Prune, DialogDismissMethod::CancelButton)]
fn closing_child_dialog_restores_focus_to_history_listing(
    #[case] dialog: FocusRestoringChildDialog,
    #[case] dismiss: DialogDismissMethod,
) {
    let entries = three_recordings();
    let beta_ref = entries[1].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));
    harness.inner.get_by_label("gamma.gtd").click();
    harness.inner.run_steps(2);

    match dialog {
        FocusRestoringChildDialog::DeleteRecording => {
            harness.inner.key_press(Key::Delete);
            harness.inner.run_steps(3);
        }
        FocusRestoringChildDialog::DeleteShelved => {
            harness.inner.get_by_label(STORAGE_SETTINGS_LABEL).click();
            harness.inner.run_steps(2);
            harness
                .inner
                .get_by_label("Delete shelved tracks (1)…")
                .click();
            harness.inner.run_steps(3);
        }
        FocusRestoringChildDialog::Prune => {
            harness.inner.get_by_label(STORAGE_SETTINGS_LABEL).click();
            harness.inner.run_steps(2);
            harness.inner.get_by_label(PRUNE_LABEL).click();
            harness.inner.run_steps(3);
        }
    }
    assert!(harness.state().window.has_open_dialog());

    match dismiss {
        DialogDismissMethod::Escape => {
            harness.inner.key_press(Key::Escape);
            harness.inner.run_steps(3);
        }
        DialogDismissMethod::CancelButton => {
            harness.inner.get_by_label("Cancel").click();
            harness.inner.run_steps(3);
        }
    }

    assert!(!harness.state().window.has_open_dialog());
    assert!(harness.state().window.open);
    assert!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
    );

    harness.inner.key_press(Key::ArrowDown);
    harness.inner.run_steps(2);
    assert_eq!(harness.state().window.selection.selected(), Some(&beta_ref));
}

#[test]
fn command_f_focuses_search_and_escape_returns_focus_to_listing() {
    let mut harness = settled_harness(three_recordings(), egui::vec2(960.0, 500.0));

    harness
        .inner
        .key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.inner.run_steps(2);
    assert!(
        harness
            .inner
            .get_by_label(SEARCH_RECORDINGS_LABEL)
            .accesskit_node()
            .is_focused()
    );

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(2);
    assert!(harness.state().window.open);
    assert!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
    );

    harness
        .inner
        .key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.inner.run_steps(2);
    assert!(
        harness
            .inner
            .get_by_label(SEARCH_RECORDINGS_LABEL)
            .accesskit_node()
            .is_focused()
    );

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(2);
    assert!(harness.state().window.open);
    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.open);
}

#[test]
fn command_f_does_not_focus_search_when_child_dialog_open_or_history_empty() {
    let mut harness = settled_harness(three_recordings(), egui::vec2(960.0, 500.0));
    harness.inner.get_by_label("gamma.gtd").click();
    harness.inner.run_steps(2);
    harness.inner.key_press(Key::I);
    harness.inner.run_steps(3);
    assert!(harness.state().window.has_open_dialog());

    harness
        .inner
        .key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.inner.run_steps(2);
    assert!(
        !harness
            .inner
            .get_by_label(SEARCH_RECORDINGS_LABEL)
            .accesskit_node()
            .is_focused()
    );

    let mut empty = settled_harness(Vec::new(), egui::vec2(960.0, 500.0));
    empty.inner.key_press_modifiers(Modifiers::COMMAND, Key::F);
    empty.inner.run_steps(2);
    assert!(
        !empty
            .inner
            .get_by_label(SEARCH_RECORDINGS_LABEL)
            .accesskit_node()
            .is_focused()
    );
}

#[rstest]
#[case::enter(Key::Enter)]
#[case::arrow_down(Key::ArrowDown)]
fn search_handoff_keys_focus_listing_select_first_visible_and_preserve_existing_selection(
    #[case] key: Key,
) {
    let entries = three_recordings();
    let gamma_ref = entries[2].db_ref.clone();
    let beta_ref = entries[1].db_ref.clone();
    let mut harness = settled_harness(entries, egui::vec2(960.0, 500.0));

    harness.inner.get_by_label(SEARCH_RECORDINGS_LABEL).click();
    harness.inner.run_steps(2);
    assert_eq!(harness.state().window.selection.selected(), None);

    harness.inner.key_press(key);
    harness.inner.run_steps(2);
    assert!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
    );
    assert_eq!(
        harness.state().window.selection.selected(),
        Some(&gamma_ref)
    );
    assert!(harness.state().opened_recordings.is_empty());

    harness.inner.key_press(Key::ArrowDown);
    harness.inner.run_steps(2);
    assert_eq!(harness.state().window.selection.selected(), Some(&beta_ref));

    harness
        .inner
        .key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.inner.run_steps(2);
    harness.inner.key_press(key);
    harness.inner.run_steps(2);
    assert!(
        harness
            .inner
            .get_by_label(HISTORY_TABLE_LABEL)
            .accesskit_node()
            .is_focused()
    );
    assert_eq!(harness.state().window.selection.selected(), Some(&beta_ref));
    assert!(harness.state().opened_recordings.is_empty());

    harness
        .inner
        .key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.inner.run_steps(2);
    harness.inner.event(Event::Text("no-match".to_owned()));
    harness.inner.run_steps(2);
    harness.inner.key_press(key);
    harness.inner.run_steps(2);
    assert!(
        harness
            .inner
            .get_by_label(SEARCH_RECORDINGS_LABEL)
            .accesskit_node()
            .is_focused()
    );
    assert!(harness.state().opened_recordings.is_empty());
}
