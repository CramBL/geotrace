//! Per-fix checks, enclosing ranges, accepted runs and track-level time filtering.

use std::ops::Range;

use gt_filter::{GlobalFilter, TimeWindow};
use gt_test_utils::{FileParts, fixtures};
use gt_types::coordinates::{Latitude, Longitude};
use gt_types::time_types::GpsTime;
use gt_types::tpv::TimePositionVelocity;
use gt_types::{LoadedTrack, NavPoint, TimeRange};
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;

/// The instant every fix and every window below is placed relative to.
fn epoch() -> Timestamp {
    Timestamp::UNIX_EPOCH
}

/// The instant `seconds` after [`epoch`].
fn at(seconds: i64) -> Timestamp {
    epoch() + SignedDuration::from_secs(seconds)
}

/// One fix per entry of `times`, stamped in the order given and all at one
/// position, so only the timestamps distinguish them.
fn fixes_at(times: &[Timestamp]) -> Vec<NavPoint> {
    times
        .iter()
        .map(|&time| {
            let tpv = TimePositionVelocity::builder()
                .time(GpsTime::from_utc(time))
                .lat(Latitude::new(55.0))
                .lon(Longitude::new(12.0))
                .build();
            NavPoint::new(tpv, None)
        })
        .collect()
}

/// A filter whose only active condition is the time window.
fn window(start: Option<Timestamp>, end: Option<Timestamp>) -> GlobalFilter {
    GlobalFilter::default().with_time_bounds(start, end)
}

/// A track over `fixes`, carrying the metadata time range the track builder
/// computes for them: the span from the earliest fix to the latest one.
fn track_over(fixes: Vec<NavPoint>) -> LoadedTrack {
    let mut track = gt_test_utils::loaded_track_with_points(fixes);
    let times = || track.points.iter().map(|p| p.tpv.time().utc());
    if let Some(first) = times().next() {
        let time_range = TimeRange::spanning(first, times());
        track.metadata.time_range = time_range;
        track.metadata.duration = time_range.duration();
    }
    track
}

/// Whether the per-point predicate keeps the fix at `index`.
fn fix_passes(fixes: &[NavPoint], index: usize, filter: &GlobalFilter) -> bool {
    fixes
        .get(index)
        .is_some_and(|fix| gt_filter::point_passes_time_filter(fix.tpv.time().utc(), filter))
}

/// On time-ordered fixes the range covers exactly the fixes the per-point
/// predicate keeps: the query evaluator, which slices by the range, and the
/// map, which reads the range's ends, take the fixes the map draws.
#[test]
fn the_filtered_range_agrees_with_the_point_predicate_on_time_ordered_fixes() {
    let fixes = fixes_at(&(0..8).map(at).collect::<Vec<_>>());
    let filters = [
        GlobalFilter::default(),
        window(Some(at(2)), None),
        window(None, Some(at(5))),
        window(Some(at(2)), Some(at(5))),
        window(None, Some(at(0) - SignedDuration::from_hours(1))),
        window(Some(at(7) + SignedDuration::from_hours(1)), None),
        window(Some(at(5)), Some(at(2))),
        window(
            Some(at(2) + SignedDuration::from_millis(200)),
            Some(at(2) + SignedDuration::from_millis(800)),
        ),
    ];

    for filter in filters {
        let range = gt_filter::time_filtered_range(&fixes, &filter);
        for index in 0..fixes.len() {
            assert_eq!(
                range.contains(&index),
                fix_passes(&fixes, index, &filter),
                "fix {index} under {filter:?}"
            );
        }
    }
}

#[test]
fn the_enclosing_range_includes_the_gap_between_accepted_fix_runs() {
    let track = track_over(fixes_at(&[at(4), at(10), at(1)]));
    let filter = window(None, Some(at(5)));
    let runs = filter
        .time_window()
        .fix_ranges(&track, 0..track.points.len());

    assert_eq!(gt_filter::time_filtered_range(&track.points, &filter), 0..3);
    assert_eq!(runs.collect::<Vec<_>>(), [0..1, 2..3]);
}

#[test]
fn an_accepted_fix_run_crosses_adjacent_point_chunks() {
    let points = fixtures::nav_points_from(epoch(), 192, 1);
    let file = gt_test_utils::build_file("recording.gtd", &points, FileParts::default());
    let [track] = file.tracks.as_slice() else {
        panic!("expected one track");
    };
    let [first, second, ..] = track.lod.full_point_chunks() else {
        panic!("expected at least two point chunks");
    };
    let boundary = second.slots().start;
    assert_eq!(first.slots().end, boundary);
    let window = TimeWindow::Until(track.points[boundary + 1].tpv.time().utc());
    let mut runs = window.fix_ranges(track, boundary - 2..boundary + 3);

    assert_eq!(runs.next(), Some(boundary - 2..boundary + 2));
    assert_eq!(runs.next(), None);
}

#[rstest]
#[case::empty(1..1)]
#[case::past_track(1..4)]
fn an_invalid_selection_has_no_accepted_fix_runs(#[case] selection: Range<usize>) {
    let track = track_over(fixes_at(&[at(0), at(1), at(2)]));

    assert_eq!(TimeWindow::All.fix_ranges(&track, selection).next(), None);
}

#[test]
fn a_fix_before_a_backward_time_step_stays_outside_the_filtered_range() {
    let fixes = fixes_at(&[at(10), at(1)]);
    let filter = window(None, Some(at(5)));

    let range = gt_filter::time_filtered_range(&fixes, &filter);

    assert!(
        !range.contains(&0),
        "the fix at 10 s fails the window, and the range {range:?} keeps it"
    );
}

