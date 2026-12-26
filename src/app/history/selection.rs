use egui::{Event, EventFilter, FocusDirection, Key, Role, Sense, StrokeKind, WidgetInfo};
use gt_store::{DatabaseRef, RecordingEntry};

use super::presentation::PresentedRecording;
use crate::app::history_db::IdentityRenameTargets;
use crate::app::history_row_opens::RowOpenState;

#[derive(Clone, Copy)]
pub(super) struct PageViewport<'a> {
    pub(super) visible_strides: &'a [f32],
    pub(super) viewport_height: f32,
}

impl PageViewport<'_> {
    fn rows_in_page(strides: impl Iterator<Item = f32>, viewport_height: f32) -> usize {
        let mut height = 0.0_f32;
        let mut count = 0_usize;
        for stride in strides {
            if count > 0 && height + stride > viewport_height {
                break;
            }
            height += stride;
            count += 1;
        }
        count.max(1)
    }

    fn step_down(self, from: usize) -> usize {
        let strides = self
            .visible_strides
            .get(from..)
            .unwrap_or(&[])
            .iter()
            .copied();
        Self::rows_in_page(strides, self.viewport_height)
    }

    fn step_up(self, from: usize) -> usize {
        let strides = self
            .visible_strides
            .get(..=from)
            .unwrap_or(&[])
            .iter()
            .rev()
            .copied();
        Self::rows_in_page(strides, self.viewport_height)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DoubleClickOrigin {
    CrossFrame,
    SameFrame,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NavigationStep {
    First,
    Last,
    Next,
    PageDown,
    PageUp,
    Previous,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ListingKeyCommand {
    CollapseSelectedShelf,
    DeleteSelectedRecording,
    ExpandSelectedShelf,
    Navigate(NavigationStep),
    OpenSelected,
    RenameSelectedIdentity,
    ShowSelectedDetails,
    ToggleSelectedShelf,
}

#[derive(Clone, Copy)]
pub(super) struct SelectedRecording<'a> {
    presented: PresentedRecording<'a>,
    visible_index: usize,
}

impl<'a> SelectedRecording<'a> {
    pub(super) fn entry(self) -> &'a RecordingEntry {
        self.presented.entry
    }

    pub(super) fn presented(self) -> PresentedRecording<'a> {
        self.presented
    }

    pub(super) fn visible_index(self) -> usize {
        self.visible_index
    }

    pub(super) fn open_command(self, open_state: RowOpenState<'_>) -> Option<DatabaseRef> {
        open_state
            .allows_open()
            .then(|| self.presented.entry.db_ref.clone())
    }
}

#[derive(Clone, Copy)]
pub(super) enum ResolvedSelection<'a> {
    None,
    Unresolved,
    Visible(SelectedRecording<'a>),
}

