use egui::accesskit::Role;
use egui::{Event, Key, Modal, Modifiers, Popup};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use egui_kittest::{Harness, Node};
use egui_phosphor::regular::{
    INFO as ICON_INFO, PENCIL_SIMPLE as ICON_PENCIL_SIMPLE, TRASH as ICON_TRASH,
};
use gt_side_panel::NodeKey;
use gt_store::{
    DatabaseRef, HistoryAccess, ReadOnlyHistoryDatabase as _, ReadOnlyRecordings, TrackRange,
    TrackState,
};
use gt_test_utils::{By, HarnessInteraction as _};
use gt_types::FileIdx;
use rstest::rstest;
use tempfile::TempDir;

use crate::app::history;
use crate::app::log_viewer::association_dialog::LogAssociationDialog;
use crate::app::test_util::recordings;
use crate::app::workspace_delete::{
    DeleteShortcutOwner, FrameShortcutContext, TrackDataKeyboardScope, TrackDataSurface,
};
use crate::app::{App, SharedAppState, ui_tests};

fn one_live_and_one_shelved_track() -> [TrackRange; 2] {
    let [live, mut shelved] = ui_tests::two_live_track_ranges();
    shelved.state = TrackState::Shelved;
    [live, shelved]
}

fn harness_with_loaded_history_recording() -> (Harness<'static, App>, TempDir, DatabaseRef) {
    let (mut harness, dir, db_ref) =
        recordings::app_with_stored_tracks(&one_live_and_one_shelved_track());
    harness.set_size(egui::vec2(1280.0, 800.0));
    harness.state().history.open(db_ref.clone());
    assert!(
        harness.step_until(|harness| harness.state().shared.borrow().loaded_files.len() == 1),
        "stored recording did not open"
    );
    harness.run_steps(3);
    (harness, dir, db_ref)
}

fn loaded_file_display_name(harness: &Harness<'_, App>, file: FileIdx) -> String {
    let mut shared = harness.state().shared.borrow_mut();
    let SharedAppState {
        loaded_files,
        recording_name_template,
        recording_names,
        ..
    } = &mut *shared;
    recording_names
        .names(loaded_files, recording_name_template)
        .get(file)
        .expect("display name for loaded file")
        .to_owned()
}

fn track_data_file_row<'h>(harness: &'h Harness<'_, App>, file: FileIdx) -> Node<'h> {
    let name = loaded_file_display_name(harness, file);
    let expanded_label = format!("{} {name}", gt_ui_theme::expand_arrow(true));
    let collapsed_label = format!("{} {name}", gt_ui_theme::expand_arrow(false));
    harness.get(By::new().predicate(move |node| {
        matches!(
            node.label().as_deref(),
            Some(label) if label == expanded_label || label == collapsed_label
        )
    }))
}

fn select_file_row_in_track_data(harness: &mut Harness<'_, App>, file: FileIdx) {
    track_data_file_row(harness, file).click();
    harness.run_steps(3);
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .tree
            .selection
            .contains(&NodeKey::File(file)),
        "clicking the file row must select it"
    );
}

fn open_history_and_wait_for_listing(harness: &mut Harness<'_, App>) {
    harness.state_mut().set_history_window_open(true);
    assert!(
        harness.step_until(|harness| harness
            .query_by_label(history::STORAGE_SETTINGS_LABEL)
            .is_some()),
        "History listing did not render"
    );
    harness.run_steps(2);
}

fn open_history_storage_menu(harness: &mut Harness<'_, App>) {
    harness
        .get_by_label(history::STORAGE_SETTINGS_LABEL)
        .click();
    harness.run_steps(2);
}

fn open_rename_dialog_for_dev(harness: &mut Harness<'_, App>) {
    let history_window = harness.get_by_role_and_label(Role::Window, "History");
    history_window.get_by_label("dev").click_secondary();
    harness.run_steps(2);
    harness
        .get_by_label(format!("{ICON_PENCIL_SIMPLE} {}", history::RENAME_IDENTITY_LABEL).as_str())
        .click();
    harness.run_steps(3);
    assert!(harness.state().history_window.has_open_dialog());
}

