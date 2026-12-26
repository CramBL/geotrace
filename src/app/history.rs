use std::cmp::Ordering;
use std::time::Instant;

use egui::{Button, Label, RichText, ScrollArea, TextEdit};
use egui_phosphor::regular::X as ICON_X;
use gt_pending_writes::WriteAccess;
use gt_store::{
    DatabaseRef, DbError, NavPointTimeRange, PruneMode, RecordingEntry, RecordingIdentityMove,
    RecordingMeta, StoredTrackSnapshot,
};
use gt_types::TravelMode;
use gt_ui_components::{ToolWindow, ToolWindowSizing};
use gt_ui_theme::buttons::SortCaret;
use gt_ui_theme::labels::LabelWithHover;
use jiff::SignedDuration;
use jiff::civil::Date;
use jiff::tz::Offset;
use strum::{EnumCount, EnumIter};

use crate::app::history::delete_recording_prompt::DeleteRecordingPrompt;
use crate::app::history::delete_shelved_prompt::DeleteShelvedTracksPrompt;
use crate::app::history::prune_dialog::PruneDialog;
use crate::app::history::selection::RecordingSelection;
use crate::app::history::shelf::ShelfState;
use crate::app::history_db::{
    DeleteReason, DeleteShelvedTracksScope, HistoryWorker, PrunePreviewRequestId,
    ShelfTrackTableRequestId,
};
use crate::app::history_list::RecordingListing;
use crate::app::history_row_opens::HistoryRowOpens;
use crate::app::keyboard_scope::{
    KeyboardAccess, LocalEscapeClaim, WindowEscapeAction, WindowKeyboardScope,
};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;
use crate::app::storage_controls;
use crate::settings::StorageSettings;

#[cfg(test)]
pub(super) use delete_recording_prompt::DELETE_RECORDING_WINDOW_TITLE;
#[cfg(test)]
pub(super) use row_actions::{
    DELETE_RECORDING_LABEL, RECORDING_ACTIONS_LABEL, RENAME_RECORDING_LABEL,
};
#[cfg(test)]
pub(super) use selection::{HISTORY_TABLE_FOCUS_ID, HISTORY_TABLE_LABEL};
#[cfg(test)]
pub(super) use table::{
    ALREADY_LOADED_HOVER, AWAITING_CHOICE_LABEL, LOADED_LABEL, OPEN_FAILED_ACCESSIBLE_PREFIX,
    OPEN_RECORDING_LABEL, OPENING_RECORDING_LABEL,
};

mod delete_recording_prompt;
mod delete_shelved_prompt;
mod prune_dialog;
mod row_actions;
mod selection;
mod shelf;
mod table;

/// The variants specify the table order before optional columns are omitted.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, EnumCount, EnumIter)]
enum SortColumn {
    Identity,
    Date,
    Duration,
    Points,
    Size,
    Logs,
}

impl SortColumn {
    /// The column's header text.
    fn title(self) -> &'static str {
        match self {
            Self::Identity => "Identity",
            Self::Date => "Date",
            Self::Duration => "Duration",
            Self::Points => "Points",
            Self::Size => "Size",
            Self::Logs => "Logs",
        }
    }

    /// The direction a first click on this column sorts in: names read best
    /// from A, while dates and magnitudes are most useful biggest-first.
    fn initial_direction(self) -> SortDirection {
        match self {
            Self::Identity => SortDirection::Ascending,
            Self::Date | Self::Duration | Self::Points | Self::Size | Self::Logs => {
                SortDirection::Descending
            }
        }
    }

    /// The header's hover hint for this column in `direction`, e.g. "newest
    /// first".
    fn order_hint(self, direction: SortDirection) -> &'static str {
        match (self, direction) {
            (Self::Identity, SortDirection::Ascending) => "A to Z",
            (Self::Identity, SortDirection::Descending) => "Z to A",
            (Self::Date, SortDirection::Ascending) => "oldest first",
            (Self::Date, SortDirection::Descending) => "newest first",
            (Self::Duration | Self::Points | Self::Size | Self::Logs, SortDirection::Ascending) => {
                "smallest first"
            }
            (
                Self::Duration | Self::Points | Self::Size | Self::Logs,
                SortDirection::Descending,
            ) => "largest first",
        }
    }

    /// Order two entries by this column's value, ascending. Identity compares
    /// on the displayed name (case-insensitively), so the order matches what
    /// the column shows.
    fn compare(self, a: &RecordingEntry, b: &RecordingEntry) -> Ordering {
        match self {
            Self::Identity => compare_identities(&a.db_ref.identity, &b.db_ref.identity),
            Self::Date => a
                .meta
                .time_range
                .map(NavPointTimeRange::start_us)
                .cmp(&b.meta.time_range.map(NavPointTimeRange::start_us)),
            Self::Duration => a
                .meta
                .time_range
                .map(NavPointTimeRange::duration_us)
                .cmp(&b.meta.time_range.map(NavPointTimeRange::duration_us)),
            Self::Points => a.meta.nav_point_count.cmp(&b.meta.nav_point_count),
            Self::Size => a.meta.gtd_size_bytes.cmp(&b.meta.gtd_size_bytes),
            Self::Logs => a.log_attachments.len().cmp(&b.log_attachments.len()),
        }
    }
}

