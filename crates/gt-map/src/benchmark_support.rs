//! Narrow entry points used by Criterion benchmarks in `gt-map`.

use egui::{Mesh, Pos2, Vec2};
use gt_filter::GlobalFilter;
use gt_loaded_files::LoadedFilesView;
use gt_types::{
    FileIdx, GeoBounds, Latitude, LoadedFile, LoadedTrack, Longitude, MercBounds, SpatialPoint,
    TrackIdx, TrackRef,
};
use gt_ui_types::log_matches::LogMatchScope;
use gt_ui_types::{
    DisplayMask, EventMarkerVisibility, GeneratedMarkerVisibility, LogMatch, LogMatches,
    MapEligibility, QueryMatches, SkyGlyphVariant, TrackDataVisibility,
};

use crate::MapFiles;
use crate::collision_grid;
use crate::display_counts::{DisplayCounts, DisplayCountsCache, SuppliedCounts};
use crate::log_match_renderer;
use crate::sky_glyph_renderer::{self, GlyphSelection, GlyphSelectionQuery};
use crate::tec_renderer::{self, TecHeatmapSnapshot};
use crate::transform::{MapScale, MercTransform};
use crate::viewport::{self, MapFrameInputs, MapFramePlan};

/// Opaque handle to the production compiled frame plan used by benchmarks.
pub struct FramePlanBench<'a>(MapFramePlan<'a>);

impl FramePlanBench<'_> {
    /// The production candidate-local resolution path used by hover and marker renderers.
    pub fn spatial_point_visible(&self, point: &SpatialPoint) -> bool {
        self.0.resolve_spatial(point).is_some()
    }
}

/// Borrowed policy inputs used by the frame-plan benchmarks.
#[derive(Clone, Copy)]
pub struct FramePlanInputs<'a> {
    files: &'a [LoadedFile],
    visibility: &'a TrackDataVisibility,
    filter: &'a GlobalFilter,
    query_matches: Option<&'a QueryMatches>,
    generated_marker_visibility: &'a GeneratedMarkerVisibility,
    event_marker_visibility: &'a EventMarkerVisibility,
    display_mask: DisplayMask,
}

impl<'a> FramePlanInputs<'a> {
    pub fn new(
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

/// Compile the production frame plan and keep its private representation behind
/// a narrow benchmark-only wrapper.
pub fn compile_frame_plan<'a>(inputs: FramePlanInputs<'a>, zoom: f64) -> FramePlanBench<'a> {
    FramePlanBench(MapFramePlan::compute(
        MapFrameInputs::new(
            inputs.files,
            inputs.visibility,
            inputs.filter,
            inputs.query_matches,
            inputs.generated_marker_visibility,
            inputs.event_marker_visibility,
            inputs.display_mask,
        ),
        zoom,
    ))
}

#[derive(Default)]
pub struct CountsBench(DisplayCountsCache);

impl CountsBench {
    pub fn get(
        &mut self,
        files: LoadedFilesView<'_>,
        inputs: FramePlanInputs<'_>,
    ) -> DisplayCounts {
        self.0.get(
            MapFiles::Loaded(files),
            inputs.visibility,
            inputs.filter,
            inputs.event_marker_visibility,
            inputs.generated_marker_visibility,
            inputs.query_matches,
            SuppliedCounts::default(),
        )
    }
}

impl FramePlanInputs<'_> {
    pub fn count_elements(self) -> DisplayCounts {
        DisplayCounts::compute(
            self.files,
            self.visibility,
            self.filter,
            self.event_marker_visibility,
            self.generated_marker_visibility,
            self.query_matches,
            SuppliedCounts::default(),
        )
    }

    pub fn fit_bounds(self) -> Option<GeoBounds> {
        viewport::visible_bounds(
            MapEligibility::new(
                self.files,
                self.visibility,
                self.filter,
                self.query_matches,
                self.generated_marker_visibility,
                self.event_marker_visibility,
            )
            .with_display_mask(self.display_mask),
            SkyGlyphVariant::default(),
        )
    }
}

#[derive(Clone, Copy)]
pub struct MapViewSpec {
    pub zoom: f64,
    pub center_lat: Latitude,
    pub center_lon: Longitude,
    pub viewport_size: Vec2,
}

impl MapViewSpec {
    pub fn merc_bounds(self) -> MercBounds {
        self.transform().viewport_merc_bounds(self.rect())
    }

    fn rect(self) -> egui::Rect {
        egui::Rect::from_min_size(Pos2::ZERO, self.viewport_size)
    }

