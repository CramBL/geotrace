//! The unified per-track map layers: trackline, navigation-state line, and
//! per-fix icons.
//!
//! Layer order is explicit here: every trackline first (under everything),
//! then per track the quality line and the icons. The line geometry (LOD
//! selection, time filter, projection, culling) is computed once per track
//! and shared by both line layers through [`LinePointKey`].

use egui::epaint::TessellationOptions;
use egui::{Color32, InputState, Response, Stroke, Ui};
use gt_filter::GlobalFilter;
use gt_types::{
    FileIdx, LoadedFile, LoadedTrack, PointIdx, SatelliteQueryScope, TimeRange, TrackIdx, TrackRef,
};
#[cfg(feature = "test-util")]
use gt_ui_types::MapHighlight;
use gt_ui_types::{
    DrawLayerMask, QueryMatches, ResolvedMapHighlight, SkyGlyphVariant, TrackMatchView,
};
use jiff::Timestamp;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use walkers::{MapMemory, Plugin, Projector};

use crate::collision_grid;
use crate::icon_mesh::IconMeshLibrary;
use crate::match_reveal::HaloStyle;
use crate::polyline::{self, CULL_MARGIN_PX, VisiblePath};
use crate::query_match_renderer;
use crate::sat_labels::{self, LabelSelection, SatelliteLabelDisplay};
use crate::sky_glyph_renderer::{self, GlyphSelection, GlyphSelectionQuery};
use crate::tpv_renderer::{self, ChevronFix, QUALITY_LINE_WIDTH, TpvDrawStyle, TrackIconFade};
use crate::track_endpoint_renderer::{
    self, DrawnTrackEnds, FlagStyle, PendingEndpointFlags, StandingFlag,
};
use crate::track_renderer;
use crate::transform::{self, GeometryCull, MercTransform};
use crate::viewport::{MapFramePlan, TrackEntry};

/// Style key shared by the trackline and quality line.
///
/// The combined key merges sub-pixel points only when every component matches.
/// A sub-pixel cluster with mixed quality therefore keeps >= 2 points and
/// paints as a short span (pinned by
/// `sub_pixel_quality_transition_yields_spans_not_dot`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct LinePointKey {
    ghost: bool,
    quality: Color32,
    bucket: u8,
    /// Which `draw` layers cover this point - drives the per-layer halo passes.
    matched: DrawLayerMask,
    /// Whether the query pipeline hides this point. Splits the line at hidden
    /// points.
    hidden: bool,
}

#[derive(Clone, Copy)]
struct TrackViewport {
    layout: egui::Rect,
    clip: egui::Rect,
    pixels_per_point: f32,
    tessellation_options: TessellationOptions,
}

#[cfg(test)]
impl TrackViewport {
    fn unclipped(layout: egui::Rect) -> Self {
        Self {
            layout,
            clip: layout,
            pixels_per_point: 1.0,
            tessellation_options: TessellationOptions::default(),
        }
    }
}

/// One visible track's prepared geometry and paint decisions for this
/// frame, produced by [`TrackLayers::prepare_track_geometries`] and
/// consumed by the paint methods.
struct TrackGeometry<'a> {
    fi: FileIdx,
    ti: TrackIdx,
    track: &'a LoadedTrack,
    entry: TrackEntry,
    paint_trackline: bool,
    need_blink: bool,
    path: VisiblePath<LinePointKey>,
    highlighted_paths: SmallVec<[VisiblePath<()>; 1]>,
    /// The point indices of the LOD level this frame's geometry walk covered,
    /// in fix order. `None` where it covered the track's full point list.
    /// [`TrackGeometry::chevrons_of`] keeps a viewport fix only when this
    /// level holds it, so one decimation governs the line and the chevrons.
    walked_level_indices: Option<&'a [u32]>,
}

impl<'a> TrackGeometry<'a> {
    /// The chevrons the icon pass draws for this track, in fix order: those
    /// fixes of `viewport_fixes` the walked LOD level keeps, whose time the
    /// filter's window holds, that the query does not hide, and that the map
    /// draws hollow ([`ChevronFix::for_fix`]).
    ///
    /// `viewport_fixes` are the R-tree's hits for this track, in the order
    /// its nodes hold them.
    fn chevrons_of(
        &self,
        viewport_fixes: &[usize],
        mut fix_is_present: impl FnMut(usize) -> bool,
    ) -> Vec<(usize, ChevronFix)> {
        let Some(placed) = self.track.placed_points() else {
            return Vec::new();
        };
        let mut chevrons: Vec<(usize, ChevronFix)> = viewport_fixes
            .iter()
            .filter(|&&pi| self.level_holds_the_fix_at(pi) && fix_is_present(pi))
            .filter_map(|&pi| {
                let point = placed.get(pi)?;
                let chevron = ChevronFix::for_fix(point.fix)?;
                let visible = match chevron {
                    ChevronFix::NavigationLoss
                    | ChevronFix::Estimated
                    | ChevronFix::Synthesized { .. }
                    | ChevronFix::UnreportedPosition { .. } => self.entry.ghost_fixes(),
                    ChevronFix::CoordinateOutOfRange => self.entry.fade().is_some(),
                };
                if !visible {
                    return None;
                }
                Some((pi, chevron))
            })
            .collect();
        chevrons.sort_unstable_by_key(|&(pi, _)| pi);
        chevrons
    }

    #[cfg(feature = "test-util")]
    fn for_icon_bench(track: &'a LoadedTrack, track_ref: TrackRef, entry: TrackEntry) -> Self {
        Self {
            fi: track_ref.fi,
            ti: track_ref.index,
            track,
            entry,
            paint_trackline: false,
            need_blink: false,
            path: VisiblePath::OffScreen,
            highlighted_paths: SmallVec::new(),
            walked_level_indices: None,
        }
    }

    /// Whether the LOD level the walk covered holds the fix at `pi`. Every
    /// fix passes where the walk covered the full point list. The level's
    /// indices are in fix order.
    fn level_holds_the_fix_at(&self, pi: usize) -> bool {
        match self.walked_level_indices {
            Some(indices) => {
                u32::try_from(pi).is_ok_and(|index| indices.binary_search(&index).is_ok())
            }
            None => true,
        }
    }

    fn paints_quality_line(&self) -> bool {
        matches!(
            self.entry.fade(),
            Some(TrackIconFade::PerFix | TrackIconFade::AllHidden)
        )
    }

    /// The fade to draw icons with. `None` when no icons draw this frame.
    fn icon_fade(&self) -> Option<TrackIconFade> {
        self.entry
            .fade()
            .or(self.entry.ghost_fade())
            .filter(|&fade| fade != TrackIconFade::AllHidden)
    }
}

#[cfg(feature = "test-util")]
#[expect(
    clippy::too_many_arguments,
    reason = "forwards benchmark parameters to the production icon draw path"
)]
pub(crate) fn draw_track_icons_for_bench(
    ui: &Ui,
    view_rect: egui::Rect,
    track_ref: TrackRef,
    track: &LoadedTrack,
    viewport_fixes: &Vec<usize>,
    style: &TpvDrawStyle,
    fade: TrackIconFade,
    transform: &MercTransform,
    plan: &MapFramePlan<'_>,
    highlight: &MapHighlight,
    icon_meshes: Option<&IconMeshLibrary>,
) {
    let Some(entry) = plan.entry(track_ref) else {
        return;
    };
    let geo = TrackGeometry::for_icon_bench(track, track_ref, entry);
    let chevrons = geo.chevrons_of(viewport_fixes.as_slice(), |pi| {
        plan.fix_is_semantically_present(track_ref, pi)
    });
    tpv_renderer::draw_track_icons(
        ui,
        view_rect,
        geo.fi,
        geo.ti,
        geo.track,
        Some(viewport_fixes),
        &chevrons,
        style,
        fade,
        transform,
        highlight,
        &|pi| plan.fix_is_semantically_present(track_ref, pi),
        icon_meshes,
    );
}

