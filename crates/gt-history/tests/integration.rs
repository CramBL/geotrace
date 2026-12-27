use std::path::Path;
#[cfg(feature = "backend-pure")]
use std::path::PathBuf;
#[cfg(feature = "backend-pure")]
use std::slice;
use std::{env, fs};

use geotrace_sdk::jiff::Timestamp;
use geotrace_sdk::{
    Angle, BootTime, Constellation, NavFile, NavFileBuilder, NavFix, NavFixTime,
    PositionProvenance, SatelliteCoverage, SatelliteEvidence, SatelliteIdentity,
    SatelliteMembership, SatelliteObservationReport, SatelliteReportPlacement, SatelliteScope,
    SatelliteUsage, SatelliteUsageReport, SignedDuration, SolutionDimension, SolutionState,
};
use gt_history::{
    Database, DatabaseRef, DbError, HistoryAccess, HistoryDatabase, IdentityRename, LogAttachment,
    LogAttachmentId, LogContentHash, ReadOnlyDatabase, ReadOnlyHistoryDatabase, RecordingDebugTag,
    RecordingMeta, StoredFixPlacementRule, StoredRecording, StoredSegmentation, StoredTrackKey,
    StoredTrackRangeError, StoredTrackRowIndex, StoredTrackSplitRule, StoredTrackTable,
    StoredTrackTimeRange, StoredUtcTimeRange, TrackLayoutVisibility, TrackRange, TrackState,
};
#[cfg(feature = "backend-sys")]
use gt_history_backend_pure::PureDb;
use gt_history_types::{
    ATTR_END_US, ATTR_EVENT_MARKER_COUNT, ATTR_GTD_SIZE_BYTES, ATTR_IDENTITY, ATTR_MARKER_COUNT,
    ATTR_NAV_POINT_COUNT, ATTR_SAT_REPORT_COUNT, ATTR_SEG_CLOCK_SIGMAS, ATTR_SEG_DETECT_CLOCK,
    ATTR_SEG_GAP_US, ATTR_SEG_PLACEMENT_RULE, ATTR_SEG_SPLIT_RULE, ATTR_START_US,
    CURRENT_SCHEMA_VERSION, CURRENT_UI_STATE_VERSION, GTD_VERSION_ATTR, HIDDEN_TRACKS_DATASET,
    LEGACY_TRACK_HIDDEN_DATASET, RecordingUiState, SCHEMA_VERSION_ATTR, TRACK_END_DATASET,
    TRACK_START_DATASET, TRACK_STATE_DATASET, TRACKS_GROUP, UI_STATE_GROUP, UI_STATE_VERSION_ATTR,
    UiStateVersionReporter, UiStateVersionTooNew, fixtures,
};
use gt_test_utils::navigation_evidence_fixtures::{self, NavigationDetail};
use gt_track_builder::{FixPlacementRule, SegmentationConfig};
use gt_types::{LoadedFile, LoadedTrack, SatelliteQueryScope};
#[cfg(feature = "backend-sys")]
use hdf5::file::FileSpaceStrategy as NativeFileSpaceStrategy;
#[cfg(feature = "backend-sys")]
use hdf5::types::{FixedUnicode, VarLenUnicode};
use hdf5::{File as NativeFile, ObjectReference1, ReferencedObject};
use hdf5_pure::{
    AttrValue, Datatype, DatatypeByteOrder, DeflateLevel, File, FileBuilder, FileSpaceSettings,
    FileSpaceStrategy, FixedPointType,
};
use rstest::rstest;
#[cfg(feature = "backend-pure")]
use tempfile::TempDir;

/// Single-track convenience wrappers over the per-track API.
trait TestDbExt {
    /// Insert a recording with a single track spanning all nav points.
    fn insert_simple(
        &mut self,
        identity: &str,
        meta: &RecordingMeta,
        bytes: &[u8],
    ) -> Result<DatabaseRef, DbError>;
    /// Load just the reconstructed GTD bytes.
    fn load_bytes(&self, db_ref: &DatabaseRef) -> Result<Vec<u8>, DbError>;
    /// Load the full stored recording (bytes + tracks + settings).
    fn load_full(&self, db_ref: &DatabaseRef) -> Result<StoredRecording, DbError>;
}

impl TestDbExt for Database {
    fn insert_simple(
        &mut self,
        identity: &str,
        meta: &RecordingMeta,
        bytes: &[u8],
    ) -> Result<DatabaseRef, DbError> {
        let tracks = [TrackRange {
            start: 0,
            end: meta.nav_point_count,
            state: TrackState::Live,
        }];
        self.insert(
            identity,
            meta,
            &tracks,
            fixtures::default_segmentation(),
            bytes,
        )
    }

    fn load_bytes(&self, db_ref: &DatabaseRef) -> Result<Vec<u8>, DbError> {
        self.load(db_ref).map(|r| r.bytes)
    }

    fn load_full(&self, db_ref: &DatabaseRef) -> Result<StoredRecording, DbError> {
        self.load(db_ref)
    }
}

#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
/// Build a minimal GTD file whose `nav_points/time` dataset holds `times`, and
/// return its raw bytes.
///
/// All other data groups (`sat_reports`, `markers`, `event_markers`) are absent
/// so their counts default to zero.
fn make_gtd_bytes_from_times(times: &[i64]) -> Vec<u8> {
    let tmp = tempfile::NamedTempFile::new().expect("temp file");
    let shape = [times.len() as u64];

    let mut fb = hdf5_pure::FileBuilder::new();
    let mut nav_gb = fb.create_group("nav_points");
    let ds = nav_gb.create_dataset("time");
    ds.with_shape(&shape);
    ds.with_data::<i64>(times);
    fb.add_group(nav_gb.finish());
    fb.write(tmp.path()).expect("write temp gtd");

    std::fs::read(tmp.path()).expect("read temp gtd")
}

/// Build a minimal GTD file with `n` nav points one microsecond apart, the
/// first at `start_us`.
fn make_gtd_bytes(start_us: i64, n: u64) -> Vec<u8> {
    let timestamps: Vec<i64> = (0..n).map(|i| start_us + i as i64).collect();
    make_gtd_bytes_from_times(&timestamps)
}

/// Like [`make_gtd_bytes`] but sets the SDK metadata root attributes the History
/// listing reads (`meta_title`/`meta_device`/`meta_notes`/`meta_travel_mode`),
/// each only when `Some`, mirroring how `geotrace_sdk` writes them.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn make_gtd_bytes_with_meta(
    start_us: i64,
    n: u64,
    title: Option<&str>,
    device: Option<&str>,
    notes: Option<&str>,
    travel_mode: Option<&str>,
) -> Vec<u8> {
    use hdf5_pure::AttrValue;

    let tmp = tempfile::NamedTempFile::new().expect("temp file");
    let timestamps: Vec<i64> = (0..n).map(|i| start_us + i as i64).collect();
    let shape = [n];

    let mut fb = hdf5_pure::FileBuilder::new();
    if let Some(title) = title {
        fb.set_attr("meta_title", AttrValue::String(title.to_owned()));
    }
    if let Some(device) = device {
        fb.set_attr("meta_device", AttrValue::String(device.to_owned()));
    }
    if let Some(notes) = notes {
        fb.set_attr("meta_notes", AttrValue::String(notes.to_owned()));
    }
    if let Some(travel_mode) = travel_mode {
        fb.set_attr(
            "meta_travel_mode",
            AttrValue::String(travel_mode.to_owned()),
        );
    }
    let mut nav_gb = fb.create_group("nav_points");
    let ds = nav_gb.create_dataset("time");
    ds.with_shape(&shape);
    ds.with_data::<i64>(&timestamps);
    fb.add_group(nav_gb.finish());
    fb.write(tmp.path()).expect("write temp gtd");

    std::fs::read(tmp.path()).expect("read temp gtd")
}

/// Like [`make_gtd_bytes`] but adds the two shapes of ad-hoc sensor channel the
/// SDK writes, under `channels/{name}/{time,value}`: a scalar `temperature` and
/// a three-component vector `accel`.
///
/// These sit two levels below the recording group once stored, which is deeper
/// than the rest of the GTD tree - so this fixture is also what proves the
/// backends preserve nested groups.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn make_gtd_bytes_with_channels(start_us: i64, n: u64, samples: u64) -> Vec<u8> {
    use hdf5_pure::AttrValue;

    let tmp = tempfile::NamedTempFile::new().expect("temp file");
    let timestamps: Vec<i64> = (0..n).map(|i| start_us + i as i64).collect();
    let sample_times: Vec<i64> = (0..samples).map(|i| start_us + i as i64).collect();

    let mut fb = hdf5_pure::FileBuilder::new();
    let mut nav_gb = fb.create_group("nav_points");
    let nav_ds = nav_gb.create_dataset("time");
    nav_ds.with_shape(&[n]);
    nav_ds.with_data::<i64>(&timestamps);
    fb.add_group(nav_gb.finish());

    let mut channels_gb = fb.create_group("channels");

    let mut accel_gb = channels_gb.create_group("accel");
    accel_gb.set_attr("unit", AttrValue::String("g".to_owned()));
    accel_gb.set_attr("description", AttrValue::String("Frame IMU".to_owned()));
    accel_gb.set_attr(
        "components",
        AttrValue::StringArray(vec!["x".to_owned(), "y".to_owned(), "z".to_owned()]),
    );
    let accel_time = accel_gb.create_dataset("time");
    accel_time.with_shape(&[samples]);
    accel_time.with_data::<i64>(&sample_times);
    let accel_values: Vec<f64> = (0..samples * 3).map(|i| i as f64 * 0.5).collect();
    let accel_value = accel_gb.create_dataset("value");
    accel_value.with_shape(&[samples, 3]);
    accel_value.with_data::<f64>(&accel_values);
    channels_gb.add_group(accel_gb.finish());

    let mut temp_gb = channels_gb.create_group("temperature");
    temp_gb.set_attr("unit", AttrValue::String("degC".to_owned()));
    let temp_time = temp_gb.create_dataset("time");
    temp_time.with_shape(&[samples]);
    temp_time.with_data::<i64>(&sample_times);
    let temp_values: Vec<f64> = (0..samples).map(|i| 20.0 + i as f64).collect();
    let temp_value = temp_gb.create_dataset("value");
    temp_value.with_shape(&[samples]);
    temp_value.with_data::<f64>(&temp_values);
    channels_gb.add_group(temp_gb.finish());

    fb.add_group(channels_gb.finish());
    fb.write(tmp.path()).expect("write temp gtd");

    std::fs::read(tmp.path()).expect("read temp gtd")
}

/// Like [`make_gtd_bytes`] but stores **chunked, deflate-compressed** datasets
/// (time + lat + lon), matching how real recordings are encoded - so the
/// free-space tests exercise reclaiming chunked/filtered storage, not just
/// contiguous data.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn make_chunked_gtd_bytes(start_us: i64, n: u64) -> Vec<u8> {
    let timestamps: Vec<i64> = (0..n as i64).map(|i| start_us + i).collect();
    let lat: Vec<f64> = (0..n).map(|i| 55.0 + i as f64 * 1e-5).collect();
    let lon: Vec<f64> = (0..n).map(|i| 12.0 + i as f64 * 1e-5).collect();
    let shape = [n];
    let chunk = [n.clamp(1, 64)];

    let mut fb = hdf5_pure::FileBuilder::new();
    let mut nav = fb.create_group("nav_points");
    {
        let ds = nav.create_dataset("time");
        ds.with_shape(&shape);
        ds.with_data::<i64>(&timestamps);
        ds.with_chunks(&chunk);
        ds.with_deflate(DeflateLevel::Six);
    }
    {
        let ds = nav.create_dataset("lat");
        ds.with_shape(&shape);
        ds.with_data::<f64>(&lat);
        ds.with_chunks(&chunk);
        ds.with_deflate(DeflateLevel::Six);
    }
    {
        let ds = nav.create_dataset("lon");
        ds.with_shape(&shape);
        ds.with_data::<f64>(&lon);
        ds.with_chunks(&chunk);
        ds.with_deflate(DeflateLevel::Six);
    }
    fb.add_group(nav.finish());
    fb.finish().expect("serialize chunked gtd")
}

/// The active backend, used to suffix free-space snapshots: the two backends
/// encode differently and so produce different file sizes.
fn backend_name() -> &'static str {
    if cfg!(feature = "backend-sys") {
        "sys"
    } else {
        "pure"
    }
}

/// Snapshot the exact baseline/after database file sizes (and their delta) with
/// `insta`, so any change in the space behaviour is caught precisely and shown for
/// review. The size is deterministic for a given backend toolchain (static
/// libhdf5 / pure Rust, fixed-length group names), so the snapshot is stable.
///
/// The snapshot alone would let a regression through as an accepted new
/// number, so the bound the tests are named for is asserted first.
fn assert_size_snapshot(name: &str, baseline: u64, after: u64) {
    let ceiling = baseline.saturating_add(baseline * REUSE_SLACK_PERCENT / 100);
    assert!(
        after <= ceiling,
        "{name}: {after} bytes is past the {REUSE_SLACK_PERCENT}% reuse bound of {ceiling} \
         (baseline {baseline})"
    );
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_suffix(backend_name());
    settings.bind(|| {
        insta::assert_snapshot!(
            name,
            format!(
                "baseline: {baseline}\nafter:    {after}\ndelta:    {}",
                after as i64 - baseline as i64
            )
        );
    });
}

#[test_log::test]
#[cfg(feature = "backend-sys")]
fn a_gtd_without_a_version_attribute_loads_with_the_default_version() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    // Manually create bytes WITHOUT version attribute
    let start_us = 1_000_000_i64;
    let n = 10_u64;
    let bytes = {
        let tmp = tempfile::NamedTempFile::new().expect("temp file");
        let timestamps: Vec<i64> = (0..n).map(|i| start_us + i as i64).collect();
        let shape = [n];

        let mut fb = hdf5_pure::FileBuilder::new();

        let mut nav_gb = fb.create_group("nav_points");

        let ds = nav_gb.create_dataset("time");
        ds.with_shape(&shape);
        ds.with_data::<i64>(&timestamps);

        let data: Vec<f64> = vec![0.0; n as usize];
        for name in &["lat", "lon", "heading", "speed_mps"] {
            let ds = nav_gb.create_dataset(name);
            ds.with_shape(&shape);
            ds.with_data::<f64>(&data);
        }

        fb.add_group(nav_gb.finish());
        fb.write(tmp.path()).expect("write temp gtd");
        std::fs::read(tmp.path()).expect("read temp gtd")
    };

    let meta = gt_history::extract_meta(&bytes).expect("parse meta");
    let db_ref = db
        .insert_simple("test_device", &meta, &bytes)
        .expect("insert");

    let loaded_bytes = db.load_bytes(&db_ref).expect("load_bytes");

    // The stored file has no version attribute.
    let file = hdf5_pure::File::from_bytes(loaded_bytes.clone()).expect("parse loaded bytes");
    let version = file
        .root()
        .attrs()
        .ok()
        .and_then(|a| a.get("geotrace_version").cloned());
    log::debug!("Version attribute after load_bytes: {:?}", version);

    // The SDK parses it anyway, defaulting the version to 1.
    let result = NavFile::read(&loaded_bytes[..]);

    assert!(
        result.is_ok(),
        "Should have succeeded by defaulting version to 1, but got: {:?}",
        result
    );
    let nav_file = result.unwrap();
    assert_eq!(nav_file.meta().title(), None);
}

#[test_log::test]
#[cfg(feature = "backend-sys")]
fn a_recording_inserted_twice_is_listed_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let start_us = 1_000_000_i64;
    let n = 10_u64;
    let bytes = make_gtd_bytes(start_us, n);

    let meta = gt_history::extract_meta(&bytes).expect("parse meta");

    db.insert_simple("test_device", &meta, &bytes)
        .expect("insert 1");

    // Insert again, should be deduplicated.
    db.insert_simple("test_device", &meta, &bytes)
        .expect("insert 2");

    let recordings = db.list_recordings().expect("list");

    assert_eq!(
        recordings.len(),
        1,
        "Should only have 1 entry, but found: {:?}",
        recordings.len()
    );
}

#[test]
fn opening_a_database_under_a_missing_directory_creates_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("sub").join("geotrace.h5");

    assert!(!db_path.exists());
    let db = Database::open_or_create(&db_path).expect("open_or_create");
    assert!(db_path.exists());
    assert_eq!(db.path(), db_path.as_path());
}

#[test]
fn a_new_file_has_the_identity_and_meta_groups() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");

    Database::open_or_create(&db_path).expect("open_or_create");

    let file = hdf5_pure::File::open(&db_path).expect("open file");
    let root = file.root();

    let groups = root.groups().expect("list groups");
    assert!(
        groups.iter().any(|g| g == "by_identity"),
        "by_identity group missing; found: {groups:?}"
    );
    assert!(
        groups.iter().any(|g| g == "meta"),
        "meta group missing; found: {groups:?}"
    );
}

#[test]
fn a_new_file_records_the_current_schema_version() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");

    Database::open_or_create(&db_path).expect("open_or_create");

    let file = hdf5_pure::File::open(&db_path).expect("open file");
    let root = file.root();
    let attrs = root.attrs().expect("root attrs");

    match attrs.get(SCHEMA_VERSION_ATTR) {
        Some(hdf5_pure::AttrValue::I64(v)) => assert_eq!(*v, CURRENT_SCHEMA_VERSION),
        other => panic!("unexpected schema_version attr: {other:?}"),
    }
}

#[test]
fn an_inserted_recording_gets_a_group_under_its_identity() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000_000, 10);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");
    let db_ref = db
        .insert_simple("test_device", &meta, &bytes)
        .expect("insert");

    assert_eq!(db_ref.identity, "test_device");

    let file = hdf5_pure::File::open(&db_path).expect("open file");
    let by_id = file.root().group("by_identity").expect("by_identity");
    let id_grp = by_id
        .group(&gt_history::identity_group_name("test_device"))
        .expect("identity group");
    let groups = id_grp.groups().expect("recording groups");
    assert!(
        groups.contains(&db_ref.group_name),
        "expected group '{}'; found: {groups:?}",
        db_ref.group_name
    );
}

#[test]
fn insert_duplicate_returns_same_group_name() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(2_000_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");

    let first = db
        .insert_simple("device_a", &meta, &bytes)
        .expect("first insert");
    let second = db
        .insert_simple("device_a", &meta, &bytes)
        .expect("second insert");

    assert_eq!(
        first.group_name, second.group_name,
        "duplicate should return same group"
    );

    // Only one recording group should exist.
    let file = hdf5_pure::File::open(&db_path).expect("open file");
    let id_grp = file
        .root()
        .group("by_identity")
        .and_then(|b| b.group(&gt_history::identity_group_name("device_a")))
        .expect("identity group");
    let groups = id_grp.groups().expect("groups");
    assert_eq!(groups.len(), 1, "expected 1 group, found: {groups:?}");
}

#[test]
fn debug_time_repair_tag_separates_duplicates() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(2_000_000, 5);
    let regular_meta = gt_history::extract_meta(&bytes).expect("regular meta");
    let debug_meta = RecordingMeta {
        debug_tag: Some(RecordingDebugTag::TimeRepair),
        ..regular_meta
    };

    let regular = db
        .insert_simple("device_a", &regular_meta, &bytes)
        .expect("regular insert");
    let debug = db
        .insert_simple("device_a", &debug_meta, &bytes)
        .expect("debug insert");

    assert_ne!(regular.group_name, debug.group_name);
    assert!(db.is_duplicate(&regular_meta).expect("regular duplicate"));
    assert!(db.is_duplicate(&debug_meta).expect("debug duplicate"));
    assert_eq!(
        db.load_full(&debug).expect("load debug").debug_tag,
        Some(RecordingDebugTag::TimeRepair)
    );
}

#[test]
fn insert_different_identities_are_independent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes_a = make_gtd_bytes(3_000_000, 8);
    let bytes_b = make_gtd_bytes(4_000_000, 12);
    let meta_a = gt_history::extract_meta(&bytes_a).expect("meta a");
    let meta_b = gt_history::extract_meta(&bytes_b).expect("meta b");

    db.insert_simple("alpha", &meta_a, &bytes_a)
        .expect("insert a");
    db.insert_simple("beta", &meta_b, &bytes_b)
        .expect("insert b");

    let file = hdf5_pure::File::open(&db_path).expect("open file");
    let by_id = file.root().group("by_identity").expect("by_identity");
    let identity_names = by_id.groups().expect("identity groups");

    assert!(identity_names.contains(&gt_history::identity_group_name("alpha")));
    assert!(identity_names.contains(&gt_history::identity_group_name("beta")));
}

#[test]
fn is_duplicate_matches_only_exact_meta() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(5_000_000, 20);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");

    assert!(!db.is_duplicate(&meta).expect("check before insert"));

    db.insert_simple("sensor_1", &meta, &bytes).expect("insert");

    assert!(db.is_duplicate(&meta).expect("check after insert"));

    // Different `nav_point_count` → not a duplicate.
    let other_meta = RecordingMeta {
        nav_point_count: meta.nav_point_count + 1,
        ..meta
    };
    assert!(!db.is_duplicate(&other_meta).expect("different count"));
}

#[test_log::test]
fn nav_point_data_round_trips() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let start_us = 6_000_000_i64;
    let n = 5_u64;
    let expected: Vec<i64> = (0..n as i64).map(|i| start_us + i).collect();

    let bytes = make_gtd_bytes(start_us, n);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");
    let db_ref = db
        .insert_simple("round_trip_test", &meta, &bytes)
        .expect("insert");

    // Verify the stored timestamps round-trip correctly.
    let file = hdf5_pure::File::open(&db_path).expect("open file");
    let rec_grp = file
        .root()
        .group("by_identity")
        .and_then(|b| b.group(&gt_history::identity_group_name(&db_ref.identity)))
        .and_then(|i| i.group(&db_ref.group_name))
        .expect("recording group");
    let nav_grp = rec_grp.group("nav_points").expect("nav_points group");
    let stored = nav_grp
        .dataset("time")
        .expect("time dataset")
        .read::<i64>()
        .expect("read i64");

    assert_eq!(stored, expected, "timestamps should round-trip losslessly");
}

#[test_log::test]
fn a_recording_whose_clock_steps_backwards_is_indexed_over_every_nav_point_time() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes_from_times(&CLOCK_STEP_BACK_TIMES);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");
    let time_range = meta.time_range.expect("the recording has nav points");
    assert_eq!(time_range.start_us(), 1_700_000_000_000_000);
    assert_eq!(time_range.end_us(), 1_700_003_660_000_000);

    db.insert_simple("clock_step_back", &meta, &bytes)
        .expect("insert");

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), 1);
    let listed = entries.first().expect("the inserted recording is listed");
    assert_eq!(listed.meta.time_range, Some(time_range));
}

/// Write a database holding one recording group with a `start_us` attribute
/// and no `end_us`, the shape of a recording stored before `end_us` existed.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn write_db_with_a_recording_missing_its_end_attribute(db_path: &std::path::Path, start_us: i64) {
    use hdf5_pure::AttrValue;

    let mut fb = hdf5_pure::FileBuilder::new();
    fb.set_attr(SCHEMA_VERSION_ATTR, AttrValue::I64(CURRENT_SCHEMA_VERSION));
    let meta_gb = fb.create_group("meta");
    fb.add_group(meta_gb.finish());

    let mut by_id_gb = fb.create_group("by_identity");
    let mut id_gb = by_id_gb.create_group(&gt_history::identity_group_name("dev"));
    id_gb.set_attr(ATTR_IDENTITY, AttrValue::String("dev".to_owned()));

    let mut rec_gb = id_gb.create_group(&gt_history::make_group_name(start_us, "0"));
    rec_gb.set_attr(ATTR_IDENTITY, AttrValue::String("dev".to_owned()));
    rec_gb.set_attr(ATTR_START_US, AttrValue::I64(start_us));
    rec_gb.set_attr(ATTR_NAV_POINT_COUNT, AttrValue::U64(1));
    for name in [
        ATTR_SAT_REPORT_COUNT,
        ATTR_MARKER_COUNT,
        ATTR_EVENT_MARKER_COUNT,
    ] {
        rec_gb.set_attr(name, AttrValue::U64(0));
    }
    id_gb.add_group(rec_gb.finish());

    by_id_gb.add_group(id_gb.finish());
    fb.add_group(by_id_gb.finish());
    fb.write(db_path).expect("write the database");
}

/// A recording whose group has no `end_us` attribute spans its `start_us`
/// alone, so its date survives and its duration is zero.
#[test_log::test]
fn a_recording_missing_its_end_attribute_spans_its_start() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let start_us = 1_700_000_000_000_000_i64;
    write_db_with_a_recording_missing_its_end_attribute(&db_path, start_us);

    let db = Database::open_or_create(&db_path).expect("open");

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), 1);
    let listed = entries.first().expect("the recording is listed");
    let time_range = listed
        .meta
        .time_range
        .expect("the recording has a nav point");
    assert_eq!(time_range.start_us(), start_us);
    assert_eq!(time_range.end_us(), start_us);
}

#[test]
fn list_recordings_returns_entries_sorted_descending() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes_a = make_gtd_bytes(1_000, 3);
    let bytes_b = make_gtd_bytes(2_000, 5);
    let meta_a = gt_history::extract_meta(&bytes_a).expect("meta a");
    let meta_b = gt_history::extract_meta(&bytes_b).expect("meta b");

    db.insert_simple("dev", &meta_a, &bytes_a)
        .expect("insert a");
    db.insert_simple("dev", &meta_b, &bytes_b)
        .expect("insert b");

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), 2);
    assert!(
        entries[0].meta.stored_start_us() >= entries[1].meta.stored_start_us(),
        "entries should be sorted descending by their earliest nav point time"
    );
}

#[test]
fn list_recordings_surfaces_sdk_metadata() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let with_meta = make_gtd_bytes_with_meta(
        1_000,
        3,
        Some("Morning ride"),
        Some("uBlox F9P"),
        Some("cross-town commute"),
        Some("bicycle"),
    );
    let meta = gt_history::extract_meta(&with_meta).expect("meta");
    db.insert_simple("auto:ride", &meta, &with_meta)
        .expect("insert with metadata");

    // A recording with no SDK metadata attributes.
    let plain = make_gtd_bytes(2_000, 3);
    let plain_meta = gt_history::extract_meta(&plain).expect("plain meta");
    db.insert_simple("auto:plain", &plain_meta, &plain)
        .expect("insert plain");

    let entries = db.list_recordings().expect("list");
    let labelled = entries
        .iter()
        .find(|e| e.db_ref.identity == "auto:ride")
        .expect("labelled entry present");
    assert_eq!(labelled.title.as_deref(), Some("Morning ride"));
    assert_eq!(labelled.device.as_deref(), Some("uBlox F9P"));
    assert_eq!(labelled.notes.as_deref(), Some("cross-town commute"));
    assert_eq!(labelled.travel_mode.as_deref(), Some("bicycle"));

    let plain_entry = entries
        .iter()
        .find(|e| e.db_ref.identity == "auto:plain")
        .expect("plain entry present");
    assert_eq!(plain_entry.title, None);
    assert_eq!(plain_entry.device, None);
    assert_eq!(plain_entry.notes, None);
    assert_eq!(plain_entry.travel_mode, None);
}

/// The listing describes each recording's ad-hoc sensor channels without
/// loading their samples, so the History window can show what custom data a
/// recording carries. A recording with no channels summarizes to none.
#[test]
fn list_recordings_summarizes_custom_channels() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let with_channels = make_gtd_bytes_with_channels(1_000, 3, 16);
    let meta = gt_history::extract_meta(&with_channels).expect("meta");
    db.insert_simple("auto:sensors", &meta, &with_channels)
        .expect("insert with channels");

    let plain = make_gtd_bytes(2_000, 3);
    let plain_meta = gt_history::extract_meta(&plain).expect("plain meta");
    db.insert_simple("auto:plain", &plain_meta, &plain)
        .expect("insert plain");

    let entries = db.list_recordings().expect("list");
    let sensors = entries
        .iter()
        .find(|e| e.db_ref.identity == "auto:sensors")
        .expect("channel-carrying entry present");

    // Sorted by name, so `accel` precedes `temperature`.
    let summarized: Vec<(&str, Option<&str>, Vec<&str>, u64)> = sensors
        .channels
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.unit.as_deref(),
                c.components.iter().map(String::as_str).collect(),
                c.sample_count,
            )
        })
        .collect();
    assert_eq!(
        summarized,
        vec![
            ("accel", Some("g"), vec!["x", "y", "z"], 16),
            ("temperature", Some("degC"), vec![], 16),
        ],
    );
    assert_eq!(
        sensors
            .channels
            .first()
            .and_then(|c| c.description.as_deref()),
        Some("Frame IMU"),
    );

    let plain_entry = entries
        .iter()
        .find(|e| e.db_ref.identity == "auto:plain")
        .expect("plain entry present");
    assert!(
        plain_entry.channels.is_empty(),
        "a recording without channels must summarize to none",
    );
}

