//! Narrow entry points used by Criterion benchmarks in `gt-map`.

use egui::epaint::ClippedShape;
use egui::{Mesh, Pos2, RawInput, Shape, Stroke, Vec2};
use gt_filter::GlobalFilter;
use gt_jam::dataset::JamDataset;
use gt_loaded_files::LoadedFilesView;
use gt_types::{
    FileIdx, GeoBounds, Latitude, LoadedFile, LoadedTrack, Longitude, MercBounds, SpatialPoint,
    TrackIdx, TrackRef,
};
use gt_ui_types::{
    DisplayMask, EventMarkerVisibility, GeneratedMarkerVisibility, LogMatches, MapEligibility,
    MapHighlight, QueryMatches, SkyGlyphVariant, TrackDataVisibility,
};
use h3o::CellIndex;

use crate::MapFiles;
use crate::collision_grid::{self, PaddedViewport};
use crate::display_counts::{DisplayCounts, DisplayCountsCache, SuppliedCounts};
use crate::icon_mesh::IconMeshLibrary;
use crate::jamming_renderer::{self, JammingGeometryCache};
use crate::log_match_renderer::LogMatchClusterCache;
use crate::sky_glyph_renderer::{self, GlyphSelection, GlyphSelectionQuery};
use crate::tec_renderer::{self, TecHeatmapSnapshot};
use crate::tpv_renderer::{
    self, TpvIconScratch, TrackIconCollectArgs, TrackIconDrawArgs, TrackIconFade,
    TrackIconVisibility,
};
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
    let projected = tec_renderer::ProjectedGrid::project(snapshot.maps.grid(), &transform, rect);
    let mesh = projected.mesh(snapshot, dark_mode, opacity_percent);
    let hover = pointer
        .and_then(|pos| projected.node_at_pointer(snapshot, pos))
        .map(|label| TecHoverHit {
            latitude_deg: label.latitude.as_degrees(),
            longitude_deg: label.longitude.as_degrees(),
            tecu: label.content.tecu(),
        });
    TecFrameOutput { mesh, hover }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogMatchFrameCounts {
    pub visible_clusters: usize,
    pub visible_members: usize,
}

#[derive(Default)]
pub struct LogMatchBench {
    cache: LogMatchClusterCache,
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
        let cached = self
            .cache
            .clusters_for(matches, &plan.0, files, filter, zoom);
        let visible_bounds = PaddedViewport::new(viewport, cached.spacing_merc);
        let mut visible_clusters = 0_usize;
        let mut visible_members = 0_usize;
        for clusters in cached.layers {
            for cluster in clusters
                .iter()
                .filter(|cluster| visible_bounds.contains(cluster.merc))
            {
                visible_clusters += 1;
                visible_members += cluster.entry_indices.len();
            }
        }
        LogMatchFrameCounts {
            visible_clusters,
            visible_members,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JammingHoverHit {
    pub cell: CellIndex,
    pub good: u32,
    pub bad: u32,
    pub low_sample: bool,
}

pub struct JammingFrameOutput {
    pub solid_cells: usize,
    pub hatch_segments: usize,
    pub shapes: Vec<Shape>,
    pub hover: Option<JammingHoverHit>,
}

#[derive(Default)]
pub struct JammingBench {
    cache: JammingGeometryCache,
}

impl JammingBench {
    pub fn frame(
        &mut self,
        dataset: &JamDataset,
        view: MapViewSpec,
        pointer: Option<Pos2>,
        dark_mode: bool,
    ) -> JammingFrameOutput {
        let rect = view.rect();
        let transform = view.transform();
        let geometry = self.cache.geometry_for(dataset);
        let mut hatch_segments = 0_usize;
        let mut shapes = Vec::new();
        let rendered = geometry.render_frame(&transform, rect, dark_mode, |segment, color| {
            shapes.push(Shape::line_segment(
                segment,
                Stroke::new(jamming_renderer::HATCH_STROKE_WIDTH, color),
            ));
            hatch_segments += 1;
        });
        if !rendered.solid_mesh.is_empty() {
            shapes.push(Shape::mesh(rendered.solid_mesh));
        }
        let hover = pointer
            .and_then(|pos| geometry.cell_at_pointer(&transform, pos))
            .map(|cell| JammingHoverHit {
                cell: cell.observation.cell,
                good: cell.observation.good,
                bad: cell.observation.bad,
                low_sample: cell.low_sample,
            });
        JammingFrameOutput {
            solid_cells: rendered.solid_cells,
            hatch_segments,
            shapes,
            hover,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TpvIconFadeMode {
    AllVisible,
    PerFix,
}

impl TpvIconFadeMode {
    const fn to_fade(self) -> TrackIconFade {
        match self {
            Self::AllVisible => TrackIconFade::AllVisible,
            Self::PerFix => TrackIconFade::PerFix,
        }
    }
}

pub struct TpvIconFrameOutput {
    shapes: Vec<ClippedShape>,
}

impl TpvIconFrameOutput {
    pub fn circle_count(&self) -> usize {
        self.shapes
            .iter()
            .filter(|clipped| matches!(clipped.shape, Shape::Circle(_)))
            .count()
    }

    pub fn mesh_count(&self) -> usize {
        self.shapes
            .iter()
            .filter(|clipped| matches!(clipped.shape, Shape::Mesh(_)))
            .count()
    }

    pub fn mesh_vertex_count(&self) -> usize {
        self.shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Mesh(mesh) => Some(mesh.vertices.len()),
                _ => None,
            })
            .sum()
    }
}

pub struct TpvIconBench {
    egui_ctx: egui::Context,
    icon_meshes: Option<IconMeshLibrary>,
    scratch: TpvIconScratch,
}

impl Default for TpvIconBench {
    fn default() -> Self {
        Self {
            egui_ctx: egui::Context::default(),
            icon_meshes: IconMeshLibrary::embedded().ok(),
            scratch: TpvIconScratch::default(),
        }
    }
}

impl TpvIconBench {
    pub fn draw_track(
        &mut self,
        track_ref: TrackRef,
        track: &LoadedTrack,
        viewport_fixes: &[usize],
        view: MapViewSpec,
        fade: TpvIconFadeMode,
        plan: &FramePlanBench<'_>,
    ) -> TpvIconFrameOutput {
        let Some(entry) = plan.0.entry(track_ref) else {
            return TpvIconFrameOutput { shapes: Vec::new() };
        };
        let rect = view.rect();
        let view_rect = tpv_renderer::icon_cull_rect(rect);
        let transform = view.transform();
        let style = tpv_renderer::frame_style(view.zoom);
        let highlight = MapHighlight::default();
        let icon_meshes = self.icon_meshes.as_ref();
        let scratch = &mut self.scratch;
        let output = self.egui_ctx.run_ui(
            RawInput {
                screen_rect: Some(rect),
                ..RawInput::default()
            },
            |ui| {
                tpv_renderer::draw_track_icons(
                    ui,
                    scratch,
                    &TrackIconDrawArgs {
                        track_ref,
                        track,
                        collect: TrackIconCollectArgs {
                            view_rect,
                            viewport_fixes,
                            walked_level_indices: None,
                            visibility: TrackIconVisibility {
                                real_fixes: entry.fade().is_some(),
                                ghost_fixes: entry.ghost_fixes(),
                            },
                            style: &style,
                            fade: fade.to_fade(),
                            transform: &transform,
                        },
                        highlight: &highlight,
                        icon_meshes,
                    },
                    |pi| plan.0.fix_is_semantically_present(track_ref, pi),
                );
            },
        );
        TpvIconFrameOutput {
            shapes: output.shapes,
        }
    }
}
