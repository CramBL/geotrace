//! Captures the log records a test reads.

use std::sync::Once;

use log::{Level, LevelFilter, Metadata, Record};
use parking_lot::Mutex;

/// One record the app logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub level: Level,
    pub target: String,
    pub message: String,
}

static RECORDS: Mutex<Vec<LogRecord>> = Mutex::new(Vec::new());

static RECORDER: Recorder = Recorder;

struct Recorder;

impl log::Log for Recorder {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &Record<'_>) {
        RECORDS.lock().push(LogRecord {
            level: record.level(),
            target: record.target().to_owned(),
            message: record.args().to_string(),
        });
    }

    fn flush(&self) {}
}

/// Installs the recorder, once per process.
///
/// The app's test binary holds one logger, and every test that reads a
/// record shares it.
pub fn install() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        log::set_logger(&RECORDER).ok();
        log::set_max_level(LevelFilter::Warn);
    });
}

/// The number of records the app logged so far.
pub fn record_count() -> usize {
    RECORDS.lock().len()
}

/// The records the app logged after `marker`.
pub fn records_since(marker: usize) -> Vec<LogRecord> {
    RECORDS.lock().iter().skip(marker).cloned().collect()
}

/// The error records the app logged after `marker` whose target ends in one
/// of `targets` and whose message is `message`.
pub fn error_records_since(marker: usize, targets: &[&str], message: &str) -> Vec<LogRecord> {
    records_since(marker)
        .into_iter()
        .filter(|record| {
            record.level == Level::Error
                && targets.iter().any(|target| record.target.ends_with(target))
                && record.message == message
        })
        .collect()
}
