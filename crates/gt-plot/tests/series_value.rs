use gt_plot::test_util;
use gt_plot::{AnalysisConfig, PlotState, SeriesState, SeriesValue};
use gt_types::tpv::TimePositionVelocity;
use gt_types::{Channel, LoadedFile, MetricKind, NavPoint};
use uom::si::angle::degree;
use uom::si::f64::Angle;

fn plot_state_of(file: &LoadedFile) -> PlotState {
    let mut state = PlotState::default();
    state.integrate_file(
        0,
        gt_plot::prepare_file_series(file, AnalysisConfig::default()),
    );
    state
}

/// A scalar channel whose samples pair a second with a value.
fn scalar_channel(name: &str, samples: &[(i64, f64)]) -> Channel {
    Channel {
        name: name.to_owned(),
        unit: None,
        period: None,
        description: None,
        components: Vec::new(),
        times: samples
            .iter()
            .map(|(second, _)| test_util::at_second(*second))
            .collect(),
        boot_times: vec![None; samples.len()],
        values: samples.iter().map(|(_, value)| *value).collect(),
    }
}

/// A vector channel with one component column per given component.
fn vector_channel(name: &str, components: &[&str], samples: &[(i64, Vec<f64>)]) -> Channel {
    Channel {
        name: name.to_owned(),
        unit: None,
        period: None,
        description: None,
        components: components.iter().map(|label| (*label).to_owned()).collect(),
        times: samples
            .iter()
            .map(|(second, _)| test_util::at_second(*second))
            .collect(),
        boot_times: vec![None; samples.len()],
        values: samples.iter().flat_map(|(_, row)| row.clone()).collect(),
    }
}

#[test]
fn a_heading_interpolates_across_its_wrap() {
    let points = test_util::fixes(2, 10)
        .into_iter()
        .enumerate()
        .map(|(index, mut point)| {
            let heading = if index == 0 { 359.0 } else { 1.0 };
            point.tpv = TimePositionVelocity::builder()
                .time(point.tpv.time())
                .lat(point.tpv.lat())
                .lon(point.tpv.lon())
                .heading(Angle::new::<degree>(heading))
                .build();
            point
        })
        .collect();
    let state = plot_state_of(&test_util::recording(points, Vec::new()));

    assert_eq!(
        state.resolve_metric_value(
            test_util::track0(),
            MetricKind::HeadingDeg,
            test_util::at_second(5),
        ),
        Some(SeriesValue {
            time: test_util::at_second(5),
            value: 0.0,
        }),
        "the short arc around the circle"
    );
}

#[test]
fn a_channel_interpolates_its_value_at_a_moment() {
    let channel = scalar_channel("incline", &[(0, 1.0), (10, 3.0)]);
    let state = plot_state_of(&test_util::recording(
        test_util::fixes(2, 10),
        vec![channel],
    ));

    assert_eq!(
        state.resolve_channel_value(
            test_util::track0(),
            "incline",
            None,
            test_util::at_second(5),
        ),
        Some(SeriesValue {
            time: test_util::at_second(5),
            value: 2.0,
        })
    );
}

#[test]
fn a_channel_component_holds_its_own_value() {
    let channel = vector_channel("accel", &["x", "y", "z"], &[(0, vec![1.0, 0.0, 0.0])]);
    let state = plot_state_of(&test_util::recording(
        test_util::fixes(2, 10),
        vec![channel],
    ));

    assert_eq!(
        state.resolve_channel_value(
            test_util::track0(),
            "accel",
            Some("y"),
            test_util::at_second(0),
        ),
        Some(SeriesValue {
            time: test_util::at_second(0),
            value: 0.0,
        })
    );
}

#[test]
fn a_vector_channel_holds_the_norm_of_its_components() {
    let channel = vector_channel(
        "accel",
        &["x", "y", "z"],
        &[(0, vec![3.0, 4.0, 0.0]), (10, vec![3.0, 4.0, 0.0])],
    );
    let state = plot_state_of(&test_util::recording(
        test_util::fixes(2, 10),
        vec![channel],
    ));

    assert_eq!(
        state.resolve_channel_value(test_util::track0(), "accel", None, test_util::at_second(5),),
        Some(SeriesValue {
            time: test_util::at_second(5),
            value: 5.0,
        })
    );
}

