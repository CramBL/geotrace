//! The ionospheric TEC overlay: one filled rectangle per grid node of the
//! archived maps, drawn beneath every track renderer.
//!
//! The published grid is 2.5 degrees of latitude by 5 of longitude, so a node
//! covers a few hundred kilometres. Each node draws as its own rectangle at the
//! value the producer published there, interpolated between the two maps
//! bracketing the shown instant. Nothing is interpolated across the grid: a
//! smooth field would draw structure the product does not carry.

use egui::{Mesh, Pos2, Rect, Shape, Ui};
use gt_ionex::grid::{GridPoint, MapGrid};
use gt_ionex::instant_selection::{TecEmptyReason, TecInstantSelection};
use gt_ionex::maps::GlobalIonosphereMaps;
use gt_ionex::tec::TotalElectronContent;
use gt_types::{Latitude, Longitude, mercator};
use jiff::Timestamp;
use walkers::{MapMemory, Plugin, Projector};

use crate::hover_labels::{HoverLabelEntry, HoverLabelStack};
use crate::transform::MercTransform;

/// The maps the heatmap draws from and the instant it draws them at.
#[derive(Debug, Clone, Copy)]
pub struct TecHeatmapSnapshot<'a> {
    pub maps: &'a GlobalIonosphereMaps,
    pub instant: Timestamp,
}

impl TecHeatmapSnapshot<'_> {
    /// Nodes the archived grid holds, which the display toggle counts.
    pub fn node_count(&self) -> usize {
        let grid = self.maps.grid();
        grid.latitudes
            .node_count()
            .saturating_mul(grid.longitudes.node_count())
    }

    fn instant_in_archive(&self) -> bool {
        let (Some(first), Some(last)) = (
            self.maps.epoch_of_first_map(),
            self.maps.epoch_of_last_map(),
        ) else {
            return false;
        };
        self.instant >= first && self.instant <= last
    }
}

/// The heatmap's per-frame inputs: what it draws, where its instant stepper
/// stands, and why it has nothing to draw.
pub struct TecLayer<'a> {
    /// The archived maps and the instant to draw them at. [`None`] when no day
    /// covering the instant is archived.
    pub snapshot: Option<TecHeatmapSnapshot<'a>>,
    /// The instant the display toggle's stepper moves, which a hovered or
    /// selected fix overrides.
    pub instant: &'a mut TecInstantSelection,
    pub empty_reason: Option<TecEmptyReason>,
}

/// Visible 1D screen-space intervals of a rectilinear [`MapGrid`].
///
/// Scanning the axis arrays preserves ascending-index tie-breaking when
/// longitudes wrap from 0..=360 or latitudes descend.
pub(crate) struct ProjectedGrid {
    rows: Vec<ProjectedLatitude>,
    cols: Vec<ProjectedLongitude>,
}

impl ProjectedGrid {
    pub(crate) fn project(grid: MapGrid, transform: &MercTransform, rect: Rect) -> Self {
        let half_latitude_step = grid.latitudes.axis().step_degrees().abs() / 2.0;
        let mut rows = Vec::with_capacity(grid.latitudes.node_count());
        for index in 0..grid.latitudes.node_count() {
            let Some(latitude_degrees) = grid.latitudes.degrees_at(index) else {
                continue;
            };
            let latitude = Latitude::new(latitude_degrees);
            let (north_y, south_y) = latitude_merc_y_bounds(latitude, half_latitude_step);
            let y0 = transform.screen_y(north_y);
            let y1 = transform.screen_y(south_y);
            let (min_y, max_y) = (y0.min(y1), y0.max(y1));
            if max_y < rect.min.y || min_y > rect.max.y {
                continue;
            }
            rows.push(ProjectedLatitude {
                index,
                latitude,
                min_y,
                max_y,
            });
        }

        let half_longitude_step = grid.longitudes.axis().step_degrees().abs() / 2.0;
        let mut cols = Vec::with_capacity(grid.longitudes.node_count());
        for index in 0..grid.longitudes.node_count() {
            let Some(declared_degrees) = grid.longitudes.degrees_at(index) else {
                continue;
            };
            let longitude = Longitude::new(projected_longitude_degrees(declared_degrees));
            let (west_x, east_x) = longitude_merc_x_bounds(longitude, half_longitude_step);
            let x0 = transform.screen_x(west_x);
            let x1 = transform.screen_x(east_x);
            let (min_x, max_x) = (x0.min(x1), x0.max(x1));
            if max_x < rect.min.x || min_x > rect.max.x {
                continue;
            }
            cols.push(ProjectedLongitude {
                index,
                longitude,
                min_x,
                max_x,
            });
        }

        Self { rows, cols }
    }

