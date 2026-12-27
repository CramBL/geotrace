//! Removing days from an archive in place, and recovering from a removal that
//! was interrupted.
//!
//! An [`ArchiveLayout`] names everything one day index owns: the columns
//! holding one value per indexed day, and the levels of row columns its
//! entries reach into. Removing days cuts the index entries and moves the
//! surviving rows of every level down to close the gaps they leave.
//!
//! # What a delete gives back
//!
//! An archive file is created tracking its free space in pages
//! ([`crate::ArchiveFile::create`]), so the space a delete frees is what the
//! days stored after it are written into. The file itself rarely gets shorter:
//! libhdf5 only hands back what sits at the very end of it, and the rows and
//! headers a delete rewrites are placed wherever its free space manager puts
//! them. Measured over ten stored days of a published interference day, of
//! which five were deleted and five stored again: 729 KB filled, 659 KB after
//! the delete, 729 KB again after the five new days.
//!
//! # Recovering an interrupted delete
//!
//! [`DELETE_IN_FLIGHT_ATTR`] on the day index group is set for as long as the
//! rows are moving, and [`ArchiveLayout::recover_interrupted_delete`] reads it
//! on open. While it is set, nothing in the archive can be read: the data
//! columns hold rows of two layouts and the index may name either. Recovery
//! therefore drops every day of that index, which is downloaded again as it is
//! needed. What an entry never does is name rows that are not its own.
//!
//! [`ArchiveLayout::interrupted_delete`] reads the same attribute and reports
//! what recovering it would discard, without writing to the file, for a caller
//! that offers the choice before opening.

use std::ops::Range;

use hdf5::filters::Filter;
use hdf5::types::VarLenUnicode;
use hdf5::{Dataset, Extents, Group, SimpleExtents};
use jiff::civil::Date;

use crate::day_index;
use crate::{ArchiveError, Column, DatasetShape, attributes, dates};

/// An interrupted delete found in an index, and what recovering it costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptedDelete {
    /// Archived days recovering discards, every one of which is downloaded
    /// again as it is needed.
    pub archived_days: usize,
}

/// Whether an open recovers an interrupted delete it finds, or leaves the
/// archive as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptedDeleteRecovery {
    Decline,
    Recover,
}

/// An archive left unopened because the caller declined to recover the
/// interrupted delete it holds. The file is untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "an interrupted delete was left unrecovered: the archive is unavailable until the {} \
     archived days it holds are discarded",
    .0.archived_days
)]
pub struct DeclinedRecovery(pub InterruptedDelete);

/// Whether a delete is part-way through the index it is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteState {
    InFlight,
    Settled,
}

impl DeleteState {
    const fn code(self) -> i64 {
        match self {
            Self::Settled => 0,
            Self::InFlight => 1,
        }
    }

    /// What `index` records. An index written before the archive carried the
    /// attribute reads as settled, and so does one carrying a code the
    /// attribute does not define.
    pub fn of(index: &Group) -> Self {
        match attributes::read_i64(index, DELETE_IN_FLIGHT_ATTR) {
            Some(code) if code == Self::InFlight.code() => Self::InFlight,
            Some(_) | None => Self::Settled,
        }
    }

    /// Write the state and push the file to storage.
    ///
    /// The attribute has to reach the file before the rows a delete moves
    /// after it: the recovery reads one against the other. The flush covers a
    /// process that dies. A machine that loses power can still lose what the
    /// operating system had not written.
    pub fn write(self, index: &Group) -> Result<(), ArchiveError> {
        attributes::set_i64(index, DELETE_IN_FLIGHT_ATTR, self.code())?;
        Ok(index.file()?.flush()?)
    }
}

/// The columns of one level stating a range of rows of the level below it.
#[derive(Debug, Clone, Copy)]
pub struct ExtentColumns<'a> {
    /// Column holding the first row of the range.
    pub offset: &'a str,
    /// Column holding how many rows the range covers.
    pub count: &'a str,
}

/// One group of parallel columns the day entries reach into.
#[derive(Clone, Copy)]
pub struct RowLevel<'a> {
    pub group: &'a Group,
    /// Columns holding one value per row of this level, the extent columns
    /// aside.
    pub columns: &'a [&'a str],
    /// Set where every row of this level indexes a range of the next level's
    /// rows. Only the innermost level has none.
    pub extent: Option<ExtentColumns<'a>>,
}

