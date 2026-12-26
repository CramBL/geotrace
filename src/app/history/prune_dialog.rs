use std::cell::Cell;
use std::mem;
use std::ops::RangeInclusive;

use egui::{Button, DragValue, Label, RichText, Window};
use gt_pending_writes::WriteAccess;
use gt_store::{DatabaseRef, DbError, PruneMode, RecordingEntry};

use super::DESTRUCTIVE_DELETE_HOVER;
use super::presentation::NamedRecording;
use crate::app::history_db::{
    DeleteReason, HistoryWorker, PruneDialogGeneration, PrunePreviewRequestId,
    UNAVAILABLE_DATABASE_MESSAGE,
};
use crate::app::keyboard_scope::{
    KeyboardAccess, LocalEscapeClaim, WindowEscapeAction, WindowKeyboardScope,
};
use crate::app::modals::{self, DialogActionRow, DialogBody};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

pub(super) struct PruneDialogFrame<'a> {
    pub(super) listing: Option<&'a [RecordingEntry]>,
    pub(super) worker: &'a HistoryWorker,
    pub(super) write_access: WriteAccess,
    pub(super) keyboard_access: KeyboardAccess,
}

pub(super) struct PruneDialog {
    open: bool,
    was_open_last_frame: bool,
    keyboard_scope: WindowKeyboardScope,
    generation: PruneDialogGeneration,
    mode: PruneKind,
    age_days: u32,
    size_limit_mb: u32,
    keep_count: u32,
    preview: PrunePreviewState,
}

impl PruneDialog {
    pub(super) fn new() -> Self {
        Self {
            open: false,
            was_open_last_frame: false,
            keyboard_scope: WindowKeyboardScope::default(),
            generation: PruneDialogGeneration::default(),
            mode: PruneKind::Age,
            age_days: DEFAULT_AGE_DAYS,
            size_limit_mb: DEFAULT_SIZE_LIMIT_MB,
            keep_count: DEFAULT_KEEP_COUNT,
            preview: PrunePreviewState::Idle,
        }
    }

    pub(super) fn open(&mut self, write_access: WriteAccess) {
        if !write_access.allows_writing() || self.open {
            return;
        }
        self.open = true;
        self.generation = self.generation.next();
        self.preview = PrunePreviewState::Idle;
    }

    pub(super) fn close(&mut self) {
        if self.open || !matches!(self.preview, PrunePreviewState::Idle) {
            self.open = false;
            self.generation = self.generation.next();
            self.preview = PrunePreviewState::Idle;
        }
        self.keyboard_scope
            .reset_closed(&mut self.was_open_last_frame);
    }

    pub(super) fn request_preview(&mut self, worker: &HistoryWorker) {
        let criteria = self.current_criteria();
        match worker.prune_preview(self.generation, criteria.to_prune_mode()) {
            Some(id) => {
                self.preview = PrunePreviewState::Loading(PrunePreviewRequest { id, criteria });
            }
            None => {
                log::error!("Prune preview failed: history database is unavailable");
                self.preview = PrunePreviewState::Failed {
                    generation: self.generation,
                    criteria,
                    message: UNAVAILABLE_DATABASE_MESSAGE.to_owned(),
                };
            }
        }
    }

