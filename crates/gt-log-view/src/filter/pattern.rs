use std::ops::Range;
use std::sync::Arc;

use gt_history_types::{StoredLogFilterCondition, StoredLogLevel};
use gt_logfile::{
    LogEntry, LogLevelKind, ParsedLog, RecognisedLevel, RecognisedMessage, RecognisedService,
};
use regex::{Regex, RegexBuilder};
use strum::{Display, EnumIter};

use super::LiveFilterDraft;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FilterPattern {
    Hostname(String),
    Level(LogLevelKind),
    Message { text: String, regex: bool },
    Service(String),
}

#[derive(Clone, Copy, Debug, Default, Display, EnumIter, Eq, PartialEq)]
pub enum FilterScope {
    Hostname,
    Level,
    #[default]
    Message,
    Service,
}

impl From<&StoredLogFilterCondition> for FilterPattern {
    fn from(condition: &StoredLogFilterCondition) -> Self {
        match condition {
            StoredLogFilterCondition::Message { text, regex } => Self::Message {
                text: text.clone(),
                regex: *regex,
            },
            StoredLogFilterCondition::Service { text } => Self::Service(text.clone()),
            StoredLogFilterCondition::Hostname { text } => Self::Hostname(text.clone()),
            StoredLogFilterCondition::Level { value } => Self::Level(match value {
                StoredLogLevel::Debug => LogLevelKind::Debug,
                StoredLogLevel::Info => LogLevelKind::Info,
                StoredLogLevel::Warning => LogLevelKind::Warning,
                StoredLogLevel::Error => LogLevelKind::Error,
            }),
        }
    }
}

impl From<&FilterPattern> for StoredLogFilterCondition {
    fn from(pattern: &FilterPattern) -> Self {
        match pattern {
            FilterPattern::Message { text, regex } => Self::Message {
                text: text.clone(),
                regex: *regex,
            },
            FilterPattern::Service(text) => Self::Service { text: text.clone() },
            FilterPattern::Hostname(text) => Self::Hostname { text: text.clone() },
            FilterPattern::Level(level) => Self::Level {
                value: match level {
                    LogLevelKind::Debug => StoredLogLevel::Debug,
                    LogLevelKind::Info => StoredLogLevel::Info,
                    LogLevelKind::Warning => StoredLogLevel::Warning,
                    LogLevelKind::Error => StoredLogLevel::Error,
                },
            },
        }
    }
}

impl Default for FilterPattern {
    fn default() -> Self {
        Self::plain("")
    }
}

impl FilterPattern {
    pub fn plain(text: impl Into<String>) -> Self {
        Self::Message {
            text: text.into(),
            regex: false,
        }
    }

    pub fn regex(text: impl Into<String>) -> Self {
        Self::Message {
            text: text.into(),
            regex: true,
        }
    }

    pub fn scope(&self) -> FilterScope {
        match self {
            Self::Message { .. } => FilterScope::Message,
            Self::Service(_) => FilterScope::Service,
            Self::Level(_) => FilterScope::Level,
            Self::Hostname(_) => FilterScope::Hostname,
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Message { text, .. } | Self::Service(text) | Self::Hostname(text) => text,
            Self::Level(level) => level.as_ref(),
        }
    }

    pub fn is_regex(&self) -> bool {
        matches!(self, Self::Message { regex: true, .. })
    }