impl<'a> RowLevel<'a> {
    /// Every column of the level, the extent columns included.
    fn all_columns(&self) -> Vec<&'a str> {
        let mut names = self.columns.to_vec();
        if let Some(extent) = self.extent {
            names.push(extent.count);
            names.push(extent.offset);
        }
        names
    }
}

/// How far a delete has got, in the columns it writes again.
///
/// One unit is one column written again holding only the rows the surviving
/// days name, which is where a delete spends its time. Every column counts as
/// its own unit: a level's extent columns, and the day index's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneProgress {
    pub columns_rewritten: usize,
    pub columns_total: usize,
}

impl PruneProgress {
    /// How far the delete has got, from 0 to 1. A delete with no column to
    /// rewrite reads as finished.
    pub fn fraction(self) -> f32 {
        if self.columns_total == 0 {
            return 1.0;
        }
        self.columns_rewritten as f32 / self.columns_total as f32
    }
}

/// Where a delete reports how far it has got, or [`None`] for a delete nothing
/// watches.
///
/// A trait object, not a generic parameter: callers reach a delete through a
/// `dyn` trait of their own, whose methods cannot be generic.
pub type PruneProgressSink<'a> = Option<&'a dyn Fn(PruneProgress)>;

/// Counts the columns a delete has rewritten, reporting each one it finishes.
struct ColumnRewriteProgress<'a> {
    sink: PruneProgressSink<'a>,
    progress: PruneProgress,
}

impl<'a> ColumnRewriteProgress<'a> {
    /// Report a delete about to rewrite `columns_total` columns, which shows
    /// how much there is to do before the first one is done.
    fn starting(columns_total: usize, sink: PruneProgressSink<'a>) -> Self {
        let counted = Self {
            sink,
            progress: PruneProgress {
                columns_rewritten: 0,
                columns_total,
            },
        };
        counted.report();
        counted
    }

    fn record_rewritten_column(&mut self) {
        self.progress.columns_rewritten += 1;
        self.report();
    }

    fn report(&self) {
        if let Some(sink) = self.sink {
            sink(self.progress);
        }
    }
}

/// Everything one day index owns, as the archive that keeps it lays it out.
#[derive(Clone, Copy)]
pub struct ArchiveLayout<'a> {
    /// Group the day index sits in.
    pub parent: &'a Group,
    /// Name of the day index group under [`Self::parent`].
    pub index_name: &'a str,
    /// Columns beside the day index holding one value per indexed day.
    pub day_columns: &'a [&'a str],
    /// The row levels the day entries reach, outermost first.
    pub levels: &'a [RowLevel<'a>],
}

