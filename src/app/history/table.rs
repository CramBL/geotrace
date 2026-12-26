use std::ops::RangeInclusive;

use egui::scroll_area::ScrollAreaOutput;
use egui::style::TableStyle;
use egui::{
    Button, ComboBox, Event, Grid, Label, PointerButton, Popup, RichText, Role, Sense,
    SetOpenCommand, Spinner, StrokeKind, TextEdit, TextWrapMode, WidgetInfo,
};
use egui_extras::{Column, TableBody, TableBuilder, TableRow};
use egui_phosphor::regular::ARROW_CLOCKWISE as ICON_RETRY;
use egui_phosphor::regular::CHECK as ICON_CHECK;
use egui_phosphor::regular::DOTS_THREE as ICON_MORE;
use egui_phosphor::regular::NOTE as ICON_NOTE;
use egui_phosphor::regular::PAPERCLIP as ICON_PAPERCLIP;
use egui_phosphor::regular::SLIDERS_HORIZONTAL as ICON_SLIDERS_HORIZONTAL;
use egui_phosphor::regular::TRASH as ICON_TRASH;
use egui_phosphor::regular::WARNING as ICON_WARNING;
use gt_fmt::UTC_MINUTE_FORMAT;
use gt_pending_writes::WriteAccess;
use gt_store::{
    ChannelSummary, DatabaseRef, NavPointTimeRange, RecordingEntry, RecordingMeta,
    StoredTrackSnapshot, TrackState,
};
use gt_ui_components::{
    ActionPresentation, ColumnBudget, ColumnFallback, ColumnPlan, ColumnRole, ColumnSpec,
    DetailsTooltip, MetadataView,
};
use gt_ui_theme::EM_DASH;
use gt_ui_theme::buttons::{self, FramelessIconButton, SortHeaderButton};
use gt_ui_theme::labels;
use jiff::{SignedDuration, Timestamp};
use strum::IntoEnumIterator as _;

use super::delete_recording_prompt::DeleteRecordingTarget;
use super::presentation::PresentedRecording;
use super::row_actions::{self, RecordingSecondaryAction, RecordingSecondaryMenu};
use super::selection::{
    DoubleClickOrigin, ListingFocusScope, ListingKeyCommand, PageViewport, RecordingSelection,
    ResolvedSelection,
};
use super::shelf::{InitialShelfTracks, ShelfRefreshState, ShelfState, ShelfTracks};
use super::{HistorySort, REFRESHING_LABEL, RETRY_LABEL, RenameEdit, SortColumn};
use crate::app::history_db::HistoryWorker;
use crate::app::history_row_opens::{HistoryRowOpens, RowOpenState};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

pub(super) fn history_table(
    ui: &mut egui::Ui,
    HistoryTable {
        max_listing_height,
        visible,
        entries,
        entries_revision,
        loaded_metas,
        row_opens,
        worker,
        rename,
        selection,
        listing_viewport_rect_last_frame,
        listing_keyboard_enabled,
        shelf,
        shelf_raised_the_delete,
        delete_recording_requested,
        open_requested,
        sort,
        write_access,
    }: HistoryTable<'_>,
) {
    shelf.request_if_needed(worker);
    let listing = listing_rows(visible, shelf);
    let row_heights = RowHeightSpec::measure(ui);
    let listing_row_heights: Vec<f32> = listing
        .iter()
        .map(|row| row_heights.for_listing_row(row))
        .collect();
    let header_height = row_heights.single_line;
    // Reserve the header row before sizing the scrolling body.
    let max_scroll_height = (max_listing_height - header_height).max(0.0);

    let floors = metadata_column_floors(ui, entries, entries_revision);
    let plan = floors.column_plan(ui);
    let sort_height = hidden_sort_controls_ui(ui, &plan, sort);
    if plan.fallback == ColumnFallback::HorizontalScroll {
        ui.set_min_width(plan.width + ui.spacing().scroll.allocated_width());
    }

    let body_max_height = (max_scroll_height - sort_height).max(0.0);
    let table_style = ui.visuals().table;
    let row_overhead = table_style.cell_margin.sum().y + table_style.row_stroke.width;
    let visible_strides: Vec<f32> = visible
        .iter()
        .map(|presented| row_heights.for_recording(*presented) + row_overhead)
        .collect();
    let min_stride = row_heights.single_line + row_overhead;
    let viewport_height = listing_viewport_rect_last_frame
        .as_ref()
        .map_or(body_max_height, egui::Rect::height)
        .max(min_stride);

    let focus_scope = ListingFocusScope::new();
    let listing_focused_before_body = listing_keyboard_enabled && focus_scope.has_focus(ui);
    if listing_focused_before_body {
        apply_listing_keyboard_commands(
            ui.ctx(),
            selection,
            visible,
            PageViewport {
                visible_strides: &visible_strides,
                viewport_height,
            },
            loaded_metas,
            row_opens,
            open_requested,
        );
    }

    let scroll_to_listing_row = selection.take_pending_scroll_to().and_then(|target| {
        listing.iter().position(|row| {
            matches!(
                row,
                ListingRow::Recording(presented) if presented.entry.db_ref == target
            )
        })
    });

    let mut table = TableBuilder::new(ui)
        .id_salt(HISTORY_TABLE_ID)
        .striped(true)
        .sense(Sense::CLICK)
        .animate_scrolling(false)
        .edge_margin(egui::Vec2b::FALSE)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .auto_shrink([false, true])
        .max_scroll_height(body_max_height)
        .min_scrolled_height(0.0);
    if let Some(row_index) = scroll_to_listing_row {
        table = table.scroll_to_row(row_index, None);
    }
    for column in &plan.columns {
        table = table.column(Column::exact(column.width).clip(true));
    }

    let mut table = table.header(header_height, |mut header| {
        for column in &plan.columns {
            header.col(|ui| {
                if let HistoryColumn::Sortable(column) = column.key {
                    sort_header(ui, column, sort);
                }
            });
        }
    });

    let focus_rect = {
        let table_ui = table.ui_mut();
        let fallback = table_ui.available_rect_before_wrap();
        listing_viewport_rect_last_frame
            .filter(|rect| rect.height() >= 1.0 && rect.width() >= 1.0)
            .unwrap_or(fallback)
            .intersect(table_ui.clip_rect())
    };
    let focus_response = focus_scope.register_ui(table.ui_mut(), focus_rect);
    let double_click_origin = frame_double_click_origin(table.ui_mut().ctx());

    let selected_db_ref = selection
        .resolve(visible)
        .visible()
        .map(|selected| selected.entry().db_ref.clone());
    let mut selected_row_focus_rect = None;
    let mut row_events = BodyPointerEvents::default();
    let mut shelf_retry_requested = false;

    let body_output = table.body(|mut body| {
        let geometry = BodyRowGeometry::from_body(&mut body, &listing_row_heights);
        let ctx = body.ui_mut().ctx().clone();
        let any_drag = ctx.dragged_id().is_some();

        let render_listing_row = |mut row: TableRow<'_, '_>| {
            let row_index = row.index();
            let Some(listing_row) = listing.get(row_index) else {
                return;
            };
            let Some(row_rect) = geometry.row_rect(row_index) else {
                return;
            };
            let visible_row_rect = row_rect.intersect(geometry.clip_rect);

            match listing_row {
                ListingRow::Recording(presented) => {
                    let presented = *presented;
                    let entry = presented.entry;
                    let open_state = open_state_for_entry(entry, loaded_metas, row_opens);
                    let is_selected = selected_db_ref
                        .as_ref()
                        .is_some_and(|selected| *selected == entry.db_ref);
                    let pointer_on_row_layer =
                        ctx.rect_contains_pointer(geometry.layer_id, visible_row_rect);
                    row.set_selected(is_selected);
                    row.set_hovered(!any_drag && pointer_on_row_layer);

                    let renaming_this_row = rename
                        .as_ref()
                        .is_some_and(|edit| edit.identity == entry.db_ref.identity);
                    let secondary_menu = RecordingSecondaryMenu::for_entry(entry, write_access);
                    let row_controls = render_row(
                        &mut row,
                        RecordingRowRender {
                            presented,
                            open_state,
                            open_slot_width: floors.open_slot,
                            row_heights,
                            open_requested,
                            delete_recording_requested,
                            secondary_menu: &secondary_menu,
                            worker,
                            rename,
                            shelf,
                            plan: &plan,
                        },
                    );
                    let row_response = row.response();
                    if is_selected {
                        selected_row_focus_rect = Some(row_rect);
                    }
                    handle_recording_row_interaction(RecordingRowInteraction {
                        entry,
                        open_state,
                        row_rect,
                        row_response: &row_response,
                        row_controls,
                        renaming_this_row,
                        pointer_on_row_layer,
                        listing_focused_before_body,
                        double_click_origin,
                        secondary_menu: &secondary_menu,
                        selection,
                        open_requested,
                        delete_recording_requested,
                        worker,
                        rename,
                        selected_row_focus_rect: &mut selected_row_focus_rect,
                        events: &mut row_events,
                    });
                }
                ListingRow::Shelf(shelf_row) => {
                    row.set_selected(false);
                    row.set_hovered(false);
                    render_shelf_row(
                        &mut row,
                        ShelfRowRender {
                            shelf_row,
                            plan: &plan,
                            recording: shelf.recording(),
                            track_snapshot: shelf.snapshot(),
                            error_message: shelf.error_message(),
                            worker,
                            raised_the_delete: shelf_raised_the_delete,
                            retry_requested: &mut shelf_retry_requested,
                            write_access,
                        },
                    );
                }
            }
        };

        let uniform_height = listing_row_heights.first().copied().filter(|&first| {
            listing_row_heights
                .iter()
                .all(|height| height.to_bits() == first.to_bits())
        });
        if let Some(height) = uniform_height {
            body.rows(height, listing.len(), render_listing_row);
        } else {
            body.heterogeneous_rows(listing_row_heights.iter().copied(), render_listing_row);
        }
    });

    if row_events.nested_control_clicked
        || (ui.input(|input| input.pointer.primary_clicked()) && !row_events.row_primary_clicked)
    {
        selection.clear_primary_click();
    }
    if row_events.focus_requested {
        focus_response.request_focus();
    }
    if listing_keyboard_enabled && focus_scope.has_focus(ui) {
        focus_scope.lock_vertical_arrows(ui);
    }

    let min_viewport_height = listing_row_heights
        .first()
        .copied()
        .unwrap_or(row_heights.single_line);
    let viewport_rect = body_viewport_rect(&body_output, &table_style, min_viewport_height);
    *listing_viewport_rect_last_frame = Some(viewport_rect);

    let listing_focused =
        listing_keyboard_enabled && (focus_scope.has_focus(ui) || row_events.focus_requested);
    if listing_focused {
        if let Some(row_rect) = selected_row_focus_rect {
            ui.painter().with_clip_rect(viewport_rect).rect_stroke(
                row_rect,
                0,
                ui.visuals().selection.stroke,
                StrokeKind::Inside,
            );
        }
        focus_scope.draw_focus(ui, viewport_rect.intersect(ui.clip_rect()));
    }

    if shelf_retry_requested {
        shelf.retry(worker);
    }
}