/// Channel groups sit deeper in the GTD tree than anything else, and a backend
/// that rewrites the database (the pure one rewrites it on every mutation) must
/// carry that depth across. Delete a sibling recording to force the rewrite,
/// then check the survivor still lists and loads its channels intact.
#[test]
fn channels_survive_a_database_rewrite() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let keeper_bytes = make_gtd_bytes_with_channels(1_000, 3, 16);
    let keeper_meta = gt_history::extract_meta(&keeper_bytes).expect("keeper meta");
    let keeper = db
        .insert_simple("auto:keeper", &keeper_meta, &keeper_bytes)
        .expect("insert keeper");

    let doomed_bytes = make_gtd_bytes_with_channels(50_000, 3, 4);
    let doomed_meta = gt_history::extract_meta(&doomed_bytes).expect("doomed meta");
    let doomed = db
        .insert_simple("auto:doomed", &doomed_meta, &doomed_bytes)
        .expect("insert doomed");

    db.delete_batch(std::slice::from_ref(&doomed))
        .expect("delete sibling");

    let entries = db.list_recordings().expect("list after delete");
    let keeper_entry = entries
        .iter()
        .find(|e| e.db_ref == keeper)
        .expect("keeper still listed");
    let names: Vec<&str> = keeper_entry
        .channels
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["accel", "temperature"],
        "the rewrite dropped the recording's channels",
    );

    // The samples themselves must come back too, not just the group shells.
    let loaded = db.load_bytes(&keeper).expect("load keeper");
    let file = hdf5_pure::File::from_bytes(loaded).expect("parse loaded bytes");
    let values = file
        .group("channels")
        .and_then(|g| g.group("accel"))
        .and_then(|g| g.dataset("value"))
        .and_then(|ds| ds.read::<f64>())
        .expect("read accel values");
    let expected: Vec<f64> = (0..16 * 3).map(|i| f64::from(i) * 0.5).collect();
    assert_eq!(values, expected, "channel samples did not round-trip");
}

#[test]
fn rename_identity_moves_recordings_to_a_fresh_name() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes_a = make_gtd_bytes(1_000, 3);
    let bytes_b = make_gtd_bytes(2_000, 5);
    let original = db
        .insert_simple(
            "auto:old",
            &gt_history::extract_meta(&bytes_a).expect("meta a"),
            &bytes_a,
        )
        .expect("insert a");
    db.insert_simple(
        "auto:old",
        &gt_history::extract_meta(&bytes_b).expect("meta b"),
        &bytes_b,
    )
    .expect("insert b");

    let access = HistoryAccess::lock();
    let before = access.read_track_snapshot(&db, &original).unwrap();
    let outcome = access
        .rename_identity(
            &mut db,
            IdentityRename {
                source: "auto:old",
                destination: "Trip 2025",
            },
        )
        .unwrap();
    assert!(!before.is_current());
    #[cfg(feature = "backend-pure")]
    {
        assert!(outcome.moves().is_none());
        assert!(outcome.snapshot_updates().is_empty());
    }
    #[cfg(feature = "backend-sys")]
    {
        assert_eq!(outcome.moves().unwrap().len(), 2);
        assert_eq!(outcome.snapshot_updates().len(), 1);
    }

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), 2, "both recordings survive the rename");
    assert!(
        entries.iter().all(|e| e.db_ref.identity == "Trip 2025"),
        "every recording now reports the new identity"
    );
    // The renamed recordings still load (their group data moved intact).
    for entry in &entries {
        db.load_bytes(&entry.db_ref)
            .expect("load renamed recording");
    }
}

#[test]
fn rename_identity_merges_into_an_existing_name() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes_a = make_gtd_bytes(1_000, 3);
    let bytes_b = make_gtd_bytes(2_000, 5);
    db.insert_simple(
        "auto:a",
        &gt_history::extract_meta(&bytes_a).expect("meta a"),
        &bytes_a,
    )
    .expect("insert a");
    db.insert_simple(
        "keep",
        &gt_history::extract_meta(&bytes_b).expect("meta b"),
        &bytes_b,
    )
    .expect("insert b");

    db.rename_identity("auto:a", "keep").expect("rename-merge");

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), 2);
    assert!(
        entries.iter().all(|e| e.db_ref.identity == "keep"),
        "both recordings share the merged identity"
    );
}

#[cfg(feature = "backend-sys")]
#[rstest]
#[case::current_schema(Some(CURRENT_SCHEMA_VERSION))]
#[case::legacy_schema(None)]
fn native_history_merge_preserves_objects_and_incumbent_track_proof(#[case] schema: Option<i64>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let incumbent = insert_two_track(&mut db, &"mål".repeat(24), 2_000_000_000, 20);
    let reporter = UiStateVersionReporter::default();
    let source_state = RecordingUiState::with_hidden_track_numbers([2]);
    let incumbent_state = RecordingUiState::with_hidden_track_numbers([1]);
    db.set_recording_ui_state(&source, &source_state, &reporter)
        .unwrap();
    db.set_recording_ui_state(&incumbent, &incumbent_state, &reporter)
        .unwrap();
    let source_path = format!("/by_identity/{source}");
    let (source_identity_token, record_token) = {
        let file = NativeFile::open_rw(&path).unwrap();
        if schema.is_none() {
            file.delete_attr(SCHEMA_VERSION_ATTR).unwrap();
        }
        let identities = file.group("by_identity").unwrap();
        for identity in [&source.identity, &incumbent.identity] {
            identities
                .relink(&gt_history::identity_group_name(identity), identity)
                .unwrap();
        }
        let group = file.group(&source_path).unwrap();
        let state = group.group(UI_STATE_GROUP).unwrap();
        let viewport = state.create_group("viewport").unwrap();
        viewport
            .new_dataset_builder()
            .with_data(&[-8_i32, 20])
            .create("offset")
            .unwrap();
        state.link_hard("viewport", "viewport_alias").unwrap();
        let observer = file.create_group("observer").unwrap();
        let reference = observer
            .reference::<ObjectReference1>(&format!("{source_path}/{UI_STATE_GROUP}/viewport"))
            .unwrap();
        observer
            .new_attr::<ObjectReference1>()
            .create("viewport")
            .unwrap()
            .write_scalar(&reference)
            .unwrap();
        (
            identities
                .group(&source.identity)
                .unwrap()
                .loc_info()
                .unwrap()
                .token,
            group.loc_info().unwrap().token,
        )
    };
    let access = HistoryAccess::lock();
    let before = access.read_track_snapshot(&db, &source).unwrap();
    let unchanged = access.read_track_snapshot(&db, &incumbent).unwrap();
    let outcome = access
        .rename_identity(
            &mut db,
            IdentityRename {
                source: &source.identity,
                destination: &incumbent.identity,
            },
        )
        .unwrap();
    assert!(!before.is_current());
    let observed = access.read_track_snapshot(&db, &incumbent).unwrap();
    let moved = DatabaseRef {
        identity: incumbent.identity.clone(),
        group_name: source.group_name.clone(),
    };
    let [published] = outcome.moves().unwrap() else {
        panic!("expected one completed recording move");
    };
    assert_eq!(published.before(), &source);
    assert_eq!(published.after(), &moved);
    let [update] = outcome.snapshot_updates() else {
        panic!("expected one verified track layout update");
    };
    assert!(update.before().same_observation(&before));
    assert!(update.after().is_current_with_membership());
    assert_eq!(update.after().recording(), &moved);
    assert_eq!(update.after().rows(), before.rows());
    assert_eq!(
        db.recording_ui_state(&moved, &reporter).unwrap(),
        source_state
    );
    assert_eq!(
        db.recording_ui_state(&incumbent, &reporter).unwrap(),
        incumbent_state
    );
    let file = NativeFile::open(path).unwrap();
    assert_eq!(
        file.attr(SCHEMA_VERSION_ATTR)
            .ok()
            .map(|attr| attr.read_scalar::<i64>().unwrap()),
        schema
    );
    assert!(!file.link_exists(&source_path));
    let old_identity = file.group("/by_identity/source").unwrap();
    assert!(old_identity.is_empty());
    assert_eq!(
        old_identity.loc_info().unwrap().token,
        source_identity_token
    );
    let group = file.group(&format!("/by_identity/{moved}")).unwrap();
    assert_eq!(group.loc_info().unwrap().token, record_token);
    let identity = group
        .attr(ATTR_IDENTITY)
        .unwrap()
        .read_scalar::<FixedUnicode<256>>()
        .unwrap();
    assert_eq!(identity.as_str(), incumbent.identity);
    let state = group.group(UI_STATE_GROUP).unwrap();
    let viewport = state.group("viewport").unwrap();
    let token = viewport.loc_info().unwrap().token;
    assert_eq!(
        state
            .group("viewport_alias")
            .unwrap()
            .loc_info()
            .unwrap()
            .token,
        token,
    );
    let observer = file.group("observer").unwrap();
    let reference = observer
        .attr("viewport")
        .unwrap()
        .read_scalar::<ObjectReference1>()
        .unwrap();
    let ReferencedObject::Group(referenced) = observer.dereference(&reference).unwrap() else {
        panic!("expected the viewport group");
    };
    assert_eq!(referenced.loc_info().unwrap().token, token);
    assert_eq!(
        viewport
            .dataset("offset")
            .unwrap()
            .read_raw::<i32>()
            .unwrap(),
        [-8, 20],
    );
    assert!(unchanged.is_current_with_membership());
    assert!(observed.same_observation(&unchanged));
}

#[cfg(feature = "backend-sys")]
#[test]
fn native_history_rename_reports_only_the_address_change_for_a_damaged_track_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let access = HistoryAccess::lock();
    let before = access.read_track_snapshot(&db, &source).unwrap();
    assert_eq!(before.rows().len(), 2);
    {
        let file = NativeFile::open_rw(&path).unwrap();
        let identity = gt_history::identity_group_name(&source.identity);
        file.group(&format!(
            "/by_identity/{identity}/{}/{TRACKS_GROUP}",
            source.group_name
        ))
        .unwrap()
        .unlink(TRACK_END_DATASET)
        .unwrap();
    }
    let outcome = access
        .rename_identity(
            &mut db,
            IdentityRename {
                source: &source.identity,
                destination: "renamed",
            },
        )
        .unwrap();
    let [moved] = outcome.moves().unwrap() else {
        panic!("expected one completed recording move");
    };
    assert_eq!(moved.before(), &source);
    assert!(db.contains(moved.after()).unwrap());
    assert!(!before.is_current());
    assert!(outcome.snapshot_updates().is_empty());
}

#[cfg(feature = "backend-sys")]
#[test]
fn native_history_rename_rejects_an_ambiguous_source_address() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let other = insert_two_track(&mut db, "other", 2_000_000_000, 20);
    let encoded = format!(
        "{}/{}",
        gt_history::identity_group_name(&source.identity),
        source.group_name
    );
    let legacy = source.to_string();
    {
        let file = NativeFile::open_rw(&path).unwrap();
        let identities = file.group("by_identity").unwrap();
        identities.create_group(&source.identity).unwrap();
        identities
            .relink(
                &format!(
                    "{}/{}",
                    gt_history::identity_group_name(&other.identity),
                    other.group_name
                ),
                &legacy,
            )
            .unwrap();
    }
    let result = db.rename_identity(&source.identity, "new");
    assert!(matches!(result, Err(DbError::Backend(message)) if message.contains("ambiguous")));
    let file = NativeFile::open(path).unwrap();
    let identities = file.group("by_identity").unwrap();
    assert!(identities.link_exists(&encoded));
    assert!(identities.link_exists(&legacy));
    assert!(!identities.link_exists(&gt_history::identity_group_name("new")));
}

#[cfg(feature = "backend-sys")]
#[test]
fn a_symbolic_history_recording_loses_its_proof_when_its_target_moves() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let replacement = insert_two_track(&mut db, "replacement", 2_000_000_000, 20);
    let target = insert_two_track(&mut db, "target", 3_000_000_000, 20);
    let legacy_group = "shared-legacy-group";
    let identity_path =
        |identity: &str| format!("/by_identity/{}", gt_history::identity_group_name(identity));
    {
        let file = NativeFile::open_rw(&path).unwrap();
        for recording in [&source, &replacement] {
            file.group(&identity_path(&recording.identity))
                .unwrap()
                .relink(&recording.group_name, legacy_group)
                .unwrap();
        }
        file.group(&identity_path(&target.identity))
            .unwrap()
            .link_soft(
                &format!("{}/{}", identity_path(&source.identity), legacy_group),
                "alias",
            )
            .unwrap();
    }
    let alias = DatabaseRef {
        identity: target.identity.clone(),
        group_name: "alias".to_owned(),
    };
    let access = HistoryAccess::lock();
    let before = access.read_track_snapshot(&db, &alias).unwrap();
    db.rename_identity(&source.identity, &target.identity)
        .unwrap();
    assert!(!db.contains(&alias).unwrap());
    db.rename_identity(&replacement.identity, &source.identity)
        .unwrap();
    let after = access.read_track_snapshot(&db, &alias).unwrap();
    assert_eq!(before.rows(), after.rows());
    assert!(!before.is_current_with_membership());
    assert!(!before.same_observation(&after));
    assert!(after.is_current_with_membership());
}

#[cfg(feature = "backend-sys")]
#[rstest]
#[case::identities("by_identity")]
#[case::metadata("meta")]
fn native_history_rename_rejects_external_root_groups(#[case] root_name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let local_path = dir.path().join("local.h5");
    let external_path = dir.path().join("external.h5");
    let mut local = Database::open_or_create(&local_path).unwrap();
    let mut external = Database::open_or_create(&external_path).unwrap();
    let source = insert_two_track(&mut local, "source", 1_000_000_000, 20);
    let other = insert_two_track(&mut external, &source.identity, 2_000_000_000, 20);
    let identity_group = gt_history::identity_group_name(&source.identity);
    let recording_path = format!("{identity_group}/{}", source.group_name);
    let external_recording = format!("/by_identity/{recording_path}");
    {
        let file = NativeFile::open_rw(&external_path).unwrap();
        file.relink(
            &format!("/by_identity/{identity_group}/{}", other.group_name),
            &external_recording,
        )
        .unwrap();
    }
    let local_root = format!("local_{root_name}");
    {
        let file = NativeFile::open_rw(&local_path).unwrap();
        file.relink(root_name, &local_root).unwrap();
        file.link_external("external.h5", &format!("/{root_name}"), root_name)
            .unwrap();
    }
    let external_contents = fs::read(&external_path).unwrap();
    let result = local.rename_identity(&source.identity, "destination");
    assert!(
        matches!(result, Err(DbError::Backend(message)) if message.contains("requires a single hard link"))
    );
    assert!(fs::read(&external_path).unwrap() == external_contents);
    let file = NativeFile::open(local_path).unwrap();
    let local_recording = if root_name == "by_identity" {
        format!("/{local_root}/{recording_path}")
    } else {
        external_recording
    };
    assert_eq!(
        file.group(&local_recording)
            .unwrap()
            .attr(ATTR_START_US)
            .unwrap()
            .read_scalar::<i64>()
            .unwrap(),
        1_000_000_000
    );
    assert_eq!(
        file.attr(SCHEMA_VERSION_ATTR)
            .unwrap()
            .read_scalar::<i64>()
            .unwrap(),
        CURRENT_SCHEMA_VERSION
    );
}

#[cfg(feature = "backend-sys")]
#[derive(Clone, Copy)]
enum AlternateRenameAlias {
    DestinationGroup,
    DestinationRecording,
    UnrelatedRecording,
}

#[cfg(feature = "backend-sys")]
#[rstest]
#[case::identity_group(AlternateRenameAlias::DestinationGroup)]
#[case::recording_link(AlternateRenameAlias::DestinationRecording)]
#[case::another_recording_link(AlternateRenameAlias::UnrelatedRecording)]
fn native_history_rename_checks_alternate_links_at_the_destination(
    #[case] alias: AlternateRenameAlias,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let destination_identity = "destination";
    let destination_group = gt_history::identity_group_name(destination_identity);
    let destination_path = format!("/by_identity/{destination_group}/{}", source.group_name);
    if !matches!(alias, AlternateRenameAlias::DestinationGroup) {
        insert_two_track(&mut db, destination_identity, 2_000_000_000, 20);
    }
    {
        let file = NativeFile::open_rw(&path).unwrap();
        let identities = file.group("by_identity").unwrap();
        if matches!(alias, AlternateRenameAlias::DestinationGroup) {
            identities
                .link_soft(
                    &format!("/by_identity/{destination_group}"),
                    destination_identity,
                )
                .unwrap();
        } else {
            let (alternate_name, target) = match alias {
                AlternateRenameAlias::UnrelatedRecording => (
                    "another_recording",
                    format!("/by_identity/{destination_group}/another_recording"),
                ),
                _ => (source.group_name.as_str(), destination_path.clone()),
            };
            identities
                .create_group(destination_identity)
                .unwrap()
                .link_soft(&target, alternate_name)
                .unwrap();
        }
    }
    let access = HistoryAccess::lock();
    let original = access.read_track_snapshot(&db, &source).unwrap();
    let result = db.rename_identity(&source.identity, destination_identity);
    let moved = DatabaseRef {
        identity: destination_identity.to_owned(),
        group_name: source.group_name.clone(),
    };
    let expected = match alias {
        AlternateRenameAlias::DestinationGroup => Some("requires a hard link"),
        AlternateRenameAlias::DestinationRecording => Some("exists in both"),
        AlternateRenameAlias::UnrelatedRecording => None,
    };
    if let Some(expected) = expected {
        assert!(matches!(result, Err(DbError::Backend(message)) if message.contains(expected)));
        let retained = access.read_track_snapshot(&db, &source).unwrap();
        assert!(original.is_current_with_membership());
        assert!(retained.same_observation(&original));
        assert!(!db.contains(&moved).unwrap());
    } else {
        result.unwrap();
        assert!(!original.is_current());
        let published = access.read_track_snapshot(&db, &moved).unwrap();
        assert!(published.is_current_with_membership());
        assert_eq!(published.rows(), original.rows());
    }
}

#[cfg(feature = "backend-sys")]
#[test]
fn native_history_rename_rejects_a_destination_link_to_uncreated_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let destination = "destination";
    {
        let file = NativeFile::open_rw(&path).unwrap();
        file.unlink("meta").unwrap();
        file.group("by_identity")
            .unwrap()
            .link_soft("/meta", &gt_history::identity_group_name(destination))
            .unwrap();
    }
    let access = HistoryAccess::lock();
    let original = access.read_track_snapshot(&db, &source).unwrap();
    assert!(matches!(
        db.rename_identity(&source.identity, destination),
        Err(DbError::Backend(message)) if message.contains("requires a vacant identity path")
    ));
    let retained = access.read_track_snapshot(&db, &source).unwrap();
    assert!(original.is_current_with_membership());
    assert!(retained.same_observation(&original));
    let file = NativeFile::open(path).unwrap();
    assert!(!file.link_exists("meta"));
    assert_eq!(
        file.attr(SCHEMA_VERSION_ATTR)
            .unwrap()
            .read_scalar::<i64>()
            .unwrap(),
        CURRENT_SCHEMA_VERSION
    );
}

#[cfg(feature = "backend-sys")]
#[rstest]
#[case::disjoint_sources(false)]
#[case::collision_in_legacy_source(true)]
fn native_history_rename_checks_every_source_group_before_moving_recordings(
    #[case] collision: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let legacy = insert_two_track(&mut db, &source.identity, 2_000_000_000, 20);
    let incumbent = insert_two_track(&mut db, "destination", 3_000_000_000, 20);
    let source_group = gt_history::identity_group_name(&source.identity);
    let destination_group = gt_history::identity_group_name(&incumbent.identity);
    let original_paths = [
        format!("{source_group}/{}", source.group_name),
        legacy.to_string(),
    ];
    let tokens = {
        let file = NativeFile::open_rw(&path).unwrap();
        let identities = file.group("by_identity").unwrap();
        identities.create_group(&source.identity).unwrap();
        identities
            .relink(
                &format!("{source_group}/{}", legacy.group_name),
                &original_paths[1],
            )
            .unwrap();
        if collision {
            identities
                .relink(
                    &format!("{destination_group}/{}", incumbent.group_name),
                    &format!("{destination_group}/{}", legacy.group_name),
                )
                .unwrap();
        }
        original_paths
            .each_ref()
            .map(|address| identities.group(address).unwrap().loc_info().unwrap().token)
    };
    let access = HistoryAccess::lock();
    let original =
        [&source, &legacy].map(|reference| access.read_track_snapshot(&db, reference).unwrap());
    let result = db.rename_identity(&source.identity, &incumbent.identity);
    if collision {
        assert!(
            matches!(result, Err(DbError::Backend(message)) if message.contains("exists in both"))
        );
    } else {
        result.unwrap();
    }
    let file = NativeFile::open(path).unwrap();
    let identities = file.group("by_identity").unwrap();
    for ((reference, before), (original_path, token)) in [&source, &legacy]
        .into_iter()
        .zip(original)
        .zip(original_paths.into_iter().zip(tokens))
    {
        assert_eq!(db.contains(reference).unwrap(), collision);
        assert_eq!(before.is_current_with_membership(), collision);
        let moved = DatabaseRef {
            identity: incumbent.identity.clone(),
            group_name: reference.group_name.clone(),
        };
        let (effective, effective_path) = if collision {
            (reference, original_path)
        } else {
            (&moved, format!("{destination_group}/{}", moved.group_name))
        };
        let after = access.read_track_snapshot(&db, effective).unwrap();
        assert!(after.is_current_with_membership());
        assert_eq!(after.rows(), before.rows());
        assert_eq!(
            identities
                .group(&effective_path)
                .unwrap()
                .loc_info()
                .unwrap()
                .token,
            token
        );
    }
}

#[cfg(feature = "backend-sys")]
#[derive(Clone, Copy)]
enum InterruptedRename {
    AdditionalRecordingLink,
    DanglingAlternateRecording,
    DestinationIdentity,
    DestinationLink,
    EmptyStage,
    GuardedSource,
    MismatchedIdentityGroup,
    MissingIdentity,
    RestoredSchema,
    SourceIdentity,
    StagedObject,
    UnwrittenIdentity,
}

#[cfg(feature = "backend-sys")]
const RENAME_SCHEMA_GUARD: i64 = 127;

#[cfg(feature = "backend-sys")]
#[rstest]
#[case::during_stage_creation(InterruptedRename::EmptyStage)]
#[case::staged_object(InterruptedRename::StagedObject)]
#[case::guarded_source(InterruptedRename::GuardedSource)]
#[case::source_identity(InterruptedRename::SourceIdentity)]
#[case::missing_identity(InterruptedRename::MissingIdentity)]
#[case::unwritten_identity(InterruptedRename::UnwrittenIdentity)]
#[case::destination_identity(InterruptedRename::DestinationIdentity)]
#[case::destination_link(InterruptedRename::DestinationLink)]
#[case::restored_schema(InterruptedRename::RestoredSchema)]
#[case::mismatched_identity_group(InterruptedRename::MismatchedIdentityGroup)]
#[case::additional_recording_link(InterruptedRename::AdditionalRecordingLink)]
#[case::dangling_alternate_recording(InterruptedRename::DanglingAlternateRecording)]
fn native_history_reopen_retains_the_recording_at_each_durable_rename_stage(
    #[case] phase: InterruptedRename,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let target = insert_two_track(&mut db, &"mål".repeat(24), 2_000_000_000, 20);
    let identity_path =
        |identity: &str| format!("/by_identity/{}", gt_history::identity_group_name(identity));
    let group_path = |identity: &str| format!("{}/{}", identity_path(identity), source.group_name);
    let source_path = group_path(&source.identity);
    let destination_path = group_path(&target.identity);
    let stage_name = format!("__geotrace_rename__{}", source.group_name);
    let write_probe_name = "__geotrace_write_probe__";
    let guarded = !matches!(
        phase,
        InterruptedRename::EmptyStage
            | InterruptedRename::StagedObject
            | InterruptedRename::RestoredSchema
    );
    let token = {
        let file = NativeFile::open_rw(&path).unwrap();
        let group = file.group(&source_path).unwrap();
        let observer = file.create_group("observer").unwrap();
        let reference = observer
            .reference::<ObjectReference1>(&source_path)
            .unwrap();
        observer
            .new_attr::<ObjectReference1>()
            .create("recording")
            .unwrap()
            .write_scalar(&reference)
            .unwrap();
        let stage = file
            .group("meta")
            .unwrap()
            .create_group(&stage_name)
            .unwrap();
        if !matches!(phase, InterruptedRename::EmptyStage) {
            for (attr, identity) in [
                ("source", &source.identity),
                ("destination", &target.identity),
            ] {
                stage
                    .new_attr::<VarLenUnicode>()
                    .create(attr)
                    .unwrap()
                    .write_scalar(&identity_path(identity).parse::<VarLenUnicode>().unwrap())
                    .unwrap();
            }
            stage
                .new_attr::<i64>()
                .create("previous_schema_version")
                .unwrap()
                .write_scalar(&CURRENT_SCHEMA_VERSION)
                .unwrap();
            stage.link_hard(&source_path, "recording").unwrap();
            if guarded {
                file.attr(SCHEMA_VERSION_ATTR)
                    .unwrap()
                    .write_scalar(&RENAME_SCHEMA_GUARD)
                    .unwrap();
            }
            if !matches!(
                phase,
                InterruptedRename::StagedObject | InterruptedRename::GuardedSource
            ) {
                file.unlink(&source_path).unwrap();
            }
            match phase {
                InterruptedRename::DestinationIdentity
                | InterruptedRename::DestinationLink
                | InterruptedRename::DanglingAlternateRecording
                | InterruptedRename::RestoredSchema
                | InterruptedRename::UnwrittenIdentity => {
                    group.delete_attr(ATTR_IDENTITY).unwrap();
                    let attr = group
                        .new_attr::<FixedUnicode<256>>()
                        .create(ATTR_IDENTITY)
                        .unwrap();
                    if !matches!(phase, InterruptedRename::UnwrittenIdentity) {
                        attr.write_scalar(&target.identity.parse::<FixedUnicode<256>>().unwrap())
                            .unwrap();
                    }
                }
                InterruptedRename::MissingIdentity => group.delete_attr(ATTR_IDENTITY).unwrap(),
                _ => {}
            }
        }
        if matches!(
            phase,
            InterruptedRename::DestinationLink | InterruptedRename::RestoredSchema
        ) {
            file.link_hard(&format!("{}/recording", stage.name()), &destination_path)
                .unwrap();
        }
        if matches!(phase, InterruptedRename::RestoredSchema) {
            file.create_group(write_probe_name)
                .unwrap()
                .new_dataset_builder()
                .with_data(&[63_u64])
                .create("value")
                .unwrap();
        }
        if matches!(phase, InterruptedRename::MismatchedIdentityGroup) {
            file.group(&identity_path(&source.identity))
                .unwrap()
                .attr(ATTR_IDENTITY)
                .unwrap()
                .write_scalar(&"other".parse::<FixedUnicode<64>>().unwrap())
                .unwrap();
        }
        if matches!(phase, InterruptedRename::AdditionalRecordingLink) {
            file.link_hard(&format!("{}/recording", stage.name()), "/observer/alias")
                .unwrap();
        }
        if matches!(phase, InterruptedRename::DanglingAlternateRecording) {
            file.group("by_identity")
                .unwrap()
                .create_group(&target.identity)
                .unwrap()
                .link_soft(&destination_path, &source.group_name)
                .unwrap();
        }
        group.loc_info().unwrap().token
    };
    let moved = DatabaseRef {
        identity: target.identity.clone(),
        group_name: source.group_name.clone(),
    };
    let public_address = match phase {
        InterruptedRename::EmptyStage
        | InterruptedRename::StagedObject
        | InterruptedRename::GuardedSource => Some(&source),
        InterruptedRename::DestinationLink | InterruptedRename::RestoredSchema => Some(&moved),
        _ => None,
    };
    let listed: Vec<_> = db
        .list_recordings()
        .unwrap()
        .into_iter()
        .map(|entry| entry.db_ref)
        .filter(|entry| entry.group_name == source.group_name)
        .collect();
    assert_eq!(listed.first(), public_address);
    assert_eq!(listed.len(), usize::from(public_address.is_some()));
    if let Some(reference) = public_address
        && !matches!(phase, InterruptedRename::EmptyStage)
    {
        assert!(matches!(
            HistoryAccess::lock().read_track_snapshot(&db, reference),
            Err(DbError::StoredTrackLayoutChanged)
        ));
    }
    if guarded {
        assert!(matches!(
            PureDb::open_or_create(&path),
            Err(DbError::SchemaTooNew {
                found: RENAME_SCHEMA_GUARD,
                supported: CURRENT_SCHEMA_VERSION
            }),
        ));
        assert!(matches!(
            ReadOnlyDatabase::open_existing_read_only(&path),
            Err(DbError::SchemaTooNew {
                found: RENAME_SCHEMA_GUARD,
                supported: CURRENT_SCHEMA_VERSION
            }),
        ));
    }
    let another_rename = match phase {
        InterruptedRename::StagedObject => Some(&target.identity),
        InterruptedRename::SourceIdentity => Some(&source.identity),
        _ => None,
    };
    if let Some(identity) = another_rename {
        assert!(matches!(
            db.rename_identity(identity, "another"),
            Err(DbError::StoredTrackLayoutChanged)
        ));
    }
    let rejection = match phase {
        InterruptedRename::MismatchedIdentityGroup => Some("differs from its stored identity"),
        InterruptedRename::AdditionalRecordingLink => Some("has additional recording links"),
        InterruptedRename::DanglingAlternateRecording => Some("exists in both identity groups"),
        _ => None,
    };
    if let Some(reason) = rejection {
        let contents = fs::read(&path).unwrap();
        assert!(
            matches!(Database::open_or_create(&path), Err(DbError::Backend(message)) if message.contains(reason))
        );
        assert!(fs::read(&path).unwrap() == contents);
        return;
    }
    let mut db = Database::open_or_create(&path).unwrap();
    let published = matches!(
        phase,
        InterruptedRename::DestinationIdentity
            | InterruptedRename::DestinationLink
            | InterruptedRename::RestoredSchema
    );
    assert_eq!(db.contains(&source).unwrap(), !published);
    assert_eq!(db.contains(&moved).unwrap(), published);
    let recording = if published { &moved } else { &source };
    let stored: Vec<_> = db
        .list_recordings()
        .unwrap()
        .into_iter()
        .map(|entry| entry.db_ref)
        .filter(|entry| entry.group_name == recording.group_name)
        .collect();
    assert_eq!(stored, std::slice::from_ref(recording));
    let before = HistoryAccess::lock()
        .read_track_snapshot(&db, recording)
        .unwrap();
    db.set_tracks_shelved(recording, &[0], true).unwrap();

    if matches!(phase, InterruptedRename::RestoredSchema) {
        let file = NativeFile::open(&path).unwrap();
        assert_eq!(
            file.group(&destination_path)
                .unwrap()
                .loc_info()
                .unwrap()
                .token,
            token
        );
        assert!(file.link_exists(write_probe_name));
    }
    let db = Database::open_or_create(&path).unwrap();
    let after = HistoryAccess::lock()
        .read_track_snapshot(&db, recording)
        .unwrap();
    assert!(after.same_observation(&before));
    assert_eq!(after.rows()[0].state, TrackState::Shelved);
    let file = NativeFile::open(path).unwrap();
    if matches!(phase, InterruptedRename::RestoredSchema) {
        assert_eq!(
            file.group(write_probe_name)
                .unwrap()
                .dataset("value")
                .unwrap()
                .read_raw::<u64>()
                .unwrap(),
            [63]
        );
    }
    assert_eq!(
        file.attr(SCHEMA_VERSION_ATTR)
            .unwrap()
            .read_scalar::<i64>()
            .unwrap(),
        CURRENT_SCHEMA_VERSION
    );
    assert!(!file.group("meta").unwrap().link_exists(&stage_name));
    assert_eq!(
        file.group(&group_path(&recording.identity))
            .unwrap()
            .loc_info()
            .unwrap()
            .token,
        token,
    );
    let observer = file.group("observer").unwrap();
    let reference = observer
        .attr("recording")
        .unwrap()
        .read_scalar::<ObjectReference1>()
        .unwrap();
    let ReferencedObject::Group(group) = observer.dereference(&reference).unwrap() else {
        panic!("expected a recording group");
    };
    assert_eq!(group.loc_info().unwrap().token, token);
}

