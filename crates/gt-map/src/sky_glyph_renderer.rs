//! Satellite geometry glyphs with independent navigation rims and membership marks.

use std::cmp::Reverse;
use std::ops::Range;

use egui::{Pos2, Shape, Stroke, Vec2};
use gt_filter::TimeWindow;
#[cfg(test)]
use gt_types::satellites::Satellites;
use gt_types::{
    LoadedTrack, LodChunk, MercBounds, MercPoint, NavPoint, PlacedPoints, SatelliteMembership,
    SatelliteQueryScope, SkyGeometry, SkySatellite, SolutionState, TrackRef,
};
use gt_ui_theme::SatelliteMembershipMark;
use gt_ui_types::SkyGlyphVariant;
use smallvec::SmallVec;

use crate::collision_grid;
use crate::transform::MercTransform;

struct GlyphView<'a> {
    satellites: &'a [SkySatellite],
    loss: bool,
}

fn load_glyph_view<'a>(
    point: &NavPoint,
    geometry: SkyGeometry,
    scratch: &'a mut Vec<SkySatellite>,
) -> Option<GlyphView<'a>> {
    let evidence = point.sky_evidence(geometry)?;
    evidence.observed_satellites_into(scratch);
    Some(GlyphView {
        satellites: scratch,
        loss: point.resolved_navigation_state().state == SolutionState::NoFix,
    })
}

#[cfg(test)]
fn load_legacy_glyph_view<'a>(
    satellites: &Satellites,
    scratch: &'a mut Vec<SkySatellite>,
) -> GlyphView<'a> {
    scratch.clear();
    scratch.extend(satellites.satellites().map(SkySatellite::from_legacy));
    GlyphView {
        satellites: scratch,
        loss: satellites.fix_count() == 0,
    }
}

pub(crate) fn min_spacing_px(variant: SkyGlyphVariant) -> f32 {
    match variant {
        SkyGlyphVariant::Ring => RING_MIN_SPACING_PX,
        SkyGlyphVariant::Disc => DISC_MIN_SPACING_PX,
    }
}

/// Reusable glyph-decimation scratch, held across frames by the map widget.
/// Its per-geometry output lists are indexed like the caller's geometry list,
/// the same shape the satellite labels use.
pub(crate) type GlyphSelection = collision_grid::DecimationScratch<Candidate>;

/// The candidate occupying a grid cell. The most informative report (most
/// satellites in the fix) wins, tie-broken by the stable track/point key so
/// the selection cannot flicker between frames.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Candidate {
    /// Reversed so the highest fix count is the smallest candidate, which
    /// is the one [`collision_grid::DecimationScratch::resolve`] keeps.
    fix_rank: Reverse<u32>,
    track: TrackRef,
    point_index: usize,
    geometry_index: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct GlyphSelectionQuery {
    pub(crate) viewport: MercBounds,
    pub(crate) time_window: TimeWindow,
    pub(crate) cell_merc: f64,
    pub(crate) variant: SkyGlyphVariant,
}

/// Resolve which report-bearing points get a sky ring this frame, decimated
/// across all tracks at once. `tracks` yields each glyph-enabled track with
/// its geometry index and stable ref. `point_passes` applies the caller's
/// shared per-point semantic policy. Points outside `viewport` or without a
/// satellite report are skipped.
pub(crate) fn select_glyphs<'s, 'a>(
    scratch: &'s mut GlyphSelection,
    tracks: impl Iterator<Item = (usize, TrackRef, &'a LoadedTrack)>,
    geometry_count: usize,
    GlyphSelectionQuery {
        viewport,
        time_window,
        cell_merc,
        variant,
    }: GlyphSelectionQuery,
    mut point_passes: impl FnMut(TrackRef, usize, &NavPoint) -> bool,
) -> &'s [Vec<usize>] {
    let required_geometry = variant.required_geometry();
    let candidates = scratch.candidates();
    for (geometry_index, track_ref, track) in tracks {
        // A track with no geometry is drawn nowhere, so it carries no glyph.
        let Some(placed) = track.placed_points() else {
            continue;
        };
        let mut collect_range = |range: Range<usize>| {
            for point_index in range {
                let Some(point) = placed.get(point_index) else {
                    continue;
                };
                let (x, y) = (point.merc().x, point.merc().y);
                if x < viewport.x_min
                    || x > viewport.x_max
                    || y < viewport.y_min
                    || y > viewport.y_max
                {
                    continue;
                }
                if !point.fix.supports_sky_geometry(required_geometry) {
                    continue;
                }
                if !point_passes(track_ref, point_index, point.fix) {
                    continue;
                }
                candidates.push((
                    (x, y),
                    Candidate {
                        fix_rank: Reverse(
                            point
                                .fix
                                .resolved_used_count(SatelliteQueryScope::Global)
                                .map_or(0, |count| count.count),
                        ),
                        track: track_ref,
                        point_index,
                        geometry_index,
                    },
                ));
            }
        };

        let chunks = track.lod.full_point_chunks();
        if chunks
            .last()
            .is_some_and(|chunk| chunk.slots().end == placed.len())
        {
            for chunk in chunks {
                let extent = chunk.extent();
                if !time_window.overlaps(extent.time()) || !extent.merc().intersects(viewport) {
                    continue;
                }
                collect_range(chunk.slots());
            }
        } else {
            collect_range(0..placed.len());
        }
    }
    scratch.resolve(cell_merc, geometry_count, |c| {
        (c.geometry_index, c.point_index)
    })
}

/// Draw a single sky disc at `fix_pos` for one point's report, for the
/// plot-hover cross-highlight: scrubbing the time-series plot walks the disc
/// along the track. Always the detailed disc, regardless of the overlay's
/// own variant or whether the overlay is shown at all - it is a focus
/// indicator for the one point the plot cursor is on.
pub(crate) fn draw_hover_disc(ui: &egui::Ui, fix_pos: Pos2, point: &NavPoint, size_scale: f32) {
    let mut satellites = Vec::new();
    let Some(view) = load_glyph_view(point, SkyGeometry::Position, &mut satellites) else {
        return;
    };
    draw_disc(
        ui,
        fix_pos,
        fix_pos + disc_offset_for_samples(None, None, fix_pos, size_scale),
        &view,
        ui.visuals().weak_text_color(),
        ui.visuals().dark_mode,
        size_scale,
    );
}