fn open_recording_delete_confirmation(harness: &mut Harness<'_, App>) {
    let history_window = harness.get_by_role_and_label(Role::Window, "History");
    history_window
        .get_by_label(history::RECORDING_ACTIONS_LABEL)
        .click_accesskit();
    harness.run_steps(2);
    harness
        .get_by_label(format!("{ICON_TRASH} {}", history::DELETE_RECORDING_LABEL).as_str())
        .click_accesskit();
    harness.run_steps(3);
}

fn load_log_and_focus_log_viewer(harness: &mut Harness<'_, App>) {
    ui_tests::drop_log_and_wait_for_load(
        harness,
        "2026-01-01 00:00:01 service: sample entry\n",
        "sample.log",
    );
    harness.run_steps(2);
    if harness.state().association_dialog.is_some() {
        harness.key_press(Key::Escape);
        harness.run_steps(2);
    }
    assert!(harness.state().association_dialog.is_none());
    assert!(harness.state().log_viewer.open);
    let selected = harness
        .state()
        .log_viewer
        .selected_log()
        .expect("loaded log");
    {
        let app = harness.state_mut();
        app.log_viewer.return_table_focus(selected, &app.logs);
    }
    harness.run_steps(3);
}

fn press_delete_and_step(harness: &mut Harness<'_, App>, modifiers: Modifiers) -> bool {
    harness.input_mut().events.push(Event::Key {
        key: Key::Delete,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    });
    harness.step();
    harness.ctx.input(|input| input.key_pressed(Key::Delete))
}

#[rstest]
#[case::docked(false)]
#[case::detached(true)]
fn track_data_delete_requires_ownership_and_unloads_when_active(#[case] detached: bool) {
    let (mut harness, _dir, db_ref) = harness_with_loaded_history_recording();
    if detached {
        harness.state_mut().shared.borrow_mut().tree.detached = true;
        harness.run_steps(4);
    }

    let file = FileIdx::new(0);
    harness
        .state_mut()
        .shared
        .borrow_mut()
        .tree
        .selection
        .insert(NodeKey::File(file));
    harness.run_steps(2);

    let still_unconsumed = press_delete_and_step(&mut harness, Modifiers::NONE);
    assert!(still_unconsumed);
    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 1);

    select_file_row_in_track_data(&mut harness, file);

    let modified_unconsumed = press_delete_and_step(&mut harness, Modifiers::SHIFT);
    assert!(modified_unconsumed);
    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 1);

    let after_active_delete = press_delete_and_step(&mut harness, Modifiers::NONE);
    assert!(!after_active_delete);
    assert!(harness.state().shared.borrow().loaded_files.is_empty());

    let db_path = harness
        .state()
        .history
        .path()
        .expect("history path")
        .to_path_buf();
    let stored = {
        let _access = HistoryAccess::lock();
        ReadOnlyRecordings::open_existing_read_only(&db_path)
            .expect("open history")
            .list_recordings()
            .expect("list recordings")
    };
    assert!(stored.iter().any(|entry| entry.db_ref == db_ref));

    let empty_selection_unconsumed = press_delete_and_step(&mut harness, Modifiers::NONE);
    assert!(empty_selection_unconsumed);
}

#[derive(Clone, Copy)]
enum TextFieldOwner {
    HistoryFilter,
    HistoryFilterPopoverMinPoints,
    HistoryRenameDialog,
    TrackDataMinDistance,
}

