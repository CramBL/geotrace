//! The geomagnetic index archive: fetched index days, accumulated on disk.
//!
//! A day already archived costs no request: one HDF5 file holds every Kp and
//! Hp30 day ever fetched, queried per day. See [`schema`] for the layout.
//!
//! An archived day can be stored again: GFZ publishes Kp nowcast values and
//! replaces them with definitive ones once every station has reported.

use std::collections::BTreeSet;
use std::ops::{Deref, Range};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike as _, NaiveDate, Utc};
use gt_hdf5_archive::day_index::{self, DayIndex, RowPlacement};
use gt_hdf5_archive::prune::{
    ArchiveLayout, DeclinedRecovery, InterruptedDelete, PruneProgress, PruneProgressSink, RowLevel,
};
use gt_hdf5_archive::{
    ArchiveError, ArchiveFile, ArchiveFileBeingOpened, Column, OpenArchive, ReadOnlyDayArchive,
    StoredPresence, WritableDayArchive, attributes,
};
use gt_solar::GeomagneticIndex;
use gt_solar::activity::GeomagneticActivity;
use gt_solar::series::{Hp30Sample, Hp30Series, IndexSample, IndexSeries, KpSample, KpSeries};
use hdf5::Group;
use jiff::Timestamp;
use jiff::civil::Date;
use parking_lot::Mutex;
use strum::IntoEnumIterator as _;

use crate::schema::{IndexArchiveLayout as _, StoredKpStatus};

pub mod schema;

#[derive(Debug, thiserror::Error)]
pub enum SolarStoreError {
    #[error("archive error: {0}")]
    Backend(String),

    #[error("archive is inconsistent: {0}")]
    Corrupt(String),

    #[error(transparent)]
    DeclinedRecovery(#[from] DeclinedRecovery),

    #[error("another process has the archive open")]
    HeldByAnotherProcess,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("archive schema version {found} is newer than supported {supported}")]
    SchemaTooNew { found: i64, supported: i64 },
}

gt_hdf5_archive::impl_day_archive_error!(SolarStoreError);

impl From<ArchiveError> for SolarStoreError {
    fn from(err: ArchiveError) -> Self {
        match err {
            ArchiveError::Backend(message) => Self::Backend(message),
            ArchiveError::Io(err) => Self::Io(err),
            ArchiveError::SchemaTooNew { found, supported } => {
                Self::SchemaTooNew { found, supported }
            }
            ArchiveError::Corrupt(message) => Self::Corrupt(message),
            ArchiveError::HeldByAnotherProcess => Self::HeldByAnotherProcess,
        }
    }
}

impl From<hdf5::Error> for SolarStoreError {
    fn from(err: hdf5::Error) -> Self {
        ArchiveError::from(err).into()
    }
}

/// One index's entry for one day in the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedIndexDay {
    pub day: Date,
    /// Samples stored for the day, periods without a value included.
    pub samples: u32,
    pub fetched_at: Timestamp,
    /// Host that served it.
    pub host: String,
}

/// The geomagnetic index archive with no method that writes to the file, as
/// [`Self::open_existing_read_only`] opens it.
#[derive(Debug)]
pub struct ReadOnlySolarStore {
    /// Every operation holds the lock for its whole sequence:
    /// [`SolarStore::insert_or_replace_kp_day`] reads a column length,
    /// resizes, appends, and writes the day index last, and a caller reading
    /// between those steps sees samples that no index entry names.
    archive: Mutex<ArchiveFile>,
    /// Held beside the lock: a caller reading the archive's path never waits
    /// for a delete rewriting it.
    path: PathBuf,
}

impl ReadOnlyDayArchive for ReadOnlySolarStore {
    type Error = SolarStoreError;

    const SCHEMA_VERSION_ATTR: &'static str = schema::SCHEMA_VERSION_ATTR;
    const CURRENT_SCHEMA_VERSION: i64 = schema::CURRENT_SCHEMA_VERSION;
    const FILE_NAME: &'static str = crate::FILE_NAME;

