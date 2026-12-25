//! What the side panel tree and the global filter keep off the map's log-match
//! layer: the hexagons of a recording the filter rejects, those of a track the
//! user unchecked, the entries the time window hides, and the count the display
//! toggle states beside "Log matches".
//!
//! A log takes its positions from one recording: the tree and the global filter
//! keep or hide that recording's hexagons the way they keep or hide its fixes.
//! The log's own filter chips still select which lines match.

use chrono::Duration;
use gt_filter::GlobalFilter;
use gt_map::display_counts::{DisplayCounts, SuppliedCounts};
use gt_map::test_util::{self, MapScene, RenderedMap, WALKING_STEP_DEGREES};
use gt_types::{DataCategory, LoadedFile, PointIdx};
use gt_ui_types::{
    DisplayCategory, EventMarkerVisibility, GeneratedMarkerVisibility, LogMatchGlyph, LogMatches,
    TrackDataVisibility,
};
use jiff::SignedDuration;

/// The map every case drives: `files` framed with no filter active over the
/// settling frames, holding `matches`, with `filter` set after that.
///
/// The app narrows the window the same way, while the user is looking at the
/// track. The camera stays where those frames put it.
fn map_framed_on(files: &[LoadedFile], matches: LogMatches, filter: GlobalFilter) -> RenderedMap {
    let mut map = MapScene::of(files.to_vec())
        .draw_state(|state| state.log_matches = matches)
        .render();
    map.draw_state().filter = filter;
    map
}

/// What the map published about the hexagon the pointer was on.
struct PointedGlyphs {
    hovered: Option<LogMatchGlyph>,
    clicked: Option<LogMatchGlyph>,
}

/// Shapes one frame paints over `files` under `filter`, with `matches` handed
/// to the map, after the frames that framed the recording unfiltered.
///
/// A layer that must draw nothing shows up as a difference against the same
/// frame without it: the count is the whole frame's.
fn shapes_with(files: &[LoadedFile], filter: GlobalFilter, matches: LogMatches) -> usize {
    let mut map = map_framed_on(files, matches, filter);
    map.render_one_more_frame();
    map.shapes_painted()
}

/// Shapes one frame paints over `files` with its only track unchecked in the
/// tree, `matches` handed to the map, after the frames that framed the
/// recording with the track checked.
///
/// The app leaves a track unchecked the same way, while the user is looking
/// at the track: the camera stays where the earlier frames put it.
fn shapes_with_the_track_unchecked(files: &[LoadedFile], matches: LogMatches) -> usize {
    let mut map = map_framed_on(files, matches, GlobalFilter::default());
    *map.tree() = test_util::a_tree_with_every_track_unchecked(files);
    map.render_one_more_frame();
    map.shapes_painted()
}

/// Points at the hexagon sitting on the fix at `fix_index`, which the camera
/// is centred on, under `filter`, and clicks it.
///
/// The move and the click go in separate frames: egui reads a widget's hover
/// against the rect the previous frame laid out.
fn pointing_at_the_hexagon_on_fix(
    files: &[LoadedFile],
    fix_index: usize,
    filter: GlobalFilter,
    matches: LogMatches,
) -> PointedGlyphs {
    let target = test_util::viewport_center();
    let mut map = map_framed_on(files, matches, filter);
    map.draw_state().center_request = Some(test_util::fix_position(files, fix_index));
    map.move_pointer_to(target);
    map.render_one_more_frame();
    let hovered = map.hovered_log_glyph();
    map.click_at(target);
    map.finish_primary_click();
    PointedGlyphs {
        hovered,
        clicked: map.clicked_log_glyph(),
    }
}

/// A recording the filter rejects puts nothing on the map, and the hexagons of
/// the log anchored to it are part of that nothing: they sit on its fixes.
#[rstest::rstest]
#[case::the_time_window_is_disjoint_from_the_recording(GlobalFilter::default().with_time_bounds(
    Some(test_util::epoch() + Duration::hours(5)),
    None,
))]
#[case::the_recording_is_shorter_than_the_minimum_duration(
    GlobalFilter::default().with_minimum_duration(Some(SignedDuration::from_hours(5)))
)]
fn no_log_hexagon_is_drawn_for_a_recording_the_filter_rejects(#[case] filter: GlobalFilter) {
    let files = test_util::a_recording_of(FIX_COUNT, STANDING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);

    assert_eq!(
        shapes_with(
            &files,
            filter,
            test_util::matches_over(&files, &log, 0..FIX_COUNT)
        ),
        shapes_with(&files, filter, LogMatches::default()),
        "the hexagons of a filtered-out recording put ink on the map"
    );
}

