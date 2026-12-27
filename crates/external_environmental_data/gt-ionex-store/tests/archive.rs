//! Round-trip days of maps through a real archive file in a temp directory.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use gt_hdf5_archive::day_index::{self, DayIndex};
use gt_hdf5_archive::prune::{
    DeclinedRecovery, DeleteState, InterruptedDelete, InterruptedDeleteRecovery,
};
use gt_hdf5_archive::{ReadOnlyDayArchive as _, WritableDayArchive as _};
use gt_ionex::IonexProduct;
use gt_ionex::calendar::COVERAGE_START;
use gt_ionex::grid::{AxisDeclaration, GridAxis, GridPoint, LatitudeAxis, LongitudeAxis, MapGrid};
use gt_ionex::maps::{GlobalIonosphereMaps, TecMap};
use gt_ionex::tec::TotalElectronContent;
use gt_ionex_store::{
    FILE_NAME, IonexStore, IonexStoreError, NodeQuery, ReadOnlyIonexStore, schema,
};
use gt_test_utils::day_archive::conformance::{self, StoredDayOperations};
use gt_test_utils::day_archive::{self, ColumnName, GroupPath};
use gt_types::{Latitude, Longitude};
use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{SignedDuration, Span, Timestamp};
use rstest::rstest;

fn day(offset: i64) -> Date {
    Date::constant(2024, 5, 10)
        .checked_add(Span::new().days(offset))
        .unwrap_or(Date::constant(2024, 5, 10))
}

fn fetched_at() -> Timestamp {
    day_archive::fetched_at()
}

fn epoch(day: Date, hour: i64) -> Timestamp {
    Offset::UTC
        .to_timestamp(day.at(0, 0, 0, 0))
        .and_then(|midnight| midnight.checked_add(SignedDuration::from_hours(hour)))
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

fn axis(first: f64, last: f64, step: f64) -> Result<GridAxis, String> {
    GridAxis::new(AxisDeclaration {
        first_degrees: first,
        last_degrees: last,
        step_degrees: step,
    })
    .map_err(|err| format!("axis {first} to {last} by {step}: {err}"))
}

fn grid(latitudes: (f64, f64, f64), longitudes: (f64, f64, f64)) -> Result<MapGrid, String> {
    Ok(MapGrid {
        latitudes: LatitudeAxis::new(axis(latitudes.0, latitudes.1, latitudes.2)?),
        longitudes: LongitudeAxis::new(axis(longitudes.0, longitudes.1, longitudes.2)?),
        shell_height_km: 450.0,
    })
}

/// The axes JPL publishes global maps on: 71 latitudes descending, 73
/// longitudes with the meridian repeated at both ends.
fn published_grid() -> Result<MapGrid, String> {
    grid((87.5, -87.5, -2.5), (-180.0, 180.0, 5.0))
}

/// A grid small enough to write out node by node in an assertion.
fn small_grid() -> Result<MapGrid, String> {
    grid((10.0, 0.0, -10.0), (-180.0, 180.0, 180.0))
}

fn tecu(value: f64) -> Option<TotalElectronContent> {
    Some(TotalElectronContent::from_tecu(value))
}

/// Every node valued from its position, so a transposed read shows up.
fn map_over(grid: MapGrid, at: Timestamp, offset: f64) -> TecMap {
    let bands = (0..grid.latitudes.node_count())
        .map(|latitude_index| {
            (0..grid.longitudes.node_count())
                .map(|longitude_index| {
                    tecu(offset + latitude_index as f64 * 100.0 + longitude_index as f64)
                })
                .collect()
        })
        .collect();
    TecMap::new(at, bands)
}

/// A day of maps two hours apart on the published grid, as a fetched file
/// holds one.
fn published_day(day: Date) -> Result<GlobalIonosphereMaps, String> {
    let grid = published_grid()?;
    let maps = (0..13)
        .map(|index| map_over(grid, epoch(day, index * 2), f64::from(index as i32)))
        .collect();
    Ok(GlobalIonosphereMaps::new(
        grid,
        SignedDuration::from_hours(2),
        maps,
    ))
}

/// Two maps on the small grid, the second with a gap where the producer
/// published no value.
fn day_with_a_gap(day: Date) -> Result<GlobalIonosphereMaps, String> {
    let grid = small_grid()?;
    // The middle node of the northern band is a gap.
    let second = vec![
        vec![tecu(20.0), None, tecu(20.0)],
        vec![tecu(40.0), tecu(50.0), tecu(40.0)],
    ];
    Ok(GlobalIonosphereMaps::new(
        grid,
        SignedDuration::from_hours(2),
        vec![
            map_over(grid, epoch(day, 0), 0.0),
            TecMap::new(epoch(day, 2), second),
        ],
    ))
}

fn insert_a_day(store: &IonexStore, day: Date) -> Result<GlobalIonosphereMaps, String> {
    let maps = published_day(day)?;
    store
        .insert_or_replace_day(day, HOST, fetched_at(), IonexProduct::Final, &maps)
        .map_err(|err| format!("insert {day}: {err}"))?;
    Ok(maps)
}

fn read_a_day(store: &IonexStore, day: Date) -> Result<Option<GlobalIonosphereMaps>, String> {
    store
        .day_maps(day)
        .map_err(|err| format!("read {day}: {err}"))
}

fn indexed_days(store: &IonexStore) -> Result<Vec<Date>, String> {
    Ok(store
        .archived_days()
        .map_err(|err| format!("archived days: {err}"))?
        .into_iter()
        .map(|archived| archived.day)
        .collect())
}

#[test]
fn a_day_of_published_maps_reads_back_exactly_as_it_was_stored() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    let stored = published_day(day(0)).expect("a day of maps");

    store
        .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Final, &stored)
        .expect("insert");

    let read = store.day_maps(day(0)).expect("read");
    assert_eq!(read.as_ref(), Some(&stored));
}