#[derive(Clone, Copy)]
struct RowHeightSpec {
    body_height: f32,
    single_line: f32,
    two_line_content: f32,
    two_line: f32,
}

impl RowHeightSpec {
    fn measure(ui: &egui::Ui) -> Self {
        let body_height = ui.text_style_height(&egui::TextStyle::Body);
        let small_height = ui.text_style_height(&egui::TextStyle::Small);
        let single_line = body_height + ROW_VERTICAL_PADDING;
        let two_line_content = body_height + SECONDARY_LINE_GAP + small_height;
        let two_line = (two_line_content + ROW_VERTICAL_PADDING).max(single_line);
        Self {
            body_height,
            single_line,
            two_line_content,
            two_line,
        }
    }

    fn content_height(self, presented: PresentedRecording<'_>) -> f32 {
        if presented.presentation.secondary_line().is_some() {
            self.two_line_content
        } else {
            self.body_height
        }
    }

    fn for_recording(self, presented: PresentedRecording<'_>) -> f32 {
        if presented.presentation.secondary_line().is_some() {
            self.two_line
        } else {
            self.single_line
        }
    }

    fn for_listing_row(self, row: &ListingRow<'_>) -> f32 {
        match row {
            ListingRow::Recording(presented) => self.for_recording(*presented),
            ListingRow::Shelf(_) => self.single_line,
        }
    }
}

struct BodyRowGeometry {
    layer_id: egui::LayerId,
    clip_rect: egui::Rect,
    row_x_range: RangeInclusive<f32>,
    row_y_ranges: Vec<RangeInclusive<f32>>,
}

impl BodyRowGeometry {
    fn from_body(body: &mut TableBody<'_>, row_heights: &[f32]) -> Self {
        let (layer_id, clip_rect, origin, margin, column_stroke_width, row_stroke_width) = {
            let body_ui = body.ui_mut();
            let style = body_ui.visuals().table;
            (
                body_ui.layer_id(),
                body_ui.clip_rect(),
                body_ui.available_rect_before_wrap().left_top(),
                style.cell_margin,
                style.column_stroke.width,
                style.row_stroke.width,
            )
        };
        let widths = body.widths();
        let outer_width = widths.iter().sum::<f32>()
            + widths.len() as f32 * margin.sum().x
            + widths.len().saturating_sub(1) as f32 * column_stroke_width;
        let left = origin.x + f32::from(margin.left);
        let right = origin.x + outer_width - f32::from(margin.right);

        // Accumulate row positions in f64 to match TableBody::heterogeneous_rows.
        let margin_y = f64::from(margin.sum().y);
        let margin_bottom = f64::from(margin.bottom);
        let line_width = f64::from(row_stroke_width);
        let mut next_top = f64::from(origin.y);
        let mut row_y_ranges = Vec::with_capacity(row_heights.len());
        let last_index = row_heights.len().saturating_sub(1);
        for (index, &height) in row_heights.iter().enumerate() {
            let top = next_top;
            let bottom = top + f64::from(height) + margin_y;
            let is_last = index == last_index;
            let painted_bottom = if is_last {
                bottom - margin_bottom
            } else {
                bottom
            };
            row_y_ranges.push((top as f32)..=(painted_bottom as f32));
            next_top = if is_last { bottom } else { bottom + line_width };
        }

        Self {
            layer_id,
            clip_rect,
            row_x_range: left..=right,
            row_y_ranges,
        }
    }

    fn row_rect(&self, row_index: usize) -> Option<egui::Rect> {
        let y_range = self.row_y_ranges.get(row_index)?.clone();
        Some(egui::Rect::from_x_y_ranges(
            self.row_x_range.clone(),
            y_range,
        ))
    }
}

fn body_viewport_rect(
    body_output: &ScrollAreaOutput<()>,
    table_style: &TableStyle,
    min_height: f32,
) -> egui::Rect {
    let painted_content_bottom = body_output.inner_rect.top()
        - body_output.state.clamped_offset().y
        + body_output.content_size.y
        - f32::from(table_style.cell_margin.bottom);
    let body_bottom = painted_content_bottom.min(body_output.inner_rect.bottom());
    if body_bottom - body_output.inner_rect.top() >= 1.0 {
        egui::Rect::from_x_y_ranges(
            body_output.inner_rect.x_range(),
            body_output.inner_rect.top()..=body_bottom,
        )
    } else {
        egui::Rect::from_min_size(
            body_output.inner_rect.left_top(),
            egui::vec2(body_output.inner_rect.width().max(1.0), min_height),
        )
    }
}

fn frame_double_click_origin(ctx: &egui::Context) -> DoubleClickOrigin {
    let primary_releases = ctx.input(|input| {
        input
            .events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    Event::PointerButton {
                        button: PointerButton::Primary,
                        pressed: false,
                        ..
                    }
                )
            })
            .count()
    });
    if primary_releases >= 2 {
        DoubleClickOrigin::SameFrame
    } else {
        DoubleClickOrigin::CrossFrame
    }
}

fn hidden_sort_controls_ui(
    ui: &mut egui::Ui,
    plan: &ColumnPlan<HistoryColumn>,
    sort: &mut HistorySort,
) -> f32 {
    let visible_sort_columns = plan
        .columns
        .iter()
        .filter(|column| matches!(column.key, HistoryColumn::Sortable(_)))
        .count();
    if visible_sort_columns >= SortColumn::iter().count() {
        return 0.0;
    }
    let response = ui.horizontal_wrapped(|ui| {
        ComboBox::new(HIDDEN_SORT_ID, "Sort by")
            .selected_text(sort.column.title())
            .show_ui(ui, |ui| {
                for column in SortColumn::iter() {
                    if ui
                        .selectable_label(sort.column == column, column.title())
                        .clicked()
                    {
                        sort.clicked(column);
                    }
                }
            });
        if ui
            .button(sort.column.order_hint(sort.direction))
            .on_hover_text("Reverse sort order")
            .clicked()
        {
            sort.clicked(sort.column);
        }
    });
    response.response.rect.height() + ui.spacing().item_spacing.y
}

