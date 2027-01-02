//! Viewport-level geometry and collection: geographic bounds of the
//! visible map, zoom-to-fit, hit-test visibility, and the per-frame
//! collection of spatial points the render plugins draw.

use std::ops::Range;

use gt_filter::GlobalFilter;
use gt_track_builder::SpatialIndex;
use gt_types::{
    DataCategory, DataCategorySet, FileIdx, FixRef, GeoBounds, Latitude, LoadedFile, LoadedTrack,
    Longitude, MercBounds, PlacedPoint, PlacedPoints, PointIdx, PoleWinding, SpatialPoint,
    TrackIdx, TrackRef, mercator,
};
use gt_ui_types::{
    DisplayCategory, DisplayMask, EligibleElementRef, EventMarkerVisibility,
    GeneratedMarkerVisibility, MapElementRef, MapEligibility, MapPresence, MapPresenceResult,
    PreparedMapEligibility, PreparedTrackEligibility, PresentElementRef, QueryMatches,
    ResolvedElement, ResolvedEligibility, SkyGlyphVariant, TrackDataVisibility, TrackMatchView,
};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use walkers::{MapMemory, MercatorProjection, Position};

use crate::sat_labels::SatelliteLabelDisplay;
use crate::tpv_renderer::{self, TrackIconFade};
use crate::track_endpoint_renderer::DrawnTrackEnds;
use crate::transform::{MapScale, MercTransform};

/// Geographic bounding box of the currently visible map viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportBounds {
    pub lat_min: f64,
    pub lat_max: f64,
    pub lon_min: f64,
    pub lon_max: f64,
}

/// Which categories [`collect_visible_points`] filled in the frame's
/// [`VisiblePoints`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct CollectedCategories {
    tpv: bool,
    custom: bool,
    generated: bool,
    event: bool,
}

impl CollectedCategories {
    fn any_marker(self) -> bool {
        self.custom || self.generated || self.event
    }
}

/// The spatial points inside the viewport, split by category, ready for
/// the render plugins. TPV fixes arrive pre-grouped per track (point
/// indices), which is the shape `TrackLayers` consumes.
///
/// A renderer cannot mistake the empty buffer of a skipped collection for a
/// viewport that holds nothing. The buffers are private, and each accessor
/// returns `Some` only for a category this frame collected.
///
/// Held across frames as reusable scratch (see [`crate::NavMap`]): [`Self::clear`]
/// empties every buffer while keeping its allocation, so a steady stream of
/// frames at similar zoom reuses the same memory.
#[derive(Default)]
pub(crate) struct VisiblePoints {
    tpv_by_track: FxHashMap<TrackRef, Vec<usize>>,
    custom: Vec<SpatialPoint>,
    generated: Vec<SpatialPoint>,
    event: Vec<SpatialPoint>,
    collected: CollectedCategories,
}

impl VisiblePoints {
    /// Empty every buffer for reuse, keeping capacity. TPV track keys are
    /// retained with emptied index lists so their inner allocations survive
    /// too. An empty list draws nothing, exactly as an absent key would.
    fn clear(&mut self) {
        for indices in self.tpv_by_track.values_mut() {
            indices.clear();
        }
        self.custom.clear();
        self.generated.clear();
        self.event.clear();
        self.collected = CollectedCategories::default();
    }

    pub(crate) fn tpv_by_track(&self) -> Option<&FxHashMap<TrackRef, Vec<usize>>> {
        self.collected.tpv.then_some(&self.tpv_by_track)
    }

    pub(crate) fn custom(&self) -> Option<&[SpatialPoint]> {
        self.collected.custom.then_some(&self.custom)
    }

    pub(crate) fn generated(&self) -> Option<&[SpatialPoint]> {
        self.collected.generated.then_some(&self.generated)
    }

    pub(crate) fn event(&self) -> Option<&[SpatialPoint]> {
        self.collected.event.then_some(&self.event)
    }

    /// Push the markers inside `viewport` whose category this frame collects.
    fn collect_markers(&mut self, tree: &rstar::RTree<SpatialPoint>, viewport: MercBounds) {
        for sp in tree.locate_in_envelope(viewport.envelope()) {
            match sp.category {
                DataCategory::CustomMarker if self.collected.custom => self.custom.push(*sp),
                DataCategory::GeneratedMarker if self.collected.generated => {
                    self.generated.push(*sp);
                }
                DataCategory::EventMarker if self.collected.event => self.event.push(*sp),
                _ => {}
            }
        }
    }

    /// Push the fixes inside `bounds`, grouped by track. A fix of a track
    /// whose icons stay hidden this frame is left out.
    fn collect_fixes(
        &mut self,
        tree: &rstar::RTree<SpatialPoint>,
        plan: &MapFramePlan<'_>,
        bounds: MercBounds,
    ) {
        for sp in tree.locate_in_envelope(bounds.envelope()) {
            // Unknown tracks default to collectable, so a stale index can only
            // cost wasted collection, never hidden data.
            if plan
                .entry(sp.track_ref())
                .is_none_or(TrackEntry::tpv_collectable)
            {
                self.tpv_by_track
                    .entry(sp.track_ref())
                    .or_default()
                    .push(sp.point_index.as_usize());
            }
        }
    }
}

/// Collect the spatial points inside the current viewport from `index` into
/// `visible`, one list per category. The buffers are cleared first, so a
/// reused [`VisiblePoints`] keeps its allocations across frames.
///
/// A category is collected only while something draws it, and each of the
/// index's two trees is queried only while its side collects: a frame that
/// displays no marker category walks no marker, and one whose zoom hides
/// every track's icons walks no fix. TPV points are gated by the frame's
/// [`MapFramePlan`]: fix icons of tracks that are disabled, filtered out,
/// TPV-layer-hidden, or classified [`TrackIconFade::AllHidden`] (the quality
/// line draws in their place) are never drawn. Marker categories are collected
/// only when at least one compiled track can draw that category and its display
/// category is enabled.
///
/// The fix query covers every fix whose icon reaches into the map rect, which
/// is the rect [`tpv_renderer::icon_cull_rect`] gives the icon pass, narrowed
/// to the bounds of the tracks whose icons draw. The marker query keeps the
/// plain map rect.
pub(crate) fn collect_visible_points(
    visible: &mut VisiblePoints,
    index: &SpatialIndex,
    plan: &MapFramePlan<'_>,
    transform: &MercTransform,
    map_rect: egui::Rect,
) {
    visible.clear();
    let collected = CollectedCategories {
        tpv: plan.entries().any(TrackEntry::tpv_collectable),
        custom: plan.collects_category(DataCategory::CustomMarker, DisplayCategory::CustomMarkers),
        generated: plan.collects_category(
            DataCategory::GeneratedMarker,
            DisplayCategory::GeneratedMarkers,
        ),
        event: plan.collects_category(DataCategory::EventMarker, DisplayCategory::EventMarkers),
    };
    visible.collected = collected;
    let viewport = transform.viewport_merc_bounds(map_rect);

    if collected.any_marker() {
        visible.collect_markers(&index.markers, viewport);
    }
    let icon_cull_bounds = transform.viewport_merc_bounds(tpv_renderer::icon_cull_rect(map_rect));

    if collected.tpv
        && let Some(union) = plan.collectable_fix_bounds
        && let Some(bounds) = union.clamped_within(icon_cull_bounds)
    {
        debug_assert!(
            bounds.x_min >= icon_cull_bounds.x_min
                && bounds.x_max <= icon_cull_bounds.x_max
                && bounds.y_min >= icon_cull_bounds.y_min
                && bounds.y_max <= icon_cull_bounds.y_max,
            "the fix query reaches outside the rect the icon pass culls against"
        );
        visible.collect_fixes(&index.fixes, plan, bounds);
    }

    debug_assert!(
        collected.tpv || visible.tpv_by_track.values().all(Vec::is_empty),
        "a fix was collected while no track draws its icons"
    );
    debug_assert!(
        (collected.custom || visible.custom.is_empty())
            && (collected.generated || visible.generated.is_empty())
            && (collected.event || visible.event.is_empty()),
        "a marker was collected while its display category is hidden"
    );
}

/// One render layer a track can contribute to in a frame plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum TrackLayer {
    Trackline,
    RealFixes,
    GhostFixes,
    SatelliteLabels,
    SkyGlyphs,
    QueryHighlights,
}

impl TrackLayer {
    const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// Closed bitset of the track layers enabled for one frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TrackLayerMask(u8);

impl TrackLayerMask {
    fn set(&mut self, layer: TrackLayer, enabled: bool) {
        if enabled {
            self.0 |= layer.bit();
        } else {
            self.0 &= !layer.bit();
        }
    }

    const fn contains(self, layer: TrackLayer) -> bool {
        self.0 & layer.bit() != 0
    }

    const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// What the renderers will do for one track this frame, derived once per
/// frame in [`MapFramePlan::compute`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrackEntry {
    categories: DataCategorySet,
    layers: TrackLayerMask,
    /// Icon-fade classification of the real-fix layer. `None` when that layer
    /// is hidden or the track is disabled or filtered out.
    fade: Option<TrackIconFade>,
    /// Icon fade for dead-reckoned chevrons when ghost fixes are active, or
    /// `None` when zoomed out to `AllHidden` or when TPV is disabled.
    ghost_fade: Option<TrackIconFade>,
}

impl TrackEntry {
    pub(crate) fn trackline(self) -> bool {
        self.layers.contains(TrackLayer::Trackline)
    }

    #[cfg(test)]
    pub(crate) fn real_fixes(self) -> bool {
        self.layers.contains(TrackLayer::RealFixes)
    }

    pub(crate) fn ghost_fixes(self) -> bool {
        self.layers.contains(TrackLayer::GhostFixes)
    }

    pub(crate) fn sat_labels(self) -> bool {
        self.layers.contains(TrackLayer::SatelliteLabels)
    }