/// A gap must come back a gap, never the fill the column holds in its place.
#[test]
fn a_gap_reads_back_as_a_gap_and_not_as_a_value() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    let stored = day_with_a_gap(day(0)).expect("a day with a gap");

    store
        .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Rapid, &stored)
        .expect("insert");

    let read = store
        .day_maps(day(0))
        .expect("read")
        .expect("the day is archived");
    assert_eq!(read, stored);

    let second = read.maps().get(1).expect("the day holds two maps");
    assert_eq!(
        second.value_at(GridPoint {
            latitude_index: 0,
            longitude_index: 1
        }),
        None
    );
    assert_eq!(
        second.value_at(GridPoint {
            latitude_index: 0,
            longitude_index: 0
        }),
        tecu(20.0)
    );
}

/// The grid the header declared reaches a reader unchanged, so an
/// interpolated value from the archive matches one from the file.
#[test]
fn the_grid_and_interval_survive_the_round_trip() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    let stored = published_day(day(0)).expect("a day of maps");

    store
        .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Final, &stored)
        .expect("insert");
    let read = store
        .day_maps(day(0))
        .expect("read")
        .expect("the day is archived");

    assert_eq!(read.grid(), published_grid().expect("the grid"));
    assert_eq!(read.interval(), SignedDuration::from_hours(2));
    assert_eq!(read.epoch_of_first_map(), stored.epoch_of_first_map());
    assert_eq!(read.epoch_of_last_map(), stored.epoch_of_last_map());

    let at = epoch(day(0), 1)
        .checked_add(SignedDuration::from_mins(30))
        .expect("timestamp in range");
    assert_eq!(
        read.total_electron_content_at(Latitude::new(12.5), Longitude::new(7.5), at),
        stored.total_electron_content_at(Latitude::new(12.5), Longitude::new(7.5), at)
    );
}

/// A day never stored has no maps and no product, which is what puts it on the
/// fetch queue.
#[test]
fn an_unarchived_day_reads_back_as_nothing() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    assert_eq!(store.day_maps(day(0)).expect("archive read"), None);
    assert!(!store.contains(day(0)).expect("archive read"));
    assert_eq!(store.archived_product(day(0)).expect("archive read"), None);
}

/// The product determines whether the day is fetched again, so it must be read
/// back for the day it belongs to.
#[rstest]
#[case::a_settled_day(IonexProduct::Final)]
#[case::an_earlier_estimate(IonexProduct::Rapid)]
fn the_product_a_day_came_from_is_recorded(#[case] product: IonexProduct) {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    store
        .insert_or_replace_day(
            day(0),
            HOST,
            fetched_at(),
            product,
            &day_with_a_gap(day(0)).expect("a day with a gap"),
        )
        .expect("insert");

    assert_eq!(
        store.archived_product(day(0)).expect("archive read"),
        Some(product)
    );
    assert!(store.contains(day(0)).expect("archive read"));
}