/// Both ends of the window are inclusive, down to the nanosecond the
/// timestamp stores, and the range form draws the same two boundaries.
#[test]
fn both_ends_of_the_window_include_a_fix_stamped_exactly_on_them() {
    let nanosecond = SignedDuration::from_nanos(1);
    let start = at(10);
    let end = at(20);
    let fixes = fixes_at(&[start - nanosecond, start, end, end + nanosecond]);
    let filter = window(Some(start), Some(end));

    let kept: Vec<bool> = (0..fixes.len())
        .map(|index| fix_passes(&fixes, index, &filter))
        .collect();

    assert_eq!(
        kept,
        vec![false, true, true, false],
        "the window's ends are inclusive, and one nanosecond outside is not"
    );
    assert_eq!(gt_filter::time_filtered_range(&fixes, &filter), 1..3);
}

/// A window of one instant keeps every fix stamped at that instant, however
/// many fixes share the timestamp.
#[test]
fn a_window_of_one_instant_keeps_every_fix_stamped_at_it() {
    let instant = at(1);
    let fixes = fixes_at(&[at(0), instant, instant, instant, at(2)]);
    let filter = window(Some(instant), Some(instant));

    let kept: Vec<bool> = (0..fixes.len())
        .map(|index| fix_passes(&fixes, index, &filter))
        .collect();

    assert_eq!(kept, vec![false, true, true, true, false]);
    assert_eq!(gt_filter::time_filtered_range(&fixes, &filter), 1..4);
}

/// An empty slice of fixes has no fix to select, whatever the window is.
#[test]
fn an_empty_track_yields_an_empty_filtered_range() {
    let filter = window(Some(at(10)), Some(at(20)));

    assert_eq!(gt_filter::time_filtered_range(&[], &filter), 0..0);
}

/// The track-level clause reads the metadata's time range alone, so a track
/// whose recording gap covers the whole window passes it while none of its
/// fixes does. The per-point gates decide what the map then draws.
#[test]
fn a_track_passes_a_window_that_its_recording_gap_covers_entirely() {
    let fixes = fixes_at(&[at(0), at(600)]);
    let track = track_over(fixes.clone());
    let filter = window(Some(at(200)), Some(at(400)));
    assert!(
        (0..fixes.len()).all(|index| !fix_passes(&fixes, index, &filter)),
        "the window is inside the gap, so it keeps no fix"
    );

    assert!(gt_filter::track_passes_filter(&track, &filter));
}

/// A window whose start is after its end excludes every instant: the
/// per-point predicate rejects every fix of the track. The track-level clause
/// must reject the track: it reads the same window.
#[test]
fn an_inverted_window_rejects_a_track_no_fix_of_which_it_keeps() {
    let fixes = fixes_at(&[at(0), at(30), at(60)]);
    let track = track_over(fixes.clone());
    let filter = window(Some(at(40)), Some(at(20)));
    assert!(
        (0..fixes.len()).all(|index| !fix_passes(&fixes, index, &filter)),
        "the inverted window keeps no fix: it selects no instant"
    );

    assert!(
        !gt_filter::track_passes_filter(&track, &filter),
        "the track passes a window that keeps none of its fixes"
    );
}

#[test]
fn enclosing_fix_range_agrees_with_time_filtered_range_on_chunked_and_unchunked_tracks() {
    let points = fixtures::nav_points_from(epoch(), 400, 1);
    let file = gt_test_utils::build_file("chunked.gtd", &points, FileParts::default());
    let [chunked] = file.tracks.as_slice() else {
        panic!("expected one chunked track");
    };
    assert!(chunked.lod.full_point_chunks().len() >= 3);
    let unchunked = track_over(points);
    assert!(unchunked.lod.full_point_chunks().is_empty());

    let filters = [
        GlobalFilter::default(),
        GlobalFilter::default().with_time_window(TimeWindow::Empty),
        window(Some(at(100)), Some(at(300))),
        window(Some(at(130)), Some(at(135))),
        window(Some(at(128)), Some(at(255))),
        window(Some(at(350)), None),
        window(None, Some(at(10))),
        window(Some(at(500)), Some(at(600))),
    ];
    for filter in filters {
        let expected = gt_filter::time_filtered_range(&chunked.points, &filter);
        assert_eq!(
            filter.time_window().enclosing_fix_range(chunked),
            expected,
            "chunked {filter:?}"
        );
        assert_eq!(
            filter.time_window().enclosing_fix_range(&unchunked),
            expected,
            "unchunked {filter:?}"
        );
    }
}

#[test]
fn enclosing_fix_range_handles_chunk_gap_and_backward_time_step() {
    // Build a single chunked track whose first chunk spans a gap [0..10] -> [200..317]
    // and whose later chunk steps backward into [50..200].
    let mut times: Vec<Timestamp> = (0..10).map(at).collect();
    times.extend((200..320).map(at));
    times.extend((50..200).map(at));
    let file =
        gt_test_utils::build_file("gap_backward.gtd", &fixes_at(&times), FileParts::default());
    let [track] = file.tracks.as_slice() else {
        panic!("expected one track");
    };
    assert!(track.lod.full_point_chunks().len() >= 2);

    // Window [55, 65] overlaps chunk 0's extent (0..=317) via its gap without
    // matching any fix in chunk 0, and matches fixes in the later chunk.
    let inside_later = window(Some(at(55)), Some(at(65)));
    assert_eq!(
        inside_later.time_window().enclosing_fix_range(track),
        gt_filter::time_filtered_range(&track.points, &inside_later)
    );

    // Window [20, 30] sits inside chunk 0's gap and matches no fix anywhere.
    let inside_gap = window(Some(at(20)), Some(at(30)));
    assert_eq!(inside_gap.time_window().enclosing_fix_range(track), 0..0);
}