#[cfg(feature = "backend-sys")]
#[rstest]
#[case::missing_stage(false)]
#[case::missing_recording_link(true)]
fn native_history_requires_an_intact_recording_stage_for_the_rename_schema(
    #[case] incomplete_stage: bool,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    {
        let file = NativeFile::open_rw(&path).unwrap();
        if incomplete_stage {
            file.group("meta")
                .unwrap()
                .create_group(&format!("__geotrace_rename__{}", source.group_name))
                .unwrap();
        }
        file.attr(SCHEMA_VERSION_ATTR)
            .unwrap()
            .write_scalar(&RENAME_SCHEMA_GUARD)
            .unwrap();
    }
    let contents = fs::read(&path).unwrap();
    assert!(matches!(
        Database::open_or_create(&path),
        Err(DbError::SchemaTooNew {
            found: RENAME_SCHEMA_GUARD,
            supported: CURRENT_SCHEMA_VERSION
        })
    ));
    assert!(fs::read(&path).unwrap() == contents);
}

#[test]
fn rename_identity_no_op_when_absent_or_unchanged() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000, 3);
    let recording = db
        .insert_simple(
            "auto:only",
            &gt_history::extract_meta(&bytes).expect("meta"),
            &bytes,
        )
        .expect("insert");
    #[cfg(feature = "backend-sys")]
    let before = HistoryAccess::lock()
        .read_track_snapshot(&db, &recording)
        .unwrap();
    #[cfg(feature = "backend-pure")]
    let _ = recording;

    db.rename_identity("does-not-exist", "whatever")
        .expect("absent old is a no-op");
    db.rename_identity("auto:only", "auto:only")
        .expect("same name is a no-op");
    db.rename_identity("auto:only", "   ")
        .expect("whitespace-only new is a no-op");

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].db_ref.identity, "auto:only");
    #[cfg(feature = "backend-sys")]
    assert!(before.is_current_with_membership());
}

#[test]
fn list_recordings_empty_database() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let db = Database::open_or_create(&db_path).expect("open_or_create");

    let entries = db.list_recordings().expect("list");
    assert!(entries.is_empty());
}

#[test]
fn contains_finds_an_inserted_recording() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000, 3);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let db_ref = db.insert_simple("dev", &meta, &bytes).expect("insert");

    assert!(db.contains(&db_ref).expect("contains"));
}

#[rstest]
#[case::an_unknown_group_under_a_stored_identity("dev", Some("2000-01-01T00:00:00Z"))]
#[case::the_stored_group_under_an_unknown_identity("nobody", None)]
fn contains_is_false_outside_the_stored_recordings(
    #[case] identity: &str,
    #[case] group_name: Option<&str>,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000, 3);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let stored = db.insert_simple("dev", &meta, &bytes).expect("insert");

    let db_ref = DatabaseRef {
        identity: identity.to_owned(),
        group_name: group_name.unwrap_or(&stored.group_name).to_owned(),
    };
    assert!(!db.contains(&db_ref).expect("contains"));
}

#[test]
fn delete_removes_recording() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(3_000, 4);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let db_ref = db.insert_simple("dev", &meta, &bytes).expect("insert");

    assert_eq!(db.list_recordings().expect("list before").len(), 1);

    db.delete_batch(std::slice::from_ref(&db_ref))
        .expect("delete");

    assert_eq!(db.list_recordings().expect("list after").len(), 0);
}

#[test]
fn delete_nonexistent_is_noop() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let missing = gt_history::DatabaseRef {
        identity: "nobody".to_owned(),
        group_name: "2000-01-01T00:00:00Z".to_owned(),
    };
    db.delete_batch(std::slice::from_ref(&missing))
        .expect("delete of nonexistent should not error");
    assert_eq!(db.list_recordings().expect("list").len(), 0);
}

#[test]
fn load_gtd_bytes_round_trips_nav_point_timestamps() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let start_us = 9_000_000_i64;
    let n = 6_u64;
    let expected: Vec<i64> = (0..n as i64).map(|i| start_us + i).collect();

    let bytes = make_gtd_bytes(start_us, n);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let db_ref = db
        .insert_simple("reload_test", &meta, &bytes)
        .expect("insert");

    let loaded_bytes = db.load_bytes(&db_ref).expect("load_gtd_bytes");
    let loaded_file = hdf5_pure::File::from_bytes(loaded_bytes).expect("parse loaded bytes");
    let times = loaded_file
        .group("nav_points")
        .and_then(|g| g.dataset("time"))
        .and_then(|ds| ds.read::<i64>())
        .expect("read timestamps");

    assert_eq!(times, expected, "loaded timestamps should match original");
}

#[cfg(feature = "backend-sys")]
#[test]
fn reconstructed_gtd_root_has_zero_object_timestamps() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Database::open_or_create(&dir.path().join("geotrace.h5")).expect("open");
    let recording = insert_two_track(&mut db, "device", 9_000_000, 20);
    let bytes = db.load_bytes(&recording).expect("reconstruct GTD");
    let path = dir.path().join("reconstructed.gtd");
    fs::write(&path, bytes).expect("write GTD");
    let reconstructed = NativeFile::open(&path).expect("open GTD");
    let root = reconstructed.group("/").expect("root group");
    let header = root.loc_info().expect("root object header");
    assert_eq!(
        [header.atime, header.mtime, header.ctime, header.btime],
        [0; 4]
    );
}

#[test_log::test]
fn nav_point_f64_data_round_trips() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let start_us = 12_000_000_i64;
    let n = 4_u64;
    let lat: Vec<f64> = (0..n).map(|i| 50.0 + i as f64 * 0.001).collect();
    let lon: Vec<f64> = (0..n).map(|i| 8.0 - i as f64 * 0.002).collect();

    // A GTD file mixing i64 (time) and f64 (lat/lon) datasets. Storing then
    // reloading must preserve the f64 values exactly - an earlier hand-rolled
    // copy in the system-HDF5 backend reinterpreted non-i64 datasets as raw
    // bytes and silently corrupted coordinates.
    let bytes = {
        let tmp = tempfile::NamedTempFile::new().expect("temp file");
        let times: Vec<i64> = (0..n as i64).map(|i| start_us + i).collect();
        let mut fb = hdf5_pure::FileBuilder::new();
        let mut nav = fb.create_group("nav_points");
        let t = nav.create_dataset("time");
        t.with_shape(&[n]);
        t.with_data::<i64>(&times);
        let dlat = nav.create_dataset("lat");
        dlat.with_shape(&[n]);
        dlat.with_data::<f64>(&lat);
        let dlon = nav.create_dataset("lon");
        dlon.with_shape(&[n]);
        dlon.with_data::<f64>(&lon);
        fb.add_group(nav.finish());
        fb.write(tmp.path()).expect("write gtd");
        std::fs::read(tmp.path()).expect("read gtd")
    };

    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let db_ref = db
        .insert_simple("f64_round_trip", &meta, &bytes)
        .expect("insert");

    let loaded = db.load_bytes(&db_ref).expect("load_bytes");
    let file = hdf5_pure::File::from_bytes(loaded).expect("parse loaded bytes");
    let nav = file.group("nav_points").expect("nav_points group");
    let got_lat = nav
        .dataset("lat")
        .and_then(|d| d.read::<f64>())
        .expect("read lat");
    let got_lon = nav
        .dataset("lon")
        .and_then(|d| d.read::<f64>())
        .expect("read lon");

    assert!(
        got_lat
            .iter()
            .zip(&lat)
            .all(|(a, b)| a.to_bits() == b.to_bits()),
        "f64 lat must round-trip exactly: got {got_lat:?}, want {lat:?}"
    );
    assert!(
        got_lon
            .iter()
            .zip(&lon)
            .all(|(a, b)| a.to_bits() == b.to_bits()),
        "f64 lon must round-trip exactly: got {got_lon:?}, want {lon:?}"
    );
}

#[test]
fn prune_by_count_keeps_most_recent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    for i in 0..5_u64 {
        let bytes = make_gtd_bytes((i * 1_000_000) as i64, 2);
        let meta = gt_history::extract_meta(&bytes).expect("meta");
        db.insert_simple("dev", &meta, &bytes).expect("insert");
    }

    let candidates = db
        .prune_candidates(&gt_history::PruneMode::ByCount { keep: 2 })
        .expect("candidates");
    assert_eq!(candidates.len(), 3, "should prune 3 oldest when keeping 2");
}

#[test]
fn prune_by_total_size_removes_oldest_first() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes_a = make_gtd_bytes(1_000, 2);
    let bytes_b = make_gtd_bytes(2_000, 2);
    let meta_a = gt_history::extract_meta(&bytes_a).expect("meta a");
    let meta_b = gt_history::extract_meta(&bytes_b).expect("meta b");

    db.insert_simple("dev", &meta_a, &bytes_a)
        .expect("insert a");
    db.insert_simple("dev", &meta_b, &bytes_b)
        .expect("insert b");

    let total: u64 = meta_a.gtd_size_bytes + meta_b.gtd_size_bytes;

    // Limit is just under total - should remove the oldest (a).
    let candidates = db
        .prune_candidates(&gt_history::PruneMode::ByTotalSize {
            max_bytes: total - 1,
        })
        .expect("candidates");

    assert_eq!(candidates.len(), 1);
    // The oldest recording (`start_us` 1000, `group_name` holding the timestamp) should be removed.
    assert!(candidates[0].identity == "dev");
}

#[test]
fn delete_batch_removes_multiple_in_one_pass() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes_a = make_gtd_bytes(10_000, 2);
    let bytes_b = make_gtd_bytes(20_000, 3);
    let bytes_c = make_gtd_bytes(30_000, 4);
    let meta_a = gt_history::extract_meta(&bytes_a).expect("meta a");
    let meta_b = gt_history::extract_meta(&bytes_b).expect("meta b");
    let meta_c = gt_history::extract_meta(&bytes_c).expect("meta c");

    let ref_a = db
        .insert_simple("dev", &meta_a, &bytes_a)
        .expect("insert a");
    let ref_b = db
        .insert_simple("dev", &meta_b, &bytes_b)
        .expect("insert b");
    db.insert_simple("dev", &meta_c, &bytes_c)
        .expect("insert c");

    db.delete_batch(&[ref_a, ref_b]).expect("batch delete");

    let remaining = db.list_recordings().expect("list");
    assert_eq!(remaining.len(), 1, "only one recording should remain");
}

#[test_log::test]
fn set_tracks_shelved_shelves_tracks_and_is_reversible() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    // A recording with two tracks.
    let bytes = make_gtd_bytes(8_000, 6);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let tracks = [
        TrackRange {
            start: 0,
            end: 3,
            state: TrackState::Live,
        },
        TrackRange {
            start: 3,
            end: 6,
            state: TrackState::Live,
        },
    ];
    let db_ref = db
        .insert(
            "dev",
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            &bytes,
        )
        .expect("insert");

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries[0].total_tracks, 2);
    assert_eq!(entries[0].shelved_tracks, 0, "a new track is live");
    let before = HistoryAccess::lock()
        .read_track_snapshot(&db, &db_ref)
        .expect("read track snapshot");

    // Shelve the first track: the recording stays, with one shelved track.
    db.set_tracks_shelved(&db_ref, &[0], true).expect("shelve");
    let entries = db.list_recordings().expect("list after the shelve");
    assert_eq!(entries[0].shelved_tracks, 1);
    let stored = db.load_full(&db_ref).expect("load");
    assert_eq!(stored.track_rows()[0].state, TrackState::Shelved);
    assert_eq!(stored.track_rows()[1].state, TrackState::Live);
    let access = HistoryAccess::lock();
    let after = access
        .read_track_snapshot(&db, &db_ref)
        .expect("read shelved tracks");
    assert!(before.is_current());
    assert!(!before.is_current_with_membership());
    assert!(after.is_current_with_membership());
    access
        .verify_track_snapshot(&before, &after)
        .expect("shelving preserves row coordinates");
    drop(access);

    // The recording's data still round-trips after the shelve.
    let file = hdf5_pure::File::from_bytes(stored.bytes).expect("parse loaded");
    let nav = file.group("nav_points").expect("nav_points group");
    let times = nav
        .dataset("time")
        .and_then(|d| d.read::<i64>())
        .expect("read times");
    assert_eq!(
        times.len(),
        6,
        "a shelved track must keep the recording's data"
    );

    // Unshelving clears it.
    db.set_tracks_shelved(&db_ref, &[0], false)
        .expect("unshelve");
    assert_eq!(db.list_recordings().expect("list")[0].shelved_tracks, 0);
}

#[cfg(feature = "backend-sys")]
#[test_log::test]
fn sys_insert_with_colon_identity_into_fresh_db() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("fresh.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let bytes = make_gtd_bytes(1_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    db.insert_simple("auto:p3.gtd", &meta, &bytes)
        .expect("insert colon identity into fresh db");
    assert_eq!(db.list_recordings().expect("list").len(), 1);
}

#[test_log::test]
fn path_like_identity_is_stored_as_one_listed_identity() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let bytes = make_gtd_bytes(1_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let identity = "/example.invalid/history/identity/with/slashes/";

    let db_ref = db
        .insert_simple(identity, &meta, &bytes)
        .expect("insert path-like identity");
    assert_eq!(db_ref.identity, identity);

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].db_ref.identity, identity);
    assert_eq!(entries[0].db_ref.group_name, db_ref.group_name);
    let loaded_bytes = db.load_bytes(&db_ref).expect("load");
    let loaded_meta = gt_history::extract_meta(&loaded_bytes).expect("loaded meta");
    assert!(meta.same_recording(&loaded_meta));

    db.insert_simple(identity, &meta, &bytes)
        .expect("deduplicated reinsert");
    assert_eq!(db.list_recordings().expect("list after reinsert").len(), 1);

    #[cfg(feature = "backend-sys")]
    {
        let file = hdf5::File::open(&db_path).expect("open hdf5");
        let by_id = file.group("by_identity").expect("by_identity");
        by_id
            .group(&gt_history::identity_group_name(identity))
            .expect("encoded identity group");
        assert!(
            file.group("/home").is_err(),
            "path-like identities must not create root-level groups"
        );
    }
}

#[cfg(feature = "backend-sys")]
#[test_log::test]
fn open_repairs_absolute_identity_recording_stored_outside_by_identity() {
    use hdf5::types::VarLenUnicode;
    use std::str::FromStr as _;

    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("history.h5");
    let identity = "/example.invalid/history/identity/with/slashes/";
    let group_name = "2026-01-02T03:04:05Z_00000000-1111-2222-3333-444444444444";
    let bytes = make_gtd_bytes(1_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("meta");

    Database::open_or_create(&db_path).expect("create");
    {
        let file = hdf5::File::open_rw(&db_path).expect("open raw");
        let by_id = file.group("by_identity").expect("by_identity");
        let id_grp = by_id.create_group(identity).expect("buggy identity group");
        let rec_grp = id_grp.create_group(group_name).expect("recording group");
        let identity_attr = VarLenUnicode::from_str(identity).expect("identity string");
        rec_grp
            .new_attr::<VarLenUnicode>()
            .create("identity")
            .expect("identity attr")
            .write_scalar(&identity_attr)
            .expect("write identity");
        rec_grp
            .new_attr::<i64>()
            .create("start_us")
            .expect("start_us attr")
            .write_scalar(&meta.stored_start_us())
            .expect("write start_us");
        rec_grp
            .new_attr::<i64>()
            .create("end_us")
            .expect("end_us attr")
            .write_scalar(&meta.stored_end_us())
            .expect("write end_us");
        for (name, value) in [
            ("nav_point_count", meta.nav_point_count),
            ("sat_report_count", meta.sat_report_count),
            ("marker_count", meta.marker_count),
            ("event_marker_count", meta.event_marker_count),
            ("gtd_size_bytes", meta.gtd_size_bytes),
        ] {
            rec_grp
                .new_attr::<u64>()
                .create(name)
                .expect("count attr")
                .write_scalar(&value)
                .expect("write count");
        }
    }

    let db = Database::open_or_create(&db_path).expect("repair on open");
    let entries = db.list_recordings().expect("list repaired");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].db_ref.identity, identity);
    assert_eq!(entries[0].db_ref.group_name, group_name);

    let file = hdf5::File::open(&db_path).expect("open repaired hdf5");
    let by_id = file.group("by_identity").expect("by_identity");
    by_id
        .group(&gt_history::identity_group_name(identity))
        .and_then(|id| id.group(group_name))
        .expect("moved recording");
}

/// Renaming onto an identity that exists only as a legacy raw-named group must
/// merge into it, not spawn a second (encoded-name) group for the same identity.
#[cfg(feature = "backend-sys")]
#[test_log::test]
fn rename_identity_merges_into_a_legacy_raw_named_target() {
    use hdf5::types::VarLenUnicode;
    use std::str::FromStr as _;

    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("history.h5");
    Database::open_or_create(&db_path).expect("create");

    // Hand-build a legacy raw-named (pre-encoding) identity group "keep".
    {
        let file = hdf5::File::open_rw(&db_path).expect("open raw");
        let by_id = file.group("by_identity").expect("by_identity");
        let id_grp = by_id.create_group("keep").expect("legacy identity group");
        let attr = VarLenUnicode::from_str("keep").expect("identity string");
        id_grp
            .new_attr::<VarLenUnicode>()
            .create("identity")
            .expect("identity attr")
            .write_scalar(&attr)
            .expect("write identity");
    }

    // A normally-indexed recording under a different identity, then rename it
    // onto the legacy "keep".
    let mut db = Database::open_or_create(&db_path).expect("reopen");
    let bytes = make_gtd_bytes(1_000, 3);
    db.insert_simple(
        "auto:a",
        &gt_history::extract_meta(&bytes).expect("meta"),
        &bytes,
    )
    .expect("insert");
    db.rename_identity("auto:a", "keep")
        .expect("rename onto legacy");

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].db_ref.identity, "keep");

    // The merge must reuse the legacy group, not create an encoded twin.
    let file = hdf5::File::open(&db_path).expect("open hdf5");
    let by_id = file.group("by_identity").expect("by_identity");
    assert!(by_id.group("keep").is_ok(), "legacy target group kept");
    assert!(
        by_id
            .group(&gt_history::identity_group_name("keep"))
            .is_err(),
        "no duplicate encoded group for the same identity"
    );
}

/// Regression: `clear_write_lock` repairs a superblock libhdf5 will not read,
/// and the recordings survive.
///
/// Writing the status-flags byte without recomputing the checksum is what
/// makes libhdf5 reject this file, so the failure here is
/// `DbError::Backend`, not [`DbError::WriteLocked`]. Setting the flag with a
/// valid checksum does not stop libhdf5 opening a v2 superblock at all - see
/// `clearing_the_write_lock_resets_the_status_flags` in the backend crate.
#[cfg(feature = "backend-sys")]
#[test_log::test]
fn clear_write_lock_repairs_an_unreadable_superblock() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("locked.h5");

    {
        let mut db = Database::open_or_create(&db_path).expect("create");
        let bytes = make_gtd_bytes(1_000, 5);
        let meta = gt_history::extract_meta(&bytes).expect("meta");
        db.insert_simple("dev", &meta, &bytes).expect("insert");
    }

    // Set the superblock status-flags byte (offset 11) to mark it open for write.
    {
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&db_path)
            .expect("raw open");
        f.seek(SeekFrom::Start(11)).expect("seek");
        f.write_all(&[0x01]).expect("set flag");
    }
    assert!(
        hdf5::File::open(&db_path).is_err(),
        "libhdf5 rejects the locked file before recovery"
    );

    // Clearing the lock recomputes the superblock checksum so the file opens.
    Database::clear_write_lock(&db_path).expect("clear lock");

    let db = Database::open_or_create(&db_path).expect("open after clearing the lock");
    assert_eq!(db.list_recordings().expect("list").len(), 1);
}

/// Write a database the way the old pure-Rust backend did, seeding one recording
/// (`identity`/`rec_name`) with an `n`-point `nav_points/time` dataset.
///
/// The recording's segmentation attributes are the split gap and the two
/// clock-marker settings that an older build wrote. The write omits the
/// split-rule attribute.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn write_pure_db_with_recording(db_path: &std::path::Path, identity: &str, rec_name: &str, n: u64) {
    use hdf5_pure::AttrValue;

    let times: Vec<i64> = (0..n as i64).map(|i| 1_000 + i).collect();
    let mut fb = hdf5_pure::FileBuilder::new();
    fb.set_attr("schema_version", AttrValue::I64(0));

    let meta = fb.create_group("meta");
    fb.add_group(meta.finish());

    let mut by_id = fb.create_group("by_identity");
    let mut id_grp = by_id.create_group(identity);
    let mut rec = id_grp.create_group(rec_name);
    rec.set_attr("identity", AttrValue::String(identity.to_owned()));
    rec.set_attr("start_us", AttrValue::I64(1_000));
    rec.set_attr("end_us", AttrValue::I64(1_000 + n as i64 - 1));
    rec.set_attr("nav_point_count", AttrValue::U64(n));
    rec.set_attr("sat_report_count", AttrValue::U64(0));
    rec.set_attr("marker_count", AttrValue::U64(0));
    rec.set_attr("event_marker_count", AttrValue::U64(0));
    rec.set_attr("gtd_size_bytes", AttrValue::U64(0));
    rec.set_attr("geotrace_version", AttrValue::String("1".to_owned()));
    rec.set_attr("seg_track_split_gap_us", AttrValue::I64(300_000_000));
    rec.set_attr("seg_detect_clock_discontinuities", AttrValue::U64(1));
    rec.set_attr("seg_clock_discontinuity_sigmas", AttrValue::F64(5.0));

    let mut nav = rec.create_group("nav_points");
    let ds = nav.create_dataset("time");
    ds.with_shape(&[n]);
    ds.with_data::<i64>(&times);
    rec.add_group(nav.finish());

    id_grp.add_group(rec.finish());
    by_id.add_group(id_grp.finish());
    fb.add_group(by_id.finish());
    fb.write(db_path).expect("write pure db");
}

/// Regression: a database written by the old pure-Rust backend cannot be
/// extended by libhdf5. Opening it must migrate it in place so existing
/// recordings survive and new edits (insert, shelve, delete) work.
#[cfg(feature = "backend-sys")]
#[test_log::test]
fn sys_migrates_and_writes_a_pure_created_database() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("legacy.h5");
    write_pure_db_with_recording(&db_path, "auto:old.gtd", "2024-01-01T00:00:00Z", 5);

    let mut db = Database::open_or_create(&db_path).expect("open + migrate");

    // The seeded recording survives migration with its data intact.
    let entries = db.list_recordings().expect("list");
    assert_eq!(
        entries.len(),
        1,
        "seeded recording should survive migration"
    );
    let seeded = entries[0].db_ref.clone();
    assert_eq!(seeded.identity, "auto:old.gtd");
    let loaded = db.load_bytes(&seeded).expect("load migrated recording");
    let file = hdf5_pure::File::from_bytes(loaded).expect("parse loaded");
    let nav = file.group("nav_points").expect("nav_points");
    let times = nav
        .dataset("time")
        .and_then(|d| d.read::<i64>())
        .expect("read times");
    assert_eq!(times.len(), 5, "migrated recording keeps its nav data");

    // A brand-new recording inserts into the migrated database.
    let bytes = make_gtd_bytes(9_000, 4);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    db.insert_simple("auto:new.gtd", &meta, &bytes)
        .expect("insert into a migrated database");

    assert_eq!(
        db.list_recordings().expect("list").len(),
        2,
        "migrated recording plus the new one"
    );
}

#[test_log::test]
fn reinserting_a_recording_keeps_its_track_table() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(4_000, 6);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let tracks = [
        TrackRange {
            start: 0,
            end: 3,
            state: TrackState::Live,
        },
        TrackRange {
            start: 3,
            end: 6,
            state: TrackState::Live,
        },
    ];
    let db_ref = db
        .insert(
            "dev",
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            &bytes,
        )
        .expect("insert");
    db.set_tracks_shelved(&db_ref, &[0], true).expect("shelve");

    // Re-storing the same recording dedups, and must not clobber the track
    // table (the shelved mark is preserved).
    let db_ref2 = db
        .insert(
            "dev",
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            &bytes,
        )
        .expect("reinsert");
    assert_eq!(db_ref, db_ref2, "re-insert returns the existing reference");
    assert_eq!(db.list_recordings().expect("list").len(), 1, "no duplicate");
    assert_eq!(
        db.list_recordings().expect("list")[0].shelved_tracks,
        1,
        "the shelved track must survive a re-insert"
    );
}

#[test]
fn set_tracks_shelved_shelves_only_the_given_tracks() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000, 9);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let tracks = [
        TrackRange {
            start: 0,
            end: 3,
            state: TrackState::Live,
        },
        TrackRange {
            start: 3,
            end: 6,
            state: TrackState::Live,
        },
        TrackRange {
            start: 6,
            end: 9,
            state: TrackState::Live,
        },
    ];
    let db_ref = db
        .insert(
            "dev",
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            &bytes,
        )
        .expect("insert");

    db.set_tracks_shelved(&db_ref, &[0, 2], true)
        .expect("shelve 0 and 2");

    let stored = db.load_full(&db_ref).expect("load");
    assert_eq!(stored.track_rows()[0].state, TrackState::Shelved);
    assert_eq!(stored.track_rows()[1].state, TrackState::Live);
    assert_eq!(stored.track_rows()[2].state, TrackState::Shelved);
    assert_eq!(db.list_recordings().expect("list")[0].shelved_tracks, 2);
}