/// The rapid maps of a day are replaced by the final ones, not appended to.
#[test]
fn storing_a_day_again_replaces_what_was_archived() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    store
        .insert_or_replace_day(
            day(0),
            HOST,
            fetched_at(),
            IonexProduct::Rapid,
            &day_with_a_gap(day(0)).expect("a day with a gap"),
        )
        .expect("insert rapid");

    let settled = published_day(day(0)).expect("a day of maps");
    store
        .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Final, &settled)
        .expect("insert final");

    assert_eq!(
        store.day_maps(day(0)).expect("archive read").as_ref(),
        Some(&settled)
    );
    assert_eq!(
        store.archived_product(day(0)).expect("archive read"),
        Some(IonexProduct::Final)
    );
    let archived = store.archived_days().expect("archive read");
    assert_eq!(archived.len(), 1, "the day is indexed once");
    assert_eq!(archived.first().map(|entry| entry.map_count), Some(13));
}

/// Days are listed oldest first with what each was fetched from and by whom.
#[test]
fn every_archived_day_is_listed_oldest_first() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    for offset in [2, 0, 1] {
        let product = if offset == 1 {
            IonexProduct::Rapid
        } else {
            IonexProduct::Final
        };
        store
            .insert_or_replace_day(
                day(offset),
                HOST,
                fetched_at(),
                product,
                &day_with_a_gap(day(offset)).expect("a day with a gap"),
            )
            .unwrap_or_else(|err| panic!("insert {offset}: {err}"));
    }

    let archived = store.archived_days().expect("archive read");
    assert_eq!(
        archived
            .iter()
            .map(|entry| (entry.day, entry.product, entry.map_count))
            .collect::<Vec<_>>(),
        [
            (day(0), IonexProduct::Final, 2),
            (day(1), IonexProduct::Rapid, 2),
            (day(2), IonexProduct::Final, 2),
        ]
    );
    assert!(archived.iter().all(|entry| entry.host == HOST));
    assert!(
        archived
            .iter()
            .all(|entry| entry.fetched_at == fetched_at())
    );
    assert_eq!(
        store.archived_dates().expect("archived dates"),
        BTreeSet::from([day(0), day(1), day(2)])
    );
    assert_eq!(
        store.archived_products().expect("archived products"),
        BTreeMap::from([
            (day(0), IonexProduct::Final),
            (day(1), IonexProduct::Rapid),
            (day(2), IonexProduct::Final),
        ])
    );
}

#[test]
fn archived_products_rejects_an_unknown_product_code() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    {
        let store = IonexStore::open_or_create(&path).expect("open");
        store
            .insert_or_replace_day(
                day(0),
                HOST,
                fetched_at(),
                IonexProduct::Final,
                &day_with_a_gap(day(0)).expect("a day with a gap"),
            )
            .expect("insert");
    }
    {
        let file = hdf5::File::open_rw(&path).expect("raw open");
        file.group(schema::DAYS_GROUP)
            .and_then(|group| group.dataset(schema::DAY_PRODUCT))
            .and_then(|dataset| dataset.write_slice(&[99_u8], 0..1))
            .expect("corrupt product code");
    }

    let store = ReadOnlyIonexStore::open_existing_read_only(&path).expect("open read-only");
    match store.archived_products() {
        Err(IonexStoreError::Corrupt(detail)) => assert!(detail.contains("99"), "{detail}"),
        other => panic!("corrupt product code succeeded: {other:?}"),
    }
}

/// Two days share the value columns, so each must read only its own rows.
#[test]
fn two_days_in_one_archive_keep_their_own_maps() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    let first = published_day(day(0)).expect("a day of maps");
    let second = day_with_a_gap(day(1)).expect("a day with a gap");
    store
        .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Final, &first)
        .expect("insert first");
    store
        .insert_or_replace_day(day(1), HOST, fetched_at(), IonexProduct::Rapid, &second)
        .expect("insert second");

    assert_eq!(store.day_maps(day(0)).expect("archive read"), Some(first));
    assert_eq!(store.day_maps(day(1)).expect("archive read"), Some(second));
}