fn apply_listing_keyboard_commands(
    ctx: &egui::Context,
    selection: &mut RecordingSelection,
    visible: &[PresentedRecording<'_>],
    page: PageViewport<'_>,
    loaded_metas: &[RecordingMeta],
    row_opens: &HistoryRowOpens,
    open_requested: &mut Option<DatabaseRef>,
) {
    for command in ListingFocusScope::consume_commands(ctx) {
        match command {
            ListingKeyCommand::Navigate(step) => {
                selection.navigate(step, visible, page);
            }
            ListingKeyCommand::OpenSelected => {
                if let ResolvedSelection::Visible(selected) = selection.resolve(visible) {
                    let open_state =
                        open_state_for_entry(selected.entry(), loaded_metas, row_opens);
                    if let Some(recording) = selected.open_command(open_state) {
                        *open_requested = Some(recording);
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct BodyPointerEvents {
    focus_requested: bool,
    nested_control_clicked: bool,
    row_primary_clicked: bool,
}

struct RecordingRowInteraction<'a> {
    entry: &'a RecordingEntry,
    open_state: RowOpenState<'a>,
    row_rect: egui::Rect,
    row_response: &'a egui::Response,
    row_controls: NestedControlInteraction,
    renaming_this_row: bool,
    pointer_on_row_layer: bool,
    listing_focused_before_body: bool,
    double_click_origin: DoubleClickOrigin,
    secondary_menu: &'a RecordingSecondaryMenu<'a>,
    selection: &'a mut RecordingSelection,
    open_requested: &'a mut Option<DatabaseRef>,
    delete_recording_requested: &'a mut Option<DeleteRecordingTarget>,
    worker: &'a HistoryWorker,
    rename: &'a mut Option<RenameEdit>,
    selected_row_focus_rect: &'a mut Option<egui::Rect>,
    events: &'a mut BodyPointerEvents,
}

fn handle_recording_row_interaction(
    RecordingRowInteraction {
        entry,
        open_state,
        row_rect,
        row_response,
        row_controls,
        renaming_this_row,
        pointer_on_row_layer,
        listing_focused_before_body,
        double_click_origin,
        secondary_menu,
        selection,
        open_requested,
        delete_recording_requested,
        worker,
        rename,
        selected_row_focus_rect,
        events,
    }: RecordingRowInteraction<'_>,
) {
    let blocked_by_nested_control =
        renaming_this_row || row_controls.contains_pointer || row_controls.clicked;
    if row_controls.clicked {
        events.nested_control_clicked = true;
    } else if !blocked_by_nested_control && pointer_on_row_layer {
        if row_response.clicked() || row_response.double_clicked() {
            let can_open = row_response.double_clicked()
                && selection.can_open_on_double_click(&entry.db_ref, double_click_origin);
            events.row_primary_clicked = true;
            selection.record_primary_click(entry.db_ref.clone());
            events.focus_requested = true;
            *selected_row_focus_rect = Some(row_rect);
            if can_open && open_state.allows_open() {
                *open_requested = Some(entry.db_ref.clone());
            }
        } else if listing_focused_before_body && row_response.is_pointer_button_down_on() {
            events.focus_requested = true;
        }
    }

    if renaming_this_row {
        return;
    }
    let open_command =
        if row_response.secondary_clicked() && pointer_on_row_layer && !blocked_by_nested_control {
            Some(SetOpenCommand::Bool(true))
        } else if row_response.clicked() {
            Some(SetOpenCommand::Bool(false))
        } else {
            None
        };
    Popup::context_menu(row_response)
        .id(row_context_menu_id(&entry.db_ref))
        .open_memory(open_command)
        .show(|ui| {
            if let Some(action) = secondary_menu.menu_ui(ui) {
                apply_secondary_action(action, entry, worker, rename, delete_recording_requested);
            }
        });
}

fn open_state_for_entry<'a>(
    entry: &RecordingEntry,
    loaded_metas: &[RecordingMeta],
    row_opens: &'a HistoryRowOpens,
) -> RowOpenState<'a> {
    let already_loaded = loaded_metas
        .iter()
        .any(|meta| meta.same_recording(&entry.meta));
    row_opens.state_for(&entry.db_ref, already_loaded)
}

fn row_context_menu_id(db_ref: &DatabaseRef) -> egui::Id {
    egui::Id::unique((ROW_CONTEXT_MENU_ID, db_ref))
}

#[derive(Clone, Copy, Default)]
struct NestedControlInteraction {
    clicked: bool,
    contains_pointer: bool,
}

impl NestedControlInteraction {
    fn from_response(response: &egui::Response) -> Self {
        Self {
            clicked: response.clicked(),
            contains_pointer: response.contains_pointer(),
        }
    }

    fn merge(&mut self, other: Self) {
        self.clicked |= other.clicked;
        self.contains_pointer |= other.contains_pointer;
    }
}

#[derive(Clone, Copy)]
enum HistoryColumn {
    Actions,
    Sortable(SortColumn),
}

/// Widths are measured across the complete listing to preserve alignment during
/// scrolling and filtering.
#[derive(Clone, Copy)]
struct MetadataColumnFloors {
    started: f32,
    duration: f32,
    points: f32,
    size: f32,
    logs: f32,
    open_slot: f32,
    action: f32,
}

impl MetadataColumnFloors {
    fn measure(ui: &egui::Ui, entries: &[RecordingEntry]) -> Self {
        let widest = |column: SortColumn, cell_width: fn(&egui::Ui, &RecordingEntry) -> f32| {
            let widest = entries
                .iter()
                .map(|entry| cell_width(ui, entry))
                .fold(buttons::sort_header_width(ui, column.title()), f32::max);
            whole_pixels(ui, widest)
        };
        let open_slot = open_action_slot_width(ui);
        Self {
            started: widest(SortColumn::Started, |ui, entry| {
                label_width(ui, &started_at_text(entry.meta.time_range))
            }),
            duration: widest(SortColumn::Duration, |ui, entry| {
                label_width(ui, &duration_text(entry.meta.time_range))
            }),
            points: widest(SortColumn::Points, points_cell_width),
            size: widest(SortColumn::Size, |ui, entry| {
                label_width(ui, &gt_fmt::format_bytes(entry.meta.gtd_size_bytes))
            }),
            logs: widest(SortColumn::Logs, |ui, entry| {
                attached_logs_label(entry).map_or(0.0, |label| buttons::button_width(ui, &label))
            }),
            open_slot,
            action: whole_pixels(ui, action_column_width(ui, open_slot)),
        }
    }

    fn column_plan(self, ui: &egui::Ui) -> ColumnPlan<HistoryColumn> {
        let mut specs: Vec<_> = SortColumn::iter()
            .map(|column| {
                let role = match column {
                    SortColumn::Recording => ColumnRole::Primary,
                    SortColumn::Started | SortColumn::Points => ColumnRole::Required,
                    SortColumn::Logs => ColumnRole::Optional { priority: 0 },
                    SortColumn::Duration => ColumnRole::Optional { priority: 1 },
                    SortColumn::Size => ColumnRole::Optional { priority: 2 },
                };
                ColumnSpec {
                    key: HistoryColumn::Sortable(column),
                    role,
                    minimum_width: self.of_sortable_column(column).unwrap_or_else(|| {
                        ui.text_style_height(&egui::TextStyle::Body) * RECORDING_MIN_EMS
                    }),
                }
            })
            .collect();
        let compact_width = whole_pixels(ui, recording_action_row_width(ui, self.open_slot));
        specs.push(ColumnSpec {
            key: HistoryColumn::Actions,
            role: ColumnRole::Actions { compact_width },
            minimum_width: self.action,
        });
        ColumnPlan::allocate(
            &specs,
            ColumnBudget {
                available_width: ui.available_width() - ui.spacing().scroll.allocated_width(),
                gap: ui.visuals().table.cell_margin.sum().x,
                pixels_per_point: ui.pixels_per_point(),
            },
        )
    }

    fn of_sortable_column(self, column: SortColumn) -> Option<f32> {
        match column {
            SortColumn::Recording => None,
            SortColumn::Started => Some(self.started),
            SortColumn::Duration => Some(self.duration),
            SortColumn::Points => Some(self.points),
            SortColumn::Size => Some(self.size),
            SortColumn::Logs => Some(self.logs),
        }
    }
}

/// The floors are kept until the listing they were measured from, or the scale
/// they were measured at, changes. [`MetadataColumnFloors::measure`] lays out a
/// galley per cell of every stored recording.
fn metadata_column_floors(
    ui: &egui::Ui,
    entries: &[RecordingEntry],
    entries_revision: u64,
) -> MetadataColumnFloors {
    let measured_for = FloorsMeasuredFor {
        entries_revision,
        pixels_per_point_bits: ui.pixels_per_point().to_bits(),
    };
    let pass = ui.ctx().cumulative_pass_nr();
    let id = ui.scope_id().with("history_column_floors");
    let cached = ui
        .data(|d| d.get_temp::<MeasuredColumnFloors>(id))
        .filter(|cached| cached.measured_for == measured_for);
    if let Some(cached) = cached
        && (cached.measured_again || cached.first_measured_on_pass == pass)
    {
        return cached.floors;
    }
    let floors = MetadataColumnFloors::measure(ui, entries);
    let measured = MeasuredColumnFloors {
        measured_for,
        floors,
        first_measured_on_pass: cached.map_or(pass, |cached| cached.first_measured_on_pass),
        measured_again: cached.is_some(),
    };
    ui.data_mut(|d| d.insert_temp(id, measured));
    floors
}

/// The floors the cache holds, what they were measured from, and the pass the
/// first measurement of them ran in.
///
/// The floors are measured a second time, in the pass after the first
/// measurement. epaint reports a glyph it lays out for the first time from the
/// font's own advance, and the pixel-snapped width the cell draws with from the
/// next pass on, which are 0.375px apart on the delete icon at the default
/// scale.
#[derive(Clone, Copy)]
struct MeasuredColumnFloors {
    measured_for: FloorsMeasuredFor,
    floors: MetadataColumnFloors,
    first_measured_on_pass: u64,
    measured_again: bool,
}

/// What [`MetadataColumnFloors`] were measured from. A change to either leaves
/// the measured widths stale.
#[derive(Clone, Copy, PartialEq)]
struct FloorsMeasuredFor {
    entries_revision: u64,
    pixels_per_point_bits: u32,
}

fn open_action_slot_width(ui: &egui::Ui) -> f32 {
    let open = buttons::button_width(ui, OPEN_RECORDING_LABEL);
    let awaiting = buttons::button_width(ui, ICON_SLIDERS_HORIZONTAL);
    let loaded = buttons::button_width(ui, ICON_CHECK);
    let spinner = ui.text_style_height(&egui::TextStyle::Body);
    let failed = label_width(ui, ICON_WARNING)
        + FAILED_INDICATOR_GAP
        + buttons::button_width(ui, ICON_RETRY);
    open.max(awaiting).max(loaded).max(spinner).max(failed)
}

fn recording_action_row_width(ui: &egui::Ui, open_slot_width: f32) -> f32 {
    open_slot_width + ui.spacing().item_spacing.x + buttons::button_width(ui, ICON_MORE)
}

fn action_column_width(ui: &egui::Ui, open_slot_width: f32) -> f32 {
    let recording_row = recording_action_row_width(ui, open_slot_width);
    let shelf_closing_line = buttons::button_width(ui, UNSHELVE_ALL_LABEL)
        + ui.spacing().item_spacing.x
        + FramelessIconButton::new(ICON_TRASH).width(ui);
    recording_row.max(shelf_closing_line)
}

/// The width the Points column needs for `entry`: its own nav-point count with
/// the shelved-track note beside it, or the widest count a shelf line under it
/// states, whichever is wider.
pub(super) fn points_cell_width(ui: &egui::Ui, entry: &RecordingEntry) -> f32 {
    let (count, shelved_note) = points_cell_texts(entry);
    let recording_row = label_width(ui, &count)
        + shelved_note.map_or(0.0, |note| {
            ui.spacing().item_spacing.x + label_width(ui, &note)
        });
    widest_counts_a_shelf_line_states(entry.meta.nav_point_count)
        .map(|count| label_width(ui, &gt_store::format_count_suffix(count)))
        .fold(recording_row, f32::max)
}

/// The counts whose formatted form can be the widest a shelf line under a
/// recording of `nav_points` states.
///
/// A shelved track spans at most its recording's own points, and
/// [`gt_store::format_count_suffix`] does not widen with the count: 999_900
/// gives "999.9k", where the 1_000_000 above it gives "1m". Each band the
/// counts reach contributes the highest count in it and the count a tenth of a
/// step below, which is the one written with a decimal.
fn widest_counts_a_shelf_line_states(nav_points: u64) -> impl Iterator<Item = u64> {
    COUNT_FORM_BANDS
        .into_iter()
        .filter(move |band| nav_points >= band.first)
        .flat_map(move |CountFormBand { first, past_last }| {
            let highest = nav_points.min(past_last.saturating_sub(1));
            [highest, highest.saturating_sub(first / 10)]
        })
}

/// A run of counts [`gt_store::format_count_suffix`] writes in one form.
#[derive(Clone, Copy)]
struct CountFormBand {
    first: u64,
    past_last: u64,
}

fn label_width(ui: &egui::Ui, text: &str) -> f32 {
    labels::text_width(ui, text, egui::TextStyle::Body)
}

/// `width` rounded up to a whole pixel.
fn whole_pixels(ui: &egui::Ui, width: f32) -> f32 {
    let pixels_per_point = ui.pixels_per_point();
    (width * pixels_per_point).ceil() / pixels_per_point
}

/// One line of the History listing: a stored recording, or a line of the shelf
/// open under it.
enum ListingRow<'a> {
    Recording(PresentedRecording<'a>),
    Shelf(ShelfRow),
}

#[derive(Clone, Copy)]
enum ShelfErrorKind {
    Initial,
    Refresh,
}

impl ShelfErrorKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Initial => "Failed to read shelved tracks",
            Self::Refresh => "Failed to refresh shelved tracks",
        }
    }
}

/// A line of the shelf open under a recording's row.
enum ShelfRow {
    Error(ShelfErrorKind),
    /// The shelf's closing line, which unshelves every track above it.
    EveryShelvedTrack {
        refreshing: bool,
        stored_rows: Vec<usize>,
    },
    /// The worker's read of the recording's stored track table is in flight.
    Reading,
    /// One shelved track, addressed by its row in that table.
    ShelvedTrack {
        stored_row: usize,
        nav_point_count: u64,
    },
}

/// The listing's lines: every visible recording, each followed by the lines of
/// its shelf while the shelf is open on it.
fn listing_rows<'a>(visible: &[PresentedRecording<'a>], shelf: &ShelfState) -> Vec<ListingRow<'a>> {
    let mut listing = Vec::with_capacity(visible.len());
    for &presented in visible {
        listing.push(ListingRow::Recording(presented));
        let Some(open) = shelf.open_for(&presented.entry.db_ref) else {
            continue;
        };
        match &open.tracks {
            ShelfTracks::Initial(
                InitialShelfTracks::Unrequested | InitialShelfTracks::Loading(_),
            ) => {
                listing.push(ListingRow::Shelf(ShelfRow::Reading));
            }
            ShelfTracks::Initial(InitialShelfTracks::Failed(_)) => {
                listing.push(ListingRow::Shelf(ShelfRow::Error(ShelfErrorKind::Initial)));
            }
            ShelfTracks::Loaded { snapshot, refresh } => {
                if matches!(refresh, ShelfRefreshState::Failed(_)) {
                    listing.push(ListingRow::Shelf(ShelfRow::Error(ShelfErrorKind::Refresh)));
                }
                let mut stored_rows = Vec::new();
                for (stored_row, track) in snapshot.rows().iter().enumerate() {
                    if track.state != TrackState::Shelved {
                        continue;
                    }
                    stored_rows.push(stored_row);
                    listing.push(ListingRow::Shelf(ShelfRow::ShelvedTrack {
                        stored_row,
                        nav_point_count: track.end.saturating_sub(track.start),
                    }));
                }
                let refreshing = matches!(
                    refresh,
                    ShelfRefreshState::NeedsRefresh | ShelfRefreshState::Refreshing(_)
                );
                if !stored_rows.is_empty() {
                    listing.push(ListingRow::Shelf(ShelfRow::EveryShelvedTrack {
                        refreshing,
                        stored_rows,
                    }));
                } else if refreshing {
                    listing.push(ListingRow::Shelf(ShelfRow::Reading));
                }
            }
        }
    }
    listing
}

