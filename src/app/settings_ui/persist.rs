//! Loading the persisted settings into the app and writing them back out.

use gt_pending_writes::{WriteKind, WriteRejection};
use gt_track_builder::{
    FixPlacementRule, GeneratedMarkerConfig, SegmentationConfig, TrackLayoutConfig, TrackSplitRule,
};
use gt_types::{AssociationConfig, AssociationWindow};
use jiff::SignedDuration;
use strum::IntoEnumIterator;

use crate::app::{App, loader};
use crate::settings::{AnalysisSettings, McpSettings};

impl App {
    /// Apply loaded settings on startup.
    pub(in crate::app) fn apply_startup_settings(&mut self, s: &crate::settings::Settings) {
        if !s.map.mapbox_token.is_empty() {
            self.map.set_mapbox_token(s.map.mapbox_token.clone());
        }
        self.map
            .set_layer(super::map_layer_from_setting(s.map.layer));
        self.map.set_controls(s.map.controls);
        // One value behind both the plot's off-scale indicators and the
        // excursion markers, clamped here so a hand-edited config cannot put
        // the threshold outside what the settings control can reach back.
        let excursion_threshold = s.analysis.clock_excursion_threshold_s.clamp(
            *gt_plot::CLOCK_EXCURSION_THRESHOLD_RANGE_S.start(),
            *gt_plot::CLOCK_EXCURSION_THRESHOLD_RANGE_S.end(),
        );
        self.processing_config = SegmentationConfig {
            track_layout: TrackLayoutConfig {
                track_split_gap: SignedDuration::from_secs(
                    s.processing.track_split_gap_seconds as i64,
                ),
                track_split_rule: TrackSplitRule::default(),
            },
            fix_placement_rule: FixPlacementRule::default(),
            generated_markers: GeneratedMarkerConfig {
                detect_gnss_fix_lost: s.processing.detect_gnss_fix_lost,
                detect_gnss_fix_regained: s.processing.detect_gnss_fix_regained,
                detect_clock_discontinuities: s.processing.detect_clock_discontinuities,
                clock_discontinuity_sigmas: s.processing.clock_discontinuity_sigmas,
                detect_clock_offset_excursions: s.processing.detect_clock_offset_excursions,
                detect_slips: s.processing.detect_slips,
                // Slip and excursion markers share the plot's detection
                // parameters so the markers and the plot always agree.
                clock_excursion_threshold_s: excursion_threshold,
                slip_elevation_mask_deg: s.analysis.elevation_mask_deg,
                slip_snr_drop_db: s.analysis.snr_drop_db,
            },
        };
        self.debug_time_repair_threshold_seconds = s
            .processing
            .debug_time_repair_backward_jump_threshold_seconds
            .clamp(
                loader::DEBUG_TIME_REPAIR_MIN_THRESHOLD_SECONDS,
                loader::DEBUG_TIME_REPAIR_MAX_THRESHOLD_SECONDS,
            );
        self.assoc_config =
            match AssociationWindow::try_from_seconds(s.processing.log_association_window_s) {
                Ok(window) => AssociationConfig {
                    log_association_window: window,
                },
                Err(error) => {
                    log::warn!("Invalid log association window in settings: {error}");
                    AssociationConfig::default()
                }
            };
        self.initial_position_source_policy = s.processing.initial_position_source_policy;
        self.ctx
            .set_theme(super::theme_pref_from_setting(s.ui.theme));

        let analysis = gt_plot::AnalysisConfig {
            clock_excursion_threshold_s: excursion_threshold,
            ..s.analysis.plot_config()
        };
        self.loader.analysis_config = analysis;
        self.sky_trails_window
            .set_trail_opacity_percent(s.map.sky_trail_opacity_percent);
        self.map
            .set_tec_heatmap_opacity_percent(s.map.tec_heatmap_opacity_percent);
        {
            let mut shared = self.shared.borrow_mut();
            shared.plot_state.sync_to_map = s.map.sync_to_map;
            shared.display_mask = s.map.display_mask;
            shared.sky_glyph_variant = s.map.sky_glyph_variant;
            shared.point_window_folds = s.map.point_window_folds;
            shared.recording_name_template = s.ui.recording_name_template.clone();
            shared
                .tree
                .set_visible_section_fraction(s.ui.visible_section_fraction);
            shared.plot_state.show_grid = s.plot.show_grid;
            shared.plot_state.line_width = s.plot.line_width.clamp(
                *gt_plot::PLOT_LINE_WIDTH_RANGE.start(),
                *gt_plot::PLOT_LINE_WIDTH_RANGE.end(),
            );
            shared.plot_state.show_advanced_metrics = s.plot.show_advanced_metrics;
            shared.plot_state.show_channels = s.plot.show_channels;
            shared.plot_state.show_solar_flares = s.plot.show_solar_flares;
            shared.plot_state.always_show_solar_flare_spans = s.plot.always_show_solar_flare_spans;
            shared.plot_state.analysis = analysis;
            shared.plot_state.mark_masked_fix = s.analysis.mark_masked_fix;
            shared.plot_state.mark_backward_time_steps = s.analysis.mark_backward_time_steps;
            let vis = &mut shared.plot_state.metric_vis;
            for k in crate::settings::MetricKind::iter() {
                vis.set(
                    k,
                    s.plot
                        .metric
                        .get(&k)
                        .copied()
                        .unwrap_or_else(|| k.visible_by_default()),
                );
            }
            let channel_vis = &mut shared.plot_state.channel_vis;
            for (name, &visible) in &s.plot.channel {
                channel_vis.set(name, visible);
            }
            shared.plot_state.channel_component_colors = s
                .plot
                .channel_colors
                .iter()
                .map(|(name, entries)| (name.clone(), crate::app::dense_component_colors(entries)))
                .collect();
        }

        self.tiles_tree
            .tiles
            .set_visible(self.plot_tile_id, s.plot.panel_visible);
        self.set_split_ratio(s.plot.split_ratio);

        self.storage_settings = s.storage;
        self.environment_storage_settings = s.environment_storage.clamped_to_offered_range();
        self.update_check_on_startup = s.update.check_on_startup;
        self.skipped_version = s.update.skipped_version.clone();
        self.mcp_start_on_launch = s.mcp.start_on_launch;
        self.query_window.set_history(s.query.history.clone());
        self.snap_settings = s.snap.clone();
        self.interference_settings = s.interference.clone();
        self.jamming.set_base_url(&s.interference.base_url);
        self.geomagnetic_index_settings = s.geomagnetic_indices.clone();
        self.geomagnetic_indices
            .set_base_url(&s.geomagnetic_indices.base_url);
        self.tec_settings = s.tec.clone();
        self.tec_maps.set_mirrors(&s.tec.mirrors);
        self.tec_maps.set_earthdata_token(s.tec.earthdata_token());
        self.solar_flare_settings = s.solar_flares.clone();
        self.solar_flares.set_base_url(&s.solar_flares.base_url);
        self.solar_flares.set_api_key(s.solar_flares.api_key());
        self.snap.set_server_url(&s.snap.server_url);
        self.sync_db_path();
    }

