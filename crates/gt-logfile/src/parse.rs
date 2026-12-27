//! Detecting a log's format from its head, indexing every line against its
//! text, and reading the structure the exporter wrote around those lines.

use std::{num::NonZeroUsize, sync::Arc};

use jiff::Timestamp;
use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::{
    chronology::LogChronology,
    format::{self, LogFormat, RawTimestamp},
    pool,
    recognise::{self, HostnameColumn, RecognisedMessage, RecognisedService},
    session::{self, BootSession, BootSessionRange},
    structure::{StructuralExtent, StructuralLine, StructuralLineKind},
    summary::{self, EntryCountMismatch, SummaryBlock},
    text::LogText,
    years::YearResolution,
};

/// A byte range of a [`ParsedLog`]'s text, read with [`TextSlice::in_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextSlice {
    pub offset: u64,
    pub len: u32,
}

impl TextSlice {
    /// `None` for a line longer than the index's length field can address.
    fn new(offset: u64, len: usize) -> Option<Self> {
        Some(Self {
            offset,
            len: u32::try_from(len).ok()?,
        })
    }

    pub fn in_text(self, text: &str) -> &str {
        let start = self.start();
        let end = start.saturating_add(self.len as usize);
        let slice = text.get(start..end);
        debug_assert!(
            slice.is_some(),
            "{self:?} addresses text outside the log it was indexed from"
        );
        slice.unwrap_or_default()
    }

    pub(crate) fn trimmed_line_text_before_in(self, text: &str) -> &str {
        let before = text.get(..self.start()).unwrap_or_default();
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        before.get(line_start..).unwrap_or_default().trim()
    }

    fn start(self) -> usize {
        usize::try_from(self.offset).unwrap_or(usize::MAX)
    }
}

/// Where an entry's timestamp came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampKind {
    /// Parsed from the line itself.
    Anchored,

    /// The line has no timestamp. A [`crate::ResolvedChronology`] derives one from the anchored
    /// entries around it.
    Interpolated,
}

/// One line of a log kept as an entry: where its timestamp came from and the byte range of its
/// message inside the text of the [`ParsedLog`] it was indexed from. Its absolute timestamp is
/// in [`ParsedLog::chronology`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogEntry {
    pub timestamp_kind: TimestampKind,

    /// 1-based, counting every physical line of the log.
    pub line_number: u32,

    /// The text after the timestamp, or the whole line for an interpolated entry.
    pub message: TextSlice,
}

impl LogEntry {
    pub fn is_anchored(&self) -> bool {
        self.timestamp_kind == TimestampKind::Anchored
    }
}

/// A log read into the text it was parsed from, an index over its lines, and
/// the structure recognized around them.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedLog {
    text: Arc<str>,
    source_line_starts: Arc<[usize]>,
    entries: Vec<LogEntry>,

    /// One per entry of `entries`, in the same order.
    recognised_messages: Vec<RecognisedMessage>,

    /// Each service the entries name, without its process id, in the order
    /// the services first appear. A service's index here is the slot its
    /// entries carry.
    services: Vec<TextSlice>,

    hostname_column: HostnameColumn,
    boot_sessions: Vec<BootSession>,
    structural_lines: Vec<StructuralLine>,
    written_timestamps: Arc<[Option<RawTimestamp>]>,
    chronology: LogChronology,
    summary_block: Option<SummaryBlock>,
    format: LogFormat,
    anchored_entry_count: usize,
    unindexable_line_count: usize,
    replaced_byte_count: usize,
    year_reference: Timestamp,
    year_resolution: YearResolution,
}

impl ParsedLog {
    /// Recomputes from the original written timestamps, including after a successful resolution.
    /// [`YearResolution::Infer`] restores automatic inference with the original reference date.
    pub fn resolve_years_as(&self, year_resolution: YearResolution) -> Option<Self> {
        let entries: Vec<PendingLogEntry> = self
            .entries
            .iter()
            .zip(self.written_timestamps.iter().copied())
            .map(|(entry, timestamp)| PendingLogEntry {
                timestamp,
                line_number: entry.line_number,
                message: entry.message,
            })
            .collect();
        let boot_session_ranges: Vec<BootSessionRange> =
            self.boot_sessions.iter().map(BootSession::range).collect();
        let chronology = LogChronology::resolve(
            &self.text,
            &entries,
            &boot_session_ranges,
            self.summary_block.as_ref(),
            self.year_reference,
            year_resolution,
        )?;
        let mut resolved = self.clone();
        resolved.chronology = chronology;
        resolved.year_resolution = year_resolution;
        Some(resolved)
    }

