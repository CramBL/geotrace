use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use egui::{
    Area, Button, Context, DragPanButtons, Frame, Grid, Label, PointerButton, Popup, RichText,
    Window,
};
use egui_phosphor::regular::GLOBE_HEMISPHERE_WEST as ICON_GLOBE_HEMISPHERE_WEST;
use egui_phosphor::regular::MAP_TRIFOLD as ICON_MAP_TRIFOLD;
use gt_callout::renderer::{
    CalloutDrawing, CalloutFrame, CalloutRenderer, CalloutScope, DismissTarget, OutsideTarget,
};
use gt_filter::GlobalFilter;
use gt_fmt::UTC_SECOND_FORMAT;
use gt_jam::dataset::JamDataset;
use gt_jam::day_selection::{DaySelection, EmptyReason};
use gt_loaded_files::{LoadedFilesView, RecordingNames};
use gt_track_builder::SpatialIndex;
use gt_types::{
    DataCategory, FileIdx, GeoBounds, Latitude, LoadedFile, Longitude, SpatialPoint, TimeRange,
    TrackRef, mercator,
};
use gt_ui_types::log_matches::LogMatchScope;
use gt_ui_types::reference::ReferenceDocument;
use gt_ui_types::{
    CalloutId, CalloutPane, CalloutStore, DisplayCategory, DisplayMask, EventMarkerVisibility,
    GeneratedMarkerVisibility, HighlightScope, LogMatchGlyph, LogMatchHover, LogMatches,
    MapElementRef, MapEligibility, MapHighlight, MapPresence, MatchRevealTarget, PinRevision,
    PinnedPopup, PointWindowFolds, QueryMatches, ResolvedElement, ResolvedMapHighlight,
    SkyGlyphVariant, SkyTrailsRequest, SnappedTracks, TrackDataVisibility,
};
use rstar::PointDistance as _;
use walkers::sources::OpenStreetMap;
use walkers::{HttpTiles, Map, MapMemory, MercatorProjection, Projector, Tiles};

use crate::camera_transition::{CameraPose, CameraTransitionState, TickOutcome, TransitionRequest};
use crate::click_gesture::{
    ClickSelection, DISAMBIGUATION_POPUP_ID, MapCameraSnapshot, MapClickContext, MapClickGesture,
    PINNED_POPUP_ID, PrimaryClickState, PrimaryMapClick,
};
use crate::controls::MapPointerSource;
use crate::event_marker_renderer::EventMarkerRenderer;
use crate::generated_marker_renderer::GeneratedMarkerRenderer;
use crate::hover_candidates::HoverCandidates;
use crate::hover_labels::{HoverLabelEntry, HoverLabelSources, HoverLabelStack, OpenPopups};
use crate::log_jump_indicator::{IndicatorFrame, LogJumpIndicator};
use crate::marker_renderer::MarkerRenderer;
use crate::match_reveal::MatchRevealState;
use crate::recording_labels::RecordingLabels;
use crate::snapped_track_renderer::SnappedTrackRenderer;
use crate::test_tiles::{CapturedTileId, TestTileSource};
use crate::tpv_renderer::FixPlacement;
use crate::track_layers::TrackLayers;
use crate::transform::{MapScale, MercTransform};

pub use controls::{DoubleClickBehavior, DragPanButton, MapControls, ScrollBehavior};
pub use display_toggle::{DISPLAY_TOGGLE_BUTTON_AREA_ID, DISPLAY_TOGGLE_POPUP_AREA_ID};
pub use sky_trails_window::SkyTrailsWindow;
pub use space_weather_indicator::SpaceWeatherIndicator;
pub use tec_renderer::{TecHeatmapSnapshot, TecLayer};
pub use viewport::{
    ViewportBounds, query_match_bounds, query_match_has_geometry, track_range_bounds,
};

#[cfg(feature = "test-util")]
#[doc(hidden)]
pub mod benchmark_support;

mod callout_renderer;
mod camera_transition;
mod click_gesture;
mod collision_grid;
mod controls;
pub mod display_counts;
mod display_toggle;
pub mod event_marker_renderer;
pub(crate) mod generated_marker_renderer;
mod hover_candidates;
mod hover_labels;
pub mod icon_mesh;
mod jamming_renderer;
mod log_jump_indicator;
mod log_match_renderer;
pub mod mapbox_tiles;
pub mod marker_renderer;
mod match_reveal;
mod polyline;
mod query_match_renderer;
mod recording_labels;
mod sat_labels;
mod sky_glyph_renderer;
mod sky_trails_window;
mod snapped_track_renderer;
mod space_weather_indicator;
mod tec_renderer;
pub mod test_tiles;
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
mod text_badge;
pub mod tpv_renderer;
mod track_endpoint_renderer;
mod track_layers;
pub mod track_renderer;
mod transform;
mod viewport;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum MapLayer {
    #[default]
    OpenStreetMap,
    Satellite,
}

/// Whether the layer picker offers the satellite layer without a Mapbox token
/// set.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SatelliteLayerAccess {
    /// Grayed until a token is set.
    TokenRequired,
    /// Selectable with no token: picking it opens the application's token
    /// dialog.
    WithoutToken,
}

/// Action the user asked for through a map context menu or popup, returned by
/// [`NavMap::draw`] for the caller to apply to the state it owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapAction {
    /// Open the reference window on this document, requested by a link in the
    /// environment warning indicator's popup.
    OpenReferenceDocument(ReferenceDocument),
    ShowOnlyFile(FileIdx),
    ShowOnlyTrack(TrackRef),
    /// Open the sky trails window, per the request's track and instant.
    ShowSkyTrails(SkyTrailsRequest),
}

#[derive(Clone, Copy)]
pub struct MapFrameOutcome {
    pub action: Option<MapAction>,
    pub interaction: MapFrameInteraction,
    /// The callout whose dismiss button the pointer clicked.
    pub dismissed_callout: Option<CalloutId>,
    /// The time range of the fixes the frame drew, which the application
    /// takes as the range the plot follows.
    pub drawn_time_range: Option<TimeRange>,
}

#[derive(Clone, Copy)]
pub enum MapFrameInteraction {
    /// A camera operation after queued requests and the automatic file fit.
    NavigateCamera,
    DismissPoint,
    None,
}

#[derive(Clone, Copy)]
pub enum MapPresentationInput {
    FrameInteraction,
    PointerCapture,
    Ready,
}

/// Timestamps are egui clock seconds (`InputState::time`), so the pulse is
/// deterministic under `egui_kittest`'s simulated time.
struct BlinkState {
    start: Option<f64>,
}

impl BlinkState {
    fn trigger(&mut self, now: f64) {
        self.start = Some(now);
    }

    /// Returns alpha in `[0.0, 1.0]` for the current frame.
    /// Resets the timer when the animation expires so `is_active` returns
    /// `false` on the same frame the last pulse ends.
    fn tick(&mut self, now: f64) -> f32 {
        let Some(start) = self.start else {
            return 0.0;
        };
        let elapsed = (now - start) as f32;
        if elapsed >= BLINK_DURATION_SEC {
            self.start = None;
            0.0
        } else {
            let fade = 1.0 - (elapsed / BLINK_DURATION_SEC);
            (std::f32::consts::TAU * elapsed * BLINK_PULSE_HZ)
                .sin()
                .abs()
                * fade
        }
    }

    fn is_active(&self) -> bool {
        self.start.is_some()
    }
}

