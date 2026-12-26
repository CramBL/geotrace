use egui::containers::menu::MenuButton;
use egui::{Button, Label, RichText, Role, WidgetInfo};
use egui_phosphor::regular::{
    DOTS_THREE as ICON_MORE, INFO as ICON_INFO, PAPERCLIP as ICON_PAPERCLIP,
    PENCIL_SIMPLE as ICON_PENCIL_SIMPLE, TRASH as ICON_TRASH,
};
use gt_log_view::LogAttachmentRef;
use gt_pending_writes::WriteAccess;
use gt_store::RecordingEntry;

use super::pending_deletes::{DELETING_RECORDING_DISABLED_HOVER, RecordingDeleteState};
use super::{CHILD_MODAL_OPEN_HOVER, ChildModalState};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct OpenAttachedLog {
    pub attachment: LogAttachmentRef,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RecordingSecondaryAction {
    Delete,
    Details,
    OpenAttachedLog(OpenAttachedLog),
    RenameIdentity,
}

pub(super) struct OverflowMenuOutcome {
    pub(super) action: Option<RecordingSecondaryAction>,
    pub(super) button_response: egui::Response,
}

pub(super) struct AttachedLogsMenuOutcome {
    pub(super) open: Option<OpenAttachedLog>,
    pub(super) button_response: egui::Response,
}

pub(super) struct RecordingSecondaryMenu<'a> {
    entry: &'a RecordingEntry,
    delete_state: RecordingDeleteState,
    details: SecondaryActionSpec,
    rename: SecondaryActionSpec,
    delete: SecondaryActionSpec,
}

impl<'a> RecordingSecondaryMenu<'a> {
    pub(super) fn for_entry(
        entry: &'a RecordingEntry,
        write_access: WriteAccess,
        child_modal: ChildModalState,
        delete_state: RecordingDeleteState,
    ) -> Self {
        let write_availability = if delete_state.is_deleting() {
            SecondaryActionAvailability::Disabled(DELETING_RECORDING_DISABLED_HOVER)
        } else if child_modal.is_open() {
            SecondaryActionAvailability::Disabled(CHILD_MODAL_OPEN_HOVER)
        } else {
            SecondaryActionAvailability::for_write_access(write_access)
        };
        Self {
            entry,
            delete_state,
            details: SecondaryActionSpec {
                icon: ICON_INFO,
                label: DETAILS_LABEL,
                shortcut: Some(DETAILS_SHORTCUT),
                hover: DETAILS_HOVER,
                availability: SecondaryActionAvailability::Enabled,
                tone: SecondaryActionTone::Standard,
            },
            rename: rename_action_spec(write_availability).with_shortcut(RENAME_IDENTITY_SHORTCUT),
            delete: delete_action_spec(write_availability).with_shortcut(DELETE_RECORDING_SHORTCUT),
        }
    }

    pub(super) fn overflow_button_ui(&self, ui: &mut egui::Ui) -> OverflowMenuOutcome {
        let mut action = None;
        let (button_response, _) =
            MenuButton::from_button(Button::new(ICON_MORE).small()).ui(ui, |ui| {
                action = self.menu_ui(ui);
            });
        let button_response = button_response.on_hover_text(RECORDING_ACTIONS_LABEL);
        button_response
            .widget_info(|| WidgetInfo::labeled(Role::Button, true, RECORDING_ACTIONS_LABEL));
        OverflowMenuOutcome {
            action,
            button_response,
        }
    }

    pub(super) fn menu_ui(&self, ui: &mut egui::Ui) -> Option<RecordingSecondaryAction> {
        let mut action = None;
        if self.details.ui(ui) {
            action = Some(RecordingSecondaryAction::Details);
            ui.close();
        }
        if self.rename.ui(ui) {
            action = Some(RecordingSecondaryAction::RenameIdentity);
            ui.close();
        }
        if !self.entry.log_attachments.is_empty() {
            let label = format!(
                "{ICON_PAPERCLIP} {ATTACHED_LOGS_LABEL} ({})",
                self.entry.log_attachments.len()
            );
            if let Some(open) =
                attached_logs_menu_ui(ui, self.entry, &label, self.delete_state).open
            {
                action = Some(RecordingSecondaryAction::OpenAttachedLog(open));
                ui.close();
            }
        }
        ui.separator();
        if self.delete.ui(ui) {
            action = Some(RecordingSecondaryAction::Delete);
            ui.close();
        }
        action
    }
}

