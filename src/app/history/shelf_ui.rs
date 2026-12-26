use egui::{
    Align, Button, Color32, Label, Layout, Painter, Pos2, RichText, Role, Sense, Stroke, TextStyle,
    TextWrapMode, UiBuilder, WidgetInfo,
};
use egui_extras::TableRow;
use egui_phosphor::regular::{TRASH as ICON_TRASH, TRAY as ICON_TRAY, WARNING as ICON_WARNING};
use gt_fmt::UTC_SECOND_FORMAT;
use gt_pending_writes::WriteAccess;
use gt_store::{DatabaseRef, StoredTrackKey, StoredTrackSummary, StoredTrackTimeRange};
use gt_ui_theme::buttons::{self, FramelessIconButton};
use gt_ui_theme::labels;
use gt_ui_theme::{EM_DASH, ThemedColor};

use super::shelf::{
    FailedUnshelve, GroupUnshelveStatus, InitialShelfTracks, OpenShelf, ShelfRefreshState,
    ShelfTracks, TrackUnshelveStatus, UnshelveTarget,
};
use super::table;
use super::{CHILD_MODAL_OPEN_HOVER, ChildModalState, REFRESHING_LABEL, RETRY_LABEL};
use crate::app::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;

pub(super) enum ShelfAction {
    RetryRead,
    RetryUnshelve(UnshelveTarget),
    UnshelveAll,
    UnshelveTrack(StoredTrackKey),
}

#[derive(Clone, Copy)]
pub(super) struct ShelfGroupPosition {
    pub(super) is_first: bool,
    pub(super) is_last: bool,
}

