use std::sync::Arc;

use egui::{Button, CentralPanel, Label, MenuBar, Popup, ProgressBar, RichText, Sides, Window};
use egui_phosphor::regular::CHART_LINE_UP as ICON_CHART_LINE_UP;
use egui_phosphor::regular::CHECK as ICON_CHECK;
use egui_phosphor::regular::CLOCK_COUNTER_CLOCKWISE as ICON_CLOCK_COUNTER_CLOCKWISE;
use egui_phosphor::regular::GEAR as ICON_GEAR;
use egui_phosphor::regular::TERMINAL_WINDOW as ICON_TERMINAL_WINDOW;
use egui_phosphor::regular::TRASH as ICON_TRASH;
use gt_ionex::quiet_time::QuietTimeDeviationPeak;
use gt_loaded_files::RecordingNames;
use gt_map::MapLayer;
use gt_side_panel::widgets::PointClickRequests;
use gt_side_panel::{
    DetachRequest, DragDetach, NodeKey, PanelContext, SidePanelEvent, SnapCostingTarget,
    SnapPanelView,
};
use gt_store::DatabaseRef;
use gt_types::{FileIdx, FixRef, LoadedFile, TrackIdx, TrackRef};
use gt_ui_components::{ToolWindow, ToolWindowSizing};
use gt_ui_types::{
    ArcIdentity, ContextLines, GeomagneticSeries, HighlightScope, JammingSeries, MapElementRef,
    MapEligibility, MapHighlight, TecSeries,
};
use jiff::{SignedDuration, Timestamp};
use rustc_hash::FxHashMap;

use super::context_line::ContextSpan;
use super::fix_positions::FixPositionTimeline;
use super::history_db::UNAVAILABLE_DATABASE_MESSAGE;
use super::loader::{
    CompletedLoad, FINISHED_JOB_EXPIRE_SECS, FINISHED_JOB_FADE_START_SECS, GtdLoadMode,
};
use super::log_viewer::{self, LogViewerContext};
use super::modals::{SnapAutoChoice, SnapConsentChoice, SnapReplaceChoice, SnapScopeChoice};
use super::panes::MainBehavior;
use super::query::QueryAction;
use super::query::results::ResultsOutputs;
use super::query_run::QuerySeries;
use super::read_only_session::READ_ONLY_RECORDING_HISTORY_HOVER;
use super::shutdown::FrameContents;
use super::snap_state::PendingSnapRequest;
use super::space_weather_warning::{
    self, RecordingUnderAssessment, TecDeviationEvidence, TrackSeries, TrackUnderAssessment,
};
use super::storage::{DatabasesPending, OPENING_DATABASES, QueuedLoad};
#[cfg(feature = "self-update")]
use super::update;
use super::workspace_delete::{
    DeleteShortcutOwner, FrameShortcutContext, PendingUnloadState, TrackDataSurface,
};
use super::{App, SharedAppState, modals};

pub(super) struct PendingTrackDataDetach {
    pub(super) docked_rect: egui::Rect,
    pub(super) drag: DragDetach,
}

impl PendingTrackDataDetach {
    fn floating_rect(self, ctx: &egui::Context, viewport: egui::Rect) -> egui::Rect {
        let Self { docked_rect, drag } = self;
        let size = TRACK_DATA_WINDOW_SIZING.constrain_size(viewport, docked_rect.size());
        let pointer = ctx.pointer_latest_pos().unwrap_or(drag.pointer_position);
        let grab_offset = drag.press_origin - docked_rect.min;
        let position = (pointer - grab_offset).clamp(viewport.min, viewport.max - size);
        egui::Rect::from_min_size(position, size)
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.session_navigation.observe_raw_input(ctx, input);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.complete_session_panel_raise();
        self.begin_shutdown_if_requested(ctx);
        self.apply_finished_background_work(ctx);
        self.drive_shutdown(ctx);
        self.receive_query_completion();
        self.dispatch_session_request(ctx);
        self.drive_settings_autosave(ctx);
    }

    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.flush_settings();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.shutdown_ui(ui) == FrameContents::ShutdownWindow {
            return;
        }
        if self.shutdown.has_begun() {
            ui.disable();
        }

        // Kick off the one-shot startup update check (no-op after the first
        // frame, and only when enabled / release build / not offline).
        #[cfg(feature = "self-update")]
        if self.should_check_for_updates() {
            self.update_checker.start(ui.ctx());
        }

        let load_problems_were_open = !self.load_failures.is_empty();
        let popup_was_open = Popup::is_any_open(ui.ctx());
        let dialog_was_open = self.has_open_foreground_dialog();
        if self.association_dialog.is_none() {
            self.load_failures.handle_keyboard(ui.ctx());
        }
        self.wait_for_the_data_directory(ui);
        self.show_interrupted_delete_prompts(ui);
        self.retry_marking_the_data_directory_in_the_background(ui.ctx());
        if !self.shutdown.has_begun() {
            self.load_files_from_dialog_drops_and_paste(ui);
        }
        self.show_top_menu_bar(ui);
        self.forward_legend_hover_to_map_highlight();
        // `App::ui` copies the names out of the cache. The panels and panes
        // below borrow the whole shared state, which holds the cache itself.
        let recording_names = {
            let mut shared = self.shared.borrow_mut();
            let SharedAppState {
                loaded_files,
                recording_name_template,
                recording_names,
                ..
            } = &mut *shared;
            recording_names
                .names(loaded_files, recording_name_template)
                .clone()
        };
        let track_data_surface = self.show_track_data_panel(ui, &recording_names);
        self.show_central_area(ui, &recording_names);
        self.apply_log_viewer_requests();
        self.store_attached_log_settings_edits();
        self.store_the_hidden_tracks_the_user_changed();

        let apply_resegment = self.show_settings_window(ui);
        if apply_resegment {
            self.apply_resegmentation();
        }
        self.reference_window.show(ui.ctx());
        self.show_session_traffic_window(ui);

        if self.map.layer() == MapLayer::Satellite && !self.map.has_mapbox_token() {
            modals::show_mapbox_token_dialog(ui, &mut self.map, &mut self.mapbox_token_field);
        }

        modals::show_about_dialog(ui, &mut self.about_open, self.app_version);

        self.show_snap_prompts(ui);
        self.show_loading_progress_overlay(ui);
        show_drop_hint_overlay(ui.ctx());
        self.show_debug_build_and_read_only_markers(ui);
        for request in self.load_failures.show_window(ui.ctx()) {
            self.apply_load_problem_request(request);
        }
        if load_problems_were_open
            && self.load_failures.is_empty()
            && let Some(log) = self.log_viewer.selected_log()
        {
            self.log_viewer.return_table_focus(log, &self.logs);
        }
        let unloaded_this_frame = self.apply_pending_unload_and_removal(ui);

        modals::show_orphaned_event_markers_popup(ui, &mut self.orphaned_event_markers);
        modals::show_load_warnings_dialog(ui, &mut self.shared.borrow_mut().warnings_popup);
        modals::show_recording_details_dialog(ui, &mut self.shared.borrow_mut().metadata_popup);