/// The caret that opens a recording's shelf, grayed out for a recording whose
/// tracks are all live.
fn shelf_caret(
    ui: &mut egui::Ui,
    entry: &RecordingEntry,
    shelf: &mut ShelfState,
) -> NestedControlInteraction {
    let open = shelf.is_open_on(&entry.db_ref);
    let has_shelved_tracks = entry.shelved_tracks > 0;
    let hover = match (has_shelved_tracks, open) {
        (false, _) => NO_SHELVED_TRACKS_HOVER,
        (true, false) => SHOW_SHELVED_TRACKS_HOVER,
        (true, true) => HIDE_SHELVED_TRACKS_HOVER,
    };
    let response = FramelessIconButton::new(gt_ui_theme::expand_arrow(open))
        .enabled(has_shelved_tracks)
        .hover_text_ui(ui, hover);
    if response.clicked() {
        shelf.toggle(entry.db_ref.clone());
    }
    NestedControlInteraction::from_response(&response)
}

/// What one line of the open shelf draws, and where it reports a press.
struct ShelfRowRender<'a> {
    shelf_row: &'a ShelfRow,
    plan: &'a ColumnPlan<HistoryColumn>,
    /// The recording the shelf is open on, and [`None`] on the frame the shelf
    /// closes under the row being drawn.
    recording: Option<&'a DatabaseRef>,
    track_snapshot: Option<&'a StoredTrackSnapshot>,
    error_message: Option<&'a str>,
    worker: &'a HistoryWorker,
    /// Set to the shelf's recording when the closing line's delete is pressed.
    /// The History window raises the confirmation over it.
    raised_the_delete: &'a mut Option<DatabaseRef>,
    retry_requested: &'a mut bool,
    write_access: WriteAccess,
}