#[derive(Clone, Copy)]
pub(super) enum ShelfErrorKind {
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

pub(super) enum ShelfRow {
    EveryShelvedTrack {
        refreshing: bool,
        shelved_count: usize,
        status: GroupUnshelveStatus,
    },
    ReadError(ShelfErrorKind),
    Reading,
    ShelvedTrack {
        summary: StoredTrackSummary,
        status: TrackUnshelveStatus,
    },
    UnshelveError(FailedUnshelve),
}

pub(super) struct ShelfListingRow {
    pub(super) row: ShelfRow,
    pub(super) position: ShelfGroupPosition,
}

pub(super) fn build_shelf_rows(open: &OpenShelf) -> Vec<ShelfListingRow> {
    let mut rows = Vec::new();
    match &open.tracks {
        ShelfTracks::Initial(InitialShelfTracks::Unrequested | InitialShelfTracks::Loading(_)) => {
            rows.push(ShelfRow::Reading);
        }
        ShelfTracks::Initial(InitialShelfTracks::Failed(_)) => {
            rows.push(ShelfRow::ReadError(ShelfErrorKind::Initial));
        }
        ShelfTracks::Loaded { summary, refresh } => {
            if matches!(refresh, ShelfRefreshState::Failed(_)) {
                rows.push(ShelfRow::ReadError(ShelfErrorKind::Refresh));
            }
            let mut shelved_count = 0;
            for track in summary.shelved_tracks() {
                shelved_count += 1;
                rows.push(ShelfRow::ShelvedTrack {
                    status: open.track_unshelve_status(track.row()),
                    summary: track.clone(),
                });
            }
            let refreshing = matches!(
                refresh,
                ShelfRefreshState::NeedsRefresh | ShelfRefreshState::Refreshing(_)
            );
            if shelved_count > 0 {
                rows.push(ShelfRow::EveryShelvedTrack {
                    refreshing,
                    shelved_count,
                    status: open.group_unshelve_status(),
                });
            } else if refreshing {
                rows.push(ShelfRow::Reading);
            }
            for failure in open.unshelve_failures() {
                rows.push(ShelfRow::UnshelveError(failure.clone()));
            }
        }
    }

    let last = rows.len().saturating_sub(1);
    rows.into_iter()
        .enumerate()
        .map(|(index, row)| ShelfListingRow {
            row,
            position: ShelfGroupPosition {
                is_first: index == 0,
                is_last: index == last,
            },
        })
        .collect()
}

#[derive(Clone, Copy)]
pub(super) struct ShelfGroupMetrics {
    caret_slot_width: f32,
    track_number_width: f32,
    points_width: f32,
    time_span_width: f32,
    action_slot_width: f32,
    desired_band_width: f32,
    has_error_row: bool,
}

impl ShelfGroupMetrics {
    pub(super) fn measure(ui: &egui::Ui, caret_slot_width: f32, rows: &[ShelfListingRow]) -> Self {
        let mut track_number_width = 0.0_f32;
        let mut points_width = 0.0_f32;
        let mut time_span_width = 0.0_f32;
        let mut footer_left_width = 0.0_f32;
        let mut has_error_row = false;

        let body_height = ui.text_style_height(&TextStyle::Body);
        let spacing = ui.spacing().item_spacing.x;
        let single_action_width = buttons::button_width(ui, UNSHELVE_LABEL)
            .max(body_height + spacing + labels::text_width(ui, UNSHELVING_LABEL, TextStyle::Body))
            .max(body_height + spacing + labels::text_width(ui, UNSHELVED_LABEL, TextStyle::Body));
        let group_action_width = buttons::button_width(ui, UNSHELVE_ALL_LABEL)
            .max(
                body_height
                    + spacing
                    + labels::text_width(ui, UNSHELVING_ALL_LABEL, TextStyle::Body),
            )
            .max(body_height + spacing + labels::text_width(ui, UNSHELVED_LABEL, TextStyle::Body))
            + spacing
            + FramelessIconButton::new(ICON_TRASH).width(ui);
        let action_slot_width =
            table::whole_pixels(ui, single_action_width.max(group_action_width));

        for item in rows {
            match &item.row {
                ShelfRow::ShelvedTrack { summary, .. } => {
                    let track_num = format!("#{}", summary.row().display_number());
                    track_number_width =
                        track_number_width.max(labels::text_width(ui, &track_num, TextStyle::Body));
                    let pts = shelved_track_points_label(summary.nav_point_count());
                    points_width = points_width.max(labels::text_width(ui, &pts, TextStyle::Body));
                    let span = format_stored_track_time_range(summary.time_range());
                    time_span_width =
                        time_span_width.max(labels::text_width(ui, &span, TextStyle::Body));
                }
                ShelfRow::EveryShelvedTrack {
                    refreshing,
                    shelved_count,
                    ..
                } => {
                    let summary =
                        format!("{ICON_TRAY} {}", shelved_tracks_count_label(*shelved_count));
                    let mut width = labels::text_width(ui, &summary, TextStyle::Body);
                    if *refreshing {
                        width += spacing
                            + body_height
                            + spacing
                            + labels::text_width(ui, REFRESHING_LABEL, TextStyle::Body);
                    }
                    footer_left_width = footer_left_width.max(width);
                }
                ShelfRow::Reading => {
                    let width = body_height
                        + spacing
                        + labels::text_width(ui, LOADING_SHELF_LABEL, TextStyle::Body);
                    footer_left_width = footer_left_width.max(width);
                }
                ShelfRow::ReadError(_) | ShelfRow::UnshelveError(_) => {
                    has_error_row = true;
                }
            }
        }

        let track_number_width = table::whole_pixels(ui, track_number_width);
        let points_width = table::whole_pixels(ui, points_width);
        let time_span_width = table::whole_pixels(ui, time_span_width);
        let track_summary_width = if track_number_width > 0.0 {
            track_number_width + SHELF_COL_GAP + points_width + SHELF_COL_GAP + time_span_width
        } else {
            0.0
        };
        let left_block_width = track_summary_width.max(table::whole_pixels(ui, footer_left_width));
        let desired_band_width = table::whole_pixels(
            ui,
            2.0 * SHELF_GROUP_PAD_X
                + left_block_width
                + SHELF_SUMMARY_ACTION_GAP
                + action_slot_width,
        );

        Self {
            caret_slot_width,
            track_number_width,
            points_width,
            time_span_width,
            action_slot_width,
            desired_band_width,
            has_error_row,
        }
    }
}

pub(super) struct ShelfRowRender<'a> {
    pub(super) item: &'a ShelfListingRow,
    pub(super) metrics: ShelfGroupMetrics,
    pub(super) row_rect: egui::Rect,
    pub(super) clip_rect: egui::Rect,
    pub(super) column_count: usize,
    pub(super) recording: Option<&'a DatabaseRef>,
    pub(super) error_message: Option<&'a str>,
    pub(super) raised_the_delete: &'a mut Option<DatabaseRef>,
    pub(super) shelf_action: &'a mut Option<ShelfAction>,
    pub(super) write_access: WriteAccess,
    pub(super) child_modal: ChildModalState,
}

