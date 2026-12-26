use egui::{Key, OutputCommand, Role, Shape};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use egui_phosphor::regular::{
    ARROW_CLOCKWISE as ICON_RETRY, COPY as ICON_COPY, INFO as ICON_INFO,
    PENCIL_SIMPLE as ICON_PENCIL_SIMPLE, TRASH as ICON_TRASH,
};
use gt_pending_writes::WriteAccess;
use gt_store::{
    ChannelSummary, DatabaseRef, IdentityRename, NavPointTimeRange, RecordingDebugTag,
    RecordingEntry, RecordingMeta,
};
use gt_test_utils::window_fit::{self, CRAMPED_VIEWPORT, NARROW_VIEWPORT, SHORT_VIEWPORT};
use gt_test_utils::{
    AuditedWindow, By, ControlLabel, HarnessInteraction as _, TestHarness, WindowFitAssertions as _,
};
use gt_ui_components::ToolWindow;
use gt_ui_theme::EM_DASH;
use rstest::rstest;

use super::super::CHILD_MODAL_OPEN_HOVER;
use super::super::details_dialog::{
    AWAITING_CHOICE_BUTTON_LABEL, CLOSE_DETAILS_LABEL, COPY_IDENTITY_LABEL,
    DETAILS_CLOSE_MIN_GAP_PX, RECORDING_DETAILS_WINDOW_TITLE, RECORDING_UNAVAILABLE_NOTICE,
    RecordingDetailsDialog,
};
use super::super::selection::HISTORY_TABLE_FOCUS_ID;
use super::{
    ALREADY_LOADED_HOVER, AWAITING_CHOICE_LABEL, DELETE_RECORDING_LABEL,
    DELETE_RECORDING_WINDOW_TITLE, DETAILS_LABEL, HistoryHarness, LOADED_LABEL, MAX_HOVER_CHANNELS,
    OPEN_LOG_LABEL, OPEN_RECORDING_LABEL, OPENING_RECORDING_LABEL,
    READ_ONLY_RECORDING_HISTORY_HOVER, RECORDING_ACTIONS_LABEL, RENAME_IDENTITY_LABEL,
    RENAME_IDENTITY_WINDOW_TITLE, RETRY_LABEL, RowOpenTestState, ShelvedTracks, TotalTracks,
    listing, table,
};
use crate::app::history_db::IdentityRenameTargets;
use crate::app::history_row_opens::HistoryRowOpens;

#[derive(Clone, Copy)]
enum DetailsInvocationRoute {
    ContextMenu,
    KeyboardShortcut,
    OverflowMenu,
}

fn detailed_entry() -> RecordingEntry {
    let mut entry = listing::entry_with_shelved_tracks(
        "auto:survey-2026.gtd",
        TotalTracks(4),
        ShelvedTracks(1),
    );
    entry.title = Some("Harbor survey".to_owned());
    entry.device = Some("Fieldlogger X1".to_owned());
    entry.travel_mode = Some("hovercraft".to_owned());
    entry.notes = Some("Signal drop under steel bridge".to_owned());
    entry.meta = RecordingMeta {
        time_range: NavPointTimeRange::covering(&[1_700_000_000_000_000, 1_700_003_665_000_000]),
        nav_point_count: 12_345,
        sat_report_count: 6_789,
        marker_count: 12,
        event_marker_count: 34,
        gtd_size_bytes: 2_621_440,
        debug_tag: Some(RecordingDebugTag::TimeRepair),
    };
    entry.channels = (0..12_u64)
        .map(|index| ChannelSummary {
            name: format!("ch_{index:02}"),
            unit: if index == 1 {
                None
            } else {
                Some("m/s²".to_owned())
            },
            description: (index == 0).then(|| "Primary accelerometer axis".to_owned()),
            components: if index == 0 {
                vec!["x".to_owned(), "y".to_owned(), "z".to_owned()]
            } else {
                Vec::new()
            },
            sample_count: if index == 1 { 1 } else { 1_234 + index },
        })
        .collect();
    listing::with_stored_logs(entry, 2)
}

