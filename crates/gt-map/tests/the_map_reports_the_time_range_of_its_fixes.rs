//! The time range the map reports for the fixes it drew, which the
//! application takes as the range the plot follows.

use std::ops::Range;

use gt_map::test_util::{self, CENTRE_FIX, MapScene};
use gt_types::{LoadedFile, TimeRange};
use gt_ui_types::{DisplayCategory, QueryMatches, TrackRanges};
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;

/// The fixes the query hides, at the end of the recording.
const HIDDEN_FIXES: Range<usize> = 25..test_util::WALKING_FIX_COUNT;

/// The time of the fix at `index` of a walking recording, a minute apart
/// from the first one.
fn fix_time(index: usize) -> Timestamp {
    test_util::epoch() + SignedDuration::from_mins(index as i64)
}

/// The map draws every fix of the recording it frames, and reports the time
/// range of those fixes.
#[test]
fn the_map_reports_the_time_range_of_the_fixes_it_drew() {
    let files = test_util::a_walking_recording();
    let map = MapScene::of(files).render();

    let range = map
        .drawn_time_range()
        .expect("the map reported the range of its fixes");
    assert_eq!(
        range,
        TimeRange::new(fix_time(0), fix_time(test_util::WALKING_FIX_COUNT - 1))
    );
}

/// The range covers the fixes inside the viewport, which are a part of the
/// recording when the camera sits over one end of it.
#[test]
fn the_map_reports_the_range_of_the_fixes_inside_its_viewport() {
    let files = test_util::a_walking_recording();
    let map = MapScene::of(files)
        .zoomed_to(18.0)
        .centred_on_fix(CENTRE_FIX)
        .render();

    let range = map
        .drawn_time_range()
        .expect("the map reported the range of its fixes");
    assert!(
        range.contains(fix_time(CENTRE_FIX)),
        "the range {range:?} leaves out the fix the camera sits over"
    );
    assert!(
        range.start > fix_time(0) && range.end < fix_time(test_util::WALKING_FIX_COUNT - 1),
        "the range {range:?} covers the whole recording"
    );
}

/// The range covers the fixes the filter keeps, which are fewer than the
/// fixes the recording holds.
#[test]
fn the_map_reports_the_range_of_the_fixes_the_filter_keeps() {
    let files = test_util::a_walking_recording();
    let map = MapScene::of(files)
        .draw_state(|state| state.filter = test_util::window_ending_at(CENTRE_FIX))
        .render();

    let range = map
        .drawn_time_range()
        .expect("the map reported the range of its fixes");
    assert_eq!(range.end, fix_time(CENTRE_FIX));
}

#[test]
fn a_map_without_a_recording_has_no_range_to_report() {
    let map = MapScene::of(Vec::new()).render();

    assert_eq!(map.drawn_time_range(), None);
}

/// The range covers the fixes the map draws as sky glyphs, which it does
/// when the track line and the fix icons are masked off.
#[rstest]
#[case::the_legacy_report(test_util::a_walking_recording_with_satellite_reports())]
#[case::the_satellite_evidence(test_util::a_walking_recording_with_satellite_evidence())]
fn the_map_reports_the_range_of_the_fixes_it_draws_as_sky_glyphs(#[case] files: Vec<LoadedFile>) {
    let map = MapScene::of(files)
        .draw_state(|state| {
            state
                .display_mask
                .set_visible(DisplayCategory::Tracks, false);
            state
                .display_mask
                .set_visible(DisplayCategory::TrackPoints, false);
            state
                .display_mask
                .set_visible(DisplayCategory::GhostFixes, false);
            state
                .display_mask
                .set_visible(DisplayCategory::SatelliteLabels, false);
        })
        .render();

    let range = map
        .drawn_time_range()
        .expect("the map reported the range of its fixes");
    assert_eq!(
        range,
        TimeRange::new(fix_time(0), fix_time(test_util::WALKING_FIX_COUNT - 1))
    );
}

/// The range leaves out the fixes the query hides, because the query takes
/// them off the map.
#[test]
fn the_map_leaves_the_fixes_the_query_hides_out_of_the_range_it_reports() {
    let files = test_util::a_walking_recording();
    let map = MapScene::of(files)
        .overlays(|overlays| {
            overlays.query_matches = Some(QueryMatches {
                hidden: TrackRanges::from_iter([(test_util::track0(), vec![HIDDEN_FIXES])]),
                ..QueryMatches::default()
            });
        })
        .render();

    let range = map
        .drawn_time_range()
        .expect("the map reported the range of its fixes");
    assert_eq!(range.end, fix_time(HIDDEN_FIXES.start - 1));
}
