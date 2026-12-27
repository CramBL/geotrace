//! Column storage for the day-keyed HDF5 archives.
//!
//! An archive holds one extensible dataset per field, and a day index whose
//! entries name a contiguous run of rows. [`ArchiveFile`] is the file itself,
//! [`Column`] the dataset access all archives share, [`day_index`] the row
//! bookkeeping. Which columns exist, and what they mean, belongs to each
//! archive.

use std::ops::Range;

use hdf5::filters::Filter;
use hdf5::types::VarLenUnicode;
use hdf5::{Dataset, Extents, Group, Selection, SimpleExtents};

pub use archive_file::{ArchiveFile, FileSpaceMigration, OpenArchive};
pub use day_archive::{
    ArchiveFileBeingOpened, DayArchiveError, ReadOnlyDayArchive, SchemaVersions, WritableDayArchive,
};
pub use usage::{ArchiveUsage, ArchivedDaySpan};

mod archive_file;
pub mod attributes;
pub mod dates;
pub mod day_archive;
pub mod day_index;
mod open_retry;
pub mod prune;
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
mod usage;

/// Why an archive access failed. Each archive converts this into its own
/// error type.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("archive error: {0}")]
    Backend(String),

    #[error("archive is inconsistent: {0}")]
    Corrupt(String),

    /// Another process has the file open. libhdf5 takes an OS lock for the
    /// duration of an open, readers included.
    #[error("another process has the archive open")]
    HeldByAnotherProcess,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("archive schema version {found} is newer than supported {supported}")]
    SchemaTooNew { found: i64, supported: i64 },
}

/// A lock conflict is the one failure the hdf5 crate reports structurally, as
/// [`hdf5::MinorErrorCode::CantLockFile`]. Every other one arrives as its
/// message.
impl From<hdf5::Error> for ArchiveError {
    fn from(err: hdf5::Error) -> Self {
        if err.contains_minor(hdf5::MinorErrorCode::CantLockFile) {
            return Self::HeldByAnotherProcess;
        }
        Self::Backend(err.to_string())
    }
}

/// Whether the value column beside it holds one the source published.
///
/// A column that can hold a gap is stored as a value column and this one.
/// The value column holds the archive's fill wherever the source published
/// nothing, and a fill is never read back as a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredPresence {
    Published,
    Unpublished,
}

impl StoredPresence {
    pub const fn code(self) -> u8 {
        match self {
            Self::Unpublished => 0,
            Self::Published => 1,
        }
    }

    /// What `code` stands for, or [`None`] for a code no schema defines.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Unpublished),
            1 => Some(Self::Published),
            _ => None,
        }
    }

    pub const fn of<T>(value: &Option<T>) -> Self {
        match value {
            Some(_) => Self::Published,
            None => Self::Unpublished,
        }
    }
}

/// How a column is chunked and compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnFormat {
    pub chunk_rows: usize,
    pub deflate_level: u8,
}

/// One extensible column of an archive.
pub struct Column<'a> {
    group: &'a Group,
    name: &'a str,
}

impl<'a> Column<'a> {
    pub const fn new(group: &'a Group, name: &'a str) -> Self {
        Self { group, name }
    }

    /// An empty, extensible, shuffled and deflated column.
    pub fn create<T: hdf5::H5Type>(
        group: &Group,
        name: &str,
        format: ColumnFormat,
    ) -> Result<(), ArchiveError> {
        group
            .new_dataset::<T>()
            .shape(Extents::Simple(SimpleExtents::resizable([0])))
            .chunk([format.chunk_rows])
            .set_filters(&[Filter::Shuffle, Filter::Deflate(format.deflate_level)])
            .create(name)
            .map(|_| ())
            .map_err(ArchiveError::from)
    }

    /// String columns are deflate-only: shuffle transposes fixed-width
    /// elements, which a variable-length string is not.
    pub fn create_strings(
        group: &Group,
        name: &str,
        format: ColumnFormat,
    ) -> Result<(), ArchiveError> {
        group
            .new_dataset::<VarLenUnicode>()
            .shape(Extents::Simple(SimpleExtents::resizable([0])))
            .chunk([format.chunk_rows])
            .set_filters(&[Filter::Deflate(format.deflate_level)])
            .create(name)
            .map(|_| ())
            .map_err(ArchiveError::from)
    }

    fn dataset(&self) -> Result<Dataset, ArchiveError> {
        Ok(self.group.dataset(self.name)?)
    }

