//! Geomagnetic activity indices, as published by the GFZ Potsdam web service.
//!
//! Kp is the three-hourly planetary index every storm report quotes, and the
//! input to the NOAA G-scale. Hp30 is the same scale at 30-minute cadence,
//! and unlike Kp it is not capped at 9. GeoTrace resolves a value per fix
//! from the fix's own UTC time, so a recording can be read against what the
//! geomagnetic field was doing while it was made.
//!
//! One request covers one index over one UTC window, addressed by
//! [`index_url`]:
//!
//! ```text
//! https://kp.gfz.de/app/json/?start=2024-05-10T00:00:00Z&end=2024-05-11T00:00:00Z&index=Kp
//! ```
//!
//! The response holds parallel arrays: one value per period, the period start
//! times, and for Kp a status per value. [`wire`] parses them into
//! [`series::KpSeries`] and [`series::Hp30Series`]. For a window the service
//! has no values for, before an index begins or beyond its last published
//! period, it returns HTTP 200 with empty arrays.
//!
//! [`text`] holds the wording every surface showing a value uses.

use std::path::PathBuf;

use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

pub mod activity;
pub mod calendar;
pub mod reference;
pub mod series;
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
pub mod text;
pub mod transport;
pub mod wire;

/// One of the indices GeoTrace requests.
///
/// The variant names are the endpoint's `index` parameter values.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    strum::Display,
    strum::IntoStaticStr,
    strum::EnumCount,
    strum::EnumIter,
)]
pub enum GeomagneticIndex {
    /// The three-hourly planetary index, published since 1932.
    Kp,
    /// The half-hourly index on the Kp scale, published since 1985.
    Hp30,
}

impl GeomagneticIndex {
    /// The `index` parameter value, which is also the key the response's
    /// value array is under.
    pub fn wire_name(self) -> &'static str {
        self.into()
    }

    /// How long one published value covers.
    pub const fn period_length(self) -> SignedDuration {
        match self {
            Self::Kp => SignedDuration::from_hours(3),
            Self::Hp30 => SignedDuration::from_mins(30),
        }
    }

    /// [`period_length`](Self::period_length) written with its unit symbol.
    pub const fn period_length_with_unit_symbol(self) -> &'static str {
        match self {
            Self::Kp => "3h",
            Self::Hp30 => "30min",
        }
    }

    /// Start of the period covering `time`.
    ///
    /// Periods run from UTC midnight and both lengths divide the day evenly,
    /// so a period start is a whole multiple of the period length in Unix
    /// seconds. [`None`] for a time outside the representable range.
    pub fn period_start_covering(self, time: Timestamp) -> Option<Timestamp> {
        let seconds_per_period = self.period_length().as_secs();
        let whole_seconds = time.as_second() - i64::from(time.subsec_nanosecond() < 0);
        let periods = whole_seconds.div_euclid(seconds_per_period);
        Timestamp::from_second(periods.checked_mul(seconds_per_period)?).ok()
    }

    /// Whether the service publishes a status alongside each value.
    pub const fn publishes_status(self) -> bool {
        match self {
            Self::Kp => true,
            Self::Hp30 => false,
        }
    }

    /// First UTC day the index has values for. Kp reaches back to the
    /// International Polar Year of 1932, Hp30 to 1985.
    pub const fn coverage_start(self) -> Date {
        match self {
            Self::Kp => KP_COVERAGE_START,
            Self::Hp30 => HP30_COVERAGE_START,
        }
    }
}

/// The UTC window one request covers, inclusive of both ends: a request from
/// midnight to midnight also returns the following day's first period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeWindow {
    pub start: Timestamp,
    pub end: Timestamp,
}

impl TimeWindow {
    /// Midnight to the last second of `day`, so the response holds every
    /// period starting within the day and none of the next day's.
    pub fn covering_utc_day(day: Date) -> Self {
        let fallback = if day.year() < 0 {
            Timestamp::MIN
        } else {
            Timestamp::MAX
        };
        Self {
            start: Offset::UTC
                .to_timestamp(day.at(0, 0, 0, 0))
                .unwrap_or(fallback),
            end: Offset::UTC
                .to_timestamp(day.at(23, 59, 59, 0))
                .unwrap_or(fallback),
        }
    }
}

/// The URL of `index` over `window` on `base_url`, which must not end in a
/// slash.
pub fn index_url(base_url: &str, index: GeomagneticIndex, window: TimeWindow) -> String {
    format!(
        "{base_url}{INDEX_PATH}?start={start}&end={end}&index={index}",
        start = window.start.strftime(TIMESTAMP_FORMAT),
        end = window.end.strftime(TIMESTAMP_FORMAT),
    )
}