    fn from_archive_file(archive: ArchiveFileBeingOpened) -> Self {
        let archive = archive.into_archive_file();
        Self {
            path: archive.path().to_owned(),
            archive: Mutex::new(archive),
        }
    }

    /// An interrupted delete in either index is reported for the archive: the
    /// two indices share the file, and a delete runs through both.
    ///
    /// The count covers the days of the interrupted indices alone, a day both
    /// of them hold counting once: recovery discards the interrupted indices
    /// whole while a settled index keeps its days.
    fn interrupted_delete_in(
        archive: &mut ArchiveFile,
    ) -> Result<Option<InterruptedDelete>, SolarStoreError> {
        let file = archive.open_read_only()?;
        let mut interrupted = false;
        let mut discarded_epoch_days: BTreeSet<i32> = BTreeSet::new();
        for index in GeomagneticIndex::iter() {
            if with_layout(&file, index, |layout| layout.interrupted_delete())?.is_none() {
                continue;
            }
            interrupted = true;
            let days = file.group(&index.days_group_path())?;
            discarded_epoch_days.extend(Column::new(&days, day_index::DAY).read::<i32>()?);
        }
        Ok(interrupted.then_some(InterruptedDelete {
            archived_days: discarded_epoch_days.len(),
        }))
    }
}

impl ReadOnlySolarStore {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every day archived for `index`, oldest first.
    pub fn archived_days(
        &self,
        index: GeomagneticIndex,
    ) -> Result<Vec<ArchivedIndexDay>, SolarStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(&index.days_group_path())?;
        DayIndex::new(&days)
            .entries()?
            .into_iter()
            .map(|entry| {
                Ok(ArchivedIndexDay {
                    day: jiff_date(entry.day)?,
                    samples: entry.rows,
                    fetched_at: jiff_timestamp(entry.fetched_at)?,
                    host: entry.host,
                })
            })
            .collect()
    }

    /// Whether `day` is archived for `index`.
    pub fn contains(&self, index: GeomagneticIndex, day: Date) -> Result<bool, SolarStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(&index.days_group_path())?;
        Ok(DayIndex::new(&days).row_of(chrono_date(day)?)?.is_some())
    }

    /// The Kp archived for `day`, or [`None`] if the day is not archived.
    pub fn kp_series(&self, day: Date) -> Result<Option<KpSeries>, SolarStoreError> {
        self.day_series(day)
    }

    /// The Hp30 archived for `day`, or [`None`] if the day is not archived.
    pub fn hp30_series(&self, day: Date) -> Result<Option<Hp30Series>, SolarStoreError> {
        self.day_series(day)
    }

    fn day_series<S: ArchivedSample>(
        &self,
        day: Date,
    ) -> Result<Option<IndexSeries<S>>, SolarStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(&S::INDEX.days_group_path())?;
        let Some(rows) = DayIndex::new(&days).extent_of(chrono_date(day)?)? else {
            return Ok(None);
        };
        let group = file.group(&S::INDEX.samples_group_path())?;
        Ok(Some(IndexSeries {
            samples: S::read_samples(&group, rows)?,
        }))
    }
}

/// The geomagnetic index archive, which reads through [`ReadOnlySolarStore`]
/// and adds [`Self::insert_or_replace_kp_day`] and
/// [`Self::insert_or_replace_hp30_day`] beside the deletes of
/// [`WritableDayArchive`].
///
/// It holds a Kp index and an Hp30 index: deleting days removes them from
/// both, and a day both held counts once in the number reported.
#[derive(Debug)]
pub struct SolarStore {
    inner: ReadOnlySolarStore,
}

