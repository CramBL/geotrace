//! Fixtures for the gt-plot tests: the recordings they load, the sources
//! `show_track_plot` reads besides them, the harness that draws it once, and
//! the pointer and tooltip helpers a hover case drives it with.
//!
//! The integration test binaries reach it as `gt_plot::test_util`, through the
//! `test-util` feature gt-plot's dev-dependency on itself enables.

#![expect(
    clippy::expect_used,
    reason = "the fixtures are not covered by clippy's in-test relaxations"
)]

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::rc::Rc;

use chrono::{DateTime, TimeDelta, Utc};
use egui::accesskit::Role;
use egui::epaint::Shape;
use egui_phosphor::regular::EYE as ICON_EYE;
use egui_phosphor::regular::EYE_SLASH as ICON_EYE_SLASH;
use egui_plot::{PlotPoint, PlotTransform};
use gt_filter::GlobalFilter;
use gt_flare::{MarkedFlare, SolarFlare};
use gt_loaded_files::RecordingNames;
use gt_test_utils::{By, HarnessInteraction as _, NodeT as _, Queryable as _, TestHarness};
use gt_types::{Channel, FileIdx, LoadedFile, NavPoint, TrackIdx, TrackRef};
use gt_ui_types::{
    CalloutStore, ContextLines, GeomagneticSeries, JammingSeries, SnapErrorSeries, TecSeries,
    TrackDataVisibility,
};
use jiff::{SignedDuration, Timestamp};

use crate::plot_widget::{
    self, ArchiveOverlays, PlotFrameOutcome, PlotState, PlotViewRequest, TRACK_PLOT_ID_SALT,
};

pub fn at_second(offset: i64) -> DateTime<Utc> {
    DateTime::UNIX_EPOCH + TimeDelta::seconds(FIRST_FIX_SECS + offset)
}

/// The area a rendered frame is compared over: the whole plot, overlays
/// included.
pub fn plot_area() -> egui::Rect {
    egui::Rect::from_min_size(egui::Pos2::ZERO, PLOT_SIZE)
}

/// `count` fixes `step_secs` apart from the first fix.
pub fn fixes(count: usize, step_secs: i64) -> Vec<NavPoint> {
    gt_test_utils::fixtures::nav_points_from(at_second(0), count, step_secs)
}

/// A recording of one track over `points`, carrying `channels`. Its metadata
/// has the duration of the span its fixes cover, which is what the plot's
/// x-fit reads.
pub fn recording(points: Vec<NavPoint>, channels: Vec<Channel>) -> LoadedFile {
    let mut track = gt_test_utils::loaded_track_with_points(points);
    track.metadata.duration = track.metadata.time_range.duration();
    track.channels = channels;
    gt_test_utils::loaded_file_with_tracks(vec![track])
}

/// The one track of the one recording most scenes load.
pub fn track0() -> TrackRef {
    TrackRef::new(FileIdx::new(0), TrackIdx::new(0))
}

/// One archived X2.2 flare peaking `offset_secs` after the first fix, its
/// published begin 28 minutes before the peak and its end 23 minutes after.
pub fn flare_peaking_at(offset_secs: i64) -> MarkedFlare {
    let peak = Timestamp::from_second(FIRST_FIX_SECS + offset_secs).expect("a flare peak");
    MarkedFlare {
        flare: SolarFlare {
            id: format!("{peak}-FLR-001"),
            begin: peak
                .checked_sub(SignedDuration::from_mins(28))
                .expect("a flare begin"),
            peak,
            end: Some(
                peak.checked_add(SignedDuration::from_mins(23))
                    .expect("a flare end"),
            ),
            classification: "X2.2".parse().expect("a published class"),
            source_location: None,
            active_region: None,
        },
        receiver_side: None,
    }
}

