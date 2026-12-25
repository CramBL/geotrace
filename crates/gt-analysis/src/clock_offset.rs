//! What a plot holds off its GPS−system clock offset line: the samples whose
//! offset departs from the track's baseline, and every sample of a track whose
//! baseline itself lies outside [`MAX_PLOTTED_OFFSET_S`].
//!
//! A receiver resuming from a recording gap can report a pre-gap GPS epoch for
//! its first fix while the host stamps that fix on resume, which puts the whole
//! gap into a single sample's offset.  A tracker whose clock starts each boot
//! at its default holds that default over the fixes until the receiver corrects
//! it.  Those offsets are real and stay in the data.  Separating them here lets
//! a plot keep them off the shared y-axis and mark them explicitly.
//!
//! An offset that steps and stays over a substantial part of the track is a
//! clock discontinuity, not an excursion, and is deliberately not matched
//! here.  A run of out-of-band samples that the track ends inside is a level
//! shift once it holds a tenth of the track's samples, and an excursion below
//! that.

use gt_types::nav_point::NavPoint;
use vec1::Vec1;

/// One sample whose offset sits outside the baseline band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExcursionSample {
    /// Index of the sample's nav point within the track.
    pub index: usize,
    /// Epoch, in Unix seconds (the marker's x-position).
    pub t: f64,
    /// GPS−system offset at this sample, in milliseconds.
    pub offset_ms: i64,
}

/// A run of consecutive samples that departed from the track's baseline
/// offset.
#[derive(Debug, Clone, PartialEq)]
pub struct ClockOffsetExcursion {
    /// The out-of-band samples, in ascending index order.
    pub samples: Vec1<ExcursionSample>,
    /// The track's baseline offset (median over all its samples), in
    /// milliseconds - what the offset departed from.
    pub baseline_ms: i64,
    /// `true` where a later sample came back to the baseline, `false` where
    /// the track's last sample is the run's own.
    pub returned_to_baseline: bool,
}

impl ClockOffsetExcursion {
    /// The sample that departed furthest from the baseline.
    pub fn peak(&self) -> &ExcursionSample {
        self.samples
            .iter()
            .max_by_key(|s| deviation(s.offset_ms, self.baseline_ms).saturating_abs())
            .unwrap_or_else(|| self.samples.first())
    }

    /// Signed departure of the [`Self::peak`] sample from the baseline, in
    /// milliseconds.
    pub fn deviation_ms(&self) -> i64 {
        deviation(self.peak().offset_ms, self.baseline_ms)
    }
}

/// Every offset sample of a track whose baseline lies outside
/// [`MAX_PLOTTED_OFFSET_S`].
#[derive(Debug, Clone, PartialEq)]
pub struct OffScaleClockBaseline {
    /// The track's samples that have an offset, in ascending index order.
    pub samples: Vec1<ExcursionSample>,
    /// Median offset over those samples, in milliseconds.
    pub baseline_ms: i64,
}

/// Where a track's clock offset sits against the shared y-axis of a plot.
#[derive(Debug, Clone, PartialEq)]
pub enum ClockOffsetPlacement {
    /// The plot draws none of this track's samples on the line: its baseline
    /// lies outside [`MAX_PLOTTED_OFFSET_S`].
    BaselineOffScale(OffScaleClockBaseline),
    /// The baseline lies inside [`MAX_PLOTTED_OFFSET_S`], and these are the
    /// departures from it.
    BaselineOnScale(Vec<ClockOffsetExcursion>),
}

/// Nav-point indices covered by `excursions`, ascending - the samples a plot
/// keeps off its line and marks on its own.
pub fn excursion_indices(excursions: &[ClockOffsetExcursion]) -> Vec<usize> {
    excursions
        .iter()
        .flat_map(|e| e.samples.iter().map(|s| s.index))
        .collect()
}

