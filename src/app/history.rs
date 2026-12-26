use std::cmp::Ordering;
use std::time::Instant;

use egui::{
    Align, Button, FocusDirection, Key, Layout, Modifiers, Popup, RichText, Role, ScrollArea,
    WidgetInfo,
};
use egui_phosphor::regular::{
    FUNNEL as ICON_FUNNEL, FUNNEL_X as ICON_FUNNEL_X, MAGNIFYING_GLASS as ICON_MAGNIFYING_GLASS,
    SORT_ASCENDING as ICON_SORT_ASCENDING, SORT_DESCENDING as ICON_SORT_DESCENDING,
};
use gt_pending_writes::WriteAccess;
use gt_store::{
    DatabaseRef, DbError, NavPointTimeRange, PruneMode, RecordingEntry, RecordingMeta,
    StoredTrackTableSummary,
};
use gt_ui_components::{ToolWindow, ToolWindowSizing};
use gt_ui_theme::MIDDLE_DOT;
use gt_ui_theme::buttons::SortCaret;
use jiff::SignedDuration;
use strum::{EnumCount, EnumIter};

use crate::app::history::delete_recording_prompt::{DeleteRecordingPrompt, DeleteRecordingTarget};
use crate::app::history::delete_shelved_prompt::DeleteShelvedTracksPrompt;
use crate::app::history::details_dialog::{
    DetailsAction, RecordingDetailsDialog, RecordingDetailsFrame,
};
use crate::app::history::filters::{ActiveFilterSummary, HistoryFilters};
use crate::app::history::pending_deletes::{
    DELETING_SHELVED_TRACKS_LABEL, PendingHistoryDeletes, RecordingDeleteState,
};
use crate::app::history::presentation::{ListingPresentationCache, PresentedRecording};
use crate::app::history::prune_dialog::{PruneDialog, PruneDialogFrame};
use crate::app::history::rename_identity_dialog::{
    RenameDialogOutcome, RenameIdentityDialog, RenameIdentityFrame,
};
use crate::app::history::selection::{ListingFocusScope, RecordingSelection};
use crate::app::history::shelf::ShelfState;
use crate::app::history::toolbar::{HistoryToolbar, ToolbarAction};
use crate::app::history_db::{
    DeleteReason, DeleteRecordingsRequestId, DeleteShelvedTracksRequestId,
    DeleteShelvedTracksScope, HistoryWorker, IdentityRenameTargets, PrunePreviewRequestId,
    RenameIdentityRequestId, ShelfTrackTableRequestId, TrackShelveRequestId,
    UNAVAILABLE_DATABASE_MESSAGE,
};
use crate::app::history_list::RecordingListing;
use crate::app::history_row_opens::HistoryRowOpens;
use crate::app::keyboard_scope::{
    EscapeDismissalGuard, KeyboardAccess, LocalEscapeClaim, WindowEscapeAction, WindowKeyboardScope,
};
use crate::settings::StorageSettings;

pub(super) use pending_deletes::DeleteOutcome;
pub(super) use presentation::NamedRecording;

#[cfg(test)]
pub(super) use delete_recording_prompt::{
    DELETE_RECORDING_CONFIRM_LABEL, DELETE_RECORDING_WINDOW_TITLE,
};
#[cfg(test)]
pub(super) use delete_shelved_prompt::{DELETE_SHELVED_TRACKS_LABEL, DELETE_SHELVED_WINDOW_TITLE};
#[cfg(test)]
pub(super) use details_dialog::RECORDING_DETAILS_WINDOW_TITLE;
#[cfg(test)]
pub(super) use pending_deletes::{
    DELETING_RECORDING_DISABLED_HOVER, DELETING_RECORDING_LABEL, DELETING_SHELVED_TRACKS_HOVER,
    DELETING_SHELVED_TRACKS_LABEL as PENDING_DELETE_SHELVED_LABEL,
};
#[cfg(test)]
pub(super) use prune_dialog::{DELETE_PRUNE_CONFIRM_LABEL, PRUNE_WINDOW_TITLE};
#[cfg(test)]
pub(super) use rename_identity_dialog::{NEW_IDENTITY_FIELD_LABEL, RENAME_IDENTITY_WINDOW_TITLE};
#[cfg(test)]
pub(super) use row_actions::{
    DELETE_RECORDING_LABEL, DETAILS_LABEL, RECORDING_ACTIONS_LABEL, RENAME_IDENTITY_LABEL,
};
#[cfg(test)]
pub(super) use selection::{HISTORY_TABLE_FOCUS_ID, HISTORY_TABLE_LABEL};
#[cfg(test)]
pub(super) use shelf_ui::{
    DELETE_SHELVED_TRACKS_ACTION_LABEL, SHOW_SHELVED_TRACKS_LABEL, UNSHELVE_ALL_LABEL,
    UNSHELVE_LABEL,
};
#[cfg(test)]
pub(super) use table::{
    ALREADY_LOADED_HOVER, AWAITING_CHOICE_LABEL, LOADED_LABEL, OPEN_FAILED_ACCESSIBLE_PREFIX,
    OPEN_RECORDING_LABEL, OPENING_RECORDING_LABEL, retry_open_hover,
};
#[cfg(test)]
pub(super) use toolbar::{
    CLEAR_RANGE_FILTERS_LABEL, CLEAR_SEARCH_LABEL, DATE_FROM_LABEL, DATE_FROM_PICKER_LABEL,
    DATE_TO_LABEL, DATE_TO_PICKER_LABEL, FILTERS_LABEL, MAX_POINTS_LABEL, MIN_POINTS_LABEL,
    NO_RECORDINGS_TO_FILTER_HOVER, PRUNE_LABEL, READ_ONLY_STATUS_LABEL, SEARCH_RECORDINGS_LABEL,
    SORT_BY_LABEL, SORT_DIRECTION_LABEL, STORAGE_SETTINGS_LABEL,
};

