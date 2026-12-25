//! What the global filter keeps off the map: the snapped-track layer of a
//! recording the filter rejects, the snapped vertices and error whiskers its
//! time window hides, and the fixes a fit frames.

use std::iter;
use std::sync::Arc;

use chrono::Duration;
use gt_filter::GlobalFilter;
use gt_map::test_util::{self, CENTER_LON, MapScene, WALKING_STEP_DEGREES};
use gt_types::mercator::MercPoint;
use gt_types::{DataCategory, LoadedFile, PointIdx};
use gt_ui_types::{
    DisplayCategory, QueryMatches, SnappedSegment, SnappedTrackGeometry, SnappedTracks,
    WhiskerAnchor,
};
use jiff::SignedDuration;

/// Snapped road geometry for track 0: one polyline beside the recorded fixes
/// in `fixes`, one vertex per fix.
fn snapped_polyline_over(files: &[LoadedFile], fixes: std::ops::Range<usize>) -> SnappedTracks {
    let points: Vec<MercPoint> = test_util::drawn_positions(files)
        .get(fixes.clone())
        .unwrap_or_default()
        .iter()
        .map(|point| MercPoint {
            x: point.x,
            y: point.y + SNAPPED_OFFSET_MERC_Y,
        })
        .collect();
    let mut snapped = SnappedTracks::default();
    snapped.insert(
        test_util::track0(),
        Arc::new(SnappedTrackGeometry {
            segments: vec![SnappedSegment {
                points,
                recorded_points: fixes.map(PointIdx::new).collect(),
                edge_spans: Vec::new(),
            }],
            edges: Vec::new(),
            whiskers: Vec::new(),
        }),
    );
    snapped
}

/// Error whiskers for track 0: one per recorded fix in `fixes`, reaching from
/// the fix to a snapped position north of it.
fn whiskers_over(files: &[LoadedFile], fixes: std::ops::Range<usize>) -> SnappedTracks {
    let whiskers: Vec<WhiskerAnchor> = test_util::drawn_positions(files)
        .into_iter()
        .enumerate()
        .filter(|(index, _)| fixes.contains(index))
        .map(|(index, point)| WhiskerAnchor {
            point: PointIdx::new(index),
            snapped: MercPoint {
                x: point.x,
                y: point.y + SNAPPED_OFFSET_MERC_Y,
            },
        })
        .collect();
    let mut snapped = SnappedTracks::default();
    snapped.insert(
        test_util::track0(),
        Arc::new(SnappedTrackGeometry {
            segments: Vec::new(),
            edges: Vec::new(),
            whiskers,
        }),
    );
    snapped
}

/// Shapes one frame paints over the recordings in `files`, under `filter`,
/// with `snapped` handed to the map.
fn shapes_with(
    files: &[LoadedFile],
    filter: GlobalFilter,
    snapped: Option<SnappedTracks>,
) -> usize {
    MapScene::of(files.to_vec())
        .draw_state(|state| state.filter = filter)
        .overlays(|overlays| overlays.snapped_tracks = snapped)
        .render_one_frame()
        .shapes_painted()
}

/// A recording the filter rejects puts nothing on the map, and the road
/// geometry it was snapped to is part of that nothing: it is the same
/// recording, drawn beside itself.
#[rstest::rstest]
#[case::the_time_window_is_disjoint_from_the_recording(
    GlobalFilter::default().with_time_bounds(
        Some(test_util::epoch() + Duration::hours(5)),
        None,
    )
)]
#[case::the_recording_is_shorter_than_the_minimum_duration(
    GlobalFilter::default().with_minimum_duration(Some(SignedDuration::from_hours(5)))
)]
fn a_snapped_track_of_a_filtered_out_recording_is_not_drawn(#[case] filter: GlobalFilter) {
    let files = test_util::a_walking_recording();

    assert_eq!(
        shapes_with(&files, filter, Some(snapped_polyline_over(&files, 0..30))),
        shapes_with(&files, filter, None),
        "the snapped track of a filtered-out recording put ink on the map"
    );
}

/// The time window ends the recorded track at the last fix it keeps, and the
/// snapped track beside it ends there too: the map draws the same ink for the
/// whole snapped geometry as for the stretch the window keeps.
#[test]
fn a_snapped_track_is_not_drawn_past_the_end_of_the_time_window() {
    let files = test_util::a_walking_recording();
    let filter = test_util::window_ending_at(14);

    assert_eq!(
        shapes_with(&files, filter, Some(snapped_polyline_over(&files, 0..30))),
        shapes_with(&files, filter, Some(snapped_polyline_over(&files, 0..15))),
        "the snapped track was drawn past the end of the time window"
    );
}

/// An error whisker reaches from a recorded fix to where that fix was
/// snapped.
#[test]
fn an_error_whisker_of_a_fix_outside_the_time_window_is_not_drawn() {
    let files = test_util::a_recording_of(30, STANDING_STEP_DEGREES);
    let filter = test_util::window_ending_at(14);

    assert_eq!(
        shapes_with(&files, filter, Some(whiskers_over(&files, 0..30))),
        shapes_with(&files, filter, Some(whiskers_over(&files, 0..15))),
        "a whisker was drawn at a fix the time window hides"
    );
}

/// This guards the oracle the cases above rely on: a recording the filter
/// keeps still draws its snapped track.
#[test]
fn a_snapped_track_of_a_kept_recording_is_drawn() {
    let files = test_util::a_walking_recording();

    assert!(
        shapes_with(
            &files,
            GlobalFilter::default(),
            Some(snapped_polyline_over(&files, 0..30))
        ) > shapes_with(&files, GlobalFilter::default(), None),
        "the snapped track of a kept recording put no ink on the map"
    );
}