    pub(crate) fn mesh(
        &self,
        snapshot: &TecHeatmapSnapshot<'_>,
        dark_mode: bool,
        opacity_percent: f32,
    ) -> Mesh {
        let mut mesh = Mesh::default();
        if self.rows.is_empty() || self.cols.is_empty() || !snapshot.instant_in_archive() {
            return mesh;
        }
        let alpha = gt_ui_theme::tec_fill_alpha(opacity_percent);
        let max_cells = self.rows.len().saturating_mul(self.cols.len());
        mesh.vertices
            .reserve(max_cells.saturating_mul(QUAD_VERTICES));
        mesh.indices.reserve(max_cells.saturating_mul(QUAD_INDICES));
        for row in &self.rows {
            for col in &self.cols {
                let point = GridPoint {
                    latitude_index: row.index,
                    longitude_index: col.index,
                };
                let Some(content) = snapshot.maps.node_value_at(point, snapshot.instant) else {
                    continue;
                };
                let cell_rect = Rect::from_min_max(
                    Pos2::new(col.min_x, row.min_y),
                    Pos2::new(col.max_x, row.max_y),
                );
                let fill = gt_ui_theme::tec_color(content.tecu())
                    .resolve(dark_mode)
                    .gamma_multiply_u8(alpha);
                mesh.add_colored_rect(cell_rect, fill);
            }
        }
        mesh
    }

    pub(crate) fn node_at_pointer(
        &self,
        snapshot: &TecHeatmapSnapshot<'_>,
        pointer: Pos2,
    ) -> Option<TecNodeLabel> {
        if !snapshot.instant_in_archive() {
            return None;
        }
        for row in &self.rows {
            if pointer.y < row.min_y || pointer.y > row.max_y {
                continue;
            }
            for col in &self.cols {
                if pointer.x < col.min_x || pointer.x > col.max_x {
                    continue;
                }
                let point = GridPoint {
                    latitude_index: row.index,
                    longitude_index: col.index,
                };
                let Some(content) = snapshot.maps.node_value_at(point, snapshot.instant) else {
                    continue;
                };
                return Some(TecNodeLabel {
                    content,
                    instant: snapshot.instant,
                    latitude: row.latitude,
                    longitude: col.longitude,
                });
            }
        }
        None
    }
}

/// The overlay plugin. Registered before every other renderer, so the grid
/// sits beneath both the interference cells and the track ink.
pub(crate) struct TecHeatmapRenderer<'a> {
    snapshot: TecHeatmapSnapshot<'a>,
    opacity_percent: f32,
    /// Where the node under the pointer puts its label, at the bottom of the
    /// map's stack.
    hover_labels: &'a HoverLabelStack,
}

impl<'a> TecHeatmapRenderer<'a> {
    pub(crate) const fn new(
        snapshot: TecHeatmapSnapshot<'a>,
        opacity_percent: f32,
        hover_labels: &'a HoverLabelStack,
    ) -> Self {
        Self {
            snapshot,
            opacity_percent,
            hover_labels,
        }
    }
}

impl Plugin for TecHeatmapRenderer<'_> {
    fn run(
        self: Box<Self>,
        ui: &mut Ui,
        response: &egui::Response,
        projector: &Projector,
        map_memory: &MapMemory,
    ) {
        let transform = MercTransform::new(projector, map_memory, ui.max_rect().center());
        let projected =
            ProjectedGrid::project(self.snapshot.maps.grid(), &transform, ui.max_rect());
        let mesh = projected.mesh(&self.snapshot, ui.visuals().dark_mode, self.opacity_percent);
        if !mesh.is_empty() {
            ui.painter().add(Shape::mesh(mesh));
        }

        let Some(pointer) = response.hovered().then(|| response.hover_pos()).flatten() else {
            return;
        };
        if let Some(label) = projected.node_at_pointer(&self.snapshot, pointer) {
            self.hover_labels.push(HoverLabelEntry::TecNode(label));
        }
    }
}