/// A track unchecked in the side panel tree takes its line off the map, and
/// the hexagons of the log anchored to it go with the line.
#[test]
fn no_log_hexagon_is_drawn_for_a_track_unchecked_in_the_tree() {
    let files = test_util::a_recording_of(FIX_COUNT, STANDING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);

    assert_eq!(
        shapes_with_the_track_unchecked(
            &files,
            test_util::matches_over(&files, &log, 0..FIX_COUNT)
        ),
        shapes_with_the_track_unchecked(&files, LogMatches::default()),
        "the hexagons of an unchecked track put ink on the map"
    );
}

/// The time window ends the recorded track at the last fix it keeps, and the
/// hexagons of the entries logged after that end there too. The cursor finds
/// nothing where a hidden entry was recorded: the pointer only ever hits a
/// hexagon the map drew.
#[test]
fn no_log_hexagon_is_hovered_for_an_entry_the_time_window_hides() {
    /// Fixes of a recording walking east, each hexagon its own on screen.
    const WALKING_FIX_COUNT: usize = 4;

    /// The last fix the window keeps, two fixes before the one the pointer
    /// goes to.
    const LAST_KEPT: usize = 1;

    let files = test_util::a_recording_of(WALKING_FIX_COUNT, WALKING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);
    let matches = test_util::matches_over(&files, &log, 0..WALKING_FIX_COUNT);

    let pointed = pointing_at_the_hexagon_on_fix(
        &files,
        WALKING_FIX_COUNT - 1,
        test_util::window_ending_at(LAST_KEPT),
        matches,
    );

    assert_eq!(
        pointed.hovered, None,
        "a hexagon of an entry the time window hides took the pointer"
    );
}

/// A hexagon the filter removed is not under the cursor either: the map
/// publishes nothing for the log viewer to mark, and a click where the hexagon
/// was leaves the log viewer as it is.
#[rstest::rstest]
#[case::the_time_window_is_disjoint_from_the_recording(GlobalFilter::default().with_time_bounds(
    Some(test_util::epoch() + Duration::hours(5)),
    None,
))]
#[case::the_recording_is_shorter_than_the_minimum_duration(
    GlobalFilter::default().with_minimum_duration(Some(SignedDuration::from_hours(5)))
)]
fn no_log_hexagon_is_hovered_or_clicked_on_a_recording_the_filter_rejects(
    #[case] filter: GlobalFilter,
) {
    let files = test_util::a_recording_of(FIX_COUNT, STANDING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);
    let matches = test_util::matches_over(&files, &log, 0..FIX_COUNT);

    let pointed = pointing_at_the_hexagon_on_fix(&files, 0, filter, matches);

    assert_eq!(
        pointed.hovered, None,
        "a hexagon of a filtered-out recording took the pointer"
    );
    assert_eq!(
        pointed.clicked, None,
        "a click landed on a hexagon of a filtered-out recording"
    );
}

/// A cluster stands for the entries it collapsed, and an entry the time window
/// hides is not one of them: the hexagon lists and counts the rest.
#[test]
fn a_hexagon_stands_for_no_entry_the_time_window_hides() {
    /// Entries the window keeps, from the first to this fix.
    const LAST_KEPT: usize = 14;

    let files = test_util::a_recording_of(FIX_COUNT, STANDING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);
    let matches = test_util::matches_over(&files, &log, 0..FIX_COUNT);

    let pointed =
        pointing_at_the_hexagon_on_fix(&files, 0, test_util::window_ending_at(LAST_KEPT), matches);

    assert_eq!(
        pointed.hovered.map(|glyph| glyph.entry_indices),
        Some((0..=LAST_KEPT).collect()),
        "the hexagon stood for entries the time window hides"
    );
}

