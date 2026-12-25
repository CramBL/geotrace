//! The log viewer window: the loaded logs, the parse summary each of them
//! expands into, and the virtualized table of the selected log's lines.

use std::mem;

use egui::{Button, ComboBox, DragValue, Popup, RichText, Role, WidgetInfo, Window};
use egui_phosphor::regular::{
    CARET_DOWN as ICON_CARET_DOWN, CARET_RIGHT as ICON_CARET_RIGHT, EYE as ICON_EYE,
    EYE_SLASH as ICON_EYE_SLASH, X as ICON_X,
};
use gt_loaded_files::{LoadedFileId, LoadedFilesView, RecordingNames};
use gt_log_view::{
    LoadedLog, LoadedLogs, LogAttachmentRef, PositionSourceSelection, RecordingKey,
    SessionLogAttachments,
};
use gt_logfile::YearResolution;
use gt_pending_writes::WriteAccess;
use gt_store::DatabaseRef;
use gt_types::FileIdx;
use gt_ui_theme::EM_DASH;
use gt_ui_types::{LoadedLogId, LogMatchGlyph, LogMatchHover};
use rustc_hash::FxHashMap;
use strum::IntoEnumIterator as _;

use association_dialog::LogAssociationRequest;
use association_window::{AssociationWindowEdit, AssociationWindowUnit};
use filters::ConditionEdit;
use find::LogFind;
use inspector::InspectorSection;
use jump::LogJumpEditor;
use line_table::{
    FilteredSourceReturn, LineTableCache, LineTableRequests, RowHoverDwell, SourceReveal,
    TableReadingAnchor, TableTextSelection,
};
use log_list::{LogGroup, LogNavigationAction, LogTab};
use restored_logs_badge::RestoredLogsBadge;
use source_navigation_ui::SourceNavigationFeedback;
use unresolved_years::ChronologyDraft;

use crate::app::keyboard_scope::{KeyboardAccess, WindowKeyboardScope};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

pub(super) mod association_dialog;
mod association_window;
pub(super) mod filters;
mod find;
pub(super) mod inspector;
mod jump;
mod keyboard_navigation;
mod line_table;
pub(super) mod log_list;
pub(super) mod restored_logs_badge;
pub(super) mod settings_status;
mod source_navigation_ui;
mod summary_panel;
pub(super) mod unresolved_years;

pub(super) struct LogViewerWindow {
    pub open: bool,
    selected: Option<LoadedLogId>,
    log_states: FxHashMap<LoadedLogId, LogViewerState>,
    table_text_selection: TableTextSelection,
    color_services: bool,
    color_levels: bool,
    show_structural_lines: bool,
    #[cfg(test)]
    association_window_commits: usize,
    notices: Vec<String>,
    pub(super) restored_logs: RestoredLogsBadge,
    picker_query: String,
    reveal_selected_tab: bool,
    source_navigation_feedback: Option<SourceNavigationFeedback>,
    keyboard_scope: WindowKeyboardScope,
    keyboard_access: KeyboardAccess,
}

#[derive(Default)]
struct LogViewerState {
    inspector: Option<InspectorSection>,
    inspector_height: Option<f32>,
    association_window_unit: AssociationWindowUnit,
    association_window_edit: Option<AssociationWindowEdit>,
    chronology_draft: Option<ChronologyDraft>,
    chronology_apply_failed: bool,
    source_reveal: Option<SourceReveal>,
    filtered_return: Option<FilteredSourceReturn>,
    line_table_cache: Option<LineTableCache>,
    table_reading_anchor: Option<TableReadingAnchor>,
    table_focus_requested: bool,
    scroll_to_source_line: Option<TableReadingAnchor>,
    query_pending_since: Option<f64>,
    condition_edit: Option<ConditionEdit>,
    find: Option<LogFind>,
    jump: LogJumpEditor,
    filter_editor_open: bool,
    filter_editor_focus: bool,
    scroll_to_row: Option<usize>,
    clicked_glyph: Option<LogMatchGlyph>,
    row_hover_dwell: RowHoverDwell,
}