    fn transform(self) -> MercTransform {
        let total_px = MapScale::from_zoom(self.zoom).px_per_merc();
        MercTransform::for_test_view(
            total_px,
            self.center_lat,
            self.center_lon,
            self.rect().center(),
        )
    }
}

#[derive(Default)]
pub struct SkyGlyphBench {
    scratch: GlyphSelection,
}

impl SkyGlyphBench {
    pub fn select(
        &mut self,
        tracks: &[LoadedTrack],
        viewport: MercBounds,
        filter: &GlobalFilter,
        zoom: f64,
        variant: SkyGlyphVariant,
    ) -> usize {
        let cell_merc =
            collision_grid::decimation_cell_merc(sky_glyph_renderer::min_spacing_px(variant), zoom);
        let selected = sky_glyph_renderer::select_glyphs(
            &mut self.scratch,
            tracks.iter().enumerate().map(|(index, track)| {
                (
                    index,
                    TrackRef::new(FileIdx::new(0), TrackIdx::new(index)),
                    track,
                )
            }),
            tracks.len(),
            GlyphSelectionQuery {
                viewport,
                time_window: filter.time_window(),
                cell_merc,
                variant,
            },
            |_, _, point| gt_filter::point_passes_time_filter(point.tpv.time().utc(), filter),
        );
        selected.iter().map(Vec::len).sum()
    }
}

pub fn sky_disc_offset(track: &LoadedTrack, point_index: usize, view: MapViewSpec) -> Option<Vec2> {
    let placed = track.placed_points()?;
    let point = placed.get(point_index)?;
    let transform = view.transform();
    let fix_pos = transform.to_screen(point.merc());
    Some(sky_glyph_renderer::disc_offset(
        placed,
        track.lod.full_point_chunks(),
        point_index,
        &transform,
        point.merc(),
        fix_pos,
        1.0,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TecHoverHit {
    pub latitude_deg: f64,
    pub longitude_deg: f64,
    pub tecu: f64,
}

pub struct TecFrameOutput {
    pub mesh: Mesh,
    pub hover: Option<TecHoverHit>,
}

pub fn tec_heatmap_frame(
    snapshot: &TecHeatmapSnapshot<'_>,
    view: MapViewSpec,
    pointer: Option<Pos2>,
    dark_mode: bool,
    opacity_percent: f32,
) -> TecFrameOutput {
    let rect = view.rect();
    let transform = view.transform();
    let cells = tec_renderer::visible_cells(snapshot, &transform, rect, dark_mode, opacity_percent);
    let mut mesh = Mesh::default();
    for cell in &cells {
        mesh.add_colored_rect(cell.rect, cell.fill);
    }
    let hover = pointer.and_then(|pos| {
        cells
            .iter()
            .find(|cell| cell.rect.contains(pos))
            .map(|cell| TecHoverHit {
                latitude_deg: cell.latitude.as_degrees(),
                longitude_deg: cell.longitude.as_degrees(),
                tecu: cell.content.tecu(),
            })
    });
    TecFrameOutput { mesh, hover }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogMatchFrameCounts {
    pub visible_clusters: usize,
    pub visible_members: usize,
}

#[derive(Clone, Copy, Default)]
pub struct LogMatchBench {
    _private: (),
}

impl LogMatchBench {
    pub fn collect_frame(
        &mut self,
        matches: &LogMatches,
        plan: &FramePlanBench<'_>,
        files: &[LoadedFile],
        filter: &GlobalFilter,
        viewport: MercBounds,
        zoom: f64,
    ) -> LogMatchFrameCounts {
        let spacing_merc =
            collision_grid::decimation_cell_merc(log_match_renderer::CLUSTER_SPACING_PX, zoom);
        let scope = LogMatchScope::from_prepared(files, filter, |track| {
            plan.0
                .prepared_track(track)
                .map(|prepared| prepared.scope())
        });
        let mut drawn_matches: Vec<&LogMatch> = Vec::new();
        let mut visible_clusters = 0_usize;
        let mut visible_members = 0_usize;
        for layer in matches.layers() {
            drawn_matches.clear();
            drawn_matches.extend(scope.matches(layer));
            for cluster in collision_grid::cluster_positions(
                drawn_matches.iter().map(|entry| entry.merc),
                spacing_merc,
                viewport,
            ) {
                visible_clusters += 1;
                visible_members += cluster.members.len();
            }
        }
        LogMatchFrameCounts {
            visible_clusters,
            visible_members,
        }
    }
}