/// Draw the sky glyphs of one track at `point_indices`, in `variant`.
///
/// `size_scale` shrinks the glyph in step with the heading arrows at lower
/// zoom (1.0 where the fix icons are full size), so glyphs never stay a
/// fixed pixel size while the track shrinks under them.
pub(crate) fn draw_glyphs(
    ui: &egui::Ui,
    track: &LoadedTrack,
    point_indices: &[usize],
    transform: &MercTransform,
    variant: SkyGlyphVariant,
    size_scale: f32,
) {
    let dark_mode = ui.visuals().dark_mode;
    let baseline_color = ui.visuals().weak_text_color();
    let Some(placed) = track.placed_points() else {
        return;
    };
    let chunks = track.lod.full_point_chunks();
    let mut satellites = Vec::new();
    for &pi in point_indices {
        let Some(point) = placed.get(pi) else {
            continue;
        };
        let Some(view) = load_glyph_view(point.fix, variant.required_geometry(), &mut satellites)
        else {
            continue;
        };
        let fix_pos = transform.to_screen(point.merc());
        match variant {
            SkyGlyphVariant::Ring => {
                draw_ring(ui, fix_pos, &view, baseline_color, dark_mode, size_scale);
            }
            SkyGlyphVariant::Disc => {
                let center = fix_pos
                    + disc_offset(
                        placed,
                        chunks,
                        pi,
                        transform,
                        point.merc(),
                        fix_pos,
                        size_scale,
                    );
                draw_disc(
                    ui,
                    fix_pos,
                    center,
                    &view,
                    baseline_color,
                    dark_mode,
                    size_scale,
                );
            }
        }
    }
}

fn draw_ring(
    ui: &egui::Ui,
    center: Pos2,
    view: &GlyphView<'_>,
    baseline_color: egui::Color32,
    dark_mode: bool,
    size_scale: f32,
) {
    let painter = ui.painter();
    let baseline = baseline_color.gamma_multiply(BASELINE_ALPHA);
    let radius = RING_RADIUS_PX * size_scale;
    let bead_radius = BEAD_RADIUS_PX * size_scale;
    let fix_loss = view.loss;

    if fix_loss {
        let points = fix_loss_circle_points(center, radius);
        painter.add(Shape::dashed_line(
            &points,
            Stroke::new(BASELINE_STROKE_PX, baseline),
            FIX_LOSS_DASH_PX * size_scale,
            FIX_LOSS_GAP_PX * size_scale,
        ));
    } else {
        painter.circle_stroke(center, radius, Stroke::new(BASELINE_STROKE_PX, baseline));
    }
    for satellite in view
        .satellites
        .iter()
        .filter(|satellite| view.loss || satellite.membership != SatelliteMembership::Unused)
    {
        if let Some(azimuth) = satellite.azimuth() {
            let color = gt_ui_theme::constellation_color(satellite.constellation(), dark_mode);
            SatelliteMembershipMark {
                membership: satellite.membership,
                radius: if satellite.membership == SatelliteMembership::Unused {
                    bead_radius - HOLLOW_BEAD_RADIUS_INSET_PX
                } else {
                    bead_radius
                },
                minimum_unknown_radius: gt_ui_theme::MAP_UNKNOWN_MEMBERSHIP_MIN_RADIUS_PX,
                color,
                edge: if satellite.membership == SatelliteMembership::Unused {
                    Stroke::new(HOLLOW_BEAD_STROKE_PX, color)
                } else {
                    Stroke::NONE
                },
                hollow_fill: egui::Color32::TRANSPARENT,
            }
            .paint(painter, bead_pos(center, azimuth, radius));
        }
    }
}

/// The vertices of a dashed fix-loss circle of `radius` around `center`,
/// north up. Stacks in a [`SmallVec`] since it is a per-glyph, per-frame
/// temporary handed straight to [`Shape::dashed_line`] as a slice.
fn fix_loss_circle_points(center: Pos2, radius: f32) -> SmallVec<[Pos2; FIX_LOSS_RING_POINTS]> {
    (0..=FIX_LOSS_SEGMENTS)
        .map(|i| {
            let angle = i as f32 / FIX_LOSS_SEGMENTS as f32 * std::f32::consts::TAU;
            center + Vec2::new(angle.sin(), -angle.cos()) * radius
        })
        .collect()
}

/// The screen position of a bead at `azimuth_deg` on a ring of `radius`,
/// north up.
fn bead_pos(center: Pos2, azimuth_deg: f32, radius: f32) -> Pos2 {
    let azimuth = azimuth_deg.to_radians();
    center + Vec2::new(azimuth.sin(), -azimuth.cos()) * radius
}

/// The offset from a fix to its sky-disc center.
///
/// Placed perpendicular to the local track tangent, on the outer side of a
/// bend, so the disc and its leader clear the trackline. Where the track is
/// straight the perpendicular is ambiguous, so the disc goes up (or, for a
/// vertical track, up-and-right). Where the anchor has no usable neighbor on
/// either side it falls back to [`DISC_OFFSET_PX`].
pub(crate) fn disc_offset(
    points: PlacedPoints<'_>,
    chunks: &[LodChunk],
    pi: usize,
    transform: &MercTransform,
    fix_merc: MercPoint,
    fix_pos: Pos2,
    size_scale: f32,
) -> Vec2 {
    let anchor_chunk = chunks
        .last()
        .is_some_and(|chunk| chunk.slots().end == points.len())
        .then(|| chunks.partition_point(|chunk| chunk.slots().end <= pi));
    let search = TangentSearch {
        points,
        chunks,
        anchor_index: pi,
        anchor_chunk,
        transform,
        fix_merc,
        fix_pos,
    };
    let prev = search.sample(TangentDirection::Backward);
    let next = search.sample(TangentDirection::Forward);
    disc_offset_for_samples(prev, next, fix_pos, size_scale)
}

#[derive(Clone, Copy)]
enum TangentDirection {
    Backward,
    Forward,
}