        self.show_history_window(ui);
        self.show_history_failure_prompt(ui);
        self.show_resegment_prompt(ui);
        self.show_recordings_already_in_history_prompt(ui);
        self.show_auto_prune_prompt(ui);
        self.show_environment_prune_prompt(ui);
        self.show_log_association_dialog(ui);

        // Show the self-update prompt (if an in-place update was found and not
        // skipped). Package-manager/manual builds show the menu-bar badge instead.
        #[cfg(feature = "self-update")]
        if let Some(event) = self
            .update_checker
            .ui(ui.ctx(), self.skipped_version.as_deref())
        {
            match event {
                update::UpdateEvent::Skip(version) => self.skipped_version = Some(version),
            }
        }

        if !self.shutdown.has_begun() {
            let foreground_dialog_open = dialog_was_open || self.has_open_foreground_dialog();
            match track_data_surface {
                Some(surface) => self.handle_track_data_shortcuts(
                    ui.ctx(),
                    FrameShortcutContext {
                        surface,
                        foreground_dialog_open,
                        popup_was_open,
                    },
                    PendingUnloadState {
                        already_applied_this_frame: unloaded_this_frame,
                    },
                ),
                None => self
                    .track_data_keyboard_scope
                    .clear_for_hidden_surface(ui.ctx()),
            }
        }

        self.apply_session_panel_reveals(ui.ctx());
        self.toasts.show(ui.ctx());

        self.sync_settings_autosave();
        self.drive_settings_autosave(ui.ctx());

        self.complete_session_navigation_after_input(ui.ctx());
    }
}

impl App {
    pub(super) fn query_filter_active(&self) -> bool {
        self.editor_query
            .session()
            .map_matches(self.shared.borrow().loaded_files.view())
            .is_some_and(|matches| !matches.is_empty())
    }

    pub(super) fn apply_finished_recording_work(&mut self, ctx: &egui::Context) {
        // Adopt the databases first: what waited on them starts in the frame
        // they arrive.
        self.adopt_finished_archive_inspection();
        self.adopt_finished_storage_open();

        // Drain background load results first so newly loaded data is
        // visible in the same frame that it arrives.
        let completed_loads: Vec<CompletedLoad> = self.loader.drain();
        let frame_time = ctx.input(|i| i.time);
        for completed in completed_loads {
            self.handle_completed_load(completed, frame_time);
        }

        // Apply any results the history worker has finished since last frame.
        let history_responses = self.history.poll_responses();
        for resp in history_responses.completed {
            self.handle_history_response(resp);
        }
        if history_responses.disconnected && self.history.available() {
            let failed_opens = self.history_opens.fail_pending_reads();
            self.toast_disconnected_history_opens(&failed_opens);
            self.history_window
                .fail_pending_identity_rename(UNAVAILABLE_DATABASE_MESSAGE.to_owned());
            self.history_window
                .fail_pending_shelf_requests(UNAVAILABLE_DATABASE_MESSAGE);
            if self.history_window.fail_pending_deletes() {
                self.report_history_update_failure(UNAVAILABLE_DATABASE_MESSAGE);
            }
        }
        self.expire_stale_history_settings();
        self.resolve_initial_log_associations();
        self.warn_once_that_a_newer_version_stored_ui_state();
    }

    fn apply_finished_background_work(&mut self, ctx: &egui::Context) {
        self.apply_finished_recording_work(ctx);
        self.jamming.poll();
        self.geomagnetic_indices.poll();
        self.tec_maps.poll();
        self.solar_flares.poll();
        self.poll_environment_prune();

        // Apply finished snap runs and progress updates, persist completed
        // runs of history-stored files, and let the queue react to
        // visibility changes (parked entries may become eligible).
        let completed_snaps = self.snap.poll();
        if !completed_snaps.is_empty() {
            self.persist_snap_runs(&completed_snaps);
        }
        self.snap
            .set_visibility(self.shared.borrow().tree.visibility());
        if std::mem::take(&mut self.snap_auto_sweep) && !self.shutdown.has_begun() {
            self.queue_auto_snaps();
        }
    }

    fn load_files_from_dialog_drops_and_paste(&mut self, ui: &egui::Ui) {
        // Consume a pending file-picker result and dispatch the chosen path.
        for dialog in self.loader.drain_file_dialogs() {
            if let Some(attempt) = dialog.recovery {
                self.apply_recovery_file_selection(attempt, dialog.selection);
            } else if let Some((path, mode)) = dialog.selection {
                self.load_arriving_files(vec![QueuedLoad::Path { path, mode }]);
            }
        }

        // The recordings history already holds raise one prompt between them:
        // the whole drop goes in as one batch.
        let dropped = ui.ctx().input(|i| i.raw.dropped_files.clone());
        let mut arriving = Vec::new();
        for file in dropped {
            let path = file.path();
            // Native drops carry an absolute path, web drops only a relative
            // file name plus bytes read through the handle.
            if path.is_absolute() {
                arriving.push(QueuedLoad::Path {
                    path: path.to_path_buf(),
                    mode: GtdLoadMode::Regular,
                });
            } else if let Ok(bytes) = file.bytes() {
                let name = path.file_name().map_or_else(
                    || "dropped file".to_owned(),
                    |n| n.to_string_lossy().into_owned(),
                );
                arriving.push(QueuedLoad::Bytes {
                    bytes: bytes.into(),
                    name,
                });
            }
        }
        if !arriving.is_empty() {
            self.load_arriving_files(arriving);
        }

        self.load_pasted_log_text(ui.ctx());
    }

    /// Reads a Ctrl+V anywhere in the app as log text, unless a widget holds
    /// keyboard focus: a paste into a text field belongs to that field.
    ///
    /// Only text arrives as [`egui::Event::Paste`], so other clipboard content
    /// never reaches this.
    fn load_pasted_log_text(&mut self, ctx: &egui::Context) {
        if ctx.memory(|memory| memory.focused()).is_some() {
            return;
        }
        // Taken out of the frame's events: nothing else may act on a paste the
        // log loader has claimed.
        let pasted = ctx.input_mut(|input| {
            let mut pasted: Vec<String> = Vec::new();
            input.events.retain_mut(|event| match event {
                egui::Event::Paste(text) => {
                    pasted.push(std::mem::take(text));
                    false
                }
                _ => true,
            });
            pasted
        });
        let arriving: Vec<QueuedLoad> = pasted
            .into_iter()
            .filter(|text| !text.is_empty())
            .map(QueuedLoad::PastedText)
            .collect();
        if !arriving.is_empty() {
            self.load_arriving_files(arriving);
        }
    }

    fn handle_track_data_shortcuts(
        &mut self,
        ctx: &egui::Context,
        context: FrameShortcutContext,
        pending_unload: PendingUnloadState,
    ) {
        let DeleteShortcutOwner::TrackData(owner) = self
            .track_data_keyboard_scope
            .resolve_delete_owner(ctx, context)
        else {
            return;
        };
        let command = {
            let shared = self.shared.borrow();
            owner.take_delete_unload_command(
                ctx,
                &shared.tree,
                shared.loaded_files.view(),
                pending_unload,
            )
        };
        if let Some(command) = command {
            self.unload_items_from_view(command.items());
            ctx.request_repaint();
            return;
        }
        if owner.take_detached_escape(ctx, context.surface) {
            self.shared.borrow_mut().tree.detached = false;
            ctx.request_repaint();
        }
    }

