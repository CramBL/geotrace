use std::ops::RangeInclusive;

use egui::containers::menu::{MenuButton, MenuConfig};
use egui::text::LayoutJob;
use egui::{
    Button, Color32, ComboBox, FontSelection, Grid, Key, Label, LayerId, Modifiers, Order,
    PopupCloseBehavior, RichText, Role, ScrollArea, Sense, Stroke, StrokeKind, TextEdit,
    TextFormat, TextWrapMode,
};
use egui_extras::DatePickerButton;
use egui_phosphor::regular::{
    ARROWS_DOWN_UP as ICON_ARROWS_DOWN_UP, CALENDAR_DOTS as ICON_CALENDAR_DOTS,
    FUNNEL as ICON_FUNNEL, GEAR as ICON_GEAR, LOCK as ICON_LOCK,
    MAGNIFYING_GLASS as ICON_MAGNIFYING_GLASS, WARNING as ICON_WARNING,
    WARNING_CIRCLE as ICON_WARNING_CIRCLE, X as ICON_X,
};
use gt_fmt::EN_DASH;
use gt_pending_writes::WriteAccess;
use gt_store::{NavPointTimeRange, RecordingEntry};
use gt_ui_theme::buttons;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::Offset;
use strum::IntoEnumIterator as _;

use super::filters::{
    ActiveFilterSummary, AppliedRangeFilters, FieldVisualStatus, HistoryFilters,
    PREVIOUS_RANGE_APPLIED_NOTE, RangeBound, RangeFeedback, RangeFeedbackSeverity,
};
use super::pending_deletes::DELETING_SHELVED_TRACKS_HOVER;
use super::presentation::{PresentedRecording, RecordingPresentation};
use super::{CHILD_MODAL_OPEN_HOVER, ChildModalState, HistorySort, SortColumn};
use crate::app::history_db::HistoryWorker;
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;
use crate::app::storage_controls;
use crate::settings::StorageSettings;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ToolbarAction {
    OpenDeleteShelved,
    OpenPrune,
}

pub(super) struct HistoryToolbar<'data, 'state> {
    pub(super) filters: &'state mut HistoryFilters,
    pub(super) sort: &'state mut HistorySort,
    pub(super) storage: &'state mut StorageSettings,
    pub(super) worker: &'state HistoryWorker,
    pub(super) write_access: WriteAccess,
    pub(super) child_modal: ChildModalState,
    pub(super) entries: &'data [RecordingEntry],
    pub(super) presentations: &'data [RecordingPresentation],
    pub(super) shelved_track_count: usize,
    pub(super) deleting_shelved_tracks: bool,
    pub(super) has_hidden_sortable_columns: bool,
    pub(super) focus_search: bool,
}

pub(super) struct HistoryToolbarOutcome<'data> {
    pub(super) action: Option<ToolbarAction>,
    pub(super) active_filters: ActiveFilterSummary,
    pub(super) popover_open: bool,
    pub(super) visible: Vec<PresentedRecording<'data>>,
}

pub(super) fn search_field_id() -> egui::Id {
    egui::Id::unique(SEARCH_FIELD_ID)
}

pub(super) fn history_toolbar<'data>(
    ui: &mut egui::Ui,
    HistoryToolbar {
        filters,
        sort,
        storage,
        worker,
        write_access,
        child_modal,
        entries,
        presentations,
        shelved_track_count,
        deleting_shelved_tracks,
        has_hidden_sortable_columns,
        focus_search,
    }: HistoryToolbar<'data, '_>,
) -> HistoryToolbarOutcome<'data> {
    let available_width = ui.available_width();
    let has_recordings = !entries.is_empty();
    if !has_recordings {
        filters.clear_all();
    }
    let mut action = None;
    let mut popover_open = false;
    let mut visible = Vec::new();
    let mut active_filters = ActiveFilterSummary::default();

    ui.horizontal_wrapped(|ui| {
        search_field_ui(
            ui,
            SearchField {
                search: filters.search_mut(),
                available_width,
                enabled: has_recordings,
                focus_requested: focus_search,
            },
        );
        popover_open |= filter_popover_ui(ui, filters, entries);

        let applied = filters.applied();
        active_filters = ActiveFilterSummary {
            search_active: applied.search_query.is_some(),
            ranges_active: applied.range.is_active(),
        };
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

        let storage_menu = storage_menu_ui(
            ui,
            storage,
            worker,
            write_access,
            child_modal,
            shelved_track_count,
            deleting_shelved_tracks,
        );
        popover_open |= storage_menu.popover_open;
        action = storage_menu.action;
    });
    ui.add_space(TOOLBAR_BOTTOM_SPACING_PX);

    HistoryToolbarOutcome {
        action,
        active_filters,
        popover_open,
        visible,
    }
}

