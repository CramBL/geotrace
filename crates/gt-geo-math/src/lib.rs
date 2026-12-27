use std::f64::consts::FRAC_1_SQRT_2;

use geo::{ConvexHull, Distance, Haversine, InterpolatePoint as _};
use geo_types::{MultiPoint, Point};
use gt_types::coordinates::{Latitude, Longitude};
use nalgebra::Vector3;
use smallvec::SmallVec;

/// The shorter great-circle arc between two positions, on the sphere
/// [`haversine_m`] measures on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GreatCircleArc {
    pub start: (Latitude, Longitude),
    pub end: (Latitude, Longitude),
}

impl GreatCircleArc {
    /// The position `ratio_from_start` of the way along the arc: 0.0 is
    /// [`GreatCircleArc::start`] and 1.0 is [`GreatCircleArc::end`]. An arc
    /// over the antimeridian stays over it, and one between two identical
    /// positions holds that position at every ratio.
    pub fn position_at_ratio(self, ratio_from_start: f64) -> (Latitude, Longitude) {
        let Self {
            start: (start_lat, start_lon),
            end: (end_lat, end_lon),
        } = self;
        let position = Haversine.point_at_ratio_between(
            Point::new(start_lon.as_degrees(), start_lat.as_degrees()),
            Point::new(end_lon.as_degrees(), end_lat.as_degrees()),
            ratio_from_start,
        );
        (Latitude::new(position.y()), Longitude::new(position.x()))
    }
}

/// Great-circle distance between two positions, returned in kilometres.
pub fn haversine_km(lat1: Latitude, lon1: Longitude, lat2: Latitude, lon2: Longitude) -> f64 {
    haversine_m(lat1, lon1, lat2, lon2) / 1_000.0
}

/// Great-circle distance between two positions, returned in metres.
pub fn haversine_m(lat1: Latitude, lon1: Longitude, lat2: Latitude, lon2: Longitude) -> f64 {
    Haversine.distance(
        Point::new(lon1.as_degrees(), lat1.as_degrees()),
        Point::new(lon2.as_degrees(), lat2.as_degrees()),
    )
}

/// Haversine length, in metres, of each segment between consecutive positions,
/// in recording order. Empty for fewer than 2 positions. The primitive behind
/// every along-track distance walk ([`path_distance_km`],
/// [`segment_length_range_m`], threshold crossings).
pub fn segment_distances_m(positions: &[(Latitude, Longitude)]) -> impl Iterator<Item = f64> + '_ {
    positions.windows(2).map(|w| match w {
        [(a_lat, a_lon), (b_lat, b_lon)] => haversine_m(*a_lat, *a_lon, *b_lat, *b_lon),
        _ => 0.0,
    })
}

/// Sum of haversine distances along an ordered sequence of positions,
/// in kilometres. Returns `0.0` for fewer than 2 positions.
pub fn path_distance_km(positions: &[(Latitude, Longitude)]) -> f64 {
    // Fold from 0.0: `Iterator::sum::<f64>()` returns -0.0 on an empty iterator.
    segment_distances_m(positions).fold(0.0, |acc, m| acc + m) / 1_000.0
}

/// Minimum and maximum haversine length, in metres, over the segments
/// between consecutive positions. `None` for fewer than 2 positions (no
/// segments).
pub fn segment_length_range_m(positions: &[(Latitude, Longitude)]) -> Option<(f64, f64)> {
    segment_distances_m(positions).fold(None, |range: Option<(f64, f64)>, m| {
        Some(range.map_or((m, m), |(min, max)| (min.min(m), max.max(m))))
    })
}