/// Stored row numbers remain stable after deletion because the database preserves tombstones.
fn render_shelf_row(
    row: &mut TableRow<'_, '_>,
    ShelfRowRender {
        shelf_row,
        plan,
        recording,
        track_snapshot,
        error_message,
        worker,
        raised_the_delete,
        retry_requested,
        write_access,
    }: ShelfRowRender<'_>,
) {
    for column in &plan.columns {
        row.col(|ui| match column.key {
            HistoryColumn::Sortable(SortColumn::Recording) => {
                ui.add_space(ui.spacing().indent);
                match shelf_row {
                    ShelfRow::Error(kind) => {
                        let text = match error_message {
                            Some(message) => format!("{}: {message}", kind.prefix()),
                            None => kind.prefix().to_owned(),
                        };
                        ui.add(
                            Label::new(
                                RichText::new(&text)
                                    .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                            )
                            .truncate()
                            .show_tooltip_when_elided(false),
                        )
                        .on_hover_text(text);
                    }
                    ShelfRow::Reading => {
                        ui.spinner();
                        ui.weak(LOADING_SHELF_LABEL);
                    }
                    ShelfRow::ShelvedTrack { stored_row, .. } => {
                        ui.label(format!("#{}", stored_row.saturating_add(1)));
                    }
                    ShelfRow::EveryShelvedTrack {
                        refreshing,
                        stored_rows,
                    } => {
                        let count = stored_rows.len();
                        ui.weak(format!(
                            "{count} shelved {}",
                            gt_fmt::pluralize(count, "track", "tracks")
                        ));
                        if *refreshing {
                            ui.spinner();
                            ui.weak(REFRESHING_LABEL);
                        }
                    }
                }
            }
            HistoryColumn::Sortable(SortColumn::Points) => {
                if let ShelfRow::ShelvedTrack {
                    nav_point_count, ..
                } = shelf_row
                {
                    ui.with_layout(SortColumn::Points.cell_layout(), |ui| {
                        ui.add(
                            Label::new(gt_store::format_count_suffix(*nav_point_count))
                                .wrap_mode(TextWrapMode::Extend),
                        );
                    });
                }
            }
            HistoryColumn::Sortable(_) => {}
            HistoryColumn::Actions => {
                if matches!(shelf_row, ShelfRow::Reading) {
                    return;
                }
                if matches!(shelf_row, ShelfRow::Error(_)) {
                    if ui
                        .add(Button::new(RETRY_LABEL).small())
                        .on_hover_text(RETRY_SHELF_HOVER)
                        .clicked()
                    {
                        *retry_requested = true;
                    }
                    return;
                }
                let mut actions_ui = |ui: &mut egui::Ui| {
                    let writes_recordings = write_access.allows_writing();
                    let (label, hover, rows) = match shelf_row {
                        ShelfRow::Error(_) | ShelfRow::Reading => return,
                        ShelfRow::ShelvedTrack { stored_row, .. } => {
                            (UNSHELVE_LABEL, UNSHELVE_HOVER, vec![*stored_row])
                        }
                        ShelfRow::EveryShelvedTrack { stored_rows, .. } => {
                            (UNSHELVE_ALL_LABEL, UNSHELVE_ALL_HOVER, stored_rows.clone())
                        }
                    };
                    let clicked = ui
                        .add_enabled(writes_recordings, Button::new(label).small())
                        .on_hover_text(hover)
                        .on_disabled_hover_text(READ_ONLY_RECORDING_HISTORY_HOVER)
                        .clicked();
                    if clicked && let Some(snapshot) = track_snapshot {
                        worker.set_tracks_shelved(snapshot.clone(), rows, false);
                    }

                    let ShelfRow::EveryShelvedTrack { .. } = shelf_row else {
                        return;
                    };
                    let delete = FramelessIconButton::new(
                        RichText::new(ICON_TRASH)
                            .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                    )
                    .enabled(writes_recordings)
                    .hover_text_ui(
                        ui,
                        if writes_recordings {
                            DELETE_SHELVED_HOVER
                        } else {
                            READ_ONLY_RECORDING_HISTORY_HOVER
                        },
                    );
                    if delete.clicked()
                        && let Some(recording) = recording
                    {
                        *raised_the_delete = Some(recording.clone());
                    }
                };
                match plan.actions {
                    ActionPresentation::Compact => {
                        ui.menu_button(ICON_MORE, actions_ui)
                            .response
                            .on_hover_text("Shelf actions");
                    }
                    ActionPresentation::Full => actions_ui(ui),
                }
            }
        });
    }
}

fn sort_header(ui: &mut egui::Ui, column: SortColumn, sort: &mut HistorySort) {
    let active = sort.column == column;
    let next = if active {
        sort.direction.reversed()
    } else {
        column.initial_direction()
    };

    let mut header = SortHeaderButton::new(column.title()).wrap_mode(TextWrapMode::Extend);
    if active {
        header = header.active_direction_caret(sort.direction.caret());
    }

    let clicked = header
        .show(ui, column.cell_layout(), column.order_hint(next))
        .clicked();

    if clicked {
        sort.clicked(column);
    }
}

/// What one render of the recordings table draws, and what it edits while the
/// user works in it.
pub(super) struct HistoryTable<'a> {
    /// Height the whole listing may take, header row included. What is left
    /// after the header bounds the scrolling body.
    pub max_listing_height: f32,
    /// The rows the filters left, in the order the sort put them.
    pub visible: &'a [PresentedRecording<'a>],
    /// Every stored recording, whether the filters left it in `visible` or not.
    /// Filtering moves no column: the floors are measured from all of them.
    pub entries: &'a [RecordingEntry],
    /// A new listing revision invalidates the measured column widths.
    pub entries_revision: u64,
    /// The recordings already in the window, whose rows cannot be opened
    /// again.
    pub loaded_metas: &'a [RecordingMeta],
    pub row_opens: &'a HistoryRowOpens,
    pub worker: &'a HistoryWorker,
    pub rename: &'a mut Option<RenameEdit>,
    pub selection: &'a mut RecordingSelection,
    pub listing_viewport_rect_last_frame: &'a mut Option<egui::Rect>,
    pub listing_keyboard_enabled: bool,
    pub shelf: &'a mut ShelfState,
    /// Set to the shelf's recording when the closing line's delete is pressed.
    pub shelf_raised_the_delete: &'a mut Option<DatabaseRef>,
    pub delete_recording_requested: &'a mut Option<DeleteRecordingTarget>,
    pub open_requested: &'a mut Option<DatabaseRef>,
    pub sort: &'a mut HistorySort,
    pub write_access: WriteAccess,
}

struct RecordingRowRender<'a> {
    presented: PresentedRecording<'a>,
    open_state: RowOpenState<'a>,
    open_slot_width: f32,
    row_heights: RowHeightSpec,
    open_requested: &'a mut Option<DatabaseRef>,
    delete_recording_requested: &'a mut Option<DeleteRecordingTarget>,
    secondary_menu: &'a RecordingSecondaryMenu<'a>,
    worker: &'a HistoryWorker,
    rename: &'a mut Option<RenameEdit>,
    shelf: &'a mut ShelfState,
    plan: &'a ColumnPlan<HistoryColumn>,
}

struct RowOpenSlotOutcome {
    open_clicked: bool,
    interaction: NestedControlInteraction,
}

struct RowOpenSlot<'a> {
    state: RowOpenState<'a>,
    width: f32,
}