impl ArchiveLayout<'_> {
    /// Remove every day before `cutoff`, reporting how many days went.
    pub fn delete_days_before(
        &self,
        cutoff: Date,
        report: PruneProgressSink<'_>,
    ) -> Result<usize, ArchiveError> {
        self.retain_days(|day| day >= cutoff, report)
    }

    /// Remove every archived day, reporting how many went.
    pub fn delete_all_days(&self, report: PruneProgressSink<'_>) -> Result<usize, ArchiveError> {
        self.retain_days(|_| false, report)
    }

    /// How many columns a delete of this layout writes again, which is what
    /// it counts its progress in: every row level's columns, and the day
    /// index's own.
    pub fn columns_a_delete_rewrites(&self) -> usize {
        // A level with no extent ends the rewrite, so one before the last
        // would leave the levels after it both unrewritten and uncounted.
        debug_assert!(
            self.levels
                .split_last()
                .is_none_or(|(_, before_last)| before_last
                    .iter()
                    .all(|level| level.extent.is_some())),
            "only the last row level may have no extent"
        );
        self.index_columns().len()
            + self
                .levels
                .iter()
                .map(|level| level.all_columns().len())
                .sum::<usize>()
    }

    /// What an interrupted delete left in this index, or [`None`] when the
    /// index is settled. A caller can weigh the recovery before it happens:
    /// this reads the index and writes nothing.
    pub fn interrupted_delete(&self) -> Result<Option<InterruptedDelete>, ArchiveError> {
        let index = self.parent.group(self.index_name)?;
        if DeleteState::of(&index) == DeleteState::Settled {
            return Ok(None);
        }
        Ok(Some(InterruptedDelete {
            archived_days: Column::new(&index, day_index::DAY).rows()?,
        }))
    }

    /// Bring an archive back to a state its index and rows agree on, after a
    /// removal that was interrupted.
    pub fn recover_interrupted_delete(&self, archive_name: &str) -> Result<(), ArchiveError> {
        let index = self.parent.group(self.index_name)?;
        if DeleteState::of(&index) == DeleteState::Settled {
            return Ok(());
        }
        let dropped = self.drop_every_day(&index)?;
        log::error!(
            "{archive_name}: a delete was interrupted while the rows were moving. Dropped the \
             {dropped} archived days it left behind, which are downloaded again as they are \
             needed."
        );
        DeleteState::Settled.write(&index)
    }

    /// Keep the days `keep` accepts and remove the rest, reporting how many
    /// went.
    fn retain_days(
        &self,
        keep: impl Fn(Date) -> bool,
        report: PruneProgressSink<'_>,
    ) -> Result<usize, ArchiveError> {
        let index = self.parent.group(self.index_name)?;
        let stored: Vec<i32> = Column::new(&index, day_index::DAY).read()?;
        let mut kept_rows: Vec<Range<usize>> = Vec::new();
        let mut kept_days: Vec<i32> = Vec::with_capacity(stored.len());
        for (row, &day) in stored.iter().enumerate() {
            if keep(dates::date_from_epoch_days(day)?) {
                kept_days.push(day);
                match kept_rows.last_mut() {
                    Some(last) if last.end == row => last.end = row + 1,
                    _ => kept_rows.push(row..row + 1),
                }
            }
        }
        let removed = stored.len() - kept_days.len();
        if removed == 0 {
            return Ok(0);
        }

        // The surviving entries, read before the rows they index start moving.
        let kept_days = ColumnValues::I32(kept_days);
        let day_offsets = ColumnValues::read_rows(&index.dataset(day_index::OFFSET)?, &kept_rows)?;
        let day_counts = ColumnValues::read_rows(&index.dataset(day_index::COUNT)?, &kept_rows)?;
        let kept_fetched_at =
            ColumnValues::read_rows(&index.dataset(day_index::FETCHED_AT)?, &kept_rows)?;
        let kept_hosts = ColumnValues::read_rows(&index.dataset(day_index::HOST)?, &kept_rows)?;
        let mut extra_day_entries: Vec<(&str, ColumnValues)> =
            Vec::with_capacity(self.day_columns.len());
        for &name in self.day_columns {
            extra_day_entries.push((
                name,
                ColumnValues::read_rows(&index.dataset(name)?, &kept_rows)?,
            ));
        }

        let mut progress =
            ColumnRewriteProgress::starting(self.columns_a_delete_rewrites(), report);
        DeleteState::InFlight.write(&index)?;
        let offsets = self.compact_rows(
            DayExtentColumns {
                offsets: &day_offsets,
                counts: &day_counts,
            },
            &mut progress,
        )?;
        let rebased_day_offsets = day_offsets.row_numbers_like(&offsets)?;
        for (name, surviving) in [
            (day_index::DAY, kept_days),
            (day_index::OFFSET, rebased_day_offsets),
            (day_index::COUNT, day_counts),
            (day_index::FETCHED_AT, kept_fetched_at),
            (day_index::HOST, kept_hosts),
        ]
        .into_iter()
        .chain(extra_day_entries)
        {
            surviving.overwrite(&Column::new(&index, name))?;
            progress.record_rewritten_column();
        }
        DeleteState::Settled.write(&index)?;
        Ok(removed)
    }

    /// Every column holding one value per indexed day.
    fn index_columns(&self) -> Vec<&str> {
        let mut names = vec![
            day_index::DAY,
            day_index::OFFSET,
            day_index::COUNT,
            day_index::FETCHED_AT,
            day_index::HOST,
        ];
        names.extend_from_slice(self.day_columns);
        names
    }

    /// Rewrite every data column with the surviving rows, reporting where each
    /// surviving day ends up.
    ///
    /// Every level is planned from its extent columns first: they hold one
    /// value per row of the level above, so reading them costs little. The
    /// rows are then moved one column at a time, which bounds what a delete
    /// holds in memory to a single column's surviving rows.
    fn compact_rows(
        &self,
        DayExtentColumns {
            offsets: day_offsets,
            counts: day_counts,
        }: DayExtentColumns<'_>,
        progress: &mut ColumnRewriteProgress<'_>,
    ) -> Result<Vec<u64>, ArchiveError> {
        let mut plans: Vec<RowPlan> = Vec::with_capacity(self.levels.len());
        let mut parent_group_and_extent: Option<(&Group, ExtentColumns<'_>)> = None;
        let mut parent_rows: Vec<Range<usize>> = Vec::new();
        for level in self.levels {
            let extents = match parent_group_and_extent {
                None => {
                    let offsets = day_offsets.to_row_numbers()?;
                    let counts = day_counts.to_row_numbers()?;
                    extents_from_columns(
                        ExtentColumns {
                            offset: day_index::OFFSET,
                            count: day_index::COUNT,
                        },
                        ExtentNumbers {
                            offsets: &offsets,
                            counts: &counts,
                        },
                    )?
                }
                Some((parent_group, parent_extent)) => {
                    read_extents(parent_group, parent_extent, &parent_rows)?
                }
            };
            let plan = RowPlan::of(&extents)?;
            parent_rows.clone_from(&plan.kept);
            plans.push(plan);
            let Some(extent) = level.extent else {
                break;
            };
            parent_group_and_extent = Some((level.group, extent));
        }

        for (position, level) in self.levels.iter().enumerate() {
            let Some(plan) = plans.get(position) else {
                break;
            };
            for name in level.columns {
                rewrite_column(level.group, name, &plan.kept, None)?;
                progress.record_rewritten_column();
            }
            if let Some(extent) = level.extent {
                rewrite_column(level.group, extent.count, &plan.kept, None)?;
                progress.record_rewritten_column();
                let below = plans
                    .get(position + 1)
                    .map(|below| below.offsets.as_slice());
                rewrite_column(level.group, extent.offset, &plan.kept, below)?;
                progress.record_rewritten_column();
            }
        }

        Ok(plans
            .first()
            .map(|plan| plan.offsets.clone())
            .unwrap_or_default())
    }

    /// Cut every column to nothing, the day index first so an interrupted
    /// clear leaves rows no entry names. Reports how many days went.
    fn drop_every_day(&self, index: &Group) -> Result<usize, ArchiveError> {
        let dropped = Column::new(index, day_index::DAY).rows()?;
        for name in self.index_columns() {
            Column::new(index, name).truncate(0)?;
        }
        for level in self.levels {
            for name in level.all_columns() {
                Column::new(level.group, name).truncate(0)?;
            }
        }
        Ok(dropped)
    }
}

