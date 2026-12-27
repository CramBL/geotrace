//! Throughput of HDF5 archive pruning, column slice reads, day index lookup,
//! and clean archive startup opens.

use std::fs;
use std::hint;
use std::path::{Path, PathBuf};

use criterion::{BatchSize, Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_hdf5_archive::day_index::{self, DayIndex, RowPlacement};
use gt_hdf5_archive::prune::{
    ArchiveLayout, DeclinedRecovery, ExtentColumns, InterruptedDelete, PruneProgressSink, RowLevel,
};
use gt_hdf5_archive::{
    ArchiveError, ArchiveFile, ArchiveFileBeingOpened, Column, ColumnFormat, OpenArchive,
    ReadOnlyDayArchive, WritableDayArchive, attributes, dates, test_util,
};
use hdf5::File;
use hdf5::types::VarLenUnicode;
use jiff::Timestamp;
use jiff::civil::Date;
use tempfile::TempDir;

#[derive(Clone, Copy)]
enum ArchiveShape {
    Flat,
    Nested,
}

impl WorkloadAxis for ArchiveShape {
    const VARIANTS: &'static [Self] = &[Self::Flat, Self::Nested];

    fn case_label(self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Nested => "nested",
        }
    }
}

#[derive(Clone, Copy)]
enum RetentionPattern {
    Contiguous,
    Scattered,
}

impl WorkloadAxis for RetentionPattern {
    const VARIANTS: &'static [Self] = &[Self::Contiguous, Self::Scattered];

    fn case_label(self) -> &'static str {
        match self {
            Self::Contiguous => "contiguous",
            Self::Scattered => "scattered",
        }
    }
}

#[derive(Clone, Copy)]
enum SliceRows {
    Rows1000,
    Rows200000,
    Rows50000,
}

impl SliceRows {
    const fn count(self) -> usize {
        match self {
            Self::Rows1000 => 1_000,
            Self::Rows50000 => 50_000,
            Self::Rows200000 => 200_000,
        }
    }
}

impl WorkloadAxis for SliceRows {
    const VARIANTS: &'static [Self] = &[Self::Rows1000, Self::Rows50000, Self::Rows200000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Rows1000 => "1000_rows",
            Self::Rows50000 => "50000_rows",
            Self::Rows200000 => "200000_rows",
        }
    }
}

#[derive(Clone, Copy)]
enum IndexedDays {
    Days1825,
    Days30,
    Days365,
}

impl IndexedDays {
    const fn count(self) -> usize {
        match self {
            Self::Days30 => 30,
            Self::Days365 => 365,
            Self::Days1825 => 1_825,
        }
    }
}

impl WorkloadAxis for IndexedDays {
    const VARIANTS: &'static [Self] = &[Self::Days30, Self::Days365, Self::Days1825];

    fn case_label(self) -> &'static str {
        match self {
            Self::Days30 => "30_days",
            Self::Days365 => "365_days",
            Self::Days1825 => "1825_days",
        }
    }
}

#[derive(Clone, Copy)]
enum OpenMode {
    ReadOnly,
    Writable,
}

impl WorkloadAxis for OpenMode {
    const VARIANTS: &'static [Self] = &[Self::ReadOnly, Self::Writable];