    pub(crate) fn sky_glyphs(self) -> bool {
        self.layers.contains(TrackLayer::SkyGlyphs)
    }

    pub(crate) fn query_highlights(self) -> bool {
        self.layers.contains(TrackLayer::QueryHighlights)
    }

    pub(crate) fn fade(self) -> Option<TrackIconFade> {
        self.fade
    }

    pub(crate) fn ghost_fade(self) -> Option<TrackIconFade> {
        self.ghost_fade
    }

    #[cfg(test)]
    pub(crate) fn set_fade(&mut self, fade: Option<TrackIconFade>) {
        self.fade = fade;
        self.layers.set(TrackLayer::RealFixes, fade.is_some());
    }

    #[cfg(test)]
    pub(crate) fn set_ghost_fixes(&mut self, enabled: bool) {
        self.layers.set(TrackLayer::GhostFixes, enabled);
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        enabled_layers: &[TrackLayer],
        fade: Option<TrackIconFade>,
        ghost_fade: Option<TrackIconFade>,
    ) -> Self {
        let mut layers = TrackLayerMask::default();
        for &layer in enabled_layers {
            layers.set(layer, true);
        }
        Self {
            categories: DataCategorySet::all(),
            layers,
            fade,
            ghost_fade,
        }
    }

    /// TPV viewport points are worth collecting only when icons can draw.
    fn tpv_collectable(self) -> bool {
        self.fade.is_some_and(|f| f != TrackIconFade::AllHidden)
            || self
                .ghost_fade
                .is_some_and(|f| f != TrackIconFade::AllHidden)
    }

    /// No layer draws. The renderer can skip the track outright.
    pub(crate) fn draws_nothing(self) -> bool {
        self.layers.is_empty()
    }
}

/// Borrowed policy inputs used to compile one frame's map plan.
#[derive(Clone, Copy)]
pub(crate) struct MapFrameInputs<'a> {
    files: &'a [LoadedFile],
    visibility: &'a TrackDataVisibility,
    filter: &'a GlobalFilter,
    query_matches: Option<&'a QueryMatches>,
    generated_marker_visibility: &'a GeneratedMarkerVisibility,
    event_marker_visibility: &'a EventMarkerVisibility,
    display_mask: DisplayMask,
}

impl<'a> MapFrameInputs<'a> {
    pub(crate) fn new(
        files: &'a [LoadedFile],
        visibility: &'a TrackDataVisibility,
        filter: &'a GlobalFilter,
        query_matches: Option<&'a QueryMatches>,
        generated_marker_visibility: &'a GeneratedMarkerVisibility,
        event_marker_visibility: &'a EventMarkerVisibility,
        display_mask: DisplayMask,
    ) -> Self {
        Self {
            files,
            visibility,
            filter,
            query_matches,
            generated_marker_visibility,
            event_marker_visibility,
            display_mask,
        }
    }
}

// The shared prepared policy and render entries use the same file/track order.
pub(crate) struct MapFramePlan<'a> {
    files: &'a [LoadedFile],
    prepared: PreparedMapEligibility<'a>,
    display_mask: DisplayMask,
    entries: SmallVec<[TrackEntry; 128]>,
    /// The union of the bounds of the tracks whose entry is
    /// [`TrackEntry::tpv_collectable`], `None` when no such track has geometry.
    collectable_fix_bounds: Option<MercBounds>,
}

impl<'a> MapFramePlan<'a> {
    pub(crate) fn compute(inputs: MapFrameInputs<'a>, zoom: f64) -> Self {
        Self::compute_with_track_observer(inputs, zoom, |_| {})
    }

    #[cfg(test)]
    pub(crate) fn compute_for_test(
        files: &'a [LoadedFile],
        visibility: &'a TrackDataVisibility,
        filter: &'a GlobalFilter,
        display_mask: DisplayMask,
        zoom: f64,
    ) -> Self {
        static GENERATED: GeneratedMarkerVisibility = GeneratedMarkerVisibility::new();
        static EVENT: EventMarkerVisibility = EventMarkerVisibility::new();
        Self::compute(
            MapFrameInputs::new(
                files,
                visibility,
                filter,
                None,
                &GENERATED,
                &EVENT,
                display_mask,
            ),
            zoom,
        )
    }

    fn compute_with_track_observer(
        MapFrameInputs {
            files,
            visibility,
            filter,
            query_matches,
            generated_marker_visibility,
            event_marker_visibility,
            display_mask,
        }: MapFrameInputs<'a>,
        zoom: f64,
        observe_track: impl FnMut(&LoadedTrack),
    ) -> Self {
        let eligibility = MapEligibility::new(
            files,
            visibility,
            filter,
            query_matches,
            generated_marker_visibility,
            event_marker_visibility,
        );
        let prepared = eligibility.prepare_with_track_observer(observe_track);
        let scale = MapScale::from_zoom(zoom);
        let icon_size = tpv_renderer::base_arrow_size(zoom);
        let mut entries: SmallVec<[TrackEntry; 128]> = SmallVec::new();
        let mut collectable_fix_bounds: Option<MercBounds> = None;
        for (fi, file) in files.iter().enumerate() {
            for (ti, track) in file.tracks.iter().enumerate() {
                let Some(policy) =
                    prepared.track(TrackRef::new(FileIdx::new(fi), TrackIdx::new(ti)))
                else {
                    continue;
                };
                let enabled = policy.is_in_scope();
                let tpv_on = policy.category_visible(DataCategory::Tpv);
                // The fade classification runs last so it is skipped for
                // tracks that are hidden or filtered out anyway.
                let icon_fade = (tpv_on
                    && (display_mask.is_visible(DisplayCategory::TrackPoints)
                        || display_mask.is_visible(DisplayCategory::GhostFixes)))
                .then(|| tpv_renderer::classify_icon_fade(track, scale, icon_size));
                let fade = display_mask
                    .is_visible(DisplayCategory::TrackPoints)
                    .then_some(icon_fade)
                    .flatten();
                let ghost_fade = display_mask
                    .is_visible(DisplayCategory::GhostFixes)
                    .then_some(icon_fade)
                    .flatten();
                let mut layers = TrackLayerMask::default();
                layers.set(
                    TrackLayer::Trackline,
                    policy.category_visible(DataCategory::Track)
                        && display_mask.is_visible(DisplayCategory::Tracks),
                );
                layers.set(TrackLayer::RealFixes, fade.is_some());
                layers.set(
                    TrackLayer::SatelliteLabels,
                    tpv_on && display_mask.is_visible(DisplayCategory::SatelliteLabels),
                );
                layers.set(
                    TrackLayer::SkyGlyphs,
                    tpv_on && display_mask.is_visible(DisplayCategory::SkyGlyphs),
                );
                layers.set(
                    TrackLayer::GhostFixes,
                    tpv_on && display_mask.is_visible(DisplayCategory::GhostFixes),
                );
                layers.set(
                    TrackLayer::QueryHighlights,
                    policy.category_visible(DataCategory::Track)
                        && display_mask.is_visible(DisplayCategory::QueryHighlights),
                );
                let categories = if enabled {
                    [
                        DataCategory::Tpv,
                        DataCategory::CustomMarker,
                        DataCategory::GeneratedMarker,
                        DataCategory::EventMarker,
                    ]
                    .into_iter()
                    .filter(|&category| policy.category_visible(category))
                    .collect()
                } else {
                    DataCategorySet::empty()
                };
                let entry = TrackEntry {
                    categories,
                    layers,
                    fade,
                    ghost_fade,
                };
                if entry.tpv_collectable()
                    && let Some(geometry) = track.geometry.measured()
                {
                    let bounds = geometry.merc_bounds;
                    collectable_fix_bounds =
                        Some(collectable_fix_bounds.map_or(bounds, |union| union.union(bounds)));
                }
                entries.push(entry);
            }
        }
        Self {
            files,
            prepared,
            display_mask,
            entries,
            collectable_fix_bounds,
        }
    }

    /// Every track's decisions, in file and track order.
    pub(crate) fn entries(&self) -> impl Iterator<Item = TrackEntry> {
        self.entries.iter().copied()
    }

    /// The decisions for `track`. `None` for indices outside the plan.
    pub(crate) fn entry(&self, track: TrackRef) -> Option<TrackEntry> {
        self.entries
            .get(self.prepared.flat_track_index(track)?)
            .copied()
    }

    pub(crate) fn files(&self) -> &'a [LoadedFile] {
        self.files
    }

    fn collects_category(&self, category: DataCategory, display_category: DisplayCategory) -> bool {
        self.display_mask.is_visible(display_category)
            && self
                .entries()
                .any(|entry| entry.categories.contains(category))
    }

    /// Resolve one point-like identity through semantic policy compiled for
    /// this frame, without applying manifestation-specific display masking.
    fn resolve_semantic(&self, element_ref: MapElementRef) -> Option<EligibleElementRef<'a>> {
        let ResolvedEligibility::Eligible(eligible) = self
            .prepared_track(element_ref.track())?
            .resolve(element_ref)
        else {
            return None;
        };
        Some(eligible)
    }

    pub(crate) fn presence(&self) -> MapPresence<'_> {
        self.prepared.with_display_mask(self.display_mask)
    }

    pub(crate) fn prepared_track(&self, track: TrackRef) -> Option<PreparedTrackEligibility<'a>> {
        self.prepared.track(track)
    }

    pub(crate) fn track_is_in_scope(&self, track: TrackRef) -> bool {
        self.prepared_track(track)
            .is_some_and(|prepared| prepared.scope().is_in_scope())
    }

    /// Whether a fix passes the shared semantic policy for this frame.
    ///
    /// Renderer-specific LOD, culling, and display layers are intentionally
    /// separate so a fix can still anchor labels or sky glyphs when its
    /// individual navigation icon is not drawn.
    pub(crate) fn fix_is_semantically_present(&self, track: TrackRef, point_index: usize) -> bool {
        self.resolve_semantic(MapElementRef::Fix(FixRef::new(
            track,
            PointIdx::new(point_index),
        )))
        .is_some()
    }

    /// Resolve a spatial-index candidate through the policy compiled for this
    /// frame without re-running the track-level filter.
    pub(crate) fn resolve_spatial(&self, point: &SpatialPoint) -> Option<PresentElementRef<'a>> {
        let eligible = self.resolve_semantic(MapElementRef::from_spatial_point(point)?)?;
        match ResolvedEligibility::Eligible(eligible).with_display_mask(self.display_mask) {
            MapPresenceResult::Present(present) => Some(present),
            MapPresenceResult::Missing | MapPresenceResult::Withheld(_) => None,
        }
    }
}