/// Read a timestamp as the endpoint writes them, `2024-05-10T00:00:00Z`, or
/// any other RFC 3339 time, converted to UTC.
pub fn parse_timestamp(timestamp: &str) -> Result<Timestamp, jiff::Error> {
    timestamp.parse()
}

/// One response captured under [`captures_dir`] by `just solar-captures`.
///
/// Captures are frozen once committed. A re-capture's diff is reviewed like
/// code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturedWindow {
    /// Identifies the capture on disk and on the capture command line.
    pub name: &'static str,
    pub index: GeomagneticIndex,
    /// Start of the capture window, as [`parse_timestamp`] reads it.
    pub start: &'static str,
    /// End of the capture window, as [`parse_timestamp`] reads it.
    pub end: &'static str,
    /// What this capture exists to exercise.
    pub purpose: &'static str,
}

impl CapturedWindow {
    /// The window that was requested, or the error in one of its declared
    /// timestamps.
    pub fn window(&self) -> Result<TimeWindow, jiff::Error> {
        Ok(TimeWindow {
            start: parse_timestamp(self.start)?,
            end: parse_timestamp(self.end)?,
        })
    }

    /// The file the response is captured to, under [`captures_dir`].
    pub fn file_name(&self) -> String {
        format!("{}.json", self.name)
    }
}

/// Directory holding the captured responses.
///
/// Resolved from the crate manifest dir, so it is only meaningful to
/// development tooling running inside the workspace, never to the shipped
/// application.
pub fn captures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("captures")
}

/// Base URL of the default index host. Configurable in settings, for a
/// self-hosted mirror or an offline copy.
pub const DEFAULT_BASE_URL: &str = "https://kp.gfz.de";

/// Path of the index endpoint, appended to the base URL.
const INDEX_PATH: &str = "/app/json/";

/// Timestamp format the endpoint's `start` and `end` parameters take, and the
/// format the response's period start times arrive in.
const TIMESTAMP_FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";

const KP_COVERAGE_START: Date = Date::constant(1932, 1, 1);
const HP30_COVERAGE_START: Date = Date::constant(1985, 1, 1);

/// The captured windows, in the order the manifest lists them.
pub const CAPTURED_WINDOWS: [CapturedWindow; 4] = [
    CapturedWindow {
        name: "kp-quiet",
        index: GeomagneticIndex::Kp,
        start: "2024-04-01T00:00:00Z",
        end: "2024-04-02T00:00:00Z",
        purpose: "a day no storm reached, the shape most responses have",
    },
    CapturedWindow {
        name: "kp-storm",
        index: GeomagneticIndex::Kp,
        start: "2024-05-10T00:00:00Z",
        end: "2024-05-12T00:00:00Z",
        purpose: "the May 2024 storm, where Kp reaches its ceiling of 9 and the G5 class",
    },
    CapturedWindow {
        name: "hp30-storm",
        index: GeomagneticIndex::Hp30,
        start: "2024-05-10T00:00:00Z",
        end: "2024-05-12T00:00:00Z",
        purpose: "the same storm at 30-minute cadence, with values above 9 and no status array",
    },
    CapturedWindow {
        name: "hp30-before-coverage",
        index: GeomagneticIndex::Hp30,
        start: "1980-01-01T00:00:00Z",
        end: "1980-01-02T00:00:00Z",
        purpose: "a window before Hp30 begins in 1985, returned as empty arrays with HTTP 200",
    },
];