    pub(in crate::app) fn sync_settings_autosave(&mut self) {
        let snapshot = self.collect_snapshot();
        self.config.sync(snapshot);
    }

    pub(in crate::app) fn drive_settings_autosave(&mut self, ctx: &egui::Context) {
        if self.config.take_flush() {
            self.flush_settings();
        }
        if let Some(delay) = self.config.time_until_flush() {
            ctx.request_repaint_after(delay);
        }
    }

    pub(in crate::app) fn collect_settings_for_flush(&self) -> crate::settings::Settings {
        let s = self.shared.borrow();
        let vis = &s.plot_state.metric_vis;
        let metric = crate::settings::MetricKind::iter()
            .map(|k| (k, vis.field(k)))
            .collect();
        let theme = self
            .ctx
            .options(|o| super::theme_pref_to_setting(o.theme_preference));
        crate::settings::Settings {
            version: 1,
            plot: crate::settings::PlotSettings {
                show_grid: s.plot_state.show_grid,
                line_width: s.plot_state.line_width,
                panel_visible: self.tiles_tree.tiles.is_visible(self.plot_tile_id),
                split_ratio: self.get_split_ratio(),
                metric,
                channel: s.plot_state.channel_vis.entries().into_iter().collect(),
                show_advanced_metrics: s.plot_state.show_advanced_metrics,
                show_channels: s.plot_state.show_channels,
                show_solar_flares: s.plot_state.show_solar_flares,
                always_show_solar_flare_spans: s.plot_state.always_show_solar_flare_spans,
                channel_colors: s
                    .plot_state
                    .channel_component_colors
                    .iter()
                    .map(|(name, colors)| {
                        (name.clone(), crate::app::sparse_component_colors(colors))
                    })
                    .collect(),
            },
            map: crate::settings::MapSettings {
                layer: super::map_layer_to_setting(self.map.layer()),
                mapbox_token: self.map.mapbox_token().to_owned(),
                controls: self.map.controls(),
                sync_to_map: s.plot_state.sync_to_map,
                display_mask: s.display_mask,
                sky_glyph_variant: s.sky_glyph_variant,
                point_window_folds: s.point_window_folds,
                sky_trail_opacity_percent: self.sky_trails_window.trail_opacity_percent(),
                tec_heatmap_opacity_percent: self.map.tec_heatmap_opacity_percent(),
            },
            ui: crate::settings::UiSettings {
                theme,
                recording_name_template: s.recording_name_template.clone(),
                visible_section_fraction: s.tree.visible_section_fraction(),
            },
            processing: crate::settings::ProcessingSettings {
                track_split_gap_seconds: u64::try_from(
                    self.processing_config
                        .track_layout
                        .track_split_gap
                        .as_secs(),
                )
                .unwrap_or(300),
                debug_time_repair_backward_jump_threshold_seconds: self
                    .debug_time_repair_threshold_seconds,
                log_association_window_s: SignedDuration::from(
                    self.assoc_config.log_association_window,
                )
                .as_secs()
                .unsigned_abs(),
                initial_position_source_policy: self.initial_position_source_policy,
                detect_gnss_fix_lost: self
                    .processing_config
                    .generated_markers
                    .detect_gnss_fix_lost,
                detect_gnss_fix_regained: self
                    .processing_config
                    .generated_markers
                    .detect_gnss_fix_regained,
                detect_clock_discontinuities: self
                    .processing_config
                    .generated_markers
                    .detect_clock_discontinuities,
                clock_discontinuity_sigmas: self
                    .processing_config
                    .generated_markers
                    .clock_discontinuity_sigmas,
                detect_clock_offset_excursions: self
                    .processing_config
                    .generated_markers
                    .detect_clock_offset_excursions,
                detect_slips: self.processing_config.generated_markers.detect_slips,
            },
            analysis: AnalysisSettings::from(&s.plot_state),
            storage: self.storage_settings,
            environment_storage: self.environment_storage_settings,
            update: crate::settings::UpdateSettings {
                check_on_startup: self.update_check_on_startup,
                skipped_version: self.skipped_version.clone(),
            },
            query: crate::settings::QuerySettings {
                history: self.query_window.history().to_vec(),
            },
            snap: self.snap_settings.clone(),
            interference: self.interference_settings.clone(),
            geomagnetic_indices: self.geomagnetic_index_settings.clone(),
            tec: self.tec_settings.clone(),
            solar_flares: self.solar_flare_settings.clone(),
            mcp: McpSettings {
                start_on_launch: self.mcp_start_on_launch,
            },
        }
    }