/// Find the clock offset excursions in `points`, using `threshold_s` seconds of
/// deviation from the track's baseline as the bar.
///
/// The baseline is the median offset over the whole track, so a large but
/// *steady* offset (a host clock hours off all recording) sits at the baseline
/// and is never flagged - only departures from a track's own normal are.  A run
/// that the track ends inside counts as a departure while it holds less than a
/// tenth of the track's samples.  From there on it is a level shift, and the
/// line keeps it.
///
/// Returned in ascending sample order.  A track whose samples are more than
/// half out-of-band yields nothing: with that little agreement there is no
/// baseline to depart from.
pub fn detect_excursions(points: &[NavPoint], threshold_s: f32) -> Vec<ClockOffsetExcursion> {
    let Some((samples, baseline_ms)) = offset_samples_and_baseline(points) else {
        return Vec::new();
    };
    excursions_from_baseline(&samples, baseline_ms, threshold_s)
}

/// Where the clock offset of `points` sits against the shared y-axis, with
/// `threshold_s` as the excursion bar for a baseline inside the band.
///
/// The excursion scan runs only inside the band: a baseline outside
/// [`MAX_PLOTTED_OFFSET_S`] already puts every one of the track's samples
/// off-scale.
pub fn detect_placement(points: &[NavPoint], threshold_s: f32) -> ClockOffsetPlacement {
    let Some((samples, baseline_ms)) = offset_samples_and_baseline(points) else {
        return ClockOffsetPlacement::BaselineOnScale(Vec::new());
    };
    let max_plotted_offset_ms = offset_ms(MAX_PLOTTED_OFFSET_S);
    if baseline_ms.saturating_abs() > max_plotted_offset_ms {
        return ClockOffsetPlacement::BaselineOffScale(OffScaleClockBaseline {
            samples,
            baseline_ms,
        });
    }
    ClockOffsetPlacement::BaselineOnScale(excursions_from_baseline(
        &samples,
        baseline_ms,
        threshold_s,
    ))
}

/// The track's samples that have a clock offset, with the median over them, or
/// [`None`] for a track with no such sample.
fn offset_samples_and_baseline(points: &[NavPoint]) -> Option<(Vec1<ExcursionSample>, i64)> {
    let samples = Vec1::try_from_vec(
        points
            .iter()
            .enumerate()
            .filter_map(|(index, p)| {
                Some(ExcursionSample {
                    index,
                    t: p.tpv.time().as_secs_f64_with_subseconds(),
                    offset_ms: i64::try_from(p.tpv.gps_system_clock_offset()?.as_millis()).ok()?,
                })
            })
            .collect(),
    )
    .ok()?;
    let offsets: Vec<i64> = samples.iter().map(|s| s.offset_ms).collect();
    Some((samples, crate::robust::median_i64(&offsets)?))
}

fn excursions_from_baseline(
    samples: &[ExcursionSample],
    baseline_ms: i64,
    threshold_s: f32,
) -> Vec<ClockOffsetExcursion> {
    let sample_count = samples.len();
    let threshold_ms = offset_ms(threshold_s);
    let level_shift_min_samples = sample_count.div_ceil(TRAILING_LEVEL_SHIFT_MIN_SHARE_DIVISOR);

    let mut excursions = Vec::new();
    let mut run: Vec<ExcursionSample> = Vec::new();
    for &sample in samples {
        if deviation(sample.offset_ms, baseline_ms).saturating_abs() > threshold_ms {
            run.push(sample);
            continue;
        }
        // The run before this sample departed and returned, now that this
        // sample is back at the baseline.
        if let Ok(samples) = Vec1::try_from_vec(std::mem::take(&mut run)) {
            excursions.push(ClockOffsetExcursion {
                samples,
                baseline_ms,
                returned_to_baseline: true,
            });
        }
    }
    // No sample returned to the baseline after this run: the track ends inside
    // it.  A run this long is the offset stepping to a new level, which the
    // line keeps.
    if let Ok(samples) = Vec1::try_from_vec(run)
        && samples.len() < level_shift_min_samples
    {
        excursions.push(ClockOffsetExcursion {
            samples,
            baseline_ms,
            returned_to_baseline: false,
        });
    }

    // The total is checked too: a median only stands for a baseline while most
    // of the track lies near it, and on a track split evenly between two levels
    // the median lands between them and each run returns to it.
    let flagged: usize = excursions.iter().map(|e| e.samples.len()).sum();
    if flagged * 2 > sample_count {
        return Vec::new();
    }
    excursions
}