/// Everything `show_track_plot` reads besides the recordings and the plot's
/// own state. The default is a plot no filter narrows, over recordings no
/// archive covers and none of which was snapped, with its x bounds free to
/// re-fit to the data.
#[derive(Default)]
pub struct PlotSources {
    pub filter: GlobalFilter,
    pub snap_error: SnapErrorSeries,
    pub jamming: JammingSeries,
    pub geomagnetic: GeomagneticSeries,
    pub tec: TecSeries,
    pub context_lines: ContextLines,
    pub solar_flares: Vec<MarkedFlare>,
    /// The x bounds map-to-plot sync pins the view to, in seconds since the
    /// Unix epoch. A pinned view no longer re-fits to the data.
    pub map_sync_x_range: Option<RangeInclusive<f64>>,
    /// The view request the plot applies on its next frame, the way the app
    /// passes a pending request to the plot. The plot frames the request and
    /// marks the target it carries.
    pub waiting_view: Option<PlotViewRequest>,
}

impl PlotSources {
    /// The x bounds of a view pinned to `view`, in seconds from the first fix.
    pub fn pinned_to_map_view(mut self, view: RangeInclusive<i64>) -> Self {
        let seconds = |offset: i64| at_second(offset).timestamp() as f64;
        self.map_sync_x_range = Some(seconds(*view.start())..=seconds(*view.end()));
        self
    }
}

/// A point of the plot: `offset_secs` after the first fix, at `y` on the
/// shared value axis.
#[derive(Clone, Copy)]
pub struct PlotPosition {
    pub offset_secs: f64,
    pub y: f64,
}

/// The plot's own state and the sources it draws under, so a test can move
/// either between two frames the way the app does.
pub struct DrawnPlotState {
    pub plot: PlotState,
    pub sources: PlotSources,
    pub files: Vec<LoadedFile>,
    pub visibility: TrackDataVisibility,
    /// The callouts the plot draws.
    pub callouts: CalloutStore,
    /// Whether the frames draw with motion.
    pub motion: bool,
    /// What the last frame did.
    pub last_outcome: Option<PlotFrameOutcome>,
}

/// A harness that has drawn the plot, and the id the plot stored the frame's
/// transform under.
pub struct DrawnPlot {
    pub harness: TestHarness<'static, DrawnPlotState>,
    plot_id: Rc<Cell<Option<egui::Id>>>,
}

/// Draw one frame of the plot over `files`, reading `sources`, with `plot` as
/// the plot's own state, in the dark theme.
pub fn drawn_plot(files: Vec<LoadedFile>, sources: PlotSources, plot: PlotState) -> DrawnPlot {
    drawn_plot_in_theme(files, sources, plot, egui::Theme::Dark)
}

/// [`drawn_plot`] under `theme`, for a case with a different colour in each
/// theme.
pub fn drawn_plot_in_theme(
    files: Vec<LoadedFile>,
    sources: PlotSources,
    mut plot: PlotState,
    theme: egui::Theme,
) -> DrawnPlot {
    let names = RecordingNames::default();
    let visibility = TrackDataVisibility::from_loaded(&files);
    plot.rebuild_all(&files);

    let plot_id = Rc::new(Cell::new(None));
    let written_plot_id = Rc::clone(&plot_id);
    let mut harness = TestHarness::builder()
        .size(PLOT_SIZE)
        .theme(theme == egui::Theme::Dark)
        .ui_state(
            move |ui, state: &mut DrawnPlotState| {
                if !state.motion {
                    ui.style_mut().animation_time = 0.0;
                }
                written_plot_id.set(Some(
                    ui.make_persistent_id(egui::IdSalt::new(TRACK_PLOT_ID_SALT)),
                ));
                state.last_outcome = Some(plot_widget::show_track_plot(
                    ui,
                    &state.files,
                    &names,
                    &state.visibility,
                    &state.sources.filter,
                    &state.callouts,
                    None,
                    None,
                    None,
                    state.sources.map_sync_x_range.clone(),
                    &state.sources.snap_error,
                    &state.sources.jamming,
                    &state.sources.geomagnetic,
                    &state.sources.tec,
                    ArchiveOverlays {
                        context_lines: &state.sources.context_lines,
                        solar_flares: &state.sources.solar_flares,
                    },
                    || state.sources.waiting_view.as_ref(),
                    &mut state.plot,
                ));
            },
            DrawnPlotState {
                plot,
                sources,
                files,
                visibility,
                callouts: CalloutStore::default(),
                motion: true,
                last_outcome: None,
            },
        );
    harness.run();
    DrawnPlot { harness, plot_id }
}

