//! The value of a plotted series at a moment.

use chrono::{DateTime, Utc};
use gt_egui_mipmap::KeyedMipMap;

use crate::series::ChannelSeries;

/// A series' value at a moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeriesValue {
    /// The moment the value was read at: the queried moment for an
    /// interpolated value, the sample's own moment for a sampled one, the
    /// first component's moment for a whole vector channel.
    pub time: DateTime<Utc>,
    /// The value in the series' own unit.
    pub value: f64,
}

/// The state of a series in a track: whether the track has the series, and
/// whether the series has samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SeriesState {
    /// The track has the series, and the series has no samples.
    NoSamples,
    /// The track has the series, and the series has samples.
    Present,
    /// The track has no series with the identifier.
    SeriesAbsent,
}

/// The state of a series' runs in a track.
pub(crate) fn state_of_runs<'a, M: 'a>(
    runs: impl IntoIterator<Item = &'a KeyedMipMap<DateTime<Utc>, M>>,
) -> SeriesState {
    if runs.into_iter().any(|run| !run.finest_keys().is_empty()) {
        SeriesState::Present
    } else {
        SeriesState::NoSamples
    }
}

/// The state of a whole channel in a track.
///
/// The channel's value is the norm of its components' values, so every
/// component needs a sample for the channel to have one.
pub(crate) fn state_of_channel(channel: &ChannelSeries) -> SeriesState {
    if channel.components.is_empty() {
        return SeriesState::NoSamples;
    }
    if channel
        .components
        .iter()
        .all(|component| state_of_runs(component.runs.iter()) == SeriesState::Present)
    {
        SeriesState::Present
    } else {
        SeriesState::NoSamples
    }
}

/// The value of a series' samples at a moment.
///
/// The samples are the runs of one series, each ascending in time. A run
/// with the moment inside it holds the interpolated value. A run without the
/// moment inside it holds the value of its nearest sample. The run with the
/// smallest distance to the moment holds the value, and the later run wins a
/// tie.
pub(crate) fn value_at_runs<M>(
    runs: &[&KeyedMipMap<DateTime<Utc>, M>],
    moment: DateTime<Utc>,
) -> Option<SeriesValue> {
    let mut nearest: Option<RunValue> = None;
    for run in runs {
        let Some(candidate) = value_at_run(run, moment) else {
            continue;
        };
        if nearest
            .as_ref()
            .is_none_or(|best| candidate.distance <= best.distance)
        {
            nearest = Some(candidate);
        }
    }
    nearest.map(|run| run.value)
}

/// The value of a whole channel at a moment.
///
/// A scalar channel holds one component, and the channel's value is that
/// component's value. A vector channel holds several, and the norm of the
/// vector they make is the channel's value.
pub(crate) fn channel_value_at(
    channel: &ChannelSeries,
    moment: DateTime<Utc>,
) -> Option<SeriesValue> {
    let values: Option<Vec<SeriesValue>> = channel
        .components
        .iter()
        .map(|component| {
            let runs: Vec<_> = component.runs.iter().collect();
            value_at_runs(&runs, moment)
        })
        .collect();
    let values = values?;
    match values.as_slice() {
        [value] => Some(*value),
        values => Some(SeriesValue {
            time: values.first()?.time,
            value: values
                .iter()
                .map(|value| value.value * value.value)
                .sum::<f64>()
                .sqrt(),
        }),
    }
}

/// One run's value at a moment, with how far the moment lies from it.
struct RunValue {
    value: SeriesValue,
    /// The gap between the moment and the run's nearest sample, in seconds.
    /// Zero when the run covers the moment.
    distance: f64,
}