fn settled_details_harness(
    entries: Vec<RecordingEntry>,
    write_access: WriteAccess,
    size: egui::Vec2,
    pixels_per_point: f32,
) -> TestHarness<'static, HistoryHarness> {
    let mut state = super::history_harness(entries);
    state.write_access = write_access;
    let mut harness = TestHarness::builder()
        .size(size)
        .ui_state(super::show_history, state);
    harness.inner.set_pixels_per_point(pixels_per_point);
    for _ in 0..4 {
        harness.run();
    }
    harness
}

fn open_details_via_route(
    harness: &mut TestHarness<'_, HistoryHarness>,
    row_label: &str,
    route: DetailsInvocationRoute,
) {
    let details_menu_label = format!("{ICON_INFO} {DETAILS_LABEL}");
    match route {
        DetailsInvocationRoute::OverflowMenu => {
            let history_window = harness.inner.get_by_role_and_label(Role::Window, "History");
            let row_y = history_window.get_by_label(row_label).rect().center().y;
            let overflow_button = history_window
                .query_all(By::new().role(Role::Button).label(RECORDING_ACTIONS_LABEL))
                .find(|node| (node.rect().center().y - row_y).abs() < 16.0)
                .expect("row actions button on target row");
            overflow_button.click_accesskit();
            harness.inner.run_steps(2);
            harness
                .inner
                .get_by_label(details_menu_label.as_str())
                .click_accesskit();
            harness.inner.run_steps(4);
        }
        DetailsInvocationRoute::ContextMenu => {
            let history_window = harness.inner.get_by_role_and_label(Role::Window, "History");
            history_window.get_by_label(row_label).click_secondary();
            harness.inner.run_steps(2);
            harness
                .inner
                .get_by_label(details_menu_label.as_str())
                .click_accesskit();
            harness.inner.run_steps(4);
        }
        DetailsInvocationRoute::KeyboardShortcut => {
            let history_window = harness.inner.get_by_role_and_label(Role::Window, "History");
            history_window.get_by_label(row_label).click();
            harness.inner.run_steps(2);
            harness.inner.key_press(Key::I);
            harness.inner.run_steps(4);
        }
    }
}

#[rstest]
#[case::overflow_owner(DetailsInvocationRoute::OverflowMenu, WriteAccess::Owner)]
#[case::overflow_read_only(DetailsInvocationRoute::OverflowMenu, WriteAccess::ReadOnly)]
#[case::context_owner(DetailsInvocationRoute::ContextMenu, WriteAccess::Owner)]
#[case::context_read_only(DetailsInvocationRoute::ContextMenu, WriteAccess::ReadOnly)]
#[case::keyboard_owner(DetailsInvocationRoute::KeyboardShortcut, WriteAccess::Owner)]
#[case::keyboard_read_only(DetailsInvocationRoute::KeyboardShortcut, WriteAccess::ReadOnly)]
fn opening_details_routes_never_load_recording_and_work_in_read_only(
    #[case] route: DetailsInvocationRoute,
    #[case] write_access: WriteAccess,
) {
    let entry = detailed_entry();
    let expected_ref = entry.db_ref.clone();
    let mut harness =
        settled_details_harness(vec![entry], write_access, egui::vec2(1024.0, 640.0), 1.0);

    open_details_via_route(&mut harness, "Harbor survey", route);

    assert!(harness.state().window.has_open_dialog());
    assert_eq!(
        harness.state().window.details_dialog.target(),
        Some(&expected_ref)
    );
    assert!(harness.state().opened_recordings.is_empty());

    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details.get_by_label("auto:survey-2026.gtd");

    let rename_label = format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}");
    let delete_label = format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}");
    let rename_disabled = details
        .get_by_label(rename_label.as_str())
        .accesskit_node()
        .is_disabled();
    let delete_disabled = details
        .get_by_label(delete_label.as_str())
        .accesskit_node()
        .is_disabled();
    assert_eq!(rename_disabled, !write_access.allows_writing());
    assert_eq!(delete_disabled, !write_access.allows_writing());

    if !write_access.allows_writing() {
        let rename_rect = details.get_by_label(rename_label.as_str()).rect();
        let delete_rect = details.get_by_label(delete_label.as_str()).rect();
        harness.inner.hover_at_and_settle(rename_rect.center(), 4);
        harness
            .inner
            .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
        harness
            .inner
            .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);

        harness.inner.hover_at_and_settle(delete_rect.center(), 4);
        harness
            .inner
            .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
        harness
            .inner
            .get_by_label_contains(READ_ONLY_RECORDING_HISTORY_HOVER);
    }
}

