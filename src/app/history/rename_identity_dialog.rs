use egui::{Button, Key, Label, Modifiers, RichText, TextEdit};
use gt_pending_writes::WriteAccess;
use gt_store::{DatabaseRef, IdentityRename, RecordingEntry};
use gt_ui_components::{DetailRow, DetailsLayout, FrozenRegions, HeldBodyLines};

use crate::app::anchored_dialog::{AnchoredDialog, AnchoredDialogKind};
use crate::app::history_db::{HistoryWorker, RenameIdentityGeneration, RenameIdentityRequestId};
use crate::app::modals::{DialogActionRow, DialogBody};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RenameIdentityAnchor {
    initiating_recording: DatabaseRef,
    source_display_name: String,
}

impl RenameIdentityAnchor {
    pub(super) fn from_recording(initiating_recording: DatabaseRef) -> Self {
        let source_display_name = gt_loaded_files::display_identity(&initiating_recording.identity)
            .0
            .to_owned();
        Self {
            initiating_recording,
            source_display_name,
        }
    }

    pub(super) fn source_identity(&self) -> &str {
        &self.initiating_recording.identity
    }

    pub(super) fn source_display_name(&self) -> &str {
        &self.source_display_name
    }

    pub(super) fn parse_destination(
        &self,
        raw_draft: &str,
    ) -> Result<ParsedIdentityRename, RenameDraftIssue> {
        let trimmed = raw_draft.trim();
        if trimmed.is_empty() {
            return Err(RenameDraftIssue::Empty);
        }
        if trimmed == self.initiating_recording.identity || trimmed == self.source_display_name {
            return Err(RenameDraftIssue::Unchanged);
        }
        Ok(ParsedIdentityRename {
            source: self.initiating_recording.identity.clone(),
            destination: trimmed.to_owned(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ParsedIdentityRename {
    source: String,
    destination: String,
}

impl ParsedIdentityRename {
    pub(super) fn source(&self) -> &str {
        &self.source
    }

    pub(super) fn destination(&self) -> &str {
        &self.destination
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RenameDraftIssue {
    Empty,
    Unchanged,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RenameDialogOutcome {
    Cancelled,
    Open,
}

pub(super) struct RenameIdentityFrame<'a> {
    pub(super) complete_entries: Option<&'a [RecordingEntry]>,
    pub(super) visible_affected_count: Option<usize>,
    pub(super) worker: &'a HistoryWorker,
    pub(super) write_access: WriteAccess,
}

#[derive(Default)]
pub(super) struct RenameIdentityDialog {
    generation: RenameIdentityGeneration,
    session: Option<RenameIdentitySession>,
}

impl RenameIdentityDialog {
    pub(super) fn open(
        &mut self,
        recording: DatabaseRef,
        complete_entries: &[RecordingEntry],
        visible_affected_count: usize,
        write_access: WriteAccess,
    ) {
        if !write_access.allows_writing() || self.session.is_some() {
            return;
        }
        self.generation = self.generation.next();
        let anchor = RenameIdentityAnchor::from_recording(recording);
        let affected_recordings =
            count_recordings_with_identity(complete_entries, anchor.source_identity());
        let scope = RenameIdentityScope::from_counts(ListingIdentityCounts {
            affected: affected_recordings,
            visible: visible_affected_count,
        });
        let draft = anchor.source_display_name().to_owned();
        self.session = Some(RenameIdentitySession {
            anchor,
            draft,
            lifecycle: RenameLifecycle::Editing,
            last_scope: scope,
            source_missing: affected_recordings == 0,
            needs_focus: true,
        });
    }

    pub(super) fn close(&mut self) {
        if self.session.take().is_some() {
            self.generation = self.generation.next();
        }
    }

    pub(super) fn reconcile_listing(&mut self, entries: &[RecordingEntry]) {
        let Some(session) = &mut self.session else {
            return;
        };
        if matches!(session.lifecycle, RenameLifecycle::Pending { .. }) {
            return;
        }
        let affected = count_recordings_with_identity(entries, session.anchor.source_identity());
        session.source_missing = affected == 0;
        if affected > 0 {
            session.last_scope.affected_recordings = affected;
        }
    }

    pub(super) fn finish_request(
        &mut self,
        request: RenameIdentityRequestId,
        result: Result<(), String>,
    ) -> bool {
        if request.generation() != self.generation {
            return false;
        }
        let Some(session) = &mut self.session else {
            return false;
        };
        let RenameLifecycle::Pending {
            request: active, ..
        } = &session.lifecycle
        else {
            return false;
        };
        if *active != request {
            return false;
        }
        match result {
            Ok(()) => {
                self.close();
                true
            }
            Err(message) => {
                session.lifecycle = RenameLifecycle::Failed(message);
                session.needs_focus = true;
                false
            }
        }
    }

    pub(super) fn fail_pending(&mut self, message: String) {
        let Some(session) = &mut self.session else {
            return;
        };
        if !matches!(session.lifecycle, RenameLifecycle::Pending { .. }) {
            return;
        }
        self.generation = self.generation.next();
        session.lifecycle = RenameLifecycle::Failed(message);
        session.needs_focus = true;
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        RenameIdentityFrame {
            complete_entries,
            visible_affected_count,
            worker,
            write_access,
        }: RenameIdentityFrame<'_>,
    ) -> RenameDialogOutcome {
        if self.session.is_none() {
            return RenameDialogOutcome::Open;
        }
        let is_pending = self
            .session
            .as_ref()
            .is_some_and(|session| matches!(session.lifecycle, RenameLifecycle::Pending { .. }));
        if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) && !is_pending {
            self.close();
            return RenameDialogOutcome::Cancelled;
        }

        let input_id = egui::Id::unique(RENAME_IDENTITY_INPUT_ID);
        let input_had_focus = ctx.memory(|memory| memory.has_focus(input_id));
        let enter_committed = input_had_focus
            && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));

        let Some(session) = self.session.as_mut() else {
            return RenameDialogOutcome::Open;
        };
        if !is_pending && let Some(entries) = complete_entries {
            let affected =
                count_recordings_with_identity(entries, session.anchor.source_identity());
            session.source_missing = affected == 0;
            if affected > 0 {
                let visible = visible_affected_count.unwrap_or(affected);
                session.last_scope =
                    RenameIdentityScope::from_counts(ListingIdentityCounts { affected, visible });
            }
        }

        let parsed = session.anchor.parse_destination(&session.draft);
        let destination_count = match (&parsed, complete_entries) {
            (Ok(rename), Some(entries)) => {
                count_recordings_with_identity(entries, rename.destination())
            }
            _ => 0,
        };
        let merging = match &session.lifecycle {
            RenameLifecycle::Pending { merging, .. } => *merging,
            RenameLifecycle::Editing | RenameLifecycle::Failed(_) => destination_count > 0,
        };
        let editable = !is_pending && write_access.allows_writing() && !session.source_missing;
        let can_submit = editable && parsed.is_ok();
        let scope_summary = session.last_scope.summary();
        let disabled_hover =
            session.disabled_commit_hover(write_access, parsed.as_ref().err().copied());
        let confirm_label = if merging {
            MERGE_IDENTITIES_CONFIRM_LABEL
        } else {
            RENAME_IDENTITY_CONFIRM_LABEL
        };
        let confirm_hover = if merging {
            MERGE_IDENTITIES_HOVER
        } else {
            RENAME_IDENTITY_CONFIRM_HOVER
        };
        let dismiss_label =
            if !is_pending && (!write_access.allows_writing() || session.source_missing) {
                "Close"
            } else {
                "Cancel"
            };

        let dialog = AnchoredDialog::new(
            AnchoredDialogKind::RenameIdentity,
            RENAME_IDENTITY_WINDOW_TITLE,
        );
        let regions = dialog.regions();
        let choice = dialog
            .show(
                ctx,
                DialogBody::new(|ui| {
                    render_dialog_body_ui(
                        ui,
                        regions,
                        session,
                        DialogBodyState {
                            input_id,
                            editable,
                            scope_summary: &scope_summary,
                            parsed: &parsed,
                            destination_count,
                            write_access,
                        },
                    );
                }),
                DialogActionRow::buttons(|ui| {
                    render_action_buttons_ui(
                        ui,
                        ActionButtonState {
                            can_submit,
                            can_dismiss: !is_pending,
                            merging,
                            confirm_label,
                            confirm_hover,
                            disabled_hover,
                            dismiss_label,
                            disabled_dismiss_hover: RENAME_PENDING_CANCEL_HOVER,
                        },
                    )
                }),
            )
            .flatten();

        let effective_choice =
            choice.or_else(|| (enter_committed && can_submit).then_some(DialogChoice::Confirm));
        match effective_choice {
            Some(DialogChoice::Dismiss) if !is_pending => {
                self.close();
                RenameDialogOutcome::Cancelled
            }
            Some(DialogChoice::Confirm) => {
                if let Ok(parsed) = parsed {
                    self.submit(parsed, destination_count > 0, worker);
                }
                RenameDialogOutcome::Open
            }
            Some(DialogChoice::Dismiss) | None => RenameDialogOutcome::Open,
        }
    }

    pub(super) fn is_up(&self) -> bool {
        self.session.is_some()
    }

    pub(super) fn source_identity(&self) -> Option<&str> {
        self.session
            .as_ref()
            .map(|session| session.anchor.source_identity())
    }

    fn submit(&mut self, parsed: ParsedIdentityRename, merging: bool, worker: &HistoryWorker) {
        let Some(session) = &mut self.session else {
            return;
        };
        if matches!(session.lifecycle, RenameLifecycle::Pending { .. }) {
            return;
        }
        match worker.request_identity_rename(
            self.generation,
            IdentityRename {
                source: parsed.source(),
                destination: parsed.destination(),
            },
        ) {
            Ok(request) => {
                session.lifecycle = RenameLifecycle::Pending {
                    request,
                    submitted: parsed,
                    merging,
                };
            }
            Err(message) => {
                session.lifecycle = RenameLifecycle::Failed(message);
                session.needs_focus = true;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DialogChoice {
    Confirm,
    Dismiss,
}

#[derive(Clone, Copy)]
struct ListingIdentityCounts {
    affected: usize,
    visible: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RenameIdentityScope {
    affected_recordings: usize,
    filtered_out_recordings: usize,
}

impl RenameIdentityScope {
    fn from_counts(ListingIdentityCounts { affected, visible }: ListingIdentityCounts) -> Self {
        Self {
            affected_recordings: affected,
            filtered_out_recordings: affected.saturating_sub(visible),
        }
    }

    fn summary(self) -> String {
        let count = self.affected_recordings;
        let rec_label = gt_fmt::pluralize(count, "recording", "recordings");
        if self.filtered_out_recordings > 0 {
            format!(
                "{count} {rec_label} in history ({} hidden by filters)",
                self.filtered_out_recordings
            )
        } else {
            format!("{count} {rec_label} in history")
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum RenameLifecycle {
    Editing,
    Failed(String),
    Pending {
        request: RenameIdentityRequestId,
        submitted: ParsedIdentityRename,
        merging: bool,
    },
}

struct RenameIdentitySession {
    anchor: RenameIdentityAnchor,
    draft: String,
    lifecycle: RenameLifecycle,
    last_scope: RenameIdentityScope,
    source_missing: bool,
    needs_focus: bool,
}

impl RenameIdentitySession {
    fn disabled_input_hover(&self, write_access: WriteAccess) -> &'static str {
        if matches!(self.lifecycle, RenameLifecycle::Pending { .. }) {
            RENAME_IN_PROGRESS_HOVER
        } else if !write_access.allows_writing() {
            READ_ONLY_RECORDING_HISTORY_HOVER
        } else if self.source_missing {
            SOURCE_MISSING_NOTICE
        } else {
            DESTINATION_HINT
        }
    }

    fn disabled_commit_hover(
        &self,
        write_access: WriteAccess,
        draft_issue: Option<RenameDraftIssue>,
    ) -> &'static str {
        if matches!(self.lifecycle, RenameLifecycle::Pending { .. }) {
            RENAME_IN_PROGRESS_HOVER
        } else if !write_access.allows_writing() {
            READ_ONLY_RECORDING_HISTORY_HOVER
        } else if self.source_missing {
            SOURCE_MISSING_NOTICE
        } else {
            match draft_issue {
                Some(RenameDraftIssue::Empty) => EMPTY_DESTINATION_HINT,
                Some(RenameDraftIssue::Unchanged) => UNCHANGED_DESTINATION_HOVER,
                None => RENAME_IDENTITY_CONFIRM_HOVER,
            }
        }
    }
}

fn count_recordings_with_identity(entries: &[RecordingEntry], identity: &str) -> usize {
    entries
        .iter()
        .filter(|entry| entry.db_ref.identity == identity)
        .count()
}

struct DialogBodyState<'a> {
    input_id: egui::Id,
    editable: bool,
    scope_summary: &'a str,
    parsed: &'a Result<ParsedIdentityRename, RenameDraftIssue>,
    destination_count: usize,
    write_access: WriteAccess,
}

struct ActionButtonState {
    can_submit: bool,
    can_dismiss: bool,
    merging: bool,
    confirm_label: &'static str,
    confirm_hover: &'static str,
    disabled_hover: &'static str,
    dismiss_label: &'static str,
    disabled_dismiss_hover: &'static str,
}

fn render_dialog_body_ui(
    ui: &mut egui::Ui,
    regions: FrozenRegions,
    session: &mut RenameIdentitySession,
    DialogBodyState {
        input_id,
        editable,
        scope_summary,
        parsed,
        destination_count,
        write_access,
    }: DialogBodyState<'_>,
) {
    DetailsLayout::new(&[
        DetailRow {
            caption: "Stored identity",
            value: session.anchor.source_identity(),
        },
        DetailRow {
            caption: "Affected",
            value: scope_summary,
        },
    ])
    .show_ui(ui);
    ui.add_space(SECTION_SPACING);
    ui.add(Label::new(SCOPE_NOTICE).wrap());
    ui.add_space(SECTION_SPACING);

    let field_label = ui.label(NEW_IDENTITY_FIELD_LABEL);
    let disabled_input_hover = session.disabled_input_hover(write_access);
    let input_response = ui
        .add_enabled(
            editable,
            TextEdit::singleline(&mut session.draft)
                .id(input_id)
                .desired_width(f32::INFINITY)
                .hint_text(DESTINATION_HINT),
        )
        .on_disabled_hover_text(disabled_input_hover)
        .labelled_by(field_label.id);
    if input_response.changed() && matches!(session.lifecycle, RenameLifecycle::Failed(_)) {
        session.lifecycle = RenameLifecycle::Editing;
    }
    if session.needs_focus && editable && !ui.is_sizing_pass() {
        input_response.request_focus();
        session.needs_focus = false;
    }

    ui.add_space(SECTION_SPACING);
    regions.freeze_at_open_ui(
        ui,
        RENAME_FEEDBACK_REGION,
        HeldBodyLines::at_least(FEEDBACK_RESERVED_LINES),
        |ui| {
            render_feedback_ui(ui, session, parsed, destination_count, write_access);
        },
    );
}

fn render_action_buttons_ui(
    ui: &mut egui::Ui,
    ActionButtonState {
        can_submit,
        can_dismiss,
        merging,
        confirm_label,
        confirm_hover,
        disabled_hover,
        dismiss_label,
        disabled_dismiss_hover,
    }: ActionButtonState,
) -> Option<DialogChoice> {
    let mut action = None;
    let confirm_text = if merging && can_submit {
        RichText::new(confirm_label).color(gt_ui_theme::warning_amber(ui.visuals().dark_mode))
    } else {
        RichText::new(confirm_label)
    };
    let confirm = ui
        .add_enabled(can_submit, Button::new(confirm_text))
        .on_hover_text(confirm_hover)
        .on_disabled_hover_text(disabled_hover);
    if confirm.clicked() {
        action = Some(DialogChoice::Confirm);
    }
    let dismiss = ui
        .add_enabled(can_dismiss, Button::new(dismiss_label))
        .on_disabled_hover_text(disabled_dismiss_hover);
    if dismiss.clicked() {
        action = Some(DialogChoice::Dismiss);
    }
    action
}

fn render_feedback_ui(
    ui: &mut egui::Ui,
    session: &RenameIdentitySession,
    parsed: &Result<ParsedIdentityRename, RenameDraftIssue>,
    destination_count: usize,
    write_access: WriteAccess,
) {
    let warning_color = gt_ui_theme::warning_amber(ui.visuals().dark_mode);
    match &session.lifecycle {
        RenameLifecycle::Pending {
            submitted, merging, ..
        } => {
            ui.horizontal(|ui| {
                ui.spinner();
                let verb = if *merging {
                    "Merging into"
                } else {
                    "Renaming to"
                };
                ui.label(format!("{verb} \"{}\"", submitted.destination()));
            });
            return;
        }
        RenameLifecycle::Failed(error) => {
            ui.add(
                Label::new(RichText::new(format!("Rename failed: {error}")).color(warning_color))
                    .wrap(),
            );
        }
        RenameLifecycle::Editing => {}
    }

    if !write_access.allows_writing() {
        ui.add(
            Label::new(RichText::new(READ_ONLY_RECORDING_HISTORY_HOVER).color(warning_color))
                .wrap(),
        );
        return;
    }
    if session.source_missing {
        ui.add(Label::new(RichText::new(SOURCE_MISSING_NOTICE).color(warning_color)).wrap());
        return;
    }

    match parsed {
        Ok(rename) if destination_count > 0 => {
            let dest_label = gt_fmt::pluralize(destination_count, "recording", "recordings");
            let src_count = session.last_scope.affected_recordings;
            let src_label = gt_fmt::pluralize(src_count, "recording", "recordings");
            let notice = format!(
                "Matches existing identity \"{}\" ({destination_count} {dest_label}). \
                 Confirming merges {src_count} {src_label} into it.",
                rename.destination()
            );
            ui.add(Label::new(RichText::new(notice).color(warning_color)).wrap());
        }
        Ok(_) => {}
        Err(RenameDraftIssue::Empty) => {
            ui.weak(EMPTY_DESTINATION_HINT);
        }
        Err(RenameDraftIssue::Unchanged) => {
            ui.weak(UNCHANGED_DESTINATION_HINT);
        }
    }
}

pub(in crate::app) const RENAME_IDENTITY_WINDOW_TITLE: &str = "Rename identity";

pub(in crate::app) const RENAME_IDENTITY_CONFIRM_LABEL: &str = "Rename identity";

pub(in crate::app) const MERGE_IDENTITIES_CONFIRM_LABEL: &str = "Merge identities";

pub(in crate::app) const NEW_IDENTITY_FIELD_LABEL: &str = "New identity";

const RENAME_IDENTITY_INPUT_ID: &str = "history_rename_identity_input";

const RENAME_FEEDBACK_REGION: &str = "history_rename_identity_feedback";

const FEEDBACK_RESERVED_LINES: u8 = 3;

const SECTION_SPACING: f32 = 6.0;

const SCOPE_NOTICE: &str = "Renaming changes the stored identity for every recording under it";

const DESTINATION_HINT: &str = "Destination identity";

const EMPTY_DESTINATION_HINT: &str = "Enter a destination identity";

const UNCHANGED_DESTINATION_HINT: &str = "Enter a different identity to rename";

const UNCHANGED_DESTINATION_HOVER: &str = "Destination matches the current identity";

const SOURCE_MISSING_NOTICE: &str = "This identity is no longer in history";

const RENAME_IN_PROGRESS_HOVER: &str = "Identity rename is in progress";

const RENAME_PENDING_CANCEL_HOVER: &str = "Wait for the identity rename to finish";

const RENAME_IDENTITY_CONFIRM_HOVER: &str =
    "Rename this identity across all recordings stored under it";

const MERGE_IDENTITIES_HOVER: &str =
    "Merge all recordings from the source identity into the existing destination identity";

#[cfg(test)]
mod tests;
