use std::mem;

use egui::{Button, Label, RichText};
use gt_pending_writes::WriteAccess;
use gt_store::{DatabaseRef, RecordingEntry, RecordingMeta};
use gt_ui_components::{DetailRow, DetailsLayout};
use gt_ui_theme::EM_DASH;

use super::presentation::RecordingPresentation;
use super::{DESTRUCTIVE_DELETE_HOVER, table};
use crate::app::anchored_dialog::AnchoredDialogKind;
use crate::app::modals;
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct DeleteRecordingTarget {
    db_ref: DatabaseRef,
    title: Option<String>,
    display_identity: String,
    started_at: String,
    attached_log_count: usize,
    meta: RecordingMeta,
}

impl DeleteRecordingTarget {
    pub(super) fn from_entry(entry: &RecordingEntry) -> Self {
        let presentation = RecordingPresentation::from_entry(entry);
        let started_at = match entry.meta.time_range {
            Some(_) => format!("{} UTC", table::started_at_text(entry.meta.time_range)),
            None => EM_DASH.to_owned(),
        };
        Self {
            db_ref: entry.db_ref.clone(),
            title: presentation.title().map(str::to_owned),
            display_identity: gt_loaded_files::display_identity(&entry.db_ref.identity)
                .0
                .to_owned(),
            started_at,
            attached_log_count: entry.log_attachments.len(),
            meta: entry.meta,
        }
    }

    pub(super) fn db_ref(&self) -> &DatabaseRef {
        &self.db_ref
    }