mod delete_recording_prompt;
mod delete_shelved_prompt;
mod details_dialog;
mod filters;
mod pending_deletes;
mod presentation;
mod prune_dialog;
mod rename_identity_dialog;
mod row_actions;
mod selection;
mod shelf;
mod shelf_ui;
mod table;
mod toolbar;

/// The variants specify the table order before optional columns are omitted.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, EnumCount, EnumIter)]
enum SortColumn {
    Recording,
    Started,
    Duration,
    Points,
    Size,
    Logs,
}

impl SortColumn {
    fn title(self) -> &'static str {
        match self {
            Self::Recording => "Recording",
            Self::Started => "Started UTC",
            Self::Duration => "Duration",
            Self::Points => "Points",
            Self::Size => "Size",
            Self::Logs => "Logs",
        }
    }

    fn cell_layout(self) -> egui::Layout {
        match self {
            Self::Duration | Self::Logs | Self::Points | Self::Size => {
                egui::Layout::right_to_left(egui::Align::Center)
            }
            Self::Recording | Self::Started => egui::Layout::left_to_right(egui::Align::Center),
        }
    }

    fn initial_direction(self) -> SortDirection {
        match self {
            Self::Recording => SortDirection::Ascending,
            Self::Started | Self::Duration | Self::Points | Self::Size | Self::Logs => {
                SortDirection::Descending
            }
        }
    }

    fn order_hint(self, direction: SortDirection) -> &'static str {
        match (self, direction) {
            (Self::Recording, SortDirection::Ascending) => "A to Z",
            (Self::Recording, SortDirection::Descending) => "Z to A",
            (Self::Started, SortDirection::Ascending) => "oldest first",
            (Self::Started, SortDirection::Descending) => "newest first",
            (Self::Duration | Self::Points | Self::Size | Self::Logs, SortDirection::Ascending) => {
                "smallest first"
            }
            (
                Self::Duration | Self::Points | Self::Size | Self::Logs,
                SortDirection::Descending,
            ) => "largest first",
        }
    }

    fn compare(self, a: PresentedRecording<'_>, b: PresentedRecording<'_>) -> Ordering {
        match self {
            Self::Recording => a
                .presentation
                .primary_sort_key()
                .cmp(b.presentation.primary_sort_key()),
            Self::Started => a
                .entry
                .meta
                .time_range
                .map(NavPointTimeRange::start_us)
                .cmp(&b.entry.meta.time_range.map(NavPointTimeRange::start_us)),
            Self::Duration => a
                .entry
                .meta
                .time_range
                .map(NavPointTimeRange::duration_us)
                .cmp(&b.entry.meta.time_range.map(NavPointTimeRange::duration_us)),
            Self::Points => a
                .entry
                .meta
                .nav_point_count
                .cmp(&b.entry.meta.nav_point_count),
            Self::Size => a
                .entry
                .meta
                .gtd_size_bytes
                .cmp(&b.entry.meta.gtd_size_bytes),
            Self::Logs => a
                .entry
                .log_attachments
                .len()
                .cmp(&b.entry.log_attachments.len()),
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

    fn caret(self) -> SortCaret {
        match self {
            Self::Ascending => SortCaret::Ascending,
            Self::Descending => SortCaret::Descending,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Ascending => ICON_SORT_ASCENDING,
            Self::Descending => ICON_SORT_DESCENDING,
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
            column: SortColumn::Started,
            direction: SortDirection::Descending,
        }
    }
}

impl HistorySort {
    fn clicked(&mut self, column: SortColumn) {
        if self.column == column {
            self.toggle_direction();
        } else {
            self.select_column(column);
        }
    }

    fn select_column(&mut self, column: SortColumn) {
        if self.column != column {
            self.column = column;
            self.direction = column.initial_direction();
        }
    }

    fn toggle_direction(&mut self) {
        self.direction = self.direction.reversed();
    }

    /// Ties break on the recording's unique [`DatabaseRef`], independent of direction.
    fn apply(self, entries: &mut [PresentedRecording<'_>]) {
        entries.sort_by(|a, b| {
            let by_column = match self.direction {
                SortDirection::Ascending => self.column.compare(*a, *b),
                SortDirection::Descending => self.column.compare(*a, *b).reverse(),
            };
            by_column
                .then_with(|| a.entry.db_ref.identity.cmp(&b.entry.db_ref.identity))
                .then_with(|| a.entry.db_ref.group_name.cmp(&b.entry.db_ref.group_name))
        });
    }
}

pub struct HistoryWindow {
    pub open: bool,
    filters: HistoryFilters,
    prune: PruneDialog,
    delete_recording_prompt: DeleteRecordingPrompt,
    delete_shelved_prompt: DeleteShelvedTracksPrompt,
    details_dialog: RecordingDetailsDialog,
    rename_identity_dialog: RenameIdentityDialog,
    return_focus_to_listing: bool,
    presentations: ListingPresentationCache,
    selection: RecordingSelection,
    shelf: ShelfState,
    pending_deletes: PendingHistoryDeletes,
    /// Which column the list is ordered by, and which way.
    sort: HistorySort,
    /// Height the separator and the stats footer took below the listing on the
    /// previous frame, reserved out of the room the listing may claim. The
    /// stats line's wrap point is known only once it is drawn. `None` before
    /// the first of those frames.
    footer_height_last_frame: Option<f32>,
    listing_viewport_rect_last_frame: Option<egui::Rect>,
    toolbar_popover_open_last_frame: bool,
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
    DeleteFailed(String),
    OpenRecording(DatabaseRef),
    RetryListing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ChildModalState {
    Clear,
    Other,
    Prune,
}

impl ChildModalState {
    pub(super) fn blocks_prune(self) -> bool {
        matches!(self, Self::Other)
    }

    pub(super) fn is_open(self) -> bool {
        !matches!(self, Self::Clear)
    }

    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Other, _) | (_, Self::Other) => Self::Other,
            (Self::Prune, _) | (_, Self::Prune) => Self::Prune,
            (Self::Clear, Self::Clear) => Self::Clear,
        }
    }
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

impl HistoryWindow {
    pub(super) fn window_id() -> egui::Id {
        egui::Id::unique(Some(HISTORY_WINDOW_TITLE))
    }

    pub fn new() -> Self {
        Self {
            open: false,
            filters: HistoryFilters::default(),
            prune: PruneDialog::new(),
            delete_recording_prompt: DeleteRecordingPrompt::default(),
            delete_shelved_prompt: DeleteShelvedTracksPrompt::default(),
            details_dialog: RecordingDetailsDialog::default(),
            rename_identity_dialog: RenameIdentityDialog::default(),
            return_focus_to_listing: false,
            presentations: ListingPresentationCache::default(),
            selection: RecordingSelection::default(),
            shelf: ShelfState::default(),
            pending_deletes: PendingHistoryDeletes::default(),
            sort: HistorySort::default(),
            footer_height_last_frame: None,
            listing_viewport_rect_last_frame: None,
            toolbar_popover_open_last_frame: false,
            was_open_last_frame: false,
            keyboard_scope: WindowKeyboardScope::default(),
        }
    }

    pub(super) fn invalidate_shelf_track_table(&mut self) {
        self.shelf.invalidate();
    }

    pub(super) fn reset_shelf(&mut self) {
        self.shelf.close();
    }

    /// Clears the listing's filters and reveals the recording's row with its shelf open.
    pub fn open_shelf(&mut self, recording: DatabaseRef) {
        self.filters.clear_all();
        self.open = true;
        self.selection.reveal(recording.clone());
        self.shelf.open(recording);
    }

    pub(super) fn apply_identity_rename(&mut self, targets: IdentityRenameTargets<'_>) {
        self.selection.apply_identity_rename(targets);
        self.shelf.apply_identity_rename(targets);
        self.pending_deletes.apply_identity_rename(targets);
        self.delete_shelved_prompt.apply_identity_rename(targets);
        self.details_dialog.apply_identity_rename(targets);
        self.prune.apply_identity_rename();
    }

    pub(super) fn start_recording_delete(
        &mut self,
        worker: &HistoryWorker,
        refs: Vec<DatabaseRef>,
        reason: DeleteReason,
    ) -> Result<(), String> {
        self.pending_deletes
            .start_recordings_delete(worker, refs, reason)
            .map(|_| ())
    }

    pub(super) fn finish_recording_delete(
        &mut self,
        request: DeleteRecordingsRequestId,
        outcome: DeleteOutcome,
    ) {
        self.pending_deletes
            .finish_recordings_delete(request, outcome);
    }

    pub(super) fn finish_shelved_tracks_delete(
        &mut self,
        request: DeleteShelvedTracksRequestId,
        outcome: DeleteOutcome,
    ) {
        self.pending_deletes
            .finish_shelved_tracks_delete(request, outcome);
    }

    pub(super) fn reset_pending_deletes(&mut self) {
        self.pending_deletes.reset();
    }

    pub(super) fn fail_pending_deletes(&mut self) -> bool {
        self.pending_deletes.fail_disconnected()
    }

    #[cfg(test)]
    pub(super) fn track_recording_delete_for_test(
        &mut self,
        targets: Vec<DatabaseRef>,
    ) -> DeleteRecordingsRequestId {
        self.pending_deletes.track_recordings_for_test(targets)
    }

    #[cfg(test)]
    pub(super) fn track_shelved_delete_for_test(
        &mut self,
        scope: DeleteShelvedTracksScope,
    ) -> DeleteShelvedTracksRequestId {
        self.pending_deletes.track_shelved_for_test(scope)
    }

    pub(super) fn finish_identity_rename(
        &mut self,
        request: RenameIdentityRequestId,
        result: Result<(), String>,
    ) {
        if self.rename_identity_dialog.finish_request(request, result) {
            if self.details_dialog.is_open() {
                self.details_dialog.reactivate_keyboard();
            } else {
                self.return_focus_to_listing = true;
            }
        }
    }

    pub(super) fn fail_pending_identity_rename(&mut self, message: String) {
        self.rename_identity_dialog.fail_pending(message);
    }

    pub(super) fn finish_shelf_unshelve(
        &mut self,
        request: TrackShelveRequestId,
        result: Result<(), String>,
    ) {
        self.shelf.finish_unshelve(request, result);
    }

    pub(super) fn fail_pending_shelf_requests(&mut self, message: &str) {
        self.shelf.fail_pending_requests(message);
    }

    pub(super) fn reconcile_listing(&mut self, entries: &[RecordingEntry]) {
        if entries.is_empty() {
            self.filters.clear_all();
        }
        self.pending_deletes.reconcile_listing();
        self.shelf.reconcile_with_listing(entries);
        self.delete_recording_prompt.reconcile_listing(entries);
        self.rename_identity_dialog.reconcile_listing(entries);
        self.details_dialog.reconcile_listing(entries);
        self.prune.reconcile_listing(entries);
        self.selection.reconcile_listing(entries);
    }

    pub fn set_shelf_track_table(
        &mut self,
        request: ShelfTrackTableRequestId,
        db_ref: &DatabaseRef,
        tracks: Result<StoredTrackTableSummary, DbError>,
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
        self.toolbar_popover_open_last_frame = false;
        self.filters.dismiss_date_pickers();
        self.prune.close();
        self.delete_recording_prompt.close();
        self.delete_shelved_prompt.close();
        self.details_dialog.close();
        self.rename_identity_dialog.close();
        self.return_focus_to_listing = false;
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
        let popup_was_open = Popup::is_any_open(ctx);
        let escape_guard = self
            .keyboard_scope
            .begin_window_frame(ctx, &mut self.was_open_last_frame);
        let rename_was_open = self.rename_identity_dialog.is_up();
        let prune_was_open = self.prune.is_open();
        let delete_recording_was_open = self.delete_recording_prompt.is_up();
        let delete_shelved_was_open = self.delete_shelved_prompt.is_up();
        let details_was_open = self.details_dialog.is_open();
        let previous_child_modal = self.active_child_modal();
        let other_child_dialog_was_open = previous_child_modal.is_open();
        let toolbar_popover_was_open = self.toolbar_popover_open_last_frame;
        let mut toolbar_popover_open = false;
        let mut has_visible_rows = false;

        let ready_entries: Option<&[RecordingEntry]> = match listing {
            RecordingListing::Ready { entries, .. } => Some(entries),
            RecordingListing::Failed { .. }
            | RecordingListing::Pending
            | RecordingListing::RefreshFailed { .. }
            | RecordingListing::Refreshing { .. } => None,
        };
        let listing_snapshot = listing.snapshot();
        let listing_entries = listing_snapshot.map(|(_, entries)| entries);
        let listing_refreshing = listing.is_refreshing();

        let mut action = None;

        if let Some(candidates) = self.prune.show(
            ctx,
            PruneDialogFrame {
                listing: listing_entries,
                worker,
                write_access,
                keyboard_access,
            },
        ) {
            if let Err(message) =
                self.start_recording_delete(worker, candidates, DeleteReason::Prune)
            {
                action = Some(HistoryWindowAction::DeleteFailed(message));
            }
            ctx.request_repaint();
        }
        let initial_child_modal = previous_child_modal.union(self.active_child_modal());
        let mut visible_affected_count = None;
        let mut details_visible_affected_count = None;
        let mut pending_modal_open = None;

        let mut open = self.open;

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
                    RichText::new(UNAVAILABLE_DATABASE_MESSAGE)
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
                    if let Some(retry) = ListingFailureKind::Initial.ui(ui, message) {
                        action = Some(retry);
                    }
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
            let prepared_columns = (!entries.is_empty())
                .then(|| table::prepare_columns(ui, entries, entries_revision));
            let has_hidden_sortable_columns = prepared_columns
                .as_ref()
                .is_some_and(table::PreparedColumns::has_hidden_sortable_columns);
            let dialog_open = self.has_open_dialog();
            let presentations = self.presentations.for_revision(entries_revision, entries);
            let can_use_history_shortcuts = keyboard_access.available(ctx)
                && !popup_was_open
                && !other_child_dialog_was_open
                && !details_was_open
                && !dialog_open
                && !entries.is_empty();
            let search_owns_keyboard = can_use_history_shortcuts
                && keyboard_access.field_owns_keyboard(ui, toolbar::search_field_id());
            let focus_search = can_use_history_shortcuts
                && self.keyboard_scope.owns_keyboard(ctx, ui.layer_id())
                && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::F));

            let toolbar_outcome = toolbar::history_toolbar(
                ui,
                HistoryToolbar {
                    filters: &mut self.filters,
                    sort: &mut self.sort,
                    storage,
                    worker,
                    write_access,
                    child_modal: initial_child_modal,
                    entries,
                    presentations,
                    shelved_track_count,
                    deleting_shelved_tracks: self.pending_deletes.has_any_shelved_delete(),
                    has_hidden_sortable_columns,
                    focus_search,
                },
            );
            toolbar_popover_open = toolbar_outcome.popover_open;
            match toolbar_outcome.action {
                Some(ToolbarAction::OpenPrune) => {
                    pending_modal_open.get_or_insert(PendingModalOpen::Prune);
                }
                Some(ToolbarAction::OpenDeleteShelved) => {
                    pending_modal_open.get_or_insert(PendingModalOpen::DeleteShelved(
                        DeleteShelvedTracksScope::EveryRecording,
                    ));
                }
                None => {}
            }

            if let ListingActivity::RefreshFailed(message) = activity {
                if let Some(retry) = ListingFailureKind::Refresh.ui(ui, message) {
                    action = Some(retry);
                }
                ui.add_space(SECTION_SPACING);
            }

            let mut visible = toolbar_outcome.visible;
            let active_filters = toolbar_outcome.active_filters;
            self.sort.apply(&mut visible);
            has_visible_rows = !visible.is_empty();

            update_listing_focus_from_toolbar(
                ctx,
                ui,
                ListingFocusUpdate {
                    visible: &visible,
                    dialog_open,
                    search_owns_keyboard,
                    return_focus_to_listing: &mut self.return_focus_to_listing,
                    selection: &mut self.selection,
                    keyboard_scope: &mut self.keyboard_scope,
                },
            );

            let Some(columns) = prepared_columns else {
                empty_history_body_ui(ui, activity);
                return;
            };

            let footer_room = self.footer_height_last_frame.unwrap_or_else(|| {
                FOOTER_LINES_BEFORE_IT_IS_DRAWN * ui.text_style_height(&egui::TextStyle::Body)
            });
            let max_listing_height = (ui.available_height() - footer_room).max(MIN_LISTING_HEIGHT);

            if visible.is_empty() {
                if let Some(clear_scope) =
                    no_matches_empty_state_ui(ui, max_listing_height, active_filters)
                {
                    clear_scope.apply(&mut self.filters);
                    ui.ctx().request_repaint();
                }
            } else {
                let listing_keyboard_enabled =
                    can_use_history_shortcuts && !ctx.text_edit_focused();

                let mut shelf_raised_the_delete = None;
                let mut delete_recording_requested = None;
                let mut details_requested = None;
                let mut rename_identity_requested = None;
                let mut open_requested = None;
                let child_modal = pending_modal_open
                    .as_ref()
                    .map_or(initial_child_modal, |pending| {
                        initial_child_modal.union(pending.child_modal_state())
                    });
                ScrollArea::horizontal()
                    .id_salt("history_listing")
                    .show(ui, |ui| {
                        table::history_table(
                            ui,
                            table::HistoryTable {
                                max_listing_height,
                                visible: &visible,
                                columns,
                                loaded_metas,
                                row_opens,
                                pending_deletes: &self.pending_deletes,
                                worker,
                                selection: &mut self.selection,
                                listing_viewport_rect_last_frame: &mut self
                                    .listing_viewport_rect_last_frame,
                                listing_keyboard_enabled,
                                has_shelved_tracks: shelved_track_count > 0,
                                shelf: &mut self.shelf,
                                shelf_raised_the_delete: &mut shelf_raised_the_delete,
                                delete_recording_requested: &mut delete_recording_requested,
                                details_requested: &mut details_requested,
                                rename_identity_requested: &mut rename_identity_requested,
                                open_requested: &mut open_requested,
                                sort: &mut self.sort,
                                write_access,
                                child_modal,
                            },
                        );
                    });
                if let Some(recording) = open_requested {
                    action = Some(HistoryWindowAction::OpenRecording(recording));
                }
                if let Some(recording) = shelf_raised_the_delete {
                    pending_modal_open.get_or_insert(PendingModalOpen::DeleteShelved(
                        DeleteShelvedTracksScope::OneRecording(recording),
                    ));
                }
                if let Some(target) = delete_recording_requested {
                    pending_modal_open.get_or_insert(PendingModalOpen::DeleteRecording(target));
                }
                if let Some(recording) = details_requested {
                    let display_name = entries
                        .iter()
                        .zip(presentations)
                        .find(|(entry, _)| entry.db_ref == recording)
                        .map_or_else(
                            || {
                                gt_loaded_files::display_identity(&recording.identity)
                                    .0
                                    .to_owned()
                            },
                            |(_, presentation)| presentation.primary_name().to_owned(),
                        );
                    self.selection.select(recording.clone());
                    self.details_dialog.open(recording, display_name);
                    ui.ctx().request_repaint();
                }
                if let Some(recording) = rename_identity_requested {
                    let visible_for_source =
                        count_visible_for_identity(&visible, &recording.identity);
                    pending_modal_open.get_or_insert(PendingModalOpen::RenameIdentity {
                        recording,
                        visible_for_source,
                    });
                }
            }
            if let Some(source) = self.rename_identity_dialog.source_identity() {
                visible_affected_count = Some(count_visible_for_identity(&visible, source));
            }
            if let Some(source) = self.details_dialog.target_identity() {
                details_visible_affected_count = Some(count_visible_for_identity(&visible, source));
            }
            let show_footer_shelved_delete = self.pending_deletes.has_any_shelved_delete()
                && !self
                    .shelf
                    .recording()
                    .is_some_and(|rec| self.pending_deletes.is_shelved_deleting(rec));
            self.footer_height_last_frame = Some(history_footer_ui(
                ui,
                entries,
                shelved_track_count,
                activity,
                show_footer_shelved_delete,
            ));
        });

        self.toolbar_popover_open_last_frame = toolbar_popover_open;

        match pending_modal_open {
            Some(PendingModalOpen::Prune) => self.open_prune_dialog(ctx, write_access),
            Some(PendingModalOpen::DeleteShelved(scope)) => {
                if let Some(entries) = listing_entries {
                    self.open_delete_shelved_prompt(scope, entries, write_access);
                }
            }
            Some(PendingModalOpen::DeleteRecording(target)) => {
                self.open_delete_recording_prompt(target, write_access);
            }
            Some(PendingModalOpen::RenameIdentity {
                recording,
                visible_for_source,
            }) => {
                if let Some(entries) = listing_entries {
                    self.open_rename_dialog(recording, entries, visible_for_source, write_access);
                    visible_affected_count = Some(visible_for_source);
                }
            }
            None => {}
        }

        if let Some(details_action) = self.show_details_dialog(
            ctx,
            DetailsDialogContext {
                listing_snapshot,
                listing_refreshing,
                details_visible_affected_count,
                loaded_metas,
                row_opens,
                worker,
                write_access,
                keyboard_access,
                previous_child_modal,
                has_visible_rows,
            },
        ) {
            action = Some(details_action);
        }

        if let Some(scope) = self
            .delete_shelved_prompt
            .show(ctx, now, ready_entries, write_access)
        {
            if let Err(message) = self
                .pending_deletes
                .start_shelved_tracks_delete(worker, scope)
            {
                action = Some(HistoryWindowAction::DeleteFailed(message));
            }
            ctx.request_repaint();
        }
        if let Some(target) = self
            .delete_recording_prompt
            .show(ctx, ready_entries, write_access)
        {
            if let Err(message) =
                self.start_recording_delete(worker, vec![target], DeleteReason::Manual)
            {
                action = Some(HistoryWindowAction::DeleteFailed(message));
            }
            ctx.request_repaint();
        }
        let rename_cancelled = self.rename_identity_dialog.show(
            ctx,
            RenameIdentityFrame {
                complete_entries: listing_entries,
                visible_affected_count,
                worker,
                write_access,
            },
        ) == RenameDialogOutcome::Cancelled;

        self.reconcile_child_dialog_focus(
            ctx,
            ChildDialogSnapshot {
                prune_was_open,
                delete_recording_was_open,
                delete_shelved_was_open,
                rename_was_open: rename_was_open || rename_cancelled,
                details_was_open,
                toolbar_popover_was_open,
                toolbar_popover_open,
                has_visible_rows,
            },
        );

        if let Some(window) = &window
            && self.handle_history_escape(
                ctx,
                HistoryEscapeContext {
                    layer: window.response.layer_id,
                    keyboard_access,
                    escape_guard,
                    other_child_dialog_was_open,
                    details_was_open,
                    has_visible_rows,
                },
            )
        {
            open = false;
        }

        self.open = open;
        if !self.open {
            self.reset_closed();
        }
        action
    }

    pub(super) fn is_recording_deleting(&self, db_ref: &DatabaseRef) -> bool {
        self.pending_deletes.is_recording_deleting(db_ref)
    }

    #[cfg(test)]
    pub(super) fn has_any_shelved_delete(&self) -> bool {
        self.pending_deletes.has_any_shelved_delete()
    }

    #[cfg(test)]
    pub(super) fn selected_recording(&self) -> Option<&DatabaseRef> {
        self.selection.selected()
    }

    pub(super) fn has_open_dialog(&self) -> bool {
        self.open && (self.has_active_child_modal() || self.details_dialog.is_open())
    }

    fn open_prune_dialog(&mut self, ctx: &egui::Context, write_access: WriteAccess) {
        if !write_access.allows_writing() || self.has_non_prune_child_modal() {
            return;
        }
        self.prune.open(write_access);
        ctx.request_repaint();
    }

    fn open_delete_shelved_prompt(
        &mut self,
        scope: DeleteShelvedTracksScope,
        entries: &[RecordingEntry],
        write_access: WriteAccess,
    ) {
        if !write_access.allows_writing()
            || self.has_active_child_modal()
            || self.pending_deletes.blocks_shelved_delete_scope(&scope)
        {
            return;
        }
        self.delete_shelved_prompt
            .open(scope, entries, write_access);
    }

    fn open_delete_recording_prompt(
        &mut self,
        target: DeleteRecordingTarget,
        write_access: WriteAccess,
    ) {
        if !write_access.allows_writing()
            || self.has_active_child_modal()
            || self.pending_deletes.is_recording_deleting(target.db_ref())
        {
            return;
        }
        self.delete_recording_prompt.open(target, write_access);
    }

    fn open_rename_dialog(
        &mut self,
        recording: DatabaseRef,
        entries: &[RecordingEntry],
        visible_for_source: usize,
        write_access: WriteAccess,
    ) {
        if !write_access.allows_writing()
            || self.has_active_child_modal()
            || self.pending_deletes.is_recording_deleting(&recording)
        {
            return;
        }
        self.selection.select(recording.clone());
        self.rename_identity_dialog
            .open(recording, entries, visible_for_source, write_access);
    }

    fn show_details_dialog(
        &mut self,
        ctx: &egui::Context,
        DetailsDialogContext {
            listing_snapshot,
            listing_refreshing,
            details_visible_affected_count,
            loaded_metas,
            row_opens,
            worker,
            write_access,
            keyboard_access,
            previous_child_modal,
            has_visible_rows,
        }: DetailsDialogContext<'_>,
    ) -> Option<HistoryWindowAction> {
        if !self.details_dialog.is_open() {
            return None;
        }
        let child_modal = previous_child_modal.union(self.active_child_modal());
        let listing_entries = listing_snapshot.map(|(_, entries)| entries);
        let details_presentations = match listing_snapshot {
            Some((revision, entries)) => self.presentations.for_revision(revision, entries),
            None => &[],
        };
        let delete_state = self
            .details_dialog
            .target()
            .map_or(RecordingDeleteState::Idle, |target| {
                self.pending_deletes.recording_delete_state(target)
            });
        let outcome = self.details_dialog.show(
            ctx,
            RecordingDetailsFrame {
                complete_entries: listing_entries,
                presentations: details_presentations,
                listing_refreshing,
                loaded_metas,
                row_opens,
                write_access,
                keyboard_access,
                child_modal,
                delete_state,
            },
        );
        let mut open_action = None;
        if !child_modal.is_open() {
            match outcome.action {
                Some(DetailsAction::DeleteRecording(target)) => {
                    self.open_delete_recording_prompt(target, write_access);
                }
                Some(DetailsAction::OpenAttachedLog(open_log)) => {
                    worker.load_attached_log(open_log.attachment, open_log.name);
                }
                Some(DetailsAction::OpenRecording(recording)) => {
                    open_action = Some(HistoryWindowAction::OpenRecording(recording));
                }
                Some(DetailsAction::RenameIdentity(recording)) => {
                    if let Some(entries) = listing_entries {
                        let visible_for_source = details_visible_affected_count.unwrap_or(0);
                        self.open_rename_dialog(
                            recording,
                            entries,
                            visible_for_source,
                            write_access,
                        );
                    }
                }
                None => {}
            }
        }
        if outcome.closed {
            self.return_focus_to_listing_after_details_close(ctx, has_visible_rows);
        }
        open_action
    }

    fn reconcile_child_dialog_focus(
        &mut self,
        ctx: &egui::Context,
        ChildDialogSnapshot {
            prune_was_open,
            delete_recording_was_open,
            delete_shelved_was_open,
            rename_was_open,
            details_was_open,
            toolbar_popover_was_open,
            toolbar_popover_open,
            has_visible_rows,
        }: ChildDialogSnapshot,
    ) {
        let modal_closed = (prune_was_open && !self.prune.is_open())
            || (delete_recording_was_open && !self.delete_recording_prompt.is_up())
            || (delete_shelved_was_open && !self.delete_shelved_prompt.is_up())
            || (rename_was_open && !self.rename_identity_dialog.is_up());
        let details_closed = details_was_open && !self.details_dialog.is_open();
        let popover_dismissed_locally = toolbar_popover_was_open
            && !toolbar_popover_open
            && !ctx.input(|input| input.pointer.any_pressed());
        if modal_closed {
            ctx.request_repaint();
        }
        if modal_closed && self.details_dialog.is_open() {
            self.details_dialog.reactivate_keyboard();
        } else if modal_closed {
            self.return_focus_to_listing = true;
            self.keyboard_scope.activate();
            if !self.has_open_dialog() && has_visible_rows {
                ListingFocusScope::new().request_focus(ctx);
            }
        } else if details_closed || popover_dismissed_locally {
            self.keyboard_scope.activate();
        }
    }

    fn handle_history_escape(
        &mut self,
        ctx: &egui::Context,
        HistoryEscapeContext {
            layer,
            keyboard_access,
            escape_guard,
            other_child_dialog_was_open,
            details_was_open,
            has_visible_rows,
        }: HistoryEscapeContext,
    ) -> bool {
        if details_was_open && self.details_dialog.is_open() && !other_child_dialog_was_open {
            if self.keyboard_scope.finish_window_escape(
                ctx,
                layer,
                keyboard_access,
                escape_guard,
                LocalEscapeClaim::default(),
            ) == WindowEscapeAction::CloseWindow
            {
                self.details_dialog.close();
                self.return_focus_to_listing_after_details_close(ctx, has_visible_rows);
            }
            return false;
        }
        self.keyboard_scope.finish_window_escape(
            ctx,
            layer,
            keyboard_access,
            escape_guard,
            LocalEscapeClaim {
                child_dialog: other_child_dialog_was_open || details_was_open,
                local_editor: false,
            },
        ) == WindowEscapeAction::CloseWindow
    }

    fn return_focus_to_listing_after_details_close(
        &mut self,
        ctx: &egui::Context,
        has_visible_rows: bool,
    ) {
        self.selection.request_scroll_to_selected();
        self.return_focus_to_listing = true;
        self.keyboard_scope.activate();
        if !self.has_open_dialog() && has_visible_rows {
            ListingFocusScope::new().request_focus(ctx);
        }
        ctx.request_repaint();
    }

    fn has_non_prune_child_modal(&self) -> bool {
        self.delete_recording_prompt.is_up()
            || self.delete_shelved_prompt.is_up()
            || self.rename_identity_dialog.is_up()
    }

    fn has_active_child_modal(&self) -> bool {
        self.prune.is_open() || self.has_non_prune_child_modal()
    }

    fn active_child_modal(&self) -> ChildModalState {
        if self.has_non_prune_child_modal() {
            ChildModalState::Other
        } else if self.prune.is_open() {
            ChildModalState::Prune
        } else {
            ChildModalState::Clear
        }
    }
}

