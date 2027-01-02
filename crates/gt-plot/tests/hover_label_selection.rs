//! Which item the plot picks when several lie within reach of the pointer,
//! and which sample the label it draws names.

use std::sync::Arc;

use gt_filter::GlobalFilter;
use gt_plot::PlotState;
use gt_plot::test_util::{self, DrawnPlot, PlotPosition, PlotSources};
use gt_solar::GeomagneticIndex;
use gt_types::satellites::{Constellation, Satellite, Satellites};
use gt_types::{
    Channel, FileIdx, FixRef, GpsTime, Latitude, LoadedFile, Longitude, MetricKind, NavPoint,
    PointIdx, SatelliteCoverage, SatelliteReportMetadata, SatelliteScope, SatelliteUsageReport,
    SysTime, TimePositionVelocity, TrackIdx, TrackRef,
};
use gt_ui_types::{
    GeomagneticPoint, IndexContextSample, JammingContextSample, JammingPoint, SnapErrorKind,
    SnapErrorPoint, TecContextSample, TecPoint, TrackGeomagneticSeries, TrackJammingSeries,
    TrackTecSeries,
};
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use strum::IntoEnumIterator as _;

/// A scalar channel sampled at `times`, one value per sample.
fn scalar_channel(name: &str, times: Vec<Timestamp>, values: Vec<f64>) -> Channel {
    gt_test_utils::fixtures::scalar_channel(name, None, times, values)
}

/// A recording of one track of `fix_count` fixes `step_secs` apart from the
/// first fix, carrying `channels`.
fn recording(fix_count: usize, step_secs: i64, channels: Vec<Channel>) -> LoadedFile {
    test_util::recording(test_util::fixes(fix_count, step_secs), channels)
}

/// What one case draws: the recording, which metric lines are on, whether the
/// Channels section is open, and what the archives hold over the span.
struct PlotScene {
    file: LoadedFile,
    shown_metrics: Vec<MetricKind>,
    show_channels: bool,
    sources: PlotSources,
}

impl PlotScene {
    /// `file` with every metric line off, the Channels section collapsed, and
    /// the archives empty.
    fn of(file: LoadedFile) -> Self {
        Self {
            file,
            shown_metrics: Vec::new(),
            show_channels: false,
            sources: PlotSources::default(),
        }
    }

    fn showing(mut self, metrics: &[MetricKind]) -> Self {
        self.shown_metrics = metrics.to_vec();
        self
    }

    fn with_the_channels_revealed(mut self) -> Self {
        self.show_channels = true;
        self
    }

    fn with_a_flare_peaking_at(mut self, offset_secs: i64) -> Self {
        self.sources.solar_flares = vec![test_util::flare_peaking_at(offset_secs)];
        self
    }

    /// `index` archived over the plot's span, with one valued point on the
    /// track so the index's chip enables.
    fn with_an_archived_index(
        mut self,
        index: GeomagneticIndex,
        samples: Vec<IndexContextSample>,
    ) -> Self {
        let line = match index {
            GeomagneticIndex::Hp30 => &mut self.sources.context_lines.geomagnetic.hp30,
            GeomagneticIndex::Kp => &mut self.sources.context_lines.geomagnetic.kp,
        };
        *line = Arc::new(samples);
        let point = GeomagneticPoint {
            x_secs: test_util::at_second(0).as_second() as f64,
            hp30: (index == GeomagneticIndex::Hp30).then_some(1.0),
            kp: (index == GeomagneticIndex::Kp).then_some(1.0),
        };
        self.sources.geomagnetic.points_by_track.insert(
            test_util::track0(),
            TrackGeomagneticSeries::new(vec![point]),
        );
        self
    }

    /// TEC archived over the plot's span, with one valued point on the track
    /// so the TEC chip enables.
    fn with_archived_tec(mut self, samples: Vec<TecContextSample>) -> Self {
        self.sources.context_lines.tec = Arc::new(samples);
        self.sources.tec.points_by_track.insert(
            test_util::track0(),
            TrackTecSeries::new(vec![TecPoint {
                x_secs: test_util::at_second(0).as_second() as f64,
                tecu: Some(10.0),
            }]),
        );
        self
    }

    fn draw(self) -> DrawnPlot {
        self.draw_in_theme(egui::Theme::Dark)
    }

    fn draw_in_theme(self, theme: egui::Theme) -> DrawnPlot {
        let Self {
            file,
            shown_metrics,
            show_channels,
            sources,
        } = self;
        let mut plot = PlotState::default();
        plot.show_channels = show_channels;
        plot.show_advanced_metrics = shown_metrics.contains(&MetricKind::UtilAll);
        for kind in MetricKind::iter() {
            plot.metric_vis.set(kind, shown_metrics.contains(&kind));
        }
        test_util::drawn_plot_in_theme(vec![file], sources, plot, theme)
    }
}