/// Maximum haversine distance between any two positions in the set, in metres.
/// Returns `0.0` for fewer than 2 positions.
///
/// Projects positions within a 45° spherical cap around their mean direction
/// onto the gnomonic tangent plane, discards interior points with an
/// 8-direction Akl-Toussaint polygon, computes the 2D convex hull, and searches
/// hull vertex pairs. Searches all pairs directly when any position lies 45° or
/// more from the mean direction, where pairs can exceed 90° and an interior
/// point of the gnomonic hull can be a diameter endpoint.
pub fn point_set_diameter_m(positions: &[(Latitude, Longitude)]) -> f64 {
    if positions.len() < 2 {
        return 0.0;
    }

    let directions: Vec<Vector3<f64>> = positions
        .iter()
        .map(|&(lat, lon)| earth_centred_direction(lat, lon))
        .collect();

    let Some(frame) = MeanDirectionFrame::covering(&directions) else {
        return max_pairwise_haversine_from_directions(positions, &directions);
    };

    let candidates = frame.akl_toussaint_gnomonic_candidates(&directions);

    // `lines()` yields one segment per edge. Each segment's `.start` is a
    // unique hull vertex (the closing duplicate coord is excluded).
    let hull_vertices: SmallVec<[GnomonicPoint; 32]> = MultiPoint::from(candidates)
        .convex_hull()
        .exterior()
        .lines()
        .map(|line| GnomonicPoint {
            x: line.start.x,
            y: line.start.y,
        })
        .collect();

    max_gnomonic_pair_haversine_m(&hull_vertices)
}

#[derive(Clone, Copy)]
struct GnomonicPoint {
    x: f64,
    y: f64,
}

impl GnomonicPoint {
    fn frame_unit_vector(self) -> Vector3<f64> {
        let inv_len = 1.0 / (1.0 + self.x * self.x + self.y * self.y).sqrt();
        Vector3::new(inv_len, self.x * inv_len, self.y * inv_len)
    }

    fn rotated_lon_lat_degrees(self) -> Point<f64> {
        let inv_len = 1.0 / (1.0 + self.x * self.x + self.y * self.y).sqrt();
        let lon = self.x.atan();
        let lat = (self.y * inv_len).clamp(-1.0, 1.0).asin();
        Point::new(lon.to_degrees(), lat.to_degrees())
    }

    fn same_point(self, other: Self) -> bool {
        self.x.total_cmp(&other.x).is_eq() && self.y.total_cmp(&other.y).is_eq()
    }
}

impl From<GnomonicPoint> for Point<f64> {
    fn from(point: GnomonicPoint) -> Self {
        Self::new(point.x, point.y)
    }
}

#[derive(Clone, Copy)]
struct GnomonicSegment {
    start: GnomonicPoint,
    end: GnomonicPoint,
}

impl GnomonicSegment {
    fn into_edge(self) -> GnomonicEdge {
        let Self { start, end } = self;
        GnomonicEdge {
            start,
            dx: end.x - start.x,
            dy: end.y - start.y,
        }
    }
}

#[derive(Clone, Copy)]
struct GnomonicEdge {
    start: GnomonicPoint,
    dx: f64,
    dy: f64,
}

impl GnomonicEdge {
    /// Conservative IEEE-754 strict left-of-edge test so rounding never
    /// discards a boundary or exterior point.
    fn strictly_left(self, point: GnomonicPoint) -> bool {
        let Self { start, dx, dy } = self;
        let ab = dx * (point.y - start.y);
        let cd = dy * (point.x - start.x);
        (ab - cd) > ORIENT2D_ERR_BOUND * (ab.abs() + cd.abs())
    }
}

struct GnomonicPolygon(SmallVec<[GnomonicEdge; AKL_TOUSSAINT_EXTREME_COUNT]>);

impl GnomonicPolygon {
    fn from_extremes(mut pts: [GnomonicPoint; AKL_TOUSSAINT_EXTREME_COUNT]) -> Self {
        pts.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));

        let mut lower = monotone_chain(pts);
        let mut upper = monotone_chain(pts.into_iter().rev());

        lower.pop();
        upper.pop();
        lower.extend(upper);

        let mut edges: SmallVec<[GnomonicEdge; AKL_TOUSSAINT_EXTREME_COUNT]> = SmallVec::new();
        if let (Some(&first), Some(&last)) = (lower.first(), lower.last())
            && lower.len() >= 3
        {
            edges.push(
                GnomonicSegment {
                    start: last,
                    end: first,
                }
                .into_edge(),
            );
            for pair in lower.windows(2) {
                if let [start, end] = pair {
                    edges.push(
                        GnomonicSegment {
                            start: *start,
                            end: *end,
                        }
                        .into_edge(),
                    );
                }
            }
        }
        Self(edges)
    }

    fn has_interior(&self) -> bool {
        !self.0.is_empty()
    }

    fn strictly_contains(&self, point: GnomonicPoint) -> bool {
        self.0.iter().all(|edge| edge.strictly_left(point))
    }
}