/// Which way a [`SortColumn`]'s order runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortDirection {
    Ascending,
    Descending,
}

impl SortDirection {
    fn reversed(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }

    /// The caret drawn beside the active column's header, pointing the way the
    /// values grow down the list.
    fn caret(self) -> SortCaret {
        match self {
            Self::Ascending => SortCaret::Ascending,
            Self::Descending => SortCaret::Descending,
        }
    }
}

/// How the History list is ordered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct HistorySort {
    column: SortColumn,
    direction: SortDirection,
}

impl Default for HistorySort {
    /// Newest first, the database's own listing order.
    fn default() -> Self {
        Self {
            column: SortColumn::Date,
            direction: SortDirection::Descending,
        }
    }
}

impl HistorySort {
    /// Apply a header click: clicking the active column reverses it, clicking
    /// another switches to it in the direction that reads most naturally there.
    fn clicked(&mut self, column: SortColumn) {
        *self = if self.column == column {
            Self {
                column,
                direction: self.direction.reversed(),
            }
        } else {
            Self {
                column,
                direction: column.initial_direction(),
            }
        };
    }

    /// Order `entries` in place.
    ///
    /// Ties break on the recording's database reference, which is unique, so
    /// equal keys keep one stable order. The tie-break is independent of the
    /// chosen direction.
    fn apply(self, entries: &mut [&RecordingEntry]) {
        entries.sort_by(|a, b| {
            let by_column = match self.direction {
                SortDirection::Ascending => self.column.compare(a, b),
                SortDirection::Descending => self.column.compare(a, b).reverse(),
            };
            by_column
                .then_with(|| a.db_ref.identity.cmp(&b.db_ref.identity))
                .then_with(|| a.db_ref.group_name.cmp(&b.db_ref.group_name))
        });
    }
}

