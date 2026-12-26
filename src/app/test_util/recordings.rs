//! Recordings written into a real history database, and a `HistoryWorker`
//! spawned on that database.

use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use geotrace_sdk::jiff::Timestamp;
use geotrace_sdk::{Angle, Channel, NavFileBuilder, NavFix, NavFixTime, SignedDuration, Unit};
use gt_loaded_files::FileHistory;
use gt_pending_writes::PendingWrites;
use gt_plot::AnalysisConfig;
use gt_store::{
    DatabaseRef, HistoryAccess, HistoryDatabase as _, ReadOnlyRecordings, RecordingDebugTag,
    RecordingEntry, RecordingUiState, Recordings, RecordingsHandle, Store, StoredFixPlacementRule,
    StoredRecording, StoredSegmentation, StoredTrackSnapshot, StoredTrackSplitRule,
    StoredTrackTableSummary, TrackRange, TrackState,
};
use gt_test_utils::history_fixtures::StoredTrackTableFixture;
use gt_test_utils::{SyntheticGtdSpec, recording_fixtures};
use gt_track_builder::SegmentationConfig;
use tempfile::TempDir;

use crate::app::App;
use crate::app::association_batches::AssociationSubmission;
use crate::app::history_db::{HistoryWorker, ListGeneration, OpenedRecording, Response};
use crate::app::loader::{self, LoadedRecordingPlacement, LoadedRecordingResult};
use crate::app::test_util::harness;

pub fn recording_outcome(name: &str) -> LoadedRecordingResult {
    let file = gt_loader::load_bytes(&recording_fixtures::minimal_gtd_bytes(), name.to_owned())
        .expect("parse recording");
    let series = gt_plot::prepare_file_series(&file, AnalysisConfig::default());
    LoadedRecordingResult {
        file,
        series,
        history: FileHistory::None,
        history_write_attempted: false,
        applied_current_marker_settings: false,
        placement: LoadedRecordingPlacement::AddAnEntry,
        bundled_logs: Vec::new(),
    }
}

pub fn app_with_stored_tracks<'a>(
    tracks: &[TrackRange],
) -> (Harness<'a, App>, TempDir, DatabaseRef) {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = Store::open_in(dir.path());
    let db_ref = store_recording_with_segmentation(
        &store.recordings_path(),
        &recording_fixtures::two_track_gtd_bytes(),
        tracks,
        loader::stored_segmentation_from_config(&SegmentationConfig::default()),
    );
    let (mut harness, databases) = harness::app_with_the_databases_still_opening(&[]);
    harness.step();
    harness::send_open_storage_and_step(&mut harness, &databases, &store);
    (harness, dir, db_ref)
}

pub fn track_snapshot(path: &Path, recording: &DatabaseRef) -> StoredTrackSnapshot {
    let access = HistoryAccess::lock();
    let db = ReadOnlyRecordings::open_existing_read_only(path).expect("open history");
    access
        .read_track_snapshot(&db, recording)
        .expect("read stored track table")
}

pub fn worker_track_snapshot(
    worker: &HistoryWorker,
    recording: &DatabaseRef,
) -> StoredTrackSnapshot {
    track_snapshot(worker.path().expect("history path"), recording)
}

pub fn synthetic_track_snapshot(
    recording: &DatabaseRef,
    rows: &[TrackRange],
) -> StoredTrackSnapshot {
    let fixture = StoredTrackTableFixture::new(recording, rows);
    track_snapshot(&fixture.path(), recording)
}

pub fn synthetic_track_table_summary(
    recording: &DatabaseRef,
    rows: &[TrackRange],
    nav_point_times: Option<&[i64]>,
) -> StoredTrackTableSummary {
    let snapshot = synthetic_track_snapshot(recording, rows);
    StoredTrackTableSummary::parse(snapshot, nav_point_times).expect("valid synthetic track ranges")
}

pub fn opened_recording(recording: &DatabaseRef, stored: StoredRecording) -> OpenedRecording {
    OpenedRecording {
        track_snapshot: synthetic_track_snapshot(recording, stored.track_rows()),
        stored,
        ui_state: Some(Ok(RecordingUiState::default())),
        matches_reuse_payload: false,
    }
}

impl App {
    pub(in crate::app) fn recording_submission_for_test(&mut self) -> AssociationSubmission {
        self.association_batches.begin_submission(
            self.shared
                .borrow()
                .loaded_files
                .view()
                .entries()
                .map(|entry| entry.id()),
        )
    }
}

/// `point_count` nav points one second apart from `start_secs`.
pub fn bytes_starting_at(start_secs: i64, point_count: usize) -> Vec<u8> {
    gt_test_utils::synthetic_gtd_bytes(SyntheticGtdSpec {
        start: Timestamp::from_second(start_secs).expect("valid timestamp"),
        point_count,
        ..recording_fixtures::minimal_gtd_spec()
    })
}