fn monotone_chain(
    points: impl IntoIterator<Item = GnomonicPoint>,
) -> SmallVec<[GnomonicPoint; AKL_TOUSSAINT_EXTREME_COUNT]> {
    let mut chain: SmallVec<[GnomonicPoint; AKL_TOUSSAINT_EXTREME_COUNT]> = SmallVec::new();
    for point in points {
        if chain.last().is_some_and(|last| last.same_point(point)) {
            continue;
        }
        while let [.., start, end] = chain.as_slice() {
            let edge = GnomonicSegment {
                start: *start,
                end: *end,
            }
            .into_edge();
            if !edge.strictly_left(point) {
                chain.pop();
            } else {
                break;
            }
        }
        chain.push(point);
    }
    chain
}

fn max_gnomonic_pair_haversine_m(hull_vertices: &[GnomonicPoint]) -> f64 {
    if hull_vertices.len() < 2 {
        return 0.0;
    }
    let unit_vectors: SmallVec<[Vector3<f64>; 32]> = hull_vertices
        .iter()
        .map(|p| p.frame_unit_vector())
        .collect();
    let Some((best_i, best_j)) = farthest_unit_vector_pair(&unit_vectors) else {
        return 0.0;
    };
    let (Some(&a), Some(&b)) = (hull_vertices.get(best_i), hull_vertices.get(best_j)) else {
        return 0.0;
    };
    Haversine.distance(a.rotated_lon_lat_degrees(), b.rotated_lon_lat_degrees())
}

fn max_pairwise_haversine_from_directions(
    positions: &[(Latitude, Longitude)],
    directions: &[Vector3<f64>],
) -> f64 {
    let Some((best_i, best_j)) = farthest_unit_vector_pair(directions) else {
        return 0.0;
    };
    let (Some(&(lat_a, lon_a)), Some(&(lat_b, lon_b))) =
        (positions.get(best_i), positions.get(best_j))
    else {
        return 0.0;
    };
    haversine_m(lat_a, lon_a, lat_b, lon_b)
}

fn farthest_unit_vector_pair(directions: &[Vector3<f64>]) -> Option<(usize, usize)> {
    let mut best_sq = -1.0_f64;
    let mut best_pair = None;
    for (i, a) in directions.iter().enumerate() {
        for (offset, b) in directions.iter().skip(i + 1).enumerate() {
            let sq = (a - b).norm_squared();
            if sq > best_sq {
                best_sq = sq;
                best_pair = Some((i, i + 1 + offset));
            }
        }
    }
    best_pair
}

/// Direction from the earth's centre to a position, as a unit vector in the
/// Cartesian frame with `x` at 0° N 0° E, `y` at 0° N 90° E and `z` at the
/// north pole.
fn earth_centred_direction(lat: Latitude, lon: Longitude) -> Vector3<f64> {
    let (sin_lat, cos_lat) = lat.as_degrees().to_radians().sin_cos();
    let (sin_lon, cos_lon) = lon.as_degrees().to_radians().sin_cos();
    Vector3::new(cos_lat * cos_lon, cos_lat * sin_lon, sin_lat)
}

/// A rotation of the longitude/latitude grid that puts a point set's mean
/// direction at 0° N 0° E, leaving the set clear of the ±180° discontinuity
/// and of both poles.
struct MeanDirectionFrame {
    origin: Vector3<f64>,
    east: Vector3<f64>,
    north: Vector3<f64>,
}

