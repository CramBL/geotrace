use egui::{
    Align, Button, Label, Layout, RichText, Role, ScrollArea, Spinner, TextStyle, UiBuilder,
    WidgetInfo,
};
use egui_phosphor::regular::{
    ARROW_CLOCKWISE as ICON_RETRY, CHART_LINE_UP as ICON_CHART_LINE_UP, CHECK as ICON_CHECK,
    COPY as ICON_COPY, INFO as ICON_INFO, PAPERCLIP as ICON_PAPERCLIP,
    SLIDERS_HORIZONTAL as ICON_SLIDERS_HORIZONTAL, WARNING as ICON_WARNING,
    WAVE_SINE as ICON_WAVE_SINE,
};
use gt_log_view::LogAttachmentRef;
use gt_pending_writes::WriteAccess;
use gt_store::{ChannelSummary, DatabaseRef, RecordingEntry, RecordingMeta};
use gt_ui_components::{DetailRow, DetailsLayout, ToolWindow, ToolWindowRaise, ToolWindowSizing};
use gt_ui_theme::{EM_DASH, buttons, labels};

use super::delete_recording_prompt::DeleteRecordingTarget;
use super::pending_deletes::{
    DELETING_RECORDING_DISABLED_HOVER, DELETING_RECORDING_HOVER, DELETING_RECORDING_LABEL,
    RecordingDeleteState,
};
use super::presentation::{PresentedRecording, RecordingPresentation};
use super::row_actions::{self, OpenAttachedLog, SecondaryActionAvailability};
use super::table::{
    self, ALREADY_LOADED_HOVER, AWAITING_CHOICE_HOVER, AWAITING_CHOICE_LABEL, LOADED_LABEL,
    OPEN_FAILED_ACCESSIBLE_PREFIX, OPEN_RECORDING_LABEL, OPENING_RECORDING_HOVER,
    OPENING_RECORDING_LABEL,
};
use super::{CHILD_MODAL_OPEN_HOVER, ChildModalState, RETRY_LABEL};
use crate::app::history_db::IdentityRenameTargets;
use crate::app::history_row_opens::{HistoryRowOpens, RowOpenState};
use crate::app::keyboard_scope::{
    KeyboardAccess, LocalEscapeClaim, WindowEscapeAction, WindowKeyboardScope,
};

pub(super) struct RecordingDetailsFrame<'a> {
    pub(super) complete_entries: Option<&'a [RecordingEntry]>,
    pub(super) presentations: &'a [RecordingPresentation],
    pub(super) listing_refreshing: bool,
    pub(super) loaded_metas: &'a [RecordingMeta],
    pub(super) row_opens: &'a HistoryRowOpens,
    pub(super) write_access: WriteAccess,
    pub(super) keyboard_access: KeyboardAccess,
    pub(super) child_modal: ChildModalState,
    pub(super) delete_state: RecordingDeleteState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum DetailsAction {
    DeleteRecording(DeleteRecordingTarget),
    OpenAttachedLog(OpenAttachedLog),
    OpenRecording(DatabaseRef),
    RenameIdentity(DatabaseRef),
}

#[derive(Default)]
pub(super) struct DetailsOutcome {
    pub(super) action: Option<DetailsAction>,
    pub(super) closed: bool,
}

#[derive(Default)]
pub(super) struct RecordingDetailsDialog {
    state: DetailsDialogState,
    footer_height_last_frame: Option<f32>,
    was_open_last_frame: bool,
    keyboard_scope: WindowKeyboardScope,
}

impl RecordingDetailsDialog {
    pub(super) fn window_id() -> egui::Id {
        egui::Id::unique(RECORDING_DETAILS_WINDOW_ID)
    }

    pub(super) fn open(&mut self, recording: DatabaseRef, display_name: String) {
        let already_open = self.is_open();
        self.state = DetailsDialogState::Open(DetailsSession {
            target: recording,
            last_known_name: display_name,
            awaiting_rename_refresh: false,
            needs_initial_focus: true,
            pending_raise: already_open,
        });
        self.keyboard_scope.activate();
    }