/// The value the node under the pointer holds, as its label states it.
pub(crate) struct TecNodeLabel {
    pub(crate) content: TotalElectronContent,
    instant: Timestamp,
    pub(crate) latitude: Latitude,
    pub(crate) longitude: Longitude,
}

impl TecNodeLabel {
    /// The node hover shows the value behind the fill. The display toggle's
    /// own hover describes the layer.
    pub(crate) fn show(&self, ui: &mut Ui) {
        for line in
            gt_ionex::text::node_summary(self.content, self.instant, self.latitude, self.longitude)
        {
            ui.label(line);
        }
    }
}

struct ProjectedLatitude {
    index: usize,
    latitude: Latitude,
    min_y: f32,
    max_y: f32,
}

struct ProjectedLongitude {
    index: usize,
    longitude: Longitude,
    min_x: f32,
    max_x: f32,
}

/// A declared longitude as the projection takes it. A grid declared from 0 to
/// 360 degrees states its western meridians above 180, while a value already
/// inside the range is left alone so the 180 degree node stays at the eastern
/// edge of the world.
fn projected_longitude_degrees(declared: f64) -> f64 {
    if (-180.0..=180.0).contains(&declared) {
        declared
    } else {
        mercator::wrap_longitude_degrees(declared)
    }
}

fn latitude_merc_y_bounds(latitude: Latitude, half_step: f64) -> (f64, f64) {
    let degrees = latitude.as_degrees();
    let clamp =
        |value: f64| Latitude::new(value.clamp(-POLE_LATITUDE_DEGREES, POLE_LATITUDE_DEGREES));
    let north = mercator::normalize(clamp(degrees + half_step), Longitude::new(0.0)).y;
    let south = mercator::normalize(clamp(degrees - half_step), Longitude::new(0.0)).y;
    (north, south)
}

fn longitude_merc_x_bounds(longitude: Longitude, half_step: f64) -> (f64, f64) {
    let degrees = longitude.as_degrees();
    let clamp = |value: f64| Longitude::new(value.clamp(-180.0, 180.0));
    let west = mercator::normalize(Latitude::new(0.0), clamp(degrees - half_step)).x;
    let east = mercator::normalize(Latitude::new(0.0), clamp(degrees + half_step)).x;
    (west, east)
}

/// Latitude of the poles, which a node's half step reaches past: the
/// published grid's outermost nodes sit at 87.5 degrees.
const POLE_LATITUDE_DEGREES: f64 = 90.0;

const QUAD_VERTICES: usize = 4;
const QUAD_INDICES: usize = 6;

#[cfg(test)]
mod tests {
    use gt_ionex::grid::{AxisDeclaration, GridAxis, LatitudeAxis, LongitudeAxis};
    use gt_ionex::maps::TecMap;
    use jiff::SignedDuration;
    use jiff::civil::Date;
    use jiff::tz::Offset;
    use rstest::rstest;

    use super::*;

    fn epoch(hour: i8) -> Timestamp {
        Offset::UTC
            .to_timestamp(Date::constant(2024, 5, 10).at(hour, 0, 0, 0))
            .unwrap()
    }

    fn axis(first: f64, last: f64, step: f64) -> GridAxis {
        GridAxis::new(AxisDeclaration {
            first_degrees: first,
            last_degrees: last,
            step_degrees: step,
        })
        .unwrap()
    }

    /// The axes JPL publishes global maps on.
    fn jpl_grid() -> MapGrid {
        MapGrid {
            latitudes: LatitudeAxis::new(axis(87.5, -87.5, -2.5)),
            longitudes: LongitudeAxis::new(axis(-180.0, 180.0, 5.0)),
            shell_height_km: 450.0,
        }
    }

    /// Two maps two hours apart on `grid`, every node valued by `tecu` of its
    /// node indices, except the northwestern node of the first map, which the
    /// producer left unpublished.
    fn maps_on(grid: MapGrid, tecu: impl Fn(usize, usize) -> f64) -> GlobalIonosphereMaps {
        let map_at = |hour: i8, gap: bool| {
            let bands = (0..grid.latitudes.node_count())
                .map(|latitude_index| {
                    (0..grid.longitudes.node_count())
                        .map(|longitude_index| {
                            (!(gap && latitude_index == 0 && longitude_index == 0)).then(|| {
                                TotalElectronContent::from_tecu(tecu(
                                    latitude_index,
                                    longitude_index,
                                ))
                            })
                        })
                        .collect()
                })
                .collect();
            TecMap::new(epoch(hour), bands)
        };
        GlobalIonosphereMaps::new(
            grid,
            SignedDuration::from_hours(2),
            vec![map_at(0, true), map_at(2, false)],
        )
    }

