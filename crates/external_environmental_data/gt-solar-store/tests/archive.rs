//! Round-trip index days through a real archive file in a temp directory.

use std::path::Path;

use chrono::{Datelike as _, NaiveDate};
use gt_hdf5_archive::day_index;
use gt_hdf5_archive::prune::{
    DeclinedRecovery, DeleteState, InterruptedDelete, InterruptedDeleteRecovery, PruneProgress,
};
use gt_hdf5_archive::test_util;
use gt_hdf5_archive::{ReadOnlyDayArchive as _, WritableDayArchive as _};
use gt_solar::GeomagneticIndex;
use gt_solar::activity::GeomagneticActivity;
use gt_solar::series::{Hp30Sample, Hp30Series, KpSample, KpSeries, KpStatus};
use gt_solar_store::schema::IndexArchiveLayout as _;
use gt_solar_store::{FILE_NAME, ReadOnlySolarStore, SolarStore, SolarStoreError, schema};
use gt_test_utils::day_archive::conformance::{self, StoredDayOperations};
use gt_test_utils::day_archive::{self, ColumnName, GroupPath};
use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{SignedDuration, Span, Timestamp};
use rstest::rstest;

fn day(offset: i64) -> Date {
    Date::constant(2024, 5, 10)
        .checked_add(Span::new().days(offset))
        .unwrap_or(Date::constant(2024, 5, 10))
}

fn chrono_date(day: Date) -> NaiveDate {
    NaiveDate::from_ymd_opt(
        i32::from(day.year()),
        u32::from(day.month().cast_unsigned()),
        u32::from(day.day().cast_unsigned()),
    )
    .unwrap_or_default()
}

fn jiff_date(day: NaiveDate) -> Result<Date, String> {
    let year = i16::try_from(day.year()).map_err(|err| format!("{day} year: {err}"))?;
    let month = i8::try_from(day.month()).map_err(|err| format!("{day} month: {err}"))?;
    let day_of_month = i8::try_from(day.day()).map_err(|err| format!("{day} day: {err}"))?;
    Date::new(year, month, day_of_month).map_err(|err| format!("{day}: {err}"))
}

fn fetched_at() -> Timestamp {
    Timestamp::from_second(day_archive::fetched_at().timestamp()).unwrap_or(Timestamp::UNIX_EPOCH)
}

fn period_start(day: Date, period: i32, index: GeomagneticIndex) -> Timestamp {
    Offset::UTC
        .to_timestamp(day.at(0, 0, 0, 0))
        .unwrap_or(Timestamp::UNIX_EPOCH)
        .checked_add(index.period_length() * period)
        .unwrap_or(Timestamp::UNIX_EPOCH)
}

fn activity(index: GeomagneticIndex, value: f64) -> Option<GeomagneticActivity> {
    GeomagneticActivity::from_published_value(index, value)
}

/// A day of Kp: eight three-hourly periods, the last two still nowcast and one
/// of them a period the service published no value for.
fn kp_day(day: Date) -> KpSeries {
    let samples = (0..8)
        .map(|period| KpSample {
            period_start: period_start(day, period, GeomagneticIndex::Kp),
            activity: if period == 6 {
                None
            } else {
                activity(GeomagneticIndex::Kp, 2.0 + f64::from(period) / 3.0)
            },
            status: if period < 6 {
                KpStatus::Definitive
            } else {
                KpStatus::Nowcast
            },
        })
        .collect();
    KpSeries { samples }
}

/// A day of Hp30: 48 half-hourly periods, one of them without a value and one
/// above the ceiling Kp is capped at.
fn hp30_day(day: Date) -> Hp30Series {
    let samples = (0..48)
        .map(|period| Hp30Sample {
            period_start: period_start(day, period, GeomagneticIndex::Hp30),
            activity: match period {
                17 => None,
                20 => activity(GeomagneticIndex::Hp30, 11.333),
                _ => activity(GeomagneticIndex::Hp30, f64::from(period) / 8.0),
            },
        })
        .collect();
    Hp30Series { samples }
}

fn insert_a_kp_day(store: &SolarStore, day: NaiveDate) -> Result<KpSeries, String> {
    let day = jiff_date(day)?;
    let series = kp_day(day);
    store
        .insert_or_replace_kp_day(day, HOST, fetched_at(), &series)
        .map_err(|err| format!("store Kp {day}: {err}"))?;
    Ok(series)
}