impl MeanDirectionFrame {
    /// `None` when the directions cancel out, or when any direction lies 45° or
    /// more from the mean direction.
    fn covering(directions: &[Vector3<f64>]) -> Option<Self> {
        let origin = directions
            .iter()
            .sum::<Vector3<f64>>()
            .try_normalize(f64::EPSILON)?;

        if directions
            .iter()
            .any(|d| d.dot(&origin) <= Self::MIN_GNOMONIC_COS)
        {
            return None;
        }

        let reference_axis = if origin.z.abs() < Self::MAX_POLAR_AXIS_ALIGNMENT {
            Vector3::z()
        } else {
            Vector3::x()
        };
        let east = reference_axis.cross(&origin).try_normalize(f64::EPSILON)?;
        let north = origin.cross(&east);

        Some(Self {
            origin,
            east,
            north,
        })
    }

    fn akl_toussaint_gnomonic_candidates(&self, directions: &[Vector3<f64>]) -> Vec<Point<f64>> {
        if directions.len() <= AKL_TOUSSAINT_EXTREME_COUNT {
            return directions
                .iter()
                .map(|d| Point::from(self.gnomonic(d)))
                .collect();
        }

        let Some(first_dir) = directions.first() else {
            return Vec::new();
        };
        let first = self.gnomonic(first_dir);
        let mut projected = Vec::with_capacity(directions.len());
        projected.push(first);
        let mut min_x = first;
        let mut max_x = first;
        let mut min_y = first;
        let mut max_y = first;
        let mut min_sum = first;
        let mut max_sum = first;
        let mut min_diff = first;
        let mut max_diff = first;
        let mut min_sum_val = first.x + first.y;
        let mut max_sum_val = min_sum_val;
        let mut min_diff_val = first.x - first.y;
        let mut max_diff_val = min_diff_val;

        for dir in directions.iter().skip(1) {
            let p = self.gnomonic(dir);
            projected.push(p);
            if p.x < min_x.x {
                min_x = p;
            }
            if p.x > max_x.x {
                max_x = p;
            }
            if p.y < min_y.y {
                min_y = p;
            }
            if p.y > max_y.y {
                max_y = p;
            }
            let sum = p.x + p.y;
            if sum < min_sum_val {
                min_sum_val = sum;
                min_sum = p;
            }
            if sum > max_sum_val {
                max_sum_val = sum;
                max_sum = p;
            }
            let diff = p.x - p.y;
            if diff < min_diff_val {
                min_diff_val = diff;
                min_diff = p;
            }
            if diff > max_diff_val {
                max_diff_val = diff;
                max_diff = p;
            }
        }

        let octagon = GnomonicPolygon::from_extremes([
            min_x, max_x, min_y, max_y, min_sum, max_sum, min_diff, max_diff,
        ]);
        if !octagon.has_interior() {
            return projected.into_iter().map(Point::from).collect();
        }

        projected
            .into_iter()
            .filter(|&p| !octagon.strictly_contains(p))
            .map(Point::from)
            .collect()
    }

    fn gnomonic(&self, direction: &Vector3<f64>) -> GnomonicPoint {
        let Self {
            origin,
            east,
            north,
        } = self;
        let inv_z = 1.0 / direction.dot(origin);
        GnomonicPoint {
            x: direction.dot(east) * inv_z,
            y: direction.dot(north) * inv_z,
        }
    }

    /// How nearly parallel to the frame's origin the polar axis may be before
    /// the cross product that squares up the frame loses precision.
    const MAX_POLAR_AXIS_ALIGNMENT: f64 = 0.9;

    /// Cosine of 45°. Every point strictly above this threshold lies within 45° of
    /// `origin`, keeping all pairwise angles under 90° so the diameter endpoints
    /// lie on the gnomonic convex hull.
    const MIN_GNOMONIC_COS: f64 = FRAC_1_SQRT_2;
}

const AKL_TOUSSAINT_EXTREME_COUNT: usize = 8;

