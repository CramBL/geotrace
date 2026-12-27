//! Throughput of history database open, listing, single-recording metadata
//! lookup, and on-disk GTD metadata extraction.

use std::path::{Path, PathBuf};
use std::{fs, hint};

use criterion::{Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_history::{
    Database, DatabaseRef, HistoryDatabase as _, ReadOnlyHistoryDatabase as _, RecordingMeta,
    TrackRange, TrackState,
};
use gt_history_types::{GTD_META_DEVICE_ATTR, GTD_META_TITLE_ATTR, GTD_VERSION_ATTR, fixtures};
use hdf5_pure::{AttrValue, FileBuilder};
use tempfile::TempDir;

#[derive(Clone, Copy)]
enum RecordingCount {
    Count100,
    Count20,
}

impl RecordingCount {
    const fn count(self) -> usize {
        match self {
            Self::Count100 => 100,
            Self::Count20 => 20,
        }
    }
}

impl WorkloadAxis for RecordingCount {
    const VARIANTS: &'static [Self] = &[Self::Count20, Self::Count100];

    fn case_label(self) -> &'static str {
        match self {
            Self::Count100 => "100_recordings",
            Self::Count20 => "20_recordings",
        }
    }
}

#[derive(Clone, Copy)]
enum RecordingPoints {
    Large,
    Small,
}

impl RecordingPoints {
    const fn point_count(self) -> usize {
        match self {
            Self::Small => 500,
            Self::Large => 20_000,
        }
    }
}

impl WorkloadAxis for RecordingPoints {
    const VARIANTS: &'static [Self] = &[Self::Small, Self::Large];

    fn case_label(self) -> &'static str {
        match self {
            Self::Small => "500_points",
            Self::Large => "20000_points",
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark fixture serialization fails immediately on error"
)]
fn make_gtd_bytes(start_us: i64, point_count: usize, with_sdk_meta: bool) -> Vec<u8> {
    let times: Vec<i64> = (0..point_count)
        .map(|i| start_us + (i as i64) * 1_000_000)
        .collect();
    let latitudes: Vec<f64> = (0..point_count).map(|i| 48.0 + (i as f64) * 1e-5).collect();
    let longitudes: Vec<f64> = (0..point_count).map(|i| 11.0 + (i as f64) * 1e-5).collect();
    let altitudes: Vec<f64> = (0..point_count)
        .map(|i| 500.0 + (i as f64) * 0.01)
        .collect();
    let shape = [point_count as u64];

    let mut builder = FileBuilder::new();
    builder.set_attr(GTD_VERSION_ATTR, AttrValue::String("2".to_owned()));
    if with_sdk_meta {
        builder.set_attr(GTD_META_TITLE_ATTR, AttrValue::String("Commute".to_owned()));
        builder.set_attr(
            GTD_META_DEVICE_ATTR,
            AttrValue::String("gnss-devkit".to_owned()),
        );
    }
    let mut nav = builder.create_group("nav_points");
    nav.create_dataset("time")
        .with_shape(&shape)
        .with_data::<i64>(&times);
    nav.create_dataset("latitude")
        .with_shape(&shape)
        .with_data::<f64>(&latitudes);
    nav.create_dataset("longitude")
        .with_shape(&shape)
        .with_data::<f64>(&longitudes);
    nav.create_dataset("altitude")
        .with_shape(&shape)
        .with_data::<f64>(&altitudes);
    builder.add_group(nav.finish());
    builder.finish().expect("serialize gtd fixture")
}

struct SeededHistory {
    _dir: TempDir,
    db_path: PathBuf,
    db: Database,
    target_ref: DatabaseRef,
    target_meta: RecordingMeta,
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if history creation fails"
)]
fn seed_history(recording_count: RecordingCount) -> SeededHistory {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_path = dir.path().join(gt_history::FILE_NAME);
    let mut db = Database::open_or_create(&db_path).expect("create history");
    let total = recording_count.count();
    let mut target_ref = None;
    let mut target_meta = None;
    let segmentation = fixtures::default_segmentation();

    for index in 0..total {
        let identity = format!("device-{}", index % IDENTITY_COUNT);
        let start_us = BASE_START_US + (index as i64) * RECORDING_STRIDE_US;
        let bytes = make_gtd_bytes(start_us, HISTORY_RECORDING_POINTS, index % 5 == 0);
        let meta = gt_history::extract_meta(&bytes).expect("extract meta");
        let tracks = [TrackRange {
            start: 0,
            end: meta.nav_point_count,
            state: TrackState::Live,
        }];
        let db_ref = db
            .insert(&identity, &meta, &tracks, segmentation, &bytes)
            .expect("insert recording");
        if index == total / 2 {
            target_ref = Some(db_ref);
            target_meta = Some(meta);
        }
    }

    SeededHistory {
        _dir: dir,
        db_path,
        db,
        target_ref: target_ref.expect("target recording ref"),
        target_meta: target_meta.expect("target recording meta"),
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark lookup fails immediately on database read errors"
)]
fn lookup_recording_meta(db: &Database, target: &DatabaseRef) -> Option<RecordingMeta> {
    db.list_recordings()
        .expect("list recordings")
        .into_iter()
        .find(|entry| &entry.db_ref == target)
        .map(|entry| entry.meta)
}

