//! The callout the session tools leave on the plot, the box that frames the
//! value it marks, and the button that dismisses it.

use chrono::DateTime;
use gt_callout::layout::{FOCUS_BOX_PADDING_PX, MIN_FOCUS_BOX_PX};
use gt_plot::test_util::{self, PlotPosition, PlotSources};
use gt_plot::{PlotState, SeriesValue};
use gt_test_utils::HarnessInteraction as _;
use gt_types::{FileIdx, LoadedFile, MetricKind, TimeRange, TrackIdx, TrackRef};
use gt_ui_types::{CalloutBadge, CalloutLifetime, CalloutTarget};

/// The track of the recording the plot draws.
fn the_track() -> TrackRef {
    TrackRef::new(FileIdx::new(0), TrackIdx::new(0))
}

/// The recording the plot draws.
fn the_recording() -> LoadedFile {
    test_util::recording(test_util::fixes(3, 5), Vec::new())
}

/// The plot of one recording, with its first frame drawn.
fn the_plot() -> test_util::DrawnPlot {
    let mut plot = test_util::drawn_plot(
        vec![the_recording()],
        PlotSources::default(),
        PlotState::default(),
    );
    plot.run();
    plot
}

/// The value the velocity of the recording takes at `offset_secs` after its
/// first fix.
fn the_velocity(plot: &test_util::DrawnPlot, offset_secs: i64) -> Option<SeriesValue> {
    plot.state().resolve_metric_value(
        the_track(),
        MetricKind::Velocity,
        test_util::at_second(offset_secs),
    )
}

#[test]
fn a_callout_frames_the_value_it_marks_with_a_square_box() {
    let mut plot = the_plot();
    let value = the_velocity(&plot, 5).expect("the recording reports a velocity");
    plot.callouts_mut().add(
        CalloutTarget::PlotPoint {
            track: the_track(),
            series_value: value,
        },
        CalloutBadge::DismissOnly,
        CalloutLifetime::Persistent,
    );
    plot.run();

    let centre = plot.screen_position(PlotPosition {
        offset_secs: 5.0,
        y: value.value,
    });
    let boxes = plot.stroked_rects();
    assert!(
        boxes.iter().any(|rect| {
            (rect.width() - MIN_FOCUS_BOX_PX).abs() < 0.001
                && (rect.height() - MIN_FOCUS_BOX_PX).abs() < 0.001
                && (rect.center() - centre).length() < 1.0
        }),
        "no square box frames the value at {centre:?}: {boxes:?}"
    );
}

#[test]
fn a_callout_of_a_span_of_times_frames_the_span_it_marks() {
    let mut plot = the_plot();
    plot.callouts_mut().add(
        CalloutTarget::PlotRange {
            track: the_track(),
            time: TimeRange::new(test_util::at_second(0), test_util::at_second(5)),
        },
        CalloutBadge::DismissOnly,
        CalloutLifetime::Persistent,
    );
    plot.run();

    let start = plot.screen_position(PlotPosition {
        offset_secs: 0.0,
        y: 0.0,
    });
    let end = plot.screen_position(PlotPosition {
        offset_secs: 5.0,
        y: 0.0,
    });
    let boxes = plot.stroked_rects();
    assert!(
        boxes.iter().any(|rect| {
            (rect.min.x - (start.x - FOCUS_BOX_PADDING_PX)).abs() < 0.5
                && (rect.max.x - (end.x + FOCUS_BOX_PADDING_PX)).abs() < 0.5
                && rect.height() >= MIN_FOCUS_BOX_PX
        }),
        "no box frames the span from {start:?} to {end:?}: {boxes:?}"
    );
}

#[test]
fn snapshot_a_callout_on_the_plot() {
    let mut plot = the_plot();
    let value = the_velocity(&plot, 5).expect("the recording reports a velocity");
    plot.callouts_mut().add(
        CalloutTarget::PlotPoint {
            track: the_track(),
            series_value: value,
        },
        CalloutBadge::WithLabel(String::from("Velocity 15")),
        CalloutLifetime::Persistent,
    );
    plot.without_motion();

    plot.snapshot("callout_on_the_plot");
}

#[test]
fn a_click_on_the_button_of_a_callout_dismisses_it() {
    let mut plot = the_plot();
    let value = the_velocity(&plot, 5).expect("the recording reports a velocity");
    plot.callouts_mut().add(
        CalloutTarget::PlotPoint {
            track: the_track(),
            series_value: value,
        },
        CalloutBadge::WithLabel(String::from("Velocity 15")),
        CalloutLifetime::Persistent,
    );
    plot.run();

    let button = plot
        .callout_dismiss_button()
        .expect("the callout draws no button");
    plot.harness.inner.click_at(button.center());

    assert!(
        plot.last_outcome()
            .and_then(|outcome| outcome.dismissed_callout)
            .is_some(),
        "the click on the button dismissed no callout"
    );
}

#[test]
fn a_callout_whose_target_lies_outside_the_plot_draws_nothing() {
    let mut plot = the_plot();
    plot.callouts_mut().add(
        CalloutTarget::PlotPoint {
            track: the_track(),
            series_value: SeriesValue {
                time: test_util::at_second(500),
                value: 15.0,
            },
        },
        CalloutBadge::WithLabel(String::from("Far away")),
        CalloutLifetime::Persistent,
    );
    plot.run();

    assert!(
        plot.callout_dismiss_button().is_none(),
        "the callout outside the plot drew a button"
    );
}

#[test]
fn the_badge_of_a_callout_keeps_clear_of_the_file_legend() {
    let mut plot = test_util::drawn_plot(
        vec![the_recording(), the_recording()],
        PlotSources::default(),
        PlotState::default(),
    );
    plot.run();
    let legend = plot
        .file_legend_rect()
        .expect("the plot draws no file legend");
    let transform = plot.transform();
    let below_the_legend = transform.value_from_position(egui::Pos2::new(
        legend.left() + 20.0,
        legend.bottom() + 20.0,
    ));
    let under_the_legend = SeriesValue {
        time: DateTime::from_timestamp(below_the_legend.x as i64, 0).expect("a time in range"),
        value: below_the_legend.y,
    };
    plot.callouts_mut().add(
        CalloutTarget::PlotPoint {
            track: the_track(),
            series_value: under_the_legend,
        },
        CalloutBadge::WithLabel(String::from("Under the legend")),
        CalloutLifetime::Persistent,
    );
    plot.run();

    let badge = plot.callout_badge().expect("the callout draws no badge");
    assert!(
        !badge.intersects(legend),
        "the badge at {badge:?} covers the file legend at {legend:?}"
    );
}

#[test]
fn a_drag_that_starts_on_a_badge_leaves_the_view_where_it_is() {
    let mut plot = the_plot();
    let value = the_velocity(&plot, 5).expect("the recording reports a velocity");
    plot.callouts_mut().add(
        CalloutTarget::PlotPoint {
            track: the_track(),
            series_value: value,
        },
        CalloutBadge::WithLabel(String::from("Velocity 15")),
        CalloutLifetime::Persistent,
    );
    plot.run();

    let before = plot.state().visible_x_range();
    let badge = plot.callout_badge().expect("the callout draws no badge");
    plot.harness
        .inner
        .press_drag_release(badge.center(), egui::vec2(60.0, 0.0), 4);

    assert_eq!(
        before,
        plot.state().visible_x_range(),
        "the drag on the badge moved the view"
    );
}
