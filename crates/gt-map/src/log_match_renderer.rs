//! The map's log matches: one hexagon per line a log's filters selected, at
//! the position the line was recorded at.
//!
//! The hexagon is the map's shape for a log event, and reads as nothing else:
//! halos, discs and rings belong to sky glyphs and query matches, and pins to
//! markers. Matches closer together than a glyph and a half collapse into one
//! hexagon, which carries a count once it stands for enough of them: zooming
//! in dissolves the clusters.
//!
//! Layers draw one after another, each layer's counts with its own hexagons,
//! so a hexagon of the layer above covers a glyph and its count together. Two
//! layers do overlap where they matched the same place: they are two filters,
//! and each keeps its own colour.
//!
//! The cursor picks the hexagon of the topmost layer it is on. That hexagon
//! lists its lines in a hover label and takes the highlight ring, and the log
//! viewer marks the rows of those same lines. Clicking it opens the log viewer
//! on that log, at the first of those lines.
//!
//! The global filter applies here as it does to the recorded track. Nothing
//! draws for a match whose entry falls outside the time window, or whose fix
//! sits on a track the filter rejects: such a match is left out of every
//! cluster's count, and the cursor finds nothing where it was recorded. The
//! side panel tree gates a match the same way, through the enablement of its
//! fix's file and track, and so it gates the ring at the viewer's hovered row.

use std::cell::RefCell;
use std::num::NonZeroUsize;

use egui::{Align2, Color32, FontId, Response, RichText, Ui, Vec2};
use gt_filter::GlobalFilter;
use gt_fmt::ELLIPSIS;
use gt_types::{FileIdx, LoadedFile, MercPoint, TrackIdx, TrackRef};
use gt_ui_types::log_matches::LogMatchScope;
use gt_ui_types::{
    LogMatch, LogMatchColor, LogMatchGlyph, LogMatchSource, LogMatches, LogMatchesRevision,
    LogRowPlacement,
};
use walkers::{MapMemory, Plugin, Projector};

use crate::collision_grid::{self, PaddedViewport};
use crate::hover_labels::{HoverLabelEntry, HoverLabelStack};
use crate::icon_mesh::{IconId, IconInstance, IconMeshBatch, IconMeshLibrary};
use crate::transform::MercTransform;
use crate::viewport::MapFramePlan;

pub(crate) struct CachedCluster {
    pub(crate) merc: MercPoint,
    pub(crate) entry_indices: Vec<usize>,
}

pub(crate) struct CachedLogClusters<'a> {
    pub(crate) spacing_merc: f64,
    pub(crate) layers: &'a [Vec<CachedCluster>],
}

/// Single-entry cache of log match clusters for the active zoom bucket,
/// reused across pan, hover, and idle frames.
#[derive(Default)]
pub(crate) struct LogMatchClusterCache {
    cached: Option<CachedClusterSet>,
    #[cfg(test)]
    rebuilds: usize,
}

impl LogMatchClusterCache {
    fn build(
        matches: &LogMatches,
        plan: &MapFramePlan<'_>,
        files: &[LoadedFile],
        filter: &GlobalFilter,
        zoom: f64,
        revision: LogMatchesRevision,
        zoom_bucket_bits: u64,
    ) -> CachedClusterSet {
        let spacing_merc = collision_grid::decimation_cell_merc(CLUSTER_SPACING_PX, zoom);
        let scope = LogMatchScope::from_prepared(files, filter, |track| {
            plan.prepared_track(track).map(|prepared| prepared.scope())
        });
        let mut drawn_matches: Vec<&LogMatch> = Vec::new();
        let layers = matches
            .layers()
            .iter()
            .map(|layer| {
                drawn_matches.clear();
                drawn_matches.extend(scope.matches(layer));
                collision_grid::cluster_all_positions(
                    drawn_matches.iter().map(|entry| entry.merc),
                    spacing_merc,
                )
                .into_iter()
                .map(|mut cluster| {
                    // Entries stay ascending because a layer's matches are in file order.
                    cluster.members.retain_mut(|member| {
                        let Some(entry) = drawn_matches.get(*member) else {
                            return false;
                        };
                        *member = entry.entry_index;
                        true
                    });
                    CachedCluster {
                        merc: cluster.merc,
                        entry_indices: cluster.members,
                    }
                })
                .collect()
            })
            .collect();
        CachedClusterSet {
            key: ClusterCacheKey::capture(revision, zoom_bucket_bits, *filter, files, plan),
            spacing_merc,
            layers,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.cached = None;
    }

    pub(crate) fn clusters_for(
        &mut self,
        matches: &LogMatches,
        plan: &MapFramePlan<'_>,
        files: &[LoadedFile],
        filter: &GlobalFilter,
        zoom: f64,
    ) -> CachedLogClusters<'_> {
        let revision = matches.revision();
        let zoom_bucket_bits = collision_grid::decimation_zoom(zoom).to_bits();
        if self.cached.as_ref().is_some_and(|entry| {
            !entry
                .key
                .matches(revision, zoom_bucket_bits, filter, files, plan)
        }) {
            self.cached = None;
        }
        let entry = self.cached.get_or_insert_with(|| {
            #[cfg(test)]
            {
                self.rebuilds += 1;
            }
            Self::build(
                matches,
                plan,
                files,
                filter,
                zoom,
                revision,
                zoom_bucket_bits,
            )
        });
        CachedLogClusters {
            spacing_merc: entry.spacing_merc,
            layers: &entry.layers,
        }
    }
}