    pub fn text(&self) -> &Arc<str> {
        &self.text
    }

    pub fn written_timestamp(&self, entry_index: usize) -> Option<&str> {
        self.written_timestamps
            .get(entry_index)
            .copied()
            .flatten()?;
        Some(
            self.entries
                .get(entry_index)?
                .message
                .trimmed_line_text_before_in(&self.text),
        )
    }

    pub fn source_line_count(&self) -> usize {
        self.source_line_starts.len()
    }

    pub fn source_line(&self, line_number: u32) -> Option<&str> {
        let index = usize::try_from(line_number.checked_sub(1)?).ok()?;
        let start = *self.source_line_starts.get(index)?;
        let end = self
            .source_line_starts
            .get(index + 1)
            .copied()
            .unwrap_or(self.text.len());
        let source = self.text.get(start..end)?;
        Some(
            source
                .strip_suffix('\n')
                .map_or(source, |line| line.strip_suffix('\r').unwrap_or(line)),
        )
    }

    /// Every kept line, anchored and interpolated alike, in file order.
    pub fn entries(&self) -> &[LogEntry] {
        &self.entries
    }

    /// What was recognised in each entry's message, indexed as
    /// [`ParsedLog::entries`] is.
    pub fn recognised_messages(&self) -> &[RecognisedMessage] {
        &self.recognised_messages
    }

    /// The services the log's entries name, each without its process id, in
    /// the order they first appear, which is the order slots are handed out
    /// in.
    pub fn services_by_first_appearance(&self) -> impl Iterator<Item = &str> {
        self.services
            .iter()
            .map(|service| service.in_text(&self.text))
    }

    /// Whether the log's messages open with the host that wrote them, decided
    /// from the head of the log.
    pub fn hostname_column(&self) -> HostnameColumn {
        self.hostname_column
    }

    pub fn boot_sessions(&self) -> &[BootSession] {
        &self.boot_sessions
    }

    pub fn session_entries(&self, session: &BootSession) -> &[LogEntry] {
        self.entries
            .get(session.entry_range.clone())
            .unwrap_or_default()
    }

    /// The recognized non-entry lines, in file order.
    pub fn structural_lines(&self) -> &[StructuralLine] {
        &self.structural_lines
    }

    pub fn chronology(&self) -> &LogChronology {
        &self.chronology
    }

    pub fn summary_block(&self) -> Option<&SummaryBlock> {
        self.summary_block.as_ref()
    }

    /// Set when the exporter counted entries and arrived at another number
    /// than this parse did.
    pub fn exporter_entry_count_mismatch(&self) -> Option<EntryCountMismatch> {
        let stated_by_exporter = self.summary_block.as_ref()?.entry_count?;
        let anchored_by_parse = u64::try_from(self.anchored_entry_count).unwrap_or(u64::MAX);
        (stated_by_exporter != anchored_by_parse).then_some(EntryCountMismatch {
            stated_by_exporter,
            anchored_by_parse,
        })
    }

    pub fn format(&self) -> LogFormat {
        self.format
    }

    pub fn anchored_entry_count(&self) -> usize {
        self.anchored_entry_count
    }

    /// Lines dropped because the index cannot address them: a line whose text
    /// exceeds [`u32::MAX`] bytes. Normally zero.
    pub fn unindexable_line_count(&self) -> usize {
        self.unindexable_line_count
    }

    /// Bytes [`LogText::decode_lossy`] replaced to read this log as UTF-8.
    pub fn replaced_byte_count(&self) -> usize {
        self.replaced_byte_count
    }

    pub fn year_reference(&self) -> Timestamp {
        self.year_reference
    }

