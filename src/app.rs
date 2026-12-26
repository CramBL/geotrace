use std::cell::RefCell;
use std::collections::VecDeque;
use std::env;
use std::path::PathBuf;
use std::rc::Rc;
#[cfg(test)]
use std::sync::Arc;

use association_batches::{AssociationBatches, LogArrival, RecordingOperationOrigin};
use egui_tiles::{Container, Linear, LinearDir, Tile, TileId, Tiles, Tree};
use gt_fetch::TransportSource;
use gt_filter::GlobalFilter;
use gt_instance_lock::{DataDirectoryLock, DataDirectoryOwnership};
use gt_loaded_files::{FileHistory, LoadedFileId, LoadedFiles};
use gt_log_view::{LoadedLog, LoadedLogs, LogPushOutcome, RecordingKey, SessionLogAttachments};
use gt_logfile::ParsedLog;
use gt_map::NavMap;
use gt_map::mapbox_tiles;
use gt_pending_writes::PendingWrites;
use gt_plot::PlotState;
#[cfg(test)]
use gt_session_bridge::test_util::TestEndpoint;
use gt_side_panel::{FilterPanelState, TreeState};
use gt_snap::wire::Costing;
use gt_store::DatabaseRef;
use gt_track_builder::SegmentationConfig;
use gt_types::{
    AssociationConfig, Latitude, LoadWarning, Longitude, TimeRange, TrackRef, Versioned,
};
use gt_ui_types::{DisplayMask, LoadedLogId, MapHighlight, SkyGlyphVariant};
use jiff::{SignedDuration, Timestamp};
use load_failures::LoadFailures;
use loader::{
    AttachedLogRequester, AttachedLogRestore, CompletedLoad, FinishedJob, LoadCompletion, LoadJobs,
    LoadedRecordingResult, LooseLogResult, ParsedBundledLog, SavedLogResult,
};
use log_viewer::LogViewerRequests;
use log_viewer::association_dialog::LogAssociationDialog;
use mcp_action_notice::McpActionNotice;
use panes::MainPane;
use query_run::BackgroundQuery;
use recording_name_template::TemplatePreviewRecording;
use rustc_hash::{FxHashMap, FxHashSet};
use session_bridge::{SessionBridge, SessionNavigation};
use session_history::{HistoryLoadAdoption, SessionHistory};
use session_map::{AppliedMapPresentation, QueuedMapPresentation};
use session_operations::SessionOperationReplies;
use session_panels::PendingPanelReveals;
use session_plot::{PlotPresentation, QueuedPlotPresentation};
use session_traffic_window::SessionTrafficWindow;
use settings_autosave::{AppSnapshot, SettingsAutosaver};
use settings_ui::search::SettingsSearch;
use settings_ui::{SettingReveal, SettingsPage};
use snap_state::{PendingSnapRequest, SnapErrorCache, SnapReplacePrompt, SnapScopePrompt};
use strum::IntoEnumIterator;

use crate::app::frame::PendingTrackDataDetach;
use crate::app::history_db::IdentityRenameTargets;
use crate::app::history_list::HistoryListCache;
use crate::app::history_row_opens::HistoryRowOpens;
use crate::settings::InitialPositionSourcePolicy;
use crate::termination_signal;

pub use storage::Storage;

mod anchored_dialog;
mod archive_recovery;
mod archives_unreachable;
mod association_batches;
mod auto_prune;
mod backfill;
mod backfill_ui;
mod background_thread;
mod context_line;
mod day_failures;
mod day_fetch_dispatch;
mod day_fetch_queue;
mod day_fetch_status;
mod day_fetch_transport;
mod day_index_read_retry;
mod environment_storage;
mod environment_storage_ui;
mod fix_positions;
mod flares;
mod frame;
mod history;
mod history_db;
mod history_list;
mod history_open;
mod history_row_opens;
mod instance_wait;
mod jamming;
mod keyboard_scope;
mod load_failures;
mod load_recovery;
mod loader;
mod log_association;
mod log_viewer;
mod mapbox_token;
mod mapbox_token_test;
mod mcp_action_notice;
mod modals;
mod pane_presentation;
mod panes;
mod query;
mod query_run;
mod read_only_session;
mod recording_from_disk;
mod recording_name_template;
mod recording_names_cache;
mod recording_ui_state;
mod reference_window;
mod session_bridge;
mod session_callout;
mod session_history;
mod session_map;
mod session_operations;
mod session_panels;
mod session_plot;
mod session_query;
mod session_recordings;
mod session_state;
mod session_track_visibility;
mod session_traffic_window;
mod session_view;
mod settings_autosave;
mod settings_ui;
pub(crate) mod shutdown;
mod snap;
mod snap_persist;
mod snap_state;
mod solar;
mod space_weather_warning;
mod storage;
mod storage_controls;
mod tec;
mod tec_mirrors_ui;
mod tec_quiet_time;
mod test_util;
mod track_day_values;
mod unarchived_day;
#[cfg(feature = "self-update")]
pub mod update;
mod workspace_delete;

struct SharedAppState {
    loaded_files: LoadedFiles,
    tree: TreeState,
    highlight: MapHighlight,
    filter: GlobalFilter,
    /// Global per-category visibility of the map ink.
    display_mask: DisplayMask,
    /// Which sky-glyph variant the map overlay draws.
    sky_glyph_variant: SkyGlyphVariant,
    /// Which parts of the clicked-point window are folded away. Mirrors the
    /// persisted map setting, like `sky_glyph_variant`.
    point_window_folds: gt_ui_types::PointWindowFolds,
    filter_state: FilterPanelState,
    plot_state: PlotState,
    /// The time range of the fixes the map drew in its last frame, which the
    /// plot follows while it is synced to the map.
    map_drawn_time_range: Option<TimeRange>,
    /// The log match under the cursor: the map writes the hexagon it is on,
    /// the log viewer the row it is on, and each reads what the other wrote.
    log_hover: gt_ui_types::LogMatchHover,
    /// The hexagon the map was clicked on, taken by the log viewer in the same
    /// frame to open on that log.
    clicked_log_glyph: Option<gt_ui_types::LogMatchGlyph>,
    /// The callouts the session tools produced, one list per pane.
    callouts: gt_ui_types::CalloutStore,
    map_center_request: Option<(f64, f64)>,
    log_jump_request: Option<(Latitude, Longitude)>,
    /// Requested screen position for the next sticky info popup, set by panel
    /// item clicks and consumed by `NavMap::draw` as the popup's default position.
    popup_pos_request: Option<egui::Pos2>,
    /// When `true`, `NavMap::draw` zooms the map to fit all currently visible data.
    zoom_to_visible_request: bool,
    /// The bounds the map frames for a session tool.
    frame_bounds_request: Option<gt_types::GeoBounds>,
    reveal_query_matches_request: Option<gt_ui_types::MatchRevealTarget>,
    pending_session_map: Option<QueuedMapPresentation>,
    pending_session_plot: Option<QueuedPlotPresentation>,
    /// The view request of a ping that moves the plot, without a reply to
    /// wait for.
    pending_plot_view: Option<gt_plot::PlotViewRequest>,
    presented_session_map: Option<AppliedMapPresentation>,
    presented_session_plot: Option<PlotPresentation>,
    /// Filename and warnings for the currently open data quality warnings dialog, if any.
    warnings_popup: Option<(String, Vec<LoadWarning>)>,
    /// The recording whose metadata-details dialog is open, if any.
    metadata_popup: Option<gt_side_panel::RecordingDetails>,
    /// Set by the side panel's "Reset filters", consumed by the app to also
    /// clear the query filter (the query window is not part of shared state).
    clear_query_request: bool,
    /// Set by the map context menu's "Show sky trails", consumed by the app to
    /// open the sky trails window (which is not part of shared state).
    sky_trails_request: Option<gt_ui_types::SkyTrailsRequest>,
    /// Set by a link in the map warning indicator's popup, consumed by the app
    /// to open the reference window (which is not part of shared state).
    reference_document_request: Option<gt_ui_types::reference::ReferenceDocument>,
    /// User template for the recording name shown in the side panel. See
    /// [`gt_fmt::render_name_template`].
    recording_name_template: String,
    /// The display names of the loaded recordings, resolved again only when
    /// the loaded files or the template change.
    recording_names: recording_names_cache::RecordingNamesCache,
}