    pub(super) fn apply_preview(
        &mut self,
        request: PrunePreviewRequestId,
        mode: PruneMode,
        result: Result<Vec<DatabaseRef>, DbError>,
    ) {
        if !self.open || request.generation() != self.generation {
            return;
        }
        let PrunePreviewState::Loading(pending) = self.preview else {
            return;
        };
        if pending.id != request
            || pending.criteria != self.current_criteria()
            || pending.criteria.to_prune_mode() != mode
        {
            return;
        }
        match result {
            Ok(candidates) => {
                let ready = match DeletablePrunePreview::from_candidates(pending, candidates) {
                    Some(deletable) => ReadyPrunePreview::Deletable(deletable),
                    None => ReadyPrunePreview::Empty(pending),
                };
                self.preview = PrunePreviewState::Ready(ready);
            }
            Err(error) => {
                log::error!("Prune preview failed: {error:#}");
                self.preview = PrunePreviewState::Failed {
                    generation: self.generation,
                    criteria: pending.criteria,
                    message: format!("{error:#}"),
                };
            }
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        PruneDialogFrame {
            listing,
            worker,
            write_access,
            keyboard_access,
        }: PruneDialogFrame<'_>,
    ) {
        if !self.open {
            self.keyboard_scope
                .reset_closed(&mut self.was_open_last_frame);
            return;
        }
        let escape_guard = self
            .keyboard_scope
            .begin_window_frame(ctx, &mut self.was_open_last_frame);
        let mut open = self.open;
        let action_row_state = Cell::new(self.action_row_state());

        let window = Window::new(PRUNE_WINDOW_TITLE)
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_width(PRUNE_WINDOW_DEFAULT_WIDTH)
            .show(ctx, |ui| {
                modals::dialog_body_above_the_action_row(
                    ui,
                    DialogBody::new(|ui| {
                        self.body_ui(ui, listing, write_access);
                        // Criteria edits in `body_ui` clear the preview on the same frame.
                        action_row_state.set(self.action_row_state());
                    }),
                    DialogActionRow::buttons(|ui| action_row_state.get().ui(ui, write_access)),
                )
            });

        if let Some(window) = &window
            && self.keyboard_scope.finish_window_escape(
                ctx,
                window.response.layer_id,
                keyboard_access,
                escape_guard,
                LocalEscapeClaim::default(),
            ) == WindowEscapeAction::CloseWindow
        {
            open = false;
        }

        if !open {
            self.close();
            return;
        }

        let action = window.and_then(|response| response.inner).flatten();
        match action {
            Some(PruneDialogAction::RequestPreview) => {
                self.request_preview(worker);
            }
            Some(PruneDialogAction::Delete) if write_access.allows_writing() => {
                if let Some(candidates) = self.take_current_deletable_candidates() {
                    self.close();
                    worker.delete_recordings(candidates, DeleteReason::Prune);
                }
            }
            Some(PruneDialogAction::Cancel) => {
                self.close();
            }
            Some(PruneDialogAction::Delete) | None => {}
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub(super) fn active_preview_request(&self) -> Option<(PrunePreviewRequestId, PruneMode)> {
        let PrunePreviewState::Loading(pending) = self.preview else {
            return None;
        };
        self.request_matches_current(pending)
            .then_some((pending.id, pending.criteria.to_prune_mode()))
    }

    fn body_ui(
        &mut self,
        ui: &mut egui::Ui,
        listing: Option<&[RecordingEntry]>,
        write_access: WriteAccess,
    ) {
        let criteria_before = self.current_criteria();

        ui.horizontal_wrapped(|ui| {
            ui.label("Mode");
            ui.selectable_value(&mut self.mode, PruneKind::Age, "By age");
            ui.selectable_value(&mut self.mode, PruneKind::TotalSize, "By total size");
            ui.selectable_value(&mut self.mode, PruneKind::Count, "By count");
        });

        ui.add_space(SECTION_SPACING);

        match self.mode {
            PruneKind::Age => {
                ui.horizontal(|ui| {
                    let label = ui.label("Remove recordings older than");
                    ui.add(DragValue::new(&mut self.age_days).range(AGE_DAYS_RANGE))
                        .labelled_by(label.id);
                    ui.label("days");
                });
            }
            PruneKind::TotalSize => {
                ui.horizontal(|ui| {
                    let label = ui.label("Keep total size under");
                    ui.add(DragValue::new(&mut self.size_limit_mb).range(SIZE_LIMIT_MB_RANGE))
                        .labelled_by(label.id);
                    ui.label("MB");
                });
            }
            PruneKind::Count => {
                ui.horizontal(|ui| {
                    let label = ui.label("Keep at most");
                    ui.add(DragValue::new(&mut self.keep_count).range(KEEP_COUNT_RANGE))
                        .labelled_by(label.id);
                    ui.label("recordings per identity");
                });
            }
        }

        if self.current_criteria() != criteria_before {
            self.preview = PrunePreviewState::Idle;
        }

        ui.add_space(SECTION_SPACING);
        ui.separator();

        self.preview_status_ui(ui, listing);

        if !write_access.allows_writing() {
            ui.add_space(SECTION_SPACING);
            ui.add(
                Label::new(
                    RichText::new(READ_ONLY_RECORDING_HISTORY_HOVER)
                        .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                )
                .wrap(),
            );
        }
    }

    fn take_current_deletable_candidates(&mut self) -> Option<Vec<DatabaseRef>> {
        let is_current = matches!(
            &self.preview,
            PrunePreviewState::Ready(ReadyPrunePreview::Deletable(preview))
                if self.request_matches_current(preview.request)
        );
        if !is_current {
            return None;
        }
        let PrunePreviewState::Ready(ReadyPrunePreview::Deletable(preview)) =
            mem::replace(&mut self.preview, PrunePreviewState::Idle)
        else {
            return None;
        };
        Some(preview.into_candidates())
    }

    fn current_criteria(&self) -> PruneCriteria {
        match self.mode {
            PruneKind::Age => PruneCriteria::Age {
                days: self.age_days,
            },
            PruneKind::Count => PruneCriteria::Count {
                keep: self.keep_count,
            },
            PruneKind::TotalSize => PruneCriteria::TotalSize {
                max_mb: self.size_limit_mb,
            },
        }
    }

    fn matches_current(&self, generation: PruneDialogGeneration, criteria: PruneCriteria) -> bool {
        self.open && generation == self.generation && criteria == self.current_criteria()
    }

    fn request_matches_current(&self, request: PrunePreviewRequest) -> bool {
        self.matches_current(request.id.generation(), request.criteria)
    }

    fn action_row_state(&self) -> PruneActionRowState {
        match &self.preview {
            PrunePreviewState::Loading(request) if self.request_matches_current(*request) => {
                PruneActionRowState::Loading
            }
            PrunePreviewState::Ready(ReadyPrunePreview::Empty(request))
                if self.request_matches_current(*request) =>
            {
                PruneActionRowState::Empty
            }
            PrunePreviewState::Ready(ReadyPrunePreview::Deletable(preview))
                if self.request_matches_current(preview.request) =>
            {
                PruneActionRowState::Deletable
            }
            PrunePreviewState::Failed {
                generation,
                criteria,
                ..
            } if self.matches_current(*generation, *criteria) => PruneActionRowState::Failed,
            PrunePreviewState::Idle
            | PrunePreviewState::Loading(_)
            | PrunePreviewState::Ready(_)
            | PrunePreviewState::Failed { .. } => PruneActionRowState::Idle,
        }
    }

    fn preview_status_ui(&self, ui: &mut egui::Ui, listing: Option<&[RecordingEntry]>) {
        match &self.preview {
            PrunePreviewState::Loading(request) if self.request_matches_current(*request) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(COMPUTING_PREVIEW_LABEL);
                });
            }
            PrunePreviewState::Ready(ReadyPrunePreview::Empty(request))
                if self.request_matches_current(*request) =>
            {
                ui.label("Nothing to prune");
            }
            PrunePreviewState::Ready(ReadyPrunePreview::Deletable(preview))
                if self.request_matches_current(preview.request) =>
            {
                let candidates = preview.candidates();
                let count = candidates.len();
                let rec_label = gt_fmt::pluralize(count, "recording", "recordings");
                ui.label(format!("{count} {rec_label} will be deleted"));
                for candidate in candidates {
                    let named = NamedRecording::resolve(candidate, listing);
                    ui.add(
                        Label::new(named.display_label())
                            .truncate()
                            .selectable(true),
                    )
                    .on_hover_text(candidate.to_string());
                }
            }
            PrunePreviewState::Failed {
                generation,
                criteria,
                message,
            } if self.matches_current(*generation, *criteria) => {
                ui.add(
                    Label::new(
                        RichText::new(format!("Prune preview failed: {message}"))
                            .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                    )
                    .wrap(),
                );
            }
            PrunePreviewState::Idle
            | PrunePreviewState::Loading(_)
            | PrunePreviewState::Ready(_)
            | PrunePreviewState::Failed { .. } => {}
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PruneKind {
    Age,
    Count,
    TotalSize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PruneCriteria {
    Age { days: u32 },
    Count { keep: u32 },
    TotalSize { max_mb: u32 },
}

impl PruneCriteria {
    fn to_prune_mode(self) -> PruneMode {
        match self {
            Self::Age { days } => PruneMode::ByAge {
                max_age_secs: u64::from(days) * SECONDS_PER_DAY,
            },
            Self::Count { keep } => PruneMode::ByCount {
                keep: keep as usize,
            },
            Self::TotalSize { max_mb } => PruneMode::ByTotalSize {
                max_bytes: u64::from(max_mb) * BYTES_PER_MB,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PrunePreviewRequest {
    id: PrunePreviewRequestId,
    criteria: PruneCriteria,
}

struct DeletablePrunePreview {
    request: PrunePreviewRequest,
    candidates: Vec<DatabaseRef>,
}

impl DeletablePrunePreview {
    fn from_candidates(request: PrunePreviewRequest, candidates: Vec<DatabaseRef>) -> Option<Self> {
        (!candidates.is_empty()).then_some(Self {
            request,
            candidates,
        })
    }

    fn into_candidates(self) -> Vec<DatabaseRef> {
        self.candidates
    }

    fn candidates(&self) -> &[DatabaseRef] {
        &self.candidates
    }
}

enum ReadyPrunePreview {
    Deletable(DeletablePrunePreview),
    Empty(PrunePreviewRequest),
}

enum PrunePreviewState {
    Failed {
        generation: PruneDialogGeneration,
        criteria: PruneCriteria,
        message: String,
    },
    Idle,
    Loading(PrunePreviewRequest),
    Ready(ReadyPrunePreview),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PruneActionRowState {
    Deletable,
    Empty,
    Failed,
    Idle,
    Loading,
}

impl PruneActionRowState {
    fn ui(self, ui: &mut egui::Ui, write_access: WriteAccess) -> Option<PruneDialogAction> {
        let mut action = None;
        let dismiss_label = if write_access.allows_writing() {
            "Cancel"
        } else {
            "Close"
        };
        match self {
            Self::Idle => {
                if ui.button("Preview").clicked() {
                    action = Some(PruneDialogAction::RequestPreview);
                }
                if ui.button(dismiss_label).clicked() {
                    action = Some(PruneDialogAction::Cancel);
                }
            }
            Self::Loading => {
                ui.add_enabled(false, Button::new("Preview"))
                    .on_disabled_hover_text(COMPUTING_PREVIEW_HOVER);
                if ui.button(dismiss_label).clicked() {
                    action = Some(PruneDialogAction::Cancel);
                }
            }
            Self::Empty => {
                if ui.button("Close").clicked() {
                    action = Some(PruneDialogAction::Cancel);
                }
            }
            Self::Deletable => {
                if write_access.allows_writing() {
                    if ui
                        .button(
                            RichText::new(DELETE_PRUNE_CONFIRM_LABEL)
                                .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                        )
                        .on_hover_text(DESTRUCTIVE_DELETE_HOVER)
                        .clicked()
                    {
                        action = Some(PruneDialogAction::Delete);
                    }
                } else {
                    ui.add_enabled(false, Button::new(DELETE_PRUNE_CONFIRM_LABEL))
                        .on_disabled_hover_text(READ_ONLY_RECORDING_HISTORY_HOVER);
                }
                if ui.button(dismiss_label).clicked() {
                    action = Some(PruneDialogAction::Cancel);
                }
            }
            Self::Failed => {
                if ui.button("Retry").clicked() {
                    action = Some(PruneDialogAction::RequestPreview);
                }
                if ui.button(dismiss_label).clicked() {
                    action = Some(PruneDialogAction::Cancel);
                }
            }
        }
        action
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PruneDialogAction {
    Cancel,
    Delete,
    RequestPreview,
}

pub(super) const PRUNE_WINDOW_TITLE: &str = "Prune History…";

pub(super) const DELETE_PRUNE_CONFIRM_LABEL: &str = "Delete these recordings";

const DEFAULT_AGE_DAYS: u32 = 90;
const DEFAULT_SIZE_LIMIT_MB: u32 = 500;
const DEFAULT_KEEP_COUNT: u32 = 10;

const AGE_DAYS_RANGE: RangeInclusive<u32> = 1..=3_650;
const SIZE_LIMIT_MB_RANGE: RangeInclusive<u32> = 1..=100_000;
const KEEP_COUNT_RANGE: RangeInclusive<u32> = 1..=10_000;

const PRUNE_WINDOW_DEFAULT_WIDTH: f32 = 420.0;
const SECTION_SPACING: f32 = 4.0;

const SECONDS_PER_DAY: u64 = 86_400;
const BYTES_PER_MB: u64 = gt_fmt::BYTES_PER_KB * gt_fmt::BYTES_PER_KB;

const COMPUTING_PREVIEW_LABEL: &str = "Computing prune preview";
const COMPUTING_PREVIEW_HOVER: &str = "Wait for the current preview to finish";