struct TangentSearch<'a> {
    points: PlacedPoints<'a>,
    chunks: &'a [LodChunk],
    anchor_index: usize,
    anchor_chunk: Option<usize>,
    transform: &'a MercTransform,
    fix_merc: MercPoint,
    fix_pos: Pos2,
}

impl TangentSearch<'_> {
    fn sample(&self, direction: TangentDirection) -> Option<Pos2> {
        let bounds = match direction {
            TangentDirection::Backward => 0..self.anchor_index,
            TangentDirection::Forward => self.anchor_index.saturating_add(1)..self.points.len(),
        };
        if bounds.is_empty() {
            return None;
        }
        let Some(anchor_chunk) = self.anchor_chunk else {
            return self.scan_range(bounds, direction);
        };
        let chunk_slice = match direction {
            TangentDirection::Backward => {
                let end = anchor_chunk.saturating_add(1).min(self.chunks.len());
                self.chunks.get(..end).unwrap_or_default()
            }
            TangentDirection::Forward => self.chunks.get(anchor_chunk..).unwrap_or_default(),
        };
        let px_per_merc = self.transform.px_per_merc();
        let mut try_chunk = |chunk: &LodChunk| -> Option<Pos2> {
            let slots = chunk.slots();
            let range = slots.start.max(bounds.start)..slots.end.min(bounds.end);
            if range.is_empty()
                || chunk_stays_within_tangent_radius(
                    chunk.extent().merc(),
                    self.fix_merc,
                    px_per_merc,
                )
            {
                return None;
            }
            self.scan_range(range, direction)
        };
        match direction {
            TangentDirection::Backward => chunk_slice.iter().rev().find_map(&mut try_chunk),
            TangentDirection::Forward => chunk_slice.iter().find_map(&mut try_chunk),
        }
    }

    fn scan_range(&self, range: Range<usize>, direction: TangentDirection) -> Option<Pos2> {
        let mut check = |idx: usize| -> Option<Pos2> {
            let point = self.points.get(idx)?;
            let pos = self.transform.to_screen(point.merc());
            ((pos - self.fix_pos).length() >= TANGENT_SAMPLE_MIN_PX).then_some(pos)
        };
        match direction {
            TangentDirection::Backward => range.rev().find_map(&mut check),
            TangentDirection::Forward => range.into_iter().find_map(&mut check),
        }
    }
}

fn chunk_stays_within_tangent_radius(
    bounds: MercBounds,
    anchor: MercPoint,
    px_per_merc: f64,
) -> bool {
    if bounds.crosses_the_antimeridian() {
        return false;
    }
    let dx = (anchor.x - bounds.x_min)
        .abs()
        .max((bounds.x_max - anchor.x).abs());
    let dy = (anchor.y - bounds.y_min)
        .abs()
        .max((bounds.y_max - anchor.y).abs());
    dx.hypot(dy) * px_per_merc < f64::from(TANGENT_SAMPLE_MIN_PX) - TANGENT_CHUNK_SLACK_PX
}

/// The disc offset given the neighbor samples already resolved on each side.
/// Split from [`disc_offset`] so the placement geometry is testable without a
/// [`MercTransform`].
fn disc_offset_for_samples(
    prev: Option<Pos2>,
    next: Option<Pos2>,
    fix_pos: Pos2,
    size_scale: f32,
) -> Vec2 {
    let tangent = match (prev, next) {
        (Some(p), Some(n)) => n - p,
        (Some(p), None) => fix_pos - p,
        (None, Some(n)) => n - fix_pos,
        (None, None) => return DISC_OFFSET_PX * size_scale,
    };
    // A hairpin can leave the two samples nearly coincident, so guard the
    // normalization.
    if tangent.length() < f32::EPSILON {
        return DISC_OFFSET_PX * size_scale;
    }
    outward_normal(tangent, fix_pos, prev, next) * (DISC_OFFSET_PX.length() * size_scale)
}

/// A unit normal to `tangent`, on the outer side of the bend defined by the
/// neighbor samples. On a straight run (no measurable bend) it returns the
/// upward normal, breaking a vertical tie toward the right so the disc still
/// reads as sitting above and beside the track.
fn outward_normal(tangent: Vec2, fix_pos: Pos2, prev: Option<Pos2>, next: Option<Pos2>) -> Vec2 {
    let candidate = -tangent.normalized().rot90();
    // Vector from the fix to the midpoint of the neighbor samples. Its
    // component along `candidate` (perpendicular to the tangent) is the bend:
    // the tangential part is projected out, so uneven per-side spacing on a
    // straight run does not register as curvature.
    let to_midpoint = match (prev, next) {
        (Some(p), Some(n)) => (p.to_vec2() + n.to_vec2()) * 0.5 - fix_pos.to_vec2(),
        _ => Vec2::ZERO,
    };
    let bend = candidate.dot(to_midpoint);
    if bend.abs() >= CURVE_MIN_PX {
        // Point away from the concave side (the midpoint lies inside the bend).
        if bend <= 0.0 { candidate } else { -candidate }
    } else {
        // Straight: prefer the upward normal (more negative y). For a vertical
        // track, whose normals are horizontal, break the tie toward the right.
        let up = if candidate.y <= -candidate.y {
            candidate
        } else {
            -candidate
        };
        // `up.y.abs() > EPSILON` is just "the normal isn't horizontal". Only
        // then does the y test above settle it, otherwise fall to the x tie.
        if up.y.abs() > f32::EPSILON || up.x >= 0.0 {
            up
        } else {
            -up
        }
    }
}

