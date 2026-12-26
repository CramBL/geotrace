use std::ops::Range;
use std::str::{self, FromStr};

use gt_fmt::EN_DASH;
use gt_store::{NavPointTimeRange, RecordingEntry};
use jiff::civil::Date;
use jiff::tz::Offset;

use super::presentation::PresentedRecording;
use super::table;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RangeBound {
    Lower,
    Upper,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct PointCountBounds {
    pub(super) min: Option<u64>,
    pub(super) max: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ReversedPointCountRange;

/// Ordered inclusive navigation point count bounds (`min <= max` when both are set).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct PointCountRange {
    min: Option<u64>,
    max: Option<u64>,
}

impl PointCountRange {
    pub(super) fn from_bounds(bounds: PointCountBounds) -> Result<Self, ReversedPointCountRange> {
        if let (Some(min), Some(max)) = (bounds.min, bounds.max)
            && min > max
        {
            return Err(ReversedPointCountRange);
        }
        Ok(Self {
            min: bounds.min,
            max: bounds.max,
        })
    }

    #[cfg(test)]
    pub(super) fn min(self) -> Option<u64> {
        self.min
    }

    #[cfg(test)]
    pub(super) fn max(self) -> Option<u64> {
        self.max
    }

    pub(super) fn active_count(self) -> usize {
        usize::from(self.min.is_some()) + usize::from(self.max.is_some())
    }

    pub(super) fn is_active(self) -> bool {
        self.min.is_some() || self.max.is_some()
    }

    pub(super) fn matches(self, nav_point_count: u64) -> bool {
        self.min.is_none_or(|min| nav_point_count >= min)
            && self.max.is_none_or(|max| nav_point_count <= max)
    }

    pub(super) fn summary(self) -> Option<String> {
        match (self.min, self.max) {
            (Some(min), Some(max)) if min == max => {
                Some(format!("Points: {}", table::format_stored_count(min)))
            }
            (Some(min), Some(max)) => Some(format!(
                "Points: {}{EN_DASH}{}",
                table::format_stored_count(min),
                table::format_stored_count(max)
            )),
            (Some(min), None) => Some(format!("Points: ≥{}", table::format_stored_count(min))),
            (None, Some(max)) => Some(format!("Points: ≤{}", table::format_stored_count(max))),
            (None, None) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DateDraftError {
    InvalidCalendarDate,
    InvalidFormat,
    UnavailableSuccessor,
    UnrepresentableDate,
}

impl DateDraftError {
    fn feedback_message(self) -> &'static str {
        match self {
            Self::InvalidCalendarDate => INVALID_CALENDAR_DATE_MESSAGE,
            Self::InvalidFormat => INVALID_DATE_FORMAT_MESSAGE,
            Self::UnavailableSuccessor => UNAVAILABLE_SUCCESSOR_DATE_MESSAGE,
            Self::UnrepresentableDate => UNREPRESENTABLE_DATE_MESSAGE,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct UtcStartBound {
    date: Date,
    start_inclusive_us: i64,
}

impl UtcStartBound {
    pub(super) fn from_date(date: Date) -> Result<Self, DateDraftError> {
        let start_inclusive_us = Offset::UTC
            .to_timestamp(date.at(0, 0, 0, 0))
            .ok()
            .ok_or(DateDraftError::UnrepresentableDate)?
            .as_microsecond();
        Ok(Self {
            date,
            start_inclusive_us,
        })
    }

    pub(super) fn date(self) -> Date {
        self.date
    }

    pub(super) fn start_inclusive_us(self) -> i64 {
        self.start_inclusive_us
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct UtcEndBound {
    date: Date,
    end_exclusive_us: i64,
}

impl UtcEndBound {
    pub(super) fn from_date(date: Date) -> Result<Self, DateDraftError> {
        let next_day = date
            .tomorrow()
            .ok()
            .ok_or(DateDraftError::UnavailableSuccessor)?;
        let end_exclusive_us = Offset::UTC
            .to_timestamp(next_day.at(0, 0, 0, 0))
            .ok()
            .ok_or(DateDraftError::UnavailableSuccessor)?
            .as_microsecond();
        Ok(Self {
            date,
            end_exclusive_us,
        })
    }

    pub(super) fn date(self) -> Date {
        self.date
    }

    pub(super) fn end_exclusive_us(self) -> i64 {
        self.end_exclusive_us
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct UtcDateBounds {
    pub(super) from: Option<UtcStartBound>,
    pub(super) to: Option<UtcEndBound>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ReversedUtcDateRange;

/// Ordered UTC start-date bounds (`from <= to` when both are set), matching
/// `[from 00:00:00 UTC, (to + 1 day) 00:00:00 UTC)`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct UtcDateRange {
    from: Option<UtcStartBound>,
    to: Option<UtcEndBound>,
}

impl UtcDateRange {
    pub(super) fn from_bounds(bounds: UtcDateBounds) -> Result<Self, ReversedUtcDateRange> {
        if let (Some(from), Some(to)) = (bounds.from, bounds.to)
            && from.date() > to.date()
        {
            return Err(ReversedUtcDateRange);
        }
        Ok(Self {
            from: bounds.from,
            to: bounds.to,
        })
    }

    pub(super) fn from(self) -> Option<UtcStartBound> {
        self.from
    }

    pub(super) fn to(self) -> Option<UtcEndBound> {
        self.to
    }

    pub(super) fn active_count(self) -> usize {
        usize::from(self.from.is_some()) + usize::from(self.to.is_some())
    }

    pub(super) fn is_active(self) -> bool {
        self.from.is_some() || self.to.is_some()
    }

    pub(super) fn matches(self, time_range: Option<NavPointTimeRange>) -> bool {
        if !self.is_active() {
            return true;
        }
        let Some(start_us) = time_range.map(NavPointTimeRange::start_us) else {
            return false;
        };
        self.from
            .is_none_or(|from| start_us >= from.start_inclusive_us())
            && self.to.is_none_or(|to| start_us < to.end_exclusive_us())
    }

    pub(super) fn summary(self) -> Option<String> {
        match (self.from, self.to) {
            (Some(from), Some(to)) if from.date() == to.date() => {
                Some(format!("Started UTC: {}", from.date()))
            }
            (Some(from), Some(to)) => {
                Some(format!("Started UTC: {} to {}", from.date(), to.date()))
            }
            (Some(from), None) => Some(format!("Started UTC: from {}", from.date())),
            (None, Some(to)) => Some(format!("Started UTC: through {}", to.date())),
            (None, None) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PointCountDraftError {
    NotANumber,
    Overflow,
}

impl PointCountDraftError {
    fn feedback_message(self) -> &'static str {
        match self {
            Self::NotANumber => INVALID_POINT_COUNT_MESSAGE,
            Self::Overflow => POINT_COUNT_OVERFLOW_MESSAGE,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum DraftFieldState<T, E> {
    Editing,
    #[default]
    Empty,
    Invalid(E),
    Parsed(T),
}

impl<T: Copy, E> DraftFieldState<T, E> {
    fn parsed_option(self) -> Option<Option<T>> {
        match self {
            Self::Empty => Some(None),
            Self::Parsed(value) => Some(Some(value)),
            Self::Editing | Self::Invalid(_) => None,
        }
    }

    fn parsed(self) -> Option<T> {
        match self {
            Self::Parsed(value) => Some(value),
            Self::Editing | Self::Empty | Self::Invalid(_) => None,
        }
    }

    fn visual_status(self) -> FieldVisualStatus {
        match self {
            Self::Editing => FieldVisualStatus::Editing,
            Self::Empty | Self::Parsed(_) => FieldVisualStatus::Normal,
            Self::Invalid(_) => FieldVisualStatus::Invalid,
        }
    }

    fn try_map<U>(self, f: impl FnOnce(T) -> Result<U, E>) -> DraftFieldState<U, E> {
        match self {
            Self::Editing => DraftFieldState::Editing,
            Self::Empty => DraftFieldState::Empty,
            Self::Invalid(error) => DraftFieldState::Invalid(error),
            Self::Parsed(value) => match f(value) {
                Ok(mapped) => DraftFieldState::Parsed(mapped),
                Err(error) => DraftFieldState::Invalid(error),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum FieldVisualStatus {
    Editing,
    Invalid,
    #[default]
    Normal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RangeFeedbackSeverity {
    Editing,
    Invalid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RangeFeedback {
    pub(super) severity: RangeFeedbackSeverity,
    pub(super) message: &'static str,
    pub(super) retaining_previous: bool,
}

#[derive(Debug, Default)]
pub(super) struct PointCountFilter {
    min_draft: String,
    max_draft: String,
    min_state: DraftFieldState<u64, PointCountDraftError>,
    max_state: DraftFieldState<u64, PointCountDraftError>,
    reversed: bool,
    applied: PointCountRange,
    feedback: Option<RangeFeedback>,
}

impl PointCountFilter {
    pub(super) fn edit_draft(
        &mut self,
        bound: RangeBound,
        ui: &mut egui::Ui,
        add: impl FnOnce(&mut egui::Ui, &mut String) -> egui::Response,
    ) -> egui::Response {
        let draft = match bound {
            RangeBound::Lower => &mut self.min_draft,
            RangeBound::Upper => &mut self.max_draft,
        };
        let response = add(ui, draft);
        if response.changed() {
            self.reparse();
        }
        response
    }

    #[cfg(test)]
    pub(super) fn set_draft(&mut self, bound: RangeBound, text: impl Into<String>) {
        match bound {
            RangeBound::Lower => self.min_draft = text.into(),
            RangeBound::Upper => self.max_draft = text.into(),
        }
        self.reparse();
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    pub(super) fn draft(&self, bound: RangeBound) -> &str {
        match bound {
            RangeBound::Lower => &self.min_draft,
            RangeBound::Upper => &self.max_draft,
        }
    }

    #[cfg(test)]
    pub(super) fn state(&self, bound: RangeBound) -> DraftFieldState<u64, PointCountDraftError> {
        match bound {
            RangeBound::Lower => self.min_state,
            RangeBound::Upper => self.max_state,
        }
    }

    pub(super) fn visual(&self, bound: RangeBound) -> FieldVisualStatus {
        if self.reversed {
            return FieldVisualStatus::Invalid;
        }
        match bound {
            RangeBound::Lower => self.min_state.visual_status(),
            RangeBound::Upper => self.max_state.visual_status(),
        }
    }

    pub(super) fn applied(&self) -> PointCountRange {
        self.applied
    }

    pub(super) fn feedback(&self) -> Option<RangeFeedback> {
        self.feedback
    }

    pub(super) fn has_any_state(&self) -> bool {
        !self.min_draft.is_empty() || !self.max_draft.is_empty() || self.applied.is_active()
    }

    fn reparse(&mut self) {
        self.min_state = parse_point_count_draft(&self.min_draft);
        self.max_state = parse_point_count_draft(&self.max_draft);
        self.reversed = false;

        if let (Some(min), Some(max)) = (
            self.min_state.parsed_option(),
            self.max_state.parsed_option(),
        ) {
            match PointCountRange::from_bounds(PointCountBounds { min, max }) {
                Ok(range) => {
                    self.applied = range;
                    self.feedback = None;
                }
                Err(ReversedPointCountRange) => {
                    self.reversed = true;
                    self.feedback = Some(RangeFeedback {
                        severity: RangeFeedbackSeverity::Invalid,
                        message: REVERSED_POINT_COUNT_MESSAGE,
                        retaining_previous: self.applied.is_active(),
                    });
                }
            }
            return;
        }

        let message = match (self.min_state, self.max_state) {
            (DraftFieldState::Invalid(error), _) | (_, DraftFieldState::Invalid(error)) => {
                error.feedback_message()
            }
            _ => INVALID_POINT_COUNT_MESSAGE,
        };
        self.feedback = Some(RangeFeedback {
            severity: RangeFeedbackSeverity::Invalid,
            message,
            retaining_previous: self.applied.is_active(),
        });
    }
}

#[derive(Debug, Default)]
pub(super) struct UtcDateFilter {
    from_draft: String,
    to_draft: String,
    from_state: DraftFieldState<UtcStartBound, DateDraftError>,
    to_state: DraftFieldState<UtcEndBound, DateDraftError>,
    reversed: bool,
    applied: UtcDateRange,
    feedback: Option<RangeFeedback>,
    from_picker_generation: u64,
    to_picker_generation: u64,
}

impl UtcDateFilter {
    pub(super) fn edit_draft(
        &mut self,
        bound: RangeBound,
        ui: &mut egui::Ui,
        add: impl FnOnce(&mut egui::Ui, &mut String) -> egui::Response,
    ) -> egui::Response {
        let draft = match bound {
            RangeBound::Lower => &mut self.from_draft,
            RangeBound::Upper => &mut self.to_draft,
        };
        let response = add(ui, draft);
        if response.changed() {
            self.reparse();
            self.reset_picker(bound);
        }
        response
    }

    #[cfg(test)]
    pub(super) fn set_draft(&mut self, bound: RangeBound, text: impl Into<String>) {
        match bound {
            RangeBound::Lower => self.from_draft = text.into(),
            RangeBound::Upper => self.to_draft = text.into(),
        }
        self.reparse();
        self.reset_picker(bound);
    }

    pub(super) fn apply_picked(&mut self, bound: RangeBound, date: Date) {
        match bound {
            RangeBound::Lower => self.from_draft = date.to_string(),
            RangeBound::Upper => self.to_draft = date.to_string(),
        }
        self.reparse();
    }

    pub(super) fn reset_picker(&mut self, bound: RangeBound) {
        let generation = match bound {
            RangeBound::Lower => &mut self.from_picker_generation,
            RangeBound::Upper => &mut self.to_picker_generation,
        };
        *generation = generation.wrapping_add(1);
    }

    pub(super) fn reset_pickers(&mut self) {
        self.reset_picker(RangeBound::Lower);
        self.reset_picker(RangeBound::Upper);
    }

    pub(super) fn clear(&mut self) {
        let next_from = self.from_picker_generation.wrapping_add(1);
        let next_to = self.to_picker_generation.wrapping_add(1);
        *self = Self {
            from_picker_generation: next_from,
            to_picker_generation: next_to,
            ..Self::default()
        };
    }

    #[cfg(test)]
    pub(super) fn draft(&self, bound: RangeBound) -> &str {
        match bound {
            RangeBound::Lower => &self.from_draft,
            RangeBound::Upper => &self.to_draft,
        }
    }

    #[cfg(test)]
    pub(super) fn start_state(&self) -> DraftFieldState<UtcStartBound, DateDraftError> {
        self.from_state
    }

    #[cfg(test)]
    pub(super) fn end_state(&self) -> DraftFieldState<UtcEndBound, DateDraftError> {
        self.to_state
    }

    pub(super) fn visual(&self, bound: RangeBound) -> FieldVisualStatus {
        if self.reversed {
            return FieldVisualStatus::Invalid;
        }
        match bound {
            RangeBound::Lower => self.from_state.visual_status(),
            RangeBound::Upper => self.to_state.visual_status(),
        }
    }

    pub(super) fn applied(&self) -> UtcDateRange {
        self.applied
    }

    pub(super) fn feedback(&self) -> Option<RangeFeedback> {
        self.feedback
    }

    pub(super) fn picker_generation(&self, bound: RangeBound) -> u64 {
        match bound {
            RangeBound::Lower => self.from_picker_generation,
            RangeBound::Upper => self.to_picker_generation,
        }
    }

    pub(super) fn synced_date(&self, bound: RangeBound) -> Option<Date> {
        match bound {
            RangeBound::Lower => self.from_state.parsed().map(UtcStartBound::date),
            RangeBound::Upper => self.to_state.parsed().map(UtcEndBound::date),
        }
    }

    pub(super) fn picker_date(&self, bound: RangeBound, fallback: Date) -> Date {
        let (other, applied_self, applied_other) = match bound {
            RangeBound::Lower => (
                RangeBound::Upper,
                self.applied.from().map(UtcStartBound::date),
                self.applied.to().map(UtcEndBound::date),
            ),
            RangeBound::Upper => (
                RangeBound::Lower,
                self.applied.to().map(UtcEndBound::date),
                self.applied.from().map(UtcStartBound::date),
            ),
        };
        self.synced_date(bound)
            .or(applied_self)
            .or_else(|| self.synced_date(other))
            .or(applied_other)
            .unwrap_or(fallback)
    }

    pub(super) fn has_any_state(&self) -> bool {
        !self.from_draft.is_empty() || !self.to_draft.is_empty() || self.applied.is_active()
    }

    fn reparse(&mut self) {
        self.from_state = parse_iso_date_draft(&self.from_draft).try_map(UtcStartBound::from_date);
        self.to_state = parse_iso_date_draft(&self.to_draft).try_map(UtcEndBound::from_date);
        self.reversed = false;

        if let (Some(from), Some(to)) = (
            self.from_state.parsed_option(),
            self.to_state.parsed_option(),
        ) {
            match UtcDateRange::from_bounds(UtcDateBounds { from, to }) {
                Ok(range) => {
                    self.applied = range;
                    self.feedback = None;
                }
                Err(ReversedUtcDateRange) => {
                    self.reversed = true;
                    self.feedback = Some(RangeFeedback {
                        severity: RangeFeedbackSeverity::Invalid,
                        message: REVERSED_DATE_RANGE_MESSAGE,
                        retaining_previous: self.applied.is_active(),
                    });
                }
            }
            return;
        }

        let (severity, message) = match (self.from_state, self.to_state) {
            (DraftFieldState::Invalid(error), _) | (_, DraftFieldState::Invalid(error)) => {
                (RangeFeedbackSeverity::Invalid, error.feedback_message())
            }
            _ => (RangeFeedbackSeverity::Editing, EDITING_DATE_MESSAGE),
        };
        self.feedback = Some(RangeFeedback {
            severity,
            message,
            retaining_previous: self.applied.is_active(),
        });
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct AppliedRangeFilters {
    pub(super) points: PointCountRange,
    pub(super) dates: UtcDateRange,
}

impl AppliedRangeFilters {
    pub(super) fn active_count(self) -> usize {
        self.points.active_count() + self.dates.active_count()
    }

    pub(super) fn is_active(self) -> bool {
        self.active_count() > 0
    }

    pub(super) fn matches(self, entry: &RecordingEntry) -> bool {
        self.points.matches(entry.meta.nav_point_count) && self.dates.matches(entry.meta.time_range)
    }

    pub(super) fn summary(self) -> Option<String> {
        match (self.points.summary(), self.dates.summary()) {
            (Some(points), Some(dates)) => Some(format!("{points}\n{dates}")),
            (Some(summary), None) | (None, Some(summary)) => Some(summary),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct AppliedFilters {
    pub(super) search_query: Option<String>,
    pub(super) range: AppliedRangeFilters,
}

impl AppliedFilters {
    pub(super) fn is_active(&self) -> bool {
        self.search_query.is_some() || self.range.is_active()
    }

    pub(super) fn matches(&self, presented: PresentedRecording<'_>) -> bool {
        if let Some(query) = self.search_query.as_deref()
            && !presented.presentation.matches_text_filter(query)
        {
            return false;
        }
        self.range.matches(presented.entry)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ActiveFilterSummary {
    pub(super) search_active: bool,
    pub(super) ranges_active: bool,
}

#[derive(Debug, Default)]
pub(super) struct HistoryFilters {
    search: String,
    points: PointCountFilter,
    dates: UtcDateFilter,
    date_picker_open_last_frame: bool,
}

impl HistoryFilters {
    pub(super) fn search_mut(&mut self) -> &mut String {
        &mut self.search
    }

    pub(super) fn points_mut(&mut self) -> &mut PointCountFilter {
        &mut self.points
    }

    pub(super) fn dates_mut(&mut self) -> &mut UtcDateFilter {
        &mut self.dates
    }

    pub(super) fn set_date_picker_open(&mut self, open: bool) {
        self.date_picker_open_last_frame = open;
    }

    pub(super) fn dismiss_date_pickers(&mut self) {
        if self.date_picker_open_last_frame {
            self.dates.reset_pickers();
            self.date_picker_open_last_frame = false;
        }
    }

    pub(super) fn clear_search(&mut self) {
        self.search.clear();
    }

    pub(super) fn clear_ranges(&mut self) {
        self.points.clear();
        self.dates.clear();
        self.date_picker_open_last_frame = false;
    }

    pub(super) fn clear_all(&mut self) {
        self.clear_search();
        self.clear_ranges();
    }

    #[cfg(test)]
    pub(super) fn set_search(&mut self, text: impl Into<String>) {
        self.search = text.into();
    }

    #[cfg(test)]
    pub(super) fn search(&self) -> &str {
        &self.search
    }

    pub(super) fn points(&self) -> &PointCountFilter {
        &self.points
    }

    pub(super) fn dates(&self) -> &UtcDateFilter {
        &self.dates
    }

    pub(super) fn date_picker_open_last_frame(&self) -> bool {
        self.date_picker_open_last_frame
    }

    pub(super) fn has_range_state(&self) -> bool {
        self.points.has_any_state() || self.dates.has_any_state()
    }

    pub(super) fn applied_range(&self) -> AppliedRangeFilters {
        AppliedRangeFilters {
            points: self.points.applied(),
            dates: self.dates.applied(),
        }
    }

    pub(super) fn applied(&self) -> AppliedFilters {
        let trimmed = self.search.trim();
        AppliedFilters {
            search_query: (!trimmed.is_empty()).then(|| trimmed.to_lowercase()),
            range: self.applied_range(),
        }
    }

    pub(super) fn draft_attention(&self) -> Option<RangeFeedbackSeverity> {
        let severities = [
            self.points.feedback().map(|feedback| feedback.severity),
            self.dates.feedback().map(|feedback| feedback.severity),
        ];
        if severities.contains(&Some(RangeFeedbackSeverity::Invalid)) {
            Some(RangeFeedbackSeverity::Invalid)
        } else if severities.contains(&Some(RangeFeedbackSeverity::Editing)) {
            Some(RangeFeedbackSeverity::Editing)
        } else {
            None
        }
    }
}

fn parse_point_count_draft(raw: &str) -> DraftFieldState<u64, PointCountDraftError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DraftFieldState::Empty;
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return DraftFieldState::Invalid(PointCountDraftError::NotANumber);
    }
    match trimmed.parse::<u64>() {
        Ok(count) => DraftFieldState::Parsed(count),
        Err(_) => DraftFieldState::Invalid(PointCountDraftError::Overflow),
    }
}

fn parse_iso_date_draft(raw: &str) -> DraftFieldState<Date, DateDraftError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DraftFieldState::Empty;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == ISO_DATE_LEN {
        return parse_complete_iso_date(bytes);
    }
    if bytes.len() < ISO_DATE_LEN {
        return classify_partial_iso_date(bytes);
    }
    DraftFieldState::Invalid(DateDraftError::InvalidFormat)
}

fn parse_complete_iso_date(bytes: &[u8]) -> DraftFieldState<Date, DateDraftError> {
    let (Some(year), Some(b'-'), Some(month), Some(b'-'), Some(day)) = (
        parse_digits::<i16>(bytes.get(ISO_YEAR_BYTES)),
        bytes.get(ISO_FIRST_DASH_IDX),
        parse_digits::<i8>(bytes.get(ISO_MONTH_BYTES)),
        bytes.get(ISO_SECOND_DASH_IDX),
        parse_digits::<i8>(bytes.get(ISO_DAY_BYTES)),
    ) else {
        return DraftFieldState::Invalid(DateDraftError::InvalidFormat);
    };
    match Date::new(year, month, day) {
        Ok(date) => DraftFieldState::Parsed(date),
        Err(_) => DraftFieldState::Invalid(DateDraftError::InvalidCalendarDate),
    }
}

fn classify_partial_iso_date(bytes: &[u8]) -> DraftFieldState<Date, DateDraftError> {
    for (index, &byte) in bytes.iter().enumerate() {
        let valid_byte = if ISO_YEAR_BYTES.contains(&index) || index == ISO_MONTH_ONES_IDX {
            byte.is_ascii_digit()
        } else if index == ISO_FIRST_DASH_IDX || index == ISO_SECOND_DASH_IDX {
            byte == b'-'
        } else if index == ISO_MONTH_TENS_IDX {
            matches!(byte, b'0' | b'1')
        } else if index == ISO_DAY_TENS_IDX {
            matches!(byte, b'0'..=b'3')
        } else {
            false
        };
        if !valid_byte {
            return DraftFieldState::Invalid(DateDraftError::InvalidFormat);
        }
    }
    if let Some(month) = parse_digits::<i8>(bytes.get(ISO_MONTH_BYTES)) {
        if !(1..=12).contains(&month) {
            return DraftFieldState::Invalid(DateDraftError::InvalidCalendarDate);
        }
        if let (Some(year), Some(&day_tens)) = (
            parse_digits::<i16>(bytes.get(ISO_YEAR_BYTES)),
            bytes.get(ISO_DAY_TENS_IDX),
        ) {
            let max_day = Date::new(year, month, 1).map_or(31, Date::days_in_month);
            if day_tens == b'3' && max_day < 30 {
                return DraftFieldState::Invalid(DateDraftError::InvalidCalendarDate);
            }
        }
    }
    DraftFieldState::Editing
}

fn parse_digits<T: FromStr>(bytes: Option<&[u8]>) -> Option<T> {
    let bytes = bytes?;
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    str::from_utf8(bytes).ok()?.parse().ok()
}

pub(super) const INVALID_POINT_COUNT_MESSAGE: &str = "Enter a whole number 0 or greater";
pub(super) const POINT_COUNT_OVERFLOW_MESSAGE: &str = "Point count is too large";
pub(super) const REVERSED_POINT_COUNT_MESSAGE: &str = "Minimum points cannot exceed maximum";
pub(super) const EDITING_DATE_MESSAGE: &str = "Enter date as YYYY-MM-DD";
pub(super) const INVALID_DATE_FORMAT_MESSAGE: &str = "Use YYYY-MM-DD";
pub(super) const INVALID_CALENDAR_DATE_MESSAGE: &str = "Enter a valid calendar date";
pub(super) const UNAVAILABLE_SUCCESSOR_DATE_MESSAGE: &str = "End date cannot be 9999-12-31";
pub(super) const UNREPRESENTABLE_DATE_MESSAGE: &str = "Date is outside the supported range";
pub(super) const REVERSED_DATE_RANGE_MESSAGE: &str = "Start date cannot be after end date";
pub(super) const PREVIOUS_RANGE_APPLIED_NOTE: &str = "Previous range stays applied";

const ISO_YEAR_BYTES: Range<usize> = 0..4;
const ISO_FIRST_DASH_IDX: usize = 4;
const ISO_MONTH_BYTES: Range<usize> = 5..7;
const ISO_MONTH_TENS_IDX: usize = 5;
const ISO_MONTH_ONES_IDX: usize = 6;
const ISO_SECOND_DASH_IDX: usize = 7;
const ISO_DAY_BYTES: Range<usize> = 8..10;
const ISO_DAY_TENS_IDX: usize = 8;
const ISO_DATE_LEN: usize = ISO_DAY_BYTES.end;

#[cfg(test)]
mod tests {
    use jiff::civil::{Date, DateTime};
    use jiff::tz::Offset;
    use rstest::rstest;

    use super::*;

    fn utc_us(datetime: DateTime) -> i64 {
        Offset::UTC
            .to_timestamp(datetime)
            .expect("valid test timestamp")
            .as_microsecond()
    }

    #[rstest]
    #[case::open_empty("", "", None, None)]
    #[case::zero_bounds("0", "0", Some(0), Some(0))]
    #[case::equal_bounds("250", "250", Some(250), Some(250))]
    #[case::ordered_bounds("100", "500", Some(100), Some(500))]
    #[case::min_only("42", "", Some(42), None)]
    #[case::max_only("", "99", None, Some(99))]
    #[case::trimmed_whitespace("  15 ", " 30  ", Some(15), Some(30))]
    #[case::u64_max("0", "18446744073709551615", Some(0), Some(u64::MAX))]
    fn point_count_filter_parses_valid_bounds(
        #[case] min_text: &str,
        #[case] max_text: &str,
        #[case] expected_min: Option<u64>,
        #[case] expected_max: Option<u64>,
    ) {
        let mut filter = PointCountFilter::default();
        filter.set_draft(RangeBound::Lower, min_text);
        filter.set_draft(RangeBound::Upper, max_text);

        assert_eq!(filter.applied().min(), expected_min);
        assert_eq!(filter.applied().max(), expected_max);
        assert_eq!(filter.feedback(), None);
        assert_eq!(filter.visual(RangeBound::Lower), FieldVisualStatus::Normal);
        assert_eq!(filter.visual(RangeBound::Upper), FieldVisualStatus::Normal);
    }

    #[rstest]
    #[case::alphabetic("abc", PointCountDraftError::NotANumber, INVALID_POINT_COUNT_MESSAGE)]
    #[case::negative("-10", PointCountDraftError::NotANumber, INVALID_POINT_COUNT_MESSAGE)]
    #[case::decimal("12.5", PointCountDraftError::NotANumber, INVALID_POINT_COUNT_MESSAGE)]
    #[case::overflow(
        "18446744073709551616",
        PointCountDraftError::Overflow,
        POINT_COUNT_OVERFLOW_MESSAGE
    )]
    fn point_count_filter_invalid_draft_retains_previous_applied_range(
        #[case] bad_input: &str,
        #[case] expected_error: PointCountDraftError,
        #[case] expected_message: &'static str,
    ) {
        let mut filter = PointCountFilter::default();
        filter.set_draft(RangeBound::Lower, "100");
        filter.set_draft(RangeBound::Upper, "500");
        let previous = filter.applied();

        filter.set_draft(RangeBound::Lower, bad_input);

        assert_eq!(filter.applied(), previous);
        assert_eq!(
            filter.state(RangeBound::Lower),
            DraftFieldState::Invalid(expected_error)
        );
        assert_eq!(filter.visual(RangeBound::Lower), FieldVisualStatus::Invalid);
        assert_eq!(filter.visual(RangeBound::Upper), FieldVisualStatus::Normal);
        assert_eq!(
            filter.feedback(),
            Some(RangeFeedback {
                severity: RangeFeedbackSeverity::Invalid,
                message: expected_message,
                retaining_previous: true,
            })
        );
    }

    #[test]
    fn point_count_filter_reversed_range_retains_previous_applied_range_and_clears_when_bound_removed()
     {
        let mut filter = PointCountFilter::default();
        filter.set_draft(RangeBound::Lower, "100");
        filter.set_draft(RangeBound::Upper, "300");
        let previous = filter.applied();

        filter.set_draft(RangeBound::Lower, "400");

        assert_eq!(filter.applied(), previous);
        assert_eq!(filter.visual(RangeBound::Lower), FieldVisualStatus::Invalid);
        assert_eq!(filter.visual(RangeBound::Upper), FieldVisualStatus::Invalid);
        assert_eq!(
            filter.feedback(),
            Some(RangeFeedback {
                severity: RangeFeedbackSeverity::Invalid,
                message: REVERSED_POINT_COUNT_MESSAGE,
                retaining_previous: true,
            })
        );

        filter.set_draft(RangeBound::Upper, "   ");

        assert_eq!(filter.applied().min(), Some(400));
        assert_eq!(filter.applied().max(), None);
        assert_eq!(filter.feedback(), None);
    }

    #[test]
    fn point_count_range_rejects_reversed_bounds_at_construction() {
        assert_eq!(
            PointCountRange::from_bounds(PointCountBounds {
                min: Some(20),
                max: Some(10),
            }),
            Err(ReversedPointCountRange)
        );
    }

    #[test]
    fn utc_date_range_includes_final_microsecond_and_excludes_next_utc_midnight() {
        let from = UtcStartBound::from_date(Date::constant(2024, 5, 10)).expect("start bound");
        let to = UtcEndBound::from_date(Date::constant(2024, 5, 10)).expect("end bound");
        let range = UtcDateRange::from_bounds(UtcDateBounds {
            from: Some(from),
            to: Some(to),
        })
        .expect("single-day range");

        let before = NavPointTimeRange::covering(&[utc_us(Date::constant(2024, 5, 9).at(
            23,
            59,
            59,
            999_999_000,
        ))]);
        let start =
            NavPointTimeRange::covering(&[utc_us(Date::constant(2024, 5, 10).at(0, 0, 0, 0))]);
        let final_second_half = NavPointTimeRange::covering(&[utc_us(
            Date::constant(2024, 5, 10).at(23, 59, 59, 500_000_000),
        )]);
        let final_microsecond = NavPointTimeRange::covering(&[utc_us(
            Date::constant(2024, 5, 10).at(23, 59, 59, 999_999_000),
        )]);
        let next_midnight =
            NavPointTimeRange::covering(&[utc_us(Date::constant(2024, 5, 11).at(0, 0, 0, 0))]);

        assert!(!range.matches(before));
        assert!(range.matches(start));
        assert!(range.matches(final_second_half));
        assert!(range.matches(final_microsecond));
        assert!(!range.matches(next_midnight));
        assert!(!range.matches(None));
    }

    #[rstest]
    #[case::leap_day(Date::constant(2024, 2, 29), Date::constant(2024, 3, 1))]
    #[case::non_leap_feb_end(Date::constant(2023, 2, 28), Date::constant(2023, 3, 1))]
    #[case::year_end(Date::constant(2024, 12, 31), Date::constant(2025, 1, 1))]
    fn utc_end_bound_advances_to_next_utc_midnight_across_calendar_boundaries(
        #[case] chosen: Date,
        #[case] next_day: Date,
    ) {
        let bound = UtcEndBound::from_date(chosen).expect("valid end bound");
        let expected_us = Offset::UTC
            .to_timestamp(next_day.at(0, 0, 0, 0))
            .expect("next midnight")
            .as_microsecond();

        assert_eq!(bound.date(), chosen);
        assert_eq!(bound.end_exclusive_us(), expected_us);
    }

    #[test]
    fn utc_end_bound_rejects_date_max_without_panicking() {
        assert_eq!(
            UtcEndBound::from_date(Date::MAX),
            Err(DateDraftError::UnavailableSuccessor)
        );

        let mut filter = UtcDateFilter::default();
        filter.set_draft(RangeBound::Upper, "2024-05-10");
        let previous = filter.applied();

        filter.set_draft(RangeBound::Upper, "9999-12-31");

        assert_eq!(filter.applied(), previous);
        assert_eq!(
            filter.end_state(),
            DraftFieldState::Invalid(DateDraftError::UnavailableSuccessor)
        );
        assert_eq!(filter.visual(RangeBound::Upper), FieldVisualStatus::Invalid);
        assert_eq!(
            filter.feedback(),
            Some(RangeFeedback {
                severity: RangeFeedbackSeverity::Invalid,
                message: UNAVAILABLE_SUCCESSOR_DATE_MESSAGE,
                retaining_previous: true,
            })
        );
    }

    #[rstest]
    #[case::year_prefix("2024")]
    #[case::year_hyphen("2024-")]
    #[case::month_digit("2024-0")]
    #[case::month_complete("2024-05")]
    #[case::month_hyphen("2024-05-")]
    #[case::day_tens("2024-05-2")]
    fn utc_date_filter_incomplete_prefix_enters_editing_state_and_retains_applied_range(
        #[case] partial: &str,
    ) {
        let mut filter = UtcDateFilter::default();
        filter.set_draft(RangeBound::Lower, "2024-05-01");
        let previous = filter.applied();

        filter.set_draft(RangeBound::Lower, partial);

        assert_eq!(filter.applied(), previous);
        assert_eq!(filter.start_state(), DraftFieldState::Editing);
        assert_eq!(filter.visual(RangeBound::Lower), FieldVisualStatus::Editing);
        assert_eq!(
            filter.feedback(),
            Some(RangeFeedback {
                severity: RangeFeedbackSeverity::Editing,
                message: EDITING_DATE_MESSAGE,
                retaining_previous: true,
            })
        );
    }

    #[rstest]
    #[case::non_date("not-a-date", DateDraftError::InvalidFormat)]
    #[case::extra_digits("2024-05-100", DateDraftError::InvalidFormat)]
    #[case::impossible_month_tens("2024-2", DateDraftError::InvalidFormat)]
    #[case::month_zero("2024-00", DateDraftError::InvalidCalendarDate)]
    #[case::month_thirteen("2024-13", DateDraftError::InvalidCalendarDate)]
    #[case::feb_thirty_prefix("2024-02-3", DateDraftError::InvalidCalendarDate)]
    #[case::feb_thirty("2024-02-30", DateDraftError::InvalidCalendarDate)]
    #[case::non_leap_feb_29("2023-02-29", DateDraftError::InvalidCalendarDate)]
    fn utc_date_filter_invalid_input_does_not_broaden_applied_range(
        #[case] invalid: &str,
        #[case] expected_error: DateDraftError,
    ) {
        let mut filter = UtcDateFilter::default();
        filter.set_draft(RangeBound::Lower, "2024-05-01");
        let previous = filter.applied();

        filter.set_draft(RangeBound::Lower, invalid);

        assert_eq!(filter.applied(), previous);
        assert_eq!(
            filter.start_state(),
            DraftFieldState::Invalid(expected_error)
        );
        assert_eq!(filter.visual(RangeBound::Lower), FieldVisualStatus::Invalid);
        assert_eq!(
            filter.feedback(),
            Some(RangeFeedback {
                severity: RangeFeedbackSeverity::Invalid,
                message: expected_error.feedback_message(),
                retaining_previous: true,
            })
        );
    }

    #[test]
    fn utc_date_filter_reversed_range_retains_applied_range_and_recovers_on_clear() {
        let mut filter = UtcDateFilter::default();
        filter.set_draft(RangeBound::Lower, "2024-05-01");
        filter.set_draft(RangeBound::Upper, "2024-05-10");
        let previous = filter.applied();

        filter.set_draft(RangeBound::Lower, "2024-05-15");

        assert_eq!(filter.applied(), previous);
        assert_eq!(filter.visual(RangeBound::Lower), FieldVisualStatus::Invalid);
        assert_eq!(filter.visual(RangeBound::Upper), FieldVisualStatus::Invalid);
        assert_eq!(
            filter.feedback(),
            Some(RangeFeedback {
                severity: RangeFeedbackSeverity::Invalid,
                message: REVERSED_DATE_RANGE_MESSAGE,
                retaining_previous: true,
            })
        );

        filter.set_draft(RangeBound::Upper, "");

        assert_eq!(
            filter.applied().from().map(UtcStartBound::date),
            Some(Date::constant(2024, 5, 15))
        );
        assert_eq!(filter.applied().to(), None);
        assert_eq!(filter.feedback(), None);
    }

    #[test]
    fn invalid_point_count_draft_does_not_block_valid_date_updates() {
        let mut filters = HistoryFilters::default();
        filters.points_mut().set_draft(RangeBound::Lower, "100");
        filters.points_mut().set_draft(RangeBound::Lower, "bad");
        filters
            .dates_mut()
            .set_draft(RangeBound::Lower, "2024-05-10");

        assert_eq!(filters.applied_range().points.min(), Some(100));
        assert_eq!(
            filters
                .applied_range()
                .dates
                .from()
                .map(UtcStartBound::date),
            Some(Date::constant(2024, 5, 10))
        );
        assert_eq!(filters.applied_range().active_count(), 2);
        assert_eq!(
            filters.draft_attention(),
            Some(RangeFeedbackSeverity::Invalid)
        );
    }
}