/// The app state the viewer reads and writes while it renders.
pub(super) struct LogViewerContext<'a> {
    pub recordings: LoadedFilesView<'a>,
    pub recording_names: &'a RecordingNames,

    /// The attachments the loaded recordings hold in the history database,
    /// shown beside the loaded logs.
    pub attachments: &'a SessionLogAttachments,

    pub map_center_request: &'a mut Option<(f64, f64)>,
    /// The hexagon the map found under the cursor, and the row this viewer
    /// puts under it in return.
    pub log_hover: &'a mut LogMatchHover,

    /// The hexagon the map was clicked on, which this viewer takes and shows
    /// the log of.
    pub clicked_glyph: &'a mut Option<LogMatchGlyph>,

    pub requests: &'a mut LogViewerRequests,

    /// Whether this session writes to the recording history, which is what
    /// attaching a log to a recording and taking it back out do.
    pub write_access: WriteAccess,

    /// Whether the recordings database is open, which is what grays the
    /// footer's "Load recording" while it is not.
    pub history_available: bool,

    /// Whether the association dialog is over the viewer, which then takes the
    /// Escape press for itself.
    pub dialog_open: bool,
}

/// What the viewer requests of the app for the log it is showing. The app owns
/// the history database, the dialog, and the recording a log is anchored to.
#[derive(Debug, Default)]
pub(super) struct LogViewerRequests {
    /// Open the association dialog on this log.
    pub open_association_dialog: Option<LogAssociationRequest>,

    /// Remove this log's attachment from the history database.
    pub detach: Option<LoadedLogId>,

    /// Read this attachment back out of the history database and load it as a
    /// log.
    pub load_attachment: Option<AttachmentToLoad>,

    /// Open this recording from history. The footer sets it while the shown
    /// log's anchored recording is not loaded.
    pub open_recording: Option<DatabaseRef>,

    pub resolve_years: Option<YearsToResolve>,
    pub retry_save: Option<LoadedLogId>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct YearsToResolve {
    pub log: LoadedLogId,
    pub year_resolution: YearResolution,
}

/// One of a loaded recording's attachments, as the viewer's list requested it.
#[derive(Debug)]
pub(super) struct AttachmentToLoad {
    pub attachment: LogAttachmentRef,

    /// The name the list drew, which identifies the attachment in a warning
    /// when it does not come back.
    pub name: String,
}

impl LogViewerWindow {
    pub(super) fn window_id() -> egui::Id {
        egui::Id::unique(Some(LOG_VIEWER_TITLE))
    }

    pub(super) fn new() -> Self {
        Self {
            open: false,
            selected: None,
            log_states: FxHashMap::default(),
            table_text_selection: TableTextSelection::default(),
            color_services: true,
            color_levels: true,
            show_structural_lines: false,
            #[cfg(test)]
            association_window_commits: 0,
            notices: Vec::new(),
            restored_logs: RestoredLogsBadge::default(),
            picker_query: String::new(),
            reveal_selected_tab: true,
            source_navigation_feedback: None,
            keyboard_scope: WindowKeyboardScope::default(),
            keyboard_access: KeyboardAccess::default(),
        }
    }

    /// Draws the toolbar's log button, which opens and closes this window and
    /// counts the logs that came back with a recording while it was closed.
    pub(super) fn toolbar_button_ui(&mut self, ui: &mut egui::Ui) {
        let label = self.restored_logs.toolbar_label(ui);
        let hover = self.restored_logs.toolbar_hover_text();
        if ui
            .selectable_label(self.open, label)
            .on_hover_text(hover)
            .clicked()
        {
            if self.open {
                self.open = false;
            } else {
                self.open_window();
            }
        }
    }