#[test]
fn details_displays_complete_metadata_all_channels_and_copies_raw_identity() {
    let rich_meta = detailed_entry().meta;
    let mut minimal = listing::entry_with_identity("explicit/minimal");
    minimal.meta.time_range = None;
    let mut harness = settled_details_harness(
        vec![detailed_entry(), minimal],
        WriteAccess::Owner,
        egui::vec2(1024.0, 900.0),
        1.0,
    );

    open_details_via_route(
        &mut harness,
        "Harbor survey",
        DetailsInvocationRoute::OverflowMenu,
    );

    harness.inner.hover_at(egui::pos2(4.0, 4.0));
    harness.inner.run_steps(2);

    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details.get_by_label("Stored identity");
    details.get_by_label("auto:survey-2026.gtd");
    details.get_by_label("Auto-generated");
    details.get_by_label("Title");
    details.get_by_label("Fieldlogger X1");
    details.get_by_label("hovercraft");
    details.get_by_label("Signal drop under steel bridge");
    details.get_by_label(table::time_range_text(rich_meta.time_range).as_str());
    details.get_by_label(table::duration_text(rich_meta.time_range).as_str());
    details.get_by_label(RecordingDebugTag::TimeRepair.label());
    details.get_by_label(gt_fmt::format_bytes(rich_meta.gtd_size_bytes).as_str());
    details.get_by_label("4 (1 shelved)");
    details.get_by_label("12,345");
    details.get_by_label("6,789");
    details.get_by_label("12");
    details.get_by_label("34");
    details.get_by_label("Primary accelerometer axis");
    details.get_by_label("1 sample");
    details.get_by_label(EM_DASH);
    assert!(details.query_by_label_contains("and 4 more").is_none());

    let mut previous_top = f32::NEG_INFINITY;
    for index in 0..12 {
        let expected_title = if index == 0 {
            "ch_00 (x, y, z)".to_owned()
        } else {
            format!("ch_{index:02}")
        };
        let top = details.get_by_label(expected_title.as_str()).rect().top();
        assert!(
            top > previous_top,
            "channel {expected_title} must stay in deterministic order"
        );
        previous_top = top;
    }
    let open_log_buttons: Vec<_> = details
        .query_all(By::new().role(Role::Button).label(OPEN_LOG_LABEL))
        .collect();
    assert_eq!(open_log_buttons.len(), 2);

    let copy_label = format!("{ICON_COPY} {COPY_IDENTITY_LABEL}");
    details.get_by_label(copy_label.as_str()).click();
    harness.inner.step();
    assert!(
        harness
            .inner
            .output()
            .platform_output
            .commands
            .contains(&OutputCommand::CopyText("auto:survey-2026.gtd".to_owned()))
    );

    open_details_via_route(
        &mut harness,
        "explicit/minimal",
        DetailsInvocationRoute::ContextMenu,
    );
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    assert!(details.query_by_label("Auto-generated").is_none());
    details.get_by_label("No attached logs");
    details.get_by_label("No custom channels");

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(2);
    let rich_for_hover = detailed_entry();
    let mut hover_ui_channels = 0;
    let mut hover_truncated = false;
    let mut hover_harness = TestHarness::builder()
        .size(egui::vec2(600.0, 500.0))
        .ui(|ui| {
            table::data_breakdown_ui(ui, &rich_for_hover);
        });
    hover_harness.run();
    for index in 0..12 {
        let title = if index == 0 {
            "ch_00 (x, y, z)".to_owned()
        } else {
            format!("ch_{index:02}")
        };
        if hover_harness.inner.query_by_label(title.as_str()).is_some() {
            hover_ui_channels += 1;
        }
    }
    if hover_harness.inner.query_by_label("and 4 more").is_some() {
        hover_truncated = true;
    }
    assert_eq!(hover_ui_channels, MAX_HOVER_CHANNELS);
    assert!(hover_truncated);
}

