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

fn ascii_digit(byte: u8) -> Option<u8> {
    byte.is_ascii_digit().then(|| byte - b'0')
}

fn parse_two_ascii_digits(bytes: &[u8], start: usize) -> Option<u8> {
    let tens = ascii_digit(*bytes.get(start)?)?;
    let ones = ascii_digit(*bytes.get(start + 1)?)?;
    Some(tens * 10 + ones)
}

fn parse_four_ascii_digits(bytes: &[u8], start: usize) -> Option<i16> {
    let high = i16::from(parse_two_ascii_digits(bytes, start)?);
    let low = i16::from(parse_two_ascii_digits(bytes, start + 2)?);
    Some(high * 100 + low)
}

/// Parses a space-padded 1–2 digit day such as `" 9"` or `"29"` at `pos` in
/// `bytes`. Returns `(day_value, end_pos)` where `end_pos == pos + 2`.
fn parse_day(bytes: &[u8], pos: usize) -> Option<(i8, usize)> {
    let first = *bytes.get(pos)?;
    let second = *bytes.get(pos + 1)?;
    let day = match (first, second) {
        (b' ', byte) | (byte, b' ') => ascii_digit(byte)?,
        (tens, ones) => ascii_digit(tens)? * 10 + ascii_digit(ones)?,
    };
    Some((i8::try_from(day).ok()?, pos + 2))
}

/// Parses the leading `"HH:MM:SS"` of `s` and returns `(hour, minute, second)`.
fn parse_hms(s: &str) -> Option<(i8, i8, i8)> {
    let b = s.as_bytes();
    if b.get(2).copied() != Some(b':') || b.get(5).copied() != Some(b':') {
        return None;
    }
    let hour = i8::try_from(parse_two_ascii_digits(b, 0)?).ok()?;
    let min = i8::try_from(parse_two_ascii_digits(b, 3)?).ok()?;
    let sec = i8::try_from(parse_two_ascii_digits(b, 6)?).ok()?;
    Some((hour, min, sec))
}

