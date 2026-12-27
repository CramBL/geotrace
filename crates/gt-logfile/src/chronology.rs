//! The absolute times of a log's entries, or why its years cannot be resolved.

use gt_types::TimeRange;
use jiff::{SignedDuration, Timestamp};

use crate::{
    format::{RawTimestamp, YearlessTimestamp},
    parse::PendingLogEntry,
    session::{self, AnchoredBounds, BootSessionRange, OrderAnomaly},
    summary::SummaryBlock,
    years::{self, UnresolvedYear, YearResolution},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockEligibility {
    AllowAbsoluteTime,
    BeforeSynchronization,
}

/// Constructed by [`ResolvedChronology::eligible_time`] outside recognized reset-clock spans.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EligibleLogTime(Timestamp);

impl EligibleLogTime {
    pub fn timestamp(self) -> Timestamp {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum LogChronology {
    Resolved(ResolvedChronology),
    Unresolved(UnresolvedChronology),
}

impl LogChronology {
    /// Resolves the years of `entries` under `year_resolution`, and interpolates the timestamps of
    /// the lines without one.
    /// Returns `None` for entries none of which has a timestamp.
    pub(crate) fn resolve(
        text: &str,
        entries: &[PendingLogEntry],
        boot_session_ranges: &[BootSessionRange],
        summary: Option<&SummaryBlock>,
        year_reference: Timestamp,
        year_resolution: YearResolution,
    ) -> Option<Self> {
        Some(
            match years::resolve_entry_anchors(
                text,
                entries,
                boot_session_ranges,
                summary,
                year_reference,
                year_resolution,
            ) {
                Ok(anchors) => Self::Resolved(ResolvedChronology::from_anchors(
                    text,
                    entries,
                    boot_session_ranges,
                    &anchors,
                )?),
                Err(unresolved_year) => Self::Unresolved(UnresolvedChronology {
                    unresolved_year,
                    written_timestamps: entries
                        .iter()
                        .map(|entry| match entry.timestamp {
                            Some(RawTimestamp::Yearless(timestamp)) => Some(timestamp),
                            Some(RawTimestamp::Absolute(_)) | None => None,
                        })
                        .collect(),
                }),
            },
        )
    }

    pub fn is_resolved(&self) -> bool {
        matches!(self, Self::Resolved(_))
    }

    pub fn resolved(&self) -> Option<&ResolvedChronology> {
        match self {
            Self::Resolved(resolved) => Some(resolved),
            Self::Unresolved(_) => None,
        }
    }

    /// `None` for a log whose years are unresolved.
    pub fn time_range(&self) -> Option<TimeRange> {
        self.resolved().and_then(ResolvedChronology::time_range)
    }

    /// `None` for a log whose years are unresolved.
    pub fn interpolated_entry_count(&self) -> Option<usize> {
        self.resolved()
            .map(ResolvedChronology::interpolated_entry_count)
    }

    /// `None` for a log whose years are unresolved.
    pub fn session_bounds(&self, session_index: usize) -> Option<AnchoredBounds> {
        self.resolved()
            .and_then(|resolved| resolved.session_bounds(session_index))
    }

    /// `None` for a log whose years are unresolved.
    pub fn session_uptime(&self, session_index: usize) -> Option<SignedDuration> {
        self.resolved()
            .and_then(|resolved| resolved.session_uptime(session_index))
    }

    /// Empty for a log whose years are unresolved.
    pub fn order_anomalies(&self) -> &[OrderAnomaly] {
        match self {
            Self::Resolved(resolved) => resolved.order_anomalies(),
            Self::Unresolved(_) => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedChronology {
    timestamps: Vec<Timestamp>,
    clock_eligibility: Vec<ClockEligibility>,
    first_anchored_timestamp: Timestamp,
    interpolated_entry_count: usize,

    /// One per boot session of [`crate::ParsedLog::boot_sessions`], `None` for a session with no
    /// anchored entry from its first entry with a synchronised clock.
    session_bounds: Vec<Option<AnchoredBounds>>,

    order_anomalies: Vec<OrderAnomaly>,
}

impl ResolvedChronology {
    /// Returns `None` when no entry has an anchor.
    ///
    /// A session no line of which anchored takes the last anchor before it, starting at the first
    /// anchor of the log: interpolation never crosses a session boundary.
    fn from_anchors(
        text: &str,
        entries: &[PendingLogEntry],
        boot_session_ranges: &[BootSessionRange],
        anchors: &[Option<Timestamp>],
    ) -> Option<Self> {
        let first_anchored_timestamp = anchors.iter().flatten().next().copied()?;
        let mut timestamps = Vec::with_capacity(anchors.len());
        let mut clock_eligibility = Vec::with_capacity(anchors.len());
        let mut session_bounds = Vec::with_capacity(boot_session_ranges.len());
        let mut order_anomalies = Vec::new();
        let mut anchor_before_session = first_anchored_timestamp;
        for range in boot_session_ranges {
            let session_entries = entries.get(range.entry_range.clone()).unwrap_or_default();
            let session_anchors = anchors.get(range.entry_range.clone()).unwrap_or_default();
            session::scan_for_order_anomalies(
                text,
                session_entries,
                session_anchors,
                &mut order_anomalies,
            );
            session::interpolate_timestamps(
                session_anchors,
                anchor_before_session,
                &mut timestamps,
            );
            let first_sync = range
                .first_synchronised_entry
                .clamp(range.entry_range.start, range.entry_range.end);
            let unsync_len = first_sync.saturating_sub(range.entry_range.start);
            let sync_len = range.entry_range.end.saturating_sub(first_sync);
            clock_eligibility.resize(
                clock_eligibility.len() + unsync_len,
                ClockEligibility::BeforeSynchronization,
            );
            clock_eligibility.resize(
                clock_eligibility.len() + sync_len,
                ClockEligibility::AllowAbsoluteTime,
            );
            let bounds = AnchoredBounds::of_anchors(
                anchors
                    .get(range.first_synchronised_entry..range.entry_range.end)
                    .unwrap_or_default(),
            );
            if let Some(bounds) = bounds {
                anchor_before_session = bounds.last;
            }
            session_bounds.push(bounds);
        }
        debug_assert_eq!(
            timestamps.len(),
            anchors.len(),
            "the boot sessions cover every entry"
        );
        Some(Self {
            timestamps,
            clock_eligibility,
            first_anchored_timestamp,
            interpolated_entry_count: anchors.iter().filter(|anchor| anchor.is_none()).count(),
            session_bounds,
            order_anomalies,
        })
    }

    /// Calendar-resolved timestamps, including recognized reset-clock readings.
    /// Use [`Self::eligible_time`] for absolute-time operations.
    pub fn timestamps(&self) -> &[Timestamp] {
        &self.timestamps
    }

    pub fn timestamp(&self, entry_index: usize) -> Option<Timestamp> {
        self.timestamps.get(entry_index).copied()
    }

    pub fn clock_eligibility(&self, entry_index: usize) -> Option<ClockEligibility> {
        self.clock_eligibility.get(entry_index).copied()
    }

    pub fn eligible_time(&self, entry_index: usize) -> Option<EligibleLogTime> {
        match self.clock_eligibility(entry_index)? {
            ClockEligibility::AllowAbsoluteTime => self.timestamp(entry_index).map(EligibleLogTime),
            ClockEligibility::BeforeSynchronization => None,
        }
    }

    /// The earliest to the latest eligible timestamp, including eligible interpolated timestamps.
    pub fn time_range(&self) -> Option<TimeRange> {
        let mut timestamps = (0..self.timestamps.len())
            .filter_map(|entry_index| self.eligible_time(entry_index))
            .map(EligibleLogTime::timestamp);
        let first = timestamps.next()?;
        Some(TimeRange::spanning(first, timestamps))
    }

    /// The timestamp of the first entry with a timestamp of its own.
    pub fn first_anchored_timestamp(&self) -> Timestamp {
        self.first_anchored_timestamp
    }

    pub fn interpolated_entry_count(&self) -> usize {
        self.interpolated_entry_count
    }

    /// `None` for a session with no anchored entry from its first entry with a synchronised clock.
    pub fn session_bounds(&self, session_index: usize) -> Option<AnchoredBounds> {
        self.session_bounds.get(session_index).copied().flatten()
    }

    /// How long the device ran in the session at `session_index`, from its first anchored entry
    /// with a synchronised clock to its last. `None` for a session with no anchored entry from its
    /// first entry with a synchronised clock, and for one whose clock was adjusted back past the
    /// moment the session started.
    pub fn session_uptime(&self, session_index: usize) -> Option<SignedDuration> {
        self.session_bounds(session_index)
            .map(AnchoredBounds::uptime)
            .filter(|uptime| *uptime >= SignedDuration::ZERO)
    }

    /// Backwards timestamp steps no logged clock adjustment explains, in file order.
    pub fn order_anomalies(&self) -> &[OrderAnomaly] {
        &self.order_anomalies
    }
}

/// A log whose years the resolver cannot resolve, with the timestamps its lines write.
#[derive(Debug, Clone, PartialEq)]
pub struct UnresolvedChronology {
    unresolved_year: UnresolvedYear,

    /// One per entry of [`crate::ParsedLog::entries`], `None` for a line without a timestamp.
    /// No written timestamp has a year, because only a format without years leaves its years
    /// unresolved.
    written_timestamps: Vec<Option<YearlessTimestamp>>,
}

impl UnresolvedChronology {
    pub fn unresolved_year(&self) -> &UnresolvedYear {
        &self.unresolved_year
    }

    pub fn written_timestamp(&self, entry_index: usize) -> Option<YearlessTimestamp> {
        self.written_timestamps.get(entry_index).copied().flatten()
    }

    pub fn first_written_timestamp(&self) -> Option<YearlessTimestamp> {
        self.written_timestamps.iter().flatten().next().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TextSlice, test_util};

    #[test]
    fn a_session_without_a_synchronized_anchor_has_no_eligible_time_or_coverage() {
        let first = test_util::utc(2026, 1, 1, 0, 0, 5);
        let last = first + SignedDuration::from_secs(35);
        let anchors = [Some(first), None, Some(last)];
        let entries: Vec<PendingLogEntry> = anchors
            .iter()
            .enumerate()
            .map(|(index, anchor)| PendingLogEntry {
                timestamp: anchor.map(RawTimestamp::Absolute),
                line_number: index as u32 + 1,
                message: TextSlice { offset: 0, len: 0 },
            })
            .collect();
        let session = BootSessionRange {
            entry_range: 0..entries.len(),
            first_synchronised_entry: entries.len(),
        };
        let resolved = ResolvedChronology::from_anchors("", &entries, &[session], &anchors)
            .expect("reset timestamps resolve");

        assert_eq!(resolved.timestamps().len(), entries.len());
        assert_eq!(resolved.timestamp(0), Some(first));
        assert_eq!(resolved.timestamp(2), Some(last));
        for index in 0..entries.len() {
            assert_eq!(
                resolved.clock_eligibility(index),
                Some(ClockEligibility::BeforeSynchronization)
            );
            assert_eq!(resolved.eligible_time(index), None);
        }
        assert_eq!(resolved.time_range(), None);
        assert_eq!(resolved.session_bounds(0), None);
    }
}