/// The value of one run's samples at a moment.
fn value_at_run<M>(run: &KeyedMipMap<DateTime<Utc>, M>, moment: DateTime<Utc>) -> Option<RunValue> {
    let points = run.finest_level();
    let keys = run.finest_keys();
    let index = keys.partition_point(|key| *key < moment);
    let Some(after) = keys.get(index) else {
        // The moment lies after the run's last sample.
        let last = keys.last()?;
        let value = points.last()?.y;
        return Some(RunValue {
            value: SeriesValue { time: *last, value },
            distance: (moment - *last).as_seconds_f64().abs(),
        });
    };
    if index == 0 {
        // The moment lies before the run's first sample.
        let first = keys.first()?;
        let value = points.first()?.y;
        return Some(RunValue {
            value: SeriesValue {
                time: *first,
                value,
            },
            distance: (*first - moment).as_seconds_f64().abs(),
        });
    }
    let after_value = points.get(index)?.y;
    if *after == moment {
        return Some(RunValue {
            value: SeriesValue {
                time: *after,
                value: after_value,
            },
            distance: 0.0,
        });
    }
    let before_index = index.checked_sub(1)?;
    let before = keys.get(before_index)?;
    let before_value = points.get(before_index)?.y;
    let span = (*after - *before).as_seconds_f64();
    debug_assert!(span > 0.0, "the moment lies between two ascending keys");
    let fraction = (moment - *before).as_seconds_f64() / span;
    let value = match run.period() {
        Some(period) => {
            period.normalize(before_value + period.signed_arc(before_value, after_value) * fraction)
        }
        None => before_value + (after_value - before_value) * fraction,
    };
    Some(RunValue {
        value: SeriesValue {
            time: moment,
            value,
        },
        distance: 0.0,
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;
    use gt_egui_mipmap::{KeyedSample, WrapPeriod};

    use super::*;

    fn at_second(second: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + TimeDelta::seconds(second)
    }

    /// One run of samples, at the second and value of each pair.
    fn run(samples: &[(i64, f64)]) -> KeyedMipMap<DateTime<Utc>> {
        KeyedMipMap::build(
            samples.iter().map(|(second, value)| {
                KeyedSample::new([*second as f64, *value], at_second(*second))
            }),
        )
    }

    /// One run of samples whose values wrap at the period.
    fn wrapping_run(samples: &[(i64, f64)], period: WrapPeriod) -> KeyedMipMap<DateTime<Utc>> {
        KeyedMipMap::build_with_period(
            samples.iter().map(|(second, value)| {
                KeyedSample::new([*second as f64, *value], at_second(*second))
            }),
            Some(period),
        )
    }

    #[test]
    fn a_moment_at_a_sample_holds_that_samples_value() {
        let samples = run(&[(0, 1.0), (10, 3.0)]);
        let value = value_at_runs(&[&samples], at_second(10)).expect("a sample value");
        assert_eq!(value.value, 3.0);
        assert_eq!(value.time, at_second(10));
    }

    #[test]
    fn a_moment_between_two_samples_holds_their_interpolation() {
        let samples = run(&[(0, 1.0), (10, 3.0)]);
        let value = value_at_runs(&[&samples], at_second(5)).expect("an interpolated value");
        assert_eq!(value.value, 2.0);
        assert_eq!(value.time, at_second(5));
    }

    #[test]
    fn a_moment_beside_the_samples_holds_the_nearest_one() {
        let samples = run(&[(10, 3.0), (20, 5.0)]);
        let before = value_at_runs(&[&samples], at_second(4)).expect("a value before the run");
        assert_eq!(before.value, 3.0);
        assert_eq!(before.time, at_second(10));
        let after = value_at_runs(&[&samples], at_second(24)).expect("a value after the run");
        assert_eq!(after.value, 5.0);
        assert_eq!(after.time, at_second(20));
    }

    #[test]
    fn an_angular_series_interpolates_across_its_wrap() {
        let samples = wrapping_run(&[(0, 359.0), (10, 1.0)], WrapPeriod::full_turn_degrees());
        let value = value_at_runs(&[&samples], at_second(5)).expect("a value");
        assert_eq!(value.value, 0.0, "the short arc around the circle");
    }

    #[test]
    fn two_samples_sharing_a_moment_hold_the_earlier_value() {
        let samples = run(&[(0, 1.0), (10, 2.0), (10, 3.0)]);
        let value = value_at_runs(&[&samples], at_second(10)).expect("a value");
        assert_eq!(value.value, 2.0, "the earlier sample holds the moment");
    }

    #[test]
    fn a_series_whose_clock_steps_back_never_interpolates_across_the_step() {
        let first = run(&[(0, 1.0), (10, 2.0)]);
        let second = run(&[(5, 4.0), (15, 5.0)]);
        let value = value_at_runs(&[&first, &second], at_second(7)).expect("a value");
        assert_eq!(value.value, 4.2, "the later run holds the moment");
    }

    #[test]
    fn a_moment_outside_every_run_holds_the_nearest_sample() {
        let first = run(&[(0, 1.0), (10, 2.0)]);
        let second = run(&[(5, 4.0), (15, 5.0)]);
        let value = value_at_runs(&[&first, &second], at_second(30)).expect("a value");
        assert_eq!(value.value, 5.0);
        assert_eq!(value.time, at_second(15));
    }

    proptest::proptest! {
        /// A moment between two samples of an ascending run holds a value
        /// between the values of those two samples.
        #[test]
        fn a_moment_between_two_samples_holds_a_value_between_them(
            values in proptest::collection::vec(-1000.0_f64..1000.0, 2..8),
            start in 0_i64..1000,
            step in 1_i64..10,
            index in 0_usize..7,
            tenths in 0_u32..=10,
        ) {
            let index = index % (values.len() - 1);
            let samples: Vec<(i64, f64)> = values
                .iter()
                .enumerate()
                .map(|(sample, value)| (start + sample as i64 * step, *value))
                .collect();
            let run = run(&samples);
            let second = start + index as i64 * step;
            let moment = DateTime::UNIX_EPOCH
                + TimeDelta::milliseconds(second * 1000 + i64::from(tenths) * 100);

            let value = value_at_runs(&[&run], moment).expect("a value");
            let before = samples[index].1;
            let after = samples[index + 1].1;
            let (low, high) = if before <= after { (before, after) } else { (after, before) };
            let tolerance = 1e-9 * (1.0 + high.abs());
            proptest::prop_assert!(
                value.value >= low - tolerance && value.value <= high + tolerance,
                "{} lies outside the samples {} and {}",
                value.value,
                before,
                after
            );
        }
    }
}