/// The label states the channel's first sample and the rulers draw at it, far
/// to the left of the pointer. The channel's two samples draw one segment
/// across the whole recording, and the pointer rests a third of the way along
/// it, nearest that first endpoint.
#[test]
fn snapshot_the_plot_labels_the_segment_endpoint_nearest_the_pointer() {
    let channel = scalar_channel(
        CHANNEL_NAME,
        vec![test_util::at_second(0), test_util::at_second(59)],
        vec![0.0, 10.0],
    );
    let mut plot = PlotScene::of(recording(60, 1, vec![channel]))
        .with_the_channels_revealed()
        .draw();

    let a_third_along_the_segment = plot.screen_position(PlotPosition {
        offset_secs: 20.0,
        y: 10.0 * 20.0 / 59.0,
    });
    plot.hover(a_third_along_the_segment);

    assert_eq!(plot.hover_label(), "Incline\n12:00:00\n0.00");
    plot.snapshot("hover_a_two_sample_channel_segment");
}

/// The label names 12:00:47: the sample nearest the pointer among those the
/// drawn level kept. A recording of 12 000 fixes draws its velocity line from
/// a downsampled mipmap level, and the pointer rests between fixes at
/// 12:00:40.5, resolving `hovered_time` to the nearest fix at 12:00:41.
#[test]
fn snapshot_the_plot_labels_the_nearest_sample_of_the_level_it_drew() {
    let mut plot = PlotScene::of(recording(DOWNSAMPLED_FIX_COUNT, 1, Vec::new()))
        .showing(&[MetricKind::Velocity])
        .draw();

    let on_the_line = plot.screen_position(PlotPosition {
        offset_secs: 40.5,
        y: FIXTURE_VELOCITY_KMH,
    });
    plot.hover(on_the_line);

    assert_eq!(
        plot.state().hovered_time,
        Some(test_util::at_second(41)),
        "hovered_time resolves to the nearest fix under the pointer"
    );
    assert_eq!(plot.hover_label(), "Velocity (km/h)\n12:00:47\n15.00");
    plot.snapshot("hover_a_downsampled_line");
}

/// The label identifies the upper of two channel lines, which the plot added
/// last. The lines lie about 3 points apart, both within egui_plot's interact
/// radius of a pointer 1 point below the lower one.
#[test]
fn snapshot_the_plot_labels_the_line_it_added_last() {
    let sample_times = vec![test_util::at_second(0), test_util::at_second(59)];
    let lower = scalar_channel(CHANNEL_NAME, sample_times.clone(), vec![1.0, 1.0]);
    let upper = scalar_channel(
        SECOND_CHANNEL_NAME,
        sample_times,
        vec![1.0 + CHANNEL_LINE_GAP_VALUE; 2],
    );
    // The velocity line, far above both, spreads the value axis, which puts
    // the two channel lines a few points apart.
    let mut plot = PlotScene::of(recording(60, 1, vec![lower, upper]))
        .showing(&[MetricKind::Velocity])
        .with_the_channels_revealed()
        .draw();

    let on_the_lower_line = plot.screen_position(PlotPosition {
        offset_secs: 20.0,
        y: 1.0,
    });
    let on_the_upper_line = plot.screen_position(PlotPosition {
        offset_secs: 20.0,
        y: 1.0 + CHANNEL_LINE_GAP_VALUE,
    });
    let gap_px = on_the_lower_line.y - on_the_upper_line.y;
    assert!(
        (2.0..4.0).contains(&gap_px),
        "both lines must lie within one interact radius of the pointer, {gap_px} points apart"
    );
    plot.hover(on_the_lower_line + egui::vec2(0.0, 1.0));

    assert_eq!(plot.hover_label(), "Brake pressure\n12:00:00\n1.15");
    plot.snapshot("hover_between_two_channel_lines");
}

/// The plot draws the flare's label while the pointer rests 1 point from the
/// velocity line and 3 points right of the marker's peak: a custom hover label
/// suppresses egui_plot's own for the frame.
#[test]
fn snapshot_the_plot_labels_a_flare_while_the_pointer_rests_on_a_line() {
    let mut plot = PlotScene::of(recording(60, 1, Vec::new()))
        .showing(&[MetricKind::Velocity])
        .with_a_flare_peaking_at(30)
        .draw();

    let peak_on_the_line = plot.screen_position(PlotPosition {
        offset_secs: 30.0,
        y: FIXTURE_VELOCITY_KMH,
    });
    plot.hover(peak_on_the_line + egui::vec2(3.0, 1.0));

    assert_eq!(plot.hover_label(), THE_FLARE_HOVER_LABEL);
    plot.snapshot("hover_beside_a_flare_marker");
}

/// The label identifies the flare with the pointer near the top of the plot,
/// far from every line: a marker runs the plot's full height and is hit-tested
/// on x alone.
#[test]
fn snapshot_the_plot_labels_a_flare_from_its_x_alone() {
    let mut plot = PlotScene::of(recording(60, 1, Vec::new()))
        .showing(&[MetricKind::Velocity])
        .with_a_flare_peaking_at(30)
        .draw();

    let peak = plot.screen_position(PlotPosition {
        offset_secs: 30.0,
        y: FIXTURE_VELOCITY_KMH,
    });
    let near_the_top = egui::pos2(peak.x, plot.transform().frame().top() + 10.0);
    plot.hover(near_the_top);

    assert_eq!(plot.hover_label(), THE_FLARE_HOVER_LABEL);
    plot.snapshot("hover_a_flare_marker_above_the_lines");
}