enum PendingModalOpen {
    DeleteRecording(DeleteRecordingTarget),
    DeleteShelved(DeleteShelvedTracksScope),
    Prune,
    RenameIdentity {
        recording: DatabaseRef,
        visible_for_source: usize,
    },
}

impl PendingModalOpen {
    fn child_modal_state(&self) -> ChildModalState {
        match self {
            Self::Prune => ChildModalState::Prune,
            Self::DeleteRecording(_) | Self::DeleteShelved(_) | Self::RenameIdentity { .. } => {
                ChildModalState::Other
            }
        }
    }
}

struct DetailsDialogContext<'a> {
    listing_snapshot: Option<(u64, &'a [RecordingEntry])>,
    listing_refreshing: bool,
    details_visible_affected_count: Option<usize>,
    loaded_metas: &'a [RecordingMeta],
    row_opens: &'a HistoryRowOpens,
    worker: &'a HistoryWorker,
    write_access: WriteAccess,
    keyboard_access: KeyboardAccess,
    previous_child_modal: ChildModalState,
    has_visible_rows: bool,
}

struct ChildDialogSnapshot {
    prune_was_open: bool,
    delete_recording_was_open: bool,
    delete_shelved_was_open: bool,
    rename_was_open: bool,
    details_was_open: bool,
    toolbar_popover_was_open: bool,
    toolbar_popover_open: bool,
    has_visible_rows: bool,
}