fn draw_disc(
    ui: &egui::Ui,
    fix_pos: Pos2,
    center: Pos2,
    view: &GlyphView<'_>,
    rim_color: egui::Color32,
    dark_mode: bool,
    size_scale: f32,
) {
    let painter = ui.painter();
    let radius = DISC_RADIUS_PX * size_scale;
    let dot_radius = DISC_DOT_RADIUS_PX * size_scale;
    let rim = rim_color.gamma_multiply(DISC_RIM_ALPHA);

    // Leader from the fix to the near edge of the disc rim.
    let to_fix = (fix_pos - center).normalized();
    painter.line_segment(
        [fix_pos, center + to_fix * radius],
        Stroke::new(BASELINE_STROKE_PX, rim),
    );
    painter.circle_filled(
        center,
        radius,
        ui.visuals().panel_fill.gamma_multiply(DISC_BACKING_ALPHA),
    );

    if view.loss {
        let points = fix_loss_circle_points(center, radius);
        painter.add(Shape::dashed_line(
            &points,
            Stroke::new(BASELINE_STROKE_PX, rim),
            FIX_LOSS_DASH_PX * size_scale,
            FIX_LOSS_GAP_PX * size_scale,
        ));
    } else {
        painter.circle_stroke(center, radius, Stroke::new(BASELINE_STROKE_PX, rim));
    }
    for satellite in view
        .satellites
        .iter()
        .filter(|satellite| satellite.membership != SatelliteMembership::Unused)
    {
        let (Some(azimuth), Some(elevation)) = (satellite.azimuth(), satellite.elevation()) else {
            continue;
        };
        let color = gt_ui_theme::constellation_color(satellite.constellation(), dark_mode);
        let offset = gt_sky::unit_disc_position(azimuth, elevation) * radius;
        SatelliteMembershipMark {
            membership: satellite.membership,
            radius: dot_radius,
            minimum_unknown_radius: gt_ui_theme::MAP_UNKNOWN_MEMBERSHIP_MIN_RADIUS_PX,
            color,
            edge: Stroke::NONE,
            hollow_fill: egui::Color32::TRANSPARENT,
        }
        .paint(painter, center + offset);
    }
}

const HOLLOW_BEAD_RADIUS_INSET_PX: f32 = 0.5;

/// Minimum on-screen spacing between sky rings. The decimation cell size,
/// so denser reports thin to at most one ring per this many pixels.
const RING_MIN_SPACING_PX: f32 = 72.0;

/// Minimum on-screen spacing between sky discs. Wider than the rings, since
/// an offset disc occupies more room than a centered ring.
const DISC_MIN_SPACING_PX: f32 = 112.0;

/// Zoom at or above which sky glyphs draw, matching where per-fix icons become
/// legible. Below it a track collapses to a few pixels.
pub(crate) const MIN_ZOOM: f64 = 13.0;

/// Outer radius of the ring annulus. The hole keeps the fix's heading arrow
/// visible.
const RING_RADIUS_PX: f32 = 15.0;

/// Stroke width of the ring baseline and the disc rim.
const BASELINE_STROKE_PX: f32 = 1.0;

/// Alpha of the ring baseline, kept low so the ring reads as background
/// context.
const BASELINE_ALPHA: f32 = 0.35;

/// Radius of a satellite bead on the ring.
const BEAD_RADIUS_PX: f32 = 3.0;

/// Stroke width of a hollow (fix-loss) bead.
const HOLLOW_BEAD_STROKE_PX: f32 = 1.4;

/// Dash and gap lengths of the fix-loss baseline ring / disc rim.
const FIX_LOSS_DASH_PX: f32 = 3.0;
const FIX_LOSS_GAP_PX: f32 = 3.0;
/// Polyline segments approximating a dashed fix-loss circle.
const FIX_LOSS_SEGMENTS: u32 = 48;
/// Vertices in that polyline (segments plus the closing point). The circle is
/// a per-glyph, per-frame temporary, so it stacks in a [`SmallVec`] of this
/// capacity.
const FIX_LOSS_RING_POINTS: usize = FIX_LOSS_SEGMENTS as usize + 1;

/// Radius of the sky disc.
const DISC_RADIUS_PX: f32 = 20.0;

/// Fallback offset from the fix to the disc center where the track is
/// straight or the anchor has no usable neighbor - up and to the side, like
/// the satellite-label anchor, so the disc and its leader clear the fix and
/// its heading arrow. On a curve the disc is placed perpendicular to the
/// track instead (see [`disc_offset`]). This vector's length sets that
/// perpendicular distance.
const DISC_OFFSET_PX: Vec2 = Vec2::new(14.0, -36.0);

/// A neighbor sample must lie at least this far from the anchor on screen
/// before it defines the local track tangent, so nearly-coincident points
/// don't yield a noisy direction.
const TANGENT_SAMPLE_MIN_PX: f32 = 8.0;

/// Keeps a chunk whose farthest corner sits within f32 rounding error of
/// [`TANGENT_SAMPLE_MIN_PX`] from being skipped.
const TANGENT_CHUNK_SLACK_PX: f64 = 1e-2;

/// A bend sharper than this (perpendicular offset of the neighbor midpoint
/// from the fix, in screen px) places the disc on the bend's outer side.
/// Below it the track is treated as straight and the disc goes up.
const CURVE_MIN_PX: f32 = 1.5;

/// Alpha of the disc's translucent backing fill, for contrast against map
/// tiles without hiding them.
const DISC_BACKING_ALPHA: f32 = 0.78;

/// Alpha of the disc rim and leader, low like the ring baseline.
const DISC_RIM_ALPHA: f32 = 0.6;