#[rstest]
#[case::cramped_1x(CRAMPED_VIEWPORT, 1.0)]
#[case::narrow_1x(NARROW_VIEWPORT, 1.0)]
#[case::short_1x(SHORT_VIEWPORT, 1.0)]
#[case::scaled_1_5x(egui::vec2(720.0, 520.0), 1.5)]
#[case::scaled_2x(egui::vec2(640.0, 480.0), 2.0)]
fn details_fits_viewport_and_scrolls_to_every_channel_at_narrow_widths_and_high_scale(
    #[case] viewport: egui::Vec2,
    #[case] pixels_per_point: f32,
) {
    let mut entry =
        listing::entry_with_identity(&format!("auto:{}", window_fit::oversized_text('i')));
    entry.title = Some("Crowded metadata recording".to_owned());
    entry.notes = Some(window_fit::oversized_text('n'));
    entry.channels = (0..20_u64)
        .map(|index| ChannelSummary {
            name: format!("ch_{index:02}"),
            unit: Some("deg/s".to_owned()),
            description: Some(format!(
                "Sensor stream {index:02} with extended description text"
            )),
            components: vec!["x".to_owned(), "y".to_owned()],
            sample_count: 100 + index,
        })
        .collect();

    let target_ref = entry.db_ref.clone();
    let mut harness =
        settled_details_harness(vec![entry], WriteAccess::Owner, viewport, pixels_per_point);
    harness
        .state_mut()
        .window
        .details_dialog
        .open(target_ref, "Crowded metadata recording".to_owned());
    harness.inner.run_steps(4);

    let audited = AuditedWindow::identified(
        RECORDING_DETAILS_WINDOW_TITLE,
        RecordingDetailsDialog::window_id(),
    );
    harness.inner.assert_window_fits_the_viewport(audited);
    harness
        .inner
        .assert_control_is_reachable(audited, ControlLabel(CLOSE_DETAILS_LABEL));
    harness
        .inner
        .assert_control_is_reachable(audited, ControlLabel("ch_19 (x, y)"));
}