impl DrawnPlot {
    pub fn metric_chip_disabled(&self, label: &str) -> bool {
        self.harness
            .inner
            .get_by_label(label)
            .accesskit_node()
            .is_disabled()
    }

    pub fn state(&self) -> &PlotState {
        &self.harness.state().plot
    }

    pub fn state_mut(&mut self) -> &mut PlotState {
        &mut self.harness.state_mut().plot
    }

    /// The middle of the range of times the plot shows, in seconds since the
    /// Unix epoch.
    pub fn middle_of_the_visible_x_range(&self) -> f64 {
        let range = self
            .state()
            .visible_x_range()
            .expect("the plot shows a range");
        0.5 * (*range.start() + *range.end())
    }

    /// The distance between the middle of the range of times the plot shows
    /// and the middle of `range`, in seconds since the Unix epoch.
    pub fn distance_from_the_view_to_the_range(&self, range: &RangeInclusive<f64>) -> f64 {
        let middle_of_the_range = 0.5 * (*range.start() + *range.end());
        (self.middle_of_the_visible_x_range() - middle_of_the_range).abs()
    }

    /// Moves the map to `range`, draws a frame, and returns the distance
    /// between the middle of the range of times the plot shows and the
    /// middle of `range`, in seconds since the Unix epoch.
    pub fn distance_from_the_view_after_the_map_moved_to(
        &mut self,
        range: &RangeInclusive<f64>,
    ) -> f64 {
        self.sources_mut().map_sync_x_range = Some(range.clone());
        self.harness.inner.step();
        self.distance_from_the_view_to_the_range(range)
    }

    pub fn sources_mut(&mut self) -> &mut PlotSources {
        &mut self.harness.state_mut().sources
    }

    /// The callouts the plot draws.
    pub fn callouts_mut(&mut self) -> &mut CalloutStore {
        &mut self.harness.state_mut().callouts
    }

    /// Draw the frames without motion, which leaves every animation at the
    /// state it starts in.
    pub fn without_motion(&mut self) {
        self.harness.state_mut().motion = false;
        self.run();
    }

    pub fn run(&mut self) {
        self.harness.run();
    }

    /// What the plot mapped values to screen positions with on the frame it
    /// last drew.
    pub fn transform(&self) -> PlotTransform {
        let id = self.plot_id.get().expect("the plot drew once");
        egui_plot::PlotMemory::load(&self.harness.inner.ctx, id)
            .expect("the plot stored its transform")
            .transform()
    }

    pub fn screen_position(&self, at: PlotPosition) -> egui::Pos2 {
        self.transform().position_from_point(&PlotPoint::new(
            at_second(0).timestamp() as f64 + at.offset_secs,
            at.y,
        ))
    }

    pub fn hover(&mut self, target: egui::Pos2) {
        self.harness
            .inner
            .hover_at_and_settle(target, SETTLE_FRAMES);
    }

    pub fn click_show_hide_all(&mut self) {
        let icon = self.show_hide_all_icon();
        self.harness.inner.get_by_label(icon).click();
        self.run();
    }

    pub fn show_all(&mut self) {
        if self.show_hide_all_icon() == ICON_EYE {
            self.click_show_hide_all();
        }
    }

    pub fn show_all_then_hide_all(&mut self) {
        self.show_all();
        self.click_show_hide_all();
    }

    /// The tooltip under the pointer, its lines joined top to bottom. Empty
    /// while no label is drawn.
    pub fn hover_label(&self) -> String {
        self.harness
            .inner
            .label_texts_top_to_bottom(By::new().include_labels().role(Role::Label))
            .join("\n")
    }