pub(super) fn render_shelf_row(
    row: &mut TableRow<'_, '_>,
    ShelfRowRender {
        item,
        metrics,
        row_rect,
        clip_rect,
        column_count,
        recording,
        error_message,
        raised_the_delete,
        shelf_action,
        write_access,
        child_modal,
    }: ShelfRowRender<'_>,
) {
    for col_index in 0..column_count {
        row.col(|ui| {
            // Render in the final column so spanned controls sit above earlier empty cell senses.
            if col_index + 1 != column_count {
                return;
            }
            let item_spacing_x = ui.spacing().item_spacing.x;
            let row_stroke_width = ui.visuals().table.row_stroke.width;
            let connector_x = row_rect.left() + metrics.caret_slot_width * 0.5;
            let band_left = row_rect.left() + metrics.caret_slot_width + item_spacing_x;
            let max_band_width = (row_rect.right() - band_left - SHELF_BAND_RIGHT_INSET).max(0.0);
            let band_width = if metrics.has_error_row {
                max_band_width
            } else {
                metrics.desired_band_width.min(max_band_width)
            };
            let fill_top = row_rect.top();
            let fill_bottom = if item.position.is_last {
                (row_rect.bottom() - SHELF_GROUP_BOTTOM_GAP).max(fill_top)
            } else {
                row_rect.bottom() + row_stroke_width
            };
            let band_rect = egui::Rect::from_x_y_ranges(
                band_left..=(band_left + band_width),
                fill_top..=fill_bottom,
            );

            paint_shelf_group_chrome(
                ui,
                ShelfChrome {
                    band_rect,
                    row_rect,
                    clip_rect,
                    connector_x,
                    position: item.position,
                    draw_top_divider: !item.position.is_first
                        && matches!(
                            item.row,
                            ShelfRow::EveryShelvedTrack { .. } | ShelfRow::UnshelveError(_)
                        ),
                },
            );

            let content_rect = egui::Rect::from_x_y_ranges(
                (band_rect.left() + SHELF_GROUP_PAD_X)..=(band_rect.right() - SHELF_GROUP_PAD_X),
                row_rect.y_range(),
            );
            if !content_rect.is_positive() {
                return;
            }
            let mut child_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(content_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            child_ui.set_clip_rect(content_rect.intersect(clip_rect));

            shelf_content_ui(
                &mut child_ui,
                ShelfContentArgs {
                    row: &item.row,
                    metrics,
                    content_width: content_rect.width(),
                    recording,
                    error_message,
                    raised_the_delete,
                    shelf_action,
                    write_access,
                    child_modal,
                },
            );
        });
    }
}

#[derive(Clone, Copy)]
struct ShelfChrome {
    band_rect: egui::Rect,
    row_rect: egui::Rect,
    clip_rect: egui::Rect,
    connector_x: f32,
    position: ShelfGroupPosition,
    draw_top_divider: bool,
}

fn paint_shelf_group_chrome(
    ui: &egui::Ui,
    ShelfChrome {
        band_rect,
        row_rect,
        clip_rect,
        connector_x,
        position,
        draw_top_divider,
    }: ShelfChrome,
) {
    let visuals = ui.visuals();
    let painter = Painter::new(ui.ctx().clone(), ui.layer_id(), clip_rect);
    let fill = SHELF_GROUP_FILL.resolve(visuals.dark_mode);
    let border_color = visuals
        .widgets
        .noninteractive
        .bg_stroke
        .color
        .gamma_multiply(SHELF_BORDER_ALPHA);
    let border = Stroke::new(1.0, border_color);
    let connector = Stroke::new(
        1.0,
        visuals
            .widgets
            .noninteractive
            .fg_stroke
            .color
            .gamma_multiply(SHELF_CONNECTOR_ALPHA),
    );

    // Mask the table's alternating row stripe behind the indented shelf group.
    painter.rect_filled(row_rect, 0.0, visuals.panel_fill);
    painter.rect_filled(band_rect, 0.0, fill);
    painter.line_segment([band_rect.left_top(), band_rect.left_bottom()], border);
    painter.line_segment([band_rect.right_top(), band_rect.right_bottom()], border);
    if position.is_first {
        painter.line_segment([band_rect.left_top(), band_rect.right_top()], border);
    }
    if position.is_last {
        painter.line_segment([band_rect.left_bottom(), band_rect.right_bottom()], border);
    }
    if draw_top_divider {
        let divider = Stroke::new(1.0, border_color.gamma_multiply(SHELF_DIVIDER_ALPHA));
        painter.line_segment(
            [
                Pos2::new(band_rect.left() + 1.0, band_rect.top()),
                Pos2::new(band_rect.right() - 1.0, band_rect.top()),
            ],
            divider,
        );
    }

    let center_y = row_rect.center().y;
    let vertical_bottom = if position.is_last {
        center_y
    } else {
        band_rect.bottom()
    };
    painter.line_segment(
        [
            Pos2::new(connector_x, row_rect.top()),
            Pos2::new(connector_x, vertical_bottom),
        ],
        connector,
    );
    painter.line_segment(
        [
            Pos2::new(connector_x, center_y),
            Pos2::new(band_rect.left(), center_y),
        ],
        connector,
    );
}

struct ShelfContentArgs<'a> {
    row: &'a ShelfRow,
    metrics: ShelfGroupMetrics,
    content_width: f32,
    recording: Option<&'a DatabaseRef>,
    error_message: Option<&'a str>,
    raised_the_delete: &'a mut Option<DatabaseRef>,
    shelf_action: &'a mut Option<ShelfAction>,
    write_access: WriteAccess,
    child_modal: ChildModalState,
}

