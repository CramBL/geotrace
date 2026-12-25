use geo_types::{Coord, Point};
use jiff::SignedDuration;
use uom::si::f64::{Angle, Velocity};
use uom::si::velocity::{kilometer_per_hour, meter_per_second};

use crate::acceleration::VelocitySample;
use crate::coordinates::{Latitude, Longitude, RecordedLatitude, RecordedLongitude};
use crate::time_types::{FixTimestamp, GpsTime, SysTime};
use crate::{
    BootClockBackwardStep, BootTime, SystemBootComparison, SystemBootDelta, SystemBootTimePair,
};

pub fn to_linestring(tpvs: &[TimePositionVelocity]) -> geo_types::LineString<f64> {
    tpvs.iter().map(Coord::from).collect()
}

/// A GPS fix: time, position, optional heading and speed.
///
/// `heading` is `None` when direction is unreported.
///
/// `sys_time` is the host system-clock timestamp at the moment of the fix, when
/// available. Use [`TimePositionVelocity::gps_system_clock_offset`] to compute
/// the GPS/system-clock offset - direct arithmetic between the two fields is a
/// compile-time error.
#[derive(bon::Builder, Debug, Clone, Copy)]
pub struct TimePositionVelocity {
    /// Pass a [`GpsTime`] to record that the receiver's own clock stamped this
    /// fix.
    #[builder(into)]
    pub(crate) time: FixTimestamp,
    /// Pass a [`Latitude`] for a coordinate known to be in range.
    #[builder(into)]
    pub(crate) lat: RecordedLatitude,
    /// Pass a [`Longitude`] for a coordinate known to be in range.
    #[builder(into)]
    pub(crate) lon: RecordedLongitude,
    pub(crate) velocity: Option<Velocity>,
    /// Compass heading in \[0°, 360°). `None` means unreported direction.
    pub(crate) heading: Option<Angle>,
    /// Host system-clock timestamp at the time of the fix.
    /// `None` when the host did not record a system timestamp.
    pub(crate) sys_time: Option<SysTime>,
    pub(crate) boot_time: Option<BootTime>,
    pub(crate) system_boot_comparison: Option<SystemBootComparison>,
    pub(crate) boot_clock_backward_step: Option<BootClockBackwardStep>,
    pub(crate) debug_time_repair_threshold: Option<SignedDuration>,
    pub(crate) eph_m: Option<f32>,
}

impl TimePositionVelocity {
    /// Receiver time when recorded, otherwise host time.
    /// Clock origin is independent of navigation state.
    pub fn time(&self) -> GpsTime {
        match self.time {
            FixTimestamp::FromGpsReceiver(gps) => gps,
            FixTimestamp::FromHostClock(host) => GpsTime::from_utc(host.utc()),
        }
    }

    /// The receiver timestamp, `None` when unreported.
    pub fn gps_time(&self) -> Option<GpsTime> {
        match self.time {
            FixTimestamp::FromGpsReceiver(gps) => Some(gps),
            FixTimestamp::FromHostClock(_) => None,
        }
    }

    /// GPS−system clock offset at this fix, positive when the GPS clock is
    /// ahead of the host clock.
    ///
    /// `None` unless both clocks stamped the fix.
    pub fn gps_system_clock_offset(&self) -> Option<SignedDuration> {
        Some(self.gps_time()?.offset_from_sys(self.sys_time?))
    }
    pub fn lat(&self) -> RecordedLatitude {
        self.lat
    }
    pub fn lon(&self) -> RecordedLongitude {
        self.lon
    }

    /// Where the receiver placed this fix, `None` unless both of its
    /// coordinates are in range.
    pub fn position(&self) -> Option<(Latitude, Longitude)> {
        Some((self.lat.valid()?, self.lon.valid()?))
    }

    /// How many of the fix's two coordinate axes the receiver wrote outside
    /// their range, NaN counting as outside.
    pub fn invalid_coordinate_count(&self) -> u32 {
        u32::from(self.lat.valid().is_none()) + u32::from(self.lon.valid().is_none())
    }

    pub fn velocity(&self) -> Option<Velocity> {
        self.velocity
    }

    pub fn velocity_kmh(&self) -> Option<f64> {
        self.velocity.map(|v| v.get::<kilometer_per_hour>())
    }

    /// The velocity of this fix with the time it was recorded at, `None` when
    /// the receiver reported no velocity.
    pub fn velocity_sample(&self) -> Option<VelocitySample> {
        Some(VelocitySample {
            time_secs: self.time().as_secs_f64_with_subseconds(),
            velocity_mps: self.velocity?.get::<meter_per_second>(),
        })
    }

    pub fn heading(&self) -> Option<Angle> {
        self.heading
    }
    /// Host system-clock timestamp, if recorded alongside the GPS fix.
    ///
    /// Use [`Self::gps_system_clock_offset`] to compute the GPS/system-clock
    /// offset.
    pub fn sys_time(&self) -> Option<SysTime> {
        self.sys_time
    }

    pub fn boot_time(&self) -> Option<BootTime> {
        self.boot_time
    }

    pub fn system_boot_comparison(&self) -> Option<SystemBootComparison> {
        self.system_boot_comparison
    }

    pub fn system_boot_delta(&self) -> Option<SystemBootDelta> {
        self.system_boot_comparison
            .map(|comparison| comparison.delta)
    }

