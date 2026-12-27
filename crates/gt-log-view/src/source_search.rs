use std::num::NonZeroUsize;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use gt_logfile::ParsedLog;
use gt_ui_types::LoadedLogId;
use parking_lot::Mutex;
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};

use crate::filter::AsciiTerm;
use crate::{LoadedLogs, VisibleEntries};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SourceSearchScope {
    SearchFilteredEntries,
    #[default]
    SearchWholeLog,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceSearchStatus {
    AwaitFilters,
    AwaitSearch,
    ReportEmptyQuery,
    ReportFailure(String),
    ReportUnavailableLog,
    ShowResults,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceOccurrence {
    log: LoadedLogId,
    line_number: u32,
    byte_range: Range<usize>,
}

impl SourceOccurrence {
    pub fn log(&self) -> LoadedLogId {
        self.log
    }

    pub fn line_number(&self) -> u32 {
        self.line_number
    }

    /// Byte offsets in the original physical source line.
    pub fn byte_range(&self) -> Range<usize> {
        self.byte_range.clone()
    }

    pub fn source_text<'a>(&self, logs: &'a LoadedLogs) -> Option<&'a str> {
        logs.get_by_id(self.log)?
            .parsed()
            .source_line(self.line_number)
    }

    pub fn matched_text<'a>(&self, logs: &'a LoadedLogs) -> Option<&'a str> {
        self.source_text(logs)?.get(self.byte_range())
    }
}

#[derive(Debug)]
pub struct SourceSearch {
    log: LoadedLogId,
    text: String,
    scope: SourceSearchScope,
    key: Option<SearchKey>,
    shared: Arc<SearchCompletion>,
    status: SourceSearchStatus,
    occurrences: Vec<SourceOccurrence>,
    current_index: Option<usize>,
    pending_anchor: Option<SourceOccurrence>,
}

impl SourceSearch {
    pub fn new(log: LoadedLogId) -> Self {
        Self {
            log,
            text: String::new(),
            scope: SourceSearchScope::default(),
            key: None,
            shared: Arc::new(SearchCompletion::default()),
            status: SourceSearchStatus::ReportEmptyQuery,
            occurrences: Vec::new(),
            current_index: None,
            pending_anchor: None,
        }
    }

    pub fn update(&mut self, logs: &LoadedLogs, text: &str, scope: SourceSearchScope) -> bool {
        let before = self.shared.generation.load(Ordering::SeqCst);
        if let Some(work) = self.request(logs, text, scope) {
            work.spawn(Arc::clone(&self.shared));
        }
        self.take_completed() || before != self.shared.generation.load(Ordering::SeqCst)
    }

    pub fn select_next(&mut self) -> Option<&SourceOccurrence> {
        self.current_index = if self.occurrences.is_empty() {
            None
        } else {
            Some(
                self.current_index
                    .map_or(0, |index| (index + 1) % self.occurrences.len()),
            )
        };
        self.current()
    }

