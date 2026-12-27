//! The aircraft-interference overlay: one filled polygon per H3 cell,
//! drawn beneath every track renderer.
//!
//! Cells whose aircraft count is too small for their share to mean anything
//! draw hatched, so they stay visible and stay distinguishable from a
//! measured value.

use egui::epaint::{Vertex, WHITE_UV};
use egui::{Color32, Mesh, Pos2, RichText, Shape, Stroke, Ui, Vec2};
use gt_jam::dataset::{JamDataset, JamDatasetId};
use gt_jam::wire::HexObservation;
use gt_types::mercator::MercPoint;
use gt_types::{Latitude, Longitude, MercBounds, mercator};
use gt_ui_theme::INTERFERENCE_FILL_ALPHA;
use h3o::{CellIndex, LatLng};
use jiff::civil::Date;
use smallvec::SmallVec;
use walkers::{MapMemory, Plugin, Projector};

use crate::hover_labels::{HoverLabelEntry, HoverLabelStack};
use crate::transform::MercTransform;

/// Whether `observation` has enough aircraft for its share to be drawn as a
/// measured value.
pub(crate) const fn is_low_sample(observation: &HexObservation) -> bool {
    observation.aircraft() < MIN_AIRCRAFT_FOR_SOLID_FILL
}

#[derive(Default)]
pub(crate) struct JammingGeometryCache {
    cached: Option<CachedJammingGeometry>,
    #[cfg(test)]
    rebuilds: usize,
}

impl JammingGeometryCache {
    pub(crate) fn clear(&mut self) {
        self.cached = None;
    }

    pub(crate) fn geometry_for(&mut self, dataset: &JamDataset) -> &CachedJammingGeometry {
        let id = dataset.id();
        if self
            .cached
            .as_ref()
            .is_some_and(|entry| entry.dataset_id != id)
        {
            self.cached = None;
        }
        self.cached.get_or_insert_with(|| {
            #[cfg(test)]
            {
                self.rebuilds += 1;
            }
            CachedJammingGeometry::build(dataset)
        })
    }
}

/// Pre-computed antimeridian-unwrapped Mercator polygons for one [`JamDataset`].
pub(crate) struct CachedJammingGeometry {
    dataset_id: JamDatasetId,
    day: Date,
    /// Sorted by `observation.cell`, matching [`JamDataset`].
    cells: Vec<CachedJamCell>,
    vertices: Vec<MercPoint>,
}

impl CachedJammingGeometry {
    pub(crate) fn build(dataset: &JamDataset) -> Self {
        let mut cells = Vec::with_capacity(dataset.len());
        let mut vertices = Vec::with_capacity(dataset.len().saturating_mul(HEXAGON_VERTICES));

        for observation in dataset.observations() {
            let Some(rate) = observation.rate() else {
                continue;
            };
            let boundary = observation.cell.boundary();
            if boundary.len() < MIN_POLYGON_VERTICES {
                continue;
            }
            let Ok(vertex_start) = u32::try_from(vertices.len()) else {
                break;
            };
            let Ok(vertex_len) = u8::try_from(boundary.len()) else {
                continue;
            };
            let center = LatLng::from(observation.cell);
            let center_x =
                mercator::normalize(Latitude::new(center.lat()), Longitude::new(center.lng())).x;

            let mut x_min = f64::INFINITY;
            let mut x_max = f64::NEG_INFINITY;
            let mut y_min = f64::INFINITY;
            let mut y_max = f64::NEG_INFINITY;
            for vertex in boundary.iter() {
                let mut merc =
                    mercator::normalize(Latitude::new(vertex.lat()), Longitude::new(vertex.lng()));
                // A cell straddling the antimeridian has vertices normalising
                // to both edges of the world. Each vertex moves onto the turn
                // of the world its cell centre is on, keeping the polygon one
                // cell wide.
                if merc.x - center_x > HALF_WORLD_WIDTH {
                    merc.x -= WORLD_WIDTH;
                } else if center_x - merc.x > HALF_WORLD_WIDTH {
                    merc.x += WORLD_WIDTH;
                }
                x_min = x_min.min(merc.x);
                x_max = x_max.max(merc.x);
                y_min = y_min.min(merc.y);
                y_max = y_max.max(merc.y);
                vertices.push(merc);
            }

            let color = gt_ui_theme::interference_color(rate.bad_fraction);
            cells.push(CachedJamCell {
                observation: *observation,
                low_sample: is_low_sample(observation),
                fill_dark: color
                    .resolve(true)
                    .gamma_multiply_u8(INTERFERENCE_FILL_ALPHA),
                fill_light: color
                    .resolve(false)
                    .gamma_multiply_u8(INTERFERENCE_FILL_ALPHA),
                merc_bounds: MercBounds {
                    x_min,
                    x_max,
                    y_min,
                    y_max,
                },
                vertex_start,
                vertex_len,
            });
        }

        Self {
            dataset_id: dataset.id(),
            day: dataset.day(),
            cells,
            vertices,
        }
    }