fn shelf_content_ui(
    ui: &mut egui::Ui,
    ShelfContentArgs {
        row,
        metrics,
        content_width,
        recording,
        error_message,
        raised_the_delete,
        shelf_action,
        write_access,
        child_modal,
    }: ShelfContentArgs<'_>,
) {
    let row_height = ui.available_height();
    let writes_recordings = write_access.allows_writing();
    match row {
        ShelfRow::Reading => {
            ui.spinner();
            ui.weak(LOADING_SHELF_LABEL);
        }
        ShelfRow::ReadError(kind) => {
            let text = match error_message {
                Some(message) => format!("{}: {message}", kind.prefix()),
                None => kind.prefix().to_owned(),
            };
            error_with_retry_ui(
                ui,
                ErrorWithRetryArgs {
                    content_width,
                    row_height,
                    message: &text,
                    retry_enabled: true,
                    retry_hover: RETRY_SHELF_HOVER,
                    retry_disabled_hover: RETRY_SHELF_HOVER,
                },
                || *shelf_action = Some(ShelfAction::RetryRead),
            );
        }
        ShelfRow::UnshelveError(failure) => {
            let text = format!("{}: {}", failure.target.failure_prefix(), failure.message);
            let retry_hover = failure.target.retry_hover();
            error_with_retry_ui(
                ui,
                ErrorWithRetryArgs {
                    content_width,
                    row_height,
                    message: &text,
                    retry_enabled: writes_recordings,
                    retry_hover: &retry_hover,
                    retry_disabled_hover: READ_ONLY_RECORDING_HISTORY_HOVER,
                },
                || *shelf_action = Some(ShelfAction::RetryUnshelve(failure.target.clone())),
            );
        }
        ShelfRow::ShelvedTrack { summary, status } => {
            shelved_track_row_ui(
                ui,
                ShelvedTrackRowArgs {
                    summary,
                    status: *status,
                    metrics,
                    content_width,
                    row_height,
                    writes_recordings,
                    shelf_action,
                },
            );
        }
        ShelfRow::EveryShelvedTrack {
            refreshing,
            shelved_count,
            status,
        } => {
            shelf_footer_row_ui(
                ui,
                ShelfFooterRowArgs {
                    refreshing: *refreshing,
                    shelved_count: *shelved_count,
                    status: *status,
                    metrics,
                    content_width,
                    row_height,
                    recording,
                    writes_recordings,
                    child_modal,
                    raised_the_delete,
                    shelf_action,
                },
            );
        }
    }
}

