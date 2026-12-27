//! The TEC map archive: fetched global ionosphere maps, accumulated on disk.
//!
//! A day already archived costs no request: one HDF5 file holds every day of
//! maps ever fetched, queried per day. See [`schema`] for the layout.
//!
//! What is stored is the parsed maps, not the file they came from: the grid,
//! the epochs, and one TEC unit value per node with the file's exponent
//! already applied. A day reads back as the
//! [`GlobalIonosphereMaps`] it was stored from.
//!
//! An archived day can be stored again: JPL publishes a rapid map about a day
//! after the day ends and replaces it with a final one about two days later.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Deref, Range};
use std::path::{Path, PathBuf};

use gt_hdf5_archive::day_index::{self, DayIndex, IndexedDayEntry, RowPlacement};
use gt_hdf5_archive::prune::{
    ArchiveLayout, DeclinedRecovery, ExtentColumns, InterruptedDelete, PruneProgressSink, RowLevel,
};
use gt_hdf5_archive::{
    ArchiveError, ArchiveFile, ArchiveFileBeingOpened, Column, OpenArchive, ReadOnlyDayArchive,
    StoredPresence, WritableDayArchive, attributes, dates,
};
use gt_ionex::IonexProduct;
use gt_ionex::grid::{AxisDeclaration, GridAxis, GridPoint, LatitudeAxis, LongitudeAxis, MapGrid};
use gt_ionex::maps::{self, GlobalIonosphereMaps, TecMap};
use gt_ionex::tec::TotalElectronContent;
use hdf5::Group;
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use parking_lot::Mutex;

use crate::schema::StoredProduct;

pub mod schema;

#[derive(Debug, thiserror::Error)]
pub enum IonexStoreError {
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

gt_hdf5_archive::impl_day_archive_error!(IonexStoreError);

impl From<ArchiveError> for IonexStoreError {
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

impl From<hdf5::Error> for IonexStoreError {
    fn from(err: hdf5::Error) -> Self {
        ArchiveError::from(err).into()
    }
}

/// One day's entry in the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedMapDay {
    pub day: Date,
    /// How many maps are stored for the day.
    pub map_count: u32,
    /// Which product they came from. A day archived from
    /// [`IonexProduct::Rapid`] is fetched again once the final one appears.
    pub product: IonexProduct,
    pub fetched_at: Timestamp,
    /// Host that served it.
    pub host: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArchivedDayMetadata {
    pub grid: MapGrid,
    pub interval: SignedDuration,
    pub epochs: Vec<Timestamp>,
}

impl ArchivedDayMetadata {
    /// The epoch of the map nearest `time`, the later one halfway between two.
    pub fn nearest_epoch(&self, time: Timestamp) -> Option<Timestamp> {
        let bracket = maps::bracket_epoch(&self.epochs, time)?;
        self.epochs.get(bracket.nearest_index()).copied()
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NodeQuery {
    pub day: Date,
    pub node: GridPoint,
    pub instant: Timestamp,
}

/// The TEC map archive with no method that writes to the file, as
/// [`Self::open_existing_read_only`] opens it.
#[derive(Debug)]
pub struct ReadOnlyIonexStore {
    /// Every operation holds the lock for its whole sequence:
    /// [`IonexStore::insert_or_replace_day`] appends values, appends maps,
    /// writes the day's own columns and indexes the day last, and a caller
    /// reading between those steps sees rows that no day entry names.
    archive: Mutex<ArchiveFile>,
    /// Held beside the lock: a caller reading the archive's path never waits
    /// for a delete rewriting it.
    path: PathBuf,
}

impl ReadOnlyDayArchive for ReadOnlyIonexStore {
    type Error = IonexStoreError;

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

    fn interrupted_delete_in(
        file: &OpenArchive<'_>,
    ) -> Result<Option<InterruptedDelete>, IonexStoreError> {
        with_layout(file, |layout| layout.interrupted_delete())
    }
}

impl ReadOnlyIonexStore {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every day archived, oldest first.
    pub fn archived_days(&self) -> Result<Vec<ArchivedMapDay>, IonexStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(schema::DAYS_GROUP)?;
        let index = DayIndex::new(&days);
        let products: Vec<u8> = Column::new(&days, schema::DAY_PRODUCT).read()?;

        index
            .entries_with_rows()?
            .into_iter()
            .map(|IndexedDayEntry { row, entry }| {
                let &code = products.get(row).ok_or_else(|| {
                    IonexStoreError::Corrupt(format!("{} has no product", entry.day))
                })?;
                let product = StoredProduct::from_code(code).ok_or_else(|| {
                    IonexStoreError::Corrupt(format!("{} has product code {code}", entry.day))
                })?;
                Ok(ArchivedMapDay {
                    day: entry.day,
                    map_count: entry.rows,
                    product: product.into(),
                    fetched_at: entry.fetched_at,
                    host: entry.host,
                })
            })
            .collect()
    }

    pub fn archived_dates(&self) -> Result<BTreeSet<Date>, IonexStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(schema::DAYS_GROUP)?;
        Ok(DayIndex::new(&days).archived_dates()?)
    }

    pub fn archived_products(&self) -> Result<BTreeMap<Date, IonexProduct>, IonexStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(schema::DAYS_GROUP)?;
        let stored_days: Vec<i32> = Column::new(&days, day_index::DAY).read()?;
        let products: Vec<u8> = Column::new(&days, schema::DAY_PRODUCT).read()?;