#[rstest]
#[case::history_filter(TextFieldOwner::HistoryFilter)]
#[case::history_filter_popover_min_points(TextFieldOwner::HistoryFilterPopoverMinPoints)]
#[case::history_rename_dialog(TextFieldOwner::HistoryRenameDialog)]
#[case::track_data_min_distance(TextFieldOwner::TrackDataMinDistance)]
fn delete_in_text_fields_forward_deletes_without_unloading_track_data(
    #[case] owner: TextFieldOwner,
) {
    let (mut harness, _dir, _db_ref) = harness_with_loaded_history_recording();
    let file = FileIdx::new(0);
    select_file_row_in_track_data(&mut harness, file);

    let expected_after_delete = match owner {
        TextFieldOwner::HistoryFilter => {
            open_history_and_wait_for_listing(&mut harness);
            harness
                .get_by_label(history::SEARCH_RECORDINGS_LABEL)
                .click();
            harness.run_steps(2);
            harness
                .input_mut()
                .events
                .push(Event::Text("alpha".to_owned()));
            harness.step();
            harness.key_press(Key::Home);
            harness.step();
            "lpha"
        }
        TextFieldOwner::HistoryFilterPopoverMinPoints => {
            open_history_and_wait_for_listing(&mut harness);
            harness.get_by_label(history::FILTERS_LABEL).click();
            harness.run_steps(2);
            harness.get_by_label(history::MIN_POINTS_LABEL).click();
            harness.run_steps(2);
            harness
                .input_mut()
                .events
                .push(Event::Text("12".to_owned()));
            harness.step();
            harness.key_press(Key::Home);
            harness.step();
            "2"
        }
        TextFieldOwner::HistoryRenameDialog => {
            open_history_and_wait_for_listing(&mut harness);
            open_rename_dialog_for_dev(&mut harness);
            harness.key_press(Key::Home);
            harness.step();
            "ev"
        }
        TextFieldOwner::TrackDataMinDistance => {
            harness
                .get(By::new().role(Role::TextInput).label_contains("Min dist"))
                .click();
            harness.run_steps(2);
            harness
                .input_mut()
                .events
                .push(Event::Text("12".to_owned()));
            harness.step();
            harness.key_press(Key::Home);
            harness.step();
            "2"
        }
    };

    harness.key_press(Key::Delete);
    harness.run_steps(2);

    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 1);
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .tree
            .selection
            .contains(&NodeKey::File(file))
    );
    match owner {
        TextFieldOwner::HistoryFilter => {
            assert_eq!(
                harness
                    .get_by_label(history::SEARCH_RECORDINGS_LABEL)
                    .accesskit_node()
                    .value(),
                Some(expected_after_delete.to_owned())
            );
        }
        TextFieldOwner::HistoryFilterPopoverMinPoints => {
            assert_eq!(
                harness
                    .get_by_label(history::MIN_POINTS_LABEL)
                    .accesskit_node()
                    .value(),
                Some(expected_after_delete.to_owned())
            );
        }
        TextFieldOwner::HistoryRenameDialog => {
            let dialog =
                harness.get_by_role_and_label(Role::Window, history::RENAME_IDENTITY_WINDOW_TITLE);
            assert_eq!(
                dialog
                    .get_by_label(history::NEW_IDENTITY_FIELD_LABEL)
                    .accesskit_node()
                    .value(),
                Some(expected_after_delete.to_owned()),
                "rename dialog input must forward-delete to {expected_after_delete:?}"
            );
        }
        TextFieldOwner::TrackDataMinDistance => {
            assert_eq!(
                harness.state().shared.borrow().filter_state.distance_input,
                expected_after_delete
            );
        }
    }
}

#[derive(Clone, Copy)]
enum HistoryBlockingSurface {
    ClickedRow,
    ContextMenu,
    DeleteShelvedDialog,
    DetailsDialog,
    FilterPopover,
    FocusedButton,
    PruneDialog,
    StoragePopover,
}