/// Draws what the loaded logs' filters selected, above the track line and
/// below the markers.
#[derive(bon::Builder)]
pub(crate) struct LogMatchRenderer<'a, 'p> {
    matches: &'a LogMatches,
    plan: &'a MapFramePlan<'p>,

    /// The loaded files, resolving a match's fix to the track it was recorded
    /// on.
    files: &'a [LoadedFile],
    filter: &'a GlobalFilter,
    icon_meshes: Option<&'a IconMeshLibrary>,
    dark_mode: bool,

    /// Where the hexagon under the pointer puts its label, over the labels of
    /// the track line and the layers under it.
    hover_labels: &'a HoverLabelStack,

    /// Where the log viewer's hovered row was recorded, which the map rings
    /// while that row's track is in scope.
    hovered_row_placement: Option<LogRowPlacement>,

    /// Where the hexagon under the cursor is published for the viewer.
    hovered_glyph: &'a RefCell<Option<LogMatchGlyph>>,

    cluster_cache: &'a mut LogMatchClusterCache,
}

impl Plugin for LogMatchRenderer<'_, '_> {
    fn run(
        self: Box<Self>,
        ui: &mut Ui,
        response: &Response,
        projector: &Projector,
        map_memory: &MapMemory,
    ) {
        let transform = MercTransform::new(projector, map_memory, ui.max_rect().center());
        let mut hovered: Option<HoveredHexagon<'_>> = None;
        if !self.matches.is_empty() {
            let viewport = transform.viewport_merc_bounds(ui.max_rect());
            let outline = gt_ui_theme::LOG_HEXAGON_OUTLINE;
            let pointer = response.hovered().then(|| response.hover_pos()).flatten();

            let cached = self.cluster_cache.clusters_for(
                self.matches,
                self.plan,
                self.files,
                self.filter,
                map_memory.zoom(),
            );
            let visible_bounds = PaddedViewport::new(viewport, cached.spacing_merc);

            let mut batch = IconMeshBatch::gpu_when_available(ui, self.icon_meshes);
            let mut counted_clusters: Vec<(egui::Pos2, usize)> = Vec::new();
            for (layer, clusters) in self.matches.layers().iter().zip(cached.layers) {
                let fill = gt_ui_theme::log_match_color(layer.color, self.dark_mode);
                let shared = matches!(layer.color, LogMatchColor::LayerSlot { shared: true, .. });
                counted_clusters.clear();
                for cluster in clusters
                    .iter()
                    .filter(|cluster| visible_bounds.contains(cluster.merc))
                {
                    let center = transform.to_screen(cluster.merc);
                    let count = cluster.entry_indices.len();
                    let counted = count >= CLUSTER_COUNT_FROM;
                    let circumradius = if counted {
                        CLUSTER_CIRCUMRADIUS_PX
                    } else {
                        GLYPH_CIRCUMRADIUS_PX
                    };
                    // The last hit is the hexagon the cursor is on: a later layer
                    // draws over an earlier one.
                    if pointer.is_some_and(|pos| (pos - center).length() <= circumradius) {
                        hovered = Some(HoveredHexagon {
                            center,
                            circumradius,
                            source: &layer.log,
                            glyph: LogMatchGlyph {
                                log: layer.log.id,
                                color: layer.color,
                                entry_indices: cluster.entry_indices.clone(),
                            },
                        });
                    }
                    if shared {
                        batch.push(hexagon(
                            center,
                            circumradius * SHARED_COLOR_RING_SCALE,
                            HexagonTints {
                                fill: Color32::TRANSPARENT,
                                outline: fill,
                            },
                        ));
                    }
                    batch.push(hexagon(
                        center,
                        circumradius,
                        HexagonTints { fill, outline },
                    ));
                    if counted {
                        counted_clusters.push((center, count));
                    }
                }
                // The barrier flushes this layer's hexagons, so its counts draw
                // over them and under the next layer's.
                batch.barrier(ui.painter());
                for &(center, count) in &counted_clusters {
                    ui.painter().text(
                        center,
                        Align2::CENTER_CENTER,
                        count,
                        FontId::monospace(CLUSTER_COUNT_FONT_PX),
                        outline,
                    );
                }
            }
            batch.paint(ui.painter());
        }

        // The ring the app draws around a cross-highlighted element, here at
        // the position of the viewer's hovered row and around the hexagon
        // under the cursor. Log hover rings are the live-filter gold, keeping
        // the log layer's hover language in its reserved colour.
        let hover_ring = gt_ui_theme::LOG_LIVE_FILTER.resolve(self.dark_mode);
        if let Some(placement) = self.hovered_row_placement
            && self.plan.track_is_in_scope(placement.track)
        {
            draw_hover_ring(
                ui,
                transform.to_screen(placement.merc),
                GLYPH_CIRCUMRADIUS_PX,
                hover_ring,
            );
        }
        if let Some(hexagon) = hovered {
            draw_hover_ring(ui, hexagon.center, hexagon.circumradius, hover_ring);
            self.hover_labels
                .push(HoverLabelEntry::LogHexagon(LogHexagonLabel::of(
                    hexagon.source,
                    &hexagon.glyph.entry_indices,
                )));
            *self.hovered_glyph.borrow_mut() = Some(hexagon.glyph);
        }
    }
}