#[derive(bon::Builder)]
pub(crate) struct TrackLayers<'a, 'p> {
    files: &'a [LoadedFile],
    plan: &'a MapFramePlan<'p>,
    highlight: &'a ResolvedMapHighlight<'a>,
    filter: &'a GlobalFilter,
    /// Indices of the real fixes inside the viewport, grouped per track by
    /// the collection pass. Borrowed from the reused [`crate::viewport::VisiblePoints`]
    /// scratch, so lookups may return an empty list for a no-longer-visible track.
    /// `None` in a frame that collected no fix, where no track's icons draw
    /// and no lookup happens.
    #[builder(required)]
    tpv_by_track: Option<&'a FxHashMap<TrackRef, Vec<usize>>>,
    /// First file index that is considered "newly loaded".
    /// `files[new_file_boundary..]` receive a blinking overlay while
    /// `blink_alpha > 0`.
    new_file_boundary: usize,
    /// Current blink intensity in [0.0, 1.0]. Zero means no overlay.
    blink_alpha: f32,
    /// Animated hover-fade progress in [0.0, 1.0].
    /// Driven by [`crate::HoverFadeState`]: 0 = no overlay, 1 = full overlay.
    hover_fade_alpha: f32,
    /// How far into a new run's reveal the match halos are, from
    /// [`crate::match_reveal::MatchRevealState`]: 1 = fully inflated at the
    /// start of the reveal, 0 = settled.
    match_reveal: f32,
    /// Matches of the last query run, drawn as halos beneath the tracklines.
    query_matches: Option<&'a QueryMatches>,
    /// Whether the query-highlights display category is visible. Gates the
    /// halo passes only - the query's keep/hide point removal is a query
    /// semantic, not ink, and is never masked.
    display_query_highlights: bool,
    /// Which sky-glyph variant to draw for report-bearing points.
    sky_glyph_variant: SkyGlyphVariant,
    /// Pre-tessellated icon meshes for the ghost chevrons.
    icon_meshes: Option<&'a IconMeshLibrary>,
    /// Reused decimation scratch for the satellite-label selection, filled
    /// during [`Plugin::run`] and borrowed by the paint passes.
    sat_label_scratch: &'a mut LabelSelection,
    /// Reused decimation scratch for the sky-glyph selection.
    sky_glyph_scratch: &'a mut GlyphSelection,
    /// Reused buffer for the flags at the ends of the tracks drawn without a
    /// highlight, filled per track and painted as one clustered batch at the
    /// end of the phase.
    endpoint_flags: &'a mut PendingEndpointFlags,
    /// The time range of the fixes the frame drew, which the application
    /// takes as the range the plot follows.
    drawn_time_range: &'a mut Option<TimeRange>,
}

impl Plugin for TrackLayers<'_, '_> {
    fn run(
        mut self: Box<Self>,
        ui: &mut Ui,
        _response: &Response,
        projector: &Projector,
        map_memory: &MapMemory,
    ) {
        // Build the per-frame coordinate transform once. All per-point calls
        // are then two f64 multiplies + two f64 adds with no large-value
        // cancellation.
        let transform = MercTransform::new(projector, map_memory, ui.max_rect().center());
        let style = tpv_renderer::frame_style(map_memory.zoom());
        let max_rect = ui.max_rect();

        let viewport = TrackViewport {
            layout: max_rect,
            clip: max_rect
                .intersect(ui.clip_rect())
                .intersect(ui.input(InputState::viewport_rect)),
            pixels_per_point: ui.ctx().pixels_per_point(),
            tessellation_options: ui.ctx().tessellation_options(|options| *options),
        };
        let mut drawn_time_range: Option<TimeRange> = None;
        let geometries =
            self.prepare_track_geometries(viewport, &style, &transform, &mut drawn_time_range);
        *self.drawn_time_range = drawn_time_range;
        self.select_sat_labels(&geometries, max_rect, &transform, map_memory.zoom());
        self.select_sky_glyphs(&geometries, max_rect, &transform, map_memory.zoom());

        let hover_active = self.highlight.fading_enabled && self.highlight.hover_is_active();
        let fade = self.hover_fade_alpha;

        if fade > FADE_VISIBLE_THRESHOLD || hover_active {
            if hover_active {
                // Three-phase rendering: non-focused tracks → animated overlay →
                // focused track on top.  A single overlay rect covers accumulated
                // non-focused track geometry uniformly, preventing the
                // overlap-accumulation artifact where N independently-faded
                // tracks at alpha 1/N become prominent together.  The overlay
                // also covers satellite-count labels so they vanish for free.
                let focused: Vec<bool> = geometries
                    .iter()
                    .map(|geo| self.highlight.focuses_track(TrackRef::new(geo.fi, geo.ti)))
                    .collect();

                self.paint_match_halos(ui, &geometries, &style, |i| {
                    !focused.get(i).copied().unwrap_or(false)
                });
                self.paint_tracklines(ui, &geometries, |i| {
                    !focused.get(i).copied().unwrap_or(false)
                });
                self.paint_tpv_layers(ui, &geometries, &style, &transform, max_rect, |i| {
                    !focused.get(i).copied().unwrap_or(false)
                });
                paint_fade_overlay(ui, max_rect, fade);
                self.paint_match_halos(ui, &geometries, &style, |i| {
                    focused.get(i).copied().unwrap_or(false)
                });
                self.paint_tracklines(ui, &geometries, |i| {
                    focused.get(i).copied().unwrap_or(false)
                });
                self.paint_tpv_layers(ui, &geometries, &style, &transform, max_rect, |i| {
                    focused.get(i).copied().unwrap_or(false)
                });
            } else {
                // No current hover target (fade-out): all tracks under the
                // fading overlay, no focused track in Phase 3.
                self.paint_match_halos(ui, &geometries, &style, |_| true);
                self.paint_tracklines(ui, &geometries, |_| true);
                self.paint_tpv_layers(ui, &geometries, &style, &transform, max_rect, |_| true);
                paint_fade_overlay(ui, max_rect, fade);
            }
        } else {
            self.paint_match_halos(ui, &geometries, &style, |_| true);
            self.paint_tracklines(ui, &geometries, |_| true);
            self.paint_tpv_layers(ui, &geometries, &style, &transform, max_rect, |_| true);
        }

        if let Some(present) = self.highlight.plot_hover() {
            tpv_renderer::draw_plot_hover_overlay(ui, self.files, present, &style, &transform);
        }
    }
}

impl<'a, 'p> TrackLayers<'a, 'p> {
    fn prepare_track_geometries(
        &self,
        TrackViewport {
            layout,
            clip,
            pixels_per_point,
            tessellation_options,
        }: TrackViewport,
        style: &TpvDrawStyle,
        transform: &MercTransform,
        drawn_time_range: &mut Option<TimeRange>,
    ) -> Vec<TrackGeometry<'a>> {
        let cull_rect = layout.expand(CULL_MARGIN_PX);
        let cull = GeometryCull::new(transform, cull_rect, self.filter);
        let sky_glyph_geometry = self.sky_glyph_variant.required_geometry();
        let halo = HaloStyle::new(style, 0.0);
        let halo_cell_size = halo.ring_radius;
        let mut halo_clip =
            query_match_renderer::HaloClip::new(clip, pixels_per_point, tessellation_options);
        let ring_interior = clip.shrink(halo.ring_radius);
        let halo_cell = |position: egui::Pos2| {
            collision_grid::cell_key(
                (f64::from(position.x), f64::from(position.y)),
                f64::from(halo_cell_size),
            )
        };
        // Viewport bounds in Mercator space - used to skip tracks that are
        // entirely outside the visible area without iterating any points.
        let vp_bounds = transform.viewport_merc_bounds(layout);