struct HistoryFooterTotals {
    stored_count: usize,
    total_size_bytes: u64,
    shelved_track_count: usize,
}

impl HistoryFooterTotals {
    fn summary(self) -> String {
        let Self {
            stored_count,
            total_size_bytes,
            shelved_track_count,
        } = self;
        let rec_label = gt_fmt::pluralize(stored_count, "recording", "recordings");
        let mut parts = vec![format!("{stored_count} {rec_label}")];
        if total_size_bytes > 0 {
            parts.push(gt_fmt::format_bytes(total_size_bytes));
        }
        if shelved_track_count > 0 {
            let track_label = gt_fmt::pluralize(shelved_track_count, "track", "tracks");
            parts.push(format!("{shelved_track_count} shelved {track_label}"));
        }
        parts.join(&format!(" {MIDDLE_DOT} "))
    }
}

struct HistoryEscapeContext {
    layer: egui::LayerId,
    keyboard_access: KeyboardAccess,
    escape_guard: EscapeDismissalGuard,
    other_child_dialog_was_open: bool,
    details_was_open: bool,
    has_visible_rows: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EmptyStateClearScope {
    All,
    RangeFilters,
    Search,
}

impl EmptyStateClearScope {
    fn apply(self, filters: &mut HistoryFilters) {
        match self {
            Self::All => filters.clear_all(),
            Self::RangeFilters => filters.clear_ranges(),
            Self::Search => filters.clear_search(),
        }
    }
}

struct ListingFocusUpdate<'a> {
    visible: &'a [PresentedRecording<'a>],
    dialog_open: bool,
    search_owns_keyboard: bool,
    return_focus_to_listing: &'a mut bool,
    selection: &'a mut RecordingSelection,
    keyboard_scope: &'a mut WindowKeyboardScope,
}