    pub(super) fn close(&mut self) {
        self.state = DetailsDialogState::Closed;
        self.footer_height_last_frame = None;
        self.keyboard_scope
            .reset_closed(&mut self.was_open_last_frame);
    }

    pub(super) fn reactivate_keyboard(&mut self) {
        let DetailsDialogState::Open(session) = &mut self.state else {
            return;
        };
        session.needs_initial_focus = true;
        self.keyboard_scope.activate();
    }

    pub(super) fn apply_identity_rename(&mut self, targets: IdentityRenameTargets<'_>) {
        let DetailsDialogState::Open(session) = &mut self.state else {
            return;
        };
        if targets.retarget_ref_in_place(&mut session.target) {
            session.awaiting_rename_refresh = true;
        }
    }

    pub(super) fn reconcile_listing(&mut self, entries: &[RecordingEntry]) {
        let DetailsDialogState::Open(session) = &mut self.state else {
            return;
        };
        session.awaiting_rename_refresh = false;
        if let Some(entry) = entries.iter().find(|entry| entry.db_ref == session.target) {
            session.last_known_name = RecordingPresentation::from_entry(entry)
                .primary_name()
                .to_owned();
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        RecordingDetailsFrame {
            complete_entries,
            presentations,
            listing_refreshing,
            loaded_metas,
            row_opens,
            write_access,
            keyboard_access,
            child_modal,
            delete_state,
        }: RecordingDetailsFrame<'_>,
    ) -> DetailsOutcome {
        if !self.is_open() {
            self.keyboard_scope
                .reset_closed(&mut self.was_open_last_frame);
            return DetailsOutcome::default();
        }

        let escape_guard = self
            .keyboard_scope
            .begin_window_frame(ctx, &mut self.was_open_last_frame);

        let DetailsDialogState::Open(session) = &mut self.state else {
            return DetailsOutcome::default();
        };
        if session.pending_raise {
            ToolWindow::expand(ctx, Self::window_id());
            match ToolWindow::raise(ctx, Self::window_id()) {
                ToolWindowRaise::AlreadyFrontmost | ToolWindowRaise::Queued => {
                    session.pending_raise = false;
                }
                ToolWindowRaise::WaitingForLayout => {
                    ctx.request_repaint();
                }
                ToolWindowRaise::WaitingForPointer => {}
            }
        }

        let resolved = session.resolve(complete_entries, presentations, listing_refreshing);
        let footer_room = self
            .footer_height_last_frame
            .unwrap_or(INITIAL_FOOTER_HEIGHT);
        let mut open = true;
        let mut action = None;
        let mut close_clicked = false;
        let mut footer_height = self.footer_height_last_frame;
        let mut needs_initial_focus = session.needs_initial_focus;

        let window = ToolWindow {
            id: Self::window_id(),
            title: RECORDING_DETAILS_WINDOW_TITLE,
            viewport: ctx.content_rect(),
            sizing: DETAILS_WINDOW_SIZING,
            movable: true,
            resizable: true,
        }
        .show_ui(ctx, &mut open, None, |ui| {
            let body_max_height = (ui.available_height() - footer_room).max(0.0);
            ScrollArea::vertical()
                .id_salt(DETAILS_BODY_SCROLL_ID)
                .auto_shrink([false, true])
                .min_scrolled_height(0.0)
                .max_height(body_max_height)
                .show(ui, |ui| {
                    if let Some(log_open) = resolved.body_ui(ui, session, child_modal, delete_state)
                    {
                        action = Some(DetailsAction::OpenAttachedLog(log_open));
                    }
                });

            let footer_top = ui.min_rect().bottom();
            ui.separator();
            let footer_outcome = render_action_row_ui(
                ui,
                ActionRowContext {
                    resolved,
                    loaded_metas,
                    row_opens,
                    write_access,
                    child_modal,
                    delete_state,
                    needs_initial_focus: &mut needs_initial_focus,
                },
            );
            if footer_outcome.action.is_some() {
                action = footer_outcome.action;
            }
            close_clicked = footer_outcome.close_clicked;
            footer_height = Some(ui.min_rect().bottom() - footer_top);
        });

        session.needs_initial_focus = needs_initial_focus;
        self.footer_height_last_frame = footer_height;

        if close_clicked {
            open = false;
        }
        if let Some(window) = &window
            && self.keyboard_scope.finish_window_escape(
                ctx,
                window.response.layer_id,
                keyboard_access,
                escape_guard,
                LocalEscapeClaim {
                    child_dialog: child_modal.is_open(),
                    local_editor: false,
                },
            ) == WindowEscapeAction::CloseWindow
        {
            open = false;
        }

        if !open {
            self.close();
            return DetailsOutcome {
                action: None,
                closed: true,
            };
        }

        DetailsOutcome {
            action,
            closed: false,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        matches!(self.state, DetailsDialogState::Open(_))
    }

    pub(super) fn target_identity(&self) -> Option<&str> {
        match &self.state {
            DetailsDialogState::Closed => None,
            DetailsDialogState::Open(session) => Some(session.target.identity.as_str()),
        }
    }

    pub(super) fn target(&self) -> Option<&DatabaseRef> {
        match &self.state {
            DetailsDialogState::Closed => None,
            DetailsDialogState::Open(session) => Some(&session.target),
        }
    }
}

#[derive(Default)]
enum DetailsDialogState {
    #[default]
    Closed,
    Open(DetailsSession),
}

struct DetailsSession {
    target: DatabaseRef,
    last_known_name: String,
    awaiting_rename_refresh: bool,
    needs_initial_focus: bool,
    pending_raise: bool,
}

impl DetailsSession {
    fn resolve<'a>(
        &mut self,
        complete_entries: Option<&'a [RecordingEntry]>,
        presentations: &'a [RecordingPresentation],
        listing_refreshing: bool,
    ) -> ResolvedDetailsTarget<'a> {
        let Some(entries) = complete_entries else {
            return if listing_refreshing {
                ResolvedDetailsTarget::Refreshing
            } else {
                ResolvedDetailsTarget::Unavailable
            };
        };
        if let Some((index, entry)) = entries
            .iter()
            .enumerate()
            .find(|(_, entry)| entry.db_ref == self.target)
            && let Some(presentation) = presentations.get(index)
        {
            if self.last_known_name != presentation.primary_name() {
                self.last_known_name = presentation.primary_name().to_owned();
            }
            self.awaiting_rename_refresh = false;
            return ResolvedDetailsTarget::Available(PresentedRecording {
                entry,
                presentation,
            });
        }
        if self.awaiting_rename_refresh && listing_refreshing {
            ResolvedDetailsTarget::Refreshing
        } else {
            ResolvedDetailsTarget::Unavailable
        }
    }

