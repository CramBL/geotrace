//! The column primitives, against a real HDF5 file in a temp directory.

use std::collections::BTreeSet;

use gt_hdf5_archive::day_index::{self, DayIndex, RowPlacement};
use gt_hdf5_archive::{Column, ColumnFormat, attributes, dates};
use hdf5::{File, Group};
use jiff::civil::Date;
use jiff::{Span, Timestamp};
use rstest::rstest;
use tempfile::TempDir;

fn archive() -> Result<(TempDir, File), String> {
    let dir = tempfile::tempdir().map_err(|err| format!("temp dir: {err}"))?;
    let file =
        File::create(dir.path().join("archive.h5")).map_err(|err| format!("create: {err}"))?;
    Ok((dir, file))
}

fn value_column(file: &File) -> Result<Group, String> {
    let group = file
        .create_group("data")
        .map_err(|err| format!("group: {err}"))?;
    Column::create::<u32>(&group, VALUES, FORMAT).map_err(|err| format!("column: {err}"))?;
    Ok(group)
}

fn day_index(file: &File) -> Result<Group, String> {
    let group = file
        .create_group("days")
        .map_err(|err| format!("group: {err}"))?;
    DayIndex::create_columns(&group, FORMAT).map_err(|err| format!("day index: {err}"))?;
    Ok(group)
}

fn day(offset: i64) -> Date {
    Span::new()
        .try_days(offset)
        .and_then(|span| Date::constant(2026, 8, 16).checked_add(span))
        .unwrap_or(Date::constant(2026, 8, 16))
}

#[test]
fn a_column_holds_everything_appended_to_it() {
    let (_dir, file) = archive().unwrap();
    let group = value_column(&file).unwrap();
    let column = Column::new(&group, VALUES);

    column.append(&[1_u32, 2, 3]).expect("first append");
    column.append(&[4_u32]).expect("second append");
    column.append(&[0_u32; 0]).expect("empty append");

    assert_eq!(column.rows().expect("rows"), 4);
    assert_eq!(column.read::<u32>().expect("read"), [1, 2, 3, 4]);
    assert_eq!(
        column.read_slice::<u32>(0..4).expect("full slice"),
        [1, 2, 3, 4]
    );
    assert_eq!(column.read_slice::<u32>(1..3).expect("slice"), [2, 3]);
    assert_eq!(column.read_slice::<u32>(2..2).expect("empty slice"), []);
}

/// HDF5 returns fewer values than requested for an out-of-range slice, which
/// would silently shorten a day.
#[test]
fn reading_past_the_end_of_a_column_is_rejected() {
    let (_dir, file) = archive().unwrap();
    let group = value_column(&file).unwrap();
    let column = Column::new(&group, VALUES);
    column.append(&[1_u32, 2]).expect("append");

    let err = column.read_slice::<u32>(1..3).expect_err("past the end");
    assert_eq!(
        err.to_string(),
        "archive is inconsistent: values holds 2 rows, requested 1..3"
    );
}

#[test]
fn an_open_column_reads_scattered_rows_in_order_and_rejects_out_of_range_indices() {
    let (_dir, file) = archive().unwrap();
    let group = value_column(&file).unwrap();
    let column = Column::new(&group, VALUES);
    column.append(&[10_u32, 20, 30, 40, 50]).expect("append");

    let open = column.open().expect("open column");
    assert_eq!(open.rows(), 5);
    assert_eq!(
        open.read_rows::<u32>(&[]).expect("empty"),
        Vec::<u32>::new()
    );
    assert_eq!(open.read_rows::<u32>(&[2]).expect("single"), [30]);
    assert_eq!(
        open.read_rows::<u32>(&[4, 0, 2]).expect("scattered"),
        [50, 10, 30]
    );
    assert_eq!(open.read_slice::<u32>(1..4).expect("slice"), [20, 30, 40]);

    let err = open.read_rows::<u32>(&[1, 5]).expect_err("out of range");
    assert_eq!(
        err.to_string(),
        "archive is inconsistent: values holds 5 rows, requested row 5"
    );
}

#[test]
fn a_row_written_again_replaces_what_it_held() {
    let (_dir, file) = archive().unwrap();
    let group = value_column(&file).unwrap();
    let column = Column::new(&group, VALUES);
    column.append(&[1_u32, 2, 3]).expect("append");

    column.write_row(1, 9_u32).expect("write row");
    assert_eq!(column.read::<u32>().expect("read"), [1, 9, 3]);
}