struct ShelvedTrackRowArgs<'a> {
    summary: &'a StoredTrackSummary,
    status: TrackUnshelveStatus,
    metrics: ShelfGroupMetrics,
    content_width: f32,
    row_height: f32,
    writes_recordings: bool,
    shelf_action: &'a mut Option<ShelfAction>,
}

fn shelved_track_row_ui(
    ui: &mut egui::Ui,
    ShelvedTrackRowArgs {
        summary,
        status,
        metrics,
        content_width,
        row_height,
        writes_recordings,
        shelf_action,
    }: ShelvedTrackRowArgs<'_>,
) {
    let summary_max =
        (content_width - metrics.action_slot_width - SHELF_SUMMARY_ACTION_GAP).max(0.0);
    let fixed_prefix =
        metrics.track_number_width + SHELF_COL_GAP + metrics.points_width + SHELF_COL_GAP;
    let time_span_width = (summary_max - fixed_prefix)
        .min(metrics.time_span_width)
        .max(0.0);
    let spacing = ui.spacing().item_spacing.x;

    ui.allocate_ui_with_layout(
        egui::vec2(summary_max, row_height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(summary_max);
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(
                egui::vec2(metrics.track_number_width, row_height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(metrics.track_number_width);
                    ui.add(
                        Label::new(format!("#{}", summary.row().display_number()))
                            .wrap_mode(TextWrapMode::Extend),
                    );
                },
            );
            ui.add_space(SHELF_COL_GAP);
            ui.allocate_ui_with_layout(
                egui::vec2(metrics.points_width, row_height),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.set_min_width(metrics.points_width);
                    ui.add(
                        Label::new(shelved_track_points_label(summary.nav_point_count()))
                            .wrap_mode(TextWrapMode::Extend),
                    );
                },
            );
            ui.add_space(SHELF_COL_GAP);
            if time_span_width > 0.0 {
                let span_text = format_stored_track_time_range(summary.time_range());
                let span_hover = stored_track_time_range_hover(summary.time_range(), &span_text);
                ui.allocate_ui_with_layout(
                    egui::vec2(time_span_width, row_height),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_min_width(time_span_width);
                        ui.add(
                            Label::new(RichText::new(&span_text).weak())
                                .truncate()
                                .show_tooltip_when_elided(false)
                                .sense(Sense::hover()),
                        )
                        .on_hover_text(span_hover);
                    },
                );
            }
        },
    );
    ui.add_space((SHELF_SUMMARY_ACTION_GAP - spacing).max(0.0));
    ui.allocate_ui_with_layout(
        egui::vec2(metrics.action_slot_width, row_height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(metrics.action_slot_width);
            track_unshelve_action_ui(ui, summary, status, writes_recordings, shelf_action);
        },
    );
}