    /// Writes the settings file with the write registered for as long as it
    /// runs.
    ///
    /// The registry rejects the write in a read-only session and once
    /// `PendingWrites::begin_shutdown` has run, which leaves
    /// [`App::flush_settings_during_shutdown`] as the last settings write of
    /// the run. A session that took write access from an instance still
    /// holding the mark writes nothing here either, leaving `config.toml` to
    /// that instance until it exits.
    pub(in crate::app) fn flush_settings(&self) {
        if self.took_write_access_from_an_instance_that_still_holds_the_mark() {
            log::debug!(
                "Settings are not saved until this instance holds the data directory: the \
                 GeoTrace it took write access from writes the same settings file"
            );
            return;
        }
        match self
            .pending_writes
            .try_begin(SETTINGS_FLUSH_LABEL, WriteKind::Settings)
        {
            Ok(_settings_write) => self.write_settings_file(),
            Err(rejection) => log::debug!("Settings are not saved: {rejection}"),
        }
    }

    /// Writes the settings file as part of the shutdown, which
    /// [`App::flush_settings`] cannot do: `try_begin` rejects every write
    /// once the shutdown has begun.
    pub(in crate::app) fn flush_settings_during_shutdown(&self) {
        let Some(_settings_write) = self
            .pending_writes
            .try_begin_shutdown_write(SETTINGS_FLUSH_LABEL, WriteKind::Settings)
        else {
            log::debug!(
                "Settings are not saved: {}",
                WriteRejection::ReadOnlySession
            );
            return;
        };
        self.write_settings_file();
    }