    fn matches_entry(&self, entry: &RecordingEntry) -> bool {
        let presentation = RecordingPresentation::from_entry(entry);
        entry.db_ref == self.db_ref
            && entry.meta == self.meta
            && entry.log_attachments.len() == self.attached_log_count
            && presentation.title() == self.title.as_deref()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DeleteRecordingResolution {
    Changed,
    Missing,
    ReadOnly,
}

impl DeleteRecordingResolution {
    fn message(self) -> &'static str {
        match self {
            Self::Changed => {
                "This recording changed in history. Close this dialog and review the updated \
                 listing before deleting."
            }
            Self::Missing => "This recording is no longer in history",
            Self::ReadOnly => READ_ONLY_RECORDING_HISTORY_HOVER,
        }
    }

    fn disabled_delete_hover(self) -> &'static str {
        match self {
            Self::Changed => "This recording changed in history",
            Self::Missing => "This recording is no longer in history",
            Self::ReadOnly => READ_ONLY_RECORDING_HISTORY_HOVER,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum DeleteRecordingPrompt {
    #[default]
    Closed,
    Confirming(DeleteRecordingTarget),
    Resolved {
        target: DeleteRecordingTarget,
        reason: DeleteRecordingResolution,
    },
}

impl DeleteRecordingPrompt {
    pub(super) fn open(&mut self, target: DeleteRecordingTarget, write_access: WriteAccess) {
        if !write_access.allows_writing() || self.is_up() {
            return;
        }
        *self = Self::Confirming(target);
    }

    pub(super) fn close(&mut self) {
        *self = Self::Closed;
    }

    pub(super) fn reconcile_listing(&mut self, entries: &[RecordingEntry]) {
        let Self::Confirming(target) = self else {
            return;
        };
        let reason = match entries.iter().find(|entry| entry.db_ref == target.db_ref) {
            Some(entry) if target.matches_entry(entry) => return,
            Some(_) => DeleteRecordingResolution::Changed,
            None if target.db_ref.has_generated_group_id()
                && entries
                    .iter()
                    .any(|entry| entry.db_ref.group_name == target.db_ref.group_name) =>
            {
                DeleteRecordingResolution::Changed
            }
            None => DeleteRecordingResolution::Missing,
        };
        let Self::Confirming(target) = mem::take(self) else {
            return;
        };
        *self = Self::Resolved { target, reason };
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        listing: Option<&[RecordingEntry]>,
        write_access: WriteAccess,
    ) -> Option<DatabaseRef> {
        self.reconcile_write_access(write_access);
        if let Some(entries) = listing {
            self.reconcile_listing(entries);
        }
        let choice = self.show_dialog(ctx)?;
        self.record_choice(choice)
    }

    pub(super) fn is_up(&self) -> bool {
        !matches!(self, Self::Closed)
    }

    fn reconcile_write_access(&mut self, write_access: WriteAccess) {
        if write_access.allows_writing() || !matches!(self, Self::Confirming(_)) {
            return;
        }
        let Self::Confirming(target) = mem::take(self) else {
            return;
        };
        *self = Self::Resolved {
            target,
            reason: DeleteRecordingResolution::ReadOnly,
        };
    }

    fn record_choice(&mut self, choice: DeleteRecordingChoice) -> Option<DatabaseRef> {
        match (mem::take(self), choice) {
            (Self::Confirming(target), DeleteRecordingChoice::Delete) => Some(target.db_ref),
            _ => None,
        }
    }

    fn show_dialog(&self, ctx: &egui::Context) -> Option<DeleteRecordingChoice> {
        let (target, resolution) = match self {
            Self::Closed => return None,
            Self::Confirming(target) => (target, None),
            Self::Resolved { target, reason } => (target, Some(*reason)),
        };
        modals::anchored_confirmation_dialog(
            ctx,
            AnchoredDialogKind::DeleteRecording,
            DELETE_RECORDING_WINDOW_TITLE,
            DeleteRecordingChoice::Dismiss,
            |ui, _regions| {
                let raw_ref = target.db_ref.to_string();
                let mut rows = Vec::with_capacity(3);
                if let Some(title) = &target.title {
                    rows.push(DetailRow::new("Title", title).with_hover_text(&raw_ref));
                }
                rows.push(
                    DetailRow::new("Identity", &target.display_identity).with_hover_text(&raw_ref),
                );
                rows.push(DetailRow::new("Start time", &target.started_at));
                DetailsLayout::new(&rows).show_ui(ui);
                ui.add_space(NOTICE_SPACING);
                match resolution {
                    None => {
                        let removal = match target.attached_log_count {
                            0 => "This permanently removes the stored recording and any attached \
                                 logs from history. Original source files and the loaded \
                                 workspace remain intact."
                                .to_owned(),
                            count => {
                                let log_label =
                                    gt_fmt::pluralize(count, "attached log", "attached logs");
                                format!(
                                    "This permanently removes the stored recording and its \
                                     {count} {log_label} from history. Original source files and \
                                     the loaded workspace remain intact."
                                )
                            }
                        };
                        ui.add(Label::new(removal).wrap());
                    }
                    Some(reason) => {
                        ui.add(
                            Label::new(
                                RichText::new(reason.message())
                                    .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                            )
                            .wrap(),
                        );
                    }
                }
            },
            |ui| {
                let mut choice = None;
                let dismiss = match resolution {
                    None => {
                        if ui
                            .button(
                                RichText::new(DELETE_RECORDING_CONFIRM_LABEL)
                                    .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                            )
                            .on_hover_text(DESTRUCTIVE_DELETE_HOVER)
                            .clicked()
                        {
                            choice = Some(DeleteRecordingChoice::Delete);
                        }
                        ui.button("Cancel")
                    }
                    Some(reason) => {
                        ui.add_enabled(false, Button::new(DELETE_RECORDING_CONFIRM_LABEL))
                            .on_disabled_hover_text(reason.disabled_delete_hover());
                        ui.button("Close")
                    }
                };
                if dismiss.clicked() {
                    choice = Some(DeleteRecordingChoice::Dismiss);
                }
                choice
            },
        )
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum DeleteRecordingChoice {
    Delete,
    Dismiss,
}

pub(in crate::app) const DELETE_RECORDING_WINDOW_TITLE: &str = "Delete recording?";

pub(in crate::app) const DELETE_RECORDING_CONFIRM_LABEL: &str = "Delete recording";

const NOTICE_SPACING: f32 = 6.0;

#[cfg(test)]
mod tests;