struct ShelfFooterRowArgs<'a> {
    refreshing: bool,
    shelved_count: usize,
    status: GroupUnshelveStatus,
    metrics: ShelfGroupMetrics,
    content_width: f32,
    row_height: f32,
    recording: Option<&'a DatabaseRef>,
    writes_recordings: bool,
    child_modal: ChildModalState,
    raised_the_delete: &'a mut Option<DatabaseRef>,
    shelf_action: &'a mut Option<ShelfAction>,
}

fn shelf_footer_row_ui(
    ui: &mut egui::Ui,
    ShelfFooterRowArgs {
        refreshing,
        shelved_count,
        status,
        metrics,
        content_width,
        row_height,
        recording,
        writes_recordings,
        child_modal,
        raised_the_delete,
        shelf_action,
    }: ShelfFooterRowArgs<'_>,
) {
    let left_width =
        (content_width - metrics.action_slot_width - SHELF_SUMMARY_ACTION_GAP).max(0.0);
    let spacing = ui.spacing().item_spacing.x;
    ui.allocate_ui_with_layout(
        egui::vec2(left_width, row_height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(left_width);
            ui.add(
                Label::new(
                    RichText::new(format!(
                        "{ICON_TRAY} {}",
                        shelved_tracks_count_label(shelved_count)
                    ))
                    .weak(),
                )
                .truncate()
                .show_tooltip_when_elided(false),
            );
            if refreshing {
                ui.spinner();
                ui.weak(REFRESHING_LABEL);
            }
        },
    );
    ui.add_space((SHELF_SUMMARY_ACTION_GAP - spacing).max(0.0));
    ui.allocate_ui_with_layout(
        egui::vec2(metrics.action_slot_width, row_height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(metrics.action_slot_width);
            match status {
                GroupUnshelveStatus::PendingAll => {
                    ui.spinner();
                    let label = ui.weak(UNSHELVING_ALL_LABEL);
                    label.widget_info(|| {
                        WidgetInfo::labeled(Role::ProgressIndicator, true, UNSHELVING_ALL_LABEL)
                    });
                }
                GroupUnshelveStatus::CompletedAwaitingRefresh => {
                    ui.spinner();
                    let label = ui.weak(UNSHELVED_LABEL);
                    label.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::ProgressIndicator,
                            true,
                            UNSHELVED_ALL_ACCESSIBLE_LABEL,
                        )
                    });
                }
                GroupUnshelveStatus::PendingTrack => {
                    ui.add_enabled(false, Button::new(UNSHELVE_ALL_LABEL).small())
                        .on_disabled_hover_text(UNSHELVE_PENDING_HOVER);
                }
                GroupUnshelveStatus::Available => {
                    let clicked = ui
                        .add_enabled(writes_recordings, Button::new(UNSHELVE_ALL_LABEL).small())
                        .on_hover_text(UNSHELVE_ALL_HOVER)
                        .on_disabled_hover_text(READ_ONLY_RECORDING_HISTORY_HOVER)
                        .clicked();
                    if clicked {
                        *shelf_action = Some(ShelfAction::UnshelveAll);
                    }
                }
            }

            let can_delete = writes_recordings
                && !child_modal.is_open()
                && status == GroupUnshelveStatus::Available;
            let delete_hover = if !writes_recordings {
                READ_ONLY_RECORDING_HISTORY_HOVER
            } else if child_modal.is_open() {
                CHILD_MODAL_OPEN_HOVER
            } else if status == GroupUnshelveStatus::CompletedAwaitingRefresh {
                UNSHELVE_REFRESH_HOVER
            } else if status != GroupUnshelveStatus::Available {
                UNSHELVE_PENDING_HOVER
            } else {
                DELETE_SHELVED_HOVER
            };
            let delete = FramelessIconButton::new(
                RichText::new(ICON_TRASH).color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
            )
            .enabled(can_delete)
            .hover_text_ui(ui, delete_hover);
            delete.widget_info(|| {
                WidgetInfo::labeled(Role::Button, can_delete, DELETE_SHELVED_TRACKS_ACTION_LABEL)
            });
            if delete.clicked()
                && let Some(recording) = recording
            {
                *raised_the_delete = Some(recording.clone());
            }
        },
    );
}