/// Whether this category's sticky window shows the sky plot beside the
/// per-constellation satellite tables, in a resizable frame.
///
/// Matched exhaustively so a new [`DataCategory`] has to pick its layout.
fn sticky_uses_point_layout(category: DataCategory) -> bool {
    match category {
        DataCategory::Tpv | DataCategory::SatelliteReport => true,
        DataCategory::Track
        | DataCategory::CustomMarker
        | DataCategory::GeneratedMarker
        | DataCategory::EventMarker => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HoverFadeStep {
    progress: f32,
    repaint_after: Option<Duration>,
}

/// Manages the smooth fade animation for the hover-focus overlay.
///
/// Applies a hysteresis delay before starting the fade, and resets the delay
/// whenever the focused track changes, so fast cursor movement across many
/// tracks never triggers the overlay.
struct HoverFadeState {
    progress: f32,
    hover_since: Option<f64>,
    prev_time: f64,
    focused_track: Option<TrackRef>,
}

impl HoverFadeState {
    fn tick(
        &mut self,
        now: f64,
        hover_active: bool,
        current_focused: Option<TrackRef>,
    ) -> HoverFadeStep {
        let dt = (now - self.prev_time).clamp(0.0, 0.1) as f32;
        self.prev_time = now;

        if hover_active {
            let since = if current_focused != self.focused_track {
                // Restart the hysteresis delay without lowering progress so
                // rapid cursor movement across tracks leaves the overlay steady.
                self.focused_track = current_focused;
                self.hover_since = Some(now);
                now
            } else {
                *self.hover_since.get_or_insert(now)
            };

            if self.progress >= 1.0 {
                return HoverFadeStep {
                    progress: self.progress,
                    repaint_after: None,
                };
            }

            let fade_start = since + HOVER_HYSTERESIS_SEC;
            if now >= fade_start {
                // Cap the first step after hysteresis sleep so wake latency
                // cannot jump progress across the fade curve.
                let fade_dt = dt.min((now - fade_start) as f32);
                self.progress = (self.progress + fade_dt * HOVER_FADE_IN_RATE).min(1.0);
                let repaint_after = (self.progress < 1.0).then_some(ANIMATION_FRAME_INTERVAL);
                return HoverFadeStep {
                    progress: self.progress,
                    repaint_after,
                };
            }

            let remaining = (fade_start - now).max(0.0);
            HoverFadeStep {
                progress: self.progress,
                repaint_after: Duration::try_from_secs_f64(remaining).ok(),
            }
        } else {
            self.focused_track = None;
            self.hover_since = None;
            if self.progress > 0.0 {
                let rate = HOVER_FADE_OUT_SLOW
                    + (HOVER_FADE_OUT_FAST - HOVER_FADE_OUT_SLOW) * (1.0 - self.progress);
                self.progress = (self.progress - dt * rate).max(0.0);
            }
            let repaint_after = (self.progress > 0.0).then_some(ANIMATION_FRAME_INTERVAL);
            HoverFadeStep {
                progress: self.progress,
                repaint_after,
            }
        }
    }
}

impl Default for HoverFadeState {
    fn default() -> Self {
        Self {
            progress: 0.0,
            hover_since: None,
            prev_time: 0.0,
            focused_track: None,
        }
    }
}

/// Where the map takes its base tiles from.
///
/// The application supplies it at construction. [`TileAccess::Offline`]
/// builds no tile source at all and leaves the base layer blank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileAccess {
    /// Captured tiles read from `{directory}/{zoom}/{x}/{y}.png`.
    Captured(PathBuf),
    Network,
    Offline,
    /// Tiles drawn in process, each labelled with its id and the degrees of
    /// its north-west corner.
    Synthetic,
}

impl TileAccess {
    fn allows_tile_requests(&self) -> bool {
        matches!(self, Self::Network)
    }
}

#[derive(Clone, Copy)]
pub enum MapFiles<'a> {
    Loaded(LoadedFilesView<'a>),
    /// Borrowed fixtures are counted without caching.
    Borrowed(&'a [LoadedFile]),
}

impl<'a> MapFiles<'a> {
    pub fn files(self) -> &'a [LoadedFile] {
        match self {
            Self::Loaded(files) => files.files(),
            Self::Borrowed(files) => files,
        }
    }
}

#[derive(Clone, Copy)]
pub enum PresentationCamera {
    Center {
        latitude: Latitude,
        longitude: Longitude,
    },
    TrackRange(GeoBounds),
}

/// Context provided to the map for a single frame.
pub struct MapDrawContext<'a> {
    pub files: MapFiles<'a>,
    /// Per-file display names, resolved from the user's recording-name
    /// template, so the map's labels name a recording the way the side panel
    /// and the plot do.
    pub recording_names: &'a RecordingNames,
    pub snapped_tracks: Option<&'a SnappedTracks>,
    pub jamming_dataset: Option<&'a JamDataset>,
    /// The archived TEC grid, the instant it is shown at, and why it is empty.
    pub tec: TecLayer<'a>,
    pub query_matches: Option<&'a QueryMatches>,
    /// What the loaded logs' filters selected onto the map.
    pub log_matches: &'a LogMatches,
    /// The log match under the cursor, on the map and in the viewer alike.
    pub log_hover: &'a mut LogMatchHover,
    /// The hexagon the pointer clicked, which the log viewer opens on. The map
    /// writes it while it draws, and the viewer - which draws after the map -
    /// takes it in the same frame.
    pub clicked_log_glyph: &'a mut Option<LogMatchGlyph>,
    pub empty_reason: Option<EmptyReason>,
    /// What the environment warning indicator in the map's top-right corner
    /// shows, which is drawn whether or not a metric warns.
    pub space_weather: SpaceWeatherIndicator<'a>,
    pub filter: &'a GlobalFilter,
    pub visibility: &'a TrackDataVisibility,
    pub event_marker_visibility: &'a EventMarkerVisibility,
    pub generated_marker_visibility: &'a GeneratedMarkerVisibility,
    pub display_mask: &'a mut DisplayMask,
    pub day_selection: &'a mut DaySelection,
    pub highlight: &'a mut MapHighlight,
    pub sky_glyph_variant: &'a mut SkyGlyphVariant,
    pub point_window_folds: &'a mut PointWindowFolds,
    pub center_request: Option<(f64, f64)>,
    pub log_jump_request: Option<(Latitude, Longitude)>,
    pub zoom_to_visible: bool,
    /// The bounds the map frames without touching the query-match halos.
    pub frame_bounds: Option<GeoBounds>,
    /// The map restarts the match reveal animation for each request.
    pub reveal_query_matches: Option<MatchRevealTarget>,
    pub sticky_pos_override: Option<egui::Pos2>,
    pub presentation_camera: Option<PresentationCamera>,
    /// The callouts the session tools left for the panes.
    pub callouts: &'a CalloutStore,
}

impl<'a> MapDrawContext<'a> {
    /// What the map draws this frame. The marker renderers, hit-testing, the
    /// pinned popup and the headless tests read it.
    pub fn scope(&self) -> MapPresence<'a> {
        MapEligibility::new(
            self.files.files(),
            self.visibility,
            self.filter,
            self.query_matches,
            self.generated_marker_visibility,
            self.event_marker_visibility,
        )
        .with_display_mask(*self.display_mask)
    }

    /// Suppress the individual hover labels of the recorded elements when the
    /// disambiguation popup owns the cursor area, or when several of them were
    /// under the pointer last frame - the compound label states them all in
    /// their place.
    fn suppress_overlapping_hover_labels(
        &mut self,
        disambig_open: bool,
        previous_hover: HoverCandidates,
    ) {
        self.highlight.suppress_hover_labels = disambig_open || previous_hover.is_ambiguous();
    }

    fn recording_labels(&self) -> RecordingLabels<'a> {
        RecordingLabels::new(self.files.files(), self.recording_names)
    }

    /// The bounding box around every element currently drawn, for framing.
    fn visible_bounding_box(&self) -> Option<GeoBounds> {
        let scope = self.scope();
        let presentation = self
            .highlight
            .presented_match
            .filter(|&range| self.highlight.map_match() == Some(range))
            .and_then(|range| {
                viewport::query_match_bounds(scope, range.track, &(range.start..range.end))
            });
        viewport::visible_bounds(scope, *self.sky_glyph_variant)
            .into_iter()
            .chain(presentation)
            .reduce(GeoBounds::union)
    }

    fn reveal_bounding_box(&self, target: &MatchRevealTarget) -> Option<GeoBounds> {
        match target {
            MatchRevealTarget::WholeRun => {
                viewport::query_bounds(self.scope(), self.query_matches?)
            }
            MatchRevealTarget::OneMatch { track, points } => {
                viewport::query_match_bounds(self.scope(), *track, points)
            }
        }
    }

    /// What the hover label stack reads a recorded element's label out of.
    fn hover_label_sources(&self) -> HoverLabelSources<'a> {
        HoverLabelSources {
            files: self.files.files(),
            recording_labels: self.recording_labels(),
            query_matches: self.query_matches,
        }
    }
}

/// The inputs determining whether the disambiguation popup closes this frame.
#[derive(Clone, Copy)]
struct DisambiguationDismissal {
    just_opened: bool,
    clicked_elsewhere: bool,
    escape_pressed: bool,
}

impl DisambiguationDismissal {
    /// `clicked_elsewhere` also fires on the frame the opening click lands, so
    /// the popup ignores it while `just_opened`.
    fn closes_popup(self) -> bool {
        !self.just_opened && (self.clicked_elsewhere || self.escape_pressed)
    }
}

/// The animation values the renderers read, ticked once at the start of the
/// frame.
#[derive(Clone, Copy)]
struct FrameAnimation {
    /// Alpha of the load-highlight pulse.
    blink_alpha: f32,
    /// Progress of the hover-focus overlay, 0 = absent, 1 = fully faded in.
    hover_fade: f32,
    /// How far into a new run's match reveal this frame is, 1 = fully
    /// inflated at its start, 0 = settled.
    match_reveal: f32,
}

pub struct NavMap {
    egui_ctx: Context,
    /// Built under [`TileAccess::Network`] alone: every other access draws
    /// its base layer from [`NavMap::test_tiles`] or leaves it blank.
    osm_tiles: Option<HttpTiles>,
    mapbox_tiles: Option<Box<dyn Tiles>>,
    /// The base layer under [`TileAccess::Synthetic`] and
    /// [`TileAccess::Captured`], drawn in place of both fetchers.
    test_tiles: Option<TestTileSource>,
    tile_access: TileAccess,
    mapbox_token: String,
    layer: MapLayer,
    map_memory: MapMemory,
    spatial_index: SpatialIndex,
    /// Screen position where the last sticky click happened, used as the
    /// default position for the sticky info window.
    sticky_pos: egui::Pos2,
    /// How many files were loaded last frame - used to detect new loads.
    last_file_count: usize,
    /// Load-highlight pulse animation state.
    blink: BlinkState,
    /// Index of the first newly loaded file. files[new_file_boundary..] are new.
    new_file_boundary: usize,
    /// Smooth fade animation for the hover-focus overlay.
    hover_fade: HoverFadeState,
    /// Reveal animation for the match halos of a newly completed query run.
    match_reveal: MatchRevealState,
    camera_transition: CameraTransitionState,
    /// Geographic bounds of the last rendered viewport.
    /// `None` before the first draw call.
    last_viewport_bounds: Option<ViewportBounds>,
    /// What `Context::any_popup_open` said at the end of the previous draw,
    /// which is what [`OpenPopups::egui_popup_was_open_last_frame`] states.
    /// egui records a popup in the pass state only once that popup has drawn,
    /// and the map's context menu draws after the layers whose labels it
    /// hides.
    an_egui_popup_was_open_last_frame: bool,
    /// The element that was under the pointer when the last right-click fired.
    /// Held across frames so the context menu can reference it while it is open.
    right_click_ref: Option<MapElementRef>,
    context_menu_area: Option<egui::Id>,
    /// Recorded elements found under the pointer on the previous frame. The
    /// hover label transition uses this one-frame history.
    hover_candidates: HoverCandidates,
    /// Candidates captured at the last click that had multiple overlapping types.
    /// Displayed in a disambiguation popup until the user picks one or clicks elsewhere.
    disambiguation_candidates: HoverCandidates,
    /// Screen position where the disambiguation popup is anchored.
    disambiguation_pos: egui::Pos2,
    /// Session-only state of the display toggle (popup open, solo restore).
    display_toggle: display_toggle::DisplayToggleState,
    /// Session-only state of the environment warning indicator (popup open).
    space_weather_indicator: space_weather_indicator::SpaceWeatherIndicatorState,
    /// Memoized per-category counts for the display-toggle popup, so an open
    /// popup does not re-walk every point each frame.
    display_counts_cache: display_counts::DisplayCountsCache,
    /// Pre-tessellated marker icon meshes decoded from the embedded blob.
    /// `None` only if the embedded data is corrupted (reported at startup).
    /// Marker icons are then skipped.
    icon_meshes: Option<icon_mesh::IconMeshLibrary>,
    /// Per-frame viewport point collection, reused across frames so a steady
    /// stream of frames avoids reallocating the category buffers each time.
    visible_points: viewport::VisiblePoints,
    /// Reused satellite-label decimation scratch, borrowed into the track
    /// layer each frame so the candidate and output buffers persist.
    sat_label_scratch: sat_labels::LabelSelection,
    /// Reused sky-glyph decimation scratch, borrowed into the track layer.
    sky_glyph_scratch: sky_glyph_renderer::GlyphSelection,
    tpv_icon_scratch: tpv_renderer::TpvIconScratch,
    jamming_cache: jamming_renderer::JammingGeometryCache,
    log_match_cluster_cache: log_match_renderer::LogMatchClusterCache,
    /// Reused buffer for the flags at the ends of the tracks drawn without a
    /// highlight, borrowed into the track layer, which draws the flags of
    /// several tracks at one place as one.
    endpoint_flags: track_endpoint_renderer::PendingEndpointFlags,
    /// The labels of everything under the pointer, filled while the plugins
    /// draw and drawn stacked once the map widget has returned.
    hover_label_stack: HoverLabelStack,
    /// The log hexagon the renderer found under the cursor, filled while the
    /// plugins draw and handed to the caller at the end of the frame.
    hovered_log_glyph: RefCell<Option<LogMatchGlyph>>,
    primary_click: PrimaryClickState,
    controls: MapControls,
    pointer_source: MapPointerSource,
    /// How strongly the TEC heatmap is drawn, as the opacity control's
    /// percentage. A persisted preference, seeded from settings via
    /// [`NavMap::set_tec_heatmap_opacity_percent`].
    tec_heatmap_opacity_percent: f32,
    /// What the last fit could not put on the map.
    fit_notice: Option<String>,
    /// The callouts the map draws, and when each of them landed.
    callout_renderer: CalloutRenderer,
    log_jump_indicator: LogJumpIndicator,
}

