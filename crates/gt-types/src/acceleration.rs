//! Acceleration derived from the velocity of consecutive fixes.

/// A velocity reading with the time of the fix it was recorded at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VelocitySample {
    /// Fix time in seconds since the Unix epoch.
    pub time_secs: f64,
    /// Velocity over ground in meters per second.
    pub velocity_mps: f64,
}

/// The acceleration in m/s² at `index` of the samples `sample` reads.
///
/// It is the difference between the velocity at `index` and at `index - 1`,
/// divided by the time step between them.
///
/// `None` when `index` has no previous fix, when a fix has no sample, when a
/// time or a velocity is not finite, when the time step does not advance or
/// overflows, or when the quotient is not finite.
pub fn acceleration_at(
    sample: impl Fn(usize) -> Option<VelocitySample>,
    index: usize,
) -> Option<f64> {
    let current = sample(index)?;
    let previous = sample(index.checked_sub(1)?)?;
    if !current.time_secs.is_finite()
        || !previous.time_secs.is_finite()
        || !current.velocity_mps.is_finite()
        || !previous.velocity_mps.is_finite()
    {
        return None;
    }
    let time_step = current.time_secs - previous.time_secs;
    if !time_step.is_finite() || time_step <= 0.0 {
        return None;
    }
    let accel = (current.velocity_mps - previous.velocity_mps) / time_step;
    accel.is_finite().then_some(accel)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::positive_acceleration(
        Some(VelocitySample { time_secs: 10.0, velocity_mps: 4.0 }),
        Some(VelocitySample { time_secs: 12.0, velocity_mps: 10.0 }),
        Some(3.0),
    )]
    #[case::negative_acceleration(
        Some(VelocitySample { time_secs: 10.0, velocity_mps: 10.0 }),
        Some(VelocitySample { time_secs: 14.0, velocity_mps: 2.0 }),
        Some(-2.0),
    )]
    #[case::missing_current_sample(
        Some(VelocitySample { time_secs: 10.0, velocity_mps: 4.0 }),
        None,
        None,
    )]
    #[case::missing_previous_sample(
        None,
        Some(VelocitySample { time_secs: 12.0, velocity_mps: 10.0 }),
        None,
    )]
    #[case::zero_time_step(
        Some(VelocitySample { time_secs: 10.0, velocity_mps: 4.0 }),
        Some(VelocitySample { time_secs: 10.0, velocity_mps: 8.0 }),
        None,
    )]
    #[case::backward_time_step(
        Some(VelocitySample { time_secs: 10.0, velocity_mps: 4.0 }),
        Some(VelocitySample { time_secs: 9.5, velocity_mps: 8.0 }),
        None,
    )]
    #[case::non_finite_velocity(
        Some(VelocitySample { time_secs: 10.0, velocity_mps: 4.0 }),
        Some(VelocitySample { time_secs: 11.0, velocity_mps: f64::NAN }),
        None,
    )]
    #[case::non_finite_time(
        Some(VelocitySample { time_secs: 10.0, velocity_mps: 4.0 }),
        Some(VelocitySample { time_secs: f64::INFINITY, velocity_mps: 8.0 }),
        None,
    )]
    #[case::overflowing_quotient(
        Some(VelocitySample { time_secs: 0.0, velocity_mps: -f64::MAX }),
        Some(VelocitySample { time_secs: 1.0, velocity_mps: f64::MAX }),
        None,
    )]
    fn acceleration_at_differences_the_velocity_over_an_advancing_time_step(
        #[case] previous: Option<VelocitySample>,
        #[case] current: Option<VelocitySample>,
        #[case] expected: Option<f64>,
    ) {
        let samples = [previous, current];
        assert_eq!(
            acceleration_at(|index| samples.get(index).copied().flatten(), 1),
            expected
        );
    }

    #[test]
    fn acceleration_at_the_first_fix_has_no_previous_sample() {
        let samples = [Some(VelocitySample {
            time_secs: 10.0,
            velocity_mps: 4.0,
        })];
        assert_eq!(
            acceleration_at(|index| samples.get(index).copied().flatten(), 0),
            None
        );
    }
}