#[test]
fn an_archive_reopens_with_its_days() {
    conformance::an_archive_reopens_with_its_days(&DAY_OPERATIONS, day(0));
}

#[rstest]
#[case::before_epoch(Date::constant(1969, 12, 31))]
#[case::the_map_coverage_start(COVERAGE_START)]
#[case::far_future(Date::constant(2999, 1, 1))]
fn any_date_round_trips_through_the_day_index(#[case] date: Date) {
    conformance::any_date_round_trips_through_the_day_index(&DAY_OPERATIONS, date);
}

#[test]
fn a_newer_schema_is_rejected() {
    conformance::a_newer_schema_is_rejected::<IonexStore>();
}

/// A file with no maps at all still records its grid, so reading it back does
/// not fail on a day the producer published an empty file for.
#[test]
fn a_day_without_maps_still_records_its_grid() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    let stored = GlobalIonosphereMaps::new(
        published_grid().expect("the grid"),
        SignedDuration::from_hours(2),
        Vec::new(),
    );

    store
        .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Final, &stored)
        .expect("insert");

    assert_eq!(store.day_maps(day(0)).expect("archive read"), Some(stored));
}

/// Grow every column an interrupted store would have appended to before it
/// indexed the day, at all three levels at once.
fn append_unindexed_rows(path: &Path, rows: usize) -> Result<(), String> {
    let file = hdf5::File::open_rw(path).map_err(|err| format!("raw open: {err}"))?;
    let groups = [
        (schema::DAYS_GROUP, schema::DAY_COLUMNS.as_slice()),
        (schema::MAPS_GROUP, schema::MAP_COLUMNS.as_slice()),
        (schema::VALUES_GROUP, schema::VALUE_COLUMNS.as_slice()),
    ];
    for (group_path, columns) in groups {
        for &name in columns {
            let dataset = file
                .group(group_path)
                .and_then(|group| group.dataset(name))
                .map_err(|err| format!("{group_path}/{name}: {err}"))?;
            let held = dataset.shape().first().copied().unwrap_or_default();
            dataset
                .resize([held + rows])
                .map_err(|err| format!("{group_path}/{name}: {err}"))?;
        }
    }
    Ok(())
}

/// Rows appended without a day entry, which is what an interrupted store
/// leaves at every level, are cut when the archive is reopened.
#[test]
fn unindexed_rows_are_dropped_on_open() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    let stored = day_with_a_gap(day(0)).expect("a day with a gap");
    {
        let store = IonexStore::open_or_create(&path).expect("open");
        store
            .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Final, &stored)
            .expect("insert");
    }
    append_unindexed_rows(&path, 5).expect("grow the columns");

    let reopened = IonexStore::open_or_create(&path).expect("reopen");
    assert_eq!(
        reopened.day_maps(day(0)).expect("archive read"),
        Some(stored),
        "the archived day survives"
    );
    drop(reopened);

    assert_eq!(
        day_archive::column_rows(&path, DAYS, ColumnName(schema::DAY_PRODUCT))
            .expect("column rows"),
        1,
        "one row per indexed day"
    );
    assert_eq!(
        day_archive::column_rows(
            &path,
            GroupPath(schema::MAPS_GROUP),
            ColumnName(schema::MAP_EPOCH)
        )
        .expect("column rows"),
        2,
        "one row per map of the indexed day"
    );
    assert_eq!(
        day_archive::column_rows(
            &path,
            GroupPath(schema::VALUES_GROUP),
            ColumnName(schema::VALUE_TECU)
        )
        .expect("column rows"),
        12,
        "two maps of six nodes"
    );
}

/// A column shorter than what refers to it means archived rows are missing,
/// which no recovery can invent.
#[rstest]
#[case::a_day_column(schema::DAYS_GROUP, schema::DAY_PRODUCT)]
#[case::a_map_column(schema::MAPS_GROUP, schema::MAP_EPOCH)]
#[case::a_value_column(schema::VALUES_GROUP, schema::VALUE_TECU)]
fn a_column_shorter_than_what_refers_to_it_is_reported(
    #[case] group_path: &str,
    #[case] name: &str,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    {
        let store = IonexStore::open_or_create(&path).expect("open");
        store
            .insert_or_replace_day(
                day(0),
                HOST,
                fetched_at(),
                IonexProduct::Final,
                &day_with_a_gap(day(0)).expect("a day with a gap"),
            )
            .expect("insert");
    }
    {
        let file = hdf5::File::open_rw(&path).expect("raw open");
        file.group(group_path)
            .and_then(|group| group.dataset(name))
            .and_then(|dataset| dataset.resize([0]))
            .map_err(|err| format!("{group_path}/{name}: {err}"))
            .expect("truncate the column");
    }

    match IonexStore::open_or_create(&path) {
        Err(IonexStoreError::Corrupt(detail)) => assert!(detail.contains(name), "{detail}"),
        other => panic!("the truncated column opened: {other:?}"),
    }
}