fn read_a_kp_day(store: &SolarStore, day: NaiveDate) -> Result<Option<KpSeries>, String> {
    store
        .kp_series(jiff_date(day)?)
        .map_err(|err| format!("read Kp {day}: {err}"))
}

fn indexed_kp_days(store: &SolarStore) -> Result<Vec<NaiveDate>, String> {
    indexed_days(store, GeomagneticIndex::Kp)
}

fn insert_an_hp30_day(store: &SolarStore, day: NaiveDate) -> Result<Hp30Series, String> {
    let day = jiff_date(day)?;
    let series = hp30_day(day);
    store
        .insert_or_replace_hp30_day(day, HOST, fetched_at(), &series)
        .map_err(|err| format!("store Hp30 {day}: {err}"))?;
    Ok(series)
}

fn read_an_hp30_day(store: &SolarStore, day: NaiveDate) -> Result<Option<Hp30Series>, String> {
    store
        .hp30_series(jiff_date(day)?)
        .map_err(|err| format!("read Hp30 {day}: {err}"))
}

fn indexed_hp30_days(store: &SolarStore) -> Result<Vec<NaiveDate>, String> {
    indexed_days(store, GeomagneticIndex::Hp30)
}

fn indexed_days(store: &SolarStore, index: GeomagneticIndex) -> Result<Vec<NaiveDate>, String> {
    Ok(store
        .archived_days(index)
        .map_err(|err| format!("{index} days: {err}"))?
        .into_iter()
        .map(|entry| chrono_date(entry.day))
        .collect())
}

#[test]
fn a_new_archive_holds_neither_index() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    for index in [GeomagneticIndex::Kp, GeomagneticIndex::Hp30] {
        assert!(store.archived_days(index).expect("days").is_empty());
        assert!(!store.contains(index, day(0)).expect("contains"));
    }
    assert_eq!(store.kp_series(day(0)).expect("kp"), None);
    assert_eq!(store.hp30_series(day(0)).expect("hp30"), None);
}

/// Values, gaps and per-value statuses all survive the round trip.
#[test]
fn a_kp_day_round_trips_with_its_statuses_and_gaps() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    let written = kp_day(day(0));
    store
        .insert_or_replace_kp_day(day(0), HOST, fetched_at(), &written)
        .expect("store");

    let read = store.kp_series(day(0)).expect("kp").expect("archived");
    assert_eq!(read, written);
    assert_eq!(
        read.samples.iter().filter(|s| s.activity.is_none()).count(),
        1
    );
    assert_eq!(
        read.samples
            .iter()
            .filter(|s| s.status == KpStatus::Nowcast)
            .count(),
        2
    );
}

#[test]
fn an_hp30_day_round_trips_with_its_gaps() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    let written = hp30_day(day(0));
    store
        .insert_or_replace_hp30_day(day(0), HOST, fetched_at(), &written)
        .expect("store");

    let read = store.hp30_series(day(0)).expect("hp30").expect("archived");
    assert_eq!(read, written);
    assert_eq!(
        read.peak_activity().map(GeomagneticActivity::value),
        Some(11.333),
        "an Hp30 value above the Kp ceiling is stored as published"
    );
}

/// One day can hold both indices, which are archived apart.
#[test]
fn one_day_holds_both_indices_independently() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    store
        .insert_or_replace_kp_day(day(0), HOST, fetched_at(), &kp_day(day(0)))
        .expect("store kp");

    assert!(store.contains(GeomagneticIndex::Kp, day(0)).expect("kp"));
    assert!(
        !store
            .contains(GeomagneticIndex::Hp30, day(0))
            .expect("hp30")
    );
    assert_eq!(store.hp30_series(day(0)).expect("hp30"), None);

    store
        .insert_or_replace_hp30_day(day(0), HOST, fetched_at(), &hp30_day(day(0)))
        .expect("store hp30");
    assert_eq!(
        store.kp_series(day(0)).expect("kp"),
        Some(kp_day(day(0))),
        "storing Hp30 leaves the day's Kp untouched"
    );
}