/// Write a database holding one recording of `nav_point_count` nav points at
/// the schema version `schema_version`, with `build_recording` adding the
/// subgroups the test needs to the recording group.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn write_pure_db_with_a_recording(
    db_path: &std::path::Path,
    schema_version: i64,
    nav_point_count: u64,
    build_recording: impl FnOnce(&mut hdf5_pure::GroupBuilder),
) {
    use hdf5_pure::AttrValue;

    let n = nav_point_count;
    let times: Vec<i64> = (0..n as i64).map(|i| 1_000 + i).collect();

    let mut fb = hdf5_pure::FileBuilder::new();
    fb.set_attr(SCHEMA_VERSION_ATTR, AttrValue::I64(schema_version));

    let meta = fb.create_group("meta");
    fb.add_group(meta.finish());

    let mut by_id = fb.create_group("by_identity");
    let mut id_grp = by_id.create_group(&gt_history::identity_group_name("dev"));
    let mut rec = id_grp.create_group("2024-01-01T00:00:00Z");
    rec.set_attr(ATTR_IDENTITY, AttrValue::String("dev".to_owned()));
    rec.set_attr(ATTR_START_US, AttrValue::I64(1_000));
    rec.set_attr(ATTR_END_US, AttrValue::I64(1_000 + n as i64 - 1));
    rec.set_attr(ATTR_NAV_POINT_COUNT, AttrValue::U64(n));
    rec.set_attr(ATTR_SAT_REPORT_COUNT, AttrValue::U64(0));
    rec.set_attr(ATTR_MARKER_COUNT, AttrValue::U64(0));
    rec.set_attr(ATTR_EVENT_MARKER_COUNT, AttrValue::U64(0));
    rec.set_attr(ATTR_GTD_SIZE_BYTES, AttrValue::U64(0));
    rec.set_attr(GTD_VERSION_ATTR, AttrValue::String("1".to_owned()));

    let mut nav = rec.create_group("nav_points");
    let time = nav.create_dataset("time");
    time.with_shape(&[n]);
    time.with_data::<i64>(&times);
    rec.add_group(nav.finish());

    build_recording(&mut rec);

    id_grp.add_group(rec.finish());
    by_id.add_group(id_grp.finish());
    fb.add_group(by_id.finish());
    fb.write(db_path).expect("write db");
}

/// Write a database holding one recording of `state_column.len()` tracks, each
/// covering one nav point, with the track table's state column written under
/// `state_dataset`. `schema_version` is what the file records.
fn write_pure_db_with_a_track_table(
    db_path: &std::path::Path,
    schema_version: i64,
    state_dataset: &str,
    state_column: &[u64],
) {
    let n = state_column.len() as u64;
    let starts: Vec<u64> = (0..n).collect();
    let ends: Vec<u64> = (1..=n).collect();

    write_pure_db_with_a_recording(db_path, schema_version, n, |rec| {
        let mut tracks = rec.create_group(TRACKS_GROUP);
        for (name, column) in [
            (TRACK_START_DATASET, &starts),
            (TRACK_END_DATASET, &ends),
            (state_dataset, &state_column.to_vec()),
        ] {
            let ds = tracks.create_dataset(name);
            ds.with_shape(&[n]);
            ds.with_data::<u64>(column);
        }
        rec.add_group(tracks.finish());
    });
}

const EMPTY_TRACK_TABLE: &[(&str, &[u64])] = &[
    (TRACK_START_DATASET, &[]),
    (TRACK_END_DATASET, &[]),
    (TRACK_STATE_DATASET, &[]),
];
const INCOMPLETE_TRACK_TABLE: &[(&str, &[u64])] = &[(TRACK_START_DATASET, &[])];
const INCONSISTENT_TRACK_TABLE: &[(&str, &[u64])] = &[
    (TRACK_START_DATASET, &[0, 1]),
    (TRACK_END_DATASET, &[1]),
    (TRACK_STATE_DATASET, &[0, 1]),
];

#[rstest]
#[case::missing(None, StoredTrackTable::Missing)]
#[case::empty(Some(EMPTY_TRACK_TABLE), StoredTrackTable::Present(Vec::new()))]
#[case::incomplete(Some(INCOMPLETE_TRACK_TABLE), StoredTrackTable::Damaged)]
#[case::inconsistent(Some(INCONSISTENT_TRACK_TABLE), StoredTrackTable::Damaged)]
fn loading_a_recording_distinguishes_damaged_and_empty_track_tables(
    #[case] columns: Option<&[(&str, &[u64])]>,
    #[case] expected: StoredTrackTable,
) {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("history.h5");
    write_pure_db_with_a_recording(&database, CURRENT_SCHEMA_VERSION, 2, |recording| {
        if let Some(columns) = columns {
            let mut tracks = recording.create_group(TRACKS_GROUP);
            for (name, values) in columns {
                tracks
                    .create_dataset(name)
                    .with_shape(&[values.len() as u64])
                    .with_data::<u64>(values);
            }
            recording.add_group(tracks.finish());
        }
    });
    let db = Database::open_or_create(&database).unwrap();
    let entry = &db.list_recordings().unwrap()[0];
    let stored = db.load(&entry.db_ref).unwrap();
    assert_eq!(stored.track_table, expected);
}

/// Write a database holding one recording whose UI state group holds
/// `datasets`, with the version attribute set to `ui_state_version` where that
/// is `Some`.
fn write_pure_db_with_a_ui_state_group(
    db_path: &std::path::Path,
    ui_state_version: Option<i64>,
    datasets: &[(&str, &[u64])],
) {
    write_pure_db_with_a_recording(db_path, CURRENT_SCHEMA_VERSION, 3, |rec| {
        let mut ui_state = rec.create_group(UI_STATE_GROUP);
        if let Some(version) = ui_state_version {
            ui_state.set_attr(UI_STATE_VERSION_ATTR, hdf5_pure::AttrValue::I64(version));
        }
        for (name, rows) in datasets {
            let ds = ui_state.create_dataset(name);
            ds.with_shape(&[rows.len() as u64]);
            ds.with_data::<u64>(rows);
        }
        rec.add_group(ui_state.finish());
    });
}

/// Every database written before the state column holds a boolean `hidden`
/// column, whose non-zero rows are the shelved tracks.
#[test_log::test]
fn a_schema_version_0_database_reads_its_legacy_hidden_column() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("legacy.h5");
    write_pure_db_with_a_track_table(&db_path, 0, LEGACY_TRACK_HIDDEN_DATASET, &[0, 1, 0]);

    let db = Database::open_or_create(&db_path).expect("open a schema version 0 database");

    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(entry.total_tracks, 3);
    assert_eq!(entry.shelved_tracks, 1);
    let sibling = db_path.with_extension("load_tmp.h5");
    std::fs::write(&sibling, b"another history read").expect("write sibling");
    let stored = db.load(&entry.db_ref).expect("load");
    assert_eq!(stored.meta, Some(entry.meta));
    assert_eq!(
        std::fs::read(&sibling).expect("read sibling"),
        b"another history read"
    );
    let states: Vec<TrackState> = stored
        .track_rows()
        .iter()
        .map(|track| track.state)
        .collect();
    assert_eq!(
        states,
        vec![TrackState::Live, TrackState::Shelved, TrackState::Live]
    );
}

/// A shelve addresses the stored table's rows, tombstones and all.
#[rstest]
#[case::a_row_past_the_tombstone(2, vec![0, 2, 1])]
#[case::the_tombstone_row(1, vec![0, 2, 0])]
fn shelving_a_stored_row_of_a_recording_with_a_tombstone_writes_the_state_column(
    #[case] row: usize,
    #[case] expected_state_column: Vec<u64>,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("tombstone.h5");
    write_pure_db_with_a_track_table(
        &db_path,
        CURRENT_SCHEMA_VERSION,
        TRACK_STATE_DATASET,
        &[0, 2, 0],
    );
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = db.list_recordings().expect("list")[0].db_ref.clone();

    db.set_tracks_shelved(&db_ref, &[row], true)
        .expect("shelve");

    assert_eq!(
        stored_state_column(&db_path, &db_ref),
        expected_state_column
    );
}

/// The recording's track table as it sits on disk, tombstones and all.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn stored_state_column(db_path: &std::path::Path, db_ref: &DatabaseRef) -> Vec<u64> {
    let file = hdf5::File::open(db_path).expect("open with the reference C library");
    file.group("by_identity")
        .and_then(|by_id| by_id.group(&gt_history::identity_group_name(&db_ref.identity)))
        .and_then(|id_grp| id_grp.group(&db_ref.group_name))
        .and_then(|rec_grp| rec_grp.group(TRACKS_GROUP))
        .and_then(|tracks| tracks.dataset(TRACK_STATE_DATASET))
        .and_then(|column| column.read_1d::<u64>())
        .expect("the recording's state column")
        .to_vec()
}

/// The shelf reads the stored track table on its own, and gets the same rows
/// `load` returns without reconstructing the recording's GTD bytes.
#[test_log::test]
fn stored_track_table_returns_every_row_with_the_tombstones_in_place() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("tombstone.h5");
    write_pure_db_with_a_track_table(
        &db_path,
        CURRENT_SCHEMA_VERSION,
        TRACK_STATE_DATASET,
        &[0, 2, 1],
    );

    let db = Database::open_or_create(&db_path).expect("open");
    let db_ref = db.list_recordings().expect("list")[0].db_ref.clone();

    let table = db
        .stored_track_table(&db_ref)
        .expect("read the track table");

    assert_eq!(
        table,
        vec![
            TrackRange {
                start: 0,
                end: 1,
                state: TrackState::Live,
            },
            TrackRange {
                start: 1,
                end: 2,
                state: TrackState::Deleted,
            },
            TrackRange {
                start: 2,
                end: 3,
                state: TrackState::Shelved,
            },
        ]
    );
    assert_eq!(table, db.load(&db_ref).expect("load").track_rows());
}

/// A permanently deleted track leaves a tombstone row in the stored table. The
/// History window counts the rows around it, and `load` returns every row for
/// the caller to address.
#[test_log::test]
fn a_deleted_row_of_the_track_table_is_no_track_the_history_window_counts() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("tombstone.h5");
    write_pure_db_with_a_track_table(
        &db_path,
        CURRENT_SCHEMA_VERSION,
        TRACK_STATE_DATASET,
        &[0, 2, 1],
    );

    let db = Database::open_or_create(&db_path).expect("open");

    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(entry.total_tracks, 2);
    assert_eq!(entry.shelved_tracks, 1);
    let stored = db.load(&entry.db_ref).expect("load");
    let states: Vec<TrackState> = stored
        .track_rows()
        .iter()
        .map(|track| track.state)
        .collect();
    assert_eq!(
        states,
        vec![TrackState::Live, TrackState::Deleted, TrackState::Shelved]
    );
}

#[test]
fn a_database_with_an_older_schema_version_opens() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");

    // Create a db then manually lower the `schema_version` to simulate an older file.
    {
        let mut db = Database::open_or_create(&db_path).expect("create");
        let bytes = make_gtd_bytes(7_000_000, 3);
        let meta = gt_history::extract_meta(&bytes).expect("meta");
        db.insert_simple("dev", &meta, &bytes).expect("insert");
    }

    // Rewrite `schema_version` to -1 to simulate an older file.
    {
        let rec_names = {
            let existing = File::open(&db_path).expect("open");
            let by_id = existing.root().group("by_identity").expect("by_identity");
            let id_grp = by_id
                .group(&gt_history::identity_group_name("dev"))
                .expect("id_grp");
            id_grp.groups().expect("groups")
        };

        let mut fb = hdf5_pure::FileBuilder::new();
        fb.set_attr("schema_version", hdf5_pure::AttrValue::I64(-1));
        let meta_gb = fb.create_group("meta");
        fb.add_group(meta_gb.finish());
        let mut by_id_gb = fb.create_group("by_identity");
        let mut dev_gb = by_id_gb.create_group("dev");
        for rec_name in &rec_names {
            let empty_gb = dev_gb.create_group(rec_name);
            dev_gb.add_group(empty_gb.finish());
        }
        by_id_gb.add_group(dev_gb.finish());
        fb.add_group(by_id_gb.finish());
        fb.write(&db_path).expect("write lower version");
    }

    // Opening should succeed and migrate to current version.
    Database::open_or_create(&db_path).expect("open after downgrade should succeed");
}

#[test]
fn extract_meta_reads_the_time_range_and_size_from_the_bytes() {
    let bytes = make_gtd_bytes(5_000, 10);
    let meta = gt_history::extract_meta(&bytes).expect("meta");

    let time_range = meta.time_range.expect("the recording has nav points");
    assert_eq!(time_range.start_us(), 5_000);
    assert_eq!(time_range.end_us(), 5_009);
    assert_eq!(meta.gtd_size_bytes, bytes.len() as u64);
}

#[test]
fn persistent_free_space_survives_file_reopening() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("test.h5");
    let timestamps: Vec<i64> = (0..100).collect();
    let mut builder = FileBuilder::new();
    builder.with_file_space_settings(FileSpaceSettings::fsm_aggr().with_persistence(true));
    let mut group = builder.create_group("nav_points");
    group.create_dataset("time").with_data::<i64>(&timestamps);
    builder.add_group(group.finish());
    builder.write(&path).expect("write");

    let file = File::open(&path).expect("open");
    let strategy = file
        .file_space_info()
        .expect("read file space info")
        .expect("file space info");
    assert_eq!(strategy.strategy(), FileSpaceStrategy::FsmAggr);
    assert!(strategy.persist());
    let persisted = file
        .persisted_free_sections()
        .expect("read free space")
        .expect("persisted free space");
    assert!(persisted.section_count() > 0);
    assert_eq!(
        file.dataset("nav_points/time")
            .expect("dataset")
            .read::<i64>()
            .expect("timestamps"),
        timestamps,
    );
}

#[test_log::test]
fn concurrent_insert_does_not_panic() {
    use std::thread;

    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");

    let mut handles = Vec::new();
    for i in 0..5 {
        let path = db_path.clone();
        handles.push(
            thread::Builder::new()
                .name(format!("test-thread-{i}"))
                .spawn(move || {
                    let mut db = Database::open_or_create(&path).expect("open_or_create");
                    let bytes = make_gtd_bytes(i * 1_000_000, 5);
                    let meta = gt_history::extract_meta(&bytes).expect("parse meta");
                    db.insert_simple(&format!("device_{}", i), &meta, &bytes)
                        .expect("insert");
                })
                .expect("spawn thread"),
        );
    }

    for handle in handles {
        handle.join().expect("thread join");
    }
}

#[test]
fn extract_meta_rejects_bytes_that_are_not_a_recording() {
    let malformed_bytes = vec![0, 1, 2, 3, 4]; // Not a GTD file
    let meta = gt_history::extract_meta(&malformed_bytes);
    assert!(
        meta.is_err(),
        "Should have failed to extract meta from malformed data"
    );
}

#[test]
fn a_recording_large_enough_to_be_chunked_round_trips_its_times() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    // Insert a larger dataset to trigger HDF5 chunking
    let n = 20_000_u64;
    let bytes = make_gtd_bytes(1_000_000, n);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");

    db.insert_simple("large_device", &meta, &bytes)
        .expect("insert large recording");

    let db_ref = &db.list_recordings().unwrap()[0].db_ref;
    let loaded_bytes = db.load_bytes(db_ref).expect("load");

    let original_nav = hdf5_pure::File::from_bytes(bytes.clone())
        .expect("parse original")
        .group("nav_points")
        .unwrap()
        .dataset("time")
        .unwrap()
        .read::<i64>()
        .unwrap();
    let loaded_nav = hdf5_pure::File::from_bytes(loaded_bytes)
        .expect("parse loaded")
        .group("nav_points")
        .unwrap()
        .dataset("time")
        .unwrap()
        .read::<i64>()
        .unwrap();

    assert_eq!(original_nav, loaded_nav, "Large dataset content mismatch");
}

#[test_log::test]
fn inserting_the_loaded_bytes_again_returns_the_same_reference() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");
    let identity = "auto:snapshot.gtd";
    let db_ref = db
        .insert_simple(identity, &meta, &bytes)
        .expect("first insert");
    assert_eq!(db.list_recordings().unwrap().len(), 1);

    // Load the file back and try to re-insert it, as the app does on restart.
    let loaded_bytes = db.load_bytes(&db_ref).expect("load_bytes");
    let meta2 = gt_history::extract_meta(&loaded_bytes).expect("parse meta");

    // The insert should detect this as a duplicate and return the existing `db_ref`
    let db_ref2 = db
        .insert_simple(identity, &meta2, &loaded_bytes)
        .expect("second insert");

    assert_eq!(
        db_ref, db_ref2,
        "Second insert should return the same reference"
    );
    assert_eq!(
        db.list_recordings().unwrap().len(),
        1,
        "Should not have added a duplicate"
    );
}

#[test]
fn an_inserted_recording_is_found_by_the_hdf5_pure_reader() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");

    let _db_ref = db.insert_simple("device", &meta, &bytes).expect("insert");

    let file = hdf5_pure::File::open(&db_path).expect("open");
    let root = file.root();

    let by_id = root.group("by_identity").expect("by_identity missing");
    let id_grp = by_id
        .group(&gt_history::identity_group_name("device"))
        .expect("identity group missing");

    let rec_names = id_grp.groups().expect("recording names missing");
    assert!(!rec_names.is_empty(), "No recordings found under 'device'");

    let rec_name = rec_names.first().expect("recording name");
    let rec_grp = id_grp.group(rec_name).expect("recording group missing");
    assert!(
        rec_grp.group("nav_points").is_ok(),
        "nav_points group missing in the database"
    );
}

/// Bytes read back out of the system-HDF5 backend rebuild the recording's own file:
/// the reference C library opens them and finds the groups the recording was
/// written with.
#[test_log::test]
#[cfg(feature = "backend-sys")]
fn sys_backend_load_bytes_rebuilds_the_recording_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");

    let db_ref = db.insert_simple("device", &meta, &bytes).expect("insert");
    let loaded_bytes = db.load_bytes(&db_ref).expect("load_bytes");

    let tmp_path = dir.path().join("reconstructed.h5");
    std::fs::write(&tmp_path, loaded_bytes).expect("write");

    let file = hdf5::File::open(&tmp_path).expect("parse loaded bytes");
    let members = file
        .group("/")
        .expect("root")
        .member_names()
        .expect("root members");
    assert_eq!(members, ["nav_points"]);
}

/// The mirror of [`an_inserted_recording_is_found_by_the_hdf5_pure_reader`]: a database written by
/// the pure backend must be readable by the reference C library, since the
/// system-HDF5 backend (the default) opens the very same file. Reads the whole shape a
/// recording occupies - the identity tree, the recording attributes, and the
/// track table datasets - so an `hdf5-pure` upgrade that changes the emitted
/// bytes is caught here.
#[test_log::test]
#[cfg(feature = "backend-pure")]
fn pure_backend_database_is_readable_by_metno() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace_pure.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000_000, 9);
    let meta = gt_history::extract_meta(&bytes).expect("parse meta");
    let tracks = [
        TrackRange {
            start: 0,
            end: 4,
            state: TrackState::Live,
        },
        TrackRange {
            start: 4,
            end: 9,
            state: TrackState::Shelved,
        },
    ];
    db.insert(
        "device",
        &meta,
        &tracks,
        fixtures::default_segmentation(),
        &bytes,
    )
    .expect("insert");

    let file = hdf5::File::open(&db_path).expect("open with the reference C library");
    let by_id = file.group("by_identity").expect("by_identity missing");
    let id_grp = by_id
        .group(&gt_history::identity_group_name("device"))
        .expect("identity group missing");

    let rec_name = id_grp
        .member_names()
        .expect("member names")
        .into_iter()
        .next()
        .expect("a recording group");
    let rec_grp = id_grp.group(&rec_name).expect("recording group missing");

    let read_u64 = |name: &str| {
        rec_grp
            .attr(name)
            .and_then(|a| a.read_scalar::<u64>())
            .unwrap_or_else(|e| panic!("attribute {name}: {e}"))
    };
    let read_i64 = |name: &str| {
        rec_grp
            .attr(name)
            .and_then(|a| a.read_scalar::<i64>())
            .unwrap_or_else(|e| panic!("attribute {name}: {e}"))
    };
    assert_eq!(read_u64(ATTR_NAV_POINT_COUNT), meta.nav_point_count);
    assert_eq!(read_i64(ATTR_START_US), meta.stored_start_us());
    assert_eq!(read_u64(ATTR_GTD_SIZE_BYTES), bytes.len() as u64);

    let tracks_grp = rec_grp.group(TRACKS_GROUP).expect("track table missing");
    let read_column = |name: &str| {
        tracks_grp
            .dataset(name)
            .and_then(|d| d.read_1d::<u64>())
            .unwrap_or_else(|e| panic!("track column {name}: {e}"))
            .to_vec()
    };
    assert_eq!(read_column(TRACK_START_DATASET), vec![0, 4]);
    assert_eq!(read_column(TRACK_END_DATASET), vec![4, 9]);
    assert_eq!(read_column(TRACK_STATE_DATASET), vec![0, 1]);
}

/// Regression: two distinct recordings that start within the same second and have
/// the same point count used to derive the same (second-resolution) group name and
/// collide on insert (`H5Gcreate2: name already exists`). The UUID suffix in
/// `make_group_name` must keep them distinct.
#[test_log::test]
fn recordings_in_the_same_second_get_distinct_group_names() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    // Same whole second, same point count, different microsecond start: distinct
    // content (so not deduplicated) but an identical legacy group name.
    let bytes_a = make_gtd_bytes(1_000_000, 5);
    let bytes_b = make_gtd_bytes(1_000_500, 5);
    let meta_a = gt_history::extract_meta(&bytes_a).expect("meta a");
    let meta_b = gt_history::extract_meta(&bytes_b).expect("meta b");
    assert!(
        !meta_a.same_recording(&meta_b),
        "the two must not be duplicates"
    );

    let ref_a = db
        .insert_simple("dev", &meta_a, &bytes_a)
        .expect("insert a");
    let ref_b = db
        .insert_simple("dev", &meta_b, &bytes_b)
        .expect("insert b");

    assert_ne!(
        ref_a.group_name, ref_b.group_name,
        "same-second recordings must get distinct group names"
    );
    assert_eq!(
        db.list_recordings().expect("list").len(),
        2,
        "both recordings must be stored"
    );
}

/// Insert a two-track recording with `n` nav points starting at `start_us`.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on failure is the right behaviour"
)]
fn insert_two_track(db: &mut Database, identity: &str, start_us: i64, n: u64) -> DatabaseRef {
    let bytes = make_gtd_bytes(start_us, n);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let half = meta.nav_point_count / 2;
    let tracks = [
        TrackRange {
            start: 0,
            end: half,
            state: TrackState::Live,
        },
        TrackRange {
            start: half,
            end: meta.nav_point_count,
            state: TrackState::Live,
        },
    ];
    db.insert(
        identity,
        &meta,
        &tracks,
        fixtures::default_segmentation(),
        &bytes,
    )
    .expect("insert")
}

/// Exercises the whole API at scale: hundreds of recordings inserted, then
/// listed, read back, partially shelved, batch-deleted, and re-opened. Verifies
/// end to end that HDF5 keeps a large number of sibling groups consistent on
/// whichever backend is active.
#[test_log::test]
fn many_recordings_support_list_read_shelve_and_delete() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    const N: usize = 200;
    let mut refs: Vec<(DatabaseRef, u64)> = Vec::with_capacity(N);
    for i in 0..N {
        // Distinct start timestamps give each a distinct content fingerprint (so
        // they are not deduplicated).  Group-name uniqueness is handled by the UUID
        // suffix regardless of spacing.
        let start = 1_000_000_000 + i as i64 * 1_000_000;
        let n = 6 + (i as u64 % 7);
        let db_ref = insert_two_track(&mut db, "dev", start, n);
        refs.push((db_ref, n));
    }

    let entries = db.list_recordings().expect("list");
    assert_eq!(entries.len(), N, "every distinct recording is listed");
    assert!(
        entries.iter().all(|e| e.total_tracks == 2),
        "each recording keeps its two-track table"
    );

    // Read a sampling and confirm the stored tracks cover exactly the recording.
    for (db_ref, n) in refs.iter().step_by(37) {
        let stored = db.load_full(db_ref).expect("load");
        let covered: u64 = stored.track_rows().iter().map(|t| t.end - t.start).sum();
        assert_eq!(covered, *n, "track ranges must cover all nav points");
    }

    // Shelve the first track of every third recording.
    let mut expected_shelved = 0;
    for (db_ref, _) in refs.iter().step_by(3) {
        db.set_tracks_shelved(db_ref, &[0], true).expect("shelve");
        expected_shelved += 1;
    }
    let shelved_total: usize = db
        .list_recordings()
        .expect("list")
        .iter()
        .map(|e| e.shelved_tracks)
        .sum();
    assert_eq!(
        shelved_total, expected_shelved,
        "shelved marks persist across the whole set"
    );

    // Batch-delete the first half.
    let to_delete: Vec<DatabaseRef> = refs.iter().take(N / 2).map(|(r, _)| r.clone()).collect();
    db.delete_batch(&to_delete).expect("batch delete");
    assert_eq!(
        db.list_recordings().expect("list").len(),
        N / 2,
        "half the recordings remain after the batch delete"
    );

    // Re-open from disk and confirm the survivors persisted.
    drop(db);
    let db = Database::open_or_create(&db_path).expect("reopen");
    let survivors = db.list_recordings().expect("list");
    assert_eq!(survivors.len(), N / 2);
    let survivor_ref = survivors[0].db_ref.clone();
    let stored = db.load_full(&survivor_ref).expect("load survivor");
    assert_eq!(
        stored.track_rows().len(),
        2,
        "a survivor keeps its track table"
    );
}

/// Insert 40 recordings, then run 4 delete-all + refill cycles, returning
/// `(size_after_first_fill, size_after_cycles)`. With perfect space reuse the two
/// sizes are equal. Without any reuse the file grows by one fill per cycle.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on failure is the right behaviour"
)]
fn delete_reinsert_size_trajectory(db_path: &std::path::Path) -> (u64, u64) {
    const N: usize = 40;
    let fill = |db: &mut Database| {
        for i in 0..N {
            // Distinct start timestamps give distinct content fingerprints (so the
            // inserts are not deduplicated).  Group-name uniqueness comes from the
            // UUID suffix.
            let start = 1_000_000_000 + i as i64 * 1_000_000;
            insert_two_track(db, "dev", start, 50);
        }
    };
    let file_size = |path: &std::path::Path| std::fs::metadata(path).expect("metadata").len();

    let mut db = Database::open_or_create(db_path).expect("open_or_create");
    fill(&mut db);
    let baseline = file_size(db_path);

    for _ in 0..4 {
        let refs: Vec<DatabaseRef> = db
            .list_recordings()
            .expect("list")
            .iter()
            .map(|e| e.db_ref.clone())
            .collect();
        db.delete_batch(&refs).expect("delete all");
        assert_eq!(db.list_recordings().expect("list").len(), 0);
        fill(&mut db);
        assert_eq!(db.list_recordings().expect("list").len(), N);
    }
    (baseline, file_size(db_path))
}

/// Repeatedly deleting every recording and reinserting must not grow the database
/// file without bound - freed space has to be reused.
///
/// The pure backend gets this for free by rewriting the whole tree on every
/// mutation. The system-HDF5 backend relies on libhdf5's free-space manager, which only
/// reuses object-header and raw-data space - not the global heap that backs
/// variable-length strings - so the backend stores all string attributes
/// fixed-length (see `write_string_attr`). Both backends therefore keep the file
/// flat. A 2x ceiling leaves generous slack while still catching the unbounded
/// (one-fill-per-cycle) growth that variable-length strings used to cause.
#[test_log::test]
fn file_size_stays_bounded_across_delete_reinsert_cycles() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (baseline, after) = delete_reinsert_size_trajectory(&dir.path().join("geotrace.h5"));
    assert!(baseline > 0, "the filled database has a non-zero size");
    // Reuse keeps `after` at `baseline`. A regression that stops reclaiming space
    // would grow it by ~one fill per cycle, which the snapshot shows exactly.
    assert_size_snapshot("delete_all_refill", baseline, after);
}

/// Deleting an *older* recording while newer ones remain leaves an interior hole
/// that cannot be truncated away (live data sits after it). Inserting fresh
/// recordings afterwards must reuse that freed space, so the file stays near its
/// full size.
#[test_log::test]
fn interior_delete_then_insert_reuses_freed_space() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    const N: usize = 40;
    let file_size = |path: &std::path::Path| std::fs::metadata(path).expect("metadata").len();
    let start_for = |i: usize| 1_000_000_000_i64 + i as i64 * 1_000_000;

    // Fill the file with N recordings laid out in insertion order.
    let mut refs: Vec<DatabaseRef> = (0..N)
        .map(|i| insert_two_track(&mut db, "dev", start_for(i), 50))
        .collect();
    let full = file_size(&db_path);

    // Delete the older half (indices 0..N/2). The newer half stays physically
    // after them, so the freed regions are interior holes.
    let old: Vec<DatabaseRef> = refs.drain(0..N / 2).collect();
    db.delete_batch(&old).expect("delete older half");
    assert_eq!(db.list_recordings().expect("list").len(), N / 2);

    // Insert a fresh half. Reuse of the interior holes keeps the file near `full`.
    for i in N..(N + N / 2) {
        insert_two_track(&mut db, "dev", start_for(i), 50);
    }
    assert_eq!(db.list_recordings().expect("list").len(), N);
    let after = file_size(&db_path);

    // Reuse keeps the file near `full` (the deleted half's space is reused by the
    // new inserts). The snapshot pins the exact sizes so any regression shows up.
    assert_size_snapshot("interior_delete_older_half", full, after);
}