    /// The icon on the show/hide-all button: the crossed-out eye while every
    /// series in scope is visible, the plain eye otherwise.
    pub fn show_hide_all_icon(&self) -> &'static str {
        if self.harness.inner.query_by_label(ICON_EYE_SLASH).is_some() {
            ICON_EYE_SLASH
        } else {
            ICON_EYE
        }
    }

    /// The open polylines the last frame painted, their vertices in plot
    /// coordinates. A line the plot cuts paints one polyline per stretch. The
    /// marker glyphs are closed polygons and are left out.
    pub fn painted_polylines(&self) -> Vec<Vec<PlotPoint>> {
        let transform = self.transform();
        self.painted_shapes()
            .iter()
            .filter_map(|shape| match shape {
                Shape::Path(path) if !path.closed => Some(
                    path.points
                        .iter()
                        .map(|&at| transform.value_from_position(at))
                        .collect(),
                ),
                _ => None,
            })
            .collect()
    }

    /// The texts the last frame painted, in paint order. A label query covers the widgets of
    /// a frame, and the plot paints its tick labels and its band row itself.
    pub fn painted_texts(&self) -> Vec<String> {
        self.painted_shapes()
            .iter()
            .filter_map(|shape| match shape {
                Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    /// The centres of the filled circles the last frame painted, in plot
    /// coordinates.
    pub fn painted_circle_centers(&self) -> Vec<PlotPoint> {
        let transform = self.transform();
        self.painted_shapes()
            .iter()
            .filter_map(|shape| match shape {
                Shape::Circle(circle) => Some(transform.value_from_position(circle.center)),
                _ => None,
            })
            .collect()
    }

    /// The rectangles the last frame stroked, in paint order.
    pub fn stroked_rects(&self) -> Vec<egui::Rect> {
        self.painted_shapes()
            .iter()
            .filter_map(|shape| match shape {
                Shape::Rect(rect) if rect.stroke.width > 0.0 => Some(rect.rect),
                _ => None,
            })
            .collect()
    }

    /// The button that dismisses the first callout the plot drew.
    pub fn callout_dismiss_button(&self) -> Option<egui::Rect> {
        self.state().callout_dismiss_rects().first().copied()
    }

    /// The badge of the first callout the plot drew.
    pub fn callout_badge(&self) -> Option<egui::Rect> {
        self.state().callout_badge_rects().first().copied()
    }

    /// The area the file legend took on the plot.
    pub fn file_legend_rect(&self) -> Option<egui::Rect> {
        self.state().file_legend_rect()
    }

    /// What the last frame did.
    pub fn last_outcome(&self) -> Option<PlotFrameOutcome> {
        self.harness.state().last_outcome
    }

    pub fn snapshot(&mut self, name: &str) {
        self.harness.snapshot_with_color_tolerance(name);
    }

    /// Every shape the last frame painted, in paint order, with the nested
    /// shape lists flattened out.
    fn painted_shapes(&self) -> Vec<Shape> {
        let mut flat = Vec::new();
        for clipped in &self.harness.inner.output().shapes {
            flatten_shape(&clipped.shape, &mut flat);
        }
        flat
    }
}

fn flatten_shape(shape: &Shape, flat: &mut Vec<Shape>) {
    match shape {
        Shape::Vec(shapes) => {
            for nested in shapes {
                flatten_shape(nested, flat);
            }
        }
        other => flat.push(other.clone()),
    }
}

/// 2024-01-15 12:00:00 UTC, the first fix of every recording the binaries
/// build.
pub const FIRST_FIX_SECS: i64 = 1_705_320_000;

/// Plot size in points. Wide enough that a chip row and a plot both lay out.
pub const PLOT_SIZE: egui::Vec2 = egui::vec2(700.0, 400.0);

/// Frames the pointer rests still for before the tooltip is read: egui opens a
/// tooltip once the pointer has stopped moving.
const SETTLE_FRAMES: usize = 3;