/// Compare two stored identities the way the Identity column shows them:
/// by display name, case-insensitively, without allocating a lowercased copy
/// per comparison.
fn compare_identities(a: &str, b: &str) -> Ordering {
    let a = identity_display_parts(a).0;
    let b = identity_display_parts(b).0;
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

pub struct HistoryWindow {
    pub open: bool,
    /// Identity substring filter (case-insensitive).
    filter_text: String,
    /// Minimum nav-point count filter (empty = no filter).
    filter_min_points: String,
    /// Maximum nav-point count filter (empty = no filter).
    filter_max_points: String,
    /// Start-date lower bound in `YYYY-MM-DD` (empty = no filter).
    filter_date_from: String,
    /// Start-date upper bound in `YYYY-MM-DD`, inclusive (empty = no filter).
    filter_date_to: String,
    prune: PruneDialog,
    delete_recording_prompt: DeleteRecordingPrompt,
    delete_shelved_prompt: DeleteShelvedTracksPrompt,
    /// In-progress inline identity rename, if any.
    rename: Option<RenameEdit>,
    selection: RecordingSelection,
    shelf: ShelfState,
    /// Which column the list is ordered by, and which way.
    sort: HistorySort,
    /// Height the separator and the stats footer took below the listing on the
    /// previous frame, reserved out of the room the listing may claim. The
    /// stats line's wrap point and the presence of the database-path line are
    /// known only once they are drawn. `None` before the first of those
    /// frames.
    footer_height_last_frame: Option<f32>,
    listing_viewport_rect_last_frame: Option<egui::Rect>,
    was_open_last_frame: bool,
    keyboard_scope: WindowKeyboardScope,
}

/// What the app hands the History window on the frame it draws.
pub struct HistoryWindowFrame<'a> {
    /// The frame's instant, which the delete-shelved confirmation counts its
    /// own close down against.
    pub now: Instant,
    pub worker: &'a HistoryWorker,
    pub listing: RecordingListing<'a>,
    /// The content fingerprints of the files loaded in the app, which is what
    /// disables re-opening a recording that is already open.
    pub loaded_metas: &'a [RecordingMeta],
    pub row_opens: &'a HistoryRowOpens,
    pub storage: &'a mut StorageSettings,
    /// Whether the startup open of the databases is still running, which is
    /// what the window shows its "opening" notice for.
    pub databases_opening: bool,
    pub write_access: WriteAccess,
    pub(super) keyboard_access: KeyboardAccess,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum HistoryWindowAction {
    OpenRecording(DatabaseRef),
    RetryListing,
}

#[derive(Clone, Copy)]
enum ListingActivity<'a> {
    Idle,
    RefreshFailed(&'a str),
    Refreshing,
}

#[derive(Clone, Copy)]
enum ListingFailureKind {
    Initial,
    Refresh,
}

impl ListingFailureKind {
    fn ui(self, ui: &mut egui::Ui, message: &str) -> Option<HistoryWindowAction> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("{}: {message}", self.prefix()))
                    .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
            );
            if ui
                .button(RETRY_LABEL)
                .on_hover_text(RETRY_HISTORY_HOVER)
                .clicked()
            {
                action = Some(HistoryWindowAction::RetryListing);
            }
        });
        action
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Initial => "Failed to load history",
            Self::Refresh => "Failed to refresh history",
        }
    }
}

/// State for the inline identity-rename editor on one History row.
struct RenameEdit {
    /// The current (old) identity of the row being edited - identifies the row.
    identity: String,
    /// The editable buffer, seeded with the identity's display form.
    buffer: String,
}

impl HistoryWindow {
    pub(super) fn window_id() -> egui::Id {
        egui::Id::unique(Some(HISTORY_WINDOW_TITLE))
    }

    pub fn new() -> Self {
        Self {
            open: false,
            filter_text: String::new(),
            filter_min_points: String::new(),
            filter_max_points: String::new(),
            filter_date_from: String::new(),
            filter_date_to: String::new(),
            prune: PruneDialog::new(),
            delete_recording_prompt: DeleteRecordingPrompt::default(),
            delete_shelved_prompt: DeleteShelvedTracksPrompt::default(),
            rename: None,
            selection: RecordingSelection::default(),
            shelf: ShelfState::default(),
            sort: HistorySort::default(),
            footer_height_last_frame: None,
            listing_viewport_rect_last_frame: None,
            was_open_last_frame: false,
            keyboard_scope: WindowKeyboardScope::default(),
        }
    }

    fn any_filter_active(&self) -> bool {
        !self.filter_text.is_empty()
            || !self.filter_min_points.is_empty()
            || !self.filter_max_points.is_empty()
            || !self.filter_date_from.is_empty()
            || !self.filter_date_to.is_empty()
    }

    pub(super) fn invalidate_shelf_track_table(&mut self) {
        self.shelf.invalidate();
    }

    pub(super) fn reset_shelf(&mut self) {
        self.shelf.close();
    }

    /// Clears the listing's filters to show the recording's row.
    pub fn open_shelf(&mut self, recording: DatabaseRef) {
        self.filter_text.clear();
        self.filter_min_points.clear();
        self.filter_max_points.clear();
        self.filter_date_from.clear();
        self.filter_date_to.clear();
        self.open = true;
        self.shelf.open(recording);
    }

    pub(super) fn apply_identity_moves(&mut self, moves: &[RecordingIdentityMove]) {
        self.selection.apply_identity_moves(moves);
    }

    pub(super) fn reconcile_listing(&mut self, entries: &[RecordingEntry]) {
        self.shelf.reconcile_with_listing(entries);
        self.delete_recording_prompt.reconcile_listing(entries);
        self.selection.reconcile_listing(entries);
        if let Some(rename) = &self.rename
            && !entries
                .iter()
                .any(|entry| entry.db_ref.identity == rename.identity)
        {
            self.rename = None;
        }
    }