impl RowOpenSlot<'_> {
    fn ui(self, ui: &mut egui::Ui) -> RowOpenSlotOutcome {
        let Self { state, width } = self;
        match state {
            RowOpenState::Available => {
                let response = ui.add(
                    Button::new(OPEN_RECORDING_LABEL)
                        .small()
                        .min_size(egui::vec2(width, 0.0)),
                );
                RowOpenSlotOutcome {
                    open_clicked: response.clicked(),
                    interaction: NestedControlInteraction::from_response(&response),
                }
            }
            RowOpenState::Opening => {
                let slot_height = ui.available_height();
                let spinner_size = ui
                    .text_style_height(&egui::TextStyle::Body)
                    .min(slot_height);
                let (slot_rect, slot_response) =
                    ui.allocate_exact_size(egui::vec2(width, slot_height), egui::Sense::hover());
                let spinner_rect = egui::Rect::from_center_size(
                    slot_rect.center(),
                    egui::vec2(spinner_size, spinner_size),
                );
                Spinner::new().size(spinner_size).paint_at(ui, spinner_rect);
                let slot_response = slot_response.on_hover_text(OPENING_RECORDING_HOVER);
                slot_response.widget_info(|| {
                    WidgetInfo::labeled(Role::ProgressIndicator, true, OPENING_RECORDING_LABEL)
                });
                RowOpenSlotOutcome {
                    open_clicked: false,
                    interaction: NestedControlInteraction::from_response(&slot_response),
                }
            }
            RowOpenState::AwaitingChoice => {
                let waiting = ui
                    .add_enabled(
                        false,
                        Button::new(ICON_SLIDERS_HORIZONTAL)
                            .small()
                            .min_size(egui::vec2(width, 0.0)),
                    )
                    .on_disabled_hover_text(AWAITING_CHOICE_HOVER);
                waiting.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, false, AWAITING_CHOICE_LABEL)
                });
                RowOpenSlotOutcome {
                    open_clicked: false,
                    interaction: NestedControlInteraction::from_response(&waiting),
                }
            }
            RowOpenState::Loaded => {
                let loaded = ui
                    .add_enabled(
                        false,
                        Button::new(ICON_CHECK)
                            .small()
                            .min_size(egui::vec2(width, 0.0)),
                    )
                    .on_disabled_hover_text(ALREADY_LOADED_HOVER);
                loaded.widget_info(|| WidgetInfo::labeled(Role::Button, false, LOADED_LABEL));
                RowOpenSlotOutcome {
                    open_clicked: false,
                    interaction: NestedControlInteraction::from_response(&loaded),
                }
            }
            RowOpenState::Failed(message) => {
                let inner = ui.allocate_ui_with_layout(
                    egui::vec2(width, ui.available_height()),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = FAILED_INDICATOR_GAP;
                        let indicator = ui
                            .add(
                                Label::new(
                                    RichText::new(ICON_WARNING)
                                        .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                                )
                                .sense(egui::Sense::hover()),
                            )
                            .on_hover_text(message);
                        indicator.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Label,
                                true,
                                format!("{OPEN_FAILED_ACCESSIBLE_PREFIX}: {message}"),
                            )
                        });
                        let retry_width =
                            (width - label_width(ui, ICON_WARNING) - FAILED_INDICATOR_GAP).max(0.0);
                        let retry = ui
                            .add(
                                Button::new(ICON_RETRY)
                                    .small()
                                    .min_size(egui::vec2(retry_width, 0.0)),
                            )
                            .on_hover_text(RETRY_OPEN_HOVER);
                        retry.widget_info(|| WidgetInfo::labeled(Role::Button, true, RETRY_LABEL));
                        retry.clicked()
                    },
                );
                RowOpenSlotOutcome {
                    open_clicked: inner.inner,
                    interaction: NestedControlInteraction {
                        clicked: inner.inner,
                        contains_pointer: inner.response.container_contains_pointer(),
                    },
                }
            }
        }
    }
}

fn render_row(
    row: &mut TableRow<'_, '_>,
    RecordingRowRender {
        presented,
        open_state,
        open_slot_width,
        row_heights,
        open_requested,
        delete_recording_requested,
        secondary_menu,
        worker,
        rename,
        shelf,
        plan,
    }: RecordingRowRender<'_>,
) -> NestedControlInteraction {
    let entry = presented.entry;
    let mut controls = NestedControlInteraction::default();
    for column in &plan.columns {
        match column.key {
            HistoryColumn::Sortable(SortColumn::Recording) => {
                row.col(|ui| {
                    controls.merge(shelf_caret(ui, entry, shelf));
                    if rename
                        .as_ref()
                        .is_some_and(|r| r.identity == entry.db_ref.identity)
                    {
                        controls.merge(render_rename_editor(ui, rename, worker));
                    } else {
                        recording_cell(ui, presented, open_state, row_heights);
                    }
                });
            }
            HistoryColumn::Sortable(SortColumn::Started) => {
                breakdown_cell(row, entry, SortColumn::Started, |ui| {
                    ui.add(
                        Label::new(started_at_text(entry.meta.time_range))
                            .wrap_mode(TextWrapMode::Extend),
                    );
                });
            }
            HistoryColumn::Sortable(SortColumn::Duration) => {
                breakdown_cell(row, entry, SortColumn::Duration, |ui| {
                    ui.add(
                        Label::new(duration_text(entry.meta.time_range))
                            .wrap_mode(TextWrapMode::Extend),
                    );
                });
            }
            HistoryColumn::Sortable(SortColumn::Points) => {
                breakdown_cell(row, entry, SortColumn::Points, |ui| {
                    let (count, shelved_note) = points_cell_texts(entry);
                    if let Some(note) = shelved_note {
                        ui.add(
                            Label::new(RichText::new(note).weak()).wrap_mode(TextWrapMode::Extend),
                        );
                    }
                    ui.add(Label::new(count).wrap_mode(TextWrapMode::Extend));
                });
            }
            HistoryColumn::Sortable(SortColumn::Size) => {
                breakdown_cell(row, entry, SortColumn::Size, |ui| {
                    ui.add(
                        Label::new(gt_fmt::format_bytes(entry.meta.gtd_size_bytes))
                            .wrap_mode(TextWrapMode::Extend),
                    );
                });
            }
            HistoryColumn::Sortable(SortColumn::Logs) => {
                row.col(|ui| {
                    controls.merge(attached_logs_cell(ui, entry, worker));
                });
            }
            HistoryColumn::Actions => {
                row.col(|ui| {
                    let slot = (RowOpenSlot {
                        state: open_state,
                        width: open_slot_width,
                    })
                    .ui(ui);
                    controls.merge(slot.interaction);
                    if slot.open_clicked {
                        *open_requested = Some(entry.db_ref.clone());
                    }
                    let overflow = secondary_menu.overflow_button_ui(ui);
                    controls.merge(NestedControlInteraction::from_response(
                        &overflow.button_response,
                    ));
                    if let Some(action) = overflow.action {
                        apply_secondary_action(
                            action,
                            entry,
                            worker,
                            rename,
                            delete_recording_requested,
                        );
                    }
                });
            }
        }
    }
    controls
}

fn apply_secondary_action(
    action: RecordingSecondaryAction,
    entry: &RecordingEntry,
    worker: &HistoryWorker,
    rename: &mut Option<RenameEdit>,
    delete_recording_requested: &mut Option<DeleteRecordingTarget>,
) {
    match action {
        RecordingSecondaryAction::Delete => {
            *delete_recording_requested = Some(DeleteRecordingTarget::from_entry(entry));
        }
        RecordingSecondaryAction::OpenAttachedLog(open) => {
            worker.load_attached_log(open.attachment, open.name);
        }
        RecordingSecondaryAction::Rename => begin_rename(rename, entry),
    }
}

/// The Logs column of a History row: how many logs the recording stores, and
/// the menu listing them by name with an action that loads one. A recording
/// storing no log shows an empty cell.
fn attached_logs_cell(
    ui: &mut egui::Ui,
    entry: &RecordingEntry,
    worker: &HistoryWorker,
) -> NestedControlInteraction {
    let Some(label) = attached_logs_label(entry) else {
        return NestedControlInteraction::default();
    };
    let outcome = row_actions::attached_logs_menu_ui(ui, entry, &label);
    if let Some(open) = outcome.open {
        worker.load_attached_log(open.attachment, open.name);
    }
    NestedControlInteraction::from_response(&outcome.button_response)
}

/// What the Points cell of a recording row states: the recording's nav-point
/// count, and the note of how many of its tracks are shelved for a recording
/// that has one.
fn points_cell_texts(entry: &RecordingEntry) -> (String, Option<String>) {
    let count = gt_store::format_count_suffix(entry.meta.nav_point_count);
    let shelved_note = (entry.shelved_tracks > 0)
        .then(|| format!("({}/{} shelved)", entry.shelved_tracks, entry.total_tracks));
    (count, shelved_note)
}