/// The lines the hexagon under the pointer stands for, as its label states
/// them: the log they were read out of, the first [`HOVER_LINE_CAP`] of them,
/// and how many are left.
pub(crate) struct LogHexagonLabel {
    log_name: Option<String>,
    lines: Vec<String>,
    lines_left_out: usize,
}

impl LogHexagonLabel {
    fn of(source: &LogMatchSource, entry_indices: &[usize]) -> Self {
        let parsed = &source.parsed;
        let lines_left_out = entry_indices.len().saturating_sub(HOVER_LINE_CAP);
        let Some(resolved) = parsed.chronology().resolved() else {
            return Self {
                log_name: source.display_name.clone(),
                lines: Vec::new(),
                lines_left_out,
            };
        };
        Self {
            log_name: source.display_name.clone(),
            lines: entry_indices
                .iter()
                .take(HOVER_LINE_CAP)
                .filter_map(|&entry_index| {
                    Some((
                        parsed.entries().get(entry_index)?,
                        resolved.eligible_time(entry_index)?.timestamp(),
                    ))
                })
                .map(|(entry, timestamp)| {
                    format!(
                        "{}  {}",
                        timestamp.strftime(HOVER_TIME_FORMAT),
                        gt_fmt::truncate_with_ellipsis(
                            parsed.message(entry),
                            HOVER_MESSAGE_MAX_CHARS
                        )
                    )
                })
                .collect(),
            lines_left_out,
        }
    }

    pub(crate) fn show(&self, ui: &mut Ui) {
        // One line per row: a message is already cut to a width the label
        // fits.
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        if let Some(log_name) = &self.log_name {
            ui.label(RichText::new(log_name).strong());
        }
        for line in &self.lines {
            ui.label(RichText::new(line).monospace());
        }
        if self.lines_left_out > 0 {
            ui.label(
                RichText::new(format!(
                    "{ELLIPSIS}and {} more {}",
                    self.lines_left_out,
                    gt_fmt::pluralize(self.lines_left_out, "line", "lines")
                ))
                .weak(),
            );
        }
    }
}

/// What a hexagon is painted with: the filter's colour inside, and the tone
/// separating it from the track line and the tiles.
#[derive(Clone, Copy)]
struct HexagonTints {
    fill: Color32,
    outline: Color32,
}

#[derive(Clone, PartialEq)]
struct ClusterCacheKey {
    matches_revision: LogMatchesRevision,
    zoom_bucket_bits: u64,
    filter: GlobalFilter,
    track_in_scope: Vec<Vec<bool>>,
}

impl ClusterCacheKey {
    fn capture(
        matches_revision: LogMatchesRevision,
        zoom_bucket_bits: u64,
        filter: GlobalFilter,
        files: &[LoadedFile],
        plan: &MapFramePlan<'_>,
    ) -> Self {
        let track_in_scope = files
            .iter()
            .enumerate()
            .map(|(fi, file)| {
                (0..file.tracks.len())
                    .map(|ti| {
                        plan.track_is_in_scope(TrackRef::new(FileIdx::new(fi), TrackIdx::new(ti)))
                    })
                    .collect()
            })
            .collect();
        Self {
            matches_revision,
            zoom_bucket_bits,
            filter,
            track_in_scope,
        }
    }