/// A day already archived is stored again when GFZ revises its nowcast
/// values.
#[test]
fn storing_a_day_again_replaces_what_was_archived() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    store
        .insert_or_replace_kp_day(day(0), HOST, fetched_at(), &kp_day(day(0)))
        .expect("store nowcast");

    let revised = KpSeries {
        samples: kp_day(day(0))
            .samples
            .into_iter()
            .map(|sample| KpSample {
                status: KpStatus::Definitive,
                ..sample
            })
            .collect(),
    };
    let revised_at = fetched_at()
        .checked_add(SignedDuration::from_hours(24))
        .expect("revised timestamp");
    store
        .insert_or_replace_kp_day(day(0), HOST, revised_at, &revised)
        .expect("store revision");

    assert_eq!(store.kp_series(day(0)).expect("kp"), Some(revised));
    let days = store
        .archived_days(GeomagneticIndex::Kp)
        .expect("archived days");
    assert_eq!(days.len(), 1, "the day is indexed once");
    assert_eq!(days.first().map(|entry| entry.fetched_at), Some(revised_at));
}

/// A replacement of a different length must not spill into the days around it.
#[test]
fn replacing_a_day_leaves_the_days_around_it_alone() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    for offset in [0, 1, 2] {
        store
            .insert_or_replace_kp_day(day(offset), HOST, fetched_at(), &kp_day(day(offset)))
            .expect("store");
    }

    let partial = KpSeries {
        samples: kp_day(day(1)).samples.into_iter().take(3).collect(),
    };
    store
        .insert_or_replace_kp_day(day(1), HOST, fetched_at(), &partial)
        .expect("store partial");

    assert_eq!(store.kp_series(day(0)).expect("kp"), Some(kp_day(day(0))));
    assert_eq!(store.kp_series(day(1)).expect("kp"), Some(partial));
    assert_eq!(store.kp_series(day(2)).expect("kp"), Some(kp_day(day(2))));
}

/// Store order does not determine read order.
#[test]
fn archived_days_come_back_oldest_first_with_their_provenance() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    for offset in [2, 0, 1] {
        store
            .insert_or_replace_hp30_day(day(offset), HOST, fetched_at(), &hp30_day(day(offset)))
            .expect("store");
    }

    let archived = store
        .archived_days(GeomagneticIndex::Hp30)
        .expect("archived days");
    assert_eq!(
        archived
            .iter()
            .map(|entry| entry.day)
            .collect::<Vec<Date>>(),
        [day(0), day(1), day(2)]
    );
    let first = archived.first().expect("one day");
    assert_eq!(first.samples, 48);
    assert_eq!(first.host, HOST);
    assert_eq!(first.fetched_at, fetched_at());
}

/// A window the service returned with no periods is still an archived day,
/// distinct from one never fetched.
#[test]
fn a_day_with_no_samples_is_still_archived() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    let empty = Hp30Series { samples: vec![] };
    store
        .insert_or_replace_hp30_day(day(0), HOST, fetched_at(), &empty)
        .expect("store");

    assert!(
        store
            .contains(GeomagneticIndex::Hp30, day(0))
            .expect("contains")
    );
    assert_eq!(store.hp30_series(day(0)).expect("hp30"), Some(empty));
}

/// Both threads write through the one archive: the lock serializes each
/// store's read-append-index sequence.
#[test]
fn days_stored_from_two_threads_both_reach_the_archive() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    let store = &store;
    std::thread::scope(|scope| {
        for offset in [0, 1] {
            scope.spawn(move || {
                store
                    .insert_or_replace_kp_day(day(offset), HOST, fetched_at(), &kp_day(day(offset)))
                    .expect("store");
            });
        }
    });

    let days: Vec<Date> = store
        .archived_days(GeomagneticIndex::Kp)
        .expect("archived days")
        .into_iter()
        .map(|entry| entry.day)
        .collect();
    assert_eq!(days, [day(0), day(1)]);
    assert_eq!(
        store.kp_series(day(1)).expect("second day"),
        Some(kp_day(day(1)))
    );
}

#[test]
fn an_archive_reopens_with_its_days() {
    conformance::an_archive_reopens_with_its_days(&KP_DAY_OPERATIONS, chrono_date(day(0)));
}

#[rstest]
#[case::before_epoch(NaiveDate::from_ymd_opt(1969, 12, 31))]
#[case::hp30_coverage_start(NaiveDate::from_ymd_opt(1985, 1, 1))]
#[case::far_future(NaiveDate::from_ymd_opt(2999, 1, 1))]
fn any_date_round_trips_through_the_day_index(#[case] date: Option<NaiveDate>) {
    conformance::any_date_round_trips_through_the_day_index(
        &HP30_DAY_OPERATIONS,
        date.expect("date"),
    );
}