/// A fit frames the fixes the time window keeps: fix 4 is the last of them,
/// and fix 10 lies well outside it.
#[test]
fn a_fit_frames_the_fixes_inside_the_time_window() {
    let files = test_util::a_walking_recording();
    let map = MapScene::of(files)
        .draw_state(|state| state.filter = test_util::window_ending_at(4))
        .render_one_frame();

    let framed = map.framed().expect("the map has drawn a frame");
    assert!(
        framed.lon_max > CENTER_LON + 4.0 * WALKING_STEP_DEGREES
            && framed.lon_max < CENTER_LON + 10.0 * WALKING_STEP_DEGREES,
        "the fit framed up to {}° E, and the window ends at fix 4",
        framed.lon_max
    );
}

/// Longitude between consecutive fixes of a track recorded in one spot, about
/// 6 cm. A fit over such a track reaches the maximum zoom, which is where the
/// error whiskers draw.
const STANDING_STEP_DEGREES: f64 = 0.000_001;

/// Ten metres north in normalized Mercator at this latitude, offsetting the
/// snapped geometry so it is its own ink beside the recorded track.
const SNAPPED_OFFSET_MERC_Y: f64 = -1.5e-6;

#[rstest::rstest]
#[case::vertices(snapped_polyline_over)]
#[case::whiskers(whiskers_over)]
fn snapped_geometry_uses_query_visibility(
    #[case] geometry: fn(&[LoadedFile], std::ops::Range<usize>) -> SnappedTracks,
) {
    let files = test_util::a_recording_of(30, STANDING_STEP_DEGREES);
    let render = |snapped| {
        let mut query = QueryMatches::default();
        query
            .hidden
            .insert(test_util::track0(), iter::once(15..30).collect());
        MapScene::of(files.clone())
            .overlays(|overlays| {
                overlays.snapped_tracks = Some(snapped);
                overlays.query_matches = Some(query);
            })
            .render_one_frame()
            .shapes_painted()
    };
    assert_eq!(
        render(geometry(&files, 0..30)),
        render(geometry(&files, 0..15))
    );
}

#[rstest::rstest]
#[case::track_line(false, true)]
#[case::snapped_display(true, false)]
fn snapped_geometry_follows_its_tree_and_display_policy(
    #[case] show_line: bool,
    #[case] show_snapped: bool,
) {
    let files = test_util::a_walking_recording();
    let render = |snapped| {
        let mut map = MapScene::of(files.clone())
            .draw_state(|state| {
                state
                    .display_mask
                    .set_visible(DisplayCategory::SnappedTracks, show_snapped)
            })
            .overlays(|overlays| overlays.snapped_tracks = snapped)
            .render();
        map.tree().files[0].tracks[0].set_category_visible(DataCategory::Track, show_line);
        map.render_one_more_frame();
        map.shapes_painted()
    };
    assert_eq!(
        render(Some(snapped_polyline_over(&files, 0..30))),
        render(None)
    );
}

#[test]
fn unattributed_snapped_segments_remain_complete_inside_a_partial_time_window() {
    let files = test_util::a_walking_recording();
    let mut geometry = snapped_polyline_over(&files, 0..30)
        .get(test_util::track0())
        .unwrap()
        .as_ref()
        .clone();
    geometry.segments[0].recorded_points.clear();
    let mut attributed_geometry = geometry.clone();
    attributed_geometry.segments[0].recorded_points =
        vec![PointIdx::new(0); attributed_geometry.segments[0].points.len()];
    let mut snapped = SnappedTracks::default();
    snapped.insert(test_util::track0(), Arc::new(geometry));
    let mut attributed = SnappedTracks::default();
    attributed.insert(test_util::track0(), Arc::new(attributed_geometry));
    let filter = test_util::window_ending_at(14);
    assert_eq!(
        shapes_with(&files, filter, Some(snapped)),
        shapes_with(&files, filter, Some(attributed))
    );
}

#[test]
fn query_hidden_snapped_vertices_create_a_gap_in_painting_and_hover() {
    let files = test_util::a_walking_recording();
    let center = test_util::drawn_positions(&files)[0];
    let mut geometry = test_util::a_snapped_edge_at(center);
    let segment = &mut geometry.segments[0];
    let start = segment.points[0];
    let end = segment.points[1];
    segment.points = vec![
        start,
        MercPoint {
            x: center.x - (center.x - start.x) * 0.5,
            y: center.y,
        },
        MercPoint {
            x: center.x + (end.x - center.x) * 0.5,
            y: center.y,
        },
        end,
    ];
    segment.recorded_points = (0..4).map(PointIdx::new).collect();
    segment.edge_spans[0].end = 4;
    let mut snapped = SnappedTracks::default();
    snapped.insert(test_util::track0(), Arc::new(geometry));
    let mut map = MapScene::of(files.clone())
        .overlays(|overlays| overlays.snapped_tracks = Some(snapped))
        .hiding_the_fix_icons()
        .centred_on(test_util::fix_position(&files, 0))
        .render();
    map.move_pointer_to(test_util::viewport_center());
    map.render_one_more_frame();
    assert!(
        map.hover_label_texts()
            .iter()
            .any(|text| text.contains("H.C. Andersens Boulevard"))
    );
    let mut query = QueryMatches::default();
    query
        .hidden
        .insert(test_util::track0(), iter::once(1..3).collect());
    map.overlays().query_matches = Some(query);
    map.render_one_more_frame();
    map.render_one_more_frame();
    assert!(
        map.hover_label_texts()
            .iter()
            .all(|text| !text.contains("H.C. Andersens Boulevard"))
    );
}