#[expect(
    clippy::expect_used,
    reason = "benchmark metadata read fails immediately on I/O or format errors"
)]
fn read_meta_from_disk(path: &Path) -> RecordingMeta {
    let bytes = fs::read(path).expect("read gtd file");
    gt_history::extract_meta(&bytes).expect("extract meta")
}

#[expect(
    clippy::expect_used,
    reason = "benchmark open fails immediately on database open errors"
)]
fn bench_open_or_create(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("history_open_or_create");
    for &recording_count in RecordingCount::VARIANTS {
        let seeded = seed_history(recording_count);
        let case = benchmark_case_name!("open_or_create", recording_count);

        let reopened = Database::open_or_create(&seeded.db_path).expect("open_or_create");
        assert_eq!(reopened.path(), seeded.db_path.as_path(), "{case} path");

        group.throughput(Throughput::Elements(recording_count.count() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter(|| {
                Database::open_or_create(hint::black_box(&seeded.db_path)).expect("open_or_create")
            });
        });
    }
    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark listing fails immediately on database read errors"
)]
fn bench_list_recordings(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("history_list_recordings");
    for &recording_count in RecordingCount::VARIANTS {
        let seeded = seed_history(recording_count);
        let case = benchmark_case_name!("list_recordings", recording_count);

        let listed = seeded.db.list_recordings().expect("list_recordings");
        assert_eq!(listed.len(), recording_count.count(), "{case} entry count");

        group.throughput(Throughput::Elements(recording_count.count() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| {
                hint::black_box(&seeded.db)
                    .list_recordings()
                    .expect("list_recordings")
            });
        });
    }
    group.finish();
}

fn bench_recording_meta(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("history_recording_meta");
    for &recording_count in RecordingCount::VARIANTS {
        let seeded = seed_history(recording_count);
        let case = benchmark_case_name!("recording_meta", recording_count);

        let meta = lookup_recording_meta(&seeded.db, &seeded.target_ref);
        assert_eq!(meta, Some(seeded.target_meta), "{case} meta");

        group.throughput(Throughput::Elements(1));
        group.bench_function(&case, |bencher| {
            bencher.iter(|| {
                lookup_recording_meta(
                    hint::black_box(&seeded.db),
                    hint::black_box(&seeded.target_ref),
                )
            });
        });
    }
    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark fixture creation fails immediately on I/O errors"
)]
fn bench_extract_meta_from_disk(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("history_extract_meta_from_disk");
    for &points in RecordingPoints::VARIANTS {
        let dir = tempfile::tempdir().expect("temp dir");
        let gtd_path = dir.path().join("recording.gtd");
        let bytes = make_gtd_bytes(BASE_START_US, points.point_count(), true);
        fs::write(&gtd_path, &bytes).expect("write gtd fixture");
        let case = benchmark_case_name!("extract_meta_from_disk", points);

        let meta = read_meta_from_disk(&gtd_path);
        assert_eq!(
            meta.nav_point_count,
            points.point_count() as u64,
            "{case} nav point count"
        );
        assert_eq!(meta.gtd_size_bytes, bytes.len() as u64, "{case} size");

        group.throughput(Throughput::Bytes(bytes.len() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter(|| read_meta_from_disk(hint::black_box(&gtd_path)));
        });
    }
    group.finish();
}

const IDENTITY_COUNT: usize = 4;
const BASE_START_US: i64 = 1_700_000_000_000_000;
const RECORDING_STRIDE_US: i64 = 3_600_000_000;
const HISTORY_RECORDING_POINTS: usize = 32;

benchmark_entry_point!(
    bench_open_or_create,
    bench_list_recordings,
    bench_recording_meta,
    bench_extract_meta_from_disk,
);