    pub(super) fn has_open_non_history_foreground_dialog(&self) -> bool {
        let shared = self.shared.borrow();
        let shared_dialog_open = shared.tree.shelve_confirm.is_some()
            || shared.warnings_popup.is_some()
            || shared.metadata_popup.is_some();
        drop(shared);
        let snap_auto_prompt_open = !self.snap_consent_prompt
            && self.snap_settings.auto_snap.is_none()
            && self.snap_settings.consent_granted()
            && self.any_snappable_track();
        let update_prompt_open = {
            #[cfg(feature = "self-update")]
            {
                self.update_checker
                    .prompt_open(self.skipped_version.as_deref())
            }
            #[cfg(not(feature = "self-update"))]
            {
                false
            }
        };
        shared_dialog_open
            || self.about_open
            || self.association_dialog.is_some()
            || (self.map.layer() == MapLayer::Satellite && !self.map.has_mapbox_token())
            || self.snap_replace_prompt.is_some()
            || self.snap_scope_prompt.is_some()
            || self.snap_consent_prompt
            || snap_auto_prompt_open
            || !self.load_failures.is_empty()
            || self.orphaned_event_markers.is_some()
            || self.history_failure.is_some()
            || self.pending_resegment.is_some()
            || self.pending_recordings_already_in_history.is_some()
            || self.pending_auto_prune.is_some()
            || self.pending_environment_prune.is_some()
            || self.storage_open.has_open_dialog()
            || update_prompt_open
    }

    fn has_open_foreground_dialog(&self) -> bool {
        self.history_window.has_open_dialog() || self.has_open_non_history_foreground_dialog()
    }

    fn show_top_menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top_panel").show(ui, |ui| {
            MenuBar::new().ui(ui, |ui| {
                // Left zone - the File menu
                ui.menu_button("File", |ui| {
                    if ui.button("Open…").clicked() {
                        self.loader.open_file_dialog(GtdLoadMode::Regular);
                        ui.close();
                    }
                    if ui.button("Open debug…").clicked() {
                        self.loader.open_file_dialog(GtdLoadMode::DebugTimeRepair {
                            backward_jump_threshold: SignedDuration::from_secs(i64::from(
                                self.debug_time_repair_threshold_seconds,
                            )),
                        });
                        ui.close();
                    }
                    self.session_traffic_window
                        .menu_ui(ui, self.session_bridge.server().is_some());
                    ui.separator();
                    if ui.button("About GeoTrace").clicked() {
                        self.about_open = true;
                        ui.close();
                    }
                });

                // Right zone - utility windows and preferences, trailing-aligned
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::widgets::global_theme_preference_buttons(ui);

                    ui.separator();

                    if ui
                        .selectable_label(self.settings_open, ICON_GEAR)
                        .on_hover_text("Settings")
                        .clicked()
                    {
                        self.settings_open = !self.settings_open;
                    }

                    if ui
                        .selectable_label(self.history_window.open, ICON_CLOCK_COUNTER_CLOCKWISE)
                        .on_hover_text(HISTORY_BUTTON_HOVER)
                        .accessible_name(HISTORY_BUTTON_LABEL)
                        .clicked()
                    {
                        self.set_history_window_open(!self.history_window.open);
                    }

                    self.log_viewer.toolbar_button_ui(ui);
                    log_viewer::settings_status::toolbar_ui(
                        ui,
                        &self.logs,
                        self.attachment_settings_write_access(),
                        &mut self.log_viewer_requests,
                    );

                    // While a query is filtering the map but its window is
                    // closed, the button turns amber with a "!" so the active
                    // filter is not forgotten. Right-click clears it. The amber
                    // is dimmed in light mode, where the bright tone glares.
                    let query_active = self.query_filter_active();
                    let show_alert = query_active && !self.query_window.open;
                    let query_label = if show_alert {
                        RichText::new(format!("{ICON_TERMINAL_WINDOW} !"))
                            .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode))
                    } else {
                        RichText::new(ICON_TERMINAL_WINDOW)
                    };
                    let query_button = ui.selectable_label(self.query_window.open, query_label);
                    let query_button = if query_active {
                        query_button.on_hover_text(format!(
                            "Query the loaded data. A query filter is active {} \
                             right-click to clear it.",
                            gt_ui_theme::EM_DASH
                        ))
                    } else {
                        query_button.on_hover_text("Query the loaded data")
                    };
                    if query_button.clicked() {
                        self.query_window.open = !self.query_window.open;
                    }
                    if query_active {
                        query_button.context_menu(|ui| {
                            if ui
                                .button(format!("{ICON_TRASH} Clear query filter"))
                                .clicked()
                            {
                                self.editor_query.clear_results();
                                ui.close();
                            }
                        });
                    }