#[test]
fn details_stays_open_when_filtered_updates_on_refresh_retargets_on_rename_and_shows_unavailable_on_removal()
 {
    let make_alpha = |identity: &str| {
        let mut entry = detailed_entry();
        entry.db_ref = DatabaseRef {
            identity: identity.to_owned(),
            group_name: "rec_alpha".to_owned(),
        };
        entry
    };
    let make_beta = || {
        let mut entry = listing::entry_with_identity("auto:beta.gtd");
        entry.db_ref.group_name = "rec_beta".to_owned();
        entry.title = Some("Beta control".to_owned());
        entry
    };

    let mut harness = settled_details_harness(
        vec![make_alpha("auto:alpha.gtd"), make_beta()],
        WriteAccess::Owner,
        egui::vec2(1024.0, 760.0),
        1.0,
    );
    open_details_via_route(
        &mut harness,
        "Harbor survey",
        DetailsInvocationRoute::OverflowMenu,
    );

    harness.state_mut().window.filters.set_search("beta");
    harness.inner.run_steps(3);
    let history = harness.inner.get_by_role_and_label(Role::Window, "History");
    assert!(history.query_by_label("Harbor survey").is_none());
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details.get_by_label("auto:alpha.gtd");
    details.get_by_label("Signal drop under steel bridge");

    let make_refreshed_alpha = |identity: &str| {
        let mut entry = make_alpha(identity);
        entry.notes = Some("Updated post-calibration note".to_owned());
        entry.meta.nav_point_count = 55_555;
        entry.channels.push(ChannelSummary {
            name: "zz_new_sensor".to_owned(),
            unit: Some("Pa".to_owned()),
            description: None,
            components: Vec::new(),
            sample_count: 42,
        });
        entry
    };
    harness
        .state_mut()
        .set_entries(vec![make_refreshed_alpha("auto:alpha.gtd"), make_beta()]);
    harness.inner.run_steps(3);
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details.get_by_label("Updated post-calibration note");
    details.get_by_label("55,555");
    details.get_by_label("zz_new_sensor");

    let targets = IdentityRenameTargets::new(
        IdentityRename {
            source: "auto:alpha.gtd",
            destination: "survey/renamed",
        },
        None,
    );
    harness.state_mut().window.apply_identity_rename(targets);
    harness
        .state_mut()
        .set_entries(vec![make_refreshed_alpha("survey/renamed"), make_beta()]);
    harness.inner.run_steps(3);
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details.get_by_label("survey/renamed");
    assert!(details.query_by_label("auto:alpha.gtd").is_none());

    harness.state_mut().set_entries(vec![make_beta()]);
    harness.inner.run_steps(3);
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details.get_by_label(RECORDING_UNAVAILABLE_NOTICE);
    assert!(details.query_by_label("Beta control").is_none());
    assert!(
        details
            .get_by_role_and_label(Role::Button, OPEN_RECORDING_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    assert!(
        details
            .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
            .accesskit_node()
            .is_disabled()
    );
    assert!(
        details
            .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str())
            .accesskit_node()
            .is_disabled()
    );

    harness.state_mut().window.open = false;
    harness.inner.run_steps(2);
    assert!(!harness.state().window.details_dialog.is_open());
    assert!(!harness.state().window.has_open_dialog());
}

#[test]
fn details_shared_actions_route_open_states_attached_logs_rename_and_delete() {
    let mut state = super::history_harness_with_recording("auto:alpha.gtd", &["device.log"]);
    state.load_recordings_before_first_frame();
    let db_ref = state.entries().expect("entries")[0].db_ref.clone();
    let entry_meta = state.entries().expect("entries")[0].meta;
    let mut harness = TestHarness::builder()
        .size(egui::vec2(1024.0, 720.0))
        .ui_state(super::pump_history, state);
    for _ in 0..4 {
        harness.run();
    }

    open_details_via_route(
        &mut harness,
        "alpha.gtd",
        DetailsInvocationRoute::OverflowMenu,
    );

    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details
        .get_by_role_and_label(Role::Button, OPEN_LOG_LABEL)
        .click();
    assert!(
        harness.inner.step_until(|h| h.state().opened_log.is_some()),
        "clicking Open log in Details must load the attached log"
    );
    assert!(
        harness
            .state()
            .opened_log
            .as_ref()
            .expect("opened log")
            .text
            .contains("device.log")
    );

    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details
        .get_by_role_and_label(Role::Button, OPEN_RECORDING_LABEL)
        .click();
    harness.inner.run_steps(2);
    assert_eq!(harness.state().opened_recordings, vec![db_ref.clone()]);
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details.get_by_label(OPENING_RECORDING_LABEL);

    harness
        .state_mut()
        .row_opens
        .set_state_for_test(db_ref.clone(), RowOpenTestState::AwaitingChoice);
    harness.inner.run_steps(2);
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    let waiting_button = details.get_by_label(AWAITING_CHOICE_LABEL);
    assert!(waiting_button.accesskit_node().is_disabled());
    let waiting_rect = waiting_button.rect();
    let waiting_texts: Vec<String> = harness
        .inner
        .output()
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            Shape::Text(text_shape) if waiting_rect.contains(text_shape.pos) => {
                Some(text_shape.galley.job.text.clone())
            }
            _ => None,
        })
        .collect();
    assert!(
        waiting_texts
            .iter()
            .any(|text| text.contains(AWAITING_CHOICE_BUTTON_LABEL)),
        "Details AwaitingChoice button should display {AWAITING_CHOICE_BUTTON_LABEL:?}, got {waiting_texts:?}",
    );
    assert!(
        waiting_texts
            .iter()
            .all(|text| !text.contains(OPEN_RECORDING_LABEL)),
        "Details AwaitingChoice button must not display {OPEN_RECORDING_LABEL:?}, got {waiting_texts:?}",
    );

    harness.state_mut().row_opens.set_state_for_test(
        db_ref.clone(),
        RowOpenTestState::Failed("corrupt chunk".to_owned()),
    );
    harness.inner.run_steps(2);
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details.get_by_label_contains("corrupt chunk");
    let retry_label = format!("{ICON_RETRY} {RETRY_LABEL}");
    let retry_center = details.get_by_label(retry_label.as_str()).rect().center();
    harness.inner.hover_at_and_settle(retry_center, 4);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness
        .inner
        .get_by_label(table::retry_open_hover("corrupt chunk").as_str());
    harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE)
        .get_by_label(retry_label.as_str())
        .click();
    harness.inner.run_steps(2);
    assert_eq!(harness.state().opened_recordings.len(), 2);

    harness.state_mut().row_opens = HistoryRowOpens::default();
    harness.state_mut().loaded_metas.push(entry_meta);
    harness.inner.run_steps(2);
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    let loaded_button = details.get_by_label(LOADED_LABEL);
    assert!(loaded_button.accesskit_node().is_disabled());
    let loaded_rect = loaded_button.rect();
    harness.inner.hover_at_and_settle(loaded_rect.center(), 4);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.inner.get_by_label(ALREADY_LOADED_HOVER);

    harness.state_mut().window.filters.set_search("no-match");
    harness.inner.run_steps(2);
    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details
        .get_by_label(format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}").as_str())
        .click();
    harness.inner.run_steps(3);
    let rename = harness
        .inner
        .get_by_role_and_label(Role::Window, RENAME_IDENTITY_WINDOW_TITLE);
    rename.get_by_label("1 recording in history (1 hidden by filters)");
    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(3);
    assert!(
        harness
            .inner
            .query_by_role_and_label(Role::Window, RENAME_IDENTITY_WINDOW_TITLE)
            .is_none()
    );
    assert!(harness.state().window.details_dialog.is_open());

    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    details
        .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str())
        .click();
    harness.inner.run_steps(3);
    harness
        .inner
        .get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE);
    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(3);
    assert!(
        harness
            .inner
            .query_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE)
            .is_none()
    );
    assert!(harness.state().window.details_dialog.is_open());
}

