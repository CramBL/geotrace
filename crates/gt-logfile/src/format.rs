//! The timestamp layouts a log line can start with, and reading one line of each.

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumIter)]
pub enum LogFormat {
    Iso8601Space,
    Iso8601T,
    SyslogShort,
    SyslogShortMicro,
}

impl LogFormat {
    /// The name the viewer shows for this format in a log's parse summary.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::SyslogShort => "syslog",
            Self::SyslogShortMicro => "syslog µs",
            Self::Iso8601Space => "ISO 8601",
            Self::Iso8601T => "ISO 8601 T",
        }
    }

    pub fn writes_years(self) -> bool {
        match self {
            Self::Iso8601Space | Self::Iso8601T => true,
            Self::SyslogShort | Self::SyslogShortMicro => false,
        }
    }
}

pub fn detect_format(line: &str) -> Option<LogFormat> {
    // SyslogShortMicro before SyslogShort so the more-specific pattern wins
    if parse_syslog(line, true).is_some() {
        return Some(LogFormat::SyslogShortMicro);
    }
    if parse_syslog(line, false).is_some() {
        return Some(LogFormat::SyslogShort);
    }
    if parse_iso_space(line).is_some() {
        return Some(LogFormat::Iso8601Space);
    }
    if parse_iso_t(line).is_some() {
        return Some(LogFormat::Iso8601T);
    }
    None
}

/// Parses a space-padded 1–2 digit day such as `" 9"` or `"29"` at `pos` in
/// `bytes`. Returns `(day_value, end_pos)` where `end_pos == pos + 2`.
fn parse_day(bytes: &[u8], pos: usize) -> Option<(i8, usize)> {
    let end = pos + 2;
    let s = std::str::from_utf8(bytes.get(pos..end)?).ok()?;
    let day = i8::try_from(s.trim().parse::<u8>().ok()?).ok()?;
    Some((day, end))
}

/// Parses the leading `"HH:MM:SS"` of `s` and returns `(hour, minute, second)`.
fn parse_hms(s: &str) -> Option<(i8, i8, i8)> {
    let b = s.as_bytes();
    if b.get(2).copied() != Some(b':') || b.get(5).copied() != Some(b':') {
        return None;
    }
    let hour = i8::try_from(s.get(..2)?.parse::<u8>().ok()?).ok()?;
    let min = i8::try_from(s.get(3..5)?.parse::<u8>().ok()?).ok()?;
    let sec = i8::try_from(s.get(6..8)?.parse::<u8>().ok()?).ok()?;
    Some((hour, min, sec))
}

/// Parses a fractional-seconds suffix beginning with `'.'` (e.g. `".123456 rest"`).
/// Returns `(nanoseconds, remaining_trimmed)`.
fn parse_fractional_seconds(rest: &str) -> Option<(i32, &str)> {
    if rest.as_bytes().first().copied() != Some(b'.') {
        return None;
    }
    let frac_end = rest
        .get(1..)
        .unwrap_or("")
        .find(|c: char| !c.is_ascii_digit())
        .map_or(rest.len(), |i| i + 1);
    let frac_str = rest.get(1..frac_end)?;
    if frac_str.is_empty() {
        return None;
    }
    // Normalise to 9 digits (nanoseconds precision).
    let padded = format!("{:0<9}", frac_str);
    let nano: i32 = padded.get(..9)?.parse().ok()?;
    let after = rest.get(frac_end..).unwrap_or("").trim_start();
    Some((nano, after))
}

fn parse_syslog(line: &str, micro: bool) -> Option<(YearlessTimestamp, &str)> {
    // Pattern: "MMM DD HH:MM:SS[.ffffff] rest"
    let bytes = line.as_bytes();
    if bytes.len() < 15 {
        return None;
    }
    let month = parse_month_abbrev(line.get(..3)?)?;
    if bytes.get(3).copied() != Some(b' ') {
        return None;
    }
    let (day, day_end) = parse_day(bytes, 4)?;
    if bytes.get(day_end).copied() != Some(b' ') {
        return None;
    }
    let time_start = day_end + 1;
    let (hour, min, sec) = parse_hms(line.get(time_start..)?)?;
    let time_end = time_start + 8;
    let (nano, after_time) = if micro {
        parse_fractional_seconds(line.get(time_end..)?)?
    } else {
        (0i32, line.get(time_end..).unwrap_or("").trim_start())
    };
    let dt = YearlessTimestamp::from_calendar_fields(YearlessCalendarFields {
        month,
        day,
        time: Time::new(hour, min, sec, nano).ok()?,
    });
    Some((dt?, after_time))
}