                    // A subtle "update available" hint for builds that can't
                    // self-update (Homebrew, MSI, manual download). A self-updatable
                    // install gets the prompt.
                    #[cfg(feature = "self-update")]
                    if let Some(new_version) = self.update_checker.badge_version() {
                        ui.separator();
                        let text = RichText::new("Update available")
                            .color(gt_ui_theme::warning_amber(ui.visuals().dark_mode));
                        if ui
                            .add(Label::new(text).sense(egui::Sense::click()))
                            .on_hover_text(format!(
                                "GeoTrace {new_version} is available (current: {}). Update \
                                 through your package manager, or open the releases page.",
                                self.app_version
                            ))
                            .clicked()
                        {
                            ui.ctx()
                                .open_url(egui::OpenUrl::new_tab(update::RELEASES_URL));
                        }
                    }
                });
            });
        });
    }

    fn forward_legend_hover_to_map_highlight(&self) {
        // Forward the previous frame's plot-legend hover so NavMap::draw's
        // track layers highlight the matching file on the map this frame.
        // NavMap overwrites `highlight.hover` with its own pointer-hover at
        // the end of draw(), which is fine: the plot re-derives its line
        // highlight from `legend_hover_file` directly, so this write only
        // needs to survive until the map has rendered.
        let mut s = self.shared.borrow_mut();
        if let Some(fi) = s.plot_state.legend_hover_file {
            s.highlight.hover = Some(HighlightScope::File {
                file_index: FileIdx::new(fi),
            });
        }
    }

    fn show_track_data_panel(
        &mut self,
        ui: &mut egui::Ui,
        recording_names: &RecordingNames,
    ) -> Option<TrackDataSurface> {
        // Snap view for the side panel, resolved once per frame and shared by
        // the docked and detached call sites. The trigger's request is drained
        // after the panel, mirroring the other panel requests.
        let snap_rows = self.snap_row_views();
        let snap_costing_choices = Self::costing_choices();
        let snap_progress = {
            let progress = self.snap.progress();
            gt_side_panel::SnapProgressView {
                in_flight: progress
                    .in_flight
                    .map(|run| gt_side_panel::SnapInFlightView {
                        track: run.track,
                        completed_chunks: run.completed_chunks,
                        total_chunks: run.total_chunks,
                    }),
                queued: progress.queued,
            }
        };
        let snap_view = SnapPanelView {
            offline: self.offline,
            consent_pending: !self.snap_settings.consent_granted(),
            rows: &snap_rows,
            costing_choices: &snap_costing_choices,
            progress: &snap_progress,
        };
        let mut snap_request: Option<TrackRef> = None;
        let mut snap_visibility_request: Option<TrackRef> = None;
        let mut snap_costing_request: Option<(SnapCostingTarget, gt_ui_types::SnapCosting)> = None;
        let mut sky_trails_request: Option<gt_ui_types::SkyTrailsRequest> = None;
        let mut shelf_request: Option<DatabaseRef> = None;

        let read_only_recording_history_hover =
            (!self.pending_writes.write_access().allows_writing())
                .then_some(READ_ONLY_RECORDING_HISTORY_HOVER);

        let detached = self.shared.borrow().tree.detached;
        let surface_event;
        let track_data_surface;
        let mut docked_rect = None;
        if !detached {
            let shown = egui::Panel::left("track_data_panel")
                .min_size(240.0)
                .show(ui, |ui| {
                    let mut refmut = self.shared.borrow_mut();
                    let s = &mut *refmut;
                    let loaded_files = s.loaded_files.view();
                    gt_side_panel::show_side_panel(
                        ui,
                        &mut PanelContext {
                            loaded_files,
                            tree: &mut s.tree,
                            highlight: &mut s.highlight,
                            filter: &mut s.filter,
                            filter_state: &mut s.filter_state,
                            map_center_request: &mut s.map_center_request,
                            popup_pos_request: &mut s.popup_pos_request,
                            query_matches: self.editor_query.session().map_matches(loaded_files),
                            zoom_to_visible_request: &mut s.zoom_to_visible_request,
                            warnings_request: &mut s.warnings_popup,
                            shelf_request: &mut shelf_request,
                            read_only_recording_history_hover,
                            clear_query_request: &mut s.clear_query_request,
                            display_mask: s.display_mask,
                            recording_names,
                            metadata_request: &mut s.metadata_popup,
                            snap: snap_view,
                            snap_request: &mut snap_request,
                            snap_visibility_request: &mut snap_visibility_request,
                            snap_costing_request: &mut snap_costing_request,
                            sky_trails_request: &mut sky_trails_request,
                        },
                    )
                });
            surface_event = shown.inner;
            docked_rect = Some(shown.response.rect);
            track_data_surface = Some(TrackDataSurface::Docked {
                layer: shown.response.layer_id,
                rect: shown.response.rect,
            });
        } else {
            // Separate Wayland surfaces can suspend event delivery and block the application.
            let mut is_open = true;
            let viewport = ui.ctx().content_rect();
            let transfer_drag = self.pending_track_data_detach.is_some()
                && ui.input(|input| input.pointer.primary_down());
            let mut pending_rect = self
                .pending_track_data_detach
                .take()
                .map(|pending| pending.floating_rect(ui.ctx(), viewport));
            let shown = ToolWindow {
                id: egui::Id::unique(TRACK_DATA_WINDOW_ID),
                title: "Track data",
                viewport,
                sizing: TRACK_DATA_WINDOW_SIZING,
                movable: true,
                resizable: true,
            }
            .show_ui(ui.ctx(), &mut is_open, Some(&mut pending_rect), |ui| {
                if self.shutdown.has_begun() {
                    ui.disable();
                }
                let mut refmut = self.shared.borrow_mut();
                let s = &mut *refmut;
                let loaded_files = s.loaded_files.view();
                gt_side_panel::show_side_panel(
                    ui,
                    &mut PanelContext {
                        loaded_files,
                        tree: &mut s.tree,
                        highlight: &mut s.highlight,
                        filter: &mut s.filter,
                        filter_state: &mut s.filter_state,
                        map_center_request: &mut s.map_center_request,
                        popup_pos_request: &mut s.popup_pos_request,
                        query_matches: self.editor_query.session().map_matches(loaded_files),
                        zoom_to_visible_request: &mut s.zoom_to_visible_request,
                        warnings_request: &mut s.warnings_popup,
                        shelf_request: &mut shelf_request,
                        read_only_recording_history_hover,
                        clear_query_request: &mut s.clear_query_request,
                        display_mask: s.display_mask,
                        recording_names,
                        metadata_request: &mut s.metadata_popup,
                        snap: snap_view,
                        snap_request: &mut snap_request,
                        snap_visibility_request: &mut snap_visibility_request,
                        snap_costing_request: &mut snap_costing_request,
                        sky_trails_request: &mut sky_trails_request,
                    },
                )
            });
            track_data_surface = shown.as_ref().and_then(|shown| {
                (is_open && shown.inner.is_some()).then_some(TrackDataSurface::Detached {
                    layer: shown.response.layer_id,
                })
            });
            surface_event = shown.and_then(|shown| shown.inner.flatten());
            if transfer_drag && is_open {
                ToolWindow::transfer_pointer_drag(ui.ctx(), egui::Id::unique(TRACK_DATA_WINDOW_ID));
            }
            if !is_open {
                self.shared.borrow_mut().tree.detached = false;
            }
        }

        match surface_event {
            Some(SidePanelEvent::Dock) => {
                self.shared.borrow_mut().tree.detached = false;
                self.pending_track_data_detach = None;
                ui.ctx().request_repaint();
            }
            Some(SidePanelEvent::Detach(request)) => {
                self.shared.borrow_mut().tree.detached = true;
                self.pending_track_data_detach = match request {
                    DetachRequest::PopOut => None,
                    DetachRequest::Drag(drag) => {
                        docked_rect.map(|docked_rect| PendingTrackDataDetach { docked_rect, drag })
                    }
                };
                ui.ctx().request_repaint();
            }
            None => {}
        }

        // The mark counting a recording's shelved tracks opens the History
        // window on its shelf.
        if let Some(recording) = shelf_request {
            self.invalidate_history_listing();
            self.history_window.open_shelf(recording);
        }

        if let Some(track_ref) = snap_request {
            self.handle_snap_request(vec![track_ref]);
        }
        if let Some((target, choice)) = snap_costing_request {
            self.handle_snap_costing_request(target, choice);
        }
        if let Some(track_ref) = snap_visibility_request
            && !self.hidden_snapped.remove(&track_ref)
        {
            self.hidden_snapped.insert(track_ref);
        }

        // "Show sky trails" from either the side panel or the map context
        // menu (the latter routed through shared state) opens the window.
        let map_trails_request = self.shared.borrow_mut().sky_trails_request.take();
        if let Some(request) = sky_trails_request.or(map_trails_request) {
            self.sky_trails_window.open(request);
        }

        let reference_request = self.shared.borrow_mut().reference_document_request.take();
        if let Some(document) = reference_request {
            self.reference_window.open(document);
        }

        // "Reset filters" also drops the query filter so the map fully clears.
        if std::mem::take(&mut self.shared.borrow_mut().clear_query_request) {
            self.editor_query.clear_results();
        }
        track_data_surface
    }

    /// The span the context metric lines are resolved over: the one the plot
    /// drew last frame, or [`None`] before it has drawn at all.
    fn context_span_of(plot_state: &gt_plot::PlotState) -> Option<ContextSpan> {
        plot_state.visible_x_range().map(ContextSpan::covering)
    }

    /// Where the receiver was over time, rebuilt when the loaded recordings
    /// change.
    fn fix_position_timeline(&mut self) -> Arc<FixPositionTimeline> {
        let shared = self.shared.borrow();
        Arc::clone(self.fix_positions.timeline(&shared.loaded_files))
    }

    /// The context metric lines over `span`, read from the archives at the
    /// receiver's positions.
    fn context_lines(
        &mut self,
        span: Option<ContextSpan>,
        positions: &Arc<FixPositionTimeline>,
    ) -> ContextLines {
        let Some(span) = span else {
            return ContextLines::default();
        };
        ContextLines {
            jamming: self.jamming.context_line(span, positions),
            geomagnetic: self.geomagnetic_indices.context_lines(span),
            tec: self.tec_maps.context_line(span, positions),
        }
    }

    /// Each track's peak TEC deviation, with what the archived geomagnetic
    /// indices hold over the hours before the epoch it peaks at.
    ///
    /// The indices are read only for a deviation the index grades a storm,
    /// which is the only one a warning line states.
    fn tec_deviation_evidence(
        &mut self,
        peaks: &FxHashMap<TrackRef, QuietTimeDeviationPeak>,
    ) -> FxHashMap<TrackRef, TecDeviationEvidence> {
        let geomagnetic_indices = &mut self.geomagnetic_indices;
        peaks
            .iter()
            .map(|(&track, &peak)| {
                let geomagnetic_before_peak = peak
                    .deviation
                    .grade()
                    .is_a_storm()
                    .then(|| geomagnetic_indices.activity_before_peak(track, peak.epoch))
                    .flatten();
                (
                    track,
                    TecDeviationEvidence {
                        peak,
                        geomagnetic_before_peak,
                    },
                )
            })
            .collect()
    }

    /// Assess every loaded recording against the archived environment values,
    /// and toast the ones a disturbance reaches for the first time.
    ///
    /// Runs every frame: a fetch worker archiving a day replaces the series it
    /// reaches, which is what warns about a recording loaded before its days
    /// arrived.
    fn assess_space_weather(
        &mut self,
        jamming: &JammingSeries,
        geomagnetic: &GeomagneticSeries,
        tec: &TecSeries,
        tec_deviations: &FxHashMap<TrackRef, TecDeviationEvidence>,
        positions: &Arc<FixPositionTimeline>,
        recording_names: &RecordingNames,
    ) {
        let toasts = {
            let shared = self.shared.borrow();
            let loaded_files = shared.loaded_files.view();
            let files = loaded_files.files();
            let recordings: Vec<RecordingUnderAssessment<'_>> = loaded_files
                .entries()
                .enumerate()
                .filter_map(|(index, entry)| {
                    let file = entry.file();
                    // A recording with no track covers no span: it enters no
                    // assessment.
                    let span = file.metadata.time_range?;
                    let fi = FileIdx::new(index);
                    let tracks = file
                        .tracks
                        .iter()
                        .enumerate()
                        .map(|(ti, track)| {
                            let track_ref = TrackRef::new(fi, TrackIdx::new(ti));
                            TrackUnderAssessment {
                                label: recording_names
                                    .track_label(files, track_ref)
                                    .unwrap_or_else(|| file.metadata.filename.clone()),
                                recorded: track.metadata.time_range,
                                series: TrackSeries::of(
                                    track_ref,
                                    jamming,
                                    geomagnetic,
                                    tec,
                                    tec_deviations,
                                ),
                            }
                        })
                        .collect();
                    Some(RecordingUnderAssessment {
                        id: entry.id(),
                        label: recording_names
                            .get(fi)
                            .unwrap_or(file.metadata.filename.as_str())
                            .to_owned(),
                        span,
                        tracks,
                        archived_flare_days: self.solar_flares.archived_days_for(span),
                        positions: ArcIdentity::of(positions),
                    })
                })
                .collect();
            self.space_weather_warning.reassess(&recordings, |span| {
                self.solar_flares.flares_peaking_in(span, positions)
            })
        };
        for toast in toasts {
            self.toasts.warning(toast);
        }
    }

    fn show_central_area(&mut self, ui: &mut egui::Ui, recording_names: &RecordingNames) {
        let settings_write_access = self.attachment_settings_write_access();
        // Assembled after the panel so a visibility toggle takes effect in
        // the same frame's map render.
        let snapped_tracks = self.snapped_tracks_view();
        let snap_error = self.snap_error_view();
        let query_series = QuerySeries::capture(self);
        let tec_deviations = {
            let shared = self.shared.borrow();
            self.tec_maps.quiet_time_deviations(&shared.loaded_files)
        };
        let tec_deviations = self.tec_deviation_evidence(&tec_deviations);
        // Resolved over the span the plot reported when it last drew, so a
        // pan or zoom reaches the lines on the frame after it.
        let context_span = Self::context_span_of(&self.shared.borrow().plot_state);
        let fix_positions = self.fix_position_timeline();
        let context_lines = self.context_lines(context_span, &fix_positions);
        let solar_flares = context_span
            .map(|span| self.solar_flares.markers(span, &fix_positions))
            .unwrap_or_default();
        self.assess_space_weather(
            query_series.jamming(),
            query_series.geomagnetic(),
            query_series.tec(),
            &tec_deviations,
            &fix_positions,
            recording_names,
        );

        CentralPanel::default().show(ui, |ui| {
            let panel_rect = ui.max_rect();
            let mut s = self.shared.borrow_mut();
            if let Some(inputs) = query_series.inputs(s.loaded_files.view(), &s.tree, &s.filter) {
                self.editor_query.refresh(inputs);
            }
            let query_matches = self
                .editor_query
                .session()
                .map_matches(s.loaded_files.view());
            s.discard_stale_session_map(&mut self.map, query_matches, &self.editor_query);

            s.poll_session_plot(ui.ctx(), &self.editor_query);
            let plot_hover_scope = match s.highlight.hover {
                Some(HighlightScope::File { .. })
                | Some(HighlightScope::Track(_))
                | Some(HighlightScope::TrackCategory { .. }) => s.highlight.hover,
                Some(HighlightScope::Point(_)) | None => None,
            };
            // Falls back to the sky-trails scrubber's instant (written by that
            // window last frame) so playback draws the same plot time line a
            // track-point hover does.
            let map_hover_time =
                extract_map_hover_time(&s.loaded_files, &s.highlight).or(s.highlight.scrub_time);
            let match_hover_time_range =
                extract_match_hover_time_range(&s.loaded_files, &s.highlight);

            // Render the tiles tree (map on top, optional plot on bottom).
            // Borrow `tiles_tree` and `map` explicitly so the borrow checker can see
            // they are disjoint from s (which comes from self.shared).
            let toggle_plot_request;
            {
                let map = &mut self.map;
                let tiles_tree = &mut self.tiles_tree;
                let jamming_empty = self.jamming.empty_reason();
                let (jamming_dataset, jamming_day) = self.jamming.overlay_state();
                // The heatmap follows the fix the pointer is on or the one
                // clicked, and falls back to the plot cursor's own time, which
                // the plot wrote when it last drew.
                self.tec_maps
                    .follow_instant(map_hover_time.or(s.plot_state.hovered_time));
                let gt_map::TecLayer {
                    snapshot: tec_snapshot,
                    instant: tec_instant,
                    empty_reason: tec_empty,
                } = self.tec_maps.overlay_layer();
                let log_matches = self
                    .logs
                    .map_matches(s.loaded_files.view(), recording_names);
                let space_weather = gt_map::SpaceWeatherIndicator {
                    track_warnings: self.space_weather_warning.track_warnings(),
                    levels: &space_weather_warning::WARNING_LEVELS,
                    tec_deviation_caveat: &gt_ionex::text::DEVIATION_REFERENCE_CAVEAT,
                };
                let mut behavior = MainBehavior {
                    map,
                    queries: &self.editor_query,
                    checked_plot_visibility: s.tree.visibility_generation(),
                    state: &mut s,
                    toasts: &mut self.toasts,
                    recording_names,
                    plot_hover_scope,
                    map_hover_time,
                    match_hover_time_range,
                    toggle_plot_request: false,
                    query_matches,
                    snapped_tracks: &snapped_tracks,
                    log_matches,
                    snap_error: &snap_error,
                    jamming_series: query_series.jamming(),
                    geomagnetic_series: query_series.geomagnetic(),
                    tec_series: query_series.tec(),
                    context_lines: &context_lines,
                    solar_flares: &solar_flares,
                    space_weather,
                    jamming_dataset,
                    jamming_day,
                    jamming_empty,
                    tec_snapshot,
                    tec_instant,
                    tec_empty,
                };
                tiles_tree.ui(&mut behavior, ui);
                toggle_plot_request = behavior.toggle_plot_request;
            }
            if let Some(notice) = self.map.take_fit_notice() {
                self.toasts.warning(notice);
            }
            if toggle_plot_request {
                self.tiles_tree.tiles.toggle_visibility(self.plot_tile_id);
                s.clear_presented_session_plot();
            }
            // The plot reports the span it drew only after it has drawn, so a
            // view that moved out of the resolved span needs one more frame.
            if Self::context_span_of(&s.plot_state) != context_span {
                ui.ctx().request_repaint();
            }

            // Forward plot hover to map highlight after the tree renders so
            // `show_track_plot` has written the current cursor state.
            let plot_visible = self.plot_is_visible();
            if plot_visible {
                if let Some(cursor_time) = s.plot_state.hovered_time {
                    let SharedAppState {
                        loaded_files,
                        tree,
                        filter,
                        display_mask,
                        plot_state,
                        highlight,
                        ..
                    } = &mut *s;
                    let scope = MapEligibility::new(
                        loaded_files.files(),
                        tree.visibility(),
                        filter,
                        query_matches,
                        tree.generated_marker_visibility(),
                        tree.event_marker_visibility(),
                    )
                    .with_display_mask(*display_mask);
                    match (
                        plot_state.hovered_metric_fix,
                        plot_state.hovered_track,
                        plot_state.hovered_context_overlay,
                    ) {
                        (Some(fix), _, _) => {
                            let closest = scope.draws(MapElementRef::Fix(fix)).then_some(fix);
                            highlight.plot_hover_time = closest.map(|_| cursor_time);
                            highlight.plot_hover_point = closest;
                            highlight.plot_hover_points.clear();
                            highlight.plot_hover_snapped =
                                closest.is_some() && plot_state.plot_cursor_snapped;
                        }
                        (None, Some(_), _) | (None, None, true) => {
                            highlight.clear_plot_hover();
                        }
                        (None, None, false) => {
                            gt_plot::find_tpvs_in_window_matching(
                                loaded_files,
                                cursor_time,
                                PLOT_HOVER_NEARBY_RADIUS,
                                |track_ref| {
                                    let prepared = scope.prepare_track(track_ref);
                                    if !prepared.is_in_scope() {
                                        return None;
                                    }
                                    Some(move |point| {
                                        prepared.draws(MapElementRef::Fix(FixRef::new(
                                            track_ref, point,
                                        )))
                                    })
                                },
                                &mut highlight.plot_hover_points,
                            );
                            highlight.plot_hover_point = None;
                            highlight.plot_hover_snapped = false;
                            highlight.plot_hover_time =
                                (!highlight.plot_hover_points.is_empty()).then_some(cursor_time);
                        }
                    }
                } else {
                    s.highlight.clear_plot_hover();
                }
            } else {
                s.plot_state.clear_hover();
                s.highlight.clear_plot_hover();

                let btn_size = egui::vec2(28.0, 22.0);
                let btn_rect = egui::Rect::from_min_size(
                    egui::pos2(panel_rect.min.x + 8.0, panel_rect.max.y - btn_size.y - 8.0),
                    btn_size,
                );
                if ui
                    .put(btn_rect, Button::new(ICON_CHART_LINE_UP).small())
                    .on_hover_text("Show plot")
                    .clicked()
                {
                    self.tiles_tree.tiles.toggle_visibility(self.plot_tile_id);
                }
            }

            // After the plot-hover forwarding: match-table row hover writes
            // the same cross-highlight fields and must win for the frame.
            let SharedAppState {
                loaded_files,
                tree,
                highlight,
                filter,
                map_center_request,
                log_jump_request,
                popup_pos_request,
                reveal_query_matches_request,
                plot_state,
                log_hover,
                clicked_log_glyph,
                display_mask,
                ..
            } = &mut *s;
            // The map and plot consumed last frame's hovered match above.
            // Clearing here keeps it set only while a header is hovered.
            highlight.hover_match = None;
            // Likewise the scrub line: cleared here (after the plot read last
            // frame's value) so it stays set only while the sky-trails window
            // below is driving a scrub, and vanishes as soon as it closes.
            highlight.scrub_time = None;
            if let Some(inputs) = query_series.inputs(loaded_files.view(), tree, filter) {
                let action = self.query_window.show(
                    ui.ctx(),
                    self.editor_query.session_mut(),
                    loaded_files.view(),
                    MapEligibility::new(
                        loaded_files.files(),
                        tree.visibility(),
                        filter,
                        None,
                        tree.generated_marker_visibility(),
                        tree.event_marker_visibility(),
                    )
                    .with_display_mask(*display_mask),
                    &mut ResultsOutputs {
                        highlight,
                        requests: &mut PointClickRequests {
                            map_center: map_center_request,
                            popup_pos: popup_pos_request,
                        },
                        reveal: reveal_query_matches_request,
                    },
                );
                match action {
                    Some(QueryAction::Run) => {
                        if self
                            .editor_query
                            .start_editor(ui.ctx(), inputs.run_inputs())
                        {
                            self.query_window
                                .record_run(self.editor_query.session().text());
                        }
                    }
                    Some(QueryAction::Cancel) => self.editor_query.cancel(),
                    None => {}
                }
            } else {
                ui.ctx().request_repaint();
            }
            self.sky_trails_window.show(
                ui.ctx(),
                loaded_files.files(),
                plot_state.analysis.elevation_mask_deg,
                highlight,
            );
            self.log_viewer.show(
                ui.ctx(),
                &mut self.logs,
                LogViewerContext {
                    recordings: loaded_files.view(),
                    recording_names,
                    attachments: &self.log_attachments,
                    log_jump_request,
                    log_hover,
                    clicked_glyph: clicked_log_glyph,
                    requests: &mut self.log_viewer_requests,
                    write_access: settings_write_access,
                    history_available: self.history.available(),
                    dialog_open: self.association_dialog.is_some(),
                },
            );
        });
    }

    fn show_snap_prompts(&mut self, ui: &egui::Ui) {
        // Auto mode armed without acknowledged uploads (the checkbox was
        // enabled, or the server host changed): consent is asked on the
        // first load with a snappable track, before anything is sent.
        if self.snap_settings.auto_snap == Some(true)
            && !self.snap_settings.consent_granted()
            && !self.snap_consent_prompt
            && self.any_snappable_track()
        {
            self.snap_consent_prompt = true;
        }

        if let Some(prompt) = self.snap_replace_prompt {
            let costing_name = Self::costing_from_choice(prompt.choice).display_name();
            match modals::show_snap_replace_dialog(ui, costing_name) {
                Some(SnapReplaceChoice::SnapAgain) => {
                    self.snap_replace_prompt = None;
                    self.snap_tracks_as(vec![prompt.track_ref], prompt.choice);
                }
                Some(SnapReplaceChoice::Cancel) => self.snap_replace_prompt = None,
                None => {}
            }
        }

        if let Some(prompt) = self.snap_scope_prompt {
            let costing_name = Self::costing_from_choice(prompt.choice).display_name();
            let counts = self.snap_scope_counts(prompt);
            match modals::show_snap_scope_dialog(ui, costing_name, counts) {
                Some(SnapScopeChoice::Snap(scope)) => {
                    self.snap_scope_prompt = None;
                    let track_refs = self.scoped_track_refs(prompt.fi, scope);
                    self.snap_tracks_as(track_refs, prompt.choice);
                }
                Some(SnapScopeChoice::Cancel) => self.snap_scope_prompt = None,
                None => {}
            }
        }

        if self.snap_consent_prompt {
            let ask_auto = self.snap_settings.auto_snap.is_none();
            match modals::show_snap_consent_dialog(ui, &self.snap_settings.server_url, ask_auto) {
                Some(SnapConsentChoice::Accepted { auto_snap }) => {
                    self.snap_settings.acknowledge_consent();
                    if let Some(auto) = auto_snap {
                        self.snap_settings.auto_snap = Some(auto);
                    }
                    self.snap_consent_prompt = false;
                    // Run the request parked while consent was pending.
                    let parked = std::mem::take(&mut self.pending_snap);
                    self.run_snap_request(parked);
                    self.snap_auto_sweep = true;
                }
                Some(SnapConsentChoice::Declined) => {
                    // The acknowledgment stays unset (the next manual
                    // trigger re-prompts), but the auto choice persists as
                    // off: declined consent never leaves auto uploads armed.
                    self.snap_settings.auto_snap = Some(false);
                    self.snap_consent_prompt = false;
                    self.pending_snap = PendingSnapRequest::default();
                }
                None => {}
            }
        } else if self.snap_settings.auto_snap.is_none()
            && self.snap_settings.consent_granted()
            && self.any_snappable_track()
        {
            // Uploads were acknowledged before auto mode existed: prompt for
            // the mode choice once, before anything would auto-upload.
            if let Some(choice) = modals::show_snap_auto_prompt(ui, &self.snap_settings.server_url)
            {
                self.snap_settings.auto_snap = Some(choice == SnapAutoChoice::Automatic);
                self.snap_auto_sweep = true;
            }
        }
    }

    fn show_loading_progress_overlay(&mut self, ui: &egui::Ui) {
        // Loading progress overlay in the bottom-right corner. Shows in-flight
        // jobs with a live elapsed timer, plus recently completed jobs that fade
        // out over ~3 seconds so the user can see how long it took.
        let now = ui.ctx().input(|i| i.time);
        let any_finishing = !self.loader.finishing_jobs.is_empty();
        let opening_databases =
            self.storage_open.databases_pending() == Some(DatabasesPending::Opening);
        self.loader.expire_finished(now);

        if !self.loader.loading_jobs.is_empty() || any_finishing || opening_databases {
            // Keep repainting while jobs are active or fading.
            ui.ctx().request_repaint();

            let listed_loading = self
                .loader
                .loading_jobs
                .len()
                .min(LOADING_OVERLAY_MOST_LISTED_JOBS);
            let listed_finishing = self
                .loader
                .finishing_jobs
                .len()
                .min(LOADING_OVERLAY_MOST_LISTED_JOBS - listed_loading);
            let unlisted = (self.loader.loading_jobs.len() - listed_loading)
                + (self.loader.finishing_jobs.len() - listed_finishing);

            #[expect(
                clippy::disallowed_methods,
                reason = "The overlay needs none of AnchoredDialog's layout tracking: it sits \
                          in the corner and has no controls. A press over it reaches the map \
                          control underneath: `interactable(false)` excludes the window from \
                          egui's hit-test."
            )]
            Window::new(LOADING_OVERLAY_WINDOW_ID)
                .title_bar(false)
                .resizable(false)
                .interactable(false)
                .anchor(egui::Align2::RIGHT_BOTTOM, [-8.0, -8.0])
                .show(ui.ctx(), |ui| {
                    ui.set_min_width(LOADING_OVERLAY_MIN_WIDTH);
                    // Cap the width so a long recording name truncates.
                    ui.set_max_width(LOADING_OVERLAY_MAX_WIDTH);

                    if opening_databases {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new(OPENING_DATABASES).strong());
                        });
                        ui.add_space(2.0);
                    }

                    for job in self.loader.loading_jobs.iter().take(listed_loading) {
                        let elapsed = (now - job.started_at) as f32;
                        Sides::new().shrink_left().truncate().show(
                            ui,
                            |ui| {
                                ui.spinner();
                                ui.add(
                                    Label::new(RichText::new(&job.filename).strong()).truncate(),
                                );
                            },
                            |ui| {
                                ui.label(RichText::new(format!("{elapsed:.1}s")).small().weak());
                            },
                        );
                        ui.add(
                            ProgressBar::new(job.progress)
                                .animate(true)
                                .desired_width(240.0)
                                .text(job.stage),
                        );
                        ui.add_space(2.0);
                    }

                    for job in self.loader.finishing_jobs.iter().take(listed_finishing) {
                        let since = (now - job.completed_at) as f32;
                        #[expect(
                            clippy::cast_sign_loss,
                            reason = "fade_frac is clamped to [0, 1] before multiplying by 255"
                        )]
                        let alpha = if since < FINISHED_JOB_FADE_START_SECS {
                            255_u8
                        } else {
                            let fade_secs = FINISHED_JOB_EXPIRE_SECS - FINISHED_JOB_FADE_START_SECS;
                            let fade =
                                1.0 - ((since - FINISHED_JOB_FADE_START_SECS) / fade_secs).min(1.0);
                            (fade * 255.0) as u8
                        };
                        let color = egui::Color32::from_rgba_unmultiplied(140, 210, 140, alpha);
                        let weak_color =
                            egui::Color32::from_rgba_unmultiplied(120, 170, 120, alpha);
                        Sides::new().shrink_left().truncate().show(
                            ui,
                            |ui| {
                                ui.label(RichText::new(ICON_CHECK).color(color).small());
                                ui.add(
                                    Label::new(RichText::new(&job.filename).color(color).strong())
                                        .truncate(),
                                );
                            },
                            |ui| {
                                ui.label(
                                    RichText::new(format!("{:.1}s", job.elapsed_secs))
                                        .color(weak_color)
                                        .small(),
                                );
                            },
                        );
                        ui.add_space(2.0);
                    }

                    if unlisted > 0 {
                        ui.label(RichText::new(format!("{unlisted} more")).weak().small());
                    }
                });
        }
    }

    fn show_debug_build_and_read_only_markers(&self, ui: &mut egui::Ui) {
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            egui::warn_if_debug_build(ui);
            self.show_read_only_marker(ui);
        });
    }

    fn apply_pending_unload_and_removal(&mut self, ui: &egui::Ui) -> bool {
        // Unload (context menu): remove items from the view only.
        // The recordings stay in history, so no confirmation is needed.
        let pending = self.shared.borrow_mut().tree.pending_unload.take();
        let unloaded = pending.is_some();
        if let Some(items) = pending {
            self.unload_items_from_view(&items);
        }

        let shelve_outcome = {
            let logs = &self.logs;
            let mut refmut = self.shared.borrow_mut();
            let s = &mut *refmut;
            // The cache resolves again here. The unload above moved the
            // files' generation.
            let outcome = s.tree.shelve_confirm.is_some().then(|| {
                let recording_names = s
                    .recording_names
                    .names(&s.loaded_files, &s.recording_name_template);
                modals::show_shelve_confirmation(
                    ui,
                    &mut s.tree,
                    &s.loaded_files,
                    recording_names,
                    logs,
                )
            });
            outcome.flatten()
        };
        if let Some(outcome) = shelve_outcome {
            self.apply_shelve_outcome(outcome);
        }
        unloaded
    }

    pub(super) fn unload_items_from_view(&mut self, items: &[NodeKey]) {
        let removed_recordings = {
            let mut shared = self.shared.borrow_mut();
            let shared = &mut *shared;
            let removed = modals::removed_recording_keys(items, shared.loaded_files.view());
            modals::remove_items_from_view(items, &mut shared.loaded_files, &mut shared.tree);
            shared.plot_state.rebuild_all(&shared.loaded_files);
            removed
        };
        self.unload_logs_and_forget_attachments_of(&removed_recordings);
        self.on_track_indices_changed();
        log::info!("Unloaded {} item(s) from view", items.len());
    }
}