    fn world_view() -> (MercTransform, Rect) {
        let rect = egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(WORLD_VIEW_TOTAL_PX as f32, WORLD_VIEW_TOTAL_PX as f32),
        );
        let transform = MercTransform::for_test_view(
            WORLD_VIEW_TOTAL_PX,
            Latitude::new(0.0),
            Longitude::new(0.0),
            rect.center(),
        );
        (transform, rect)
    }

    fn nearly_equal(left: f64, right: f64) -> bool {
        (left - right).abs() < 1e-9
    }

    fn snapshot_of(maps: &GlobalIonosphereMaps, hour: i8) -> TecHeatmapSnapshot<'_> {
        TecHeatmapSnapshot {
            maps,
            instant: epoch(hour),
        }
    }

    #[test]
    fn a_world_view_draws_every_published_node() {
        let maps = maps_on(jpl_grid(), |latitude, longitude| {
            (latitude + longitude) as f64
        });
        let (transform, rect) = world_view();
        let snapshot = snapshot_of(&maps, 0);

        let projected = ProjectedGrid::project(maps.grid(), &transform, rect);
        let mesh = projected.mesh(&snapshot, true, 100.0);
        assert_eq!(snapshot.node_count(), 71 * 73);
        assert_eq!(
            mesh.vertices.len() / QUAD_VERTICES,
            snapshot.node_count() - 1,
            "the unpublished node draws nothing"
        );
    }

    #[test]
    fn an_instant_outside_the_archived_epochs_draws_nothing() {
        let maps = maps_on(jpl_grid(), |_, _| 20.0);
        let (transform, rect) = world_view();
        let snapshot = TecHeatmapSnapshot {
            maps: &maps,
            instant: epoch(0).checked_sub(SignedDuration::from_hours(1)).unwrap(),
        };

        let projected = ProjectedGrid::project(maps.grid(), &transform, rect);
        assert!(projected.mesh(&snapshot, true, 100.0).is_empty());
        assert!(
            projected
                .node_at_pointer(&snapshot, rect.center())
                .is_none()
        );
    }

    #[test]
    fn only_the_nodes_in_the_window_are_drawn() {
        let maps = maps_on(jpl_grid(), |_, _| 20.0);
        let rect =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(CANVAS_PX, CANVAS_PX));
        // A world 4 million pixels wide puts one 5-degree node well past the
        // canvas, so only the node under the centre reaches it.
        let transform = MercTransform::for_test_view(
            4_000_000.0,
            Latitude::new(55.0),
            Longitude::new(12.0),
            rect.center(),
        );
        let snapshot = snapshot_of(&maps, 0);

        let projected = ProjectedGrid::project(maps.grid(), &transform, rect);
        let mesh = projected.mesh(&snapshot, true, 100.0);
        assert_eq!(
            mesh.vertices.len() / QUAD_VERTICES,
            1,
            "one node covers the whole canvas"
        );
    }

    #[test]
    fn the_pointer_picks_the_node_it_is_over() {
        let maps = maps_on(jpl_grid(), |latitude, longitude| {
            (latitude * 100 + longitude) as f64
        });
        let (transform, rect) = world_view();
        let snapshot = snapshot_of(&maps, 2);
        let projected = ProjectedGrid::project(maps.grid(), &transform, rect);

        let hit = projected
            .node_at_pointer(&snapshot, rect.center())
            .expect("a node under the centre");
        assert!(nearly_equal(hit.latitude.as_degrees(), 0.0));
        assert!(nearly_equal(hit.longitude.as_degrees(), 0.0));
        // Node 35 of the latitude axis and 36 of the longitude axis.
        assert!(
            nearly_equal(hit.content.tecu(), 3536.0),
            "{} TECU is not the centre node's value",
            hit.content.tecu()
        );
        assert!(
            projected
                .node_at_pointer(&snapshot, egui::pos2(-9000.0, -9000.0))
                .is_none()
        );
    }

    #[test]
    fn shared_edge_hover_prefers_ascending_index_and_skips_unpublished_nodes() {
        let maps = maps_on(jpl_grid(), |latitude, longitude| {
            (latitude * 100 + longitude) as f64
        });
        let (transform, rect) = world_view();
        let projected = ProjectedGrid::project(maps.grid(), &transform, rect);

        let shared_x = projected.cols[0].max_x;
        let row_y = (projected.rows[0].min_y + projected.rows[0].max_y) * 0.5;
        let edge_pos = Pos2::new(shared_x, row_y);

        let published_hit = projected
            .node_at_pointer(&snapshot_of(&maps, 2), edge_pos)
            .expect("column 0 wins when published");
        assert!(nearly_equal(published_hit.content.tecu(), 0.0));

        let fallback_hit = projected
            .node_at_pointer(&snapshot_of(&maps, 0), edge_pos)
            .expect("column 1 wins when (0, 0) is unpublished");
        assert!(nearly_equal(fallback_hit.content.tecu(), 1.0));
    }

    #[test]
    fn neighbouring_nodes_share_an_edge() {
        let maps = maps_on(jpl_grid(), |_, _| 20.0);
        let (transform, rect) = world_view();
        let projected = ProjectedGrid::project(maps.grid(), &transform, rect);

        for pair in projected.cols.windows(2) {
            let (Some(left), Some(right)) = (pair.first(), pair.get(1)) else {
                continue;
            };
            assert!(
                (left.max_x - right.min_x).abs() < 1e-3,
                "{}..{} and {}..{} do not share an edge",
                left.min_x,
                left.max_x,
                right.min_x,
                right.max_x
            );
        }
    }

    #[test]
    fn the_polar_nodes_stop_at_the_projections_limit() {
        let grid = jpl_grid();
        let half_lat = grid.latitudes.axis().step_degrees().abs() / 2.0;
        let (north_y, _) = latitude_merc_y_bounds(
            Latitude::new(grid.latitudes.degrees_at(0).unwrap()),
            half_lat,
        );
        let limit = mercator::normalize(
            Latitude::new(mercator::MAX_LATITUDE_DEGREES),
            Longitude::new(-180.0),
        );
        assert!(north_y.is_finite());
        assert!(nearly_equal(north_y, limit.y));
    }

    #[test]
    fn an_eastward_grid_draws_and_hovers_where_its_nodes_are() {
        let grid = MapGrid {
            latitudes: LatitudeAxis::new(axis(87.5, -87.5, -2.5)),
            longitudes: LongitudeAxis::new(axis(0.0, 355.0, 5.0)),
            shell_height_km: 450.0,
        };
        let maps = maps_on(grid, |_, longitude| longitude as f64);
        let (transform, rect) = world_view();
        let snapshot = snapshot_of(&maps, 2);
        let projected = ProjectedGrid::project(maps.grid(), &transform, rect);

        let western_col = projected
            .cols
            .iter()
            .find(|col| nearly_equal(col.longitude.as_degrees(), -5.0))
            .expect("the node one step west of the prime meridian");
        let equator_row = projected
            .rows
            .iter()
            .find(|row| nearly_equal(row.latitude.as_degrees(), 0.0))
            .expect("the equator row");
        let pointer = Pos2::new(
            (western_col.min_x + western_col.max_x) * 0.5,
            (equator_row.min_y + equator_row.max_y) * 0.5,
        );
        let hit = projected
            .node_at_pointer(&snapshot, pointer)
            .expect("pointer hits the wrapped western meridian");
        // Declared at 355 degrees east, the last node of the axis.
        assert!(
            nearly_equal(hit.content.tecu(), 71.0),
            "{} TECU is not the last node's value",
            hit.content.tecu()
        );
    }

    #[rstest]
    #[case::transparent(0.0, 0)]
    #[case::half(50.0, 128)]
    #[case::opaque(100.0, 255)]
    fn the_opacity_percentage_scales_the_fill(#[case] percent: f32, #[case] expected_alpha: u8) {
        let maps = maps_on(jpl_grid(), |_, _| 20.0);
        let (transform, rect) = world_view();
        let projected = ProjectedGrid::project(maps.grid(), &transform, rect);
        let mesh = projected.mesh(&snapshot_of(&maps, 0), true, percent);

        let fill = mesh.vertices.first().expect("a node vertex").color;
        assert_eq!(fill.a(), expected_alpha);
    }

    /// Side of the test viewport, in pixels.
    const CANVAS_PX: f32 = 400.0;

    /// World width in pixels for a view that frames the whole grid.
    const WORLD_VIEW_TOTAL_PX: f64 = 512.0;
}