#[rstest]
#[case::originating_row_visible(false)]
#[case::originating_row_hidden_by_filter(true)]
fn escape_dismisses_details_before_history_and_returns_focus_to_listing(
    #[case] hide_originating_row: bool,
) {
    let mut alpha = listing::entry_with_identity("auto:alpha.gtd");
    alpha.meta.time_range =
        NavPointTimeRange::covering(&[1_700_020_000_000_000, 1_700_020_600_000_000]);
    let mut beta = listing::entry_with_identity("auto:beta.gtd");
    beta.meta.time_range =
        NavPointTimeRange::covering(&[1_700_010_000_000_000, 1_700_010_600_000_000]);
    let alpha_ref = alpha.db_ref.clone();
    let beta_ref = beta.db_ref.clone();

    let mut harness = settled_details_harness(
        vec![alpha, beta],
        WriteAccess::Owner,
        egui::vec2(1024.0, 640.0),
        1.0,
    );

    open_details_via_route(
        &mut harness,
        "alpha.gtd",
        DetailsInvocationRoute::KeyboardShortcut,
    );
    assert!(harness.state().window.details_dialog.is_open());
    assert!(harness.state().window.has_open_dialog());

    if hide_originating_row {
        harness.state_mut().window.filters.set_search("beta");
        harness.inner.run_steps(3);
    }

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(3);
    assert!(!harness.state().window.details_dialog.is_open());
    assert!(harness.state().window.open);
    assert!(!harness.state().window.has_open_dialog());
    assert_eq!(
        harness.inner.ctx.memory(|memory| memory.focused()),
        Some(egui::Id::unique(HISTORY_TABLE_FOCUS_ID))
    );
    assert_eq!(
        harness.state().window.selected_recording(),
        Some(&alpha_ref)
    );

    if !hide_originating_row {
        harness.inner.key_press(Key::ArrowDown);
        harness.inner.run_steps(2);
        assert_eq!(harness.state().window.selected_recording(), Some(&beta_ref));
    }

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(2);
    assert!(!harness.state().window.open);
}