/// The label states the period's value and its start with the pointer resting
/// mid-step: a geomagnetic index holds its value for a whole period.
#[rstest]
#[case::hp30(
    GeomagneticIndex::Hp30,
    "Geomagnetic activity\nHp30 4.667\nActive\n30min from 2024-01-15 12:30 UTC",
    "hover_mid_step_of_the_hp30_line"
)]
#[case::kp(
    GeomagneticIndex::Kp,
    "Geomagnetic activity\nKp 4.667\nActive\n3h from 2024-01-15 15:00 UTC",
    "hover_mid_step_of_the_kp_line"
)]
fn snapshot_the_plot_labels_the_period_the_pointer_rests_in(
    #[case] index: GeomagneticIndex,
    #[case] expected_label: &str,
    #[case] snapshot_name: &str,
) {
    let period_secs = index.period_length().as_secs();
    let samples: Vec<IndexContextSample> = [2.0, 4.667, 6.0, 3.0]
        .into_iter()
        .enumerate()
        .map(|(step, value)| IndexContextSample {
            start_secs: test_util::at_second(step as i64 * period_secs).as_second() as f64,
            value: Some(value),
        })
        .collect();
    let kind = match index {
        GeomagneticIndex::Hp30 => MetricKind::Hp30,
        GeomagneticIndex::Kp => MetricKind::Kp,
    };
    // A fix a minute over the four archived periods, which is the span the
    // plot fits its x range to.
    let fixes = usize::try_from(4 * period_secs / 60 + 1).expect("a positive fix count");
    let mut plot = PlotScene::of(recording(fixes, 60, Vec::new()))
        .showing(&[kind])
        .with_an_archived_index(index, samples)
        .draw();

    let mid_second_step = plot.screen_position(PlotPosition {
        offset_secs: 1.5 * period_secs as f64,
        y: 4.667,
    });
    plot.hover(mid_second_step);

    assert_eq!(plot.hover_label(), expected_label);
    plot.snapshot(snapshot_name);
}

/// The label states the value interpolated at the pointer's own instant, which
/// is no epoch of the archive. The TEC line runs from one archived map epoch
/// to the next, and the pointer rests halfway between two of them 2 hours
/// apart.
#[test]
fn snapshot_the_plot_labels_the_tec_interpolated_at_the_pointer() {
    let samples = vec![
        TecContextSample {
            x_secs: test_util::at_second(0).as_second() as f64,
            tecu: Some(10.0),
        },
        TecContextSample {
            x_secs: test_util::at_second(7200).as_second() as f64,
            tecu: Some(20.0),
        },
    ];
    let mut plot = PlotScene::of(recording(121, 60, Vec::new()))
        .showing(&[MetricKind::Tec])
        .with_archived_tec(samples)
        .draw();

    let halfway_between_the_epochs = plot.screen_position(PlotPosition {
        offset_secs: 3600.5,
        y: 15.0,
    });
    plot.hover(halfway_between_the_epochs);

    assert_eq!(
        plot.hover_label(),
        "Ionospheric TEC\n\
         TEC 15.0 TECU\n\
         L1 delay ≈2.4m\n\
         Interpolated at 2024-01-15 13:00:00 UTC"
    );
    plot.snapshot("hover_the_tec_line_between_two_epochs");
}

/// The label states the pointer's own time and value: a channel run of one
/// sample has no line for the pointer to be near.
#[test]
fn snapshot_the_plot_draws_no_line_and_no_channel_label_for_a_run_of_one_sample() {
    let drawn = scalar_channel(
        CHANNEL_NAME,
        vec![test_util::at_second(0), test_util::at_second(59)],
        vec![0.0, 10.0],
    );
    let lone_sample = scalar_channel(
        SECOND_CHANNEL_NAME,
        vec![test_util::at_second(5)],
        vec![9.0],
    );
    let mut plot = PlotScene::of(recording(60, 1, vec![drawn, lone_sample]))
        .with_the_channels_revealed()
        .draw();

    let at_the_lone_sample = plot.screen_position(PlotPosition {
        offset_secs: 5.5,
        y: 9.0,
    });
    plot.hover(at_the_lone_sample);

    assert_eq!(plot.hover_label(), "12:00:05\n9.00");
    plot.snapshot("hover_a_channel_run_of_one_sample");
}

/// The label over either run states the channel and the sample the pointer is
/// nearest: a channel whose timestamps step back once is drawn as two lines
/// under one name.
#[test]
fn snapshot_both_runs_of_one_channel_are_labelled_by_the_channel_name() {
    let times: Vec<Timestamp> = (0..60)
        .map(|sample| {
            if sample < 30 {
                test_util::at_second(sample)
            } else {
                test_util::at_second(sample - 10)
            }
        })
        .collect();
    let values: Vec<f64> = (0..60)
        .map(|sample| if sample < 30 { 2.0 } else { 8.0 })
        .collect();
    let channel = scalar_channel(CHANNEL_NAME, times, values);
    let mut plot = PlotScene::of(recording(60, 1, vec![channel]))
        .with_the_channels_revealed()
        .draw();

    let on_the_first_run = plot.screen_position(PlotPosition {
        offset_secs: 5.0,
        y: 2.0,
    });
    plot.hover(on_the_first_run);
    assert_eq!(plot.hover_label(), "Incline\n12:00:05\n2.00");

    let on_the_second_run = plot.screen_position(PlotPosition {
        offset_secs: 40.0,
        y: 8.0,
    });
    plot.hover(on_the_second_run);
    assert_eq!(plot.hover_label(), "Incline\n12:00:40\n8.00");
    plot.snapshot("hover_the_second_run_of_a_channel");
}