    fn matches(
        &self,
        matches_revision: LogMatchesRevision,
        zoom_bucket_bits: u64,
        filter: &GlobalFilter,
        files: &[LoadedFile],
        plan: &MapFramePlan<'_>,
    ) -> bool {
        self.matches_revision == matches_revision
            && self.zoom_bucket_bits == zoom_bucket_bits
            && self.filter == *filter
            && self.track_in_scope.len() == files.len()
            && self.track_in_scope.iter().zip(files).enumerate().all(
                |(fi, (cached_tracks, file))| {
                    cached_tracks.len() == file.tracks.len()
                        && cached_tracks.iter().enumerate().all(|(ti, &in_scope)| {
                            plan.track_is_in_scope(TrackRef::new(
                                FileIdx::new(fi),
                                TrackIdx::new(ti),
                            )) == in_scope
                        })
                },
            )
    }
}

struct CachedClusterSet {
    key: ClusterCacheKey,
    spacing_merc: f64,
    layers: Vec<Vec<CachedCluster>>,
}

/// The hexagon the cursor is on, once every layer has drawn.
struct HoveredHexagon<'a> {
    center: egui::Pos2,
    circumradius: f32,
    source: &'a LogMatchSource,
    glyph: LogMatchGlyph,
}

/// The cross-highlight ring around a glyph the viewer or the cursor points at.
fn draw_hover_ring(ui: &Ui, center: egui::Pos2, circumradius: f32, color: Color32) {
    ui.painter().circle_stroke(
        center,
        circumradius + HOVER_RING_GAP_PX,
        egui::Stroke::new(HOVER_RING_STROKE_WIDTH_PX, color),
    );
}

/// One hexagon of `circumradius`.
fn hexagon(center: egui::Pos2, circumradius: f32, tints: HexagonTints) -> IconInstance {
    IconInstance {
        icon: IconId::Hexagon,
        center,
        half_extents: Vec2::splat(circumradius / ASSET_CIRCUMRADIUS_FRACTION),
        direction: None,
        tints: [tints.fill, tints.outline, Color32::WHITE],
    }
}

/// Circumradius of one match's hexagon, comparable to the fix dot it sits on.
const GLYPH_CIRCUMRADIUS_PX: f32 = 8.0;

/// Gap between a glyph's circumradius and the cross-highlight ring around it,
/// so the ring encloses the glyph.
const HOVER_RING_GAP_PX: f32 = 5.0;

/// Stroke width of the cross-highlight ring.
const HOVER_RING_STROKE_WIDTH_PX: f32 = 3.0;

/// Circumradius of a cluster's hexagon, which carries a count.
const CLUSTER_CIRCUMRADIUS_PX: f32 = 11.0;

/// The share of an instance's half extent the hexagon asset's circumradius
/// takes, the rest being the room its outline needs (see `hexagon.svg`).
const ASSET_CIRCUMRADIUS_FRACTION: f32 = 0.925;

/// Screen distance under which two matches of one filter collapse into a
/// single hexagon: a glyph and a half across. Collapsing leaves the surviving
/// hexagons of a filter at least this far apart, so they never cover each
/// other's count.
const CLUSTER_SPACING_PX: f32 = 3.0 * GLYPH_CIRCUMRADIUS_PX;

/// Matches a cluster must stand for before it draws larger and states its
/// count. Below it the cluster is a plain glyph: a count of "2" says less than
/// the hexagon already does.
const CLUSTER_COUNT_FROM: usize = 5;

/// Height of the count inside a cluster's hexagon.
const CLUSTER_COUNT_FONT_PX: f32 = 11.0;

/// How far outside the glyph the ring around a shared colour sits. Two filters
/// handed the same colour still read as two: one of them is ringed.
const SHARED_COLOR_RING_SCALE: f32 = 1.35;

/// Lines the hover label writes out before it states how many are left.
const HOVER_LINE_CAP: usize = 5;

/// Characters of a message the hover label shows: one long line must not
/// stretch the label across the map.
const HOVER_MESSAGE_MAX_CHARS: NonZeroUsize = match NonZeroUsize::new(64) {
    Some(chars) => chars,
    None => NonZeroUsize::MIN,
};