impl NavMap {
    pub fn new(egui_ctx: Context, tile_access: TileAccess) -> Self {
        let icon_meshes = match icon_mesh::IconMeshLibrary::embedded() {
            Ok(library) => Some(library),
            Err(err) => {
                log::error!("icon meshes unavailable, marker icons will not be drawn: {err:#}");
                None
            }
        };
        Self {
            osm_tiles: tile_access
                .allows_tile_requests()
                .then(|| HttpTiles::new(OpenStreetMap, egui_ctx.clone())),
            mapbox_tiles: None,
            test_tiles: TestTileSource::for_tile_access(&tile_access, &egui_ctx),
            tile_access,
            mapbox_token: String::new(),
            layer: MapLayer::default(),
            map_memory: MapMemory::default(),
            egui_ctx,
            spatial_index: SpatialIndex::default(),
            sticky_pos: egui::pos2(100.0, 100.0),
            last_file_count: 0,
            blink: BlinkState { start: None },
            new_file_boundary: 0,
            hover_fade: HoverFadeState::default(),
            match_reveal: MatchRevealState::default(),
            camera_transition: CameraTransitionState::default(),
            last_viewport_bounds: None,
            fit_notice: None,
            callout_renderer: CalloutRenderer::default(),
            log_jump_indicator: LogJumpIndicator::default(),
            right_click_ref: None,
            context_menu_area: None,
            an_egui_popup_was_open_last_frame: false,
            hover_candidates: HoverCandidates::default(),
            disambiguation_candidates: HoverCandidates::default(),
            disambiguation_pos: egui::pos2(0.0, 0.0),
            display_toggle: display_toggle::DisplayToggleState::default(),
            space_weather_indicator: space_weather_indicator::SpaceWeatherIndicatorState::default(),
            display_counts_cache: display_counts::DisplayCountsCache::default(),
            icon_meshes,
            visible_points: viewport::VisiblePoints::default(),
            sat_label_scratch: sat_labels::LabelSelection::default(),
            sky_glyph_scratch: sky_glyph_renderer::GlyphSelection::default(),
            tpv_icon_scratch: tpv_renderer::TpvIconScratch::default(),
            jamming_cache: jamming_renderer::JammingGeometryCache::default(),
            log_match_cluster_cache: log_match_renderer::LogMatchClusterCache::default(),
            endpoint_flags: track_endpoint_renderer::PendingEndpointFlags::default(),
            hover_label_stack: HoverLabelStack::default(),
            hovered_log_glyph: RefCell::new(None),
            primary_click: PrimaryClickState::default(),
            controls: MapControls::default(),
            pointer_source: MapPointerSource::default(),
            tec_heatmap_opacity_percent: gt_ui_theme::TEC_OPACITY_PERCENT_DEFAULT,
        }
    }

    pub fn set_controls(&mut self, controls: MapControls) {
        if self.controls != controls {
            self.primary_click = PrimaryClickState::default();
            self.controls = controls;
        }
    }

    pub const fn controls(&self) -> MapControls {
        self.controls
    }

    /// The TEC heatmap's opacity percentage, for the app to persist to
    /// settings.
    pub const fn tec_heatmap_opacity_percent(&self) -> f32 {
        self.tec_heatmap_opacity_percent
    }

    /// Seed the TEC heatmap's opacity percentage from persisted settings,
    /// clamped to the valid range.
    pub fn set_tec_heatmap_opacity_percent(&mut self, percent: f32) {
        self.tec_heatmap_opacity_percent = percent.clamp(
            gt_ui_theme::TEC_OPACITY_PERCENT_MIN,
            gt_ui_theme::TEC_OPACITY_PERCENT_MAX,
        );
    }

    /// Every base tile the capture directory could not serve since the last
    /// [`NavMap::forget_missing_captured_tiles`], which is every tile the map
    /// drew blank. `None` unless the map was built on a
    /// [`TileAccess::Captured`] directory holding a readable manifest.
    pub fn missing_captured_tiles(&self) -> Option<&BTreeSet<CapturedTileId>> {
        self.test_tiles
            .as_ref()
            .and_then(TestTileSource::missing_tiles)
    }

    /// Starts a fresh record, so a check after the last frame covers that
    /// frame alone.
    pub fn forget_missing_captured_tiles(&mut self) {
        if let Some(tiles) = self.test_tiles.as_mut() {
            tiles.forget_missing_tiles();
        }
    }

    /// Return the geographic bounds of the most recently rendered map viewport.
    ///
    /// Returns `None` when no usable viewport has been drawn.
    pub fn viewport_geo_bounds(&self) -> Option<ViewportBounds> {
        self.last_viewport_bounds
    }

    pub fn is_camera_transitioning(&self) -> bool {
        self.camera_transition.is_active()
    }

    pub fn take_camera_settled(&mut self) -> bool {
        self.camera_transition.take_settled()
    }

    /// Set (or clear) the Mapbox API token. Passing an empty string clears the token
    /// and falls back to OpenStreetMap for satellite mode.
    pub fn set_mapbox_token(&mut self, token: String) {
        if !self.tile_access.allows_tile_requests() {
            self.mapbox_token = token;
            return;
        }
        if token.is_empty() {
            self.mapbox_token = String::new();
            self.mapbox_tiles = None;
        } else {
            self.mapbox_tiles = Some(Box::new(HttpTiles::new(
                mapbox_tiles::satellite_source(token.clone()),
                self.egui_ctx.clone(),
            )));
            self.mapbox_token = token;
        }
    }

    pub fn mapbox_token(&self) -> &str {
        &self.mapbox_token
    }

    pub fn has_mapbox_token(&self) -> bool {
        !self.mapbox_token.is_empty()
    }

    pub fn layer(&self) -> MapLayer {
        self.layer
    }

    pub fn set_layer(&mut self, layer: MapLayer) {
        self.layer = layer;
    }

    pub fn can_select_layer(&self, layer: MapLayer, satellite: SatelliteLayerAccess) -> bool {
        layer != MapLayer::Satellite
            || satellite == SatelliteLayerAccess::WithoutToken
            || self.has_mapbox_token()
    }

    /// The tile layer picker, rendered by the map's floating control and by the
    /// settings window's Interface page. Entries follow the caller's layout.
    pub fn show_layer_selector(&mut self, ui: &mut egui::Ui, satellite: SatelliteLayerAccess) {
        for (layer, icon, label) in [
            (MapLayer::OpenStreetMap, ICON_MAP_TRIFOLD, "Map"),
            (MapLayer::Satellite, ICON_GLOBE_HEMISPHERE_WEST, "Satellite"),
        ] {
            let selectable = self.can_select_layer(layer, satellite);
            if ui
                .add_enabled(
                    selectable,
                    Button::selectable(self.layer == layer, format!("{icon} {label}")),
                )
                .on_disabled_hover_text(SATELLITE_LAYER_NEEDS_TOKEN)
                .clicked()
            {
                self.set_layer(layer);
            }
        }
    }

    /// Rebuild the spatial index from the current file list.
    ///
    /// Must be called after any structural change to `loaded_files` (file or
    /// track deletion) to prevent stale R-tree entries from causing out-of-bounds
    /// panics in the renderers.
    pub fn rebuild_spatial_index(&mut self, files: &[LoadedFile]) {
        self.primary_click = PrimaryClickState::default();
        self.right_click_ref = None;
        self.hover_candidates = HoverCandidates::default();
        self.disambiguation_candidates = HoverCandidates::default();
        self.spatial_index = SpatialIndex::build(files);
        self.last_file_count = files.len();
    }

