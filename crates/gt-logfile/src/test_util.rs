#![cfg(test)]
//! Fixtures shared between the test modules of gt-logfile.

use gt_loaded_files::{FileHistory, LoadedFiles};
use gt_types::LoadedTrack;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::Offset;

use crate::{EligibleLogTime, LogChronology, ResolvedChronology, parse};

pub mod strategies;

pub fn utc(y: i16, mo: i8, d: i8, h: i8, m: i8, s: i8) -> Timestamp {
    Offset::UTC
        .to_timestamp(Date::new(y, mo, d).expect("valid date").at(h, m, s, 0))
        .expect("valid timestamp")
}

pub(crate) fn loaded_recording(tracks: Vec<LoadedTrack>) -> LoadedFiles {
    let mut files = LoadedFiles::new();
    files.push(
        gt_test_utils::loaded_file_with_tracks(tracks),
        FileHistory::None,
    );
    files
}

pub(crate) fn chronology_from_timestamps(
    timestamps: impl IntoIterator<Item = Timestamp>,
) -> ResolvedChronology {
    let text: String = timestamps
        .into_iter()
        .map(|timestamp| format!("{} entry\n", timestamp.strftime("%Y-%m-%dT%H:%M:%S%.9fZ")))
        .collect();
    let parsed = parse::parse_log(text.as_str().into(), self::utc(2026, 1, 1, 0, 0, 0))
        .expect("timestamp fixture parses");
    match parsed.chronology() {
        LogChronology::Resolved(resolved) => resolved.clone(),
        LogChronology::Unresolved(_) => panic!("fixture uses absolute timestamps"),
    }
}

pub(crate) fn eligible_time(timestamp: Timestamp) -> EligibleLogTime {
    self::chronology_from_timestamps([timestamp])
        .eligible_time(0)
        .expect("ordinary absolute timestamp is eligible")
}

/// A real journald summary with two rows per service table.
pub(crate) const EXPORTED_SUMMARY: &str = "\
----------- Journal summary -----------
Device type: nav-devkit-mk2
Logs begin at: Thu 29-May-2025 18:48:25 UTC
Logs end at  : Fri 26-Jun-2026 07:59:50 UTC
Log entries: 622286
--- Service error count ---
hal-powerd           -> 56429 Errors
ofonod               -> 1092 Errors
--- Service warning count ---
core-appd               -> 29562 Warnings
kernel               -> 315 Warnings";