    pub fn select_previous(&mut self) -> Option<&SourceOccurrence> {
        self.current_index = self.occurrences.len().checked_sub(1).map(|last| {
            self.current_index
                .map_or(last, |index| index.checked_sub(1).unwrap_or(last))
        });
        self.current()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn scope(&self) -> SourceSearchScope {
        self.scope
    }

    pub fn status(&self) -> &SourceSearchStatus {
        &self.status
    }

    pub fn occurrences(&self) -> &[SourceOccurrence] {
        &self.occurrences
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn current(&self) -> Option<&SourceOccurrence> {
        self.current_index
            .and_then(|index| self.occurrences.get(index))
    }

    fn request(
        &mut self,
        logs: &LoadedLogs,
        text: &str,
        scope: SourceSearchScope,
    ) -> Option<SearchWork> {
        let key = logs.get_by_id(self.log).map(|log| SearchKey {
            source: Arc::clone(log.parsed().text()),
            filtered: (scope == SourceSearchScope::SearchFilteredEntries).then(|| FilterSnapshot {
                semantic_revision: log.filters().table_semantic_revision(),
                entries: log.filters().shared_visible_entries(),
                pending: log.filters().is_table_query_pending(),
            }),
        });
        if self.text == text
            && self.scope == scope
            && self.key == key
            && (key.is_some() || self.status == SourceSearchStatus::ReportUnavailableLog)
        {
            return None;
        }
        self.pending_anchor = self.current().cloned().or(self.pending_anchor.take());
        self.occurrences.clear();
        self.current_index = None;
        let generation = self.shared.advance();
        self.text = text.to_owned();
        self.scope = scope;
        self.key = key;
        let Some(log) = logs.get_by_id(self.log) else {
            self.pending_anchor = None;
            self.status = SourceSearchStatus::ReportUnavailableLog;
            return None;
        };
        if text.is_empty() {
            self.pending_anchor = None;
            self.status = SourceSearchStatus::ReportEmptyQuery;
            return None;
        }
        if self
            .key
            .as_ref()?
            .filtered
            .as_ref()
            .is_some_and(|snapshot| snapshot.pending)
        {
            self.status = SourceSearchStatus::AwaitFilters;
            return None;
        }
        self.status = SourceSearchStatus::AwaitSearch;
        Some(SearchWork {
            log: self.log,
            parsed: log.filters().shared_parsed_log(),
            entries: self
                .key
                .as_ref()?
                .filtered
                .as_ref()
                .map(|snapshot| Arc::clone(&snapshot.entries)),
            text: text.to_owned(),
            generation,
        })
    }

    fn take_completed(&mut self) -> bool {
        let Some(completed) = self.shared.result.lock().take() else {
            return false;
        };
        if completed.generation != self.shared.generation.load(Ordering::SeqCst) {
            return false;
        }
        match completed.result {
            Ok(occurrences) => {
                self.current_index = self
                    .pending_anchor
                    .take()
                    .and_then(|anchor| occurrences.iter().position(|hit| *hit == anchor))
                    .or_else(|| (!occurrences.is_empty()).then_some(0));
                self.occurrences = occurrences;
                self.status = SourceSearchStatus::ShowResults;
            }
            Err(error) => self.status = SourceSearchStatus::ReportFailure(error),
        }
        true
    }
}

impl Drop for SourceSearch {
    fn drop(&mut self) {
        self.shared.advance();
    }
}

#[derive(Debug)]
struct SearchKey {
    source: Arc<str>,
    filtered: Option<FilterSnapshot>,
}

impl PartialEq for SearchKey {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source) && self.filtered == other.filtered
    }
}

#[derive(Debug)]
struct FilterSnapshot {
    semantic_revision: u64,
    entries: Arc<VisibleEntries>,
    pending: bool,
}

impl PartialEq for FilterSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.semantic_revision == other.semantic_revision
            && self.pending == other.pending
            && Arc::ptr_eq(&self.entries, &other.entries)
    }
}

#[derive(Debug, Default)]
struct SearchCompletion {
    generation: AtomicU64,
    result: Mutex<Option<CompletedSearch>>,
}

impl SearchCompletion {
    fn advance(&self) -> u64 {
        let mut result = self.result.lock();
        let generation = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        *result = None;
        generation
    }

    fn complete(&self, generation: u64, result: Result<Vec<SourceOccurrence>, String>) {
        let mut slot = self.result.lock();
        if self.generation.load(Ordering::SeqCst) == generation {
            *slot = Some(CompletedSearch { generation, result });
        }
    }
}

#[derive(Debug)]
struct CompletedSearch {
    generation: u64,
    result: Result<Vec<SourceOccurrence>, String>,
}

struct SearchWork {
    log: LoadedLogId,
    parsed: Arc<ParsedLog>,
    entries: Option<Arc<VisibleEntries>>,
    text: String,
    generation: u64,
}

impl SearchWork {
    fn spawn(self, shared: Arc<SearchCompletion>) {
        let completion = Arc::clone(&shared);
        let generation = self.generation;
        let run = move || self.run(&shared);
        if let Some(pool) = gt_logfile::log_worker_pool() {
            pool.spawn(run);
        } else if let Err(error) = thread::Builder::new()
            .name(SEARCH_THREAD_NAME.to_owned())
            .spawn(run)
        {
            completion.complete(generation, Err(error.to_string()));
        }
    }

    fn run(self, shared: &SearchCompletion) {
        if let Some(result) =
            self.scan(&|| shared.generation.load(Ordering::Relaxed) == self.generation)
        {
            shared.complete(self.generation, result);
        }
    }

    fn scan(
        &self,
        is_current: &(impl Fn() -> bool + Sync),
    ) -> Option<Result<Vec<SourceOccurrence>, String>> {
        self.scan_in_chunks_of(is_current, SEARCH_ROWS_PER_CHUNK)
    }