        let mut by_day = BTreeMap::new();
        for (row, &epoch_days) in stored_days.iter().enumerate() {
            let day = dates::date_from_epoch_days(epoch_days)?;
            let &code = products
                .get(row)
                .ok_or_else(|| IonexStoreError::Corrupt(format!("{day} has no product")))?;
            let product = StoredProduct::from_code(code).ok_or_else(|| {
                IonexStoreError::Corrupt(format!("{day} has product code {code}"))
            })?;
            by_day.entry(day).or_insert_with(|| product.into());
        }
        Ok(by_day)
    }

    /// Whether `day` is archived.
    pub fn contains(&self, day: Date) -> Result<bool, IonexStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(schema::DAYS_GROUP)?;
        Ok(DayIndex::new(&days).row_of(day)?.is_some())
    }

    /// Which product `day` was archived from, or [`None`] if it is not
    /// archived.
    pub fn archived_product(&self, day: Date) -> Result<Option<IonexProduct>, IonexStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(schema::DAYS_GROUP)?;
        let Some(row) = DayIndex::new(&days).row_of(day)? else {
            return Ok(None);
        };
        let products: Vec<u8> = Column::new(&days, schema::DAY_PRODUCT).read()?;
        let &code = products
            .get(row)
            .ok_or_else(|| IonexStoreError::Corrupt(format!("{day} has no product")))?;
        StoredProduct::from_code(code)
            .map(|product| Some(product.into()))
            .ok_or_else(|| IonexStoreError::Corrupt(format!("{day} has product code {code}")))
    }

    /// The maps archived for `day`, or [`None`] if the day is not archived.
    pub fn day_maps(&self, day: Date) -> Result<Option<GlobalIonosphereMaps>, IonexStoreError> {
        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(schema::DAYS_GROUP)?;
        let index = DayIndex::new(&days);
        let Some(row) = index.row_of(day)? else {
            return Ok(None);
        };
        let map_rows = index.extent_at_row(row, day)?;

        let grid = read_day_grid(&days, row, day)?;
        let interval = read_day_scalar::<i64>(&days, row, schema::DAY_INTERVAL_SECONDS, day)?;
        let map_group = file.group(schema::MAPS_GROUP)?;
        let value_group = file.group(schema::VALUES_GROUP)?;

        let epochs: Vec<i64> =
            Column::new(&map_group, schema::MAP_EPOCH).read_slice(map_rows.clone())?;
        let offsets: Vec<u64> =
            Column::new(&map_group, schema::MAP_VALUE_OFFSET).read_slice(map_rows.clone())?;
        let counts: Vec<u64> =
            Column::new(&map_group, schema::MAP_VALUE_COUNT).read_slice(map_rows)?;

        let nodes_per_map = grid.latitudes.node_count() * grid.longitudes.node_count();
        let validated = validate_map_extents(
            day,
            nodes_per_map,
            RawMapColumns {
                epochs: &epochs,
                offsets: &offsets,
                counts: &counts,
            },
        )?;
        if validated.is_empty() {
            return Ok(Some(GlobalIonosphereMaps::new(
                grid,
                SignedDuration::from_secs(interval),
                Vec::new(),
            )));
        }

        let tecu_column = Column::new(&value_group, schema::VALUE_TECU).open()?;
        let presence_column = Column::new(&value_group, schema::VALUE_PRESENCE).open()?;
        let mut maps = Vec::with_capacity(validated.len());
        if let Some(span) = contiguous_value_span(&validated) {
            let all_tecu: Vec<f64> = tecu_column.read_slice(span.clone())?;
            let all_presence: Vec<u8> = presence_column.read_slice(span)?;
            for (position, entry) in validated.iter().enumerate() {
                let start = position * nodes_per_map;
                let end = start + nodes_per_map;
                let (Some(tecu), Some(presence)) =
                    (all_tecu.get(start..end), all_presence.get(start..end))
                else {
                    return Err(IonexStoreError::Corrupt(format!(
                        "{day} map {position} values are truncated"
                    )));
                };
                maps.push(TecMap::new(
                    entry.epoch,
                    decode_latitude_bands(tecu, presence, grid, day, position)?,
                ));
            }
        } else {
            for (position, entry) in validated.iter().enumerate() {
                let tecu: Vec<f64> = tecu_column.read_slice(entry.rows.clone())?;
                let presence: Vec<u8> = presence_column.read_slice(entry.rows.clone())?;
                maps.push(TecMap::new(
                    entry.epoch,
                    decode_latitude_bands(&tecu, &presence, grid, day, position)?,
                ));
            }
        }
        Ok(Some(GlobalIonosphereMaps::new(
            grid,
            SignedDuration::from_secs(interval),
            maps,
        )))
    }

    /// Reads metadata for each requested archived day in one archive open.
    pub fn day_metadata(
        &self,
        requested_days: &[Date],
    ) -> Result<BTreeMap<Date, ArchivedDayMetadata>, IonexStoreError> {
        let requested: BTreeSet<Date> = requested_days.iter().copied().collect();
        if requested.is_empty() {
            return Ok(BTreeMap::new());
        }

        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(schema::DAYS_GROUP)?;
        let index = DayIndex::new(&days);
        let day_rows = index.rows_of(&requested)?;
        if day_rows.is_empty() {
            return Ok(BTreeMap::new());
        }

        let map_extents = index.extents_at_rows(&day_rows)?;
        let grids = read_day_grids(&days, &day_rows)?;
        let row_indices: Vec<usize> = day_rows.iter().map(|&(_, row)| row).collect();
        let intervals: Vec<i64> = Column::new(&days, schema::DAY_INTERVAL_SECONDS)
            .open()?
            .read_rows(&row_indices)?;
        let map_group = file.group(schema::MAPS_GROUP)?;
        let epoch_column = Column::new(&map_group, schema::MAP_EPOCH).open()?;

        let mut metadata = BTreeMap::new();
        for (position, &(day, _)) in day_rows.iter().enumerate() {
            let (Some(map_rows), Some(&grid), Some(&interval)) = (
                map_extents.get(position),
                grids.get(position),
                intervals.get(position),
            ) else {
                return Err(IonexStoreError::Corrupt(format!(
                    "{day} is missing day metadata"
                )));
            };
            let raw_epochs: Vec<i64> = epoch_column.read_slice(map_rows.clone())?;
            let epochs = raw_epochs
                .into_iter()
                .map(|epoch| {
                    Timestamp::from_second(epoch).map_err(|err| {
                        IonexStoreError::Corrupt(format!("{epoch} is not a Unix timestamp: {err}"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            metadata.insert(
                day,
                ArchivedDayMetadata {
                    grid,
                    interval: SignedDuration::from_secs(interval),
                    epochs,
                },
            );
        }
        Ok(metadata)
    }

    /// Evaluates each [`NodeQuery`] in one archive open, reading only the
    /// bracketing grid nodes from the value columns.
    ///
    /// Returns one entry per query in input order, matching
    /// [`GlobalIonosphereMaps::node_value_at`] on the archived day.
    pub fn sample_nodes(
        &self,
        queries: &[NodeQuery],
    ) -> Result<Vec<Option<TotalElectronContent>>, IonexStoreError> {
        if queries.is_empty() {
            return Ok(Vec::new());
        }

        let mut queries_by_day: BTreeMap<Date, Vec<usize>> = BTreeMap::new();
        for (index, query) in queries.iter().enumerate() {
            queries_by_day.entry(query.day).or_default().push(index);
        }
        let requested: BTreeSet<Date> = queries_by_day.keys().copied().collect();

        let mut archive = self.archive.lock();
        let file = archive.open_read_only()?;
        let days = file.group(schema::DAYS_GROUP)?;
        let index = DayIndex::new(&days);
        let day_rows = index.rows_of(&requested)?;
        if day_rows.is_empty() {
            return Ok(vec![None; queries.len()]);
        }

        let map_extents = index.extents_at_rows(&day_rows)?;
        let grids = read_day_grids(&days, &day_rows)?;
        let map_group = file.group(schema::MAPS_GROUP)?;
        let planned = plan_node_samples(
            &map_group,
            &day_rows,
            &map_extents,
            &grids,
            queries,
            &queries_by_day,
        )?;

        let mut results = vec![None; queries.len()];
        if planned.unique_rows.is_empty() {
            return Ok(results);
        }

        let value_group = file.group(schema::VALUES_GROUP)?;
        let tecu_values: Vec<f64> = Column::new(&value_group, schema::VALUE_TECU)
            .open()?
            .read_rows(&planned.unique_rows)?;
        let presence_values: Vec<u8> = Column::new(&value_group, schema::VALUE_PRESENCE)
            .open()?
            .read_rows(&planned.unique_rows)?;
        let sampled_columns = SampledValueColumns {
            rows: &planned.unique_rows,
            tecu: &tecu_values,
            presence: &presence_values,
        };

        for sample in planned.pending {
            let earlier = sampled_columns.value_at(sample.earlier)?;
            let later = sampled_columns.value_at(sample.later)?;
            if let (Some(earlier), Some(later)) = (earlier, later)
                && let Some(slot) = results.get_mut(sample.query_index)
            {
                *slot = Some(TotalElectronContent::from_tecu(
                    earlier + (later - earlier) * sample.fraction_from_earlier,
                ));
            }
        }

        Ok(results)
    }
}

/// The TEC map archive, which reads through [`ReadOnlyIonexStore`] and adds
/// [`Self::insert_or_replace_day`] beside the deletes of
/// [`WritableDayArchive`].
#[derive(Debug)]
pub struct IonexStore {
    inner: ReadOnlyIonexStore,
}

impl Deref for IonexStore {
    type Target = ReadOnlyIonexStore;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl WritableDayArchive for IonexStore {
    type Error = IonexStoreError;

    type ReadOnly = ReadOnlyIonexStore;

    fn from_archive_file(archive: ArchiveFileBeingOpened) -> Self {
        Self {
            inner: ReadOnlyIonexStore::from_archive_file(archive),
        }
    }

    fn create_with_empty_columns(
        archive: &mut ArchiveFileBeingOpened,
    ) -> Result<(), IonexStoreError> {
        let file = archive.archive_file_mut().create()?;
        attributes::write_i64(
            &file,
            schema::SCHEMA_VERSION_ATTR,
            schema::CURRENT_SCHEMA_VERSION,
        )?;

        let days = file.create_group(schema::DAYS_GROUP)?;
        DayIndex::create_columns(&days, schema::DAY_FORMAT)?;
        Column::create::<u8>(&days, schema::DAY_PRODUCT, schema::DAY_FORMAT)?;
        Column::create::<i64>(&days, schema::DAY_INTERVAL_SECONDS, schema::DAY_FORMAT)?;
        for name in [
            schema::DAY_SHELL_HEIGHT_KM,
            schema::DAY_LATITUDE_FIRST_DEGREES,
            schema::DAY_LATITUDE_LAST_DEGREES,
            schema::DAY_LATITUDE_STEP_DEGREES,
            schema::DAY_LONGITUDE_FIRST_DEGREES,
            schema::DAY_LONGITUDE_LAST_DEGREES,
            schema::DAY_LONGITUDE_STEP_DEGREES,
        ] {
            Column::create::<f64>(&days, name, schema::DAY_FORMAT)?;
        }

        let maps = file.create_group(schema::MAPS_GROUP)?;
        Column::create::<i64>(&maps, schema::MAP_EPOCH, schema::MAP_FORMAT)?;
        Column::create::<u64>(&maps, schema::MAP_VALUE_OFFSET, schema::MAP_FORMAT)?;
        Column::create::<u64>(&maps, schema::MAP_VALUE_COUNT, schema::MAP_FORMAT)?;

        let values = file.create_group(schema::VALUES_GROUP)?;
        Column::create::<f64>(&values, schema::VALUE_TECU, schema::VALUE_FORMAT)?;
        Column::create::<u8>(&values, schema::VALUE_PRESENCE, schema::VALUE_FORMAT)?;
        Ok(())
    }

    fn recover_interrupted_delete(
        archive: &mut ArchiveFileBeingOpened,
    ) -> Result<(), IonexStoreError> {
        let file = archive.archive_file_mut().open_read_write()?;
        with_layout(&file, |layout| {
            layout.recover_interrupted_delete(ARCHIVE_NAME)
        })
    }

    fn has_unindexed_rows(file: &OpenArchive<'_>) -> Result<bool, IonexStoreError> {
        let days = file.group(schema::DAYS_GROUP)?;
        let maps = file.group(schema::MAPS_GROUP)?;
        let values = file.group(schema::VALUES_GROUP)?;

        if DayIndex::new(&days).has_unindexed_rows(&maps, &schema::MAP_COLUMNS, ARCHIVE_NAME)? {
            return Ok(true);
        }

        let reached = values_reached(&maps)?;
        let has_extra_values = !find_excess_value_columns(&values, reached)?.is_empty();
        let indexed_days = Column::new(&days, day_index::DAY).rows()?;
        let has_extra_days = !find_excess_day_columns(&days, indexed_days)?.is_empty();
        Ok(has_extra_values || has_extra_days)
    }

    /// Cut the rows an interrupted store left behind, outermost group first:
    /// map rows no day names, then value rows no surviving map names, then the
    /// per-day columns down to the day index.
    fn drop_unindexed_rows(archive: &mut ArchiveFileBeingOpened) -> Result<(), IonexStoreError> {
        let file = archive.archive_file_mut().open_read_write()?;
        let days = file.group(schema::DAYS_GROUP)?;
        let maps = file.group(schema::MAPS_GROUP)?;
        let values = file.group(schema::VALUES_GROUP)?;

        DayIndex::new(&days).drop_unindexed_rows(&maps, &schema::MAP_COLUMNS, ARCHIVE_NAME)?;

        let reached = values_reached(&maps)?;
        for column in find_excess_value_columns(&values, reached)? {
            log::warn!(
                "Dropping {} unindexed rows from TEC column {:?}",
                column.extra_rows,
                column.name
            );
            Column::new(&values, column.name).truncate(reached)?;
        }

        let indexed_days = Column::new(&days, day_index::DAY).rows()?;
        for column in find_excess_day_columns(&days, indexed_days)? {
            Column::new(&days, column.name).truncate(indexed_days)?;
        }
        Ok(())
    }

    fn delete_days_before(
        &self,
        cutoff: Date,
        report: PruneProgressSink<'_>,
    ) -> Result<usize, IonexStoreError> {
        let mut archive = self.inner.archive.lock();
        let file = archive.open_read_write()?;
        with_layout(&file, |layout| layout.delete_days_before(cutoff, report))
    }

    fn delete_all_days(&self, report: PruneProgressSink<'_>) -> Result<usize, IonexStoreError> {
        let mut archive = self.inner.archive.lock();
        let file = archive.open_read_write()?;
        with_layout(&file, |layout| layout.delete_all_days(report))
    }
}

impl IonexStore {
    /// Store `maps` as the maps of `day`, served by `host` from `product`,
    /// replacing whatever was archived for that day.
    pub fn insert_or_replace_day(
        &self,
        day: Date,
        host: &str,
        fetched_at: Timestamp,
        product: IonexProduct,
        maps: &GlobalIonosphereMaps,
    ) -> Result<(), IonexStoreError> {
        let mut archive = self.inner.archive.lock();
        let file = archive.open_read_write()?;
        let days = file.group(schema::DAYS_GROUP)?;
        let map_group = file.group(schema::MAPS_GROUP)?;
        let value_group = file.group(schema::VALUES_GROUP)?;

        let grid = maps.grid();
        let nodes_per_map = grid.latitudes.node_count() * grid.longitudes.node_count();
        let first_map_row = Column::new(&map_group, schema::MAP_EPOCH).rows()?;

        let mut epochs: Vec<i64> = Vec::with_capacity(maps.maps().len());
        let mut value_offsets: Vec<u64> = Vec::with_capacity(maps.maps().len());
        let mut value_counts: Vec<u64> = Vec::with_capacity(maps.maps().len());
        let mut tecu: Vec<f64> = Vec::with_capacity(maps.maps().len() * nodes_per_map);
        let mut presence: Vec<u8> = Vec::with_capacity(maps.maps().len() * nodes_per_map);

        let mut next_value_row = Column::new(&value_group, schema::VALUE_TECU).rows()?;
        for map in maps.maps() {
            epochs.push(map.epoch().as_second());
            value_offsets.push(row_index(next_value_row, "value offset")?);
            value_counts.push(row_index(nodes_per_map, "node count")?);
            for latitude_index in 0..grid.latitudes.node_count() {
                for longitude_index in 0..grid.longitudes.node_count() {
                    let value = map.value_at(gt_ionex::grid::GridPoint {
                        latitude_index,
                        longitude_index,
                    });
                    tecu.push(
                        value.map_or(schema::UNPUBLISHED_TECU_FILL, TotalElectronContent::tecu),
                    );
                    presence.push(StoredPresence::of(&value).code());
                }
            }
            next_value_row += nodes_per_map;
        }

        Column::new(&value_group, schema::VALUE_TECU).append(&tecu)?;
        Column::new(&value_group, schema::VALUE_PRESENCE).append(&presence)?;
        Column::new(&map_group, schema::MAP_EPOCH).append(&epochs)?;
        Column::new(&map_group, schema::MAP_VALUE_OFFSET).append(&value_offsets)?;
        Column::new(&map_group, schema::MAP_VALUE_COUNT).append(&value_counts)?;

        let index = DayIndex::new(&days);
        let row = match index.row_of(day)? {
            Some(row) => row,
            None => Column::new(&days, day_index::DAY).rows()?,
        };
        write_day_row(
            &days,
            row,
            schema::DAY_PRODUCT,
            StoredProduct::from(product).code(),
        )?;
        write_day_row(
            &days,
            row,
            schema::DAY_INTERVAL_SECONDS,
            maps.interval().as_secs(),
        )?;
        for (name, degrees) in day_grid_columns(grid) {
            write_day_row(&days, row, name, degrees)?;
        }

        let placement = RowPlacement {
            offset: row_index(first_map_row, "map offset")?,
            rows: u32::try_from(maps.maps().len()).map_err(|err| {
                IonexStoreError::Corrupt(format!("{day} has too many maps: {err}"))
            })?,
        };
        // The day index goes last: rows an interrupted store leaves behind
        // stay unindexed, and the next open cuts them.
        index.insert_or_replace(day, placement, fetched_at, host)?;
        Ok(())
    }
}

/// Run `act` against the archive's layout: a day index over the map columns
/// beside the day's own, and the value columns each map names.
fn with_layout<T>(
    file: &OpenArchive<'_>,
    act: impl FnOnce(&ArchiveLayout<'_>) -> Result<T, ArchiveError>,
) -> Result<T, IonexStoreError> {
    let maps = file.group(schema::MAPS_GROUP)?;
    let values = file.group(schema::VALUES_GROUP)?;
    let levels = [
        RowLevel {
            group: &maps,
            columns: &[schema::MAP_EPOCH],
            extent: Some(ExtentColumns {
                offset: schema::MAP_VALUE_OFFSET,
                count: schema::MAP_VALUE_COUNT,
            }),
        },
        RowLevel {
            group: &values,
            columns: &schema::VALUE_COLUMNS,
            extent: None,
        },
    ];
    Ok(act(&ArchiveLayout {
        parent: file,
        index_name: schema::DAYS_GROUP,
        day_columns: &schema::DAY_COLUMNS,
        levels: &levels,
    })?)
}

/// The grid columns of one day, paired with the value each holds.
fn day_grid_columns(grid: MapGrid) -> [(&'static str, f64); 7] {
    let latitudes = grid.latitudes.axis();
    let longitudes = grid.longitudes.axis();
    [
        (schema::DAY_SHELL_HEIGHT_KM, grid.shell_height_km),
        (
            schema::DAY_LATITUDE_FIRST_DEGREES,
            latitudes.first_degrees(),
        ),
        (
            schema::DAY_LATITUDE_LAST_DEGREES,
            latitudes
                .last_degrees()
                .unwrap_or(latitudes.first_degrees()),
        ),
        (schema::DAY_LATITUDE_STEP_DEGREES, latitudes.step_degrees()),
        (
            schema::DAY_LONGITUDE_FIRST_DEGREES,
            longitudes.first_degrees(),
        ),
        (
            schema::DAY_LONGITUDE_LAST_DEGREES,
            longitudes
                .last_degrees()
                .unwrap_or(longitudes.first_degrees()),
        ),
        (
            schema::DAY_LONGITUDE_STEP_DEGREES,
            longitudes.step_degrees(),
        ),
    ]
}

/// Write one day's value of a per-day column, appending when the day is new
/// and overwriting when it is being replaced.
fn write_day_row(
    group: &Group,
    row: usize,
    name: &str,
    value: impl hdf5::H5Type,
) -> Result<(), IonexStoreError> {
    let column = Column::new(group, name);
    if row < column.rows()? {
        column.write_row(row, value)?;
    } else {
        column.append(&[value])?;
    }
    Ok(())
}

fn read_day_scalar<T: hdf5::H5Type + Clone>(
    group: &Group,
    row: usize,
    name: &str,
    day: Date,
) -> Result<T, IonexStoreError> {
    Column::new(group, name)
        .read_slice::<T>(row..row + 1)?
        .into_iter()
        .next()
        .ok_or_else(|| IonexStoreError::Corrupt(format!("{day} has no {name}")))
}

#[derive(Clone, Copy)]
struct AxisColumnNames {
    first: &'static str,
    last: &'static str,
    step: &'static str,
}

struct RawMapColumns<'a> {
    epochs: &'a [i64],
    offsets: &'a [u64],
    counts: &'a [u64],
}

struct ValidatedMapExtent {
    epoch: Timestamp,
    rows: Range<usize>,
}

#[derive(Clone, Copy)]
struct SampledNodeRef {
    row: usize,
    day: Date,
    map_position: usize,
    flat_node: usize,
}

struct PendingNodeSample {
    query_index: usize,
    earlier: SampledNodeRef,
    later: SampledNodeRef,
    fraction_from_earlier: f64,
}

struct SampledValueColumns<'a> {
    rows: &'a [usize],
    tecu: &'a [f64],
    presence: &'a [u8],
}

impl SampledValueColumns<'_> {
    fn value_at(
        &self,
        SampledNodeRef {
            row,
            day,
            map_position,
            flat_node,
        }: SampledNodeRef,
    ) -> Result<Option<f64>, IonexStoreError> {
        let index = self.rows.binary_search(&row).ok().ok_or_else(|| {
            IonexStoreError::Corrupt(format!(
                "{day} map {map_position} node {flat_node} is missing"
            ))
        })?;
        let (Some(&value), Some(&code)) = (self.tecu.get(index), self.presence.get(index)) else {
            return Err(IonexStoreError::Corrupt(format!(
                "{day} map {map_position} node {flat_node} is missing"
            )));
        };
        let presence = StoredPresence::from_code(code).ok_or_else(|| {
            IonexStoreError::Corrupt(format!(
                "{day} map {map_position} node {flat_node} has presence code {code}"
            ))
        })?;
        Ok(match presence {
            StoredPresence::Unpublished => None,
            StoredPresence::Published => Some(value),
        })
    }
}

struct PlannedNodeSamples {
    pending: Vec<PendingNodeSample>,
    unique_rows: Vec<usize>,
}

fn plan_node_samples(
    map_group: &Group,
    day_rows: &[(Date, usize)],
    map_extents: &[Range<usize>],
    grids: &[MapGrid],
    queries: &[NodeQuery],
    queries_by_day: &BTreeMap<Date, Vec<usize>>,
) -> Result<PlannedNodeSamples, IonexStoreError> {
    let epoch_column = Column::new(map_group, schema::MAP_EPOCH).open()?;
    let offset_column = Column::new(map_group, schema::MAP_VALUE_OFFSET).open()?;
    let count_column = Column::new(map_group, schema::MAP_VALUE_COUNT).open()?;

    let mut pending: Vec<PendingNodeSample> = Vec::new();
    let mut unique_rows: Vec<usize> = Vec::new();

    for (day_position, &(day, _)) in day_rows.iter().enumerate() {
        let (Some(map_rows), Some(&grid)) =
            (map_extents.get(day_position), grids.get(day_position))
        else {
            return Err(IonexStoreError::Corrupt(format!(
                "{day} is missing day metadata"
            )));
        };
        let epochs: Vec<i64> = epoch_column.read_slice(map_rows.clone())?;
        let offsets: Vec<u64> = offset_column.read_slice(map_rows.clone())?;
        let counts: Vec<u64> = count_column.read_slice(map_rows.clone())?;

        let latitude_nodes = grid.latitudes.node_count();
        let longitude_nodes = grid.longitudes.node_count();
        let validated = validate_map_extents(
            day,
            latitude_nodes * longitude_nodes,
            RawMapColumns {
                epochs: &epochs,
                offsets: &offsets,
                counts: &counts,
            },
        )?;
        let day_epochs: Vec<Timestamp> = validated.iter().map(|entry| entry.epoch).collect();
        let Some(day_queries) = queries_by_day.get(&day) else {
            continue;
        };
        for &query_index in day_queries {
            let Some(query) = queries.get(query_index) else {
                continue;
            };
            if query.node.latitude_index >= latitude_nodes
                || query.node.longitude_index >= longitude_nodes
            {
                continue;
            }
            let Some(bracket) = maps::bracket_epoch(&day_epochs, query.instant) else {
                continue;
            };
            let (Some(earlier), Some(later)) = (
                validated.get(bracket.earlier_index),
                validated.get(bracket.later_index),
            ) else {
                continue;
            };
            let flat_node =
                query.node.latitude_index * longitude_nodes + query.node.longitude_index;
            let earlier_row = earlier.rows.start + flat_node;
            let later_row = later.rows.start + flat_node;
            unique_rows.push(earlier_row);
            unique_rows.push(later_row);
            pending.push(PendingNodeSample {
                query_index,
                earlier: SampledNodeRef {
                    row: earlier_row,
                    day,
                    map_position: bracket.earlier_index,
                    flat_node,
                },
                later: SampledNodeRef {
                    row: later_row,
                    day,
                    map_position: bracket.later_index,
                    flat_node,
                },
                fraction_from_earlier: bracket.fraction_from_earlier,
            });
        }
    }

    unique_rows.sort_unstable();
    unique_rows.dedup();
    Ok(PlannedNodeSamples {
        pending,
        unique_rows,
    })
}

fn read_axis_declarations(
    days: &Group,
    rows: &[usize],
    columns: AxisColumnNames,
) -> Result<Vec<AxisDeclaration>, IonexStoreError> {
    let first: Vec<f64> = Column::new(days, columns.first).open()?.read_rows(rows)?;
    let last: Vec<f64> = Column::new(days, columns.last).open()?.read_rows(rows)?;
    let step: Vec<f64> = Column::new(days, columns.step).open()?.read_rows(rows)?;
    let mut declarations = Vec::with_capacity(rows.len());
    for position in 0..rows.len() {
        let (Some(&first_degrees), Some(&last_degrees), Some(&step_degrees)) =
            (first.get(position), last.get(position), step.get(position))
        else {
            return Err(IonexStoreError::Corrupt(format!(
                "grid axis {} is short at position {position}",
                columns.first
            )));
        };
        declarations.push(AxisDeclaration {
            first_degrees,
            last_degrees,
            step_degrees,
        });
    }
    Ok(declarations)
}

fn read_day_grids(
    days: &Group,
    day_rows: &[(Date, usize)],
) -> Result<Vec<MapGrid>, IonexStoreError> {
    let rows: Vec<usize> = day_rows.iter().map(|&(_, row)| row).collect();
    let latitudes = read_axis_declarations(days, &rows, LATITUDE_COLUMNS)?;
    let longitudes = read_axis_declarations(days, &rows, LONGITUDE_COLUMNS)?;
    let shell_heights: Vec<f64> = Column::new(days, schema::DAY_SHELL_HEIGHT_KM)
        .open()?
        .read_rows(&rows)?;
    let mut grids = Vec::with_capacity(day_rows.len());
    for (position, &(day, _)) in day_rows.iter().enumerate() {
        let (Some(&lat_decl), Some(&lon_decl), Some(&shell_height_km)) = (
            latitudes.get(position),
            longitudes.get(position),
            shell_heights.get(position),
        ) else {
            return Err(IonexStoreError::Corrupt(format!("{day} has no grid")));
        };
        let lat_axis = GridAxis::new(lat_decl).map_err(|err| {
            IonexStoreError::Corrupt(format!(
                "{day} grid axis {}: {err}",
                schema::DAY_LATITUDE_FIRST_DEGREES
            ))
        })?;
        let lon_axis = GridAxis::new(lon_decl).map_err(|err| {
            IonexStoreError::Corrupt(format!(
                "{day} grid axis {}: {err}",
                schema::DAY_LONGITUDE_FIRST_DEGREES
            ))
        })?;
        grids.push(MapGrid {
            latitudes: LatitudeAxis::new(lat_axis),
            longitudes: LongitudeAxis::new(lon_axis),
            shell_height_km,
        });
    }
    Ok(grids)
}

fn read_day_grid(group: &Group, row: usize, day: Date) -> Result<MapGrid, IonexStoreError> {
    read_day_grids(group, &[(day, row)])?
        .into_iter()
        .next()
        .ok_or_else(|| IonexStoreError::Corrupt(format!("{day} has no grid")))
}

fn validate_map_extents(
    day: Date,
    nodes_per_map: usize,
    RawMapColumns {
        epochs,
        offsets,
        counts,
    }: RawMapColumns<'_>,
) -> Result<Vec<ValidatedMapExtent>, IonexStoreError> {
    let mut validated = Vec::with_capacity(epochs.len());
    for (position, &epoch) in epochs.iter().enumerate() {
        let (Some(&offset), Some(&count)) = (offsets.get(position), counts.get(position)) else {
            return Err(IonexStoreError::Corrupt(format!(
                "{day} map {position} has no values"
            )));
        };
        let rows = StoredValueExtent { offset, count }.rows(day, position)?;
        let epoch = Timestamp::from_second(epoch).map_err(|err| {
            IonexStoreError::Corrupt(format!("{epoch} is not a Unix timestamp: {err}"))
        })?;
        if rows.len() != nodes_per_map {
            return Err(IonexStoreError::Corrupt(format!(
                "{day} map {position} holds {} values on a grid of {nodes_per_map} nodes",
                rows.len()
            )));
        }
        validated.push(ValidatedMapExtent { epoch, rows });
    }
    Ok(validated)
}

fn contiguous_value_span(extents: &[ValidatedMapExtent]) -> Option<Range<usize>> {
    let first = extents.first()?;
    let mut end = first.rows.end;
    for entry in extents.get(1..)? {
        if entry.rows.start != end {
            return None;
        }
        end = entry.rows.end;
    }
    Some(first.rows.start..end)
}

fn decode_latitude_bands(
    tecu: &[f64],
    presence: &[u8],
    grid: MapGrid,
    day: Date,
    position: usize,
) -> Result<Vec<Vec<Option<TotalElectronContent>>>, IonexStoreError> {
    let latitude_nodes = grid.latitudes.node_count();
    let longitude_nodes = grid.longitudes.node_count();
    let mut bands = Vec::with_capacity(latitude_nodes);
    for band_index in 0..latitude_nodes {
        let band_start = band_index * longitude_nodes;
        let mut band = Vec::with_capacity(longitude_nodes);
        for node in 0..longitude_nodes {
            let at = band_start + node;
            let (Some(&value), Some(&code)) = (tecu.get(at), presence.get(at)) else {
                return Err(IonexStoreError::Corrupt(format!(
                    "{day} map {position} node {at} is missing"
                )));
            };
            let presence = StoredPresence::from_code(code).ok_or_else(|| {
                IonexStoreError::Corrupt(format!(
                    "{day} map {position} node {at} has presence code {code}"
                ))
            })?;
            band.push(match presence {
                StoredPresence::Unpublished => None,
                StoredPresence::Published => Some(TotalElectronContent::from_tecu(value)),
            });
        }
        bands.push(band);
    }
    Ok(bands)
}

struct ExcessColumn<'a> {
    name: &'a str,
    extra_rows: usize,
}

fn find_excess_columns<'a>(
    group: &Group,
    columns: &[&'a str],
    expected_rows: usize,
    short_column_message: impl Fn(&str, usize) -> String,
) -> Result<Vec<ExcessColumn<'a>>, IonexStoreError> {
    let mut excess = Vec::new();
    for &name in columns {
        let rows = Column::new(group, name).rows()?;
        if rows < expected_rows {
            return Err(IonexStoreError::Corrupt(short_column_message(name, rows)));
        }
        if rows > expected_rows {
            excess.push(ExcessColumn {
                name,
                extra_rows: rows - expected_rows,
            });
        }
    }
    Ok(excess)
}

fn find_excess_value_columns(
    values: &Group,
    reached: usize,
) -> Result<Vec<ExcessColumn<'static>>, IonexStoreError> {
    find_excess_columns(values, &schema::VALUE_COLUMNS, reached, |name, rows| {
        format!("TEC map archive column {name} holds {rows} rows but the maps reach {reached}")
    })
}

fn find_excess_day_columns(
    days: &Group,
    indexed_days: usize,
) -> Result<Vec<ExcessColumn<'static>>, IonexStoreError> {
    find_excess_columns(days, &schema::DAY_COLUMNS, indexed_days, |name, rows| {
        format!(
            "TEC map archive column {name} holds {rows} rows but {indexed_days} days are indexed"
        )
    })
}

/// How far into the value columns the map rows reach.
fn values_reached(maps: &Group) -> Result<usize, IonexStoreError> {
    let offsets: Vec<u64> = Column::new(maps, schema::MAP_VALUE_OFFSET).read()?;
    let counts: Vec<u64> = Column::new(maps, schema::MAP_VALUE_COUNT).read()?;
    let mut reached: usize = 0;
    for (&offset, &count) in offsets.iter().zip(&counts) {
        let end = usize::try_from(offset.saturating_add(count))
            .map_err(|err| IonexStoreError::Corrupt(format!("map extent {offset}: {err}")))?;
        reached = reached.max(end);
    }
    Ok(reached)
}

/// Where one map's nodes sit in the value columns, as the map columns record
/// it.
#[derive(Debug, Clone, Copy)]
struct StoredValueExtent {
    offset: u64,
    count: u64,
}

impl StoredValueExtent {
    fn rows(self, day: Date, position: usize) -> Result<Range<usize>, IonexStoreError> {
        let start = usize::try_from(self.offset).map_err(|err| {
            IonexStoreError::Corrupt(format!(
                "{day} map {position} offset {}: {err}",
                self.offset
            ))
        })?;
        let count = usize::try_from(self.count).map_err(|err| {
            IonexStoreError::Corrupt(format!("{day} map {position} count {}: {err}", self.count))
        })?;
        let end = start.checked_add(count).ok_or_else(|| {
            IonexStoreError::Corrupt(format!(
                "{day} map {position} extent {start} + {count} overflows"
            ))
        })?;
        Ok(start..end)
    }
}

fn row_index(rows: usize, what: &str) -> Result<u64, IonexStoreError> {
    u64::try_from(rows).map_err(|err| IonexStoreError::Corrupt(format!("{what} {rows}: {err}")))
}

const LATITUDE_COLUMNS: AxisColumnNames = AxisColumnNames {
    first: schema::DAY_LATITUDE_FIRST_DEGREES,
    last: schema::DAY_LATITUDE_LAST_DEGREES,
    step: schema::DAY_LATITUDE_STEP_DEGREES,
};

const LONGITUDE_COLUMNS: AxisColumnNames = AxisColumnNames {
    first: schema::DAY_LONGITUDE_FIRST_DEGREES,
    last: schema::DAY_LONGITUDE_LAST_DEGREES,
    step: schema::DAY_LONGITUDE_STEP_DEGREES,
};

/// Name of the archive file, joined to the data directory by the caller.
pub const FILE_NAME: &str = "tec.h5";

/// The archive's name in messages about its columns.
const ARCHIVE_NAME: &str = "TEC map archive";