    pub(crate) const fn day(&self) -> Date {
        self.day
    }

    pub(crate) fn render_frame(
        &self,
        transform: &MercTransform,
        rect: egui::Rect,
        dark_mode: bool,
        mut on_hatch: impl FnMut([Pos2; 2], Color32),
    ) -> RenderedJammingCells {
        let cull_bounds = transform.viewport_merc_bounds(rect.expand(HATCH_STROKE_WIDTH));
        let mut solid_mesh = Mesh::default();
        let mut solid_cells = 0_usize;
        let mut outline: SmallVec<[Pos2; MAX_CELL_VERTICES]> = SmallVec::new();
        let mut edges: SmallVec<[InwardEdge; MAX_CELL_VERTICES]> = SmallVec::new();

        for cell in &self.cells {
            if !cell.merc_bounds.intersects(cull_bounds) {
                continue;
            }
            let vertices = self.cell_vertices(cell);
            if vertices.len() < MIN_POLYGON_VERTICES {
                continue;
            }
            let fill = cell.fill(dark_mode);
            if cell.low_sample {
                project_cell_outline(vertices, transform, &mut outline);
                emit_hatch_segments(&outline, fill, &mut edges, &mut on_hatch);
            } else {
                push_convex_polygon(&mut solid_mesh, vertices, transform, fill);
                solid_cells += 1;
            }
        }

        RenderedJammingCells {
            solid_mesh,
            solid_cells,
        }
    }