/// Radius of a satellite dot inside the disc.
const DISC_DOT_RADIUS_PX: f32 = 2.2;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gt_filter::{GlobalFilter, TimeWindow};
    use gt_types::fixtures::{self, FixKind, MetricOffset};
    use gt_types::satellites::{Constellation, Satellite, Satellites};
    use gt_types::{
        Latitude, Longitude, MercBounds, NavPoint, SatelliteMembership, SolutionState, TrackLod,
        mercator,
    };
    use gt_ui_types::SkyGlyphVariant;
    use jiff::{SignedDuration, Timestamp};

    use super::{
        DISC_OFFSET_PX, DISC_RADIUS_PX, GlyphSelection, GlyphSelectionQuery, RING_RADIUS_PX,
    };
    use crate::test_util;
    use crate::transform::MercTransform;

    fn sat(constellation: Constellation, azimuth: f32, in_fix: bool) -> Satellite {
        Satellite::new(
            constellation,
            1,
            Some(45.0),
            Some(azimuth),
            Some(40.0),
            in_fix,
        )
    }

    fn report(sats: Vec<Satellite>) -> Satellites {
        Satellites::new(None, None, sats)
    }

    /// A track from `(x_m, y_m, report)` specs. A `None` report is a plain
    /// point that anchors no glyph.
    fn track(points: &[(f64, f64, Option<Satellites>)]) -> gt_types::LoadedTrack {
        let points = points
            .iter()
            .map(|(east_m, north_m, report)| {
                gt_test_utils::fixtures::nav_point_at_meters(
                    MetricOffset {
                        east_m: *east_m,
                        north_m: *north_m,
                    },
                    report.clone(),
                )
            })
            .collect();
        gt_test_utils::loaded_track_with_points(points)
    }

    fn select(track: &gt_types::LoadedTrack, cell_merc: f64) -> Vec<Vec<usize>> {
        let mut scratch = GlyphSelection::default();
        super::select_glyphs(
            &mut scratch,
            [(0, test_util::track0(), track)].into_iter(),
            1,
            GlyphSelectionQuery {
                viewport: WORLD,
                time_window: TimeWindow::All,
                cell_merc,
                variant: SkyGlyphVariant::Ring,
            },
            |_, _, _| true,
        )
        .to_vec()
    }

    #[test]
    fn only_report_bearing_points_anchor_a_glyph() {
        let track = track(&[
            (0.0, 0.0, None),
            (
                5_000.0,
                0.0,
                Some(report(vec![sat(Constellation::Gps, 45.0, true)])),
            ),
            (10_000.0, 0.0, None),
        ]);
        // A cell far smaller than the spacing, so decimation keeps every
        // eligible point - only index 1 carries a report.
        assert_eq!(select(&track, 1e-9), vec![vec![1]]);
    }

    #[rstest::rstest]
    #[case::azimuth_only(false, SkyGlyphVariant::Ring, true)]
    #[case::missing_elevation(false, SkyGlyphVariant::Disc, false)]
    #[case::position(true, SkyGlyphVariant::Disc, true)]
    fn canonical_observations_determine_glyph_eligibility(
        #[case] elevation: bool,
        #[case] variant: SkyGlyphVariant,
        #[case] expected: bool,
    ) {
        let mut track = track(&[(
            0.0,
            0.0,
            Some(report(vec![sat(Constellation::Gps, 45.0, true)])),
        )]);
        let point = &mut Arc::make_mut(&mut track.points)[0];
        point.satellites = None;
        point.satellite_evidence.usage.clear();
        if !elevation {
            point.satellite_evidence.observations[0].satellites[0]
                .measurements
                .elevation = None;
        }
        let mut scratch = GlyphSelection::default();
        let selected = super::select_glyphs(
            &mut scratch,
            [(0, test_util::track0(), &track)].into_iter(),
            1,
            GlyphSelectionQuery {
                viewport: WORLD,
                time_window: TimeWindow::All,
                cell_merc: 1e-9,
                variant,
            },
            |_, _, _| true,
        );
        assert_eq!(!selected[0].is_empty(), expected);
        let mut satellites = Vec::new();
        let view = super::load_glyph_view(
            &track.points[0],
            variant.required_geometry(),
            &mut satellites,
        );
        assert_eq!(view.is_some(), expected);
        if let Some(view) = view {
            assert!(!view.loss);
            assert_eq!(view.satellites[0].membership, SatelliteMembership::Unknown);
        }
    }

    #[rstest::rstest]
    #[case::fix_with_zero(SolutionState::Fix, 0, false)]
    #[case::no_fix_with_positive_count(SolutionState::NoFix, 12, true)]
    #[case::unknown_with_zero(SolutionState::Unknown, 0, false)]
    fn glyph_loss_decoration_uses_explicit_navigation_state(
        #[case] state: SolutionState,
        #[case] count: u32,
        #[case] loss: bool,
    ) {
        let mut track = track(&[(
            0.0,
            0.0,
            Some(report(vec![sat(Constellation::Gps, 45.0, true)])),
        )]);
        let point = &mut Arc::make_mut(&mut track.points)[0];
        point.navigation.state = Some(state);
        point.navigation.used_count = Some(count);
        let mut satellites = Vec::new();
        let view = super::load_glyph_view(
            &track.points[0],
            super::SkyGeometry::Position,
            &mut satellites,
        )
        .expect("geometry");
        assert_eq!(view.loss, loss);
    }

    #[rstest::rstest]
    #[case::dark_full(true, 1.0, "sky_loss_membership_dark")]
    #[case::light_full(false, 1.0, "sky_loss_membership_light")]
    #[case::dark_compact(true, 0.25, "sky_loss_membership_compact_dark")]
    #[case::light_compact(false, 0.25, "sky_loss_membership_compact_light")]
    fn navigation_loss_preserves_rendered_membership(
        #[case] dark_mode: bool,
        #[case] size_scale: f32,
        #[case] snapshot: &str,
    ) {
        let mut track = track(&[(0.0, 0.0, None)]);
        let mut satellites = vec![sat(Constellation::Gps, 45.0, true)];
        for (prn, azimuth) in [(2, 150.0), (3, 270.0)] {
            satellites.push(Satellite::new(
                Constellation::Gps,
                prn,
                Some(45.0),
                Some(azimuth),
                None,
                false,
            ));
        }
        let point = &mut Arc::make_mut(&mut track.points)[0];
        *point = gt_test_utils::fixtures::nav_point_at_meters(
            MetricOffset {
                east_m: 0.0,
                north_m: 0.0,
            },
            Some(report(satellites)),
        );
        point.navigation.state = Some(SolutionState::NoFix);
        point.navigation.used_count = Some(12);
        point.satellite_evidence.usage[0].satellites[2].membership = SatelliteMembership::Unknown;
        let mut sat_scratch = Vec::new();
        let view_loss = super::load_glyph_view(
            &track.points[0],
            super::SkyGeometry::Position,
            &mut sat_scratch,
        )
        .expect("geometry")
        .loss;
        let mut harness = test_util::harness_builder()
            .theme(dark_mode)
            .size(egui::vec2(240.0, 150.0))
            .ui(move |ui| {
                let view = super::GlyphView {
                    satellites: &sat_scratch,
                    loss: view_loss,
                };
                let rim = ui.visuals().weak_text_color();
                super::draw_ring(
                    ui,
                    egui::pos2(60.0, 65.0),
                    &view,
                    rim,
                    dark_mode,
                    size_scale,
                );
                super::draw_disc(
                    ui,
                    egui::pos2(160.0, 120.0),
                    egui::pos2(160.0, 65.0),
                    &view,
                    rim,
                    dark_mode,
                    size_scale,
                );
            });
        harness.run();
        let color = gt_ui_theme::constellation_color(Constellation::Gps, dark_mode);
        let shapes = &harness.inner.output().shapes;
        let filled = shapes
            .iter()
            .filter(
                |shape| matches!(&shape.shape, egui::Shape::Circle(circle) if circle.fill == color),
            )
            .count();
        let hollow = shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Circle(circle) if circle.stroke.color == color && circle.fill == egui::Color32::TRANSPARENT)).count();
        let diamonds: Vec<_> = shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Path(path)
                    if path.closed && path.points.len() == 4 && path.fill == color =>
                {
                    Some(path)
                }
                _ => None,
            })
            .collect();
        assert_eq!((filled, hollow, diamonds.len()), (2, 1, 2));
        assert!(
            diamonds
                .iter()
                .all(|diamond| diamond.visual_bounding_rect().width() >= 3.0)
        );
        assert_eq!(
            shapes
                .iter()
                .filter(
                    |shape| matches!(&shape.shape, egui::Shape::Vec(dashes) if dashes.len() > 10)
                )
                .count(),
            2
        );
        harness.snapshot(snapshot);
    }

    #[test]
    fn dense_reports_thin_to_one_per_cell() {
        // Three report points ~1 m apart, in a ~55 m cell: one survives.
        let track = track(&[
            (
                0.0,
                0.0,
                Some(report(vec![sat(Constellation::Gps, 45.0, true)])),
            ),
            (
                1.0,
                0.0,
                Some(report(vec![sat(Constellation::Gps, 90.0, true)])),
            ),
            (
                2.0,
                0.0,
                Some(report(vec![sat(Constellation::Gps, 180.0, true)])),
            ),
        ]);
        let selected = select(&track, 55.0 / 40_000_000.0);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].len(), 1);
    }

    #[test]
    fn the_most_informative_report_wins_a_cell() {
        // Two reports in one cell: the one with more satellites in the fix
        // wins, regardless of point order.
        let track = track(&[
            (
                0.0,
                0.0,
                Some(report(vec![sat(Constellation::Gps, 45.0, true)])),
            ),
            (
                1.0,
                0.0,
                Some(report(vec![
                    sat(Constellation::Gps, 45.0, true),
                    sat(Constellation::Galileo, 200.0, true),
                    sat(Constellation::Beidou, 300.0, true),
                ])),
            ),
        ]);
        assert_eq!(select(&track, 1.0), vec![vec![1]]);
    }

    #[test]
    fn distant_reports_each_keep_a_glyph() {
        let track = track(&[
            (
                0.0,
                0.0,
                Some(report(vec![sat(Constellation::Gps, 45.0, true)])),
            ),
            (
                1_100_000.0,
                0.0,
                Some(report(vec![sat(Constellation::Gps, 90.0, true)])),
            ),
        ]);
        assert_eq!(select(&track, 55.0 / 40_000_000.0), vec![vec![0, 1]]);
    }

    #[test]
    fn out_of_viewport_reports_are_skipped() {
        let track = track(&[(
            5_000.0,
            5_000.0,
            Some(report(vec![sat(Constellation::Gps, 45.0, true)])),
        )]);
        let nothing = gt_types::MercBounds {
            x_min: 0.9,
            x_max: 1.0,
            y_min: 0.9,
            y_max: 1.0,
        };
        let mut scratch = GlyphSelection::default();
        let selected = super::select_glyphs(
            &mut scratch,
            [(0, test_util::track0(), &track)].into_iter(),
            1,
            GlyphSelectionQuery {
                viewport: nothing,
                time_window: TimeWindow::All,
                cell_merc: 1e-9,
                variant: SkyGlyphVariant::Ring,
            },
            |_, _, _| true,
        );
        assert_eq!(selected.to_vec(), vec![Vec::<usize>::new()]);
    }

    /// Snapshot: the three ring states side by side - open sky (a full bead
    /// circle), a gap toward the north (blocked sky), and a fix loss (dashed
    /// baseline, hollow beads).
    #[test]
    fn sky_rings() {
        let spread = |in_fix: bool| {
            report(
                [20.0, 70.0, 130.0, 200.0, 250.0, 310.0]
                    .into_iter()
                    .map(|az| sat(Constellation::Gps, az, in_fix))
                    .collect(),
            )
        };
        // Beads only on the southern/eastern half: the north reads as blocked.
        let gapped = report(
            [110.0, 150.0, 200.0, 250.0]
                .into_iter()
                .map(|az| sat(Constellation::Galileo, az, true))
                .collect(),
        );
        let mut harness = test_util::harness_builder()
            .size(egui::vec2(360.0, 120.0))
            .theme(true)
            .ui(move |ui| {
                let baseline = ui.visuals().weak_text_color();
                let dark = ui.visuals().dark_mode;
                let y = 60.0;
                let gap = RING_RADIUS_PX * 4.0;
                let mut scratch = Vec::new();
                super::draw_ring(
                    ui,
                    egui::pos2(gap, y),
                    &super::load_legacy_glyph_view(&spread(true), &mut scratch),
                    baseline,
                    dark,
                    1.0,
                );
                super::draw_ring(
                    ui,
                    egui::pos2(gap * 2.0, y),
                    &super::load_legacy_glyph_view(&gapped, &mut scratch),
                    baseline,
                    dark,
                    1.0,
                );
                super::draw_ring(
                    ui,
                    egui::pos2(gap * 3.0, y),
                    &super::load_legacy_glyph_view(&spread(false), &mut scratch),
                    baseline,
                    dark,
                    1.0,
                );
            });
        harness.run();
        harness.snapshot("sky_rings");
    }

    /// Snapshot: the disc variant - a full-sky report offset with its leader,
    /// a report leaning south (northern sky blocked), and a fix loss (dashed
    /// rim, no dots).
    #[test]
    fn sky_discs() {
        let sat_el = |constellation, az: f32, el: f32, in_fix| {
            Satellite::new(constellation, 1, Some(el), Some(az), Some(40.0), in_fix)
        };
        let spread = report(
            [(45.0, 62.0), (110.0, 35.0), (200.0, 71.0), (300.0, 20.0)]
                .into_iter()
                .map(|(az, el)| sat_el(Constellation::Gps, az, el, true))
                .collect(),
        );
        let southern = report(
            [(150.0, 25.0), (200.0, 40.0), (250.0, 18.0)]
                .into_iter()
                .map(|(az, el)| sat_el(Constellation::Galileo, az, el, true))
                .collect(),
        );
        let fix_loss = report(
            [(45.0, 30.0), (200.0, 20.0)]
                .into_iter()
                .map(|(az, el)| sat_el(Constellation::Gps, az, el, false))
                .collect(),
        );
        let mut harness = test_util::harness_builder()
            .size(egui::vec2(300.0, 140.0))
            .theme(true)
            .ui(move |ui| {
                let rim = ui.visuals().weak_text_color();
                let dark = ui.visuals().dark_mode;
                let y = 110.0;
                let gap = DISC_RADIUS_PX * 3.0;
                let disc = |ui: &egui::Ui, fix: egui::Pos2, sats: &Satellites| {
                    let mut scratch = Vec::new();
                    super::draw_disc(
                        ui,
                        fix,
                        fix + DISC_OFFSET_PX,
                        &super::load_legacy_glyph_view(sats, &mut scratch),
                        rim,
                        dark,
                        1.0,
                    );
                };
                disc(ui, egui::pos2(gap, y), &spread);
                disc(ui, egui::pos2(gap * 2.0, y), &southern);
                disc(ui, egui::pos2(gap * 3.0, y), &fix_loss);
            });
        harness.run();
        harness.snapshot("sky_discs");
    }

    /// On a straight run the disc sits above the track: a horizontal track
    /// pushes the disc up, a vertical track up-and-right (there is no "up"
    /// perpendicular, so the tie breaks rightward).
    #[test]
    fn straight_track_places_the_disc_above() {
        let fix = egui::pos2(50.0, 50.0);
        let up = super::outward_normal(egui::vec2(1.0, 0.0), fix, None, None);
        assert!(
            up.y < 0.0,
            "horizontal track should push the disc up: {up:?}"
        );

        let side = super::outward_normal(egui::vec2(0.0, 1.0), fix, None, None);
        assert!(
            side.x > 0.0 && side.y.abs() < f32::EPSILON,
            "vertical track should push the disc to the right: {side:?}"
        );
    }

    /// On a bend the disc goes to the outer (convex) side, so it and its
    /// leader clear the trackline. A peak (neighbors below the fix) pushes the
    /// disc up. A valley (neighbors above) pushes it down.
    #[test]
    fn curved_track_places_the_disc_on_the_outer_side() {
        let fix = egui::pos2(50.0, 50.0);
        // Peak: both neighbors sit below the fix (larger y), so the outer side
        // is up.
        let peak = super::outward_normal(
            egui::vec2(1.0, 0.0),
            fix,
            Some(egui::pos2(30.0, 60.0)),
            Some(egui::pos2(70.0, 60.0)),
        );
        assert!(peak.y < 0.0, "peak should push the disc up: {peak:?}");

        // Valley: both neighbors sit above the fix, so the outer side is down.
        let valley = super::outward_normal(
            egui::vec2(1.0, 0.0),
            fix,
            Some(egui::pos2(30.0, 40.0)),
            Some(egui::pos2(70.0, 40.0)),
        );
        assert!(
            valley.y > 0.0,
            "valley should push the disc down: {valley:?}"
        );

        // The result is always a unit vector.
        for n in [peak, valley] {
            assert!((n.length() - 1.0).abs() < 1e-4, "normal not unit: {n:?}");
        }
    }

    /// A straight run with unevenly-spaced neighbors (the common case for
    /// irregularly-timestamped tracks) must still read as straight: the bend
    /// test projects out the along-track component, so lopsided spacing does
    /// not masquerade as curvature and flip the disc across the line.
    #[test]
    fn asymmetric_spacing_on_a_straight_run_still_reads_as_straight() {
        let fix = egui::pos2(50.0, 50.0);
        // Collinear, but the next sample is far more distant than the prev one.
        let normal = super::outward_normal(
            egui::vec2(1.0, 0.0),
            fix,
            Some(egui::pos2(40.0, 50.0)),
            Some(egui::pos2(95.0, 50.0)),
        );
        assert!(
            normal.y < 0.0,
            "asymmetric-but-straight should still push the disc up: {normal:?}"
        );
    }

    /// At a track end only one neighbor exists, so there is no bend to measure:
    /// the disc uses the straight fallback and stays offset by the standard
    /// distance.
    #[test]
    fn track_end_uses_the_straight_fallback() {
        let fix = egui::pos2(50.0, 50.0);
        // Only a prev sample (anchor is the last point), horizontal track.
        let offset = super::disc_offset_for_samples(Some(egui::pos2(30.0, 50.0)), None, fix, 1.0);
        assert!(
            offset.y < 0.0,
            "one-sided anchor should place up: {offset:?}"
        );
        assert!(
            (offset.length() - DISC_OFFSET_PX.length()).abs() < 1e-3,
            "offset should keep the standard distance: {offset:?}"
        );

        // No neighbors at all falls back to the fixed offset verbatim.
        let none = super::disc_offset_for_samples(None, None, fix, 1.0);
        assert!(
            (none - DISC_OFFSET_PX).length() < 1e-4,
            "expected fixed fallback: {none:?}"
        );
    }

    /// Discs are offset and larger than rings, so they decimate more
    /// sparsely - a swap of the two match arms would flip this ordering.
    #[test]
    fn discs_decimate_more_sparsely_than_rings() {
        assert!(
            super::min_spacing_px(SkyGlyphVariant::Disc)
                > super::min_spacing_px(SkyGlyphVariant::Ring)
        );
    }

    #[test]
    fn chunk_culled_selection_matches_full_scan_across_viewport_time_and_antimeridian() {
        let start = Timestamp::UNIX_EPOCH;
        let report = report(vec![sat(Constellation::Gps, 45.0, true)]);
        let build_track = |lon_at: &dyn Fn(usize) -> f64| {
            let points: Vec<NavPoint> = (0..600)
                .map(|index| {
                    let point = fixtures::nav_point(
                        start + SignedDuration::from_secs(index as i64),
                        Latitude::new(0.0),
                        Longitude::new(mercator::wrap_longitude_degrees(lon_at(index))),
                        FixKind::Measured,
                    );
                    NavPoint::new(point.tpv, Some(report.clone()))
                })
                .collect();
            let mut chunked = gt_test_utils::loaded_track_with_points(points);
            let unchunked = chunked.clone();
            chunked.lod = gt_track_builder::build_track_lod(chunked.placed_points().unwrap());
            assert!(!chunked.lod.full_point_chunks().is_empty());
            assert!(unchunked.lod.full_point_chunks().is_empty());
            (chunked, unchunked)
        };

        let (mid_chunked, mid_unchunked) = build_track(&|i| 12.0 + i as f64 * 0.001);
        let placed = mid_chunked.placed_points().unwrap();
        let vp_left = placed.get(250).unwrap().merc();
        let vp_right = placed.get(320).unwrap().merc();
        let narrow_viewport = MercBounds {
            x_min: vp_left.x,
            x_max: vp_right.x,
            y_min: vp_left.y - 0.01,
            y_max: vp_right.y + 0.01,
        };
        let filter = GlobalFilter::default().with_time_bounds(
            Some(start + SignedDuration::from_secs(260)),
            Some(start + SignedDuration::from_secs(310)),
        );
        let narrow_query = GlyphSelectionQuery {
            viewport: narrow_viewport,
            time_window: filter.time_window(),
            cell_merc: 1e-9,
            variant: SkyGlyphVariant::Ring,
        };
        let mut chunked_visits = 0_usize;
        let mut scratch = GlyphSelection::default();
        let got = super::select_glyphs(
            &mut scratch,
            [(0, test_util::track0(), &mid_chunked)].into_iter(),
            1,
            narrow_query,
            |_, _, point| {
                chunked_visits += 1;
                gt_filter::point_passes_time_filter(point.tpv.time().utc(), &filter)
            },
        )
        .to_vec();
        let expected = super::select_glyphs(
            &mut scratch,
            [(0, test_util::track0(), &mid_unchunked)].into_iter(),
            1,
            narrow_query,
            |_, _, point| gt_filter::point_passes_time_filter(point.tpv.time().utc(), &filter),
        )
        .to_vec();
        assert_eq!(got, expected);
        assert_eq!(got[0].len(), 51);
        assert!(chunked_visits < mid_chunked.points.len());

        let (anti_chunked, anti_unchunked) = build_track(&|i| 179.7 + i as f64 * 0.001);
        assert!(
            anti_chunked
                .lod
                .full_point_chunks()
                .iter()
                .any(|chunk| chunk.extent().merc().crosses_the_antimeridian())
        );
        let east_edge = MercBounds {
            x_min: 0.999,
            x_max: 1.0,
            y_min: 0.0,
            y_max: 1.0,
        };
        let west_edge = MercBounds {
            x_min: 0.0,
            x_max: 0.001,
            y_min: 0.0,
            y_max: 1.0,
        };
        for viewport in [east_edge, west_edge] {
            let query = GlyphSelectionQuery {
                viewport,
                time_window: TimeWindow::All,
                cell_merc: 1e-9,
                variant: SkyGlyphVariant::Ring,
            };
            let chunked_selected = super::select_glyphs(
                &mut scratch,
                [(0, test_util::track0(), &anti_chunked)].into_iter(),
                1,
                query,
                |_, _, _| true,
            )
            .to_vec();
            let unchunked_selected = super::select_glyphs(
                &mut scratch,
                [(0, test_util::track0(), &anti_unchunked)].into_iter(),
                1,
                query,
                |_, _, _| true,
            )
            .to_vec();
            assert_eq!(chunked_selected, unchunked_selected);
            assert!(!chunked_selected[0].is_empty());
        }
    }

    #[test]
    fn chunk_skipped_disc_offset_matches_full_scan_across_stationary_pause() {
        let start = Timestamp::UNIX_EPOCH;
        let points: Vec<NavPoint> = (0..700)
            .map(|index| {
                let (lat, lon) = if index < 150 {
                    (55.0, 12.0 + index as f64 * 0.000_05)
                } else if index < 550 {
                    (55.0, 12.0 + 150.0 * 0.000_05)
                } else {
                    (
                        55.0 + (index - 550) as f64 * 0.000_05,
                        12.0 + 150.0 * 0.000_05,
                    )
                };
                fixtures::nav_point(
                    start + SignedDuration::from_secs(index as i64),
                    Latitude::new(lat),
                    Longitude::new(lon),
                    FixKind::Measured,
                )
            })
            .collect();
        let mut track = gt_test_utils::loaded_track_with_points(points);
        let placed = track.placed_points().unwrap();
        track.lod = gt_track_builder::build_track_lod(placed);
        let placed = track.placed_points().unwrap();
        let transform = MercTransform::for_test_view(
            256.0 * 2_f64.powi(15),
            Latitude::new(55.0),
            Longitude::new(12.0 + 150.0 * 0.000_05),
            egui::pos2(500.0, 500.0),
        );
        for index in [50, 150, 350, 549, 620] {
            let point = placed.get(index).unwrap();
            let fix_pos = transform.to_screen(point.merc());
            let chunked = super::disc_offset(
                placed,
                track.lod.full_point_chunks(),
                index,
                &transform,
                point.merc(),
                fix_pos,
                1.0,
            );
            let unchunked = super::disc_offset(
                placed,
                TrackLod::default().full_point_chunks(),
                index,
                &transform,
                point.merc(),
                fix_pos,
                1.0,
            );
            assert_eq!(chunked, unchunked, "mismatch at anchor {index}");
        }
    }

    const WORLD: gt_types::MercBounds = gt_types::MercBounds {
        x_min: 0.0,
        x_max: 1.0,
        y_min: 0.0,
        y_max: 1.0,
    };
}
