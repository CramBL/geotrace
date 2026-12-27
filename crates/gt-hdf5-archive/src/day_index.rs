//! The day index an archive keys its rows by.
//!
//! One row per stored day: which rows of the data columns the day holds, when
//! it was fetched, and which host served it. One entry turns a day into one
//! slice of every data column, a day's rows being contiguous.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use hdf5::Group;
use hdf5::types::VarLenUnicode;
use jiff::Timestamp;
use jiff::civil::Date;

use crate::prune::DeleteState;
use crate::{ArchiveError, Column, ColumnFormat, dates};

/// One stored day, as the index holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayEntry {
    pub day: Date,
    pub rows: u32,
    pub fetched_at: Timestamp,
    pub host: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexedDayEntry {
    pub row: usize,
    pub entry: DayEntry,
}

/// Where a day's rows sit in the data columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowPlacement {
    pub offset: u64,
    pub rows: u32,
}

/// The day index of one archive, or of one series within it.
pub struct DayIndex<'a> {
    group: &'a Group,
}

impl<'a> DayIndex<'a> {
    pub const fn new(group: &'a Group) -> Self {
        Self { group }
    }

    /// Create the index columns, and the attribute a delete marks its progress
    /// in ([`crate::prune`]).
    pub fn create_columns(group: &Group, format: ColumnFormat) -> Result<(), ArchiveError> {
        Column::create::<i32>(group, DAY, format)?;
        Column::create::<u64>(group, OFFSET, format)?;
        Column::create::<u32>(group, COUNT, format)?;
        Column::create::<i64>(group, FETCHED_AT, format)?;
        Column::create_strings(group, HOST, format)?;
        DeleteState::Settled.write(group)
    }

    /// Every stored day, oldest first.
    pub fn entries(&self) -> Result<Vec<DayEntry>, ArchiveError> {
        Ok(self
            .entries_with_rows()?
            .into_iter()
            .map(|indexed| indexed.entry)
            .collect())
    }

    /// Every stored day with its pre-sort row index in the day columns, oldest
    /// first.
    pub fn entries_with_rows(&self) -> Result<Vec<IndexedDayEntry>, ArchiveError> {
        let days: Vec<i32> = Column::new(self.group, DAY).read()?;
        let counts: Vec<u32> = Column::new(self.group, COUNT).read()?;
        let fetched: Vec<i64> = Column::new(self.group, FETCHED_AT).read()?;
        let hosts: Vec<VarLenUnicode> = Column::new(self.group, HOST).read()?;
        if counts.len() != days.len() || fetched.len() != days.len() || hosts.len() != days.len() {
            return Err(ArchiveError::Corrupt(format!(
                "day index columns disagree: {} days, {} counts, {} timestamps, {} hosts",
                days.len(),
                counts.len(),
                fetched.len(),
                hosts.len()
            )));
        }

        let mut entries: Vec<IndexedDayEntry> = Vec::with_capacity(days.len());
        for (row, &day) in days.iter().enumerate() {
            let (Some(&rows), Some(&fetched_at), Some(host)) =
                (counts.get(row), fetched.get(row), hosts.get(row))
            else {
                return Err(ArchiveError::Corrupt(format!("day row {row} is short")));
            };
            entries.push(IndexedDayEntry {
                row,
                entry: DayEntry {
                    day: dates::date_from_epoch_days(day)?,
                    rows,
                    fetched_at: dates::timestamp_from_seconds(fetched_at)?,
                    host: host.as_str().to_owned(),
                },
            });
        }
        entries.sort_by_key(|indexed| indexed.entry.day);
        Ok(entries)
    }

    pub fn archived_dates(&self) -> Result<BTreeSet<Date>, ArchiveError> {
        let days: Vec<i32> = Column::new(self.group, DAY).read()?;
        days.into_iter().map(dates::date_from_epoch_days).collect()
    }

    /// Which row of the index holds `day`.
    pub fn row_of(&self, day: Date) -> Result<Option<usize>, ArchiveError> {
        let target = dates::epoch_days_from_date(day)?;
        let stored: Vec<i32> = Column::new(self.group, DAY).read()?;
        Ok(stored.iter().position(|&indexed| indexed == target))
    }