    pub fn year_resolution(&self) -> YearResolution {
        self.year_resolution
    }

    pub fn message(&self, entry: &LogEntry) -> &str {
        entry.message.in_text(&self.text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LogParseError {
    #[error("Log is empty")]
    Empty,

    #[error(
        "Not a recognised log: no line has a timestamp in a known format \
         (first line: {first_line:?})"
    )]
    NoRecognisedFormat { first_line: String },
}

/// Saved logs must reuse `year_reference` when exporter bounds are absent.
/// Syslog years resolve after boot segmentation and before interpolation.
/// A log whose years cannot be resolved parses to [`LogChronology::Unresolved`].
pub fn parse_log(text: LogText, year_reference: Timestamp) -> Result<ParsedLog, LogParseError> {
    parse_log_with_year_resolution(text, year_reference, YearResolution::Infer)
}

/// Reads `text` as [`parse_log`] does, with the years resolved under `year_resolution`.
pub fn parse_log_with_year_resolution(
    text: LogText,
    year_reference: Timestamp,
    year_resolution: YearResolution,
) -> Result<ParsedLog, LogParseError> {
    parse_in_chunks(text, year_reference, year_resolution, CHUNK_TARGET_BYTES)
}

/// Reads `text` as [`parse_log`] does, over chunks of `chunk_target_bytes`, so
/// a test drives the chunk merge over a log of any length.
pub fn parse_log_in_chunks_of(
    text: LogText,
    year_reference: Timestamp,
    chunk_target_bytes: NonZeroUsize,
) -> Result<ParsedLog, LogParseError> {
    parse_in_chunks(
        text,
        year_reference,
        YearResolution::Infer,
        chunk_target_bytes,
    )
}

fn parse_in_chunks(
    text: LogText,
    year_reference: Timestamp,
    year_resolution: YearResolution,
    chunk_target_bytes: NonZeroUsize,
) -> Result<ParsedLog, LogParseError> {
    let (text, replaced_byte_count) = text.into_parts();
    let format = detect_head_format(&text)?;
    let hostname_column = detect_hostname_column(&text, format);
    let layout = LogLayout {
        format,
        hostname_column,
    };
    let mut index = index_lines_in_file_order(&text, layout, chunk_target_bytes);
    let summary_block = index.take_trailing_summary_block(&text);
    let boot_session_ranges =
        session::segment_into_boot_session_ranges(&text, &index.entries, &index.structural_lines);
    let Some(chronology) = LogChronology::resolve(
        &text,
        &index.entries,
        &boot_session_ranges,
        summary_block.as_ref(),
        year_reference,
        year_resolution,
    ) else {
        return Err(index.no_anchored_entry_error(&text));
    };
    let mut entries = Vec::with_capacity(index.entries.len());
    let mut written_timestamps = Vec::with_capacity(index.entries.len());
    let mut anchored_entry_count = 0_usize;
    for entry in &index.entries {
        let timestamp_kind = match entry.timestamp {
            Some(_) => {
                anchored_entry_count += 1;
                TimestampKind::Anchored
            }
            None => TimestampKind::Interpolated,
        };
        entries.push(LogEntry {
            timestamp_kind,
            line_number: entry.line_number,
            message: entry.message,
        });
        written_timestamps.push(entry.timestamp);
    }

    Ok(ParsedLog {
        text,
        source_line_starts: Arc::from(index.source_line_starts),
        entries,
        recognised_messages: index.recognised_messages,
        services: index.services,
        hostname_column,
        boot_sessions: session::number_boot_sessions(&boot_session_ranges),
        structural_lines: index.structural_lines,
        written_timestamps: Arc::from(written_timestamps),
        chronology,
        summary_block,
        format,
        anchored_entry_count,
        unindexable_line_count: index.unindexable_line_count,
        replaced_byte_count,
        year_reference,
        year_resolution,
    })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingLogEntry {
    pub timestamp: Option<RawTimestamp>,
    pub line_number: u32,
    pub message: TextSlice,
}

/// What the head of the log decided about every line of it: how a line writes
/// its timestamp, and whether its message opens with the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogLayout {
    format: LogFormat,
    hostname_column: HostnameColumn,
}

/// Reads the head of the log for the `journalctl` shape - a word with no colon
/// before a word ending in one - and takes the shape most of those lines have
/// for the whole log.
fn detect_hostname_column(text: &str, format: LogFormat) -> HostnameColumn {
    let mut read = 0_usize;
    let mut with_a_hostname = 0_usize;
    for line in text.lines().take(HOSTNAME_DETECTION_LINE_LIMIT) {
        let Some((_, message)) = format::parse_line(line.trim(), format) else {
            continue;
        };
        read += 1;
        if recognise::opens_with_a_hostname(message) {
            with_a_hostname += 1;
        }
    }
    match with_a_hostname * 2 > read {
        true => HostnameColumn::Present,
        false => HostnameColumn::Absent,
    }
}

/// The services one stretch of a log names, numbered in the order they first
/// appear in it.
///
/// The chunk parse numbers them while the line it read is still in cache:
/// numbering in one pass over the whole text afterwards took 195 ms over a
/// 100 MiB log, against 57 ms here.
#[derive(Default)]
struct ServiceTable<'text> {
    slot_of_service: FxHashMap<&'text str, u16>,