/// Days go from the front and the maps of the rest read back through the
/// offsets the delete rebased, at both levels: the day indexes its maps, and
/// each map indexes its values.
#[test]
fn deleting_days_before_a_cutoff_keeps_the_maps_of_the_rest() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    let deleted = published_day(day(0)).expect("a day of maps");
    let kept = day_with_a_gap(day(1)).expect("a day with a gap");
    let newest = published_day(day(2)).expect("a day of maps");
    for (day, maps) in [(day(0), &deleted), (day(1), &kept), (day(2), &newest)] {
        store
            .insert_or_replace_day(day, HOST, fetched_at(), IonexProduct::Final, maps)
            .expect("insert");
    }

    let removed = store.delete_days_before(day(1), None).expect("delete days");

    assert_eq!(removed, 1);
    assert_eq!(store.day_maps(day(0)).expect("archive read"), None);
    assert_eq!(store.day_maps(day(1)).expect("archive read"), Some(kept));
    assert_eq!(store.day_maps(day(2)).expect("archive read"), Some(newest));
    assert_eq!(
        store
            .archived_days()
            .expect("days")
            .into_iter()
            .map(|archived| archived.day)
            .collect::<Vec<Date>>(),
        [day(1), day(2)]
    );
}

#[test]
fn deleting_every_day_empties_the_archive() {
    conformance::deleting_every_day_empties_the_archive(&DAY_OPERATIONS, &[day(0), day(1)]);
}

/// The product and grid a day was archived from sit in columns beside the day
/// index, and move with it.
#[test]
fn the_columns_beside_the_day_index_move_with_the_days_that_stay() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    store
        .insert_or_replace_day(
            day(0),
            HOST,
            fetched_at(),
            IonexProduct::Final,
            &published_day(day(0)).expect("a day of maps"),
        )
        .expect("insert");
    let kept = day_with_a_gap(day(1)).expect("a day with a gap");
    store
        .insert_or_replace_day(day(1), HOST, fetched_at(), IonexProduct::Rapid, &kept)
        .expect("insert");

    store.delete_days_before(day(1), None).expect("delete days");

    assert_eq!(
        store.archived_product(day(1)).expect("product"),
        Some(IonexProduct::Rapid)
    );
    assert_eq!(store.day_maps(day(1)).expect("archive read"), Some(kept));
}

/// Write access taken from an instance part-way through a delete must not
/// discard its days behind the user's back. The archive reports what
/// recovering costs before either choice is made.
#[test]
fn a_declined_recovery_keeps_the_interrupted_days_and_an_accepted_one_discards_them() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    let store = IonexStore::open_or_create(&path).expect("open");
    for offset in 0..2 {
        store
            .insert_or_replace_day(
                day(offset),
                HOST,
                fetched_at(),
                IonexProduct::Final,
                &day_with_a_gap(day(offset)).expect("a day with a gap"),
            )
            .expect("insert");
    }
    drop(store);
    day_archive::mark_delete_in_flight(&path, DAYS).expect("mark the delete");

    let interrupted = ReadOnlyIonexStore::interrupted_delete_at(&path).expect("inspect");
    let declined =
        IonexStore::open_or_create_with_recovery_choice(&path, InterruptedDeleteRecovery::Decline)
            .expect_err("the archive is unavailable until the recovery is accepted");

    assert_eq!(interrupted, Some(InterruptedDelete { archived_days: 2 }));
    assert!(
        matches!(
            declined,
            IonexStoreError::DeclinedRecovery(DeclinedRecovery(InterruptedDelete {
                archived_days: 2
            }))
        ),
        "{declined:#}"
    );
    assert_eq!(
        day_archive::delete_state(&path, DAYS).expect("state"),
        DeleteState::InFlight
    );
    assert_eq!(
        day_archive::column_rows(&path, DAYS, ColumnName(day_index::DAY)).expect("indexed days"),
        2
    );
    assert_eq!(
        day_archive::column_rows(
            &path,
            GroupPath(schema::MAPS_GROUP),
            ColumnName(schema::MAP_EPOCH)
        )
        .expect("maps"),
        4
    );

    let store = IonexStore::open_or_create(&path).expect("open accepting the recovery");
    assert!(store.archived_days().expect("days").is_empty());
}

