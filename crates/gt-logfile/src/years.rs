use std::fmt;
use std::ops::Range;

use jiff::Timestamp;
use jiff::tz::Offset;

use crate::{
    format::{self, RawTimestamp, YearlessTimestamp},
    parse::{self, PendingLogEntry, TextSlice},
    session::BootSessionRange,
    summary::SummaryBlock,
};

/// How the resolver chooses the years of entries whose timestamps omit them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum YearResolution {
    /// Resolves as [`YearResolution::Infer`] without the summary block's "Logs begin at" and
    /// "Logs end at".
    IgnoreSummaryBounds,

    /// Resolves from the reboot separators, the clock adjustments, the summary block's bounds and
    /// the year reference.
    #[default]
    Infer,

    /// Places the last anchored entry in the year and resolves the earlier entries backward from it.
    /// Ignores the summary block's bounds.
    PlaceLastEntryInYear(i32),
}

/// The entry at which year resolution stopped: its 1-based physical line, its timestamp as the
/// line writes it, and why the resolver rejects the year it tried last for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnresolvedYear {
    pub line_number: u32,
    pub written_timestamp: String,
    pub conflict: YearConflict,
}

impl UnresolvedYear {
    /// The message without the written timestamp and the [`YearConflict`].
    pub fn headline(&self) -> String {
        format!("Cannot resolve the year of log line {}", self.line_number)
    }
}

impl fmt::Display for UnresolvedYear {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({:?}): {}",
            self.headline(),
            self.written_timestamp,
            self.conflict
        )
    }
}

/// Why the resolver rejects the candidate year for an entry whose timestamp omits the year.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum YearConflict {
    FollowLogsEndAt {
        candidate: Timestamp,
        logs_end_at: Timestamp,
    },

    /// Compared only for the last entry when no exporter bound applies, including when the only
    /// bound is a "Logs begin at" dropped for a first entry without a synchronised clock.
    FollowYearReference {
        candidate: Timestamp,
        year_reference: Timestamp,
    },

    /// February 29 in a non-leap year, or a year outside the range of [`Timestamp`].
    LackDate { year: i32 },

    PrecedeLogsBeginAt {
        candidate: Timestamp,
        logs_begin_at: Timestamp,
    },
}

impl YearConflict {
    /// Sentence case, without the instants of [`YearConflict::bound_comparison`].
    /// `Display` writes it with a lowercase first character.
    pub fn reason(self) -> String {
        match self {
            Self::FollowLogsEndAt { .. } => format!("After the summary block's \"{LOGS_END_AT}\""),
            Self::FollowYearReference { .. } => format!(
                "More than {} after the {}",
                gt_fmt::format_human_terse_duration(gt_types::chrono_duration(
                    format::YEAR_REFERENCE_FUTURE_TOLERANCE
                )),
                with_lowercase_first_char(REFERENCE_DATE)
            ),
            Self::LackDate { year } => format!("The date does not exist in {year}"),
            Self::PrecedeLogsBeginAt { .. } => {
                format!("Before the summary block's \"{LOGS_BEGIN_AT}\"")
            }
        }
    }

    /// Returns `None` for [`YearConflict::LackDate`], which has no candidate instant.
    pub fn bound_comparison(self) -> Option<BoundComparison> {
        match self {
            Self::FollowLogsEndAt {
                candidate,
                logs_end_at,
            } => Some(BoundComparison {
                candidate,
                bound_name: LOGS_END_AT,
                bound: logs_end_at,
            }),
            Self::FollowYearReference {
                candidate,
                year_reference,
            } => Some(BoundComparison {
                candidate,
                bound_name: REFERENCE_DATE,
                bound: year_reference,
            }),
            Self::LackDate { .. } => None,
            Self::PrecedeLogsBeginAt {
                candidate,
                logs_begin_at,
            } => Some(BoundComparison {
                candidate,
                bound_name: LOGS_BEGIN_AT,
                bound: logs_begin_at,
            }),
        }
    }
}

impl fmt::Display for YearConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lowercase_reason = with_lowercase_first_char(&self.reason());
        match self.bound_comparison() {
            Some(BoundComparison {
                candidate, bound, ..
            }) => write!(
                f,
                "{} is {lowercase_reason} {}",
                gt_fmt::format_utc_subsecond(gt_types::chrono_timestamp(candidate)),
                gt_fmt::format_utc_subsecond(gt_types::chrono_timestamp(bound))
            ),
            None => f.write_str(&lowercase_reason),
        }
    }
}