    /// In first-appearance order, so a service's slot is its index here.
    names: Vec<TextSlice>,
}

impl<'text> ServiceTable<'text> {
    fn slot_of(
        &mut self,
        message: &'text str,
        message_offset: u64,
        service: RecognisedService,
    ) -> Option<u16> {
        let span = service.span();
        let identity = service.identity_in(message)?;
        let slice = TextSlice::new(
            message_offset.saturating_add(span.start as u64),
            identity.len(),
        )?;
        Some(self.slot_of_name(identity, slice))
    }

    /// The slot `name` holds, a new one where this table has not seen it. The
    /// slot saturates at [`u16::MAX`], which a log of that many services
    /// shares between the rest of them.
    fn slot_of_name(&mut self, name: &'text str, slice: TextSlice) -> u16 {
        let next_slot = u16::try_from(self.names.len()).unwrap_or(u16::MAX);
        let names = &mut self.names;
        *self.slot_of_service.entry(name).or_insert_with(|| {
            names.push(slice);
            next_slot
        })
    }
}

/// The services of a whole log, and what the slots of each of its chunks mean
/// in it.
struct MergedServices {
    /// In the order the log first names them.
    names: Vec<TextSlice>,

    /// One list per chunk, in chunk order, indexed by that chunk's own slots.
    log_slot_of_chunk_slot: Vec<Vec<u16>>,
}

/// Numbers the services of the whole log over the tables its chunks built,
/// keeping the order the log first names them.
fn merge_service_tables(text: &str, chunks: &[LineIndex]) -> MergedServices {
    let mut merged = ServiceTable::default();
    let log_slot_of_chunk_slot = chunks
        .iter()
        .map(|chunk| {
            chunk
                .services
                .iter()
                .map(|name| merged.slot_of_name(name.in_text(text), *name))
                .collect()
        })
        .collect();
    MergedServices {
        names: merged.names,
        log_slot_of_chunk_slot,
    }
}

fn detect_head_format(text: &str) -> Result<LogFormat, LogParseError> {
    let head: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(FORMAT_DETECTION_LINE_LIMIT)
        .collect();

    if let Some(format) = head.iter().copied().find_map(format::detect_format) {
        return Ok(format);
    }
    match head.first() {
        Some(first) => Err(LogParseError::NoRecognisedFormat {
            first_line: gt_fmt::truncate_with_ellipsis(first, ERROR_LINE_EXCERPT_CHARS)
                .into_owned(),
        }),
        None => Err(LogParseError::Empty),
    }
}

#[derive(Default)]
struct LineIndex {
    source_line_starts: Vec<usize>,
    entries: Vec<PendingLogEntry>,

    /// One per entry, pushed and dropped with it.
    recognised_messages: Vec<RecognisedMessage>,

    /// The services these entries name, in the order they first appear here.
    /// A slot in `recognised_messages` indexes this list.
    services: Vec<TextSlice>,

    structural_lines: Vec<StructuralLine>,
    line_count: u32,
    unindexable_line_count: usize,
}