/// A recording with one three-component accelerometer sample per fix.
/// The `accel.x` values exceed 1 g in [`ACCEL_HIGH_RANGES`].
pub fn accel_channel_gtd_bytes(speed_kmh: f64) -> Vec<u8> {
    self::accel_channel_gtd_bytes_with_sample_offset(speed_kmh, SignedDuration::ZERO)
}

pub fn accel_channel_gtd_bytes_with_sample_offset(
    speed_kmh: f64,
    sample_offset: SignedDuration,
) -> Vec<u8> {
    let spec = accel_channel_spec(speed_kmh);
    let channel = accel_channel(&spec, sample_offset);
    gt_test_utils::synthetic_gtd_bytes_with_channels(spec, vec![channel])
}

/// A recording with one three-component accelerometer sample per fix, whose
/// fixes have no position.
pub fn accel_channel_gtd_bytes_without_positions(
    speed_kmh: f64,
    sample_offset: SignedDuration,
) -> Vec<u8> {
    let spec = SyntheticGtdSpec {
        start_lat_deg: f64::NAN,
        start_lon_deg: f64::NAN,
        ..accel_channel_spec(speed_kmh)
    };
    let channel = accel_channel(&spec, sample_offset);
    gt_test_utils::synthetic_gtd_bytes_with_channels(spec, vec![channel])
}

fn accel_channel_spec(speed_kmh: f64) -> SyntheticGtdSpec {
    SyntheticGtdSpec {
        point_count: 240,
        start_lat_deg: 55.0,
        start_lon_deg: 12.0,
        lat_step_deg: 0.00005,
        lon_step_deg: 0.00008,
        heading_deg: 20.0,
        speed_kmh,
        eph_m: 1.8,
        sats_seen: 14,
        sats_in_fix: 11,
        ..recording_fixtures::minimal_gtd_spec()
    }
}

fn accel_channel(spec: &SyntheticGtdSpec, sample_offset: SignedDuration) -> Channel {
    let mut times = Vec::with_capacity(spec.point_count);
    let mut values = Vec::with_capacity(spec.point_count * 3);
    let start = spec.start;
    for i in 0..spec.point_count {
        times.push(start + SignedDuration::from_secs(i as i64) + sample_offset);
        let x = if ACCEL_HIGH_RANGES.iter().any(|r| r.contains(&i)) {
            1.5
        } else {
            0.2
        };
        values.extend([x, 0.1, 0.98]);
    }
    Channel::builder()
        .name("accel")
        .unit(Unit::G)
        .description("IMU acceleration")
        .components(["x", "y", "z"])
        .times(times)
        .values(values)
        .build()
        .expect("fixture channel is valid")
}

/// Twenty nav points one second apart from 2025-05-23 12:53:20 UTC.
pub fn sample_bytes() -> Vec<u8> {
    bytes_starting_at(1_748_000_000, SAMPLE_POINT_COUNT as usize)
}

/// The settings a recording is stored under, matching
/// `SegmentationConfig::default`.
pub fn segmentation() -> StoredSegmentation {
    StoredSegmentation {
        track_split_gap_us: 300_000_000,
        track_split_rule: StoredTrackSplitRule::StepInEitherDirection,
        fix_placement_rule: StoredFixPlacementRule::SynthesizedOrHeadinglessNoFix,
        detect_clock_discontinuities: true,
        clock_discontinuity_sigmas: 5.0,
    }
}

pub fn store_recording(path: &Path, bytes: &[u8], tracks: &[TrackRange]) -> DatabaseRef {
    store_recording_with_segmentation(path, bytes, tracks, segmentation())
}

pub fn store_recording_with_segmentation(
    path: &Path,
    bytes: &[u8],
    tracks: &[TrackRange],
    segmentation: StoredSegmentation,
) -> DatabaseRef {
    let mut db = Recordings::open_or_create(path).expect("open the history database");
    let meta = gt_store::extract_meta(bytes).expect("the recording has metadata");
    db.insert("dev", &meta, tracks, segmentation, bytes)
        .expect("store the recording")
}

/// Store `bytes` under `identity` with a track table of one live track
/// spanning every nav point of the recording.
pub fn insert_recording_as_one_whole_file_track(
    db: &mut Recordings,
    identity: &str,
    bytes: &[u8],
) -> DatabaseRef {
    let meta = gt_store::extract_meta(bytes).expect("parse meta");
    let tracks = [TrackRange {
        start: 0,
        end: meta.nav_point_count,
        state: TrackState::Live,
    }];
    db.insert(identity, &meta, &tracks, segmentation(), bytes)
        .expect("insert")
}

/// Store one recording whose twenty nav points are cut at `bounds` into live
/// tracks.
pub fn seed_recording_cut_at(path: &Path, bounds: &[u64]) {
    let mut tracks = Vec::new();
    let mut start = 0;
    for end in bounds
        .iter()
        .copied()
        .chain(std::iter::once(SAMPLE_POINT_COUNT))
    {
        tracks.push(TrackRange {
            start,
            end,
            state: TrackState::Live,
        });
        start = end;
    }
    store_recording(path, &sample_bytes(), &tracks);
}