/// Signed departure of `offset_ms` from `baseline_ms`.  Saturating: offsets come
/// from a parsed binary format, so the arithmetic is kept structurally
/// overflow-proof for adversarial timestamps.
fn deviation(offset_ms: i64, baseline_ms: i64) -> i64 {
    offset_ms.saturating_sub(baseline_ms)
}

/// `offset_s` in milliseconds, capped at [`MAX_PLOTTED_OFFSET_S`], which keeps
/// the product inside `i64`.
fn offset_ms(offset_s: f32) -> i64 {
    let ms = f64::from(offset_s.clamp(0.0, MAX_PLOTTED_OFFSET_S)) * 1000.0;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped to MAX_PLOTTED_OFFSET_S above, so the product is far inside i64"
    )]
    let ms = ms as i64;
    ms
}

/// Default deviation from the track baseline, in seconds, above which a sample
/// counts as an excursion.
///
/// Well above the sub-second offsets of a healthy logger and the few-second
/// offsets of a host clock left to drift, and far below the minutes-to-hours
/// excursions a resume-from-gap sample produces.
pub const DEFAULT_EXCURSION_THRESHOLD_S: f32 = 10.0;

/// Widest GPS−system clock offset a plot's shared y-axis shows, in seconds.
///
/// A day.  Past it the clock offset line alone sets the auto-bounds.  Every
/// other metric on the axis becomes a flat line.  The configured excursion
/// threshold is clamped to the same limit.  That also keeps its conversion to
/// milliseconds inside `i64`.
pub const MAX_PLOTTED_OFFSET_S: f32 = 86_400.0;