    pub(super) fn open_window(&mut self) {
        if !self.open
            && let Some(id) = self.selected
        {
            self.restored_logs.acknowledge(id);
            self.reveal_selected_tab = true;
        }
        self.open = true;
    }

    /// Shows `notice` in the viewer until the user dismisses it, opening the
    /// window on it: an attachment that did not come back is only visible here.
    pub(super) fn report_warning(&mut self, notice: String) {
        log::warn!("{notice}");
        self.notices.push(notice);
        self.open = true;
    }

    pub(super) fn open_on_log(&mut self, id: LoadedLogId) {
        self.set_selected_log(Some(id));
        self.restored_logs.acknowledge(id);
        self.reveal_selected_tab = true;
        self.open = true;
    }

    fn open_on_clicked_glyph(
        &mut self,
        ctx: &egui::Context,
        clicked: LogMatchGlyph,
        logs: &LoadedLogs,
    ) {
        let id = clicked.log;
        let request = clicked
            .entry_indices
            .first()
            .copied()
            .map(line_table::SourceRequest::NavigateToEntry);
        if let Some(log) = logs.get_by_id(id)
            && let Some(request) = request
            && self.navigate_to_source(log, id, request)
        {
            self.open_on_log(id);
            self.log_state_mut(id).clicked_glyph = Some(clicked);
            self.source_navigation_feedback = None;
        } else {
            self.report_unavailable_map_source(ctx);
        }
    }

    fn log_state_mut(&mut self, id: LoadedLogId) -> &mut LogViewerState {
        self.log_states.entry(id).or_default()
    }

    fn set_selected_log(&mut self, selected: Option<LoadedLogId>) {
        if self.selected != selected {
            self.table_text_selection.replace_document(None);
            self.selected = selected;
        }
    }

    fn resolve_selected_log(&mut self, logs: &LoadedLogs) {
        self.restored_logs.retain_loaded(logs);
        self.log_states
            .retain(|id, _| logs.get_by_id(*id).is_some());
        let previous = self.selected;
        let selected = self
            .selected
            .filter(|id| logs.get_by_id(*id).is_some())
            .or_else(|| logs.first_id());
        self.set_selected_log(selected);
        self.reveal_selected_tab |= previous != selected;
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        logs: &mut LoadedLogs,
        LogViewerContext {
            recordings,
            recording_names,
            attachments,
            map_center_request,
            log_hover,
            clicked_glyph,
            requests,
            write_access,
            history_available,
            dialog_open,
        }: LogViewerContext<'_>,
    ) {
        // The scans run on worker threads: whatever finished since the last
        // frame becomes what this one draws.
        logs.apply_finished_queries();
        // The ring on the map lives exactly as long as the cursor is on a
        // row: the rows below fill this in again while they draw.
        log_hover.row_placement = None;
        if let Some(clicked) = clicked_glyph.take() {
            self.open_on_clicked_glyph(ctx, clicked, logs);
        }
        self.source_feedback_ui(ctx);
        self.resolve_selected_log(logs);
        if let Some((id, log)) = self
            .selected
            .and_then(|id| logs.get_by_id(id).map(|log| (id, log)))
        {
            self.clear_invalid_source_reveal(log, id);
        }
        if !self.open {
            self.keyboard_scope = WindowKeyboardScope::default();
            self.commit_association_window(logs, recordings);
            return;
        }
        let groups =
            log_list::group_logs_by_recording(logs, recordings, recording_names, attachments);
        let tabs = log_list::tabs_in_session_order(logs, &groups);
        self.keyboard_access = if dialog_open || Popup::is_any_open(ctx) {
            KeyboardAccess::Block
        } else {
            KeyboardAccess::Permit
        };
        let mut open = self.open;
        let mut unload = None;
        let window = Window::new(LOG_VIEWER_TITLE)
            .id(Self::window_id())
            .open(&mut open)
            .default_width(DEFAULT_WINDOW_WIDTH_PX)
            .default_height(520.0)
            .resizable(true)
            .show(ctx, |ui| {
                self.keyboard_shortcuts_ui(ui, &tabs);
                // The footer claims its height first: the sections above it
                // divide what is left.
                egui::Panel::bottom("log_viewer_footer")
                    .show_separator_line(false)
                    .show(ui, |ui| {
                        self.footer_ui(
                            ui,
                            logs,
                            recordings,
                            recording_names,
                            requests,
                            FooterAccess {
                                write_access,
                                history_available,
                            },
                        );
                    });
                let reveal_selected = mem::take(&mut self.reveal_selected_tab);
                if let Some(action) = log_list::tabs_ui(
                    ui,
                    &tabs,
                    self.selected,
                    &self.restored_logs,
                    reveal_selected,
                ) {
                    unload = self.apply_navigation_action(action, requests);
                }
                if let Some(action) =
                    self.toolbar_ui(ui, logs, &groups, &tabs, requests, write_access)
                {
                    unload = self.apply_navigation_action(action, requests);
                }
                self.reading_regions_ui(
                    ui,
                    logs,
                    requests,
                    &mut LineTableRequests {
                        map_center: map_center_request,
                        hover: log_hover,
                    },
                );
            });

        if let Some(window) = &window {
            let owns_keyboard = self
                .keyboard_scope
                .owns_keyboard(ctx, window.response.layer_id);
            if owns_keyboard
                && self.keyboard_access.available(ctx)
                && ctx
                    .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                if let Some(id) = self.selected
                    && let Some(section) = self.log_state_mut(id).inspector
                {
                    self.toggle_inspector(id, section);
                } else {
                    open = false;
                }
            }
        }
        self.open = open;