    fn case_label(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Writable => "writable",
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum BenchArchiveError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error(transparent)]
    DeclinedRecovery(#[from] DeclinedRecovery),
    #[error(transparent)]
    Hdf5(#[from] hdf5::Error),
}

struct BenchReadOnlyArchive {
    archive: ArchiveFile,
}

impl ReadOnlyDayArchive for BenchReadOnlyArchive {
    type Error = BenchArchiveError;

    const SCHEMA_VERSION_ATTR: &'static str = SCHEMA_VERSION_ATTR;
    const CURRENT_SCHEMA_VERSION: i64 = CURRENT_SCHEMA_VERSION;
    const FILE_NAME: &'static str = "bench.h5";

    fn from_archive_file(archive: ArchiveFileBeingOpened) -> Self {
        Self {
            archive: archive.into_archive_file(),
        }
    }

    fn interrupted_delete_in(
        file: &OpenArchive<'_>,
    ) -> Result<Option<InterruptedDelete>, Self::Error> {
        let rows = file.group(ROWS_GROUP)?;
        let levels = [RowLevel {
            group: &rows,
            columns: &FLAT_ROW_COLUMNS,
            extent: None,
        }];
        let layout = ArchiveLayout {
            parent: file,
            index_name: DAYS_GROUP,
            day_columns: &[],
            levels: &levels,
        };
        Ok(layout.interrupted_delete()?)
    }
}

struct BenchWritableArchive {
    inner: BenchReadOnlyArchive,
}

impl WritableDayArchive for BenchWritableArchive {
    type Error = BenchArchiveError;

    type ReadOnly = BenchReadOnlyArchive;

    fn from_archive_file(archive: ArchiveFileBeingOpened) -> Self {
        Self {
            inner: BenchReadOnlyArchive::from_archive_file(archive),
        }
    }

    fn create_with_empty_columns(archive: &mut ArchiveFileBeingOpened) -> Result<(), Self::Error> {
        let file = archive.archive_file_mut().create()?;
        attributes::write_i64(&file, SCHEMA_VERSION_ATTR, CURRENT_SCHEMA_VERSION)?;
        let days = file.create_group(DAYS_GROUP)?;
        DayIndex::create_columns(&days, DAY_FORMAT)?;
        let rows = file.create_group(ROWS_GROUP)?;
        Column::create::<u64>(&rows, VALUE_COLUMN, DATA_FORMAT)?;
        Column::create::<u32>(&rows, AUX_COLUMN, DATA_FORMAT)?;
        Ok(())
    }

    fn recover_interrupted_delete(archive: &mut ArchiveFileBeingOpened) -> Result<(), Self::Error> {
        let file = archive.archive_file_mut().open_read_write()?;
        let rows = file.group(ROWS_GROUP)?;
        let levels = [RowLevel {
            group: &rows,
            columns: &FLAT_ROW_COLUMNS,
            extent: None,
        }];
        let layout = ArchiveLayout {
            parent: &file,
            index_name: DAYS_GROUP,
            day_columns: &[],
            levels: &levels,
        };
        layout.recover_interrupted_delete(BENCH_ARCHIVE_NAME)?;
        Ok(())
    }

    fn has_unindexed_rows(file: &OpenArchive<'_>) -> Result<bool, Self::Error> {
        let days = file.group(DAYS_GROUP)?;
        let rows = file.group(ROWS_GROUP)?;
        Ok(
            DayIndex::new(&days).has_unindexed_rows(
                &rows,
                &FLAT_ROW_COLUMNS,
                BENCH_ARCHIVE_NAME,
            )?,
        )
    }

    fn drop_unindexed_rows(archive: &mut ArchiveFileBeingOpened) -> Result<(), Self::Error> {
        let file = archive.archive_file_mut().open_read_write()?;
        let days = file.group(DAYS_GROUP)?;
        let rows = file.group(ROWS_GROUP)?;
        DayIndex::new(&days).drop_unindexed_rows(&rows, &FLAT_ROW_COLUMNS, BENCH_ARCHIVE_NAME)?;
        Ok(())
    }

    fn delete_days_before(
        &self,
        _cutoff: Date,
        _report: PruneProgressSink<'_>,
    ) -> Result<usize, Self::Error> {
        Ok(0)
    }

    fn delete_all_days(&self, _report: PruneProgressSink<'_>) -> Result<usize, Self::Error> {
        Ok(0)
    }
}

fn day_insertion_order(pattern: RetentionPattern) -> Vec<i64> {
    match pattern {
        RetentionPattern::Contiguous => (0..PRUNE_TOTAL_DAYS as i64).collect(),
        RetentionPattern::Scattered => {
            let mut order = Vec::with_capacity(PRUNE_TOTAL_DAYS);
            for offset in 0..PRUNE_DELETED_DAYS as i64 {
                order.push(offset);
                order.push(PRUNE_DELETED_DAYS as i64 + offset);
            }
            for offset in (2 * PRUNE_DELETED_DAYS as i64)..PRUNE_TOTAL_DAYS as i64 {
                order.push(offset);
            }
            order
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if archive fixture creation fails"
)]
fn build_prune_template(
    dir: &Path,
    shape: ArchiveShape,
    pattern: RetentionPattern,
) -> (PathBuf, usize) {
    let path = dir.join(format!(
        "template_{}_{}.h5",
        shape.case_label(),
        pattern.case_label()
    ));
    let mut archive = ArchiveFile::new(&path);
    let file = archive.create().expect("create template archive");
    let days = file.create_group(DAYS_GROUP).expect("days group");
    DayIndex::create_columns(&days, DAY_FORMAT).expect("day index");

    let order = day_insertion_order(pattern);
    let surviving_elements = match shape {
        ArchiveShape::Flat => {
            let rows = file.create_group(ROWS_GROUP).expect("rows group");
            Column::create::<u64>(&rows, VALUE_COLUMN, DATA_FORMAT).expect("value column");
            Column::create::<u32>(&rows, AUX_COLUMN, DATA_FORMAT).expect("aux column");

            let mut offset = 0_u64;
            for day_offset in order {
                let day = test_util::day(day_offset);
                let values = test_util::values_of(day, FLAT_ROWS_PER_DAY);
                let aux: Vec<u32> = values.iter().map(|&v| v as u32).collect();
                Column::new(&rows, VALUE_COLUMN)
                    .append(&values)
                    .expect("append values");
                Column::new(&rows, AUX_COLUMN)
                    .append(&aux)
                    .expect("append aux");
                DayIndex::new(&days)
                    .insert_or_replace(
                        day,
                        RowPlacement {
                            offset,
                            rows: FLAT_ROWS_PER_DAY as u32,
                        },
                        Timestamp::UNIX_EPOCH,
                        BENCH_HOST,
                    )
                    .expect("index day");
                offset += FLAT_ROWS_PER_DAY as u64;
            }
            (PRUNE_TOTAL_DAYS - PRUNE_DELETED_DAYS) * FLAT_ROWS_PER_DAY
        }
        ArchiveShape::Nested => {
            let maps = file.create_group(MAPS_GROUP).expect("maps group");
            Column::create::<i64>(&maps, MAP_EPOCH_COLUMN, MAP_FORMAT).expect("epoch column");
            Column::create::<u64>(&maps, MAP_VALUE_OFFSET_COLUMN, MAP_FORMAT)
                .expect("offset column");
            Column::create::<u64>(&maps, MAP_VALUE_COUNT_COLUMN, MAP_FORMAT).expect("count column");

            let values = file.create_group(VALUES_GROUP).expect("values group");
            Column::create::<f64>(&values, TECU_COLUMN, DATA_FORMAT).expect("tecu column");
            Column::create::<u8>(&values, PRESENCE_COLUMN, DATA_FORMAT).expect("presence column");

            let mut next_map = 0_u64;
            let mut next_value = 0_u64;
            let presence = vec![1_u8; NESTED_VALUES_PER_MAP * NESTED_MAPS_PER_DAY];
            for day_offset in order {
                let day = test_util::day(day_offset);
                let epoch_day = dates::epoch_days_from_date(day).expect("epoch days");
                let mut epochs = Vec::with_capacity(NESTED_MAPS_PER_DAY);
                let mut offsets = Vec::with_capacity(NESTED_MAPS_PER_DAY);
                let mut counts = Vec::with_capacity(NESTED_MAPS_PER_DAY);
                let mut tecu = Vec::with_capacity(NESTED_MAPS_PER_DAY * NESTED_VALUES_PER_MAP);
                for map in 0..NESTED_MAPS_PER_DAY {
                    epochs.push(
                        i64::from(epoch_day) * SECONDS_PER_DAY + (map as i64) * SECONDS_PER_HOUR,
                    );
                    offsets.push(next_value);
                    counts.push(NESTED_VALUES_PER_MAP as u64);
                    next_value += NESTED_VALUES_PER_MAP as u64;
                    for node in 0..NESTED_VALUES_PER_MAP {
                        tecu.push(f64::from(epoch_day) + (map as f64) * 0.1 + (node as f64) * 0.01);
                    }
                }
                Column::new(&values, TECU_COLUMN)
                    .append(&tecu)
                    .expect("append tecu");
                Column::new(&values, PRESENCE_COLUMN)
                    .append(&presence)
                    .expect("append presence");
                Column::new(&maps, MAP_EPOCH_COLUMN)
                    .append(&epochs)
                    .expect("append epochs");
                Column::new(&maps, MAP_VALUE_OFFSET_COLUMN)
                    .append(&offsets)
                    .expect("append value offsets");
                Column::new(&maps, MAP_VALUE_COUNT_COLUMN)
                    .append(&counts)
                    .expect("append value counts");
                DayIndex::new(&days)
                    .insert_or_replace(
                        day,
                        RowPlacement {
                            offset: next_map,
                            rows: NESTED_MAPS_PER_DAY as u32,
                        },
                        Timestamp::UNIX_EPOCH,
                        BENCH_HOST,
                    )
                    .expect("index day");
                next_map += NESTED_MAPS_PER_DAY as u64;
            }
            (PRUNE_TOTAL_DAYS - PRUNE_DELETED_DAYS) * NESTED_MAPS_PER_DAY * NESTED_VALUES_PER_MAP
        }
    };

    drop(file);
    (path, surviving_elements)
}

fn run_prune(file: &File, shape: ArchiveShape, cutoff: Date) -> Result<usize, ArchiveError> {
    match shape {
        ArchiveShape::Flat => {
            let rows = file.group(ROWS_GROUP)?;
            let levels = [RowLevel {
                group: &rows,
                columns: &FLAT_ROW_COLUMNS,
                extent: None,
            }];
            ArchiveLayout {
                parent: file,
                index_name: DAYS_GROUP,
                day_columns: &[],
                levels: &levels,
            }
            .delete_days_before(cutoff, None)
        }
        ArchiveShape::Nested => {
            let maps = file.group(MAPS_GROUP)?;
            let values = file.group(VALUES_GROUP)?;
            let levels = [
                RowLevel {
                    group: &maps,
                    columns: &[MAP_EPOCH_COLUMN],
                    extent: Some(ExtentColumns {
                        offset: MAP_VALUE_OFFSET_COLUMN,
                        count: MAP_VALUE_COUNT_COLUMN,
                    }),
                },
                RowLevel {
                    group: &values,
                    columns: &NESTED_VALUE_COLUMNS,
                    extent: None,
                },
            ];
            ArchiveLayout {
                parent: file,
                index_name: DAYS_GROUP,
                day_columns: &[],
                levels: &levels,
            }
            .delete_days_before(cutoff, None)
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies pruned archive contents"
)]
fn assert_pruned_archive(
    case: &str,
    template: &Path,
    work_path: &Path,
    shape: ArchiveShape,
    cutoff: Date,
    expected_rows: usize,
) {
    fs::copy(template, work_path).expect("copy template");
    let file = File::open_rw(work_path).expect("open work archive");
    let removed = run_prune(&file, shape, cutoff).expect("prune succeeds");
    assert_eq!(removed, PRUNE_DELETED_DAYS, "{case} removed days");

    let days = file.group(DAYS_GROUP).expect("days group");
    let entries = DayIndex::new(&days).entries().expect("entries");
    assert_eq!(
        entries.len(),
        PRUNE_TOTAL_DAYS - PRUNE_DELETED_DAYS,
        "{case} surviving days"
    );
    let kept_day = test_util::day(PRUNE_DELETED_DAYS as i64);
    let extent = DayIndex::new(&days)
        .extent_of(kept_day)
        .expect("extent")
        .expect("kept day exists");
    match shape {
        ArchiveShape::Flat => {
            let rows = file.group(ROWS_GROUP).expect("rows group");
            assert_eq!(
                Column::new(&rows, VALUE_COLUMN).rows().expect("row count"),
                expected_rows,
                "{case} total surviving rows"
            );
            let values: Vec<u64> = Column::new(&rows, VALUE_COLUMN)
                .read_slice(extent)
                .expect("read kept day");
            assert_eq!(
                values,
                test_util::values_of(kept_day, FLAT_ROWS_PER_DAY),
                "{case} kept day values"
            );
        }
        ArchiveShape::Nested => {
            let maps = file.group(MAPS_GROUP).expect("maps group");
            let values = file.group(VALUES_GROUP).expect("values group");
            assert_eq!(
                Column::new(&values, TECU_COLUMN)
                    .rows()
                    .expect("value count"),
                expected_rows,
                "{case} total surviving values"
            );
            let offsets: Vec<u64> = Column::new(&maps, MAP_VALUE_OFFSET_COLUMN)
                .read_slice(extent.clone())
                .expect("offsets");
            let counts: Vec<u64> = Column::new(&maps, MAP_VALUE_COUNT_COLUMN)
                .read_slice(extent)
                .expect("counts");
            assert_eq!(offsets.len(), NESTED_MAPS_PER_DAY, "{case} map count");
            let first_offset = usize::try_from(*offsets.first().expect("first offset"))
                .expect("offset fits usize");
            let first_count =
                usize::try_from(*counts.first().expect("first count")).expect("count fits usize");
            let slice: Vec<f64> = Column::new(&values, TECU_COLUMN)
                .read_slice(first_offset..first_offset + first_count)
                .expect("read first map values");
            let expected_day = f64::from(dates::epoch_days_from_date(kept_day).expect("epoch"));
            assert_eq!(slice.len(), NESTED_VALUES_PER_MAP, "{case} first map len");
            assert_eq!(slice.first().copied(), Some(expected_day), "{case} value 0");
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if HDF5 archive setup fails"
)]
fn bench_prune(criterion: &mut Criterion) {
    let dir = TempDir::new().expect("temp dir");
    let work_path = dir.path().join("work.h5");
    let cutoff = test_util::day(PRUNE_DELETED_DAYS as i64);

    let mut group = criterion.benchmark_group("archive_prune");
    group.sample_size(PRUNE_SAMPLE_SIZE);

    for &shape in ArchiveShape::VARIANTS {
        for &pattern in RetentionPattern::VARIANTS {
            let (template_path, surviving_elements) =
                build_prune_template(dir.path(), shape, pattern);
            let case = benchmark_case_name!("prune", shape, pattern);
            assert_pruned_archive(
                &case,
                &template_path,
                &work_path,
                shape,
                cutoff,
                surviving_elements,
            );

            group.throughput(Throughput::Elements(surviving_elements as u64));
            group.bench_function(&case, |bencher| {
                bencher.iter_batched(
                    || {
                        fs::copy(&template_path, &work_path).expect("copy template");
                        File::open_rw(&work_path).expect("open work archive")
                    },
                    |file| {
                        let removed =
                            run_prune(&file, shape, hint::black_box(cutoff)).expect("prune");
                        (file, removed)
                    },
                    BatchSize::PerIteration,
                );
            });
        }
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if HDF5 fixture creation fails"
)]
fn bench_column_read_slice(criterion: &mut Criterion) {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("column.h5");
    let total_rows = SliceRows::Rows200000.count();
    let expected = test_util::values_of(test_util::day(0), total_rows);

    {
        let mut archive = ArchiveFile::new(&path);
        let file = archive.create().expect("create archive");
        let rows = file.create_group(ROWS_GROUP).expect("rows group");
        Column::create::<u64>(&rows, VALUE_COLUMN, DATA_FORMAT).expect("value column");
        Column::new(&rows, VALUE_COLUMN)
            .append(&expected)
            .expect("append rows");
    }

    let file = File::open(&path).expect("open archive");
    let rows_group = file.group(ROWS_GROUP).expect("rows group");
    let column = Column::new(&rows_group, VALUE_COLUMN);

    let mut group = criterion.benchmark_group("column_read_slice");
    for &slice_rows in SliceRows::VARIANTS {
        let count = slice_rows.count();
        let start = (total_rows - count) / 2;
        let range = start..start + count;
        let case = benchmark_case_name!("read_slice", slice_rows);
        let actual: Vec<u64> = column.read_slice(range.clone()).expect("read slice");
        assert_eq!(
            Some(actual.as_slice()),
            expected.get(range.clone()),
            "{case} values"
        );

        group.throughput(Throughput::Elements(count as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| {
                column
                    .read_slice::<u64>(hint::black_box(range.clone()))
                    .expect("read slice")
            });
        });
    }
    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if HDF5 fixture creation fails"
)]
fn bench_day_index_extent_of(criterion: &mut Criterion) {
    let dir = TempDir::new().expect("temp dir");
    let mut group = criterion.benchmark_group("day_index_extent_of");

    for &indexed_days in IndexedDays::VARIANTS {
        let day_count = indexed_days.count();
        let path = dir.path().join(format!("index_{day_count}.h5"));
        {
            let mut archive = ArchiveFile::new(&path);
            let file = archive.create().expect("create archive");
            let days = file.create_group(DAYS_GROUP).expect("days group");
            DayIndex::create_columns(&days, DAY_FORMAT).expect("day index");

            let epoch_days: Vec<i32> = (0..day_count as i64)
                .map(|offset| dates::epoch_days_from_date(test_util::day(offset)).expect("day"))
                .collect();
            let offsets: Vec<u64> = (0..day_count as u64)
                .map(|row| row * INDEX_ROWS_PER_DAY as u64)
                .collect();
            let counts: Vec<u32> = vec![INDEX_ROWS_PER_DAY as u32; day_count];
            let fetched: Vec<i64> = vec![0_i64; day_count];
            let hosts: Vec<VarLenUnicode> = (0..day_count)
                .map(|_| BENCH_HOST.parse().expect("host"))
                .collect();

            Column::new(&days, day_index::DAY)
                .append(&epoch_days)
                .expect("days");
            Column::new(&days, day_index::OFFSET)
                .append(&offsets)
                .expect("offsets");
            Column::new(&days, day_index::COUNT)
                .append(&counts)
                .expect("counts");
            Column::new(&days, day_index::FETCHED_AT)
                .append(&fetched)
                .expect("fetched");
            Column::new(&days, day_index::HOST)
                .append(&hosts)
                .expect("hosts");
        }

        let file = File::open(&path).expect("open archive");
        let days_group = file.group(DAYS_GROUP).expect("days group");
        let index = DayIndex::new(&days_group);
        let target_row = day_count / 2;
        let target_day = test_util::day(target_row as i64);
        let expected = Some(
            target_row * INDEX_ROWS_PER_DAY..target_row * INDEX_ROWS_PER_DAY + INDEX_ROWS_PER_DAY,
        );
        let case = benchmark_case_name!("extent_of", indexed_days);
        assert_eq!(
            index.extent_of(target_day).expect("extent"),
            expected,
            "{case} extent"
        );

        group.throughput(Throughput::Elements(1));
        group.bench_function(&case, |bencher| {
            bencher.iter(|| {
                index
                    .extent_of(hint::black_box(target_day))
                    .expect("extent")
            });
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if HDF5 fixture creation fails"
)]
fn bench_clean_startup_open(criterion: &mut Criterion) {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join(BenchReadOnlyArchive::FILE_NAME);
    {
        let archive = BenchWritableArchive::open_or_create(&path).expect("create archive");
        let mut file_handle = archive.inner.archive;
        let file = file_handle.open_read_write().expect("open rw");
        let days = file.group(DAYS_GROUP).expect("days");
        let rows = file.group(ROWS_GROUP).expect("rows");
        let mut offset = 0_u64;
        for day_offset in 0..STARTUP_DAYS {
            let day = test_util::day(day_offset as i64);
            let values = test_util::values_of(day, STARTUP_ROWS_PER_DAY);
            let aux = vec![day_offset as u32; STARTUP_ROWS_PER_DAY];
            Column::new(&rows, VALUE_COLUMN)
                .append(&values)
                .expect("values");
            Column::new(&rows, AUX_COLUMN).append(&aux).expect("aux");
            DayIndex::new(&days)
                .insert_or_replace(
                    day,
                    RowPlacement {
                        offset,
                        rows: STARTUP_ROWS_PER_DAY as u32,
                    },
                    Timestamp::UNIX_EPOCH,
                    BENCH_HOST,
                )
                .expect("index");
            offset += STARTUP_ROWS_PER_DAY as u64;
        }
    }

    let mut group = criterion.benchmark_group("day_archive_open");
    for &mode in OpenMode::VARIANTS {
        let case = benchmark_case_name!("clean_startup", mode);
        match mode {
            OpenMode::ReadOnly => {
                let mut opened =
                    BenchReadOnlyArchive::open_existing_read_only(&path).expect("open ro");
                let file = opened.archive.open_read_only().expect("read");
                let days = file.group(DAYS_GROUP).expect("days");
                assert_eq!(
                    DayIndex::new(&days).entries().expect("entries").len(),
                    STARTUP_DAYS,
                    "{case} days"
                );
            }
            OpenMode::Writable => {
                let mut opened = BenchWritableArchive::open_or_create(&path).expect("open rw");
                let file = opened.inner.archive.open_read_only().expect("read");
                let days = file.group(DAYS_GROUP).expect("days");
                assert_eq!(
                    DayIndex::new(&days).entries().expect("entries").len(),
                    STARTUP_DAYS,
                    "{case} days"
                );
            }
        }

        group.throughput(Throughput::Elements(1));
        group.bench_function(&case, |bencher| match mode {
            OpenMode::ReadOnly => {
                bencher.iter(|| {
                    BenchReadOnlyArchive::open_existing_read_only(hint::black_box(&path))
                        .expect("open ro")
                });
            }
            OpenMode::Writable => {
                bencher.iter(|| {
                    BenchWritableArchive::open_or_create(hint::black_box(&path)).expect("open rw")
                });
            }
        });
    }
    group.finish();
}

const DAY_FORMAT: ColumnFormat = ColumnFormat {
    chunk_rows: 1_024,
    deflate_level: 6,
};

const MAP_FORMAT: ColumnFormat = ColumnFormat {
    chunk_rows: 1_024,
    deflate_level: 6,
};

const DATA_FORMAT: ColumnFormat = ColumnFormat {
    chunk_rows: 16_384,
    deflate_level: 6,
};

const DAYS_GROUP: &str = "days";
const ROWS_GROUP: &str = "rows";
const VALUE_COLUMN: &str = "value";
const AUX_COLUMN: &str = "aux";
const FLAT_ROW_COLUMNS: [&str; 2] = [VALUE_COLUMN, AUX_COLUMN];

const MAPS_GROUP: &str = "maps";
const VALUES_GROUP: &str = "values";
const MAP_EPOCH_COLUMN: &str = "epoch";
const MAP_VALUE_OFFSET_COLUMN: &str = "value_offset";
const MAP_VALUE_COUNT_COLUMN: &str = "value_count";
const TECU_COLUMN: &str = "tecu";
const PRESENCE_COLUMN: &str = "presence";
const NESTED_VALUE_COLUMNS: [&str; 2] = [TECU_COLUMN, PRESENCE_COLUMN];

const SCHEMA_VERSION_ATTR: &str = "schema_version";
const CURRENT_SCHEMA_VERSION: i64 = 1;
const BENCH_ARCHIVE_NAME: &str = "bench archive";
const BENCH_HOST: &str = "https://example.invalid";

const PRUNE_SAMPLE_SIZE: usize = 15;
const PRUNE_TOTAL_DAYS: usize = 60;
const PRUNE_DELETED_DAYS: usize = 10;
const FLAT_ROWS_PER_DAY: usize = 1_000;
const NESTED_MAPS_PER_DAY: usize = 25;
const NESTED_VALUES_PER_MAP: usize = 256;
const INDEX_ROWS_PER_DAY: usize = 100;
const STARTUP_DAYS: usize = 30;
const STARTUP_ROWS_PER_DAY: usize = 128;
const SECONDS_PER_DAY: i64 = 86_400;
const SECONDS_PER_HOUR: i64 = 3_600;

benchmark_entry_point!(
    bench_prune,
    bench_column_read_slice,
    bench_day_index_extent_of,
    bench_clean_startup_open
);
