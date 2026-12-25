use std::borrow::Cow;

use geotrace_sdk_units::{MPS_PER_KMH, MPS_PER_KNOT};
use jiff::SignedDuration;

use crate::error::Error;

/// A point in time, wrapping [`jiff::Timestamp`].
///
/// Construct from a raw integer count with one of the explicit unit
/// constructors, each of which rejects a count outside the range a UTC
/// timestamp covers. A [`jiff::Timestamp`] converts into `Timestamp` via
/// [`From`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp(jiff::Timestamp);

impl Timestamp {
    pub fn try_from_unix_seconds(seconds: i64) -> Result<Self, Error> {
        jiff::Timestamp::from_second(seconds).ok().map(Self).ok_or(
            Error::TimestampCountOutOfRange {
                count: seconds,
                unit: "seconds",
            },
        )
    }

    pub fn try_from_unix_millis(millis: i64) -> Result<Self, Error> {
        jiff::Timestamp::from_millisecond(millis)
            .ok()
            .map(Self)
            .ok_or(Error::TimestampCountOutOfRange {
                count: millis,
                unit: "milliseconds",
            })
    }

    pub fn try_from_unix_micros(micros: i64) -> Result<Self, Error> {
        jiff::Timestamp::from_microsecond(micros)
            .ok()
            .map(Self)
            .ok_or(Error::TimestampCountOutOfRange {
                count: micros,
                unit: "microseconds",
            })
    }

    /// The count is truncated towards zero to whole microseconds, the
    /// resolution a `.gtd` file stores: 1999 nanoseconds is 1 microsecond and
    /// -1999 nanoseconds is -1 microsecond.
    pub fn try_from_unix_nanos(nanos: i64) -> Result<Self, Error> {
        jiff::Timestamp::from_microsecond(nanos / 1_000)
            .ok()
            .map(Self)
            .ok_or(Error::TimestampCountOutOfRange {
                count: nanos,
                unit: "nanoseconds",
            })
    }

    /// Parse an ISO 8601 / RFC 3339 timestamp from a string.
    pub fn try_from_iso8601(s: impl AsRef<str>) -> Result<Self, Error> {
        let s = s.as_ref();
        parse_iso8601_timestamp(s)
            .map(Self)
            .map_err(|reason| Error::ParseError {
                unit: "Timestamp (ISO 8601)",
                input: s.to_owned(),
                reason,
            })
    }
}

impl From<jiff::Timestamp> for Timestamp {
    fn from(ts: jiff::Timestamp) -> Self {
        Self(ts)
    }
}

impl From<Timestamp> for jiff::Timestamp {
    fn from(ts: Timestamp) -> Self {
        ts.0
    }
}

/// An angle, stored internally as degrees.
///
/// Construct with [`Angle::degrees`] or [`Angle::radians`].
/// Read back with [`Angle::as_degrees`] or [`Angle::as_radians`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Angle(f64);

impl Angle {
    pub fn degrees(v: f64) -> Self {
        Self(v)
    }

    pub fn radians(v: f64) -> Self {
        Self(v.to_degrees())
    }

    pub fn as_degrees(self) -> f64 {
        self.0
    }

    pub fn as_radians(self) -> f64 {
        self.0.to_radians()
    }

    /// The shortest signed arc from `self` to `other`, in [-180, 180)
    /// degrees, so a heading step from 359° to 1° reads as +2°, not -358°.
    pub fn signed_arc_to(self, other: Angle) -> Angle {
        Angle((other.0 - self.0 + 180.0).rem_euclid(360.0) - 180.0)
    }

    pub(crate) fn wrapped_to_plus_minus_180_degrees(self) -> Self {
        Self((self.0 + 180.0).rem_euclid(360.0) - 180.0)
    }

    /// Parse a decimal degree value from a string.
    pub fn try_from_degrees_str(s: impl AsRef<str>) -> Result<Self, Error> {
        let s = s.as_ref();
        s.parse::<f64>()
            .map(Self::degrees)
            .map_err(|e| Error::ParseError {
                unit: "Angle (degrees)",
                input: s.to_owned(),
                reason: e.to_string(),
            })
    }
}

impl From<uom::si::f64::Angle> for Angle {
    fn from(a: uom::si::f64::Angle) -> Self {
        Self(a.get::<uom::si::angle::degree>())
    }
}