struct SearchField<'a> {
    search: &'a mut String,
    available_width: f32,
    enabled: bool,
    focus_requested: bool,
}

fn search_field_ui(
    ui: &mut egui::Ui,
    SearchField {
        search,
        available_width,
        enabled,
        focus_requested,
    }: SearchField<'_>,
) {
    let total_width = (available_width * SEARCH_WIDTH_FRACTION)
        .clamp(SEARCH_MIN_WIDTH_PX, SEARCH_MAX_WIDTH_PX)
        .min(available_width);
    let clear_slot = if enabled && !search.is_empty() {
        buttons::button_width(ui, ICON_X) + ui.spacing().item_spacing.x
    } else {
        0.0
    };
    let field_width = (total_width - clear_slot).max(SEARCH_FIELD_FLOOR_PX);

    let response = ui
        .add_enabled(
            enabled,
            TextEdit::singleline(search)
                .id(search_field_id())
                .return_key(None)
                .hint_text(format!("{ICON_MAGNIFYING_GLASS} {SEARCH_RECORDINGS_LABEL}"))
                .desired_width(field_width),
        )
        .on_hover_text(SEARCH_RECORDINGS_HOVER)
        .on_disabled_hover_text(NO_RECORDINGS_TO_FILTER_HOVER)
        .accessible_name(SEARCH_RECORDINGS_LABEL);

    if enabled && focus_requested {
        response.request_focus();
    }

    if enabled
        && !search.is_empty()
        && ui
            .add(Button::new(ICON_X).small())
            .on_hover_text(CLEAR_SEARCH_HOVER)
            .accessible_name(CLEAR_SEARCH_LABEL)
            .clicked()
    {
        search.clear();
    }
}

fn filter_popover_ui(
    ui: &mut egui::Ui,
    filters: &mut HistoryFilters,
    entries: &[RecordingEntry],
) -> bool {
    let applied_before = filters.applied_range();
    let active_before = applied_before.active_count();
    let attention_before = filters.draft_attention();
    let accessible_name = if active_before > 0 {
        format!("{FILTERS_LABEL} ({active_before})")
    } else {
        FILTERS_LABEL.to_owned()
    };
    let button_widget = filters_toolbar_button(ui, active_before, attention_before);
    if entries.is_empty() {
        filters.dismiss_date_pickers();
        ui.add_enabled(false, button_widget)
            .on_disabled_hover_text(NO_RECORDINGS_TO_FILTER_HOVER)
            .accessible_name(accessible_name);
        return false;
    }

    let hover_text = filters_button_hover(applied_before, attention_before);
    let close_behavior = if filters.date_picker_open_last_frame() {
        PopupCloseBehavior::IgnoreClicks
    } else {
        PopupCloseBehavior::CloseOnClickOutside
    };

    let (button, inner) = MenuButton::from_button(button_widget)
        .config(MenuConfig::new().close_behavior(close_behavior))
        .ui(ui, |ui| {
            let max_width = bounded_popover_width(ui, FILTER_POPOVER_MAX_WIDTH_PX);
            let max_height = bounded_popover_height(ui, POPOVER_MAX_HEIGHT_PX);
            ui.set_max_width(max_width);
            ScrollArea::vertical()
                .auto_shrink([true, true])
                .max_height(max_height)
                .min_scrolled_height(max_height)
                .show(ui, |ui| {
                    filter_popover_body_ui(ui, filters, entries);
                });
        });

    if inner.is_none() {
        filters.dismiss_date_pickers();
    }

    let button = button
        .on_hover_text(&hover_text)
        .accessible_name(accessible_name);
    if active_before > 0 || attention_before.is_some() {
        button.ctx.accesskit_node_builder(button.id, |node| {
            node.set_description(hover_text.as_str());
        });
    }

    if filters.applied_range() != applied_before || filters.draft_attention() != attention_before {
        ui.ctx().request_repaint();
    }
    inner.is_some()
}

