//! The whole-track sky trails plot: every satellite's path across the sky
//! over a track, drawn as a polyline that brightens around the scrubbed
//! instant, with a scrubber marker and a per-constellation filter/focus.

use std::mem;
use std::ops::Range;

use egui::{Color32, Pos2, Sense, Stroke, Vec2};
use gt_types::satellites::{Constellation, ConstellationSet, SatSample};
use gt_types::{GpsTime, SatelliteIdentity, SkySatellite};
use gt_ui_theme::SatelliteMembershipMark;

use crate::style;
use crate::trails::{
    SkyTrail, SkyTrails, SkyTrailsId, SlipMark, TrailMembershipFilter, TrailSample,
};
use crate::{grid, heatmap, plot_common};

/// Decimated unit-disc runs cached across frames for one [`SkyTrails`],
/// plot radius, and `in_fix_only` mode. Independent of the plot center so
/// moving the window reuses the cached vertices.
#[derive(Debug, Default)]
pub struct TrailRunCache {
    key: Option<TrailRunCacheKey>,
    vertices: Vec<UnitDiscVertex>,
    runs: Vec<Range<usize>>,
    trail_runs: Vec<Range<usize>>,
    #[cfg(test)]
    rebuilds: u64,
}

impl TrailRunCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_populated(&mut self, trails: &SkyTrails, radius: f32, in_fix_only: bool) {
        let key = TrailRunCacheKey {
            trails_id: trails.id(),
            radius_bits: radius.to_bits(),
            in_fix_only,
        };
        if self.key == Some(key) {
            return;
        }
        self.vertices.clear();
        self.runs.clear();
        self.trail_runs.clear();
        self.trail_runs.reserve(trails.trails().len());
        for trail in trails.trails() {
            let runs_start = self.runs.len();
            collect_trail_runs_into(
                trail,
                radius,
                in_fix_only,
                &mut self.vertices,
                &mut self.runs,
            );
            self.trail_runs.push(runs_start..self.runs.len());
        }
        self.key = Some(key);
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
    }

    fn runs_for(&self, trail_index: usize) -> impl Iterator<Item = &[UnitDiscVertex]> {
        self.trail_runs
            .get(trail_index)
            .and_then(|run_range| self.runs.get(run_range.clone()))
            .into_iter()
            .flatten()
            .filter_map(|vertex_range| self.vertices.get(vertex_range.clone()))
    }
}

/// The whole-track trails plot. Reuses the point plot's grid and projection,
/// so a satellite lands in the same place here as on the per-report plot.
pub struct SkyTrailsPlot<'a> {
    trails: &'a SkyTrails,
    diameter: f32,
    /// Which constellations' trails to draw (the window's checkboxes).
    shown: ConstellationSet,
    /// The focused constellation, if any: its trails stay at full strength
    /// and the rest dim (the window's hover).
    focus: Option<Constellation>,
    /// The scrubbed time: a marker is dropped on each shown trail at this
    /// instant. `None` draws the trails without markers.
    scrub: Option<GpsTime>,
    /// Disabling this option excludes only trails with known-unused membership.
    show_not_in_fix: bool,
    /// When false, the whole-track trail polylines (and slip marks) are hidden,
    /// leaving just the current-instant markers - the immediate snapshot.
    show_trails: bool,
    /// When true, each trail is trimmed to the stretches where the satellite was
    /// in the fix, so a rarely-used satellite shows only the short arcs it
    /// contributed. A slip on a satellite never in the fix goes with it. The
    /// trimming reads whole-track fix state, so it applies with or without a
    /// [`Self::scrub`]. The scrub only determines the marker, which is hidden
    /// for a satellite merely tracked at that instant.
    in_fix_now: bool,
    /// When true, a smooth signal-strength heat field is drawn beneath the
    /// trails from the current-instant in-fix satellites. Inert without a
    /// [`Self::scrub`].
    show_heatmap: bool,
    /// Multiplier on every trail's alpha, tail and ghost alike, so a busy sky
    /// can be quietened or turned up without changing what is drawn. `1.0` is
    /// the tuned look. Markers and slip marks keep their own strength - the
    /// control is about the paths, not the satellites. See
    /// [`style::trail_opacity_multiplier`] for the mapping from the window's
    /// percentage.
    trail_opacity: f32,
    elevation_mask_deg: Option<f32>,
}

impl<'a> SkyTrailsPlot<'a> {
    pub fn new(trails: &'a SkyTrails, diameter: f32) -> Self {
        Self {
            trails,
            diameter,
            shown: ConstellationSet::all(),
            focus: None,
            scrub: None,
            show_not_in_fix: true,
            show_trails: true,
            in_fix_now: false,
            show_heatmap: false,
            trail_opacity: 1.0,
            elevation_mask_deg: None,
        }
    }

    /// Scale the trails' alpha, `1.0` being the tuned look. Defaults to `1.0`.
    /// The window derives this from its opacity percentage with
    /// [`style::trail_opacity_multiplier`], which clamps the percentage, so a
    /// stray value can never blank the trails or overdrive them.
    pub fn trail_opacity(self, trail_opacity: f32) -> Self {
        Self {
            trail_opacity,
            ..self
        }
    }

    /// Draw only the constellations in `shown`. Defaults to all.
    pub fn shown(self, shown: ConstellationSet) -> Self {
        Self { shown, ..self }
    }

    /// Focus one constellation, dimming the rest.
    pub fn focus(self, focus: Option<Constellation>) -> Self {
        Self { focus, ..self }
    }

    /// Drop a marker on each trail at time `scrub`.
    pub fn scrub(self, scrub: Option<GpsTime>) -> Self {
        Self { scrub, ..self }
    }

    /// Unknown membership remains visible when known-unused trails are excluded.
    pub fn show_not_in_fix(self, show_not_in_fix: bool) -> Self {
        Self {
            show_not_in_fix,
            ..self
        }
    }

    /// Whether to draw the whole-track trail polylines and slip marks. Defaults
    /// to true. Passing false leaves only the current-instant markers - the
    /// immediate snapshot of where the satellites are now.
    pub fn show_trails(self, show_trails: bool) -> Self {
        Self {
            show_trails,
            ..self
        }
    }

    /// Whether to trim each trail to the stretches where the satellite was in
    /// the fix, and hide the current-instant marker of one merely tracked right
    /// now. Defaults to false. The trimming applies with or without a
    /// [`Self::scrub`]. Only the marker needs one.
    pub fn in_fix_now(self, in_fix_now: bool) -> Self {
        Self { in_fix_now, ..self }
    }

    /// Whether to draw a signal-strength heat field beneath the trails from the
    /// current-instant in-fix satellites. Defaults to false. Inert without a
    /// [`Self::scrub`] to place the satellites at.
    pub fn show_heatmap(self, show_heatmap: bool) -> Self {
        Self {
            show_heatmap,
            ..self
        }
    }

    /// Draw the elevation mask as a dashed ring.
    pub fn with_elevation_mask_deg(self, mask_deg: f32) -> Self {
        Self {
            elevation_mask_deg: Some(mask_deg),
            ..self
        }
    }

    pub fn ui(&self, ui: &mut egui::Ui) -> egui::Response {
        let mut cache = TrailRunCache::new();
        self.cached_ui(ui, &mut cache)
    }

    pub fn cached_ui(&self, ui: &mut egui::Ui, cache: &mut TrailRunCache) -> egui::Response {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(self.diameter), Sense::hover());
        if !ui.is_rect_visible(rect) {
            return response;
        }
        let center = rect.center();
        let radius = self.diameter / 2.0 - style::FULL_RIM_MARGIN_PX;
        // The trails plot is always full size, so the grid is fully labelled.
        grid::draw_grid(ui, center, radius, true);
        // The mask angle when the pointer is on its ring, else `None` - one
        // value covering both whether it is hovered and which angle to label.
        let hovered_mask_deg = self
            .elevation_mask_deg
            .zip(response.hover_pos())
            .filter(|&(mask_deg, pointer)| grid::mask_ring_hit(center, radius, mask_deg, pointer))
            .map(|(mask_deg, _)| mask_deg);
        if let Some(mask_deg) = self.elevation_mask_deg {
            grid::draw_mask_ring(ui, center, radius, mask_deg, hovered_mask_deg.is_some());
        }

        // No reports means no trails to draw. The mask ring is still drawn
        // above (context), so honor its hover even with nothing else.
        if self.trails.time_range().is_none() {
            if let Some(mask_deg) = hovered_mask_deg {
                mask_tooltip(ui, &response, mask_deg);
            }
            return response;
        }
        let frame = Frame { center, radius };
        let dark_mode = ui.visuals().dark_mode;

        // The signal-strength field, beneath the trails and markers so they
        // read over it. From the current-instant in-fix satellites, so it moves
        // as the scrubber does.
        if self.show_heatmap {
            let sources = self.heat_sources(frame);
            heatmap::paint_signal_field(ui.painter(), center, radius, &sources);
        }

        if self.show_trails {
            cache.ensure_populated(self.trails, radius, self.in_fix_now);
        }

        let markers = self.paint_trails_and_markers(ui, frame, cache);
        self.paint_slips(ui, frame, dark_mode);
        self.show_hover_tooltip(ui, &response, frame, &markers, hovered_mask_deg);