/// How a column is chunked and filtered, read off the column itself so a
/// rewrite stores it the way the archive that created it declared.
struct ColumnLayout {
    chunk: Vec<usize>,
    filters: Vec<Filter>,
}

impl ColumnLayout {
    fn of(dataset: &Dataset) -> Result<Self, ArchiveError> {
        let chunk = dataset.chunk().ok_or_else(|| {
            ArchiveError::Corrupt(format!("column {} is not chunked", dataset.name()))
        })?;
        Ok(Self {
            chunk,
            filters: dataset.filters(),
        })
    }
}

/// Where the rows one level keeps end up once the gaps between them close.
struct RowPlan {
    /// First row each parent row's range moves to, in parent row order.
    offsets: Vec<u64>,
    /// The ranges to keep, in the order they are written back.
    kept: Vec<Range<usize>>,
}

impl RowPlan {
    /// Lay `extents` out end to end in ascending order of where they sit now,
    /// which keeps the rows in the order the archive stored them.
    fn of(extents: &[Range<usize>]) -> Result<Self, ArchiveError> {
        let mut order: Vec<usize> = (0..extents.len()).collect();
        order.sort_by_key(|&at| extents.get(at).map(|range| range.start));

        let mut offsets = vec![0_u64; extents.len()];
        let mut kept: Vec<Range<usize>> = Vec::new();
        let mut reached = 0_usize;
        for at in order {
            let (Some(range), Some(offset)) = (extents.get(at), offsets.get_mut(at)) else {
                return Err(ArchiveError::Corrupt(format!("row {at} has no extent")));
            };
            if range.start < kept.last().map_or(0, |last| last.end) {
                return Err(ArchiveError::Corrupt(format!(
                    "rows {}..{} overlap the rows before them",
                    range.start, range.end
                )));
            }
            *offset = u64::try_from(reached)
                .map_err(|err| ArchiveError::Corrupt(format!("row offset {reached}: {err}")))?;
            reached += range.len();
            match kept.last_mut() {
                Some(last) if last.end == range.start => last.end = range.end,
                _ => kept.push(range.clone()),
            }
        }
        Ok(Self { offsets, kept })
    }
}