        // Bind the `'a` file slice out of `&self` so the returned geometry
        // borrows `files`, not this `&self` call - the selection passes then
        // take `&mut self` while the geometry is still alive.
        let files: &'a [LoadedFile] = self.files;
        let mut geometries: Vec<TrackGeometry<'a>> = Vec::new();
        for (fi, file) in files.iter().enumerate() {
            let fi = FileIdx::new(fi);
            for (ti, track) in file.tracks.iter().enumerate() {
                let ti = TrackIdx::new(ti);
                let Some(entry) = self.plan.entry(TrackRef::new(fi, ti)) else {
                    continue;
                };
                if entry.draws_nothing() {
                    continue;
                }
                let track_ref = TrackRef::new(fi, ti);
                let highlighted_match = self
                    .highlight
                    .map_match()
                    .filter(|hm| hm.track == track_ref);
                let query_highlights_present = entry.query_highlights()
                    && (highlighted_match.is_some()
                        || self.query_matches.is_some_and(|matches| {
                            matches
                                .draws
                                .iter()
                                .any(|layer| !layer.ranges_for(track_ref).is_empty())
                        }));
                // A track with no geometry is nowhere on the map: nothing of
                // it is drawn, and the culling test has no box to take.
                let Some(geometry) = track.geometry.measured() else {
                    continue;
                };
                if !geometry.merc_bounds.intersects(vp_bounds) {
                    continue;
                }
                // Blink overlay: a bright pulsing stroke on top of newly
                // loaded tracks for the first 3 seconds after load.
                let need_blink = self.blink_alpha > 0.0 && fi.as_usize() >= self.new_file_boundary;
                let skip_solid = track_renderer::skip_solid_trackline(entry.fade(), need_blink);
                let paint_trackline =
                    (entry.trackline() && !skip_solid) || entry.ghost_fixes() || need_blink;
                let paint_icons = matches!(
                    entry.fade().or(entry.ghost_fade()),
                    Some(TrackIconFade::PerFix | TrackIconFade::AllVisible)
                );
                let paint_quality = matches!(
                    entry.fade(),
                    Some(TrackIconFade::PerFix | TrackIconFade::AllHidden)
                );
                // The map draws a fix as the track's line, its quality line or
                // its icon.
                let draws_fixes = paint_trackline || paint_quality || paint_icons;
                if !draws_fixes
                    && !entry.sat_labels()
                    && !entry.sky_glyphs()
                    && !query_highlights_present
                {
                    continue;
                }

                let fade = entry.fade();
                let query_view = TrackMatchView::for_track(self.query_matches, track_ref);
                let Some(prepared) = self.plan.prepared_track(track_ref) else {
                    continue;
                };
                let Some(placed) = track.placed_points() else {
                    continue;
                };
                let walk = transform::lod_points(track, placed, transform, cull);
                let walked_level_indices = walk.walked_level_indices();
                let mut occupied_ring_cells = FxHashSet::default();
                let mut occupied_band_cells = FxHashSet::default();
                let highlighted_paths = highlighted_match
                    .filter(|_| entry.query_highlights())
                    .into_iter()
                    .flat_map(|highlight| {
                        prepared.available_fix_ranges(highlight.start..highlight.end)
                    })
                    .map(|run| {
                        let positions = walk
                            .with_run_endpoints(run)
                            .map(|point| ((), transform.to_screen(point.merc())));
                        polyline::visible_path(positions, cull_rect)
                    })
                    .filter(|path| match path {
                        VisiblePath::OffScreen => false,
                        VisiblePath::Dot((), position) => {
                            let cell = (halo_cell(*position), clip.contains(*position));
                            !occupied_ring_cells.contains(&cell)
                                && (ring_interior.contains(*position)
                                    || halo_clip.ring_is_visible(*position, halo))
                                && occupied_ring_cells.insert(cell)
                        }
                        VisiblePath::Spans(spans) => spans
                            .bounds_within_size(halo_cell_size)
                            .is_none_or(|bounds| {
                                let fully_inside = clip.contains_rect(bounds);
                                let cell = (
                                    halo_cell(bounds.center()),
                                    fully_inside || spans.centerline_intersects(clip),
                                );
                                !occupied_band_cells.contains(&cell)
                                    && (fully_inside || halo_clip.band_is_visible(spans, halo))
                                    && occupied_band_cells.insert(cell)
                            }),
                    })
                    .collect();
                let mut earliest: Option<Timestamp> = None;
                let mut latest: Option<Timestamp> = None;
                let pts = walk.map(|(pi, p)| {
                    let screen_pos = transform.to_screen(p.merc());
                    let available = prepared.fix_is_available(PointIdx::new(pi));
                    let draws_the_fix = draws_fixes
                        || (entry.sat_labels()
                            && p.fix
                                .resolved_used_count(SatelliteQueryScope::Global)
                                .is_some())
                        || (entry.sky_glyphs() && p.fix.supports_sky_geometry(sky_glyph_geometry));
                    if draws_the_fix && available && layout.contains(screen_pos) {
                        let time = p.fix.tpv.time().utc();
                        earliest = Some(earliest.map_or(time, |earliest| earliest.min(time)));
                        latest = Some(latest.map_or(time, |latest| latest.max(time)));
                    }
                    let bucket = match fade {
                        None | Some(TrackIconFade::AllVisible) => 0,
                        Some(fade) => tpv_renderer::line_alpha_bucket(
                            1.0 - tpv_renderer::fix_icon_alpha(
                                fade,
                                placed,
                                pi,
                                screen_pos,
                                style.base_arrow_size,
                                transform,
                            ),
                        ),
                    };
                    let key = LinePointKey {
                        ghost: p.fix.is_navigation_estimate(),
                        quality: tpv_renderer::tpv_point_color(p.fix),
                        bucket,
                        matched: query_view.draw_mask(pi),
                        hidden: !available,
                    };
                    (key, screen_pos)
                });
                let path = polyline::visible_path(pts, cull_rect);
                if let (Some(start), Some(end)) = (earliest, latest) {
                    let range = TimeRange::new(start, end);
                    *drawn_time_range =
                        Some(drawn_time_range.map_or(range, |drawn| drawn.union(range)));
                }
                geometries.push(TrackGeometry {
                    fi,
                    ti,
                    track,
                    entry,
                    paint_trackline,
                    need_blink,
                    path,
                    highlighted_paths,
                    walked_level_indices,
                });
            }
        }
        geometries
    }

    /// Paint every track's query-match halos beneath its lines, for the
    /// entries that pass the `filter(index)` predicate. Runs in the same
    /// phases as the tracklines so the fade overlay dims halos consistently.
    /// The hovered or presented range appears above the run's draw layers.
    fn paint_match_halos<F>(
        &self,
        ui: &Ui,
        geometries: &[TrackGeometry],
        style: &TpvDrawStyle,
        filter: F,
    ) where
        F: Fn(usize) -> bool,
    {
        // The display mask gates only the halo ink. Query keep/hide
        // semantics (the hidden point ranges) apply regardless.
        if !self.display_query_highlights {
            return;
        }
        let draws = self
            .query_matches
            .map(|m| (m.draws.as_slice(), m.stale))
            .filter(|(draws, _)| !draws.is_empty());
        let highlighted_match = self.highlight.map_match();
        if draws.is_none() && highlighted_match.is_none() {
            return;
        }
        let halo = HaloStyle::new(style, self.match_reveal);
        let settled_halo = HaloStyle::new(style, 0.0);
        for (i, geo) in geometries.iter().enumerate() {
            if !filter(i) || !geo.entry.query_highlights() {
                continue;
            }
            let track_ref = TrackRef::new(geo.fi, geo.ti);
            // A layer per draw query, painted in its own color. Overlapping
            // halos stack because each is a separate pass. Capped at the
            // mask width, matching `QueryMatches::draw_mask`.
            for (layer_idx, layer) in draws
                .map(|(draws, _)| draws)
                .unwrap_or_default()
                .iter()
                .take(DrawLayerMask::MAX_LAYERS)
                .enumerate()
            {
                if layer.ranges_for(track_ref).is_empty() {
                    continue;
                }
                let stale = draws.is_some_and(|(_, stale)| stale);
                let color = halo.revealed_color(gt_ui_theme::query_halo_color(layer.color, stale));
                Self::paint_halo_path(ui, &geo.path, halo, color, |key| {
                    !key.hidden && key.matched.contains(layer_idx)
                });
            }
            for path in &geo.highlighted_paths {
                Self::paint_halo_path(
                    ui,
                    path,
                    settled_halo,
                    gt_ui_theme::QUERY_MATCH_HOVER_HALO,
                    |()| true,
                );
            }
        }
    }

    /// Paint one halo pass over a track's prepared path: bands along the
    /// points `covered` selects, a ring where the pass reduces to one point.
    fn paint_halo_path<K>(
        ui: &Ui,
        path: &VisiblePath<K>,
        halo: HaloStyle,
        color: egui::Color32,
        covered: impl Fn(&K) -> bool,
    ) {
        match path {
            VisiblePath::OffScreen => {}
            VisiblePath::Dot(key, pos) => {
                if covered(key) {
                    query_match_renderer::draw_match_ring(ui, *pos, halo, color);
                }
            }
            VisiblePath::Spans(spans) => {
                for span in spans.iter() {
                    query_match_renderer::paint_match_halo_span(ui, span, &covered, halo, color);
                }
            }
        }
    }

    /// Paint every track's plain line (and blink overlay) for the entries
    /// that pass the `filter(index)` predicate.
    fn paint_tracklines<F>(&self, ui: &Ui, geometries: &[TrackGeometry], filter: F)
    where
        F: Fn(usize) -> bool,
    {
        for (i, geo) in geometries.iter().enumerate() {
            if !filter(i) || !geo.paint_trackline {
                continue;
            }
            let stroke = track_renderer::track_stroke(self.highlight, geo.fi, geo.ti);
            let blink = geo
                .need_blink
                .then(|| track_renderer::blink_stroke(self.blink_alpha));
            let skip_solid = track_renderer::skip_solid_trackline(geo.entry.fade(), geo.need_blink);
            let visibility = track_renderer::TracklineVisibility {
                solid: geo.entry.trackline() && !skip_solid,
                ghost: geo.entry.ghost_fixes(),
            };
            paint_trackline_path(ui, &geo.path, stroke, blink, visibility);
        }
    }

    /// Resolve which satellite-label anchors get a label this frame, for
    /// every track whose TPV layer is on. Labels are collision-resolved
    /// across all tracks at once ([`sat_labels::select_sat_labels`]).
    /// Per-point semantic eligibility comes from the compiled frame plan.
    /// Collision decimation applies after the shared label display policy.
    fn select_sat_labels(
        &mut self,
        geometries: &[TrackGeometry],
        max_rect: egui::Rect,
        transform: &MercTransform,
        zoom: f64,
    ) {
        let viewport = transform.viewport_merc_bounds(max_rect);
        // The label spacing also varies with zoom, so bucket it too (see
        // [`decimation_zoom`]).
        let cell_merc = collision_grid::decimation_cell_merc(
            tpv_renderer::label_cell_px(collision_grid::decimation_zoom(zoom)),
            zoom,
        );
        // Capture only the compiled policy so semantic gates cannot drift
        // from hover or marker resolution.
        let plan = self.plan;
        let label_display = SatelliteLabelDisplay::new(plan.presence().display_mask());
        sat_labels::select_sat_labels(
            &mut *self.sat_label_scratch,
            geometries
                .iter()
                .enumerate()
                .filter(|(_, geo)| geo.entry.sat_labels())
                .map(|(i, geo)| (i, TrackRef::new(geo.fi, geo.ti), geo.track)),
            geometries.len(),
            viewport,
            cell_merc,
            move |track_ref, pi, point| {
                plan.fix_is_semantically_present(track_ref, pi) && label_display.includes(point)
            },
        );
    }

    /// Resolve which report-bearing points get a sky ring this frame, for
    /// every glyph-enabled track, decimated across all tracks at once
    /// ([`sky_glyph_renderer::select_glyphs`]). Empty below
    /// [`sky_glyph_renderer::MIN_ZOOM`], where per-point rings would be
    /// noise. Per-point semantic eligibility comes from the compiled frame
    /// plan.
    fn select_sky_glyphs(
        &mut self,
        geometries: &[TrackGeometry],
        max_rect: egui::Rect,
        transform: &MercTransform,
        zoom: f64,
    ) {
        let viewport = transform.viewport_merc_bounds(max_rect);
        let plan = self.plan;
        let variant = self.sky_glyph_variant;
        if zoom < sky_glyph_renderer::MIN_ZOOM {
            // No rings at this zoom. Still refresh the scratch to the right
            // number of empty buckets so the paint pass reads a matching
            // length, without walking any points.
            sky_glyph_renderer::select_glyphs(
                &mut *self.sky_glyph_scratch,
                std::iter::empty::<(usize, TrackRef, &LoadedTrack)>(),
                geometries.len(),
                GlyphSelectionQuery {
                    viewport,
                    time_window: self.filter.time_window(),
                    // No candidates are pushed, so the cell size is never read.
                    cell_merc: 1.0,
                    variant,
                },
                |_, _, _| false,
            );
            return;
        }
        let min_spacing_px = sky_glyph_renderer::min_spacing_px(variant);
        let cell_merc = collision_grid::decimation_cell_merc(min_spacing_px, zoom);
        sky_glyph_renderer::select_glyphs(
            &mut *self.sky_glyph_scratch,
            geometries
                .iter()
                .enumerate()
                .filter(|(_, geo)| geo.entry.sky_glyphs())
                .map(|(i, geo)| (i, TrackRef::new(geo.fi, geo.ti), geo.track)),
            geometries.len(),
            GlyphSelectionQuery {
                viewport,
                time_window: self.filter.time_window(),
                cell_merc,
                variant,
            },
            move |track_ref, pi, _| plan.fix_is_semantically_present(track_ref, pi),
        );
    }

    /// Paint the TPV layer per track: the sky rings underneath, the
    /// navigation-state line, the fix icons on top, then the selected satellite
    /// labels, for the entries that pass the `filter(index)` predicate. The
    /// flags at the ends of those tracks close the pass, clustered across all
    /// of them.
    fn paint_tpv_layers<F>(
        &mut self,
        ui: &Ui,
        geometries: &[TrackGeometry],
        style: &TpvDrawStyle,
        transform: &MercTransform,
        max_rect: egui::Rect,
        filter: F,
    ) where
        F: Fn(usize) -> bool,
    {
        let icon_view_rect = tpv_renderer::icon_cull_rect(max_rect);
        // Each phase gathers the flags of the tracks drawn in it without a
        // highlight, which the cluster pass at the end of this call paints.
        self.endpoint_flags.clear();
        for (i, geo) in geometries.iter().enumerate() {
            if !filter(i) {
                continue;
            }
            // Glyphs first, so the quality line, icons, and labels stay
            // legible on top of the subtle background context.
            if let Some(glyph_indices) = self.sky_glyph_scratch.selected().get(i) {
                sky_glyph_renderer::draw_glyphs(
                    ui,
                    geo.track,
                    glyph_indices,
                    transform,
                    self.sky_glyph_variant,
                    tpv_renderer::glyph_size_scale(style),
                );
            }
            if geo.paints_quality_line() {
                paint_quality_path(ui, &geo.path);
            }
            if let Some(fade) = geo.icon_fade() {
                let track_ref = TrackRef::new(geo.fi, geo.ti);
                let tpv = self
                    .tpv_by_track
                    .and_then(|by_track| by_track.get(&track_ref));
                let chevrons = geo.chevrons_of(tpv.map_or(&[], Vec::as_slice), |pi| {
                    self.plan.fix_is_semantically_present(track_ref, pi)
                });
                let real_tpv = if geo.entry.fade().is_some() {
                    tpv
                } else {
                    None
                };
                if real_tpv.is_some() || !chevrons.is_empty() {
                    tpv_renderer::draw_track_icons(
                        ui,
                        icon_view_rect,
                        geo.fi,
                        geo.ti,
                        geo.track,
                        real_tpv,
                        &chevrons,
                        style,
                        fade,
                        transform,
                        self.highlight,
                        &|pi| self.plan.fix_is_semantically_present(track_ref, pi),
                        self.icon_meshes,
                    );
                }
            }
            // Labels last so their backplates sit on top of the icons.
            if let Some(label_indices) = self.sat_label_scratch.selected().get(i) {
                tpv_renderer::draw_sat_labels(ui, geo.track, label_indices, style, transform);
            }
            let flag_style = FlagStyle {
                view_rect: icon_view_rect,
                dark_mode: ui.visuals().dark_mode,
                highlighted: track_renderer::is_track_highlighted(self.highlight, geo.fi, geo.ti),
            };
            let flags = self.endpoint_flags_of(geo, flag_style, transform);
            if flag_style.highlighted {
                track_endpoint_renderer::paint_flags(
                    ui,
                    &flags,
                    flag_style,
                    transform,
                    self.icon_meshes,
                );
            } else {
                self.endpoint_flags
                    .push_flags_of_track(TrackRef::new(geo.fi, geo.ti), flags);
            }
        }
        self.endpoint_flags
            .paint(ui, icon_view_rect, transform, self.icon_meshes);
    }

    /// The flags at the ends of one track, above its arrows, chevrons and
    /// labels.
    ///
    /// Every drawn track shows them, at every zoom: a track whose fix icons
    /// have all given way to the quality line still says where it starts and
    /// where it ends. The highlighted track's flags draw larger and outlined
    /// in the highlight blue, which picks them out among the rest.
    ///
    /// The fade is this pass's own: a non-focused track's flags go under the
    /// fade overlay with its arrows and labels, painted in the same phase.
    fn endpoint_flags_of(
        &self,
        geo: &TrackGeometry<'_>,
        style: FlagStyle,
        transform: &MercTransform,
    ) -> SmallVec<[StandingFlag; 2]> {
        let Some(prepared) = self.plan.prepared_track(TrackRef::new(geo.fi, geo.ti)) else {
            return SmallVec::new();
        };
        let transient_overlay_drawn = geo.need_blink
            || (geo.entry.query_highlights()
                && self
                    .highlight
                    .hover_match
                    .is_some_and(|matched| matched.track == TrackRef::new(geo.fi, geo.ti)));
        let Some(ends) = DrawnTrackEnds::for_track(
            prepared,
            self.plan.presence().display_mask(),
            self.query_matches,
            transient_overlay_drawn,
        ) else {
            return SmallVec::new();
        };
        let ends = match geo.path {
            VisiblePath::Dot(_, _) => ends.collapsed_to_one_dot(),
            VisiblePath::OffScreen | VisiblePath::Spans(_) => ends,
        };
        ends.flags(style, transform)
    }
}

