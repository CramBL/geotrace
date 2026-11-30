//! The marker the plot draws at the point a view request points at.

use gt_plot::test_util::{self, PlotSources};
use gt_plot::{PlotState, PlotViewRequest, SeriesValue};
use gt_types::MetricKind;

/// The speed the fixtures' fixes report, in km/h.
const VELOCITY_KMH: f64 = 15.0;

#[test]
fn a_view_request_with_a_target_marks_the_point_on_the_canvas() {
    let target_time = test_util::at_second(5);
    let request = PlotViewRequest::new(
        [
            test_util::at_second(0).timestamp() as f64,
            test_util::at_second(10).timestamp() as f64,
        ],
        vec![MetricKind::Velocity],
        Vec::new(),
    )
    .expect("a view request")
    .with_target(SeriesValue {
        time: target_time,
        value: VELOCITY_KMH,
    });
    let mut plot = test_util::drawn_plot(
        vec![test_util::recording(test_util::fixes(3, 5), Vec::new())],
        PlotSources::default(),
        PlotState::default(),
    );
    plot.sources_mut().waiting_view = Some(request);
    // Two frames: the first applies the view request, the second draws the
    // marker at the point the request points at. The plot repaints while the
    // viewport settles, so the frames are stepped one at a time.
    plot.harness.inner.run_steps(2);

    let marked = plot.painted_circle_centers().into_iter().any(|point| {
        (point.x - target_time.timestamp() as f64).abs() < 0.001
            && (point.y - VELOCITY_KMH).abs() < 0.001
    });
    assert!(marked, "the plot marks the point the request points at");
}