fn filters_toolbar_button(
    ui: &egui::Ui,
    active_count: usize,
    attention: Option<RangeFeedbackSeverity>,
) -> Button<'static> {
    let base_text = if active_count > 0 {
        format!("{ICON_FUNNEL} {FILTERS_LABEL} ({active_count})")
    } else {
        format!("{ICON_FUNNEL} {FILTERS_LABEL}")
    };
    let status_badge =
        attention.map(|severity| feedback_icon_and_color(ui.visuals().dark_mode, severity));
    let button = match status_badge {
        None => Button::new(base_text),
        Some((icon, color)) => {
            let font_id = FontSelection::Default.resolve(ui.style());
            let text_color = ui.visuals().text_color();
            let mut job = LayoutJob::default();
            job.append(
                &base_text,
                0.0,
                TextFormat::simple(font_id.clone(), text_color),
            );
            job.append(&format!(" {icon}"), 0.0, TextFormat::simple(font_id, color));
            Button::new(job).stroke(Stroke::new(FIELD_STATUS_STROKE_WIDTH_PX, color))
        }
    };
    button.selected(active_count > 0)
}

fn filters_button_hover(
    applied_range: AppliedRangeFilters,
    attention: Option<RangeFeedbackSeverity>,
) -> String {
    match (applied_range.summary(), attention) {
        (None, None) => FILTERS_HOVER.to_owned(),
        (Some(summary), None) => summary,
        (None, Some(RangeFeedbackSeverity::Editing)) => {
            "Finish entering the start date filter or clear it".to_owned()
        }
        (None, Some(RangeFeedbackSeverity::Invalid)) => {
            "A filter input is invalid. Click to fix or clear it.".to_owned()
        }
        (Some(summary), Some(RangeFeedbackSeverity::Editing)) => {
            format!("{summary}\nA date draft is incomplete and the previous range stays applied.")
        }
        (Some(summary), Some(RangeFeedbackSeverity::Invalid)) => {
            format!("{summary}\nA filter input is invalid and the previous range stays applied.")
        }
    }
}