/// Maximal runs of consecutive shown (non-hidden) points within one span.
///
/// In `draw` mode nothing is hidden, so this yields the whole span as one run.
/// In `keep`/`hide` the line breaks at every hidden point.
fn shown_runs(
    span: &[(LinePointKey, egui::Pos2)],
) -> impl Iterator<Item = &[(LinePointKey, egui::Pos2)]> {
    span.split(|(key, _)| key.hidden)
        .filter(|run| !run.is_empty())
}

/// Paint a track's plain (track-colored) line from its prepared geometry,
/// with the optional blink overlay on top.
fn paint_trackline_path(
    ui: &Ui,
    path: &VisiblePath<LinePointKey>,
    stroke: Stroke,
    blink: Option<Stroke>,
    visibility: track_renderer::TracklineVisibility,
) {
    match path {
        VisiblePath::OffScreen => {}
        VisiblePath::Dot(key, pos) => {
            if key.hidden {
                return;
            }
            let dot_visible = if key.ghost {
                visibility.ghost
            } else {
                visibility.solid
            };
            if !dot_visible {
                return;
            }
            let color = if key.ghost { key.quality } else { stroke.color };
            ui.painter().circle_filled(*pos, stroke.width, color);
            if let Some(blink) = blink {
                ui.painter().circle_filled(*pos, blink.width, blink.color);
            }
        }
        VisiblePath::Spans(spans) => {
            for span in spans.iter() {
                for run in shown_runs(span) {
                    track_renderer::draw_track_with_ghost(
                        ui.painter(),
                        run,
                        stroke,
                        visibility,
                        |key| key.ghost.then_some(key.quality),
                    );
                    if let Some(blink) = blink {
                        track_renderer::draw_track_with_ghost(
                            ui.painter(),
                            run,
                            blink,
                            visibility,
                            |key| key.ghost.then_some(blink.color),
                        );
                    }
                }
            }
        }
    }
}