#[test]
fn a_settled_archive_reports_no_interrupted_delete() {
    conformance::a_settled_archive_reports_no_interrupted_delete(&DAY_OPERATIONS, day(0));
}

#[test]
fn day_maps_reads_non_contiguous_and_out_of_order_map_extents() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    let grid = small_grid().expect("small grid");
    let map_0 = map_over(grid, epoch(day(0), 0), 10.0);
    let map_1 = map_over(grid, epoch(day(0), 2), 20.0);
    let map_2 = map_over(grid, epoch(day(0), 4), 30.0);
    let stored = GlobalIonosphereMaps::new(
        grid,
        SignedDuration::from_hours(2),
        vec![map_0.clone(), map_1.clone(), map_2.clone()],
    );
    {
        let store = IonexStore::open_or_create(&path).expect("open");
        store
            .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Final, &stored)
            .expect("insert");
    }

    // Rewrite map_0 and map_2 to swap their value offsets and leave map_1
    // separated so the contiguous fast path cannot run.
    {
        let file = hdf5::File::open_rw(&path).expect("raw open");
        let maps = file.group(schema::MAPS_GROUP).expect("maps group");
        let offsets = maps.dataset(schema::MAP_VALUE_OFFSET).expect("offsets");
        let existing: Vec<u64> = offsets.read_raw().expect("read offsets");
        assert_eq!(existing, [0, 6, 12]);
        offsets
            .write_slice(&[12_u64, 6, 0], 0..3)
            .expect("swap offsets");
    }

    let store = ReadOnlyIonexStore::open_existing_read_only(&path).expect("open read-only");
    let read = store
        .day_maps(day(0))
        .expect("read non-contiguous maps")
        .expect("archived day");
    let expected = GlobalIonosphereMaps::new(
        grid,
        SignedDuration::from_hours(2),
        vec![
            map_over(grid, epoch(day(0), 0), 30.0),
            map_1,
            map_over(grid, epoch(day(0), 4), 10.0),
        ],
    );
    assert_eq!(read, expected);
}

#[rstest]
#[case::contiguous(false)]
#[case::non_contiguous(true)]
fn day_maps_rejects_an_unknown_presence_code(#[case] non_contiguous: bool) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    {
        let store = IonexStore::open_or_create(&path).expect("open");
        store
            .insert_or_replace_day(
                day(0),
                HOST,
                fetched_at(),
                IonexProduct::Final,
                &day_with_a_gap(day(0)).expect("day with gap"),
            )
            .expect("insert");
    }
    {
        let file = hdf5::File::open_rw(&path).expect("raw open");
        if non_contiguous {
            file.group(schema::MAPS_GROUP)
                .and_then(|group| group.dataset(schema::MAP_VALUE_OFFSET))
                .and_then(|dataset| dataset.write_slice(&[6_u64, 0], 0..2))
                .expect("swap offsets");
        }
        file.group(schema::VALUES_GROUP)
            .and_then(|group| group.dataset(schema::VALUE_PRESENCE))
            .and_then(|dataset| dataset.write_slice(&[7_u8], 0..1))
            .expect("corrupt presence code");
    }

    let store = ReadOnlyIonexStore::open_existing_read_only(&path).expect("open read-only");
    match store.day_maps(day(0)) {
        Err(IonexStoreError::Corrupt(detail)) => assert!(detail.contains("7"), "{detail}"),
        other => panic!("corrupt presence code succeeded: {other:?}"),
    }
}