/// The candidate instant of a [`YearConflict`] and the instant it conflicts with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BoundComparison {
    pub candidate: Timestamp,
    pub bound_name: &'static str,
    pub bound: Timestamp,
}

fn with_lowercase_first_char(phrase: &str) -> String {
    match phrase.split_at_checked(1) {
        Some((first, rest)) => format!("{}{rest}", first.to_ascii_lowercase()),
        None => phrase.to_owned(),
    }
}

/// One timestamp per entry of `entries`, `None` for an entry whose line has none. The error is
/// the [`UnresolvedYear`] of the entry at which year resolution stopped.
pub(crate) fn resolve_entry_anchors(
    text: &str,
    entries: &[PendingLogEntry],
    boot_session_ranges: &[BootSessionRange],
    summary: Option<&SummaryBlock>,
    year_reference: Timestamp,
    year_resolution: YearResolution,
) -> Result<Vec<Option<Timestamp>>, UnresolvedYear> {
    let unsynchronised_ranges: Vec<Range<usize>> = boot_session_ranges
        .iter()
        .map(BootSessionRange::unsynchronised_entries)
        .filter(|range| !range.is_empty())
        .collect();
    let is_synchronised = |index: usize| {
        unsynchronised_ranges
            .get(unsynchronised_ranges.partition_point(|range| range.end <= index))
            .is_none_or(|range| !range.contains(&index))
    };
    let yearless: Vec<_> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry.timestamp {
            Some(RawTimestamp::Yearless(timestamp)) => Some(YearlessAnchor {
                line_number: entry.line_number,
                timestamp,
                message: entry.message,
                synchronised: is_synchronised(index),
            }),
            _ => None,
        })
        .collect();
    let mut resolved = resolve_anchors(&yearless, summary, year_reference, year_resolution)
        .map_err(|failure| failure.into_unresolved_year(text))?
        .into_iter();
    Ok(entries
        .iter()
        .map(|entry| match entry.timestamp {
            Some(RawTimestamp::Absolute(timestamp)) => Some(timestamp),
            Some(RawTimestamp::Yearless(_)) => {
                let timestamp = resolved.next();
                debug_assert!(
                    timestamp.is_some(),
                    "resolve_anchors returns one timestamp per yearless entry"
                );
                timestamp
            }
            None => None,
        })
        .collect())
}

/// Resolves the synchronised anchors as one chronology.
/// An anchor without a synchronised clock takes the latest year at or before the next
/// synchronised anchor.
fn resolve_anchors(
    anchors: &[YearlessAnchor],
    summary: Option<&SummaryBlock>,
    year_reference: Timestamp,
    year_resolution: YearResolution,
) -> Result<Vec<Timestamp>, YearResolutionFailure> {
    let synchronised: Vec<YearlessAnchor> = anchors
        .iter()
        .copied()
        .filter(|anchor| anchor.synchronised)
        .collect();
    let summary = summary.filter(|_| year_resolution == YearResolution::Infer);
    // The resolver drops "Logs begin at" for a first entry without a synchronised clock: the bound
    // is the time of its reset clock.
    let bounds = ExporterBounds {
        begin: summary
            .and_then(|summary| summary.logs_begin_at)
            .filter(|_| anchors.first().is_some_and(|anchor| anchor.synchronised)),
        end: summary.and_then(|summary| summary.logs_end_at),
    };
    let mut synchronised_resolved = match year_resolution {
        YearResolution::PlaceLastEntryInYear(year) => {
            resolve_backward_from_last_entry_year(&synchronised, year)?
        }
        YearResolution::IgnoreSummaryBounds | YearResolution::Infer => {
            bounds.resolve_sequence(&synchronised, year_reference)?
        }
    }
    .into_iter()
    .rev();
    let mut resolved = Vec::with_capacity(anchors.len());
    let mut next_synchronised = None;
    for anchor in anchors.iter().rev() {
        if anchor.synchronised {
            let timestamp = synchronised_resolved.next();
            debug_assert!(
                timestamp.is_some(),
                "resolve_sequence returns one timestamp per synchronised entry"
            );
            next_synchronised = timestamp.or(next_synchronised);
            resolved.extend(timestamp);
        } else {
            let ceiling = next_synchronised.unwrap_or(year_reference);
            resolved.push(anchor.place_at_or_before(ceiling, resolved.len())?);
        }
    }
    resolved.reverse();
    Ok(resolved)
}