impl LineIndex {
    fn with_estimated_lines(estimated_lines: usize) -> Self {
        Self {
            source_line_starts: Vec::with_capacity(estimated_lines),
            entries: Vec::with_capacity(estimated_lines),
            recognised_messages: Vec::with_capacity(estimated_lines),
            ..Self::default()
        }
    }

    /// Joins per-chunk indices, given in the order their chunks appear in the
    /// log, numbering their lines from the head of the whole log and their
    /// services in the order the log first names them.
    fn concatenated(text: &str, chunks: &[Self]) -> Self {
        let merged = merge_service_tables(text, chunks);
        let total_source_lines = chunks
            .iter()
            .map(|chunk| chunk.source_line_starts.len())
            .sum();
        let total_entries = chunks.iter().map(|chunk| chunk.entries.len()).sum();
        let total_structural = chunks
            .iter()
            .map(|chunk| chunk.structural_lines.len())
            .sum();
        let mut joined = Self {
            source_line_starts: Vec::with_capacity(total_source_lines),
            entries: Vec::with_capacity(total_entries),
            recognised_messages: Vec::with_capacity(total_entries),
            structural_lines: Vec::with_capacity(total_structural),
            services: merged.names,
            ..Self::default()
        };
        for (chunk, log_slot_of_chunk_slot) in chunks.iter().zip(&merged.log_slot_of_chunk_slot) {
            let lines_before = joined.line_count;
            joined
                .source_line_starts
                .extend_from_slice(&chunk.source_line_starts);
            joined
                .entries
                .extend(chunk.entries.iter().map(|entry| PendingLogEntry {
                    line_number: entry.line_number.saturating_add(lines_before),
                    ..*entry
                }));
            joined
                .recognised_messages
                .extend(chunk.recognised_messages.iter().map(|recognised| {
                    let mut recognised = *recognised;
                    if let Some(service) = recognised.service()
                        && let Some(slot) = log_slot_of_chunk_slot.get(usize::from(service.slot()))
                    {
                        recognised.set_service_slot(*slot);
                    }
                    recognised
                }));
            joined
                .structural_lines
                .extend(chunk.structural_lines.iter().map(|line| StructuralLine {
                    line_number: line.line_number.saturating_add(lines_before),
                    ..*line
                }));
            joined.line_count = lines_before.saturating_add(chunk.line_count);
            joined.unindexable_line_count += chunk.unindexable_line_count;
        }
        joined
    }

    /// The failure of a log whose one line matching a timestamp format turned
    /// out to sit inside a structural block.
    fn no_anchored_entry_error(&self, text: &str) -> LogParseError {
        match self.entries.first() {
            Some(entry) => LogParseError::NoRecognisedFormat {
                first_line: gt_fmt::truncate_with_ellipsis(
                    entry.message.in_text(text),
                    ERROR_LINE_EXCERPT_CHARS,
                )
                .into_owned(),
            },
            None => LogParseError::Empty,
        }
    }