/// How the hover label writes a line's moment, as the map's other hover
/// labels write a fix's.
const HOVER_TIME_FORMAT: &str = "%H:%M:%S";

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gt_filter::GlobalFilter;
    use gt_types::{FixRef, LoadedFile, PointIdx};
    use gt_ui_types::{
        DisplayMask, LoadedLogId, LogMatch, LogMatchColor, LogMatchLayer, LogMatchSource,
        LogMatches, TrackDataVisibility,
    };
    use jiff::SignedDuration;

    use super::LogMatchClusterCache;
    use crate::test_util;
    use crate::viewport::MapFramePlan;

    fn matches_over(files: &[LoadedFile]) -> LogMatches {
        let start = test_util::epoch();
        let placed = files[0].tracks[0].placed_points().unwrap();
        let count = placed.len();
        let text: String = (0..count)
            .map(|index| {
                let time = start + SignedDuration::from_mins(index as i64);
                format!(
                    "{} navsyncd[770]: line {index}\n",
                    time.strftime("%Y-%m-%d %H:%M:%S")
                )
            })
            .collect();
        let parsed = Arc::new(gt_logfile::parse_log(text.into(), start).unwrap());
        let source = LogMatchSource {
            id: LoadedLogId::new(1),
            parsed,
            display_name: None,
        };
        let matches: Vec<LogMatch> = (0..count)
            .map(|index| LogMatch {
                merc: placed.get(index).unwrap().merc(),
                entry_index: index,
                fix: FixRef::new(test_util::track0(), PointIdx::new(index)),
            })
            .collect();
        LogMatches::from_layers(vec![LogMatchLayer {
            color: LogMatchColor::LiveFilter,
            log: source,
            matches,
        }])
    }

    #[test]
    fn cluster_cache_reuses_within_zoom_bucket_evicts_single_entry_and_invalidates_every_key_field()
    {
        let files = test_util::a_recording_of(12, 0.001);
        let matches = matches_over(&files);
        let visibility = TrackDataVisibility::from_loaded(&files);
        let filter = GlobalFilter::default();
        let mask = DisplayMask::default();
        let mut cache = LogMatchClusterCache::default();

        let plan_a = MapFramePlan::compute_for_test(&files, &visibility, &filter, mask, 15.0);
        let count_a: usize = cache
            .clusters_for(&matches, &plan_a, &files, &filter, 15.0)
            .layers
            .iter()
            .map(Vec::len)
            .sum();
        assert!(count_a > 0);
        assert_eq!(cache.rebuilds, 1);

        let plan_b = MapFramePlan::compute_for_test(&files, &visibility, &filter, mask, 15.1);
        let count_b: usize = cache
            .clusters_for(&matches, &plan_b, &files, &filter, 15.1)
            .layers
            .iter()
            .map(Vec::len)
            .sum();
        assert_eq!(count_b, count_a);
        assert_eq!(cache.rebuilds, 1);

        let plan_zoom_out =
            MapFramePlan::compute_for_test(&files, &visibility, &filter, mask, 14.0);
        let _ = cache.clusters_for(&matches, &plan_zoom_out, &files, &filter, 14.0);
        assert_eq!(cache.rebuilds, 2);
        let _ = cache.clusters_for(&matches, &plan_a, &files, &filter, 15.0);
        assert_eq!(cache.rebuilds, 3);

        let rebuilt_matches = LogMatches::from_layers(matches.layers().to_vec());
        let _ = cache.clusters_for(&rebuilt_matches, &plan_a, &files, &filter, 15.0);
        assert_eq!(cache.rebuilds, 4);

        let narrow_filter = GlobalFilter::default().with_time_bounds(
            Some(test_util::epoch() + SignedDuration::from_mins(6)),
            None,
        );
        let narrow_plan =
            MapFramePlan::compute_for_test(&files, &visibility, &narrow_filter, mask, 15.0);
        let narrow_members: usize = cache
            .clusters_for(&rebuilt_matches, &narrow_plan, &files, &narrow_filter, 15.0)
            .layers
            .iter()
            .flatten()
            .map(|cluster| cluster.entry_indices.len())
            .sum();
        assert_eq!(narrow_members, 6);
        assert_eq!(cache.rebuilds, 5);

        let mut hidden_visibility = visibility.clone();
        hidden_visibility.files[0].tracks[0].enabled = false;
        let hidden_plan =
            MapFramePlan::compute_for_test(&files, &hidden_visibility, &narrow_filter, mask, 15.0);
        let hidden_clusters: usize = cache
            .clusters_for(&rebuilt_matches, &hidden_plan, &files, &narrow_filter, 15.0)
            .layers
            .iter()
            .map(Vec::len)
            .sum();
        assert_eq!(hidden_clusters, 0);
        assert_eq!(cache.rebuilds, 6);
    }
}