const CHANNEL_NAME: &str = "Incline";
const SECOND_CHANNEL_NAME: &str = "Brake pressure";

/// Fixes of the recording whose velocity line the plot draws downsampled: far
/// past the ~2 samples per pixel the finest level would hand over.
const DOWNSAMPLED_FIX_COUNT: usize = 12_000;

/// Value between the two constant channel lines of
/// [`snapshot_the_plot_labels_the_line_it_added_last`], which sets them about
/// 3 points apart on screen.
const CHANNEL_LINE_GAP_VALUE: f64 = 0.15;

/// The constant velocity of every fix [`gt_test_utils::fixtures::nav_points_from`]
/// builds, in km/h, which is where the velocity line is drawn.
const FIXTURE_VELOCITY_KMH: f64 = 15.0;

/// The tooltip of the archived X2.2 flare, which both flare cases
/// assert.
const THE_FLARE_HOVER_LABEL: &str = "X2.2 solar flare\n\
    R3 strong radio blackout\n\
    Peak: 2024-01-15 12:00 UTC\n\
    11:32–12:23 UTC\n\
    Lists every flare on the Sun. Only one on the receiver's sunlit side raises the \
    ionization above it.";

#[test]
fn an_isolated_count_sample_shows_its_fractional_time_and_source() {
    let mut points = test_util::fixes(2, 10);
    let point = points.last_mut().expect("last fix");
    let report_time =
        GpsTime::from_utc(test_util::at_second(10) + SignedDuration::from_millis(400));
    point.satellite_evidence.usage.push(SatelliteUsageReport {
        metadata: SatelliteReportMetadata {
            gps_time: None,
            sys_time: Some(SysTime::from_utc(test_util::at_second(11))),
            normalized_time: report_time,
            input_order: 2,
            scope: SatelliteScope::Global,
            coverage: SatelliteCoverage::Partial,
            reported_count: Some(8),
        },
        satellites: Vec::new(),
    });
    let mut plot = PlotScene::of(test_util::recording(points, Vec::new()))
        .showing(&[MetricKind::SatsFix])
        .draw();
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 10.4,
        y: 8.0,
    }));
    assert_eq!(plot.hover_label(), "Sats fix\n12:00:10.400\n8");
}

#[test]
fn a_reported_dop_sample_has_its_original_value_time_and_point_reference() {
    let mut points = test_util::fixes(3, 1);
    points[1].navigation.hdop = Some(0.9);
    let mut plot = PlotScene::of(test_util::recording(points, Vec::new()))
        .showing(&[MetricKind::Hdop])
        .draw();
    let target = plot.screen_position(PlotPosition {
        offset_secs: 1.0,
        y: 0.9,
    });
    plot.hover(target);
    assert_eq!(plot.hover_label(), "HDOP\n12:00:01\n0.90");
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(test_util::track0(), PointIdx::new(1)))
    );
}

#[derive(Clone, Copy)]
enum MetricFixture {
    Count,
    Dop,
    Utilization,
}

impl MetricFixture {
    fn kind(self) -> MetricKind {
        match self {
            Self::Count => MetricKind::SatsFix,
            Self::Dop => MetricKind::Hdop,
            Self::Utilization => MetricKind::UtilAll,
        }
    }

    fn recording(self) -> LoadedFile {
        let points = test_util::fixes(2, 10)
            .into_iter()
            .enumerate()
            .map(|(index, mut point)| {
                match self {
                    Self::Count => point.navigation.used_count = Some(8 + 2 * index as u32),
                    Self::Dop => point.navigation.hdop = Some(0.9 + 0.4 * index as f64),
                    Self::Utilization => {
                        point = NavPoint::new(
                            point.tpv,
                            Some(Satellites::new(
                                Some(point.tpv.time()),
                                Some(SysTime::from_utc(point.tpv.time().utc())),
                                (1..=7)
                                    .map(|prn| {
                                        Satellite::new(
                                            Constellation::Gps,
                                            prn,
                                            Some(45.0),
                                            Some(120.0),
                                            Some(38.0),
                                            prn <= 3 + index as u32,
                                        )
                                    })
                                    .collect(),
                            )),
                        );
                    }
                }
                point
            })
            .collect();
        test_util::recording(points, Vec::new())
    }
}