#[test]
fn an_attribute_reads_back_and_an_absent_one_is_none() {
    let (_dir, file) = archive().unwrap();
    assert_eq!(attributes::read_i64(&file, "schema_version"), None);

    attributes::write_i64(&file, "schema_version", 3).expect("write");
    assert_eq!(attributes::read_i64(&file, "schema_version"), Some(3));
}

#[test]
fn a_day_is_indexed_with_its_extent_and_provenance() {
    let (_dir, file) = archive().unwrap();
    let group = day_index(&file).unwrap();
    let index = DayIndex::new(&group);
    let fetched_at = Timestamp::UNIX_EPOCH;

    index
        .insert_or_replace(
            day(0),
            RowPlacement { offset: 0, rows: 3 },
            fetched_at,
            HOST,
        )
        .expect("insert");

    assert_eq!(index.row_of(day(0)).expect("row"), Some(0));
    assert_eq!(index.extent_of(day(0)).expect("extent"), Some(0..3));
    assert_eq!(index.extent_of(day(1)).expect("extent"), None);
    let entries = index.entries().expect("entries");
    assert_eq!(entries.len(), 1);
    let entry = entries.first().expect("one entry");
    assert_eq!(entry.day, day(0));
    assert_eq!(entry.rows, 3);
    assert_eq!(entry.fetched_at, fetched_at);
    assert_eq!(entry.host, HOST);
}

/// An entry stored again points at the rows appended for it, and the index
/// keeps one row for the day.
#[test]
fn a_day_stored_again_is_repointed_in_place() {
    let (_dir, file) = archive().unwrap();
    let group = day_index(&file).unwrap();
    let index = DayIndex::new(&group);

    for placement in [
        RowPlacement { offset: 0, rows: 3 },
        RowPlacement { offset: 3, rows: 2 },
    ] {
        index
            .insert_or_replace(day(0), placement, Timestamp::UNIX_EPOCH, HOST)
            .expect("store");
    }

    assert_eq!(index.extent_of(day(0)).expect("extent"), Some(3..5));
    assert_eq!(index.entries().expect("entries").len(), 1);
}

#[test]
fn extent_of_reads_across_chunks_and_rejects_a_truncated_extent_column() {
    let (_dir, file) = archive().unwrap();
    let group = day_index(&file).unwrap();
    let index = DayIndex::new(&group);

    let total_days = FORMAT.chunk_rows * 2 + 3;
    for offset in 0..total_days {
        index
            .insert_or_replace(
                day(offset as i64),
                RowPlacement {
                    offset: (offset * 10) as u64,
                    rows: (offset + 1) as u32,
                },
                Timestamp::UNIX_EPOCH,
                HOST,
            )
            .expect("insert");
    }

    let target = total_days - 2;
    assert_eq!(
        index.extent_of(day(target as i64)).expect("extent"),
        Some(target * 10..target * 10 + target + 1)
    );

    Column::new(&group, day_index::COUNT)
        .truncate(target)
        .expect("truncate counts");
    let err = index
        .extent_of(day(target as i64))
        .expect_err("truncated count column");
    assert_eq!(
        err.to_string(),
        format!(
            "archive is inconsistent: {} is indexed at row {target} but has no extent",
            day(target as i64)
        )
    );
}

#[test]
fn has_unindexed_rows_reports_clean_extra_and_truncated_columns() {
    let (_dir, file) = archive().unwrap();
    let days = day_index(&file).unwrap();
    let data = value_column(&file).unwrap();
    let index = DayIndex::new(&days);
    let column = Column::new(&data, VALUES);

    column.append(&[10_u32, 20, 30]).expect("append");
    index
        .insert_or_replace(
            day(0),
            RowPlacement { offset: 0, rows: 3 },
            Timestamp::UNIX_EPOCH,
            HOST,
        )
        .expect("insert");

    assert!(
        !index
            .has_unindexed_rows(&data, &[VALUES], "test")
            .expect("clean")
    );

    column.append(&[40_u32]).expect("append extra");
    assert!(
        index
            .has_unindexed_rows(&data, &[VALUES], "test")
            .expect("extra")
    );

    column.truncate(2).expect("truncate short");
    let err = index
        .has_unindexed_rows(&data, &[VALUES], "test")
        .expect_err("short column");
    assert!(
        err.to_string()
            .contains("holds 2 rows but the day index reaches 3"),
        "{err}"
    );
}