impl Deref for SolarStore {
    type Target = ReadOnlySolarStore;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl WritableDayArchive for SolarStore {
    type Error = SolarStoreError;

    type ReadOnly = ReadOnlySolarStore;

    fn from_archive_file(archive: ArchiveFileBeingOpened) -> Self {
        Self {
            inner: ReadOnlySolarStore::from_archive_file(archive),
        }
    }

    fn create_with_empty_columns(
        archive: &mut ArchiveFileBeingOpened,
    ) -> Result<(), SolarStoreError> {
        let file = archive.archive_file_mut().create()?;
        attributes::write_i64(
            &file,
            schema::SCHEMA_VERSION_ATTR,
            schema::CURRENT_SCHEMA_VERSION,
        )?;

        for index in GeomagneticIndex::iter() {
            let samples = file.create_group(&index.samples_group_path())?;
            Column::create::<i64>(&samples, schema::SAMPLE_PERIOD_START, schema::SAMPLE_FORMAT)?;
            Column::create::<f64>(&samples, schema::SAMPLE_ACTIVITY, schema::SAMPLE_FORMAT)?;
            Column::create::<u8>(
                &samples,
                schema::SAMPLE_ACTIVITY_PRESENCE,
                schema::SAMPLE_FORMAT,
            )?;
            if index.publishes_status() {
                Column::create::<u8>(&samples, schema::SAMPLE_KP_STATUS, schema::SAMPLE_FORMAT)?;
            }

            let days = file.create_group(&index.days_group_path())?;
            DayIndex::create_columns(&days, schema::DAY_FORMAT)?;
        }
        Ok(())
    }

    fn recover_interrupted_delete(
        archive: &mut ArchiveFileBeingOpened,
    ) -> Result<(), SolarStoreError> {
        let file = archive.archive_file_mut().open_read_write()?;
        for index in GeomagneticIndex::iter() {
            with_layout(&file, index, |layout| {
                layout.recover_interrupted_delete(&archive_name(index))
            })?;
        }
        Ok(())
    }

    fn drop_unindexed_rows(archive: &mut ArchiveFileBeingOpened) -> Result<(), SolarStoreError> {
        let file = archive.archive_file_mut().open_read_write()?;
        for index in GeomagneticIndex::iter() {
            let days = file.group(&index.days_group_path())?;
            let samples = file.group(&index.samples_group_path())?;
            DayIndex::new(&days).drop_unindexed_rows(
                &samples,
                index.sample_columns(),
                &archive_name(index),
            )?;
        }
        Ok(())
    }

    fn delete_days_before(
        &self,
        cutoff: NaiveDate,
        report: PruneProgressSink<'_>,
    ) -> Result<usize, SolarStoreError> {
        self.delete_from_both_indices(DeletedDays::Before(cutoff), report)
    }

    fn delete_all_days(&self, report: PruneProgressSink<'_>) -> Result<usize, SolarStoreError> {
        self.delete_from_both_indices(DeletedDays::Every, report)
    }
}

impl SolarStore {
    /// Delete `deleted` from each index in turn, counting the columns of both
    /// as one run: the second index continues the count where the first stopped.
    fn delete_from_both_indices(
        &self,
        deleted: DeletedDays,
        report: PruneProgressSink<'_>,
    ) -> Result<usize, SolarStoreError> {
        let mut archive = self.inner.archive.lock();
        let file = archive.open_read_write()?;
        let mut columns_of_index: Vec<(GeomagneticIndex, usize)> = Vec::new();
        for index in GeomagneticIndex::iter() {
            let columns =
                with_layout(
                    &file,
                    index,
                    |layout| Ok(layout.columns_a_delete_rewrites()),
                )?;
            columns_of_index.push((index, columns));
        }
        let columns_total: usize = columns_of_index.iter().map(|(_, columns)| columns).sum();

        let mut columns_before = 0;
        let mut removed: BTreeSet<NaiveDate> = BTreeSet::new();
        for (index, columns) in columns_of_index {
            let days = file.group(&index.days_group_path())?;
            removed.extend(
                DayIndex::new(&days)
                    .entries()?
                    .into_iter()
                    .map(|entry| entry.day)
                    .filter(|day| deleted.covers(*day)),
            );
            drop(days);
            let forwarded = |progress: PruneProgress| {
                if let Some(report) = report {
                    report(PruneProgress {
                        columns_rewritten: columns_before + progress.columns_rewritten,
                        columns_total,
                    });
                }
            };
            with_layout(&file, index, |layout| {
                deleted.delete_from(layout, Some(&forwarded))
            })?;
            columns_before += columns;
        }
        Ok(removed.len())
    }