/// The count leaves out what the filter removed: the display toggle states how
/// many hexagons the map would draw.
#[rstest::rstest]
#[case::the_recording_is_shorter_than_the_minimum_duration(
    GlobalFilter::default().with_minimum_duration(Some(SignedDuration::from_hours(5))),
    0
)]
#[case::the_time_window_keeps_the_first_fifteen_entries(test_util::window_ending_at(14), 15)]
fn the_log_match_count_states_the_hexagons_the_filter_keeps(
    #[case] filter: GlobalFilter,
    #[case] expected: usize,
) {
    let files = test_util::a_recording_of(FIX_COUNT, STANDING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);
    let matches = test_util::matches_over(&files, &log, 0..FIX_COUNT);

    let counts = DisplayCounts::compute(
        &files,
        &TrackDataVisibility::from_loaded(&files),
        &filter,
        &EventMarkerVisibility::default(),
        &GeneratedMarkerVisibility::default(),
        None,
        SuppliedCounts {
            log_matches: Some(&matches),
            ..SuppliedCounts::default()
        },
    );

    assert_eq!(counts.get(DisplayCategory::LogMatches), expected);
}

/// The count follows the tree as well: the display toggle states how many
/// hexagons the map would draw, and an unchecked track draws none.
#[test]
fn the_log_match_count_leaves_out_a_track_unchecked_in_the_tree() {
    let files = test_util::a_recording_of(FIX_COUNT, STANDING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);
    let matches = test_util::matches_over(&files, &log, 0..FIX_COUNT);

    let counts = DisplayCounts::compute(
        &files,
        &test_util::a_tree_with_every_track_unchecked(&files),
        &GlobalFilter::default(),
        &EventMarkerVisibility::default(),
        &GeneratedMarkerVisibility::default(),
        None,
        SuppliedCounts {
            log_matches: Some(&matches),
            ..SuppliedCounts::default()
        },
    );

    assert_eq!(counts.get(DisplayCategory::LogMatches), 0);
}

/// This guards the oracle the cases above rely on: a recording the filter
/// keeps draws its hexagons, and the one under the cursor takes the pointer.
#[test]
fn a_log_hexagon_of_a_kept_recording_is_drawn() {
    let files = test_util::a_recording_of(FIX_COUNT, STANDING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);

    assert!(
        shapes_with(
            &files,
            GlobalFilter::default(),
            test_util::matches_over(&files, &log, 0..FIX_COUNT)
        ) > shapes_with(&files, GlobalFilter::default(), LogMatches::default()),
        "the hexagons of a kept recording put no ink on the map"
    );
}

/// The other half of that oracle: the pointer reaches the hexagon at the
/// centre of the viewport, and a click on it opens its log.
#[test]
fn a_log_hexagon_of_a_kept_recording_takes_the_pointer() {
    let files = test_util::a_recording_of(FIX_COUNT, STANDING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);
    let matches = test_util::matches_over(&files, &log, 0..FIX_COUNT);

    let pointed = pointing_at_the_hexagon_on_fix(&files, 0, GlobalFilter::default(), matches);

    assert_eq!(
        (pointed.hovered.is_some(), pointed.clicked.is_some()),
        (true, true),
        "the hexagon of a kept recording took neither the hover nor the click"
    );
}

/// Longitude between consecutive fixes of a recording made in one spot, about
/// 6 cm. Every hexagon over such a recording collapses into one cluster.
const STANDING_STEP_DEGREES: f64 = 0.000_001;

/// Fixes of the recording the cases draw, one a minute apart.
const FIX_COUNT: usize = 30;

#[rstest::rstest]
#[case::entry_inside_fix_outside(1, 29, true)]
#[case::entry_outside_fix_inside(29, 1, false)]
fn log_hexagon_uses_entry_time_when_track_lines_are_hidden(
    #[case] entry: usize,
    #[case] backing_fix: usize,
    #[case] present: bool,
) {
    let files = test_util::a_recording_of(FIX_COUNT, WALKING_STEP_DEGREES);
    let log = test_util::a_log_over(&files);
    let matches = test_util::matches_over(&files, &log, entry..entry + 1);
    let mut layer = matches.layers()[0].clone();
    layer.matches[0].fix.point = PointIdx::new(backing_fix);
    let matches = LogMatches::from_layers(vec![layer]);
    let mut map = map_framed_on(&files, matches, test_util::window_ending_at(14));
    map.tree().files[0].tracks[0].set_category_visible(DataCategory::Track, false);
    map.draw_state().center_request = Some(test_util::fix_position(&files, entry));
    let target = test_util::viewport_center();
    map.move_pointer_to(target);
    map.render_one_more_frame();
    assert_eq!(map.hovered_log_glyph().is_some(), present);
    map.click_at(target);
    map.finish_primary_click();
    assert_eq!(map.clicked_log_glyph().is_some(), present);
}
