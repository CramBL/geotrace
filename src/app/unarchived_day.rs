use chrono::NaiveDate;
use gt_pending_writes::WriteRejection;

use super::day_fetch_queue::DayFetchQueue;

/// A finished day fetch that added nothing to the archive, held by
/// `FlareDayMessage`, `JamMessage`, `IndexDayMessage` and `MapDayMessage`
/// next to each one's `Stored` variant.
pub enum UnarchivedDay {
    /// The fetch, the parse or the insert returned an error.
    Failed { day: NaiveDate, detail: String },
    /// The day was downloaded, then discarded unarchived because
    /// [`gt_store::WritableArchive::write`] returned a [`WriteRejection`].
    Rejected {
        day: NaiveDate,
        rejection: WriteRejection,
    },
    /// The day was not fetched because a host needing a credential the user
    /// has not set was not requested, and nothing was lost.
    Unavailable { day: NaiveDate, detail: String },
}

impl UnarchivedDay {
    pub fn failed(day: NaiveDate, detail: String) -> Self {
        Self::Failed { day, detail }
    }

    pub fn rejected(day: NaiveDate, rejection: WriteRejection) -> Self {
        Self::Rejected { day, rejection }
    }

    pub fn unavailable(day: NaiveDate, detail: String) -> Self {
        Self::Unavailable { day, detail }
    }

    pub fn day(&self) -> NaiveDate {
        match *self {
            Self::Failed { day, .. }
            | Self::Rejected { day, .. }
            | Self::Unavailable { day, .. } => day,
        }
    }

    /// Log the outcome and, for [`Self::Failed`] and [`Self::Unavailable`],
    /// push the detail onto `days` so the settings dialog lists the day.
    ///
    /// `dataset` fills the `No {dataset} archived for {day}` log line: a
    /// plural noun phrase as it reads mid-sentence, such as `TEC maps`.
    pub fn log_and_record_failure(self, dataset: &str, days: &mut DayFetchQueue) {
        match self {
            Self::Failed { day, detail } => {
                log::error!("No {dataset} archived for {day}: {detail}");
                days.report_failure(day, detail);
            }
            Self::Rejected { day, rejection } => {
                log::debug!("No {dataset} archived for {day}: {rejection}");
            }
            Self::Unavailable { day, detail } => {
                log::warn!("No {dataset} archived for {day}: {detail}");
                days.report_failure(day, detail);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gt_types::fixtures;
    use log::Level;

    use crate::app::test_util::log_capture;

    use super::*;

    /// A day no source could serve because the user has not set a token is
    /// reported as a warning, and a day that failed is reported as an error.
    #[test]
    fn a_day_the_user_can_fetch_later_is_reported_as_a_warning() {
        log_capture::install();
        let marker = log_capture::record_count();
        let mut days = DayFetchQueue::default();
        let day = fixtures::date(2026, 9, 8);

        UnarchivedDay::unavailable(day, "no Earthdata token set".to_owned())
            .log_and_record_failure("TEC maps", &mut days);
        UnarchivedDay::failed(day, "final: HTTP 500 Internal Server Error".to_owned())
            .log_and_record_failure("TEC maps", &mut days);

        let records: Vec<_> = log_capture::records_since(marker)
            .into_iter()
            .filter(|record| {
                record
                    .message
                    .starts_with("No TEC maps archived for 2026-09-08")
            })
            .collect();
        assert_eq!(
            records
                .iter()
                .map(|record| (record.level, record.message.as_str()))
                .collect::<Vec<_>>(),
            [
                (
                    Level::Warn,
                    "No TEC maps archived for 2026-09-08: no Earthdata token set"
                ),
                (
                    Level::Error,
                    "No TEC maps archived for 2026-09-08: final: HTTP 500 Internal Server Error"
                ),
            ]
        );
    }
}