#[test]
fn retargeting_open_details_from_row_menu_raises_details_in_front_of_history() {
    let mut alpha = listing::entry_with_identity("auto:alpha.gtd");
    alpha.meta.time_range =
        NavPointTimeRange::covering(&[1_700_020_000_000_000, 1_700_020_600_000_000]);
    let mut beta = listing::entry_with_identity("auto:beta.gtd");
    beta.meta.time_range =
        NavPointTimeRange::covering(&[1_700_010_000_000_000, 1_700_010_600_000_000]);
    let beta_ref = beta.db_ref.clone();

    let mut harness = settled_details_harness(
        vec![alpha, beta],
        WriteAccess::Owner,
        egui::vec2(1024.0, 640.0),
        1.0,
    );

    open_details_via_route(
        &mut harness,
        "alpha.gtd",
        DetailsInvocationRoute::OverflowMenu,
    );
    assert_eq!(
        ToolWindow::is_frontmost_after_layout(
            &harness.inner.ctx,
            RecordingDetailsDialog::window_id()
        ),
        Some(true)
    );

    let history_window = harness.inner.get_by_role_and_label(Role::Window, "History");
    let beta_center = history_window.get_by_label("beta.gtd").rect().center();
    harness.inner.click_at(beta_center);
    harness.inner.run_steps(3);
    assert_eq!(
        ToolWindow::is_frontmost_after_layout(
            &harness.inner.ctx,
            RecordingDetailsDialog::window_id()
        ),
        Some(false)
    );

    harness.inner.secondary_click_at(beta_center);
    harness.inner.run_steps(2);
    let details_menu_center = harness
        .inner
        .get_by_label(format!("{ICON_INFO} {DETAILS_LABEL}").as_str())
        .rect()
        .center();
    harness.inner.click_at(details_menu_center);
    harness.inner.run_steps(4);

    assert_eq!(
        harness.state().window.details_dialog.target(),
        Some(&beta_ref)
    );
    assert_eq!(
        ToolWindow::is_frontmost_after_layout(
            &harness.inner.ctx,
            RecordingDetailsDialog::window_id()
        ),
        Some(true)
    );
}