/// Covers the window with the hint stating every way a log gets in, shown
/// while a file is dragged over the app.
fn show_drop_hint_overlay(ctx: &egui::Context) {
    if ctx.input(|input| input.raw.hovered_files.is_empty()) {
        return;
    }
    let window = ctx.content_rect();
    egui::Area::new(egui::Id::unique("drop_hint_overlay"))
        .order(egui::Order::Foreground)
        .fixed_pos(window.min)
        .show(ctx, |ui| {
            ui.set_min_size(window.size());
            ui.painter().rect_filled(
                window,
                0.0,
                ui.visuals()
                    .window_fill
                    .gamma_multiply(DROP_OVERLAY_SCRIM_OPACITY),
            );
            ui.centered_and_justified(|ui| {
                ui.heading(log_viewer::LOG_LOAD_HINT);
            });
        });
}

/// Extract the GPS timestamp of the map-hovered TPV point (if any) so the plot
/// can draw a vertical cursor at that timestamp.
fn extract_map_hover_time(files: &[LoadedFile], highlight: &MapHighlight) -> Option<Timestamp> {
    let HighlightScope::Point(point_ref) = highlight.hover? else {
        return None;
    };
    let fix_ref = match point_ref {
        MapElementRef::Fix(fix_ref) => fix_ref,
        MapElementRef::SatelliteReport(_)
        | MapElementRef::CustomMarker(_)
        | MapElementRef::GeneratedMarker(_)
        | MapElementRef::EventMarker(_) => return None,
    };
    fix_ref
        .track
        .resolve(files)
        .and_then(|track| fix_ref.point.get(&track.points))
        .map(|point| point.tpv.time().utc())
}