#[test]
fn day_metadata_reads_grid_interval_and_epochs_for_archived_days() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<IonexStore>().expect("archive");
    let eastward_grid = grid((10.0, 0.0, -10.0), (0.0, 355.0, 5.0)).expect("eastward grid");
    let day_0_maps = GlobalIonosphereMaps::new(
        eastward_grid,
        SignedDuration::from_hours(2),
        vec![
            map_over(eastward_grid, epoch(day(0), 0), 1.0),
            map_over(eastward_grid, epoch(day(0), 2), 2.0),
        ],
    );
    let empty_day = GlobalIonosphereMaps::new(
        small_grid().expect("small grid"),
        SignedDuration::from_hours(1),
        Vec::new(),
    );
    store
        .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Final, &day_0_maps)
        .expect("insert day 0");
    store
        .insert_or_replace_day(day(2), HOST, fetched_at(), IonexProduct::Rapid, &empty_day)
        .expect("insert day 2");

    let metadata = store
        .day_metadata(&[day(2), day(1), day(0), day(0)])
        .expect("day metadata");
    assert_eq!(
        metadata.keys().copied().collect::<Vec<_>>(),
        [day(0), day(2)]
    );

    let meta_0 = metadata.get(&day(0)).expect("day 0 metadata");
    assert_eq!(meta_0.grid, eastward_grid);
    assert_eq!(meta_0.interval, SignedDuration::from_hours(2));
    assert_eq!(meta_0.epochs, [epoch(day(0), 0), epoch(day(0), 2)]);
    assert_eq!(
        meta_0.nearest_epoch(epoch(day(0), 1)),
        day_0_maps.nearest_epoch(epoch(day(0), 1))
    );
    assert_eq!(
        meta_0
            .grid
            .nearest_node(Latitude::new(10.0), Longitude::new(-5.0)),
        Some(GridPoint {
            latitude_index: 0,
            longitude_index: 71,
        })
    );

    let meta_2 = metadata.get(&day(2)).expect("day 2 metadata");
    assert_eq!(meta_2.interval, SignedDuration::from_hours(1));
    assert!(meta_2.epochs.is_empty());
    assert_eq!(meta_2.nearest_epoch(epoch(day(2), 0)), None);
}