    fn unavailable_header_ui(&self, ui: &mut egui::Ui) {
        ui.add(
            Label::new(RichText::new(&self.last_known_name).strong())
                .wrap()
                .selectable(true),
        );
        ui.add_space(SECTION_SPACING);
        let raw_identity = self.target.identity.as_str();
        metadata_section_header_ui(ui, raw_identity);
        let (_, is_auto) = gt_loaded_files::display_identity(raw_identity);
        let mut rows = vec![DetailRow::new("Stored identity", raw_identity)];
        if is_auto {
            rows.push(DetailRow::new(
                "Identity origin",
                AUTO_GENERATED_ORIGIN_LABEL,
            ));
        }
        DetailsLayout::new(&rows).show_ui(ui);
    }
}

#[derive(Clone, Copy)]
enum ResolvedDetailsTarget<'a> {
    Available(PresentedRecording<'a>),
    Refreshing,
    Unavailable,
}

impl ResolvedDetailsTarget<'_> {
    fn body_ui(
        self,
        ui: &mut egui::Ui,
        session: &DetailsSession,
        child_modal: ChildModalState,
        delete_state: RecordingDeleteState,
    ) -> Option<OpenAttachedLog> {
        match self {
            Self::Available(presented) => {
                render_available_body_ui(ui, presented, child_modal, delete_state)
            }
            Self::Refreshing => {
                session.unavailable_header_ui(ui);
                ui.add_space(SECTION_SPACING);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(REFRESHING_DETAILS_LABEL);
                });
                None
            }
            Self::Unavailable => {
                session.unavailable_header_ui(ui);
                ui.add_space(SECTION_SPACING);
                ui.add(
                    Label::new(
                        RichText::new(RECORDING_UNAVAILABLE_NOTICE)
                            .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
                    )
                    .wrap(),
                );
                None
            }
        }
    }
}