/// The time span of the match hovered in the query results table (first to
/// last matched point), for the plot's shaded band.
fn extract_match_hover_time_range(
    files: &[LoadedFile],
    highlight: &MapHighlight,
) -> Option<(Timestamp, Timestamp)> {
    let hm = highlight.hover_match?;
    let track = hm
        .track
        .fi
        .get(files)
        .and_then(|f| hm.track.index.get(&f.tracks))?;
    let time = |pi: usize| track.points.get(pi).map(|p| p.tpv.time().utc());
    Some((time(hm.start)?, time(hm.end.checked_sub(1)?)?))
}

const PLOT_HOVER_NEARBY_RADIUS: SignedDuration = SignedDuration::from_secs(1);

const HISTORY_BUTTON_LABEL: &str = "History";
const HISTORY_BUTTON_HOVER: &str = "Browse and reopen stored recordings in History";

const DROP_OVERLAY_SCRIM_OPACITY: f32 = 0.85;

/// Width of the loading-progress overlay: enough for a progress bar and its
/// stage, and no more than a recording name needs before it truncates.
const LOADING_OVERLAY_MIN_WIDTH: f32 = 260.0;
const LOADING_OVERLAY_MAX_WIDTH: f32 = 340.0;

/// Id of the [`Window`] the loading progress overlay is drawn in.
pub(super) const LOADING_OVERLAY_WINDOW_ID: &str = "##loading_progress";

/// Jobs the loading progress overlay lists before it counts the rest in one
/// line. Four running loads with their progress bars make the overlay 200
/// points tall.
pub(super) const LOADING_OVERLAY_MOST_LISTED_JOBS: usize = 4;

pub(super) const TRACK_DATA_WINDOW_ID: &str = "detached_panel";

pub(super) const TRACK_DATA_WINDOW_SIZING: ToolWindowSizing = ToolWindowSizing {
    preferred_fraction: egui::vec2(0.35, 0.7),
    minimum_size: egui::vec2(240.0, 160.0),
    maximum_fraction: egui::vec2(0.9, 0.9),
};