struct DayExtentColumns<'a> {
    offsets: &'a ColumnValues,
    counts: &'a ColumnValues,
}

struct ExtentNumbers<'a> {
    offsets: &'a [u64],
    counts: &'a [u64],
}

/// The ranges `rows` of `group` name in the level below it.
fn read_extents(
    group: &Group,
    extent: ExtentColumns<'_>,
    rows: &[Range<usize>],
) -> Result<Vec<Range<usize>>, ArchiveError> {
    let offsets =
        ColumnValues::read_rows(&group.dataset(extent.offset)?, rows)?.into_row_numbers()?;
    let counts =
        ColumnValues::read_rows(&group.dataset(extent.count)?, rows)?.into_row_numbers()?;
    extents_from_columns(
        extent,
        ExtentNumbers {
            offsets: &offsets,
            counts: &counts,
        },
    )
}

fn extents_from_columns(
    extent: ExtentColumns<'_>,
    ExtentNumbers { offsets, counts }: ExtentNumbers<'_>,
) -> Result<Vec<Range<usize>>, ArchiveError> {
    if offsets.len() != counts.len() {
        return Err(ArchiveError::Corrupt(format!(
            "{} holds {} rows against {}'s {}",
            extent.offset,
            offsets.len(),
            extent.count,
            counts.len()
        )));
    }

    let mut extents = Vec::with_capacity(offsets.len());
    for (at, (&offset, &count)) in offsets.iter().zip(counts).enumerate() {
        let start = usize::try_from(offset)
            .map_err(|err| ArchiveError::Corrupt(format!("row {at} offset {offset}: {err}")))?;
        let rows = usize::try_from(count)
            .map_err(|err| ArchiveError::Corrupt(format!("row {at} count {count}: {err}")))?;
        let end = start.checked_add(rows).ok_or_else(|| {
            ArchiveError::Corrupt(format!("row {at} extent {start} + {rows} overflows"))
        })?;
        extents.push(start..end);
    }
    Ok(extents)
}

/// Rows lifted out of a column, in the type the column stores them as.
enum ColumnValues {
    F64(Vec<f64>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    Text(Vec<VarLenUnicode>),
    U32(Vec<u32>),
    U64(Vec<u64>),
    U8(Vec<u8>),
}

impl ColumnValues {
    /// Read `rows` out of `dataset`, in the order they are given.
    fn read_rows(dataset: &Dataset, rows: &[Range<usize>]) -> Result<Self, ArchiveError> {
        let stored = dataset.dtype()?;
        if stored.is::<i32>() {
            Ok(Self::I32(read_ranges(dataset, rows)?))
        } else if stored.is::<i64>() {
            Ok(Self::I64(read_ranges(dataset, rows)?))
        } else if stored.is::<u8>() {
            Ok(Self::U8(read_ranges(dataset, rows)?))
        } else if stored.is::<u32>() {
            Ok(Self::U32(read_ranges(dataset, rows)?))
        } else if stored.is::<u64>() {
            Ok(Self::U64(read_ranges(dataset, rows)?))
        } else if stored.is::<f64>() {
            Ok(Self::F64(read_ranges(dataset, rows)?))
        } else if stored.is::<VarLenUnicode>() {
            Ok(Self::Text(read_ranges(dataset, rows)?))
        } else {
            Err(ArchiveError::Corrupt(format!(
                "column {} holds a type an archive cannot store",
                dataset.name()
            )))
        }
    }

    /// Build replacement row numbers in `dataset`'s stored integer type after
    /// checking `kept` against `dataset`'s row count.
    fn rebased_row_numbers(
        dataset: &Dataset,
        kept: &[Range<usize>],
        numbers: &[u64],
    ) -> Result<Self, ArchiveError> {
        let stored = dataset.dtype()?;
        if !(stored.is::<i32>()
            || stored.is::<i64>()
            || stored.is::<u8>()
            || stored.is::<u32>()
            || stored.is::<u64>()
            || stored.is::<f64>()
            || stored.is::<VarLenUnicode>())
        {
            return Err(ArchiveError::Corrupt(format!(
                "column {} holds a type an archive cannot store",
                dataset.name()
            )));
        }
        validate_ranges(dataset, kept)?;
        if stored.is::<u64>() {
            Ok(Self::U64(numbers.to_vec()))
        } else if stored.is::<u32>() {
            u64s_to_u32s(numbers).map(Self::U32)
        } else {
            Err(ArchiveError::Corrupt(
                "an extent column holds a type that cannot number rows".to_owned(),
            ))
        }
    }