/// Parses a fractional-seconds suffix beginning with `'.'` (e.g. `".123456 rest"`).
/// Truncates digits beyond 9 (nanosecond precision) and returns `(nanoseconds, remaining_trimmed)`.
fn parse_fractional_seconds(rest: &str) -> Option<(i32, &str)> {
    let after_dot = rest.strip_prefix('.')?;
    let bytes = after_dot.as_bytes();
    let mut digits = 0_usize;
    let mut nano = 0_i32;
    let mut scale = FIRST_FRACTIONAL_DIGIT_NANOS;
    while let Some(&byte) = bytes.get(digits) {
        let Some(digit) = ascii_digit(byte) else {
            break;
        };
        if scale > 0 {
            nano += i32::from(digit) * scale;
            scale /= 10;
        }
        digits += 1;
    }
    if digits == 0 {
        return None;
    }
    let after = after_dot.get(digits..).unwrap_or_default().trim_start();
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
    let bytes = line.as_bytes();
    if bytes.len() < ISO_SPACE_TIMESTAMP_LEN {
        return None;
    }
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || bytes.get(10) != Some(&b' ')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let year = parse_four_ascii_digits(bytes, 0)?;
    let month = i8::try_from(parse_two_ascii_digits(bytes, 5)?).ok()?;
    let day = i8::try_from(parse_two_ascii_digits(bytes, 8)?).ok()?;
    let hour = i8::try_from(parse_two_ascii_digits(bytes, 11)?).ok()?;
    let minute = i8::try_from(parse_two_ascii_digits(bytes, 14)?).ok()?;
    let second = i8::try_from(parse_two_ascii_digits(bytes, 17)?).ok()?;
    let date = Date::new(year, month, day).ok()?;
    let time = Time::new(hour, minute, second, 0).ok()?;
    let utc = Offset::UTC.to_timestamp(date.to_datetime(time)).ok()?;
    let rest = line
        .get(ISO_SPACE_TIMESTAMP_LEN..)
        .unwrap_or_default()
        .trim_start();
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
    let [b0, b1, b2] = s.as_bytes() else {
        return None;
    };
    match [
        b0.to_ascii_lowercase(),
        b1.to_ascii_lowercase(),
        b2.to_ascii_lowercase(),
    ] {
        [b'j', b'a', b'n'] => Some(1),
        [b'f', b'e', b'b'] => Some(2),
        [b'm', b'a', b'r'] => Some(3),
        [b'a', b'p', b'r'] => Some(4),
        [b'm', b'a', b'y'] => Some(5),
        [b'j', b'u', b'n'] => Some(6),
        [b'j', b'u', b'l'] => Some(7),
        [b'a', b'u', b'g'] => Some(8),
        [b's', b'e', b'p'] => Some(9),
        [b'o', b'c', b't'] => Some(10),
        [b'n', b'o', b'v'] => Some(11),
        [b'd', b'e', b'c'] => Some(12),
        _ => None,
    }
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

const HOURS_PER_DAY: i64 = 24;

const FIRST_FRACTIONAL_DIGIT_NANOS: i32 = 100_000_000;

const ISO_SPACE_TIMESTAMP_LEN: usize = 19;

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
    use strum::IntoEnumIterator as _;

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
    #[case::one_digit(".5 rest", Some((500_000_000, "rest")))]
    #[case::three_digits(".005 rest", Some((5_000_000, "rest")))]
    #[case::six_digits(".123456 rest", Some((123_456_000, "rest")))]
    #[case::nine_digits(".123456789 rest", Some((123_456_789, "rest")))]
    #[case::nine_digits_max(".999999999", Some((999_999_999, "")))]
    #[case::more_than_nine_digits_truncates(".123456789987 rest", Some((123_456_789, "rest")))]
    #[case::zeros_then_truncated_digits(".000000000999 rest", Some((0, "rest")))]
    #[case::non_ascii_immediately_after_digits(".12é", Some((120_000_000, "é")))]
    #[case::empty_fraction(". rest", None)]
    #[case::missing_dot("123 rest", None)]
    #[case::empty("", None)]
    fn fractional_seconds_parse_up_to_nanosecond_precision_and_truncate_excess(
        #[case] input: &str,
        #[case] expected: Option<(i32, &str)>,
    ) {
        assert_eq!(parse_fractional_seconds(input), expected);
    }

    #[rstest]
    #[case::ordinary_date(
        "2026-05-29 18:48:24 msg",
        Some((test_util::utc(2026, 5, 29, 18, 48, 24), "msg"))
    )]
    #[case::leap_day(
        "2024-02-29 23:59:59 msg",
        Some((test_util::utc(2024, 2, 29, 23, 59, 59), "msg"))
    )]
    #[case::century_leap_day(
        "2000-02-29 00:00:00 msg",
        Some((test_util::utc(2000, 2, 29, 0, 0, 0), "msg"))
    )]
    #[case::non_leap_feb_29("2025-02-29 00:00:00 msg", None)]
    #[case::century_non_leap_feb_29("1900-02-29 00:00:00 msg", None)]
    #[case::future_century_non_leap_feb_29("2100-02-29 00:00:00 msg", None)]
    #[case::zero_month("2026-00-01 00:00:00 msg", None)]
    #[case::month_thirteen("2026-13-01 00:00:00 msg", None)]
    #[case::zero_day("2026-01-00 00:00:00 msg", None)]
    #[case::short_month_day_31("2026-04-31 00:00:00 msg", None)]
    #[case::hour_24("2026-05-29 24:00:00 msg", None)]
    #[case::minute_60("2026-05-29 18:60:00 msg", None)]
    #[case::second_60("2026-05-29 18:48:60 msg", None)]
    #[case::wrong_separator("2026/05/29 18:48:24 msg", None)]
    #[case::too_short("2026-05-29 18:48:2", None)]
    fn iso_space_validates_calendar_dates_and_times(
        #[case] line: &str,
        #[case] expected: Option<(Timestamp, &str)>,
    ) {
        assert_eq!(parse_iso_space(line), expected);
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

        #[test]
        fn arbitrary_strings_parse_without_panicking_and_return_input_suffixes(
            input in any::<String>(),
        ) {
            let _ = detect_format(&input);
            for format in LogFormat::iter() {
                if let Some((_, rest)) = parse_line(&input, format) {
                    prop_assert!(input.ends_with(rest));
                }
            }
            if let Some((nanos, rest)) = parse_fractional_seconds(&input) {
                prop_assert!((0..1_000_000_000).contains(&nanos));
                prop_assert!(input.ends_with(rest));
            }
            if let Some((_, rest)) = parse_iso_space(&input) {
                prop_assert!(input.ends_with(rest));
            }
        }

        #[test]
        fn iso_space_parser_agrees_with_strptime_on_ascii_prefixes(
            year in 0u16..10_000,
            month in 0u8..15,
            day in 0u8..34,
            hour in 0u8..26,
            minute in 0u8..62,
            second in 0u8..60,
            rest in any::<String>(),
        ) {
            let line = format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} {rest}");
            let expected = line
                .get(..ISO_SPACE_TIMESTAMP_LEN)
                .and_then(|prefix| DateTime::strptime("%Y-%m-%d %H:%M:%S", prefix).ok())
                .and_then(|dt| Offset::UTC.to_timestamp(dt).ok())
                .map(|utc| (utc, line.get(ISO_SPACE_TIMESTAMP_LEN..).unwrap_or_default().trim_start()));
            prop_assert_eq!(parse_iso_space(&line), expected);
        }
    }
}