#[test]
fn a_newer_schema_is_rejected() {
    conformance::a_newer_schema_is_rejected::<SolarStore>();
}

/// Samples appended without an index entry, which is what an interrupted
/// store leaves, are cut when the archive is reopened.
#[test]
fn unindexed_samples_are_dropped_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE_NAME);
    {
        let store = SolarStore::open_or_create(&path).unwrap();
        store
            .insert_or_replace_kp_day(day(0), HOST, fetched_at(), &kp_day(day(0)))
            .unwrap();
    }
    {
        let file = hdf5::File::open_rw(&path).unwrap();
        let group = file
            .group(&GeomagneticIndex::Kp.samples_group_path())
            .unwrap();
        for &name in GeomagneticIndex::Kp.sample_columns() {
            let dataset = group.dataset(name).unwrap();
            let rows = dataset.shape().first().copied().unwrap_or_default();
            dataset.resize([rows + 5]).unwrap();
        }
    }

    let reopened = SolarStore::open_or_create(&path).unwrap();
    assert_eq!(
        reopened.kp_series(day(0)).unwrap(),
        Some(kp_day(day(0))),
        "the archived day survives"
    );
    let file = hdf5::File::open(&path).unwrap();
    let rows = file
        .group(&GeomagneticIndex::Kp.samples_group_path())
        .unwrap()
        .dataset(schema::SAMPLE_PERIOD_START)
        .unwrap()
        .shape()
        .first()
        .copied()
        .unwrap_or_default();
    assert_eq!(rows, 8, "the unindexed samples are gone");
}

/// Columns shorter than the index means archived samples are missing, which no
/// recovery can invent.
#[test]
fn a_column_shorter_than_the_index_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE_NAME);
    {
        let store = SolarStore::open_or_create(&path).unwrap();
        store
            .insert_or_replace_kp_day(day(0), HOST, fetched_at(), &kp_day(day(0)))
            .unwrap();
    }
    {
        let file = hdf5::File::open_rw(&path).unwrap();
        file.group(&GeomagneticIndex::Kp.samples_group_path())
            .unwrap()
            .dataset(schema::SAMPLE_ACTIVITY)
            .unwrap()
            .resize([1])
            .unwrap();
    }

    let err = SolarStore::open_or_create(&path).expect_err("truncated column");
    assert!(matches!(err, SolarStoreError::Corrupt(_)), "{err}");
}

/// A code the schema does not define is reported as an inconsistent archive.
#[rstest]
#[case::activity_presence(
    schema::SAMPLE_ACTIVITY_PRESENCE,
    8,
    "Kp sample 0 has activity presence code 8"
)]
#[case::status(schema::SAMPLE_KP_STATUS, 5, "Kp sample 0 has status code 5")]
fn an_undecodable_sample_is_reported(
    #[case] column: &str,
    #[case] code: u8,
    #[case] expected: &str,
) {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    store
        .insert_or_replace_kp_day(day(0), HOST, fetched_at(), &kp_day(day(0)))
        .unwrap();
    {
        let file = hdf5::File::open_rw(store.path()).unwrap();
        file.group(&GeomagneticIndex::Kp.samples_group_path())
            .unwrap()
            .dataset(column)
            .unwrap()
            .write_slice(&[code], 0..1)
            .unwrap();
    }

    let err = store.kp_series(day(0)).expect_err("undecodable sample");
    assert_eq!(
        err.to_string(),
        format!("archive is inconsistent: {expected}")
    );
}

/// Kp is defined up to 9: a stored value above it reads back as an
/// inconsistent archive.
#[test]
fn an_activity_outside_the_published_range_is_reported() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    store
        .insert_or_replace_kp_day(day(0), HOST, fetched_at(), &kp_day(day(0)))
        .unwrap();
    {
        let file = hdf5::File::open_rw(store.path()).unwrap();
        file.group(&GeomagneticIndex::Kp.samples_group_path())
            .unwrap()
            .dataset(schema::SAMPLE_ACTIVITY)
            .unwrap()
            .write_slice(&[11.333_f64], 0..1)
            .unwrap();
    }

    let err = store.kp_series(day(0)).expect_err("out of range");
    assert_eq!(
        err.to_string(),
        "archive is inconsistent: Kp sample 0 is 11.333, outside the range Kp is published in"
    );
}