    /// Returns `true` when every entry in the spatial index is in-bounds for
    /// `files`. Used in tests to verify the index is not stale.
    #[cfg(test)]
    pub(crate) fn all_tree_indices_valid(&self, files: &[LoadedFile]) -> bool {
        use gt_types::DataCategory;
        self.spatial_index.points().all(|sp| {
            let Some(file) = sp.file_index.get(files) else {
                return false;
            };
            let Some(track) = sp.track_index.get(&file.tracks) else {
                return false;
            };
            let len = match sp.category {
                DataCategory::Tpv => track.points.len(),
                DataCategory::CustomMarker => track.custom_markers.len(),
                DataCategory::GeneratedMarker => track.generated_markers.len(),
                DataCategory::EventMarker => track.event_markers.len(),
                // These categories are never inserted into the spatial index.
                DataCategory::Track | DataCategory::SatelliteReport => return true,
            };
            sp.point_index.as_usize() < len
        })
    }

    pub fn presentation_input(
        &self,
        ui: &egui::Ui,
        sticky: Option<MapElementRef>,
    ) -> MapPresentationInput {
        let ctx = ui.ctx();
        let map_rect = ui.max_rect().intersect(ui.clip_rect());
        let control_areas = [
            egui::Id::unique(LAYER_TOGGLE_AREA_ID),
            egui::Id::unique(DISPLAY_TOGGLE_BUTTON_AREA_ID),
            egui::Id::unique(DISPLAY_TOGGLE_POPUP_AREA_ID),
            egui::Id::unique(DISAMBIGUATION_POPUP_ID),
        ];
        let owns_area = |layer: egui::LayerId| {
            control_areas.contains(&layer.id)
                || self.context_menu_area == Some(layer.id)
                || sticky
                    .is_some_and(|point| layer.id == egui::Id::unique((PINNED_POPUP_ID, point)))
        };
        let owns_position = |pos| {
            ctx.layer_id_at(pos).is_some_and(|layer| {
                owns_area(layer) || (layer == ui.layer_id() && map_rect.contains(pos))
            })
        };
        let owns_widget = |id| {
            ctx.read_response(id).is_some_and(|response| {
                owns_area(response.layer_id)
                    || (response.layer_id == ui.layer_id()
                        && map_rect.intersects(response.interact_rect))
            })
        };
        let focused = ctx.memory(|memory| memory.focused());
        let (escape, focused_activation, press_origin, scroll_position) = ui.input(|input| {
            let activation = input.key_pressed(egui::Key::Enter)
                || input.key_pressed(egui::Key::Space)
                || focused.is_some_and(|id| {
                    input.has_accesskit_action_request(id, egui::accesskit::Action::Click)
                });
            let scroll = input.smooth_scroll_delta() != egui::Vec2::ZERO
                || input.events.iter().any(|event| {
                    matches!(event, egui::Event::MouseWheel { .. } | egui::Event::Zoom(_))
                })
                || input.multi_touch().is_some();
            (
                input.key_pressed(egui::Key::Escape),
                activation,
                input.pointer.press_origin(),
                input.pointer.interact_pos().filter(|_| scroll),
            )
        });
        let (dragged, widget_interactions) = ctx.interaction_snapshot(|snapshot| {
            (
                snapshot.dragged,
                [
                    snapshot.clicked,
                    snapshot.drag_stopped,
                    snapshot.long_touched,
                ],
            )
        });
        if escape
            || (focused_activation && focused.is_some_and(owns_widget))
            || scroll_position.is_some_and(owns_position)
            || widget_interactions.into_iter().flatten().any(owns_widget)
        {
            MapPresentationInput::FrameInteraction
        } else if dragged.map_or_else(|| press_origin.is_some_and(owns_position), owns_widget) {
            MapPresentationInput::PointerCapture
        } else {
            MapPresentationInput::Ready
        }
    }

    pub fn draw(&mut self, ui: &mut egui::Ui, mut ctx: MapDrawContext<'_>) -> MapFrameOutcome {
        let now = ui.ctx().input(|i| i.time);
        let reduce_motion = ui.style().animation_time <= 0.0;
        self.advance_camera_before_input(ui, &ctx, now, reduce_motion);
        let camera_before_input = MapCameraSnapshot::of(&self.map_memory);

        // Read before the click below can open or close either of them: the
        // hover labels state the popups the frame was drawn under.
        let popups = OpenPopups {
            disambiguation: self.disambiguation_is_open(),
            egui_popup_was_open_last_frame: self.an_egui_popup_was_open_last_frame,
        };
        ctx.suppress_overlapping_hover_labels(popups.disambiguation, self.hover_candidates);

        let map_center = self
            .map_memory
            .detached()
            .unwrap_or_else(default_map_center);
        let plan = self.collect_viewport_points(ui.max_rect(), map_center, &ctx);
        let highlight = ctx.highlight.resolve(plan.presence());
        let animation = self.tick_animations(ui, &ctx, &highlight, now);
        let (map_response, drawn_time_range) =
            self.show_map(ui, &ctx, &plan, &highlight, animation, popups);
        if self.camera_transition.is_active()
            && MapCameraSnapshot::of(&self.map_memory) != camera_before_input
        {
            self.abort_camera_transition();
        }
        let response_camera = self.map_memory.clone();
        ctx.log_hover.glyph = self.hovered_log_glyph.take();
        *ctx.clicked_log_glyph = None;

        let map_rect = map_response.rect;
        // The mask is copied, so the display toggle below changes it only for
        // the next frame.
        let scope = plan.presence();
        let hover = self.detect_hover(ui, &map_response, map_center, &plan);
        let transform = self.map_transform(map_rect, map_center);
        self.log_jump_indicator.draw(
            ui,
            &transform,
            IndicatorFrame {
                map_rect,
                now,
                reduce_motion,
                view_moving: self.camera_transition.is_active(),
            },
        );
        let callouts = gt_callout::renderer::draw_callouts(
            ui,
            &mut self.callout_renderer,
            CalloutScope {
                pane: CalloutPane::Map,
                callouts: ctx.callouts,
                files: ctx.files.files(),
                visibility: ctx.visibility,
                filter: ctx.filter,
            },
            CalloutFrame {
                canvas_rect: map_rect,
                now,
                reduce_motion,
                view_moving: self.camera_transition.is_active(),
                outside: OutsideTarget::EdgePointer,
            },
            &callout_renderer::overlay_control_rects(ui),
            |callout| callout_renderer::focus_target_of(callout, ctx.files.files(), &transform),
        );
        let dismiss_targets: Vec<DismissTarget> = callouts
            .iter()
            .filter_map(CalloutDrawing::dismiss_target)
            .collect();
        if let Some(pointer) = ui.input(|input| input.pointer.hover_pos())
            && gt_callout::renderer::dismiss_target_at(dismiss_targets.iter().copied(), pointer)
                .is_some()
        {
            ctx.highlight.suppress_hover_labels = true;
        }
        callout_renderer::paint_edge_markers(ui, map_rect, &callouts);
        self.show_hover_labels(ui, &ctx, self.hover_candidates, hover, popups);

        let reference_document = self.show_overlay_controls(ui, map_rect, &mut ctx);

        let mut camera_request_applied = if map_response.clicked_by(PointerButton::Middle)
            && ui.input(|input| input.modifiers.is_none())
            && let Some(bbox) = ctx.visible_bounding_box()
        {
            self.fit_to_bounds(map_rect, bbox, now, reduce_motion);
            true
        } else {
            false
        };

        let selection = self.click_selection(ctx.highlight);
        let classified = self.primary_click.classify(
            ui,
            &map_response,
            MapClickContext {
                candidates: hover,
                log_glyph: ctx.log_hover.glyph.as_ref(),
                double_click: self.controls.double_click,
                selection,
                camera: &response_camera,
                dismiss_targets: &dismiss_targets,
            },
        );
        if let Some(glyph) = classified.confirmed_log
            && ctx.display_mask.is_visible(DisplayCategory::LogMatches)
        {
            *ctx.clicked_log_glyph = Self::present_log_glyph(glyph, &ctx, &plan);
        }
        let clicked = matches!(classified.gesture, MapClickGesture::Single(_));
        let mut dismissed_callout = None;
        let just_opened_disambig = match classified.gesture {
            MapClickGesture::DismissCallout(id) => {
                dismissed_callout = Some(id);
                false
            }
            MapClickGesture::Double { position, restore } => {
                self.restore_click_selection(restore, ctx.highlight, scope);
                camera_request_applied |= self.apply_double_click_navigation(
                    map_rect,
                    position,
                    &response_camera,
                    &ctx,
                    now,
                    reduce_motion,
                );
                self.disambiguation_is_open()
            }
            MapClickGesture::Single(click) => self.apply_click(click, &mut ctx, &plan),
            MapClickGesture::None => false,
        };
        if camera_request_applied && self.camera_transition.is_active() {
            request_animation_frame(ui);
        }
        let bounds_camera = self
            .camera_transition
            .target_pose()
            .map(CameraPose::to_map_memory);
        self.last_viewport_bounds =
            (map_rect.is_finite() && map_rect.intersect(ui.clip_rect()).is_positive()).then(|| {
                viewport::compute_viewport_bounds(
                    bounds_camera.as_ref().unwrap_or(&response_camera),
                    map_rect,
                )
            });
        self.show_disambiguation_popup(ui, &mut ctx, scope, just_opened_disambig, &map_response);

        let mut action = self.show_context_menu(&map_response, &ctx, hover.primary());
        let dismiss_point = ui.input(|input| input.key_pressed(egui::Key::Escape));
        if dismiss_point {
            ctx.highlight.clear_sticky();
        }
        if let Some(request) = self.show_pinned_popup(ui, &mut ctx, scope) {
            action = Some(MapAction::ShowSkyTrails(request));
        }
        if let Some(document) = reference_document {
            action = Some(MapAction::OpenReferenceDocument(document));
        }

        if clicked {
            let selection = self.click_selection(ctx.highlight);
            self.primary_click.record_selection(selection);
        }
        ctx.highlight.hover = hover.primary().map(HighlightScope::Point);
        self.hover_candidates = hover;
        self.an_egui_popup_was_open_last_frame = ui.ctx().any_popup_open();

        let interaction = if camera_request_applied
            || MapCameraSnapshot::of(&self.map_memory) != camera_before_input
        {
            MapFrameInteraction::NavigateCamera
        } else if dismiss_point {
            MapFrameInteraction::DismissPoint
        } else {
            MapFrameInteraction::None
        };
        MapFrameOutcome {
            action,
            interaction,
            dismissed_callout,
            drawn_time_range,
        }
    }