fn track_unshelve_action_ui(
    ui: &mut egui::Ui,
    summary: &StoredTrackSummary,
    status: TrackUnshelveStatus,
    writes_recordings: bool,
    shelf_action: &mut Option<ShelfAction>,
) {
    let display_number = summary.row().display_number();
    match status {
        TrackUnshelveStatus::Available => {
            let clicked = ui
                .add_enabled(writes_recordings, Button::new(UNSHELVE_LABEL).small())
                .on_hover_text(UNSHELVE_HOVER)
                .on_disabled_hover_text(READ_ONLY_RECORDING_HISTORY_HOVER)
                .clicked();
            if clicked {
                *shelf_action = Some(ShelfAction::UnshelveTrack(summary.key().clone()));
            }
        }
        TrackUnshelveStatus::PendingThisTrack => {
            ui.spinner();
            let label = ui.weak(UNSHELVING_LABEL);
            label.widget_info(|| {
                WidgetInfo::labeled(
                    Role::ProgressIndicator,
                    true,
                    format!("Unshelving track #{display_number}"),
                )
            });
        }
        TrackUnshelveStatus::CompletedAwaitingRefresh => {
            ui.spinner();
            let label = ui.weak(UNSHELVED_LABEL);
            label.widget_info(|| {
                WidgetInfo::labeled(
                    Role::ProgressIndicator,
                    true,
                    format!("Unshelved track #{display_number}"),
                )
            });
        }
        TrackUnshelveStatus::PendingAll => {
            ui.add_enabled(false, Button::new(UNSHELVE_LABEL).small())
                .on_disabled_hover_text(UNSHELVING_ALL_HOVER);
        }
    }
}

struct ErrorWithRetryArgs<'a> {
    content_width: f32,
    row_height: f32,
    message: &'a str,
    retry_enabled: bool,
    retry_hover: &'a str,
    retry_disabled_hover: &'a str,
}

fn error_with_retry_ui(
    ui: &mut egui::Ui,
    ErrorWithRetryArgs {
        content_width,
        row_height,
        message,
        retry_enabled,
        retry_hover,
        retry_disabled_hover,
    }: ErrorWithRetryArgs<'_>,
    on_retry: impl FnOnce(),
) {
    let spacing = ui.spacing().item_spacing.x;
    let retry_width = table::whole_pixels(ui, buttons::button_width(ui, RETRY_LABEL));
    let message_width = (content_width - retry_width - spacing).max(0.0);
    let amber = gt_ui_theme::warning_amber(ui.visuals().dark_mode);

    ui.allocate_ui_with_layout(
        egui::vec2(message_width, row_height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(message_width);
            ui.add(
                Label::new(RichText::new(ICON_WARNING).color(amber))
                    .wrap_mode(TextWrapMode::Extend),
            );
            ui.add(
                Label::new(RichText::new(message).color(amber))
                    .truncate()
                    .show_tooltip_when_elided(false)
                    .sense(Sense::hover()),
            )
            .on_hover_text(message);
        },
    );
    let clicked = ui
        .add_enabled(retry_enabled, Button::new(RETRY_LABEL).small())
        .on_hover_text(retry_hover)
        .on_disabled_hover_text(retry_disabled_hover)
        .clicked();
    if clicked {
        on_retry();
    }
}

pub(super) fn shelved_tracks_count_label(count: usize) -> String {
    format!(
        "{count} shelved {}",
        gt_fmt::pluralize(count, "track", "tracks")
    )
}

