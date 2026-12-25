#![cfg(test)]
//! Logs and recordings the crate's tests associate against each other.

use gt_history_types::{DatabaseRef, RecordingMeta};
use gt_loaded_files::{FileHistory, LoadedFileId, LoadedFiles, RecordingNames};
use gt_logfile::ParsedLog;
use gt_test_utils::fixtures;
use gt_types::{AssociationConfig, AssociationWindow, Latitude, LoadedFile, Longitude, NavPoint};
use gt_ui_types::LogMatches;
use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::{LoadedLog, LoadedLogs, RecordingKey};

/// The window the tests associate with, matching the app's default.
pub(crate) fn association_window() -> AssociationWindow {
    AssociationConfig::default().log_association_window
}

/// The moment the fixture log's first entry is written at, and the fixture
/// recordings' first fix.
pub(crate) fn start() -> Timestamp {
    Offset::UTC
        .to_timestamp(Date::constant(2026, 1, 1).at(14, 2, 11, 0))
        .expect("valid timestamp")
}

/// A log of `count` entries, one per second from [`start`], in the ISO format
/// the parser detects from the head of the log.
pub(crate) fn parsed_log(count: usize) -> ParsedLog {
    parsed_log_of_service("navsyncd", count)
}

/// [`parsed_log`] with `service` writing the entries, which is what makes two
/// fixture logs differ in content.
pub(crate) fn parsed_log_of_service(service: &str, count: usize) -> ParsedLog {
    let text: String = (0..count)
        .map(|second| {
            let time = start() + SignedDuration::from_secs(second as i64);
            format!(
                "{} {service}: entry {second}\n",
                time.strftime("%Y-%m-%d %H:%M:%S")
            )
        })
        .collect();
    parsed_log_of_text(&text)
}

/// The log `text` parses into, in the format its head declares.
pub(crate) fn parsed_log_of_text(text: &str) -> ParsedLog {
    gt_logfile::parse_log(text.into(), start()).expect("the fixture log parses")
}

pub(crate) fn log_of(count: usize) -> LoadedLog {
    LoadedLog::new(
        Some("navsyncd.log".to_owned()),
        parsed_log(count),
        association_window(),
    )
}

/// The pasted [`gt_test_utils::UNRESOLVED_YEARS_LOG`].
pub(crate) fn log_with_unresolved_years() -> LoadedLog {
    LoadedLog::new(
        None,
        parsed_log_of_text(gt_test_utils::UNRESOLVED_YEARS_LOG),
        association_window(),
    )
}

/// A log of `count` entries written by `service`, which
/// [`LoadedLogs::push`](crate::LoadedLogs::push) tells apart from [`log_of`].
pub(crate) fn log_of_service(service: &str, count: usize) -> LoadedLog {
    LoadedLog::new(
        Some(format!("{service}.log")),
        parsed_log_of_service(service, count),
        association_window(),
    )
}

/// A recording of `count` fixes from [`start`], its first fix at
/// `first_lat_deg` so tests can tell two recordings apart by where an entry
/// landed.
pub(crate) fn recording_at(first_lat_deg: f64, count: usize) -> LoadedFile {
    recording_of(fixtures::nav_points_walking_from(
        gt_types::chrono_timestamp(start()),
        count,
        1,
        Latitude::new(first_lat_deg),
        Longitude::new(12.0),
    ))
}

/// [`recording_at`] under `filename`, which is the name the fixture template
/// resolves for it.
pub(crate) fn recording_named(filename: &str, first_lat_deg: f64, count: usize) -> LoadedFile {
    let mut recording = recording_at(first_lat_deg, count);
    recording.metadata.filename = filename.to_owned();
    recording
}

/// A recording of `count` fixes, one per second, starting `offset` after the
/// fixture log does.
pub(crate) fn recording_from(offset: SignedDuration, count: usize) -> LoadedFile {
    recording_of(fixtures::nav_points_walking_from(
        gt_types::chrono_timestamp(start() + offset),
        count,
        1,
        Latitude::new(55.0),
        Longitude::new(12.0),
    ))
}