#[rstest]
#[case::focused_button_docked(HistoryBlockingSurface::FocusedButton, false)]
#[case::focused_button_detached(HistoryBlockingSurface::FocusedButton, true)]
#[case::clicked_row_docked(HistoryBlockingSurface::ClickedRow, false)]
#[case::context_menu_docked(HistoryBlockingSurface::ContextMenu, false)]
#[case::details_dialog_docked(HistoryBlockingSurface::DetailsDialog, false)]
#[case::details_dialog_detached(HistoryBlockingSurface::DetailsDialog, true)]
#[case::filter_popover_docked(HistoryBlockingSurface::FilterPopover, false)]
#[case::storage_popover_docked(HistoryBlockingSurface::StoragePopover, false)]
#[case::prune_dialog_docked(HistoryBlockingSurface::PruneDialog, false)]
#[case::delete_shelved_dialog_docked(HistoryBlockingSurface::DeleteShelvedDialog, false)]
fn history_surfaces_block_workspace_delete_and_route_clicked_row_delete_to_history(
    #[case] surface: HistoryBlockingSurface,
    #[case] detached: bool,
) {
    let (mut harness, _dir, _db_ref) = harness_with_loaded_history_recording();
    if detached {
        harness.state_mut().shared.borrow_mut().tree.detached = true;
        harness.run_steps(4);
    }

    let file = FileIdx::new(0);
    select_file_row_in_track_data(&mut harness, file);
    open_history_and_wait_for_listing(&mut harness);

    match surface {
        HistoryBlockingSurface::FocusedButton => {
            harness.get_by_label(history::FILTERS_LABEL).focus();
            harness.run_steps(2);
        }
        HistoryBlockingSurface::ClickedRow => {
            let history_window = harness.get_by_role_and_label(Role::Window, "History");
            history_window.get_by_label("dev").click();
            harness.run_steps(2);
        }
        HistoryBlockingSurface::ContextMenu => {
            let history_window = harness.get_by_role_and_label(Role::Window, "History");
            history_window.get_by_label("dev").click_secondary();
            harness.run_steps(2);
            assert!(Popup::is_any_open(&harness.ctx));
        }
        HistoryBlockingSurface::FilterPopover => {
            harness.get_by_label(history::FILTERS_LABEL).click();
            harness.run_steps(2);
            assert!(Popup::is_any_open(&harness.ctx));
        }
        HistoryBlockingSurface::StoragePopover => {
            open_history_storage_menu(&mut harness);
            assert!(Popup::is_any_open(&harness.ctx));
        }
        HistoryBlockingSurface::PruneDialog => {
            open_history_storage_menu(&mut harness);
            harness.get_by_label(history::PRUNE_LABEL).click();
            harness.run_steps(3);
            assert!(harness.query_by_label("Preview").is_some());
        }
        HistoryBlockingSurface::DeleteShelvedDialog => {
            open_history_storage_menu(&mut harness);
            harness.get_by_label("Delete shelved tracks (1)…").click();
            harness.run_steps(3);
            assert!(harness.query_by_label("Delete shelved tracks").is_some());
        }
        HistoryBlockingSurface::DetailsDialog => {
            let history_window = harness.get_by_role_and_label(Role::Window, "History");
            history_window.get_by_label("dev").click_secondary();
            harness.run_steps(2);
            harness
                .get_by_label(format!("{ICON_INFO} {}", history::DETAILS_LABEL).as_str())
                .click_accesskit();
            harness.run_steps(3);
            assert!(harness.state().history_window.has_open_dialog());
            harness.get_by_role_and_label(Role::Window, history::RECORDING_DETAILS_WINDOW_TITLE);
        }
    }

    let still_unconsumed = press_delete_and_step(&mut harness, Modifiers::NONE);
    if matches!(surface, HistoryBlockingSurface::ClickedRow) {
        assert!(!still_unconsumed);
        assert!(harness.state().history_window.has_open_dialog());
        harness.run_steps(2);
        harness.get_by_role_and_label(Role::Window, history::DELETE_RECORDING_WINDOW_TITLE);
    } else {
        assert!(still_unconsumed);
    }
    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 1);
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .tree
            .selection
            .contains(&NodeKey::File(file))
    );

    if matches!(
        surface,
        HistoryBlockingSurface::FocusedButton | HistoryBlockingSurface::ClickedRow
    ) {
        if matches!(surface, HistoryBlockingSurface::ClickedRow) {
            harness.key_press(Key::Escape);
            harness.run_steps(2);
            assert!(!harness.state().history_window.has_open_dialog());
        }
        select_file_row_in_track_data(&mut harness, file);
        let after_refocus_delete = press_delete_and_step(&mut harness, Modifiers::NONE);
        assert!(!after_refocus_delete);
        assert!(harness.state().shared.borrow().loaded_files.is_empty());
    }
}

#[derive(Clone, Copy)]
enum ForegroundSurface {
    AboutDialog,
    AssociationDialog,
    LogViewer,
    QueryWindow,
    ReferenceWindow,
    SettingsWindow,
    TrackDataContextMenu,
}