        if let Some(id) = unload {
            let navigation_order: Vec<_> = tabs.iter().map(|tab| tab.id).collect();
            self.close_log(logs, id, &navigation_order);
        }
        if !self.open || window.is_none_or(|response| response.inner.is_none()) {
            self.commit_association_window(logs, recordings);
        }
    }

    pub(super) fn selected_log(&self) -> Option<LoadedLogId> {
        self.selected
    }

    /// The warnings this session's attachments produced, each dismissed on its
    /// own.
    fn notices_ui(&mut self, ui: &mut egui::Ui) {
        let mut dismissed = None;
        for (index, notice) in self.notices.iter().enumerate() {
            // Wrapped: a notice states a recording and a reason.
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(notice).color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                );
                if ui
                    .small_button(ICON_X)
                    .on_hover_text(NOTICE_DISMISS_HOVER)
                    .clicked()
                {
                    dismissed = Some(index);
                }
            });
        }
        if let Some(index) = dismissed {
            self.notices.remove(index);
        }
    }

    fn close_log(
        &mut self,
        logs: &mut LoadedLogs,
        closing: LoadedLogId,
        navigation_order: &[LoadedLogId],
    ) {
        let Some(log) = logs.remove_by_id(closing) else {
            return;
        };
        log::info!("Unloaded log {:?}", log.name());
        self.log_states.remove(&closing);
        let was_active = self.selected == Some(closing);
        if was_active {
            let selected = navigation_order
                .iter()
                .position(|id| *id == closing)
                .and_then(|index| {
                    navigation_order.get(index + 1).or_else(|| {
                        index
                            .checked_sub(1)
                            .and_then(|previous| navigation_order.get(previous))
                    })
                })
                .copied();
            self.set_selected_log(selected);
        }
        self.resolve_selected_log(logs);
        if was_active && let Some(id) = self.selected {
            self.restored_logs.acknowledge(id);
            self.reveal_selected_tab = true;
        }
    }

    fn apply_navigation_action(
        &mut self,
        action: LogNavigationAction,
        requests: &mut LogViewerRequests,
    ) -> Option<LoadedLogId> {
        match action {
            LogNavigationAction::Activate(id) => self.open_on_log(id),
            LogNavigationAction::Close(id) => return Some(id),
            LogNavigationAction::Open(attachment) => requests.load_attachment = Some(attachment),
        }
        None
    }

    fn toolbar_ui(
        &mut self,
        ui: &mut egui::Ui,
        logs: &mut LoadedLogs,
        groups: &[LogGroup],
        tabs: &[LogTab],
        requests: &mut LogViewerRequests,
        write_access: WriteAccess,
    ) -> Option<LogNavigationAction> {
        let mut action = None;
        let mut visibility = None;
        ui.horizontal_wrapped(|ui| {
            action = log_list::picker_ui(ui, groups, tabs, self.selected, &mut self.picker_query);
            let Some(shown) = self.selected else {
                return;
            };
            let Some(log) = logs.get_by_id(shown) else {
                return;
            };
            self.source_navigation_status_ui(ui, log, shown);
            let visible = log.is_visible();
            let toggle = ui
                .selectable_label(visible, if visible { ICON_EYE } else { ICON_EYE_SLASH })
                .on_hover_text("Show this log's matches on the map");
            toggle.widget_info(|| {
                WidgetInfo::selected(Role::CheckBox, true, visible, "Show matches on map")
            });
            toggle.ctx.accesskit_node_builder(toggle.id, |node| {
                node.set_description("Show this log's matches on the map")
            });
            if toggle.clicked() {
                visibility = Some((shown, !visible));
            }
            self.display_options_ui(ui);
            self.date_status_ui(ui, log, shown);
            settings_status::selected_log_ui(ui, log, shown, write_access, requests);
            self.find_button_ui(ui);
            self.jump_menu_ui(ui, log, shown);
            self.parse_summary_row_ui(ui, log, shown);
        });
        if let Some((id, visible)) = visibility
            && let Some(mut log) = logs.get_mut_by_id(id)
        {
            log.set_visible(visible);
        }
        action
    }

    /// The parse summary of the shown log, which unfolds the summary panel.
    fn parse_summary_row_ui(&mut self, ui: &mut egui::Ui, log: &LoadedLog, shown: LoadedLogId) {
        let expanded = self.log_state_mut(shown).inspector == Some(InspectorSection::ShowSummary);
        let caret = if expanded {
            ICON_CARET_DOWN
        } else {
            ICON_CARET_RIGHT
        };
        let hover = if expanded {
            "Hide log details"
        } else {
            "Show log details"
        };
        let response = ui
            .add(Button::new(format!("{caret} {}", log.parse_summary_line())).truncate())
            .on_hover_text(hover);
        response.ctx.accesskit_node_builder(response.id, |node| {
            node.set_author_id(SUMMARY_DISCLOSURE_ID);
            node.set_expanded(expanded);
            node.set_description(hover);
        });
        if response.clicked() {
            self.toggle_inspector(shown, InspectorSection::ShowSummary);
        }
    }

    /// The recording the log takes its positions from, and how far an entry may
    /// be from a fix to take one.
    fn footer_ui(
        &mut self,
        ui: &mut egui::Ui,
        logs: &mut LoadedLogs,
        recordings: LoadedFilesView<'_>,
        recording_names: &RecordingNames,
        requests: &mut LogViewerRequests,
        FooterAccess {
            write_access,
            history_available,
        }: FooterAccess,
    ) {
        let selected = self.selected;
        let Some(shown) = selected else {
            return;
        };
        let Some(log) = logs.get_by_id(shown) else {
            return;
        };
        let target = log.associated_recording();
        let candidates = log.rank_association_candidates(&recordings);
        let window_hover = if log.association_window_is_defaulted() {
            "The app used its default window when loading this attachment. The app stores the current window with the next successful settings save."
        } else {
            ASSOCIATION_WINDOW_HOVER
        };
        let entered_unit = self.log_state_mut(shown).association_window_unit;
        let window = self
            .log_state_mut(shown)
            .association_window_edit
            .as_ref()
            .map_or(log.association_window(), |edit| edit.window);
        let initial_value = entered_unit.measure(window);
        let mut value = initial_value;
        let mut unit = entered_unit;
        let mut chosen_target = None;
        let mut window_response = None;

        let attached = log.attachment().is_some();
        let capabilities = log.capabilities(write_access);
        let years_resolved = log.parsed().chronology().is_resolved();
        // The anchored recording while it is not loaded, which is always one of
        // the history database's: a log anchored to a recording missing
        // from the database unloads with that recording.
        let anchor_key = log.anchor_key();
        let unresolved_anchor = match target {
            Some(_) => None,
            None => anchor_key.as_ref().and_then(RecordingKey::database_ref),
        };
        let names = recording_names_by_id(recordings, recording_names);

        ui.horizontal_wrapped(|ui| {
            let position_source_label = ui.label("Positions from");
            let ranked = candidates.ranked();
            let can_select_source =
                years_resolved && !ranked.is_empty() && capabilities.select_position_source;
            ui.add_enabled_ui(can_select_source, |ui| {
                ComboBox::from_id_salt("log_viewer_association_target")
                    .selected_text(
                        target
                            .and_then(|id| names.get(&id).copied())
                            .unwrap_or(EM_DASH),
                    )
                    .show_ui(ui, |ui| {
                        let no_recording = ui
                            .add_enabled(!attached, Button::selectable(target.is_none(), EM_DASH));
                        if no_recording.clicked() {
                            chosen_target = Some(None);
                        }
                        no_recording
                            .on_hover_text(NO_RECORDING_HOVER)
                            .on_disabled_hover_text(NO_RECORDING_ATTACHED_HOVER);
                        for candidate in ranked {
                            let compatible = log.attachment().is_none_or(|attachment| {
                                recordings
                                    .entry_for_id(candidate.recording)
                                    .and_then(|entry| entry.history().db_ref())
                                    == Some(&attachment.recording)
                            });
                            let name = names.get(&candidate.recording).copied().unwrap_or(EM_DASH);
                            let overlapping = candidate.overlaps_the_log();
                            let label = if overlapping {
                                RichText::new(name)
                            } else {
                                RichText::new(name).weak()
                            };
                            let hover = if overlapping {
                                format!(
                                    "Ran alongside {} of the log, {} of its span",
                                    gt_fmt::format_human_terse_duration(gt_types::chrono_duration(
                                        candidate.overlap
                                    )),
                                    gt_fmt::format_fraction_percent(candidate.fraction_of_log)
                                )
                            } else {
                                NO_OVERLAP_HOVER.to_owned()
                            };
                            if ui
                                .add_enabled(
                                    compatible,
                                    Button::selectable(target == Some(candidate.recording), label),
                                )
                                .on_hover_text(hover)
                                .on_disabled_hover_text(NO_RECORDING_ATTACHED_HOVER)
                                .clicked()
                            {
                                chosen_target = Some(Some(candidate.recording));
                            }
                        }
                    })
                    .response
                    .on_hover_text("Choose the position source for this session")
                    .on_disabled_hover_text(if !capabilities.select_position_source {
                        association_dialog::OPERATION_UNAVAILABLE_HOVER
                    } else if years_resolved {
                        "Load a recording to use as this log's position source"
                    } else {
                        UNRESOLVED_YEARS_HOVER
                    })
                    .labelled_by(position_source_label.id);
            });

            if let Some(db_ref) = unresolved_anchor {
                let recording = gt_loaded_files::display_identity(&db_ref.identity).0;
                let needs_selection = log.position_source_requires_selection();
                let status = if needs_selection {
                    CHOOSE_POSITION_SOURCE.to_owned()
                } else {
                    format!("Positions from {recording} ({NOT_LOADED_MARKER})")
                };
                ui.label(RichText::new(status).weak());
                let load = ui.add_enabled(
                    history_available && !needs_selection,
                    Button::new(LOAD_RECORDING_LABEL),
                );
                if load.clicked() {
                    requests.open_recording = Some(db_ref.clone());
                }
                load.on_hover_text(LOAD_RECORDING_HOVER)
                    .on_disabled_hover_text(if needs_selection {
                        CHOOSE_POSITION_SOURCE
                    } else {
                        LOAD_RECORDING_NO_DATABASE_HOVER
                    });
            }

            ui.separator();
            ui.label("Association window").on_hover_text(window_hover);
            window_response = Some(
                ui.push_id(selected, |ui| {
                    ui.add_enabled(
                        years_resolved,
                        DragValue::new(&mut value).range(0.0..=entered_unit.largest_value()),
                    )
                    .on_hover_text(window_hover)
                    .on_disabled_hover_text(UNRESOLVED_YEARS_HOVER)
                })
                .inner,
            );
            ui.add_enabled_ui(years_resolved, |ui| {
                ComboBox::from_id_salt("log_viewer_association_window_unit")
                    .selected_text(unit.label())
                    .width(UNIT_DROPDOWN_WIDTH_PX)
                    .show_ui(ui, |ui| {
                        for choice in AssociationWindowUnit::iter() {
                            ui.selectable_value(&mut unit, choice, choice.label());
                        }
                    })
                    .response
                    .on_disabled_hover_text(UNRESOLVED_YEARS_HOVER)
                    .accessible_name("Association window unit");
            });

            ui.separator();
            let writes_recordings = write_access.allows_writing();
            let attach = ui.add_enabled(
                !recordings.is_empty() && capabilities.save_with_recording,
                Button::new(ATTACH_LABEL),
            );
            if attach.clicked() {
                requests.open_association_dialog = selected.map(LogAssociationRequest::Save);
            }
            attach
                .on_hover_text(ATTACH_HOVER)
                .on_disabled_hover_text(if !writes_recordings {
                    READ_ONLY_RECORDING_HISTORY_HOVER
                } else if !capabilities.select_position_source {
                    association_dialog::OPERATION_UNAVAILABLE_HOVER
                } else {
                    ATTACH_NO_RECORDING_HOVER
                });
            let detach = ui.add_enabled(attached && writes_recordings, Button::new(DETACH_LABEL));
            if detach.clicked() {
                requests.detach = selected;
            }
            detach
                .on_hover_text(DETACH_HOVER)
                .on_disabled_hover_text(if writes_recordings {
                    DETACH_UNATTACHED_HOVER
                } else {
                    READ_ONLY_RECORDING_HISTORY_HOVER
                });
        });

        self.log_state_mut(shown).association_window_unit = unit;
        if let Some(response) = window_response {
            if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.log_state_mut(shown).association_window_edit = None;
            } else if response.changed()
                && value.to_bits() != initial_value.to_bits()
                && let Some(log) = selected
            {
                match entered_unit.window_of(value) {
                    Ok(window) => {
                        self.log_state_mut(shown).association_window_edit =
                            Some(AssociationWindowEdit { log, window })
                    }
                    Err(error) => self.report_warning(error.to_string()),
                }
            }
            if response.drag_stopped() || response.lost_focus() {
                self.commit_association_window(logs, recordings);
            }
        }
        if let Some(chosen_target) = chosen_target
            && let Some(id) = selected
            && let Err(error) = logs.select_position_source(
                id,
                chosen_target.map_or(
                    PositionSourceSelection::NoSource,
                    PositionSourceSelection::Recording,
                ),
                &recordings,
            )
        {
            self.report_warning(error.to_string());
        }
    }

    fn commit_association_window(
        &mut self,
        logs: &mut LoadedLogs,
        recordings: LoadedFilesView<'_>,
    ) {
        let Some(shown) = self.selected else {
            return;
        };
        if let Some(edit) = self.log_state_mut(shown).association_window_edit.take()
            && let Some(mut log) = logs.get_mut_by_id(edit.log)
            && edit.window != log.association_window()
        {
            log.set_association_window(edit.window, &recordings);
            #[cfg(test)]
            {
                self.association_window_commits += 1;
            }
        }
    }
}