#[test]
fn details_disables_recording_and_log_actions_while_a_child_modal_is_open() {
    let entry = detailed_entry();
    let mut harness = settled_details_harness(
        vec![entry],
        WriteAccess::Owner,
        egui::vec2(1024.0, 760.0),
        1.0,
    );
    open_details_via_route(
        &mut harness,
        "Harbor survey",
        DetailsInvocationRoute::OverflowMenu,
    );

    let delete_label = format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}");
    let rename_label = format!("{ICON_PENCIL_SIMPLE} {RENAME_IDENTITY_LABEL}");
    harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE)
        .get_by_label(delete_label.as_str())
        .click();
    harness.inner.run_steps(3);
    harness
        .inner
        .get_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE);

    let (open_center, open_log_center) = {
        let details = harness
            .inner
            .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
        let open_btn = details.get_by_role_and_label(Role::Button, OPEN_RECORDING_LABEL);
        assert!(open_btn.accesskit_node().is_disabled());
        assert!(
            details
                .get_by_label(rename_label.as_str())
                .accesskit_node()
                .is_disabled()
        );
        assert!(
            details
                .get_by_label(delete_label.as_str())
                .accesskit_node()
                .is_disabled()
        );
        let open_logs: Vec<_> = details
            .query_all(By::new().role(Role::Button).label(OPEN_LOG_LABEL))
            .collect();
        assert_eq!(open_logs.len(), 2);
        assert!(
            open_logs
                .iter()
                .all(|button| button.accesskit_node().is_disabled())
        );
        (open_btn.rect().center(), open_logs[0].rect().center())
    };

    harness.inner.hover_at_and_settle(open_center, 3);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.inner.get_by_label(CHILD_MODAL_OPEN_HOVER);

    harness.inner.hover_at_and_settle(open_log_center, 3);
    harness
        .inner
        .run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    harness.inner.get_by_label(CHILD_MODAL_OPEN_HOVER);

    harness.inner.key_press(Key::Escape);
    harness.inner.run_steps(3);
    assert!(
        harness
            .inner
            .query_by_role_and_label(Role::Window, DELETE_RECORDING_WINDOW_TITLE)
            .is_none()
    );

    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    assert!(
        !details
            .get_by_role_and_label(Role::Button, OPEN_RECORDING_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    assert!(
        !details
            .get_by_label(rename_label.as_str())
            .accesskit_node()
            .is_disabled()
    );
    assert!(
        !details
            .get_by_label(delete_label.as_str())
            .accesskit_node()
            .is_disabled()
    );
    assert!(
        details
            .query_all(By::new().role(Role::Button).label(OPEN_LOG_LABEL))
            .all(|button| !button.accesskit_node().is_disabled())
    );
}

#[rstest]
#[case::wide(egui::vec2(1024.0, 720.0))]
#[case::cramped(CRAMPED_VIEWPORT)]
fn details_visually_separates_delete_from_close(#[case] viewport: egui::Vec2) {
    let mut harness =
        settled_details_harness(vec![detailed_entry()], WriteAccess::Owner, viewport, 1.0);
    let target = harness.state().entries().expect("entries")[0]
        .db_ref
        .clone();
    harness
        .state_mut()
        .window
        .details_dialog
        .open(target, "Harbor survey".to_owned());
    harness.inner.run_steps(4);

    let details = harness
        .inner
        .get_by_role_and_label(Role::Window, RECORDING_DETAILS_WINDOW_TITLE);
    let delete_rect = details
        .get_by_label(format!("{ICON_TRASH} {DELETE_RECORDING_LABEL}").as_str())
        .rect();
    let close_rect = details
        .get_by_role_and_label(Role::Button, CLOSE_DETAILS_LABEL)
        .rect();
    let separated_horizontally =
        close_rect.left() - delete_rect.right() >= DETAILS_CLOSE_MIN_GAP_PX;
    let wrapped_to_separate_row = close_rect.top() >= delete_rect.bottom();
    assert!(
        separated_horizontally || wrapped_to_separate_row,
        "Delete ({delete_rect:?}) and Close ({close_rect:?}) must not sit flush side by side"
    );
}