/// Safety margin for 2D orientation tests, exceeding Shewchuk's `(3 + 16u)u`
/// error bound so floating-point rounding never treats an exterior point as
/// interior.
const ORIENT2D_ERR_BOUND: f64 = 8.0 * f64::EPSILON;

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use gt_types::coordinates::{Latitude, Longitude};
    use rstest::rstest;

    use super::*;

    fn lat(v: f64) -> Latitude {
        Latitude::new(v)
    }

    fn lon(v: f64) -> Longitude {
        Longitude::new(v)
    }

    fn position(lat_deg: f64, lon_deg: f64) -> (Latitude, Longitude) {
        (lat(lat_deg), lon(lon_deg))
    }

    #[test]
    fn haversine_m_zero_for_same_point() {
        let d = haversine_m(lat(51.5), lon(-0.1), lat(51.5), lon(-0.1));
        assert!(d < f64::EPSILON, "expected 0.0, got {d}");
    }

    #[test]
    fn haversine_km_one_degree_latitude_at_equator() {
        // 1 degree of latitude ≈ 111.195 km at the equator.
        let d = haversine_km(lat(0.0), lon(0.0), lat(1.0), lon(0.0));
        assert!((d - 111.195).abs() < TOLERANCE_KM, "got {d} km");
    }

    #[test]
    fn haversine_m_is_km_times_1000() {
        let km = haversine_km(lat(55.0), lon(12.0), lat(56.0), lon(12.0));
        let m = haversine_m(lat(55.0), lon(12.0), lat(56.0), lon(12.0));
        assert!((m - km * 1_000.0).abs() < 0.01, "km={km}, m={m}");
    }

    #[test]
    fn segment_length_range_none_without_segments() {
        assert_eq!(segment_length_range_m(&[]), None);
        assert_eq!(segment_length_range_m(&[position(55.0, 12.0)]), None);
    }

    #[test]
    fn segment_length_range_single_segment_has_equal_min_and_max() {
        let pts = [position(0.0, 0.0), position(0.0, 1.0)];
        let Some((min, max)) = segment_length_range_m(&pts) else {
            panic!("expected a range for 2 points");
        };
        assert!((min - max).abs() < f64::EPSILON, "min={min}, max={max}");
        // 1 degree of longitude ≈ 111.195 km at the equator.
        assert!((max - 111_195.0).abs() < TOLERANCE_M, "got {max} m");
    }

    #[test]
    fn segment_length_range_spans_shortest_and_longest_segment() {
        // Stationary pair (zero-length segment), then a ~111 km hop:
        // exactly the parked-then-highway shape the range must capture.
        let pts = [position(0.0, 0.0), position(0.0, 0.0), position(0.0, 1.0)];
        let Some((min, max)) = segment_length_range_m(&pts) else {
            panic!("expected a range for 3 points");
        };
        assert!(min < f64::EPSILON, "expected 0.0 min, got {min}");
        assert!((max - 111_195.0).abs() < TOLERANCE_M, "got {max} m");
    }

    #[test]
    fn path_distance_km_of_fewer_than_two_positions_is_positive_zero() {
        assert_eq!(path_distance_km(&[]).to_bits(), 0.0_f64.to_bits());
        assert_eq!(
            path_distance_km(&[position(55.0, 12.0)]).to_bits(),
            0.0_f64.to_bits()
        );
    }

    #[test]
    fn path_distance_km_three_points_sums_segments() {
        let leg = haversine_km(lat(0.0), lon(0.0), lat(1.0), lon(0.0));
        let total = path_distance_km(&[position(0.0, 0.0), position(1.0, 0.0), position(2.0, 0.0)]);
        assert!((total - 2.0 * leg).abs() < TOLERANCE_KM, "got {total} km");
    }

    #[test]
    fn diameter_fewer_than_two_points() {
        assert!(point_set_diameter_m(&[]) < f64::EPSILON);
        assert!(point_set_diameter_m(&[position(55.0, 12.0)]) < f64::EPSILON);
    }

    #[test]
    fn diameter_identical_points_is_zero() {
        let d = point_set_diameter_m(&[
            position(55.0, 12.0),
            position(55.0, 12.0),
            position(55.0, 12.0),
        ]);
        assert!(d < 1.0, "expected ~0.0, got {d}");
    }

    #[test]
    fn diameter_two_points_matches_haversine() {
        let expected = haversine_m(lat(0.0), lon(0.0), lat(1.0), lon(0.0));
        let d = point_set_diameter_m(&[position(0.0, 0.0), position(1.0, 0.0)]);
        assert!(
            (d - expected).abs() < TOLERANCE_M,
            "expected {expected}, got {d}"
        );
    }

    #[test]
    fn diameter_collinear_points_is_endpoint_distance() {
        let expected = haversine_m(lat(0.0), lon(0.0), lat(1.0), lon(0.0));
        let d = point_set_diameter_m(&[position(0.0, 0.0), position(0.5, 0.0), position(1.0, 0.0)]);
        assert!(
            (d - expected).abs() < TOLERANCE_M,
            "expected {expected}, got {d}"
        );
    }

    #[test]
    fn great_circle_arc_returns_its_endpoints_at_a_ratio_of_zero_and_one() {
        let arc = GreatCircleArc {
            start: (lat(55.68), lon(12.57)),
            end: (lat(-33.87), lon(151.21)),
        };

        assert_eq!(arc.position_at_ratio(0.0), arc.start);
        assert_eq!(arc.position_at_ratio(1.0), arc.end);
    }

    #[test]
    fn great_circle_arc_at_a_quarter_is_a_quarter_of_its_length_from_the_start() {
        let start = (lat(55.68), lon(12.57));
        let end = (lat(48.86), lon(2.35));
        let (quarter_lat, quarter_lon) = GreatCircleArc { start, end }.position_at_ratio(0.25);

        let arc_m = haversine_m(start.0, start.1, end.0, end.1);
        let walked_m = haversine_m(start.0, start.1, quarter_lat, quarter_lon);
        assert!(
            (walked_m - arc_m / 4.0).abs() < 0.1,
            "expected {} m from the start of a {arc_m} m arc, got {walked_m} m",
            arc_m / 4.0
        );
    }

    #[test]
    fn great_circle_arc_between_two_identical_positions_holds_that_position() {
        let position = (lat(-89.9), lon(120.0));

        let midpoint = GreatCircleArc {
            start: position,
            end: position,
        }
        .position_at_ratio(0.5);

        assert_eq!(midpoint, position);
    }

    fn brute_force_diameter_m(positions: &[(Latitude, Longitude)]) -> f64 {
        let mut max_m = 0.0_f64;
        for (i, &(lat_a, lon_a)) in positions.iter().enumerate() {
            for &(lat_b, lon_b) in positions.iter().skip(i + 1) {
                max_m = max_m.max(haversine_m(lat_a, lon_a, lat_b, lon_b));
            }
        }
        max_m
    }

    fn full_gnomonic_hull_diameter_m(positions: &[(Latitude, Longitude)]) -> f64 {
        let directions: Vec<Vector3<f64>> = positions
            .iter()
            .map(|&(lat, lon)| earth_centred_direction(lat, lon))
            .collect();
        let Some(frame) = MeanDirectionFrame::covering(&directions) else {
            return brute_force_diameter_m(positions);
        };
        let all_gnomonic: Vec<Point<f64>> = directions
            .iter()
            .map(|d| Point::from(frame.gnomonic(d)))
            .collect();
        let hull_vertices: Vec<GnomonicPoint> = MultiPoint::from(all_gnomonic)
            .convex_hull()
            .exterior()
            .lines()
            .map(|line| GnomonicPoint {
                x: line.start.x,
                y: line.start.y,
            })
            .collect();
        max_gnomonic_pair_haversine_m(&hull_vertices)
    }

    fn dense_local_positions() -> Vec<(Latitude, Longitude)> {
        (0..200)
            .map(|i| {
                let t = f64::from(i) / 200.0;
                let lat_deg = 55.6 + 0.08 * (t * 7.0 * TAU).sin() + 0.03 * (t * 23.0 * TAU).cos();
                let lon_deg = 12.5 + 0.12 * (t * 5.0 * TAU).cos() + 0.04 * (t * 19.0 * TAU).sin();
                position(lat_deg, lon_deg)
            })
            .collect()
    }

    fn dense_antimeridian_positions() -> Vec<(Latitude, Longitude)> {
        (0..200)
            .map(|i| {
                let t = f64::from(i) / 200.0;
                let lat_deg = 0.0 + 0.15 * (t * 7.0 * TAU).sin();
                let raw_lon = 179.95 + 0.25 * (t * 5.0 * TAU).cos() + 0.05 * (t * 17.0 * TAU).sin();
                let lon_deg = (raw_lon + 180.0).rem_euclid(360.0) - 180.0;
                position(lat_deg, lon_deg)
            })
            .collect()
    }

    fn dense_polar_positions(pole_sign: f64) -> Vec<(Latitude, Longitude)> {
        (0..200)
            .map(|i| {
                let t = f64::from(i) / 200.0;
                let colat =
                    0.04 + 0.06 * (t * 7.0 * TAU).sin().abs() + 0.02 * (t * 19.0 * TAU).cos();
                let lat_deg = pole_sign * (90.0 - colat);
                let raw_lon = -180.0 + 360.0 * (t * 3.0).fract();
                let lon_deg = (raw_lon + 180.0).rem_euclid(360.0) - 180.0;
                position(lat_deg, lon_deg)
            })
            .collect()
    }

    fn dense_collinear_positions() -> Vec<(Latitude, Longitude)> {
        (0..50)
            .map(|i| position(45.0 + f64::from(i) * 0.01, 10.0))
            .collect()
    }

    fn octagon_boundary_outlier_positions() -> Vec<(Latitude, Longitude)> {
        let mut pts: Vec<(Latitude, Longitude)> = (0..100)
            .map(|i| {
                let angle = f64::from(i) / 100.0 * TAU;
                position(50.0 + 0.02 * angle.sin(), 10.0 + 0.02 * angle.cos())
            })
            .collect();
        // Place a corner slightly outside the 8-direction octagon of the inner ring.
        pts.push(position(50.0 + 0.025, 10.0 + 0.012));
        pts.push(position(50.0 - 0.025, 10.0 - 0.012));
        pts
    }

    fn near_hemisphere_boundary_positions() -> Vec<(Latitude, Longitude)> {
        let mut pts = vec![position(0.0, 0.0), position(0.0, 179.9999)];
        for i in 1..20 {
            pts.push(position(f64::from(i) * 0.1, 90.0));
        }
        pts
    }

    fn wide_hemisphere_interior_point_positions() -> Vec<(Latitude, Longitude)> {
        vec![
            position(72.54, 1.91),
            position(72.54, -1.91),
            position(-31.33, 69.44),
            position(-31.33, -69.44),
            position(-59.66, 0.0),
        ]
    }

    #[rstest]
    #[case::local(dense_local_positions())]
    #[case::antimeridian(dense_antimeridian_positions())]
    #[case::north_pole(dense_polar_positions(1.0))]
    #[case::south_pole(dense_polar_positions(-1.0))]
    #[case::collinear(dense_collinear_positions())]
    #[case::octagon_outlier(octagon_boundary_outlier_positions())]
    #[case::near_hemisphere(near_hemisphere_boundary_positions())]
    #[case::wide_hemisphere_interior_point(wide_hemisphere_interior_point_positions())]
    fn diameter_matches_full_hull_and_pairwise_oracle(
        #[case] positions: Vec<(Latitude, Longitude)>,
    ) {
        let fast = point_set_diameter_m(&positions);
        let full_hull = full_gnomonic_hull_diameter_m(&positions);
        let pairwise = brute_force_diameter_m(&positions);

        assert!(
            (fast - full_hull).abs() < 1e-6,
            "fast={fast}, full_hull={full_hull}"
        );
        assert!(
            (fast - pairwise).abs() < 1e-3,
            "fast={fast}, pairwise={pairwise}"
        );
    }

    const TOLERANCE_KM: f64 = 0.5;
    const TOLERANCE_M: f64 = 500.0;
}