fn update_listing_focus_from_toolbar(
    ctx: &egui::Context,
    ui: &egui::Ui,
    ListingFocusUpdate {
        visible,
        dialog_open,
        search_owns_keyboard,
        return_focus_to_listing,
        selection,
        keyboard_scope,
    }: ListingFocusUpdate<'_>,
) {
    let has_visible_rows = !visible.is_empty();
    if *return_focus_to_listing && !dialog_open {
        *return_focus_to_listing = false;
        keyboard_scope.activate();
        if has_visible_rows {
            ListingFocusScope::new().request_focus(ctx);
        }
    }
    if !search_owns_keyboard || !has_visible_rows {
        return;
    }
    if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
        ListingFocusScope::new().request_focus(ctx);
        keyboard_scope.activate();
        ctx.request_repaint();
    } else if ui.input_mut(|input| {
        input.consume_key(Modifiers::NONE, Key::Enter)
            || input.consume_key(Modifiers::NONE, Key::ArrowDown)
    }) {
        ctx.memory_mut(|memory| memory.move_focus(FocusDirection::None));
        if selection.resolve(visible).visible().is_none()
            && let Some(first) = visible.first()
        {
            selection.select(first.entry.db_ref.clone());
        }
        ListingFocusScope::new().request_focus(ctx);
        keyboard_scope.activate();
        ctx.request_repaint();
    }
}