    /// Store `series` as the Kp of `day`, served by `host`, replacing whatever
    /// was archived for that day.
    ///
    /// The day is the key the series is read back under. A window requested
    /// midnight to midnight also returns the following day's first period,
    /// and the archive stores whichever samples it is given.
    pub fn insert_or_replace_kp_day(
        &self,
        day: Date,
        host: &str,
        fetched_at: Timestamp,
        series: &KpSeries,
    ) -> Result<(), SolarStoreError> {
        self.insert_or_replace_day(day, host, fetched_at, &series.samples)
    }

    /// Store `series` as the Hp30 of `day`, served by `host`, replacing
    /// whatever was archived for that day.
    pub fn insert_or_replace_hp30_day(
        &self,
        day: Date,
        host: &str,
        fetched_at: Timestamp,
        series: &Hp30Series,
    ) -> Result<(), SolarStoreError> {
        self.insert_or_replace_day(day, host, fetched_at, &series.samples)
    }

    fn insert_or_replace_day<S: ArchivedSample>(
        &self,
        day: Date,
        host: &str,
        fetched_at: Timestamp,
        samples: &[S],
    ) -> Result<(), SolarStoreError> {
        let index = S::INDEX;
        let mut archive = self.inner.archive.lock();
        let file = archive.open_read_write()?;
        let group = file.group(&index.samples_group_path())?;

        let offset = Column::new(&group, schema::SAMPLE_PERIOD_START).rows()?;
        S::append_samples(&group, samples)?;

        let placement = RowPlacement {
            offset: u64::try_from(offset).map_err(|err| {
                SolarStoreError::Corrupt(format!("{index} sample offset {offset}: {err}"))
            })?,
            rows: u32::try_from(samples.len()).map_err(|err| {
                SolarStoreError::Corrupt(format!("{index} {day} has too many samples: {err}"))
            })?,
        };

        // The day index goes last: samples an interrupted store leaves
        // behind stay unindexed, and the next open cuts them.
        let days = file.group(&index.days_group_path())?;
        DayIndex::new(&days).insert_or_replace(
            chrono_date(day)?,
            placement,
            chrono_timestamp(fetched_at)?,
            host,
        )?;
        Ok(())
    }
}

/// One index's sample type, and the columns the archive writes it to.
trait ArchivedSample: IndexSample + Sized {
    fn append_samples(group: &Group, samples: &[Self]) -> Result<(), SolarStoreError>;

    fn read_samples(group: &Group, rows: Range<usize>) -> Result<Vec<Self>, SolarStoreError>;
}

impl ArchivedSample for KpSample {
    fn append_samples(group: &Group, samples: &[Self]) -> Result<(), SolarStoreError> {
        append_period_columns(group, samples)?;
        let statuses: Vec<u8> = samples
            .iter()
            .map(|sample| StoredKpStatus::from(sample.status).code())
            .collect();
        Ok(Column::new(group, schema::SAMPLE_KP_STATUS).append(&statuses)?)
    }