// Global environment overlays have no recording extent. Snapped geometry
// annotates recorded geometry and uses its extent.
pub(crate) fn visible_bounds(
    scope: MapPresence<'_>,
    sky_variant: SkyGlyphVariant,
) -> Option<GeoBounds> {
    let mask = scope.display_mask();
    let label_display = SatelliteLabelDisplay::new(mask);
    let mut result: Option<GeoBounds> = None;
    for (fi, file) in scope.files().iter().enumerate() {
        for (ti, track) in file.tracks.iter().enumerate() {
            let track_ref = TrackRef::new(FileIdx::new(fi), TrackIdx::new(ti));
            let prepared = scope.eligibility().prepare_track(track_ref);
            if !prepared.is_in_scope() {
                continue;
            }
            let line_available = prepared.category_visible(DataCategory::Track);
            let point_layers_available = prepared.category_visible(DataCategory::Tpv);
            let label_anchors: FxHashSet<_> = if mask.is_visible(DisplayCategory::SatelliteLabels) {
                track
                    .sat_label_anchors
                    .iter()
                    .map(|anchor| anchor.point)
                    .collect()
            } else {
                FxHashSet::default()
            };
            let query_view =
                TrackMatchView::for_track(scope.eligibility().query_matches(), track_ref);
            let fixes = || {
                track
                    .placed_points()
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                    .filter(|(index, point)| {
                        let point_index = PointIdx::new(*index);
                        let line_drawn = line_available && mask.is_visible(DisplayCategory::Tracks);
                        let query_drawn = line_available
                            && mask.is_visible(DisplayCategory::QueryHighlights)
                            && !query_view.draw_mask(*index).is_empty();
                        let point_ink_drawn = point_layers_available
                            && (mask
                                .is_visible(ResolvedElement::Fix(point.fix).display_category())
                                || (label_anchors.contains(&point_index)
                                    && label_display.includes(point.fix))
                                || (mask.is_visible(DisplayCategory::SkyGlyphs)
                                    && point
                                        .fix
                                        .supports_sky_geometry(sky_variant.required_geometry())));
                        prepared.fix_is_available(point_index)
                            && (line_drawn || query_drawn || point_ink_drawn)
                    })
                    .map(|(_, point)| point.resolved_position())
            };
            let custom = mask
                .is_visible(DisplayCategory::CustomMarkers)
                .then(|| prepared.eligible_custom_markers())
                .into_iter()
                .flatten()
                .map(|marker| (marker.lat, marker.lon));
            let generated = mask
                .is_visible(DisplayCategory::GeneratedMarkers)
                .then(|| prepared.eligible_generated_markers())
                .into_iter()
                .flatten()
                .map(|marker| (marker.lat, marker.lon));
            let events = mask
                .is_visible(DisplayCategory::EventMarkers)
                .then(|| prepared.eligible_event_markers())
                .into_iter()
                .flatten()
                .map(|marker| marker.resolved_position.coordinates());
            let markers = custom.chain(generated).chain(events);
            let endpoints = DrawnTrackEnds::for_track(
                prepared,
                mask,
                scope.eligibility().query_matches(),
                false,
            );
            let anchors = endpoints
                .into_iter()
                .flat_map(DrawnTrackEnds::anchor_positions);
            if let Some(bounds) = GeoBounds::from_positions(fixes().chain(markers).chain(anchors)) {
                let bounds = bounds.extended_to_the_encircled_pole(PoleWinding::of_track(fixes()));
                result = Some(result.map_or(bounds, |result| result.union(bounds)));
            }
        }
    }
    result
}

pub(crate) fn query_bounds(scope: MapPresence<'_>, matches: &QueryMatches) -> Option<GeoBounds> {
    let prepared_map = scope.eligibility().prepare();
    let mut matched_ranges: Vec<_> = matches
        .draws
        .iter()
        .flat_map(|layer| &layer.ranges)
        .map(|(track, ranges)| (*track, ranges.as_slice()))
        .collect();
    matched_ranges.sort_by_key(|(track, _)| *track);
    matched_ranges
        .into_iter()
        .filter_map(|(track, ranges)| {
            let prepared = prepared_map.track(track)?;
            query_track_bounds(prepared, scope.display_mask(), ranges)
        })
        .reduce(GeoBounds::union)
}

pub fn query_match_has_geometry(
    scope: MapPresence<'_>,
    track: TrackRef,
    points: &Range<usize>,
) -> bool {
    self::query_track_positions(
        scope.eligibility().prepare_track(track),
        scope.display_mask(),
        std::slice::from_ref(points),
    )
    .next()
    .is_some()
}

/// The bounds of the points of a stretch of a track.
pub fn track_range_bounds(
    scope: MapPresence<'_>,
    track: TrackRef,
    points: &Range<usize>,
) -> Option<GeoBounds> {
    let prepared = scope.eligibility().prepare_track(track);
    let track_is_drawn = prepared.category_visible(DataCategory::Track);
    track_bounds_of(|| {
        track_positions_in_ranges(prepared, track_is_drawn, std::slice::from_ref(points))
    })
}

pub fn query_match_bounds(
    scope: MapPresence<'_>,
    track: TrackRef,
    points: &Range<usize>,
) -> Option<GeoBounds> {
    query_track_bounds(
        scope.eligibility().prepare_track(track),
        scope.display_mask(),
        std::slice::from_ref(points),
    )
}

fn query_track_bounds(
    prepared: PreparedTrackEligibility<'_>,
    mask: DisplayMask,
    ranges: &[Range<usize>],
) -> Option<GeoBounds> {
    track_bounds_of(|| self::query_track_positions(prepared, mask, ranges))
}

fn query_track_positions<'a>(
    prepared: PreparedTrackEligibility<'a>,
    mask: DisplayMask,
    ranges: &'a [Range<usize>],
) -> impl Iterator<Item = (Latitude, Longitude)> + 'a {
    let track_is_drawn = prepared.category_visible(DataCategory::Track)
        && mask.is_visible(DisplayCategory::QueryHighlights);
    track_positions_in_ranges(prepared, track_is_drawn, ranges)
}

fn track_positions_in_ranges<'a>(
    prepared: PreparedTrackEligibility<'a>,
    track_is_drawn: bool,
    ranges: &'a [Range<usize>],
) -> impl Iterator<Item = (Latitude, Longitude)> + 'a {
    let placed = prepared
        .track()
        .filter(|_| track_is_drawn)
        .and_then(LoadedTrack::placed_points);
    placed_points_in_ranges(placed, prepared, ranges)
}

fn track_bounds_of<I>(positions: impl Fn() -> I) -> Option<GeoBounds>
where
    I: Iterator<Item = (Latitude, Longitude)>,
{
    Some(
        GeoBounds::from_positions(positions())?
            .extended_to_the_encircled_pole(PoleWinding::of_track(positions())),
    )
}

fn placed_points_in_ranges<'a>(
    placed: Option<PlacedPoints<'a>>,
    prepared: PreparedTrackEligibility<'a>,
    ranges: &'a [Range<usize>],
) -> impl Iterator<Item = (Latitude, Longitude)> + 'a {
    placed.into_iter().flat_map(move |placed| {
        ranges
            .iter()
            .filter(move |range| placed.range((*range).clone()).is_some())
            .flat_map(|range| range.clone())
            .filter(move |index| prepared.fix_is_available(PointIdx::new(*index)))
            .filter_map(move |index| placed.get(index).map(PlacedPoint::resolved_position))
    })
}

#[cfg(test)]
struct TestMapPolicy<'a> {
    files: &'a [LoadedFile],
    visibility: &'a TrackDataVisibility,
    filter: &'a GlobalFilter,
    query_matches: Option<&'a QueryMatches>,
    generated_markers: GeneratedMarkerVisibility,
    event_markers: EventMarkerVisibility,
    mask: DisplayMask,
}

#[cfg(test)]
impl<'a> TestMapPolicy<'a> {
    fn new(
        files: &'a [LoadedFile],
        visibility: &'a TrackDataVisibility,
        filter: &'a GlobalFilter,
        query_matches: Option<&'a QueryMatches>,
        mask: DisplayMask,
    ) -> Self {
        Self {
            files,
            visibility,
            filter,
            query_matches,
            generated_markers: GeneratedMarkerVisibility::default(),
            event_markers: EventMarkerVisibility::default(),
            mask,
        }
    }

    fn presence(&self) -> MapPresence<'_> {
        MapEligibility::new(
            self.files,
            self.visibility,
            self.filter,
            self.query_matches,
            &self.generated_markers,
            &self.event_markers,
        )
        .with_display_mask(self.mask)
    }
}

#[cfg(test)]
pub(crate) fn compute_visible_bounding_box(
    files: &[LoadedFile],
    visibility: &TrackDataVisibility,
    filter: &GlobalFilter,
    mask: DisplayMask,
) -> Option<GeoBounds> {
    visible_bounds(
        TestMapPolicy::new(files, visibility, filter, None, mask).presence(),
        SkyGlyphVariant::default(),
    )
}

#[cfg(test)]
pub(crate) fn matched_bounding_box(
    files: &[LoadedFile],
    matches: &QueryMatches,
    filter: &GlobalFilter,
) -> Option<GeoBounds> {
    let visibility = TrackDataVisibility::from_loaded(files);
    query_bounds(
        TestMapPolicy::new(
            files,
            &visibility,
            filter,
            Some(matches),
            DisplayMask::default(),
        )
        .presence(),
        matches,
    )
}