#[test]
fn a_channel_with_its_own_period_interpolates_across_its_wrap() {
    let mut channel = scalar_channel("bearing", &[(0, 170.0), (10, 10.0)]);
    channel.period = Some(Angle::new::<degree>(180.0));
    let state = plot_state_of(&test_util::recording(
        test_util::fixes(2, 10),
        vec![channel],
    ));

    assert_eq!(
        state.resolve_channel_value(
            test_util::track0(),
            "bearing",
            None,
            test_util::at_second(5),
        ),
        Some(SeriesValue {
            time: test_util::at_second(5),
            value: 0.0,
        }),
        "the short arc around the period"
    );
}

#[test]
fn a_channel_whose_timestamps_step_back_never_interpolates_across_the_step() {
    let channel = scalar_channel("incline", &[(0, 1.0), (10, 2.0), (5, 4.0), (15, 5.0)]);
    let state = plot_state_of(&test_util::recording(
        test_util::fixes(2, 10),
        vec![channel],
    ));

    assert_eq!(
        state.resolve_channel_value(
            test_util::track0(),
            "incline",
            None,
            test_util::at_second(7),
        ),
        Some(SeriesValue {
            time: test_util::at_second(7),
            value: 4.2,
        }),
        "the later run holds the moment"
    );
}

#[test]
fn a_track_without_the_named_series_reports_the_series_absent() {
    let state = plot_state_of(&test_util::recording(test_util::fixes(2, 10), Vec::new()));

    assert_eq!(
        state.resolve_channel_state(test_util::track0(), "incline", None),
        SeriesState::SeriesAbsent,
        "the recording has no such channel"
    );
}

#[test]
fn a_metric_missing_from_the_track_reports_the_series_absent() {
    let state = plot_state_of(&test_util::recording(test_util::fixes(2, 10), Vec::new()));

    assert_eq!(
        state.resolve_metric_state(test_util::track0(), MetricKind::Jamming),
        SeriesState::SeriesAbsent,
        "the track has no jamming series"
    );
}

#[test]
fn a_channel_without_samples_reports_no_samples() {
    let channel = scalar_channel("incline", &[]);
    let state = plot_state_of(&test_util::recording(
        test_util::fixes(2, 10),
        vec![channel],
    ));

    assert_eq!(
        state.resolve_channel_state(test_util::track0(), "incline", None),
        SeriesState::NoSamples,
        "the channel has no samples"
    );
}

#[test]
fn a_metric_without_samples_reports_no_samples() {
    let points: Vec<NavPoint> = test_util::fixes(2, 10)
        .into_iter()
        .map(|mut point| {
            point.tpv = TimePositionVelocity::builder()
                .time(point.tpv.time())
                .lat(point.tpv.lat())
                .lon(point.tpv.lon())
                .build();
            point
        })
        .collect();
    let state = plot_state_of(&test_util::recording(points, Vec::new()));

    assert_eq!(
        state.resolve_metric_state(test_util::track0(), MetricKind::Velocity),
        SeriesState::NoSamples,
        "the fixes report no speed"
    );
}

#[test]
fn a_vector_channel_with_a_component_without_samples_reports_no_samples() {
    let channel = vector_channel("accel", &["x", "y"], &[(0, vec![1.0])]);
    let state = plot_state_of(&test_util::recording(
        test_util::fixes(2, 10),
        vec![channel],
    ));

    assert_eq!(
        state.resolve_channel_state(test_util::track0(), "accel", None),
        SeriesState::NoSamples,
        "the channel's second component has no samples"
    );
}

#[test]
fn a_channel_component_missing_from_the_track_reports_the_series_absent() {
    let channel = vector_channel("accel", &["x", "y"], &[(0, vec![1.0, 2.0])]);
    let state = plot_state_of(&test_util::recording(
        test_util::fixes(2, 10),
        vec![channel],
    ));

    assert_eq!(
        state.resolve_channel_state(test_util::track0(), "accel", Some("z")),
        SeriesState::SeriesAbsent,
        "the channel has no component labelled z"
    );
}