    fn write_settings_file(&self) {
        let Some(path) = self.config_path.as_ref() else {
            log::warn!("Config directory unavailable - settings not saved");
            return;
        };
        let current = self.collect_settings_for_flush();
        let text = match toml::to_string_pretty(&current) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("Failed to serialize config: {e:#}");
                return;
            }
        };
        if let Some(dir) = path.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            log::warn!("Failed to create config dir {dir:?}: {e:#}");
            return;
        }
        let header = "# GeoTrace configuration - generated automatically.\n\
                      # WARNING: do not commit this file to a public repository if mapbox_token is set.\n\n";
        let full_text = format!("{header}{text}");
        let tmp = path.with_extension("toml.tmp");
        if let Err(e) = std::fs::write(&tmp, full_text.as_bytes()) {
            log::warn!("Failed to write config to {tmp:?}: {e:#}");
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            log::warn!("Failed to rename config file: {e:#}");
            if let Err(e) = std::fs::remove_file(&tmp) {
                log::warn!("Failed to remove {tmp:?}: {e:#}");
            }
        }
    }
}

/// The label the shutdown window and the force-quit confirmation list the
/// settings write under.
const SETTINGS_FLUSH_LABEL: &str = "Saving settings";

#[cfg(test)]
mod tests {
    use std::fs;

    use egui_kittest::Harness;
    use gt_map::{DoubleClickBehavior, DragPanButton, MapControls, ScrollBehavior};
    use gt_test_utils::{HarnessInteraction as _, TestHarness};
    use gt_types::MetricKind;
    use gt_ui_types::{DisplayCategory, DisplayMask};
    use rstest::rstest;
    use strum::IntoEnumIterator as _;

    use crate::app::settings_autosave::SettingsAutosaver;
    use crate::app::test_util::harness;
    use crate::settings::Settings;

    #[test]
    fn map_controls_survive_startup_and_flush_through_toml() {
        let mut harness = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_wait_for_pending_images(false)
            .build_eframe(harness::transient_app);
        for scroll in ScrollBehavior::iter() {
            for double_click in DoubleClickBehavior::iter() {
                for drag_pan in DragPanButton::iter() {
                    let controls = MapControls {
                        scroll,
                        double_click,
                        drag_pan,
                    };
                    let mut settings = Settings::default();
                    settings.map.controls = controls;
                    let stored = toml::to_string(&settings).expect("settings serialize");
                    let loaded: Settings = toml::from_str(&stored).expect("settings parse");
                    harness.state_mut().apply_startup_settings(&loaded);
                    assert_eq!(harness.state().map.controls(), controls);
                    let flushed = harness.state().collect_settings_for_flush();
                    assert_eq!(flushed.map.controls, controls);
                }
            }
        }
    }