/// Both series lose the days before the cutoff, and a day either of them held
/// counts once.
#[test]
fn deleting_days_before_a_cutoff_covers_both_series() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    for offset in 0..3 {
        store
            .insert_or_replace_kp_day(day(offset), HOST, fetched_at(), &kp_day(day(offset)))
            .expect("store kp");
    }
    // Hp30 is one day behind, so the oldest two days are Kp alone.
    for offset in 2..3 {
        store
            .insert_or_replace_hp30_day(day(offset), HOST, fetched_at(), &hp30_day(day(offset)))
            .expect("store hp30");
    }

    let removed = store
        .delete_days_before(chrono_date(day(2)), None)
        .expect("delete days");

    assert_eq!(removed, 2);
    assert_eq!(store.kp_series(day(0)).expect("kp"), None);
    assert_eq!(store.kp_series(day(1)).expect("kp"), None);
    assert_eq!(
        store.kp_series(day(2)).expect("kp"),
        Some(kp_day(day(2))),
        "the surviving Kp day lost its samples"
    );
    assert_eq!(
        store.hp30_series(day(2)).expect("hp30"),
        Some(hp30_day(day(2))),
        "the surviving Hp30 day lost its samples"
    );
}

/// Both indices are rewritten as one run: the Hp30 half carries on from where
/// the Kp half stopped, and the total covers the columns of both.
#[test]
fn a_delete_counts_the_columns_of_both_indices_as_one_run() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().expect("store");
    for offset in 0..3 {
        store
            .insert_or_replace_kp_day(day(offset), HOST, fetched_at(), &kp_day(day(offset)))
            .expect("store kp");
        store
            .insert_or_replace_hp30_day(day(offset), HOST, fetched_at(), &hp30_day(day(offset)))
            .expect("store hp30");
    }
    let reported = std::cell::RefCell::new(Vec::new());

    let report = |progress: PruneProgress| reported.borrow_mut().push(progress);
    store
        .delete_days_before(chrono_date(day(2)), Some(&report))
        .expect("delete days");

    let reported = reported.into_inner();
    test_util::assert_progress_ran_to_completion(&reported);
    let first = reported.first().expect("a delete reports before it starts");
    assert!(
        reported
            .iter()
            .all(|progress| progress.columns_total == first.columns_total),
        "the total changed part way through: {reported:?}"
    );
    let last = reported.last().expect("a delete reports as it finishes");
    assert!(
        last.columns_total > reported.len() / 2,
        "the total looks like one index rather than both: {reported:?}"
    );
}

#[test]
fn deleting_every_day_empties_the_archive() {
    conformance::deleting_every_day_empties_the_archive(
        &KP_DAY_OPERATIONS,
        &[
            chrono_date(day(0)),
            chrono_date(day(1)),
            chrono_date(day(2)),
        ],
    );
}

#[test]
fn deleting_every_day_empties_both_series() {
    let (_dir, store) = day_archive::store_in_a_temp_dir::<SolarStore>().unwrap();
    store
        .insert_or_replace_kp_day(day(0), HOST, fetched_at(), &kp_day(day(0)))
        .expect("store kp");
    store
        .insert_or_replace_hp30_day(day(0), HOST, fetched_at(), &hp30_day(day(0)))
        .expect("store hp30");

    let removed = store.delete_all_days(None).expect("delete all");

    assert_eq!(removed, 1, "the day both series held counts once");
    for index in [GeomagneticIndex::Kp, GeomagneticIndex::Hp30] {
        assert!(store.archived_days(index).expect("days").is_empty());
    }
    assert_eq!(store.kp_series(day(0)).expect("kp"), None);
    assert_eq!(store.hp30_series(day(0)).expect("hp30"), None);
}

/// Two Kp days and two Hp30 days, one day archived for both indices.
fn archive_with_both_indices(path: &Path) -> Result<(), String> {
    let store = SolarStore::open_or_create(path).map_err(|err| format!("open: {err}"))?;
    for offset in 0..2 {
        store
            .insert_or_replace_kp_day(day(offset), HOST, fetched_at(), &kp_day(day(offset)))
            .map_err(|err| format!("store Kp: {err}"))?;
        store
            .insert_or_replace_hp30_day(
                day(offset + 1),
                HOST,
                fetched_at(),
                &hp30_day(day(offset + 1)),
            )
            .map_err(|err| format!("store Hp30: {err}"))?;
    }
    Ok(())
}