    fn scan_in_chunks_of(
        &self,
        is_current: &(impl Fn() -> bool + Sync),
        rows_per_chunk: NonZeroUsize,
    ) -> Option<Result<Vec<SourceOccurrence>, String>> {
        if !is_current() {
            return None;
        }
        let matcher = match SourceSearchMatcher::compile(&self.text) {
            Ok(matcher) => matcher,
            Err(error) => return Some(Err(error)),
        };
        let count = self
            .entries
            .as_ref()
            .map_or(self.parsed.source_line_count(), |entries| entries.len());
        if count == 0 {
            return Some(Ok(Vec::new()));
        }
        let chunk_rows = rows_per_chunk.get();
        let chunk_count = count.div_ceil(chunk_rows);
        let scan_chunk = |chunk_index: usize| {
            let start = chunk_index.saturating_mul(chunk_rows);
            let end = start.saturating_add(chunk_rows).min(count);
            self.scan_row_range(start..end, &matcher, is_current)
        };
        if chunk_count == 1 {
            return scan_chunk(0);
        }

        let chunks: Option<Vec<Result<Vec<SourceOccurrence>, String>>> =
            match gt_logfile::log_worker_pool() {
                Some(pool) => {
                    pool.install(|| (0..chunk_count).into_par_iter().map(scan_chunk).collect())
                }
                None => (0..chunk_count).map(scan_chunk).collect(),
            };
        let chunks = match chunks?.into_iter().collect::<Result<Vec<_>, _>>() {
            Ok(chunks) => chunks,
            Err(error) => return Some(Err(error)),
        };
        let total_occurrences = chunks.iter().map(Vec::len).sum();
        let mut occurrences = Vec::with_capacity(total_occurrences);
        for hits in chunks {
            occurrences.extend(hits);
        }
        Some(Ok(occurrences))
    }

    fn scan_row_range(
        &self,
        rows: Range<usize>,
        matcher: &SourceSearchMatcher,
        is_current: &(impl Fn() -> bool + Sync),
    ) -> Option<Result<Vec<SourceOccurrence>, String>> {
        if !is_current() {
            return None;
        }
        let mut occurrences = Vec::new();
        for row in rows {
            let line_number = match &self.entries {
                Some(entries) => entries
                    .entry_index(row)
                    .and_then(|index| self.parsed.entries().get(index))
                    .map(|entry| entry.line_number),
                None => row.checked_add(1).and_then(|line| u32::try_from(line).ok()),
            };
            let Some(line_number) = line_number else {
                return Some(Err(
                    "Source line number exceeds the supported range".to_owned()
                ));
            };
            let Some(source) = self.parsed.source_line(line_number) else {
                continue;
            };
            matcher.push_matches(self.log, line_number, source, &mut occurrences);
        }
        Some(Ok(occurrences))
    }
}

struct SourceSearchMatcher {
    ascii: Option<AsciiTerm>,
    regex: Regex,
}

impl SourceSearchMatcher {
    fn compile(text: &str) -> Result<Self, String> {
        let regex = RegexBuilder::new(&regex::escape(text))
            .case_insensitive(true)
            .build()
            .map_err(|error| error.to_string())?;
        let ascii = (text.is_ascii() && !text.is_empty()).then(|| AsciiTerm::new(text));
        Ok(Self { ascii, regex })
    }

    fn push_matches(
        &self,
        log: LoadedLogId,
        line_number: u32,
        source: &str,
        occurrences: &mut Vec<SourceOccurrence>,
    ) {
        if let Some(ascii) = &self.ascii
            && source.is_ascii()
        {
            let mut searched_to = 0;
            while let Some(byte_range) = ascii.find_from(source, searched_to) {
                searched_to = byte_range.end;
                occurrences.push(SourceOccurrence {
                    log,
                    line_number,
                    byte_range,
                });
            }
            return;
        }
        for found in self.regex.find_iter(source) {
            occurrences.push(SourceOccurrence {
                log,
                line_number,
                byte_range: found.range(),
            });
        }
    }
}

const SEARCH_THREAD_NAME: &str = "log-source-search";

const SEARCH_ROWS_PER_CHUNK: NonZeroUsize = match NonZeroUsize::new(4_096) {
    Some(rows) => rows,
    None => NonZeroUsize::MIN,
};

#[cfg(test)]
mod tests;
