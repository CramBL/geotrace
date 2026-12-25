use std::{
    borrow::Cow,
    fmt::{self, Write},
    num::NonZeroUsize,
    ops::Range,
};

use gt_types::track::FixStats;
use gt_types::{LoadedTrack, SkyCounts, SolutionState};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};
use uom::si::{
    f64,
    length::{kilometer, meter},
};

pub use name_template::{NameFields, Token, render_name_template, render_name_template_prefix};

mod name_template;

#[derive(Clone, Copy, Debug)]
pub struct NavigationSummary(pub FixStats);

impl NavigationSummary {
    pub fn availability_percentage(self) -> Option<u32> {
        self.0.availability().map(|fraction| {
            let rounded = (fraction * 100.0 + 0.5).floor().clamp(0.0, 100.0) as i64;
            u32::try_from(rounded).unwrap_or_default()
        })
    }

    pub fn availability_value(self) -> String {
        self.0
            .availability()
            .map_or_else(|| EM_DASH.to_owned(), format_fraction_percent)
    }

    pub fn coverage_value(self) -> String {
        if self.0.total_duration() > SignedDuration::ZERO {
            format_fraction_percent(self.0.known_state_coverage())
        } else {
            EM_DASH.to_owned()
        }
    }

    pub fn duration_buckets(self) -> [(SolutionState, SignedDuration); 4] {
        [
            (SolutionState::Fix, self.0.time_with_fix),
            (SolutionState::NoFix, self.0.time_without_fix),
            (SolutionState::EstimatedOnly, self.0.time_estimated_only),
            (SolutionState::Unknown, self.0.time_unknown),
        ]
    }
}

/// Formats a `0..=1` fraction as a whole percentage, e.g. `0.87` -> `"87%"`.
///
/// Rounds half-up and clamps to `[0, 100]`, so an
/// out-of-range or non-finite input degrades to a bound.
pub fn format_fraction_percent(fraction: f64) -> String {
    // `clamp` propagates NaN, so map non-finite inputs to the lower bound
    // explicitly.
    let percent = (fraction * 100.0 + 0.5).floor().clamp(0.0, 100.0);
    let percent = if percent.is_finite() { percent } else { 0.0 };
    format!("{percent}%")
}

#[derive(Clone, Copy, Debug)]
pub struct SatelliteCounts(pub SkyCounts);

impl fmt::Display for SatelliteCounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let used = self
            .0
            .used
            .map_or_else(|| EM_DASH.to_owned(), |value| value.to_string());
        let seen = self
            .0
            .seen
            .map_or_else(|| EM_DASH.to_owned(), |value| value.to_string());
        write!(f, "{used} / {seen}")
    }
}

/// Format a distance as a compact human-readable string.
///
/// Uses metres for distances under 1 km, kilometres otherwise.
pub fn format_distance(d: f64::Length) -> String {
    let km = d.get::<kilometer>();
    if km < 1.0 {
        format!("{:.0}m", d.get::<meter>())
    } else {
        format!("{km:.1}km")
    }
}

/// A distance in kilometres to one decimal, without the unit. A distance under
/// 50 m reads `0.0`.
pub fn format_kilometers(d: f64::Length) -> String {
    format!("{:.1}", d.get::<kilometer>())
}

/// Formats a duration as a timeline offset: `M:SS`, or `H:MM:SS` once past an
/// hour. Unlike [`format_human_terse_duration`] the fields are fixed-width and
/// colon-separated, so a running position reads like a media scrubber's clock.
/// Negative durations (a position before the start) clamp to zero.
pub fn format_timeline_offset(d: SignedDuration) -> String {
    let secs = d.as_secs().max(0);
    DurationClockFormat::fitting_longest_duration(secs).format_seconds(secs)
}

/// Format a duration as a compact human-readable string.
///
/// Rules:
/// - Durations ≥ 48 h are shown as `"Xd"` or `"XdYh"` (e.g. `"2d5h"`).
/// - Seconds are shown only when the total duration is under 2 minutes.
/// - Minutes are shown only when the whole hours is less than 3.
/// - Zero-valued components are omitted entirely.
/// - A duration between zero and a second is shown in tenths of a second,
///   rounded up and capped at `"0.9s"`, so it never reads as no time at all.
/// - Zero duration returns `"0s"` to avoid an empty string.
///
/// Examples: `"20m"`, `"1h28m"`, `"3h"`, `"1m30s"`, `"45s"`, `"0.4s"`, `"2d5h"`.
pub fn format_human_terse_duration(d: SignedDuration) -> String {
    let total_secs = d.as_secs();

    if total_secs == 0 {
        let millis = d.subsec_millis();
        return if millis <= 0 {
            "0s".to_owned()
        } else {
            format!("0.{}s", millis.unsigned_abs().div_ceil(100).min(9))
        };
    }

    let Ok(positive_secs) = u64::try_from(total_secs) else {
        return String::new();
    };
    format_whole_seconds_terse_duration(positive_secs)
}