/// What the footer's attachment and recording controls are allowed to do in
/// this session.
struct FooterAccess {
    write_access: WriteAccess,
    history_available: bool,
}

/// The name each loaded recording goes by, keyed by its session identity.
fn recording_names_by_id<'a>(
    recordings: LoadedFilesView<'a>,
    recording_names: &'a RecordingNames,
) -> FxHashMap<LoadedFileId, &'a str> {
    recordings
        .entries()
        .enumerate()
        .map(|(index, entry)| {
            (
                entry.id(),
                recording_names.get(FileIdx::new(index)).unwrap_or(EM_DASH),
            )
        })
        .collect()
}

/// The three ways a log gets in, shown by the viewer's empty state and by the
/// drag-and-drop overlay alike.
pub(super) const LOG_LOAD_HINT: &str = "Open a log file, drop it here, or paste log text (Ctrl+V)";

/// How the summary panel writes a moment. The line table composes the same
/// shape from one format constant per run of its timestamp column.
const TIMESTAMP_FORMAT: &str = gt_fmt::UTC_SECOND_FORMAT;

/// The date run of a timestamp, which the table's day divider states on its
/// own.
const DATE_FORMAT: &str = "%Y-%m-%d";

pub(super) const LOG_VIEWER_TITLE: &str = "Log viewer";