    #[rstest]
    #[case::scroll(MapControls { scroll: ScrollBehavior::Pan, ..MapControls::default() })]
    #[case::double_click(MapControls {
        double_click: DoubleClickBehavior::FitVisible, ..MapControls::default()
    })]
    #[case::drag(MapControls { drag_pan: DragPanButton::Middle, ..MapControls::default() })]
    fn a_map_control_edit_triggers_debounced_settings_saving(#[case] controls: MapControls) {
        let (mut harness, config_path) = TestHarness::builder().eframe(harness::build_app);
        harness.inner.run_steps(3);
        {
            let app = harness.inner.state_mut();
            app.flush_settings();
            app.config = SettingsAutosaver::new(app.collect_snapshot());
            app.map.set_controls(controls);
        }
        let before = fs::read_to_string(&config_path).expect("initial settings");
        let initial: Settings = toml::from_str(&before).expect("initial settings parse");
        assert_eq!(initial.map.controls, MapControls::default());
        harness.inner.step();
        assert_eq!(
            fs::read_to_string(&config_path).expect("settings before debounce"),
            before
        );
        assert!(
            harness.inner.step_until(|_| {
                let text = fs::read_to_string(&config_path).expect("saved settings");
                let settings: Settings = toml::from_str(&text).expect("saved settings parse");
                settings.map.controls == controls
            }),
            "the controls-only edit was not saved"
        );
        let text = fs::read_to_string(&config_path).expect("saved settings");
        let reloaded: Settings = toml::from_str(&text).expect("saved settings parse");
        harness
            .inner
            .state_mut()
            .map
            .set_controls(MapControls::default());
        harness.inner.state_mut().apply_startup_settings(&reloaded);
        assert_eq!(harness.inner.state().map.controls(), controls);
    }

    /// An added TEC mirror reaches the settings file and points the scheduler at
    /// the whole list on the way back in.
    #[test]
    fn tec_mirrors_persist_across_settings_roundtrip() {
        let mut harness = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_wait_for_pending_images(false)
            .build_eframe(harness::transient_app);
        harness.step();
        let before = harness.state().collect_snapshot();

        harness
            .state_mut()
            .tec_settings
            .mirrors
            .add(gt_ionex::Mirror::new(
                gt_ionex::MirrorBaseUrl::new("https://mirror.example"),
                gt_ionex::MirrorLayout::Jpl,
            ));

        assert!(
            harness.state().collect_snapshot() != before,
            "the autosaver sees the edited list"
        );
        let flushed = harness.state().collect_settings_for_flush();
        let toml = toml::to_string(&flushed).expect("settings serialize");
        let reloaded: Settings = toml::from_str(&toml).expect("settings parse");
        assert_eq!(reloaded.tec.mirrors, flushed.tec.mirrors);

        harness.state_mut().apply_startup_settings(&reloaded);
        assert_eq!(
            harness
                .state()
                .tec_settings
                .mirrors
                .as_slice()
                .iter()
                .map(|mirror| mirror.base_url.to_string())
                .collect::<Vec<_>>(),
            [
                gt_ionex::DEFAULT_BASE_URL,
                gt_ionex::cddis::DEFAULT_BASE_URL,
                "https://mirror.example",
            ]
        );
    }

    #[test]
    fn dop_defaults_and_saved_selections_survive_settings_roundtrip() {
        let mut harness = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_wait_for_pending_images(false)
            .build_eframe(harness::transient_app);
        harness.step();
        let mut settings = Settings::default();
        settings.plot.metric.insert(MetricKind::Vdop, false);
        settings.plot.metric.insert(MetricKind::Pdop, true);
        harness.state_mut().apply_startup_settings(&settings);
        let flushed = harness.state().collect_settings_for_flush();
        let encoded = toml::to_string(&flushed).expect("settings serialize");
        let reloaded: Settings = toml::from_str(&encoded).expect("settings parse");
        harness.state_mut().apply_startup_settings(&reloaded);
        let shared = harness.state().shared.borrow();
        assert!(shared.plot_state.metric_vis.field(MetricKind::Hdop));
        assert!(!shared.plot_state.metric_vis.field(MetricKind::Vdop));
        assert!(shared.plot_state.metric_vis.field(MetricKind::Pdop));
    }

    /// Channel plot toggles survive the settings flush/load roundtrip: the
    /// revealed section and a hidden channel come back, and the TOML encoding
    /// itself round-trips the dynamic name map.
    #[test]
    fn plot_channel_toggles_persist_across_settings_roundtrip() {
        let mut harness = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_wait_for_pending_images(false)
            .build_eframe(harness::transient_app);
        harness.step();

        {
            let shared = harness.state_mut().shared.clone();
            let mut shared = shared.borrow_mut();
            shared.plot_state.show_channels = true;
            shared.plot_state.channel_vis.set("accel", false);
        }

        let flushed = harness.state().collect_settings_for_flush();
        assert!(flushed.plot.show_channels);
        assert_eq!(flushed.plot.channel.get("accel"), Some(&false));

        // Through the actual wire format, not just the struct.
        let toml = toml::to_string(&flushed).expect("settings serialize");
        let reloaded: Settings = toml::from_str(&toml).expect("settings parse");
        assert!(reloaded.plot.show_channels);
        assert_eq!(reloaded.plot.channel.get("accel"), Some(&false));

        harness.state_mut().apply_startup_settings(&reloaded);
        let shared = harness.state().shared.borrow();
        assert!(shared.plot_state.show_channels);
        assert!(!shared.plot_state.channel_vis.is_visible("accel"));
        assert!(shared.plot_state.channel_vis.is_visible("incline"));
    }

    /// A picked component color persists through the actual settings wire
    /// format, non-overridden slots included: the dense plot slots convert to
    /// sparse stored entries and back without drift.
    #[test]
    fn channel_component_colors_persist_across_settings_roundtrip() {
        let mut harness = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_wait_for_pending_images(false)
            .build_eframe(harness::transient_app);
        harness.step();

        let magenta = egui::Color32::from_rgb(255, 0, 200);
        {
            let shared = harness.state_mut().shared.clone();
            let mut shared = shared.borrow_mut();
            shared
                .plot_state
                .channel_component_colors
                .insert("accel".to_owned(), vec![None, Some(magenta), None]);
        }

        let flushed = harness.state().collect_settings_for_flush();
        let toml = toml::to_string(&flushed).expect("settings serialize");
        let reloaded: Settings = toml::from_str(&toml).expect("settings parse");
        harness.state_mut().apply_startup_settings(&reloaded);

        let shared = harness.state().shared.borrow();
        let colors = shared
            .plot_state
            .channel_component_colors
            .get("accel")
            .expect("override survives the roundtrip");
        assert_eq!(colors.first(), Some(&None), "unset slots stay unset");
        assert_eq!(colors.get(1), Some(&Some(magenta)));
    }

    #[test]
    fn visible_section_drag_persists_across_flush_and_fresh_context_restart() {
        let config_dir = tempfile::tempdir().expect("temp config dir");
        let config_path = config_dir.path().join("config.toml");
        std::fs::write(&config_path, "[ui]\nvisible_section_fraction = 0.5\n")
            .expect("write the settings file");
        let built_from = config_path.clone();
        let mut first = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_size(egui::vec2(900.0, 900.0))
            .with_wait_for_pending_images(false)
            .build_eframe(move |cc| harness::build_app(cc, &built_from, false));
        first.run_steps(4);
        assert_eq!(
            first
                .state()
                .collect_settings_for_flush()
                .ui
                .visible_section_fraction
                .to_bits(),
            0.5_f32.to_bits()
        );
        let section_id = egui::Id::unique(("visible_tracks_section", false));
        let before = first
            .ctx
            .read_response(section_id)
            .expect("visible section")
            .rect;
        let divider = first
            .ctx
            .read_response(section_id.with("divider"))
            .expect("divider")
            .rect
            .center();
        first.press_drag_release(divider, egui::vec2(0.0, 70.0), 4);
        first.run_steps(3);
        let chosen = first
            .state()
            .collect_settings_for_flush()
            .ui
            .visible_section_fraction;
        let dragged = first
            .ctx
            .read_response(section_id)
            .expect("visible section")
            .rect;
        assert!((dragged.height() - before.height() - 70.0).abs() < 1.0);
        assert!(chosen > 0.5);
        first.set_size(egui::vec2(900.0, 600.0));
        first.run_steps(4);
        assert_eq!(
            first
                .state()
                .collect_settings_for_flush()
                .ui
                .visible_section_fraction
                .to_bits(),
            chosen.to_bits()
        );
        let resized = first
            .ctx
            .read_response(section_id)
            .expect("visible section")
            .rect;
        assert!((dragged.height() - resized.height() - chosen * 300.0).abs() < 1.0);
        first.state().flush_settings();
        drop(first);

        let built_from = config_path.clone();
        let mut restarted = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_size(egui::vec2(900.0, 600.0))
            .with_wait_for_pending_images(false)
            .build_eframe(move |cc| harness::build_app(cc, &built_from, false));
        restarted.run_steps(4);
        assert_eq!(
            restarted
                .state()
                .collect_settings_for_flush()
                .ui
                .visible_section_fraction
                .to_bits(),
            chosen.to_bits()
        );
        let restored = restarted
            .ctx
            .read_response(section_id)
            .expect("restored section")
            .rect;
        assert!((restored.height() - resized.height()).abs() < 1.0);
        restarted.set_size(egui::vec2(900.0, 900.0));
        restarted.run_steps(4);
        let enlarged = restarted
            .ctx
            .read_response(section_id)
            .expect("enlarged section")
            .rect;
        assert!((enlarged.height() - dragged.height()).abs() < 1.0);
        assert_eq!(
            restarted
                .state()
                .collect_settings_for_flush()
                .ui
                .visible_section_fraction
                .to_bits(),
            chosen.to_bits()
        );
    }

    /// The display mask persists through the actual settings wire format:
    /// hidden categories survive the round trip, missing keys mean visible.
    #[test]
    fn display_mask_persists_across_settings_roundtrip() {
        let mut harness = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_wait_for_pending_images(false)
            .build_eframe(harness::transient_app);
        harness.step();

        {
            let shared = harness.state_mut().shared.clone();
            let mut shared = shared.borrow_mut();
            shared
                .display_mask
                .set_visible(DisplayCategory::GeneratedMarkers, false);
            shared
                .display_mask
                .set_visible(DisplayCategory::SatelliteLabels, false);
        }

        let flushed = harness.state().collect_settings_for_flush();
        let toml = toml::to_string(&flushed).expect("settings serialize");
        let reloaded: Settings = toml::from_str(&toml).expect("settings parse");

        harness.state_mut().apply_startup_settings(&reloaded);
        let shared = harness.state().shared.borrow();
        assert!(
            !shared
                .display_mask
                .is_visible(DisplayCategory::GeneratedMarkers)
        );
        assert!(
            !shared
                .display_mask
                .is_visible(DisplayCategory::SatelliteLabels)
        );
        assert!(shared.display_mask.is_visible(DisplayCategory::Tracks));

        // A config from before the display mask existed loads with every
        // category at its default: everything visible but the opt-in layer.
        let old_config: Settings =
            toml::from_str("[map]\nsync_to_map = false\n").expect("old config parses");
        assert_eq!(old_config.map.display_mask, DisplayMask::default());
        assert!(
            !old_config
                .map
                .display_mask
                .is_visible(DisplayCategory::JammingHexes)
        );
    }

    #[test]
    fn debug_time_repair_threshold_persists_across_settings_roundtrip() {
        let mut harness = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_wait_for_pending_images(false)
            .build_eframe(harness::transient_app);
        harness.step();

        let before = harness.state().collect_snapshot();
        harness.state_mut().debug_time_repair_threshold_seconds = 42;

        assert!(harness.state().collect_snapshot() != before);
        let flushed = harness.state().collect_settings_for_flush();
        assert_eq!(
            flushed
                .processing
                .debug_time_repair_backward_jump_threshold_seconds,
            42
        );
        let toml = toml::to_string(&flushed).expect("settings serialize");
        let reloaded: Settings = toml::from_str(&toml).expect("settings parse");
        harness.state_mut().apply_startup_settings(&reloaded);

        assert_eq!(harness.state().debug_time_repair_threshold_seconds, 42);
    }

    /// The interference layer is off until enabled, and stays on once it is.
    #[test]
    fn showing_the_interference_layer_persists_across_settings_roundtrip() {
        let mut harness = Harness::builder()
            .with_context_setup(gt_ui_theme::install_app_style)
            .with_wait_for_pending_images(false)
            .build_eframe(harness::transient_app);
        harness.step();

        assert!(
            !harness
                .state()
                .shared
                .borrow()
                .display_mask
                .is_visible(DisplayCategory::JammingHexes),
            "off on a fresh install"
        );

        {
            let shared = harness.state_mut().shared.clone();
            let mut shared = shared.borrow_mut();
            shared
                .display_mask
                .set_visible(DisplayCategory::JammingHexes, true);
        }

        let flushed = harness.state().collect_settings_for_flush();
        let toml = toml::to_string(&flushed).expect("settings serialize");
        let reloaded: Settings = toml::from_str(&toml).expect("settings parse");
        harness.state_mut().apply_startup_settings(&reloaded);

        assert!(
            harness
                .state()
                .shared
                .borrow()
                .display_mask
                .is_visible(DisplayCategory::JammingHexes),
            "the choice survives a restart"
        );
    }
}