pub(super) fn attached_logs_menu_ui(
    ui: &mut egui::Ui,
    entry: &RecordingEntry,
    label: &str,
    delete_state: RecordingDeleteState,
) -> AttachedLogsMenuOutcome {
    if delete_state.is_deleting() {
        let button_response = ui
            .add_enabled(false, Button::new(label))
            .on_disabled_hover_text(DELETING_RECORDING_DISABLED_HOVER);
        return AttachedLogsMenuOutcome {
            open: None,
            button_response,
        };
    }
    let mut open = None;
    let button_response = ui
        .menu_button(label, |ui| {
            for listed in &entry.log_attachments {
                ui.horizontal(|ui| {
                    let name = listed.display_name();
                    ui.add(Label::new(name.as_ref()).truncate());
                    if ui
                        .button(OPEN_LOG_LABEL)
                        .on_hover_text(OPEN_LOG_HOVER)
                        .clicked()
                    {
                        open = Some(OpenAttachedLog {
                            attachment: LogAttachmentRef {
                                recording: entry.db_ref.clone(),
                                id: listed.id,
                            },
                            name: name.into_owned(),
                        });
                        ui.close();
                    }
                });
            }
        })
        .response
        .on_hover_text(ATTACHED_LOGS_HOVER);
    AttachedLogsMenuOutcome {
        open,
        button_response,
    }
}

pub(super) fn rename_action_spec(availability: SecondaryActionAvailability) -> SecondaryActionSpec {
    SecondaryActionSpec {
        icon: ICON_PENCIL_SIMPLE,
        label: RENAME_IDENTITY_LABEL,
        shortcut: None,
        hover: RENAME_IDENTITY_HOVER,
        availability,
        tone: SecondaryActionTone::Standard,
    }
}

pub(super) fn delete_action_spec(availability: SecondaryActionAvailability) -> SecondaryActionSpec {
    SecondaryActionSpec {
        icon: ICON_TRASH,
        label: DELETE_RECORDING_LABEL,
        shortcut: None,
        hover: DELETE_RECORDING_HOVER,
        availability,
        tone: SecondaryActionTone::Destructive,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SecondaryActionAvailability {
    Disabled(&'static str),
    Enabled,
}

impl SecondaryActionAvailability {
    pub(super) fn for_write_access(write_access: WriteAccess) -> Self {
        match write_access {
            WriteAccess::Owner => Self::Enabled,
            WriteAccess::ReadOnly => Self::Disabled(READ_ONLY_RECORDING_HISTORY_HOVER),
        }
    }

    fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }

    fn disabled_hover(self) -> Option<&'static str> {
        match self {
            Self::Disabled(hover) => Some(hover),
            Self::Enabled => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SecondaryActionTone {
    Destructive,
    Standard,
}

pub(super) struct SecondaryActionSpec {
    icon: &'static str,
    label: &'static str,
    shortcut: Option<&'static str>,
    hover: &'static str,
    availability: SecondaryActionAvailability,
    tone: SecondaryActionTone,
}

impl SecondaryActionSpec {
    pub(super) fn ui(&self, ui: &mut egui::Ui) -> bool {
        let enabled = self.availability.is_enabled();
        let text = format!("{} {}", self.icon, self.label);
        let rich = match (self.tone, enabled) {
            (SecondaryActionTone::Destructive, true) => RichText::new(text.as_str())
                .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
            (SecondaryActionTone::Destructive, false) | (SecondaryActionTone::Standard, _) => {
                RichText::new(text.as_str())
            }
        };
        let mut button = Button::new(rich);
        if let Some(shortcut) = self.shortcut {
            button = button.shortcut_text(shortcut);
        }
        let mut response = ui.add_enabled(enabled, button).on_hover_text(self.hover);
        if let Some(shortcut) = self.shortcut {
            response.ctx.accesskit_node_builder(response.id, |node| {
                node.set_label(text.as_str());
                node.set_keyboard_shortcut(shortcut);
            });
        }
        if let Some(disabled_hover) = self.availability.disabled_hover() {
            response = response.on_disabled_hover_text(disabled_hover);
        }
        response.clicked()
    }

    fn with_shortcut(mut self, shortcut: &'static str) -> Self {
        self.shortcut = Some(shortcut);
        self
    }
}

pub(in crate::app) const RECORDING_ACTIONS_LABEL: &str = "Recording actions";

pub(in crate::app) const DETAILS_LABEL: &str = "Details";

pub(in crate::app) const RENAME_IDENTITY_LABEL: &str = "Rename identity…";

pub(in crate::app) const DELETE_RECORDING_LABEL: &str = "Delete…";

pub(in crate::app) const ATTACHED_LOGS_LABEL: &str = "Attached logs";

pub(in crate::app) const OPEN_LOG_LABEL: &str = "Open log";

pub(super) const OPEN_LOG_HOVER: &str = "Load this log into the log viewer";

pub(super) const DETAILS_SHORTCUT: &str = "I";

pub(super) const RENAME_IDENTITY_SHORTCUT: &str = "F2";

pub(super) const DELETE_RECORDING_SHORTCUT: &str = "Delete";

const DETAILS_HOVER: &str = "Inspect complete metadata and custom channels";

const RENAME_IDENTITY_HOVER: &str = "Rename this identity across all recordings stored under it";

const DELETE_RECORDING_HOVER: &str = "Permanently delete this recording from history";

const ATTACHED_LOGS_HOVER: &str = "The logs stored with this recording";
