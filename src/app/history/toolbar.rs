use egui::containers::menu::{MenuButton, MenuConfig};
use egui::{
    Button, ComboBox, Grid, Label, PopupCloseBehavior, RichText, Role, ScrollArea, Sense, Stroke,
    TextEdit, TextWrapMode,
};
use egui_phosphor::regular::{
    ARROWS_DOWN_UP as ICON_ARROWS_DOWN_UP, FUNNEL as ICON_FUNNEL, GEAR as ICON_GEAR,
    LOCK as ICON_LOCK, MAGNIFYING_GLASS as ICON_MAGNIFYING_GLASS, X as ICON_X,
};
use gt_fmt::EN_DASH;
use gt_pending_writes::WriteAccess;
use gt_store::{NavPointTimeRange, RecordingEntry};
use gt_ui_theme::buttons;
use jiff::civil::Date;
use jiff::tz::Offset;
use strum::IntoEnumIterator as _;

use super::presentation::{PresentedRecording, RecordingPresentation};
use super::{HistorySort, SortColumn};
use crate::app::history_db::HistoryWorker;
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;
use crate::app::storage_controls;
use crate::settings::StorageSettings;

#[derive(Default)]
pub(super) struct HistoryFilterDrafts {
    pub(super) search: String,
    pub(super) min_points: String,
    pub(super) max_points: String,
    pub(super) date_from: String,
    pub(super) date_to: String,
}

impl HistoryFilterDrafts {
    pub(super) fn clear_all(&mut self) {
        self.search.clear();
        self.clear_ranges();
    }

    fn clear_ranges(&mut self) {
        self.min_points.clear();
        self.max_points.clear();
        self.date_from.clear();
        self.date_to.clear();
    }

    fn has_range_drafts(&self) -> bool {
        !self.min_points.is_empty()
            || !self.max_points.is_empty()
            || !self.date_from.is_empty()
            || !self.date_to.is_empty()
    }

    fn applied(&self) -> AppliedFilters {
        AppliedFilters {
            search_query: (!self.search.is_empty()).then(|| self.search.to_lowercase()),
            range: self.applied_range(),
        }
    }