/// Strictly-interior churn: delete a middle range of recordings (recordings
/// remain at *both* ends, so the freed regions are bracketed by live data and
/// cannot be truncated), then insert the same number of fresh recordings. The
/// file must barely change: the inserts reuse the interior holes.
#[test_log::test]
fn interior_range_delete_keeps_file_bounded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    const N: usize = 40;
    let file_size = |p: &std::path::Path| std::fs::metadata(p).expect("metadata").len();
    let start_for = |i: usize| 1_000_000_000_i64 + i as i64 * 1_000_000;

    let refs: Vec<DatabaseRef> = (0..N)
        .map(|i| insert_two_track(&mut db, "dev", start_for(i), 50))
        .collect();
    let full = file_size(&db_path);

    // Delete the strictly interior range [9, 29): 0..9 and 29..40 stay live.
    db.delete_batch(&refs[9..29])
        .expect("delete interior range");
    assert_eq!(db.list_recordings().expect("list").len(), N - 20);

    // Insert 20 fresh recordings. Reuse returns the count to 40 with little growth.
    for i in N..(N + 20) {
        insert_two_track(&mut db, "dev", start_for(i), 50);
    }
    assert_eq!(db.list_recordings().expect("list").len(), N);
    let after = file_size(&db_path);

    // The 20 inserts reuse the 20 interior holes, so the file barely changes.
    // Linear growth would push it to ~1.5x. The snapshot pins the exact sizes.
    assert_size_snapshot("interior_range_delete", full, after);
}

/// Chunked/filtered storage variant: recordings are stored chunked +
/// deflate-compressed (as real recordings are). After a strictly-interior delete
/// and reinsert, the freed chunk blocks must be reused so the file does not grow
/// linearly with the inserts.
#[test_log::test]
fn chunked_recordings_reuse_freed_space_on_interior_delete() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    const N: usize = 40;
    let file_size = |p: &std::path::Path| std::fs::metadata(p).expect("metadata").len();
    let start_for = |i: usize| 1_000_000_000_i64 + i as i64 * 1_000_000;
    let insert = |db: &mut Database, i: usize| -> DatabaseRef {
        let bytes = make_chunked_gtd_bytes(start_for(i), 500);
        let meta = gt_history::extract_meta(&bytes).expect("meta");
        let half = meta.nav_point_count / 2;
        let tracks = [
            TrackRange {
                start: 0,
                end: half,
                state: TrackState::Live,
            },
            TrackRange {
                start: half,
                end: meta.nav_point_count,
                state: TrackState::Live,
            },
        ];
        db.insert(
            "dev",
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            &bytes,
        )
        .expect("insert chunked")
    };

    let refs: Vec<DatabaseRef> = (0..N).map(|i| insert(&mut db, i)).collect();
    let full = file_size(&db_path);

    db.delete_batch(&refs[9..29])
        .expect("delete interior range");
    assert_eq!(db.list_recordings().expect("list").len(), N - 20);

    for i in N..(N + 20) {
        insert(&mut db, i);
    }
    assert_eq!(db.list_recordings().expect("list").len(), N);
    let after = file_size(&db_path);

    // libhdf5's free-space manager reclaims chunked block storage too, so the
    // file barely changes (vs ~1.5x with no reuse). The snapshot pins the sizes.
    assert_size_snapshot("chunked_interior_delete", full, after);
}

/// `set_tracks` must wholly replace the stored track table and segmentation
/// settings, not merge with or append to the previous ones (including dropping
/// stale shelved marks).
#[test_log::test]
fn set_tracks_replaces_the_table_and_settings() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");

    let bytes = make_gtd_bytes(1_000, 9);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let two = [
        TrackRange {
            start: 0,
            end: 4,
            state: TrackState::Live,
        },
        TrackRange {
            start: 4,
            end: 9,
            state: TrackState::Shelved,
        },
    ];
    let db_ref = db
        .insert("dev", &meta, &two, fixtures::default_segmentation(), &bytes)
        .expect("insert");
    {
        let entry = &db.list_recordings().expect("list")[0];
        assert_eq!(entry.total_tracks, 2);
        assert_eq!(entry.shelved_tracks, 1);
    }

    let three = [
        TrackRange {
            start: 0,
            end: 3,
            state: TrackState::Live,
        },
        TrackRange {
            start: 3,
            end: 6,
            state: TrackState::Live,
        },
        TrackRange {
            start: 6,
            end: 9,
            state: TrackState::Live,
        },
    ];
    let new_settings = StoredSegmentation {
        track_split_gap_us: 42_000_000,
        track_split_rule: StoredTrackSplitRule::ForwardGapOnly,
        fix_placement_rule: StoredFixPlacementRule::MissingHeading,
        detect_clock_discontinuities: false,
        clock_discontinuity_sigmas: 2.5,
    };
    db.set_tracks(&db_ref, &three, new_settings)
        .expect("set_tracks");

    let stored = db.load_full(&db_ref).expect("load");
    assert_eq!(
        stored.track_rows(),
        three.to_vec(),
        "the old two-track table is fully replaced"
    );
    assert_eq!(
        stored.segmentation,
        Some(new_settings),
        "segmentation settings are replaced too"
    );
    let entry = &db.list_recordings().expect("list")[0];
    assert_eq!(entry.total_tracks, 3);
    assert_eq!(
        entry.shelved_tracks, 0,
        "the replacement clears the old shelved mark"
    );
}

#[test_log::test]
fn a_stored_track_snapshot_expires_after_a_track_table_or_recording_replacement() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open history");
    let db_ref = insert_two_track(&mut db, "device", 1_000_000_000, 20);
    let access = HistoryAccess::lock();
    let initial = access
        .read_track_snapshot(&db, &db_ref)
        .expect("read tracks");

    db.set_tracks_shelved(&db_ref, &[0], true).expect("shelve");
    let shelved = access
        .read_track_snapshot(&db, &db_ref)
        .expect("read shelved tracks");
    access
        .verify_track_snapshot(&initial, &shelved)
        .expect("same row ranges");

    let merged = [TrackRange {
        start: 0,
        end: 20,
        state: TrackState::Live,
    }];
    let settings = fixtures::default_segmentation();
    db.set_tracks(&db_ref, &merged, settings)
        .expect("merge tracks");
    let updated = access
        .read_track_snapshot(&db, &db_ref)
        .expect("read merged track");
    assert_eq!(updated.rows(), merged);
    assert!(!initial.is_current());
    assert!(matches!(
        access.verify_track_snapshot(&initial, &updated),
        Err(DbError::StoredTrackLayoutChanged)
    ));
    let updated = access
        .replace_track_layout(
            &mut db,
            &initial,
            merged.to_vec(),
            settings,
            TrackLayoutVisibility::Preserve,
        )
        .expect("recalculate the same payload again");

    let other_directory = dir.path().join("nested");
    fs::create_dir(&other_directory).expect("create subdirectory");
    let alias = other_directory.join("../geotrace.h5");
    let mut reopened = Database::open_or_create(&alias).expect("open the same history");
    let bytes = make_gtd_bytes(2_000_000_000, 20);
    let meta = gt_history::extract_meta(&bytes).expect("read replacement metadata");
    reopened
        .replace_recording_in_place(&db_ref, &meta, &merged, settings, &bytes)
        .expect("replace the recording");
    let (_, replacement) = access
        .load_recording_with_snapshot(&db, &db_ref)
        .expect("load the replaced recording");
    assert_eq!(replacement.rows(), updated.rows());
    assert!(!updated.is_current());
    assert!(matches!(
        access.verify_track_snapshot(&updated, &replacement),
        Err(DbError::StoredTrackLayoutChanged)
    ));
    assert!(matches!(
        access.replace_track_layout(
            &mut db,
            &initial,
            merged.to_vec(),
            settings,
            TrackLayoutVisibility::Preserve
        ),
        Err(DbError::StoredTrackLayoutChanged)
    ));
}

#[test_log::test]
fn reusing_a_legacy_recording_address_leaves_its_old_snapshot_stale() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open history");
    let first = insert_two_track(&mut db, "first", 1_000_000_000, 20);
    let second = insert_two_track(&mut db, "second", 2_000_000_000, 20);
    let legacy_group = "shared-legacy-group";
    {
        let file = NativeFile::open_rw(&db_path).expect("open fixture");
        let identities = file.group("by_identity").expect("open identities");
        for recording in [&first, &second] {
            let group_name = gt_history::identity_group_name(&recording.identity);
            let identity = identities.group(&group_name).expect("open identity");
            identity
                .relink(&recording.group_name, legacy_group)
                .expect("relink recording");
        }
    }
    let reused = DatabaseRef {
        group_name: legacy_group.to_owned(),
        ..first
    };
    let access = HistoryAccess::lock();
    let old = access
        .read_track_snapshot(&db, &reused)
        .expect("read first recording");
    db.rename_identity(&reused.identity, "third")
        .expect("move first identity");
    db.rename_identity(&second.identity, &reused.identity)
        .expect("reuse first identity");
    let new = access
        .read_track_snapshot(&db, &reused)
        .expect("read second recording");

    assert_eq!(old.recording(), new.recording());
    assert_eq!(old.rows(), new.rows());
    assert!(!old.is_current());
    assert!(matches!(
        access.verify_track_snapshot(&old, &new),
        Err(DbError::StoredTrackLayoutChanged)
    ));
}

#[test_log::test]
fn a_replacement_through_a_hard_link_invalidates_the_database_snapshot() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open history");
    let recording = insert_two_track(&mut db, "device", 1_000_000_000, 20);
    let alias = dir.path().join("linked.h5");
    fs::hard_link(&db_path, &alias).expect("link the database");
    let mut linked = Database::open_or_create(&alias).expect("open the link");
    let access = HistoryAccess::lock();
    let original = access
        .read_track_snapshot(&db, &recording)
        .expect("read tracks");
    let bytes = make_gtd_bytes(2_000_000_000, 20);
    let meta = gt_history::extract_meta(&bytes).expect("read replacement metadata");
    linked
        .replace_recording_in_place(
            &recording,
            &meta,
            original.rows(),
            fixtures::default_segmentation(),
            &bytes,
        )
        .expect("replace the recording through the link");
    let new = access
        .read_track_snapshot(&db, &recording)
        .expect("read replacement");
    assert_eq!(original.rows(), new.rows());
    assert!(!original.is_current());
    assert!(matches!(
        access.verify_track_snapshot(&original, &new),
        Err(DbError::StoredTrackLayoutChanged)
    ));
}

#[rstest]
#[case::encoded_identity(true)]
#[case::relative_recording_link(false)]
fn aliases_cannot_replace_a_stored_recording(#[case] encoded_identity: bool) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Database::open_or_create(&dir.path().join("geotrace.h5")).expect("open history");
    let recording = insert_two_track(&mut db, "device", 1_000_000_000, 20);
    let mut alias = recording.clone();
    if encoded_identity {
        alias.identity = gt_history::identity_group_name(&recording.identity);
    } else {
        alias.group_name = format!("./{}", recording.group_name);
    }
    let access = HistoryAccess::lock();
    let original = access
        .read_track_snapshot(&db, &recording)
        .expect("read tracks");
    access
        .read_track_snapshot(&db, &alias)
        .expect_err("reject the alias snapshot");
    let bytes = make_gtd_bytes(2_000_000_000, 20);
    let meta = gt_history::extract_meta(&bytes).expect("read replacement metadata");
    assert!(
        db.replace_recording_in_place(
            &alias,
            &meta,
            original.rows(),
            fixtures::default_segmentation(),
            &bytes
        )
        .is_err()
    );
    let stored = access
        .read_track_snapshot(&db, &recording)
        .expect("read original");
    access
        .verify_track_snapshot(&original, &stored)
        .expect("original recording stays current");
    let entries = db.list_recordings().expect("list recordings");
    let [entry] = entries.as_slice() else {
        panic!("expected one recording");
    };
    assert_ne!(entry.meta.time_range, meta.time_range);
}

#[test_log::test]
fn a_legacy_identity_with_an_encoded_spelling_resolves_by_its_declared_identity() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&path).expect("open history");
    let identity = gt_history::identity_group_name("literal");
    let recording = insert_two_track(&mut db, &identity, 1_000_000_000, 20);
    {
        let file = NativeFile::open_rw(&path).expect("open fixture");
        let identities = file.group("by_identity").expect("open identities");
        identities
            .relink(&gt_history::identity_group_name(&identity), &identity)
            .expect("store the legacy identity under its raw name");
    }
    let access = HistoryAccess::lock();
    let original = access
        .read_track_snapshot(&db, &recording)
        .expect("read legacy tracks");
    let decoded_alias = DatabaseRef {
        identity: "literal".to_owned(),
        ..recording.clone()
    };
    access
        .read_track_snapshot(&db, &decoded_alias)
        .expect_err("the decoded name identifies a different recording");
    db.set_tracks(
        &decoded_alias,
        original.rows(),
        fixtures::default_segmentation(),
    )
    .expect_err("the decoded name cannot update the legacy tracks");
    let update = access
        .replace_track_layout(
            &mut db,
            &original,
            original.rows().to_vec(),
            fixtures::default_segmentation(),
            TrackLayoutVisibility::Preserve,
        )
        .expect("update legacy tracks");
    assert!(!original.is_current());
    assert_eq!(update.rows(), original.rows());

    let second = insert_two_track(&mut db, &identity, 2_000_000_000, 20);
    let file = NativeFile::open(&path).expect("read database");
    let identities = file.group("by_identity").expect("open identities");
    let raw = identities.group(&identity).expect("open raw identity");
    assert!(raw.link_exists(&recording.group_name));
    assert!(raw.link_exists(&second.group_name));
    assert!(!identities.link_exists(&gt_history::identity_group_name(&identity)));
}

#[test_log::test]
fn stored_recording_references_select_the_complete_address_in_mixed_layouts() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&path).expect("open history");
    let identity = "device";
    let encoded_name = gt_history::identity_group_name(identity);
    let encoded = insert_two_track(&mut db, identity, 1_000_000_000, 20);
    let raw = insert_two_track(&mut db, identity, 2_000_000_000, 20);
    let old_path = format!("{encoded_name}/{}", raw.group_name);
    let raw_path = format!("{identity}/{}", raw.group_name);
    let encoded_path = format!("{encoded_name}/{}", encoded.group_name);
    let duplicate_path = format!("{identity}/{}", encoded.group_name);
    {
        let file = NativeFile::open_rw(&path).expect("open fixture");
        let identities = file.group("by_identity").expect("open identities");
        identities
            .create_group(identity)
            .expect("create raw identity");
        identities
            .relink(&old_path, &raw_path)
            .expect("move one recording");
    }
    let access = HistoryAccess::lock();
    let entries = db.list_recordings().expect("list both recordings");
    assert_eq!(entries.len(), 2);
    for recording in [&encoded, &raw] {
        assert!(entries.iter().any(|entry| &entry.db_ref == recording));
        let initial = access
            .read_track_snapshot(&db, recording)
            .expect("read tracks");
        db.set_tracks_shelved(recording, &[0], true)
            .expect("shelve first track");
        let modified = access
            .read_track_snapshot(&db, recording)
            .expect("read shelved track");
        assert_eq!(modified.rows()[0].state, TrackState::Shelved);
        access
            .verify_track_snapshot(&initial, &modified)
            .expect("same layout");
    }
    {
        let file = NativeFile::open_rw(&path).expect("open fixture");
        let identities = file.group("by_identity").expect("open identities");
        identities
            .link_hard(&encoded_path, &duplicate_path)
            .expect("duplicate recording address");
    }
    for error in [
        access
            .read_track_snapshot(&db, &encoded)
            .expect_err("ambiguous read"),
        db.set_tracks_shelved(&encoded, &[0], false)
            .expect_err("ambiguous shelf"),
        db.delete_batch(&[raw.clone(), encoded])
            .expect_err("ambiguous delete"),
    ] {
        assert!(
            matches!(error, DbError::Backend(message) if message.contains("ambiguous stored recording"))
        );
    }
    let file = NativeFile::open(&path).expect("read database");
    let identities = file.group("by_identity").expect("open identities");
    for recording_path in [&encoded_path, &duplicate_path, &raw_path] {
        assert!(identities.link_exists(recording_path));
    }
}

#[test_log::test]
fn renaming_an_identity_checks_recording_addresses_in_both_destination_groups() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&path).expect("open history");
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let target = insert_two_track(&mut db, "target", 2_000_000_000, 20);
    let legacy = insert_two_track(&mut db, &target.identity, 3_000_000_000, 20);
    let encoded_name = gt_history::identity_group_name(&target.identity);
    let old_path = format!("{encoded_name}/{}", legacy.group_name);
    let legacy_address = DatabaseRef {
        identity: target.identity.clone(),
        group_name: source.group_name.clone(),
    };
    {
        let file = NativeFile::open_rw(&path).expect("open fixture");
        let identities = file.group("by_identity").expect("open identities");
        identities
            .create_group(&target.identity)
            .expect("create raw identity");
        identities
            .relink(&old_path, &legacy_address.to_string())
            .expect("move legacy recording");
    }
    let references = [&source, &target, &legacy_address];
    let stored_time_range = |db: &Database, recording: &DatabaseRef| {
        let bytes = db.load_bytes(recording).expect("read recording");
        gt_history::extract_meta(&bytes)
            .expect("read metadata")
            .time_range
    };
    let before = references.map(|recording| stored_time_range(&db, recording));
    #[cfg(feature = "backend-sys")]
    let snapshots = references.map(|recording| {
        HistoryAccess::lock()
            .read_track_snapshot(&db, recording)
            .unwrap()
    });
    let result = db.rename_identity(&source.identity, &target.identity);
    assert!(matches!(result, Err(DbError::Backend(message)) if message.contains("exists in both")));
    let after = references.map(|recording| stored_time_range(&db, recording));
    assert_eq!(before, after);
    #[cfg(feature = "backend-sys")]
    assert!(
        snapshots
            .iter()
            .all(|snapshot| snapshot.is_current_with_membership())
    );
}

#[cfg(feature = "backend-sys")]
#[test_log::test]
fn repairing_an_indexed_recording_invalidates_a_snapshot_at_the_same_address() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&path).expect("open history");
    let replacement = insert_two_track(&mut db, "device", 2_000_000_000, 20);
    let original = insert_two_track(&mut db, "other", 1_000_000_000, 20);
    let source_path = |recording: &DatabaseRef| {
        format!(
            "by_identity/{}/{}",
            gt_history::identity_group_name(&recording.identity),
            recording.group_name,
        )
    };
    let address = DatabaseRef {
        group_name: "shared".to_owned(),
        ..replacement.clone()
    };
    {
        let file = NativeFile::open_rw(&path).expect("open fixture");
        file.create_group("zz-unindexed")
            .expect("create holding group");
        file.relink(&source_path(&replacement), "zz-unindexed/shared")
            .expect("move replacement outside the index");
        file.relink(&source_path(&original), &source_path(&address))
            .expect("move original under a different indexed identity");
    }
    let read_only = ReadOnlyDatabase::open_existing_read_only(&path).expect("open read only");
    let access = HistoryAccess::lock();
    let (before, snapshot) = access
        .load_recording_with_snapshot(&read_only, &address)
        .expect("read original");
    db = Database::open_or_create(&path).expect("repair the index");
    let (after, repaired) = access
        .load_recording_with_snapshot(&db, &address)
        .expect("read replacement");

    assert_ne!(before.bytes, after.bytes);
    assert_eq!(repaired.recording(), snapshot.recording());
    assert_eq!(repaired.rows(), snapshot.rows());
    assert!(!snapshot.is_current());
    assert!(matches!(
        access.verify_track_snapshot(&snapshot, &repaired),
        Err(DbError::StoredTrackLayoutChanged),
    ));
}

#[test_log::test]
fn set_tracks_with_a_missing_recording_reports_an_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Database::open_or_create(&dir.path().join("geotrace.h5")).expect("open history");
    let recording = insert_two_track(&mut db, "device", 1_000_000_000, 20);
    let missing = DatabaseRef {
        group_name: "missing".to_owned(),
        ..recording
    };
    assert!(
        db.set_tracks(&missing, &[], fixtures::default_segmentation())
            .is_err()
    );
}

/// The recording the app re-encodes after a permanent track delete: shorter
/// bytes, one track, and the reference the session holds still names it.
#[test_log::test]
fn replacing_a_recording_in_place_stores_the_new_bytes_under_the_same_reference() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);

    let shorter = make_gtd_bytes(1_000_000_025, 25);
    let meta = gt_history::extract_meta(&shorter).expect("meta");
    let tracks = [TrackRange {
        start: 0,
        end: 25,
        state: TrackState::Shelved,
    }];
    db.replace_recording_in_place(
        &db_ref,
        &meta,
        &tracks,
        fixtures::default_segmentation(),
        &shorter,
    )
    .expect("replace");

    let stored = db.load_full(&db_ref).expect("load");
    assert_eq!(stored.track_rows(), tracks.to_vec());
    assert_eq!(stored.segmentation, Some(fixtures::default_segmentation()));
    let reconstructed = gt_history::extract_meta(&stored.bytes).expect("meta");
    assert_eq!(reconstructed.nav_point_count, 25);
    assert_eq!(reconstructed.time_range, meta.time_range);

    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(entry.db_ref, db_ref);
    assert_eq!(entry.total_tracks, 1);
    assert_eq!(entry.shelved_tracks, 1);
    assert_eq!(entry.meta, meta, "the listing describes the new bytes");
}

#[test_log::test]
fn replacing_a_debug_recording_with_regular_meta_clears_the_debug_tag() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");

    let bytes = make_gtd_bytes(1_000_000_000, 50);
    let regular_meta = gt_history::extract_meta(&bytes).expect("meta");
    let debug_meta = RecordingMeta {
        debug_tag: Some(RecordingDebugTag::TimeRepair),
        ..regular_meta
    };
    let db_ref = db
        .insert_simple("dev", &debug_meta, &bytes)
        .expect("insert debug");

    let replacement = make_gtd_bytes(1_000_000_025, 25);
    let replacement_meta = gt_history::extract_meta(&replacement).expect("replacement meta");
    let tracks = [TrackRange {
        start: 0,
        end: replacement_meta.nav_point_count,
        state: TrackState::Live,
    }];
    db.replace_recording_in_place(
        &db_ref,
        &replacement_meta,
        &tracks,
        fixtures::default_segmentation(),
        &replacement,
    )
    .expect("replace");

    let stored = db.load_full(&db_ref).expect("load");
    assert_eq!(stored.debug_tag, None);

    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(entry.meta.debug_tag, None);
}

#[test]
fn undecodable_attribute_values_remain_listed_and_can_be_removed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("history.h5");
    let removed = LogAttachmentId::new_random();
    let kept = LogAttachmentId::new_random();
    let recording = DatabaseRef {
        identity: "dev".to_owned(),
        group_name: "2024-01-01T00:00:00Z".to_owned(),
    };
    write_pure_db_with_a_recording(&path, CURRENT_SCHEMA_VERSION, 4, |_| {});
    {
        let file = NativeFile::open_rw(&path).expect("write unsupported attribute type");
        let group = file
            .group(&format!(
                "by_identity/{}/{}",
                gt_history::identity_group_name(&recording.identity),
                recording.group_name
            ))
            .expect("recording group");
        group
            .create_group("extension")
            .expect("user group")
            .create_group("nested")
            .expect("nested user group")
            .new_attr::<[u64; 2]>()
            .create(LogAttachmentId::new_random().attr_key().as_str())
            .expect("user attribute")
            .write_scalar(&[7u64, 8])
            .expect("user value");
        for id in [removed, kept] {
            group
                .new_attr::<[u64; 2]>()
                .create(id.attr_key().as_str())
                .expect("array attribute")
                .write_scalar(&[42u64, 42])
                .expect("array value");
        }
    }
    let mut db = Database::open_or_create(&path).expect("open recording with unreadable metadata");
    let listed = db
        .log_attachments(&recording)
        .expect("list unreadable metadata");
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|entry| entry.attachment.is_err()));
    assert_eq!(
        db.list_recordings()
            .expect("list recordings")
            .first()
            .expect("recording")
            .log_attachments
            .len(),
        2
    );
    db.load(&recording).expect("recording remains readable");
    #[cfg(feature = "backend-pure")]
    {
        let original = std::fs::read(&path).expect("original database");
        let bytes = make_gtd_bytes(1_000, 2);
        let meta = gt_history::extract_meta(&bytes).expect("replacement metadata");
        let tracks = [TrackRange {
            start: 0,
            end: 2,
            state: TrackState::Live,
        }];
        db.replace_recording_in_place(
            &recording,
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            &bytes,
        )
        .expect_err("replacement must preserve unreadable metadata");
        assert_eq!(
            std::fs::read(&path).expect("database after replacement"),
            original
        );
    }
    let stored_file = attached_log_path(&path, kept);
    std::fs::create_dir_all(stored_file.parent().expect("logs directory"))
        .expect("create logs directory");
    std::fs::write(&stored_file, b"stored log").expect("write attached log");
    let update = db.write_log_attachment_attribute(
        &recording,
        LogAttachmentId::new_random(),
        &log_attachment("new.log"),
    );
    #[cfg(feature = "backend-pure")]
    update.expect_err("rewrite must preserve undecodable metadata");
    #[cfg(feature = "backend-sys")]
    update.expect("native attribute update preserves opaque siblings");
    db.delete_log_attachment_attribute(&recording, removed)
        .expect("remove undecodable metadata");
    let listed = db
        .log_attachments(&recording)
        .expect("list remaining metadata");
    assert!(listed.iter().all(|entry| entry.id != removed));
    assert!(
        listed
            .iter()
            .any(|entry| entry.id == kept && entry.attachment.is_err())
    );
    {
        let file = NativeFile::open(&path).expect("read preserved attribute");
        let group = file
            .group(&format!(
                "by_identity/{}/{}",
                gt_history::identity_group_name(&recording.identity),
                recording.group_name
            ))
            .expect("recording group");
        assert_eq!(
            group
                .attr(&kept.attr_key())
                .expect("kept attribute")
                .read_scalar::<[u64; 2]>()
                .expect("kept value"),
            [42, 42]
        );
    }
    db.delete_batch(std::slice::from_ref(&recording))
        .expect("delete recording with unreadable metadata");
    assert!(!stored_file.exists());
    assert!(
        db.list_recordings()
            .expect("remaining recordings")
            .is_empty()
    );
}

#[cfg(feature = "backend-pure")]
#[test_log::test]
fn a_recording_with_a_damaged_attribute_value_stays_listed_and_loads() {
    const GLOBAL_HEAP_SIGNATURE: &[u8] = b"GCOL";
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("history.h5");
    write_pure_db_with_a_recording(&path, CURRENT_SCHEMA_VERSION, 4, |recording| {
        recording.set_attr("meta_notes", AttrValue::VarLenString("Windy".into()));
    });
    let mut database = std::fs::read(&path).expect("read database");
    let heap = database
        .windows(GLOBAL_HEAP_SIGNATURE.len())
        .position(|window| window == GLOBAL_HEAP_SIGNATURE)
        .expect("global heap");
    database[heap] = 0;
    std::fs::write(&path, database).expect("damage the heap");

    let db = Database::open_or_create(&path).expect("open");
    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(entry.notes, None);
    let loaded = db.load_full(&entry.db_ref).expect("load");
    assert_eq!(loaded.meta, Some(entry.meta));
}

#[test_log::test]
fn a_column_of_integers_with_unused_bits_round_trips_its_values() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Database::open_or_create(&dir.path().join("history.h5")).expect("open");
    let times = [1_000_i64, 1_001, 1_002];
    let forty_eight_bits = FixedPointType::new(8, DatatypeByteOrder::LittleEndian, true, 0, 48)
        .expect("48 of 64 bits is a valid layout");
    let mut fb = FileBuilder::new();
    let mut nav_points = fb.create_group("nav_points");
    nav_points.create_dataset("time").with_raw_data(
        Datatype::FixedPoint(forty_eight_bits),
        times.iter().flat_map(|time| time.to_le_bytes()).collect(),
        times.len() as u64,
    );
    fb.add_group(nav_points.finish());
    let bytes = fb.finish().expect("recording");
    let meta = gt_history::extract_meta(&bytes).expect("meta");

    let db_ref = db.insert_simple("dev", &meta, &bytes).expect("insert");

    let loaded = File::from_bytes(db.load_bytes(&db_ref).expect("load")).expect("parse");
    assert_eq!(
        loaded
            .dataset("nav_points/time")
            .expect("time column")
            .read::<i64>()
            .expect("times"),
        times
    );
}

/// The logs a user stored with a recording belong to the recording, not to the
/// points it was re-encoded from.
#[test_log::test]
fn replacing_a_recording_in_place_keeps_the_logs_attached_to_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let id = attach_placeholder_log(&mut db, &db_ref, "field-notes.log");

    let shorter = make_gtd_bytes(1_000_000_025, 25);
    let meta = gt_history::extract_meta(&shorter).expect("meta");
    let tracks = [TrackRange {
        start: 0,
        end: 25,
        state: TrackState::Live,
    }];
    db.replace_recording_in_place(
        &db_ref,
        &meta,
        &tracks,
        fixtures::default_segmentation(),
        &shorter,
    )
    .expect("replace");

    let attachments = db.log_attachments(&db_ref).expect("list the attachments");
    let [entry] = attachments.as_slice() else {
        panic!("expected one attachment, got {}", attachments.len());
    };
    assert_eq!(entry.id, id);
    assert_eq!(
        entry.attachment.as_ref().expect("metadata").name,
        "field-notes.log"
    );
    assert_eq!(
        entry
            .attachment
            .as_ref()
            .expect("metadata")
            .settings
            .filters,
        fixtures::log_filters()
    );
    assert_eq!(stored_log_count(&db_path), 1, "the log itself is kept too");
}

