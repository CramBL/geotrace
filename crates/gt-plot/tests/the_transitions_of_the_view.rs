//! The view of the plot follows a map range that moves on every frame, it
//! settles once the range holds, and a view request that lands during a
//! transition starts a transition of its own. A map range whose ends arrive
//! swapped spans the same times, and the view follows it as well.

use std::ops::RangeInclusive;

use gt_plot::test_util::{self, DrawnPlot, PlotSources};
use gt_plot::{PlotState, PlotViewRequest};
use gt_types::MetricKind;

/// The animation time of the frames of the test, above zero so that the
/// plot animates.
const ANIMATION_TIME_SECS: f32 = 0.5;

/// The distance the view of the plot may keep from the range of the map.
const SETTLED_TOLERANCE_SECS: f64 = 1.0;

fn a_plot_of_one_recording_with_the_motion_on() -> DrawnPlot {
    let plot = test_util::drawn_plot(
        vec![test_util::recording(test_util::fixes(20, 5), Vec::new())],
        PlotSources::default(),
        PlotState::default(),
    );
    plot.harness
        .inner
        .ctx
        .all_styles_mut(|style| style.animation_time = ANIMATION_TIME_SECS);
    plot
}

/// The range of the map, in seconds since the Unix epoch.
fn a_map_range(seconds: RangeInclusive<i64>) -> RangeInclusive<f64> {
    let to_seconds = |offset: i64| test_util::at_second(offset).timestamp() as f64;
    to_seconds(*seconds.start())..=to_seconds(*seconds.end())
}

#[test]
fn the_view_follows_a_map_range_that_moves_on_every_frame() {
    let mut plot = a_plot_of_one_recording_with_the_motion_on();

    let first_range = a_map_range(60..=66);
    let first_distance = plot.distance_from_the_view_after_the_map_moved_to(&first_range);
    assert!(
        first_distance > 0.0,
        "the view of the plot reached the range of the map on the first frame of the movement"
    );

    let second_range = a_map_range(61..=67);
    let second_distance = plot.distance_from_the_view_after_the_map_moved_to(&second_range);
    // The harness advances the frames by a quarter of a second, and the
    // shortest transition of the plot lasts longer than that.
    assert!(
        second_distance > 0.0,
        "the view of the plot reached the range of the map on the second frame of the movement"
    );
    assert!(
        second_distance <= first_distance,
        "the view of the plot moved away from the range of the map: the distance from it was {first_distance} seconds and is {second_distance} seconds"
    );

    let mut last_distance = second_distance;
    for frame in 2..10i64 {
        let range = a_map_range(60 + frame..=66 + frame);
        let distance = plot.distance_from_the_view_after_the_map_moved_to(&range);
        assert!(
            distance <= last_distance,
            "the view of the plot moved away from the range of the map: the distance from {range:?} was {last_distance} seconds and is {distance} seconds"
        );
        last_distance = distance;
    }

    assert!(
        last_distance < SETTLED_TOLERANCE_SECS,
        "the view of the plot stands {last_distance} seconds from the range of the map"
    );
}

#[test]
fn the_view_settles_when_the_map_range_holds() {
    let mut plot = a_plot_of_one_recording_with_the_motion_on();
    let range = a_map_range(30..=36);
    plot.sources_mut().map_sync_x_range = Some((*range.start(), *range.end()));
    plot.harness.inner.step();

    let mut settled = false;
    for _ in 0..30 {
        plot.harness.inner.step();
        settled |= plot.state_mut().take_viewport_settled();
    }

    assert!(settled, "the view of the plot never settled");
    let shown = plot
        .state()
        .visible_x_range()
        .expect("the plot shows a range");
    assert!(
        (*shown.start() - *range.start()).abs() < SETTLED_TOLERANCE_SECS
            && (*shown.end() - *range.end()).abs() < SETTLED_TOLERANCE_SECS,
        "the view of the plot settled at {shown:?} while the map held {range:?}"
    );
}

#[test]
fn a_view_request_that_lands_during_a_transition_starts_its_own_transition() {
    let mut plot = a_plot_of_one_recording_with_the_motion_on();

    let map_range = a_map_range(60..=66);
    plot.sources_mut().map_sync_x_range = Some((*map_range.start(), *map_range.end()));
    plot.harness.inner.step();
    plot.harness.inner.step();

    let request_range = a_map_range(0..=10);
    let request = PlotViewRequest::new(
        [*request_range.start(), *request_range.end()],
        vec![MetricKind::Velocity],
        Vec::new(),
    )
    .expect("a view request");

    let distance_before_the_request = plot.distance_from_the_view_to_the_range(&request_range);
    plot.sources_mut().waiting_view = Some(request);
    plot.harness.inner.step();
    assert!(
        plot.distance_from_the_view_to_the_range(&request_range) >= distance_before_the_request,
        "the view of the plot jumped to the range of the request instead of starting a transition toward it"
    );

    for _ in 0..8 {
        plot.harness.inner.step();
    }

    assert!(
        plot.distance_from_the_view_to_the_range(&request_range) < distance_before_the_request,
        "the view of the plot did not move toward the range of the request"
    );
}

/// The plot takes the map's range with its ends in order, so a range that
/// arrives with its ends swapped still moves the view to the times it spans.
#[test]
fn the_view_follows_a_map_range_whose_ends_arrive_swapped() {
    let mut plot = a_plot_of_one_recording_with_the_motion_on();
    let range = a_map_range(30..=36);
    plot.sources_mut().map_sync_x_range = Some((*range.end(), *range.start()));
    plot.harness.inner.step();

    let mut settled = false;
    for _ in 0..30 {
        plot.harness.inner.step();
        settled |= plot.state_mut().take_viewport_settled();
    }

    assert!(settled, "the view of the plot never settled");
    let shown = plot
        .state()
        .visible_x_range()
        .expect("the plot shows a range");
    assert!(
        (*shown.start() - *range.start()).abs() < SETTLED_TOLERANCE_SECS
            && (*shown.end() - *range.end()).abs() < SETTLED_TOLERANCE_SECS,
        "the view of the plot settled at {shown:?} while the map held {range:?}"
    );
}