#[rstest]
#[case::count(MetricFixture::Count, [8.0, 10.0], "Sats fix\n12:00:00\n8", "count")]
#[case::dop(MetricFixture::Dop, [0.9, 1.3], "HDOP\n12:00:00\n0.90", "dop")]
#[case::utilization(MetricFixture::Utilization, [300.0 / 7.0, 400.0 / 7.0], "Util all (%)\n12:00:00\n42.86", "utilization")]
fn snapshot_connected_metric_hover_selects_a_recorded_endpoint(
    #[case] fixture: MetricFixture,
    #[case] values: [f64; 2],
    #[case] expected_label: &str,
    #[case] snapshot_suffix: &str,
    #[values(egui::Theme::Dark, egui::Theme::Light)] theme: egui::Theme,
) {
    let kind = fixture.kind();
    let mut plot = PlotScene::of(fixture.recording())
        .showing(&[kind])
        .draw_in_theme(theme);
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 10.0 / 3.0,
        y: values[0] + (values[1] - values[0]) / 3.0,
    }));
    assert_eq!(plot.hover_label(), expected_label);
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(test_util::track0(), PointIdx::new(0)))
    );
    assert_eq!(plot.state().hovered_time, Some(test_util::at_second(0)));
    let stored = &plot.harness.state().files[0].tracks[0].points[0];
    if kind == MetricKind::UtilAll {
        let report = &stored.satellite_evidence.observations[0].metadata;
        assert_eq!(report.gps_time.unwrap().utc(), test_util::at_second(0));
        assert_eq!(report.sys_time.unwrap().utc(), test_util::at_second(0));
    }
    let theme_name = match theme {
        egui::Theme::Dark => "dark",
        egui::Theme::Light => "light",
    };
    plot.snapshot(&format!(
        "compact_metric_hover_{snapshot_suffix}_{theme_name}"
    ));
}

#[test]
fn metric_gaps_have_no_segment_hover_target() {
    let mut points = test_util::fixes(3, 5);
    points[0].navigation.used_count = Some(8);
    points[2].navigation.used_count = Some(10);
    let mut plot = PlotScene::of(test_util::recording(points, Vec::new()))
        .showing(&[MetricKind::SatsFix])
        .draw();
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 5.0,
        y: 9.0,
    }));
    assert!(!plot.hover_label().contains("Sats fix"));
    assert_eq!(plot.state().hovered_metric_fix, None);
    assert!(!plot.state().plot_cursor_snapped);
}

#[test]
fn overlapping_metric_segments_select_the_nearest_metric_and_annotation() {
    let mut file = MetricFixture::Dop.recording();
    for point in Arc::make_mut(&mut file.tracks[0].points) {
        point.navigation.vdop = point.navigation.hdop.map(|value| value + 0.01);
    }
    let mut plot = PlotScene::of(file)
        .showing(&[MetricKind::Hdop, MetricKind::Vdop])
        .with_a_flare_peaking_at(5)
        .draw();
    for (kind, offset) in [("HDOP", 0.0), ("VDOP", 0.01)] {
        plot.hover(plot.screen_position(PlotPosition {
            offset_secs: 3.0,
            y: 1.02 + offset,
        }));
        assert_eq!(
            plot.hover_label(),
            format!("{kind}\n12:00:00\n{:.2}", 0.9 + offset)
        );
        assert_eq!(
            plot.state().hovered_metric_fix,
            Some(FixRef::new(test_util::track0(), PointIdx::new(0)))
        );
    }
    let on_flare = plot.screen_position(PlotPosition {
        offset_secs: 5.0,
        y: 1.1,
    });
    plot.hover(egui::pos2(
        on_flare.x,
        plot.transform().frame().top() + 10.0,
    ));
    assert!(plot.hover_label().contains("X2.2 solar flare"));
    assert_eq!(plot.state().hovered_metric_fix, None);
    assert!(plot.state().hovered_context_overlay);
}

#[rstest]
#[case::visible_boundary(false)]
#[case::active_window(true)]
fn metric_segment_hover_respects_the_viewport_and_active_time_window(#[case] active_window: bool) {
    let mut scene = PlotScene::of(MetricFixture::Count.recording()).showing(&[MetricKind::SatsFix]);
    scene.sources = PlotSources::default().pinned_to_map_view(2..=10);
    if active_window {
        scene.sources.filter = GlobalFilter::default().with_time_bounds(
            Some(test_util::at_second(2)),
            Some(test_util::at_second(10)),
        );
    }
    let mut plot = scene.draw();
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 3.0,
        y: 8.6,
    }));
    if active_window {
        assert!(!plot.hover_label().contains("Sats fix"));
        assert_eq!(plot.state().hovered_metric_fix, None);
    } else {
        assert_eq!(plot.hover_label(), "Sats fix\n12:00:00\n8");
        assert_eq!(
            plot.state().hovered_metric_fix,
            Some(FixRef::new(test_util::track0(), PointIdx::new(0)))
        );
        plot.sources_mut().map_sync_x_range = Some(
            test_util::at_second(2).as_second() as f64..=test_util::at_second(8).as_second() as f64,
        );
        plot.run();
        plot.hover(plot.screen_position(PlotPosition {
            offset_secs: 3.0,
            y: 8.6,
        }));
        assert_eq!(plot.hover_label(), "Sats fix\n12:00:00\n8");
    }
}