    pub fn set_shelf_track_table(
        &mut self,
        request: ShelfTrackTableRequestId,
        db_ref: &DatabaseRef,
        tracks: Result<StoredTrackSnapshot, DbError>,
    ) {
        self.shelf.apply_track_table(request, db_ref, tracks);
    }

    pub fn apply_prune_preview(
        &mut self,
        request: PrunePreviewRequestId,
        mode: PruneMode,
        result: Result<Vec<DatabaseRef>, DbError>,
    ) {
        self.prune.apply_preview(request, mode, result);
    }

    pub(super) fn reset_closed(&mut self) {
        self.keyboard_scope
            .reset_closed(&mut self.was_open_last_frame);
        self.selection.clear_pending_scroll();
        self.listing_viewport_rect_last_frame = None;
        self.prune.close();
        self.delete_recording_prompt.close();
    }

    #[must_use]
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        HistoryWindowFrame {
            now,
            worker,
            listing,
            loaded_metas,
            row_opens,
            storage,
            databases_opening,
            write_access,
            keyboard_access,
        }: HistoryWindowFrame<'_>,
    ) -> Option<HistoryWindowAction> {
        if !self.open {
            self.reset_closed();
            return None;
        }
        let escape_guard = self
            .keyboard_scope
            .begin_window_frame(ctx, &mut self.was_open_last_frame);
        let rename_was_open = self.rename.is_some();
        let prune_was_open = self.prune.is_open();
        let delete_recording_was_open = self.delete_recording_prompt.is_up();
        let delete_shelved_was_open = self.delete_shelved_prompt.is_up();

        // Show Prune dialog (a separate window).
        self.prune.show(ctx, worker, keyboard_access);

        let ready_entries: Option<&[RecordingEntry]> = match listing {
            RecordingListing::Ready { entries, .. } => Some(entries),
            RecordingListing::Failed { .. }
            | RecordingListing::Pending
            | RecordingListing::RefreshFailed { .. }
            | RecordingListing::Refreshing { .. } => None,
        };

        let mut open = self.open;
        let mut action = None;

        let window = ToolWindow {
            id: Self::window_id(),
            title: HISTORY_WINDOW_TITLE,
            viewport: ctx.content_rect(),
            sizing: HISTORY_WINDOW_SIZING,
            movable: true,
            resizable: true,
        }
        .show_ui(ctx, &mut open, None, |ui| {
            if databases_opening {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(OPENING_RECORDINGS_DATABASE);
                });
                return;
            }
            if !worker.available() {
                ui.label(
                    RichText::new("History database is unavailable.")
                        .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                );
                return;
            }

            let (entries, entries_revision, activity) = match listing {
                RecordingListing::Pending => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(LOADING_HISTORY_LABEL);
                    });
                    return;
                }
                RecordingListing::Failed { message } => {
                    action = ListingFailureKind::Initial.ui(ui, message);
                    return;
                }
                RecordingListing::Ready { revision, entries } => {
                    (entries.as_ref(), revision, ListingActivity::Idle)
                }
                RecordingListing::Refreshing { revision, entries } => {
                    (entries.as_ref(), revision, ListingActivity::Refreshing)
                }
                RecordingListing::RefreshFailed {
                    revision,
                    entries,
                    message,
                } => (
                    entries.as_ref(),
                    revision,
                    ListingActivity::RefreshFailed(message),
                ),
            };
            let shelved_track_count = entries.iter().map(|entry| entry.shelved_tracks).sum();

            let filter_active = self.any_filter_active();

            self.toolbar_ui(
                ui,
                storage,
                write_access,
                entries,
                shelved_track_count,
                filter_active,
            );

            if let ListingActivity::RefreshFailed(message) = activity {
                action = ListingFailureKind::Refresh.ui(ui, message);
                ui.add_space(SECTION_SPACING);
            }

            let filter_identity = self.filter_text.to_lowercase();
            let filter_min_points: Option<u64> = self.filter_min_points.parse().ok();
            let filter_max_points: Option<u64> = self.filter_max_points.parse().ok();
            let filter_from_us = date_to_start_us(&self.filter_date_from);
            let filter_to_us = date_to_end_us(&self.filter_date_to);

            let mut visible: Vec<&RecordingEntry> = entries
                .iter()
                .filter(|e| {
                    if !filter_identity.is_empty()
                        && !e
                            .db_ref
                            .identity
                            .to_lowercase()
                            .contains(filter_identity.as_str())
                    {
                        return false;
                    }
                    if filter_min_points.is_some_and(|min| e.meta.nav_point_count < min) {
                        return false;
                    }
                    if filter_max_points.is_some_and(|max| e.meta.nav_point_count > max) {
                        return false;
                    }
                    let started_at = e.meta.time_range.map(NavPointTimeRange::start_us);
                    if filter_from_us
                        .is_some_and(|from| started_at.is_none_or(|start| start < from))
                    {
                        return false;
                    }
                    if filter_to_us.is_some_and(|to| started_at.is_none_or(|start| start > to)) {
                        return false;
                    }
                    true
                })
                .collect();
            self.sort.apply(&mut visible);

            if entries.is_empty() {
                if matches!(activity, ListingActivity::Refreshing) {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak(REFRESHING_LABEL);
                    });
                }
                ui.centered_and_justified(|ui| {
                    ui.label("No recordings in history yet");
                });
                return;
            }

            let footer_room = self.footer_height_last_frame.unwrap_or_else(|| {
                FOOTER_LINES_BEFORE_IT_IS_DRAWN * ui.text_style_height(&egui::TextStyle::Body)
            });
            let max_listing_height = (ui.available_height() - footer_room).max(MIN_LISTING_HEIGHT);

            let listing_keyboard_enabled = keyboard_access.available(ctx)
                && !prune_was_open
                && !delete_recording_was_open
                && !delete_shelved_was_open
                && !self.prune.is_open()
                && !self.delete_recording_prompt.is_up()
                && !self.delete_shelved_prompt.is_up()
                && self.rename.is_none()
                && !ctx.text_edit_focused();

            let mut shelf_raised_the_delete = None;
            let mut delete_recording_requested = None;
            let mut open_requested = None;
            ScrollArea::horizontal()
                .id_salt("history_listing")
                .show(ui, |ui| {
                    table::history_table(
                        ui,
                        table::HistoryTable {
                            max_listing_height,
                            visible: &visible,
                            entries,
                            entries_revision,
                            loaded_metas,
                            row_opens,
                            worker,
                            rename: &mut self.rename,
                            selection: &mut self.selection,
                            listing_viewport_rect_last_frame: &mut self
                                .listing_viewport_rect_last_frame,
                            listing_keyboard_enabled,
                            shelf: &mut self.shelf,
                            shelf_raised_the_delete: &mut shelf_raised_the_delete,
                            delete_recording_requested: &mut delete_recording_requested,
                            open_requested: &mut open_requested,
                            sort: &mut self.sort,
                            write_access,
                        },
                    );
                });
            if let Some(recording) = open_requested {
                action = Some(HistoryWindowAction::OpenRecording(recording));
            }
            if let Some(recording) = shelf_raised_the_delete {
                self.delete_shelved_prompt
                    .open(DeleteShelvedTracksScope::OneRecording(recording), entries);
            }
            if let Some(target) = delete_recording_requested {
                self.delete_recording_prompt.open(target, write_access);
            }
            let listing_bottom = ui.min_rect().bottom();

            ui.separator();
            // Footer totals include recordings excluded by the active filters.
            let stored_count = entries.len();
            let total_size: u64 = entries.iter().map(|e| e.meta.gtd_size_bytes).sum();
            ui.horizontal_wrapped(|ui| {
                let rec_label = gt_fmt::pluralize(stored_count, "recording", "recordings");
                ui.label(format!(
                    "{stored_count} {rec_label} - {}",
                    gt_fmt::format_bytes(total_size)
                ));
                if filter_active && visible.len() != stored_count {
                    ui.weak(format!("({} shown)", visible.len()));
                }
                if shelved_track_count > 0 {
                    let track_label = gt_fmt::pluralize(shelved_track_count, "track", "tracks");
                    ui.weak(format!("- {shelved_track_count} shelved {track_label}"));
                }
                if matches!(activity, ListingActivity::Refreshing) {
                    ui.spinner();
                    ui.weak(REFRESHING_LABEL);
                }
            });
            if let Some(path) = worker.path() {
                ui.add(
                    Label::new(RichText::new(path.display().to_string()).weak())
                        .truncate()
                        .selectable(true),
                );
            }

            self.footer_height_last_frame = Some(ui.min_rect().bottom() - listing_bottom);
        });

        if let Some(scope) = self.delete_shelved_prompt.show(ctx, now, ready_entries) {
            worker.delete_shelved_tracks(scope);
        }
        if let Some(target) = self
            .delete_recording_prompt
            .show(ctx, ready_entries, write_access)
        {
            worker.delete_recordings(vec![target], DeleteReason::Manual);
        }

        let child_dialog_closed = (prune_was_open && !self.prune.is_open())
            || (delete_recording_was_open && !self.delete_recording_prompt.is_up())
            || (delete_shelved_was_open && !self.delete_shelved_prompt.is_up());
        if child_dialog_closed {
            self.keyboard_scope.activate();
        }

        if let Some(window) = &window
            && self.keyboard_scope.finish_window_escape(
                ctx,
                window.response.layer_id,
                keyboard_access,
                escape_guard,
                LocalEscapeClaim {
                    child_dialog: prune_was_open
                        || delete_recording_was_open
                        || delete_shelved_was_open,
                    local_editor: rename_was_open,
                },
            ) == WindowEscapeAction::CloseWindow
        {
            open = false;
        }

        self.open = open;
        if !self.open {
            self.reset_closed();
        }
        action
    }

    #[cfg(test)]
    pub(super) fn selected_recording(&self) -> Option<&DatabaseRef> {
        self.selection.selected()
    }

    pub(super) fn has_open_dialog(&self) -> bool {
        self.open
            && (self.prune.is_open()
                || self.delete_recording_prompt.is_up()
                || self.delete_shelved_prompt.is_up())
    }

    /// The toolbar above the listing: the identity filter and the actions on
    /// the stored recordings, the point and date filters, and the auto-prune
    /// settings.
    ///
    /// Scrolls sideways when the window is narrower than its controls.
    fn toolbar_ui(
        &mut self,
        ui: &mut egui::Ui,
        storage: &mut StorageSettings,
        write_access: WriteAccess,
        entries: &[RecordingEntry],
        shelved_track_count: usize,
        filter_active: bool,
    ) {
        ScrollArea::horizontal()
            .id_salt("history_toolbar")
            .show(ui, |ui| {
                // Toolbar row: identity filter on the left, actions on the
                // right. The right-side controls are laid out right-to-left so
                // they claim their width first. The filter field then fills only
                // the space between the label and them. Adding the field in the
                // outer left-to-right layout instead lets it grow into the
                // right-side controls and overlap them once the window narrows.
                ui.horizontal(|ui| {
                    LabelWithHover::underlined_term(RichText::new("Identity"))
                        .explanation_ui(ui, crate::terms::IDENTITY);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let delete_shelved_label = if shelved_track_count > 0 {
                            format!("Delete shelved data ({shelved_track_count})…")
                        } else {
                            "Delete shelved data…".to_owned()
                        };
                        let writes_recordings = write_access.allows_writing();
                        let delete_shelved = ui
                        .add_enabled(
                            shelved_track_count > 0 && writes_recordings,
                            Button::new(delete_shelved_label),
                        )
                        .on_hover_text(
                            "Permanently delete every shelved track from the original recordings",
                        )
                        .on_disabled_hover_text(if writes_recordings {
                            "No shelved tracks to delete"
                        } else {
                            READ_ONLY_RECORDING_HISTORY_HOVER
                        });
                        if delete_shelved.clicked() {
                            self.delete_shelved_prompt
                                .open(DeleteShelvedTracksScope::EveryRecording, entries);
                        }
                        if ui
                            .add_enabled(writes_recordings, Button::new("Prune…"))
                            .on_hover_text("Delete stored recordings by age, total size or count")
                            .on_disabled_hover_text(READ_ONLY_RECORDING_HISTORY_HOVER)
                            .clicked()
                        {
                            self.prune.open();
                        }
                        storage_controls::show_auto_store_checkbox(ui, storage, write_access);
                        ui.add(
                            TextEdit::singleline(&mut self.filter_text)
                                .desired_width(ui.available_width()),
                        )
                        .accessible_name("Filter recordings");
                    });
                });

                // Advanced filter row: points + date range. Wraps onto a
                // second line, keeping the window's width.
                ui.horizontal_wrapped(|ui| {
                    ui.label("Points ≥");
                    ui.add(TextEdit::singleline(&mut self.filter_min_points).desired_width(60.0))
                        .accessible_name("Minimum point count");
                    ui.label("≤");
                    ui.add(TextEdit::singleline(&mut self.filter_max_points).desired_width(60.0))
                        .accessible_name("Maximum point count");
                    ui.separator();
                    ui.label("Date");
                    ui.add(
                        TextEdit::singleline(&mut self.filter_date_from)
                            .desired_width(90.0)
                            .hint_text("YYYY-MM-DD"),
                    );
                    ui.label("–");
                    ui.add(
                        TextEdit::singleline(&mut self.filter_date_to)
                            .desired_width(90.0)
                            .hint_text("YYYY-MM-DD"),
                    );
                    if filter_active && ui.small_button(ICON_X).clicked() {
                        self.filter_text.clear();
                        self.filter_min_points.clear();
                        self.filter_max_points.clear();
                        self.filter_date_from.clear();
                        self.filter_date_to.clear();
                    }
                });

                // Auto-prune settings - separated because this is a persistent
                // setting, not a filter or list entry.
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    storage_controls::show_auto_prune_limit(ui, storage, write_access);
                    ui.separator();
                    storage_controls::show_auto_prune_confirm_checkbox(ui, storage, write_access);
                });
                ui.add_space(4.0);
            });
    }
}