    fn push_classified_line<'text>(
        &mut self,
        line: PositionedLine<'text>,
        layout: LogLayout,
        services: &mut ServiceTable<'text>,
    ) {
        if let Some((timestamp, message)) = format::parse_line(line.trimmed, layout.format) {
            self.push_anchored_entry(line, timestamp, message, layout.hostname_column, services);
            return;
        }
        let Some(text) = TextSlice::new(line.offset_of_trimmed, line.trimmed.len()) else {
            self.unindexable_line_count += 1;
            return;
        };
        match StructuralLineKind::matching_line(line.trimmed) {
            Some(kind) => self.structural_lines.push(StructuralLine {
                kind,
                line_number: line.line_number,
                text,
            }),
            None => self.push_entry(
                PendingLogEntry {
                    timestamp: None,
                    line_number: line.line_number,
                    message: text,
                },
                line.trimmed,
                layout.hostname_column,
                services,
            ),
        }
    }

    /// The one way an entry enters the index: its recognised message is pushed
    /// with it, so the two stay indexed alike, and its service takes a slot in
    /// `services`.
    fn push_entry<'text>(
        &mut self,
        entry: PendingLogEntry,
        message: &'text str,
        hostname_column: HostnameColumn,
        services: &mut ServiceTable<'text>,
    ) {
        let mut recognised = recognise::recognise_message(message, hostname_column);
        if let Some(service) = recognised.service()
            && let Some(slot) = services.slot_of(message, entry.message.offset, service)
        {
            recognised.set_service_slot(slot);
        }
        self.entries.push(entry);
        self.recognised_messages.push(recognised);
    }

    fn push_anchored_entry<'text>(
        &mut self,
        line: PositionedLine<'text>,
        timestamp: RawTimestamp,
        message: &'text str,
        hostname_column: HostnameColumn,
        services: &mut ServiceTable<'text>,
    ) {
        // Every format returns the message as a trailing slice of the line.
        let message_start = line.trimmed.len().checked_sub(message.len());
        debug_assert_eq!(
            message_start.and_then(|start| line.trimmed.get(start..)),
            Some(message),
            "the message is a trailing slice of the line it was read from"
        );
        let slice = message_start.and_then(|start| {
            TextSlice::new(
                line.offset_of_trimmed.saturating_add(start as u64),
                message.len(),
            )
        });
        match slice {
            Some(slice) => self.push_entry(
                PendingLogEntry {
                    timestamp: Some(timestamp),
                    line_number: line.line_number,
                    message: slice,
                },
                message,
                hostname_column,
                services,
            ),
            None => self.unindexable_line_count += 1,
        }
    }

    /// Reclassifies the exporter's summary block - its header line and
    /// everything after it - as structural, whatever the chunk parse read those
    /// lines as, and reads what the block states.
    fn take_trailing_summary_block(&mut self, text: &str) -> Option<SummaryBlock> {
        let header = self
            .structural_lines
            .iter()
            .copied()
            .find(|line| line.kind.extent() == StructuralExtent::ToEndOfLog)?;

        self.entries.truncate(
            self.entries
                .partition_point(|entry| entry.line_number < header.line_number),
        );
        self.recognised_messages.truncate(self.entries.len());
        self.structural_lines.truncate(
            self.structural_lines
                .partition_point(|line| line.line_number < header.line_number),
        );

        let block_start = usize::try_from(header.text.offset).unwrap_or(usize::MAX);
        let block_text = text.get(block_start..).unwrap_or_default();
        let mut block_lines: Vec<&str> = Vec::new();
        for line in positioned_lines(block_text, header.text.offset, header.line_number) {
            if line.trimmed.is_empty() {
                continue;
            }
            match TextSlice::new(line.offset_of_trimmed, line.trimmed.len()) {
                Some(text) => {
                    self.structural_lines.push(StructuralLine {
                        kind: header.kind,
                        line_number: line.line_number,
                        text,
                    });
                    block_lines.push(line.trimmed);
                }
                None => self.unindexable_line_count += 1,
            }
        }

        Some(summary::parse_summary_block(block_lines))
    }
}

/// Indexes every line of `text`, spreading a log longer than
/// `chunk_target_bytes` over [`pool::log_worker_pool`].
///
/// The index comes out in file order and needs no sort to put it there: chunks
/// concatenate in the order they appear in the log.
fn index_lines_in_file_order(
    text: &str,
    layout: LogLayout,
    chunk_target_bytes: NonZeroUsize,
) -> LineIndex {
    let chunks = newline_aligned_chunks(text, chunk_target_bytes);
    match chunks.as_slice() {
        [] => LineIndex::default(),
        [only] => only.parse(layout),
        many => match pool::log_worker_pool() {
            Some(pool) => pool.install(|| {
                let per_chunk: Vec<LineIndex> =
                    many.par_iter().map(|chunk| chunk.parse(layout)).collect();
                LineIndex::concatenated(text, &per_chunk)
            }),
            None => LineIndex::concatenated(
                text,
                &many
                    .iter()
                    .map(|chunk| chunk.parse(layout))
                    .collect::<Vec<_>>(),
            ),
        },
    }
}

/// One newline-aligned slice of a log's text, and where it starts in that text.
struct LogChunk<'text> {
    offset_in_text: u64,
    text: &'text str,
}