    /// Create the column under `name` and write these rows into it.
    fn create(&self, group: &Group, name: &str, layout: &ColumnLayout) -> Result<(), ArchiveError> {
        match self {
            Self::I32(values) => create_column(group, name, layout, values),
            Self::I64(values) => create_column(group, name, layout, values),
            Self::U8(values) => create_column(group, name, layout, values),
            Self::U32(values) => create_column(group, name, layout, values),
            Self::U64(values) => create_column(group, name, layout, values),
            Self::F64(values) => create_column(group, name, layout, values),
            Self::Text(values) => create_column(group, name, layout, values),
        }
    }

    /// Write these rows over the front of `column` and cut what was past them.
    fn overwrite(&self, column: &Column<'_>) -> Result<(), ArchiveError> {
        match self {
            Self::I32(values) => overwrite_column(column, values),
            Self::I64(values) => overwrite_column(column, values),
            Self::U8(values) => overwrite_column(column, values),
            Self::U32(values) => overwrite_column(column, values),
            Self::U64(values) => overwrite_column(column, values),
            Self::F64(values) => overwrite_column(column, values),
            Self::Text(values) => overwrite_column(column, values),
        }
    }

    fn to_row_numbers(&self) -> Result<Vec<u64>, ArchiveError> {
        match self {
            Self::U64(values) => Ok(values.clone()),
            Self::U32(values) => Ok(values.iter().copied().map(u64::from).collect()),
            Self::I32(_) | Self::I64(_) | Self::U8(_) | Self::F64(_) | Self::Text(_) => {
                Err(ArchiveError::Corrupt(
                    "an extent column holds a type that cannot number rows".to_owned(),
                ))
            }
        }
    }

    /// These rows as the row numbers an extent column addresses rows with.
    fn into_row_numbers(self) -> Result<Vec<u64>, ArchiveError> {
        match self {
            Self::U64(values) => Ok(values),
            Self::U32(values) => Ok(values.into_iter().map(u64::from).collect()),
            Self::I32(_) | Self::I64(_) | Self::U8(_) | Self::F64(_) | Self::Text(_) => {
                Err(ArchiveError::Corrupt(
                    "an extent column holds a type that cannot number rows".to_owned(),
                ))
            }
        }
    }