    /// Which rows of the index hold the dates in `requested` that are stored,
    /// oldest first.
    pub fn rows_of(&self, requested: &BTreeSet<Date>) -> Result<Vec<(Date, usize)>, ArchiveError> {
        if requested.is_empty() {
            return Ok(Vec::new());
        }
        let mut wanted: BTreeMap<i32, Date> = BTreeMap::new();
        for &day in requested {
            wanted.insert(dates::epoch_days_from_date(day)?, day);
        }
        let stored: Vec<i32> = Column::new(self.group, DAY).read()?;
        let mut found: BTreeMap<Date, usize> = BTreeMap::new();
        for (row, &epoch_days) in stored.iter().enumerate() {
            if let Some(&day) = wanted.get(&epoch_days) {
                found.entry(day).or_insert(row);
            }
        }
        Ok(found.into_iter().collect())
    }

    /// Which rows of the data columns belong to `day`.
    pub fn extent_of(&self, day: Date) -> Result<Option<Range<usize>>, ArchiveError> {
        let Some(row) = self.row_of(day)? else {
            return Ok(None);
        };
        self.extent_at_row(row, day).map(Some)
    }

    pub fn extent_at_row(&self, row: usize, day: Date) -> Result<Range<usize>, ArchiveError> {
        let offset = read_single_extent_value::<u64>(self.group, OFFSET, row, day)?;
        let count = read_single_extent_value::<u32>(self.group, COUNT, row, day)?;
        decode_extent(day, offset, count)
    }

    /// Which rows of the data columns belong to each `(day, row)` pair, in
    /// input order.
    pub fn extents_at_rows(
        &self,
        day_rows: &[(Date, usize)],
    ) -> Result<Vec<Range<usize>>, ArchiveError> {
        if day_rows.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<usize> = day_rows.iter().map(|&(_, row)| row).collect();
        let offsets: Vec<u64> = Column::new(self.group, OFFSET).open()?.read_rows(&rows)?;
        let counts: Vec<u32> = Column::new(self.group, COUNT).open()?.read_rows(&rows)?;
        let mut extents = Vec::with_capacity(day_rows.len());
        for (position, &(day, row)) in day_rows.iter().enumerate() {
            let (Some(&offset), Some(&count)) = (offsets.get(position), counts.get(position))
            else {
                return Err(ArchiveError::Corrupt(format!(
                    "{day} is indexed at row {row} but has no extent"
                )));
            };
            extents.push(decode_extent(day, offset, count)?);
        }
        Ok(extents)
    }

    /// Point `day` at `placement`, adding the day to the index if it is not
    /// there yet.
    ///
    /// Rows a replaced entry pointed at stay in the data columns with nothing
    /// referring to them.
    pub fn insert_or_replace(
        &self,
        day: Date,
        placement: RowPlacement,
        fetched_at: Timestamp,
        host: &str,
    ) -> Result<(), ArchiveError> {
        let stored_host = host
            .parse::<VarLenUnicode>()
            .map_err(|err| ArchiveError::Corrupt(format!("host {host:?}: {err}")))?;
        match self.row_of(day)? {
            Some(row) => {
                Column::new(self.group, OFFSET).write_row(row, placement.offset)?;
                Column::new(self.group, COUNT).write_row(row, placement.rows)?;
                Column::new(self.group, FETCHED_AT).write_row(row, fetched_at.as_second())?;
                Column::new(self.group, HOST).write_row(row, stored_host)
            }
            None => {
                Column::new(self.group, DAY).append(&[dates::epoch_days_from_date(day)?])?;
                Column::new(self.group, OFFSET).append(&[placement.offset])?;
                Column::new(self.group, COUNT).append(&[placement.rows])?;
                Column::new(self.group, FETCHED_AT).append(&[fetched_at.as_second()])?;
                Column::new(self.group, HOST).append(&[stored_host])
            }
        }
    }

    /// Returns `Ok(true)` when any of `columns` has rows past the end of the
    /// index, or `Err` when any column has fewer rows than the index reaches.
    pub fn has_unindexed_rows(
        &self,
        data: &Group,
        columns: &[&str],
        archive_name: &str,
    ) -> Result<bool, ArchiveError> {
        Ok(!self
            .check_unindexed_rows(data, columns, archive_name)?
            .columns_with_extra
            .is_empty())
    }