    fn advance_camera_before_input(
        &mut self,
        ui: &egui::Ui,
        ctx: &MapDrawContext<'_>,
        now: f64,
        reduce_motion: bool,
    ) {
        if self.camera_transition.is_active()
            && !matches!(
                self.presentation_input(ui, ctx.highlight.sticky()),
                MapPresentationInput::Ready
            )
        {
            self.abort_camera_transition();
        }
        self.apply_camera_requests(ui, ctx, now, reduce_motion);
        self.adopt_new_files(ui, ctx, now, reduce_motion);
        self.apply_presentation_camera(ui, ctx, now, reduce_motion);
        match self
            .camera_transition
            .tick(now, reduce_motion, &mut self.map_memory)
        {
            TickOutcome::Running => request_animation_frame(ui),
            TickOutcome::Settled => ui.ctx().request_repaint(),
            TickOutcome::Idle => {}
        }
    }

    fn apply_double_click_navigation(
        &mut self,
        map_rect: egui::Rect,
        pointer: egui::Pos2,
        response_camera: &MapMemory,
        ctx: &MapDrawContext<'_>,
        now: f64,
        reduce_motion: bool,
    ) -> bool {
        match self.controls.double_click {
            DoubleClickBehavior::FitVisible => {
                let Some(bbox) = ctx.visible_bounding_box() else {
                    return false;
                };
                self.fit_to_bounds(map_rect, bbox, now, reduce_motion);
                true
            }
            DoubleClickBehavior::None => false,
            DoubleClickBehavior::ZoomAndCenter => {
                let projector = Projector::new(
                    map_rect,
                    &MercatorProjection,
                    response_camera,
                    default_map_center(),
                );
                let center = projector.unproject(pointer.to_vec2());
                let zoom = (response_camera.zoom() + DOUBLE_CLICK_ZOOM_INCREMENT).min(MAX_MAP_ZOOM);
                self.transition_camera_to(
                    CameraPose { center, zoom },
                    map_rect,
                    now,
                    reduce_motion,
                );
                true
            }
        }
    }

    /// Apply the caller's camera requests: an explicit center, a position for
    /// the sticky window, and a fit around everything visible.
    fn apply_camera_requests(
        &mut self,
        ui: &egui::Ui,
        ctx: &MapDrawContext<'_>,
        now: f64,
        reduce_motion: bool,
    ) {
        if let Some((lat, lon)) = ctx.center_request {
            let target = CameraPose {
                center: walkers::lat_lon(lat, lon),
                zoom: self.target_or_current_zoom(),
            };
            self.transition_camera_to(target, ui.max_rect(), now, reduce_motion);
        }
        if let Some((latitude, longitude)) = ctx.log_jump_request {
            let target = CameraPose {
                center: walkers::lat_lon(
                    latitude.clamped_to_the_mercator_limit().as_degrees(),
                    longitude.as_degrees(),
                ),
                zoom: self.target_or_current_zoom(),
            };
            self.transition_camera_to(target, ui.max_rect(), now, reduce_motion);
            self.log_jump_indicator
                .request(mercator::normalize(latitude, longitude));
        }
        if let Some(pos) = ctx.sticky_pos_override {
            self.sticky_pos = pos;
        }
        if ctx.zoom_to_visible
            && let Some(bbox) = ctx.visible_bounding_box()
        {
            self.fit_to_bounds(ui.max_rect(), bbox, now, reduce_motion);
        }
        if let Some(bbox) = ctx.frame_bounds {
            self.fit_to_bounds(ui.max_rect(), bbox, now, reduce_motion);
        }
        if let Some(target) = &ctx.reveal_query_matches
            && let Some(bbox) = ctx.reveal_bounding_box(target)
        {
            self.fit_to_bounds(ui.max_rect(), bbox, now, reduce_motion);
        }
    }

    fn apply_presentation_camera(
        &mut self,
        ui: &egui::Ui,
        ctx: &MapDrawContext<'_>,
        now: f64,
        reduce_motion: bool,
    ) {
        match ctx.presentation_camera {
            Some(PresentationCamera::Center {
                latitude,
                longitude,
            }) => {
                let target = CameraPose {
                    center: walkers::lat_lon(
                        latitude.clamped_to_the_mercator_limit().as_degrees(),
                        longitude.as_degrees(),
                    ),
                    zoom: self.target_or_current_zoom(),
                };
                self.transition_camera_to(target, ui.max_rect(), now, reduce_motion);
            }
            Some(PresentationCamera::TrackRange(bounds)) => {
                self.fit_to_bounds(ui.max_rect(), bounds, now, reduce_motion);
            }
            None => {}
        }
    }

    fn abort_camera_transition(&mut self) {
        self.camera_transition.abort();
        self.log_jump_indicator.cancel_pending();
    }

    fn transition_camera_to(
        &mut self,
        target: CameraPose,
        viewport: egui::Rect,
        now: f64,
        reduce_motion: bool,
    ) {
        self.log_jump_indicator.cancel_pending();
        let start = CameraPose::from_memory(&self.map_memory, default_map_center());
        self.camera_transition.start_or_snap(
            &mut self.map_memory,
            TransitionRequest {
                start,
                target,
                viewport,
                now,
                reduce_motion,
            },
        );
    }

    /// Frame `bounds`, keeping what the projection could not show for
    /// [`NavMap::take_fit_notice`].
    fn fit_to_bounds(
        &mut self,
        viewport: egui::Rect,
        bounds: GeoBounds,
        now: f64,
        reduce_motion: bool,
    ) {
        let fit = viewport::compute_fit_target(viewport, bounds);
        self.fit_notice = fit.outcome.notice();
        self.transition_camera_to(
            CameraPose {
                center: fit.center,
                zoom: fit.zoom,
            },
            viewport,
            now,
            reduce_motion,
        );
    }

    fn snap_fit_to_bounds(&mut self, viewport: egui::Rect, bounds: GeoBounds) {
        self.log_jump_indicator.cancel_pending();
        let fit = viewport::compute_fit_target(viewport, bounds);
        self.fit_notice = fit.outcome.notice();
        self.camera_transition.snap(
            &mut self.map_memory,
            CameraPose {
                center: fit.center,
                zoom: fit.zoom,
            },
            false,
        );
    }

    fn target_or_current_zoom(&self) -> f64 {
        self.camera_transition
            .target_pose()
            .map_or_else(|| self.map_memory.zoom(), |pose| pose.zoom)
    }

    /// The buttons that dismiss the callouts on the map, as the last frame
    /// drew them.
    pub fn callout_dismiss_rects(&self) -> &[egui::Rect] {
        self.callout_renderer.dismiss_rects()
    }

    /// What the last fit could not put on the map, cleared as it is taken.
    /// The caller shows it once per fit, not once per frame.
    pub fn take_fit_notice(&mut self) -> Option<String> {
        self.fit_notice.take()
    }

    /// Frame newly loaded files, start the load-highlight pulse, and rebuild
    /// the spatial index around them.
    ///
    /// The automatic fit uses each file's current visibility.
    fn adopt_new_files(
        &mut self,
        ui: &egui::Ui,
        ctx: &MapDrawContext<'_>,
        now: f64,
        reduce_motion: bool,
    ) {
        if ctx.files.files().len() <= self.last_file_count {
            return;
        }
        self.primary_click = PrimaryClickState::default();
        self.new_file_boundary = self.last_file_count;
        let had_tracks = self.last_file_count > 0;
        self.last_file_count = ctx.files.files().len();
        // Only blink when adding to existing content.
        if had_tracks {
            self.blink.trigger(now);
        }
        if !matches!(
            ctx.presentation_camera,
            Some(PresentationCamera::TrackRange(_))
        ) && let Some(bbox) = ctx.visible_bounding_box()
        {
            if had_tracks {
                self.fit_to_bounds(ui.max_rect(), bbox, now, reduce_motion);
            } else {
                self.snap_fit_to_bounds(ui.max_rect(), bbox);
            }
        }
        self.spatial_index = SpatialIndex::build(ctx.files.files());
    }

    /// Advance the blink pulse, the hover-focus fade, and the query-match
    /// reveal, requesting another frame while any of them is running.
    ///
    /// The fade reads the previous frame's highlight, which is what the
    /// renderers will see this frame.
    fn tick_animations(
        &mut self,
        ui: &egui::Ui,
        ctx: &MapDrawContext<'_>,
        highlight: &ResolvedMapHighlight<'_>,
        now: f64,
    ) -> FrameAnimation {
        let blink_alpha = self.blink.tick(now);
        if self.blink.is_active() {
            request_animation_frame(ui);
        }
        let hover_fade = if ctx.highlight.fading_enabled {
            let step =
                self.hover_fade
                    .tick(now, highlight.hover_is_active(), highlight.focused_track());
            if let Some(delay) = step.repaint_after {
                ui.ctx().request_repaint_after(delay);
            }
            step.progress
        } else {
            0.0
        };
        if ctx.reveal_query_matches.is_some() {
            self.match_reveal.restart(now);
        }
        self.match_reveal
            .start_reveal_for_new_run(ctx.query_matches, now);
        let match_reveal = self.match_reveal.tick(now);
        if self.match_reveal.is_active() {
            request_animation_frame(ui);
        }
        FrameAnimation {
            blink_alpha,
            hover_fade,
            match_reveal,
        }
    }

    /// Whether the disambiguation popup is holding candidates for a pick.
    pub fn disambiguation_is_open(&self) -> bool {
        self.disambiguation_candidates.primary().is_some()
    }