#[test]
fn entries_come_back_oldest_first() {
    let (_dir, file) = archive().unwrap();
    let group = day_index(&file).unwrap();
    let index = DayIndex::new(&group);

    for offset in [2, 0, 1] {
        index
            .insert_or_replace(
                day(offset),
                RowPlacement { offset: 0, rows: 1 },
                Timestamp::UNIX_EPOCH,
                HOST,
            )
            .expect("store");
    }

    assert_eq!(
        index
            .entries()
            .expect("entries")
            .into_iter()
            .map(|entry| entry.day)
            .collect::<Vec<Date>>(),
        [day(0), day(1), day(2)]
    );
    assert_eq!(
        index
            .entries_with_rows()
            .expect("entries with rows")
            .into_iter()
            .map(|indexed| (indexed.row, indexed.entry.day))
            .collect::<Vec<_>>(),
        [(1, day(0)), (2, day(1)), (0, day(2))]
    );
    assert_eq!(
        index.archived_dates().expect("archived dates"),
        BTreeSet::from([day(0), day(1), day(2)])
    );
    assert_eq!(index.extent_at_row(0, day(2)).expect("extent at row"), 0..1);
}

#[test]
fn rows_of_and_extents_at_rows_read_present_days_in_chronological_order() {
    let (_dir, file) = archive().unwrap();
    let group = day_index(&file).unwrap();
    let index = DayIndex::new(&group);

    for (offset, placement) in [
        (
            2,
            RowPlacement {
                offset: 10,
                rows: 3,
            },
        ),
        (0, RowPlacement { offset: 0, rows: 2 }),
        (1, RowPlacement { offset: 5, rows: 4 }),
    ] {
        index
            .insert_or_replace(day(offset), placement, Timestamp::UNIX_EPOCH, HOST)
            .expect("store");
    }

    assert!(index.rows_of(&BTreeSet::new()).expect("empty").is_empty());
    assert!(index.extents_at_rows(&[]).expect("empty").is_empty());

    let found = index
        .rows_of(&BTreeSet::from([day(2), day(5), day(0)]))
        .expect("rows_of");
    assert_eq!(found, [(day(0), 1), (day(2), 0)]);
    assert_eq!(
        index.extents_at_rows(&found).expect("extents_at_rows"),
        [0..2, 10..13]
    );

    Column::new(&group, day_index::COUNT)
        .truncate(1)
        .expect("truncate counts");
    let err = index
        .extents_at_rows(&found)
        .expect_err("truncated count column");
    assert!(err.to_string().contains("requested row 1"), "{err}");
}

#[rstest]
#[case::epoch(0, Some(Date::constant(1970, 1, 1)))]
#[case::before_epoch(-1, Some(Date::constant(1969, 12, 31)))]
#[case::past_the_calendar(i32::MAX, None)]
fn a_stored_day_reads_back_as_its_date(#[case] days: i32, #[case] expected: Option<Date>) {
    assert_eq!(dates::date_from_epoch_days(days).ok(), expected);
}

#[rstest]
#[case::min(Date::MIN)]
#[case::before_epoch(Date::constant(1969, 12, 31))]
#[case::epoch(Date::constant(1970, 1, 1))]
#[case::after_epoch(Date::constant(1970, 1, 2))]
#[case::max(Date::MAX)]
fn any_date_round_trips_through_epoch_days(#[case] date: Date) {
    let encoded = dates::epoch_days_from_date(date).expect("epoch days");
    assert_eq!(dates::date_from_epoch_days(encoded).ok(), Some(date));
}

#[rstest]
#[case::epoch(0, true)]
#[case::before_epoch(-1, true)]
#[case::past_the_representable_range(i64::MAX, false)]
fn a_stored_timestamp_reads_back_as_an_instant(#[case] seconds: i64, #[case] readable: bool) {
    assert_eq!(
        dates::timestamp_from_seconds(seconds)
            .map(Timestamp::as_second)
            .ok(),
        readable.then_some(seconds)
    );
}

const FORMAT: ColumnFormat = ColumnFormat {
    chunk_rows: 8,
    deflate_level: 6,
};

const VALUES: &str = "values";
const HOST: &str = "https://example.invalid";