    /// Tests the pointer's H3 cell and its ring-1 neighbours because straight
    /// Web Mercator edges diverge from spherical H3 boundaries at high latitudes.
    pub(crate) fn cell_at_pointer(
        &self,
        transform: &MercTransform,
        pointer: Pos2,
    ) -> Option<&CachedJamCell> {
        let merc = MercPoint {
            x: transform.merc_x_from_screen(pointer.x),
            y: transform.merc_y_from_screen(pointer.y),
        };
        let (lat, lon) = mercator::denormalize(merc);
        let center_cell = LatLng::new(lat, lon).ok()?.to_cell(gt_jam::H3_RESOLUTION);
        let mut candidates: SmallVec<[CellIndex; RING_ONE_MAX_CELLS]> = center_cell.grid_disk(1);
        candidates.sort_unstable();
        let mut outline: SmallVec<[Pos2; MAX_CELL_VERTICES]> = SmallVec::new();
        let mut edges: SmallVec<[InwardEdge; MAX_CELL_VERTICES]> = SmallVec::new();

        for candidate in candidates {
            let Ok(index) = self
                .cells
                .binary_search_by_key(&candidate, |cell| cell.observation.cell)
            else {
                continue;
            };
            let Some(cell) = self.cells.get(index) else {
                continue;
            };
            project_cell_outline(self.cell_vertices(cell), transform, &mut outline);
            if contains_point_with_scratch(&outline, pointer, &mut edges) {
                return Some(cell);
            }
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn opaque_mesh(
        &self,
        transform: &MercTransform,
        rect: egui::Rect,
        dark_mode: bool,
    ) -> Mesh {
        let cull_bounds = transform.viewport_merc_bounds(rect);
        let mut mesh = Mesh::default();
        for cell in &self.cells {
            if !cell.merc_bounds.intersects(cull_bounds) {
                continue;
            }
            let Some(rate) = cell.observation.rate() else {
                continue;
            };
            let fill = gt_ui_theme::interference_color(rate.bad_fraction).resolve(dark_mode);
            push_convex_polygon(&mut mesh, self.cell_vertices(cell), transform, fill);
        }
        mesh
    }

    fn cell_vertices(&self, cell: &CachedJamCell) -> &[MercPoint] {
        let Ok(start) = usize::try_from(cell.vertex_start) else {
            return &[];
        };
        let end = start.saturating_add(usize::from(cell.vertex_len));
        self.vertices.get(start..end).unwrap_or(&[])
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CachedJamCell {
    pub(crate) observation: HexObservation,
    pub(crate) low_sample: bool,
    fill_dark: Color32,
    fill_light: Color32,
    merc_bounds: MercBounds,
    vertex_start: u32,
    vertex_len: u8,
}

impl CachedJamCell {
    const fn fill(self, dark_mode: bool) -> Color32 {
        if dark_mode {
            self.fill_dark
        } else {
            self.fill_light
        }
    }
}

pub(crate) struct RenderedJammingCells {
    pub(crate) solid_mesh: Mesh,
    #[cfg_attr(
        not(any(test, feature = "test-util")),
        expect(dead_code, reason = "read by benchmarks and tests")
    )]
    pub(crate) solid_cells: usize,
}

/// The overlay plugin. Registered before every track renderer, so the cells
/// sit beneath the track ink.
pub(crate) struct JammingRenderer<'a> {
    geometry: &'a CachedJammingGeometry,
    /// Where the cell under the pointer puts its label, under the labels of
    /// every layer drawn over the cells.
    hover_labels: &'a HoverLabelStack,
}

impl<'a> JammingRenderer<'a> {
    pub(crate) const fn new(
        geometry: &'a CachedJammingGeometry,
        hover_labels: &'a HoverLabelStack,
    ) -> Self {
        Self {
            geometry,
            hover_labels,
        }
    }
}

impl Plugin for JammingRenderer<'_> {
    fn run(
        self: Box<Self>,
        ui: &mut Ui,
        response: &egui::Response,
        projector: &Projector,
        map_memory: &MapMemory,
    ) {
        let transform = MercTransform::new(projector, map_memory, ui.max_rect().center());
        let painter = ui.painter();
        let rendered = self.geometry.render_frame(
            &transform,
            ui.max_rect(),
            ui.visuals().dark_mode,
            |segment, color| {
                painter.line_segment(segment, Stroke::new(HATCH_STROKE_WIDTH, color));
            },
        );
        if !rendered.solid_mesh.is_empty() {
            painter.add(Shape::mesh(rendered.solid_mesh));
        }

        let Some(pointer) = response.hovered().then(|| response.hover_pos()).flatten() else {
            return;
        };
        if let Some(cell) = self.geometry.cell_at_pointer(&transform, pointer) {
            self.hover_labels.push(HoverLabelEntry::InterferenceCell(
                InterferenceCellLabel::of(cell, self.geometry.day()),
            ));
        }
    }
}

/// The tally behind the cell under the pointer, formatted for hover display.
pub(crate) struct InterferenceCellLabel {
    observation: HexObservation,
    low_sample: bool,
    day: Date,
}

impl InterferenceCellLabel {
    fn of(cell: &CachedJamCell, day: Date) -> Self {
        Self {
            observation: cell.observation,
            low_sample: cell.low_sample,
            day,
        }
    }

    pub(crate) fn show(&self, ui: &mut Ui) {
        let Some(rate) = self.observation.rate() else {
            return;
        };
        for line in gt_jam::text::cell_summary(
            &self.day.to_string(),
            self.observation.good,
            self.observation.bad,
            rate.percent(),
        ) {
            ui.label(line);
        }
        if self.low_sample {
            ui.label(RichText::new(gt_jam::text::LOW_SAMPLE_CAVEAT).italics());
        }
    }
}

#[derive(Clone, Copy)]
struct InwardEdge {
    vertex: Pos2,
    inward: Vec2,
}

fn project_cell_outline(
    vertices: &[MercPoint],
    transform: &MercTransform,
    out: &mut SmallVec<[Pos2; MAX_CELL_VERTICES]>,
) {
    out.clear();
    for &merc in vertices {
        out.push(transform.to_screen(merc));
    }
}