#[rstest]
#[case::log_viewer(ForegroundSurface::LogViewer)]
#[case::query_window(ForegroundSurface::QueryWindow)]
#[case::reference_window(ForegroundSurface::ReferenceWindow)]
#[case::settings_window(ForegroundSurface::SettingsWindow)]
#[case::about_dialog(ForegroundSurface::AboutDialog)]
#[case::association_dialog(ForegroundSurface::AssociationDialog)]
#[case::track_data_context_menu(ForegroundSurface::TrackDataContextMenu)]
fn foreground_tools_dialogs_and_popups_block_workspace_delete(#[case] surface: ForegroundSurface) {
    let (mut harness, _dir, _db_ref) = harness_with_loaded_history_recording();
    let file = FileIdx::new(0);
    select_file_row_in_track_data(&mut harness, file);

    match surface {
        ForegroundSurface::LogViewer => {
            load_log_and_focus_log_viewer(&mut harness);
        }
        ForegroundSurface::QueryWindow => {
            harness.state_mut().query_window.open = true;
            harness.run_steps(3);
        }
        ForegroundSurface::ReferenceWindow => {
            harness
                .state_mut()
                .reference_window
                .open(gt_ionex::reference::IONOSPHERIC_TEC);
            harness.run_steps(3);
        }
        ForegroundSurface::SettingsWindow => {
            harness.state_mut().settings_open = true;
            harness.run_steps(3);
        }
        ForegroundSurface::AboutDialog => {
            harness.state_mut().about_open = true;
            harness.run_steps(3);
        }
        ForegroundSurface::AssociationDialog => {
            ui_tests::drop_log_and_wait_for_load(
                &mut harness,
                "2026-01-01 00:00:01 service: sample entry\n",
                "sample.log",
            );
            let log_id = harness.state().logs.first_id().expect("loaded log");
            harness.state_mut().association_dialog = Some(
                LogAssociationDialog::for_initial_selection(log_id, None, Vec::new()),
            );
            harness.run_steps(3);
        }
        ForegroundSurface::TrackDataContextMenu => {
            track_data_file_row(&harness, file).click_secondary();
            harness.run_steps(2);
            assert!(Popup::is_any_open(&harness.ctx));
        }
    }

    let still_unconsumed = press_delete_and_step(&mut harness, Modifiers::NONE);
    assert!(still_unconsumed);
    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 1);
    assert!(
        harness
            .state()
            .shared
            .borrow()
            .tree
            .selection
            .contains(&NodeKey::File(file))
    );
}

#[derive(Default)]
struct ModalScopeState {
    modal_open: bool,
    scope: TrackDataKeyboardScope,
    owner: Option<DeleteShortcutOwner>,
}

#[test]
fn modal_layer_blocks_workspace_delete() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(640.0, 480.0))
        .build_ui_state(
            |ui, state: &mut ModalScopeState| {
                let shown = egui::Panel::left("track_data_panel")
                    .min_size(200.0)
                    .show(ui, |ui| ui.button("Row"));
                if state.modal_open {
                    Modal::new(egui::Id::unique("blocking_modal")).show(ui.ctx(), |ui| {
                        ui.label("Blocking modal");
                    });
                }
                state.owner = Some(state.scope.resolve_delete_owner(
                    ui.ctx(),
                    FrameShortcutContext {
                        surface: TrackDataSurface::Docked {
                            layer: shown.response.layer_id,
                            rect: shown.response.rect,
                        },
                        foreground_dialog_open: false,
                        popup_was_open: false,
                    },
                ));
            },
            ModalScopeState::default(),
        );
    harness.step();
    harness.get_by_label("Row").click();
    harness.run_steps(2);
    assert!(matches!(
        harness.state().owner,
        Some(DeleteShortcutOwner::TrackData(_))
    ));

    harness.state_mut().modal_open = true;
    harness.run_steps(2);
    assert_eq!(harness.state().owner, Some(DeleteShortcutOwner::Modal));
}