#[test]
fn a_decimated_metric_hover_selects_the_displayed_sample_and_report_source() {
    let mut points = test_util::fixes(DOWNSAMPLED_FIX_COUNT, 1);
    for (index, point) in points.iter_mut().enumerate() {
        let time = GpsTime::from_utc(point.tpv.time().utc() + SignedDuration::from_millis(400));
        point.satellite_evidence.usage.push(SatelliteUsageReport {
            metadata: SatelliteReportMetadata {
                gps_time: None,
                sys_time: Some(SysTime::from_utc(
                    point.tpv.time().utc() + SignedDuration::from_secs(1),
                )),
                normalized_time: time,
                input_order: index as u64,
                scope: SatelliteScope::Global,
                coverage: SatelliteCoverage::Partial,
                reported_count: Some(8),
            },
            satellites: Vec::new(),
        });
    }
    let mut plot = PlotScene::of(test_util::recording(points, Vec::new()))
        .showing(&[MetricKind::SatsFix])
        .draw();
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 40.5,
        y: 8.0,
    }));
    assert_eq!(plot.hover_label(), "Sats fix\n12:00:47.400\n8");
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(test_util::track0(), PointIdx::new(47)))
    );
    assert_eq!(
        plot.state().hovered_time,
        Some(test_util::at_second(47) + SignedDuration::from_millis(400))
    );
}

#[test]
fn a_nearer_channel_segment_suppresses_the_metric_hover() {
    let mut file = MetricFixture::Dop.recording();
    file.tracks[0].channels = Arc::new(vec![scalar_channel(
        CHANNEL_NAME,
        vec![test_util::at_second(0), test_util::at_second(10)],
        vec![0.91, 1.31],
    )]);
    let mut plot = PlotScene::of(file)
        .showing(&[MetricKind::Hdop])
        .with_the_channels_revealed()
        .draw();
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 3.0,
        y: 1.03,
    }));
    assert_eq!(plot.hover_label(), "Incline\n12:00:00\n0.91");
    assert_eq!(plot.state().hovered_metric_fix, None);
    assert_eq!(plot.state().hovered_track, Some(test_util::track0()));
    assert!(!plot.state().plot_cursor_snapped);
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 3.0,
        y: 1.02,
    }));
    assert_eq!(plot.hover_label(), "HDOP\n12:00:00\n0.90");
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(test_util::track0(), PointIdx::new(0)))
    );
}

fn track1() -> TrackRef {
    TrackRef::new(FileIdx::new(1), TrackIdx::new(0))
}

fn fixes_with_clock_delta(
    count: usize,
    step_secs: i64,
    deltas_ms: impl Fn(usize) -> i64,
) -> Vec<NavPoint> {
    (0..count)
        .map(|index| {
            let time = test_util::at_second(index as i64 * step_secs);
            let sys_time = time - SignedDuration::from_millis(deltas_ms(index));
            NavPoint::new(
                TimePositionVelocity::builder()
                    .time(GpsTime::from_utc(time))
                    .lat(Latitude::new(55.0))
                    .lon(Longitude::new(12.0))
                    .sys_time(SysTime::from_utc(sys_time))
                    .build(),
                None,
            )
        })
        .collect()
}

#[test]
fn hovering_a_clock_delta_line_selects_the_nearer_track_and_its_fix() {
    let file0 = test_util::recording(fixes_with_clock_delta(30, 1, |_| 100), Vec::new());
    let file1 = test_util::recording(fixes_with_clock_delta(30, 1, |_| 500), Vec::new());
    let mut plot = PlotState::default();
    for kind in MetricKind::iter() {
        plot.metric_vis.set(kind, kind == MetricKind::ClockDeltaMs);
    }
    let mut plot = test_util::drawn_plot(vec![file0, file1], PlotSources::default(), plot);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 15.0,
        y: 500.0,
    }));
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(track1(), PointIdx::new(15)))
    );
    assert!(plot.state().plot_cursor_snapped);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 15.0,
        y: 100.0,
    }));
    assert_eq!(plot.state().hovered_track, Some(test_util::track0()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(test_util::track0(), PointIdx::new(15)))
    );
    assert!(plot.state().plot_cursor_snapped);
}

#[test]
fn hovering_a_clock_delta_singleton_stretch_and_excursion_marker_select_their_track_fix() {
    let file0 = test_util::recording(fixes_with_clock_delta(20, 1, |_| 100), Vec::new());
    // Samples 9 and 11 are held-back excursions, leaving sample 10 as a
    // single-point stretch on track 1's clock delta line.
    let file1 = test_util::recording(
        fixes_with_clock_delta(20, 1, |index| {
            if index == 9 || index == 11 {
                5_000_000
            } else {
                500
            }
        }),
        Vec::new(),
    );
    let mut plot = PlotState::default();
    for kind in MetricKind::iter() {
        plot.metric_vis.set(kind, kind == MetricKind::ClockDeltaMs);
    }
    let mut plot = test_util::drawn_plot(vec![file0, file1], PlotSources::default(), plot);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 10.0,
        y: 500.0,
    }));
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(track1(), PointIdx::new(10)))
    );
    assert!(plot.state().plot_cursor_snapped);

    let y_max = *plot.state().visible_y_range().expect("y range").end();
    let y_min = *plot.state().visible_y_range().expect("y range").start();
    let top_edge_y = y_max - (y_max - y_min) * gt_plot::EDGE_MARKER_INSET;
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 9.0,
        y: top_edge_y,
    }));
    assert!(plot.hover_label().contains("Clock offset excursion"));
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(track1(), PointIdx::new(9)))
    );
    assert!(plot.state().plot_cursor_snapped);
}