fn render_available_body_ui(
    ui: &mut egui::Ui,
    PresentedRecording {
        entry,
        presentation,
    }: PresentedRecording<'_>,
    child_modal: ChildModalState,
    delete_state: RecordingDeleteState,
) -> Option<OpenAttachedLog> {
    let raw_identity = entry.db_ref.identity.as_str();

    ui.add(
        Label::new(RichText::new(presentation.primary_name()).strong())
            .wrap()
            .selectable(true),
    );
    ui.add_space(SECTION_SPACING);

    metadata_section_header_ui(ui, raw_identity);
    let mut metadata_rows = vec![DetailRow::new("Stored identity", raw_identity)];
    if presentation.is_auto_identity() {
        metadata_rows.push(DetailRow::new(
            "Identity origin",
            AUTO_GENERATED_ORIGIN_LABEL,
        ));
    }
    if let Some(title) = presentation.title() {
        metadata_rows.push(DetailRow::new("Title", title));
    }
    if let Some(device) = presentation.device() {
        metadata_rows.push(DetailRow::new("Device", device));
    }
    if let Some(travel_mode) = presentation.travel_mode() {
        metadata_rows.push(DetailRow::new("Travel mode", travel_mode));
    }
    if let Some(notes) = presentation.notes() {
        metadata_rows.push(DetailRow::new("Notes", notes));
    }
    DetailsLayout::new(&metadata_rows).show_ui(ui);

    ui.add_space(SECTION_SPACING);
    ui.separator();
    ui.add_space(SECTION_SPACING);
    render_data_summary_ui(ui, entry);

    ui.add_space(SECTION_SPACING);
    ui.separator();
    ui.add_space(SECTION_SPACING);
    let opened_log = render_attached_logs_ui(ui, entry, child_modal, delete_state);

    ui.add_space(SECTION_SPACING);
    ui.separator();
    ui.add_space(SECTION_SPACING);
    render_custom_channels_ui(ui, &entry.channels);

    opened_log
}

fn metadata_section_header_ui(ui: &mut egui::Ui, raw_identity: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("{ICON_INFO} {METADATA_SECTION_TITLE}")).strong());
        let copy = ui
            .add(Button::new(format!("{ICON_COPY} {COPY_IDENTITY_LABEL}")).small())
            .on_hover_text(COPY_IDENTITY_HOVER);
        if copy.clicked() {
            ui.ctx().copy_text(raw_identity.to_owned());
        }
    });
}

fn render_data_summary_ui(ui: &mut egui::Ui, entry: &RecordingEntry) {
    let meta = &entry.meta;
    let time_range = table::time_range_text(meta.time_range);
    let duration = table::duration_text(meta.time_range);
    let size = gt_fmt::format_bytes(meta.gtd_size_bytes);
    let tracks = table::track_count_text(entry);
    let nav_points = table::format_stored_count(meta.nav_point_count);
    let sat_reports = table::format_stored_count(meta.sat_report_count);
    let markers = table::format_stored_count(meta.marker_count);
    let event_markers = table::format_stored_count(meta.event_marker_count);

    ui.label(RichText::new(format!("{ICON_CHART_LINE_UP} {DATA_SECTION_TITLE}")).strong());
    let mut rows = vec![
        DetailRow::new("Time range", &time_range),
        DetailRow::new("Duration", &duration),
    ];
    if let Some(debug_tag) = meta.debug_tag {
        rows.push(DetailRow::new("Load", debug_tag.label()));
    }
    rows.extend([
        DetailRow::new("Size", &size),
        DetailRow::new("Tracks", &tracks),
        DetailRow::new("Nav points", &nav_points),
        DetailRow::new("Satellite reports", &sat_reports),
        DetailRow::new("Markers", &markers),
        DetailRow::new("Event markers", &event_markers),
    ]);
    DetailsLayout::new(&rows).show_ui(ui);
}