    /// Opens the column dataset once so repeated slice or row reads reuse the
    /// handle and libhdf5's chunk cache.
    pub fn open(&self) -> Result<OpenColumn<'a>, ArchiveError> {
        let dataset = self.dataset()?;
        let shape = DatasetShape::of(&dataset, self.name)?;
        Ok(OpenColumn {
            name: self.name,
            dataset,
            shape,
        })
    }

    pub fn rows(&self) -> Result<usize, ArchiveError> {
        let dataset = self.dataset()?;
        dataset_rows(&dataset, self.name)
    }

    pub fn read<T: hdf5::H5Type + Clone>(&self) -> Result<Vec<T>, ArchiveError> {
        let dataset = self.dataset()?;
        if dataset.ndim() == 1 {
            return Ok(dataset.read_raw::<T>()?);
        }
        Ok(dataset.read_1d::<T>()?.to_vec())
    }

    /// Reads `rows`, rejecting a range outside the column. HDF5 returns
    /// fewer values than requested for an out-of-range slice.
    pub fn read_slice<T: hdf5::H5Type + Clone>(
        &self,
        rows: Range<usize>,
    ) -> Result<Vec<T>, ArchiveError> {
        self.open()?.read_slice(rows)
    }

    pub fn append(&self, values: &[impl hdf5::H5Type]) -> Result<(), ArchiveError> {
        let dataset = self.dataset()?;
        let start = dataset_rows(&dataset, self.name)?;
        if values.is_empty() {
            return Ok(());
        }
        dataset.resize([start + values.len()])?;
        Ok(dataset.write_slice(values, start..start + values.len())?)
    }

    /// Overwrites one row, for an entry the archive stores again.
    pub fn write_row(&self, row: usize, value: impl hdf5::H5Type) -> Result<(), ArchiveError> {
        self.write_rows(row, &[value])
    }

    /// Overwrites the rows from `start`, for entries the archive repoints.
    pub fn write_rows(
        &self,
        start: usize,
        values: &[impl hdf5::H5Type],
    ) -> Result<(), ArchiveError> {
        if values.is_empty() {
            return Ok(());
        }
        Ok(self
            .dataset()?
            .write_slice(values, start..start + values.len())?)
    }

    pub fn truncate(&self, rows: usize) -> Result<(), ArchiveError> {
        Ok(self.dataset()?.resize([rows])?)
    }
}

pub struct OpenColumn<'a> {
    name: &'a str,
    dataset: Dataset,
    shape: DatasetShape,
}

impl OpenColumn<'_> {
    pub const fn rows(&self) -> usize {
        self.shape.rows
    }

    /// Reads `rows`, rejecting a range outside the column.
    pub fn read_slice<T: hdf5::H5Type + Clone>(
        &self,
        rows: Range<usize>,
    ) -> Result<Vec<T>, ArchiveError> {
        if rows.start > rows.end || rows.end > self.shape.rows {
            return Err(ArchiveError::Corrupt(format!(
                "{} holds {} rows, requested {}..{}",
                self.name, self.shape.rows, rows.start, rows.end
            )));
        }
        read_dataset_slice(&self.dataset, rows, self.shape)
    }

    /// Reads the elements at `rows` in input order, rejecting any index past
    /// the end of the column.
    pub fn read_rows<T: hdf5::H5Type + Clone>(
        &self,
        rows: &[usize],
    ) -> Result<Vec<T>, ArchiveError> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        for &row in rows {
            if row >= self.shape.rows {
                return Err(ArchiveError::Corrupt(format!(
                    "{} holds {} rows, requested row {row}",
                    self.name, self.shape.rows
                )));
            }
        }
        read_dataset_selection(&self.dataset, rows)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DatasetShape {
    pub rows: usize,
    pub is_1d: bool,
}

impl DatasetShape {
    pub(crate) fn of(dataset: &Dataset, name: &str) -> Result<Self, ArchiveError> {
        let shape = dataset.shape();
        let rows = shape
            .first()
            .copied()
            .ok_or_else(|| ArchiveError::Corrupt(format!("{name} has no dimensions")))?;
        Ok(Self {
            rows,
            is_1d: shape.len() == 1,
        })
    }
}

pub(crate) fn dataset_rows(dataset: &Dataset, name: &str) -> Result<usize, ArchiveError> {
    Ok(DatasetShape::of(dataset, name)?.rows)
}

pub(crate) fn read_dataset_slice<T: hdf5::H5Type + Clone>(
    dataset: &Dataset,
    rows: Range<usize>,
    shape: DatasetShape,
) -> Result<Vec<T>, ArchiveError> {
    if rows.start == rows.end {
        return Ok(Vec::new());
    }
    if rows.start == 0 && rows.end == shape.rows && shape.is_1d {
        return Ok(dataset.read_raw::<T>()?);
    }
    read_dataset_selection(dataset, rows)
}

fn read_dataset_selection<T: hdf5::H5Type + Clone>(
    dataset: &Dataset,
    selection: impl Into<Selection>,
) -> Result<Vec<T>, ArchiveError> {
    let array = dataset.read_slice_1d::<T, _>(selection.into())?;
    if array.is_empty() {
        return Ok(Vec::new());
    }
    if !array.is_standard_layout() {
        return Ok(array.to_vec());
    }
    let expected_len = array.len();
    let (vec, offset) = array.into_raw_vec_and_offset();
    match offset {
        Some(0) if vec.len() == expected_len => Ok(vec),
        Some(start) => start
            .checked_add(expected_len)
            .and_then(|end| vec.get(start..end))
            .map(<[T]>::to_vec)
            .ok_or_else(|| {
                ArchiveError::Corrupt(format!(
                    "{} slice buffer out of bounds: offset {start}, len {expected_len}, buffer {}",
                    dataset.name(),
                    vec.len()
                ))
            }),
        None => Err(ArchiveError::Backend(format!(
            "{} slice buffer had no start offset for {expected_len} rows",
            dataset.name()
        ))),
    }
}