    /// Prepares the pattern for the scan that applies it to every entry.
    ///
    /// What counts as an empty filter differs with the mode: whitespace
    /// separates the terms of a plain filter, and a regex takes it literally.
    pub(crate) fn compile(&self) -> Result<CompiledFilter, InvalidFilterPattern> {
        match self {
            Self::Service(text) | Self::Hostname(text) => {
                if text.is_empty() {
                    return Ok(CompiledFilter::matching_nothing());
                }
                let exact = ExactTextMatcher::compile(text)?;
                return Ok(CompiledFilter(match self {
                    Self::Service(_) => Matcher::Service(exact),
                    _ => Matcher::Hostname(exact),
                }));
            }
            Self::Level(level) => return Ok(CompiledFilter(Matcher::Level(*level))),
            Self::Message { .. } => {}
        }
        if self.is_regex() {
            if self.text().is_empty() {
                return Ok(CompiledFilter::matching_nothing());
            }
            return case_insensitive_regex(self.text())
                .map(|regex| CompiledFilter(Matcher::Regex(Box::new(regex))))
                .map_err(|err| InvalidFilterPattern(err.to_string()));
        }

        let terms: Vec<PlainTerm> = self.text().split_whitespace().map(PlainTerm::new).collect();
        Ok(match terms.is_empty() {
            true => CompiledFilter::matching_nothing(),
            false => CompiledFilter(Matcher::AllTerms(terms)),
        })
    }
}

#[derive(Debug)]
pub struct PreparedFilterCondition {
    pub(super) pattern: FilterPattern,
    pub(super) compiled: Arc<CompiledFilter>,
}

impl TryFrom<&LiveFilterDraft> for PreparedFilterCondition {
    type Error = InvalidFilterPattern;

    fn try_from(draft: &LiveFilterDraft) -> Result<Self, Self::Error> {
        let pattern = draft
            .pattern()
            .ok_or_else(|| InvalidFilterPattern("Choose a level".to_owned()))?;
        let compiled = Arc::new(pattern.compile()?);
        if compiled.matches_nothing() {
            return Err(InvalidFilterPattern("Enter a condition value".to_owned()));
        }
        Ok(Self { pattern, compiled })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidFilterPattern(String);

impl InvalidFilterPattern {
    pub fn message(&self) -> &str {
        &self.0
    }
}

/// A [`FilterPattern`] compiled once per edit and shared by every chunk of the
/// scan that applies it.
#[derive(Debug)]
pub(crate) struct CompiledFilter(Matcher);

impl CompiledFilter {
    /// The filter of an empty field, which no entry passes.
    pub(crate) fn matching_nothing() -> Self {
        Self(Matcher::MatchesNothing)
    }

    /// Whether `message` passes the filter. No filter ever matches a
    /// timestamp: an entry's timestamp is not part of its message.
    pub(crate) fn matches(&self, message: &str) -> bool {
        match &self.0 {
            Matcher::MatchesNothing
            | Matcher::Service(_)
            | Matcher::Hostname(_)
            | Matcher::Level(_) => false,
            Matcher::AllTerms(terms) => terms.iter().all(|term| term.matches(message)),
            Matcher::Regex(regex) => regex.is_match(message),
        }
    }

    pub(crate) fn prepare_for_log(&self, log: &ParsedLog) -> PreparedEntryMatcher<'_> {
        let matching_service_slots = match &self.0 {
            Matcher::Service(exact) => log
                .services_by_first_appearance()
                .map(|service| exact.is_match(service))
                .collect(),
            _ => Vec::new(),
        };
        PreparedEntryMatcher {
            filter: self,
            matching_service_slots,
        }
    }

    pub(super) fn entry_match_spans(&self, log: &ParsedLog, index: usize) -> Vec<Range<usize>> {
        let Some(entry) = log.entries().get(index) else {
            return Vec::new();
        };
        let metadata = log.recognised_messages().get(index).copied();
        let message = log.message(entry);
        let (matched, span) = match &self.0 {
            Matcher::Service(exact) => {
                let service = metadata.and_then(RecognisedMessage::service);
                let matched = service
                    .and_then(|service| service.identity_in(message))
                    .is_some_and(|identity| exact.is_match(identity));
                (matched, service.map(RecognisedService::span))
            }
            Matcher::Hostname(exact) => {
                let span = metadata.and_then(RecognisedMessage::hostname);
                let matched = span
                    .clone()
                    .and_then(|range| message.get(range))
                    .is_some_and(|host| exact.is_match(host));
                (matched, span)
            }
            Matcher::Level(kind) => {
                let level = metadata.and_then(RecognisedMessage::level);
                let matched = level.is_some_and(|level| level.kind() == *kind);
                (matched, level.map(RecognisedLevel::span))
            }
            _ => return self.match_spans(message),
        };
        if matched {
            span.into_iter().collect()
        } else {
            Vec::new()
        }
    }

    /// An empty field matches no entry: it puts nothing on the map, and leaves
    /// the table showing every line.
    pub(crate) fn matches_nothing(&self) -> bool {
        matches!(self.0, Matcher::MatchesNothing)
    }

    /// Where in `message` the filter matched, as byte ranges the viewer paints
    /// the match colour over: every occurrence of every term of a plain filter,
    /// and every match of a regex. Ascending, non-overlapping, and empty for a
    /// message the filter does not match.
    pub(crate) fn match_spans(&self, message: &str) -> Vec<Range<usize>> {
        let mut spans = Vec::new();
        match &self.0 {
            Matcher::MatchesNothing
            | Matcher::Service(_)
            | Matcher::Hostname(_)
            | Matcher::Level(_) => return spans,
            Matcher::AllTerms(terms) => {
                for term in terms {
                    let term_spans = term.spans(message);
                    if term_spans.is_empty() {
                        return Vec::new();
                    }
                    spans.extend(term_spans);
                }
            }
            Matcher::Regex(regex) => {
                spans.extend(regex.find_iter(message).map(|found| found.range()));
            }
        }
        merged_spans(spans, message)
    }
}

/// `spans` sorted and joined where they overlap or touch, dropping the empty
/// ones and any that a byte-wise search put inside a character of `message`.
fn merged_spans(mut spans: Vec<Range<usize>>, message: &str) -> Vec<Range<usize>> {
    spans.retain(|span| {
        span.start < span.end
            && message.is_char_boundary(span.start)
            && message.is_char_boundary(span.end)
    });
    spans.sort_unstable_by_key(|span| span.start);
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(spans.len());
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    merged
}

pub(crate) struct PreparedEntryMatcher<'a> {
    filter: &'a CompiledFilter,
    matching_service_slots: Vec<bool>,
}

