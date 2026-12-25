//! Newtype wrappers that prevent GPS time and system time from being silently
//! conflated.
//!
//! A GPS receiver maintains its own clock (`GpsTime`) that can drift from the
//! host OS clock (`SysTime`) by hundreds of milliseconds or more.  Mixing the
//! two in arithmetic produces silently-incorrect durations.  These newtypes
//! make the clock domain explicit and block cross-domain subtraction at compile
//! time.
//!
//! # Public surface
//!
//! These types are internal to the workspace (not re-exported by `geotrace-sdk`).
//! The `geotrace-sdk` public API accepts and returns plain [`Timestamp`] values,
//! and conversions happen at the `gt-loader` boundary.
//!
//! # Cross-domain operations
//!
//! When you genuinely need the GPS/sys-clock offset, use
//! [`GpsTime::offset_from_sys`] - a reader sees from the explicit name that the
//! measurement crosses the two clock domains.

use std::fmt;
use std::ops::Sub;

use jiff::{SignedDuration, Timestamp};

use crate::BootTime;

pub fn floored_unix_second(timestamp: Timestamp) -> i64 {
    timestamp.as_second() - i64::from(timestamp.subsec_nanosecond() < 0)
}

/// Unix seconds with the sub-second fraction, the conversion both clock types
/// read their timestamps through.
fn secs_f64_with_subseconds(ts: Timestamp) -> f64 {
    ts.as_second() as f64 + f64::from(ts.subsec_nanosecond()) / NANOS_PER_SEC
}

/// A timestamp from the GPS receiver clock.
///
/// GPS time and system time are different clocks. Use [`SysTime`] for host
/// system-clock timestamps.  Subtracting a `GpsTime` from a `SysTime` (or
/// vice-versa) is a compile-time error - use [`GpsTime::offset_from_sys`] for
/// intentional cross-domain comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GpsTime(Timestamp);

impl GpsTime {
    /// Wrap a [`Timestamp`] known to originate from the GPS receiver clock.
    #[inline]
    pub fn from_utc(ts: Timestamp) -> Self {
        Self(ts)
    }

    #[inline]
    pub fn utc(self) -> Timestamp {
        self.0
    }

    /// Signed duration `self − other` within the GPS clock domain.
    #[inline]
    pub fn signed_duration_since(self, other: GpsTime) -> SignedDuration {
        self.0.duration_since(other.0)
    }

    /// GPS/sys-clock offset: `GPS − sys`.
    ///
    /// A positive value means the GPS clock is ahead of the system clock.
    /// This is the only sanctioned way to compare across clock domains.
    #[inline]
    pub fn offset_from_sys(self, sys: SysTime) -> SignedDuration {
        self.0.duration_since(sys.0)
    }

    /// Unix timestamp as `f64` seconds, floored to a whole second, for use in
    /// float-based plot axes.
    ///
    /// Fixes less than a second apart share one value here: use
    /// [`GpsTime::as_secs_f64_with_subseconds`] wherever they must stay
    /// distinct.
    #[inline]
    pub fn as_secs_f64(self) -> f64 {
        floored_unix_second(self.0) as f64
    }

    /// Unix timestamp as `f64` seconds, keeping the sub-second fraction.
    ///
    /// This is what a rate or a window computed over fixes faster than 1 Hz
    /// needs. [`GpsTime::as_secs_f64`] is the whole-second form.
    #[inline]
    pub fn as_secs_f64_with_subseconds(self) -> f64 {
        secs_f64_with_subseconds(self.0)
    }
}

/// A start/end span in the GPS-time domain, the GPS-clock counterpart of
/// [`TimeRange`](crate::TimeRange).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpsTimeRange {
    pub start: GpsTime,
    pub end: GpsTime,
}

impl GpsTimeRange {
    pub fn new(start: GpsTime, end: GpsTime) -> Self {
        Self { start, end }
    }
}

impl Sub<GpsTime> for GpsTime {
    type Output = SignedDuration;

    #[inline]
    fn sub(self, rhs: GpsTime) -> SignedDuration {
        self.signed_duration_since(rhs)
    }
}

impl fmt::Display for GpsTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A timestamp from the host system (OS) clock.
///
/// System time and GPS time are different clocks. Use [`GpsTime`] for GPS
/// receiver timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SysTime(Timestamp);

impl SysTime {
    /// Wrap a [`Timestamp`] known to originate from the host system clock.
    #[inline]
    pub fn from_utc(ts: Timestamp) -> Self {
        Self(ts)
    }

    #[inline]
    pub fn utc(self) -> Timestamp {
        self.0
    }

    /// Signed duration `self − other` within the system clock domain.
    #[inline]
    pub fn signed_duration_since(self, other: SysTime) -> SignedDuration {
        self.0.duration_since(other.0)
    }