/// File name of the capture manifest written beside the captures, recording
/// when each window was captured and what the service returned.
pub const CAPTURE_MANIFEST: &str = "capture.json";

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use strum::{EnumCount as _, IntoEnumIterator as _};

    use super::*;

    fn timestamp(text: &str) -> Timestamp {
        parse_timestamp(text).unwrap()
    }

    #[test]
    fn index_url_addresses_the_window_on_the_default_host() {
        let window = TimeWindow {
            start: timestamp("2024-05-10T00:00:00Z"),
            end: timestamp("2024-05-11T00:00:00Z"),
        };
        assert_eq!(
            index_url(DEFAULT_BASE_URL, GeomagneticIndex::Kp, window),
            "https://kp.gfz.de/app/json/?start=2024-05-10T00:00:00Z&end=2024-05-11T00:00:00Z&index=Kp"
        );
    }

    #[test]
    fn index_url_honors_the_configured_host_and_the_requested_index() {
        let window = TimeWindow {
            start: timestamp("1985-01-01T00:30:00Z"),
            end: timestamp("1985-01-01T06:00:00Z"),
        };
        assert_eq!(
            index_url("https://mirror.example", GeomagneticIndex::Hp30, window),
            "https://mirror.example/app/json/?start=1985-01-01T00:30:00Z&end=1985-01-01T06:00:00Z&index=Hp30"
        );
    }

    /// A window given in another offset is requested as the same instant in
    /// UTC.
    #[test]
    fn a_non_utc_timestamp_is_requested_in_utc() {
        let window = TimeWindow {
            start: timestamp("2024-05-10T02:00:00+02:00"),
            end: timestamp("2024-05-10T04:00:00+02:00"),
        };
        assert_eq!(
            index_url(DEFAULT_BASE_URL, GeomagneticIndex::Kp, window),
            "https://kp.gfz.de/app/json/?start=2024-05-10T00:00:00Z&end=2024-05-10T02:00:00Z&index=Kp"
        );
    }

    #[rstest]
    #[case(GeomagneticIndex::Kp, "Kp")]
    #[case(GeomagneticIndex::Hp30, "Hp30")]
    fn wire_names_are_the_endpoints_index_values(
        #[case] index: GeomagneticIndex,
        #[case] expected: &str,
    ) {
        assert_eq!(index.wire_name(), expected);
        assert_eq!(index.to_string(), expected);
    }

    #[rstest]
    #[case(GeomagneticIndex::Kp, SignedDuration::from_hours(3), "3h")]
    #[case(GeomagneticIndex::Hp30, SignedDuration::from_mins(30), "30min")]
    fn the_period_length_with_its_unit_symbol_states_the_period_length(
        #[case] index: GeomagneticIndex,
        #[case] length: SignedDuration,
        #[case] written: &str,
    ) {
        assert_eq!(index.period_length(), length);
        assert_eq!(index.period_length_with_unit_symbol(), written);
    }

    #[rstest]
    #[case::hp30_inside_a_period(
        GeomagneticIndex::Hp30,
        "2024-05-10T18:29:59Z",
        "2024-05-10T18:00:00Z"
    )]
    #[case::hp30_on_a_boundary(
        GeomagneticIndex::Hp30,
        "2024-05-10T18:30:00Z",
        "2024-05-10T18:30:00Z"
    )]
    #[case::kp_inside_a_period(
        GeomagneticIndex::Kp,
        "2024-05-10T20:59:59Z",
        "2024-05-10T18:00:00Z"
    )]
    #[case::kp_at_midnight(GeomagneticIndex::Kp, "2024-05-10T00:00:00Z", "2024-05-10T00:00:00Z")]
    #[case::kp_before_the_epoch(
        GeomagneticIndex::Kp,
        "1932-01-01T01:30:00Z",
        "1932-01-01T00:00:00Z"
    )]
    #[case::kp_fractional_second_before_epoch(
        GeomagneticIndex::Kp,
        "1969-12-31T23:59:59.500Z",
        "1969-12-31T21:00:00Z"
    )]
    fn a_period_start_floors_to_the_published_grid(
        #[case] index: GeomagneticIndex,
        #[case] time: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(
            index.period_start_covering(timestamp(time)),
            Some(timestamp(expected))
        );
    }

    #[rstest]
    #[case::a_calendar_day(
        Date::constant(2024, 5, 10),
        timestamp("2024-05-10T00:00:00Z"),
        timestamp("2024-05-10T23:59:59Z")
    )]
    #[case::minimum_calendar_date(Date::MIN, Timestamp::MIN, Timestamp::MIN)]
    #[case::maximum_calendar_date(Date::MAX, Timestamp::MAX, Timestamp::MAX)]
    fn covering_utc_day_spans_midnight_to_the_last_second(
        #[case] day: Date,
        #[case] start: Timestamp,
        #[case] end: Timestamp,
    ) {
        assert_eq!(TimeWindow::covering_utc_day(day), TimeWindow { start, end });
    }

    #[test]
    fn every_index_has_a_capture() {
        for index in GeomagneticIndex::iter() {
            assert!(
                CAPTURED_WINDOWS
                    .iter()
                    .any(|capture| capture.index == index),
                "{index} has no captured window"
            );
        }
        assert_eq!(GeomagneticIndex::COUNT, 2);
    }

    #[test]
    fn a_captured_window_names_its_file_and_parses_its_timestamps() {
        for capture in CAPTURED_WINDOWS {
            let window = capture.window().unwrap();
            assert!(
                window.start <= window.end,
                "{}: {}",
                capture.name,
                capture.purpose
            );
            assert_eq!(capture.file_name(), format!("{}.json", capture.name));
        }
    }

    /// A captured window must be one the service has already published, so
    /// its capture cannot change meaning as time passes.
    #[test]
    fn no_captured_window_reaches_into_the_future() {
        for capture in CAPTURED_WINDOWS {
            assert!(
                capture.window().unwrap().end < Timestamp::now(),
                "{}: {}",
                capture.name,
                capture.purpose
            );
        }
    }
}