fn empty_history_body_ui(ui: &mut egui::Ui, activity: ListingActivity<'_>) {
    if matches!(activity, ListingActivity::Refreshing) {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak(REFRESHING_LABEL);
        });
    }
    ui.centered_and_justified(|ui| {
        ui.label(EMPTY_HISTORY_LABEL);
    });
}

fn history_footer_ui(
    ui: &mut egui::Ui,
    entries: &[RecordingEntry],
    shelved_track_count: usize,
    activity: ListingActivity<'_>,
    show_shelved_delete_progress: bool,
) -> f32 {
    let listing_bottom = ui.min_rect().bottom();
    ui.separator();
    // Footer totals include recordings excluded by the active filters.
    let footer_totals = HistoryFooterTotals {
        stored_count: entries.len(),
        total_size_bytes: entries.iter().map(|e| e.meta.gtd_size_bytes).sum(),
        shelved_track_count,
    };
    ui.horizontal_wrapped(|ui| {
        ui.weak(footer_totals.summary());
        if matches!(activity, ListingActivity::Refreshing) {
            ui.spinner();
            ui.weak(REFRESHING_LABEL);
        } else if show_shelved_delete_progress {
            ui.spinner();
            let label = ui.weak(DELETING_SHELVED_TRACKS_LABEL);
            label.widget_info(|| {
                WidgetInfo::labeled(Role::ProgressIndicator, true, DELETING_SHELVED_TRACKS_LABEL)
            });
        }
    });
    ui.min_rect().bottom() - listing_bottom
}