fn push_convex_polygon(
    mesh: &mut Mesh,
    vertices: &[MercPoint],
    transform: &MercTransform,
    fill: Color32,
) {
    let Ok(base) = u32::try_from(mesh.vertices.len()) else {
        return;
    };
    let Ok(count) = u32::try_from(vertices.len()) else {
        return;
    };
    if count < MIN_POLYGON_VERTICES as u32 || base.checked_add(count).is_none() {
        return;
    }
    for &merc in vertices {
        mesh.vertices.push(Vertex {
            pos: transform.to_screen(merc),
            uv: WHITE_UV,
            color: fill,
        });
    }
    for offset in 1..(count - 1) {
        mesh.indices
            .extend_from_slice(&[base, base + offset, base + offset + 1]);
    }
}

fn emit_hatch_segments(
    outline: &[Pos2],
    fill: Color32,
    edges: &mut SmallVec<[InwardEdge; MAX_CELL_VERTICES]>,
    on_hatch: &mut impl FnMut([Pos2; 2], Color32),
) {
    let Some(bounds) = bounding_rect(outline) else {
        return;
    };
    collect_inward_edges(outline, edges);
    if edges.len() < MIN_POLYGON_VERTICES {
        return;
    }
    let span = bounds.width() + bounds.height();
    let mut offset = 0.0;
    while offset < span {
        let line = [
            Pos2::new(bounds.left() + offset, bounds.top()),
            Pos2::new(bounds.left(), bounds.top() + offset),
        ];
        if let Some(clipped) = clip_to_inward_edges(line, edges) {
            on_hatch(clipped, fill);
        }
        offset += HATCH_SPACING_PX;
    }
}

fn contains_point_with_scratch(
    polygon: &[Pos2],
    point: Pos2,
    edges: &mut SmallVec<[InwardEdge; MAX_CELL_VERTICES]>,
) -> bool {
    if polygon.len() < MIN_POLYGON_VERTICES {
        return false;
    }
    collect_inward_edges(polygon, edges);
    edges
        .iter()
        .all(|edge| (point - edge.vertex).dot(edge.inward) >= 0.0)
}

/// Twice the signed area of a polygon. Negative when vertices wind the other
/// way, which determines which side of an edge the interior lies on.
fn signed_area_x2(polygon: &[Pos2]) -> f32 {
    polygon
        .iter()
        .enumerate()
        .filter_map(|(index, &vertex)| {
            let next = polygon.get((index + 1) % polygon.len())?;
            Some(vertex.x * next.y - next.x * vertex.y)
        })
        .sum()
}

/// Fill `out` with each edge's start vertex and inward normal. The winding is
/// measured from `polygon` because Web Mercator flips y.
fn collect_inward_edges(polygon: &[Pos2], out: &mut SmallVec<[InwardEdge; MAX_CELL_VERTICES]>) {
    out.clear();
    if polygon.len() < MIN_POLYGON_VERTICES {
        return;
    }
    let winding = if signed_area_x2(polygon) < 0.0 {
        -1.0
    } else {
        1.0
    };
    for (index, &vertex) in polygon.iter().enumerate() {
        let Some(&next) = polygon.get((index + 1) % polygon.len()) else {
            continue;
        };
        let edge = next - vertex;
        out.push(InwardEdge {
            vertex,
            inward: egui::vec2(-edge.y, edge.x) * winding,
        });
    }
}

fn clip_to_inward_edges(segment: [Pos2; 2], edges: &[InwardEdge]) -> Option<[Pos2; 2]> {
    let [from, to] = segment;
    let direction = to - from;
    let (mut enter, mut leave) = (0.0_f32, 1.0_f32);

    for edge in edges {
        let denominator = direction.dot(edge.inward);
        let distance = (edge.vertex - from).dot(edge.inward);

        if denominator.abs() < f32::EPSILON {
            if distance > 0.0 {
                return None;
            }
            continue;
        }
        let t = distance / denominator;
        if denominator > 0.0 {
            enter = enter.max(t);
        } else {
            leave = leave.min(t);
        }
        if enter > leave {
            return None;
        }
    }
    Some([from + direction * enter, from + direction * leave])
}

fn bounding_rect(outline: &[Pos2]) -> Option<egui::Rect> {
    let first = outline.first()?;
    let mut rect = egui::Rect::from_min_max(*first, *first);
    for point in outline {
        rect.extend_with(*point);
    }
    Some(rect)
}

/// Aircraft below which a cell's share carries no weight and the cell draws
/// hatched. gpsjam publishes cells with as few as two aircraft, where one
/// bad report reads as 50 %.
pub const MIN_AIRCRAFT_FOR_SOLID_FILL: u32 = 5;