impl<'a> ResolvedSelection<'a> {
    pub(super) fn visible(self) -> Option<SelectedRecording<'a>> {
        match self {
            Self::Visible(selected) => Some(selected),
            Self::None | Self::Unresolved => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingScrollAlign {
    Minimal,
    Reveal,
}

impl PendingScrollAlign {
    fn egui_align(self) -> Option<egui::Align> {
        match self {
            Self::Minimal => None,
            Self::Reveal => Some(egui::Align::Center),
        }
    }
}

struct PendingScroll {
    recording: DatabaseRef,
    align: PendingScrollAlign,
}

#[derive(Default)]
pub(super) struct RecordingSelection {
    selected: Option<DatabaseRef>,
    pending_scroll: Option<PendingScroll>,
    last_primary_click: Option<DatabaseRef>,
}

impl RecordingSelection {
    pub(super) fn select(&mut self, recording: DatabaseRef) {
        self.selected = Some(recording.clone());
        self.pending_scroll = Some(PendingScroll {
            recording,
            align: PendingScrollAlign::Minimal,
        });
    }

    pub(super) fn reveal(&mut self, recording: DatabaseRef) {
        self.selected = Some(recording.clone());
        self.pending_scroll = Some(PendingScroll {
            recording,
            align: PendingScrollAlign::Reveal,
        });
    }

    pub(super) fn select_without_scroll(&mut self, recording: DatabaseRef) {
        self.selected = Some(recording);
        self.pending_scroll = None;
        self.last_primary_click = None;
    }

    pub(super) fn record_primary_click(&mut self, recording: DatabaseRef) {
        self.last_primary_click = Some(recording.clone());
        self.selected = Some(recording);
    }

    pub(super) fn clear_primary_click(&mut self) {
        self.last_primary_click = None;
    }

    pub(super) fn clear_pending_scroll(&mut self) {
        self.pending_scroll = None;
    }

    pub(super) fn request_scroll_to_selected(&mut self) {
        self.pending_scroll = self.selected.clone().map(|recording| PendingScroll {
            recording,
            align: PendingScrollAlign::Minimal,
        });
    }

    pub(super) fn take_pending_scroll_if(
        &mut self,
        find_row: impl FnOnce(&DatabaseRef) -> Option<usize>,
    ) -> Option<(usize, Option<egui::Align>)> {
        let pending = self.pending_scroll.as_ref()?;
        let row_index = find_row(&pending.recording)?;
        let align = pending.align.egui_align();
        self.pending_scroll = None;
        Some((row_index, align))
    }

    pub(super) fn navigate(
        &mut self,
        step: NavigationStep,
        visible: &[PresentedRecording<'_>],
        page: PageViewport<'_>,
    ) -> Option<&DatabaseRef> {
        let last = visible.len().checked_sub(1)?;
        let current = self
            .resolve(visible)
            .visible()
            .map(|selected| selected.visible_index);
        let target_index = match step {
            NavigationStep::First => 0,
            NavigationStep::Last => last,
            NavigationStep::Next => current.map_or(0, |index| index.saturating_add(1).min(last)),
            NavigationStep::PageDown => current.map_or(0, |index| {
                index.saturating_add(page.step_down(index)).min(last)
            }),
            NavigationStep::PageUp => {
                current.map_or(last, |index| index.saturating_sub(page.step_up(index)))
            }
            NavigationStep::Previous => current.map_or(last, |index| index.saturating_sub(1)),
        };
        let target = visible.get(target_index)?.entry.db_ref.clone();
        self.selected = Some(target.clone());
        self.pending_scroll = Some(PendingScroll {
            recording: target,
            align: PendingScrollAlign::Minimal,
        });
        self.selected.as_ref()
    }

    pub(super) fn reconcile_listing(&mut self, entries: &[RecordingEntry]) {
        let present = |db_ref: &DatabaseRef| entries.iter().any(|entry| entry.db_ref == *db_ref);
        if self
            .selected
            .as_ref()
            .is_some_and(|db_ref| !present(db_ref))
        {
            self.selected = None;
        }
        if self
            .pending_scroll
            .as_ref()
            .is_some_and(|pending| !present(&pending.recording))
        {
            self.pending_scroll = None;
        }
        if self
            .last_primary_click
            .as_ref()
            .is_some_and(|db_ref| !present(db_ref))
        {
            self.last_primary_click = None;
        }
    }

    pub(super) fn apply_identity_rename(&mut self, targets: IdentityRenameTargets<'_>) {
        retarget_ref(&mut self.selected, targets);
        if let Some(pending) = self.pending_scroll.as_mut() {
            targets.retarget_ref_in_place(&mut pending.recording);
        }
        retarget_ref(&mut self.last_primary_click, targets);
    }

    pub(super) fn resolve<'a>(
        &'a self,
        visible: &'a [PresentedRecording<'a>],
    ) -> ResolvedSelection<'a> {
        let Some(selected) = self.selected.as_ref() else {
            return ResolvedSelection::None;
        };
        if let Some((visible_index, &presented)) = visible
            .iter()
            .enumerate()
            .find(|(_, presented)| presented.entry.db_ref == *selected)
        {
            ResolvedSelection::Visible(SelectedRecording {
                presented,
                visible_index,
            })
        } else {
            ResolvedSelection::Unresolved
        }
    }

    pub(super) fn can_open_on_double_click(
        &self,
        recording: &DatabaseRef,
        origin: DoubleClickOrigin,
    ) -> bool {
        matches!(origin, DoubleClickOrigin::SameFrame)
            || self.last_primary_click.as_ref() == Some(recording)
    }

    #[cfg(test)]
    pub(super) fn selected(&self) -> Option<&DatabaseRef> {
        self.selected.as_ref()
    }
}

pub(super) struct ListingFocusScope(egui::Id);