fn filter_popover_body_ui(
    ui: &mut egui::Ui,
    filters: &mut HistoryFilters,
    entries: &[RecordingEntry],
) {
    let picker_was_open_last_frame = filters.date_picker_open_last_frame();
    let calendar_context = CalendarPickerContext::from_entries(entries);
    let mut from_row = None;
    let mut to_row = None;

    Grid::new(FILTER_POINTS_GRID_ID)
        .num_columns(2)
        .spacing(FILTER_GRID_SPACING_PX)
        .show(ui, |ui| {
            ui.label("Points");
            ui.horizontal(|ui| {
                let min_response =
                    filters
                        .points_mut()
                        .edit_draft(RangeBound::Lower, ui, |ui, draft| {
                            ui.add(
                                TextEdit::singleline(draft)
                                    .desired_width(POINTS_FIELD_WIDTH_PX)
                                    .hint_text("Min"),
                            )
                            .accessible_name(MIN_POINTS_LABEL)
                        });

                ui.label(EN_DASH);

                let max_response =
                    filters
                        .points_mut()
                        .edit_draft(RangeBound::Upper, ui, |ui, draft| {
                            ui.add(
                                TextEdit::singleline(draft)
                                    .desired_width(POINTS_FIELD_WIDTH_PX)
                                    .hint_text("Max"),
                            )
                            .accessible_name(MAX_POINTS_LABEL)
                        });

                paint_field_status_outline(
                    ui,
                    min_response.rect,
                    filters.points().visual(RangeBound::Lower),
                );
                paint_field_status_outline(
                    ui,
                    max_response.rect,
                    filters.points().visual(RangeBound::Upper),
                );
            });
            ui.end_row();
        });

    if let Some(feedback) = filters.points().feedback() {
        range_feedback_ui(ui, feedback);
    }

    ui.add_space(FILTER_SECTION_SPACING_PX);
    ui.label(format!("{ICON_CALENDAR_DOTS} {STARTED_UTC_LABEL}"))
        .on_hover_text(STARTED_UTC_HOVER);

    Grid::new(FILTER_DATES_GRID_ID)
        .num_columns(2)
        .spacing(FILTER_GRID_SPACING_PX)
        .show(ui, |ui| {
            from_row = Some(date_bound_row_ui(
                ui,
                filters,
                &calendar_context,
                RangeBound::Lower,
            ));
            to_row = Some(date_bound_row_ui(
                ui,
                filters,
                &calendar_context,
                RangeBound::Upper,
            ));
        });

    if let Some(row) = from_row {
        paint_field_status_outline(
            ui,
            row.input_rect,
            filters.dates().visual(RangeBound::Lower),
        );
    }
    if let Some(row) = to_row {
        paint_field_status_outline(
            ui,
            row.input_rect,
            filters.dates().visual(RangeBound::Upper),
        );
    }

    if let Some(feedback) = filters.dates().feedback() {
        range_feedback_ui(ui, feedback);
    }

    let from_picker_interaction = from_row.map_or_default(|row| row.picker);
    let to_picker_interaction = to_row.map_or_default(|row| row.picker);

    let mut date_picker_open = from_picker_interaction.open || to_picker_interaction.open;
    let picker_button_clicked = from_picker_interaction.clicked || to_picker_interaction.clicked;
    let picker_just_saved = from_picker_interaction.saved || to_picker_interaction.saved;

    if picker_was_open_last_frame && date_picker_open {
        // The first Escape press closes only the calendar picker. Consume Escape before the
        // Filters popover reads it.
        if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            filters.dates_mut().reset_pickers();
            date_picker_open = false;
            ui.ctx().request_repaint();
        } else if !picker_button_clicked
            && !picker_just_saved
            && ui.input(|input| input.pointer.any_click())
        {
            let popover_layer = ui.layer_id();
            let hit_layer = ui
                .input(|input| input.pointer.interact_pos())
                .and_then(|pos| ui.ctx().layer_id_at(pos));
            if hit_layer == Some(popover_layer) {
                filters.dates_mut().reset_pickers();
                date_picker_open = false;
                ui.ctx().request_repaint();
            } else if hit_layer.is_none_or(|layer| layer.order != Order::Foreground) {
                filters.dates_mut().reset_pickers();
                date_picker_open = false;
                ui.close();
            }
        }
    }
    filters.set_date_picker_open(date_picker_open);
    if picker_was_open_last_frame != date_picker_open {
        ui.ctx().request_repaint();
    }

    ui.separator();
    let has_range_state = filters.has_range_state();
    ui.horizontal(|ui| {
        if ui
            .add_enabled(has_range_state, Button::new(CLEAR_RANGE_FILTERS_LABEL))
            .on_hover_text(CLEAR_RANGE_FILTERS_HOVER)
            .on_disabled_hover_text(CLEAR_RANGE_FILTERS_DISABLED_HOVER)
            .clicked()
        {
            filters.clear_ranges();
        }
    });
}

struct CalendarPickerContext {
    fallback_date: Date,
    min_year: i16,
    max_year: i16,
}

impl CalendarPickerContext {
    fn from_entries(entries: &[RecordingEntry]) -> Self {
        let today = Offset::UTC.to_datetime(Timestamp::now()).date();
        let mut newest_start_us: Option<i64> = None;
        let mut min_year = EARLIEST_PICKABLE_YEAR;
        let mut max_year = today.year().saturating_add(FUTURE_PICKABLE_YEARS);

        for entry in entries {
            let Some(start_us) = entry.meta.time_range.map(NavPointTimeRange::start_us) else {
                continue;
            };
            newest_start_us = Some(newest_start_us.map_or(start_us, |newest| newest.max(start_us)));
            if let Ok(timestamp) = Timestamp::from_microsecond(start_us) {
                let year = Offset::UTC.to_datetime(timestamp).date().year();
                min_year = min_year.min(year);
                max_year = max_year.max(year);
            }
        }

        let fallback_date = newest_start_us
            .and_then(|start_us| Timestamp::from_microsecond(start_us).ok())
            .map_or(today, |timestamp| Offset::UTC.to_datetime(timestamp).date());

        Self {
            fallback_date,
            min_year,
            max_year: max_year.min(Date::MAX.year()),
        }
    }

    fn years_covering(&self, date: Date) -> RangeInclusive<i16> {
        let start = self.min_year.min(date.year());
        let end = self.max_year.max(date.year()).min(Date::MAX.year());
        start..=end
    }
}