fn count_visible_for_identity(visible: &[PresentedRecording<'_>], identity: &str) -> usize {
    visible
        .iter()
        .filter(|presented| presented.entry.db_ref.identity == identity)
        .count()
}

fn no_matches_empty_state_ui(
    ui: &mut egui::Ui,
    height: f32,
    active_filters: ActiveFilterSummary,
) -> Option<EmptyStateClearScope> {
    let mut clear_scope = None;
    let (icon, cue, button_label, button_hover, scope) =
        match (active_filters.search_active, active_filters.ranges_active) {
            (true, true) => (
                ICON_FUNNEL,
                "Adjust or clear the active search and filters",
                CLEAR_SEARCH_AND_FILTERS_LABEL,
                CLEAR_ALL_FILTERS_HOVER,
                EmptyStateClearScope::All,
            ),
            (true, false) => (
                ICON_MAGNIFYING_GLASS,
                "Adjust or clear the search text",
                toolbar::CLEAR_SEARCH_LABEL,
                toolbar::CLEAR_SEARCH_HOVER,
                EmptyStateClearScope::Search,
            ),
            (false, true) | (false, false) => (
                ICON_FUNNEL,
                "Adjust or clear the active filters",
                toolbar::CLEAR_RANGE_FILTERS_LABEL,
                toolbar::CLEAR_RANGE_FILTERS_HOVER,
                EmptyStateClearScope::RangeFilters,
            ),
        };
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        Layout::top_down(Align::Center),
        |ui| {
            let content_height = ui.text_style_height(&egui::TextStyle::Body)
                * NO_MATCHES_TEXT_LINES
                + ui.spacing().interact_size.y
                + ui.spacing().item_spacing.y * NO_MATCHES_SPACING_GAPS
                + SECTION_SPACING;
            let top_pad = ((height - content_height) * CENTER_PADDING_FRACTION)
                .max(NO_MATCHES_MIN_TOP_PAD_PX);
            ui.add_space(top_pad);
            ui.label(RichText::new(format!("{icon} {NO_MATCHING_RECORDINGS_LABEL}")).strong());
            ui.weak(cue);
            ui.add_space(SECTION_SPACING);
            if ui
                .add(Button::new(format!("{ICON_FUNNEL_X} {button_label}")))
                .on_hover_text(button_hover)
                .accessible_name(button_label)
                .clicked()
            {
                clear_scope = Some(scope);
            }
        },
    );
    clear_scope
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

/// Shown in place of the list while the startup open runs: the database is
/// not unavailable, it is not open yet.
pub(in crate::app) const OPENING_RECORDINGS_DATABASE: &str = "Opening the recordings database";

pub(super) const CHILD_MODAL_OPEN_HOVER: &str = "Close the open dialog first";

/// What a permanent delete of stored recordings costs, and what it leaves
/// alone. Shared by the prune dialog, the auto-prune prompt and the
/// delete-shelved confirmation.
pub(super) const DESTRUCTIVE_DELETE_HOVER: &str =
    "This cannot be undone. The original source files are unaffected.";

pub(super) const REFRESHING_LABEL: &str = "Refreshing";
pub(in crate::app) const RETRY_LABEL: &str = "Retry";

pub(super) const LOADING_HISTORY_LABEL: &str = "Loading history";
pub(super) const EMPTY_HISTORY_LABEL: &str = "No recordings in history yet";
pub(super) const NO_MATCHING_RECORDINGS_LABEL: &str = "No matching recordings";
pub(super) const CLEAR_SEARCH_AND_FILTERS_LABEL: &str = "Clear search and filters";
const CLEAR_ALL_FILTERS_HOVER: &str = "Clear search and all range filters";
const NO_MATCHES_TEXT_LINES: f32 = 2.0;
const NO_MATCHES_SPACING_GAPS: f32 = 3.0;
const CENTER_PADDING_FRACTION: f32 = 0.5;
const NO_MATCHES_MIN_TOP_PAD_PX: f32 = 12.0;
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
/// been drawn once, which is more than its rule and wrapped stats line take.
/// A first frame that kept too little would put the content past the window's
/// bottom edge, and egui grows the window by the difference and never back.
const FOOTER_LINES_BEFORE_IT_IS_DRAWN: f32 = 2.5;

#[cfg(test)]
mod tests;