impl ListingFocusScope {
    pub(super) fn consume_commands(ctx: &egui::Context) -> Vec<ListingKeyCommand> {
        let mut commands = Vec::new();
        let mut consumed_arrow = false;
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                let Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } = *event
                else {
                    return true;
                };
                if !modifiers.is_none() {
                    return true;
                }
                let command = match key {
                    Key::ArrowUp => {
                        consumed_arrow = true;
                        ListingKeyCommand::Navigate(NavigationStep::Previous)
                    }
                    Key::ArrowDown => {
                        consumed_arrow = true;
                        ListingKeyCommand::Navigate(NavigationStep::Next)
                    }
                    Key::ArrowLeft => {
                        consumed_arrow = true;
                        if repeat {
                            return false;
                        }
                        ListingKeyCommand::CollapseSelectedShelf
                    }
                    Key::ArrowRight => {
                        consumed_arrow = true;
                        if repeat {
                            return false;
                        }
                        ListingKeyCommand::ExpandSelectedShelf
                    }
                    Key::PageUp => ListingKeyCommand::Navigate(NavigationStep::PageUp),
                    Key::PageDown => ListingKeyCommand::Navigate(NavigationStep::PageDown),
                    Key::Home => ListingKeyCommand::Navigate(NavigationStep::First),
                    Key::End => ListingKeyCommand::Navigate(NavigationStep::Last),
                    Key::Space => {
                        if repeat {
                            return false;
                        }
                        ListingKeyCommand::ToggleSelectedShelf
                    }
                    Key::Enter => {
                        if repeat {
                            return false;
                        }
                        ListingKeyCommand::OpenSelected
                    }
                    Key::F2 => {
                        if repeat {
                            return false;
                        }
                        ListingKeyCommand::RenameSelectedIdentity
                    }
                    Key::I => {
                        if repeat {
                            return false;
                        }
                        ListingKeyCommand::ShowSelectedDetails
                    }
                    Key::Delete => {
                        if repeat {
                            return false;
                        }
                        ListingKeyCommand::DeleteSelectedRecording
                    }
                    _ => return true,
                };
                commands.push(command);
                false
            });
        });
        if consumed_arrow {
            // Cancel any spatial focus move egui scheduled before the focus lock applied.
            ctx.memory_mut(|memory| memory.move_focus(FocusDirection::None));
        }
        commands
    }

    pub(super) fn new() -> Self {
        Self(egui::Id::unique(HISTORY_TABLE_FOCUS_ID))
    }

    pub(super) fn register_ui(&self, ui: &egui::Ui, rect: egui::Rect) -> egui::Response {
        let response = ui.interact(rect, self.0, Sense::focusable_noninteractive());
        response.widget_info(|| WidgetInfo::labeled(Role::Unknown, true, HISTORY_TABLE_LABEL));
        ui.ctx().accesskit_node_builder(self.0, |node| {
            node.set_role(Role::Table);
            node.set_label(HISTORY_TABLE_LABEL);
            node.set_author_id(HISTORY_TABLE_FOCUS_ID);
            node.set_description(HISTORY_TABLE_KEYBOARD_HELP);
        });
        response
    }

    pub(super) fn set_selection_summary(&self, ctx: &egui::Context, summary: Option<&str>) {
        ctx.accesskit_node_builder(self.0, |node| match summary {
            Some(summary) => node.set_value(summary),
            None => node.clear_value(),
        });
    }

    pub(super) fn has_focus(&self, ui: &egui::Ui) -> bool {
        ui.input(|input| input.focused) && ui.memory(|memory| memory.has_focus(self.0))
    }

    pub(super) fn request_focus(&self, ctx: &egui::Context) {
        ctx.memory_mut(|memory| memory.request_focus(self.0));
    }

    pub(super) fn lock_arrow_keys(&self, ui: &egui::Ui) {
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                self.0,
                EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..EventFilter::default()
                },
            );
        });
    }

    pub(super) fn draw_focus(&self, ui: &egui::Ui, rect: egui::Rect) {
        if rect.is_positive() {
            ui.painter()
                .rect_stroke(rect, 0, ui.visuals().selection.stroke, StrokeKind::Inside);
        }
    }
}

fn retarget_ref(target: &mut Option<DatabaseRef>, targets: IdentityRenameTargets<'_>) {
    if let Some(current) = target.as_mut() {
        targets.retarget_ref_in_place(current);
    }
}

pub(in crate::app) const HISTORY_TABLE_LABEL: &str = "History table";
pub(in crate::app) const HISTORY_TABLE_FOCUS_ID: &str = "history_table_focus";
const HISTORY_TABLE_KEYBOARD_HELP: &str = "Use Up and Down for recordings, Page Up and Page Down for pages, Home and End for the first and last recordings, Right, Left, or Space for shelved tracks, Enter to open, I for details, F2 to rename identity, and Delete to delete";