#[test]
fn sample_nodes_matches_day_maps_node_value_at_across_edge_cases() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    let small = small_grid().expect("small grid");

    let day_0_maps = day_with_a_gap(day(0)).expect("day with gap");
    let day_1_maps = published_day(day(1)).expect("published day");
    let day_3_maps = GlobalIonosphereMaps::new(
        small,
        SignedDuration::from_hours(2),
        vec![
            map_over(small, epoch(day(3), 0), 10.0),
            map_over(small, epoch(day(3), 2), 20.0),
        ],
    );
    {
        let store = IonexStore::open_or_create(&path).expect("open");
        store
            .insert_or_replace_day(day(0), HOST, fetched_at(), IonexProduct::Rapid, &day_0_maps)
            .expect("insert day 0");
        store
            .insert_or_replace_day(day(1), HOST, fetched_at(), IonexProduct::Final, &day_1_maps)
            .expect("insert day 1");
        store
            .insert_or_replace_day(day(3), HOST, fetched_at(), IonexProduct::Final, &day_3_maps)
            .expect("insert day 3");
    }

    // Reorder day 3's map value offsets so `sample_nodes` also covers
    // non-contiguous extents.
    {
        let file = hdf5::File::open_rw(&path).expect("raw open");
        let days = file.group(schema::DAYS_GROUP).expect("days");
        let day_3_extents = DayIndex::new(&days)
            .extent_of(day(3))
            .expect("extent")
            .expect("day 3");
        let offsets = file
            .group(schema::MAPS_GROUP)
            .and_then(|group| group.dataset(schema::MAP_VALUE_OFFSET))
            .expect("offsets");
        let current: Vec<u64> = offsets
            .read_slice_1d(day_3_extents.clone())
            .expect("read day 3 offsets")
            .to_vec();
        let (Some(&first_offset), Some(&second_offset)) = (current.first(), current.get(1)) else {
            panic!("expected two day 3 offsets, got {current:?}");
        };
        offsets
            .write_slice(&[second_offset, first_offset], day_3_extents)
            .expect("swap day 3 offsets");
    }

    let store = ReadOnlyIonexStore::open_existing_read_only(&path).expect("open read-only");
    let gap_node = GridPoint {
        latitude_index: 0,
        longitude_index: 1,
    };
    let published_node = GridPoint {
        latitude_index: 1,
        longitude_index: 1,
    };
    let large_node = GridPoint {
        latitude_index: 20,
        longitude_index: 40,
    };
    let queries = vec![
        // Published in map 0 but unpublished in bracketing map 1 at fraction 0.0.
        NodeQuery {
            day: day(0),
            node: gap_node,
            instant: epoch(day(0), 0),
        },
        // Interpolated into an unpublished upper bracket.
        NodeQuery {
            day: day(0),
            node: gap_node,
            instant: epoch(day(0), 1),
        },
        // Last epoch on day 0 at a published node.
        NodeQuery {
            day: day(0),
            node: published_node,
            instant: epoch(day(0), 2),
        },
        // Non-trivial fraction (37 minutes into a 2h interval) on the large grid.
        NodeQuery {
            day: day(1),
            node: large_node,
            instant: epoch(day(1), 6)
                .checked_add(SignedDuration::from_mins(37))
                .expect("instant"),
        },
        // Out-of-bounds node on the small grid, in-bounds on the large grid.
        NodeQuery {
            day: day(0),
            node: large_node,
            instant: epoch(day(0), 0),
        },
        // Out-of-range instants before first and after last epoch.
        NodeQuery {
            day: day(1),
            node: large_node,
            instant: epoch(day(1), -1),
        },
        NodeQuery {
            day: day(1),
            node: large_node,
            instant: epoch(day(1), 25),
        },
        // Missing day.
        NodeQuery {
            day: day(2),
            node: published_node,
            instant: epoch(day(2), 0),
        },
        // Non-contiguous day 3 interpolated midpoint.
        NodeQuery {
            day: day(3),
            node: published_node,
            instant: epoch(day(3), 1),
        },
    ];

    let sampled = store.sample_nodes(&queries).expect("sample nodes");
    let expected: Vec<Option<TotalElectronContent>> = queries
        .iter()
        .map(|query| {
            store
                .day_maps(query.day)
                .expect("day maps")
                .and_then(|maps| maps.node_value_at(query.node, query.instant))
        })
        .collect();

    assert_eq!(sampled.len(), expected.len());
    for (index, (actual, want)) in sampled.iter().zip(&expected).enumerate() {
        assert_eq!(
            actual.map(|value| value.tecu().to_bits()),
            want.map(|value| value.tecu().to_bits()),
            "query {index} mismatch: got {actual:?}, expected {want:?}"
        );
    }
    assert_eq!(
        sampled.first().copied(),
        Some(None),
        "upper-bracket gap propagates"
    );
    assert_eq!(sampled.get(2).copied(), Some(tecu(50.0)));
    assert_eq!(sampled.get(4).copied(), Some(None), "node off small grid");
    assert_eq!(sampled.get(7).copied(), Some(None), "missing day");
}

#[test]
fn sample_nodes_rejects_an_unknown_presence_code() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    {
        let store = IonexStore::open_or_create(&path).expect("open");
        store
            .insert_or_replace_day(
                day(0),
                HOST,
                fetched_at(),
                IonexProduct::Final,
                &day_with_a_gap(day(0)).expect("day with gap"),
            )
            .expect("insert");
    }
    {
        let file = hdf5::File::open_rw(&path).expect("raw open");
        file.group(schema::VALUES_GROUP)
            .and_then(|group| group.dataset(schema::VALUE_PRESENCE))
            .and_then(|dataset| dataset.write_slice(&[42_u8], 0..1))
            .expect("corrupt presence code");
    }

    let store = ReadOnlyIonexStore::open_existing_read_only(&path).expect("open read-only");
    let err = store
        .sample_nodes(&[NodeQuery {
            day: day(0),
            node: GridPoint {
                latitude_index: 0,
                longitude_index: 0,
            },
            instant: epoch(day(0), 0),
        }])
        .expect_err("corrupt presence code");
    assert!(
        matches!(&err, IonexStoreError::Corrupt(detail) if detail.contains("42")),
        "{err}"
    );
}

const HOST: &str = "https://sideshow.jpl.nasa.gov/pub/iono_daily";

const DAY_OPERATIONS: StoredDayOperations<IonexStore, GlobalIonosphereMaps> = StoredDayOperations {
    insert_a_day,
    read_a_day,
    indexed_days,
};

/// The archive's day index, which is where a delete records that it is
/// part-way through.
const DAYS: GroupPath<'static> = GroupPath(schema::DAYS_GROUP);