fn identity_display_parts(identity: &str) -> (&str, bool) {
    gt_loaded_files::display_identity(identity)
}

/// Display form of a History entry's raw travel-mode wire value (the DB stores
/// the `meta_travel_mode` attribute verbatim): known modes get their human
/// spelling, unknown wire values pass through verbatim.
fn travel_mode_display(wire: &str) -> String {
    TravelMode::from_wire(wire).display_name().to_owned()
}

fn format_duration(dur: SignedDuration) -> String {
    let total_secs = dur.as_secs().max(0);
    let d = total_secs / 86400;
    let h = (total_secs % 86400) / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// Parse a `YYYY-MM-DD` string into microseconds-since-epoch at the start of that day (UTC).
/// Returns `None` if the string is empty or not a valid date.
fn date_to_start_us(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let date = Date::strptime("%Y-%m-%d", s).ok()?;
    let ts = Offset::UTC.to_timestamp(date.at(0, 0, 0, 0)).ok()?;
    Some(ts.as_microsecond())
}

/// Parse a `YYYY-MM-DD` string into microseconds-since-epoch at the end of that day (UTC),
/// so the "to" bound is inclusive.
/// Returns `None` if the string is empty or not a valid date.
fn date_to_end_us(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let date = Date::strptime("%Y-%m-%d", s).ok()?;
    let ts = Offset::UTC.to_timestamp(date.at(23, 59, 59, 0)).ok()?;
    Some(ts.as_microsecond())
}

/// Shown in place of the list while the startup open runs: the database is
/// not unavailable, it is not open yet.
pub(in crate::app) const OPENING_RECORDINGS_DATABASE: &str = "Opening the recordings database";

/// What a permanent delete of stored recordings costs, and what it leaves
/// alone. Shared by the prune dialog, the auto-prune prompt and the
/// delete-shelved confirmation.
pub(super) const DESTRUCTIVE_DELETE_HOVER: &str =
    "This cannot be undone. The original source files are unaffected.";

pub(super) const REFRESHING_LABEL: &str = "Refreshing";
pub(in crate::app) const RETRY_LABEL: &str = "Retry";

pub(super) const LOADING_HISTORY_LABEL: &str = "Loading history";
const RETRY_HISTORY_HOVER: &str = "Reload the recording list from history";
const SECTION_SPACING: f32 = 4.0;

const HISTORY_WINDOW_TITLE: &str = "History";
const HISTORY_WINDOW_SIZING: ToolWindowSizing = ToolWindowSizing {
    preferred_fraction: egui::vec2(0.8, 0.6),
    minimum_size: egui::vec2(640.0, 160.0),
    maximum_fraction: egui::vec2(0.9, 0.9),
};

/// Floor on the listing's height, so a very short screen still shows part of
/// the list.
const MIN_LISTING_HEIGHT: f32 = 100.0;

/// Lines of body text the listing keeps for the footer before the footer has
/// been drawn once, which is more than its rule, its stats line and the
/// database path take. A first frame that kept too little would put the
/// content past the window's bottom edge, and egui grows the window by the
/// difference and never back.
const FOOTER_LINES_BEFORE_IT_IS_DRAWN: f32 = 4.0;

#[cfg(test)]
mod tests;