/// Store one recording of two ten-point tracks in a database at `path`.
pub fn seed_two_track_recording(path: &Path) {
    seed_recording_cut_at(path, &[10]);
}

pub fn store_recording_with_shelved_middle_track(
    path: &Path,
    debug_time_repair_threshold: Option<SignedDuration>,
) -> DatabaseRef {
    let start = Timestamp::from_second(1_748_000_000).unwrap();
    let mut recorder = NavFileBuilder::new().open();
    for offset in [0, 10, 3600] {
        for second in offset..offset + 5 {
            recorder.add_nav_fix(
                NavFix::builder()
                    .time(NavFixTime::Receiver(
                        start + SignedDuration::from_secs(second),
                    ))
                    .lat(Angle::degrees(51.5))
                    .lon(Angle::degrees(-0.1))
                    .build(),
            );
        }
    }
    let mut recording = recorder.finish().unwrap();
    recording.nav_points_mut().rotate_left(5);
    let mut bytes = Vec::new();
    recording.write(&mut bytes).unwrap();
    let states = [TrackState::Live, TrackState::Shelved, TrackState::Live];
    let rows: [_; 3] = std::array::from_fn(|index| TrackRange {
        start: index as u64 * 5,
        end: (index as u64 + 1) * 5,
        state: states[index],
    });
    let mut meta = gt_store::extract_meta(&bytes).unwrap();
    let mut segmentation = self::segmentation();
    if let Some(threshold) = debug_time_repair_threshold {
        meta.debug_tag = Some(RecordingDebugTag::TimeRepair);
        segmentation.track_split_gap_us = i64::try_from(threshold.as_micros()).unwrap();
    }
    Recordings::open_or_create(path)
        .unwrap()
        .insert("dev", &meta, &rows, segmentation, &bytes)
        .unwrap()
}

pub fn worker_on(path: &Path) -> HistoryWorker {
    let db = Recordings::open_or_create(path).expect("reopen");
    HistoryWorker::spawn(
        RecordingsHandle::Owner(db),
        egui::Context::default(),
        PendingWrites::default(),
    )
}

/// A second sender on a worker's request channel: while it lives the worker's
/// `recv` cannot fail, so its thread stays on its loop.
pub struct HeldOpenWorkerThread(Box<dyn Send>);

impl HeldOpenWorkerThread {
    /// Lets the worker's thread reach the end of its loop.
    pub fn release(self) {
        drop(self.0);
    }
}

/// A worker whose thread stays on its request loop until the returned
/// [`HeldOpenWorkerThread`] drops, so a test controls when the shutdown join
/// returns.
pub fn spawn_worker_held_open(
    db: RecordingsHandle,
    ctx: egui::Context,
    pending_writes: PendingWrites,
) -> (HistoryWorker, HeldOpenWorkerThread) {
    let worker = HistoryWorker::spawn(db, ctx, pending_writes);
    let held_open = HeldOpenWorkerThread(Box::new(worker.second_request_sender()));
    (worker, held_open)
}

/// Block until the worker delivers exactly one response, or time out.
pub fn next_response(worker: &HistoryWorker) -> Response {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut batch = worker.poll();
        if !batch.is_empty() {
            return batch.remove(0);
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for a history worker response"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn next_visibility_response(harness: &mut Harness<'_, App>) -> Response {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut visibility = None;
        for response in harness.state().history.poll() {
            if matches!(
                response,
                Response::RecordingUiStateLoaded(_)
                    | Response::RecordingUiStateVersionUnsupported { .. }
            ) {
                visibility = Some(response);
            } else {
                harness.state_mut().handle_history_response(response);
            }
        }
        if let Some(response) = visibility {
            return response;
        }
        assert!(
            Instant::now() < deadline,
            "timed out reading track visibility"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The recordings the worker's database holds, as the History window lists
/// them.
pub fn listed_recordings(worker: &HistoryWorker) -> Vec<RecordingEntry> {
    let _ = worker.list(ListGeneration::default());
    let Response::Listed {
        entries: Ok(entries),
        ..
    } = next_response(worker)
    else {
        panic!("expected a Listed response");
    };
    entries.into_entries()
}

/// The one recording the worker's database holds, as the History window lists
/// it.
pub fn only_recording(worker: &HistoryWorker) -> RecordingEntry {
    let mut entries = listed_recordings(worker);
    assert_eq!(entries.len(), 1, "expected exactly one recording");
    entries.remove(0)
}

/// The nav points [`sample_bytes`] holds.
pub const SAMPLE_POINT_COUNT: u64 = 20;

pub const ACCEL_HIGH_RANGES: [Range<usize>; 2] = [60..120, 180..200];