    /// Cut rows past the end of the index from each of `columns`.
    ///
    /// An interrupted store leaves rows no day refers to: data columns are
    /// appended before the day that owns them is indexed. Columns *shorter*
    /// than the index means indexed rows are missing, which is not recoverable
    /// and is reported instead.
    pub fn drop_unindexed_rows(
        &self,
        data: &Group,
        columns: &[&str],
        archive_name: &str,
    ) -> Result<(), ArchiveError> {
        let check = self.check_unindexed_rows(data, columns, archive_name)?;
        for column in check.columns_with_extra {
            log::warn!(
                "Dropping {} unindexed rows from {archive_name} column {:?}",
                column.extra_rows,
                column.name
            );
            Column::new(data, column.name).truncate(check.indexed)?;
        }
        Ok(())
    }

    fn check_unindexed_rows<'b>(
        &self,
        data: &Group,
        columns: &[&'b str],
        archive_name: &str,
    ) -> Result<UnindexedCheck<'b>, ArchiveError> {
        let indexed = self.rows_reached()?;
        let mut columns_with_extra = Vec::new();
        for &name in columns {
            let rows = Column::new(data, name).rows()?;
            if rows < indexed {
                return Err(ArchiveError::Corrupt(format!(
                    "{archive_name} column {name} holds {rows} rows but the day index reaches {indexed}"
                )));
            }
            if rows > indexed {
                columns_with_extra.push(UnindexedColumn {
                    name,
                    extra_rows: rows - indexed,
                });
            }
        }
        Ok(UnindexedCheck {
            indexed,
            columns_with_extra,
        })
    }

    /// How far into the data columns the index reaches.
    fn rows_reached(&self) -> Result<usize, ArchiveError> {
        let offsets: Vec<u64> = Column::new(self.group, OFFSET).read()?;
        let counts: Vec<u32> = Column::new(self.group, COUNT).read()?;
        let mut reached: usize = 0;
        for (&offset, &count) in offsets.iter().zip(&counts) {
            let end = usize::try_from(offset + u64::from(count))
                .map_err(|err| ArchiveError::Corrupt(format!("day extent {offset}: {err}")))?;
            reached = reached.max(end);
        }
        Ok(reached)
    }
}

struct UnindexedColumn<'a> {
    name: &'a str,
    extra_rows: usize,
}

struct UnindexedCheck<'a> {
    indexed: usize,
    columns_with_extra: Vec<UnindexedColumn<'a>>,
}

fn decode_extent(day: Date, offset: u64, count: u32) -> Result<Range<usize>, ArchiveError> {
    let start = usize::try_from(offset)
        .map_err(|err| ArchiveError::Corrupt(format!("{day} offset {offset}: {err}")))?;
    let count = usize::try_from(count)
        .map_err(|err| ArchiveError::Corrupt(format!("{day} count {count}: {err}")))?;
    let end = start.checked_add(count).ok_or_else(|| {
        ArchiveError::Corrupt(format!("{day} extent {start} + {count} overflows"))
    })?;
    Ok(start..end)
}

fn read_single_extent_value<T: hdf5::H5Type + Copy>(
    group: &Group,
    column: &str,
    row: usize,
    day: Date,
) -> Result<T, ArchiveError> {
    let dataset = group.dataset(column)?;
    let available = crate::dataset_rows(&dataset, column)?;
    if row >= available {
        return Err(ArchiveError::Corrupt(format!(
            "{day} is indexed at row {row} but has no extent"
        )));
    }
    dataset
        .read_slice_1d::<T, _>(row..row + 1)?
        .first()
        .copied()
        .ok_or_else(|| {
            ArchiveError::Corrupt(format!("{day} is indexed at row {row} but has no extent"))
        })
}

/// Days since the Unix epoch, per stored day.
pub const DAY: &str = "day";
/// First row of the day in the data columns.
pub const OFFSET: &str = "offset";
/// How many rows the day holds.
pub const COUNT: &str = "count";
/// When the day was fetched, Unix seconds.
pub const FETCHED_AT: &str = "fetched_at";
/// Host that served the day.
pub const HOST: &str = "host";