/// Places the last of `anchors` in `year`, and each anchor before it in the year of the anchor
/// after it, or in the year before at a calendar rollover. A date missing from that year takes the
/// latest earlier year with the date.
fn resolve_backward_from_last_entry_year(
    anchors: &[YearlessAnchor],
    year: i32,
) -> Result<Vec<Timestamp>, YearResolutionFailure> {
    let Some((last, earlier)) = anchors.split_last() else {
        return Ok(Vec::new());
    };
    let mut following = last.timestamp.in_year(year).ok_or(YearResolutionFailure {
        anchor: *last,
        conflict: YearConflict::LackDate { year },
        resolved_entry_count: 0,
    })?;
    let mut adjacent = *last;
    let mut resolved = Vec::with_capacity(anchors.len());
    resolved.push(following);
    for anchor in earlier.iter().rev().copied() {
        let following_year = utc_year(following);
        let calendar_step = anchor.timestamp.in_year(following_year).map_or_else(
            || anchor.timestamp.calendar_step_from(adjacent.timestamp),
            |candidate| candidate.duration_since(following),
        );
        let anchor_year = if calendar_step > format::YEAR_ROLLOVER_THRESHOLD {
            following_year.saturating_sub(1)
        } else {
            following_year
        };
        following = anchor
            .timestamp
            .latest_in_year_or_before(anchor_year)
            .ok_or(YearResolutionFailure {
                anchor,
                conflict: YearConflict::LackDate { year: anchor_year },
                resolved_entry_count: resolved.len(),
            })?;
        resolved.push(following);
        adjacent = anchor;
    }
    resolved.reverse();
    Ok(resolved)
}

#[derive(Clone, Copy)]
struct YearlessAnchor {
    line_number: u32,
    timestamp: YearlessTimestamp,
    message: TextSlice,
    synchronised: bool,
}

impl YearlessAnchor {
    fn place_at_or_before(
        self,
        ceiling: Timestamp,
        resolved_entry_count: usize,
    ) -> Result<Timestamp, YearResolutionFailure> {
        self.timestamp
            .latest_at_or_before(ceiling)
            .ok_or(YearResolutionFailure {
                anchor: self,
                conflict: YearConflict::LackDate {
                    year: utc_year(ceiling),
                },
                resolved_entry_count,
            })
    }

    fn written_timestamp(self, text: &str) -> String {
        gt_fmt::truncate_with_ellipsis(
            self.message.trimmed_line_text_before_in(text),
            parse::ERROR_LINE_EXCERPT_CHARS,
        )
        .into_owned()
    }
}

/// The entry at which year resolution stopped.
struct YearResolutionFailure {
    anchor: YearlessAnchor,
    conflict: YearConflict,
    resolved_entry_count: usize,
}

impl YearResolutionFailure {
    fn into_unresolved_year(self, text: &str) -> UnresolvedYear {
        UnresolvedYear {
            line_number: self.anchor.line_number,
            written_timestamp: self.anchor.written_timestamp(text),
            conflict: self.conflict,
        }
    }
}

/// "Logs begin at" and "Logs end at" state the times of the first and last entries.
/// Both bound the years of those two entries, and of a middle entry when one of its candidate
/// years is within them.
struct ExporterBounds {
    begin: Option<Timestamp>,
    end: Option<Timestamp>,
}

impl ExporterBounds {
    fn date_in_year(timestamp: YearlessTimestamp, year: i32) -> Result<Timestamp, YearConflict> {
        timestamp
            .in_year(year)
            .ok_or(YearConflict::LackDate { year })
    }