#[expect(
    clippy::let_underscore_must_use,
    reason = "writing to String cannot fail"
)]
fn format_whole_seconds_terse_duration(total_secs: u64) -> String {
    let h = total_secs / SECONDS_PER_HOUR;
    let m = (total_secs / 60) % 60;
    let s = total_secs % 60;

    if h >= 48 {
        let days = h / 24;
        let rem_h = h % 24;
        return if rem_h > 0 {
            format!("{days}d{rem_h}h")
        } else {
            format!("{days}d")
        };
    }

    let show_s = total_secs < 120;
    let show_m = h < 3;

    let mut out = String::with_capacity(16);

    if h > 0 {
        let _ = write!(out, "{h}h");
    }
    if show_m && m > 0 {
        let _ = write!(out, "{m}m");
    }
    if show_s && s > 0 {
        let _ = write!(out, "{s}s");
    }

    out
}

/// A magnitude as whole units and thousandths of a unit, written `4`, `4.5` or
/// `4.512`.
struct UnitsAndThousandths {
    units: u64,
    thousandths: u64,
}

impl fmt::Display for UnitsAndThousandths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.thousandths == 0 {
            return write!(f, "{}", self.units);
        }
        let fraction = format!("{:03}", self.thousandths);
        write!(f, "{}.{}", self.units, fraction.trim_end_matches('0'))
    }
}

/// Format a duration as [`format_human_terse_duration`] does, with everything
/// under a minute resolved to the microsecond: `"900µs"`, `"4ms"`, `"4.5ms"`,
/// `"1.5s"`, `"1m30s"`.
///
/// Under a second the reading is exact. From a second to a minute the fraction
/// stops at milliseconds. From a minute up the reading is
/// [`format_human_terse_duration`]'s. A negative duration is led by
/// [`MINUS_SIGN`].
pub fn format_human_terse_duration_with_microseconds(d: SignedDuration) -> String {
    let micros = d.as_micros();
    let sign = if micros < 0 { MINUS_SIGN } else { "" };
    let magnitude = micros.unsigned_abs();
    if magnitude == 0 {
        "0s".to_owned()
    } else if let Ok(magnitude) = u64::try_from(magnitude)
        && magnitude < MICROS_PER_MINUTE
    {
        if magnitude < MICROS_PER_MILLISECOND {
            format!("{sign}{magnitude}µs")
        } else if magnitude < MICROS_PER_SECOND {
            format!(
                "{sign}{}ms",
                UnitsAndThousandths {
                    units: magnitude / MICROS_PER_MILLISECOND,
                    thousandths: magnitude % MICROS_PER_MILLISECOND,
                }
            )
        } else {
            format!(
                "{sign}{}s",
                UnitsAndThousandths {
                    units: magnitude / MICROS_PER_SECOND,
                    thousandths: (magnitude % MICROS_PER_SECOND) / MICROS_PER_MILLISECOND,
                }
            )
        }
    } else {
        format!(
            "{sign}{}",
            format_whole_seconds_terse_duration(d.unsigned_abs().as_secs())
        )
    }
}

/// Format a signed time delta, in milliseconds, for display beside a value.
///
/// - Sub-2-second deltas are shown as `+250ms` / `−1500ms`.
/// - 2s–59s: fractional seconds up to 2 decimal places with trailing zeros
///   dropped (`+2.1s`, `+9.23s`).
/// - ≥1 minute: compact terse format (`+1m9s`, `+1h2m`).
///
/// The negative sign uses [`MINUS_SIGN`] so it is visually distinct from a hyphen.
pub fn format_signed_delta(delta_ms: i64) -> String {
    let sign = if delta_ms < 0 { MINUS_SIGN } else { "+" };
    let abs_ms = delta_ms.unsigned_abs();
    if abs_ms < 2_000 {
        format!("{sign}{abs_ms}ms")
    } else if abs_ms < 60_000 {
        let secs = abs_ms / 1_000;
        let frac = (abs_ms % 1_000) / 10;
        if frac == 0 {
            format!("{sign}{secs}s")
        } else if frac.is_multiple_of(10) {
            format!("{sign}{secs}.{}s", frac / 10)
        } else {
            format!("{sign}{secs}.{frac:02}s")
        }
    } else {
        let total_s = abs_ms / 1_000;
        let h = total_s / 3_600;
        let m = (total_s % 3_600) / 60;
        let s = total_s % 60;
        let mut out = sign.to_owned();
        if h > 0 {
            write!(out, "{h}h").ok();
        }
        if m > 0 {
            write!(out, "{m}m").ok();
        }
        if s > 0 || (h == 0 && m == 0) {
            write!(out, "{s}s").ok();
        }
        out
    }
}