#[test]
fn hovering_a_downsampled_native_line_selects_the_cursor_fix_on_that_track() {
    let file0 = test_util::recording(
        fixes_with_clock_delta(DOWNSAMPLED_FIX_COUNT, 1, |_| 100),
        Vec::new(),
    );
    let file1 = test_util::recording(
        fixes_with_clock_delta(DOWNSAMPLED_FIX_COUNT, 1, |_| 500),
        Vec::new(),
    );
    let mut plot = PlotState::default();
    for kind in MetricKind::iter() {
        plot.metric_vis.set(kind, kind == MetricKind::ClockDeltaMs);
    }
    let mut plot = test_util::drawn_plot(vec![file0, file1], PlotSources::default(), plot);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 6000.5,
        y: 500.0,
    }));
    let fix = plot
        .state()
        .hovered_metric_fix
        .expect("downsampled clock delta fix");
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(fix.track, track1());
    assert!((fix.point.as_usize() as i64 - 6000).abs() <= 30);
    assert_eq!(
        plot.state().hovered_time,
        Some(test_util::at_second(fix.point.as_usize() as i64))
    );
    assert!(plot.state().plot_cursor_snapped);
}

#[test]
fn hovering_a_channel_line_selects_the_nearer_track_fix() {
    let sample_times = vec![test_util::at_second(0), test_util::at_second(29)];
    let file0 = test_util::recording(
        test_util::fixes(30, 1),
        vec![scalar_channel(
            CHANNEL_NAME,
            sample_times.clone(),
            vec![1.0, 1.0],
        )],
    );
    let file1 = test_util::recording(
        test_util::fixes(30, 1),
        vec![scalar_channel(CHANNEL_NAME, sample_times, vec![8.0, 8.0])],
    );
    let mut plot = PlotState::default();
    plot.show_channels = true;
    for kind in MetricKind::iter() {
        plot.metric_vis.set(kind, false);
    }
    let mut plot = test_util::drawn_plot(vec![file0, file1], PlotSources::default(), plot);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 10.0,
        y: 8.0,
    }));
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(track1(), PointIdx::new(10)))
    );
    assert!(plot.state().plot_cursor_snapped);
}

#[test]
fn hovering_snap_error_line_and_unsnapped_marker_select_their_track_and_fix() {
    let file0 = test_util::recording(test_util::fixes(20, 1), Vec::new());
    let file1 = test_util::recording(test_util::fixes(20, 1), Vec::new());
    let mut sources = PlotSources::default();
    sources.snap_error.points_by_track.insert(
        test_util::track0(),
        Arc::new(
            (0..20)
                .map(|index| SnapErrorPoint {
                    point: PointIdx::new(index),
                    x_secs: test_util::at_second(index as i64).as_second() as f64,
                    error_m: Some(2.0),
                    kind: SnapErrorKind::Snapped,
                    follows_gap: false,
                })
                .collect(),
        ),
    );
    sources.snap_error.points_by_track.insert(
        track1(),
        Arc::new(
            (0..20)
                .map(|index| SnapErrorPoint {
                    point: PointIdx::new(index),
                    x_secs: test_util::at_second(index as i64).as_second() as f64,
                    error_m: (index != 10).then_some(12.0),
                    kind: if index == 10 {
                        SnapErrorKind::Unsnapped
                    } else {
                        SnapErrorKind::Snapped
                    },
                    follows_gap: false,
                })
                .collect(),
        ),
    );
    let mut plot = PlotState::default();
    for kind in MetricKind::iter() {
        plot.metric_vis.set(kind, kind == MetricKind::SnapError);
    }
    let mut plot = test_util::drawn_plot(vec![file0, file1], sources, plot);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 5.0,
        y: 12.0,
    }));
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(track1(), PointIdx::new(5)))
    );
    assert!(plot.state().plot_cursor_snapped);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 10.0,
        y: 0.0,
    }));
    assert!(plot.hover_label().contains("Unsnapped"));
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(track1(), PointIdx::new(10)))
    );
    assert!(plot.state().plot_cursor_snapped);
}

#[test]
fn hovering_a_utilization_anomaly_marker_selects_its_track_and_fix() {
    let file0 = test_util::recording(test_util::fixes(10, 1), Vec::new());
    let mut points1 = test_util::fixes(10, 1);
    points1[5] = NavPoint::new(
        points1[5].tpv,
        Some(Satellites::new(
            Some(points1[5].tpv.time()),
            Some(SysTime::from_utc(points1[5].tpv.time().utc())),
            vec![Satellite::new(
                Constellation::Gps,
                1,
                Some(5.0),
                Some(120.0),
                Some(38.0),
                true,
            )],
        )),
    );
    let file1 = test_util::recording(points1, Vec::new());
    let mut plot = PlotState::default();
    plot.show_advanced_metrics = true;
    plot.mark_masked_fix = true;
    for kind in MetricKind::iter() {
        plot.metric_vis.set(kind, kind == MetricKind::UtilAll);
    }
    let mut plot = test_util::drawn_plot(vec![file0, file1], PlotSources::default(), plot);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 5.0,
        y: 0.0,
    }));
    assert!(
        plot.hover_label()
            .contains("Used satellites below the elevation mask")
    );
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(track1(), PointIdx::new(5)))
    );
    assert!(plot.state().plot_cursor_snapped);
}