    fn resolve_sequence(
        &self,
        anchors: &[YearlessAnchor],
        year_reference: Timestamp,
    ) -> Result<Vec<Timestamp>, YearResolutionFailure> {
        let direction = if self.begin.is_some() {
            FileDirection::Forward
        } else {
            FileDirection::Backward
        };
        let reference_year = utc_year(self.begin.or(self.end).unwrap_or(year_reference));
        let pivot_ceiling = match self.end {
            Some(logs_end_at) => PivotCeiling::CapAtLogsEndAt(logs_end_at),
            None => PivotCeiling::CapAtYearReference(year_reference),
        };
        // Keeps the failure with the most resolved entries.
        // A tie keeps the pivot nearest the reference.
        let mut most_resolved_failure =
            match self.resolve_in_pivot_year(anchors, reference_year, direction, pivot_ceiling) {
                Ok(resolved) => return Ok(resolved),
                Err(failure) => failure,
            };
        // Retry the entire sequence so a leap day changes the adjacent entries' years too.
        // The search includes the eight-year leap-day interval around a Gregorian century exception.
        for offset in 1..=format::LEAP_YEAR_SEARCH_YEARS {
            let Some(year) = reference_year.checked_add(direction.year_step() * offset) else {
                continue;
            };
            match self.resolve_in_pivot_year(anchors, year, direction, pivot_ceiling) {
                Ok(resolved) => return Ok(resolved),
                Err(failure)
                    if failure.resolved_entry_count
                        > most_resolved_failure.resolved_entry_count =>
                {
                    most_resolved_failure = failure;
                }
                Err(_) => {}
            }
        }
        Err(most_resolved_failure)
    }

    fn resolve_in_pivot_year(
        &self,
        anchors: &[YearlessAnchor],
        year: i32,
        direction: FileDirection,
        pivot_ceiling: PivotCeiling,
    ) -> Result<Vec<Timestamp>, YearResolutionFailure> {
        let mut ordered = (0..anchors.len()).filter_map(|index| {
            anchors.get(match direction {
                FileDirection::Forward => index,
                FileDirection::Backward => anchors.len().saturating_sub(index + 1),
            })
        });
        let Some(pivot) = ordered.next().copied() else {
            return Ok(Vec::new());
        };
        let mut adjacent = pivot;
        let mut previous = self
            .place_in_year(pivot.timestamp, year)
            .and_then(|candidate| match direction {
                FileDirection::Forward => Ok(candidate),
                FileDirection::Backward => pivot_ceiling.within_ceiling(candidate),
            })
            .map_err(|conflict| YearResolutionFailure {
                anchor: pivot,
                conflict,
                resolved_entry_count: 0,
            })?;
        let mut resolved = Vec::with_capacity(anchors.len());
        resolved.push(previous);
        for entry in ordered.copied() {
            let previous_year = utc_year(previous);
            let same_year = entry.timestamp.in_year(previous_year);
            let calendar_step = same_year.map_or_else(
                || entry.timestamp.calendar_step_from(adjacent.timestamp),
                |candidate| candidate.duration_since(previous),
            );
            let rollover = match direction {
                FileDirection::Forward => calendar_step < -format::YEAR_ROLLOVER_THRESHOLD,
                FileDirection::Backward => calendar_step > format::YEAR_ROLLOVER_THRESHOLD,
            };
            let is_last_entry = anchors
                .last()
                .is_some_and(|last| last.line_number == entry.line_number);
            let is_first_entry = anchors
                .first()
                .is_some_and(|first| first.line_number == entry.line_number);
            let exact_logs_end_at = self
                .in_the_second_of_logs_end_at(entry.timestamp)
                .filter(|_| matches!(direction, FileDirection::Forward) && is_last_entry);
            let bounds_constraint = if is_first_entry || is_last_entry {
                BoundsConstraint::Require
            } else {
                BoundsConstraint::Prefer
            };
            let placement = match exact_logs_end_at {
                Some(exact_logs_end_at) => self.within_bounds(exact_logs_end_at),
                None => self.place_chronologically(
                    entry.timestamp,
                    previous_year,
                    direction,
                    rollover,
                    bounds_constraint,
                ),
            };
            previous = placement.map_err(|conflict| YearResolutionFailure {
                anchor: entry,
                conflict,
                resolved_entry_count: resolved.len(),
            })?;
            resolved.push(previous);
            adjacent = entry;
        }
        if matches!(direction, FileDirection::Backward) {
            resolved.reverse();
        }
        Ok(resolved)
    }

    fn place_in_year(
        &self,
        timestamp: YearlessTimestamp,
        year: i32,
    ) -> Result<Timestamp, YearConflict> {
        self.within_bounds(Self::date_in_year(timestamp, year)?)
    }