        response
    }

    fn paint_trails_and_markers(
        &self,
        ui: &egui::Ui,
        frame: Frame,
        cache: &TrailRunCache,
    ) -> Vec<(MarkerHover, Pos2)> {
        let dark_mode = ui.visuals().dark_mode;
        let panel = ui.visuals().panel_fill;
        let painter = ui.painter();
        let mut markers = Vec::new();
        for (trail_index, trail) in self.trails.trails().iter().enumerate() {
            if !self.shown.contains(trail.constellation) {
                continue;
            }
            // Hide satellites that were never in the fix over the track, when
            // enabled. This is a whole-track judgement, so it hides the trail.
            // The current-instant "in fix only" filter below hides only the
            // marker, leaving the path in place.
            if !self.show_not_in_fix && !trail.has_used_or_unknown_membership() {
                continue;
            }
            let base = gt_ui_theme::constellation_color(trail.constellation, dark_mode);
            let focus_factor = self.focus_factor(trail.constellation);
            // The trail is drawn independently of the satellite's fix state at
            // the current instant: `in_fix_now` trims the polyline instead.
            if self.show_trails {
                let paint = TrailPaint {
                    color: base,
                    focus_factor,
                    opacity: self.trail_opacity,
                    scrub: self.scrub,
                };
                for run in cache.runs_for(trail_index) {
                    paint_run(painter, run, frame, paint);
                }
            }

            let Some(marker) = self
                .scrub
                .and_then(|scrub| trail.marker_at(scrub))
                .filter(|marker| self.membership_filter().allows(trail, *marker))
            else {
                continue;
            };
            let report = marker.sample;
            let pos = frame.project_unit_disc(marker.unit_disc());
            paint_marker(ui, pos, base.gamma_multiply(focus_factor), panel, report);
            markers.push((
                MarkerHover {
                    satellite: trail.satellite_from_sample(report),
                    at: report.time,
                },
                pos,
            ));
        }
        markers
    }

    fn paint_slips(&self, ui: &egui::Ui, frame: Frame, dark_mode: bool) {
        // Slip marks on top of the trails they annotate. A slip on a hidden
        // (never-in-fix) satellite is hidden too, so the toggle never leaves an
        // orphan mark with no trail behind it.
        for slip in self.trails.slips() {
            if !self.slip_visible(slip) {
                continue;
            }
            let color = gt_ui_theme::constellation_color(slip.constellation, dark_mode)
                .gamma_multiply(self.focus_factor(slip.constellation));
            paint_slip_mark(ui, frame.project_unit_disc(slip.unit_disc()), color);
        }
    }

    fn show_hover_tooltip(
        &self,
        ui: &egui::Ui,
        response: &egui::Response,
        frame: Frame,
        markers: &[(MarkerHover, Pos2)],
        hovered_mask_deg: Option<f32>,
    ) {
        // Hover precedence, most to least specific: a satellite's scrub marker
        // (the moving current-instant dot, the window's primary target), then a
        // slip mark, then the mask ring. At most one tooltip shows, so they
        // never collide.
        let pointer = response.hover_pos();
        let hovered_marker = pointer.and_then(|pointer| {
            let candidates = markers.iter().map(|(hover, pos)| (hover, *pos));
            plot_common::nearest_within(candidates, pointer, style::MARK_HOVER_RADIUS_PX)
        });
        let hovered_slip = pointer.and_then(|pointer| {
            nearest_slip(self.trails.slips(), frame, pointer, |slip| {
                self.slip_visible(slip)
            })
        });
        if let Some(satellite) = hovered_marker {
            show_marker_tooltip(ui, response, satellite);
        } else if let Some(slip) = hovered_slip {
            show_slip_tooltip(ui, response, slip);
        } else if let Some(mask_deg) = hovered_mask_deg {
            mask_tooltip(ui, response, mask_deg);
        }
    }

    /// The heat sources for the signal field: each shown satellite in the fix
    /// at the scrubbed instant, at its projected position, weighted by SNR.
    /// Empty without a scrub, or when nothing is in the fix right now.
    fn heat_sources(&self, frame: Frame) -> Vec<(Pos2, f32)> {
        let Some(scrub) = self.scrub else {
            return Vec::new();
        };
        self.trails
            .trails()
            .iter()
            .filter(|trail| self.shown.contains(trail.constellation))
            .filter_map(|trail| {
                let marker = trail.marker_at(scrub)?;
                let report = marker.sample;
                report.in_fix().then(|| {
                    (
                        frame.project_unit_disc(marker.unit_disc()),
                        heatmap::snr_weight(report.snr),
                    )
                })
            })
            .collect()
    }

    fn membership_filter(&self) -> TrailMembershipFilter {
        TrailMembershipFilter {
            show_not_in_fix: self.show_not_in_fix,
            in_fix_only: self.in_fix_now,
        }
    }

    /// The alpha for a constellation given the current focus: full when it is
    /// focused or nothing is, dimmed otherwise.
    fn focus_factor(&self, constellation: Constellation) -> f32 {
        match self.focus {
            Some(focused) if focused != constellation => style::TRAIL_DIMMED_ALPHA,
            _ => 1.0,
        }
    }

    fn slip_visible(&self, slip: &SlipMark) -> bool {
        let filtered = !self.show_not_in_fix || self.in_fix_now;
        self.show_trails
            && self.shown.contains(slip.constellation)
            && (!filtered
                || if self.in_fix_now {
                    slip.trail_ever_in_fix()
                } else {
                    slip.trail_has_used_or_unknown_membership()
                })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TrailRunCacheKey {
    trails_id: SkyTrailsId,
    radius_bits: u32,
    in_fix_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct UnitDiscVertex {
    unit_disc: Vec2,
    time: GpsTime,
}

impl UnitDiscVertex {
    fn from_sample(sample: &TrailSample) -> Self {
        Self {
            unit_disc: sample.unit_disc(),
            time: sample.time,
        }
    }
}

/// The per-frame plot geometry shared by the trail and marker painting.
#[derive(Clone, Copy)]
struct Frame {
    center: Pos2,
    radius: f32,
}

impl Frame {
    fn project_unit_disc(self, unit_disc: Vec2) -> Pos2 {
        self.center + unit_disc * self.radius
    }
}

/// How one trail is painted: its colour and the three factors that scale it (the
/// constellation focus, the user's opacity setting, and the tail fade from the
/// scrubbed instant).
#[derive(Clone, Copy)]
struct TrailPaint {
    color: Color32,
    focus_factor: f32,
    opacity: f32,
    scrub: Option<GpsTime>,
}

/// Paint one gap-free run of a trail. The run is split into maximal stretches
/// of one quantized fade step, each drawn as a single connected polyline: a
/// polyline tessellates as one stroke with proper joins, so overlapping parts
/// never stack opacity where the path is dense or doubles back. Adjacent steps
/// share their boundary vertex so the line is unbroken.
fn paint_run(painter: &egui::Painter, run: &[UnitDiscVertex], frame: Frame, paint: TrailPaint) {
    for_each_fade_stretch(run, frame, paint.scrub, |points, step| {
        let alpha = trail_stroke_alpha(step, paint.focus_factor, paint.opacity);
        painter.add(egui::Shape::line(
            points,
            Stroke::new(style::TRAIL_WIDTH_PX, paint.color.gamma_multiply(alpha)),
        ));
    });
}

/// The alpha a trail stretch draws at: its quantized fade step's alpha, scaled
/// by the constellation focus factor and the user's opacity multiplier.
///
/// Saturated at fully opaque: an opacity above the default lifts the faint parts
/// of the tail (which stay below 1 even so) while the head, already near opaque,
/// simply tops out. Letting the factor exceed 1 would instead scale the colour's
/// premultiplied channels past saturation in [`egui::Color32::gamma_multiply`]
/// and shift its hue toward white.
fn trail_stroke_alpha(step: i32, focus_factor: f32, opacity: f32) -> f32 {
    (fade_step_alpha(step) * focus_factor * opacity).min(1.0)
}

/// Split a run into maximal stretches of one quantized fade step, projecting
/// each kept unit-disc vertex into `frame`.
///
/// A segment spans two vertices that may fall on different steps, and a polyline
/// takes one stroke, so a segment is shaded by its *later* end, the one nearer
/// the head as the tail is walked forwards. That leaves the segment straddling
/// the head at the floor, a gap of about [`MIN_SEGMENT_PX`] that the marker dot
/// covers.
///
/// Adjacent stretches share their boundary vertex, so the drawn line is unbroken
/// across a step change. A stretch left with a single vertex has no line to
/// draw and is dropped.
fn for_each_fade_stretch(
    run: &[UnitDiscVertex],
    frame: Frame,
    scrub: Option<GpsTime>,
    mut emit: impl FnMut(Vec<Pos2>, i32),
) {
    let mut points: Vec<Pos2> = Vec::new();
    let mut step = 0i32;
    for pair in run.windows(2) {
        let [a, b] = pair else {
            continue;
        };
        let segment_step = fade_step(b.time, scrub);
        if points.is_empty() {
            points.push(frame.project_unit_disc(a.unit_disc));
        } else if segment_step != step {
            // Close the current stretch at the shared boundary vertex, then
            // start the next one from it so the line stays continuous.
            emit(mem::take(&mut points), step);
            points.push(frame.project_unit_disc(a.unit_disc));
        }
        points.push(frame.project_unit_disc(b.unit_disc));
        step = segment_step;
    }
    if points.len() >= 2 {
        emit(points, step);
    }
}

/// The quantized fade step for a point in time, `0` at the faint floor up to
/// [`style::TRAIL_FADE_STEPS`] at the scrubber. The value is always in
/// `0..=STEPS`.
fn fade_step(time: GpsTime, scrub: Option<GpsTime>) -> i32 {
    (trail_fade(time, scrub) * style::TRAIL_FADE_STEPS as f32).round() as i32
}

/// The alpha for a fade step, the inverse of the quantization in [`fade_step`]:
/// [`style::TRAIL_MIN_ALPHA`] at step `0`, [`style::TRAIL_MAX_ALPHA`] at the
/// top step.
fn fade_step_alpha(step: i32) -> f32 {
    let fraction = step as f32 / style::TRAIL_FADE_STEPS as f32;
    style::TRAIL_MIN_ALPHA + (style::TRAIL_MAX_ALPHA - style::TRAIL_MIN_ALPHA) * fraction
}

/// How brightly a point in time draws, in `0..=1`: `1` at the scrubbed instant,
/// easing back to `0` over [`style::TRAIL_TAIL_SECS`] of past travel, and flat
/// `0` anywhere ahead of the scrubber.
///
/// The ease is quadratic, so the fade is gentle just behind the head and
/// steepens toward the end of the tail. Without a scrub the whole trail draws at
/// full strength.
///
/// Both divisions are algebraic: [`fade_step`] rounds the result to one of
/// [`style::TRAIL_FADE_STEPS`] levels, and the value is never compared with
/// `==` across call sites, hashed, or stored.
fn trail_fade(time: GpsTime, scrub: Option<GpsTime>) -> f32 {
    let Some(scrub) = scrub else {
        return 1.0;
    };
    let secs_behind = (scrub.signed_duration_since(time).as_millis() as f32).algebraic_div(1000.0);
    if secs_behind < 0.0 {
        // Ahead of the satellite: not travelled yet, so it stays a ghost.
        return 0.0;
    }
    let tail_share = secs_behind.algebraic_div(style::TRAIL_TAIL_SECS).min(1.0);
    1.0 - tail_share * tail_share
}

/// Append the gap-free runs of `trail` in unit-disc coordinates into `vertices`
/// and `runs`, collapsing samples closer than [`MIN_SEGMENT_PX`] at `radius`.
/// When `in_fix_only` is set, only samples in the fix are kept. Runs of a
/// single vertex are dropped.
fn collect_trail_runs_into(
    trail: &SkyTrail,
    radius: f32,
    in_fix_only: bool,
    vertices: &mut Vec<UnitDiscVertex>,
    runs: &mut Vec<Range<usize>>,
) {
    let min_unit_dist_sq = if radius != 0.0 && radius.is_finite() {
        let min_unit_dist = MIN_SEGMENT_PX / radius.abs();
        min_unit_dist * min_unit_dist
    } else {
        f32::INFINITY
    };
    let mut samples = trail
        .samples()
        .iter()
        .filter(|sample| !in_fix_only || sample.in_fix());
    let Some(first) = samples.next() else {
        return;
    };
    let mut run_start = vertices.len();
    let first_vertex = UnitDiscVertex::from_sample(first);
    vertices.push(first_vertex);
    let mut anchor = first_vertex;
    let mut prev = first;
    let mut pending = false;
    for sample in samples {
        let sample_vertex = UnitDiscVertex::from_sample(sample);
        if !sample.epoch.follows(prev.epoch) || sample.time < prev.time {
            if pending {
                vertices.push(UnitDiscVertex::from_sample(prev));
            }
            finish_run(run_start, vertices, runs);
            run_start = vertices.len();
            vertices.push(sample_vertex);
            anchor = sample_vertex;
            pending = false;
        } else if (anchor.unit_disc - sample_vertex.unit_disc).length_sq() >= min_unit_dist_sq {
            vertices.push(sample_vertex);
            anchor = sample_vertex;
            pending = false;
        } else {
            pending = true;
        }
        prev = sample;
    }
    if pending {
        vertices.push(UnitDiscVertex::from_sample(prev));
    }
    finish_run(run_start, vertices, runs);
}

fn finish_run(run_start: usize, vertices: &mut Vec<UnitDiscVertex>, runs: &mut Vec<Range<usize>>) {
    if vertices.len() - run_start >= 2 {
        runs.push(run_start..vertices.len());
    } else {
        vertices.truncate(run_start);
    }
}

fn paint_marker(ui: &egui::Ui, pos: Pos2, color: Color32, panel: Color32, report: &TrailSample) {
    SatelliteMembershipMark {
        membership: report.membership,
        radius: style::TRAIL_MARKER_RADIUS_PX,
        minimum_unknown_radius: gt_ui_theme::SKY_UNKNOWN_MEMBERSHIP_MIN_RADIUS_PX,
        color,
        edge: if report.in_fix() {
            Stroke::new(style::TRAIL_MARKER_EDGE_PX, panel)
        } else {
            Stroke::new(style::TRAIL_MARKER_HOLLOW_EDGE_PX, color)
        },
        hollow_fill: panel,
    }
    .paint(ui.painter(), pos);
}

/// Paint a slip mark as an "×" centered on `pos`, distinct from the round
/// scrub markers and the trail lines.
fn paint_slip_mark(ui: &egui::Ui, pos: Pos2, color: Color32) {
    let r = style::SLIP_MARK_RADIUS_PX;
    let stroke = Stroke::new(style::SLIP_MARK_WIDTH_PX, color);
    let painter = ui.painter();
    painter.line_segment([pos + Vec2::new(-r, -r), pos + Vec2::new(r, r)], stroke);
    painter.line_segment([pos + Vec2::new(-r, r), pos + Vec2::new(r, -r)], stroke);
}

impl SkyTrail {
    fn satellite_from_sample(&self, sample: &TrailSample) -> SkySatellite {
        SkySatellite {
            identity: SatelliteIdentity {
                constellation: self.constellation,
                prn: self.prn,
            },
            measurements: SatSample {
                elevation: Some(sample.elevation()),
                azimuth: Some(sample.azimuth()),
                snr: sample.snr,
            },
            membership: sample.membership,
            usage_report_index: sample.usage_report_index,
        }
    }
}

/// A scrub marker's hover payload: the satellite as of the report in effect,
/// and when that report was. The time is carried because the scrubber sits
/// between reports for most of its travel, so the tooltip states the report the
/// values actually came from.
struct MarkerHover {
    satellite: SkySatellite,
    at: GpsTime,
}

/// Show the hover tooltip for a satellite's scrub marker: the per-report
/// plot's tooltip, plus the report the values were read from.
fn show_marker_tooltip(ui: &egui::Ui, response: &egui::Response, hover: &MarkerHover) {
    let satellite = &hover.satellite;
    egui::Tooltip::always_open(
        ui.ctx().clone(),
        ui.layer_id(),
        response
            .id
            .with(("marker", satellite.constellation(), satellite.prn())),
        egui::PopupAnchor::Pointer,
    )
    .show(|ui| plot_common::satellite_tooltip(ui, satellite, Some(hover.at)));
}

/// Show the hover tooltip for a slip mark.
fn show_slip_tooltip(ui: &egui::Ui, response: &egui::Response, slip: &SlipMark) {
    egui::Tooltip::always_open(
        ui.ctx().clone(),
        ui.layer_id(),
        response.id.with(("slip", slip.constellation, slip.prn)),
        egui::PopupAnchor::Pointer,
    )
    .show(|ui| {
        ui.label(egui::RichText::new(slip_label(slip)).strong());
        let degree = gt_ui_theme::DEGREE_SIGN;
        ui.label(format!("Elevation {:.0}{degree}", slip.elevation()));
        ui.label(format!("Azimuth {:.0}{degree}", slip.azimuth()));
    });
}

/// Show the elevation-mask ring's hover tooltip, naming it and its angle.
fn mask_tooltip(ui: &egui::Ui, response: &egui::Response, mask_deg: f32) {
    egui::Tooltip::always_open(
        ui.ctx().clone(),
        ui.layer_id(),
        response.id.with("mask_ring"),
        egui::PopupAnchor::Pointer,
    )
    .show(|ui| {
        ui.label(egui::RichText::new("Elevation mask").strong());
        ui.label(format!("{mask_deg:.0}{}", gt_ui_theme::DEGREE_SIGN));
    });
}

/// The visible slip mark nearest to `pointer`, within
/// [`style::SLIP_MARK_HOVER_RADIUS_PX`]. `visible` is the same predicate the
/// draw loop uses, so a hidden slip is never a hover target.
fn nearest_slip(
    slips: &[SlipMark],
    frame: Frame,
    pointer: Pos2,
    visible: impl Fn(&SlipMark) -> bool,
) -> Option<&SlipMark> {
    let candidates = slips
        .iter()
        .filter(|slip| visible(slip))
        .map(|slip| (slip, frame.project_unit_disc(slip.unit_disc())));
    plot_common::nearest_within(candidates, pointer, style::SLIP_MARK_HOVER_RADIUS_PX)
}

/// "G05 GPS - lost lock" for a slip mark's tooltip header.
fn slip_label(slip: &SlipMark) -> String {
    format!(
        "{} - {}",
        plot_common::satellite_designator(slip.constellation, slip.prn),
        slip.cause.label(),
    )
}

/// Minimum distance a sample must project from the last kept one to become its
/// own vertex. Closer samples are collapsed into the run.
const MIN_SEGMENT_PX: f32 = 1.0;

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use egui::epaint::ClippedShape;
    use egui::{Pos2, RawInput};
    use gt_test_utils::{HarnessInteraction as _, Queryable as _, TestHarness};
    use gt_types::fixtures::SatelliteDrift;
    use gt_types::satellites::{Constellation, ConstellationSet, Prn, SlipCause, Snr};
    use gt_types::{
        GpsTime, GpsTimeRange, PointIdx, SatelliteCoverage, SatelliteMembership,
        SatelliteReportMetadata, SatelliteScope,
    };
    use jiff::SignedDuration;
    use rstest::rstest;

    use super::{SkyTrail, SkyTrailsPlot, SlipMark, TrailRunCache};
    use crate::projection;
    use crate::test_util::{self, Azimuth, Elevation};
    use crate::trails::{
        EpochIdx, SkyTrails, SlipMarkInit, TrailEpoch, TrailMembershipFilter, TrailSample,
        TrailSampleInit,
    };

    fn collected_runs(trail: &SkyTrail, frame: super::Frame, in_fix_only: bool) -> Vec<Vec<Pos2>> {
        let mut vertices = Vec::new();
        let mut ranges = Vec::new();
        super::collect_trail_runs_into(
            trail,
            frame.radius,
            in_fix_only,
            &mut vertices,
            &mut ranges,
        );
        ranges
            .into_iter()
            .map(|range| {
                vertices[range]
                    .iter()
                    .map(|vertex| frame.project_unit_disc(vertex.unit_disc))
                    .collect()
            })
            .collect()
    }

    fn collected_fade_stretches(
        run: &[super::UnitDiscVertex],
        frame: super::Frame,
        scrub: Option<GpsTime>,
    ) -> Vec<(Vec<Pos2>, i32)> {
        let mut stretches = Vec::new();
        super::for_each_fade_stretch(run, frame, scrub, |points, step| {
            stretches.push((points, step));
        });
        stretches
    }

    /// A frame big enough that the test's coordinates are unambiguous.
    fn frame_of_180_px() -> super::Frame {
        super::Frame {
            center: egui::pos2(200.0, 200.0),
            radius: 180.0,
        }
    }

    /// What one frame of the trails plot is drawn with. The defaults are the
    /// ones [`SkyTrailsPlot::new`] declares, over [`demo_trails`] on a dark
    /// theme, in a harness with 20 points of margin around the plot.
    struct TrailsPlotScene {
        trails: SkyTrails,
        diameter_px: f32,
        harness_size: egui::Vec2,
        /// The theme the harness is built with, `None` for its own default.
        dark_mode: Option<bool>,
        shown: ConstellationSet,
        focus: Option<Constellation>,
        scrub: Option<GpsTime>,
        show_not_in_fix: bool,
        in_fix_now: bool,
        show_trails: bool,
        show_heatmap: bool,
        elevation_mask_deg: Option<f32>,
    }

    impl Default for TrailsPlotScene {
        fn default() -> Self {
            Self {
                trails: demo_trails(),
                diameter_px: 300.0,
                harness_size: egui::vec2(320.0, 320.0),
                dark_mode: Some(true),
                shown: ConstellationSet::all(),
                focus: None,
                scrub: None,
                show_not_in_fix: true,
                in_fix_now: false,
                show_trails: true,
                show_heatmap: false,
                elevation_mask_deg: None,
            }
        }
    }

    impl TrailsPlotScene {
        /// Draw one frame of the plot in this scene.
        fn render(self) -> RenderedTrailsPlot {
            let Self {
                trails,
                diameter_px,
                harness_size,
                dark_mode,
                shown,
                focus,
                scrub,
                show_not_in_fix,
                in_fix_now,
                show_trails,
                show_heatmap,
                elevation_mask_deg,
            } = self;
            let drawn_rect = Rc::new(Cell::new(egui::Rect::ZERO));
            let written_rect = Rc::clone(&drawn_rect);
            let mut builder = TestHarness::builder().size(harness_size);
            if let Some(dark_mode) = dark_mode {
                builder = builder.theme(dark_mode);
            }
            let mut harness = builder.ui(move |ui| {
                let mut plot = SkyTrailsPlot::new(&trails, diameter_px)
                    .shown(shown)
                    .focus(focus)
                    .scrub(scrub)
                    .show_not_in_fix(show_not_in_fix)
                    .in_fix_now(in_fix_now)
                    .show_trails(show_trails)
                    .show_heatmap(show_heatmap);
                if let Some(mask_deg) = elevation_mask_deg {
                    plot = plot.with_elevation_mask_deg(mask_deg);
                }
                written_rect.set(plot.ui(ui).rect);
            });
            harness.run();
            RenderedTrailsPlot {
                harness,
                rect: drawn_rect.get(),
            }
        }
    }

    /// One drawn frame of the trails plot and the rectangle it took.
    struct RenderedTrailsPlot {
        harness: TestHarness<'static>,
        rect: egui::Rect,
    }

    impl RenderedTrailsPlot {
        fn center(&self) -> egui::Pos2 {
            self.rect.center()
        }

        /// The radius the plot projects the rim to, which is the drawn width
        /// less the margin the grid labels take.
        fn radius(&self) -> f32 {
            self.rect.width() / 2.0 - crate::style::FULL_RIM_MARGIN_PX
        }

        /// Where the plot draws a satellite at `azimuth` and `elevation`.
        fn position_of(
            &self,
            Azimuth(azimuth): Azimuth,
            Elevation(elevation): Elevation,
        ) -> egui::Pos2 {
            self.center() + crate::unit_disc_position(azimuth, elevation) * self.radius()
        }

        fn shapes(&self) -> Vec<egui::epaint::ClippedShape> {
            self.harness.inner.output().shapes.clone()
        }

        fn snapshot(&mut self, name: &str) {
            self.harness.snapshot(name);
        }

        fn snapshot_with_color_tolerance(&mut self, name: &str) {
            self.harness.snapshot_with_color_tolerance(name);
        }
    }

    /// Samples that project less than a pixel apart collapse into one run, and
    /// the run still reaches the last sample.
    #[test]
    fn collapsed_samples_still_reach_the_end_of_the_trail() {
        let frame = frame_of_180_px();
        // Four samples a hair apart in elevation: sub-pixel on a 180px radius.
        let trail = trail_of(&[
            trail_sample(0, Azimuth(90.0), Elevation(45.0)),
            trail_sample(1, Azimuth(90.0), Elevation(45.01)),
            trail_sample(2, Azimuth(90.0), Elevation(45.02)),
            trail_sample(3, Azimuth(90.0), Elevation(45.03)),
        ]);

        let runs = collected_runs(&trail, frame, false);
        assert_eq!(runs.len(), 1, "sub-pixel samples collapse into one run");
        let last = trail.samples().last().expect("has samples");
        assert_eq!(
            *runs[0].last().expect("run has vertices"),
            frame.project_unit_disc(last.unit_disc()),
            "the run must reach the trail's final sample"
        );
    }

    /// The collapse must never span an absence: a satellite that dropped out
    /// still shows a break.
    #[test]
    fn a_gap_ends_the_run_even_when_the_samples_are_sub_pixel_apart() {
        let frame = frame_of_180_px();
        let trail = trail_of(&[
            trail_sample(0, Azimuth(90.0), Elevation(45.0)),
            trail_sample(1, Azimuth(90.0), Elevation(45.01)),
            // Epoch 2 has no sample for this satellite: it was absent.
            trail_sample(3, Azimuth(90.0), Elevation(45.02)),
            trail_sample(4, Azimuth(90.0), Elevation(45.03)),
        ]);

        let runs = collected_runs(&trail, frame, false);
        // One run each side of the gap, and nothing bridging it.
        assert_eq!(runs.len(), 2, "the gap splits the trail in two");
        let before_gap = frame.project_unit_disc(projection::unit_disc_position(90.0, 45.01));
        let after_gap = frame.project_unit_disc(projection::unit_disc_position(90.0, 45.02));
        assert_eq!(*runs[0].last().expect("run has vertices"), before_gap);
        assert_eq!(*runs[1].first().expect("run has vertices"), after_gap);
    }

    /// Hovering a scrub marker must work wherever the scrubber is parked, not
    /// only when it sits exactly on a report.
    #[test]
    fn a_marker_is_hoverable_between_reports() {
        // One satellite parked at a fixed sky position, so its marker sits in
        // the same place whether or not the instant is interpolated.
        let trail = trail_of(&[
            trail_sample_at(0, EpochIdx::new(0), Azimuth(90.0), Elevation(45.0), true),
            trail_sample_at(2, EpochIdx::new(1), Azimuth(90.0), Elevation(45.0), true),
        ]);
        let trails = SkyTrails::new(
            vec![trail],
            vec![epoch(0), epoch(2)],
            Some(GpsTimeRange::new(test_util::at(0), test_util::at(2))),
            Vec::new(),
        );

        // Half a second past the first report: mid-interpolation, exactly
        // where playback leaves the scrubber.
        let between = GpsTime::from_utc(test_util::start() + SignedDuration::from_millis(500));
        let mut plot = TrailsPlotScene {
            trails,
            diameter_px: PLOT_DIAMETER_PX,
            harness_size: egui::Vec2::splat(PLOT_DIAMETER_PX + 40.0),
            dark_mode: None,
            scrub: Some(between),
            ..TrailsPlotScene::default()
        }
        .render();
        let marker = plot.position_of(Azimuth(90.0), Elevation(45.0));

        assert!(
            plot.harness.inner.query_by_label("Used").is_none(),
            "the tooltip must not be showing before the marker is hovered"
        );
        plot.harness.inner.hover_at(marker);
        plot.harness.inner.run_steps(2);
        assert!(
            plot.harness.inner.query_by_label("Used").is_some(),
            "hovering the marker between reports must still show its tooltip"
        );
    }

    /// A synthetic track: `epochs` reports one second apart, each carrying
    /// `sats` satellites sweeping across the sky.
    fn long_trails(epochs: usize, sats: usize) -> SkyTrails {
        let points = (0..epochs)
            .map(|i| {
                let elapsed = i as f32 / (epochs - 1) as f32;
                let list = (0..sats)
                    .map(|s| {
                        let base = s as f32 * 11.0;
                        test_util::sat(
                            Constellation::Gps,
                            (s as u32 % 32) + 1,
                            Some(Azimuth((base + elapsed * 90.0) % 360.0)),
                            Some(Elevation(
                                15.0 + 60.0 * (base + elapsed * 180.0).to_radians().sin().abs(),
                            )),
                            true,
                        )
                    })
                    .collect();
                test_util::nav_point_reporting(i as i64, Some(list))
            })
            .collect();
        crate::extract_trails(&gt_test_utils::loaded_track_with_points(points))
    }

    /// Shapes emitted for one frame of the plot at [`PLOT_DIAMETER_PX`].
    fn painted_shapes(trails: SkyTrails) -> usize {
        TrailsPlotScene {
            trails,
            diameter_px: PLOT_DIAMETER_PX,
            harness_size: egui::Vec2::splat(PLOT_DIAMETER_PX + 40.0),
            dark_mode: None,
            ..TrailsPlotScene::default()
        }
        .render()
        .shapes()
        .len()
    }

    /// The drawn shape count must be bounded by what the plot can resolve, not
    /// by how long the recording ran. Adjacent samples on a long track project
    /// sub-pixel apart.
    #[test]
    fn the_trail_paint_cost_is_bounded_by_the_plot_not_the_track_length() {
        let short = painted_shapes(long_trails(600, 12));
        let long = painted_shapes(long_trails(4800, 12));

        // Eight times the epochs must not cost eight times the shapes: past the
        // point where samples land on the same pixel there is nothing more to
        // draw.
        assert!(
            long < short * 2,
            "8x the track length cost {long} shapes against {short} - \
             the paint cost is tracking the recording, not the plot"
        );
    }

    // The point index is irrelevant to the time-only helpers under test.
    fn epoch(secs: i64) -> TrailEpoch {
        TrailEpoch {
            observation_index: 0,
            metadata: SatelliteReportMetadata {
                gps_time: Some(test_util::at(secs)),
                sys_time: None,
                normalized_time: test_util::at(secs),
                input_order: 0,
                scope: SatelliteScope::Global,
                coverage: SatelliteCoverage::Complete,
                reported_count: None,
            },
            time: test_util::at(secs),
            point_index: PointIdx::new(0),
        }
    }

    /// A sample at second `secs`, taken from the epoch of the same number and
    /// in the fix. These fixtures report at 1 Hz, so a skipped second is a
    /// skipped epoch and produces a gap. Use [`trail_sample_at`] where the two
    /// must come apart.
    fn trail_sample(secs: i64, azimuth: Azimuth, elevation: Elevation) -> TrailSample {
        trail_sample_at(
            secs,
            EpochIdx::new(secs.unsigned_abs() as usize),
            azimuth,
            elevation,
            true,
        )
    }

    /// A sample at second `secs` taken from `epoch`, without an SNR.
    fn trail_sample_at(
        secs: i64,
        epoch: EpochIdx,
        Azimuth(azimuth): Azimuth,
        Elevation(elevation): Elevation,
        in_fix: bool,
    ) -> TrailSample {
        TrailSample::new(TrailSampleInit {
            time: test_util::at(secs),
            epoch,
            point_index: PointIdx::new(0),
            usage_report_index: None,
            azimuth,
            elevation,
            snr: None,
            membership: if in_fix {
                SatelliteMembership::Used
            } else {
                SatelliteMembership::Unused
            },
        })
    }

    /// A trail carrying exactly `samples`.
    fn trail_of(samples: &[TrailSample]) -> SkyTrail {
        SkyTrail::new(Constellation::Gps, Prn::new(5), samples.to_vec())
    }

    /// A slip of `cause` on `constellation` `prn`, at the sky position the
    /// mark is drawn at.
    fn slip_mark(
        constellation: Constellation,
        prn: u32,
        Azimuth(azimuth): Azimuth,
        Elevation(elevation): Elevation,
        cause: SlipCause,
        owner: Option<&SkyTrail>,
    ) -> SlipMark {
        SlipMark::new(
            SlipMarkInit {
                constellation,
                prn: Prn::new(prn),
                azimuth,
                elevation,
                cause,
            },
            owner,
        )
    }

    /// A trail with samples at t0 and t2 - the satellite is absent at the t1
    /// epoch, so its two samples come from epochs 0 and 2, not back-to-back
    /// reports, and the trail breaks between them.
    fn gapped_trail() -> SkyTrail {
        trail_of(&[
            trail_sample(0, Azimuth(40.0), Elevation(60.0)),
            trail_sample(2, Azimuth(60.0), Elevation(40.0)),
        ])
    }

    #[rstest]
    #[case::exact_hit(test_util::at(0), Some((40.0, 60.0)))]
    #[case::in_gap(test_util::at(1), None)]
    #[case::before_first_sample(test_util::at(-1), None)]
    #[case::after_last_sample(test_util::at(5), None)]
    fn marker_at_respects_trail_bounds_and_gaps(
        #[case] time: GpsTime,
        #[case] expected: Option<(f32, f32)>,
    ) {
        let position = gapped_trail()
            .marker_at(time)
            .map(|marker| (marker.azimuth(), marker.elevation()));
        assert_eq!(position, expected);
    }

    /// Two back-to-back reports two seconds apart - no skipped epoch between
    /// them, so the trail runs straight through and interpolates.
    fn unbroken_trail() -> SkyTrail {
        trail_of(&[
            trail_sample_at(0, EpochIdx::new(0), Azimuth(40.0), Elevation(60.0), true),
            trail_sample_at(2, EpochIdx::new(1), Azimuth(60.0), Elevation(40.0), true),
        ])
    }

    /// Between reports the marker interpolates its position but still reports
    /// the report in effect, the last one received.
    #[test]
    fn marker_at_selects_the_earlier_report_between_reports() {
        let trail = unbroken_trail();
        // Exactly on a report: that report.
        let report = trail.marker_at(test_util::at(0)).expect("hit").sample;
        assert_eq!(report.time, test_util::at(0));
        // Between reports: interpolated position, earlier report still in
        // effect.
        let marker = trail.marker_at(test_util::at(1)).expect("interpolated");
        let (az, el, report) = (marker.azimuth(), marker.elevation(), marker.sample);
        assert_eq!((az, el), (50.0, 50.0));
        assert_eq!(
            report.time,
            test_util::at(0),
            "the last report received still stands"
        );
    }

    /// A synthetic track: several satellites drifting across the sky over ten
    /// report epochs, one dropping out mid-track to leave a gap.
    fn demo_trails() -> SkyTrails {
        let points = gt_types::fixtures::nav_points_with_drifting_satellites(
            test_util::start(),
            10,
            DEMO_DRIFTS,
        );
        crate::extract_trails(&gt_test_utils::loaded_track_with_points(points))
    }

    /// Every trail time-ramped with the BeiDou gap, GPS focused so the rest
    /// dim, only two constellations shown, and a marker per trail at a
    /// mid-track instant.
    #[rstest]
    #[case::every_trail("sky_trails_full", ConstellationSet::all(), None, None)]
    #[case::focused(
        "sky_trails_focused",
        ConstellationSet::all(),
        Some(Constellation::Gps),
        None
    )]
    #[case::filtered(
        "sky_trails_filtered",
        ConstellationSet::single(Constellation::Gps).with(Constellation::Galileo),
        None,
        None
    )]
    #[case::scrubbed(
        "sky_trails_scrubbed",
        ConstellationSet::all(),
        None,
        Some(test_util::at(4))
    )]
    fn snapshot_sky_trails_under_each_view(
        #[case] name: &str,
        #[case] shown: ConstellationSet,
        #[case] focus: Option<Constellation>,
        #[case] scrub: Option<GpsTime>,
    ) {
        TrailsPlotScene {
            shown,
            focus,
            scrub,
            elevation_mask_deg: Some(10.0),
            ..TrailsPlotScene::default()
        }
        .render()
        .snapshot(name);
    }

    /// Snapshot: on a long track each trail draws as a comet's tail - brightest
    /// at the satellite's current position, fading back over the ten minutes it
    /// already travelled, with the rest of the path a faint ghost. Twenty
    /// minutes at 1 Hz scrubbed to fifteen minutes in, so the bounded bright
    /// tail sits between a ghost of the earlier path behind it and a ghost of
    /// the path still ahead - the direction of travel reads without any arrow.
    #[test]
    fn sky_trails_tail_points_the_way_the_satellite_is_moving() {
        TrailsPlotScene {
            trails: long_trails(1200, 3),
            scrub: Some(test_util::at(900)),
            ..TrailsPlotScene::default()
        }
        .render()
        .snapshot_with_color_tolerance("sky_trails_tail");
    }

    #[test]
    fn sky_trails_with_slips() {
        let base = demo_trails();
        let owner = |constellation, prn| {
            base.trails()
                .iter()
                .find(|trail| trail.constellation == constellation && trail.prn.value() == prn)
        };
        // Two slip marks (an "×" each), on distinct constellations.
        let slips = vec![
            slip_mark(
                Constellation::Gps,
                5,
                Azimuth(70.0),
                Elevation(64.0),
                SlipCause::LostLock,
                owner(Constellation::Gps, 5),
            ),
            slip_mark(
                Constellation::Galileo,
                3,
                Azimuth(45.0),
                Elevation(46.0),
                SlipCause::SnrDrop,
                owner(Constellation::Galileo, 3),
            ),
        ];
        let trails = SkyTrails::new(
            base.trails().to_vec(),
            base.epochs().to_vec(),
            base.time_range(),
            slips,
        );

        TrailsPlotScene {
            trails,
            elevation_mask_deg: Some(10.0),
            ..TrailsPlotScene::default()
        }
        .render()
        .snapshot("sky_trails_with_slips");
    }

    #[test]
    fn sky_trails_mask_ring_hover_lights_up_and_labels() {
        let mut plot = TrailsPlotScene {
            harness_size: egui::vec2(320.0, 360.0),
            elevation_mask_deg: Some(10.0),
            ..TrailsPlotScene::default()
        }
        .render();

        // Hover a point on the mask ring (its east side).
        let ring_radius = plot.radius() * crate::unit_disc_radius(10.0);
        let on_ring = plot.center() + egui::vec2(ring_radius, 0.0);
        plot.harness
            .inner
            .hover_at_and_settle(on_ring, TOOLTIP_SETTLE_FRAMES);

        plot.snapshot_with_color_tolerance("sky_trails_mask_ring_hover");
    }

    #[test]
    fn sky_trails_marker_hover_shows_the_satellite() {
        // The GPS-5 satellite's position at the scrubbed epoch, so the hover
        // point can land on its marker.
        let scrub = test_util::at(4);
        let trails = demo_trails();
        let gps5 = trails
            .trails()
            .iter()
            .find(|t| t.constellation == Constellation::Gps && t.prn.value() == 5)
            .expect("gps-5 trail");
        let sample = gps5.marker_at(scrub).expect("sample at the epoch").sample;
        let (azimuth, elevation) = (Azimuth(sample.azimuth()), Elevation(sample.elevation()));

        let mut plot = TrailsPlotScene {
            trails: trails.clone(),
            harness_size: egui::vec2(320.0, 360.0),
            scrub: Some(scrub),
            ..TrailsPlotScene::default()
        }
        .render();
        let marker = plot.position_of(azimuth, elevation);
        plot.harness
            .inner
            .hover_at_and_settle(marker, TOOLTIP_SETTLE_FRAMES);

        plot.snapshot_with_color_tolerance("sky_trails_marker_hover");
    }

    /// Trails exercising fix state: one always in fix, one tracked-but-not-in-
    /// fix at the scrubbed epoch (still shown, hollow marker), one never in fix
    /// over the track (hidden when not-in-fix is off).
    fn fix_state_trails() -> SkyTrails {
        let trail =
            |constellation, prn, fixes: [bool; 3], from: Azimuth, to: Azimuth, elevation| {
                let samples = fixes
                    .into_iter()
                    .enumerate()
                    .map(|(i, in_fix)| {
                        let Azimuth(from) = from;
                        let Azimuth(to) = to;
                        let mut sample = trail_sample_at(
                            i as i64,
                            EpochIdx::new(i),
                            Azimuth(from + (to - from) * i as f32 / 2.0),
                            elevation,
                            in_fix,
                        );
                        sample.point_index = PointIdx::new(i);
                        sample.snr = Some(Snr::new(40.0));
                        sample
                    })
                    .collect();
                SkyTrail::new(constellation, Prn::new(prn), samples)
            };
        let trails = vec![
            trail(
                Constellation::Gps,
                5,
                [true, true, true],
                Azimuth(40.0),
                Azimuth(70.0),
                Elevation(62.0),
            ),
            trail(
                Constellation::Gps,
                12,
                [true, false, true],
                Azimuth(120.0),
                Azimuth(150.0),
                Elevation(40.0),
            ),
            trail(
                Constellation::Galileo,
                3,
                [false, false, false],
                Azimuth(200.0),
                Azimuth(230.0),
                Elevation(30.0),
            ),
        ];
        // A slip on the never-in-fix Galileo-3: hidden along with its trail
        // when not-in-fix is off, so no orphan mark is left behind.
        let slip = slip_mark(
            Constellation::Galileo,
            3,
            Azimuth(215.0),
            Elevation(30.0),
            SlipCause::LostLock,
            trails.get(2),
        );
        SkyTrails::new(
            trails,
            vec![epoch(0), epoch(1), epoch(2)],
            Some(GpsTimeRange::new(test_util::at(0), test_util::at(2))),
            vec![slip],
        )
    }

    #[rstest]
    // Shown: all three trails, GPS-5 a filled marker, GPS-12 and the never-in-
    // fix Galileo-3 hollow (both tracked-only at this instant).
    #[case::shown("sky_trails_not_in_fix_shown", true)]
    // Hidden: the never-in-fix Galileo-3 trail is gone entirely.
    #[case::hidden("sky_trails_not_in_fix_hidden", false)]
    fn not_in_fix_toggle_hides_trails_and_hollows_markers(
        #[case] name: &str,
        #[case] show_not_in_fix: bool,
    ) {
        TrailsPlotScene {
            trails: fix_state_trails(),
            scrub: Some(test_util::at(1)),
            show_not_in_fix,
            ..TrailsPlotScene::default()
        }
        .render()
        .snapshot_with_color_tolerance(name);
    }

    /// Snapshot: with the trails hidden, only the current-instant markers
    /// remain - the immediate snapshot of where the satellites are now, with no
    /// whole-track polylines behind them.
    #[test]
    fn sky_trails_trails_hidden_leaves_only_markers() {
        TrailsPlotScene {
            scrub: Some(test_util::at(4)),
            show_trails: false,
            elevation_mask_deg: Some(10.0),
            ..TrailsPlotScene::default()
        }
        .render()
        .snapshot("sky_trails_trails_hidden");
    }

    /// Snapshot: "in fix only" trims each trail to its in-fix stretches and
    /// drops the markers of satellites not in the fix right now. At epoch 1 of
    /// `fix_state_trails` GPS-5 is in the fix throughout (full trail, filled
    /// marker), GPS-12 is tracked-only at this epoch (its trail breaks there, no
    /// marker), and Galileo-3 is never in the fix (no trail at all, and its slip
    /// mark goes with it). The trimming is by whole-track fix state, so it does
    /// not blink as playback crosses the epochs - only the marker follows the
    /// instant.
    #[test]
    fn sky_trails_in_fix_now_keeps_only_the_current_fix() {
        TrailsPlotScene {
            trails: fix_state_trails(),
            scrub: Some(test_util::at(1)),
            in_fix_now: true,
            ..TrailsPlotScene::default()
        }
        .render()
        .snapshot("sky_trails_in_fix_now");
    }

    /// The trail polylines and the round markers, counted for a single frame at
    /// `at(1)` of `fix_state_trails`, where GPS-12 is tracked-but-not-in-fix.
    /// Trails draw as connected polylines (`egui::Shape::Path`), markers as
    /// circles.
    fn trail_path_and_marker_shapes(in_fix_now: bool) -> (usize, usize) {
        let shapes = TrailsPlotScene {
            trails: fix_state_trails(),
            dark_mode: None,
            scrub: Some(test_util::at(1)),
            in_fix_now,
            ..TrailsPlotScene::default()
        }
        .render()
        .shapes();
        let paths = shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::Shape::Path(_)))
            .count();
        let circles = shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::Shape::Circle(_)))
            .count();
        (paths, circles)
    }

    /// "In fix only" trims each trail to its in-fix stretches and drops the
    /// markers of satellites not in the fix right now, so both the trail
    /// geometry and the marker count shrink when it is on. At at(1) of
    /// `fix_state_trails` GPS-12 is tracked-only (its trail breaks) and Galileo-3
    /// is never in the fix (its trail vanishes).
    #[test]
    fn in_fix_only_trims_trails_and_drops_markers() {
        let (paths_on, markers_on) = trail_path_and_marker_shapes(true);
        let (paths_off, markers_off) = trail_path_and_marker_shapes(false);

        assert!(
            paths_on < paths_off,
            "in fix only must trim the not-in-fix trail geometry \
             ({paths_on} with the filter vs {paths_off} without)"
        );
        assert!(
            markers_on < markers_off,
            "in fix only must drop the markers of not-in-fix satellites \
             ({markers_on} with the filter vs {markers_off} without)"
        );
    }

    #[rstest]
    #[case::dark(true, "trail_membership_marks_dark")]
    #[case::light(false, "trail_membership_marks_light")]
    fn trail_membership_marks_preserve_unknown_without_signal(
        #[case] dark_mode: bool,
        #[case] snapshot: &str,
    ) {
        let mut harness = TestHarness::builder()
            .theme(dark_mode)
            .size(egui::vec2(160.0, 70.0))
            .ui(move |ui| {
                let color = gt_ui_theme::constellation_color(Constellation::Gps, dark_mode);
                for (index, membership) in [
                    SatelliteMembership::Used,
                    SatelliteMembership::Unused,
                    SatelliteMembership::Unknown,
                ]
                .into_iter()
                .enumerate()
                {
                    let mut sample = trail_sample(0, Azimuth(45.0), Elevation(35.0));
                    sample.membership = membership;
                    super::paint_marker(
                        ui,
                        egui::pos2(30.0 + index as f32 * 50.0, 35.0),
                        color,
                        ui.visuals().panel_fill,
                        &sample,
                    );
                }
            });
        harness.run();
        let shapes = &harness.inner.output().shapes;
        assert_eq!(
            shapes
                .iter()
                .filter(|shape| matches!(shape.shape, egui::Shape::Circle(_)))
                .count(),
            2
        );
        let diamonds: Vec<_> = shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Path(path) if path.closed && path.points.len() == 4 => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(diamonds.len(), 1);
        assert!(diamonds[0].visual_bounding_rect().width() >= 4.0);
        harness.snapshot(snapshot);
    }

    #[test]
    fn unknown_membership_preserves_slips_when_unused_trails_are_hidden() {
        let base = demo_trails();
        let original = &base.trails()[0];
        let unknown_samples: Vec<TrailSample> = original
            .samples()
            .iter()
            .copied()
            .map(|mut sample| {
                sample.membership = SatelliteMembership::Unknown;
                sample
            })
            .collect();
        let unknown_trail = SkyTrail::new(original.constellation, original.prn, unknown_samples);
        let slip = slip_mark(
            unknown_trail.constellation,
            unknown_trail.prn.value(),
            Azimuth(45.0),
            Elevation(35.0),
            SlipCause::LostLock,
            Some(&unknown_trail),
        );
        let trails = SkyTrails::new(
            vec![unknown_trail],
            base.epochs().to_vec(),
            base.time_range(),
            vec![slip],
        );
        let plot = SkyTrailsPlot::new(&trails, PLOT_DIAMETER_PX).show_not_in_fix(false);
        assert!(plot.slip_visible(&slip));
        assert!(!plot.in_fix_now(true).slip_visible(&slip));
    }

    #[test]
    fn canonical_missing_geometry_splits_rendered_paths() {
        let mut points: Vec<_> = (0..5)
            .map(|second| {
                test_util::nav_point_reporting(
                    second,
                    Some(vec![test_util::sat(
                        Constellation::Gps,
                        1,
                        Some(Azimuth(45.0 + second as f32 * 10.0)),
                        Some(Elevation(35.0)),
                        true,
                    )]),
                )
            })
            .collect();
        for point in &mut points {
            point.satellites = None;
            point.satellite_evidence.usage.clear();
        }
        points[2].satellite_evidence.observations[0].satellites[0]
            .measurements
            .elevation = None;
        let trails = crate::extract_trails(&gt_test_utils::loaded_track_with_points(points));
        let trail = &trails.trails()[0];
        let runs = collected_runs(trail, frame_of_180_px(), false);
        assert_eq!(runs.iter().map(Vec::len).collect::<Vec<_>>(), vec![2, 2]);
        assert_eq!(
            trails.display_counts_at(
                test_util::at(0),
                TrailMembershipFilter {
                    show_not_in_fix: false,
                    in_fix_only: false
                }
            )[0]
            .used,
            None
        );
        assert_eq!(
            trails.display_counts_at(
                test_util::at(0),
                TrailMembershipFilter {
                    show_not_in_fix: false,
                    in_fix_only: false
                }
            )[0]
            .shown,
            1
        );
        assert!(trail.marker_at(test_util::at(2)).is_none());
    }

    #[test]
    fn in_fix_only_trims_the_trail_to_its_in_fix_stretches() {
        let frame = frame_of_180_px();
        let sample = |secs: i64, elevation: Elevation, in_fix: bool| {
            trail_sample_at(
                secs,
                EpochIdx::new(secs.unsigned_abs() as usize),
                Azimuth(90.0),
                elevation,
                in_fix,
            )
        };
        let trail = trail_of(&[
            sample(0, Elevation(20.0), true),
            sample(1, Elevation(40.0), true),
            sample(2, Elevation(60.0), false),
            sample(3, Elevation(30.0), true),
        ]);

        // Untrimmed: one run through all four samples.
        let full = collected_runs(&trail, frame, false);
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].len(), 4);

        // Trimmed: the not-in-fix sample at epoch 2 is dropped, so epoch 3 no
        // longer follows the run and only the 0->1 in-fix stretch survives.
        let trimmed = collected_runs(&trail, frame, true);
        assert_eq!(
            trimmed.len(),
            1,
            "no line may bridge the not-in-fix stretch"
        );
        assert_eq!(trimmed[0].len(), 2);

        // Never in the fix: nothing to draw once trimmed.
        let never = trail_of(&[
            sample(0, Elevation(20.0), false),
            sample(1, Elevation(40.0), false),
        ]);
        assert!(collected_runs(&never, frame, true).is_empty());
    }

    /// Splitting a run into fade stretches must leave a continuous line: each
    /// stretch is a real polyline (two or more distinct vertices), consecutive
    /// stretches share their boundary vertex, and no vertex is ever repeated
    /// within a stretch. A duplicated boundary vertex would draw a zero-length
    /// segment, and a trailing single-vertex stretch would draw a stray dot at
    /// the end of every trail.
    #[test]
    fn fade_stretches_stay_continuous_without_duplicated_vertices() {
        let frame = super::Frame {
            center: Pos2::ZERO,
            radius: 10.0,
        };
        // Vertices half a minute apart, with the satellite's current position on
        // the last of them, so the whole run is tail and the fade steps change
        // repeatedly along it.
        let run: Vec<super::UnitDiscVertex> = (0..=10)
            .map(|i| super::UnitDiscVertex {
                unit_disc: egui::vec2(i as f32, 0.0),
                time: test_util::at(i * 30),
            })
            .collect();
        let stretches = collected_fade_stretches(&run, frame, Some(test_util::at(300)));

        assert!(stretches.len() > 1, "the fade must change along the run");
        for (points, _) in &stretches {
            assert!(points.len() >= 2, "a stretch must draw a real line");
            for pair in points.windows(2) {
                let [a, b] = pair else { continue };
                assert_ne!(a, b, "a stretch must not repeat a vertex");
            }
        }
        // Consecutive stretches meet at exactly one shared vertex.
        for pair in stretches.windows(2) {
            let [(before, _), (after, _)] = pair else {
                continue;
            };
            assert_eq!(
                before.last(),
                after.first(),
                "stretches must share their boundary vertex"
            );
        }
        // Every vertex of the run is covered: the stretches, de-duplicated at
        // the shared boundaries, walk the whole polyline.
        let mut walked: Vec<egui::Pos2> = Vec::new();
        for (points, _) in &stretches {
            let skip = usize::from(walked.last() == points.first());
            walked.extend(points.iter().skip(skip));
        }
        let expected: Vec<egui::Pos2> = run
            .iter()
            .map(|v| frame.project_unit_disc(v.unit_disc))
            .collect();
        assert_eq!(walked, expected, "the stretches must cover the whole run");
    }

    /// The fade shapes the trail into a tail: brightest at the satellite's
    /// current position, fading back over the tail's length into the path it
    /// already travelled, and flat at the floor over the path ahead of it. The
    /// asymmetry is the point: the bright end marks the head and shows the
    /// direction of travel.
    #[test]
    fn trail_fade_makes_a_tail_behind_the_satellite() {
        let approx = |a: f32, b: f32| (a - b).abs() < 1e-6;
        let scrub = Some(test_util::at(600));
        // At the satellite: full strength - the head of the tail.
        assert!(approx(super::trail_fade(test_util::at(600), scrub), 1.0));
        // Behind it, the tail fades with distance travelled but stays lit.
        let just_behind = super::trail_fade(test_util::at(540), scrub);
        let further_behind = super::trail_fade(test_util::at(420), scrub);
        assert!(just_behind < 1.0 && just_behind > 0.0);
        assert!(
            further_behind < just_behind,
            "the tail must keep fading the further back it goes"
        );
        // Ahead of it - not travelled yet - is flat floor, however near.
        assert!(approx(super::trail_fade(test_util::at(660), scrub), 0.0));
        assert!(approx(super::trail_fade(test_util::at(601), scrub), 0.0));
        assert!(
            super::trail_fade(test_util::at(599), scrub)
                > super::trail_fade(test_util::at(601), scrub),
            "the emphasis must sit behind the satellite, not ahead of it"
        );
        // A full tail behind (ten minutes), and beyond: the floor.
        assert!(approx(super::trail_fade(test_util::at(0), scrub), 0.0));
        assert!(approx(super::trail_fade(test_util::at(-120), scrub), 0.0));
        // No scrub: full strength everywhere.
        assert!(approx(super::trail_fade(test_util::at(0), None), 1.0));
    }

    #[test]
    fn fade_step_over_the_whole_tail_stays_in_range_and_within_one_level_of_the_exact_formula() {
        use crate::style::{TRAIL_FADE_STEPS, TRAIL_TAIL_SECS};

        let scrub = Some(test_util::at(0));
        let steps = 0..=TRAIL_FADE_STEPS as i32;
        for millis_behind in 0..=(TRAIL_TAIL_SECS as i64) * 1000 {
            let time =
                GpsTime::from_utc(test_util::start() - SignedDuration::from_millis(millis_behind));
            let step = super::fade_step(time, scrub);

            let secs_behind = millis_behind as f32 / 1000.0;
            let exact_fade = 1.0 - (secs_behind / TRAIL_TAIL_SECS).min(1.0).powi(2);
            let exact_step = (exact_fade * TRAIL_FADE_STEPS as f32).round() as i32;

            assert!(
                (step - exact_step).abs() <= 1,
                "{millis_behind}ms behind: step {step} against the exact {exact_step}"
            );
            assert!(
                steps.contains(&step),
                "{millis_behind}ms behind: step {step} outside {steps:?}"
            );
        }
        // The quantized ends: the head sits at the top step and a full tail
        // back at the floor step.
        assert_eq!(
            super::fade_step(test_util::at(0), scrub),
            TRAIL_FADE_STEPS as i32
        );
        assert_eq!(
            super::fade_step(test_util::at(-(TRAIL_TAIL_SECS as i64)), scrub),
            0
        );
    }

    /// The opacity multiplier scales the whole trail, but the stroke alpha
    /// saturates at fully opaque: a high opacity lifts the faint tail while the
    /// bright head tops out at 1.0. An alpha past 1.0 blows out the colour in
    /// `gamma_multiply`.
    #[test]
    fn trail_stroke_alpha_scales_the_tail_and_saturates_the_head() {
        use crate::style::{TRAIL_FADE_STEPS, TRAIL_MAX_ALPHA, TRAIL_MIN_ALPHA};

        let approx = |a: f32, b: f32| (a - b).abs() < 1e-6;
        let top = TRAIL_FADE_STEPS as i32;
        // The maximum opacity the field allows (100 %): 2.5x the tuned look.
        let max_opacity =
            crate::style::trail_opacity_multiplier(crate::style::TRAIL_OPACITY_PERCENT_MAX);

        // At the tuned default the alpha is the fade step's own alpha.
        assert!(approx(
            super::trail_stroke_alpha(top, 1.0, 1.0),
            TRAIL_MAX_ALPHA
        ));
        assert!(approx(
            super::trail_stroke_alpha(0, 1.0, 1.0),
            TRAIL_MIN_ALPHA
        ));

        // Turned up: the head saturates at 1.0, the floor lifts but stays below.
        assert!(approx(
            super::trail_stroke_alpha(top, 1.0, max_opacity),
            1.0
        ));
        let lifted = super::trail_stroke_alpha(0, 1.0, max_opacity);
        assert!(
            lifted > TRAIL_MIN_ALPHA && lifted < 1.0,
            "the ghost floor must lift with opacity but not saturate: {lifted}"
        );

        // The focus factor dims independently of opacity.
        assert!(
            super::trail_stroke_alpha(top, crate::style::TRAIL_DIMMED_ALPHA, 1.0)
                < super::trail_stroke_alpha(top, 1.0, 1.0)
        );
    }

    /// A segment takes its *later* end's step, so the brightest segments are the
    /// ones arriving at the head.
    #[test]
    fn a_segment_takes_its_later_end_so_the_tail_sits_behind_the_head() {
        let frame = super::Frame {
            center: Pos2::ZERO,
            radius: 10.0,
        };
        // Vertices a minute apart, with the satellite's current position - the
        // head - on the middle one.
        let run: Vec<super::UnitDiscVertex> = (0..5)
            .map(|i| super::UnitDiscVertex {
                unit_disc: egui::vec2(i as f32, 0.0),
                time: test_util::at(i * 60),
            })
            .collect();
        let head = test_util::at(120);
        let stretches = collected_fade_stretches(&run, frame, Some(head));

        // The brightest stretch must end at the head, not start from it.
        let brightest = stretches
            .iter()
            .max_by_key(|(_, step)| *step)
            .expect("stretches drawn");
        let head_pos = frame.project_unit_disc(run[2].unit_disc);
        assert_eq!(
            brightest.0.last(),
            Some(&head_pos),
            "the brightest stretch must arrive at the satellite, not leave it"
        );
        // Everything drawn ahead of the head sits at the floor step.
        for (points, step) in &stretches {
            if points.iter().all(|p| p.x > head_pos.x) {
                assert_eq!(*step, 0, "the path ahead of the satellite stays a ghost");
            }
        }
    }

    #[test]
    fn trail_run_cache_reuses_unit_disc_runs_across_scrub_and_center_shifts() {
        #[derive(Clone, Copy)]
        struct CacheTestFrame<'a> {
            trails: &'a SkyTrails,
            diameter: f32,
            offset: f32,
            scrub: GpsTime,
            in_fix_now: bool,
            shown: ConstellationSet,
            focus: Option<Constellation>,
            opacity: f32,
        }

        impl CacheTestFrame<'_> {
            fn render(
                self,
                egui_ctx: &egui::Context,
                mut cache: Option<&mut TrailRunCache>,
            ) -> Vec<ClippedShape> {
                let raw_input = RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        Pos2::ZERO,
                        egui::vec2(600.0, 600.0),
                    )),
                    ..RawInput::default()
                };
                let mut output = egui_ctx.run_ui(raw_input, |ui| {
                    ui.add_space(self.offset);
                    let plot = SkyTrailsPlot::new(self.trails, self.diameter)
                        .scrub(Some(self.scrub))
                        .in_fix_now(self.in_fix_now)
                        .shown(self.shown)
                        .focus(self.focus)
                        .trail_opacity(self.opacity);
                    match cache.as_deref_mut() {
                        Some(cache) => plot.cached_ui(ui, cache),
                        None => plot.ui(ui),
                    };
                });
                output.textures_delta.clear();
                output.shapes
            }
        }

        let trails = fix_state_trails();
        let reloaded = fix_state_trails();
        let mut cache = TrailRunCache::new();
        let cached_ctx = egui::Context::default();
        let uncached_ctx = egui::Context::default();

        let base = CacheTestFrame {
            trails: &trails,
            diameter: 300.0,
            offset: 0.0,
            scrub: test_util::at(0),
            in_fix_now: false,
            shown: ConstellationSet::all(),
            focus: None,
            opacity: 1.0,
        };
        assert_eq!(
            base.render(&cached_ctx, Some(&mut cache)),
            base.render(&uncached_ctx, None)
        );
        assert_eq!(cache.rebuilds, 1);

        let moved_and_scrubbed = CacheTestFrame {
            offset: 24.0,
            scrub: test_util::at(1),
            shown: ConstellationSet::single(Constellation::Gps),
            focus: Some(Constellation::Gps),
            opacity: 1.5,
            ..base
        };
        assert_eq!(
            moved_and_scrubbed.render(&cached_ctx, Some(&mut cache)),
            moved_and_scrubbed.render(&uncached_ctx, None)
        );
        assert_eq!(cache.rebuilds, 1);

        let resized = CacheTestFrame {
            diameter: 340.0,
            offset: 24.0,
            scrub: test_util::at(1),
            ..base
        };
        assert_eq!(
            resized.render(&cached_ctx, Some(&mut cache)),
            resized.render(&uncached_ctx, None)
        );
        assert_eq!(cache.rebuilds, 2);

        let in_fix_only = CacheTestFrame {
            in_fix_now: true,
            ..resized
        };
        assert_eq!(
            in_fix_only.render(&cached_ctx, Some(&mut cache)),
            in_fix_only.render(&uncached_ctx, None)
        );
        assert_eq!(cache.rebuilds, 3);

        let _ = CacheTestFrame {
            trails: &reloaded,
            ..in_fix_only
        }
        .render(&cached_ctx, Some(&mut cache));
        assert_eq!(cache.rebuilds, 4);
    }

    /// Snapshot: the signal heat field glows beneath the trails at the
    /// current-instant in-fix satellites, brighter where the signal is stronger
    /// and where satellites cluster.
    #[test]
    fn sky_trails_heatmap_glows_under_the_fix_satellites() {
        TrailsPlotScene {
            scrub: Some(test_util::at(4)),
            show_heatmap: true,
            elevation_mask_deg: Some(10.0),
            ..TrailsPlotScene::default()
        }
        .render()
        .snapshot_with_color_tolerance("sky_trails_heatmap");
    }

    #[test]
    fn slip_label_names_the_satellite_and_cause() {
        let slip = slip_mark(
            Constellation::Gps,
            5,
            Azimuth(70.0),
            Elevation(64.0),
            SlipCause::LostLock,
            None,
        );
        assert_eq!(super::slip_label(&slip), "G05 GPS - lost lock");
    }

    #[rstest]
    // A slip at azimuth 90 / elevation 0 sits on the east rim (radius = the
    // frame radius from the center). A pointer near it hits. A pointer beyond
    // the radius misses. A hidden constellation is never selected.
    #[case::hits(egui::pos2(102.0, 100.0), ConstellationSet::all(), true)]
    #[case::beyond_radius(egui::pos2(130.0, 100.0), ConstellationSet::all(), false)]
    #[case::constellation_hidden(egui::pos2(102.0, 100.0), ConstellationSet::empty(), false)]
    fn nearest_slip_respects_radius_and_filter(
        #[case] pointer: egui::Pos2,
        #[case] shown: ConstellationSet,
        #[case] expected: bool,
    ) {
        let frame = super::Frame {
            center: egui::pos2(100.0, 100.0),
            radius: 1.0,
        };
        // Placed on the east rim: unit-disc (1, 0) -> center + (1, 0).
        let slips = [slip_mark(
            Constellation::Gps,
            5,
            Azimuth(90.0),
            Elevation(0.0),
            SlipCause::LostLock,
            None,
        )];
        let hit = super::nearest_slip(&slips, frame, pointer, |slip| {
            shown.contains(slip.constellation)
        })
        .is_some();
        assert_eq!(hit, expected);
    }

    /// The plot diameter the shape-count cases draw at.
    const PLOT_DIAMETER_PX: f32 = 400.0;

    /// The five satellites of [`demo_trails`], drifting across the sky over
    /// its ten epochs. BeiDou 14 drops out at epochs 4 and 5, leaving a gap.
    const DEMO_DRIFTS: &[SatelliteDrift] = &[
        SatelliteDrift {
            constellation: Constellation::Gps,
            prn: 5,
            azimuth_deg: (40.0, 95.0),
            elevation_deg: (58.0, 71.0),
            in_fix: true,
            absent_at: &[],
        },
        SatelliteDrift {
            constellation: Constellation::Gps,
            prn: 12,
            azimuth_deg: (85.0, 130.0),
            elevation_deg: (20.0, 47.0),
            in_fix: true,
            absent_at: &[],
        },
        SatelliteDrift {
            constellation: Constellation::Galileo,
            prn: 3,
            azimuth_deg: (60.0, 30.0),
            elevation_deg: (52.0, 40.0),
            in_fix: true,
            absent_at: &[],
        },
        SatelliteDrift {
            constellation: Constellation::Glonass,
            prn: 9,
            azimuth_deg: (170.0, 205.0),
            elevation_deg: (48.0, 28.0),
            in_fix: true,
            absent_at: &[],
        },
        SatelliteDrift {
            constellation: Constellation::Beidou,
            prn: 14,
            azimuth_deg: (250.0, 230.0),
            elevation_deg: (66.0, 51.0),
            in_fix: true,
            absent_at: &[4, 5],
        },
    ];

    /// Frames the pointer rests still for before a tooltip is read: egui opens
    /// one once the pointer has stopped moving.
    const TOOLTIP_SETTLE_FRAMES: usize = 60;
}