#[test]
fn pending_unload_prevents_a_second_delete_unload_on_the_same_frame() {
    let (mut harness, _dir, _db_ref) = harness_with_loaded_history_recording();
    {
        let outcome = recordings::recording_outcome("second.gtd");
        let mut shared = harness.state().shared.borrow_mut();
        shared.loaded_files.push(outcome.file, outcome.history);
        shared.sync_tree_from_loaded_files();
    }
    harness.run_steps(3);
    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 2);

    select_file_row_in_track_data(&mut harness, FileIdx::new(1));
    harness.state_mut().shared.borrow_mut().tree.pending_unload =
        Some(vec![NodeKey::File(FileIdx::new(0))]);

    let still_unconsumed = press_delete_and_step(&mut harness, Modifiers::NONE);
    assert!(still_unconsumed);
    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 1);
}

#[derive(Clone, Copy)]
enum HistoryLocalEscapeLayer {
    ContextMenu,
    DeleteRecordingDialog,
    DeleteShelvedDialog,
    FilterField,
    FilterPopover,
    PruneDialog,
    RenameIdentityDialog,
    StoragePopover,
}

#[rstest]
#[case::filter_field(HistoryLocalEscapeLayer::FilterField)]
#[case::filter_popover(HistoryLocalEscapeLayer::FilterPopover)]
#[case::storage_popover(HistoryLocalEscapeLayer::StoragePopover)]
#[case::rename_identity_dialog(HistoryLocalEscapeLayer::RenameIdentityDialog)]
#[case::context_menu(HistoryLocalEscapeLayer::ContextMenu)]
#[case::prune_dialog(HistoryLocalEscapeLayer::PruneDialog)]
#[case::delete_recording_dialog(HistoryLocalEscapeLayer::DeleteRecordingDialog)]
#[case::delete_shelved_dialog(HistoryLocalEscapeLayer::DeleteShelvedDialog)]
fn history_local_escape_dismisses_only_the_active_layer(#[case] layer: HistoryLocalEscapeLayer) {
    let (mut harness, _dir, _db_ref) = harness_with_loaded_history_recording();
    harness.state_mut().shared.borrow_mut().tree.detached = true;
    harness.run_steps(4);
    select_file_row_in_track_data(&mut harness, FileIdx::new(0));
    open_history_and_wait_for_listing(&mut harness);

    match layer {
        HistoryLocalEscapeLayer::FilterField => {
            harness
                .get_by_label(history::SEARCH_RECORDINGS_LABEL)
                .click();
            harness.run_steps(2);
        }
        HistoryLocalEscapeLayer::FilterPopover => {
            harness.get_by_label(history::FILTERS_LABEL).click();
            harness.run_steps(2);
            harness.get_by_label(history::MIN_POINTS_LABEL).click();
            harness.run_steps(2);
            assert!(Popup::is_any_open(&harness.ctx));
        }
        HistoryLocalEscapeLayer::StoragePopover => {
            open_history_storage_menu(&mut harness);
            harness
                .get_by_label(crate::app::storage_controls::AUTO_STORE_LABEL)
                .click();
            harness.run_steps(2);
            assert!(Popup::is_any_open(&harness.ctx));
        }
        HistoryLocalEscapeLayer::RenameIdentityDialog => {
            open_rename_dialog_for_dev(&mut harness);
        }
        HistoryLocalEscapeLayer::ContextMenu => {
            let history_window = harness.get_by_role_and_label(Role::Window, "History");
            history_window.get_by_label("dev").click_secondary();
            harness.run_steps(2);
            assert!(Popup::is_any_open(&harness.ctx));
        }
        HistoryLocalEscapeLayer::PruneDialog => {
            open_history_storage_menu(&mut harness);
            harness.get_by_label(history::PRUNE_LABEL).click();
            harness.run_steps(3);
            assert!(harness.state().history_window.has_open_dialog());
        }
        HistoryLocalEscapeLayer::DeleteRecordingDialog => {
            open_recording_delete_confirmation(&mut harness);
            assert!(harness.state().history_window.has_open_dialog());
        }
        HistoryLocalEscapeLayer::DeleteShelvedDialog => {
            open_history_storage_menu(&mut harness);
            harness.get_by_label("Delete shelved tracks (1)…").click();
            harness.run_steps(3);
            assert!(harness.state().history_window.has_open_dialog());
        }
    }

    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(harness.state().history_window.open);
    assert!(harness.state().shared.borrow().tree.detached);
    match layer {
        HistoryLocalEscapeLayer::ContextMenu
        | HistoryLocalEscapeLayer::FilterPopover
        | HistoryLocalEscapeLayer::StoragePopover => assert!(!Popup::is_any_open(&harness.ctx)),
        HistoryLocalEscapeLayer::PruneDialog
        | HistoryLocalEscapeLayer::DeleteRecordingDialog
        | HistoryLocalEscapeLayer::DeleteShelvedDialog
        | HistoryLocalEscapeLayer::RenameIdentityDialog => {
            assert!(!harness.state().history_window.has_open_dialog());
            assert!(
                harness
                    .get_by_role_and_label(Role::Window, "History")
                    .get_by_label(history::HISTORY_TABLE_LABEL)
                    .accesskit_node()
                    .is_focused()
            );
        }
        HistoryLocalEscapeLayer::FilterField => {
            assert!(
                harness
                    .get_by_role_and_label(Role::Window, "History")
                    .get_by_label(history::HISTORY_TABLE_LABEL)
                    .accesskit_node()
                    .is_focused()
            );
        }
    }

    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(!harness.state().history_window.open);
    assert!(harness.state().shared.borrow().tree.detached);
}