/// Smallest share of a track's samples a run reaching its last sample must
/// hold to count as a level shift, written as the divisor of that share: a
/// tenth.
///
/// A level shift holds a substantial part of the track: a clock that steps and
/// stays keeps logging at its new level whatever the fix rate.  A device that
/// suspends before it stamps its last fixes leaves a handful of samples there
/// instead, and holding those on the line costs every other metric the shared
/// y-axis.  On a track of ten samples or fewer a single trailing sample already
/// holds a tenth, and the line keeps it: too little of the track follows the
/// departure to tell the two apart.
const TRAILING_LEVEL_SHIFT_MIN_SHARE_DIVISOR: usize = 10;

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use gt_types::coordinates::{Latitude, Longitude};
    use gt_types::time_types::{FixTimestamp, GpsTime, SysTime};
    use gt_types::tpv::TimePositionVelocity;

    use super::*;

    /// A point at GPS second `gps_secs` whose system clock is `sys_ahead_ms`
    /// ahead of GPS (so the GPS−system offset is `-sys_ahead_ms`).
    fn point_with_clocks(gps_secs: i64, sys_ahead_ms: i64) -> NavPoint {
        let gps = GpsTime::from_utc(Utc.timestamp_opt(gps_secs, 0).single().expect("valid"));
        let sys = SysTime::from_utc(
            Utc.timestamp_millis_opt(gps_secs * 1000 + sys_ahead_ms)
                .single()
                .expect("valid"),
        );
        let tpv = TimePositionVelocity::builder()
            .time(gps)
            .lat(Latitude::new(55.0))
            .lon(Longitude::new(12.0))
            .sys_time(sys)
            .build();
        NavPoint::new(tpv, None)
    }

    /// The host clock stamped this point at `sys_secs`, the receiver having
    /// reported no GPS time.
    fn point_without_gps_lock(sys_secs: i64) -> NavPoint {
        let host = SysTime::from_utc(Utc.timestamp_opt(sys_secs, 0).single().expect("valid"));
        let tpv = TimePositionVelocity::builder()
            .time(FixTimestamp::FromHostClock(host))
            .lat(Latitude::new(55.0))
            .lon(Longitude::new(12.0))
            .sys_time(host)
            .build();
        NavPoint::new(tpv, None)
    }

    /// A point with no system timestamp - no offset to measure.
    fn point_without_sys(gps_secs: i64) -> NavPoint {
        let gps = GpsTime::from_utc(Utc.timestamp_opt(gps_secs, 0).single().expect("valid"));
        let tpv = TimePositionVelocity::builder()
            .time(gps)
            .lat(Latitude::new(55.0))
            .lon(Longitude::new(12.0))
            .build();
        NavPoint::new(tpv, None)
    }

    /// A steady offset with one sample carrying a whole recording gap - the
    /// `gnss.h5.gtd` shape, where the receiver reported a pre-gap GPS epoch for
    /// its first fix after resuming.
    fn resume_from_gap() -> Vec<NavPoint> {
        vec![
            point_with_clocks(1000, 210),
            point_with_clocks(1001, 227),
            point_with_clocks(1002, 240),
            point_with_clocks(1003, 234),
            point_with_clocks(1004, 4_127_054),
            point_with_clocks(1005, 240),
            point_with_clocks(1006, 215),
            point_with_clocks(1007, 235),
        ]
    }

    #[test]
    fn a_resume_from_gap_sample_is_one_excursion() {
        let excursions = detect_excursions(&resume_from_gap(), DEFAULT_EXCURSION_THRESHOLD_S);
        let [excursion] = excursions.as_slice() else {
            panic!("expected exactly one excursion, got {}", excursions.len());
        };
        assert_eq!(excursion.samples.len(), 1);
        assert_eq!(excursion.peak().index, 4);
        assert_eq!(excursion.peak().offset_ms, -4_127_054);
        assert_eq!(excursion.baseline_ms, -234);
        assert_eq!(excursion.deviation_ms(), -4_126_820);
        assert!(excursion.returned_to_baseline);
        assert_eq!(excursion_indices(&excursions), vec![4]);
    }

    #[test]
    fn a_steady_large_offset_is_the_baseline_not_an_excursion() {
        // Host clock five minutes behind GPS for the whole track.
        let points: Vec<NavPoint> = (0..8)
            .map(|i| point_with_clocks(1000 + i, -300_000))
            .collect();
        assert!(detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S).is_empty());
    }

    #[test]
    fn a_permanent_step_is_left_on_the_line() {
        let mut points: Vec<NavPoint> = (0..6).map(|i| point_with_clocks(1000 + i, 200)).collect();
        points.extend((6..12).map(|i| point_with_clocks(1000 + i, 3_600_000)));
        assert!(detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S).is_empty());
    }

    /// A device that reads a position from the receiver, suspends, and stamps
    /// that fix on resume puts the whole suspend on the track's last sample,
    /// with no sample after it to come back to the baseline.
    #[test]
    fn a_departure_on_the_last_sample_of_a_track_is_an_excursion() {
        const SUSPEND_MS: i64 = 2 * 60 * 60 * 1000;
        let mut points: Vec<NavPoint> = (0..59).map(|i| point_with_clocks(1000 + i, 200)).collect();
        points.push(point_with_clocks(1059, SUSPEND_MS));

        let excursions = detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S);

        let [excursion] = excursions.as_slice() else {
            panic!("expected one excursion, got {}", excursions.len());
        };
        assert_eq!(excursion.peak().index, 59);
        assert_eq!(excursion.peak().offset_ms, -SUSPEND_MS);
        assert!(!excursion.returned_to_baseline);
    }

    #[rstest::rstest]
    #[case::below_a_tenth_of_the_track(9, Some(9))]
    #[case::a_tenth_of_the_track(10, None)]
    fn a_trailing_run_is_a_level_shift_from_a_tenth_of_a_track(
        #[case] trailing_samples: i64,
        #[case] expected_excursion_samples: Option<usize>,
    ) {
        const TRACK_SAMPLES: i64 = 100;
        let baseline_samples = TRACK_SAMPLES - trailing_samples;
        let mut points: Vec<NavPoint> = (0..baseline_samples)
            .map(|i| point_with_clocks(1000 + i, 200))
            .collect();
        points.extend(
            (baseline_samples..TRACK_SAMPLES).map(|i| point_with_clocks(1000 + i, 3_600_000)),
        );

        let excursions = detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S);

        assert_eq!(
            excursions.first().map(|e| e.samples.len()),
            expected_excursion_samples
        );
    }

    /// A tracker holds its RTC default for tens of fixes after each boot,
    /// until the receiver corrects the host clock. Every one of those fixes
    /// belongs to the same departure from the track's baseline.
    #[test]
    fn a_long_run_that_returns_to_the_baseline_is_one_excursion() {
        const RUN_LEN: i64 = 40;
        let mut points: Vec<NavPoint> = (0..RUN_LEN)
            .map(|i| point_with_clocks(1000 + i, 3_600_000))
            .collect();
        points.extend((0..160).map(|i| point_with_clocks(1000 + RUN_LEN + i, 200)));
        let excursions = detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S);
        let [excursion] = excursions.as_slice() else {
            panic!("expected one excursion, got {}", excursions.len());
        };
        assert_eq!(excursion.samples.len() as i64, RUN_LEN);
    }

    #[test]
    fn two_separate_excursions_stay_separate() {
        let mut points: Vec<NavPoint> = (0..4).map(|i| point_with_clocks(1000 + i, 200)).collect();
        points.push(point_with_clocks(1004, 3_600_000));
        points.extend((0..4).map(|i| point_with_clocks(1005 + i, 200)));
        points.push(point_with_clocks(1009, -3_600_000));
        points.extend((0..4).map(|i| point_with_clocks(1010 + i, 200)));
        let excursions = detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S);
        assert_eq!(
            excursions
                .iter()
                .map(|e| e.peak().index)
                .collect::<Vec<_>>(),
            vec![4, 9]
        );
    }

    #[test]
    fn the_threshold_determines_what_counts_as_a_departure() {
        let mut points: Vec<NavPoint> = (0..8).map(|i| point_with_clocks(1000 + i, 200)).collect();
        points.push(point_with_clocks(1008, 30_200));
        points.extend((0..8).map(|i| point_with_clocks(1009 + i, 200)));
        assert_eq!(detect_excursions(&points, 10.0).len(), 1, "30 s > 10 s bar");
        assert!(
            detect_excursions(&points, 60.0).is_empty(),
            "30 s stays inside a 60 s bar"
        );
    }

    /// A fix taken without a GPS lock has a structural zero GPS−system
    /// difference: its time field holds the host timestamp. That zero is no
    /// departure from the baseline of a track whose host clock runs an hour
    /// behind GPS. A real departure beside it still is one.
    #[test]
    fn a_fix_without_a_gps_lock_is_not_an_excursion() {
        const HOST_BEHIND_S: i64 = 3600;
        let behind_ms = -HOST_BEHIND_S * 1000;
        let mut points: Vec<NavPoint> = (0..4)
            .map(|i| point_with_clocks(1000 + i, behind_ms))
            .collect();
        points.push(point_without_gps_lock(1004 - HOST_BEHIND_S));
        points.extend((5..9).map(|i| point_with_clocks(1000 + i, behind_ms)));
        points.push(point_with_clocks(1009, behind_ms + 60_000));
        points.extend((10..14).map(|i| point_with_clocks(1000 + i, behind_ms)));

        let excursions = detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S);

        assert_eq!(excursion_indices(&excursions), vec![9]);
    }

    #[test]
    fn samples_without_a_system_timestamp_are_skipped() {
        let mut points: Vec<NavPoint> = (0..4).map(|i| point_with_clocks(1000 + i, 200)).collect();
        points.push(point_without_sys(1004));
        points.push(point_with_clocks(1005, 3_600_000));
        points.extend((0..4).map(|i| point_with_clocks(1006 + i, 200)));
        let excursions = detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S);
        let [excursion] = excursions.as_slice() else {
            panic!("expected exactly one excursion, got {}", excursions.len());
        };
        assert_eq!(excursion.peak().index, 5, "index is into the nav points");
    }

    /// A track that opens out of band has no baseline sample before its first
    /// run. The return after it is what makes that run an excursion.
    #[test]
    fn a_run_at_the_start_of_a_track_is_an_excursion() {
        let mut points: Vec<NavPoint> = (0..2)
            .map(|i| point_with_clocks(1000 + i, 3_600_000))
            .collect();
        points.extend((0..3).map(|i| point_with_clocks(1002 + i, 200)));
        let excursions = detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S);
        let [excursion] = excursions.as_slice() else {
            panic!("expected one excursion, got {}", excursions.len());
        };
        assert_eq!(
            excursion
                .samples
                .iter()
                .map(|s| s.index)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
    }

    /// Which level is the baseline is determined by the majority, not by which
    /// came first: six samples at one offset and two at another makes the two
    /// the excursion, however large the gap between them.
    #[test]
    fn the_majority_of_a_track_defines_its_baseline() {
        let mut points: Vec<NavPoint> = (0..3)
            .map(|i| point_with_clocks(1000 + i, 3_600_000))
            .collect();
        points.extend((0..2).map(|i| point_with_clocks(1003 + i, 200)));
        points.extend((0..3).map(|i| point_with_clocks(1005 + i, 3_600_000)));
        let excursions = detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S);
        let [excursion] = excursions.as_slice() else {
            panic!("expected one excursion, got {}", excursions.len());
        };
        assert_eq!(excursion.baseline_ms, -3_600_000);
        assert_eq!(
            excursion
                .samples
                .iter()
                .map(|s| s.index)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
    }

    #[test]
    fn an_evenly_split_track_has_no_baseline_to_depart_from() {
        // The median lands between the two levels, so every sample is out of
        // band. Neither half is the track's normal, so neither is an excursion.
        let mut points: Vec<NavPoint> = (0..3).map(|i| point_with_clocks(1000 + i, 200)).collect();
        points.extend((0..3).map(|i| point_with_clocks(1003 + i, 3_600_000)));
        assert!(detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S).is_empty());
    }

    /// A tracker that comes up with its real-time clock unset stamps every fix
    /// decades from the receiver's epoch, 56 years here.
    #[test]
    fn every_sample_of_a_track_with_an_unset_host_clock_is_off_scale() {
        const OFFSET_MS: i64 = 1_767_225_600_000;
        let points: Vec<NavPoint> = (0..8)
            .map(|i| point_with_clocks(1000 + i, -OFFSET_MS))
            .collect();

        let placement = detect_placement(&points, DEFAULT_EXCURSION_THRESHOLD_S);

        let ClockOffsetPlacement::BaselineOffScale(off_scale) = placement else {
            panic!("expected an off-scale baseline, got {placement:?}");
        };
        assert_eq!(off_scale.baseline_ms, OFFSET_MS);
        assert_eq!(
            off_scale
                .samples
                .iter()
                .map(|s| s.index)
                .collect::<Vec<_>>(),
            (0..8).collect::<Vec<_>>()
        );
    }

    #[rstest::rstest]
    #[case::at_the_edge_of_the_band(86_400_000, None)]
    #[case::past_the_edge_of_the_band(86_400_001, Some(8))]
    fn only_a_baseline_past_the_edge_of_the_band_is_off_scale(
        #[case] host_ahead_ms: i64,
        #[case] expected_off_scale_samples: Option<usize>,
    ) {
        let points: Vec<NavPoint> = (0..8)
            .map(|i| point_with_clocks(1000 + i, host_ahead_ms))
            .collect();

        let placement = detect_placement(&points, DEFAULT_EXCURSION_THRESHOLD_S);

        let off_scale_samples = match &placement {
            ClockOffsetPlacement::BaselineOffScale(off_scale) => Some(off_scale.samples.len()),
            ClockOffsetPlacement::BaselineOnScale(_) => None,
        };
        assert_eq!(off_scale_samples, expected_off_scale_samples);
    }

    #[test]
    fn a_track_with_too_few_samples_yields_nothing() {
        // Two samples, one wild: there is no majority to form a baseline, so
        // neither is called an excursion.
        let points = vec![
            point_with_clocks(1000, 200),
            point_with_clocks(1001, 3_600_000),
        ];
        assert!(detect_excursions(&points, DEFAULT_EXCURSION_THRESHOLD_S).is_empty());
    }
}