    /// Derive this frame's per-track drawing decisions and gather the points
    /// inside the viewport.
    ///
    /// Runs before the map widget takes its rect, so it works from the rect
    /// the layout is about to hand out.
    fn collect_viewport_points<'a>(
        &mut self,
        map_rect: egui::Rect,
        map_center: walkers::Position,
        ctx: &MapDrawContext<'a>,
    ) -> viewport::MapFramePlan<'a> {
        let projector =
            walkers::Projector::new(map_rect, &MercatorProjection, &self.map_memory, map_center);
        let transform = MercTransform::new(&projector, &self.map_memory, map_rect.center());
        let plan = viewport::MapFramePlan::compute(
            viewport::MapFrameInputs::new(
                ctx.files.files(),
                ctx.visibility,
                ctx.filter,
                ctx.query_matches,
                ctx.generated_marker_visibility,
                ctx.event_marker_visibility,
                *ctx.display_mask,
            ),
            self.map_memory.zoom(),
        );
        viewport::collect_visible_points(
            &mut self.visible_points,
            &self.spatial_index,
            &plan,
            &transform,
            map_rect,
        );
        plan
    }

    /// Whether the pointer went down on the button that dismisses a callout.
    ///
    /// A press on the button keeps the camera where it is and pins no point.
    fn press_started_on_a_dismiss_button(&self, ui: &egui::Ui) -> bool {
        let Some(origin) = ui.input(|input| input.pointer.press_origin()) else {
            return false;
        };
        self.callout_renderer
            .dismiss_rects()
            .iter()
            .any(|rect| rect.contains(origin))
    }

    /// Build the base tile layer plus every enabled overlay plugin, then hand
    /// the map to the UI.
    ///
    /// A masked display category skips its whole plugin - the mask is the
    /// render-side AND on top of the per-track tree visibility the renderers
    /// already consume. For the markers the mask acts through the
    /// collection pass: [`viewport::collect_visible_points`] fills a marker
    /// buffer only for a displayed category, and a renderer with no buffer is
    /// never attached.
    fn show_map(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &MapDrawContext<'_>,
        plan: &viewport::MapFramePlan<'_>,
        highlight: &ResolvedMapHighlight<'_>,
        animation: FrameAnimation,
        popups: OpenPopups,
    ) -> (egui::Response, Option<TimeRange>) {
        let mut drawn_time_range: Option<TimeRange> = None;
        let press_on_a_dismiss_button = self.press_started_on_a_dismiss_button(ui);
        let panning = !press_on_a_dismiss_button;
        let use_mapbox_tiles = self.layer == MapLayer::Satellite && self.mapbox_tiles.is_some();
        let tiles: Option<&mut dyn Tiles> = if let Some(tiles) = self.test_tiles.as_mut() {
            Some(tiles)
        } else if use_mapbox_tiles {
            self.mapbox_tiles
                .as_mut()
                .map(|tiles| -> &mut dyn Tiles { tiles.as_mut() })
        } else {
            self.osm_tiles
                .as_mut()
                .map(|tiles| -> &mut dyn Tiles { tiles })
        };
        ui.input(|input| self.pointer_source.update(input));
        let drag_pan_buttons = if press_on_a_dismiss_button {
            DragPanButtons::empty()
        } else {
            self.controls
                .drag_pan
                .effective_buttons(self.pointer_source)
        };
        let mut map = Map::new(tiles, &mut self.map_memory, default_map_center())
            .zoom_gesture(true)
            .zoom_speed(MAP_ZOOM_SPEED)
            .zoom_with_ctrl(self.controls.scroll == ScrollBehavior::Pan)
            .drag_pan_buttons(drag_pan_buttons)
            .panning(panning)
            .double_click_to_zoom(false)
            .double_click_to_zoom_out(false);
        // The overlays go on first so every track renderer draws over them,
        // and the global TEC grid goes under the interference cells.
        if ctx.display_mask.is_visible(DisplayCategory::TecHeatmap)
            && let Some(snapshot) = ctx.tec.snapshot
        {
            map = map.with_plugin(tec_renderer::TecHeatmapRenderer::new(
                snapshot,
                self.tec_heatmap_opacity_percent,
                &self.hover_label_stack,
            ));
        }
        if ctx.jamming_dataset.is_none() {
            self.jamming_cache.clear();
        }
        if ctx.display_mask.is_visible(DisplayCategory::JammingHexes)
            && let Some(dataset) = ctx.jamming_dataset
        {
            let geometry = self.jamming_cache.geometry_for(dataset);
            map = map.with_plugin(jamming_renderer::JammingRenderer::new(
                geometry,
                &self.hover_label_stack,
            ));
        }
        map = map.with_plugin(
            TrackLayers::builder()
                .files(ctx.files.files())
                .plan(plan)
                .highlight(highlight)
                .filter(ctx.filter)
                .tpv_by_track(self.visible_points.tpv_by_track())
                .new_file_boundary(self.new_file_boundary)
                .blink_alpha(animation.blink_alpha)
                .hover_fade_alpha(animation.hover_fade)
                .match_reveal(animation.match_reveal)
                .maybe_query_matches(ctx.query_matches)
                .display_query_highlights(
                    ctx.display_mask
                        .is_visible(DisplayCategory::QueryHighlights),
                )
                .sky_glyph_variant(*ctx.sky_glyph_variant)
                .maybe_icon_meshes(self.icon_meshes.as_ref())
                .sat_label_scratch(&mut self.sat_label_scratch)
                .sky_glyph_scratch(&mut self.sky_glyph_scratch)
                .tpv_icon_scratch(&mut self.tpv_icon_scratch)
                .endpoint_flags(&mut self.endpoint_flags)
                .drawn_time_range(&mut drawn_time_range)
                .build(),
        );
        if ctx.display_mask.is_visible(DisplayCategory::SnappedTracks)
            && let Some(snapped) = ctx.snapped_tracks
            && !snapped.is_empty()
        {
            map = map.with_plugin(SnappedTrackRenderer::new(snapped, plan, popups));
        }
        // Between the track line and the markers: a hexagon must not cover a
        // pin, and must be legible over the line it sits on. This renderer
        // also draws the ring at the viewer's hovered row, which has a
        // position even where the filters selected no line of its log.
        if ctx.log_matches.is_empty() {
            self.log_match_cluster_cache.clear();
        }
        if ctx.display_mask.is_visible(DisplayCategory::LogMatches)
            && (!ctx.log_matches.is_empty() || ctx.log_hover.row_placement.is_some())
        {
            map = map.with_plugin(
                log_match_renderer::LogMatchRenderer::builder()
                    .matches(ctx.log_matches)
                    .plan(plan)
                    .files(ctx.files.files())
                    .filter(ctx.filter)
                    .maybe_icon_meshes(self.icon_meshes.as_ref())
                    .dark_mode(ui.visuals().dark_mode)
                    .hover_labels(&self.hover_label_stack)
                    .maybe_hovered_row_placement(ctx.log_hover.row_placement)
                    .hovered_glyph(&self.hovered_log_glyph)
                    .cluster_cache(&mut self.log_match_cluster_cache)
                    .build(),
            );
        }
        if let Some(custom) = self.visible_points.custom() {
            map = map.with_plugin(MarkerRenderer::new(
                plan,
                highlight,
                custom,
                self.icon_meshes.as_ref(),
            ));
        }
        if let Some(generated) = self.visible_points.generated() {
            map = map.with_plugin(
                GeneratedMarkerRenderer::builder()
                    .plan(plan)
                    .highlight(highlight)
                    .visible_generated(generated)
                    .maybe_icon_meshes(self.icon_meshes.as_ref())
                    .build(),
            );
        }
        if let Some(event) = self.visible_points.event() {
            map = map.with_plugin(EventMarkerRenderer::new(
                plan,
                highlight,
                event,
                self.icon_meshes.as_ref(),
            ));
        }
        let response = ui.add(map);
        (response, drawn_time_range)
    }

    /// The transform that projects the map's points onto the screen.
    fn map_transform(&self, map_rect: egui::Rect, map_center: walkers::Position) -> MercTransform {
        let projector =
            walkers::Projector::new(map_rect, &MercatorProjection, &self.map_memory, map_center);
        MercTransform::new(&projector, &self.map_memory, map_rect.center())
    }

    /// The nearest visible element per category group within the hover
    /// threshold of the cursor.
    fn detect_hover(
        &self,
        ui: &egui::Ui,
        map_response: &egui::Response,
        map_center: walkers::Position,
        plan: &viewport::MapFramePlan<'_>,
    ) -> HoverCandidates {
        if !map_response.hovered() {
            return HoverCandidates::default();
        }
        let Some(screen_pos) = ui.input(|i| i.pointer.hover_pos()) else {
            return HoverCandidates::default();
        };
        // Recomputed from the rect the map actually took, so hit-testing lands
        // on what was drawn.
        let transform = self.map_transform(map_response.rect, map_center);
        let cursor_merc = [
            transform.merc_x_from_screen(screen_pos.x),
            transform.merc_y_from_screen(screen_pos.y),
        ];
        let px_per_merc = MapScale::from_zoom(self.map_memory.zoom()).px_per_merc();
        let threshold_merc_sq = (HOVER_RADIUS_PX / px_per_merc).powi(2);
        self.nearest_hover_candidates(cursor_merc, threshold_merc_sq, plan)
    }

    /// The nearest visible element per category slot within `threshold_merc_sq`
    /// of `cursor_merc`.
    ///
    /// Each slot takes its candidates from one tree alone: the fix tree fills
    /// the fix slot, the marker tree the three marker slots. The walk over one
    /// tree follows the walk over the other, each nearest-first.
    fn nearest_hover_candidates(
        &self,
        cursor_merc: [f64; 2],
        threshold_merc_sq: f64,
        plan: &viewport::MapFramePlan<'_>,
    ) -> HoverCandidates {
        let mut hover = HoverCandidates::default();
        let within_threshold =
            |sp: &&SpatialPoint| sp.distance_2(&cursor_merc) <= threshold_merc_sq;
        let fixes = self
            .spatial_index
            .fixes
            .nearest_neighbor_iter(cursor_merc)
            .take_while(within_threshold);
        let markers = self
            .spatial_index
            .markers
            .nearest_neighbor_iter(cursor_merc)
            .take_while(within_threshold);
        for sp in fixes.chain(markers) {
            let Some(present) = plan.resolve_spatial(sp) else {
                continue;
            };
            hover.keep_nearest(present);
            if hover.every_category_filled() {
                break;
            }
        }
        hover
    }

    /// Draw the label of everything under the pointer, stacked there with the
    /// topmost map layer's first.
    ///
    /// The overlay plugins pushed theirs while they drew. The recorded
    /// element's own label joins them here, once the hit test has run.
    fn show_hover_labels(
        &self,
        ui: &egui::Ui,
        ctx: &MapDrawContext<'_>,
        previous_hover: HoverCandidates,
        hover: HoverCandidates,
        popups: OpenPopups,
    ) {
        if let Some(label) =
            hover_labels::recorded_element_label(ctx.highlight, previous_hover, hover, popups)
        {
            self.hover_label_stack
                .push(HoverLabelEntry::RecordedElement(label));
        }
        self.hover_label_stack
            .show_at_the_pointer(ui, ctx.hover_label_sources(), popups);
    }

    /// The map's floating controls: the tile layer picker with the display
    /// toggle stacked above it in the bottom-right corner, and the environment
    /// warning indicator in the top-right one.
    ///
    /// Returns the reference document a link in the indicator's popup
    /// requested.
    fn show_overlay_controls(
        &mut self,
        ui: &egui::Ui,
        map_rect: egui::Rect,
        ctx: &mut MapDrawContext<'_>,
    ) -> Option<ReferenceDocument> {
        let layer_toggle = Area::new(egui::Id::unique(LAYER_TOGGLE_AREA_ID))
            .fixed_pos(egui::pos2(map_rect.right() - 8.0, map_rect.bottom() - 8.0))
            .pivot(egui::Align2::RIGHT_BOTTOM)
            .show(ui.ctx(), |ui| {
                Frame::popup(ui.style()).show(ui, |ui| {
                    self.show_layer_selector(ui, SatelliteLayerAccess::WithoutToken);
                });
            });

        // The counts closure only runs while the popup is open, and the cache
        // skips the full point walk when its inputs are unchanged frame to frame.
        let counts_cache = &mut self.display_counts_cache;
        let tec_nodes = ctx
            .tec
            .snapshot
            .as_ref()
            .map_or(0, TecHeatmapSnapshot::node_count);
        display_toggle::show_display_toggle(
            ui,
            layer_toggle.response.rect,
            &mut self.display_toggle,
            ctx.display_mask,
            ctx.sky_glyph_variant,
            display_toggle::LayerRows {
                interference: display_toggle::InterferenceRow {
                    day: ctx.day_selection,
                    empty_reason: ctx.empty_reason,
                },
                tec: display_toggle::TecRow {
                    instant: ctx.tec.instant,
                    opacity_percent: &mut self.tec_heatmap_opacity_percent,
                    empty_reason: ctx.tec.empty_reason,
                },
            },
            || {
                counts_cache
                    .get(
                        ctx.files,
                        ctx.visibility,
                        ctx.filter,
                        ctx.event_marker_visibility,
                        ctx.generated_marker_visibility,
                        ctx.query_matches,
                        display_counts::SuppliedCounts {
                            snapped_tracks: ctx.snapped_tracks,
                            jamming_cells: ctx.jamming_dataset.map_or(0, JamDataset::len),
                            tec_nodes,
                            log_matches: Some(ctx.log_matches),
                        },
                    )
                    .including_map_presentation(ctx.highlight.presented_match)
            },
        );

        space_weather_indicator::show_space_weather_warning(
            ui,
            map_rect,
            &mut self.space_weather_indicator,
            ctx.space_weather,
        )
    }

    fn click_selection(&self, highlight: &MapHighlight) -> ClickSelection {
        ClickSelection {
            pin: Some(highlight.pin_selection()),
            sticky_pos: self.sticky_pos,
            candidates: self.disambiguation_candidates,
            disambiguation_pos: self.disambiguation_pos,
        }
    }

    pub fn pin_rollback_revision(&self, highlight: &MapHighlight) -> Option<PinRevision> {
        self.primary_click
            .pin_rollback_revision(self.click_selection(highlight), &self.map_memory)
    }

    pub fn discard_pin_rollback(&mut self, revision: PinRevision) {
        self.primary_click.discard_pin_rollback(revision);
    }

    fn restore_click_selection(
        &mut self,
        selection: ClickSelection,
        highlight: &mut MapHighlight,
        scope: MapPresence<'_>,
    ) {
        if let Some(pin) = selection.pin {
            highlight.restore_pin(pin, scope);
        } else {
            highlight.clear_sticky();
        }
        self.sticky_pos = selection.sticky_pos;
        self.disambiguation_candidates = selection.candidates.retaining_present(scope);
        self.disambiguation_pos = selection.disambiguation_pos;
    }

    fn apply_click(
        &mut self,
        PrimaryMapClick {
            position,
            candidates,
        }: PrimaryMapClick,
        ctx: &mut MapDrawContext<'_>,
        plan: &viewport::MapFramePlan<'_>,
    ) -> bool {
        let scope = plan.presence();
        let present = candidates.retaining_present(scope);
        if candidates.primary().is_some() && present.primary().is_none() {
            return false;
        }
        if present.is_ambiguous() {
            self.disambiguation_candidates = present;
            self.disambiguation_pos = position;
            return true;
        }
        self.disambiguation_candidates = HoverCandidates::default();
        if let Some(point_ref) = present.primary() {
            if ctx.highlight.toggle_sticky_if_drawn(scope, point_ref) {
                self.sticky_pos = position;
            }
        } else {
            ctx.highlight.clear_sticky();
        }
        false
    }

    fn present_log_glyph(
        mut glyph: LogMatchGlyph,
        ctx: &MapDrawContext<'_>,
        plan: &viewport::MapFramePlan<'_>,
    ) -> Option<LogMatchGlyph> {
        let scope = LogMatchScope::from_prepared(ctx.files.files(), ctx.filter, |track| {
            plan.prepared_track(track).map(|prepared| prepared.scope())
        });
        let present_entries: BTreeSet<_> = ctx
            .log_matches
            .layers()
            .iter()
            .filter(|layer| layer.log.id == glyph.log)
            .flat_map(|layer| scope.matches(layer))
            .map(|entry| entry.entry_index)
            .collect();
        glyph
            .entry_indices
            .retain(|entry| present_entries.contains(entry));
        (!glyph.entry_indices.is_empty()).then_some(glyph)
    }

    /// The popup that follows a click landing on several element types at
    /// once, one row per candidate. Picking a row, clicking outside it, or
    /// Escape closes it.
    fn show_disambiguation_popup(
        &mut self,
        ui: &egui::Ui,
        ctx: &mut MapDrawContext<'_>,
        scope: MapPresence<'_>,
        just_opened: bool,
        map_response: &egui::Response,
    ) {
        let candidates = self.disambiguation_candidates;
        if candidates.primary().is_none() {
            return;
        }
        let popup_pos = self.disambiguation_pos;
        let area_resp = Area::new(egui::Id::unique(DISAMBIGUATION_POPUP_ID))
            .fixed_pos(popup_pos)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(160.0);
                    for candidate in candidates.iter() {
                        if hover_labels::draw_disambig_row(
                            ui,
                            candidate,
                            ctx.files.files(),
                            ctx.highlight.is_sticky(candidate),
                        )
                        .clicked()
                        {
                            if ctx.highlight.toggle_sticky_if_drawn(scope, candidate) {
                                self.sticky_pos = popup_pos;
                            }
                            self.disambiguation_candidates = HoverCandidates::default();
                        }
                    }
                });
            });
        let dismissal = DisambiguationDismissal {
            just_opened,
            clicked_elsewhere: area_resp.response.clicked_elsewhere()
                && !map_response.clicked_by(PointerButton::Primary),
            escape_pressed: ui.ctx().input(|i| i.key_pressed(egui::Key::Escape)),
        };
        if dismissal.closes_popup() {
            self.disambiguation_candidates = HoverCandidates::default();
        }
    }

    /// The right-click menu for the element under the pointer.
    ///
    /// The element is captured on the frame the right button fires, then held
    /// for the lifetime of the menu.
    fn show_context_menu(
        &mut self,
        map_response: &egui::Response,
        ctx: &MapDrawContext<'_>,
        hover_point_ref: Option<MapElementRef>,
    ) -> Option<MapAction> {
        if map_response.secondary_clicked() {
            self.right_click_ref = hover_point_ref;
        }
        let popup = Popup::context_menu(map_response);
        self.context_menu_area = Some(popup.get_id());
        let Some(point_ref) = self.right_click_ref else {
            if popup.is_open() {
                Popup::close_id(&map_response.ctx, popup.get_id());
            }
            return None;
        };
        let mut action: Option<MapAction> = None;
        popup.show(|ui| {
            let track = point_ref.track();
            let Some(file) = track.fi.get(ctx.files.files()) else {
                ui.close();
                return;
            };
            if let Some(name) = ctx.recording_labels().display_name(track.fi) {
                ui.add(Label::new(RichText::new(name).weak()));
            }
            if file.tracks.len() > 1 {
                ui.add(Label::new(
                    RichText::new(format!("#{}", track.index.as_usize() + 1)).weak(),
                ));
            }
            ui.separator();
            if ui.button("Only show elements from this track").clicked() {
                action = Some(MapAction::ShowOnlyTrack(track));
                ui.close();
            }
            if ui.button("Only show elements from this file").clicked() {
                action = Some(MapAction::ShowOnlyFile(track.fi));
                ui.close();
            }
            ui.separator();
            if ui.button("Show sky trails…").clicked() {
                action = Some(MapAction::ShowSkyTrails(SkyTrailsRequest::whole_track(
                    track,
                )));
                ui.close();
            }
        });
        action
    }

    /// The persistent, text-selectable window for the pinned element, shown
    /// only while the map draws that element.
    ///
    /// Escape dismisses it. This is the single window shared by every map item
    /// type (TPV, satellite, markers), so handling the key here covers them all.
    ///
    /// Returns the request its header button raised, if any.
    fn show_pinned_popup(
        &self,
        ui: &egui::Ui,
        ctx: &mut MapDrawContext<'_>,
        scope: MapPresence<'_>,
    ) -> Option<SkyTrailsRequest> {
        let PinnedPopup::Drawn(sticky_ref) = ctx.highlight.pin_this_frame(scope)? else {
            return None;
        };
        show_sticky_popup(
            ui.ctx(),
            ctx.files.files(),
            ctx.recording_labels(),
            sticky_ref,
            self.sticky_pos,
            ctx.point_window_folds,
        )
    }
}