/// The Logs cell's label, and [`None`] for a recording storing no log.
fn attached_logs_label(entry: &RecordingEntry) -> Option<String> {
    let count = entry.log_attachments.len();
    (count > 0).then(|| format!("{ICON_PAPERCLIP} {count}"))
}

/// When the recording started, an em dash for one with no time range.
pub(super) fn started_at_text(time_range: Option<NavPointTimeRange>) -> String {
    time_range.map_or_else(
        || EM_DASH.to_owned(),
        |range| {
            Timestamp::from_microsecond(range.start_us())
                .unwrap_or(Timestamp::UNIX_EPOCH)
                .strftime(UTC_MINUTE_FORMAT)
                .to_string()
        },
    )
}

/// How long the recording ran, an em dash for one with no time range.
pub(super) fn duration_text(time_range: Option<NavPointTimeRange>) -> String {
    time_range.map_or_else(
        || EM_DASH.to_owned(),
        |range| super::format_duration(SignedDuration::from_micros(range.duration_us())),
    )
}

/// Both ends of the recording's time range, an em dash for one without.
pub(super) fn time_range_text(time_range: Option<NavPointTimeRange>) -> String {
    time_range.map_or_else(
        || EM_DASH.to_owned(),
        |range| {
            let start =
                Timestamp::from_microsecond(range.start_us()).unwrap_or(Timestamp::UNIX_EPOCH);
            let end = Timestamp::from_microsecond(range.end_us()).unwrap_or(Timestamp::UNIX_EPOCH);
            gt_fmt::format_time_range(start, end)
        },
    )
}

/// Render one of a row's value cells and give the whole cell - the text and the
/// blank space beside it - the recording's data breakdown as hover text.
///
/// Nothing inside a value cell senses hover or click of its own, so covering
/// the cell's whole rect is what makes the breakdown reachable.
fn breakdown_cell(
    row: &mut TableRow<'_, '_>,
    entry: &RecordingEntry,
    column: SortColumn,
    content: impl FnOnce(&mut egui::Ui),
) {
    row.col(|ui| {
        let cell = ui.max_rect();
        ui.with_layout(column.cell_layout(), content);
        ui.interact(cell, breakdown_cell_id(entry, column), egui::Sense::hover())
            .on_hover_ui(|ui| data_breakdown_ui(ui, entry));
    });
}

/// The widget id of a row's breakdown cell.
///
/// The recording's database reference identifies the row and `column` separates
/// the cells within it, so no two breakdown cells in the table share an id and
/// none collides with a neighbour's interaction state.
pub(super) fn breakdown_cell_id(entry: &RecordingEntry, column: SortColumn) -> egui::Id {
    egui::Id::unique((
        "history_row_breakdown",
        entry.db_ref.identity.as_str(),
        entry.db_ref.group_name.as_str(),
        column,
    ))
}

/// What the recording holds, as hover detail for a History row: its exact span,
/// its shape on disk, and a count per kind of data - including the ad-hoc sensor
/// channels, which no table column reveals.
pub(super) fn data_breakdown_ui(ui: &mut egui::Ui, entry: &RecordingEntry) {
    let meta = &entry.meta;
    ui.label(time_range_text(meta.time_range));

    Grid::new("history_breakdown_counts")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            let mut row = |label: &str, value: String| {
                ui.label(RichText::new(label).weak());
                ui.label(value);
                ui.end_row();
            };
            row("Duration", duration_text(meta.time_range));
            if let Some(debug_tag) = meta.debug_tag {
                row("Load", debug_tag.label().to_owned());
            }
            row("Size", gt_fmt::format_bytes(meta.gtd_size_bytes));
            row("Tracks", track_count_text(entry));
            row("Nav points", format_stored_count(meta.nav_point_count));
            row(
                "Satellite reports",
                format_stored_count(meta.sat_report_count),
            );
            row("Markers", format_stored_count(meta.marker_count));
            row(
                "Event markers",
                format_stored_count(meta.event_marker_count),
            );
        });

    if entry.shelved_tracks > 0 {
        ui.label(
            RichText::new(
                "Shelved tracks came from 'shelve filtered data'. \
                 Use 'Delete shelved data' to drop them permanently.",
            )
            .small()
            .color(ui.visuals().weak_text_color()),
        );
    }

    channels_breakdown_ui(ui, &entry.channels);
}

/// The recording's ad-hoc sensor channels, one row each: name (with a vector
/// channel's component labels), unit, and sample count. Long channel lists are
/// truncated so the hover cannot outgrow the screen.
///
/// A recording with no channels renders an explicit none row.
fn channels_breakdown_ui(ui: &mut egui::Ui, channels: &[ChannelSummary]) {
    ui.add_space(4.0);
    if channels.is_empty() {
        ui.label(RichText::new("No custom channels").color(ui.visuals().weak_text_color()));
        return;
    }

    let count = channels.len();
    ui.label(
        RichText::new(format!(
            "{count} custom {}",
            gt_fmt::pluralize(count, "channel", "channels")
        ))
        .strong(),
    );
    Grid::new("history_breakdown_channels")
        .num_columns(3)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            for channel in channels.iter().take(MAX_HOVER_CHANNELS) {
                ui.vertical(|ui| {
                    // A vertical inside a grid cell has no width of its own to
                    // wrap against, so let the labels size the column instead.
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    ui.label(channel_title(channel));
                    // The description goes under the name so the columns stay
                    // aligned.
                    if let Some(description) = &channel.description {
                        ui.label(
                            RichText::new(description)
                                .small()
                                .color(ui.visuals().weak_text_color()),
                        );
                    }
                });
                ui.label(
                    RichText::new(channel.unit.as_deref().unwrap_or(EM_DASH))
                        .color(ui.visuals().weak_text_color()),
                );
                ui.label(
                    RichText::new(format!(
                        "{} {}",
                        format_stored_count(channel.sample_count),
                        gt_fmt::pluralize(
                            usize::try_from(channel.sample_count).unwrap_or(usize::MAX),
                            "sample",
                            "samples",
                        )
                    ))
                    .color(ui.visuals().weak_text_color()),
                );
                ui.end_row();
            }
        });
    if let Some(hidden) = count.checked_sub(MAX_HOVER_CHANNELS).filter(|n| *n > 0) {
        ui.label(RichText::new(format!("and {hidden} more")).color(ui.visuals().weak_text_color()));
    }
}

/// A channel's name, with a vector channel's component labels appended:
/// `accel (x, y, z)`. A scalar channel is just its name.
pub(super) fn channel_title(channel: &ChannelSummary) -> String {
    if channel.components.is_empty() {
        return channel.name.clone();
    }
    format!("{} ({})", channel.name, channel.components.join(", "))
}

/// The recording's track count, noting how many of them are shelved.
pub(super) fn track_count_text(entry: &RecordingEntry) -> String {
    if entry.shelved_tracks > 0 {
        format!("{} ({} shelved)", entry.total_tracks, entry.shelved_tracks)
    } else {
        entry.total_tracks.to_string()
    }
}

/// Thousands-separated form of one of the database's `u64` counters.
fn format_stored_count(n: u64) -> String {
    gt_fmt::format_count(usize::try_from(n).unwrap_or(usize::MAX))
}

/// Render the inline identity-rename editor in the identity column. Commits on
/// Enter, cancels on focus loss (click-away or Escape). Either way the editor
/// closes. A no-op commit (empty, or unchanged from the displayed name) does not
/// send a rename. `rename` is guaranteed `Some` by the caller.
fn render_rename_editor(
    ui: &mut egui::Ui,
    rename: &mut Option<RenameEdit>,
    worker: &HistoryWorker,
) -> NestedControlInteraction {
    let Some(edit) = rename.as_mut() else {
        return NestedControlInteraction::default();
    };
    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
    let resp = ui.add(
        TextEdit::singleline(&mut edit.buffer)
            .desired_width(f32::INFINITY)
            .hint_text("Identity"),
    );
    let interaction = NestedControlInteraction::from_response(&resp);
    if resp.lost_focus() {
        let old = std::mem::take(&mut edit.identity);
        let new = edit.buffer.trim().to_owned();
        let unchanged = new == gt_loaded_files::display_identity(&old).0;
        *rename = None;
        if enter && !new.is_empty() && !unchanged {
            worker.rename_identity(old, new);
        }
    } else {
        // Keep focus in the freshly-opened editor until the user commits or
        // clicks away.
        resp.request_focus();
    }
    interaction
}

/// Open the inline rename editor for a recording's identity.
fn begin_rename(rename: &mut Option<RenameEdit>, entry: &RecordingEntry) {
    let identity = entry.db_ref.identity.clone();
    let buffer = gt_loaded_files::display_identity(&identity).0.to_owned();
    *rename = Some(RenameEdit { identity, buffer });
}