pub fn format_utc_subsecond(instant: Timestamp) -> String {
    format!("{} UTC", instant.strftime(utc_subsecond_format(instant)))
}

pub fn utc_subsecond_format(instant: Timestamp) -> &'static str {
    match SubsecondPrecision::of(instant) {
        SubsecondPrecision::Seconds => UTC_SECOND_FORMAT,
        SubsecondPrecision::Milliseconds => UTC_MILLISECOND_FORMAT,
        SubsecondPrecision::Microseconds => UTC_MICROSECOND_FORMAT,
        SubsecondPrecision::Nanoseconds => UTC_NANOSECOND_FORMAT,
    }
}

pub fn utc_time_subsecond_format(instant: Timestamp) -> &'static str {
    match SubsecondPrecision::of(instant) {
        SubsecondPrecision::Seconds => UTC_TIME_SECOND_FORMAT,
        SubsecondPrecision::Milliseconds => UTC_TIME_MILLISECOND_FORMAT,
        SubsecondPrecision::Microseconds => UTC_TIME_MICROSECOND_FORMAT,
        SubsecondPrecision::Nanoseconds => UTC_TIME_NANOSECOND_FORMAT,
    }
}

enum SubsecondPrecision {
    Microseconds,
    Milliseconds,
    Nanoseconds,
    Seconds,
}

impl SubsecondPrecision {
    fn of(instant: Timestamp) -> Self {
        let nanos = instant.subsec_nanosecond();
        if nanos == 0 {
            Self::Seconds
        } else if nanos % NANOS_PER_MILLISECOND == 0 {
            Self::Milliseconds
        } else if nanos % NANOS_PER_MICROSECOND == 0 {
            Self::Microseconds
        } else {
            Self::Nanoseconds
        }
    }
}

/// Formats a time span for a tooltip header: the start date and time, then the
/// end time - including the end date as well when the span crosses midnight
/// into a different day. Times are UTC, matching the rest of the UI.
pub fn format_time_range(start: Timestamp, end: Timestamp) -> String {
    let start_str = start.strftime(UTC_SECOND_FORMAT);
    if Offset::UTC.to_datetime(start).date() == Offset::UTC.to_datetime(end).date() {
        format!("{start_str} – {}", end.strftime(UTC_TIME_SECOND_FORMAT))
    } else {
        format!("{start_str} – {}", end.strftime(UTC_SECOND_FORMAT))
    }
}

/// The last index `range` covers, absent where it holds one point or none.
/// Both ends of a span are stated only where they differ.
pub fn last_index_of_span(range: &Range<usize>) -> Option<usize> {
    range.end.checked_sub(1).filter(|last| *last > range.start)
}

/// Wall-clock seconds from a match's first to its last point. `None` for a
/// single-point match and for a range reaching past the track.
pub fn match_duration_seconds(track: &LoadedTrack, range: &Range<usize>) -> Option<i64> {
    let last = last_index_of_span(range)?;
    let first = track.points.get(range.start)?;
    let last = track.points.get(last)?;
    Some((last.tpv.time() - first.tpv.time()).as_secs())
}

/// A match's duration, as `42s` under a minute and `12:34min` above it.
pub fn format_match_duration(secs: i64) -> String {
    if secs >= 60 {
        format!("{}:{:02}min", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// How a duration prints as a clock reading. A table picks one format for a
/// whole column: cells of different magnitudes then line up under each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationClockFormat {
    /// `1:23:45`.
    HoursMinutesSeconds,
    /// `1:01`. The minutes count on past 59 for a duration past an hour.
    MinutesSeconds,
}

impl DurationClockFormat {
    /// The narrowest format that gives a duration of `longest_secs` an hours
    /// field, whichever way that duration runs.
    pub fn fitting_longest_duration(longest_secs: i64) -> Self {
        if longest_secs.unsigned_abs() >= SECONDS_PER_HOUR {
            Self::HoursMinutesSeconds
        } else {
            Self::MinutesSeconds
        }
    }

    /// `secs` as a clock reading, a negative duration led by [`MINUS_SIGN`].
    pub fn format_seconds(self, secs: i64) -> String {
        let sign = if secs < 0 { MINUS_SIGN } else { "" };
        let magnitude = secs.unsigned_abs();
        let seconds = magnitude % 60;
        match self {
            Self::MinutesSeconds => format!("{sign}{}:{seconds:02}", magnitude / 60),
            Self::HoursMinutesSeconds => format!(
                "{sign}{}:{:02}:{seconds:02}",
                magnitude / SECONDS_PER_HOUR,
                (magnitude % SECONDS_PER_HOUR) / 60
            ),
        }
    }
}

pub fn pluralize<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

/// Format a byte count in binary units (`1.5 KB`, `126.6 MB`, `10.0 GB`).
///
/// Data sizes keep the space between the number and its unit.
/// Zero renders as an em dash, the table convention for an absent value.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes == 0 {
        return EM_DASH.to_owned();
    }
    if bytes < BYTES_PER_KB {
        return format!("{bytes} B");
    }
    let step = BYTES_PER_KB as f64;
    let mut scaled = bytes as f64 / step;
    let mut unit = UNITS[0];
    for larger in UNITS.iter().skip(1) {
        if scaled < step {
            break;
        }
        scaled /= step;
        unit = larger;
    }
    format!("{scaled:.1} {unit}")
}