impl SharedAppState {
    #[cfg(test)]
    fn sync_tree_from_loaded_files(&mut self) {
        self.tree.sync_from_loaded_files(self.loaded_files.view());
    }
}

enum ParsedLogOrigin<'a> {
    Loose(&'a LogArrival),
    RecoverLoose(&'a LogArrival),
    Saved(AttachedLogRestore),
}

/// A recording opened from history whose stored track settings differ from the
/// app's current ones: the split gap, the split rule, or the fix placement
/// rule. The user must choose to recalculate the tracks with the current
/// settings or to use the stored tracks with the settings they were built
/// with.
struct ResegmentPrompt {
    origin: RecordingOperationOrigin,
    recording: DatabaseRef,
    filename: String,
    bytes: std::sync::Arc<[u8]>,
    /// Settings the stored tracks were built with.
    stored: gt_store::StoredSegmentation,
    track_snapshot: gt_store::StoredTrackSnapshot,
    /// Whether marker-generation settings differ from the stored/default marker
    /// settings and will be rebuilt from the current app settings when opened.
    marker_settings_changed: bool,
    mode: loader::GtdLoadMode,
    /// Where the app puts the recording once the user's choice has loaded it.
    placement: loader::LoadedRecordingPlacement,
}

impl ResegmentPrompt {
    pub(super) fn apply_identity_rename(&mut self, targets: IdentityRenameTargets<'_>) {
        if self.origin.session_history().is_some() {
            return;
        }
        let moved = if let Some(updated) = targets.retarget_snapshot(&self.track_snapshot) {
            self.recording = updated.recording().clone();
            self.track_snapshot = updated;
            true
        } else {
            targets.retarget_ref_in_place(&mut self.recording)
        };
        if moved {
            self.filename = gt_loaded_files::display_identity(&self.recording.identity)
                .0
                .to_owned();
        }
    }
}

fn transport_source(offline: bool) -> TransportSource {
    if offline {
        TransportSource::Offline
    } else {
        TransportSource::Network
    }
}

#[derive(Debug, Clone)]
pub struct StartupOptions {
    pub fading_enabled: bool,
    /// Whether this run owns the data directory and writes to it, or was
    /// started read-only beside the instance that owns it.
    ///
    /// Whether the app runs without network access: no interference
    /// downloads, no snapping, no update check.
    ///
    /// `main` sets it from the `--offline` flag, and is the only place that
    /// reads the command line. Everything downstream is handed the value.
    pub offline: bool,
    /// Where the map takes its base tiles from. `main` derives it from the
    /// `--offline` flag. The UI tests set the labelled synthetic tiles, which
    /// need no tile server and make every snapshot show where the map was
    /// framed.
    pub tile_access: gt_map::TileAccess,
    /// Which databases the run opens.
    pub storage: storage::Storage,
    /// The running version, shown in the About dialog and used by the update
    /// check. Tests pin it to a fixed string so version-bearing snapshots
    /// survive a release bump.
    pub app_version: &'static str,
    /// The registry every background write registers itself in, created by
    /// `main` so the process can wait for the writes that outlive the window.
    pub pending_writes: PendingWrites,
    /// The mark on the data directory, shared with `main`. A run that finds
    /// another instance holding it leaves the database closed until it takes
    /// it.
    pub instance_lock: DataDirectoryLock,
    pub start_session_bridge: bool,
    #[cfg(test)]
    pub session_bridge_endpoint: Option<Arc<TestEndpoint>>,
}

/// The dense per-component color slots the plot reads, from the settings
/// file's sparse recolored-component entries. Entries past the widest index
/// size the vector. Anything absent stays the derived hue.
fn dense_component_colors(
    entries: &[crate::settings::ComponentColor],
) -> Vec<Option<egui::Color32>> {
    let len = entries.iter().map(|e| e.component + 1).max().unwrap_or(0);
    let mut colors: Vec<Option<egui::Color32>> = vec![None; len];
    for entry in entries {
        if let Some(slot) = colors.get_mut(entry.component) {
            let [r, g, b, a] = entry.rgba;
            *slot = Some(egui::Color32::from_rgba_premultiplied(r, g, b, a));
        }
    }
    colors
}

/// The inverse of [`dense_component_colors`]: only overridden slots are
/// stored (TOML cannot hold `None` array slots).
fn sparse_component_colors(
    colors: &[Option<egui::Color32>],
) -> Vec<crate::settings::ComponentColor> {
    colors
        .iter()
        .enumerate()
        .filter_map(|(component, c)| {
            c.map(|c| crate::settings::ComponentColor {
                component,
                rgba: c.to_array(),
            })
        })
        .collect()
}

pub struct App {
    map: NavMap,
    shared: Rc<RefCell<SharedAppState>>,
    load_failures: LoadFailures,
    /// The logs loaded in this session. Logs are not recordings: they appear in
    /// neither the file tree nor the plot.
    logs: LoadedLogs,
    /// The attachments the loaded recordings hold in the history database,
    /// loaded or not, which the log viewer lists beside the loaded logs.
    log_attachments: SessionLogAttachments,
    orphaned_event_markers: Option<Vec<(Timestamp, String)>>,
    /// The Mapbox token under edit, shared by the map's token dialog and the
    /// settings window's Interface page.
    mapbox_token_field: mapbox_token::MapboxTokenField,
    mapbox_token_test: mapbox_token_test::MapboxTokenTest,

    /// Egui context - cloned into background threads for `request_repaint`.
    ctx: egui::Context,
    association_batches: AssociationBatches,
    loader: LoadJobs,
    /// Schedules snap-to-road runs and holds per-track snap activity and the
    /// session result cache.
    snap: snap::SnapScheduler,
    /// Persisted snap-to-road configuration: server URL, default costing, and
    /// the upload-consent acknowledgment.
    snap_settings: crate::settings::SnapSettings,
    /// Whether the snap upload-consent dialog is currently shown. Raised by
    /// the side panel's manual snap trigger while consent is pending, lowered
    /// by the dialog.
    snap_consent_prompt: bool,
    /// Auto mode should sweep for unsnapped tracks: set when files load,
    /// indices shift, or auto mode turns on. Consumed once per frame.
    snap_auto_sweep: bool,
    /// Per-run derived snap error data, keyed by track content and
    /// invalidated by the run's `Arc` identity. Downstream caches (the
    /// plot's mipmaps, the query fingerprint) key off the `Arc`s, so they
    /// must stay stable across frames and change exactly when the run does.
    snap_error_cache: Versioned<SnapErrorCache>,
    /// Session-only per-track costing overrides ("Snap again as…"). The
    /// override beats the declared travel mode and the configured default.
    /// Content-keyed so it survives index shifts like the run stores. Not
    /// persisted: after a restart the stored run goes stale against the
    /// resolved default again.
    snap_costing_overrides: FxHashMap<snap::TrackContentKey, Costing>,
    /// The snap trigger that raised the consent dialog. Run when the
    /// dialog is accepted, dropped when it is declined.
    pending_snap: PendingSnapRequest,
    /// The costing choice waiting on the replace-cached-run dialog.
    snap_replace_prompt: Option<SnapReplacePrompt>,
    /// The recording-level costing choice waiting on the scope dialog.
    snap_scope_prompt: Option<SnapScopePrompt>,
    /// Tracks whose completed snapped track is toggled off the map. Session
    /// state, like the snap cache. Cleared with the other per-track snap
    /// state when indices shift.
    hidden_snapped: FxHashSet<TrackRef>,

    /// Tiles tree for the central area - map (top) and plot (bottom).
    tiles_tree: Tree<MainPane>,
    /// TileId of the map pane - used to read/write the split ratio.
    map_tile_id: TileId,
    /// TileId of the plot pane - toggled visible/invisible via the menu button.
    plot_tile_id: TileId,

    /// Detects settings changes and drives debounced write-through to disk.
    config: SettingsAutosaver,
    /// Path to config file - if None, settings are not loaded from or saved to disk.
    config_path: Option<PathBuf>,

    settings_open: bool,
    /// Category the settings window shows. Session state: the window opens on
    /// [`SettingsPage::Processing`] every run.
    settings_page: SettingsPage,
    setting_to_reveal: Option<SettingReveal>,
    settings_search: SettingsSearch,
    about_open: bool,
    /// The running crate version. Fixed to a placeholder in tests so
    /// version-bearing UI snapshots stay stable across release bumps.
    app_version: &'static str,
    /// Active segmentation config - applied to all new file loads and re-segmentation.
    processing_config: SegmentationConfig,
    /// Active association config - applied to all new log loads.
    assoc_config: AssociationConfig,

    /// Background worker that owns the history database. All reads and edits go
    /// through it so the UI thread never blocks on disk I/O.
    history: history_db::HistoryWorker,
    history_listing: HistoryListCache,
    history_opens: HistoryRowOpens,
    /// The hidden tracks the settings file lists. An earlier version of
    /// GeoTrace kept them there, before the history database held them.
    /// Stored with their recordings once a database is open, and empty from
    /// then on.
    hidden_tracks_in_the_settings_file: Vec<recording_ui_state::HiddenTracksInTheSettingsFile>,
    /// Whether the user was told that a newer version of GeoTrace wrote UI
    /// state this version does not read.
    warned_that_a_newer_version_stored_ui_state: bool,
    /// Queues and ingests interference days for loaded tracks.
    jamming: jamming::JammingScheduler,
    /// Where the receiver was over time, for the context lines whose value
    /// depends on position.
    fix_positions: fix_positions::FixPositions,
    /// Queues and ingests geomagnetic index days for loaded tracks.
    geomagnetic_indices: solar::GeomagneticIndexScheduler,
    /// Persisted geomagnetic index configuration: the host serving Kp and
    /// Hp30.
    geomagnetic_index_settings: crate::settings::GeomagneticIndexSettings,
    /// Queues and ingests TEC map days for loaded tracks.
    tec_maps: tec::TecMapScheduler,
    /// Persisted TEC configuration: the host serving the ionosphere maps.
    tec_settings: crate::settings::TecSettings,
    /// Queues and ingests solar flare days for loaded tracks.
    solar_flares: flares::SolarFlareScheduler,
    /// What the archived environment values say about the loaded recordings.
    space_weather_warning: space_weather_warning::SpaceWeatherWarning,
    /// Persisted solar flare configuration: the host serving the catalog and
    /// the user's key for it.
    solar_flare_settings: crate::settings::SolarFlareSettings,
    /// No network access this run. Set once from [`StartupOptions`].
    offline: bool,
    session_bridge: SessionBridge,
    mcp_start_on_launch: bool,
    mcp_config_copied_at: Option<f64>,
    #[cfg(test)]
    session_bridge_endpoint: Option<Arc<TestEndpoint>>,
    session_traffic_window: SessionTrafficWindow,
    session_history: SessionHistory,
    session_navigation: SessionNavigation,
    session_operation_replies: SessionOperationReplies,
    pending_session_panel_reveals: PendingPanelReveals,
    /// The registry every background write registers itself in, shared with
    /// `main` so the process waits for the writes that outlive the window.
    pending_writes: PendingWrites,
    /// How far the app has got in closing, from the close request to the
    /// window going away.
    shutdown: shutdown::ShutdownState,
    interference_backfill_ui: backfill_ui::BackfillUi<backfill_ui::InterferenceBackfill>,
    geomagnetic_index_backfill_ui: backfill_ui::BackfillUi<backfill_ui::GeomagneticIndexBackfill>,
    tec_map_backfill_ui: backfill_ui::BackfillUi<backfill_ui::TecMapBackfill>,
    solar_flare_backfill_ui: backfill_ui::BackfillUi<backfill_ui::SolarFlareBackfill>,
    interference_settings: crate::settings::InterferenceSettings,
    /// Set when the recordings database could not be opened. Drives the
    /// prompt for whichever failure it was.
    history_failure: Option<storage::HistoryFailure>,
    /// Which databases this run opens, and so what the wait for the data
    /// directory opens once it has it.
    storage: storage::Storage,
    /// This instance's mark on the data directory, shared with `main`. The
    /// wait retries it while another instance holds the directory, and the
    /// shutdown reports what it is still writing through the same lock.
    instance_lock: DataDirectoryLock,
    /// The startup open of every database, until the app adopts what it
    /// produced.
    storage_open: storage::StorageOpen,
    /// The archives this run opened none of, and what the controls needing
    /// them say instead.
    unavailable_archives: archive_recovery::UnavailableArchives,
    /// Set once the databases were opened without the mark: the mark is
    /// retried behind the window until this instance holds it too.
    background_mark_retry: Option<instance_wait::BackgroundMarkRetry>,
    /// Set only where the user took write access from the instance holding
    /// the data directory. A wait that ended because the lock file stopped
    /// opening leaves this [`None`], having found no other instance.
    instance_taken_over_from: Option<instance_wait::TakenOverInstance>,
    /// The instance that owns the data directory, as its status file named it
    /// when the user started this session read-only beside it. The read-only
    /// marker names it.
    data_directory_owner_process_id: Option<u32>,
    /// "Keep a backup of the original database" tickbox state for the corruption
    /// recreate dialog.
    keep_db_backup: bool,
    /// Set when a recording is opened from history whose stored segmentation
    /// settings differ from the current ones. Drives the recalculate/use-stored
    /// prompt.
    pending_resegment: Option<ResegmentPrompt>,
    queued_resegments: VecDeque<ResegmentPrompt>,
    /// Set when the files that arrived together include a recording the
    /// history database already holds. Drives the prompt offering the stored
    /// version or the file on disk.
    pending_recordings_already_in_history: Option<recording_from_disk::RecordingsAlreadyInHistory>,
    debug_time_repair_threshold_seconds: u32,

    storage_settings: crate::settings::StorageSettings,
    /// Recordings selected for auto-pruning, waiting for the user to confirm.
    pending_auto_prune: Option<Vec<gt_store::DatabaseRef>>,
    environment_storage_settings: crate::settings::EnvironmentStorageSettings,
    /// The environment data section of the settings window.
    environment_storage_ui: environment_storage_ui::EnvironmentStorageUi,
    /// The environment-data delete waiting for the user to confirm.
    pending_environment_prune: Option<environment_storage::PruneRequest>,
    /// The environment-data delete running off the UI thread.
    environment_prune: environment_storage::EnvironmentPruneRun,

    /// History window state.
    history_window: history::HistoryWindow,
    pending_track_data_detach: Option<PendingTrackDataDetach>,
    track_data_keyboard_scope: workspace_delete::TrackDataKeyboardScope,
    query_window: query::QueryWindow,
    editor_query: BackgroundQuery,
    /// The log viewer window, opened whenever a log finishes loading.
    log_viewer: log_viewer::LogViewerWindow,
    /// What the log viewer requested while it drew, applied once the shared
    /// state it drew from is no longer borrowed.
    log_viewer_requests: LogViewerRequests,
    /// The association dialog of the log it refers to, shown until the user
    /// decides.
    association_dialog: Option<LogAssociationDialog>,
    initial_position_source_policy: InitialPositionSourcePolicy,
    /// The reference material window, opened from the settings page of the
    /// data source it describes.
    reference_window: reference_window::ReferenceWindow,
    /// The whole-track sky trails window.
    sky_trails_window: gt_map::SkyTrailsWindow,

    /// Toast notification queue - rendered every frame over the top of all content.
    toasts: egui_notify::Toasts,

    /// Background startup check for a newer GeoTrace release, plus its prompt.
    /// Only present in dist builds (the `self-update` feature).
    #[cfg(feature = "self-update")]
    update_checker: update::UpdateChecker,
    /// When `true`, check for updates on startup (also gated on a release build
    /// and on not running offline). Mirrors `settings.update.check_on_startup`.
    update_check_on_startup: bool,
    /// A release version the user chose to skip. Suppresses the update prompt for
    /// exactly this version. Mirrors `settings.update.skipped_version`.
    skipped_version: Option<String>,
}

impl App {
    pub fn new_with_files(
        cc: &eframe::CreationContext<'_>,
        paths: &[PathBuf],
        options: StartupOptions,
    ) -> Self {
        let default_path = crate::settings::settings_path();
        Self::new_with_config(cc, paths, default_path, options)
    }

    pub fn new_with_config(
        cc: &eframe::CreationContext<'_>,
        paths: &[PathBuf],
        config_path: Option<PathBuf>,
        options: StartupOptions,
    ) -> Self {
        gt_ui_theme::install_app_style(&cc.egui_ctx);
        termination_signal::set_gui_context_to_wake(&cc.egui_ctx);

        // GPU-instanced icon rendering. Without a wgpu render state (or with
        // a corrupted embed, which NavMap reports) the map falls back to the
        // CPU mesh path. Dithering on, matching eframe's renderer default.
        if let Some(render_state) = &cc.wgpu_render_state
            && let Ok(library) = gt_map::icon_mesh::IconMeshLibrary::embedded()
        {
            gt_map::icon_mesh::gpu::install(&cc.egui_ctx, render_state, &library, true);
        }

        let mut loaded_settings = config_path
            .as_ref()
            .map(|p| crate::settings::load_settings_from(p))
            .unwrap_or_default();
        let hidden_tracks_in_the_settings_file = config_path.as_deref().map_or_else(
            Vec::new,
            recording_ui_state::hidden_tracks_in_the_settings_file_at,
        );

        // One-time migration: pick up `mapbox_token` and `map_layer` from the old
        // eframe storage when config.toml doesn't exist yet.
        let path_exists = config_path.as_ref().is_some_and(|p| p.exists());
        if !path_exists {
            if let Some(token) = cc.storage.and_then(|s| s.get_string("mapbox_token"))
                && loaded_settings.map.mapbox_token.is_empty()
            {
                loaded_settings.map.mapbox_token = token;
            }
            if cc
                .storage
                .and_then(|s| s.get_string("map_layer"))
                .as_deref()
                == Some("satellite")
            {
                loaded_settings.map.layer = crate::settings::MapLayerSetting::Satellite;
            }
        }

        // Environment variables override the config file for the token.
        if let Some(token) = mapbox_tiles::TOKEN_ENVS
            .iter()
            .find_map(|name| env::var(name).ok())
        {
            loaded_settings.map.mapbox_token = token;
        }

        let map = NavMap::new(cc.egui_ctx.clone(), options.tile_access);
        let loader = LoadJobs::new(cc.egui_ctx.clone(), options.pending_writes.clone());
        let snap = snap::SnapScheduler::new(
            cc.egui_ctx.clone(),
            transport_source(options.offline),
            options.offline,
        );

        // Build the central-area tiles tree: map on top, plot on bottom.
        // The split ratio and panel visibility are applied from settings below.
        let mut tiles: Tiles<MainPane> = Tiles::default();
        let map_tile_id = tiles.insert_pane(MainPane::Map);
        let plot_tile_id = tiles.insert_pane(MainPane::Plot);
        let root_tile_id = tiles.insert_new(Tile::Container(Container::Linear(
            Linear::new_binary(LinearDir::Vertical, [map_tile_id, plot_tile_id], 0.6),
        )));
        let tiles_tree = Tree::new(egui::Id::unique("main_tiles"), root_tile_id, tiles);

        // Nothing is opened while another instance holds the data directory:
        // recovery here would run against archives that instance is part-way
        // through rewriting. A lock file that cannot be opened or locked at
        // all opens the databases, since the failure reports nothing about
        // which process holds the lock. `instance_wait` applies the same rule
        // when a wait's lock file keeps failing to open.
        let storage_open = match options.instance_lock.ownership() {
            DataDirectoryOwnership::HeldByAnotherInstance => {
                storage::StorageOpen::waiting_for_the_data_directory(&options.instance_lock)
            }
            DataDirectoryOwnership::MarkedByThisInstance
            | DataDirectoryOwnership::LockFileUnavailable
            | DataDirectoryOwnership::NoDataDirectory => options.storage.open_in_background(
                &cc.egui_ctx,
                options.pending_writes.clone(),
                Vec::new(),
            ),
        };

        let jamming = jamming::JammingScheduler::new(
            cc.egui_ctx.clone(),
            None,
            gt_jam::DEFAULT_BASE_URL.to_owned(),
            transport_source(options.offline),
            options.pending_writes.clone(),
        );
        let geomagnetic_indices = solar::GeomagneticIndexScheduler::new(
            cc.egui_ctx.clone(),
            None,
            gt_solar::DEFAULT_BASE_URL.to_owned(),
            transport_source(options.offline),
            options.pending_writes.clone(),
        );
        let tec_settings = crate::settings::TecSettings::default();
        let tec_maps = tec::TecMapScheduler::new(
            cc.egui_ctx.clone(),
            None,
            tec_settings.mirrors.clone(),
            tec_settings.earthdata_token(),
            transport_source(options.offline),
            options.pending_writes.clone(),
        );
        let solar_flare_settings = crate::settings::SolarFlareSettings::default();
        let solar_flares = flares::SolarFlareScheduler::new(
            cc.egui_ctx.clone(),
            None,
            gt_flare::DEFAULT_BASE_URL.to_owned(),
            solar_flare_settings.api_key(),
            transport_source(options.offline),
            options.pending_writes.clone(),
        );
        let app_version = options.app_version;

        let mut app = Self {
            jamming,
            fix_positions: fix_positions::FixPositions::default(),
            geomagnetic_indices,
            geomagnetic_index_settings: crate::settings::GeomagneticIndexSettings::default(),
            tec_maps,
            tec_settings,
            solar_flares,
            solar_flare_settings,
            space_weather_warning: space_weather_warning::SpaceWeatherWarning::default(),
            offline: options.offline,
            session_bridge: SessionBridge::default(),
            mcp_start_on_launch: false,
            mcp_config_copied_at: None,
            #[cfg(test)]
            session_bridge_endpoint: options.session_bridge_endpoint,
            session_traffic_window: SessionTrafficWindow::default(),
            session_history: SessionHistory::default(),
            session_navigation: SessionNavigation::default(),
            session_operation_replies: SessionOperationReplies::default(),
            pending_session_panel_reveals: PendingPanelReveals::default(),
            pending_writes: options.pending_writes,
            shutdown: shutdown::ShutdownState::default(),
            interference_backfill_ui: backfill_ui::BackfillUi::default(),
            geomagnetic_index_backfill_ui: backfill_ui::BackfillUi::default(),
            tec_map_backfill_ui: backfill_ui::BackfillUi::default(),
            solar_flare_backfill_ui: backfill_ui::BackfillUi::default(),
            interference_settings: crate::settings::InterferenceSettings::default(),
            map,
            shared: Rc::new(RefCell::new(SharedAppState {
                loaded_files: LoadedFiles::new(),
                tree: TreeState::new(),
                highlight: {
                    let mut highlight = MapHighlight::default();
                    highlight.fading_enabled = options.fading_enabled;
                    highlight
                },
                filter: GlobalFilter::default(),
                display_mask: DisplayMask::default(),
                sky_glyph_variant: SkyGlyphVariant::default(),
                point_window_folds: gt_ui_types::PointWindowFolds::default(),
                filter_state: FilterPanelState::default(),
                plot_state: PlotState::default(),
                map_drawn_time_range: None,
                log_hover: gt_ui_types::LogMatchHover::default(),
                clicked_log_glyph: None,
                callouts: gt_ui_types::CalloutStore::default(),
                map_center_request: None,
                log_jump_request: None,
                popup_pos_request: None,
                zoom_to_visible_request: false,
                frame_bounds_request: None,
                reveal_query_matches_request: None,
                pending_session_map: None,
                pending_session_plot: None,
                pending_plot_view: None,
                presented_session_map: None,
                presented_session_plot: None,
                sky_trails_request: None,
                reference_document_request: None,
                warnings_popup: None,
                metadata_popup: None,
                clear_query_request: false,
                recording_name_template: crate::settings::DEFAULT_RECORDING_NAME_TEMPLATE
                    .to_owned(),
                recording_names: recording_names_cache::RecordingNamesCache::default(),
            })),
            load_failures: LoadFailures::default(),
            logs: LoadedLogs::default(),
            log_attachments: SessionLogAttachments::default(),
            orphaned_event_markers: None,
            mapbox_token_field: mapbox_token::MapboxTokenField::default(),
            mapbox_token_test: mapbox_token_test::MapboxTokenTest::default(),
            ctx: cc.egui_ctx.clone(),
            association_batches: AssociationBatches::default(),
            loader,
            snap,
            snap_settings: crate::settings::SnapSettings::default(),
            snap_consent_prompt: false,
            snap_auto_sweep: false,
            snap_error_cache: Versioned::new(SnapErrorCache::default()),
            snap_costing_overrides: FxHashMap::default(),
            pending_snap: PendingSnapRequest::default(),
            snap_replace_prompt: None,
            snap_scope_prompt: None,
            hidden_snapped: FxHashSet::default(),
            tiles_tree,
            map_tile_id,
            plot_tile_id,
            config: SettingsAutosaver::new(AppSnapshot::default()),
            config_path,
            settings_open: false,
            settings_page: SettingsPage::default(),
            setting_to_reveal: None,
            settings_search: SettingsSearch::default(),
            about_open: false,
            app_version,
            processing_config: SegmentationConfig::default(),
            assoc_config: AssociationConfig::default(),
            history: history_db::HistoryWorker::disabled(),
            history_listing: HistoryListCache::default(),
            history_opens: HistoryRowOpens::default(),
            hidden_tracks_in_the_settings_file,
            warned_that_a_newer_version_stored_ui_state: false,
            history_failure: None,
            storage: options.storage,
            instance_lock: options.instance_lock,
            storage_open,
            unavailable_archives: archive_recovery::UnavailableArchives::default(),
            background_mark_retry: None,
            instance_taken_over_from: None,
            data_directory_owner_process_id: None,
            keep_db_backup: true,
            pending_resegment: None,
            queued_resegments: VecDeque::new(),
            pending_recordings_already_in_history: None,
            debug_time_repair_threshold_seconds:
                loader::DEBUG_TIME_REPAIR_DEFAULT_THRESHOLD_SECONDS,
            storage_settings: crate::settings::StorageSettings::default(),
            pending_auto_prune: None,
            environment_storage_settings: crate::settings::EnvironmentStorageSettings::default(),
            environment_storage_ui: environment_storage_ui::EnvironmentStorageUi::default(),
            pending_environment_prune: None,
            environment_prune: environment_storage::EnvironmentPruneRun::default(),
            history_window: history::HistoryWindow::new(),
            pending_track_data_detach: None,
            track_data_keyboard_scope: workspace_delete::TrackDataKeyboardScope::default(),
            query_window: query::QueryWindow::new(),
            editor_query: BackgroundQuery::default(),
            log_viewer: log_viewer::LogViewerWindow::new(),
            log_viewer_requests: LogViewerRequests::default(),
            association_dialog: None,
            initial_position_source_policy: InitialPositionSourcePolicy::Ask,
            reference_window: reference_window::ReferenceWindow::new(),
            sky_trails_window: gt_map::SkyTrailsWindow::default(),
            toasts: egui_notify::Toasts::default(),
            #[cfg(feature = "self-update")]
            update_checker: update::UpdateChecker::new(app_version),
            update_check_on_startup: true,
            skipped_version: None,
        };

        app.apply_startup_settings(&loaded_settings);
        let initial_snapshot = app.collect_snapshot();
        app.config = SettingsAutosaver::new(initial_snapshot);

        app.load_arriving_files(
            paths
                .iter()
                .map(|path| storage::QueuedLoad::Path {
                    path: path.clone(),
                    mode: loader::GtdLoadMode::Regular,
                })
                .collect(),
        );

        if options.start_session_bridge || app.mcp_start_on_launch {
            app.start_session_bridge();
        }

        app
    }

    fn plot_is_visible(&self) -> bool {
        self.tiles_tree.tiles.is_visible(self.plot_tile_id)
    }

    /// Returns the current map/plot split ratio (fraction for the map tile, 0.0–1.0).
    fn get_split_ratio(&self) -> f32 {
        let Some(root_id) = self.tiles_tree.root else {
            return 0.6;
        };
        let Some(Tile::Container(Container::Linear(linear))) = self.tiles_tree.tiles.get(root_id)
        else {
            return 0.6;
        };
        let map_share = linear
            .shares
            .iter()
            .find(|(id, _)| *id == &self.map_tile_id)
            .map_or(0.6, |(_, s)| *s);
        let total: f32 = linear.shares.iter().map(|(_, s)| s).sum();
        if total > 0.0 { map_share / total } else { 0.6 }
    }

    fn set_split_ratio(&mut self, ratio: f32) {
        let Some(root_id) = self.tiles_tree.root else {
            return;
        };
        let Some(Tile::Container(Container::Linear(linear))) =
            self.tiles_tree.tiles.get_mut(root_id)
        else {
            return;
        };
        linear.shares.set_share(self.map_tile_id, ratio);
        linear.shares.set_share(self.plot_tile_id, 1.0 - ratio);
    }

    /// The recording the name-template preview renders against: the first loaded
    /// one, else the most recent one in history.
    fn name_template_preview_recording(&self) -> Option<TemplatePreviewRecording> {
        let loaded = self
            .shared
            .borrow()
            .loaded_files
            .view()
            .get(0)
            .map(TemplatePreviewRecording::from_loaded_file);
        loaded.or_else(|| {
            self.history_listing
                .latest_recording()
                .map(TemplatePreviewRecording::from_history_entry)
        })
    }

    /// Snapshot of all settings-relevant state for change detection.
    fn collect_snapshot(&self) -> AppSnapshot {
        let s = self.shared.borrow();
        let theme = self
            .ctx
            .options(|o| settings_ui::theme_pref_to_setting(o.theme_preference));
        let vis = &s.plot_state.metric_vis;
        AppSnapshot {
            show_grid: s.plot_state.show_grid,
            line_width: s.plot_state.line_width.into(),
            panel_visible: self.tiles_tree.tiles.is_visible(self.plot_tile_id),
            split_ratio: self.get_split_ratio().into(),
            // `from_fn` invokes the closure in index order 0..COUNT, matching
            // the iterator, so each slot gets the visibility of the metric at
            // that position. The length is COUNT, so `next()` is always `Some`.
            metrics: {
                let mut kinds = crate::settings::MetricKind::iter();
                std::array::from_fn(|_| kinds.next().is_none_or(|k| vis.field(k)))
            },
            show_advanced_metrics: s.plot_state.show_advanced_metrics,
            channels: s.plot_state.channel_vis.entries(),
            show_channels: s.plot_state.show_channels,
            show_solar_flares: s.plot_state.show_solar_flares,
            always_show_solar_flare_spans: s.plot_state.always_show_solar_flare_spans,
            layer: settings_ui::map_layer_to_setting(self.map.layer()),
            mapbox_token: self.map.mapbox_token().to_owned(),
            map_controls: self.map.controls(),
            sync_to_map: s.plot_state.sync_to_map,
            display_mask: s.display_mask,
            sky_glyph_variant: s.sky_glyph_variant,
            point_window_folds: s.point_window_folds,
            sky_trail_opacity_percent: self.sky_trails_window.trail_opacity_percent().into(),
            tec_heatmap_opacity_percent: self.map.tec_heatmap_opacity_percent().into(),
            theme,
            recording_name_template: s.recording_name_template.clone(),
            visible_section_fraction: s.tree.visible_section_fraction().into(),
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
                .clock_discontinuity_sigmas
                .into(),
            detect_clock_offset_excursions: self
                .processing_config
                .generated_markers
                .detect_clock_offset_excursions,
            detect_slips: self.processing_config.generated_markers.detect_slips,
            elevation_mask_deg: s.plot_state.analysis.elevation_mask_deg.into(),
            mark_masked_fix: s.plot_state.mark_masked_fix,
            mark_backward_time_steps: s.plot_state.mark_backward_time_steps,
            snr_drop_db: s.plot_state.analysis.snr_drop_db.into(),
            slip_window_min: s.plot_state.analysis.slip_window_min.into(),
            clock_excursion_threshold_s: s.plot_state.analysis.clock_excursion_threshold_s.into(),
            storage_enabled: self.storage_settings.enabled,
            auto_prune_enabled: self.storage_settings.auto_prune_enabled,
            auto_prune_max_bytes: self.storage_settings.auto_prune_max_bytes,
            auto_prune_confirm: self.storage_settings.auto_prune_confirm,
            environment_storage: self.environment_storage_settings,
            update_check_on_startup: self.update_check_on_startup,
            skipped_version: self.skipped_version.clone(),
            mcp_start_on_launch: self.mcp_start_on_launch,
            query_history_revision: self.query_window.history_revision(),
            snap: self.snap_settings.clone(),
            geomagnetic_indices: self.geomagnetic_index_settings.clone(),
            interference: self.interference_settings.clone(),
            tec: self.tec_settings.clone(),
            solar_flares: self.solar_flare_settings.clone(),
        }
    }

    /// Re-segment all loaded recordings using the current `processing_config`.
    ///
    /// A recording without nav points has no track structure to re-segment and
    /// is left unchanged.
    fn apply_resegmentation(&mut self) {
        if self.shutdown.has_begun() || !self.has_loaded_nav_points() {
            return;
        }
        let config = self.processing_config;
        {
            let mut refmut = self.shared.borrow_mut();
            let s = &mut *refmut;
            s.loaded_files.resegment_files(|file| {
                let all_points: Vec<gt_types::NavPoint> = file
                    .tracks
                    .iter()
                    .flat_map(|t| t.points.iter())
                    .cloned()
                    .collect();
                if all_points.is_empty() {
                    return None;
                }
                let all_custom_markers: Vec<gt_types::CustomMarker> = file
                    .tracks
                    .iter()
                    .flat_map(|t| t.custom_markers.iter())
                    .cloned()
                    .collect();
                let all_event_markers: Vec<gt_types::EventMarker> = file
                    .tracks
                    .iter()
                    .flat_map(|t| t.event_markers.iter())
                    .chain(file.orphaned_event_markers.iter())
                    .cloned()
                    .collect();
                let event_marker_styles: Vec<gt_types::EventMarkerStyle> =
                    file.event_marker_styles.values().cloned().collect();
                let all_channels = gt_track_builder::reassemble_channels(&file.tracks);
                let filename = file.metadata.filename.clone();
                let source = file.source.clone();
                let file_meta = gt_track_builder::FileMeta::from(&file.metadata);
                Some(gt_track_builder::build_loaded_file(
                    filename,
                    &all_points,
                    &all_custom_markers,
                    all_event_markers,
                    event_marker_styles,
                    &all_channels,
                    &config,
                    source,
                    file_meta,
                    file.load_warnings.clone(),
                ))
            });
            s.plot_state.rebuild_all(&s.loaded_files);
            s.tree.reset_for_resegmented_files(s.loaded_files.view());
        }
        self.store_the_hidden_tracks_the_user_changed();
        self.on_track_indices_changed();
        self.ctx.request_repaint();
    }

    fn has_loaded_nav_points(&self) -> bool {
        self.shared
            .borrow()
            .loaded_files
            .iter()
            .flat_map(|file| &file.tracks)
            .any(|track| !track.points.is_empty())
    }

    fn handle_completed_load(&mut self, completed: CompletedLoad, now: f64) {
        if let LoadCompletion::Recording {
            result: Ok(recording),
            ..
        } = &completed.completion
            && recording.history_write_attempted
        {
            self.invalidate_history_listing();
        }
        let Some(completed) = self
            .drop_stale_history_window_load(completed)
            .and_then(|completed| self.refresh_expired_history_load(completed))
            .and_then(|completed| self.complete_load_retry(completed))
        else {
            return;
        };
        let reset_visibility = match self.history_load_adoption(&completed.completion) {
            HistoryLoadAdoption::Accept => None,
            HistoryLoadAdoption::ResetVisibility(observation) => Some(observation),
            HistoryLoadAdoption::Skip => return,
        };
        match completed.completion {
            LoadCompletion::Recording {
                origin,
                result:
                    Ok(LoadedRecordingResult {
                        file,
                        series,
                        history,
                        applied_current_marker_settings,
                        placement,
                        bundled_logs,
                        ..
                    }),
            } => {
                let was_stored = history.is_stored();
                log::info!(
                    "Loaded '{}': {} track(s), stored in history: {was_stored}",
                    completed.filename,
                    file.tracks.len()
                );
                self.clear_failed_history_opens_for_loaded(&history);
                // Stored recordings may have cached snap runs. The response
                // restores them into the session stores.
                if let Some(db_ref) = history.db_ref()
                    && origin.session_history().is_none()
                {
                    self.history.load_snap_runs(db_ref.clone());
                    self.history.load_attached_logs(db_ref.clone());
                    self.read_recording_ui_state_if_unobserved(
                        history.track_snapshot().map(|snapshot| snapshot.layout()),
                    );
                }
                let track_ranges: Vec<gt_types::TimeRange> = file
                    .tracks
                    .iter()
                    .map(|track| track.metadata.time_range)
                    .collect();
                for range in track_ranges {
                    self.request_environment_days_for(range);
                }
                self.auto_prune_environment_days();
                let orphans: Vec<(Timestamp, String)> = file
                    .orphaned_event_markers
                    .iter()
                    .map(|m| (m.time.utc(), m.variant_path.clone()))
                    .collect();
                let mut s = self.shared.borrow_mut();
                let replaced = match placement {
                    loader::LoadedRecordingPlacement::AddAnEntry => None,
                    loader::LoadedRecordingPlacement::ReplaceTheLoadedEntry => history
                        .db_ref()
                        .and_then(|db_ref| s.loaded_files.view().stored_recording_index(db_ref)),
                };
                let fi = match replaced {
                    Some(replaced) => {
                        s.tree.cancel_shelve_confirmation_for_file(replaced);
                        s.loaded_files
                            .replace_file(replaced.as_usize(), file, history);
                        replaced.as_usize()
                    }
                    None => {
                        let fi = s.loaded_files.len();
                        s.loaded_files.push(file, history);
                        fi
                    }
                };
                {
                    let shared = &mut *s;
                    shared
                        .tree
                        .sync_after_recording_load(shared.loaded_files.view(), reset_visibility);
                }
                s.plot_state.integrate_file(fi, series);
                let loaded_id = s.loaded_files.view().get(fi).map(|entry| entry.id());
                drop(s);
                if let Some(id) = loaded_id {
                    self.register_loaded_recording(id, &origin);
                }
                if replaced.is_some() {
                    // The replaced entry holds other tracks than the one it
                    // took the place of, so every TrackRef-keyed state and the
                    // spatial index are rebuilt.
                    self.on_track_indices_changed();
                } else {
                    // Associates every loaded log again now that this recording
                    // is loaded, which gives a log anchored to it its positions.
                    let s = self.shared.borrow();
                    self.logs.reassociate_all(&s.loaded_files.view());
                    drop(s);
                }
                self.integrate_bundled_logs(loaded_id, bundled_logs);
                if !orphans.is_empty() {
                    self.orphaned_event_markers = Some(orphans);
                }
                self.loader.finishing_jobs.push(FinishedJob {
                    filename: completed.filename,
                    elapsed_secs: completed.elapsed_secs,
                    completed_at: now,
                });
                if was_stored {
                    self.check_auto_prune();
                }
                self.snap_auto_sweep = true;
                if applied_current_marker_settings {
                    self.toasts
                        .info("Applied current marker settings to loaded data");
                }
            }
            LoadCompletion::LooseLog {
                arrival,
                result: Ok(LooseLogResult { filename, parsed }),
            } => {
                let origin = if completed.retry.is_some() {
                    ParsedLogOrigin::RecoverLoose(&arrival)
                } else {
                    ParsedLogOrigin::Loose(&arrival)
                };
                self.integrate_parsed_log(filename, parsed, origin);
                self.loader.finishing_jobs.push(FinishedJob {
                    filename: completed.filename,
                    elapsed_secs: completed.elapsed_secs,
                    completed_at: now,
                });
            }
            LoadCompletion::SavedLog { result: Ok(saved) } => self.integrate_completed_saved_log(
                saved,
                FinishedJob {
                    filename: completed.filename,
                    elapsed_secs: completed.elapsed_secs,
                    completed_at: now,
                },
            ),
            failed => self.record_failed_load(failed),
        }
    }

    fn clear_failed_history_opens_for_loaded(&mut self, history: &FileHistory) {
        if let Some(db_ref) = history.db_ref() {
            self.history_opens.clear_failed_for(db_ref);
        }
        if let Some(meta) = history.meta()
            && let Some(entries) = self.history_listing.cached_entries()
        {
            self.history_opens.clear_failed_matching(&meta, entries);
        }
    }

    fn drop_stale_history_window_load(&self, completed: CompletedLoad) -> Option<CompletedLoad> {
        let stale = matches!(
            &completed.completion,
            LoadCompletion::Recording { origin, .. }
                if origin
                    .history_window()
                    .is_some_and(|request| !self.history_opens.is_active(request))
        );
        (!stale).then_some(completed)
    }

    fn record_failed_load(&mut self, completion: LoadCompletion) {
        let failure = match completion {
            LoadCompletion::Recording {
                origin,
                result: Err(failure),
            } => {
                if let Some(request) = origin.history_window() {
                    log::error!(
                        "Failed to load {:?}: {}",
                        failure.source.to_string(),
                        failure.cause
                    );
                    self.fail_history_window_open(request, &failure.cause.to_string());
                    return;
                }
                if let RecordingOperationOrigin::Arrival(arrival) = &origin {
                    self.association_batches
                        .record_recording_failed(arrival, failure.cause.session_error_code());
                }
                failure
            }
            LoadCompletion::LooseLog {
                arrival,
                result: Err(failure),
            } => {
                self.association_batches
                    .record_log_failed(&arrival, failure.cause.session_error_code());
                failure
            }
            LoadCompletion::SavedLog {
                result: Err(failure),
            } => failure,
            _ => return,
        };
        log::error!(
            "Failed to load {:?}: {}",
            failure.source.to_string(),
            failure.cause
        );
        self.load_failures.push(failure);
    }

    fn integrate_bundled_logs(
        &mut self,
        recording_id: Option<LoadedFileId>,
        bundled_logs: Vec<ParsedBundledLog>,
    ) {
        let Some(recording_id) = recording_id else {
            return;
        };
        let window = self.assoc_config.log_association_window;
        for ParsedBundledLog { name, parsed } in bundled_logs {
            let entry_count = parsed.entries().len();
            let log = LoadedLog::new(Some(name.clone()), parsed, window);
            let outcome = {
                let shared = self.shared.borrow();
                let recordings = shared.loaded_files.view();
                let Some(entry) = recordings.entry_for_id(recording_id) else {
                    return;
                };
                let key = RecordingKey::of_loaded_recording(entry);
                self.logs.load_bundled(log, key, &recordings)
            };
            if let LogPushOutcome::NewlyLoaded(id) = outcome {
                let associated_entry_count = self
                    .logs
                    .get_by_id(id)
                    .map_or(0, LoadedLog::associated_entry_count);
                log::info!(
                    "Loaded bundled log {name:?}: {entry_count} entries, {associated_entry_count} of them associated"
                );
                self.log_viewer
                    .restored_logs
                    .note_log_loaded_with_a_recording(id);
            }
        }
    }

    fn integrate_completed_saved_log(
        &mut self,
        SavedLogResult {
            filename,
            parsed,
            restored,
        }: SavedLogResult,
        job: FinishedJob,
    ) {
        if let AttachedLogRequester::SessionHistoryRecording(file) = restored.requested_by
            && !self.session_attachment_target_is_unambiguous(file, &restored.attachment.recording)
        {
            return;
        }
        self.integrate_parsed_log(filename, parsed, ParsedLogOrigin::Saved(restored));
        self.loader.finishing_jobs.push(job);
    }

    fn register_loaded_recording(&mut self, id: LoadedFileId, origin: &RecordingOperationOrigin) {
        match origin {
            RecordingOperationOrigin::Arrival(arrival) => {
                self.association_batches.register_recording(arrival, id);
            }
            RecordingOperationOrigin::HistoryWindow(request) => {
                self.history_opens.complete(*request);
            }
            RecordingOperationOrigin::SessionHistory(operation) => {
                let loaded = self.session_history.loaded(
                    *operation,
                    self.shared.borrow().loaded_files.view(),
                    id,
                );
                if let Some(loaded) = loaded {
                    if let Some(observation) = loaded.restore {
                        self.history.restore_session_recording(id, observation);
                    }
                    McpActionNotice::OpenHistoryRecording.enqueue(&mut self.toasts);
                }
            }
            _ => {}
        }
    }

    /// The viewer opens on a log the user opened, and on one they chose in its
    /// list. A log that came back with its recording is counted on the
    /// toolbar's log button instead.
    ///
    /// Deduplicates saved logs by attachment reference and loose imports
    /// by content.
    #[cfg(test)]
    fn load_parsed_log(
        &mut self,
        filename: Option<String>,
        parsed: ParsedLog,
        restored: Option<AttachedLogRestore>,
    ) {
        match restored {
            Some(restored) => {
                self.integrate_parsed_log(filename, parsed, ParsedLogOrigin::Saved(restored))
            }
            None => {
                let batch = self.association_batches.begin_submission(
                    self.shared
                        .borrow()
                        .loaded_files
                        .view()
                        .entries()
                        .map(|entry| entry.id()),
                );
                let arrival = batch.log();
                drop(batch);
                self.integrate_parsed_log(filename, parsed, ParsedLogOrigin::Loose(&arrival));
            }
        }
    }

    fn integrate_parsed_log(
        &mut self,
        filename: Option<String>,
        parsed: ParsedLog,
        origin: ParsedLogOrigin<'_>,
    ) {
        let window = self.assoc_config.log_association_window;
        let log = LoadedLog::new(filename, parsed, window);
        let requested_by = match &origin {
            ParsedLogOrigin::Loose(_) => None,
            ParsedLogOrigin::RecoverLoose(_) => Some(AttachedLogRequester::RecordingLoad),
            ParsedLogOrigin::Saved(restore) => Some(restore.requested_by),
        };
        let restored_with_recording = matches!(
            requested_by,
            Some(
                AttachedLogRequester::RecordingLoad
                    | AttachedLogRequester::SessionHistoryRecording(_)
            )
        );
        let entry_count = log.parsed().entries().len();
        let name = log.name().to_owned();
        let shared = self.shared.borrow();
        let outcome = match origin {
            ParsedLogOrigin::Saved(restore) => self.logs.restore_attachment(
                log,
                restore.attachment,
                restore.settings,
                &shared.loaded_files.view(),
            ),
            ParsedLogOrigin::Loose(arrival) | ParsedLogOrigin::RecoverLoose(arrival) => {
                let outcome = self.logs.push(log);
                if let LogPushOutcome::NewlyLoaded(id) = outcome {
                    self.association_batches.register_log(arrival, id);
                }
                self.association_batches.record_log_loaded(arrival);
                outcome
            }
        };
        drop(shared);
        let associated_entry_count = self
            .logs
            .get_by_id(outcome.id())
            .map_or(0, LoadedLog::associated_entry_count);
        match outcome {
            LogPushOutcome::NewlyLoaded(id) => {
                log::info!(
                    "Loaded log {name:?}: {entry_count} entries, {associated_entry_count} of them associated"
                );
                if restored_with_recording {
                    self.log_viewer
                        .restored_logs
                        .note_log_loaded_with_a_recording(id);
                } else {
                    self.log_viewer.open_on_log(id);
                }
            }
            LogPushOutcome::AlreadyLoaded(id) => {
                if !restored_with_recording {
                    self.show_the_log_this_content_is_already_loaded_as(id, &name);
                }
            }
        }
    }

    /// Opens the viewer on the log `id` names and toasts that the session
    /// already holds its content. The toast names `name`, the name the rejected
    /// copy arrived under, when that log is no longer loaded.
    fn show_the_log_this_content_is_already_loaded_as(&mut self, id: LoadedLogId, name: &str) {
        let loaded_name = self.logs.get_by_id(id).map_or(name, LoadedLog::name);
        log::info!(
            "Did not load a second copy of {loaded_name:?}: this session holds that log already"
        );
        let toast = format!("{loaded_name} is already loaded");
        self.toasts.info(toast);
        self.log_viewer.open_on_log(id);
    }

    /// Unloads the logs of the recordings `removed` names and drops the
    /// attachments this session listed for them.
    fn unload_logs_and_forget_attachments_of(&mut self, removed: &[RecordingKey]) {
        for log in self.logs.unload_anchored_to(removed) {
            log::info!("Unloaded the log {:?} with its recording", log.name());
        }
        for key in removed {
            if let RecordingKey::Stored(db_ref) = key {
                self.log_attachments.forget_recording(db_ref);
            }
        }
    }

    /// Bookkeeping after any structural change to `loaded_files` (removal,
    /// re-segmentation): track indices shifted, so the spatial index and all
    /// `TrackRef`-keyed transient state must be rebuilt or dropped. Every
    /// mutation site must call this.
    fn on_track_indices_changed(&mut self) {
        self.snap.reset_track_states();
        self.snap_auto_sweep = true;
        self.hidden_snapped.clear();
        self.sky_trails_window.invalidate();
        let mut s = self.shared.borrow_mut();
        s.highlight.clear_recording_targets();
        s.plot_state.clear_hover();
        s.plot_state.clear_target();
        s.popup_pos_request = None;
        s.reveal_query_matches_request = None;
        s.sky_trails_request = None;
        self.map.rebuild_spatial_index(&s.loaded_files);
        self.logs.reassociate_all(&s.loaded_files.view());
    }

    fn apply_shelve_outcome(&self, outcome: modals::ShelveOutcome) {
        for removal in outcome.affected {
            self.history.remove_loaded_tracks(outcome.action, removal);
        }
    }
}

#[cfg(test)]
mod ui_tests;

#[cfg(test)]
mod tests {
    use egui::Color32;

    use crate::settings::ComponentColor;

    /// The sparse<->dense component color conversions: empty stays empty, an
    /// index gap widens with unset slots, and only overridden slots are stored.
    #[test]
    fn component_color_conversions_handle_gaps_and_empty_input() {
        assert!(super::dense_component_colors(&[]).is_empty());
        assert!(super::sparse_component_colors(&[None, None]).is_empty());

        let red = Color32::from_rgb(255, 0, 0);
        let dense = super::dense_component_colors(&[ComponentColor {
            component: 2,
            rgba: red.to_array(),
        }]);
        assert_eq!(dense, vec![None, None, Some(red)], "gaps widen with unset");
        assert_eq!(
            super::sparse_component_colors(&dense),
            vec![ComponentColor {
                component: 2,
                rgba: red.to_array(),
            }]
        );
    }
}