#[cfg(test)]
pub(crate) fn match_bounding_box(
    files: &[LoadedFile],
    track: TrackRef,
    points: &Range<usize>,
    filter: &GlobalFilter,
) -> Option<GeoBounds> {
    let visibility = TrackDataVisibility::from_loaded(files);
    query_match_bounds(
        TestMapPolicy::new(files, &visibility, filter, None, DisplayMask::default()).presence(),
        track,
        points,
    )
}

#[cfg(test)]
pub(crate) fn track_bounds(
    files: &[LoadedFile],
    track: TrackRef,
    points: &Range<usize>,
    filter: &GlobalFilter,
    mask: DisplayMask,
) -> Option<GeoBounds> {
    let visibility = TrackDataVisibility::from_loaded(files);
    track_range_bounds(
        TestMapPolicy::new(files, &visibility, filter, None, mask).presence(),
        track,
        points,
    )
}

/// Compute the geographic bounding box of `map_rect`.
///
/// Uses the walkers `Projector` to unproject the four corners of `map_rect`
/// into geographic positions and returns their bounding envelope.
pub(crate) fn compute_viewport_bounds(
    map_memory: &MapMemory,
    map_rect: egui::Rect,
) -> ViewportBounds {
    let projector = walkers::Projector::new(
        map_rect,
        &MercatorProjection,
        map_memory,
        crate::default_map_center(),
    );

    let corners = [
        map_rect.left_top(),
        map_rect.right_top(),
        map_rect.left_bottom(),
        map_rect.right_bottom(),
    ];

    let mut lat_min = f64::INFINITY;
    let mut lat_max = f64::NEG_INFINITY;
    let mut lon_min = f64::INFINITY;
    let mut lon_max = f64::NEG_INFINITY;

    for corner in corners {
        let pos = projector.unproject(corner.to_vec2());
        let lat = pos.y();
        let lon = pos.x();
        lat_min = lat_min.min(lat);
        lat_max = lat_max.max(lat);
        lon_min = lon_min.min(lon);
        lon_max = lon_max.max(lon);
    }

    ViewportBounds {
        lat_min,
        lat_max,
        lon_min,
        lon_max,
    }
}

/// Direct visibility oracle retained for tests that compare the frame plan
/// against [`MapPresence`].
#[cfg(test)]
pub(crate) fn is_spatial_point_visible(sp: &SpatialPoint, scope: MapPresence<'_>) -> bool {
    MapElementRef::from_spatial_point(sp).is_some_and(|element| scope.draws(element))
}

/// What a fit could put on the map.
///
/// Web Mercator ends at [`mercator::MAX_LATITUDE_DEGREES`]. No zoom draws a
/// fix past that parallel, and the fit centres on the limit instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FitOutcome {
    FixesPastBothLimits,
    FixesPastTheNorthernLimit,
    FixesPastTheSouthernLimit,
    Framed,
}