/// A stored snap run and a stored hidden track number address points and
/// tracks that the new bytes renumber.
#[test_log::test]
fn replacing_a_recording_in_place_drops_its_snap_run_and_its_ui_state() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let reporter = UiStateVersionReporter::default();
    db.set_snap_blob(&db_ref, &[1, 2, 3]).expect("store");
    db.set_recording_ui_state(
        &db_ref,
        &RecordingUiState::with_hidden_track_numbers([1]),
        &reporter,
    )
    .expect("store");

    let shorter = make_gtd_bytes(1_000_000_025, 25);
    let meta = gt_history::extract_meta(&shorter).expect("meta");
    let tracks = [TrackRange {
        start: 0,
        end: 25,
        state: TrackState::Live,
    }];
    db.replace_recording_in_place(
        &db_ref,
        &meta,
        &tracks,
        fixtures::default_segmentation(),
        &shorter,
    )
    .expect("replace");

    assert_eq!(db.snap_blob(&db_ref).expect("read"), None);
    assert_eq!(
        db.recording_ui_state(&db_ref, &reporter).expect("read"),
        RecordingUiState::default()
    );
    assert_eq!(stored_ui_state_group(&db_path, &db_ref), None);
}

#[test_log::test]
fn replacing_a_recording_that_is_not_stored_reports_an_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);

    let bytes = make_gtd_bytes(2_000_000_000, 10);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let tracks = [TrackRange {
        start: 0,
        end: 10,
        state: TrackState::Live,
    }];
    let missing = DatabaseRef {
        identity: db_ref.identity.clone(),
        group_name: "2001-01-01T00:00:00Z_no-such-recording".to_owned(),
    };
    assert!(
        db.replace_recording_in_place(
            &missing,
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            &bytes
        )
        .is_err()
    );

    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(entry.db_ref, db_ref);
    assert_eq!(entry.meta.nav_point_count, 50);
}

/// Bytes that are not a recording at all: the replacement fails and the stored
/// recording is left as it was.
#[test_log::test]
fn replacing_a_recording_with_bytes_that_are_not_a_recording_keeps_the_stored_one() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let meta = gt_history::extract_meta(&make_gtd_bytes(1_000_000_025, 25)).expect("meta");
    let tracks = [TrackRange {
        start: 0,
        end: 25,
        state: TrackState::Live,
    }];

    assert!(
        db.replace_recording_in_place(
            &db_ref,
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            b"not a recording"
        )
        .is_err()
    );

    let stored = db.load_full(&db_ref).expect("load");
    assert_eq!(stored.track_rows().len(), 2);
    assert_eq!(
        gt_history::extract_meta(&stored.bytes)
            .expect("meta")
            .nav_point_count,
        50
    );
    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(entry.meta.nav_point_count, 50);
}

/// Leave a recording in a replacement stage, as an interruption between the
/// system-HDF5 backend's two link operations does.
#[cfg(feature = "backend-sys")]
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn stage_the_recording(db_path: &std::path::Path, db_ref: &DatabaseRef) {
    let file = hdf5::File::open_rw(db_path).expect("open raw");
    let identity_name = gt_history::identity_group_name(&db_ref.identity);
    let recording_path = format!("by_identity/{identity_name}/{}", db_ref.group_name);
    // The name the system-HDF5 backend builds from `REPLACEMENT_STAGE_PREFIX`.
    let stage_path = format!("meta/__geotrace_replacement__{}", db_ref.group_name);
    file.relink(&recording_path, &stage_path)
        .expect("stage the recording");
}

#[cfg(feature = "backend-sys")]
#[derive(Clone, Copy)]
enum ReplacementReservation {
    Destination,
    DisjointDestination,
    Source,
}

#[cfg(feature = "backend-sys")]
#[rstest]
#[case::source(ReplacementReservation::Source)]
#[case::destination(ReplacementReservation::Destination)]
#[case::disjoint(ReplacementReservation::DisjointDestination)]
fn native_history_rename_preserves_recordings_reserved_by_replacements(
    #[case] reservation: ReplacementReservation,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let source = insert_two_track(&mut db, "source", 1_000_000_000, 20);
    let mut incumbent = insert_two_track(&mut db, "destination", 2_000_000_000, 40);
    let moved = DatabaseRef {
        identity: incumbent.identity.clone(),
        group_name: source.group_name.clone(),
    };
    if matches!(reservation, ReplacementReservation::Destination) {
        let file = NativeFile::open_rw(&path).unwrap();
        let identity_path = format!(
            "/by_identity/{}",
            gt_history::identity_group_name(&incumbent.identity)
        );
        file.relink(
            &format!("{identity_path}/{}", incumbent.group_name),
            &format!("{identity_path}/{}", moved.group_name),
        )
        .unwrap();
        incumbent = moved.clone();
    }
    let pending = match reservation {
        ReplacementReservation::Source => &source,
        _ => &incumbent,
    };
    stage_the_recording(&path, pending);
    assert!(!db.contains(pending).unwrap());
    let result = db.rename_identity(&source.identity, &incumbent.identity);
    let presented = match reservation {
        ReplacementReservation::DisjointDestination => {
            result.unwrap();
            &moved
        }
        ReplacementReservation::Source | ReplacementReservation::Destination => {
            assert!(matches!(result, Err(DbError::StoredTrackLayoutChanged)));
            &source
        }
    };
    assert!(!db.contains(pending).unwrap());
    let db = Database::open_or_create(&path).unwrap();
    let entries = db.list_recordings().unwrap();
    assert_eq!(entries.len(), 2);
    for (reference, expected) in [(presented, 20), (&incumbent, 40)] {
        let entry = entries
            .iter()
            .find(|entry| entry.db_ref == *reference)
            .unwrap();
        assert_eq!(entry.meta.nav_point_count, expected);
        let bytes = db.load_bytes(reference).unwrap();
        assert_eq!(
            gt_history::extract_meta(&bytes).unwrap().nav_point_count,
            expected
        );
    }
}

/// The system-HDF5 backend stages a replacement under `/meta` and links it in
/// as its last step. An interruption between the two link operations leaves
/// the recording in its stage, under no name of its own.
#[cfg(feature = "backend-sys")]
#[test_log::test]
fn a_replacement_interrupted_before_it_was_linked_in_puts_the_recording_back() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    attach_placeholder_log(&mut db, &db_ref, "field-notes.log");

    stage_the_recording(&db_path, &db_ref);
    assert!(
        db.list_recordings().expect("list").is_empty(),
        "the interrupted swap left the recording under no name of its own"
    );

    let shorter = make_gtd_bytes(1_000_000_025, 25);
    let meta = gt_history::extract_meta(&shorter).expect("meta");
    let tracks = [TrackRange {
        start: 0,
        end: 25,
        state: TrackState::Live,
    }];
    db.replace_recording_in_place(
        &db_ref,
        &meta,
        &tracks,
        fixtures::default_segmentation(),
        &shorter,
    )
    .expect("replace");

    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(entry.db_ref, db_ref);
    assert_eq!(entry.meta.nav_point_count, 25);
    assert_eq!(
        db.log_attachments(&db_ref).expect("attachments").len(),
        1,
        "the log stored with the recording came back with it"
    );
}

/// Opening the database is what happens next after an interrupted replacement,
/// whether or not the recording is ever replaced again.
#[cfg(feature = "backend-sys")]
#[test_log::test]
fn opening_a_database_with_an_interrupted_replacement_puts_the_recording_back() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    attach_placeholder_log(&mut db, &db_ref, "field-notes.log");
    drop(db);

    stage_the_recording(&db_path, &db_ref);

    let db = Database::open_or_create(&db_path).expect("reopen");
    let entries = db.list_recordings().expect("list");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one recording, got {}", entries.len());
    };
    assert_eq!(
        entry.db_ref, db_ref,
        "the recording is listed under the reference a session holds for it"
    );
    assert_eq!(entry.meta.nav_point_count, 50);
    assert_eq!(
        db.log_attachments(&db_ref).expect("attachments").len(),
        1,
        "the log stored with the recording came back with it"
    );
}

#[cfg(feature = "backend-sys")]
#[test]
fn native_history_reopen_preserves_an_occupied_write_probe_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    Database::open_or_create(&path).unwrap();
    let mut links = {
        let file = NativeFile::open_rw(&path).unwrap();
        file.create_group("__geotrace_write_probe__")
            .unwrap()
            .new_dataset_builder()
            .with_data(&[12_u64])
            .create("value")
            .unwrap();
        file.member_names().unwrap()
    };
    Database::open_or_create(&path).unwrap();
    let file = NativeFile::open(path).unwrap();
    let mut reopened_links = file.member_names().unwrap();
    links.sort_unstable();
    reopened_links.sort_unstable();
    assert_eq!(reopened_links, links);
    assert_eq!(
        file.dataset("/__geotrace_write_probe__/value")
            .unwrap()
            .read_raw::<u64>()
            .unwrap(),
        [12],
    );
}

#[rstest]
#[case::the_earlier_rules(
    StoredTrackSplitRule::ForwardGapOnly,
    StoredFixPlacementRule::MissingHeading
)]
#[case::the_current_rules(
    StoredTrackSplitRule::StepInEitherDirection,
    StoredFixPlacementRule::MissingHeadingAndNothingInFix
)]
#[case::navigation_evidence(
    StoredTrackSplitRule::StepInEitherDirection,
    StoredFixPlacementRule::SynthesizedOrHeadinglessNoFix
)]
fn a_stored_recording_reads_back_the_rules_it_was_written_with(
    #[case] track_split_rule: StoredTrackSplitRule,
    #[case] fix_placement_rule: StoredFixPlacementRule,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");
    let bytes = make_gtd_bytes(1_000, 4);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let tracks = [TrackRange {
        start: 0,
        end: meta.nav_point_count,
        state: TrackState::Live,
    }];
    let settings = StoredSegmentation {
        track_split_rule,
        fix_placement_rule,
        ..fixtures::default_segmentation()
    };

    let db_ref = db
        .insert("dev", &meta, &tracks, settings, &bytes)
        .expect("insert");

    let stored = db.load_full(&db_ref).expect("load");
    assert_eq!(
        stored.segmentation.expect("a stored segmentation"),
        settings
    );
}

/// The segmentation attributes are database bookkeeping, and the reconstruction
/// never writes them into the GTD file.
#[test_log::test]
fn segmentation_attributes_stay_out_of_the_reconstructed_gtd() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open_or_create");
    let bytes = make_gtd_bytes(1_000, 4);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let db_ref = db.insert_simple("dev", &meta, &bytes).expect("insert");

    let rebuilt = db.load_bytes(&db_ref).expect("load");

    for attr in [
        ATTR_SEG_GAP_US,
        ATTR_SEG_SPLIT_RULE,
        ATTR_SEG_PLACEMENT_RULE,
        ATTR_SEG_DETECT_CLOCK,
        ATTR_SEG_CLOCK_SIGMAS,
    ] {
        assert!(
            !rebuilt
                .windows(attr.len())
                .any(|window| window == attr.as_bytes()),
            "{attr} must not appear in the reconstructed GTD file"
        );
    }
}

/// A recording stored before either rule attribute existed reads back the rules
/// the build that wrote it used.
#[test_log::test]
fn a_recording_stored_without_the_rule_attributes_reads_as_the_earlier_rules() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("legacy.h5");
    write_pure_db_with_recording(&db_path, "auto:old.gtd", "2024-01-01T00:00:00Z", 5);

    let db = Database::open_or_create(&db_path).expect("open");

    let db_ref = db.list_recordings().expect("list")[0].db_ref.clone();
    let stored = db.load_full(&db_ref).expect("load");
    let segmentation = stored.segmentation.expect("a stored segmentation");
    assert_eq!(
        segmentation.track_split_rule,
        StoredTrackSplitRule::ForwardGapOnly
    );
    assert_eq!(
        segmentation.fix_placement_rule,
        StoredFixPlacementRule::MissingHeading
    );
}

/// The snap blob round trip: absent until stored (older recordings simply
/// have none), replaced wholesale on rewrite - shrinking included - and an
/// empty blob is a value, not absence.
#[test_log::test]
fn snap_blob_roundtrips_and_overwrites() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Database::open_or_create(&dir.path().join("geotrace.h5")).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);

    assert_eq!(
        db.snap_blob(&db_ref).expect("read"),
        None,
        "a recording without a stored run carries no blob"
    );

    let first: Vec<u8> = (0..200u16).map(|i| (i % 251) as u8).collect();
    db.set_snap_blob(&db_ref, &first).expect("store");
    assert_eq!(db.snap_blob(&db_ref).expect("read"), Some(first));

    let shorter = vec![7u8; 32];
    db.set_snap_blob(&db_ref, &shorter).expect("overwrite");
    assert_eq!(
        db.snap_blob(&db_ref).expect("read"),
        Some(shorter),
        "a rewrite replaces the blob wholesale"
    );

    db.set_snap_blob(&db_ref, &[]).expect("store empty");
    assert_eq!(
        db.snap_blob(&db_ref).expect("read"),
        Some(Vec::new()),
        "an empty blob is stored, not treated as absence"
    );
}

/// The snap subgroup is DB bookkeeping: storing a blob must not change what
/// the reconstructed GTD contains, and each recording keeps its own blob.
///
/// Compared by content: HDF5 stamps every object
/// header with access/modification/change times, so two reconstructions taken
/// either side of a second boundary differ in those bytes (and the header
/// checksums over them) no matter what the blob did. A byte comparison here
/// failed on slower CI runners for exactly that reason.
#[test_log::test]
fn snap_blob_stays_out_of_the_reconstructed_gtd() {
    const BLOB: &[u8] = b"snap run bytes";

    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Database::open_or_create(&dir.path().join("geotrace.h5")).expect("open");
    let a = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let b = insert_two_track(&mut db, "dev", 2_000_000_000, 50);

    let baseline = db.load_bytes(&a).expect("load");
    db.set_snap_blob(&a, BLOB).expect("store");
    let after = db.load_bytes(&a).expect("load");

    assert!(
        !after.windows(BLOB.len()).any(|window| window == BLOB),
        "the blob's bytes must never appear in the reconstructed GTD file"
    );
    assert_eq!(
        after.len(),
        baseline.len(),
        "storing a blob must not add anything to the reconstructed GTD file"
    );
    assert_eq!(
        gt_history::extract_meta(&after).expect("meta"),
        gt_history::extract_meta(&baseline).expect("meta"),
        "the reconstructed recording must be unchanged"
    );
    assert_eq!(
        db.snap_blob(&b).expect("read"),
        None,
        "blobs are per recording"
    );
}

/// Deleting a recording drops its blob with the group. A same-content
/// reinsert starts blank.
#[test_log::test]
fn snap_blob_is_dropped_with_its_recording() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Database::open_or_create(&dir.path().join("geotrace.h5")).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    db.set_snap_blob(&db_ref, &[1, 2, 3]).expect("store");

    db.delete_batch(std::slice::from_ref(&db_ref))
        .expect("delete");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);

    assert_eq!(
        db.snap_blob(&db_ref).expect("read"),
        None,
        "a reinserted recording starts without a blob"
    );
}

/// The datasets and the version attribute of a recording's stored UI state
/// group, read with the reference C library. Datasets sorted by name, `None`
/// for a recording with no UI state group at all.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn stored_ui_state_group(
    db_path: &std::path::Path,
    db_ref: &DatabaseRef,
) -> Option<StoredUiStateGroup> {
    let file = hdf5::File::open(db_path).expect("open with the reference C library");
    let group = file
        .group("by_identity")
        .and_then(|by_id| by_id.group(&gt_history::identity_group_name(&db_ref.identity)))
        .and_then(|id_grp| id_grp.group(&db_ref.group_name))
        .and_then(|rec_grp| rec_grp.group(UI_STATE_GROUP))
        .ok()?;
    let version = group
        .attr(UI_STATE_VERSION_ATTR)
        .and_then(|attr| attr.read_scalar::<i64>())
        .ok();
    let mut datasets: Vec<(String, Vec<u64>)> = group
        .member_names()
        .expect("the UI state group's members")
        .into_iter()
        .map(|name| {
            let rows = group
                .dataset(&name)
                .and_then(|dataset| dataset.read_1d::<u64>())
                .expect("a UI state dataset");
            (name, rows.to_vec())
        })
        .collect();
    datasets.sort();
    Some(StoredUiStateGroup { version, datasets })
}

#[derive(Debug, PartialEq, Eq)]
struct StoredUiStateGroup {
    version: Option<i64>,
    datasets: Vec<(String, Vec<u64>)>,
}

#[rstest]
#[case::current(CURRENT_UI_STATE_VERSION, false)]
#[case::newer(CURRENT_UI_STATE_VERSION + 1, true)]
fn track_layout_replacement_clears_visibility_for_recognized_ui_state(
    #[case] version: i64,
    #[case] retains_hidden_tracks: bool,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("geotrace.h5");
    write_pure_db_with_a_ui_state_group(
        &path,
        Some(version),
        &[(HIDDEN_TRACKS_DATASET, &[1]), ("map_viewport", &[9, 9])],
    );
    let mut db = Database::open_or_create(&path).expect("open");
    let db_ref = db.list_recordings().expect("list")[0].db_ref.clone();
    let access = HistoryAccess::lock();
    let expected = access
        .read_track_snapshot(&db, &db_ref)
        .expect("read tracks");
    access
        .replace_track_layout(
            &mut db,
            &expected,
            expected.rows().to_vec(),
            fixtures::default_segmentation(),
            TrackLayoutVisibility::Clear,
        )
        .expect("replace layout");
    let mut datasets = Vec::new();
    if retains_hidden_tracks {
        datasets.push((HIDDEN_TRACKS_DATASET.to_owned(), vec![1]));
    }
    datasets.push(("map_viewport".to_owned(), vec![9, 9]));
    assert_eq!(
        stored_ui_state_group(&path, &db_ref),
        Some(StoredUiStateGroup {
            version: Some(version),
            datasets
        })
    );
}

/// A write stores the hidden track numbers ascending and each of them once,
/// whatever order the caller passed them in.
#[test_log::test]
fn ui_state_round_trips_the_hidden_track_numbers_of_a_recording() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let reporter = UiStateVersionReporter::default();

    db.set_recording_ui_state(
        &db_ref,
        &RecordingUiState::with_hidden_track_numbers([4, 1, 4]),
        &reporter,
    )
    .expect("store");

    assert_eq!(
        db.recording_ui_state(&db_ref, &reporter).expect("read"),
        RecordingUiState::with_hidden_track_numbers([1, 4])
    );
    assert_eq!(
        stored_ui_state_group(&db_path, &db_ref),
        Some(StoredUiStateGroup {
            version: Some(CURRENT_UI_STATE_VERSION),
            datasets: vec![(HIDDEN_TRACKS_DATASET.to_owned(), vec![1, 4])],
        })
    );
    assert!(reporter.is_empty());
}

#[test_log::test]
fn a_recording_with_no_ui_state_group_reads_as_the_default() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let reporter = UiStateVersionReporter::default();

    assert_eq!(
        db.recording_ui_state(&db_ref, &reporter).expect("read"),
        RecordingUiState::default()
    );
    assert_eq!(stored_ui_state_group(&db_path, &db_ref), None);
    assert!(reporter.is_empty());
}

/// A write over a group written before the version attribute existed replaces
/// the whole group, dropping the datasets of that older layout.
#[test_log::test]
fn writing_ui_state_over_an_older_version_drops_the_older_layout() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("older.h5");
    write_pure_db_with_a_ui_state_group(&db_path, None, &[("hidden", &[7])]);
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = db.list_recordings().expect("list")[0].db_ref.clone();
    let reporter = UiStateVersionReporter::default();

    assert_eq!(
        db.recording_ui_state(&db_ref, &reporter).expect("read"),
        RecordingUiState::default()
    );

    db.set_recording_ui_state(
        &db_ref,
        &RecordingUiState::with_hidden_track_numbers([2]),
        &reporter,
    )
    .expect("store");

    assert_eq!(
        stored_ui_state_group(&db_path, &db_ref),
        Some(StoredUiStateGroup {
            version: Some(CURRENT_UI_STATE_VERSION),
            datasets: vec![(HIDDEN_TRACKS_DATASET.to_owned(), vec![2])],
        })
    );
    assert!(reporter.is_empty());
}

/// A kind of UI state a later build adds sits in its own dataset at the
/// current version, and a write of this build's own kinds keeps it.
#[test_log::test]
fn writing_ui_state_keeps_a_dataset_this_build_defines_none_of() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("current.h5");
    write_pure_db_with_a_ui_state_group(
        &db_path,
        Some(CURRENT_UI_STATE_VERSION),
        &[("map_viewport", &[9, 9])],
    );
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = db.list_recordings().expect("list")[0].db_ref.clone();
    let reporter = UiStateVersionReporter::default();

    db.set_recording_ui_state(
        &db_ref,
        &RecordingUiState::with_hidden_track_numbers([3]),
        &reporter,
    )
    .expect("store");

    assert_eq!(
        stored_ui_state_group(&db_path, &db_ref),
        Some(StoredUiStateGroup {
            version: Some(CURRENT_UI_STATE_VERSION),
            datasets: vec![
                (HIDDEN_TRACKS_DATASET.to_owned(), vec![3]),
                ("map_viewport".to_owned(), vec![9, 9]),
            ],
        })
    );
    assert!(reporter.is_empty());
}

#[rstest]
#[case::current(CURRENT_UI_STATE_VERSION, &[1, 2])]
#[case::newer(CURRENT_UI_STATE_VERSION + 1, &[2])]
fn a_partial_purge_retains_ui_subtrees_through_a_later_visibility_write(
    #[case] recording_ui_version: i64,
    #[case] recording_hidden_after_write: &[u64],
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let recording = insert_two_track(&mut db, "dev", 1_000_000_000, 20);
    let other = insert_two_track(&mut db, "dev", 2_000_000_000, 20);
    let fully_shelved = insert_two_track(&mut db, "dev", 3_000_000_000, 20);
    db.set_tracks_shelved(&fully_shelved, &[0, 1], true)
        .unwrap();
    db.set_snap_blob(&recording, &[1, 2, 3]).unwrap();
    let group_path = |recording: &DatabaseRef| {
        format!(
            "/by_identity/{}/{}/{UI_STATE_GROUP}",
            gt_history::identity_group_name(&recording.identity),
            recording.group_name,
        )
    };
    {
        let file = NativeFile::open_rw(&path).unwrap();
        for (reference, version) in [
            (&recording, recording_ui_version),
            (&other, CURRENT_UI_STATE_VERSION + 1),
        ] {
            let group = file.create_group(&group_path(reference)).unwrap();
            group
                .new_attr::<i64>()
                .create(UI_STATE_VERSION_ATTR)
                .unwrap()
                .write_scalar(&version)
                .unwrap();
            group
                .new_dataset_builder()
                .with_data(&[2_u64])
                .create(HIDDEN_TRACKS_DATASET)
                .unwrap();
            let viewport = group.create_group("viewport").unwrap();
            viewport
                .new_dataset_builder()
                .with_data(&[-8_i32, 20])
                .create("offset")
                .unwrap()
                .new_attr::<u32>()
                .create("mode")
                .unwrap()
                .write_scalar(&3)
                .unwrap();
            let offset = viewport.reference::<ObjectReference1>("offset").unwrap();
            viewport
                .new_attr::<ObjectReference1>()
                .create("selected_dataset")
                .unwrap()
                .write_scalar(&offset)
                .unwrap();
        }
    }

    db.delete_batch(std::slice::from_ref(&fully_shelved))
        .unwrap();
    assert!(!db.contains(&fully_shelved).unwrap());
    let access = HistoryAccess::lock();
    let before = access.read_track_snapshot(&db, &recording).unwrap();
    let unchanged = access.read_track_snapshot(&db, &other).unwrap();
    let remaining = [
        TrackRange {
            start: 0,
            end: 0,
            state: TrackState::Deleted,
        },
        TrackRange {
            start: 0,
            end: 10,
            state: TrackState::Live,
        },
    ];
    let bytes = make_gtd_bytes(1_000_000_010, 10);
    let meta = gt_history::extract_meta(&bytes).unwrap();
    let settings = fixtures::default_segmentation();
    assert!(matches!(
        access.replace_recording_after_track_purge(
            &mut db,
            before.clone(),
            &meta,
            &remaining[1..],
            settings,
            &bytes,
        ),
        Err(DbError::StoredTrackLayoutChanged)
    ));
    let update = access
        .replace_recording_after_track_purge(
            &mut db,
            before.clone(),
            &meta,
            &remaining,
            settings,
            &bytes,
        )
        .unwrap()
        .unwrap();
    assert!(update.before().same_observation(&before));
    assert!(!before.is_current());
    assert!(update.after().is_current());
    assert_eq!(update.after().rows(), remaining);
    assert!(unchanged.same_observation(&access.read_track_snapshot(&db, &other).unwrap()));
    assert_eq!(db.snap_blob(&recording).unwrap(), None);

    let recording_group = group_path(&recording);
    let other_group = group_path(&other);
    {
        let file = NativeFile::open(&path).unwrap();
        assert_stored_viewport(
            &file.group(&recording_group).unwrap(),
            recording_ui_version,
            &[2],
        );
        assert_stored_viewport(
            &file.group(&other_group).unwrap(),
            CURRENT_UI_STATE_VERSION + 1,
            &[2],
        );
    }
    db.set_recording_ui_state(
        &recording,
        &RecordingUiState::with_hidden_track_numbers([1, 2]),
        &UiStateVersionReporter::default(),
    )
    .unwrap();
    let file = NativeFile::open(&path).unwrap();
    assert_stored_viewport(
        &file.group(&recording_group).unwrap(),
        recording_ui_version,
        recording_hidden_after_write,
    );
    assert_stored_viewport(
        &file.group(&other_group).unwrap(),
        CURRENT_UI_STATE_VERSION + 1,
        &[2],
    );
}

#[expect(clippy::expect_used, reason = "an invalid fixture must fail the test")]
fn assert_stored_viewport(group: &hdf5::Group, version: i64, hidden: &[u64]) {
    let attr = group.attr(UI_STATE_VERSION_ATTR).expect("UI state version");
    assert_eq!(attr.read_scalar::<i64>().expect("integer version"), version);
    let tracks = group.dataset(HIDDEN_TRACKS_DATASET).expect("hidden tracks");
    assert_eq!(tracks.read_raw::<u64>().expect("track numbers"), hidden);
    let viewport = group.group("viewport").expect("viewport");
    let offset = viewport.dataset("offset").expect("viewport offset");
    assert!(offset.dtype().expect("offset type").is::<i32>());
    assert_eq!(offset.read_raw::<i32>().expect("offset values"), [-8, 20]);
    let mode = offset.attr("mode").expect("viewport mode");
    assert_eq!(mode.read_scalar::<u32>().expect("mode value"), 3);
    let reference = viewport
        .attr("selected_dataset")
        .expect("selected dataset")
        .read_scalar::<ObjectReference1>()
        .expect("dataset reference");
    let referenced = viewport
        .dereference(&reference)
        .expect("dereference offset");
    let token = match referenced {
        ReferencedObject::Dataset(dataset) => Some(dataset.loc_info().expect("object info").token),
        _ => None,
    };
    assert_eq!(
        token,
        Some(offset.loc_info().expect("offset object info").token)
    );
}

#[cfg(feature = "backend-pure")]
#[test_log::test]
fn a_purge_with_conflicting_ui_state_leaves_the_recordings_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let recording = insert_two_track(&mut db, "dev", 1_000_000_000, 20);
    let other = insert_two_track(&mut db, "dev", 2_000_000_000, 20);
    let state = RecordingUiState::with_hidden_track_numbers([2]);
    let reporter = UiStateVersionReporter::default();
    db.set_recording_ui_state(&recording, &state, &reporter)
        .unwrap();

    let candidate = dir.path().join("candidate.gtd");
    fs::write(&candidate, make_gtd_bytes(1_000_000_010, 10)).unwrap();
    {
        let file = NativeFile::open_rw(&candidate).unwrap();
        file.create_group(UI_STATE_GROUP).unwrap();
    }
    let bytes = fs::read(candidate).unwrap();
    let meta = gt_history::extract_meta(&bytes).unwrap();
    let access = HistoryAccess::lock();
    let before = access.read_track_snapshot(&db, &recording).unwrap();
    let unaffected = access.read_track_snapshot(&db, &other).unwrap();
    let rows = [
        TrackRange {
            start: 0,
            end: 0,
            state: TrackState::Deleted,
        },
        TrackRange {
            start: 0,
            end: 10,
            state: TrackState::Live,
        },
    ];
    let failure = access.replace_recording_after_track_purge(
        &mut db,
        before.clone(),
        &meta,
        &rows,
        fixtures::default_segmentation(),
        &bytes,
    );
    assert!(failure.is_err());
    let (stored, current) = access
        .load_recording_with_snapshot(&db, &recording)
        .unwrap();
    assert_eq!(current.rows(), before.rows());
    assert_eq!(stored.meta.unwrap().nav_point_count, 20);
    assert_eq!(db.recording_ui_state(&recording, &reporter).unwrap(), state);
    let (stored, current) = access.load_recording_with_snapshot(&db, &other).unwrap();
    assert_eq!(stored.meta.unwrap().nav_point_count, 20);
    assert!(unaffected.same_observation(&current));
}