#[test]
fn recording_delete_confirmation_blocks_track_data_delete_and_resets_when_history_closes() {
    let (mut harness, _dir, _db_ref) = harness_with_loaded_history_recording();
    select_file_row_in_track_data(&mut harness, FileIdx::new(0));
    open_history_and_wait_for_listing(&mut harness);
    open_recording_delete_confirmation(&mut harness);
    assert!(harness.state().history_window.has_open_dialog());
    harness.get_by_label(history::DELETE_RECORDING_WINDOW_TITLE);

    press_delete_and_step(&mut harness, Modifiers::NONE);
    assert_eq!(harness.state().shared.borrow().loaded_files.len(), 1);
    assert!(harness.state().history_window.has_open_dialog());

    harness.state_mut().set_history_window_open(false);
    harness.run_steps(2);
    assert!(!harness.state().history_window.has_open_dialog());
    assert!(
        harness
            .query_by_label(history::DELETE_RECORDING_WINDOW_TITLE)
            .is_none()
    );
}

#[test]
fn window_escape_routes_by_keyboard_ownership_across_log_viewer_history_and_detached_track_data() {
    let (mut harness, _dir, _db_ref) = harness_with_loaded_history_recording();
    harness.state_mut().shared.borrow_mut().tree.detached = true;
    harness.run_steps(4);
    select_file_row_in_track_data(&mut harness, FileIdx::new(0));
    open_history_and_wait_for_listing(&mut harness);

    load_log_and_focus_log_viewer(&mut harness);
    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(!harness.state().log_viewer.open);
    assert!(harness.state().history_window.open);
    assert!(harness.state().shared.borrow().tree.detached);

    let history_window = harness.get_by_role_and_label(Role::Window, "History");
    history_window.get_by_label("dev").click();
    harness.run_steps(2);
    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(!harness.state().history_window.open);
    assert!(harness.state().shared.borrow().tree.detached);
    assert!(
        harness
            .query(By::new().role(Role::Window).label("History"))
            .is_none()
    );

    select_file_row_in_track_data(&mut harness, FileIdx::new(0));
    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(!harness.state().shared.borrow().tree.detached);
}

#[test]
fn detached_track_data_escape_leaves_text_field_before_docking() {
    let (mut harness, _dir, _db_ref) = harness_with_loaded_history_recording();
    harness.state_mut().shared.borrow_mut().tree.detached = true;
    harness.run_steps(4);
    select_file_row_in_track_data(&mut harness, FileIdx::new(0));

    harness
        .get(By::new().role(Role::TextInput).label_contains("Min dist"))
        .click();
    harness.run_steps(2);
    assert!(harness.ctx.text_edit_focused());

    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(!harness.ctx.text_edit_focused());
    assert!(harness.state().shared.borrow().tree.detached);

    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert!(!harness.state().shared.borrow().tree.detached);
}