    pub fn boot_clock_backward_step(&self) -> Option<BootClockBackwardStep> {
        self.boot_clock_backward_step
    }

    pub fn debug_time_repair_threshold(&self) -> Option<SignedDuration> {
        self.debug_time_repair_threshold
    }

    pub fn system_boot_time_pair(&self) -> Option<SystemBootTimePair> {
        Some(SystemBootTimePair {
            system_time: self.sys_time?,
            boot_time: self.boot_time?,
        })
    }

    /// Estimated horizontal position accuracy in metres, as reported by the GPS receiver.
    ///
    /// `None` when the receiver did not report an accuracy estimate.
    pub fn eph_m(&self) -> Option<f32> {
        self.eph_m
    }
}

impl From<&TimePositionVelocity> for Coord<f64> {
    fn from(tpv: &TimePositionVelocity) -> Self {
        Coord {
            x: tpv.lon().as_written(),
            y: tpv.lat().as_written(),
        }
    }
}

impl From<&TimePositionVelocity> for Point<f64> {
    fn from(tpv: &TimePositionVelocity) -> Self {
        Point::from(Coord::from(tpv))
    }
}

#[cfg(test)]
mod tests {
    use jiff::{SignedDuration, Timestamp};
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::both_in_range(55.0, 12.0, true)]
    #[case::latitude_past_the_pole(91.0, 12.0, false)]
    #[case::longitude_past_the_antimeridian(55.0, -181.0, false)]
    #[case::neither_in_range(f64::NAN, f64::NAN, false)]
    fn a_fix_has_a_position_only_when_both_its_coordinates_are_in_range(
        #[case] lat_degrees: f64,
        #[case] lon_degrees: f64,
        #[case] expected_position: bool,
    ) {
        let tpv = TimePositionVelocity::builder()
            .time(GpsTime::from_utc(Timestamp::UNIX_EPOCH))
            .lat(RecordedLatitude::from_degrees(lat_degrees))
            .lon(RecordedLongitude::from_degrees(lon_degrees))
            .build();

        assert_eq!(tpv.position().is_some(), expected_position);
    }

    fn fix(time: FixTimestamp, sys_time: Option<SysTime>) -> TimePositionVelocity {
        TimePositionVelocity::builder()
            .time(time)
            .lat(Latitude::new(55.0))
            .lon(Longitude::new(12.0))
            .maybe_sys_time(sys_time)
            .build()
    }

    #[rstest]
    #[case::absent(None, None)]
    #[case::system_only(Some(SysTime::from_utc(Timestamp::UNIX_EPOCH)), None)]
    #[case::boot_only(None, Some(BootTime::from_micros(0).expect("valid boot time")))]
    #[case::complete(Some(SysTime::from_utc(Timestamp::UNIX_EPOCH)), Some(BootTime::from_micros(0).expect("valid boot time")))]
    fn system_boot_pair_requires_both_recorded_clocks(
        #[case] system_time: Option<SysTime>,
        #[case] boot_time: Option<BootTime>,
    ) {
        let point = TimePositionVelocity::builder()
            .time(GpsTime::from_utc(Timestamp::UNIX_EPOCH))
            .lat(Latitude::new(55.0))
            .lon(Longitude::new(12.0))
            .maybe_sys_time(system_time)
            .maybe_boot_time(boot_time)
            .build();

        assert_eq!(point.boot_time(), boot_time);
        assert_eq!(
            point.system_boot_time_pair(),
            system_time.zip(boot_time).map(|(system_time, boot_time)| {
                SystemBootTimePair {
                    system_time,
                    boot_time,
                }
            })
        );
    }

    #[test]
    fn a_host_only_fix_with_boot_time_has_a_system_boot_pair() {
        let host = SysTime::from_utc(Timestamp::UNIX_EPOCH);
        let boot = BootTime::from_micros(0).expect("valid boot time");
        let point = TimePositionVelocity::builder()
            .time(FixTimestamp::FromHostClock(host))
            .lat(Latitude::new(55.0))
            .lon(Longitude::new(12.0))
            .sys_time(host)
            .boot_time(boot)
            .build();

        assert_eq!(
            point.system_boot_time_pair(),
            Some(SystemBootTimePair {
                system_time: host,
                boot_time: boot,
            })
        );
        assert_eq!(
            fix(GpsTime::from_utc(Timestamp::UNIX_EPOCH).into(), None).boot_time(),
            None
        );
    }

    /// No offset can be measured from a fix the host clock stamped on its own,
    /// however far the two clocks stand apart elsewhere in the recording.
    #[test]
    fn only_a_fix_the_receiver_stamped_has_a_gps_system_clock_offset() {
        const GPS_AHEAD_MS: i64 = 600;
        let stamped_at = Timestamp::from_second(1_700_000_000).unwrap();
        let host = SysTime::from_utc(stamped_at);
        let gps = GpsTime::from_utc(stamped_at + SignedDuration::from_millis(GPS_AHEAD_MS));

        assert_eq!(
            fix(gps.into(), Some(host))
                .gps_system_clock_offset()
                .map(|offset| offset.as_millis()),
            Some(i128::from(GPS_AHEAD_MS))
        );
        assert_eq!(
            fix(FixTimestamp::FromHostClock(host), Some(host)).gps_system_clock_offset(),
            None
        );
        assert_eq!(fix(gps.into(), None).gps_system_clock_offset(), None);
    }
}