/// A speed, stored internally as metres per second.
///
/// Construct with [`Velocity::meter_per_second`], [`Velocity::kilometer_per_hour`],
/// or [`Velocity::knot`]. Read back with the matching `as_*` getter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Velocity(f64);

impl Velocity {
    pub fn meter_per_second(v: f64) -> Self {
        Self(v)
    }

    pub fn kilometer_per_hour(v: f64) -> Self {
        Self(v * MPS_PER_KMH)
    }

    pub fn knot(v: f64) -> Self {
        Self(v * MPS_PER_KNOT)
    }

    pub fn as_meters_per_second(self) -> f64 {
        self.0
    }

    pub fn as_kilometers_per_hour(self) -> f64 {
        self.0 / MPS_PER_KMH
    }

    pub fn as_knots(self) -> f64 {
        self.0 / MPS_PER_KNOT
    }

    /// Parse a km/h value from a string.
    pub fn try_from_kmh_str(s: impl AsRef<str>) -> Result<Self, Error> {
        let s = s.as_ref();
        s.parse::<f64>()
            .map(Self::kilometer_per_hour)
            .map_err(|e| Error::ParseError {
                unit: "Velocity (km/h)",
                input: s.to_owned(),
                reason: e.to_string(),
            })
    }

    /// Parse a knots value from a string.
    pub fn try_from_knots_str(s: impl AsRef<str>) -> Result<Self, Error> {
        let s = s.as_ref();
        s.parse::<f64>()
            .map(Self::knot)
            .map_err(|e| Error::ParseError {
                unit: "Velocity (knots)",
                input: s.to_owned(),
                reason: e.to_string(),
            })
    }
}

impl From<uom::si::f64::Velocity> for Velocity {
    fn from(v: uom::si::f64::Velocity) -> Self {
        Self(v.get::<uom::si::velocity::meter_per_second>())
    }
}

fn parse_iso8601_timestamp(s: &str) -> Result<jiff::Timestamp, String> {
    let (normalized, is_leap_second) = normalize_iso8601_for_jiff(s);
    let parsed = normalized
        .parse::<jiff::Timestamp>()
        .map_err(|err| err.to_string())?;
    if is_leap_second {
        parsed
            .checked_add(SignedDuration::from_secs(1))
            .map_err(|err| err.to_string())
    } else {
        Ok(parsed)
    }
}

/// Jiff's parser rejects more than 9 fractional digits and clamps a leap second
/// (second 60) to second 59. [`Timestamp::try_from_iso8601`] truncates digits
/// past nanoseconds and advances a leap second to the following second.
fn normalize_iso8601_for_jiff(s: &str) -> (Cow<'_, str>, bool) {
    let Some(sep_idx) = s.find(['T', 't', ' ']) else {
        return (Cow::Borrowed(s), false);
    };
    let Some(time_and_tz) = s.get(sep_idx + 1..) else {
        return (Cow::Borrowed(s), false);
    };
    let [_, _, b':', _, _, b':', sec_tens, sec_ones, rest @ ..] = time_and_tz.as_bytes() else {
        return (Cow::Borrowed(s), false);
    };
    let is_leap_second = [*sec_tens, *sec_ones] == *b"60";
    let Some((&sep, tail)) = rest.split_first() else {
        return (Cow::Borrowed(s), is_leap_second);
    };
    if sep != b'.' && sep != b',' {
        return (Cow::Borrowed(s), is_leap_second);
    }
    let frac_digits = tail.iter().take_while(|b| b.is_ascii_digit()).count();
    if frac_digits <= MAX_JIFF_FRACTION_DIGITS {
        return (Cow::Borrowed(s), is_leap_second);
    }
    let frac_start = s.len() - tail.len();
    let keep_end = frac_start + MAX_JIFF_FRACTION_DIGITS;
    let skip_end = frac_start + frac_digits;
    let (Some(prefix), Some(suffix)) = (s.get(..keep_end), s.get(skip_end..)) else {
        return (Cow::Borrowed(s), is_leap_second);
    };
    let mut normalized = String::with_capacity(prefix.len() + suffix.len());
    normalized.push_str(prefix);
    normalized.push_str(suffix);
    (Cow::Owned(normalized), is_leap_second)
}

const MAX_JIFF_FRACTION_DIGITS: usize = 9;