fn parse_iso_space(line: &str) -> Option<(Timestamp, &str)> {
    // "YYYY-MM-DD HH:MM:SS rest"
    if line.len() < 19 {
        return None;
    }
    let ts = line.get(..19)?;
    let dt = DateTime::strptime("%Y-%m-%d %H:%M:%S", ts).ok()?;
    let utc = Offset::UTC.to_timestamp(dt).ok()?;
    let rest = line.get(19..).unwrap_or("").trim_start();
    Some((utc, rest))
}

fn parse_iso_t(line: &str) -> Option<(Timestamp, &str)> {
    // RFC 3339: ends at first space (or end of line)
    let end = line.find(' ').unwrap_or(line.len());
    let ts = line.get(..end)?;
    if ts.contains('[') {
        return None;
    }
    let dt: Timestamp = ts.parse().ok()?;
    let rest = line.get(end..).unwrap_or("").trim_start();
    Some((dt, rest))
}

fn parse_month_abbrev(s: &str) -> Option<i8> {
    let index = MONTH_ABBREVS
        .iter()
        .position(|month| month.eq_ignore_ascii_case(s))?;
    i8::try_from(index.saturating_add(1)).ok()
}

/// Uses the latest valid year whose timestamp is at most one hour after `now`.
pub fn infer_year(naive: DateTime, now: Timestamp) -> Option<Timestamp> {
    let latest = now
        .checked_add(YEAR_REFERENCE_FUTURE_TOLERANCE)
        .unwrap_or(now);
    let now_year = i32::from(Offset::UTC.to_datetime(now).year());
    (0..=LEAP_YEAR_SEARCH_YEARS)
        .filter_map(|offset| {
            let year = i16::try_from(now_year.checked_sub(offset)?).ok()?;
            let date = Date::new(year, naive.month(), naive.day()).ok()?;
            Offset::UTC
                .to_timestamp(date.to_datetime(naive.time()))
                .ok()
        })
        .find(|candidate| *candidate <= latest)
}