/// A read and a write both leave a group above this build's version exactly
/// as stored, and the reporter lists the recording once for the two of them.
#[test_log::test]
fn ui_state_from_a_newer_build_stays_as_it_stands_and_reports_its_version() {
    let newer = CURRENT_UI_STATE_VERSION + 1;
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("newer.h5");
    write_pure_db_with_a_ui_state_group(
        &db_path,
        Some(newer),
        &[(HIDDEN_TRACKS_DATASET, &[5]), ("map_viewport", &[9])],
    );
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = db.list_recordings().expect("list")[0].db_ref.clone();
    let stored_before = stored_ui_state_group(&db_path, &db_ref);
    let reporter = UiStateVersionReporter::default();

    assert_eq!(
        db.recording_ui_state(&db_ref, &reporter).expect("read"),
        RecordingUiState::default()
    );

    db.set_recording_ui_state(
        &db_ref,
        &RecordingUiState::with_hidden_track_numbers([2]),
        &reporter,
    )
    .expect("store");

    assert_eq!(stored_ui_state_group(&db_path, &db_ref), stored_before);
    assert_eq!(
        reporter.versions_too_new(),
        vec![UiStateVersionTooNew {
            db_ref,
            found: newer
        }]
    );
}

/// The recording a write addresses in
/// [`writing_ui_state_for_a_recording_that_is_not_stored_writes_nothing`].
#[derive(Debug, Clone, Copy)]
enum AbsentRecording {
    /// A recording deleted from an identity that still holds another.
    DeletedFromAKnownIdentity,
    /// A group name under an identity that is new to the database.
    UnderAnUnknownIdentity,
}

/// A write for a recording the database no longer holds leaves every stored
/// group as it is, in both backends.
#[rstest]
#[case::under_an_unknown_identity(AbsentRecording::UnderAnUnknownIdentity)]
#[case::deleted_from_a_known_identity(AbsentRecording::DeletedFromAKnownIdentity)]
fn writing_ui_state_for_a_recording_that_is_not_stored_writes_nothing(
    #[case] absent: AbsentRecording,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let stored = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let reporter = UiStateVersionReporter::default();
    db.set_recording_ui_state(
        &stored,
        &RecordingUiState::with_hidden_track_numbers([6]),
        &reporter,
    )
    .expect("store");

    let absent = match absent {
        AbsentRecording::UnderAnUnknownIdentity => DatabaseRef {
            identity: "workshop".to_owned(),
            group_name: stored.group_name.clone(),
        },
        AbsentRecording::DeletedFromAKnownIdentity => {
            let deleted = insert_two_track(&mut db, "dev", 2_000_000_000, 50);
            db.delete_batch(std::slice::from_ref(&deleted))
                .expect("delete");
            deleted
        }
    };

    db.set_recording_ui_state(
        &absent,
        &RecordingUiState::with_hidden_track_numbers([1]),
        &reporter,
    )
    .expect("a write for an absent recording succeeds");

    assert_eq!(stored_ui_state_group(&db_path, &absent), None);
    assert_eq!(
        db.recording_ui_state(&stored, &reporter).expect("read"),
        RecordingUiState::with_hidden_track_numbers([6]),
        "the database still holds the other recording's UI state"
    );
    assert!(reporter.is_empty());
}

/// A load leaves the UI state group out of the GTD file the recording is
/// reconstructed into: the group is database bookkeeping.
#[test_log::test]
fn ui_state_stays_out_of_the_reconstructed_gtd() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut db = Database::open_or_create(&dir.path().join("geotrace.h5")).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let reporter = UiStateVersionReporter::default();
    db.set_recording_ui_state(
        &db_ref,
        &RecordingUiState::with_hidden_track_numbers([1]),
        &reporter,
    )
    .expect("store");

    let loaded = db.load_bytes(&db_ref).expect("load");

    let file = hdf5_pure::File::from_bytes(loaded).expect("parse loaded bytes");
    let groups = file.root().groups().expect("the reconstructed root groups");
    assert!(!groups.iter().any(|name| name == UI_STATE_GROUP));
}

/// Rewriting a recording's snap blob many times must not grow the database
/// file without bound - the fixed-shape byte dataset is reclaimed by the
/// free-space manager on every unlink-and-recreate. Variable-length values leak
/// in libhdf5's global heap (see
/// `file_size_stays_bounded_across_delete_reinsert_cycles`).
#[test_log::test]
fn file_size_stays_bounded_across_snap_blob_rewrites() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let file_size = |path: &std::path::Path| std::fs::metadata(path).expect("metadata").len();

    let blob_of = |fill: u8| vec![fill; 16 * 1024];
    db.set_snap_blob(&db_ref, &blob_of(0)).expect("store");
    let baseline = file_size(&db_path);

    for cycle in 0..40u8 {
        db.set_snap_blob(&db_ref, &blob_of(cycle)).expect("rewrite");
    }
    assert_size_snapshot("snap_blob_rewrites", baseline, file_size(&db_path));
}

/// A file that is not a database at all is reported, not silently replaced.
#[test]
fn an_unreadable_database_reports_an_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("recordings.h5");
    std::fs::write(&path, b"not a database").expect("write");

    assert!(
        matches!(Database::open_or_create(&path), Err(DbError::Backend(_))),
        "an unreadable file is a plain backend error, not a write lock"
    );
}

/// Clearing a lock that was never set leaves the database usable, so the
/// recovery path is safe to run on a healthy file.
#[test]
fn clearing_the_write_lock_on_a_healthy_database_is_harmless() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("recordings.h5");
    drop(Database::open_or_create(&path).expect("create"));

    Database::clear_write_lock(&path).expect("clearing an unset lock succeeds");

    let db = Database::open_or_create(&path).expect("reopen after clearing");
    assert!(db.list_recordings().expect("list").is_empty());
}

/// A live writer still holding the file is [`DbError::Busy`], not a stale lock
/// to clear: the repair stops and leaves the file to the writer.
#[cfg(feature = "backend-pure")]
#[test_log::test]
fn clearing_the_write_lock_under_a_live_writer_reports_busy() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("recordings.h5");
    drop(Database::open_or_create(&path).expect("create"));

    let editor = hdf5_pure::File::open_rw(&path).expect("editor takes the OS lock");
    assert!(
        matches!(Database::clear_write_lock(&path), Err(DbError::Busy)),
        "a held file is busy, not repairable"
    );

    drop(editor);
    Database::clear_write_lock(&path).expect("clears once the writer is gone");
}

#[cfg(feature = "backend-pure")]
#[test_log::test]
fn inserting_under_a_live_writer_reports_busy_and_keeps_the_database() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("recordings.h5");
    let mut db = Database::open_or_create(&path).expect("create");
    let original = std::fs::read(&path).expect("original database");
    let bytes = make_gtd_bytes(1_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("meta");

    let editor = hdf5_pure::File::open_rw(&path).expect("editor takes the OS lock");
    let inserted = db.insert_simple("dev", &meta, &bytes);
    drop(editor);

    assert!(matches!(inserted, Err(DbError::Busy)), "{inserted:?}");
    assert_eq!(std::fs::read(&path).expect("database"), original);
}

#[cfg(feature = "backend-pure")]
struct PureLockContentionFixture {
    _dir: TempDir,
    path: PathBuf,
    db: Database,
    bytes: Vec<u8>,
    meta: RecordingMeta,
    new_bytes: Vec<u8>,
    new_meta: RecordingMeta,
    tracks: [TrackRange; 1],
    settings: StoredSegmentation,
    db_ref: DatabaseRef,
    reporter: UiStateVersionReporter,
    attachment_id: LogAttachmentId,
    original: Vec<u8>,
}

#[cfg(feature = "backend-pure")]
#[expect(
    clippy::expect_used,
    reason = "test fixture; panicking on setup or I/O failure is the right behaviour"
)]
impl PureLockContentionFixture {
    fn seed() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("recordings.h5");
        let mut db = Database::open_or_create(&path).expect("create");
        let bytes = make_gtd_bytes(1_000, 5);
        let meta = gt_history::extract_meta(&bytes).expect("meta");
        let new_bytes = make_gtd_bytes(9_000_000, 5);
        let new_meta = gt_history::extract_meta(&new_bytes).expect("new meta");
        let tracks = [TrackRange {
            start: 0,
            end: meta.nav_point_count,
            state: TrackState::Live,
        }];
        let settings = fixtures::default_segmentation();
        let db_ref = db.insert_simple("dev", &meta, &bytes).expect("insert");
        let reporter = UiStateVersionReporter::default();
        let attachment_id = LogAttachmentId::new_random();
        db.set_snap_blob(&db_ref, b"snap").expect("set snap blob");
        db.set_recording_ui_state(
            &db_ref,
            &RecordingUiState::with_hidden_track_numbers([0]),
            &reporter,
        )
        .expect("set ui state");
        db.write_log_attachment_attribute(&db_ref, attachment_id, &log_attachment("first.log"))
            .expect("write attachment");
        let original = fs::read(&path).expect("original database");
        Self {
            _dir: dir,
            path,
            db,
            bytes,
            meta,
            new_bytes,
            new_meta,
            tracks,
            settings,
            db_ref,
            reporter,
            attachment_id,
            original,
        }
    }

    fn write_errors(&mut self) -> [(&'static str, Option<DbError>); 11] {
        [
            (
                "clear_write_lock",
                Database::clear_write_lock(&self.path).err(),
            ),
            (
                "insert",
                self.db
                    .insert_simple("dev", &self.new_meta, &self.new_bytes)
                    .err(),
            ),
            (
                "replace_recording_in_place",
                self.db
                    .replace_recording_in_place(
                        &self.db_ref,
                        &self.meta,
                        &self.tracks,
                        self.settings,
                        &self.bytes,
                    )
                    .err(),
            ),
            (
                "rename_identity",
                self.db.rename_identity("dev", "renamed").err(),
            ),
            (
                "set_tracks_shelved",
                self.db.set_tracks_shelved(&self.db_ref, &[0], true).err(),
            ),
            (
                "set_track_layout",
                self.db
                    .set_track_layout(
                        &self.db_ref,
                        &self.tracks,
                        self.settings,
                        TrackLayoutVisibility::Preserve,
                    )
                    .err(),
            ),
            (
                "set_snap_blob",
                self.db.set_snap_blob(&self.db_ref, b"updated").err(),
            ),
            (
                "set_recording_ui_state",
                self.db
                    .set_recording_ui_state(
                        &self.db_ref,
                        &RecordingUiState::default(),
                        &self.reporter,
                    )
                    .err(),
            ),
            (
                "write_log_attachment_attribute",
                self.db
                    .write_log_attachment_attribute(
                        &self.db_ref,
                        LogAttachmentId::new_random(),
                        &log_attachment("second.log"),
                    )
                    .err(),
            ),
            (
                "delete_log_attachment_attribute",
                self.db
                    .delete_log_attachment_attribute(&self.db_ref, self.attachment_id)
                    .err(),
            ),
            (
                "delete_batch",
                self.db.delete_batch(slice::from_ref(&self.db_ref)).err(),
            ),
        ]
    }

    fn assert_busy_and_unchanged(
        &self,
        errors: impl IntoIterator<Item = (&'static str, Option<DbError>)>,
    ) {
        for (operation, error) in errors {
            assert!(
                matches!(error, Some(DbError::Busy)),
                "{operation} returned {error:?}"
            );
        }
        assert_eq!(fs::read(&self.path).expect("database"), self.original);
    }
}

#[cfg(feature = "backend-pure")]
#[test_log::test]
fn pure_backend_operations_under_a_live_writer_report_busy_and_keep_the_database() {
    let mut fixture = PureLockContentionFixture::seed();

    let editor = File::open_rw(&fixture.path).expect("editor takes the OS lock");

    let read_and_duplicate_errors = [
        (
            "open_or_create",
            Database::open_or_create(&fixture.path).err(),
        ),
        (
            "open_existing_read_only",
            ReadOnlyDatabase::open_existing_read_only(&fixture.path).err(),
        ),
        ("list_recordings", fixture.db.list_recordings().err()),
        (
            "recording_meta",
            fixture.db.recording_meta(&fixture.db_ref).err(),
        ),
        ("is_duplicate", fixture.db.is_duplicate(&fixture.meta).err()),
        ("contains", fixture.db.contains(&fixture.db_ref).err()),
        ("load", fixture.db.load(&fixture.db_ref).err()),
        (
            "stored_track_table",
            fixture.db.stored_track_table(&fixture.db_ref).err(),
        ),
        ("snap_blob", fixture.db.snap_blob(&fixture.db_ref).err()),
        (
            "recording_ui_state",
            fixture
                .db
                .recording_ui_state(&fixture.db_ref, &fixture.reporter)
                .err(),
        ),
        (
            "log_attachments",
            fixture.db.log_attachments(&fixture.db_ref).err(),
        ),
        (
            "duplicate_insert",
            fixture
                .db
                .insert_simple("dev", &fixture.meta, &fixture.bytes)
                .err(),
        ),
    ];
    let write_errors = fixture.write_errors();

    drop(editor);

    fixture.assert_busy_and_unchanged(read_and_duplicate_errors.into_iter().chain(write_errors));
}

#[cfg(feature = "backend-pure")]
#[test_log::test]
fn pure_backend_operations_under_a_live_reader_allow_reads_and_report_busy_on_writes() {
    let mut fixture = PureLockContentionFixture::seed();

    let reader = File::open(&fixture.path).expect("reader takes the shared OS lock");

    let _ = Database::open_or_create(&fixture.path).expect("open_or_create shares the read lock");
    let _ = ReadOnlyDatabase::open_existing_read_only(&fixture.path)
        .expect("open_existing_read_only shares the read lock");
    assert_eq!(
        fixture.db.list_recordings().expect("list_recordings").len(),
        1
    );
    assert_eq!(
        fixture
            .db
            .recording_meta(&fixture.db_ref)
            .expect("recording_meta"),
        Some(fixture.meta)
    );
    assert!(
        fixture
            .db
            .is_duplicate(&fixture.meta)
            .expect("is_duplicate")
    );
    assert!(fixture.db.contains(&fixture.db_ref).expect("contains"));
    assert_eq!(
        fixture.db.load(&fixture.db_ref).expect("load").meta,
        Some(fixture.meta)
    );
    assert_eq!(
        fixture
            .db
            .stored_track_table(&fixture.db_ref)
            .expect("stored_track_table")
            .len(),
        1
    );
    assert_eq!(
        fixture
            .db
            .snap_blob(&fixture.db_ref)
            .expect("snap_blob")
            .as_deref(),
        Some(b"snap".as_slice())
    );
    assert_eq!(
        fixture
            .db
            .recording_ui_state(&fixture.db_ref, &fixture.reporter)
            .expect("recording_ui_state"),
        RecordingUiState::with_hidden_track_numbers([0])
    );
    assert_eq!(
        fixture
            .db
            .log_attachments(&fixture.db_ref)
            .expect("log_attachments")
            .len(),
        1
    );

    let write_errors = fixture.write_errors();

    drop(reader);

    fixture.assert_busy_and_unchanged(write_errors);
}

#[test_log::test]
fn a_read_only_database_file_opens_and_reads_without_write_permission() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("recordings.h5");
    let bytes = make_gtd_bytes(1_000, 5);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    let db_ref = {
        let mut db = Database::open_or_create(&path).expect("create");
        db.insert_simple("dev", &meta, &bytes).expect("insert")
    };

    let original_permissions = fs::metadata(&path).expect("metadata").permissions();
    let mut read_only_permissions = original_permissions.clone();
    read_only_permissions.set_readonly(true);
    fs::set_permissions(&path, read_only_permissions).expect("set read-only permissions");

    let opened = ReadOnlyDatabase::open_existing_read_only(&path).and_then(|db| {
        let listed = db.list_recordings()?;
        let found_meta = db.recording_meta(&db_ref)?;
        let contains = db.contains(&db_ref)?;
        let duplicate = db.is_duplicate(&meta)?;
        let loaded = db.load(&db_ref)?;
        Ok((listed, found_meta, contains, duplicate, loaded))
    });

    fs::set_permissions(&path, original_permissions).expect("restore writable permissions");

    let (listed, found_meta, contains, duplicate, loaded) =
        opened.expect("read-only access succeeds");
    assert_eq!(listed.len(), 1);
    assert_eq!(found_meta, Some(meta));
    assert!(contains);
    assert!(duplicate);
    assert_eq!(loaded.meta, Some(meta));
}

/// The pure backend reports a database left behind by a crashed writer as
/// [`DbError::WriteLocked`], and `clear_write_lock` repairs it with the
/// recordings intact - the same offer the system backend makes for the same
/// file.
#[cfg(feature = "backend-pure")]
#[test_log::test]
fn a_write_locked_database_is_rejected_and_repaired_on_the_pure_backend() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("recordings.h5");
    {
        let mut db = Database::open_or_create(&path).expect("create");
        let bytes = make_gtd_bytes(1_000, 5);
        db.insert_simple(
            "dev",
            &gt_history::extract_meta(&bytes).expect("meta"),
            &bytes,
        )
        .expect("insert");
    }

    // A crashed writer: the superblock status-flags byte set with a valid
    // checksum. `close` and `Drop` clear it, so the writer is leaked.
    let writer = hdf5_pure::File::open_swmr_writer(&path).expect("swmr writer sets the flag");
    #[expect(
        clippy::mem_forget,
        reason = "skipping the flag-clearing Drop is what simulates the crash"
    )]
    std::mem::forget(writer);

    assert!(
        matches!(Database::open_or_create(&path), Err(DbError::WriteLocked)),
        "the status-flags byte is checked on open"
    );

    Database::clear_write_lock(&path).expect("clear the stale flag");

    let db = Database::open_or_create(&path).expect("open after clearing the lock");
    assert_eq!(db.list_recordings().expect("list").len(), 1);
}

fn log_attachment(name: &str) -> LogAttachment {
    LogAttachment::new(
        name.to_owned(),
        LogContentHash::of_log_bytes(name.as_bytes()),
        fixtures::log_filters(),
    )
}

/// Write an attachment's attribute and a stand-in for the log it refers to.
///
/// The database's half of an attachment is the attribute, and deleting the
/// file named alongside it. Compressing that file is `gt_store`'s half.
#[expect(
    clippy::expect_used,
    reason = "test helper; panicking on I/O failure is the right behaviour"
)]
fn attach_placeholder_log(db: &mut Database, db_ref: &DatabaseRef, name: &str) -> LogAttachmentId {
    let id = LogAttachmentId::new_random();
    let path = attached_log_path(db.path(), id);
    std::fs::create_dir_all(path.parent().expect("the logs directory")).expect("create");
    std::fs::write(&path, b"a stored log").expect("write the log");
    db.write_log_attachment_attribute(db_ref, id, &log_attachment(name))
        .expect("write the attribute");
    id
}

fn attached_log_path(db_path: &std::path::Path, id: LogAttachmentId) -> std::path::PathBuf {
    id.file_path(&gt_history::logs_directory_for_database(db_path))
}

/// Logs in the store directory. The delete paths keep this in step with the
/// attributes.
fn stored_log_count(db_path: &std::path::Path) -> usize {
    match std::fs::read_dir(gt_history::logs_directory_for_database(db_path)) {
        Ok(entries) => entries.count(),
        Err(_) => 0,
    }
}

#[test_log::test]
fn an_attachment_attribute_comes_back_with_its_name_hash_and_filters() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);

    let id = attach_placeholder_log(&mut db, &db_ref, "navsyncd.log");

    let listed = db.log_attachments(&db_ref).expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed
            .first()
            .map(|entry| (entry.id, entry.attachment.as_ref().expect("metadata"))),
        Some((id, &log_attachment("navsyncd.log")))
    );
}

/// Attachments belong to one recording: a second recording in the same
/// database lists none of them.
#[test_log::test]
fn attachments_are_listed_per_recording() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let attached_to = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let bare = insert_two_track(&mut db, "dev", 2_000_000_000, 50);

    attach_placeholder_log(&mut db, &attached_to, "navsyncd.log");
    attach_placeholder_log(&mut db, &attached_to, "hal-powerd.log");

    let mut names: Vec<String> = db
        .log_attachments(&attached_to)
        .expect("list")
        .into_iter()
        .map(|entry| entry.attachment.expect("metadata").name)
        .collect();
    names.sort();
    assert_eq!(names, ["hal-powerd.log", "navsyncd.log"]);
    assert!(db.log_attachments(&bare).expect("list").is_empty());
}

/// Rewriting an attachment's attribute replaces it, leaving one attachment
/// under that id.
#[test_log::test]
fn writing_an_attachment_attribute_twice_replaces_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let id = attach_placeholder_log(&mut db, &db_ref, "navsyncd.log");

    let refiltered = LogAttachment::new(
        "navsyncd.log".to_owned(),
        LogContentHash::of_log_bytes(b"navsyncd.log"),
        Default::default(),
    );
    db.write_log_attachment_attribute(&db_ref, id, &refiltered)
        .expect("rewrite");

    assert_eq!(
        db.log_attachments(&db_ref)
            .expect("list")
            .into_iter()
            .map(|entry| entry.attachment.expect("metadata"))
            .collect::<Vec<_>>(),
        [refiltered]
    );
}

#[test_log::test]
fn writing_an_attachment_attribute_to_a_deleted_recording_fails() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    db.delete_batch(std::slice::from_ref(&db_ref))
        .expect("delete");

    assert!(
        db.write_log_attachment_attribute(
            &db_ref,
            LogAttachmentId::new_random(),
            &log_attachment("navsyncd.log"),
        )
        .is_err()
    );
}

#[test_log::test]
fn deleting_a_recording_deletes_the_logs_attached_to_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let doomed = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let kept = insert_two_track(&mut db, "dev", 2_000_000_000, 50);
    let deleted_log = attach_placeholder_log(&mut db, &doomed, "navsyncd.log");
    let kept_log = attach_placeholder_log(&mut db, &kept, "navsyncd.log");

    db.delete_batch(std::slice::from_ref(&doomed))
        .expect("delete");

    assert!(!attached_log_path(&db_path, deleted_log).exists());
    assert!(attached_log_path(&db_path, kept_log).exists());
    assert_eq!(stored_log_count(&db_path), 1);
    assert_eq!(db.log_attachments(&kept).expect("list").len(), 1);
}

/// Cleaning up an attachment does not depend on its log still being there.
#[test_log::test]
fn deleting_a_recording_whose_attached_log_is_already_gone_succeeds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let id = attach_placeholder_log(&mut db, &db_ref, "navsyncd.log");
    std::fs::remove_file(attached_log_path(&db_path, id)).expect("remove the log by hand");

    db.delete_batch(std::slice::from_ref(&db_ref))
        .expect("deleting the recording tolerates the missing log");

    assert!(db.list_recordings().expect("list").is_empty());
}

#[test_log::test]
fn deleting_one_attachment_attribute_leaves_the_recordings_other_attachments() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let removed = attach_placeholder_log(&mut db, &db_ref, "navsyncd.log");
    let kept = attach_placeholder_log(&mut db, &db_ref, "hal-powerd.log");

    db.delete_log_attachment_attribute(&db_ref, removed)
        .expect("remove the attribute");

    assert_eq!(
        db.log_attachments(&db_ref)
            .expect("list")
            .into_iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>(),
        [kept]
    );
}

/// Removing an attachment a recording never had, or one whose recording is
/// gone, leaves nothing to remove.
#[test_log::test]
fn deleting_an_attachment_attribute_that_is_not_there_succeeds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);

    db.delete_log_attachment_attribute(&db_ref, LogAttachmentId::new_random())
        .expect("an attachment the recording never had");

    db.delete_batch(std::slice::from_ref(&db_ref))
        .expect("delete");
    db.delete_log_attachment_attribute(&db_ref, LogAttachmentId::new_random())
        .expect("a recording that is gone");
}

#[test_log::test]
fn an_attachment_holding_the_same_log_is_found_by_its_content_hash() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let id = attach_placeholder_log(&mut db, &db_ref, "navsyncd.log");

    let same = db
        .log_attachment_with_content(&db_ref, LogContentHash::of_log_bytes(b"navsyncd.log"))
        .expect("query");
    assert_eq!(same.map(|entry| entry.id), Some(id));

    let other = db
        .log_attachment_with_content(
            &db_ref,
            LogContentHash::of_log_bytes(b"nav-devkit-mk2 boot"),
        )
        .expect("query");
    assert_eq!(other, None, "a log that was never attached matches nothing");
}

/// Attachment attributes are database bookkeeping: they must not reach the
/// GTD file the recording is reconstructed into.
#[test_log::test]
fn attachment_attributes_stay_out_of_the_reconstructed_gtd() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&db_path).expect("open");
    let db_ref = insert_two_track(&mut db, "dev", 1_000_000_000, 50);
    let baseline = db.load_bytes(&db_ref).expect("load");

    let id = attach_placeholder_log(&mut db, &db_ref, "navsyncd.log");

    let after = db.load_bytes(&db_ref).expect("load");
    let key = id.attr_key();
    assert!(
        !after
            .windows(key.len())
            .any(|window| window == key.as_bytes()),
        "the attachment attribute must not appear in the reconstructed GTD file"
    );
    assert_eq!(
        after.len(),
        baseline.len(),
        "attaching a log must not add anything to the reconstructed GTD file"
    );
}

/// `open_existing_read_only` returns [`DbError::SchemaTooNew`] when the root
/// `schema_version` attribute is above [`CURRENT_SCHEMA_VERSION`].
///
/// The file is built here because neither backend writes a `schema_version`
/// it does not support. Its shape is the one both `create_new`s write: the
/// attribute plus the `by_identity` and `meta` groups.
#[test_log::test]
fn a_read_only_open_rejects_a_schema_newer_than_supported() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("recordings.h5");
    let newer = CURRENT_SCHEMA_VERSION + 1;

    let mut fb = hdf5_pure::FileBuilder::new();
    fb.set_attr(SCHEMA_VERSION_ATTR, hdf5_pure::AttrValue::I64(newer));
    let by_identity = fb.create_group("by_identity");
    fb.add_group(by_identity.finish());
    let meta = fb.create_group("meta");
    fb.add_group(meta.finish());
    fb.write(&path).expect("write the database");

    match ReadOnlyDatabase::open_existing_read_only(&path) {
        Err(DbError::SchemaTooNew { found, supported }) => {
            assert_eq!(found, newer);
            assert_eq!(supported, CURRENT_SCHEMA_VERSION);
        }
        Err(other) => panic!("the read-only open failed with {other:?}"),
        Ok(_) => panic!("the read-only open accepted schema_version {newer}"),
    }
}

/// How far past the baseline a file may end up and still count as reusing its
/// space. Absolute sizes move with the HDF5 libraries, so the assertion is on
/// the ratio. The snapshot of `assert_size_snapshot` pins the exact numbers on top of it.
const REUSE_SLACK_PERCENT: u64 = 10;

/// A recorder that ran, rebooted to a clock an hour behind, and ran on. Its
/// earliest and latest nav point times are neither the first nor the last nav
/// point in file order.
const CLOCK_STEP_BACK_TIMES: [i64; 4] = [
    1_700_003_600_000_000,
    1_700_003_660_000_000,
    1_700_000_000_000_000,
    1_700_000_060_000_000,
];