struct DatePickerField<'a> {
    date: &'a mut Date,
    salt: &'a str,
    years: RangeInclusive<i16>,
    accessible_name: &'static str,
    hover_text: String,
    synced_date: Option<Date>,
}

#[derive(Clone, Copy, Default)]
struct DatePickerInteraction {
    clicked: bool,
    open: bool,
    saved: bool,
}

#[derive(Clone, Copy)]
struct DateBoundRowOutcome {
    input_rect: egui::Rect,
    picker: DatePickerInteraction,
}

fn date_bound_row_ui(
    ui: &mut egui::Ui,
    filters: &mut HistoryFilters,
    calendar_context: &CalendarPickerContext,
    bound: RangeBound,
) -> DateBoundRowOutcome {
    let (row_label, input_label, picker_label, hover_role, salt_prefix, other_bound) = match bound {
        RangeBound::Lower => (
            "From",
            DATE_FROM_LABEL,
            DATE_FROM_PICKER_LABEL,
            "earliest",
            DATE_FROM_PICKER_ID_PREFIX,
            RangeBound::Upper,
        ),
        RangeBound::Upper => (
            "To",
            DATE_TO_LABEL,
            DATE_TO_PICKER_LABEL,
            "latest",
            DATE_TO_PICKER_ID_PREFIX,
            RangeBound::Lower,
        ),
    };
    let mut input_rect = egui::Rect::NOTHING;
    let mut interaction = DatePickerInteraction::default();
    ui.weak(row_label);
    ui.horizontal(|ui| {
        let response = filters.dates_mut().edit_draft(bound, ui, |ui, draft| {
            ui.add(
                TextEdit::singleline(draft)
                    .desired_width(DATE_FIELD_WIDTH_PX)
                    .hint_text(DATE_HINT),
            )
            .accessible_name(input_label)
        });
        input_rect = response.rect;

        let mut picker_date = filters
            .dates()
            .picker_date(bound, calendar_context.fallback_date);
        let years = calendar_context.years_covering(picker_date);
        let salt = format!("{salt_prefix}{}", filters.dates().picker_generation(bound));
        let synced_date = filters.dates().synced_date(bound);
        interaction = date_picker_button_ui(
            ui,
            DatePickerField {
                date: &mut picker_date,
                salt: &salt,
                years,
                accessible_name: picker_label,
                hover_text: date_picker_hover(hover_role, synced_date),
                synced_date,
            },
        );
        if interaction.saved {
            filters.dates_mut().apply_picked(bound, picker_date);
        }
        if interaction.clicked {
            filters.dates_mut().reset_picker(other_bound);
        }
    });
    ui.end_row();
    DateBoundRowOutcome {
        input_rect,
        picker: interaction,
    }
}

fn date_picker_button_ui(
    ui: &mut egui::Ui,
    DatePickerField {
        date,
        salt,
        years,
        accessible_name,
        hover_text,
        synced_date,
    }: DatePickerField<'_>,
) -> DatePickerInteraction {
    // DatePickerButton passes `self.id_salt: Option<&str>` to `make_persistent_id`.
    let picker_area_id = ui.make_persistent_id(Some(salt));
    let picker_layer = LayerId::new(Order::Foreground, picker_area_id);
    let response = ui
        .add(
            DatePickerButton::new(date)
                .id_salt(salt)
                .show_icon(false)
                .format(ICON_CALENDAR_DOTS)
                .start_end_years(years)
                .highlight_weekends(false),
        )
        .on_hover_text(&hover_text)
        .accessible_name(accessible_name);
    if let Some(synced) = synced_date {
        response.ctx.accesskit_node_builder(response.id, |node| {
            node.set_value(synced.to_string());
        });
    }
    let saved = response.changed();
    let clicked = response.clicked();
    let open = !saved && ui.ctx().memory(|mem| mem.areas().is_visible(&picker_layer));
    DatePickerInteraction {
        clicked,
        open,
        saved,
    }
}

fn date_picker_hover(bound_label: &str, synced_date: Option<Date>) -> String {
    match synced_date {
        Some(date) => format!("Pick {bound_label} start date in UTC ({date})"),
        None => format!("Pick {bound_label} start date in UTC"),
    }
}