/// Wide enough for the footer's association controls to sit on one row.
const DEFAULT_WINDOW_WIDTH_PX: f32 = 800.0;

pub(in crate::app) const SUMMARY_DISCLOSURE_ID: &str = "log-summary-disclosure";

const ASSOCIATION_WINDOW_HOVER: &str =
    "Maximum time between a log entry and a fix from the position source";

const NO_RECORDING_HOVER: &str = "Take this log's positions from no recording";

pub(super) const UNRESOLVED_YEARS_HOVER: &str =
    "No line takes a position while the years of this log are unresolved";

const NO_RECORDING_ATTACHED_HOVER: &str =
    "Remove the saved log before changing its position source";

/// Why a recording that ran at no time the log covers is still a choice: a
/// clock-skewed source is a recording too.
pub(super) const NO_OVERLAP_HOVER: &str = "This recording has no overlapping track duration";

pub(in crate::app) const ATTACH_LABEL: &str = "Save with recording…";

const ATTACH_HOVER: &str =
    "Choose a position source and optionally save this log with the recording in history";

const ATTACH_NO_RECORDING_HOVER: &str = "Load a recording to save this log with it";

pub(in crate::app) const DETACH_LABEL: &str = "Remove saved log";

const DETACH_HOVER: &str =
    "Remove this log from recording history while keeping it loaded in this session";

const DETACH_UNATTACHED_HOVER: &str = "This log is not saved with a recording in history";

const NOTICE_DISMISS_HOVER: &str = "Dismiss this warning";

/// What the list and the footer append to the name of a recording that is not
/// loaded.
pub(super) const NOT_LOADED_MARKER: &str = "not loaded";

pub(in crate::app) const LOAD_RECORDING_LABEL: &str = "Load recording";

const CHOOSE_POSITION_SOURCE: &str = "Choose the source in Positions from";

const LOAD_RECORDING_HOVER: &str = "Open the position source from recording history";

const LOAD_RECORDING_NO_DATABASE_HOVER: &str = "The recordings database is unavailable";

/// Fixed width for the unit dropdown: a wider unit label must not shift the
/// controls beside it.
const UNIT_DROPDOWN_WIDTH_PX: f32 = 52.0;

#[cfg(test)]
mod tests;