impl PreparedEntryMatcher<'_> {
    pub(crate) fn matches_entry(&self, log: &ParsedLog, index: usize, entry: &LogEntry) -> bool {
        match &self.filter.0 {
            Matcher::AllTerms(_) | Matcher::Regex(_) => self.filter.matches(log.message(entry)),
            Matcher::MatchesNothing => false,
            Matcher::Service(exact) => log
                .recognised_messages()
                .get(index)
                .and_then(|metadata| metadata.service())
                .is_some_and(|service| {
                    let slot = service.slot();
                    if slot != u16::MAX
                        && let Some(&matched) = self.matching_service_slots.get(usize::from(slot))
                    {
                        return matched;
                    }
                    service
                        .identity_in(log.message(entry))
                        .is_some_and(|identity| exact.is_match(identity))
                }),
            Matcher::Hostname(exact) => log
                .recognised_messages()
                .get(index)
                .and_then(|metadata| metadata.hostname())
                .and_then(|span| log.message(entry).get(span))
                .is_some_and(|host| exact.is_match(host)),
            Matcher::Level(kind) => log
                .recognised_messages()
                .get(index)
                .and_then(|metadata| metadata.level())
                .is_some_and(|level| level.kind() == *kind),
        }
    }
}

#[derive(Debug)]
struct ExactTextMatcher {
    ascii: Option<Box<str>>,
    regex: Box<Regex>,
}

impl ExactTextMatcher {
    fn compile(text: &str) -> Result<Self, InvalidFilterPattern> {
        let regex = case_insensitive_regex(&format!("\\A{}\\z", regex::escape(text)))
            .map_err(|err| InvalidFilterPattern(err.to_string()))?;
        Ok(Self {
            ascii: text.is_ascii().then(|| Box::from(text)),
            regex: Box::new(regex),
        })
    }

    fn is_match(&self, candidate: &str) -> bool {
        if let Some(ascii) = &self.ascii
            && candidate.is_ascii()
        {
            return candidate.eq_ignore_ascii_case(ascii);
        }
        self.regex.is_match(candidate)
    }
}