const LAYER_TOGGLE_AREA_ID: &str = "map_layer_toggle";

/// Default map center: Copenhagen.
fn default_map_center() -> walkers::Position {
    walkers::lat_lon(55.676, 12.565)
}

fn request_animation_frame(ui: &egui::Ui) {
    ui.ctx().request_repaint_after(ANIMATION_FRAME_INTERVAL);
}

/// The clicked-point window body: the deselect hint pinned to the window floor
/// as an inner bottom panel, with the plot and the satellite tables in the
/// space above it, scrolling inside it.
///
/// Returns whether the user asked to open the sky trails window at this
/// point's instant.
#[must_use]
fn show_point_window_body(
    ui: &mut egui::Ui,
    point: &gt_types::NavPoint,
    sky: &crate::tpv_renderer::SkySection<'_>,
    folds: &mut PointWindowFolds,
    recording_name: Option<&str>,
    placement: FixPlacement,
) -> bool {
    egui::Panel::bottom("sticky_point_hint").show(ui, |ui| {
        ui.add_space(4.0);
        ui.label(RichText::new("Click to deselect").small().weak());
    });
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(ui, |ui| {
            crate::tpv_renderer::show_sticky_tpv_content(
                ui,
                point,
                sky,
                folds,
                recording_name,
                placement,
            )
        })
        .inner
}