/// `value` cut to its first `max_chars` characters, with [`ELLIPSIS`] appended
/// when characters were dropped. The ellipsis is extra, not part of the limit.
pub fn truncate_with_ellipsis(value: &str, max_chars: NonZeroUsize) -> Cow<'_, str> {
    match self::prefix_before_ellipsis(value, max_chars) {
        Some(head) => Cow::Owned(format!("{head}{ELLIPSIS}")),
        None => Cow::Borrowed(value),
    }
}

fn prefix_before_ellipsis(value: &str, max_chars: NonZeroUsize) -> Option<&str> {
    let (cut, _) = value.char_indices().nth(max_chars.get())?;
    value.get(..cut)
}

/// Format a count with comma thousands separators (`8,940`).
pub fn format_count(n: usize) -> String {
    group_thousands(&n.to_string())
}

/// [`format_count`] for a count that arrives as a [`u64`], such as one a log
/// exporter stated about the file it wrote.
pub fn format_count_u64(n: u64) -> String {
    group_thousands(&n.to_string())
}

fn group_thousands(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// U+2014 EM DASH, standing in for a value that is absent.
pub const EM_DASH: &str = "—";

/// U+2212 MINUS SIGN, visually distinct from a hyphen in front of a number.
/// Re-exported by `gt-ui-theme` alongside the other UI glyphs.
pub const MINUS_SIGN: &str = "−";

/// U+2026 HORIZONTAL ELLIPSIS, marking a value cut short.
/// Re-exported by `gt-ui-theme` alongside the other UI glyphs.
pub const ELLIPSIS: &str = "…";

/// U+00B7 MIDDLE DOT, separating the fields of a one-line summary.
pub const MIDDLE_DOT: &str = "·";

/// U+2013 EN DASH, joining the two ends of a numeric range.
pub const EN_DASH: &str = "–";

/// U+2192 RIGHTWARDS ARROW, leading from where a span starts to where it ends.
pub const RIGHTWARDS_ARROW: &str = "→";

/// U+2248 ALMOST EQUAL TO, marking a value that stands for another.
pub const ALMOST_EQUAL_TO: &str = "≈";

/// A UTC instant to the minute, the precision the solar flare, geomagnetic
/// index and TEC map archives publish. The surface showing it writes `UTC`
/// after it.
pub const UTC_MINUTE_FORMAT: &str = "%Y-%m-%d %H:%M";

/// A UTC instant to the second, the precision a fix or a plot sample has.
/// The surface showing it writes `UTC` after it.
pub const UTC_SECOND_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

const UTC_MILLISECOND_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.3f";

const UTC_MICROSECOND_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.6f";

const UTC_NANOSECOND_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.9f";

const UTC_TIME_SECOND_FORMAT: &str = "%H:%M:%S";

const UTC_TIME_MILLISECOND_FORMAT: &str = "%H:%M:%S%.3f";

const UTC_TIME_MICROSECOND_FORMAT: &str = "%H:%M:%S%.6f";

const UTC_TIME_NANOSECOND_FORMAT: &str = "%H:%M:%S%.9f";

const NANOS_PER_MICROSECOND: i32 = 1_000;

const NANOS_PER_MILLISECOND: i32 = 1_000_000;

const MICROS_PER_MILLISECOND: u64 = 1_000;

const MICROS_PER_SECOND: u64 = 1_000 * MICROS_PER_MILLISECOND;

const MICROS_PER_MINUTE: u64 = 60 * MICROS_PER_SECOND;

/// Seconds in one hour, the point a clock reading grows an hours field.
const SECONDS_PER_HOUR: u64 = 3_600;

/// Bytes in one kibibyte. The steps between display units.
pub const BYTES_PER_KB: u64 = 1_024;

/// Bytes in one gibibyte, the unit storage limits are entered in.
pub const BYTES_PER_GB: u64 = BYTES_PER_KB * BYTES_PER_KB * BYTES_PER_KB;

#[cfg(test)]
mod tests;