impl FitOutcome {
    /// What to tell the user about the fixes the projection leaves out.
    pub(crate) fn notice(self) -> Option<String> {
        let limit = mercator::MAX_LATITUDE_DEGREES;
        match self {
            Self::Framed => None,
            Self::FixesPastTheNorthernLimit => Some(format!(
                "The map projection ends at {limit:.0}° N: fixes above it are not drawn"
            )),
            Self::FixesPastTheSouthernLimit => Some(format!(
                "The map projection ends at {limit:.0}° S: fixes below it are not drawn"
            )),
            Self::FixesPastBothLimits => Some(format!(
                "The map projection ends at {limit:.0}° N and {limit:.0}° S: fixes past them are not drawn"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FitTarget {
    pub(crate) center: Position,
    pub(crate) zoom: f64,
    pub(crate) outcome: FitOutcome,
}

/// Compute the target center and zoom so `bounds` fills ~80 % of `viewport`.
/// Respects walkers' valid zoom range [1, 18].
pub(crate) fn compute_fit_target(viewport: egui::Rect, bounds: GeoBounds) -> FitTarget {
    let (center_lat, center_lon) = bounds.center();
    let center_lat = center_lat.clamped_to_the_mercator_limit();
    let center = walkers::lat_lon(center_lat.as_degrees(), center_lon.as_degrees());

    // A box over every meridian holds a polar cap, and what the fit has to
    // show of it is its diameter across the pole. Mercator draws that arc as
    // wide as the longitudes it covers on the parallel the map centres on.
    let lon_span_degrees = match bounds.lon.is_full_circle() {
        true => {
            bounds.lat.arc_across_the_pole_degrees() / center_lat.as_degrees().to_radians().cos()
        }
        false => bounds.lon.span_degrees(),
    };
    let x_extent = (lon_span_degrees / WORLD_WIDTH_DEGREES).max(MIN_FIT_EXTENT_MERC);

    // Mercator stretches latitude away from the equator: a degree at 80° N
    // stands 5.8 times as tall as one at the equator.
    let north_edge = mercator::normalize(bounds.lat.north(), center_lon);
    let south_edge = mercator::normalize(bounds.lat.south(), center_lon);
    let y_extent = (south_edge.y - north_edge.y).max(MIN_FIT_EXTENT_MERC);

    // The box fills FIT_FILL of the viewport once the world spans
    // viewport · FIT_FILL / extent pixels.
    let z_lon = MapScale::zoom_for_world_px(viewport.width() as f64 * FIT_FILL / x_extent);
    let z_lat = MapScale::zoom_for_world_px(viewport.height() as f64 * FIT_FILL / y_extent);
    let zoom = z_lon.min(z_lat).clamp(1.0, 18.0);

    let outcome = match (
        bounds.lat.north().as_degrees() > mercator::MAX_LATITUDE_DEGREES,
        bounds.lat.south().as_degrees() < -mercator::MAX_LATITUDE_DEGREES,
    ) {
        (false, false) => FitOutcome::Framed,
        (true, false) => FitOutcome::FixesPastTheNorthernLimit,
        (false, true) => FitOutcome::FixesPastTheSouthernLimit,
        (true, true) => FitOutcome::FixesPastBothLimits,
    };

    FitTarget {
        center,
        zoom,
        outcome,
    }
}

#[cfg(test)]
pub(crate) fn zoom_to_fit(
    map_memory: &mut MapMemory,
    viewport: egui::Rect,
    bounds: GeoBounds,
) -> FitOutcome {
    let target = compute_fit_target(viewport, bounds);
    map_memory.center_at(target.center);
    map_memory.set_zoom(target.zoom).ok();
    target.outcome
}

/// Longitude the normalized Mercator world spans: dividing a longitude span
/// by it gives that span's x extent.
const WORLD_WIDTH_DEGREES: f64 = 360.0;

/// Floor on a bounding box's extent in normalized Mercator units, keeping the
/// fit of a single position finite. A thousandth of a degree of longitude,
/// which every viewport frames past the maximum zoom.
const MIN_FIT_EXTENT_MERC: f64 = 0.001 / WORLD_WIDTH_DEGREES;

/// The share of the viewport a fit fills with the bounding box.
const FIT_FILL: f64 = 0.8;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gt_track_builder::{FixPlacementRule, segment};
    use gt_types::fixtures::FixKind;
    use gt_types::markers::{
        CustomMarker, EventMarker, GeneratedMarker, GeneratedMarkerKind, MarkerIcon,
    };
    use gt_types::{
        EventTime, NavPoint, PositionProvenance, RecordedLatitude, RecordedLongitude,
        SolutionState, SysTime, TimePositionVelocity,
    };
    use gt_ui_types::{DrawLayer, MapEligibilityResult, MapHighlight, TrackRanges};
    use jiff::{SignedDuration, Timestamp};
    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;
    use crate::{test_util, tests};

    /// Fixes at `positions`, one second apart.
    fn fixes_over(positions: &[(f64, f64)]) -> Vec<NavPoint> {
        let start = Timestamp::from_second(0).expect("valid timestamp");
        positions
            .iter()
            .zip(0_i64..)
            .map(|(&(lat, lon), second)| {
                tests::nav_at(start + SignedDuration::from_secs(second), lat, lon)
            })
            .collect()
    }

    /// One track over `positions`, with one custom, one generated and one
    /// event marker at the first of them.
    fn one_file_over(positions: &[(f64, f64)]) -> Vec<LoadedFile> {
        let start = Timestamp::from_second(0).expect("valid timestamp");
        let mut track = gt_test_utils::loaded_track_with_points(fixes_over(positions));
        if let Some(&(lat_degrees, lon_degrees)) = positions.first() {
            let lat = Latitude::new(lat_degrees);
            let lon = Longitude::new(lon_degrees);
            track.custom_markers = vec![CustomMarker::new(
                start,
                "note".to_owned(),
                MarkerIcon::Pin,
                lat,
                lon,
            )];
            track.generated_markers = vec![GeneratedMarker {
                time: start,
                kind: GeneratedMarkerKind::GnssFixLost,
                lat,
                lon,
                merc: mercator::normalize(lat, lon),
            }];
            track.event_markers = vec![EventMarker::new(
                EventTime::new(SysTime::from_utc(start), None),
                "power/boot".to_owned(),
                None,
                lat,
                lon,
            )];
        }
        vec![gt_test_utils::loaded_file_with_tracks(vec![track])]
    }

    /// Two fixes 13 m apart, which [`ZOOM`] draws a fifth of a pixel apart:
    /// every icon of the track fades out and the quality line stands in.
    fn a_track_whose_icons_are_all_hidden() -> Vec<LoadedFile> {
        one_file_over(&[TRACK_START, (55.0001, 12.0001)])
    }

    /// Two fixes 1.1 km apart, whose icons draw at [`ZOOM`].
    fn a_track_whose_icons_draw() -> Vec<LoadedFile> {
        one_file_over(&[TRACK_START, (55.01, 12.0)])
    }

    /// Two tracks whose icons draw at [`ZOOM`], the second one 1.3 km east of
    /// the first.
    fn two_tracks_whose_icons_draw() -> Vec<LoadedFile> {
        vec![gt_test_utils::loaded_file_with_tracks(vec![
            gt_test_utils::loaded_track_with_points(fixes_over(&[TRACK_START, (55.01, 12.0)])),
            gt_test_utils::loaded_track_with_points(fixes_over(&[(55.0, 12.02), (55.01, 12.02)])),
        ])]
    }

    fn mask_showing(categories: &[DisplayCategory]) -> DisplayMask {
        let mut mask = DisplayMask::default();
        mask.hide_all();
        for &category in categories {
            mask.set_visible(category, true);
        }
        mask
    }

    fn collect(files: &[LoadedFile], display_mask: DisplayMask) -> VisiblePoints {
        collect_from(files, display_mask, TRACK_START, ZOOM)
    }

    /// What the map collects from `files` with the viewport centred on
    /// `center` at `zoom`.
    fn collect_from(
        files: &[LoadedFile],
        display_mask: DisplayMask,
        center: (f64, f64),
        zoom: f64,
    ) -> VisiblePoints {
        let visibility = TrackDataVisibility::from_loaded(files);
        let filter = GlobalFilter::default();
        let plan = MapFramePlan::compute_for_test(files, &visibility, &filter, display_mask, zoom);
        let center = walkers::lat_lon(center.0, center.1);
        let mut map_memory = MapMemory::default();
        map_memory.center_at(center);
        map_memory.set_zoom(zoom).expect("a zoom walkers accepts");
        let projector = walkers::Projector::new(VIEWPORT, &MercatorProjection, &map_memory, center);
        let transform = MercTransform::new(&projector, &map_memory, VIEWPORT.center());
        let mut visible = VisiblePoints::default();
        collect_visible_points(
            &mut visible,
            &SpatialIndex::build(files),
            &plan,
            &transform,
            VIEWPORT,
        );
        visible
    }

    /// The fixes of `track` this frame collected, in ascending order: the
    /// R-tree yields its hits in the order its own nodes hold them.
    fn collected_fixes(visible: &VisiblePoints, track: TrackRef) -> Vec<usize> {
        let mut fixes: Vec<usize> = visible
            .tpv_by_track()
            .and_then(|by_track| by_track.get(&track))
            .cloned()
            .unwrap_or_default();
        fixes.sort_unstable();
        fixes
    }

    #[test]
    fn frame_plan_runs_the_track_filter_once_per_track() {
        let mut files = test_util::a_recording_of(1, 0.001);
        let file = files.first_mut().expect("fixture has one file");
        let template = file.tracks.first().cloned().expect("fixture has one track");
        file.tracks = (0..16).map(|_| template.clone()).collect();
        let expected = file.tracks.len();
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let generated = GeneratedMarkerVisibility::default();
        let event = EventMarkerVisibility::default();
        let mut calls = 0;

        let _plan = MapFramePlan::compute_with_track_observer(
            MapFrameInputs::new(
                &files,
                &visibility,
                &filter,
                None,
                &generated,
                &event,
                DisplayMask::default(),
            ),
            ZOOM,
            |_| {
                calls += 1;
            },
        );

        assert_eq!(calls, expected);
    }

    #[derive(Clone, Copy, Debug)]
    enum CrossHighlightChange {
        None,
        FileHidden,
        TrackHidden,
        CategoryHidden,
        TrackFiltered,
        TimeFiltered,
        QueryHidden,
        DisplayMasked,
        FileUnloaded,
        TrackRemoved,
        FixRemoved,
    }

    #[rstest]
    #[case::present(CrossHighlightChange::None)]
    #[case::file_hidden(CrossHighlightChange::FileHidden)]
    #[case::track_hidden(CrossHighlightChange::TrackHidden)]
    #[case::category_hidden(CrossHighlightChange::CategoryHidden)]
    #[case::track_filtered(CrossHighlightChange::TrackFiltered)]
    #[case::time_filtered(CrossHighlightChange::TimeFiltered)]
    #[case::query_hidden(CrossHighlightChange::QueryHidden)]
    #[case::display_masked(CrossHighlightChange::DisplayMasked)]
    #[case::file_unloaded(CrossHighlightChange::FileUnloaded)]
    #[case::track_removed(CrossHighlightChange::TrackRemoved)]
    #[case::fix_removed(CrossHighlightChange::FixRemoved)]
    fn retained_cross_highlights_use_current_presence_for_painting_and_focus(
        #[case] change: CrossHighlightChange,
        #[values(false, true)] estimated: bool,
    ) {
        let mut files = test_util::a_recording_of(3, 0.001);
        if estimated {
            Arc::make_mut(&mut files[0].tracks[0].points)[0]
                .navigation
                .state = Some(SolutionState::EstimatedOnly);
        }
        let mut visibility = TrackDataVisibility::from_loaded(&files);
        let mut filter = GlobalFilter::default();
        let generated = GeneratedMarkerVisibility::default();
        let events = EventMarkerVisibility::default();
        let mut mask = DisplayMask::default();
        let mut query = QueryMatches::default();
        let target = FixRef::new(test_util::track0(), PointIdx::new(0));
        let mut highlight = MapHighlight::default();
        highlight.plot_hover_point = Some(target);
        highlight.plot_hover_snapped = true;
        let plan = MapFramePlan::compute(
            MapFrameInputs::new(
                &files,
                &visibility,
                &filter,
                Some(&query),
                &generated,
                &events,
                mask,
            ),
            ZOOM,
        );
        assert!(highlight.resolve(plan.presence()).plot_hover().is_some());
        drop(plan);

        match change {
            CrossHighlightChange::None => {}
            CrossHighlightChange::FileHidden => visibility.files[0].enabled = false,
            CrossHighlightChange::TrackHidden => visibility.files[0].tracks[0].enabled = false,
            CrossHighlightChange::CategoryHidden => {
                visibility.files[0].tracks[0].set_category_visible(DataCategory::Tpv, false)
            }
            CrossHighlightChange::TrackFiltered => {
                filter.set_minimum_duration(Some(SignedDuration::from_hours(1)))
            }
            CrossHighlightChange::TimeFiltered => filter.set_time_bounds(
                Some(test_util::epoch() + SignedDuration::from_mins(1)),
                None,
            ),
            CrossHighlightChange::QueryHidden => {
                query.hidden =
                    TrackRanges::from_iter([(target.track, std::iter::once(0..1).collect())])
            }
            CrossHighlightChange::DisplayMasked => mask.set_visible(
                if estimated {
                    DisplayCategory::GhostFixes
                } else {
                    DisplayCategory::TrackPoints
                },
                false,
            ),
            CrossHighlightChange::FileUnloaded => files.clear(),
            CrossHighlightChange::TrackRemoved => files[0].tracks.clear(),
            CrossHighlightChange::FixRemoved => {
                Arc::make_mut(&mut files[0].tracks[0].points).clear()
            }
        }
        let plan = MapFramePlan::compute(
            MapFrameInputs::new(
                &files,
                &visibility,
                &filter,
                Some(&query),
                &generated,
                &events,
                mask,
            ),
            ZOOM,
        );
        let resolved = highlight.resolve(plan.presence());
        let expected = matches!(change, CrossHighlightChange::None);
        assert_eq!(resolved.plot_hover().is_some(), expected);
        assert_eq!(resolved.hover_is_active(), expected);
        assert_eq!(resolved.focused_track(), expected.then_some(target.track));
        assert_eq!(resolved.focuses_track(target.track), expected);
        assert_eq!(resolved.hovers_a_point_of_track(target.track), expected);
        assert_eq!(resolved.hovers_anything_in_file(target.track.fi), expected);
        let transform = MercTransform::for_test_view(
            2_f64.powi(20),
            Latitude::new(TRACK_START.0),
            Longitude::new(TRACK_START.1),
            VIEWPORT.center(),
        );
        let mut harness = test_util::harness_builder().ui(|ui| {
            if let Some(present) = resolved.plot_hover() {
                tpv_renderer::draw_plot_hover_overlay(
                    ui,
                    &files,
                    present,
                    &tpv_renderer::frame_style(ZOOM),
                    &transform,
                );
            }
        });
        harness.run();
        let circles = harness
            .inner
            .output()
            .shapes
            .iter()
            .filter(|shape| matches!(shape.shape, egui::Shape::Circle(_)))
            .count();
        assert_eq!(circles, if expected { 2 } else { 0 });
        assert_eq!(highlight.plot_hover_point, Some(target));
    }

    #[test]
    fn an_unsnapped_present_cross_highlight_preserves_track_focus() {
        let files = test_util::a_recording_of(1, 0.001);
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let plan = MapFramePlan::compute_for_test(
            &files,
            &visibility,
            &filter,
            DisplayMask::default(),
            ZOOM,
        );
        let mut highlight = MapHighlight::default();
        highlight.plot_hover_point = Some(FixRef::new(test_util::track0(), PointIdx::new(0)));
        let resolved = highlight.resolve(plan.presence());
        assert!(resolved.plot_hover().is_some());
        assert!(!resolved.hover_is_active());
        assert_eq!(resolved.focused_track(), None);
    }

    #[test]
    fn nearby_plot_hover_points_filter_withheld_fixes_draw_rings_only_and_never_focus() {
        let files = test_util::a_recording_of(3, 0.001);
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let generated = GeneratedMarkerVisibility::default();
        let events = EventMarkerVisibility::default();
        let hidden = FixRef::new(test_util::track0(), PointIdx::new(1));
        let query = QueryMatches {
            hidden: TrackRanges::from_iter([(hidden.track, std::iter::once(1..2).collect())]),
            ..QueryMatches::default()
        };
        let plan = MapFramePlan::compute(
            MapFrameInputs::new(
                &files,
                &visibility,
                &filter,
                Some(&query),
                &generated,
                &events,
                DisplayMask::default(),
            ),
            ZOOM,
        );
        let mut highlight = MapHighlight::default();
        highlight.plot_hover_points = vec![
            FixRef::new(test_util::track0(), PointIdx::new(0)),
            hidden,
            FixRef::new(test_util::track0(), PointIdx::new(2)),
        ];
        let resolved = highlight.resolve(plan.presence());
        assert_eq!(resolved.plot_hover_points().len(), 2);
        assert!(resolved.plot_hover().is_none());
        assert!(!resolved.hover_is_active());
        assert_eq!(resolved.focused_track(), None);

        let (lat, lon) = test_util::MID_ROUTE_MEETING_DEGREES;
        let transform = MercTransform::for_test_view(
            2_f64.powi(20),
            Latitude::new(lat),
            Longitude::new(lon),
            VIEWPORT.center(),
        );
        let mut harness = test_util::harness_builder().ui(|ui| {
            for &present in resolved.plot_hover_points() {
                tpv_renderer::draw_plot_hover_ring(
                    ui,
                    &files,
                    present,
                    &tpv_renderer::frame_style(ZOOM),
                    &transform,
                    VIEWPORT,
                );
            }
        });
        harness.run();
        let circles = harness
            .inner
            .output()
            .shapes
            .iter()
            .filter(|shape| matches!(shape.shape, egui::Shape::Circle(_)))
            .count();
        assert_eq!(circles, 4);

        let offscreen =
            egui::Rect::from_min_max(egui::pos2(2000.0, 2000.0), egui::pos2(2100.0, 2100.0));
        let mut culled_harness = test_util::harness_builder().ui(|ui| {
            for &present in resolved.plot_hover_points() {
                tpv_renderer::draw_plot_hover_ring(
                    ui,
                    &files,
                    present,
                    &tpv_renderer::frame_style(ZOOM),
                    &transform,
                    offscreen,
                );
            }
        });
        culled_harness.run();
        let culled_circles = culled_harness
            .inner
            .output()
            .shapes
            .iter()
            .filter(|shape| matches!(shape.shape, egui::Shape::Circle(_)))
            .count();
        assert_eq!(culled_circles, 0);
    }

    #[test]
    fn typical_frame_plan_stays_inside_the_inline_buffers() {
        let mut files = test_util::a_recording_of(1, 0.001);
        let file = files.first_mut().expect("fixture has one file");
        let template = file.tracks.first().cloned().expect("fixture has one track");
        file.tracks = (0..128).map(|_| template.clone()).collect();
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let plan = MapFramePlan::compute_for_test(
            &files,
            &visibility,
            &filter,
            DisplayMask::default(),
            ZOOM,
        );

        assert!(!plan.entries.spilled());
        assert!(plan.prepared.uses_inline_storage());
    }

    #[test]
    fn query_heavy_candidates_and_prepared_fix_scans_allocate_nothing() {
        let files = test_util::a_recording_of(32, 0.000_01);
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let generated = GeneratedMarkerVisibility::default();
        let events = EventMarkerVisibility::default();
        let ranges =
            TrackRanges::from_iter([(test_util::track0(), std::iter::once(0..32).collect())]);
        let query = QueryMatches {
            hidden: TrackRanges::from_iter([(
                test_util::track0(),
                std::iter::once(4..8).collect(),
            )]),
            draws: (0..8)
                .map(|color| DrawLayer {
                    color,
                    ranges: ranges.clone(),
                })
                .collect(),
            ..QueryMatches::default()
        };
        let plan = MapFramePlan::compute(
            MapFrameInputs::new(
                &files,
                &visibility,
                &filter,
                Some(&query),
                &generated,
                &events,
                DisplayMask::default(),
            ),
            15.0,
        );
        let spatial = SpatialIndex::build(&files);
        let candidates: Vec<_> = spatial.points().collect();
        let prepared = plan.prepared_track(test_util::track0()).unwrap();
        let presence = plan.presence();
        let mut highlight = MapHighlight::default();
        highlight.plot_hover_point = Some(FixRef::new(test_util::track0(), PointIdx::new(0)));
        highlight.plot_hover_snapped = true;
        let mut resolved = 0;
        let allocations = allocation_counter::measure(|| {
            resolved += prepared.available_fix_indices().count();
            resolved += usize::from(highlight.resolve(plan.presence()).plot_hover().is_some());
            for point in &candidates {
                resolved += usize::from(plan.resolve_spatial(point).is_some());
                resolved += usize::from(prepared.fix_is_available(point.point_index));
                resolved += usize::from(presence.draws(MapElementRef::Fix(FixRef::new(
                    point.track_ref(),
                    point.point_index,
                ))));
            }
        });
        assert!(resolved > 0);
        assert_eq!(allocations.count_total, 0);
    }

    #[derive(Clone, Copy, Debug)]
    enum NavigationCase {
        CoordinateOutOfRange,
        EstimatedOnly,
        FixWithZeroCount,
        HeadinglessUnknown,
        Legacy,
        LossWithPositiveCount,
        Positionless(SolutionState),
        Synthesized,
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn compiled_spatial_presence_matches_uncompiled_map_presence(
            policy_bits in any::<u16>(),
            navigation_case in prop_oneof![
                Just(NavigationCase::Legacy),
                Just(NavigationCase::HeadinglessUnknown),
                Just(NavigationCase::FixWithZeroCount),
                Just(NavigationCase::LossWithPositiveCount),
                Just(NavigationCase::EstimatedOnly),
                Just(NavigationCase::Synthesized),
                Just(NavigationCase::Positionless(SolutionState::Fix)),
                Just(NavigationCase::Positionless(SolutionState::Unknown)),
                Just(NavigationCase::Positionless(SolutionState::NoFix)),
                Just(NavigationCase::Positionless(SolutionState::EstimatedOnly)),
                Just(NavigationCase::CoordinateOutOfRange),
            ],
        ) {
            let flag = |bit| policy_bits & (1_u16 << bit) != 0_u16;
            let file_enabled = flag(0);
            let track_enabled = flag(1);
            let tpv_visible = flag(2);
            let custom_visible = flag(3);
            let generated_visible = flag(4);
            let event_visible = flag(5);
            let track_points_displayed = flag(6);
            let ghost_fixes_displayed = flag(7);
            let custom_displayed = flag(8);
            let generated_displayed = flag(9);
            let event_displayed = flag(10);
            let query_hides_selected_fix = flag(11);
            let generated_kind_hidden = flag(12);
            let event_path_hidden = flag(13);
            let limit_time = flag(14);
            let track_filter_rejects = flag(15);

            let mut files = vec![test_util::a_recording_with_every_marker_kind()];
            let selected_point_index = usize::from(matches!(navigation_case,
                NavigationCase::Positionless(_) | NavigationCase::CoordinateOutOfRange));
            let point = &mut Arc::make_mut(&mut files[0].tracks[0].points)[selected_point_index];
            match navigation_case {
                NavigationCase::Legacy => {},
                NavigationCase::HeadinglessUnknown => {
                    *point = gt_types::fixtures::nav_point(test_util::epoch(),
                        Latitude::new(55.0), Longitude::new(12.0),
                        FixKind::GhostWithoutHeading);
                }
                NavigationCase::FixWithZeroCount => {
                    point.navigation.state = Some(SolutionState::Fix);
                    point.navigation.used_count = Some(0);
                }
                NavigationCase::LossWithPositiveCount => {
                    point.navigation.state = Some(SolutionState::NoFix);
                    point.navigation.used_count = Some(12);
                }
                NavigationCase::EstimatedOnly => point.navigation.state = Some(SolutionState::EstimatedOnly),
                NavigationCase::Synthesized => point.navigation.position_provenance = Some(PositionProvenance::SdkSynthesized),
                NavigationCase::Positionless(_) | NavigationCase::CoordinateOutOfRange => {
                    let (latitude, longitude) = if matches!(navigation_case, NavigationCase::CoordinateOutOfRange) {
                        (91.0, 181.0)
                    } else {
                        (f64::NAN, f64::NAN)
                    };
                    *point = NavPoint::new(
                        TimePositionVelocity::builder()
                            .time(point.tpv.time())
                            .lat(RecordedLatitude::from_degrees(latitude))
                            .lon(RecordedLongitude::from_degrees(longitude))
                            .build(),
                        None,
                    );
                    point.navigation.state = Some(match navigation_case {
                        NavigationCase::Positionless(state) => state,
                        _ => SolutionState::NoFix,
                    });
                    let track = &mut files[0].tracks[0];
                    track.geometry = segment::measure_track_geometry(
                        &track.points, FixPlacementRule::default());
                }
            }
            let track_ref = test_util::track0();
            let track = &files[0].tracks[0];
            let mut visibility = TrackDataVisibility::from_loaded(&files);
            visibility.files[0].enabled = file_enabled;
            let track_visibility = &mut visibility.files[0].tracks[0];
            track_visibility.enabled = track_enabled;
            track_visibility.set_category_visible(DataCategory::Tpv, tpv_visible);
            track_visibility.set_category_visible(DataCategory::CustomMarker, custom_visible);
            track_visibility.set_category_visible(DataCategory::GeneratedMarker, generated_visible);
            track_visibility.set_category_visible(DataCategory::EventMarker, event_visible);

            let mut display_mask = DisplayMask::default();
            display_mask.set_visible(DisplayCategory::TrackPoints, track_points_displayed);
            display_mask.set_visible(DisplayCategory::GhostFixes, ghost_fixes_displayed);
            display_mask.set_visible(DisplayCategory::CustomMarkers, custom_displayed);
            display_mask.set_visible(DisplayCategory::GeneratedMarkers, generated_displayed);
            display_mask.set_visible(DisplayCategory::EventMarkers, event_displayed);

            let generated_tag = track.generated_markers[0].kind.tag();
            let mut generated_marker_visibility = GeneratedMarkerVisibility::default();
            if generated_kind_hidden {
                generated_marker_visibility.set_hidden(track_ref, std::iter::once(generated_tag));
            }

            let event_root = track.event_markers[0]
                .variant_path
                .split('/')
                .next()
                .expect("fixture event path is non-empty")
                .to_owned();
            let mut event_marker_visibility = EventMarkerVisibility::default();
            if event_path_hidden {
                event_marker_visibility.set_hidden(track_ref, std::iter::once(event_root));
            }

            let query_matches = query_hides_selected_fix.then(|| QueryMatches {
                hidden: TrackRanges::from_iter([(
                    track_ref,
                    std::iter::once(selected_point_index..selected_point_index + 1).collect(),
                )]),
                ..QueryMatches::default()
            });
            let mut filter = if limit_time {
                let end = track.points[10].tpv.time().utc();
                GlobalFilter::default().with_time_bounds(None, Some(end))
            } else {
                GlobalFilter::default()
            };
            if track_filter_rejects {
                filter = filter.with_minimum_duration(Some(SignedDuration::from_hours(3_650 * 24)));
            }
            let presence = MapEligibility::new(
                &files,
                &visibility,
                &filter,
                query_matches.as_ref(),
                &generated_marker_visibility,
                &event_marker_visibility,
            )
            .with_display_mask(display_mask);
            let plan = MapFramePlan::compute(
                MapFrameInputs::new(
                    &files,
                    &visibility,
                    &filter,
                    query_matches.as_ref(),
                    &generated_marker_visibility,
                    &event_marker_visibility,
                    display_mask,
                ),
                ZOOM,
            );
            let spatial_index = SpatialIndex::build(&files);

            for indexed in spatial_index.points() {
                for candidate in [*indexed,
                    SpatialPoint { point_index: PointIdx::new(usize::MAX), ..*indexed },
                    SpatialPoint { file_index: FileIdx::new(files.len()), ..*indexed },
                    SpatialPoint { track_index: TrackIdx::new(files[0].tracks.len()), ..*indexed },
                ] {
                    let point = &candidate;
                let element_ref = MapElementRef::from_spatial_point(point)
                    .expect("spatial index contains only point-like categories");
                prop_assert_eq!(
                    plan.resolve_spatial(point).is_some(),
                    presence.draws(element_ref),
                    "compiled presence disagreed for {:?}",
                    element_ref,
                );
                if let Some(fix_ref) = element_ref.fix() {
                    prop_assert_eq!(
                        plan.fix_is_semantically_present(fix_ref.track, fix_ref.point.as_usize()),
                        matches!(
                            presence.eligibility().element_eligibility(element_ref),
                            MapEligibilityResult::Eligible
                        ),
                        "compiled semantic fix policy disagreed for {:?}",
                        element_ref,
                    );
                }
            }
            }
        }
    }

    #[rstest]
    #[case::no_marker_category(&[])]
    #[case::custom(&[DisplayCategory::CustomMarkers])]
    #[case::generated(&[DisplayCategory::GeneratedMarkers])]
    #[case::event(&[DisplayCategory::EventMarkers])]
    #[case::custom_and_generated(&[DisplayCategory::CustomMarkers, DisplayCategory::GeneratedMarkers])]
    #[case::custom_and_event(&[DisplayCategory::CustomMarkers, DisplayCategory::EventMarkers])]
    #[case::generated_and_event(&[DisplayCategory::GeneratedMarkers, DisplayCategory::EventMarkers])]
    #[case::every_marker_category(&[
        DisplayCategory::CustomMarkers,
        DisplayCategory::GeneratedMarkers,
        DisplayCategory::EventMarkers,
    ])]
    fn a_marker_is_collected_only_while_its_category_is_displayed(
        #[case] displayed: &[DisplayCategory],
    ) {
        let visible = collect(
            &a_track_whose_icons_are_all_hidden(),
            mask_showing(displayed),
        );

        assert_eq!(
            visible.custom().map(|points| points.len()),
            displayed
                .contains(&DisplayCategory::CustomMarkers)
                .then_some(1)
        );
        assert_eq!(
            visible.generated().map(|points| points.len()),
            displayed
                .contains(&DisplayCategory::GeneratedMarkers)
                .then_some(1)
        );
        assert_eq!(
            visible.event().map(|points| points.len()),
            displayed
                .contains(&DisplayCategory::EventMarkers)
                .then_some(1)
        );
        assert!(
            visible.tpv_by_track().is_none(),
            "the track points category is hidden"
        );
    }

    /// The query still runs for a marker category that is displayed.
    #[test]
    fn no_fix_is_collected_while_the_zoom_hides_every_icon_of_the_track() {
        let visible = collect(
            &a_track_whose_icons_are_all_hidden(),
            mask_showing(&[DisplayCategory::TrackPoints, DisplayCategory::CustomMarkers]),
        );

        assert!(visible.tpv_by_track().is_none());
        assert_eq!(visible.custom().map(|points| points.len()), Some(1));
    }

    #[test]
    fn fixes_are_collected_while_a_tracks_icons_draw() {
        let visible = collect(
            &a_track_whose_icons_draw(),
            mask_showing(&[DisplayCategory::TrackPoints]),
        );

        assert_eq!(collected_fixes(&visible, test_util::track0()), vec![0, 1]);
        assert!(visible.custom().is_none());
    }

    /// The bound on the fix query is the union of the collectable tracks'
    /// bounds, which holds the fixes of every one of them.
    #[test]
    fn the_fixes_of_two_tracks_are_collected_while_the_icons_of_both_draw() {
        let visible = collect(
            &two_tracks_whose_icons_draw(),
            mask_showing(&[DisplayCategory::TrackPoints]),
        );

        let second_track = TrackRef::new(FileIdx::new(0), TrackIdx::new(1));
        assert_eq!(collected_fixes(&visible, test_util::track0()), vec![0, 1]);
        assert_eq!(collected_fixes(&visible, second_track), vec![0, 1]);
    }

    /// The fix query is the viewport narrowed to the tracks whose icons draw:
    /// this case centres the map 10° of latitude away from the track.
    #[test]
    fn no_fix_is_collected_from_a_track_the_viewport_does_not_reach() {
        let visible = collect_from(
            &a_track_whose_icons_draw(),
            mask_showing(&[DisplayCategory::TrackPoints]),
            (45.0, 12.0),
            ZOOM,
        );

        assert_eq!(
            collected_fixes(&visible, test_util::track0()),
            Vec::<usize>::new()
        );
    }

    /// The longitude at the screen x `x` of [`VIEWPORT`], with the map
    /// centred on [`TRACK_START`] at [`ZOOM`].
    fn longitude_at_screen_x(x: f32) -> f64 {
        let px_per_merc = MapScale::from_zoom(ZOOM).px_per_merc();
        let merc_from_the_centre = f64::from(x - VIEWPORT.center().x) / px_per_merc;
        TRACK_START.1 + merc_from_the_centre * 360.0
    }

    /// A fix drawn past the map rect keeps its icon as long as the icon
    /// reaches into the rect: the query takes the rect
    /// [`tpv_renderer::icon_cull_rect`] gives the icon pass. Further out the
    /// query leaves the fix behind.
    #[rstest]
    #[case::inside_the_icon_cull_rect(tpv_renderer::icon_cull_rect(VIEWPORT).right() - 1.0, vec![0, 1])]
    #[case::past_the_icon_cull_rect(tpv_renderer::icon_cull_rect(VIEWPORT).right() + 1.0, vec![0])]
    fn a_fix_past_the_map_rect_is_collected_inside_the_icon_cull_rect(
        #[case] x: f32,
        #[case] expected: Vec<usize>,
    ) {
        let files = one_file_over(&[TRACK_START, (TRACK_START.0, longitude_at_screen_x(x))]);

        let visible = collect(&files, mask_showing(&[DisplayCategory::TrackPoints]));

        assert_eq!(collected_fixes(&visible, test_util::track0()), expected);
    }

    /// A track across the antimeridian is bounded by a box whose two pieces
    /// sit at opposite edges of the Mercator world. The query keeps the whole
    /// viewport for it: both fixes are collected, one on each side of the
    /// wrap.
    ///
    /// The 800 px viewport spans the whole world at [`WHOLE_WORLD_ZOOM`],
    /// which is what puts both sides of the wrap on screen at once.
    #[test]
    fn both_fixes_of_a_track_across_the_antimeridian_are_collected() {
        let files = one_file_over(&[(0.0, 175.0), (0.0, -175.0)]);

        let visible = collect_from(
            &files,
            mask_showing(&[DisplayCategory::TrackPoints]),
            (0.0, 0.0),
            WHOLE_WORLD_ZOOM,
        );

        assert_eq!(collected_fixes(&visible, test_util::track0()), vec![0, 1]);
    }

    /// Fixes one second apart at `positions`, given as (latitude, longitude)
    /// in degrees.
    fn fixes_at(positions: &[(f64, f64)]) -> Vec<NavPoint> {
        let start = Timestamp::UNIX_EPOCH;
        positions
            .iter()
            .zip(0_i64..)
            .map(|(&(lat, lon), second)| {
                tests::nav_at(start + SignedDuration::from_secs(second), lat, lon)
            })
            .collect()
    }

    fn file_over(positions: &[(f64, f64)]) -> Vec<LoadedFile> {
        vec![gt_test_utils::loaded_file_with_tracks(vec![
            gt_test_utils::loaded_track_with_points(fixes_at(positions)),
        ])]
    }

    /// An eastbound equatorial crossing running 179.0° E to 180.5° E:
    /// 1.5° of longitude, 166.79 km long.
    fn antimeridian_file() -> Vec<LoadedFile> {
        file_over(&[(0.0, 179.0), (0.0, 179.5), (0.0, -179.9), (0.0, -179.5)])
    }

    fn visible_bounds(files: &[LoadedFile]) -> GeoBounds {
        compute_visible_bounding_box(
            files,
            &tests::vis_all_visible(),
            &GlobalFilter::default(),
            DisplayMask::default(),
        )
        .expect("the file has visible points")
    }

    /// Opening a Pacific recording frames the map through `adopt_new_files`
    /// and [`zoom_to_fit`], which centres on the track's own centre meridian,
    /// 179.75° E, and zooms in on the 1.5° the track covers:
    /// `log2(800 · 0.8 · 360 / (256 · 1.5))` is 9.23, while the long way
    /// around the planet gives 1.32.
    #[test]
    fn zoom_to_fit_across_the_antimeridian_centres_on_the_track_and_frames_its_arc() {
        let files = antimeridian_file();
        let mut map_memory = MapMemory::default();
        zoom_to_fit(&mut map_memory, VIEWPORT, visible_bounds(&files));
        let center = map_memory.detached().expect("centered");
        assert!(
            (center.x() - 179.75).abs() < 0.5,
            "expected the map centered near 179.75° E, got {}",
            center.x()
        );
        assert!(
            map_memory.zoom() > 8.0,
            "a 166.79 km track was framed at zoom {}",
            map_memory.zoom()
        );
    }

    /// A track clear of the antimeridian is framed on itself: the same
    /// formula, at a longitude range of 0.04°, zooms all the way in.
    #[test]
    fn zoom_to_fit_over_a_local_track_frames_it() {
        let files = file_over(&[(55.67, 12.55), (55.69, 12.59)]);
        let mut map_memory = MapMemory::default();
        zoom_to_fit(&mut map_memory, VIEWPORT, visible_bounds(&files));
        let center = map_memory.detached().expect("centered");
        assert!((center.x() - 12.57).abs() < 1e-9, "lon {}", center.x());
        assert!((center.y() - 55.68).abs() < 1e-9, "lat {}", center.y());
        assert!(map_memory.zoom() > 12.0, "zoom {}", map_memory.zoom());
    }

    /// A single-fix track gives a zero-sized box: [`zoom_to_fit`]'s floor on
    /// the span keeps the zoom finite and clamped to the map's maximum.
    #[test]
    fn zoom_to_fit_over_a_single_fix_clamps_to_the_maximum_zoom() {
        let files = file_over(&[(55.67, 12.55)]);
        let mut map_memory = MapMemory::default();
        zoom_to_fit(&mut map_memory, VIEWPORT, visible_bounds(&files));
        assert!(
            (map_memory.zoom() - 18.0).abs() < 1e-9,
            "{}",
            map_memory.zoom()
        );
    }

    /// A track that circles a pole is bounded by the cap over every meridian,
    /// so the fit sizes from the cap's 22.24 km diameter. Read as 360° of
    /// longitude, the same box frames the whole globe at zoom 1.32. The cap
    /// centres at 89.95°, which Web Mercator does not reach, so the map stops
    /// at the parallel the projection ends on.
    #[test]
    fn zoom_to_fit_around_the_pole_frames_the_cap_and_centres_at_the_projection_limit() {
        let files = file_over(AROUND_THE_NORTH_POLE);
        let mut map_memory = MapMemory::default();
        zoom_to_fit(&mut map_memory, VIEWPORT, visible_bounds(&files));
        assert!(
            map_memory.zoom() > 8.0,
            "a 22.24 km track around the pole was framed at zoom {}",
            map_memory.zoom()
        );
        let center = map_memory.detached().expect("centered");
        assert!(
            (center.y() - mercator::MAX_LATITUDE_DEGREES).abs() < 1e-9,
            "centered on {}° N",
            center.y()
        );
    }

    /// A fit spans the ground the track covers, wherever on the globe it
    /// lies. The map's scale at the centre and zoom the fit chose turns the
    /// share of the viewport it fills back into metres.
    #[rstest]
    #[case::at_the_equator(&[(0.0, 0.0), (0.0, 0.3473)])]
    #[case::at_eighty_north(&[(80.0, 0.0), (80.0, 2.0)])]
    #[case::around_the_south_pole(AROUND_THE_SOUTH_POLE)]
    fn zoom_to_fit_frames_the_width_of_the_track(#[case] positions: &[(f64, f64)]) {
        let files = file_over(positions);
        let mut map_memory = MapMemory::default();
        zoom_to_fit(&mut map_memory, VIEWPORT, visible_bounds(&files));

        let framed_m =
            VIEWPORT.width() as f64 * FIT_FILL / pixels_per_meter_at_the_map_center(&map_memory);
        let track_positions: Vec<(Latitude, Longitude)> = positions
            .iter()
            .map(|&(lat, lon)| (Latitude::new(lat), Longitude::new(lon)))
            .collect();
        let track_m = gt_geo_math::point_set_diameter_m(&track_positions);
        assert!(
            (framed_m / track_m - 1.0).abs() < 0.02,
            "framed {framed_m:.0} m of a {track_m:.0} m wide track at zoom {}",
            map_memory.zoom()
        );
    }

    /// A track 1° of latitude tall and 0.1° of longitude wide, centred on
    /// `center_lat_degrees`.
    fn tall_narrow_track(center_lat_degrees: f64) -> Vec<(f64, f64)> {
        vec![
            (center_lat_degrees - 0.5, 0.0),
            (center_lat_degrees + 0.5, 0.1),
        ]
    }

    /// A fit spans the ground the track covers north to south, wherever on
    /// the globe it lies. Web Mercator draws a degree of latitude 1/cos(lat)
    /// as tall as one at the equator, so the further from the equator the
    /// track lies, the further out its fit has to sit.
    #[rstest]
    #[case::straddling_the_equator(0.0)]
    #[case::at_fifty_five_north(55.0)]
    #[case::at_eighty_north(80.0)]
    #[case::at_eighty_four_north(84.0)]
    fn zoom_to_fit_frames_the_height_of_the_track(#[case] center_lat_degrees: f64) {
        let files = file_over(&tall_narrow_track(center_lat_degrees));
        let bounds = visible_bounds(&files);
        let mut map_memory = MapMemory::default();
        zoom_to_fit(&mut map_memory, VIEWPORT, bounds);

        let framed_m =
            VIEWPORT.height() as f64 * FIT_FILL / pixels_per_meter_at_the_map_center(&map_memory);
        let track_m = gt_geo_math::haversine_m(
            bounds.lat.south(),
            bounds.lon.center(),
            bounds.lat.north(),
            bounds.lon.center(),
        );
        assert!(
            (framed_m / track_m - 1.0).abs() < 0.02,
            "framed {framed_m:.0} m of a {track_m:.0} m tall track at zoom {}, drawing it {:.1}× the height the fit frames",
            map_memory.zoom(),
            track_m / framed_m
        );
    }

    /// Mercator's vertical stretch is 1 at the equator, where a degree of
    /// latitude covers 1/360 of the world: a box 1° tall straddling it frames
    /// at `log2(600 · 0.8 · 360 / 256)`.
    #[test]
    fn zoom_to_fit_over_the_equator_sizes_from_the_degree_span() {
        let files = file_over(&tall_narrow_track(0.0));
        let mut map_memory = MapMemory::default();
        zoom_to_fit(&mut map_memory, VIEWPORT, visible_bounds(&files));
        assert!(
            (map_memory.zoom() - 9.399).abs() < 1e-3,
            "zoom {}",
            map_memory.zoom()
        );
    }

    /// The map's scale at the centre and zoom the fit left it at.
    fn pixels_per_meter_at_the_map_center(map_memory: &MapMemory) -> f64 {
        let center = map_memory.detached().expect("centered");
        MapScale::from_zoom(map_memory.zoom()).pixels_per_meter(Latitude::new(center.y()))
    }

    /// What the fit could not show is the caller's to pass on to the user.
    #[rstest]
    #[case::inside_the_projection(&[(55.67, 12.55), (55.69, 12.59)], FitOutcome::Framed)]
    #[case::past_the_northern_limit(
        &[(86.0, 10.0), (87.0, 11.0)],
        FitOutcome::FixesPastTheNorthernLimit
    )]
    #[case::past_the_southern_limit(
        &[(-87.0, 10.0), (-86.0, 11.0)],
        FitOutcome::FixesPastTheSouthernLimit
    )]
    #[case::past_both_limits(&[(-86.0, 10.0), (86.0, 11.0)], FitOutcome::FixesPastBothLimits)]
    fn zoom_to_fit_reports_the_fixes_the_projection_leaves_out(
        #[case] positions: &[(f64, f64)],
        #[case] expected: FitOutcome,
    ) {
        let files = file_over(positions);
        let mut map_memory = MapMemory::default();

        assert_eq!(
            zoom_to_fit(&mut map_memory, VIEWPORT, visible_bounds(&files)),
            expected
        );
    }

    /// The viewport every case here collects from or frames into, in logical pixels.
    const VIEWPORT: egui::Rect =
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(800.0, 600.0));

    /// The zoom every case collects at, unless it states another.
    const ZOOM: f64 = 12.0;

    /// The first fix of every track built here, and the position the map is
    /// centred on unless a case states another.
    const TRACK_START: (f64, f64) = (55.0, 12.0);

    /// The zoom at which [`VIEWPORT`] holds every meridian at once: the world
    /// spans 512 px.
    const WHOLE_WORLD_ZOOM: f64 = 1.0;

    /// A receiver carried around the north pole a quarter turn at a time, on
    /// a ring 22.24 km across.
    const AROUND_THE_NORTH_POLE: &[(f64, f64)] =
        &[(89.9, 0.0), (89.9, 90.0), (89.9, 180.0), (89.9, -90.0)];

    /// The same lap around the south pole, walked the other way.
    const AROUND_THE_SOUTH_POLE: &[(f64, f64)] =
        &[(-89.9, 0.0), (-89.9, -90.0), (-89.9, 180.0), (-89.9, 90.0)];
}

#[cfg(test)]
#[path = "viewport/fit_tests.rs"]
mod fit_tests;