#[derive(Debug)]
enum Matcher {
    AllTerms(Vec<PlainTerm>),
    Hostname(ExactTextMatcher),
    Level(LogLevelKind),
    MatchesNothing,
    Regex(Box<Regex>),
    Service(ExactTextMatcher),
}

/// One whitespace-separated term of a plain filter, matched as a
/// case-insensitive substring of the message.
#[derive(Debug)]
enum PlainTerm {
    /// An all-ASCII term, the overwhelmingly common case: `memchr` finds the
    /// candidate positions and the bytes there are compared in place.
    Ascii(AsciiTerm),

    /// A term with characters outside ASCII, whose case folding the regex
    /// engine knows.
    Unicode(Box<Regex>),
}

impl PlainTerm {
    fn new(term: &str) -> Self {
        if term.is_ascii() {
            return Self::Ascii(AsciiTerm::new(term));
        }
        match case_insensitive_regex(&regex::escape(term)) {
            Ok(regex) => Self::Unicode(Box::new(regex)),
            Err(err) => {
                log::warn!("Matching the case of {term:?} exactly: {err:#}");
                Self::Ascii(AsciiTerm::new(term))
            }
        }
    }

    fn matches(&self, message: &str) -> bool {
        match self {
            Self::Ascii(term) => term.find_from(message, 0).is_some(),
            Self::Unicode(regex) => regex.is_match(message),
        }
    }

    /// Every occurrence of this term in `message`, ascending and
    /// non-overlapping.
    fn spans(&self, message: &str) -> Vec<Range<usize>> {
        match self {
            Self::Ascii(term) => term.spans(message),
            Self::Unicode(regex) => regex
                .find_iter(message)
                .map(|found| found.range())
                .collect(),
        }
    }
}

/// A term compared byte for byte, folding the case of ASCII letters alone.
#[derive(Debug)]
pub(crate) struct AsciiTerm {
    lowercase: Box<[u8]>,
}

impl AsciiTerm {
    pub(crate) fn new(term: &str) -> Self {
        Self {
            lowercase: term.to_ascii_lowercase().into_bytes().into_boxed_slice(),
        }
    }

    /// Where this term next occurs in `message` at or after the byte offset
    /// `from`. An empty term occurs at `from`.
    pub(crate) fn find_from(&self, message: &str, from: usize) -> Option<Range<usize>> {
        let Some(&first_lowercase) = self.lowercase.first() else {
            return Some(from..from);
        };
        let first_uppercase = first_lowercase.to_ascii_uppercase();
        let haystack = message.as_bytes();
        let mut searched_to = from;
        while let Some(rest) = haystack.get(searched_to..) {
            let candidate_start = if first_lowercase == first_uppercase {
                memchr::memchr(first_lowercase, rest)
            } else {
                memchr::memchr2(first_lowercase, first_uppercase, rest)
            }
            .map(|hit| searched_to.saturating_add(hit))?;
            let candidate_end = candidate_start.saturating_add(self.lowercase.len());
            match haystack.get(candidate_start..candidate_end) {
                Some(candidate) if candidate.eq_ignore_ascii_case(&self.lowercase) => {
                    return Some(candidate_start..candidate_end);
                }
                Some(_) => searched_to = candidate_start.saturating_add(1),
                None => return None,
            }
        }
        None
    }

    fn spans(&self, message: &str) -> Vec<Range<usize>> {
        let mut spans = Vec::new();
        if self.lowercase.is_empty() {
            return spans;
        }
        let mut searched_to = 0;
        while let Some(span) = self.find_from(message, searched_to) {
            searched_to = span.end;
            spans.push(span);
        }
        spans
    }
}

fn case_insensitive_regex(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern).case_insensitive(true).build()
}

#[cfg(test)]
mod tests {
    use proptest::{prelude::*, prop_oneof, proptest};
    use rstest::rstest;

    use super::*;

    fn matches(pattern: &FilterPattern, message: &str) -> bool {
        pattern
            .compile()
            .expect("the fixture pattern compiles")
            .matches(message)
    }