fn paint_field_status_outline(ui: &egui::Ui, rect: egui::Rect, status: FieldVisualStatus) {
    let color = match status {
        FieldVisualStatus::Editing => gt_ui_theme::warning_amber(ui.visuals().dark_mode),
        FieldVisualStatus::Invalid => gt_ui_theme::error_indicator(ui.visuals().dark_mode),
        FieldVisualStatus::Normal => return,
    };
    ui.painter().rect_stroke(
        rect,
        ui.visuals().widgets.inactive.corner_radius,
        Stroke::new(FIELD_STATUS_STROKE_WIDTH_PX, color),
        StrokeKind::Inside,
    );
}

fn range_feedback_ui(ui: &mut egui::Ui, feedback: RangeFeedback) {
    let (icon, color) = feedback_icon_and_color(ui.visuals().dark_mode, feedback.severity);
    ui.label(
        RichText::new(format!("{icon} {}", feedback.message))
            .small()
            .color(color),
    );
    if feedback.retaining_previous {
        ui.label(RichText::new(PREVIOUS_RANGE_APPLIED_NOTE).small().weak());
    }
}

fn feedback_icon_and_color(
    dark_mode: bool,
    severity: RangeFeedbackSeverity,
) -> (&'static str, Color32) {
    match severity {
        RangeFeedbackSeverity::Editing => (ICON_WARNING, gt_ui_theme::warning_amber(dark_mode)),
        RangeFeedbackSeverity::Invalid => {
            (ICON_WARNING_CIRCLE, gt_ui_theme::error_indicator(dark_mode))
        }
    }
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
    child_modal: ChildModalState,
    shelved_track_count: usize,
    deleting_shelved_tracks: bool,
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
                    let can_prune = writes_recordings && !child_modal.blocks_prune();
                    let prune_disabled_hover = if !writes_recordings {
                        READ_ONLY_RECORDING_HISTORY_HOVER
                    } else {
                        CHILD_MODAL_OPEN_HOVER
                    };

                    let prune_text = destructive_button_text(ui, PRUNE_LABEL, can_prune);
                    if ui
                        .add_enabled(can_prune, Button::new(prune_text))
                        .on_hover_text(PRUNE_HOVER)
                        .on_disabled_hover_text(prune_disabled_hover)
                        .clicked()
                    {
                        action = Some(ToolbarAction::OpenPrune);
                        ui.close();
                    }

                    let delete_shelved_label = if shelved_track_count > 0 {
                        format!("Delete shelved tracks ({shelved_track_count})…")
                    } else {
                        "Delete shelved tracks…".to_owned()
                    };
                    let can_delete_shelved = shelved_track_count > 0
                        && writes_recordings
                        && !child_modal.is_open()
                        && !deleting_shelved_tracks;
                    let delete_shelved_text =
                        destructive_button_text(ui, &delete_shelved_label, can_delete_shelved);
                    if ui
                        .add_enabled(can_delete_shelved, Button::new(delete_shelved_text))
                        .on_hover_text(DELETE_SHELVED_HOVER)
                        .on_disabled_hover_text(if !writes_recordings {
                            READ_ONLY_RECORDING_HISTORY_HOVER
                        } else if child_modal.is_open() {
                            CHILD_MODAL_OPEN_HOVER
                        } else if deleting_shelved_tracks {
                            DELETING_SHELVED_TRACKS_HOVER
                        } else {
                            NO_SHELVED_TRACKS_HOVER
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

fn bounded_popover_height(ui: &egui::Ui, preferred_max: f32) -> f32 {
    let viewport_budget =
        (ui.ctx().content_rect().height() - POPOVER_VIEWPORT_MARGIN_PX).max(POPOVER_MIN_HEIGHT_PX);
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

pub(in crate::app) const SEARCH_RECORDINGS_LABEL: &str = "Search recordings";
pub(in crate::app) const CLEAR_SEARCH_LABEL: &str = "Clear search";
pub(in crate::app) const FILTERS_LABEL: &str = "Filters";
pub(in crate::app) const CLEAR_RANGE_FILTERS_LABEL: &str = "Clear range filters";
pub(in crate::app) const MIN_POINTS_LABEL: &str = "Minimum point count";
pub(in crate::app) const MAX_POINTS_LABEL: &str = "Maximum point count";
pub(in crate::app) const DATE_FROM_LABEL: &str = "Start date from";
pub(in crate::app) const DATE_TO_LABEL: &str = "Start date to";
pub(in crate::app) const DATE_FROM_PICKER_LABEL: &str = "Pick start date from";
pub(in crate::app) const DATE_TO_PICKER_LABEL: &str = "Pick start date to";
pub(in crate::app) const SORT_BY_LABEL: &str = "Sort by";
pub(in crate::app) const SORT_DIRECTION_LABEL: &str = "Sort direction";
pub(in crate::app) const READ_ONLY_STATUS_LABEL: &str = "Read-only";
pub(in crate::app) const STORAGE_SETTINGS_LABEL: &str = "Storage and settings";
pub(in crate::app) const PRUNE_LABEL: &str = "Prune…";

pub(super) const CLEAR_SEARCH_HOVER: &str = "Clear search";
pub(super) const CLEAR_RANGE_FILTERS_HOVER: &str = "Clear point count and date range filters";
pub(in crate::app) const NO_RECORDINGS_TO_FILTER_HOVER: &str = "No recordings in history to filter";

const STARTED_UTC_LABEL: &str = "Started UTC";
const STARTED_UTC_HOVER: &str =
    "Filter by earliest navigation timestamp in UTC. Both chosen dates are included.";

const SEARCH_FIELD_ID: &str = "history_search_recordings";
const FILTER_POINTS_GRID_ID: &str = "history_filter_points_grid";
const FILTER_DATES_GRID_ID: &str = "history_filter_dates_grid";
const DATE_FROM_PICKER_ID_PREFIX: &str = "history_date_from_picker_";
const DATE_TO_PICKER_ID_PREFIX: &str = "history_date_to_picker_";
const TOOLBAR_SORT_ID: &str = "history_toolbar_sort";

const SEARCH_RECORDINGS_HOVER: &str = "Match recording titles, identities, or devices";
const FILTERS_HOVER: &str = "Filter recordings by point count or start date";
const CLEAR_RANGE_FILTERS_DISABLED_HOVER: &str = "No point or date filters are set";
const SORT_BY_HOVER: &str = "Choose the column used to order recordings";
const STORAGE_SETTINGS_HOVER: &str = "Storage settings and maintenance";
const PRUNE_HOVER: &str = "Delete stored recordings by age, total size or count";
const DELETE_SHELVED_HOVER: &str =
    "Permanently delete every shelved track from the original recordings";
const NO_SHELVED_TRACKS_HOVER: &str = "No shelved tracks to delete";

const DATE_HINT: &str = "YYYY-MM-DD";

const EARLIEST_PICKABLE_YEAR: i16 = 1970;
const FUTURE_PICKABLE_YEARS: i16 = 10;

const FILTER_GRID_SPACING_PX: [f32; 2] = [8.0, 6.0];
const FILTER_SECTION_SPACING_PX: f32 = 6.0;
const FIELD_STATUS_STROKE_WIDTH_PX: f32 = 1.5;
const READ_ONLY_BADGE_FILL_ALPHA: f32 = 0.14;
const READ_ONLY_BADGE_STROKE_WIDTH_PX: f32 = 1.0;
const READ_ONLY_BADGE_STROKE_ALPHA: f32 = 0.45;
const READ_ONLY_BADGE_CORNER_RADIUS_PX: u8 = 4;

const SEARCH_WIDTH_FRACTION: f32 = 0.35;
const SEARCH_MIN_WIDTH_PX: f32 = 160.0;
const SEARCH_MAX_WIDTH_PX: f32 = 260.0;
const SEARCH_FIELD_FLOOR_PX: f32 = 80.0;
const POINTS_FIELD_WIDTH_PX: f32 = 68.0;
const DATE_FIELD_WIDTH_PX: f32 = 96.0;
const FILTER_POPOVER_MAX_WIDTH_PX: f32 = 320.0;
const STORAGE_POPOVER_MAX_WIDTH_PX: f32 = 340.0;
const POPOVER_MIN_WIDTH_PX: f32 = 200.0;
const POPOVER_MIN_HEIGHT_PX: f32 = 120.0;
const POPOVER_MAX_HEIGHT_PX: f32 = 380.0;
const POPOVER_VIEWPORT_MARGIN_PX: f32 = 24.0;
const TOOLBAR_BOTTOM_SPACING_PX: f32 = 4.0;