/// Draw a flat semi-transparent rectangle over the map viewport to dim all
/// track geometry drawn before this call.
///
/// `progress` is the animated fade value in [0.0, 1.0] produced by
/// [`crate::HoverFadeState`].  At `progress = 1.0` the overlay reaches its
/// theme's peak opacity ([`track_renderer::FOCUS_SCRIM_MAX_ALPHA_LIGHT`] /
/// [`track_renderer::FOCUS_SCRIM_MAX_ALPHA_DARK`]).
/// A single rect prevents the accumulation artifact where N overlapping
/// faded tracks at alpha `1/N` each would sum to full visibility at busy
/// intersections.
fn paint_fade_overlay(ui: &Ui, max_rect: egui::Rect, progress: f32) {
    let alpha = focus_scrim_alpha(ui.visuals().dark_mode, progress);
    let bg = track_renderer::FOCUS_SCRIM_COLOR;
    ui.painter().rect_filled(
        max_rect,
        0.0,
        egui::Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), alpha),
    );
}

/// The scrim's alpha for a theme and animation `progress`, scaling the theme's
/// peak opacity by `progress` clamped to [0.0, 1.0].
fn focus_scrim_alpha(dark_mode: bool, progress: f32) -> u8 {
    let max_alpha = if dark_mode {
        track_renderer::FOCUS_SCRIM_MAX_ALPHA_DARK
    } else {
        track_renderer::FOCUS_SCRIM_MAX_ALPHA_LIGHT
    } * 255.0;
    #[expect(
        clippy::cast_sign_loss,
        reason = "max_alpha and progress.clamp(0,1) are both non-negative"
    )]
    let alpha = (max_alpha * progress.clamp(0.0, 1.0)) as u8;
    alpha
}