    #[rstest]
    #[case::one_term("gnss", "navsyncd: gnss fix acquired", true)]
    #[case::every_term_matches("gnss fix", "navsyncd: gnss fix acquired", true)]
    #[case::terms_match_in_any_order("fix gnss", "navsyncd: gnss fix acquired", true)]
    #[case::one_term_missing("gnss modem", "navsyncd: gnss fix acquired", false)]
    #[case::term_written_in_another_case("GNSS FIX", "navsyncd: gnss fix acquired", true)]
    #[case::message_written_in_another_case("gnss", "navsyncd: GNSS fix acquired", true)]
    #[case::candidates_before_the_match("gg", "gagbggc", true)]
    #[case::candidate_running_past_the_message("acquired!", "navsyncd: gnss fix acquired", false)]
    #[case::term_longer_than_the_message("navsyncd", "nav", false)]
    #[case::non_ascii_case_folding("größe", "Größe: 4 KiB", true)]
    fn a_plain_filter_matches_a_message_holding_every_term(
        #[case] text: &str,
        #[case] message: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(matches(&FilterPattern::plain(text), message), expected);
    }

    #[rstest]
    #[case::plain_and_empty(FilterPattern::plain(""))]
    #[case::plain_and_blank(FilterPattern::plain("   "))]
    #[case::regex_and_empty(FilterPattern::regex(""))]
    fn a_filter_without_a_pattern_matches_nothing(#[case] pattern: FilterPattern) {
        let compiled = pattern.compile().expect("compiles");
        assert!(compiled.matches_nothing());
        assert!(!compiled.matches("navsyncd: gnss fix acquired"));
    }

    /// A blank regex is a pattern like any other: whitespace is part of a
    /// regex.
    #[test]
    fn a_regex_of_whitespace_matches_the_whitespace_it_holds() {
        let compiled = FilterPattern::regex("  ").compile().expect("compiles");
        assert!(!compiled.matches_nothing());
        assert!(compiled.matches("navsyncd:  gnss"));
        assert!(!compiled.matches("navsyncd: gnss"));
    }

    #[rstest]
    #[case::case_insensitive_by_default("GNSS", "navsyncd: gnss fix acquired", true)]
    #[case::case_sensitivity_turned_back_on("(?-i)GNSS", "navsyncd: gnss fix acquired", false)]
    #[case::alternation("modem|gnss", "navsyncd: gnss fix acquired", true)]
    #[case::anchored("^navsyncd", "navsyncd: gnss fix acquired", true)]
    #[case::anchored_past_the_start("^gnss", "navsyncd: gnss fix acquired", false)]
    #[case::whitespace_is_part_of_the_pattern("gnss fix", "navsyncd: gnss fix acquired", true)]
    #[case::whitespace_is_not_a_term_separator("fix gnss", "navsyncd: gnss fix acquired", false)]
    fn a_regex_filter_matches_the_message_as_one_pattern(
        #[case] text: &str,
        #[case] message: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(matches(&FilterPattern::regex(text), message), expected);
    }

    #[test]
    fn an_unclosed_group_is_an_error_naming_what_the_regex_engine_read() {
        let error = FilterPattern::regex("navsyncd(")
            .compile()
            .expect_err("fails to compile");
        assert!(
            error.message().contains("unclosed group"),
            "the viewer shows this under the field: {}",
            error.message()
        );
    }

    /// A term pasted out of a log line needs no escaping: a regex
    /// metacharacter is a literal to a plain filter.
    #[test]
    fn a_plain_term_matches_regex_metacharacters_literally() {
        let pattern = FilterPattern::plain("gnss_task+0x54");
        assert!(matches(&pattern, "  at 0x0000c3f4 in gnss_task+0x54"));
        assert!(!matches(&pattern, "  at 0x0000c3f4 in gnss_taskk0x54"));
    }

    fn spans(pattern: &FilterPattern, message: &str) -> Vec<Range<usize>> {
        pattern
            .compile()
            .expect("the fixture pattern compiles")
            .match_spans(message)
    }