    /// After a rollover the next year is tried first, otherwise the same year.
    /// Returns the conflict of the first year tried, or under [`BoundsConstraint::Prefer`] the
    /// first year tried with the date.
    /// Skips the next year when the same year lacks the date.
    fn place_chronologically(
        &self,
        timestamp: YearlessTimestamp,
        previous_year: i32,
        direction: FileDirection,
        rollover: bool,
        bounds_constraint: BoundsConstraint,
    ) -> Result<Timestamp, YearConflict> {
        let next_year = previous_year.saturating_add(direction.year_step());
        let (first_year, second_year) = if rollover {
            (next_year, previous_year)
        } else {
            (previous_year, next_year)
        };
        let first_candidate = Self::date_in_year(timestamp, first_year);
        if !rollover && first_candidate.is_err() {
            return first_candidate;
        }
        let within_bounds = |candidate| self.within_bounds(candidate);
        let first_conflict = match first_candidate.and_then(within_bounds) {
            Ok(placed) => return Ok(placed),
            Err(conflict) => conflict,
        };
        let second_candidate = Self::date_in_year(timestamp, second_year);
        if let Ok(placed) = second_candidate.and_then(within_bounds) {
            return Ok(placed);
        }
        match bounds_constraint {
            BoundsConstraint::Prefer => {
                first_candidate.or(second_candidate).or(Err(first_conflict))
            }
            BoundsConstraint::Require => Err(first_conflict),
        }
    }

    fn in_the_second_of_logs_end_at(&self, timestamp: YearlessTimestamp) -> Option<Timestamp> {
        let end = self.end?;
        timestamp.in_year(utc_year(end)).filter(|candidate| {
            gt_types::floored_unix_second(*candidate) == gt_types::floored_unix_second(end)
        })
    }

    /// "Logs end at" admits every timestamp inside its own second.
    fn within_bounds(&self, candidate: Timestamp) -> Result<Timestamp, YearConflict> {
        if let Some(logs_begin_at) = self.begin.filter(|begin| candidate < *begin) {
            return Err(YearConflict::PrecedeLogsBeginAt {
                candidate,
                logs_begin_at,
            });
        }
        match self.end {
            Some(logs_end_at)
                if candidate > logs_end_at
                    && gt_types::floored_unix_second(candidate)
                        != gt_types::floored_unix_second(logs_end_at) =>
            {
                Err(YearConflict::FollowLogsEndAt {
                    candidate,
                    logs_end_at,
                })
            }
            _ => Ok(candidate),
        }
    }
}

#[derive(Clone, Copy)]
enum BoundsConstraint {
    /// Takes the first year tried with the date when no year tried is within the bounds.
    Prefer,

    /// Fails when no year tried is within the bounds.
    Require,
}

/// The latest timestamp of the pivot when the resolver reads the log backward from its last
/// entry.
#[derive(Clone, Copy)]
enum PivotCeiling {
    CapAtLogsEndAt(Timestamp),

    /// Allows [`format::YEAR_REFERENCE_FUTURE_TOLERANCE`] after the year reference.
    CapAtYearReference(Timestamp),
}

impl PivotCeiling {
    fn within_ceiling(self, candidate: Timestamp) -> Result<Timestamp, YearConflict> {
        match self {
            Self::CapAtLogsEndAt(logs_end_at) if candidate > logs_end_at => {
                Err(YearConflict::FollowLogsEndAt {
                    candidate,
                    logs_end_at,
                })
            }
            Self::CapAtYearReference(year_reference)
                if candidate
                    > year_reference
                        .checked_add(format::YEAR_REFERENCE_FUTURE_TOLERANCE)
                        .unwrap_or(year_reference) =>
            {
                Err(YearConflict::FollowYearReference {
                    candidate,
                    year_reference,
                })
            }
            Self::CapAtLogsEndAt(_) | Self::CapAtYearReference(_) => Ok(candidate),
        }
    }
}

fn utc_year(timestamp: Timestamp) -> i32 {
    i32::from(Offset::UTC.to_datetime(timestamp).year())
}

#[derive(Clone, Copy)]
enum FileDirection {
    Backward,
    Forward,
}

impl FileDirection {
    fn year_step(self) -> i32 {
        match self {
            Self::Forward => 1,
            Self::Backward => -1,
        }
    }
}

const LOGS_BEGIN_AT: &str = "Logs begin at";

const LOGS_END_AT: &str = "Logs end at";

const REFERENCE_DATE: &str = "Reference date";