#[rstest]
#[case::insert(false)]
#[case::replacement(true)]
fn version_3_satellite_evidence_retains_metadata_and_samples_in_history(#[case] replacement: bool) {
    let time = NavFixTime::Receiver(Timestamp::from_microsecond(5_000_000).unwrap());
    let mut recorder = NavFileBuilder::new().open();
    recorder.add_nav_fix(
        NavFix::builder()
            .time(time)
            .lat(Angle::degrees(55.0))
            .lon(Angle::degrees(12.0))
            .state(SolutionState::Fix)
            .dimension(SolutionDimension::ThreeD)
            .used_count(8)
            .hdop(0.9)
            .position_provenance(Some(PositionProvenance::SdkSynthesized))
            .build(),
    );
    let mut file = recorder.finish().unwrap();
    let usage = SatelliteUsageReport::builder()
        .time(time)
        .placement(SatelliteReportPlacement::new(time.effective(), 0))
        .scope(SatelliteScope::Global)
        .coverage(SatelliteCoverage::Complete)
        .reported_count(8)
        .satellites(vec![SatelliteUsage::new(
            SatelliteIdentity::new(Constellation::Gps, 7),
            SatelliteMembership::Unknown,
        )])
        .build();
    let observations = SatelliteObservationReport::builder()
        .time(NavFixTime::Host(
            time.effective() + SignedDuration::from_millis(400),
        ))
        .placement(SatelliteReportPlacement::new(
            time.effective() + SignedDuration::from_millis(400),
            2,
        ))
        .scope(SatelliteScope::Global)
        .coverage(SatelliteCoverage::Partial)
        .reported_count(12)
        .satellites(Vec::new())
        .build();
    let mut repeated_usage = usage.clone();
    repeated_usage.time = NavFixTime::Receiver(time.effective() + SignedDuration::from_millis(200));
    repeated_usage.placement = Some(SatelliteReportPlacement::new(
        time.effective() + SignedDuration::from_millis(250),
        1,
    ));
    file.nav_points_mut()[0].set_satellite_evidence(SatelliteEvidence::new(
        vec![usage, repeated_usage],
        vec![observations],
    ));
    let mut bytes = Vec::new();
    file.write(&mut bytes).unwrap();
    let meta = gt_history::extract_meta(&bytes).unwrap();
    assert_eq!(meta.sat_report_count, 3);
    let directory = tempfile::tempdir().unwrap();
    let mut database = Database::open_or_create(&directory.path().join("history.h5")).unwrap();
    let settings = StoredSegmentation {
        fix_placement_rule: StoredFixPlacementRule::SynthesizedOrHeadinglessNoFix,
        ..fixtures::default_segmentation()
    };
    let tracks = [TrackRange {
        start: 0,
        end: 1,
        state: TrackState::Live,
    }];
    let reference = if replacement {
        let original = make_gtd_bytes(1_000, 4);
        let original_meta = gt_history::extract_meta(&original).unwrap();
        let reference = database
            .insert_simple("satellite-evidence", &original_meta, &original)
            .unwrap();
        database
            .replace_recording_in_place(&reference, &meta, &tracks, settings, &bytes)
            .unwrap();
        reference
    } else {
        database
            .insert("satellite-evidence", &meta, &tracks, settings, &bytes)
            .unwrap()
    };
    let stored = database.load_full(&reference).unwrap();
    assert_eq!(stored.segmentation, Some(settings));
    let reconstructed = stored.bytes;
    let decoded = NavFile::read(reconstructed.as_slice()).unwrap();
    assert_eq!(decoded.nav_points(), file.nav_points());
    assert_eq!(
        gt_history::extract_meta(&reconstructed)
            .unwrap()
            .sat_report_count,
        3
    );
}

#[test]
fn navigation_placement_matches_direct_loading_after_history_reconstruction() {
    let original =
        gt_test_utils::navigation_evidence_fixtures::headingless_navigation_recording().unwrap();
    let mut bytes = Vec::new();
    original.write(&mut bytes).unwrap();
    let config = gt_track_builder::SegmentationConfig::default();
    let direct = gt_loader::load_bytes_with_progress(
        &bytes,
        "navigation.gtd".to_owned(),
        |_, _| {},
        &config,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut database = Database::open_or_create(&directory.path().join("history.h5")).unwrap();
    let meta = gt_history::extract_meta(&bytes).unwrap();
    let reference = database.insert_simple("navigation", &meta, &bytes).unwrap();
    let restored = database.load_full(&reference).unwrap();
    assert_eq!(
        restored.segmentation.unwrap().fix_placement_rule,
        StoredFixPlacementRule::SynthesizedOrHeadinglessNoFix
    );
    assert_eq!(
        NavFile::read(restored.bytes.as_slice())
            .unwrap()
            .nav_points(),
        original.nav_points()
    );
    let reopened = gt_loader::load_bytes_with_progress(
        &restored.bytes,
        "navigation.gtd".to_owned(),
        |_, _| {},
        &config,
    )
    .unwrap();
    assert_eq!(reopened.tracks[0].geometry, direct.tracks[0].geometry);
    let middle = reopened.tracks[0].resolved_position_at(1).unwrap();
    assert_eq!((middle.0.as_degrees(), middle.1.as_degrees()), (10.0, 10.0));
}

#[rstest]
#[case::summaries(NavigationDetail::Summaries)]
#[case::usage(NavigationDetail::UsageIdentities)]
#[case::full(NavigationDetail::FullObservations)]
fn progressive_navigation_facts_and_estimates_survive_history_reopening(
    #[case] detail: NavigationDetail,
) {
    let summary =
        navigation_evidence_fixtures::progressive_navigation_recording(NavigationDetail::Summaries)
            .unwrap();
    let mut summary_bytes = Vec::new();
    summary.write(&mut summary_bytes).unwrap();
    let baseline = gt_loader::load_bytes(&summary_bytes, "summaries.gtd".to_owned()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut database = Database::open_or_create(&directory.path().join("history.h5")).unwrap();
    let original = navigation_evidence_fixtures::progressive_navigation_recording(detail).unwrap();
    let mut bytes = Vec::new();
    original.write(&mut bytes).unwrap();
    let direct = gt_loader::load_bytes(&bytes, "progressive.gtd".to_owned()).unwrap();
    let meta = gt_history::extract_meta(&bytes).unwrap();
    let reference = database
        .insert_simple(&format!("progressive-{detail:?}"), &meta, &bytes)
        .unwrap();
    let restored = database.load_full(&reference).unwrap();
    assert_eq!(
        NavFile::read(restored.bytes.as_slice())
            .unwrap()
            .nav_points(),
        original.nav_points()
    );
    let reopened = gt_loader::load_bytes(&restored.bytes, "progressive.gtd".to_owned()).unwrap();
    let track = &reopened.tracks[0];
    assert_eq!(track.geometry, direct.tracks[0].geometry);
    assert_eq!(
        track.metadata.fix_stats,
        direct.tracks[0].metadata.fix_stats
    );
    let stats = track.metadata.fix_stats.unwrap();
    assert_eq!(stats.time_with_fix, SignedDuration::from_secs(20));
    assert_eq!(stats.time_without_fix, SignedDuration::from_secs(20));
    assert_eq!(stats.time_estimated_only, SignedDuration::from_secs(10));
    assert_eq!(stats.time_unknown, SignedDuration::from_secs(10));
    assert_eq!(stats.fix_loss_count, 1);
    assert_eq!(stats.max_continuous_no_fix, SignedDuration::from_secs(20));
    let navigation_events: Vec<_> = track
        .generated_markers
        .iter()
        .map(|marker| (marker.time, marker.kind.clone()))
        .collect();
    let expected = &baseline.tracks[0];
    assert_eq!(track.geometry, expected.geometry);
    assert_eq!(track.metadata.fix_stats, expected.metadata.fix_stats);
    assert_eq!(
        navigation_events,
        expected
            .generated_markers
            .iter()
            .map(|marker| (marker.time, marker.kind.clone()))
            .collect::<Vec<_>>()
    );
    for (source, (before, after)) in original
        .nav_points()
        .iter()
        .zip(direct.tracks[0].points.iter().zip(track.points.iter()))
    {
        assert_eq!(before.navigation, after.navigation);
        assert_eq!(
            before.satellite_evidence.usage,
            after.satellite_evidence.usage
        );
        assert_eq!(
            before.satellite_evidence.observations,
            after.satellite_evidence.observations
        );
        assert_eq!(before.tpv.position(), after.tpv.position());
        assert_eq!(after.navigation.hdop, Some(0.9));
        assert_eq!(
            after
                .resolved_used_count(SatelliteQueryScope::Global)
                .unwrap()
                .count,
            source.fix.used_count.unwrap()
        );
        assert_eq!(after.navigation.state, before.navigation.state);
        assert_eq!(
            after
                .utilization_evidence(SatelliteQueryScope::Global, 10.0)
                .is_some(),
            detail == NavigationDetail::FullObservations
        );
    }
}

#[rstest]
#[case::navigation("navigation_evidence")]
#[case::host_polling("host_clock")]
fn conformance_recording_retains_facts_and_derived_track_after_history(
    #[case] family: &str,
    #[values("", "_c", "_cpp", "_py")] language_suffix: &str,
) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/gold_dataset")
        .join(format!("{family}{language_suffix}.gtd"));
    if !path.exists() && !language_suffix.is_empty() {
        assert!(
            env::var_os("GEOTRACE_REQUIRE_GOLD_OUTPUTS").is_none(),
            "missing producer output: {}",
            path.display()
        );
        eprintln!("skipping {}: run the gold producers first", path.display());
        return;
    }
    let bytes = fs::read(path).unwrap();
    let original = NavFile::read(bytes.as_slice()).unwrap();
    let direct = gt_loader::load_bytes(&bytes, "feature.gtd".to_owned()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut database = Database::open_or_create(&directory.path().join("history.h5")).unwrap();
    let meta = gt_history::extract_meta(&bytes).unwrap();
    let reference = database.insert_simple(family, &meta, &bytes).unwrap();
    let restored = database.load_full(&reference).unwrap();
    assert_eq!(
        NavFile::read(restored.bytes.as_slice())
            .unwrap()
            .nav_points(),
        original.nav_points()
    );
    let reopened = gt_loader::load_bytes(&restored.bytes, "feature.gtd".to_owned()).unwrap();
    assert_eq!(direct.tracks.len(), reopened.tracks.len());
    for (before, after) in direct.tracks.iter().zip(&reopened.tracks) {
        assert_eq!(before.geometry, after.geometry);
        assert_eq!(before.metadata.fix_stats, after.metadata.fix_stats);
        assert_eq!(
            before
                .generated_markers
                .iter()
                .map(|marker| (marker.time, &marker.kind, marker.lat, marker.lon))
                .collect::<Vec<_>>(),
            after
                .generated_markers
                .iter()
                .map(|marker| (marker.time, &marker.kind, marker.lat, marker.lon))
                .collect::<Vec<_>>()
        );
        for (before, after) in before.points.iter().zip(after.points.iter()) {
            assert_eq!(before.navigation, after.navigation);
            assert_eq!(
                before.satellite_evidence.usage,
                after.satellite_evidence.usage
            );
            assert_eq!(
                before.satellite_evidence.observations,
                after.satellite_evidence.observations
            );
            assert_eq!(before.tpv.position(), after.tpv.position());
        }
    }
    if family == "host_clock" {
        let carrier = &reopened.tracks[0].points[1];
        let source_time = Timestamp::from_second(1_735_689_602).unwrap();
        let usage = &carrier.satellite_evidence.usage[0];
        assert_eq!(usage.metadata.normalized_time.utc(), source_time);
        assert_eq!(usage.metadata.sys_time.unwrap().utc(), source_time);
        assert!(
            (reopened.tracks[0]
                .resolved_position_at(1)
                .unwrap()
                .1
                .as_degrees()
                - 2.0)
                .abs()
                < 1e-10
        );
    }
}

#[rstest]
#[case::original(
    FixPlacementRule::MissingHeading,
    StoredFixPlacementRule::MissingHeading,
    0.5
)]
#[case::previous(
    FixPlacementRule::MissingHeadingAndNothingInFix,
    StoredFixPlacementRule::MissingHeadingAndNothingInFix,
    0.5
)]
#[case::current(
    FixPlacementRule::SynthesizedOrHeadinglessNoFix,
    StoredFixPlacementRule::SynthesizedOrHeadinglessNoFix,
    10.0
)]
fn legacy_headingless_positions_reopen_with_the_selected_placement_rule(
    #[values("1", "2")] version: &str,
    #[case] rule: FixPlacementRule,
    #[case] stored_rule: StoredFixPlacementRule,
    #[case] middle_longitude: f64,
) {
    let mut builder = FileBuilder::new();
    builder.set_attr("geotrace_version", AttrValue::String(version.to_owned()));
    let mut points = builder.create_group("nav_points");
    points
        .create_dataset("time")
        .with_data::<i64>(&[0, 5_000_000, 10_000_000])
        .with_shape(&[3]);
    for (column, values) in [
        ("lat", [0.0, 10.0, 0.0]),
        ("lon", [0.0, 10.0, 1.0]),
        ("heading", [90.0, f64::NAN, 90.0]),
        ("speed_mps", [1.0, 1.0, 1.0]),
    ] {
        points
            .create_dataset(column)
            .with_data::<f64>(&values)
            .with_shape(&[3]);
    }
    builder.add_group(points.finish());
    let mut reports = builder.create_group("sat_reports");
    reports
        .create_dataset("nav_point_idx")
        .with_data::<u64>(&[0, 2])
        .with_shape(&[2]);
    reports
        .create_dataset("time")
        .with_data::<i64>(&[0, 10_000_000])
        .with_shape(&[2]);
    builder.add_group(reports.finish());
    let mut satellites = builder.create_group("tracked_sats");
    satellites
        .create_dataset("sat_report_idx")
        .with_data::<u64>(&[0, 1])
        .with_shape(&[2]);
    satellites
        .create_dataset("constellation")
        .with_data::<u8>(&[0, 0])
        .with_shape(&[2]);
    satellites
        .create_dataset("prn")
        .with_data::<u32>(&[1, 1])
        .with_shape(&[2]);
    satellites
        .create_dataset("in_fix")
        .with_data::<u8>(&[1, 1])
        .with_shape(&[2]);
    for name in ["elevation", "azimuth", "snr"] {
        satellites
            .create_dataset(name)
            .with_data::<f32>(&[f32::NAN; 2])
            .with_shape(&[2]);
    }
    builder.add_group(satellites.finish());
    let bytes = builder.finish().unwrap();
    let config = SegmentationConfig {
        fix_placement_rule: rule,
        ..SegmentationConfig::default()
    };
    let direct =
        gt_loader::load_bytes_with_progress(&bytes, "legacy.gtd".to_owned(), |_, _| {}, &config)
            .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut database = Database::open_or_create(&directory.path().join("history.h5")).unwrap();
    let meta = gt_history::extract_meta(&bytes).unwrap();
    let reference = database
        .insert(
            "legacy",
            &meta,
            &[TrackRange {
                start: 0,
                end: 3,
                state: TrackState::Live,
            }],
            StoredSegmentation {
                fix_placement_rule: stored_rule,
                ..fixtures::default_segmentation()
            },
            &bytes,
        )
        .unwrap();
    let restored = database.load_full(&reference).unwrap();
    assert_eq!(
        restored.segmentation.unwrap().fix_placement_rule,
        stored_rule
    );
    let reopened = gt_loader::load_bytes_with_progress(
        &restored.bytes,
        "legacy.gtd".to_owned(),
        |_, _| {},
        &config,
    )
    .unwrap();
    assert_eq!(direct.tracks[0].geometry, reopened.tracks[0].geometry);
    assert_eq!(
        NavFile::read(restored.bytes.as_slice())
            .unwrap()
            .nav_points(),
        NavFile::read(bytes.as_slice()).unwrap().nav_points()
    );
    assert!(
        reopened.tracks[0]
            .points
            .iter()
            .all(|point| point.navigation.position_provenance.is_none())
    );
    assert!(
        (reopened.tracks[0]
            .resolved_position_at(1)
            .unwrap()
            .1
            .as_degrees()
            - middle_longitude)
            .abs()
            < 1e-10
    );
}

#[test]
fn navigation_only_source_facts_and_inferred_positions_survive_history() {
    let source = navigation_evidence_fixtures::sparse_navigation_recording().unwrap();
    let mut bytes = Vec::new();
    source.write(&mut bytes).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut database = Database::open_or_create(&directory.path().join("history.h5")).unwrap();
    let metadata = gt_history::extract_meta(&bytes).unwrap();
    let reference = database
        .insert_simple("navigation-only", &metadata, &bytes)
        .unwrap();
    let restored = database.load_full(&reference).unwrap();
    let decoded = NavFile::read(restored.bytes.as_slice()).unwrap();
    assert!(source.equals_ignoring_build_provenance(&decoded));
    let direct = gt_loader::load_bytes(&bytes, "navigation_only.gtd".to_owned()).unwrap();
    let reopened =
        gt_loader::load_bytes(&restored.bytes, "navigation_only.gtd".to_owned()).unwrap();
    let direct_track = direct.tracks.first().unwrap();
    let track = reopened.tracks.first().unwrap();
    assert_eq!(track.geometry, direct_track.geometry);
    assert_eq!(track.metadata.fix_stats, direct_track.metadata.fix_stats);
    assert_eq!(track.metadata.invalid_position_count, 0);
    let events = |track: &LoadedTrack| {
        track
            .generated_markers
            .iter()
            .map(|marker| (marker.time, marker.kind.clone(), marker.lat, marker.lon))
            .collect::<Vec<_>>()
    };
    assert_eq!(events(track), events(direct_track));
    for (before, after) in direct_track.points.iter().zip(track.points.iter()) {
        assert_eq!(before.tpv.position(), after.tpv.position());
        assert_eq!(before.navigation, after.navigation);
        assert_eq!(
            before.resolved_navigation_state(),
            after.resolved_navigation_state()
        );
        assert_eq!(
            before.resolved_used_count(SatelliteQueryScope::Global),
            after.resolved_used_count(SatelliteQueryScope::Global)
        );
        assert!(
            after
                .resolved_seen_count(SatelliteQueryScope::Global)
                .is_none()
        );
    }
}

#[rstest]
#[case::insert(false)]
#[case::replacement(true)]
fn boot_clock_readings_and_reference_survive_history_reopening_and_shelving(
    #[case] replacement: bool,
) {
    let start = Timestamp::from_second(1_700_000_000).unwrap();
    let mut recorder = NavFileBuilder::new().open();
    for (index, boot_us) in [Some(0), None, Some(u64::MAX - 1)].into_iter().enumerate() {
        let time = start + SignedDuration::from_secs(index as i64 * 600);
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Host(time))
                .lat(Angle::degrees(55.0))
                .lon(Angle::degrees(12.0))
                .maybe_boot_time(boot_us.map(|value| BootTime::from_micros(value).unwrap()))
                .build(),
        );
    }
    let original = recorder.finish().unwrap();
    let mut bytes = Vec::new();
    original.write(&mut bytes).unwrap();
    let direct = gt_loader::load_bytes(&bytes, "boot.gtd".to_owned()).unwrap();
    assert_eq!(direct.tracks.len(), 3);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("history.h5");
    let reference = {
        let mut database = Database::open_or_create(&path).unwrap();
        let meta = gt_history::extract_meta(&bytes).unwrap();
        let tracks: Vec<_> = (0..3)
            .map(|index| TrackRange {
                start: index,
                end: index + 1,
                state: TrackState::Live,
            })
            .collect();
        let reference = if replacement {
            let previous = make_gtd_bytes(1_000, 4);
            let previous_meta = gt_history::extract_meta(&previous).unwrap();
            let reference = database
                .insert_simple("boot", &previous_meta, &previous)
                .unwrap();
            database
                .replace_recording_in_place(
                    &reference,
                    &meta,
                    &tracks,
                    fixtures::default_segmentation(),
                    &bytes,
                )
                .unwrap();
            reference
        } else {
            database
                .insert(
                    "boot",
                    &meta,
                    &tracks,
                    fixtures::default_segmentation(),
                    &bytes,
                )
                .unwrap()
        };
        database.set_tracks_shelved(&reference, &[0], true).unwrap();
        reference
    };
    let database = Database::open_or_create(&path).unwrap();
    let stored = database.load_full(&reference).unwrap();
    assert_eq!(stored.track_rows()[0].state, TrackState::Shelved);
    let exported = NavFile::read(stored.bytes.as_slice()).unwrap();
    assert_eq!(exported.nav_points(), original.nav_points());
    let reopened = gt_loader::load_bytes(&stored.bytes, "boot.gtd".to_owned()).unwrap();
    let comparisons = |file: &LoadedFile| {
        file.tracks
            .iter()
            .flat_map(|track| track.points.iter())
            .map(|point| point.tpv.system_boot_comparison())
            .collect::<Vec<_>>()
    };
    assert_eq!(comparisons(&reopened), comparisons(&direct));
    assert_ne!(
        reopened.tracks[2].points[0]
            .tpv
            .system_boot_delta()
            .unwrap()
            .as_micros(),
        0
    );
}

#[test]
fn track_table_summary_reads_unordered_timestamps_and_preserves_tombstone_rows() {
    let base = Timestamp::from_second(1_715_351_520).unwrap();
    let offsets_secs = [0_i64, 5, 40, 10, 25, 100];
    let mut recorder = NavFileBuilder::new().open();
    for (index, &offset) in offsets_secs.iter().enumerate() {
        recorder.add_nav_fix(
            NavFix::builder()
                .time(NavFixTime::Receiver(
                    base + SignedDuration::from_secs(offset),
                ))
                .lat(Angle::degrees(51.5 + index as f64 * 0.001))
                .lon(Angle::degrees(-0.1))
                .heading(Angle::degrees(90.0))
                .build(),
        );
    }
    let mut bytes = Vec::new();
    recorder.finish().unwrap().write(&mut bytes).unwrap();
    let meta = gt_history::extract_meta(&bytes).unwrap();
    let tracks = [
        TrackRange {
            start: 0,
            end: 2,
            state: TrackState::Live,
        },
        TrackRange {
            start: 2,
            end: 2,
            state: TrackState::Deleted,
        },
        TrackRange {
            start: 2,
            end: 5,
            state: TrackState::Shelved,
        },
        TrackRange {
            start: 5,
            end: 6,
            state: TrackState::Shelved,
        },
    ];

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("summary.h5");
    let mut db = Database::open_or_create(&path).unwrap();
    let db_ref = db
        .insert(
            "device-a",
            &meta,
            &tracks,
            fixtures::default_segmentation(),
            &bytes,
        )
        .unwrap();

    let access = HistoryAccess::lock();
    let summary = access.read_track_table_summary(&db, &db_ref).unwrap();
    let shelved: Vec<_> = summary.shelved_tracks().collect();
    assert_eq!(shelved.len(), 2);

    assert_eq!(
        shelved[0].key(),
        &StoredTrackKey::new(db_ref.clone(), StoredTrackRowIndex::new(2))
    );
    assert_eq!(shelved[0].row().display_number(), 3);
    assert_eq!(shelved[0].nav_point_count(), 3);
    assert_eq!(
        shelved[0].time_range(),
        StoredTrackTimeRange::Span(
            StoredUtcTimeRange::new(
                base + SignedDuration::from_secs(10),
                base + SignedDuration::from_secs(40),
            )
            .unwrap(),
        )
    );

    assert_eq!(
        shelved[1].key(),
        &StoredTrackKey::new(db_ref.clone(), StoredTrackRowIndex::new(3))
    );
    assert_eq!(shelved[1].row().display_number(), 4);
    assert_eq!(shelved[1].nav_point_count(), 1);
    assert_eq!(
        shelved[1].time_range(),
        StoredTrackTimeRange::Span(
            StoredUtcTimeRange::new(
                base + SignedDuration::from_secs(100),
                base + SignedDuration::from_secs(100),
            )
            .unwrap(),
        )
    );

    db.set_tracks(
        &db_ref,
        &[TrackRange {
            start: 0,
            end: 99,
            state: TrackState::Shelved,
        }],
        fixtures::default_segmentation(),
    )
    .unwrap();
    let err = access
        .read_track_table_summary(&db, &db_ref)
        .expect_err("out-of-bounds stored track range must fail");
    assert!(matches!(
        err,
        DbError::InvalidStoredTrackRange(StoredTrackRangeError::OutOfBounds {
            row,
            start: 0,
            end: 99,
            nav_point_count: 6,
        }) if row == StoredTrackRowIndex::new(0)
    ));
}

#[cfg(feature = "backend-sys")]
#[test_log::test]
fn clean_native_open_or_create_leaves_the_database_file_unchanged() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("geotrace.h5");
    {
        let mut db = Database::open_or_create(&path).expect("create");
        let bytes = make_gtd_bytes(1_000, 5);
        let meta = gt_history::extract_meta(&bytes).expect("meta");
        db.insert_simple("dev", &meta, &bytes).expect("insert");
    }

    let before = fs::read(&path).expect("database bytes before reopen");
    let db = Database::open_or_create(&path).expect("reopen");
    let after = fs::read(&path).expect("database bytes after reopen");

    assert_eq!(after, before);
    assert_eq!(db.list_recordings().expect("list").len(), 1);
}

#[cfg(feature = "backend-sys")]
#[test_log::test]
fn native_database_without_persistent_fsm_opens_through_the_write_probe_without_migrating() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("legacy_native.h5");
    {
        let file = NativeFile::create(&path).expect("create legacy native file");
        file.new_attr::<i64>()
            .create(SCHEMA_VERSION_ATTR)
            .expect("schema attr")
            .write_scalar(&CURRENT_SCHEMA_VERSION)
            .expect("write schema");
        file.create_group("by_identity").expect("by_identity");
        file.create_group("meta").expect("meta");
    }

    let mut db = Database::open_or_create(&path).expect("open via write probe");
    let strategy = NativeFile::open(&path)
        .expect("reopen native")
        .fcpl()
        .expect("fcpl")
        .file_space_strategy();
    assert!(
        !matches!(
            strategy,
            NativeFileSpaceStrategy::FreeSpaceManager { persist: true, .. }
        ),
        "a native-writable file without persistent FSM must not be migrated"
    );

    let bytes = make_gtd_bytes(2_000, 4);
    let meta = gt_history::extract_meta(&bytes).expect("meta");
    db.insert_simple("dev", &meta, &bytes)
        .expect("insert into legacy native database");
    assert_eq!(db.list_recordings().expect("list").len(), 1);
}

#[test_log::test]
fn recording_meta_returns_stored_metadata_and_none_when_missing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("geotrace.h5");
    let mut db = Database::open_or_create(&path).expect("open_or_create");

    let regular_bytes = make_gtd_bytes(1_000_000, 7);
    let regular_meta = gt_history::extract_meta(&regular_bytes).expect("regular meta");
    let regular_ref = db
        .insert_simple("device/with/slashes", &regular_meta, &regular_bytes)
        .expect("insert regular");

    let debug_bytes = make_gtd_bytes(2_000_000, 4);
    let mut debug_meta = gt_history::extract_meta(&debug_bytes).expect("debug meta");
    debug_meta.debug_tag = Some(RecordingDebugTag::TimeRepair);
    let debug_ref = db
        .insert_simple("dev-b", &debug_meta, &debug_bytes)
        .expect("insert debug");

    assert_eq!(
        db.recording_meta(&regular_ref).expect("regular lookup"),
        Some(regular_meta)
    );
    assert_eq!(
        db.recording_meta(&debug_ref).expect("debug lookup"),
        Some(debug_meta)
    );
    assert_eq!(
        db.recording_meta(&DatabaseRef {
            identity: regular_ref.identity.clone(),
            group_name: "missing-group".to_owned(),
        })
        .expect("missing group"),
        None
    );
    assert_eq!(
        db.recording_meta(&DatabaseRef {
            identity: "missing-identity".to_owned(),
            group_name: regular_ref.group_name.clone(),
        })
        .expect("missing identity"),
        None
    );
    assert_eq!(
        db.recording_meta(&DatabaseRef {
            identity: regular_ref.identity.clone(),
            group_name: "invalid/group".to_owned(),
        })
        .expect("invalid group name"),
        None
    );

    let read_only = ReadOnlyDatabase::open_existing_read_only(&path).expect("open read-only");
    assert_eq!(
        read_only
            .recording_meta(&regular_ref)
            .expect("read-only lookup"),
        Some(regular_meta)
    );
}

#[test_log::test]
fn recording_meta_reads_legacy_raw_identity_and_returns_none_for_malformed_recording() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("legacy_meta.h5");
    write_pure_db_with_recording(&path, "auto:legacy.gtd", "2024-01-01T00:00:00Z", 5);
    let malformed = DatabaseRef {
        identity: "auto:legacy.gtd".to_owned(),
        group_name: "malformed".to_owned(),
    };
    {
        let file = File::open_rw(&path).expect("open rw");
        file.root()
            .group("by_identity/auto:legacy.gtd")
            .expect("identity group")
            .create_group(&malformed.group_name)
            .expect("create malformed recording");
        file.commit().expect("commit");
    }

    let db = Database::open_or_create(&path).expect("open_or_create");
    let existing = DatabaseRef {
        identity: "auto:legacy.gtd".to_owned(),
        group_name: "2024-01-01T00:00:00Z".to_owned(),
    };
    let listed = db.list_recordings().expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        db.recording_meta(&existing).expect("legacy lookup"),
        Some(listed[0].meta)
    );
    assert_eq!(
        db.recording_meta(&malformed).expect("malformed lookup"),
        None
    );
}

#[test_log::test]
fn extract_meta_from_path_matches_extract_meta_and_reports_io_and_format_errors() {
    let dir = tempfile::tempdir().expect("temp dir");
    let gtd_path = dir.path().join("sample.gtd");
    let bytes = make_gtd_bytes(1_000_000, 12);
    fs::write(&gtd_path, &bytes).expect("write gtd");

    assert_eq!(
        gt_history::extract_meta_from_path(&gtd_path).expect("extract from path"),
        gt_history::extract_meta(&bytes).expect("extract from bytes")
    );

    let missing_path = dir.path().join("missing.gtd");
    assert!(matches!(
        gt_history::extract_meta_from_path(&missing_path),
        Err(DbError::Io(_))
    ));

    let invalid_path = dir.path().join("invalid.gtd");
    fs::write(&invalid_path, b"not an hdf5 file").expect("write invalid file");
    assert!(matches!(
        gt_history::extract_meta_from_path(&invalid_path),
        Err(DbError::Backend(_))
    ));
}