fn render_attached_logs_ui(
    ui: &mut egui::Ui,
    entry: &RecordingEntry,
    child_modal: ChildModalState,
    delete_state: RecordingDeleteState,
) -> Option<OpenAttachedLog> {
    let heading = if entry.log_attachments.is_empty() {
        format!("{ICON_PAPERCLIP} {ATTACHED_LOGS_SECTION_TITLE}")
    } else {
        format!(
            "{ICON_PAPERCLIP} {ATTACHED_LOGS_SECTION_TITLE} ({})",
            entry.log_attachments.len()
        )
    };
    ui.label(RichText::new(heading).strong());
    if entry.log_attachments.is_empty() {
        ui.weak(NO_ATTACHED_LOGS_LABEL);
        return None;
    }

    let button_width = buttons::button_width(ui, row_actions::OPEN_LOG_LABEL);
    let gap = ui.spacing().item_spacing.x;
    let name_width = (ui.available_width() - button_width - gap).max(0.0);
    let mut opened = None;
    for listed in &entry.log_attachments {
        let name = listed.display_name();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(name_width, 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(name_width);
                    ui.add(Label::new(name.as_ref()).wrap().selectable(true));
                },
            );
            let enabled = !delete_state.is_deleting() && !child_modal.is_open();
            let disabled_hover = if delete_state.is_deleting() {
                DELETING_RECORDING_DISABLED_HOVER
            } else {
                CHILD_MODAL_OPEN_HOVER
            };
            if ui
                .add_enabled(enabled, Button::new(row_actions::OPEN_LOG_LABEL).small())
                .on_hover_text(row_actions::OPEN_LOG_HOVER)
                .on_disabled_hover_text(disabled_hover)
                .clicked()
            {
                opened = Some(OpenAttachedLog {
                    attachment: LogAttachmentRef {
                        recording: entry.db_ref.clone(),
                        id: listed.id,
                    },
                    name: name.into_owned(),
                });
            }
        });
    }
    opened
}

struct FormattedChannel<'a> {
    title: String,
    description: Option<&'a str>,
    unit: &'a str,
    samples: String,
}

impl<'a> FormattedChannel<'a> {
    fn from_summary(channel: &'a ChannelSummary) -> Self {
        let description = channel
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let unit = channel
            .unit
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or(EM_DASH);
        let samples = format!(
            "{} {}",
            table::format_stored_count(channel.sample_count),
            gt_fmt::pluralize(
                usize::try_from(channel.sample_count).unwrap_or(usize::MAX),
                "sample",
                "samples",
            ),
        );
        Self {
            title: table::channel_title(channel),
            description,
            unit,
            samples,
        }
    }
}