pub(crate) const HATCH_STROKE_WIDTH: f32 = 1.0;

/// Span of the whole world in normalised Mercator x, which is what a
/// longitude past the antimeridian wraps by.
const WORLD_WIDTH: f64 = 1.0;

const HALF_WORLD_WIDTH: f64 = WORLD_WIDTH / 2.0;

/// Spacing between hatch lines, in pixels.
const HATCH_SPACING_PX: f32 = 6.0;

const MIN_POLYGON_VERTICES: usize = 3;

const HEXAGON_VERTICES: usize = 6;

/// H3 cells have 5 or 6 vertices, and at most 10 when face-edge distortion
/// vertices appear.
const MAX_CELL_VERTICES: usize = 10;

/// Center cell plus at most 6 immediate neighbours from `grid_disk(1)`.
const RING_ONE_MAX_CELLS: usize = 7;

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use h3o::LatLng;
    use rstest::rstest;

    use super::*;
    use crate::test_util;

    fn baltic_view() -> (CellIndex, MercTransform, egui::Rect) {
        let cell = CellIndex::from_str(BALTIC).expect("cell index");
        let center = LatLng::from(cell);
        let rect =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(CANVAS_PX, CANVAS_PX));
        let transform = MercTransform::for_test_view(
            TEST_VIEW_TOTAL_PX,
            Latitude::new(center.lat()),
            Longitude::new(center.lng()),
            rect.center(),
        );
        (cell, transform, rect)
    }

    fn observation(hex: &str, good: u32, bad: u32) -> HexObservation {
        HexObservation {
            cell: CellIndex::from_str(hex).expect("cell index"),
            good,
            bad,
        }
    }

    fn projected_outline(cell: CellIndex, transform: &MercTransform) -> Vec<Pos2> {
        let dataset = JamDataset::new(
            Date::constant(2026, 7, 20),
            vec![HexObservation {
                cell,
                good: 100,
                bad: 1,
            }],
        );
        let geometry = CachedJammingGeometry::build(&dataset);
        let cached = geometry.cells.first().expect("one cached cell");
        let mut outline = SmallVec::new();
        project_cell_outline(geometry.cell_vertices(cached), transform, &mut outline);
        outline.into_vec()
    }

    fn contains_point(polygon: &[Pos2], point: Pos2) -> bool {
        let mut edges = SmallVec::new();
        contains_point_with_scratch(polygon, point, &mut edges)
    }

    fn clip_to_convex(segment: [Pos2; 2], polygon: &[Pos2]) -> Option<[Pos2; 2]> {
        let mut edges = SmallVec::new();
        collect_inward_edges(polygon, &mut edges);
        clip_to_inward_edges(segment, &edges)
    }

    fn brute_force_cell_at_pointer<'a>(
        geometry: &'a CachedJammingGeometry,
        transform: &MercTransform,
        pointer: Pos2,
    ) -> Option<&'a CachedJamCell> {
        let mut outline = SmallVec::new();
        let mut edges = SmallVec::new();
        geometry.cells.iter().find(|cell| {
            project_cell_outline(geometry.cell_vertices(cell), transform, &mut outline);
            contains_point_with_scratch(&outline, pointer, &mut edges)
        })
    }

    #[rstest]
    #[case::one_aircraft(1, 0, true)]
    #[case::four_aircraft(3, 1, true)]
    #[case::exactly_the_threshold(4, 1, false)]
    #[case::many_aircraft(400, 12, false)]
    fn low_sample_follows_the_aircraft_count(
        #[case] good: u32,
        #[case] bad: u32,
        #[case] expected: bool,
    ) {
        assert_eq!(is_low_sample(&observation(BALTIC, good, bad)), expected);
    }

    #[test]
    fn a_cell_projects_to_a_polygon() {
        let transform = MercTransform::for_test(1024.0);
        let cell = CellIndex::from_str(BALTIC).expect("cell index");
        let outline = projected_outline(cell, &transform);
        assert!(outline.len() >= 5, "an H3 cell has 5 or 6 vertices");
    }

    #[test]
    fn a_cell_on_the_antimeridian_stays_one_cell_wide() {
        let position = LatLng::new(0.0, 179.99).expect("a position");
        let cell = position.to_cell(gt_jam::H3_RESOLUTION);
        let longitudes: Vec<f64> = cell.boundary().iter().map(|vertex| vertex.lng()).collect();
        assert!(
            longitudes.iter().any(|lng| *lng > 0.0) && longitudes.iter().any(|lng| *lng < 0.0),
            "{cell} was picked for straddling the antimeridian, got {longitudes:?}"
        );

        let outline = projected_outline(cell, &MercTransform::for_test(WORLD_PX));
        let bounds = bounding_rect(&outline).expect("bounds");
        let widest_a_cell_can_project = WORLD_PX as f32 / 100.0;
        assert!(
            bounds.width() < widest_a_cell_can_project,
            "the cell projected {} px of the {WORLD_PX} px world",
            bounds.width()
        );
    }

    #[test]
    fn only_cells_in_the_window_are_rendered() {
        let day = Date::constant(2026, 7, 20);
        let baltic = observation(BALTIC, 100, 3);
        let wyoming = observation("8426b45ffffffff", 100, 3);
        let dataset = JamDataset::new(day, vec![baltic, wyoming]);
        let geometry = CachedJammingGeometry::build(&dataset);

        let (_, transform, rect) = baltic_view();
        let rendered = geometry.render_frame(&transform, rect, true, |_, _| {});
        assert_eq!(rendered.solid_cells, 1);
    }

    #[test]
    fn a_centred_cell_covers_the_middle_of_the_viewport() {
        let (cell, transform, rect) = baltic_view();

        let outline = projected_outline(cell, &transform);
        let bounds = bounding_rect(&outline).expect("bounds");
        assert!(
            bounds.contains(rect.center()),
            "the cell should cover the viewport centre, got {bounds:?}"
        );
        assert!(
            bounds.width() < rect.width() && bounds.height() < rect.height(),
            "a 22 km cell should fit inside a 100 km view, got {bounds:?}"
        );
    }

    #[test]
    fn a_ring_of_cells_renders_solid_mesh_and_hatch_segments() {
        let (cell, transform, rect) = baltic_view();
        let center = LatLng::from(cell);
        let dataset = test_util::an_interference_ring_around((center.lat(), center.lng()));
        let expected_low_sample = dataset.observations().filter(|o| is_low_sample(o)).count();
        let expected_solid = dataset.len() - expected_low_sample;

        let geometry = CachedJammingGeometry::build(&dataset);
        let mut hatch_segments = 0_usize;
        let rendered = geometry.render_frame(&transform, rect, true, |_, _| {
            hatch_segments += 1;
        });

        assert_eq!(rendered.solid_cells, expected_solid);
        assert_eq!(expected_low_sample, 2);
        assert!(hatch_segments > 0, "low-sample cells emit hatch segments");
        assert_eq!(rendered.solid_mesh.vertices.len(), expected_solid * 6);
        assert_eq!(rendered.solid_mesh.indices.len(), expected_solid * 12);
    }

    #[test]
    fn solid_mesh_triangulates_pentagons_and_hexagons_with_triangle_fans() {
        let pentagon = gt_jam::H3_RESOLUTION
            .pentagons()
            .next()
            .expect("resolution 4 has pentagons");
        assert_eq!(pentagon.boundary().len(), 5);
        let neighbor_hex = pentagon
            .grid_disk::<Vec<_>>(1)
            .into_iter()
            .find(|&cell| cell != pentagon && cell.boundary().len() == 6)
            .expect("pentagon has hexagonal neighbours");

        let dataset = JamDataset::new(
            Date::constant(2026, 7, 20),
            vec![
                HexObservation {
                    cell: pentagon,
                    good: 20,
                    bad: 1,
                },
                HexObservation {
                    cell: neighbor_hex,
                    good: 20,
                    bad: 1,
                },
            ],
        );
        let geometry = CachedJammingGeometry::build(&dataset);
        let center = LatLng::from(pentagon);
        let rect =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(CANVAS_PX, CANVAS_PX));
        let transform = MercTransform::for_test_view(
            TEST_VIEW_TOTAL_PX,
            Latitude::new(center.lat()),
            Longitude::new(center.lng()),
            rect.center(),
        );

        let rendered = geometry.render_frame(&transform, rect, true, |_, _| {});
        assert_eq!(rendered.solid_cells, 2);
        assert_eq!(rendered.solid_mesh.vertices.len(), 5 + 6);
        // 5-vertex pentagon -> 3 fan triangles (9 indices), 6-vertex hexagon -> 4 (12 indices).
        assert_eq!(rendered.solid_mesh.indices.len(), 9 + 12);

        let hit = geometry
            .cell_at_pointer(&transform, rect.center())
            .expect("pentagon under centre");
        assert_eq!(hit.observation.cell, pentagon);
    }

    #[test]
    fn geometry_cache_reuses_same_dataset_and_rebuilds_for_new_dataset() {
        let day = Date::constant(2026, 7, 20);
        let first = JamDataset::new(day, vec![observation(BALTIC, 100, 3)]);
        let second = JamDataset::new(day, vec![observation(BALTIC, 100, 3)]);

        let mut cache = JammingGeometryCache::default();
        let _ = cache.geometry_for(&first);
        let _ = cache.geometry_for(&first);
        assert_eq!(cache.rebuilds, 1);

        let _ = cache.geometry_for(&second);
        assert_eq!(cache.rebuilds, 2);

        cache.clear();
        let _ = cache.geometry_for(&second);
        assert_eq!(cache.rebuilds, 3);
    }

    #[rstest]
    #[case::clear(0.0)]
    #[case::below_the_low_breakpoint(0.01)]
    #[case::at_the_low_breakpoint(0.02)]
    #[case::between(0.05)]
    #[case::at_the_high_breakpoint(0.10)]
    #[case::heavy(0.5)]
    fn the_ramp_reddens_with_the_share(#[case] fraction: f32) {
        let color = gt_ui_theme::interference_color(fraction).dark();
        let clear = gt_ui_theme::interference_color(0.0).dark();
        assert!(
            color.r() >= clear.r(),
            "{fraction} should be no less red than a clear cell"
        );
    }

    #[test]
    fn the_reference_material_quotes_the_breakpoints_cells_are_coloured_at() {
        let low_percent = gt_ui_theme::INTERFERENCE_LOW_BREAKPOINT * 100.0;
        let high_percent = gt_ui_theme::INTERFERENCE_HIGH_BREAKPOINT * 100.0;
        let material = gt_jam::reference::AIRCRAFT_INTERFERENCE.to_string();

        for wording in [
            format!("more than {:.0}% of all aircraft", 100.0 - low_percent),
            format!("between {low_percent:.0}% and {high_percent:.0}% of aircraft"),
            format!("more than {high_percent:.0}% of aircraft"),
            format!("same {low_percent:.0} % and {high_percent:.0} % breakpoints"),
        ] {
            assert!(
                material.contains(&wording),
                "the material never says {wording:?}"
            );
        }
    }

    #[test]
    fn the_reference_material_names_the_aircraft_count_cells_are_hatched_below() {
        let spelled_out = match MIN_AIRCRAFT_FOR_SOLID_FILL {
            3 => "three",
            4 => "four",
            5 => "five",
            6 => "six",
            7 => "seven",
            other => panic!("{other} aircraft is outside the range this guard spells out"),
        };
        let wording = format!("Cells with fewer than {spelled_out} aircraft are hatched");
        let material = gt_jam::reference::AIRCRAFT_INTERFERENCE.to_string();

        assert!(
            material.contains(&wording),
            "the material never says {wording:?}"
        );
    }

    #[test]
    fn hatching_is_clipped_to_the_cell_outline() {
        let (cell, transform, _) = baltic_view();
        let outline = projected_outline(cell, &transform);
        let bounds = bounding_rect(&outline).expect("bounds");

        let corner_to_corner = [bounds.left_top(), bounds.right_bottom()];
        let clipped = clip_to_convex(corner_to_corner, &outline).expect("crosses the cell");
        let full_length = (corner_to_corner[1] - corner_to_corner[0]).length();
        let clipped_length = (clipped[1] - clipped[0]).length();
        assert!(
            clipped_length < full_length,
            "expected the diagonal to be cut, {clipped_length} of {full_length}"
        );
        for point in clipped {
            assert!(bounds.contains(point));
        }
    }

    #[test]
    fn a_hatch_line_outside_the_cell_is_dropped() {
        let cell = CellIndex::from_str(BALTIC).expect("cell index");
        let transform = MercTransform::for_test(1024.0);
        let outline = projected_outline(cell, &transform);
        let far_away = [egui::pos2(-9000.0, -9000.0), egui::pos2(-8900.0, -8900.0)];
        assert_eq!(clip_to_convex(far_away, &outline), None);
    }

    #[test]
    fn a_cell_contains_its_own_centre() {
        let (cell, transform, rect) = baltic_view();
        let outline = projected_outline(cell, &transform);

        assert!(contains_point(&outline, rect.center()));
        assert!(!contains_point(&outline, egui::pos2(-9000.0, -9000.0)));
    }

    #[test]
    fn a_cells_bounding_box_corners_are_outside_it() {
        let (cell, transform, _) = baltic_view();
        let outline = projected_outline(cell, &transform);
        let bounds = bounding_rect(&outline).expect("bounds");

        for corner in [
            bounds.left_top(),
            bounds.right_top(),
            bounds.left_bottom(),
            bounds.right_bottom(),
        ] {
            assert!(
                !contains_point(&outline, corner),
                "{corner:?} is a bounding-box corner, outside the hexagon"
            );
        }
    }

    #[test]
    fn the_pointer_picks_the_cell_it_is_in() {
        let day = Date::constant(2026, 7, 20);
        let center_cell = CellIndex::from_str(BALTIC).expect("cell index");
        let observations: Vec<HexObservation> = center_cell
            .grid_disk::<Vec<_>>(1)
            .into_iter()
            .enumerate()
            .map(|(index, cell)| HexObservation {
                cell,
                good: 100,
                bad: u32::try_from(index).unwrap_or_default(),
            })
            .collect();
        let dataset = JamDataset::new(day, observations);
        let geometry = CachedJammingGeometry::build(&dataset);

        let (_, transform, rect) = baltic_view();
        let hit = geometry
            .cell_at_pointer(&transform, rect.center())
            .expect("a cell under the centre");
        assert_eq!(hit.observation.cell, center_cell);
        assert!(
            geometry
                .cell_at_pointer(&transform, egui::pos2(-9000.0, -9000.0))
                .is_none()
        );
    }

    #[test]
    fn ring_one_hover_matches_brute_force_polygon_scan_at_high_latitude_and_antimeridian() {
        let high_lat_cell = LatLng::new(78.5, 16.0)
            .expect("valid high-latitude position")
            .to_cell(gt_jam::H3_RESOLUTION);
        let antimeridian_cell = LatLng::new(60.0, 179.99)
            .expect("valid antimeridian position")
            .to_cell(gt_jam::H3_RESOLUTION);

        for focus_cell in [high_lat_cell, antimeridian_cell] {
            let observations: Vec<HexObservation> = focus_cell
                .grid_disk::<Vec<_>>(2)
                .into_iter()
                .enumerate()
                .map(|(index, cell)| HexObservation {
                    cell,
                    good: 100,
                    bad: u32::try_from(index).unwrap_or_default(),
                })
                .collect();
            let dataset = JamDataset::new(Date::constant(2026, 7, 20), observations);
            let geometry = CachedJammingGeometry::build(&dataset);

            let center = LatLng::from(focus_cell);
            let rect =
                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(CANVAS_PX, CANVAS_PX));
            let transform = MercTransform::for_test_view(
                TEST_VIEW_TOTAL_PX,
                Latitude::new(center.lat()),
                Longitude::new(center.lng()),
                rect.center(),
            );

            let mut matched_count = 0_usize;
            for step_y in 0..=40 {
                for step_x in 0..=40 {
                    let pointer = egui::pos2(
                        rect.left() + rect.width() * (step_x as f32 / 40.0),
                        rect.top() + rect.height() * (step_y as f32 / 40.0),
                    );
                    let fast = geometry
                        .cell_at_pointer(&transform, pointer)
                        .map(|cell| cell.observation.cell);
                    let brute = brute_force_cell_at_pointer(&geometry, &transform, pointer)
                        .map(|cell| cell.observation.cell);
                    assert_eq!(fast, brute, "mismatch at {pointer:?} for {focus_cell}");
                    if fast.is_some() {
                        matched_count += 1;
                    }
                }
            }
            assert!(
                matched_count > 100,
                "grid should cover many cell pixels for {focus_cell}"
            );
        }
    }

    const WORLD_PX: f64 = 1024.0;
    const BALTIC: &str = "841f0c9ffffffff";
    const CANVAS_PX: f32 = 400.0;
    const TEST_VIEW_TOTAL_PX: f64 = 160_000.0;
}