/// The days recovering discards are those of the index the delete was
/// interrupted in: a delete runs through the Kp index and the Hp30 index in
/// turn. The settled index keeps its days, the day both hold included.
#[test]
fn an_interrupted_index_reports_its_own_days_alone() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    archive_with_both_indices(&path).expect("archive");
    day_archive::mark_delete_in_flight(&path, GroupPath(&GeomagneticIndex::Kp.days_group_path()))
        .expect("mark the delete");

    let interrupted = ReadOnlySolarStore::interrupted_delete_at(&path).expect("inspect");

    assert_eq!(interrupted, Some(InterruptedDelete { archived_days: 2 }));
    let store = SolarStore::open_or_create(&path).expect("open accepting the recovery");
    assert!(
        store
            .archived_days(GeomagneticIndex::Kp)
            .expect("Kp days")
            .is_empty()
    );
    assert_eq!(
        store
            .archived_days(GeomagneticIndex::Hp30)
            .expect("Hp30 days")
            .into_iter()
            .map(|archived| archived.day)
            .collect::<Vec<Date>>(),
        [day(1), day(2)]
    );
}

/// A delete interrupted after it reached the second index leaves both marked.
/// A day archived for both counts once: it is one day the user loses.
#[test]
fn a_day_both_interrupted_indices_hold_counts_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    archive_with_both_indices(&path).expect("archive");
    for index in [GeomagneticIndex::Kp, GeomagneticIndex::Hp30] {
        day_archive::mark_delete_in_flight(&path, GroupPath(&index.days_group_path()))
            .expect("mark the delete");
    }

    let interrupted = ReadOnlySolarStore::interrupted_delete_at(&path).expect("inspect");

    assert_eq!(interrupted, Some(InterruptedDelete { archived_days: 3 }));
}

/// Write access taken from an instance part-way through a delete must not
/// discard its days behind the user's back. One interrupted index declines the
/// whole archive, and both indices are left exactly as they were.
#[test]
fn declining_recovery_leaves_the_interrupted_archive_as_it_was() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    archive_with_both_indices(&path).expect("archive");
    day_archive::mark_delete_in_flight(&path, GroupPath(&GeomagneticIndex::Hp30.days_group_path()))
        .expect("mark the delete");

    let declined =
        SolarStore::open_or_create_with_recovery_choice(&path, InterruptedDeleteRecovery::Decline)
            .expect_err("the archive is unavailable until the recovery is accepted");

    assert!(
        matches!(
            declined,
            SolarStoreError::DeclinedRecovery(DeclinedRecovery(InterruptedDelete {
                archived_days: 2
            }))
        ),
        "{declined:#}"
    );
    assert_eq!(
        day_archive::delete_state(&path, GroupPath(&GeomagneticIndex::Hp30.days_group_path()))
            .expect("state"),
        DeleteState::InFlight
    );
    assert_eq!(
        day_archive::delete_state(&path, GroupPath(&GeomagneticIndex::Kp.days_group_path()))
            .expect("state"),
        DeleteState::Settled
    );
    for index in [GeomagneticIndex::Kp, GeomagneticIndex::Hp30] {
        assert_eq!(
            day_archive::column_rows(
                &path,
                GroupPath(&index.days_group_path()),
                ColumnName(day_index::DAY)
            )
            .expect("indexed days"),
            2
        );
    }
}

#[test]
fn a_settled_archive_reports_no_interrupted_delete() {
    conformance::a_settled_archive_reports_no_interrupted_delete(
        &KP_DAY_OPERATIONS,
        chrono_date(day(0)),
    );
}

const HOST: &str = "https://kp.gfz.de";

/// A conformance case runs over the operations of the index it pins. The
/// archive keeps a day index per geomagnetic index.
const KP_DAY_OPERATIONS: StoredDayOperations<SolarStore, KpSeries> = StoredDayOperations {
    insert_a_day: insert_a_kp_day,
    read_a_day: read_a_kp_day,
    indexed_days: indexed_kp_days,
};

const HP30_DAY_OPERATIONS: StoredDayOperations<SolarStore, Hp30Series> = StoredDayOperations {
    insert_a_day: insert_an_hp30_day,
    read_a_day: read_an_hp30_day,
    indexed_days: indexed_hp30_days,
};