/// A recording of `first_track + second_track` fixes, one per second from
/// [`start`], cut into two tracks at `first_track`.
pub(crate) fn recording_in_two_tracks(first_track: usize, second_track: usize) -> LoadedFile {
    let points = fixtures::nav_points_walking_from(
        gt_types::chrono_timestamp(start()),
        first_track + second_track,
        1,
        Latitude::new(55.0),
        Longitude::new(12.0),
    );
    let (first, second) = points.split_at(first_track.min(points.len()));
    recording_of_tracks(vec![first.to_vec(), second.to_vec()])
}

pub(crate) fn recording_with_track_offsets(tracks: &[(SignedDuration, usize)]) -> LoadedFile {
    recording_of_tracks(
        tracks
            .iter()
            .map(|(offset, count)| {
                fixtures::nav_points_walking_from(
                    gt_types::chrono_timestamp(start() + *offset),
                    *count,
                    1,
                    Latitude::new(55.0),
                    Longitude::new(12.0),
                )
            })
            .collect(),
    )
}

pub(crate) fn recording_of(points: Vec<NavPoint>) -> LoadedFile {
    recording_of_tracks(vec![points])
}

/// A recording of no fixes at all: it has no track and covers no span.
pub(crate) fn recording_with_no_track() -> LoadedFile {
    recording_of_tracks(Vec::new())
}

fn recording_of_tracks(tracks: Vec<Vec<NavPoint>>) -> LoadedFile {
    gt_test_utils::loaded_file_with_tracks(
        tracks
            .into_iter()
            .map(gt_test_utils::loaded_track_with_points)
            .collect(),
    )
}

pub(crate) fn loaded(files: Vec<LoadedFile>) -> LoadedFiles {
    let mut loaded = LoadedFiles::new();
    for file in files {
        loaded.push(file, FileHistory::None);
    }
    loaded
}

pub(crate) fn id_of(files: &LoadedFiles, index: usize) -> LoadedFileId {
    files
        .view()
        .get(index)
        .map(|entry| entry.id())
        .expect("the fixture file is loaded")
}

/// The key the fixture recording at `index` is anchored under.
pub(crate) fn key_of(files: &LoadedFiles, index: usize) -> RecordingKey {
    files
        .view()
        .get(index)
        .map(RecordingKey::of_loaded_recording)
        .expect("the fixture file is loaded")
}

/// Anchors `log` to the fixture recording at `index`, as choosing that
/// recording in the viewer does.
pub(crate) fn anchor_to(log: &mut LoadedLog, files: &LoadedFiles, index: usize) {
    log.anchor_to(key_of(files, index), &files.view());
}

/// The recording in the history database the crate's tests anchor a stored log
/// to.
pub(crate) fn stored_recording_ref() -> DatabaseRef {
    recording_ref_of_group("2026-01-01T14-02-11")
}

/// The recording the history database holds under `group_name`, for the tests
/// telling two stored recordings apart.
pub(crate) fn recording_ref_of_group(group_name: &str) -> DatabaseRef {
    DatabaseRef {
        identity: "nav-devkit-mk2".to_owned(),
        group_name: group_name.to_owned(),
    }
}

/// The session sidecar of a recording the history database holds as `db_ref`.
pub(crate) fn stored_in_history(db_ref: &DatabaseRef) -> FileHistory {
    FileHistory::recording(
        db_ref.identity.clone(),
        RecordingMeta::default(),
        Some(db_ref.clone()),
    )
}

/// What `logs` put on the map, taking their recording names from `recordings`.
pub(crate) fn map_matches<'a>(
    logs: &'a mut LoadedLogs,
    recordings: &LoadedFiles,
) -> &'a LogMatches {
    logs.map_matches(
        recordings.view(),
        &RecordingNames::resolve(recordings.view(), RECORDING_NAME_TEMPLATE),
    )
}

/// The template the fixtures resolve recording names under, as the app's
/// default does.
const RECORDING_NAME_TEMPLATE: &str = "{filename}";