    #[rstest]
    #[case::one_term(FilterPattern::plain("gnss"), vec![10..14])]
    #[case::every_occurrence_of_a_term(FilterPattern::plain("fix"), vec![15..18, 29..32])]
    #[case::one_span_per_term(FilterPattern::plain("gnss lost"), vec![10..14, 33..37])]
    #[case::a_term_in_another_case(FilterPattern::plain("GNSS"), vec![10..14])]
    #[case::a_term_the_message_misses(FilterPattern::plain("gnss modem"), Vec::new())]
    #[case::the_whole_regex_match(FilterPattern::regex("gnss.*acquired"), vec![10..27])]
    #[case::every_regex_match(FilterPattern::regex("fix"), vec![15..18, 29..32])]
    #[case::an_empty_field(FilterPattern::plain(""), Vec::new())]
    fn the_spans_are_where_the_table_paints_the_match_colour(
        #[case] pattern: FilterPattern,
        #[case] expected: Vec<Range<usize>>,
    ) {
        let message = "navsyncd: gnss fix acquired, fix lost again";
        assert_eq!(spans(&pattern, message), expected);
    }

    /// Two terms sharing a stretch of the message paint one span, not two
    /// overlapping ones.
    #[test]
    fn overlapping_terms_paint_one_span() {
        let message = "navsyncd: gnss fix acquired";
        assert_eq!(
            spans(&FilterPattern::plain("gnss ss"), message),
            vec![10..14]
        );
    }

    /// A term whose bytes could be found inside a character never yields a span
    /// the table would have to slice a character in half to paint.
    #[test]
    fn a_span_always_starts_and_ends_on_a_character() {
        let message = "größe: 4 KiB";
        for span in spans(&FilterPattern::plain("größe"), message) {
            assert!(message.get(span.clone()).is_some(), "{span:?}");
        }
    }

    fn any_filter_text() -> impl Strategy<Value = String> {
        prop_oneof![
            // Metacharacter soup: the regex mode has to meet patterns it rejects.
            r"[a-z (){}\[\]\\*+?|^$.-]{0,12}",
            any::<String>(),
        ]
    }

    proptest! {
        /// Whatever the user wrote and whatever the message holds, the table
        /// can paint every span it is handed: they are ascending, apart, and
        /// slices of the message.
        #[test]
        fn every_span_is_a_slice_of_the_message_after_the_one_before_it(
            text in any_filter_text(),
            regex in any::<bool>(),
            message in any::<String>(),
        ) {
            let pattern = FilterPattern::Message { text, regex };
            let Ok(compiled) = pattern.compile() else {
                return Ok(());
            };

            let mut painted_to: Option<usize> = None;
            for span in compiled.match_spans(&message) {
                prop_assert!(span.start < span.end, "{span:?} paints nothing");
                if let Some(previous_end) = painted_to {
                    prop_assert!(span.start > previous_end, "{span:?} is not apart");
                }
                prop_assert!(message.get(span.clone()).is_some(), "{span:?} is no slice");
                painted_to = Some(span.end);
            }
            prop_assert!(
                painted_to.is_none() || compiled.matches(&message),
                "a message the filter misses is painted nowhere"
            );
        }

        /// Whatever a user writes into the field, it compiles into a matcher or
        /// into the error the viewer shows under the field.
        #[test]
        fn any_text_compiles_into_a_matcher_or_the_error_to_show(
            text in any_filter_text(),
            regex in any::<bool>(),
            message in any::<String>(),
        ) {
            let pattern = FilterPattern::Message { text: text.clone(), regex };
            match pattern.compile() {
                Ok(compiled) => {
                    let matches_nothing = match regex {
                        true => text.is_empty(),
                        false => text.split_whitespace().next().is_none(),
                    };
                    prop_assert_eq!(compiled.matches_nothing(), matches_nothing);
                    prop_assert!(!(compiled.matches(&message) && matches_nothing));
                }
                Err(error) => {
                    prop_assert!(regex, "a plain filter compiles whatever it holds");
                    prop_assert!(!error.message().is_empty());
                }
            }
        }
    }
}