#[test]
fn hovering_a_backward_time_step_marker_selects_its_track_and_fix() {
    let file0 = test_util::recording(test_util::fixes(20, 1), Vec::new());
    let channel = scalar_channel(
        CHANNEL_NAME,
        vec![
            test_util::at_second(0),
            test_util::at_second(10),
            test_util::at_second(8),
            test_util::at_second(19),
        ],
        vec![1.0, 2.0, 3.0, 4.0],
    );
    let file1 = test_util::recording(test_util::fixes(20, 1), vec![channel]);
    let mut plot = PlotState::default();
    plot.show_channels = true;
    plot.mark_backward_time_steps = true;
    for kind in MetricKind::iter() {
        plot.metric_vis.set(kind, false);
    }
    let mut plot = test_util::drawn_plot(vec![file0, file1], PlotSources::default(), plot);

    let y_range = plot.state().visible_y_range().expect("y range");
    let anchor_y =
        *y_range.start() + (*y_range.end() - *y_range.start()) * gt_plot::EDGE_MARKER_INSET;
    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 8.0,
        y: anchor_y,
    }));
    assert!(plot.hover_label().contains("Backward time step"));
    assert_eq!(plot.state().hovered_track, Some(track1()));
    assert_eq!(
        plot.state().hovered_metric_fix,
        Some(FixRef::new(track1(), PointIdx::new(8)))
    );
    assert!(plot.state().plot_cursor_snapped);
}

#[test]
fn context_overlay_stays_unassociated_and_wins_over_a_nearby_track_line() {
    let file = test_util::recording(fixes_with_clock_delta(30, 1, |_| 10), Vec::new());
    let mut sources = PlotSources::default();
    sources.context_lines.jamming = Arc::new(vec![JammingContextSample {
        start_secs: test_util::at_second(0).as_second() as f64,
        percent: Some(10.0),
        aircraft: 100,
        bad: 10,
    }]);
    sources.jamming.points_by_track.insert(
        test_util::track0(),
        TrackJammingSeries::new(vec![JammingPoint {
            x_secs: test_util::at_second(0).as_second() as f64,
            percent: Some(10.0),
            aircraft: 100,
            bad: 10,
        }]),
    );
    let mut plot = PlotState::default();
    for kind in MetricKind::iter() {
        plot.metric_vis.set(
            kind,
            matches!(kind, MetricKind::ClockDeltaMs | MetricKind::Jamming),
        );
    }
    let mut plot = test_util::drawn_plot(vec![file], sources, plot);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 15.0,
        y: 10.0,
    }));
    assert!(plot.hover_label().contains("Aircraft interference (%)"));
    assert_eq!(plot.state().hovered_track, None);
    assert_eq!(plot.state().hovered_metric_fix, None);
    assert!(plot.state().hovered_context_overlay);
    assert!(!plot.state().plot_cursor_snapped);

    plot.hover(plot.screen_position(PlotPosition {
        offset_secs: 15.0,
        y: 35.0,
    }));
    assert!(!plot.state().hovered_context_overlay);
    assert_eq!(plot.state().hovered_track, None);
    assert_eq!(plot.state().hovered_metric_fix, None);
}

#[test]
fn hovering_a_fix_marker_far_from_its_own_fix_resolves_no_other_fix() {
    // 1 Hz fixes spanning 1000 s put 1 px around 2 s, so hovering 3 px beside
    // the unsnapped marker at t = 500 stays inside ANOMALY_HOVER_RADIUS_PX
    // while placing the cursor several seconds from fix 500.
    let file = test_util::recording(test_util::fixes(1000, 1), Vec::new());
    let mut sources = PlotSources::default();
    sources.snap_error.points_by_track.insert(
        test_util::track0(),
        Arc::new(vec![SnapErrorPoint {
            point: PointIdx::new(500),
            x_secs: test_util::at_second(500).as_second() as f64,
            error_m: None,
            kind: SnapErrorKind::Unsnapped,
            follows_gap: false,
        }]),
    );
    let mut plot = PlotState::default();
    for kind in MetricKind::iter() {
        plot.metric_vis.set(kind, kind == MetricKind::SnapError);
    }
    let mut plot = test_util::drawn_plot(vec![file], sources, plot);

    let marker = plot.screen_position(PlotPosition {
        offset_secs: 500.0,
        y: 0.0,
    });
    plot.hover(marker + egui::vec2(3.0, 0.0));

    assert!(plot.hover_label().contains("Unsnapped"));
    assert_eq!(plot.state().hovered_track, Some(test_util::track0()));
    assert_eq!(plot.state().hovered_metric_fix, None);
    assert!(!plot.state().plot_cursor_snapped);
}