    /// `numbers` in the type this extent column stores row numbers as.
    fn row_numbers_like(&self, numbers: &[u64]) -> Result<Self, ArchiveError> {
        match self {
            Self::U64(_) => Ok(Self::U64(numbers.to_vec())),
            Self::U32(_) => u64s_to_u32s(numbers).map(Self::U32),
            Self::I32(_) | Self::I64(_) | Self::U8(_) | Self::F64(_) | Self::Text(_) => {
                Err(ArchiveError::Corrupt(
                    "an extent column holds a type that cannot number rows".to_owned(),
                ))
            }
        }
    }
}

fn u64s_to_u32s(numbers: &[u64]) -> Result<Vec<u32>, ArchiveError> {
    numbers
        .iter()
        .map(|&number| {
            u32::try_from(number)
                .map_err(|err| ArchiveError::Corrupt(format!("row number {number}: {err}")))
        })
        .collect()
}

fn validate_ranges(
    dataset: &Dataset,
    ranges: &[Range<usize>],
) -> Result<(DatasetShape, usize), ArchiveError> {
    let name = dataset.name();
    let shape = DatasetShape::of(dataset, &name)?;
    let mut total_rows = 0_usize;
    for range in ranges {
        if range.end > shape.rows {
            return Err(ArchiveError::Corrupt(format!(
                "{name} holds {} rows, requested {}..{}",
                shape.rows, range.start, range.end
            )));
        }
        total_rows += range.len();
    }
    Ok((shape, total_rows))
}

/// Read the rows `ranges` cover, rejecting a range past the end of `dataset`.
fn read_ranges<T: hdf5::H5Type + Clone>(
    dataset: &Dataset,
    ranges: &[Range<usize>],
) -> Result<Vec<T>, ArchiveError> {
    let (shape, total_rows) = validate_ranges(dataset, ranges)?;
    if total_rows == 0 {
        return Ok(Vec::new());
    }
    let mut non_empty = ranges.iter().filter(|range| !range.is_empty());
    if let (Some(only), None) = (non_empty.next(), non_empty.next()) {
        return crate::read_dataset_slice(dataset, only.clone(), shape);
    }
    let mut values = Vec::with_capacity(total_rows);
    for range in ranges {
        if range.is_empty() {
            continue;
        }
        values.extend(crate::read_dataset_slice::<T>(
            dataset,
            range.clone(),
            shape,
        )?);
    }
    Ok(values)
}

/// Write `name` again holding only the rows `kept` covers, in the layout it
/// was created with. `rebased_offsets` replaces the values of an extent
/// column, whose rows have moved with the level below it.
///
/// The column is freed first: the surviving rows are then written into the
/// space it held.
fn rewrite_column(
    group: &Group,
    name: &str,
    kept: &[Range<usize>],
    rebased_offsets: Option<&[u64]>,
) -> Result<(), ArchiveError> {
    let dataset = group.dataset(name)?;
    let layout = ColumnLayout::of(&dataset)?;
    let surviving = match rebased_offsets {
        Some(offsets) => ColumnValues::rebased_row_numbers(&dataset, kept, offsets)?,
        None => ColumnValues::read_rows(&dataset, kept)?,
    };
    drop(dataset);
    group.unlink(name)?;
    surviving.create(group, name, &layout)
}

fn create_column<T: hdf5::H5Type>(
    group: &Group,
    name: &str,
    layout: &ColumnLayout,
    values: &[T],
) -> Result<(), ArchiveError> {
    let dataset = group
        .new_dataset::<T>()
        .shape(Extents::Simple(SimpleExtents::resizable([values.len()])))
        .chunk(layout.chunk.clone())
        .set_filters(&layout.filters)
        .create(name)?;
    if !values.is_empty() {
        dataset.write_raw(values)?;
    }
    Ok(())
}

fn overwrite_column<T: hdf5::H5Type>(
    column: &Column<'_>,
    values: &[T],
) -> Result<(), ArchiveError> {
    column.write_rows(0, values)?;
    column.truncate(values.len())
}

/// Attribute of a day index group recording whether a delete is part-way
/// through it.
///
/// The index holds it from the moment it is created: an attribute added
/// later costs the file a header block past the rows a delete is about to
/// free, which pins the file's length.
pub const DELETE_IN_FLIGHT_ATTR: &str = "delete_in_flight";

#[cfg(test)]
mod tests {
    use std::slice;

    use hdf5::File;
    use tempfile::TempDir;

    use super::*;
    use crate::ColumnFormat;

    #[test]
    fn rebased_rewrite_rejects_out_of_bounds_kept_range() {
        let dir = TempDir::new().expect("temp dir");
        let file = File::create(dir.path().join("rebased.h5")).expect("create");
        let group = file.create_group("maps").expect("group");
        let format = ColumnFormat {
            chunk_rows: 8,
            deflate_level: 1,
        };
        Column::create::<u64>(&group, "offset", format).expect("column");
        Column::new(&group, "offset")
            .append(&[0_u64, 10])
            .expect("append");

        let err = rewrite_column(
            &group,
            "offset",
            slice::from_ref(&(0..3)),
            Some(&[0, 5, 10]),
        )
        .expect_err("truncated offset column");
        assert!(
            err.to_string().contains("holds 2 rows, requested 0..3"),
            "{err}"
        );
    }

    #[test]
    fn row_plan_coalesces_adjacent_extents_and_preserves_empty_extent_checks() {
        let plan = RowPlan::of(&[5..10, 0..5, 10..10, 15..20]).expect("plan");
        assert_eq!(plan.offsets, [5, 0, 10, 10]);
        assert_eq!(plan.kept, [0..10, 15..20]);

        let standalone_empty = RowPlan::of(&[0..4, 10..10]).expect("plan with empty");
        assert_eq!(standalone_empty.offsets, [0, 4]);
        assert_eq!(standalone_empty.kept, [0..4, 10..10]);
    }
}