    fn applied_range(&self) -> AppliedRangeFilters {
        AppliedRangeFilters {
            min_points: self.min_points.trim().parse().ok(),
            max_points: self.max_points.trim().parse().ok(),
            date_from_us: date_to_start_us(self.date_from.trim()),
            date_to_us: date_to_end_us(self.date_to.trim()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ToolbarAction {
    OpenDeleteShelved,
    OpenPrune,
}

pub(super) struct HistoryToolbar<'data, 'state> {
    pub(super) filters: &'state mut HistoryFilterDrafts,
    pub(super) sort: &'state mut HistorySort,
    pub(super) storage: &'state mut StorageSettings,
    pub(super) worker: &'state HistoryWorker,
    pub(super) write_access: WriteAccess,
    pub(super) entries: &'data [RecordingEntry],
    pub(super) presentations: &'data [RecordingPresentation],
    pub(super) shelved_track_count: usize,
    pub(super) has_hidden_sortable_columns: bool,
}

pub(super) struct HistoryToolbarOutcome<'data> {
    pub(super) action: Option<ToolbarAction>,
    pub(super) popover_open: bool,
    pub(super) visible: Vec<PresentedRecording<'data>>,
}

pub(super) fn history_toolbar<'data>(
    ui: &mut egui::Ui,
    HistoryToolbar {
        filters,
        sort,
        storage,
        worker,
        write_access,
        entries,
        presentations,
        shelved_track_count,
        has_hidden_sortable_columns,
    }: HistoryToolbar<'data, '_>,
) -> HistoryToolbarOutcome<'data> {
    let available_width = ui.available_width();
    let mut action = None;
    let mut popover_open = false;
    let mut visible = Vec::new();

    ui.horizontal_wrapped(|ui| {
        search_field_ui(ui, &mut filters.search, available_width);
        popover_open |= filter_popover_ui(ui, filters);

        let applied = filters.applied();
        visible = entries
            .iter()
            .zip(presentations.iter())
            .map(|(entry, presentation)| PresentedRecording {
                entry,
                presentation,
            })
            .filter(|presented| applied.matches(*presented))
            .collect();

        if !entries.is_empty() && has_hidden_sortable_columns {
            compact_sort_ui(ui, sort);
        }

        if !entries.is_empty() {
            let count = ListingCount {
                visible: visible.len(),
                total: entries.len(),
                filtered: applied.is_active(),
            };
            let label = count.label();
            if count.filtered {
                ui.label(label);
            } else {
                ui.weak(label);
            }
        }

        if write_access == WriteAccess::ReadOnly {
            read_only_badge_ui(ui);
        }

        let storage_menu = storage_menu_ui(ui, storage, worker, write_access, shelved_track_count);
        popover_open |= storage_menu.popover_open;
        action = storage_menu.action;
    });
    ui.add_space(TOOLBAR_BOTTOM_SPACING_PX);

    HistoryToolbarOutcome {
        action,
        popover_open,
        visible,
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct AppliedRangeFilters {
    min_points: Option<u64>,
    max_points: Option<u64>,
    date_from_us: Option<i64>,
    date_to_us: Option<i64>,
}

impl AppliedRangeFilters {
    fn active_count(self) -> usize {
        usize::from(self.min_points.is_some())
            + usize::from(self.max_points.is_some())
            + usize::from(self.date_from_us.is_some())
            + usize::from(self.date_to_us.is_some())
    }

    fn is_active(self) -> bool {
        self.active_count() > 0
    }

    fn matches(self, entry: &RecordingEntry) -> bool {
        if self
            .min_points
            .is_some_and(|min| entry.meta.nav_point_count < min)
        {
            return false;
        }
        if self
            .max_points
            .is_some_and(|max| entry.meta.nav_point_count > max)
        {
            return false;
        }
        let started_at = entry.meta.time_range.map(NavPointTimeRange::start_us);
        if self
            .date_from_us
            .is_some_and(|from| started_at.is_none_or(|start| start < from))
        {
            return false;
        }
        if self
            .date_to_us
            .is_some_and(|to| started_at.is_none_or(|start| start > to))
        {
            return false;
        }
        true
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
struct AppliedFilters {
    search_query: Option<String>,
    range: AppliedRangeFilters,
}

impl AppliedFilters {
    fn is_active(&self) -> bool {
        self.search_query.is_some() || self.range.is_active()
    }

    fn matches(&self, presented: PresentedRecording<'_>) -> bool {
        if let Some(query) = self.search_query.as_deref()
            && !presented.presentation.matches_text_filter(query)
        {
            return false;
        }
        self.range.matches(presented.entry)
    }
}

fn search_field_ui(ui: &mut egui::Ui, search: &mut String, available_width: f32) {
    let total_width = (available_width * SEARCH_WIDTH_FRACTION)
        .clamp(SEARCH_MIN_WIDTH_PX, SEARCH_MAX_WIDTH_PX)
        .min(available_width);
    let clear_slot = if search.is_empty() {
        0.0
    } else {
        buttons::button_width(ui, ICON_X) + ui.spacing().item_spacing.x
    };
    let field_width = (total_width - clear_slot).max(SEARCH_FIELD_FLOOR_PX);

    ui.add(
        TextEdit::singleline(search)
            .id(egui::Id::unique(SEARCH_FIELD_ID))
            .hint_text(format!("{ICON_MAGNIFYING_GLASS} {SEARCH_RECORDINGS_LABEL}"))
            .desired_width(field_width),
    )
    .on_hover_text(SEARCH_RECORDINGS_HOVER)
    .accessible_name(SEARCH_RECORDINGS_LABEL);

    if !search.is_empty()
        && ui
            .add(Button::new(ICON_X).small())
            .on_hover_text(CLEAR_SEARCH_HOVER)
            .accessible_name(CLEAR_SEARCH_LABEL)
            .clicked()
    {
        search.clear();
    }
}

fn filter_popover_ui(ui: &mut egui::Ui, filters: &mut HistoryFilterDrafts) -> bool {
    let active_before = filters.applied_range().active_count();
    let (button_text, accessible_name, hover_text) = if active_before > 0 {
        let unit = gt_fmt::pluralize(active_before, "filter", "filters");
        (
            format!("{ICON_FUNNEL} {FILTERS_LABEL} ({active_before})"),
            format!("{FILTERS_LABEL} ({active_before})"),
            format!(
                "{active_before} active {unit}. Click to adjust point count or start date filters."
            ),
        )
    } else {
        (
            format!("{ICON_FUNNEL} {FILTERS_LABEL}"),
            FILTERS_LABEL.to_owned(),
            FILTERS_HOVER.to_owned(),
        )
    };

    let (button, inner) =
        MenuButton::from_button(Button::new(button_text).selected(active_before > 0))
            .config(MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside))
            .ui(ui, |ui| {
                let max_width = bounded_popover_width(ui, FILTER_POPOVER_MAX_WIDTH_PX);
                ui.set_max_width(max_width);
                ScrollArea::vertical()
                    .max_height(POPOVER_MAX_HEIGHT_PX)
                    .show(ui, |ui| {
                        Grid::new(FILTER_GRID_ID)
                            .num_columns(2)
                            .spacing(FILTER_GRID_SPACING_PX)
                            .show(ui, |ui| {
                                ui.label("Points");
                                ui.horizontal(|ui| {
                                    ui.add(
                                        TextEdit::singleline(&mut filters.min_points)
                                            .desired_width(POINTS_FIELD_WIDTH_PX)
                                            .hint_text("Min"),
                                    )
                                    .accessible_name(MIN_POINTS_LABEL);
                                    ui.label(EN_DASH);
                                    ui.add(
                                        TextEdit::singleline(&mut filters.max_points)
                                            .desired_width(POINTS_FIELD_WIDTH_PX)
                                            .hint_text("Max"),
                                    )
                                    .accessible_name(MAX_POINTS_LABEL);
                                });
                                ui.end_row();

                                ui.label("Started UTC");
                                ui.horizontal(|ui| {
                                    ui.add(
                                        TextEdit::singleline(&mut filters.date_from)
                                            .desired_width(DATE_FIELD_WIDTH_PX)
                                            .hint_text(DATE_HINT),
                                    )
                                    .accessible_name(DATE_FROM_LABEL);
                                    ui.label(EN_DASH);
                                    ui.add(
                                        TextEdit::singleline(&mut filters.date_to)
                                            .desired_width(DATE_FIELD_WIDTH_PX)
                                            .hint_text(DATE_HINT),
                                    )
                                    .accessible_name(DATE_TO_LABEL);
                                });
                                ui.end_row();
                            });

                        ui.separator();
                        let has_drafts = filters.has_range_drafts();
                        if ui
                            .add_enabled(has_drafts, Button::new(CLEAR_FILTERS_LABEL))
                            .on_hover_text(CLEAR_FILTERS_HOVER)
                            .on_disabled_hover_text(CLEAR_FILTERS_DISABLED_HOVER)
                            .clicked()
                        {
                            filters.clear_ranges();
                        }
                    });
            });
    button
        .on_hover_text(hover_text)
        .accessible_name(accessible_name);

    if filters.applied_range().active_count() != active_before {
        ui.ctx().request_repaint();
    }
    inner.is_some()
}

fn compact_sort_ui(ui: &mut egui::Ui, sort: &mut HistorySort) {
    let combo = ComboBox::from_id_salt(TOOLBAR_SORT_ID)
        .selected_text(format!("{ICON_ARROWS_DOWN_UP} {}", sort.column.title()))
        .wrap_mode(TextWrapMode::Extend)
        .show_ui(ui, |ui| {
            for column in SortColumn::iter() {
                if ui
                    .selectable_label(sort.column == column, column.title())
                    .clicked()
                {
                    sort.select_column(column);
                }
            }
        })
        .response
        .on_hover_text(SORT_BY_HOVER);
    combo.ctx.accesskit_node_builder(combo.id, |node| {
        node.set_label(SORT_BY_LABEL);
        node.set_value(sort.column.title());
    });

    let current_hint = sort.column.order_hint(sort.direction);
    let reversed_hint = sort.column.order_hint(sort.direction.reversed());
    let direction_hover = format!("Sort order: {current_hint}. Click to sort {reversed_hint}.");
    let direction_button = ui
        .button(sort.direction.icon())
        .on_hover_text(&direction_hover);
    direction_button
        .ctx
        .accesskit_node_builder(direction_button.id, |node| {
            node.set_label(SORT_DIRECTION_LABEL);
            node.set_value(current_hint);
            node.set_description(direction_hover.as_str());
        });
    if direction_button.clicked() {
        sort.toggle_direction();
    }
}

fn read_only_badge_ui(ui: &mut egui::Ui) {
    let amber = gt_ui_theme::warning_amber(ui.visuals().dark_mode);
    let response = ui
        .add(
            Button::new(
                RichText::new(format!("{ICON_LOCK} {READ_ONLY_STATUS_LABEL}"))
                    .small()
                    .color(amber),
            )
            .fill(amber.gamma_multiply(READ_ONLY_BADGE_FILL_ALPHA))
            .stroke(Stroke::new(
                READ_ONLY_BADGE_STROKE_WIDTH_PX,
                amber.gamma_multiply(READ_ONLY_BADGE_STROKE_ALPHA),
            ))
            .corner_radius(READ_ONLY_BADGE_CORNER_RADIUS_PX)
            .sense(Sense::hover()),
        )
        .on_hover_text(READ_ONLY_RECORDING_HISTORY_HOVER);
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_role(Role::Label);
        node.set_value(READ_ONLY_STATUS_LABEL);
        node.clear_label();
    });
}

struct StorageMenuOutcome {
    action: Option<ToolbarAction>,
    popover_open: bool,
}

fn storage_menu_ui(
    ui: &mut egui::Ui,
    storage: &mut StorageSettings,
    worker: &HistoryWorker,
    write_access: WriteAccess,
    shelved_track_count: usize,
) -> StorageMenuOutcome {
    let mut action = None;
    let (button, inner) = MenuButton::from_button(Button::new(ICON_GEAR))
        .config(MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside))
        .ui(ui, |ui| {
            let max_width = bounded_popover_width(ui, STORAGE_POPOVER_MAX_WIDTH_PX);
            ui.set_max_width(max_width);
            ScrollArea::vertical()
                .max_height(POPOVER_MAX_HEIGHT_PX)
                .show(ui, |ui| {
                    ui.strong("Recording storage");
                    storage_controls::show_auto_store_checkbox(ui, storage, write_access);
                    storage_controls::show_auto_prune_limit(ui, storage, write_access);
                    storage_controls::show_auto_prune_confirm_checkbox(ui, storage, write_access);

                    if let Some(path) = worker.path() {
                        ui.separator();
                        ui.weak("Database path");
                        ui.add(
                            Label::new(RichText::new(path.display().to_string()).small())
                                .selectable(true)
                                .wrap(),
                        );
                    }

                    ui.separator();
                    let writes_recordings = write_access.allows_writing();

                    let prune_text = destructive_button_text(ui, PRUNE_LABEL, writes_recordings);
                    if ui
                        .add_enabled(writes_recordings, Button::new(prune_text))
                        .on_hover_text(PRUNE_HOVER)
                        .on_disabled_hover_text(READ_ONLY_RECORDING_HISTORY_HOVER)
                        .clicked()
                    {
                        action = Some(ToolbarAction::OpenPrune);
                        ui.close();
                    }

                    let delete_shelved_label = if shelved_track_count > 0 {
                        format!("Delete shelved data ({shelved_track_count})…")
                    } else {
                        "Delete shelved data…".to_owned()
                    };
                    let can_delete_shelved = shelved_track_count > 0 && writes_recordings;
                    let delete_shelved_text =
                        destructive_button_text(ui, &delete_shelved_label, can_delete_shelved);
                    if ui
                        .add_enabled(can_delete_shelved, Button::new(delete_shelved_text))
                        .on_hover_text(DELETE_SHELVED_HOVER)
                        .on_disabled_hover_text(if writes_recordings {
                            NO_SHELVED_TRACKS_HOVER
                        } else {
                            READ_ONLY_RECORDING_HISTORY_HOVER
                        })
                        .clicked()
                    {
                        action = Some(ToolbarAction::OpenDeleteShelved);
                        ui.close();
                    }
                });
        });
    button
        .on_hover_text(STORAGE_SETTINGS_HOVER)
        .accessible_name(STORAGE_SETTINGS_LABEL);
    StorageMenuOutcome {
        action,
        popover_open: inner.is_some(),
    }
}

fn destructive_button_text(ui: &egui::Ui, label: &str, enabled: bool) -> RichText {
    if enabled {
        RichText::new(label).color(gt_ui_theme::warning_amber(ui.visuals().dark_mode))
    } else {
        RichText::new(label)
    }
}

fn bounded_popover_width(ui: &egui::Ui, preferred_max: f32) -> f32 {
    let viewport_budget =
        (ui.ctx().content_rect().width() - POPOVER_VIEWPORT_MARGIN_PX).max(POPOVER_MIN_WIDTH_PX);
    preferred_max.min(viewport_budget)
}

#[derive(Clone, Copy)]
struct ListingCount {
    visible: usize,
    total: usize,
    filtered: bool,
}

impl ListingCount {
    fn label(self) -> String {
        let unit = gt_fmt::pluralize(self.total, "recording", "recordings");
        if self.filtered {
            format!("{} of {} {unit}", self.visible, self.total)
        } else {
            format!("{} {unit}", self.total)
        }
    }
}

fn date_to_start_us(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let date = Date::strptime("%Y-%m-%d", s).ok()?;
    let ts = Offset::UTC.to_timestamp(date.at(0, 0, 0, 0)).ok()?;
    Some(ts.as_microsecond())
}

fn date_to_end_us(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let date = Date::strptime("%Y-%m-%d", s).ok()?;
    let ts = Offset::UTC.to_timestamp(date.at(23, 59, 59, 0)).ok()?;
    Some(ts.as_microsecond())
}

pub(in crate::app) const SEARCH_RECORDINGS_LABEL: &str = "Search recordings";
pub(in crate::app) const CLEAR_SEARCH_LABEL: &str = "Clear search";
pub(in crate::app) const FILTERS_LABEL: &str = "Filters";
pub(in crate::app) const CLEAR_FILTERS_LABEL: &str = "Clear filters";
pub(in crate::app) const MIN_POINTS_LABEL: &str = "Minimum point count";
pub(in crate::app) const DATE_FROM_LABEL: &str = "Start date from";
pub(in crate::app) const SORT_BY_LABEL: &str = "Sort by";
pub(in crate::app) const SORT_DIRECTION_LABEL: &str = "Sort direction";
pub(in crate::app) const READ_ONLY_STATUS_LABEL: &str = "Read-only";
pub(in crate::app) const STORAGE_SETTINGS_LABEL: &str = "Storage and settings";
pub(in crate::app) const PRUNE_LABEL: &str = "Prune…";

const MAX_POINTS_LABEL: &str = "Maximum point count";
const DATE_TO_LABEL: &str = "Start date to";

const SEARCH_FIELD_ID: &str = "history_search_recordings";
const FILTER_GRID_ID: &str = "history_filter_grid";
const TOOLBAR_SORT_ID: &str = "history_toolbar_sort";

const SEARCH_RECORDINGS_HOVER: &str = "Match recording titles, identities, or devices";
const CLEAR_SEARCH_HOVER: &str = "Clear search";
const FILTERS_HOVER: &str = "Filter recordings by point count or start date";
const CLEAR_FILTERS_HOVER: &str = "Clear point count and date range filters";
const CLEAR_FILTERS_DISABLED_HOVER: &str = "No point or date filters are set";
const SORT_BY_HOVER: &str = "Choose the column used to order recordings";
const STORAGE_SETTINGS_HOVER: &str = "Storage settings and maintenance";
const PRUNE_HOVER: &str = "Delete stored recordings by age, total size or count";
const DELETE_SHELVED_HOVER: &str =
    "Permanently delete every shelved track from the original recordings";
const NO_SHELVED_TRACKS_HOVER: &str = "No shelved tracks to delete";

const DATE_HINT: &str = "YYYY-MM-DD";

const FILTER_GRID_SPACING_PX: [f32; 2] = [8.0, 6.0];
const READ_ONLY_BADGE_FILL_ALPHA: f32 = 0.14;
const READ_ONLY_BADGE_STROKE_WIDTH_PX: f32 = 1.0;
const READ_ONLY_BADGE_STROKE_ALPHA: f32 = 0.45;
const READ_ONLY_BADGE_CORNER_RADIUS_PX: u8 = 4;

const SEARCH_WIDTH_FRACTION: f32 = 0.35;
const SEARCH_MIN_WIDTH_PX: f32 = 160.0;
const SEARCH_MAX_WIDTH_PX: f32 = 260.0;
const SEARCH_FIELD_FLOOR_PX: f32 = 80.0;
const POINTS_FIELD_WIDTH_PX: f32 = 68.0;
const DATE_FIELD_WIDTH_PX: f32 = 92.0;
const FILTER_POPOVER_MAX_WIDTH_PX: f32 = 320.0;
const STORAGE_POPOVER_MAX_WIDTH_PX: f32 = 340.0;
const POPOVER_MIN_WIDTH_PX: f32 = 200.0;
const POPOVER_MAX_HEIGHT_PX: f32 = 340.0;
const POPOVER_VIEWPORT_MARGIN_PX: f32 = 24.0;
const TOOLBAR_BOTTOM_SPACING_PX: f32 = 4.0;
