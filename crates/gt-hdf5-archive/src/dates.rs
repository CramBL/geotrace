//! The date and time forms archives store, and reading them back.

use jiff::civil::Date;
use jiff::{Span, Timestamp};

use crate::ArchiveError;

pub fn epoch_days_from_date(day: Date) -> Result<i32, ArchiveError> {
    UNIX_EPOCH_DATE
        .until(day)
        .map(|span| span.get_days())
        .map_err(|err| ArchiveError::Corrupt(format!("date {day} has no epoch day: {err}")))
}

pub fn date_from_epoch_days(days: i32) -> Result<Date, ArchiveError> {
    Span::new()
        .try_days(days)
        .and_then(|span| UNIX_EPOCH_DATE.checked_add(span))
        .map_err(|err| ArchiveError::Corrupt(format!("day {days} is not a date: {err}")))
}

pub fn timestamp_from_seconds(seconds: i64) -> Result<Timestamp, ArchiveError> {
    Timestamp::from_second(seconds)
        .map_err(|err| ArchiveError::Corrupt(format!("{seconds} is not a Unix timestamp: {err}")))
}

const UNIX_EPOCH_DATE: Date = Date::constant(1970, 1, 1);