    fn read_samples(group: &Group, rows: Range<usize>) -> Result<Vec<Self>, SolarStoreError> {
        let codes: Vec<u8> =
            Column::new(group, schema::SAMPLE_KP_STATUS).read_slice(rows.clone())?;
        read_period_columns(Self::INDEX, group, rows)?
            .into_iter()
            .enumerate()
            .map(|(position, period)| {
                let Some(&code) = codes.get(position) else {
                    return Err(SolarStoreError::Corrupt(format!(
                        "Kp sample {position} has no status"
                    )));
                };
                let status = StoredKpStatus::from_code(code).ok_or_else(|| {
                    SolarStoreError::Corrupt(format!("Kp sample {position} has status code {code}"))
                })?;
                Ok(Self {
                    period_start: period.start,
                    activity: period.activity,
                    status: status.into(),
                })
            })
            .collect()
    }
}

impl ArchivedSample for Hp30Sample {
    fn append_samples(group: &Group, samples: &[Self]) -> Result<(), SolarStoreError> {
        append_period_columns(group, samples)
    }

    fn read_samples(group: &Group, rows: Range<usize>) -> Result<Vec<Self>, SolarStoreError> {
        Ok(read_period_columns(Self::INDEX, group, rows)?
            .into_iter()
            .map(|period| Self {
                period_start: period.start,
                activity: period.activity,
            })
            .collect())
    }
}

/// One period as the columns every index shares hold it.
#[derive(Debug, Clone, Copy)]
struct StoredPeriod {
    start: Timestamp,
    activity: Option<GeomagneticActivity>,
}

fn append_period_columns<S: IndexSample>(
    group: &Group,
    samples: &[S],
) -> Result<(), SolarStoreError> {
    let starts: Vec<i64> = samples
        .iter()
        .map(|sample| sample.period_start().as_second())
        .collect();
    let activities: Vec<f64> = samples
        .iter()
        .map(|sample| {
            sample.activity().map_or(
                schema::UNPUBLISHED_ACTIVITY_FILL,
                GeomagneticActivity::value,
            )
        })
        .collect();
    let presence: Vec<u8> = samples
        .iter()
        .map(|sample| StoredPresence::of(&sample.activity()).code())
        .collect();

    Column::new(group, schema::SAMPLE_PERIOD_START).append(&starts)?;
    Column::new(group, schema::SAMPLE_ACTIVITY).append(&activities)?;
    Ok(Column::new(group, schema::SAMPLE_ACTIVITY_PRESENCE).append(&presence)?)
}

fn read_period_columns(
    index: GeomagneticIndex,
    group: &Group,
    rows: Range<usize>,
) -> Result<Vec<StoredPeriod>, SolarStoreError> {
    let starts: Vec<i64> =
        Column::new(group, schema::SAMPLE_PERIOD_START).read_slice(rows.clone())?;
    let activities: Vec<f64> =
        Column::new(group, schema::SAMPLE_ACTIVITY).read_slice(rows.clone())?;
    let presence: Vec<u8> =
        Column::new(group, schema::SAMPLE_ACTIVITY_PRESENCE).read_slice(rows)?;

    starts
        .iter()
        .enumerate()
        .map(|(position, &start)| {
            let (Some(&value), Some(&code)) = (activities.get(position), presence.get(position))
            else {
                return Err(SolarStoreError::Corrupt(format!(
                    "{index} sample {position} has no value"
                )));
            };
            let presence = StoredPresence::from_code(code).ok_or_else(|| {
                SolarStoreError::Corrupt(format!(
                    "{index} sample {position} has activity presence code {code}"
                ))
            })?;
            let activity = match presence {
                StoredPresence::Unpublished => None,
                StoredPresence::Published => Some(
                    GeomagneticActivity::from_published_value(index, value).ok_or_else(|| {
                        SolarStoreError::Corrupt(format!(
                            "{index} sample {position} is {value}, outside the range {index} is published in"
                        ))
                    })?,
                ),
            };
            Ok(StoredPeriod {
                start: timestamp_from_seconds(start)?,
                activity,
            })
        })
        .collect()
}

/// The days one delete removes from an index.
#[derive(Debug, Clone, Copy)]
enum DeletedDays {
    Before(NaiveDate),
    Every,
}

impl DeletedDays {
    fn covers(self, day: NaiveDate) -> bool {
        match self {
            Self::Before(cutoff) => day < cutoff,
            Self::Every => true,
        }
    }