struct NotesIndicatorState {
    hovered: bool,
    tooltip_open: bool,
}

fn recording_cell(
    ui: &mut egui::Ui,
    presented: PresentedRecording<'_>,
    open_state: RowOpenState<'_>,
    row_heights: RowHeightSpec,
) {
    let presentation = presented.presentation;
    let avail_width = ui.available_width().max(0.0);
    let stack_height = row_heights.content_height(presented);

    let cell = ui.allocate_ui_with_layout(
        egui::vec2(avail_width, stack_height),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.spacing_mut().item_spacing.y = SECONDARY_LINE_GAP;
            let note_state = ui
                .allocate_ui_with_layout(
                    egui::vec2(avail_width, row_heights.body_height),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| primary_line_ui(ui, presented),
                )
                .inner;
            if let Some(secondary) = presentation.secondary_line() {
                ui.add(
                    Label::new(
                        RichText::new(secondary)
                            .small()
                            .color(ui.visuals().weak_text_color()),
                    )
                    .truncate()
                    .show_tooltip_when_elided(false)
                    .sense(Sense::hover()),
                );
            }
            note_state
        },
    );

    if !cell.inner.tooltip_open && !cell.inner.hovered {
        DetailsTooltip::new(&cell.response).show(|ui| {
            recording_details_tooltip_ui(ui, presented, open_state);
        });
    }
}

fn primary_line_ui(ui: &mut egui::Ui, presented: PresentedRecording<'_>) -> NotesIndicatorState {
    let presentation = presented.presentation;
    let debug_tag = presented.entry.meta.debug_tag;
    let spacing = ui.spacing().item_spacing.x;
    let note_slot = presentation
        .notes()
        .map_or(0.0, |_| label_width(ui, ICON_NOTE) + spacing);
    let debug_slot = debug_tag.map_or(0.0, |tag| {
        labels::text_width(ui, tag.label(), egui::TextStyle::Small) + spacing
    });
    let primary_text = presentation.primary_name();

    if note_slot > 0.0 || debug_slot > 0.0 {
        let primary_max = (ui.available_width() - note_slot - debug_slot).max(0.0);
        let primary_width = (whole_pixels(ui, label_width(ui, primary_text))
            + PRIMARY_LABEL_WIDTH_SLACK)
            .min(primary_max);
        let line_height = ui.available_height();
        ui.allocate_ui_with_layout(
            egui::vec2(primary_width, line_height),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.add(
                    Label::new(primary_text)
                        .truncate()
                        .show_tooltip_when_elided(false)
                        .sense(Sense::hover()),
                );
            },
        );
    } else {
        ui.add(
            Label::new(primary_text)
                .truncate()
                .show_tooltip_when_elided(false)
                .sense(Sense::hover()),
        );
    }

    let note_state = match presentation.notes() {
        Some(notes) => notes_indicator_ui(ui, notes),
        None => NotesIndicatorState {
            hovered: false,
            tooltip_open: false,
        },
    };

    if let Some(debug_tag) = debug_tag {
        ui.add(
            Label::new(
                RichText::new(debug_tag.label())
                    .small()
                    .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
            )
            .wrap_mode(TextWrapMode::Extend)
            .sense(Sense::hover()),
        );
    }

    note_state
}

fn notes_indicator_ui(ui: &mut egui::Ui, notes: &str) -> NotesIndicatorState {
    let response = ui.add(
        Label::new(RichText::new(ICON_NOTE).weak())
            .wrap_mode(TextWrapMode::Extend)
            .sense(Sense::hover()),
    );
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, HAS_NOTES_ACCESSIBLE_LABEL));
    let tooltip_open = DetailsTooltip::new(&response)
        .show(|ui| {
            ui.label(RichText::new(NOTES_TOOLTIP_TITLE).strong());
            ui.add(Label::new(notes).wrap());
        })
        .is_some();
    NotesIndicatorState {
        hovered: response.hovered(),
        tooltip_open,
    }
}

fn recording_details_tooltip_ui(
    ui: &mut egui::Ui,
    presented: PresentedRecording<'_>,
    open_state: RowOpenState<'_>,
) {
    let entry = presented.entry;
    let presentation = presented.presentation;
    let raw_identity = entry.db_ref.identity.as_str();
    let identity_detail = if presentation.is_auto_identity() {
        format!("{raw_identity} (auto-generated)")
    } else {
        raw_identity.to_owned()
    };
    let meta = MetadataView {
        title: None,
        device: presentation.device(),
        travel_mode: presentation.travel_mode(),
        identity: Some(identity_detail.as_str()),
        notes: presentation.notes(),
        debug_time_repair_threshold: None,
    };
    let action_hint = match open_state {
        RowOpenState::Available => DOUBLE_CLICK_TO_OPEN_HOVER,
        RowOpenState::Failed(_) => DOUBLE_CLICK_TO_RETRY_OPEN_HOVER,
        RowOpenState::Opening => OPENING_RECORDING_HOVER,
        RowOpenState::AwaitingChoice => AWAITING_CHOICE_HOVER,
        RowOpenState::Loaded => ALREADY_LOADED_HOVER,
    };

    ui.add(Label::new(RichText::new(presentation.primary_name()).strong()).wrap());
    meta.show_ui(ui);
    ui.separator();
    data_breakdown_ui(ui, entry);
    ui.separator();
    ui.label(
        RichText::new(action_hint)
            .small()
            .color(ui.visuals().weak_text_color()),
    );
}

/// The three forms [`gt_store::format_count_suffix`] writes: plain digits under
/// a thousand, thousands under a million, millions above it.
const COUNT_FORM_BANDS: [CountFormBand; 3] = [
    CountFormBand {
        first: 0,
        past_last: 1_000,
    },
    CountFormBand {
        first: 1_000,
        past_last: 1_000_000,
    },
    CountFormBand {
        first: 1_000_000,
        past_last: u64::MAX,
    },
];

pub(in crate::app) const OPEN_RECORDING_LABEL: &str = "Open";

pub(in crate::app) const OPENING_RECORDING_LABEL: &str = "Opening recording";

pub(super) const OPENING_RECORDING_HOVER: &str = "Opening recording";

pub(in crate::app) const AWAITING_CHOICE_LABEL: &str = "Waiting for track settings choice";

pub(super) const AWAITING_CHOICE_HOVER: &str = "Choose track settings in the prompt";

pub(in crate::app) const LOADED_LABEL: &str = "Loaded";

pub(in crate::app) const ALREADY_LOADED_HOVER: &str = "Already loaded";

pub(in crate::app) const OPEN_FAILED_ACCESSIBLE_PREFIX: &str = "Failed to open";

pub(super) const RETRY_OPEN_HOVER: &str = "Retry opening this recording";

pub(super) const DOUBLE_CLICK_TO_OPEN_HOVER: &str = "Double-click to open";

pub(super) const DOUBLE_CLICK_TO_RETRY_OPEN_HOVER: &str = "Double-click to retry opening";

const FAILED_INDICATOR_GAP: f32 = 2.0;

pub(super) const UNSHELVE_LABEL: &str = "Unshelve";

pub(super) const UNSHELVE_ALL_LABEL: &str = "Unshelve all";

const UNSHELVE_HOVER: &str = "Put this track back in the recording";

const UNSHELVE_ALL_HOVER: &str = "Put every shelved track back in the recording";

const DELETE_SHELVED_HOVER: &str = "Permanently delete every shelved track of this recording";

const SHOW_SHELVED_TRACKS_HOVER: &str = "List the shelved tracks of this recording";

const HIDE_SHELVED_TRACKS_HOVER: &str = "Close the list of shelved tracks";

const NO_SHELVED_TRACKS_HOVER: &str = "This recording has no shelved tracks";

const LOADING_SHELF_LABEL: &str = "Loading shelved tracks";

const RETRY_SHELF_HOVER: &str = "Reload this recording's shelved tracks";

pub(super) const HAS_NOTES_ACCESSIBLE_LABEL: &str = "Recording has notes";

const NOTES_TOOLTIP_TITLE: &str = "Notes";

const PRIMARY_LABEL_WIDTH_SLACK: f32 = 1.0;

const ROW_VERTICAL_PADDING: f32 = 6.0;

const SECONDARY_LINE_GAP: f32 = 2.0;

const RECORDING_MIN_EMS: f32 = 14.0;
const HISTORY_TABLE_ID: &str = "history_list";
const HIDDEN_SORT_ID: &str = "history_hidden_sort";
const ROW_CONTEXT_MENU_ID: &str = "history_row_context_menu";

/// How many channels the hover lists before summarizing the rest, so a
/// recording carrying dozens of them still produces a readable tooltip.
pub(super) const MAX_HOVER_CHANNELS: usize = 8;