fn render_custom_channels_ui(ui: &mut egui::Ui, channels: &[ChannelSummary]) {
    let heading = if channels.is_empty() {
        format!("{ICON_WAVE_SINE} {CUSTOM_CHANNELS_SECTION_TITLE}")
    } else {
        format!(
            "{ICON_WAVE_SINE} {CUSTOM_CHANNELS_SECTION_TITLE} ({})",
            channels.len()
        )
    };
    ui.label(RichText::new(heading).strong());
    if channels.is_empty() {
        ui.weak(NO_CUSTOM_CHANNELS_LABEL);
        return;
    }

    let formatted: Vec<FormattedChannel<'_>> = channels
        .iter()
        .map(FormattedChannel::from_summary)
        .collect();
    let available_width = ui.available_width().max(0.0);
    let gap = CHANNEL_COLUMN_GAP;
    let weak_color = ui.visuals().weak_text_color();

    let unit_width = formatted
        .iter()
        .fold(0.0_f32, |widest, channel| {
            widest.max(labels::text_width(ui, channel.unit, TextStyle::Body))
        })
        .min(available_width * MAX_CHANNEL_UNIT_FRACTION);
    let samples_width = formatted
        .iter()
        .fold(0.0_f32, |widest, channel| {
            widest.max(labels::text_width(
                ui,
                channel.samples.as_str(),
                TextStyle::Body,
            ))
        })
        .min(available_width * MAX_CHANNEL_SAMPLES_FRACTION);
    let name_width = (available_width - unit_width - samples_width - gap * 2.0).max(0.0);

    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(gap, CHANNEL_ROW_SPACING);
        for channel in &formatted {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(name_width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(name_width);
                        ui.add(Label::new(&channel.title).wrap().selectable(true));
                        if let Some(description) = channel.description {
                            ui.add(
                                Label::new(RichText::new(description).small().color(weak_color))
                                    .wrap()
                                    .selectable(true),
                            );
                        }
                    },
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(unit_width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(unit_width);
                        ui.add(
                            Label::new(RichText::new(channel.unit).color(weak_color))
                                .wrap()
                                .selectable(true),
                        );
                    },
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(samples_width, 0.0),
                    Layout::top_down(Align::Max),
                    |ui| {
                        ui.set_width(samples_width);
                        ui.add(
                            Label::new(RichText::new(&channel.samples).color(weak_color))
                                .wrap()
                                .selectable(true),
                        );
                    },
                );
            });
        }
    });
}

struct ActionRowContext<'a> {
    resolved: ResolvedDetailsTarget<'a>,
    loaded_metas: &'a [RecordingMeta],
    row_opens: &'a HistoryRowOpens,
    write_access: WriteAccess,
    child_modal: ChildModalState,
    delete_state: RecordingDeleteState,
    needs_initial_focus: &'a mut bool,
}

struct ActionRowOutcome {
    action: Option<DetailsAction>,
    close_clicked: bool,
}