pub(crate) fn parse_line(line: &str, format: LogFormat) -> Option<(RawTimestamp, &str)> {
    match format {
        LogFormat::SyslogShort | LogFormat::SyslogShortMicro => {
            let (timestamp, rest) = parse_syslog(line, format == LogFormat::SyslogShortMicro)?;
            Some((RawTimestamp::Yearless(timestamp), rest))
        }
        LogFormat::Iso8601Space => {
            parse_iso_space(line).map(|(time, rest)| (RawTimestamp::Absolute(time), rest))
        }
        LogFormat::Iso8601T => {
            parse_iso_t(line).map(|(time, rest)| (RawTimestamp::Absolute(time), rest))
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RawTimestamp {
    Absolute(Timestamp),
    Yearless(YearlessTimestamp),
}

/// A timestamp as a format without years writes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct YearlessTimestamp {
    month: i8,
    day: i8,
    time: Time,
    leap_year_ordinal_day: i16,
}

struct YearlessCalendarFields {
    month: i8,
    day: i8,
    time: Time,
}

impl YearlessTimestamp {
    fn from_calendar_fields(
        YearlessCalendarFields { month, day, time }: YearlessCalendarFields,
    ) -> Option<Self> {
        let validation_date = Date::new(YEARLESS_DATE_VALIDATION_LEAP_YEAR, month, day).ok()?;
        Some(Self {
            month,
            day,
            time,
            leap_year_ordinal_day: validation_date.day_of_year(),
        })
    }

    pub fn month(self) -> i8 {
        self.month
    }

    pub fn day(self) -> i8 {
        self.day
    }

    pub fn time(self) -> Time {
        self.time
    }

    pub(crate) fn in_year(self, year: i32) -> Option<Timestamp> {
        let year = i16::try_from(year).ok()?;
        let date = Date::new(year, self.month, self.day).ok()?;
        Offset::UTC.to_timestamp(date.to_datetime(self.time)).ok()
    }

    pub(crate) fn latest_in_year_or_before(self, year: i32) -> Option<Timestamp> {
        (0..=LEAP_YEAR_SEARCH_YEARS).find_map(|offset| self.in_year(year.checked_sub(offset)?))
    }

    pub(crate) fn latest_at_or_before(self, ceiling: Timestamp) -> Option<Timestamp> {
        let ceiling_year = i32::from(Offset::UTC.to_datetime(ceiling).year());
        (0..=LEAP_YEAR_SEARCH_YEARS)
            .filter_map(|offset| self.in_year(ceiling_year.checked_sub(offset)?))
            .find(|candidate| *candidate <= ceiling)
    }

    pub(crate) fn calendar_step_from(self, previous: Self) -> SignedDuration {
        self.calendar_offset() - previous.calendar_offset()
    }

    fn calendar_offset(self) -> SignedDuration {
        SignedDuration::from_hours((i64::from(self.leap_year_ordinal_day) - 1) * HOURS_PER_DAY)
            + self.time.duration_since(Time::MIN)
    }
}

/// The English month abbreviations, in month order. `journalctl` writes them
/// capitalised under `LC_TIME=C` and lower case under some other locales.
const MONTH_ABBREVS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const HOURS_PER_DAY: i64 = 24;

const YEARLESS_DATE_VALIDATION_LEAP_YEAR: i16 = 2000;

pub(crate) const YEAR_REFERENCE_FUTURE_TOLERANCE: SignedDuration = SignedDuration::from_hours(1);

// Backward calendar steps over 183 days indicate year transitions.
// Smaller clock corrections retain their year for the order-anomaly scan.
pub(crate) const YEAR_ROLLOVER_THRESHOLD: SignedDuration =
    SignedDuration::from_hours(183 * HOURS_PER_DAY);

// A leap day can be eight years from the next leap day across a century boundary.
pub(crate) const LEAP_YEAR_SEARCH_YEARS: i32 = 8;

#[cfg(test)]
mod tests {
    use proptest::{prelude::*, proptest};
    use rstest::rstest;

    use super::*;
    use crate::test_util;
    use crate::test_util::strategies::{self, GeneratedTimestamp};

    #[rstest]
    #[case("May 29 18:48:24 host proc: msg", Some(LogFormat::SyslogShort))]
    #[case(
        "May 29 18:48:24.123456 host proc: msg",
        Some(LogFormat::SyslogShortMicro)
    )]
    #[case("2026-05-29 18:48:24 host proc: msg", Some(LogFormat::Iso8601Space))]
    #[case("2026-05-29T18:48:24Z host proc: msg", Some(LogFormat::Iso8601T))]
    #[case("2026-05-29T18:48:24Z[UTC] host proc: msg", None)]
    #[case("not a timestamp", None)]
    fn a_line_is_detected_as_the_format_it_starts_with(
        #[case] line: &str,
        #[case] expected: Option<LogFormat>,
    ) {
        assert_eq!(detect_format(line), expected);
    }

    #[rstest]
    #[case::capitalised("Sep", Some(9))]
    #[case::lower_case("sep", Some(9))]
    #[case::upper_case("SEP", Some(9))]
    #[case::another_language("Mai", None)]
    #[case::not_a_month("xyz", None)]
    fn a_month_abbreviation_is_read_in_english_whatever_its_case(
        #[case] abbreviation: &str,
        #[case] expected: Option<i8>,
    ) {
        assert_eq!(parse_month_abbrev(abbreviation), expected);
    }

    #[rstest]
    #[case::december_read_in_january(12, 31, 23, 59, test_util::utc(2026, 1, 1, 0, 0, 0), 2025)]
    #[case::january_read_in_january(1, 1, 0, 1, test_util::utc(2026, 1, 15, 12, 0, 0), 2026)]
    #[case::two_hours_ahead(5, 23, 12, 0, test_util::utc(2026, 5, 23, 10, 0, 0), 2025)]
    #[case::half_an_hour_ahead(5, 23, 10, 30, test_util::utc(2026, 5, 23, 10, 0, 0), 2026)]
    fn a_year_less_timestamp_ahead_of_now_belongs_to_last_year(
        #[case] month: i8,
        #[case] day: i8,
        #[case] hour: i8,
        #[case] minute: i8,
        #[case] now: Timestamp,
        #[case] expected_year: i16,
    ) {
        let naive = Date::new(2000, month, day)
            .expect("valid date")
            .at(hour, minute, 0, 0);
        assert_eq!(
            infer_year(naive, now).map(|timestamp| Offset::UTC.to_datetime(timestamp).year()),
            Some(expected_year)
        );
    }

    #[rstest]
    #[case::in_the_ceiling_year(
        "Mar  1 12:00:00 entry",
        test_util::utc(2026, 3, 1, 12, 0, 0),
        test_util::utc(2026, 3, 1, 12, 0, 0)
    )]
    #[case::after_the_ceiling(
        "Mar  1 12:00:01 entry",
        test_util::utc(2026, 3, 1, 12, 0, 0),
        test_util::utc(2025, 3, 1, 12, 0, 1)
    )]
    #[case::leap_day_across_a_century_exception(
        "Feb 29 00:00:00 entry",
        test_util::utc(2104, 2, 28, 0, 0, 0),
        test_util::utc(2096, 2, 29, 0, 0, 0)
    )]
    fn a_yearless_timestamp_takes_the_latest_year_at_or_before_a_ceiling(
        #[case] line: &str,
        #[case] ceiling: Timestamp,
        #[case] expected: Timestamp,
    ) {
        let (timestamp, _) = parse_syslog(line, false).expect("valid syslog line");
        assert_eq!(timestamp.latest_at_or_before(ceiling), Some(expected));
    }

    #[rstest]
    #[case::leap_day("Feb 29 00:00:00 entry", true)]
    #[case::short_month_end("Apr 30 00:00:00 entry", true)]
    #[case::long_month_end("Jan 31 00:00:00 entry", true)]
    #[case::short_month_overflow("Apr 31 00:00:00 entry", false)]
    #[case::february_overflow("Feb 30 00:00:00 entry", false)]
    #[case::zero_day("Jan  0 00:00:00 entry", false)]
    #[case::invalid_time("Jan  1 24:00:00 entry", false)]
    fn yearless_dates_require_valid_calendar_fields(#[case] line: &str, #[case] accepted: bool) {
        assert_eq!(parse_syslog(line, false).is_some(), accepted);
    }

    proptest! {
        /// A line one format wrote is detected as that format, and writing the
        /// moment it was read as back in that format restates its fields. Only
        /// the month can come back in another case, which is the locale's.
        #[test]
        fn a_line_is_read_back_as_the_format_that_wrote_it(
            timestamp in strategies::any_timestamp(),
            message in strategies::any_message(),
        ) {
            let GeneratedTimestamp { format, text } = timestamp;
            let line = format!("{text} {message}");

            prop_assert_eq!(detect_format(&line), Some(format));
            let Some((moment, rest)) = parse_line(&line, format) else {
                return Err(TestCaseError::fail(format!("{line:?} does not parse as {format:?}")));
            };
            let moment = match moment {
                RawTimestamp::Absolute(moment) => moment,
                RawTimestamp::Yearless(moment) => moment.in_year(2000).expect("valid generated date"),
            };
            prop_assert_eq!(rest, message.trim_start());
            prop_assert!(
                format.written_timestamp(moment).eq_ignore_ascii_case(&text),
                "{format:?} wrote {:?} for the moment it read out of {text:?}",
                format.written_timestamp(moment)
            );
        }
    }
}