/// Splits `text` into slices of at least `chunk_target_bytes` that each end
/// after a newline, so no line spans two chunks.
fn newline_aligned_chunks(text: &str, chunk_target_bytes: NonZeroUsize) -> Vec<LogChunk<'_>> {
    let mut chunks = Vec::new();
    let mut start = 0;

    while start < text.len() {
        let unaligned_end = start
            .saturating_add(chunk_target_bytes.get())
            .min(text.len());
        let past_target = text.as_bytes().get(unaligned_end..).unwrap_or_default();
        let end = memchr::memchr(b'\n', past_target)
            .map_or(text.len(), |newline| unaligned_end + newline + 1);
        // Every bound is a character boundary: a newline is never part of a
        // multi-byte character.
        let chunk_text = text.get(start..end);
        debug_assert!(
            chunk_text.is_some(),
            "chunk {start}..{end} splits the log text mid-character"
        );
        chunks.push(LogChunk {
            offset_in_text: start as u64,
            text: chunk_text.unwrap_or_default(),
        });
        start = end;
    }

    chunks
}

impl LogChunk<'_> {
    /// Indexes every line of this chunk against the offsets of the whole log
    /// text, numbering lines from the head of the chunk.
    fn parse(&self, layout: LogLayout) -> LineIndex {
        let mut index =
            LineIndex::with_estimated_lines(self.text.len() / ESTIMATED_BYTES_PER_LOG_LINE);
        let mut services = ServiceTable::default();
        for line in positioned_lines(self.text, self.offset_in_text, 1) {
            index.source_line_starts.push(line.offset_of_line);
            index.line_count = line.line_number;
            if line.trimmed.is_empty() {
                continue;
            }
            index.push_classified_line(line, layout, &mut services);
        }
        index.services = services.names;
        index
    }
}

/// One physical line of a log, trimmed of its indent and line ending.
#[derive(Debug, Clone, Copy)]
struct PositionedLine<'text> {
    line_number: u32,
    offset_of_line: usize,
    trimmed: &'text str,
    offset_of_trimmed: u64,
}

/// Walks every physical line of `text`, empty ones included, numbering from
/// `first_line_number` and offsetting from `first_offset`.
fn positioned_lines(
    text: &str,
    first_offset: u64,
    first_line_number: u32,
) -> impl Iterator<Item = PositionedLine<'_>> {
    let mut offset = first_offset;
    let mut line_number = first_line_number;
    text.split_inclusive('\n').map(move |line| {
        let offset_of_line = offset;
        offset = offset.saturating_add(line.len() as u64);
        let this_line_number = line_number;
        line_number = line_number.saturating_add(1);
        let indent = line.len() - line.trim_start().len();
        PositionedLine {
            line_number: this_line_number,
            offset_of_line: usize::try_from(offset_of_line).unwrap_or(usize::MAX),
            trimmed: line.trim(),
            offset_of_trimmed: offset_of_line.saturating_add(indent as u64),
        }
    })
}

const ESTIMATED_BYTES_PER_LOG_LINE: usize = 128;

/// Non-empty lines the format detector reads before giving up on the log.
const FORMAT_DETECTION_LINE_LIMIT: usize = 10;

/// Lines from the head of the log the hostname decision reads. One exporter
/// writes one layout, so the head decides for the whole log, as it decides the
/// timestamp format.
const HOSTNAME_DETECTION_LINE_LIMIT: usize = 200;

/// Characters of the offending line quoted in a [`LogParseError`].
pub(crate) const ERROR_LINE_EXCERPT_CHARS: NonZeroUsize = match NonZeroUsize::new(120) {
    Some(chars) => chars,
    None => NonZeroUsize::MIN,
};

/// Text one worker indexes, before the chunk's end is aligned forward to the
/// next newline. A log shorter than this is indexed on the calling thread.
const CHUNK_TARGET_BYTES: NonZeroUsize = match NonZeroUsize::new(16 * 1024 * 1024) {
    Some(bytes) => bytes,
    None => NonZeroUsize::MIN,
};

#[cfg(test)]
mod tests;