/// Paint a track's navigation-state line from its prepared geometry: each edge
/// colored by the navigation state at its starting point and faded by the
/// crossfade bucket, with fully transparent stretches skipped.
fn paint_quality_path(ui: &Ui, path: &VisiblePath<LinePointKey>) {
    let painter = ui.painter();
    match path {
        VisiblePath::OffScreen => {}
        VisiblePath::Dot(key, pos) => {
            if key.hidden || key.ghost {
                return;
            }
            if key.bucket > 0 {
                painter.circle_filled(
                    *pos,
                    QUALITY_LINE_WIDTH,
                    key.quality
                        .gamma_multiply(tpv_renderer::bucket_alpha(key.bucket)),
                );
            }
        }
        VisiblePath::Spans(spans) => {
            for span in spans.iter() {
                for run in shown_runs(span) {
                    for real_run in run
                        .split(|&(key, _)| key.ghost)
                        .filter(|slice| slice.len() >= 2)
                    {
                        for ((quality, bucket), sub_span) in
                            tpv_renderer::sub_span_ranges(real_run, |key| (key.quality, key.bucket))
                        {
                            if bucket == 0 {
                                continue;
                            }
                            let Some(sub_span_points) = real_run.get(sub_span) else {
                                continue;
                            };
                            painter.add(egui::Shape::line(
                                sub_span_points.iter().map(|&(_, pos)| pos).collect(),
                                Stroke::new(
                                    QUALITY_LINE_WIDTH,
                                    quality.gamma_multiply(tpv_renderer::bucket_alpha(bucket)),
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }
}

/// Minimum animated progress at which the overlay and three-phase rendering
/// are active.  Below this the overlay is invisible and the normal path runs.
const FADE_VISIBLE_THRESHOLD: f32 = 0.01;

#[cfg(test)]
mod tests {
    use std::iter;
    use std::ops::Range;

    use egui::{Color32, Rect, Stroke};
    use gt_filter::GlobalFilter;
    use gt_types::fixtures::FixKind;
    use gt_types::{
        GpsTime, Latitude, LoadedTrack, Longitude, NavPoint, PositionProvenance, RecordedLatitude,
        RecordedLongitude, SolutionState, TimePositionVelocity, TimeRange,
    };
    use gt_ui_types::{
        DisplayCategory, DisplayMask, DrawLayerMask, MapHighlight, QueryMatches, SkyGlyphVariant,
        TrackMatchView,
    };
    use jiff::{SignedDuration, Timestamp};
    use rstest::rstest;
    use uom::si::angle::degree;
    use uom::si::f64::Angle;

    use super::{LinePointKey, TrackGeometry, TrackLayers, TrackViewport};
    use crate::match_reveal::HaloStyle;
    use crate::polyline::{self, CULL_MARGIN_PX, PolylineSpans, VisiblePath};
    use crate::sat_labels::LabelSelection;
    use crate::sky_glyph_renderer::GlyphSelection;
    use crate::test_util;
    use crate::tpv_renderer::{self, ChevronFix, TrackIconFade};
    use crate::track_endpoint_renderer::PendingEndpointFlags;
    use crate::track_renderer::TracklineVisibility;
    use crate::transform::{self, GeometryCull, MercTransform};
    use crate::viewport::{MapFramePlan, TrackEntry, TrackLayer};

    /// Snapshot: the focus scrim at full progress dims the scene by darkening
    /// it, in both themes. A regression guard for the light-mode wash-out (the
    /// scrim used to brighten a light map). Paints a backdrop and a few marks,
    /// then the scrim over them.
    #[rstest::rstest]
    #[case::light("focus_scrim_light", false)]
    #[case::dark("focus_scrim_dark", true)]
    fn focus_scrim_darkens_the_scene(#[case] name: &str, #[case] dark_mode: bool) {
        let mut harness = test_util::harness_builder()
            .size(egui::vec2(200.0, 120.0))
            .theme(dark_mode)
            .ui(|ui| {
                let rect = ui.max_rect();
                let painter = ui.painter();
                // A light backdrop replaces the map tiles (light in both
                // themes), the surface the scrim is drawn over.
                painter.rect_filled(rect, 0.0, Color32::from_gray(225));
                for (i, color) in [Color32::RED, Color32::GREEN, Color32::from_rgb(0, 120, 255)]
                    .into_iter()
                    .enumerate()
                {
                    let x = rect.left() + 40.0 + i as f32 * 60.0;
                    painter.circle_filled(egui::pos2(x, rect.center().y), 16.0, color);
                }
                super::paint_fade_overlay(ui, rect, 1.0);
            });
        harness.run();
        harness.snapshot(name);
    }

    /// A span of points at increasing x, one per flag in `hidden`.
    fn span(hidden: &[bool]) -> Vec<(LinePointKey, egui::Pos2)> {
        hidden
            .iter()
            .enumerate()
            .map(|(i, &hidden)| {
                let key = LinePointKey {
                    ghost: false,
                    quality: Color32::BLUE,
                    bucket: 0,
                    matched: DrawLayerMask::default(),
                    hidden,
                };
                (key, egui::pos2(i as f32, 0.0))
            })
            .collect()
    }

    /// The line breaks at the points a query hides. Leading, trailing and
    /// adjacent hidden points are skipped, and a shown point between two
    /// hidden ones is a run of its own, which draws an icon and no edge.
    #[rstest]
    #[case::nothing_hidden(&[false, false, false], vec![3])]
    #[case::hidden_points_split_the_line(&[true, false, false, true, false, true], vec![2, 1])]
    #[case::everything_hidden(&[true, true], vec![])]
    fn shown_runs_break_at_the_points_a_query_hides(
        #[case] hidden: &[bool],
        #[case] expected: Vec<usize>,
    ) {
        let span = span(hidden);
        let runs: Vec<usize> = super::shown_runs(&span).map(<[_]>::len).collect();
        assert_eq!(runs, expected);
    }

    #[rstest]
    #[case::hidden_point_splits_the_band(
        &[false, false, true, false, false],
        vec![vec![40.0, 60.0], vec![100.0, 120.0]],
    )]
    #[case::hidden_dot(&[true], vec![])]
    fn halo_geometry_excludes_hidden_points(
        #[case] hidden: &[bool],
        #[case] expected_paths: Vec<Vec<f32>>,
    ) {
        let mut points = span(hidden);
        for (_, position) in &mut points {
            position.x = 40.0 + 20.0 * position.x;
            position.y = 40.0;
        }
        let path = match points.as_slice() {
            [(key, position)] => VisiblePath::Dot(*key, *position),
            _ => VisiblePath::Spans(PolylineSpans::from_nested(vec![points])),
        };
        let mut harness = test_util::harness_builder().ui(|ui| {
            let halo = HaloStyle::new(&tpv_renderer::frame_style(15.0), 0.0);
            TrackLayers::paint_halo_path(ui, &path, halo, Color32::RED, |key| !key.hidden);
        });
        harness.run();
        let painted_paths: Vec<Vec<f32>> = harness
            .inner
            .output()
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Path(path) => Some(path.points.iter().map(|point| point.x).collect()),
                egui::Shape::Circle(circle) => Some(vec![circle.center.x]),
                _ => None,
            })
            .collect();
        assert_eq!(painted_paths, expected_paths);
    }

    fn default_line_key() -> LinePointKey {
        LinePointKey {
            ghost: false,
            quality: Color32::BLUE,
            bucket: 3,
            matched: DrawLayerMask::default(),
            hidden: false,
        }
    }

    /// A parked cluster with mixed fix quality or ghost state at sub-pixel distance:
    /// the key transition forces point retention, so the unified key paints
    /// a short span where reduction would otherwise collapse to a dot.
    #[rstest]
    #[case::quality_transition(LinePointKey { quality: Color32::YELLOW, ..default_line_key() })]
    #[case::ghost_transition(LinePointKey { ghost: true, ..default_line_key() })]
    fn sub_pixel_key_transition_yields_spans_not_dot(#[case] second_key: LinePointKey) {
        let rect = Rect {
            min: egui::pos2(0.0, 0.0),
            max: egui::pos2(100.0, 100.0),
        };
        let pts = vec![
            (default_line_key(), egui::pos2(10.0, 10.0)),
            (second_key, egui::pos2(10.2, 10.0)),
        ];
        let path = polyline::visible_path(pts.into_iter(), rect);
        assert!(matches!(path, VisiblePath::Spans(_)));
    }

    #[test]
    fn focus_scrim_dims_gently_and_is_lighter_in_light_mode() {
        // The scrim darkens in both themes (a dark rect). Both stay well
        // below opaque, and light mode is gentler since a dark scrim reads
        // heavier over a light map at equal opacity.
        let light = super::focus_scrim_alpha(false, 1.0);
        let dark = super::focus_scrim_alpha(true, 1.0);
        assert!(light < 128, "light scrim {light} should stay legible");
        assert!(dark < 128, "dark scrim {dark} should stay legible");
        assert!(
            light < dark,
            "light scrim {light} should be gentler than dark {dark}"
        );
    }

    #[test]
    fn focus_scrim_scales_with_progress() {
        assert_eq!(super::focus_scrim_alpha(false, 0.0), 0);
        // Clamped above 1.0 so the animation overshooting cannot exceed the peak.
        assert_eq!(
            super::focus_scrim_alpha(true, 2.0),
            super::focus_scrim_alpha(true, 1.0)
        );
    }

    /// The fixture's positions: a stretch east, the parked stretch, then a
    /// stretch east again.
    fn positions() -> Vec<(Latitude, Longitude)> {
        let mut longitude = FIRST_LONGITUDE_DEGREES;
        (0..FIX_COUNT)
            .map(|index| {
                let position = (Latitude::new(LATITUDE_DEGREES), Longitude::new(longitude));
                longitude += match PARKED.contains(&index) {
                    true => PARKED_STEP_DEGREES,
                    false => MOVING_STEP_DEGREES,
                };
                position
            })
            .collect()
    }

    fn a_track_with_a_dead_reckoned_stretch() -> LoadedTrack {
        let points: Vec<NavPoint> = positions()
            .into_iter()
            .enumerate()
            .map(|(index, (lat, lon))| {
                let seconds = i64::try_from(index).unwrap_or(i64::MAX);
                let tpv = TimePositionVelocity::builder()
                    .time(GpsTime::from_utc(
                        FIRST_FIX_TIME + SignedDuration::from_secs(seconds),
                    ))
                    .lat(lat)
                    .lon(lon)
                    .heading(Angle::new::<degree>(90.0))
                    .build();
                let mut point = NavPoint::new(tpv, None);
                if DEAD_RECKONED.contains(&index) {
                    point.navigation.position_provenance = Some(PositionProvenance::SdkSynthesized);
                }
                point
            })
            .collect();
        let mut track = gt_test_utils::loaded_track_with_points(points);
        let lod = track.placed_points().map(gt_track_builder::build_track_lod);
        if let Some(lod) = lod {
            track.lod = lod;
        }
        track
    }

    /// The viewports every case walks the fixture in: four map scales over the
    /// first fix, over the parked stretch, and over the last fix. At 2^22 px
    /// per world the walk covers a stored level while the moving stretches are
    /// spaced wide enough for icons to draw.
    fn viewports() -> Vec<MercTransform> {
        let positions = positions();
        let anchors = [
            positions.first().copied(),
            positions.get(PARKED.start + PARKED.len() / 2).copied(),
            positions.last().copied(),
        ];
        [
            2_f64.powi(19),
            2_f64.powi(22),
            2_f64.powi(25),
            2_f64.powi(30),
        ]
        .into_iter()
        .flat_map(|world_px| {
            anchors.into_iter().flatten().map(move |(lat, lon)| {
                MercTransform::for_test_view(world_px, lat, lon, MAP_RECT.center())
            })
        })
        .collect()
    }

    /// The prepared geometry of `track` as the walk leaves it, holding the LOD
    /// level that walk covered. [`TrackGeometry::chevrons_of`] reads that level
    /// and the track. The other fields are set for a track whose icons draw.
    fn geometry_of<'a>(
        track: &'a LoadedTrack,
        transform: &MercTransform,
        filter: &'a GlobalFilter,
    ) -> TrackGeometry<'a> {
        let placed = track.placed_points().unwrap_or_default();
        let cull = GeometryCull::new(transform, MAP_RECT.expand(CULL_MARGIN_PX), filter);
        TrackGeometry {
            fi: test_util::track0().fi,
            ti: test_util::track0().index,
            track,
            entry: TrackEntry::for_test(
                &[
                    TrackLayer::Trackline,
                    TrackLayer::RealFixes,
                    TrackLayer::GhostFixes,
                ],
                Some(TrackIconFade::PerFix),
                Some(TrackIconFade::PerFix),
            ),
            paint_trackline: true,
            need_blink: false,
            path: VisiblePath::OffScreen,
            highlighted_paths: Default::default(),
            walked_level_indices: transform::lod_points(track, placed, transform, cull)
                .walked_level_indices(),
        }
    }

    /// The chevrons of a walk over the track's LOD level: one per point
    /// the walk yields that the map draws hollow, without the points the
    /// query hides.
    fn chevrons_from_the_geometry_walk(
        track: &LoadedTrack,
        transform: &MercTransform,
        filter: &GlobalFilter,
        query_view: &TrackMatchView<'_>,
    ) -> Vec<(usize, ChevronFix)> {
        let placed = track.placed_points().unwrap_or_default();
        let cull = GeometryCull::new(transform, MAP_RECT.expand(CULL_MARGIN_PX), filter);
        transform::lod_points(track, placed, transform, cull)
            .filter_map(|(pi, point)| Some((pi, ChevronFix::for_fix(point.fix)?)))
            .filter(|&(pi, _)| !query_view.is_hidden(pi))
            .collect()
    }

    /// The fixes the viewport query hands the paint pass: those inside the map
    /// rect the icon pass culls against, in the reverse of fix order,
    /// since the R-tree yields its hits in the order its own nodes hold them.
    fn fixes_the_viewport_query_finds(
        track: &LoadedTrack,
        transform: &MercTransform,
    ) -> Vec<usize> {
        let query_rect = tpv_renderer::icon_cull_rect(MAP_RECT);
        let mut hits: Vec<usize> = track
            .placed_points()
            .unwrap_or_default()
            .iter()
            .enumerate()
            .filter(|(_, point)| query_rect.contains(transform.to_screen(point.merc())))
            .map(|(pi, _)| pi)
            .collect();
        hits.reverse();
        hits
    }

    /// The chevrons of `chevrons` drawn inside the map rect, keeping their
    /// order. Past the rect the two sources part: the walk yields the ends
    /// of a chunk it skips, and the viewport query reaches to the rect the
    /// icon pass culls against.
    fn inside_the_map_rect(
        chevrons: Vec<(usize, ChevronFix)>,
        track: &LoadedTrack,
        transform: &MercTransform,
    ) -> Vec<(usize, ChevronFix)> {
        let placed = track.placed_points().unwrap_or_default();
        chevrons
            .into_iter()
            .filter(|&(pi, _)| {
                placed
                    .get(pi)
                    .is_some_and(|point| MAP_RECT.contains(transform.to_screen(point.merc())))
            })
            .collect()
    }

    /// A window over the parked stretch, which starts and ends inside it.
    fn a_window_inside_the_parked_stretch() -> GlobalFilter {
        let second = |index: usize| {
            FIRST_FIX_TIME + SignedDuration::from_secs(i64::try_from(index).unwrap_or(i64::MAX))
        };
        GlobalFilter::default().with_time_bounds(
            Some(second(PARKED.start + 100)),
            Some(second(PARKED.end - 100)),
        )
    }

    /// A run that hides the first half of the dead-reckoned stretch.
    fn a_query_hiding_half_the_dead_reckoned_stretch() -> QueryMatches {
        let first_half = DEAD_RECKONED.start..DEAD_RECKONED.start + DEAD_RECKONED.len() / 2;
        QueryMatches {
            hidden: iter::once((test_util::track0(), Vec::from([first_half]))).collect(),
            ..QueryMatches::default()
        }
    }

    /// The chevrons the icon pass draws come from the fixes the viewport query
    /// found. These cases hold that source and the geometry walk to the same set
    /// of chevrons over the map rect.
    #[rstest]
    #[case::the_whole_recording(GlobalFilter::default(), QueryMatches::default())]
    #[case::a_time_window(a_window_inside_the_parked_stretch(), QueryMatches::default())]
    #[case::a_query_hiding_points(
        GlobalFilter::default(),
        a_query_hiding_half_the_dead_reckoned_stretch()
    )]
    fn the_icon_pass_draws_the_chevrons_the_geometry_walk_collected(
        #[case] filter: GlobalFilter,
        #[case] matches: QueryMatches,
    ) {
        let track = a_track_with_a_dead_reckoned_stretch();
        let query_view = TrackMatchView::for_track(Some(&matches), test_util::track0());
        let mut chevrons_drawn = 0_usize;
        let mut hits_the_level_drops = 0_usize;

        for transform in viewports() {
            let geometry = geometry_of(&track, &transform, &filter);
            let hits = fixes_the_viewport_query_finds(&track, &transform);
            hits_the_level_drops += hits
                .iter()
                .filter(|&&pi| !geometry.level_holds_the_fix_at(pi))
                .count();
            let from_the_viewport = inside_the_map_rect(
                geometry.chevrons_of(&hits, |pi| {
                    !query_view.is_hidden(pi)
                        && track.points.get(pi).is_some_and(|point| {
                            gt_filter::point_passes_time_filter(point.tpv.time().utc(), &filter)
                        })
                }),
                &track,
                &transform,
            );
            let from_the_walk = inside_the_map_rect(
                chevrons_from_the_geometry_walk(&track, &transform, &filter, &query_view),
                &track,
                &transform,
            );
            assert_eq!(
                from_the_viewport,
                from_the_walk,
                "at {} px per world",
                transform.px_per_merc()
            );
            chevrons_drawn += from_the_viewport.len();
        }

        assert!(chevrons_drawn > 0, "no viewport of the case drew a chevron");
        assert!(
            hits_the_level_drops > 0,
            "no viewport of the case held a fix the walked level drops"
        );
    }

    #[rstest]
    #[case::recorded_loss(SolutionState::NoFix, false)]
    #[case::positionless_fix(SolutionState::Fix, true)]
    #[case::positionless_loss(SolutionState::NoFix, true)]
    #[case::positionless_estimated(SolutionState::EstimatedOnly, true)]
    #[case::positionless_unknown(SolutionState::Unknown, true)]
    fn ghost_masking_excludes_navigation_estimates_and_keeps_coordinate_faults(
        #[case] state: SolutionState,
        #[case] positionless: bool,
    ) {
        let lat = Latitude::new(LATITUDE_DEGREES);
        let lon = Longitude::new(FIRST_LONGITUDE_DEGREES);
        let real_fix = NavPoint::new(
            TimePositionVelocity::builder()
                .time(GpsTime::from_utc(FIRST_FIX_TIME))
                .lat(lat)
                .lon(lon)
                .heading(Angle::new::<degree>(90.0))
                .build(),
            None,
        );
        let (latitude, longitude) = if positionless {
            (f64::NAN, f64::NAN)
        } else {
            (LATITUDE_DEGREES, FIRST_LONGITUDE_DEGREES)
        };
        let mut ghost_fix = NavPoint::new(
            TimePositionVelocity::builder()
                .time(GpsTime::from_utc(
                    FIRST_FIX_TIME + SignedDuration::from_secs(1),
                ))
                .lat(RecordedLatitude::from_degrees(latitude))
                .lon(RecordedLongitude::from_degrees(longitude))
                .build(),
            None,
        );
        ghost_fix.navigation.state = Some(state);
        let out_of_range_fix = NavPoint::new(
            TimePositionVelocity::builder()
                .time(GpsTime::from_utc(
                    FIRST_FIX_TIME + SignedDuration::from_secs(2),
                ))
                .lat(RecordedLatitude::from_degrees(95.0))
                .lon(lon)
                .heading(Angle::new::<degree>(90.0))
                .build(),
            None,
        );
        let ghost_with_heading = gt_types::fixtures::nav_point(
            FIRST_FIX_TIME + SignedDuration::from_secs(3),
            lat,
            lon,
            FixKind::GhostWithoutSatellitesInFix,
        );
        let track = gt_test_utils::loaded_track_with_points(vec![
            real_fix,
            ghost_fix,
            out_of_range_fix,
            ghost_with_heading,
        ]);
        let transform =
            MercTransform::for_test_view(2_f64.powi(20), lat, lon, egui::pos2(400.0, 300.0));
        let filter = GlobalFilter::default();
        let hits = vec![0, 1, 2, 3];

        let mut geometry = geometry_of(&track, &transform, &filter);
        geometry.entry.set_ghost_fixes(true);
        let chevrons = geometry.chevrons_of(&hits, |_| true);
        assert_eq!(
            chevrons.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );

        geometry.entry.set_ghost_fixes(false);
        let chevrons = geometry.chevrons_of(&hits, |_| true);
        assert_eq!(chevrons, vec![(2, ChevronFix::CoordinateOutOfRange)]);

        // Soloing ghost fixes: TrackPoints is hidden (fade is None), ghost fixes is visible.
        geometry.entry.set_fade(None);
        geometry.entry.set_ghost_fixes(true);
        let chevrons = geometry.chevrons_of(&hits, |_| true);
        assert_eq!(
            chevrons.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            vec![1, 3]
        );

        geometry.entry.set_ghost_fixes(false);
        let chevrons = geometry.chevrons_of(&hits, |_| true);
        assert!(chevrons.is_empty());
    }

    #[rstest]
    #[case::loss(SolutionState::NoFix, None, Color32::from_rgb(219, 68, 55))]
    #[case::estimated(SolutionState::EstimatedOnly, None, Color32::from_rgb(165, 105, 210))]
    #[case::synthesized(
        SolutionState::Fix,
        Some(PositionProvenance::SdkSynthesized),
        Color32::from_rgb(66, 133, 244)
    )]
    fn navigation_estimates_with_headings_use_state_colors_and_ghost_layer_visibility(
        #[case] state: SolutionState,
        #[case] provenance: Option<PositionProvenance>,
        #[case] expected_color: Color32,
    ) {
        let lat = Latitude::new(LATITUDE_DEGREES);
        let mut lon = FIRST_LONGITUDE_DEGREES;
        let step_degrees = 0.005;
        let kinds = [
            FixKind::Measured,
            FixKind::GhostWithoutSatellitesInFix,
            FixKind::GhostWithoutSatellitesInFix,
            FixKind::Measured,
            FixKind::Measured,
            FixKind::GhostWithoutSatellitesInFix,
            FixKind::Measured,
        ];
        let points: Vec<NavPoint> = kinds
            .iter()
            .enumerate()
            .map(|(i, &kind)| {
                let time = FIRST_FIX_TIME + SignedDuration::from_secs(i as i64);
                let mut p = gt_types::fixtures::nav_point(time, lat, Longitude::new(lon), kind);
                if kind == FixKind::GhostWithoutSatellitesInFix {
                    p.navigation.state = Some(state);
                    p.navigation.used_count = Some(12);
                    p.navigation.position_provenance = provenance;
                }
                lon += step_degrees;
                p
            })
            .collect();
        let track = gt_test_utils::loaded_track_with_points(points);
        let transform = MercTransform::for_test_view(
            2_f64.powi(20),
            lat,
            Longitude::new(FIRST_LONGITUDE_DEGREES),
            MAP_RECT.center(),
        );
        let filter = GlobalFilter::default();
        let file = gt_test_utils::loaded_file_with_tracks(vec![track]);
        let files = [file];
        let vis = crate::tests::vis_all_visible();
        let mask = DisplayMask::default();
        let plan = MapFramePlan::compute_for_test(&files, &vis, &filter, mask, 15.0);
        let mut sat_label_scratch = LabelSelection::default();
        let mut sky_glyph_scratch = GlyphSelection::default();
        let mut endpoint_flags = PendingEndpointFlags::default();
        let mut reported_time_range: Option<TimeRange> = None;
        let highlight = MapHighlight::default();
        let resolved_highlight = highlight.resolve(plan.presence());
        let layers = TrackLayers::builder()
            .files(&files)
            .plan(&plan)
            .highlight(&resolved_highlight)
            .filter(&filter)
            .tpv_by_track(None)
            .new_file_boundary(0)
            .blink_alpha(0.0)
            .hover_fade_alpha(0.0)
            .match_reveal(0.0)
            .display_query_highlights(false)
            .sky_glyph_variant(SkyGlyphVariant::default())
            .sat_label_scratch(&mut sat_label_scratch)
            .sky_glyph_scratch(&mut sky_glyph_scratch)
            .endpoint_flags(&mut endpoint_flags)
            .drawn_time_range(&mut reported_time_range)
            .build();
        let style = tpv_renderer::frame_style(15.0);
        let mut drawn_time_range: Option<TimeRange> = None;
        let geometries = layers.prepare_track_geometries(
            TrackViewport::unclipped(MAP_RECT),
            &style,
            &transform,
            &mut drawn_time_range,
        );
        assert_eq!(geometries.len(), 1);
        let geo = &geometries[0];

        let VisiblePath::Spans(spans) = &geo.path else {
            panic!("expected spans path");
        };
        let mut ghost_flags: Vec<bool> =
            spans.iter().flatten().map(|&(key, _)| key.ghost).collect();
        ghost_flags.dedup();
        assert_eq!(ghost_flags, vec![false, true, false, true, false]);

        let stroke = Stroke::new(3.0, Color32::GREEN);
        let paint_shapes = |visibility| {
            let mut harness = test_util::harness_builder().ui(|ui| {
                super::paint_trackline_path(ui, &geo.path, stroke, None, visibility);
            });
            harness.run();
            harness
                .inner
                .output()
                .shapes
                .iter()
                .filter(|clipped| !matches!(clipped.shape, egui::Shape::Rect(_)))
                .map(|clipped| clipped.shape.clone())
                .collect::<Vec<_>>()
        };

        let hidden_ghost_shapes = paint_shapes(TracklineVisibility {
            solid: true,
            ghost: false,
        });
        assert_eq!(hidden_ghost_shapes.len(), 1);
        let has_estimate_color = |shapes: &[egui::Shape]| {
            shapes.iter().any(|shape| match shape {
                egui::Shape::LineSegment { stroke: s, .. } => s.color == expected_color,
                egui::Shape::Path(path) => {
                    path.stroke.color == egui::epaint::ColorMode::Solid(expected_color)
                }
                _ => false,
            })
        };
        assert!(!has_estimate_color(&hidden_ghost_shapes));

        let visible_shapes = paint_shapes(TracklineVisibility {
            solid: true,
            ghost: true,
        });
        assert!(has_estimate_color(&visible_shapes));

        let solo_ghost_shapes = paint_shapes(TracklineVisibility {
            solid: false,
            ghost: true,
        });
        assert!(!solo_ghost_shapes.is_empty());
        assert!(has_estimate_color(&solo_ghost_shapes));
        let has_track_color = |shapes: &[egui::Shape]| {
            shapes.iter().any(|shape| match shape {
                egui::Shape::LineSegment { stroke: s, .. } => s.color == stroke.color,
                egui::Shape::Path(path) => {
                    path.stroke.color == egui::epaint::ColorMode::Solid(stroke.color)
                }
                _ => false,
            })
        };
        assert!(!has_track_color(&solo_ghost_shapes));
    }

    #[test]
    fn hiding_ghost_fixes_suppresses_labels_on_ghost_anchors_and_keeps_recovery_labels() {
        let lat = Latitude::new(LATITUDE_DEGREES);
        let mut lon = FIRST_LONGITUDE_DEGREES;
        let step_degrees = 0.005;
        let kinds = [
            FixKind::GhostWithoutSatellitesInFix,
            FixKind::GhostWithoutHeading,
            FixKind::Measured,
            FixKind::Measured,
        ];
        let points: Vec<NavPoint> = kinds
            .iter()
            .enumerate()
            .map(|(i, &kind)| {
                let time = FIRST_FIX_TIME + SignedDuration::from_secs(i as i64);
                let p = gt_types::fixtures::nav_point(time, lat, Longitude::new(lon), kind);
                lon += step_degrees;
                p
            })
            .collect();
        let mut track = gt_test_utils::loaded_track_with_points(points);
        let Some(placed) = track.placed_points() else {
            panic!("missing placed points");
        };
        track.sat_label_anchors = gt_track_builder::build_sat_label_anchors(placed);

        let anchor_indices: Vec<usize> = track
            .sat_label_anchors
            .iter()
            .map(|a| a.point.as_usize())
            .collect();
        assert!(anchor_indices.contains(&0));
        assert!(anchor_indices.contains(&2));

        let transform = MercTransform::for_test_view(
            2_f64.powi(20),
            lat,
            Longitude::new(FIRST_LONGITUDE_DEGREES),
            MAP_RECT.center(),
        );
        let filter = GlobalFilter::default();
        let file = gt_test_utils::loaded_file_with_tracks(vec![track]);
        let files = [file];
        let vis = crate::tests::vis_all_visible();

        let mask = DisplayMask::default();
        let plan = MapFramePlan::compute_for_test(&files, &vis, &filter, mask, 15.0);
        let mut sat_label_scratch = LabelSelection::default();
        let mut sky_glyph_scratch = GlyphSelection::default();
        let mut endpoint_flags = PendingEndpointFlags::default();
        let mut reported_time_range: Option<TimeRange> = None;
        let highlight = MapHighlight::default();
        let resolved_highlight = highlight.resolve(plan.presence());
        let mut layers = TrackLayers::builder()
            .files(&files)
            .plan(&plan)
            .highlight(&resolved_highlight)
            .filter(&filter)
            .tpv_by_track(None)
            .new_file_boundary(0)
            .blink_alpha(0.0)
            .hover_fade_alpha(0.0)
            .match_reveal(0.0)
            .display_query_highlights(false)
            .sky_glyph_variant(SkyGlyphVariant::default())
            .sat_label_scratch(&mut sat_label_scratch)
            .sky_glyph_scratch(&mut sky_glyph_scratch)
            .endpoint_flags(&mut endpoint_flags)
            .drawn_time_range(&mut reported_time_range)
            .build();
        let style = tpv_renderer::frame_style(15.0);
        let mut drawn_time_range: Option<TimeRange> = None;
        let geometries = layers.prepare_track_geometries(
            TrackViewport::unclipped(MAP_RECT),
            &style,
            &transform,
            &mut drawn_time_range,
        );
        layers.select_sat_labels(&geometries, MAP_RECT, &transform, 15.0);
        let selected = layers
            .sat_label_scratch
            .selected()
            .first()
            .cloned()
            .unwrap_or_default();
        assert!(selected.contains(&0));
        assert!(selected.contains(&2));

        let mut mask_no_ghost = DisplayMask::default();
        mask_no_ghost.set_visible(DisplayCategory::GhostFixes, false);
        let plan_no_ghost =
            MapFramePlan::compute_for_test(&files, &vis, &filter, mask_no_ghost, 15.0);
        let mut sat_label_scratch = LabelSelection::default();
        let mut sky_glyph_scratch = GlyphSelection::default();
        let mut endpoint_flags = PendingEndpointFlags::default();
        let mut reported_time_range: Option<TimeRange> = None;
        let resolved_highlight = highlight.resolve(plan_no_ghost.presence());
        let mut layers_no_ghost = TrackLayers::builder()
            .files(&files)
            .plan(&plan_no_ghost)
            .highlight(&resolved_highlight)
            .filter(&filter)
            .tpv_by_track(None)
            .new_file_boundary(0)
            .blink_alpha(0.0)
            .hover_fade_alpha(0.0)
            .match_reveal(0.0)
            .display_query_highlights(false)
            .sky_glyph_variant(SkyGlyphVariant::default())
            .sat_label_scratch(&mut sat_label_scratch)
            .sky_glyph_scratch(&mut sky_glyph_scratch)
            .endpoint_flags(&mut endpoint_flags)
            .drawn_time_range(&mut reported_time_range)
            .build();
        let mut drawn_time_range: Option<TimeRange> = None;
        let geometries_no_ghost = layers_no_ghost.prepare_track_geometries(
            TrackViewport::unclipped(MAP_RECT),
            &style,
            &transform,
            &mut drawn_time_range,
        );
        layers_no_ghost.select_sat_labels(&geometries_no_ghost, MAP_RECT, &transform, 15.0);
        let selected_no_ghost = layers_no_ghost
            .sat_label_scratch
            .selected()
            .first()
            .cloned()
            .unwrap_or_default();
        assert!(!selected_no_ghost.contains(&0));
        assert!(selected_no_ghost.contains(&2));
    }

    /// The map rect every case frames the fixture in.
    const MAP_RECT: egui::Rect = egui::Rect {
        min: egui::pos2(0.0, 0.0),
        max: egui::pos2(800.0, 600.0),
    };

    const FIRST_FIX_TIME: Timestamp = Timestamp::UNIX_EPOCH;

    const FIX_COUNT: usize = 2_700;

    /// The fixes the receiver dead-reckoned, which the map draws as chevrons.
    const DEAD_RECKONED: Range<usize> = 100..2_600;

    /// The dead-reckoned fixes the receiver wrote while it stood still. A walk
    /// over the finest stored LOD level yields a handful of them: their
    /// spacing sits far below that level's tolerance.
    const PARKED: Range<usize> = 200..2_600;

    /// Longitude between consecutive fixes of the moving stretches, about 13 m
    /// at the fixture's latitude.
    const MOVING_STEP_DEGREES: f64 = 0.000_2;

    /// Longitude between consecutive fixes of the parked stretch, about 6 mm.
    const PARKED_STEP_DEGREES: f64 = 0.000_000_1;

    const LATITUDE_DEGREES: f64 = 55.0;

    const FIRST_LONGITUDE_DEGREES: f64 = 12.0;
}