fn render_action_row_ui(
    ui: &mut egui::Ui,
    ActionRowContext {
        resolved,
        loaded_metas,
        row_opens,
        write_access,
        child_modal,
        delete_state,
        needs_initial_focus,
    }: ActionRowContext<'_>,
) -> ActionRowOutcome {
    let mut action = None;
    let open_state = match resolved {
        ResolvedDetailsTarget::Available(presented) => Some(table::open_state_for_entry(
            presented.entry,
            loaded_metas,
            row_opens,
        )),
        ResolvedDetailsTarget::Refreshing | ResolvedDetailsTarget::Unavailable => None,
    };

    if !delete_state.is_deleting()
        && let Some(RowOpenState::Failed(message)) = open_state
    {
        let notice = format!("{OPEN_FAILED_ACCESSIBLE_PREFIX}: {message}");
        ui.add(
            Label::new(
                RichText::new(format!("{ICON_WARNING} {notice}"))
                    .small()
                    .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode)),
            )
            .wrap(),
        );
    }

    let total_width = ui.available_width();
    let close_width = buttons::button_width(ui, CLOSE_DETAILS_LABEL);
    let mut close_response = None;
    ui.horizontal_wrapped(|ui| {
        match (resolved, open_state) {
            (ResolvedDetailsTarget::Available(_), _) if delete_state.is_deleting() => {
                ui.horizontal(|ui| {
                    ui.add(Spinner::new().size(ui.text_style_height(&TextStyle::Body)));
                    let response = ui
                        .weak(DELETING_RECORDING_LABEL)
                        .on_hover_text(DELETING_RECORDING_HOVER);
                    response.widget_info(|| {
                        WidgetInfo::labeled(Role::ProgressIndicator, true, DELETING_RECORDING_LABEL)
                    });
                });
            }
            (ResolvedDetailsTarget::Available(presented), Some(state)) => {
                if render_open_control_ui(ui, state, child_modal) {
                    action = Some(DetailsAction::OpenRecording(presented.entry.db_ref.clone()));
                }
            }
            (ResolvedDetailsTarget::Refreshing, _) => {
                ui.add_enabled(false, Button::new(OPEN_RECORDING_LABEL))
                    .on_disabled_hover_text(REFRESHING_DETAILS_HOVER);
            }
            (ResolvedDetailsTarget::Unavailable, _) => {
                ui.add_enabled(false, Button::new(OPEN_RECORDING_LABEL))
                    .on_disabled_hover_text(RECORDING_UNAVAILABLE_HOVER);
            }
            (ResolvedDetailsTarget::Available(_), None) => {}
        }

        let write_availability = match resolved {
            ResolvedDetailsTarget::Available(_) if delete_state.is_deleting() => {
                SecondaryActionAvailability::Disabled(DELETING_RECORDING_DISABLED_HOVER)
            }
            ResolvedDetailsTarget::Available(_) if child_modal.is_open() => {
                SecondaryActionAvailability::Disabled(CHILD_MODAL_OPEN_HOVER)
            }
            ResolvedDetailsTarget::Available(_) => {
                SecondaryActionAvailability::for_write_access(write_access)
            }
            ResolvedDetailsTarget::Refreshing => {
                SecondaryActionAvailability::Disabled(REFRESHING_DETAILS_HOVER)
            }
            ResolvedDetailsTarget::Unavailable => {
                SecondaryActionAvailability::Disabled(RECORDING_UNAVAILABLE_HOVER)
            }
        };
        if row_actions::rename_action_spec(write_availability).ui(ui)
            && let ResolvedDetailsTarget::Available(presented) = resolved
        {
            action = Some(DetailsAction::RenameIdentity(
                presented.entry.db_ref.clone(),
            ));
        }

        if row_actions::delete_action_spec(write_availability).ui(ui)
            && let ResolvedDetailsTarget::Available(presented) = resolved
        {
            action = Some(DetailsAction::DeleteRecording(
                DeleteRecordingTarget::from_entry(presented.entry),
            ));
        }

        let used_on_last_line = ui.cursor().left() - ui.max_rect().left();
        let remaining = total_width - used_on_last_line;
        if !ui.is_sizing_pass() && remaining >= close_width + DETAILS_CLOSE_MIN_GAP_PX {
            let line_height = ui.spacing().interact_size.y;
            let close_rect = egui::Rect::from_min_size(
                egui::pos2(
                    ui.max_rect().left() + total_width - close_width,
                    ui.cursor().top(),
                ),
                egui::vec2(close_width, line_height),
            );
            let mut close_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(close_rect)
                    .layout(Layout::right_to_left(Align::Center)),
            );
            close_response = Some(close_ui.button(CLOSE_DETAILS_LABEL));
        }
    });

    let close_response = close_response.unwrap_or_else(|| {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.button(CLOSE_DETAILS_LABEL)
            })
            .inner
        })
        .inner
    });
    if *needs_initial_focus && !ui.is_sizing_pass() {
        close_response.request_focus();
        *needs_initial_focus = false;
    }

    ActionRowOutcome {
        action,
        close_clicked: close_response.clicked(),
    }
}