/// Returns a request to open the sky trails window when the point window's
/// header button was pressed, carrying the clicked point's instant.
#[must_use]
fn show_sticky_popup(
    ctx: &egui::Context,
    files: &[LoadedFile],
    recording_labels: RecordingLabels<'_>,
    sticky_ref: MapElementRef,
    default_pos: egui::Pos2,
    folds: &mut PointWindowFolds,
) -> Option<SkyTrailsRequest> {
    let title = match sticky_ref.resolve(files) {
        Some(ResolvedElement::Fix(point)) => point
            .tpv
            .time()
            .utc()
            .strftime(UTC_SECOND_FORMAT)
            .to_string(),
        Some(ResolvedElement::SatelliteReport { report, .. }) => report.best_time().map_or_else(
            || "Satellite report".to_string(),
            |time| time.strftime(UTC_SECOND_FORMAT).to_string(),
        ),
        Some(ResolvedElement::GeneratedMarker(marker)) => {
            marker.time.strftime(UTC_SECOND_FORMAT).to_string()
        }
        Some(ResolvedElement::EventMarker(marker)) => {
            marker.time.utc().strftime(UTC_SECOND_FORMAT).to_string()
        }
        Some(ResolvedElement::CustomMarker(marker)) => {
            marker.time.strftime(UTC_SECOND_FORMAT).to_string()
        }
        None => match sticky_ref {
            MapElementRef::Fix(_) => "GNSS fix".to_string(),
            MapElementRef::SatelliteReport(_) => "Satellite report".to_string(),
            MapElementRef::CustomMarker(_) => "Custom marker".to_string(),
            MapElementRef::GeneratedMarker(_) => "GNSS event".to_string(),
            MapElementRef::EventMarker(_) => "Event".to_string(),
        },
    };

    let window = Window::new(title)
        .id(egui::Id::unique((PINNED_POPUP_ID, sticky_ref)))
        .default_pos(default_pos)
        .collapsible(false);
    let window = if sticky_uses_point_layout(sticky_ref.category()) {
        window
            .resizable(true)
            .default_size(POINT_WINDOW_DEFAULT_SIZE)
            .min_width(POINT_WINDOW_MIN_WIDTH_PX)
            .min_height(POINT_WINDOW_MIN_HEIGHT_PX)
    } else {
        window.auto_sized()
    };
    let mut trails_request = None;
    window.show(ctx, |ui| {
        if sticky_uses_point_layout(sticky_ref.category()) {
            if let Some(fix_ref) = sticky_ref.fix()
                && let Some(track) = fix_ref.track.resolve(files)
                && let Some(point) = fix_ref.point.get(&track.points)
            {
                let sky = crate::tpv_renderer::SkySection::resolve(track, fix_ref.point);
                if show_point_window_body(
                    ui,
                    point,
                    &sky,
                    folds,
                    recording_labels.name_when_several_files_loaded(fix_ref.track.fi),
                    FixPlacement::resolve(track, fix_ref.point),
                ) {
                    trails_request = Some(SkyTrailsRequest::at_instant(
                        fix_ref.track,
                        point.tpv.time(),
                    ));
                }
            }
        } else {
            show_marker_window_body(ui, files, sticky_ref);
        }
    });
    trails_request
}

/// The marker categories' window body, in a scroll area because a label or an
/// annotation can be longer than the screen is wide and the frame around it is
/// auto-sized.
///
/// The categories [`sticky_uses_point_layout`] returns `true` for are laid out
/// by [`show_point_window_body`] instead.
fn show_marker_window_body(ui: &mut egui::Ui, files: &[LoadedFile], sticky_ref: MapElementRef) {
    egui::ScrollArea::both().show(ui, |ui| match sticky_ref {
        MapElementRef::CustomMarker(reference) => {
            if let Some(marker) = reference
                .track
                .resolve(files)
                .and_then(|track| reference.index.get(&track.custom_markers))
            {
                Grid::new("sticky_marker_grid")
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label("Label");
                        ui.add(Label::new(marker.label.as_str()).selectable(true));
                        ui.end_row();
                    });
                ui.add_space(4.0);
                ui.label(RichText::new("Click to deselect").small().weak());
            }
        }
        MapElementRef::GeneratedMarker(reference) => {
            if let Some(marker) = reference
                .track
                .resolve(files)
                .and_then(|track| reference.index.get(&track.generated_markers))
            {
                // The window title already shows the time.
                let header =
                    crate::generated_marker_renderer::generated_marker_header(&marker.kind);
                Grid::new("sticky_gen_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Event");
                    ui.add(Label::new(header).selectable(true));
                    ui.end_row();
                    ui.label("Position");
                    ui.add(
                        Label::new(format!(
                            "{:.6}, {:.6}",
                            marker.lat.as_degrees(),
                            marker.lon.as_degrees()
                        ))
                        .selectable(true),
                    );
                    ui.end_row();
                });
                if let gt_types::GeneratedMarkerKind::Slip(event) = &marker.kind {
                    ui.add_space(4.0);
                    crate::generated_marker_renderer::show_slip_table(ui, event);
                }
                ui.add_space(4.0);
                ui.label(RichText::new("Click to deselect").small().weak());
            }
        }
        MapElementRef::EventMarker(reference) => {
            if let Some(marker) = reference
                .track
                .resolve(files)
                .and_then(|track| reference.index.get(&track.event_markers))
            {
                Grid::new("sticky_event_marker_grid")
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label("Event");
                        ui.add(Label::new(marker.variant_path.as_str()).selectable(true));
                        ui.end_row();
                        if let Some(annotation) = &marker.annotation {
                            ui.label("Note");
                            ui.add(Label::new(annotation.as_str()).selectable(true));
                            ui.end_row();
                        }
                    });
                ui.add_space(4.0);
                ui.label(RichText::new("Click to deselect").small().weak());
            }
        }
        MapElementRef::Fix(_) | MapElementRef::SatelliteReport(_) => {}
    });
}

pub const SATELLITE_LAYER_NEEDS_TOKEN: &str = "Enter a Mapbox token to use the satellite layer";

const DOUBLE_CLICK_ZOOM_INCREMENT: f64 = 1.0;
const MAP_ZOOM_SPEED: f64 = 2.0;
pub(crate) const MAX_MAP_ZOOM: f64 = 26.0;

const ANIMATION_FRAME_INTERVAL: Duration = Duration::from_millis(16);

const BLINK_DURATION_SEC: f32 = 3.0;
const BLINK_PULSE_HZ: f32 = 2.0;

/// How far from the cursor the hit test takes an element as hovered.
const HOVER_RADIUS_PX: f64 = 20.0;

/// Minimum time (seconds) the cursor must hold the same focused track before
/// the fade-in begins.
const HOVER_HYSTERESIS_SEC: f64 = 0.15;
/// Fade-in rate in overlay-progress units per second (0→1 in ≈ 330 ms).
const HOVER_FADE_IN_RATE: f32 = 3.0;
/// Fade-out rate when the overlay is near-opaque (start of departure).
const HOVER_FADE_OUT_SLOW: f32 = 0.1;
/// Fade-out rate when the overlay is near-transparent (end of departure).
/// Combined with `HOVER_FADE_OUT_SLOW` the overlay stays ≈ 78 % visible
/// after 1 s and reaches zero in ≈ 2 s, a quadratic ease-in curve.
const HOVER_FADE_OUT_FAST: f32 = 1.5;

/// Opening size of the clicked-point window, wide enough for the sky plot
/// beside two columns of satellites and tall enough that a typical fix needs
/// no scrolling.
const POINT_WINDOW_DEFAULT_SIZE: [f32; 2] = [600.0, 460.0];
/// Floor for the point window, below which the plot and satellite columns stop
/// fitting side by side.
const POINT_WINDOW_MIN_WIDTH_PX: f32 = 340.0;
const POINT_WINDOW_MIN_HEIGHT_PX: f32 = 260.0;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod reference_illustration;

#[cfg(test)]
mod snapshot_tests;