    fn delete_from(
        self,
        layout: &ArchiveLayout<'_>,
        report: PruneProgressSink<'_>,
    ) -> Result<usize, ArchiveError> {
        match self {
            Self::Before(cutoff) => layout.delete_days_before(cutoff, report),
            Self::Every => layout.delete_all_days(report),
        }
    }
}

/// The index's archive, as messages about its columns name it.
fn archive_name(index: GeomagneticIndex) -> String {
    format!("geomagnetic archive {index}")
}

/// Run `act` against one index's layout: its day index over its sample
/// columns.
fn with_layout<T>(
    file: &OpenArchive<'_>,
    index: GeomagneticIndex,
    act: impl FnOnce(&ArchiveLayout<'_>) -> Result<T, ArchiveError>,
) -> Result<T, SolarStoreError> {
    let samples = file.group(&index.samples_group_path())?;
    let levels = [RowLevel {
        group: &samples,
        columns: index.sample_columns(),
        extent: None,
    }];
    Ok(act(&ArchiveLayout {
        parent: file,
        index_name: &index.days_group_path(),
        day_columns: &[],
        levels: &levels,
    })?)
}

fn timestamp_from_seconds(seconds: i64) -> Result<Timestamp, SolarStoreError> {
    Timestamp::from_second(seconds)
        .map_err(|err| SolarStoreError::Corrupt(format!("timestamp {seconds}: {err}")))
}

fn chrono_date(day: Date) -> Result<NaiveDate, SolarStoreError> {
    NaiveDate::from_ymd_opt(
        i32::from(day.year()),
        u32::from(day.month().cast_unsigned()),
        u32::from(day.day().cast_unsigned()),
    )
    .ok_or_else(|| SolarStoreError::Corrupt(format!("{day} is out of date range")))
}

fn jiff_date(day: NaiveDate) -> Result<Date, SolarStoreError> {
    let year = i16::try_from(day.year())
        .map_err(|err| SolarStoreError::Corrupt(format!("{day} year: {err}")))?;
    let month = i8::try_from(day.month())
        .map_err(|err| SolarStoreError::Corrupt(format!("{day} month: {err}")))?;
    let day_of_month = i8::try_from(day.day())
        .map_err(|err| SolarStoreError::Corrupt(format!("{day} day: {err}")))?;
    Date::new(year, month, day_of_month)
        .map_err(|err| SolarStoreError::Corrupt(format!("{day}: {err}")))
}

fn chrono_timestamp(timestamp: Timestamp) -> Result<DateTime<Utc>, SolarStoreError> {
    let nanos = timestamp.subsec_nanosecond();
    let (seconds, subsec_nanos) = if nanos < 0 {
        (
            timestamp.as_second() - 1,
            (nanos + NANOS_PER_SECOND).cast_unsigned(),
        )
    } else {
        (timestamp.as_second(), nanos.cast_unsigned())
    };
    DateTime::from_timestamp(seconds, subsec_nanos)
        .ok_or_else(|| SolarStoreError::Corrupt(format!("{timestamp} is out of timestamp range")))
}

fn jiff_timestamp(timestamp: DateTime<Utc>) -> Result<Timestamp, SolarStoreError> {
    Timestamp::new(
        timestamp.timestamp(),
        timestamp
            .timestamp_subsec_nanos()
            .min((NANOS_PER_SECOND - 1).cast_unsigned())
            .cast_signed(),
    )
    .map_err(|err| SolarStoreError::Corrupt(format!("{timestamp}: {err}")))
}

const NANOS_PER_SECOND: i32 = 1_000_000_000;

/// Name of the archive file, joined to the data directory by the caller.
pub const FILE_NAME: &str = "geomagnetic.h5";