pub(super) fn shelved_track_points_label(count: u64) -> String {
    format!(
        "{} {}",
        gt_store::format_count_suffix(count),
        gt_fmt::pluralize(
            usize::try_from(count).unwrap_or(usize::MAX),
            "point",
            "points"
        )
    )
}

pub(super) fn format_stored_track_time_range(time_range: StoredTrackTimeRange) -> String {
    match time_range {
        StoredTrackTimeRange::Span(range) => {
            let start = range.start();
            let end = range.end();
            if start == end {
                format!("{} UTC", start.strftime(UTC_SECOND_FORMAT))
            } else {
                format!("{} UTC", gt_fmt::format_time_range(start, end))
            }
        }
        StoredTrackTimeRange::EmptyRange | StoredTrackTimeRange::MissingTimestamps => {
            EM_DASH.to_owned()
        }
    }
}

fn stored_track_time_range_hover(time_range: StoredTrackTimeRange, formatted: &str) -> &str {
    match time_range {
        StoredTrackTimeRange::Span(_) => formatted,
        StoredTrackTimeRange::EmptyRange => EMPTY_TRACK_RANGE_HOVER,
        StoredTrackTimeRange::MissingTimestamps => MISSING_TRACK_TIMESTAMPS_HOVER,
    }
}

pub(in crate::app) const UNSHELVE_LABEL: &str = "Unshelve";
pub(in crate::app) const UNSHELVE_ALL_LABEL: &str = "Unshelve all";
pub(in crate::app) const DELETE_SHELVED_TRACKS_ACTION_LABEL: &str = "Delete shelved tracks…";
pub(in crate::app) const SHOW_SHELVED_TRACKS_LABEL: &str = "Show shelved tracks";
pub(in crate::app) const HIDE_SHELVED_TRACKS_LABEL: &str = "Hide shelved tracks";
pub(super) const UNSHELVING_LABEL: &str = "Unshelving";
pub(super) const UNSHELVED_LABEL: &str = "Unshelved";
pub(super) const UNSHELVING_ALL_LABEL: &str = "Unshelving all";
pub(super) const UNSHELVED_ALL_ACCESSIBLE_LABEL: &str = "Unshelved all tracks";

const UNSHELVE_HOVER: &str = "Put this track back in the recording";
const UNSHELVE_ALL_HOVER: &str = "Put every shelved track back in the recording";
const UNSHELVE_PENDING_HOVER: &str = "Wait for the active unshelve to finish";
const UNSHELVE_REFRESH_HOVER: &str = "Waiting for the refreshed recording history";
const UNSHELVING_ALL_HOVER: &str = "Unshelving all tracks";
const DELETE_SHELVED_HOVER: &str = "Permanently delete every shelved track of this recording";
const LOADING_SHELF_LABEL: &str = "Loading shelved tracks";
const RETRY_SHELF_HOVER: &str = "Reload this recording's shelved tracks";
const EMPTY_TRACK_RANGE_HOVER: &str = "No navigation points in this stored track";
const MISSING_TRACK_TIMESTAMPS_HOVER: &str = "No usable UTC timestamps in this stored track";

const SHELF_GROUP_FILL: ThemedColor = ThemedColor::new(
    Color32::from_rgb(31, 33, 38),
    Color32::from_rgb(242, 244, 248),
);

const SHELF_GROUP_PAD_X: f32 = 10.0;
const SHELF_COL_GAP: f32 = 12.0;
const SHELF_SUMMARY_ACTION_GAP: f32 = 16.0;
const SHELF_BAND_RIGHT_INSET: f32 = 4.0;
const SHELF_GROUP_BOTTOM_GAP: f32 = 2.0;
const SHELF_BORDER_ALPHA: f32 = 0.75;
const SHELF_CONNECTOR_ALPHA: f32 = 0.45;
const SHELF_DIVIDER_ALPHA: f32 = 0.5;