fn render_open_control_ui(
    ui: &mut egui::Ui,
    state: RowOpenState<'_>,
    child_modal: ChildModalState,
) -> bool {
    let enabled = !child_modal.is_open();
    match state {
        RowOpenState::Available => ui
            .add_enabled(enabled, Button::new(OPEN_RECORDING_LABEL))
            .on_hover_text(OPEN_RECORDING_HOVER)
            .on_disabled_hover_text(CHILD_MODAL_OPEN_HOVER)
            .clicked(),
        RowOpenState::Opening => {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(ui.text_style_height(&TextStyle::Body)));
                let response = ui
                    .weak(OPENING_RECORDING_LABEL)
                    .on_hover_text(OPENING_RECORDING_HOVER);
                response.widget_info(|| {
                    WidgetInfo::labeled(Role::ProgressIndicator, true, OPENING_RECORDING_LABEL)
                });
            });
            false
        }
        RowOpenState::AwaitingChoice => {
            let waiting = ui
                .add_enabled(
                    false,
                    Button::new(format!(
                        "{ICON_SLIDERS_HORIZONTAL} {AWAITING_CHOICE_BUTTON_LABEL}"
                    )),
                )
                .on_disabled_hover_text(AWAITING_CHOICE_HOVER);
            waiting.widget_info(|| WidgetInfo::labeled(Role::Button, false, AWAITING_CHOICE_LABEL));
            false
        }
        RowOpenState::Loaded => {
            let loaded = ui
                .add_enabled(false, Button::new(format!("{ICON_CHECK} {LOADED_LABEL}")))
                .on_disabled_hover_text(ALREADY_LOADED_HOVER);
            loaded.widget_info(|| WidgetInfo::labeled(Role::Button, false, LOADED_LABEL));
            false
        }
        RowOpenState::Failed(message) => ui
            .add_enabled(enabled, Button::new(format!("{ICON_RETRY} {RETRY_LABEL}")))
            .on_hover_text(table::retry_open_hover(message))
            .on_disabled_hover_text(CHILD_MODAL_OPEN_HOVER)
            .clicked(),
    }
}

pub(in crate::app) const RECORDING_DETAILS_WINDOW_TITLE: &str = "Recording details";

pub(super) const AWAITING_CHOICE_BUTTON_LABEL: &str = "Waiting…";

pub(super) const COPY_IDENTITY_LABEL: &str = "Copy identity";

pub(super) const CLOSE_DETAILS_LABEL: &str = "Close";

pub(super) const RECORDING_UNAVAILABLE_NOTICE: &str = "This recording is no longer in history";

const RECORDING_DETAILS_WINDOW_ID: &str = "history_recording_details";

const DETAILS_BODY_SCROLL_ID: &str = "history_recording_details_body";

const DETAILS_WINDOW_SIZING: ToolWindowSizing = ToolWindowSizing {
    preferred_fraction: egui::vec2(0.45, 0.72),
    minimum_size: egui::vec2(320.0, 220.0),
    maximum_fraction: egui::vec2(0.9, 0.9),
};

pub(super) const DETAILS_CLOSE_MIN_GAP_PX: f32 = 24.0;

const INITIAL_FOOTER_HEIGHT: f32 = 36.0;

const SECTION_SPACING: f32 = 6.0;

const CHANNEL_COLUMN_GAP: f32 = 10.0;

const CHANNEL_ROW_SPACING: f32 = 6.0;

const MAX_CHANNEL_UNIT_FRACTION: f32 = 0.22;

const MAX_CHANNEL_SAMPLES_FRACTION: f32 = 0.34;

const METADATA_SECTION_TITLE: &str = "Metadata";

const DATA_SECTION_TITLE: &str = "Data";

const ATTACHED_LOGS_SECTION_TITLE: &str = "Attached logs";

const CUSTOM_CHANNELS_SECTION_TITLE: &str = "Custom channels";

const AUTO_GENERATED_ORIGIN_LABEL: &str = "Auto-generated";

const NO_ATTACHED_LOGS_LABEL: &str = "No attached logs";

const NO_CUSTOM_CHANNELS_LABEL: &str = "No custom channels";

const COPY_IDENTITY_HOVER: &str = "Copy the raw stored identity";

const OPEN_RECORDING_HOVER: &str = "Load this recording into the workspace";

const RECORDING_UNAVAILABLE_HOVER: &str = "This recording is no longer in history";

const REFRESHING_DETAILS_LABEL: &str = "Refreshing recording details";

const REFRESHING_DETAILS_HOVER: &str = "Wait for the updated recording list";
