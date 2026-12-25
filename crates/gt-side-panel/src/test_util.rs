//! Fixtures for the filter panel's time range bar tests: the recordings they
//! load, the harness that draws the panel over them, and the readouts they
//! assert on.
//!
//! The panel lays out a heading, the bar under it, and a label of the window's
//! two ends, twice: once over the whole loaded time range, and once over the
//! active range when that range is far narrower than the whole.
//!
//! The integration test binaries reach it as `gt_side_panel::test_util`,
//! through the `test-util` feature gt-side-panel's dev-dependency on itself
//! enables.

#![expect(
    clippy::expect_used,
    reason = "the fixtures are not covered by clippy's in-test relaxations"
)]

use egui::accesskit::Role;
use gt_filter::GlobalFilter;
use gt_test_utils::{
    By, FileParts, HarnessInteraction as _, NodeT as _, Queryable as _, TestHarness,
};
use gt_types::{LoadedFile, NavPoint};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::Offset;

use crate::filter::{self, FilterPanelState, TRACK_INSET_PX};

/// The state the filter panel reads and writes.
pub struct PanelState {
    pub files: Vec<LoadedFile>,
    pub filter: GlobalFilter,
    pub panel: FilterPanelState,
}

pub fn utc(hour: i8, minute: i8, second: i8) -> Timestamp {
    Offset::UTC
        .to_timestamp(Date::constant(2026, 1, 1).at(hour, minute, second, 0))
        .expect("one instant on a day with no clock change")
}

/// A recording holding one track per entry of `tracks`, each of `count` fixes
/// one second apart from its own start.
///
/// Entries further apart than five minutes become tracks of their own, in the
/// order they are written here, not sorted into time order: segmentation
/// splits on a timestamp step of five minutes in either direction.
pub fn recording(name: &str, tracks: &[(Timestamp, usize)]) -> LoadedFile {
    let points: Vec<NavPoint> = tracks
        .iter()
        .flat_map(|(start, count)| gt_test_utils::fixtures::nav_points_from(*start, *count, 1))
        .collect();
    gt_test_utils::build_file(name, &points, FileParts::default())
}

pub fn harness(files: Vec<LoadedFile>) -> TestHarness<'static, PanelState> {
    let state = PanelState {
        files,
        filter: GlobalFilter::default(),
        panel: FilterPanelState::default(),
    };
    TestHarness::builder()
        .size(egui::vec2(320.0, 400.0))
        .ui_state(
            |ui, s: &mut PanelState| {
                let reset_requested =
                    filter::render_filter_panel(ui, &s.files, &mut s.filter, &mut s.panel);
                assert!(!reset_requested, "no test here clicks Reset filters");
            },
            state,
        )
}

/// The rectangles of the time range bars on screen, topmost first.
///
/// A bar reaches the accessibility tree under [`Role::Unknown`]: it allocates
/// its rectangle with a sense and leaves the widget info unset. Nothing else
/// the filter panel draws takes that role.
pub fn bar_rects(harness: &TestHarness<'static, PanelState>) -> Vec<egui::Rect> {
    let mut rects: Vec<egui::Rect> = harness
        .inner
        .query_all(By::new().role(Role::Unknown))
        .map(|node| node.rect())
        .collect();
    rects.sort_by(|a, b| a.top().total_cmp(&b.top()));
    rects
}

/// The text of the one label of the panel containing `needle`.
pub fn label_text(harness: &TestHarness<'static, PanelState>, needle: &str) -> String {
    harness
        .inner
        .get(By::new().label_contains(needle).include_labels())
        .accesskit_node()
        .value()
        .unwrap_or_default()
}

/// The texts of every label of the panel containing `needle`, topmost first.
pub fn label_texts(harness: &TestHarness<'static, PanelState>, needle: &str) -> Vec<String> {
    harness
        .inner
        .label_texts_top_to_bottom(By::new().label_contains(needle).include_labels())
}

/// A point on the bar `fraction` of the way along its track, which spans the
/// bar inset by [`TRACK_INSET_PX`] at either end.
pub fn point_on_track(bar: egui::Rect, fraction: f32) -> egui::Pos2 {
    let left = bar.left() + TRACK_INSET_PX;
    let width = bar.width() - 2.0 * TRACK_INSET_PX;
    egui::pos2(left + fraction * width, bar.center().y)
}

/// Fixes per track of the test recordings, at one fix per second.
pub const FIXES_PER_TRACK: usize = 60;