    /// Unix timestamp as `f64` seconds, keeping the sub-second fraction.
    ///
    /// The same conversion as [`GpsTime::as_secs_f64_with_subseconds`]: a value
    /// from either clock compares against the other.
    #[inline]
    pub fn as_secs_f64_with_subseconds(self) -> f64 {
        secs_f64_with_subseconds(self.0)
    }
}

impl Sub<SysTime> for SysTime {
    type Output = SignedDuration;

    #[inline]
    fn sub(self, rhs: SysTime) -> SignedDuration {
        self.signed_duration_since(rhs)
    }
}

impl fmt::Display for SysTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Clock origin is independent of navigation state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixTimestamp {
    FromGpsReceiver(GpsTime),
    /// Host timestamp recorded without a receiver timestamp.
    FromHostClock(SysTime),
}

impl From<GpsTime> for FixTimestamp {
    fn from(gps: GpsTime) -> Self {
        Self::FromGpsReceiver(gps)
    }
}

/// The time of one event marker.
///
/// The producer supplies the host timestamp and, when it recorded one, the
/// boot-clock reading of the same moment.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct EventTime {
    /// The host timestamp of the event.
    pub sys_time: SysTime,
    /// The boot-clock reading recorded with the event.
    pub boot_time: Option<BootTime>,
}

impl EventTime {
    pub fn new(sys_time: SysTime, boot_time: Option<BootTime>) -> Self {
        Self {
            sys_time,
            boot_time,
        }
    }

    #[inline]
    pub fn utc(self) -> Timestamp {
        self.sys_time.utc()
    }
}

const NANOS_PER_SEC: f64 = 1e9;

#[cfg(test)]
mod tests {
    use super::*;

    fn gps(ms: i64) -> GpsTime {
        GpsTime::from_utc(Timestamp::from_millisecond(ms).expect("valid"))
    }

    fn sys(ms: i64) -> SysTime {
        SysTime::from_utc(Timestamp::from_millisecond(ms).expect("valid"))
    }

    #[test]
    fn gps_sub_gps_gives_duration() {
        let a = gps(2000);
        let b = gps(1000);
        assert_eq!((a - b).as_millis(), 1000);
        assert_eq!((b - a).as_millis(), -1000);
    }

    #[test]
    fn sys_sub_sys_gives_duration() {
        let a = sys(3000);
        let b = sys(1000);
        assert_eq!((a - b).as_millis(), 2000);
    }

    #[rstest::rstest]
    #[case::gps_ahead(1000, 400, 600)]
    #[case::sys_ahead(400, 1000, -600)]
    #[case::sys_ahead_over_a_second(500, 2000, -1500)]
    fn offset_from_sys_is_the_gps_time_less_the_system_time(
        #[case] gps_millis: i64,
        #[case] sys_millis: i64,
        #[case] expected_offset_millis: i128,
    ) {
        assert_eq!(
            gps(gps_millis).offset_from_sys(sys(sys_millis)).as_millis(),
            expected_offset_millis
        );
    }

    #[test]
    fn signed_duration_since() {
        let later = gps(2000);
        let earlier = gps(500);
        assert_eq!(later.signed_duration_since(earlier).as_millis(), 1500);
    }

    #[rstest::rstest]
    #[case::pre_epoch_fractional("1969-12-31T23:59:59.5Z".parse().unwrap(), -1)]
    #[case::pre_epoch_whole("1969-12-31T23:59:59Z".parse().unwrap(), -1)]
    #[case::unix_epoch(Timestamp::UNIX_EPOCH, 0)]
    #[case::post_epoch_fractional("1970-01-01T00:00:00.5Z".parse().unwrap(), 0)]
    fn floored_unix_second_floors_pre_epoch_subseconds(
        #[case] input: Timestamp,
        #[case] expected: i64,
    ) {
        assert_eq!(floored_unix_second(input), expected);
        assert_eq!(GpsTime::from_utc(input).as_secs_f64(), expected as f64);
    }

    #[rstest::rstest]
    #[case::whole_second(1_700_000_000_000, 1_700_000_000.0)]
    #[case::sub_second(1_700_000_000_250, 1_700_000_000.25)]
    #[case::before_the_epoch(-1500, -1.5)]
    #[case::half_second_before_the_epoch(-500, -0.5)]
    fn as_secs_f64_with_subseconds(#[case] millis: i64, #[case] expected_secs: f64) {
        assert_eq!(gps(millis).as_secs_f64_with_subseconds(), expected_secs);
        assert_eq!(sys(millis).as_secs_f64_with_subseconds(), expected_secs);
    }

    #[test]
    fn round_trip_utc() {
        let ts = Timestamp::now();
        assert_eq!(GpsTime::from_utc(ts).utc(), ts);
        assert_eq!(SysTime::from_utc(ts).utc(), ts);
    }
}
