//! The maps one IONEX file holds, and interpolation over them.

use gt_types::{Latitude, Longitude};
use jiff::{SignedDuration, Timestamp};

use crate::grid::{AxisPosition, GridPoint, MapGrid};
use crate::tec::TotalElectronContent;

/// The grid's values at one epoch, one row per latitude band in the order the
/// grid declares them.
#[derive(Debug, Clone, PartialEq)]
pub struct TecMap {
    epoch: Timestamp,
    latitude_bands: Vec<Vec<Option<TotalElectronContent>>>,
}

impl TecMap {
    /// The map's values at `epoch`, one band per latitude of the grid it
    /// belongs to and one value per longitude within a band. A band shorter
    /// than the grid reads as gaps past its end.
    pub const fn new(
        epoch: Timestamp,
        latitude_bands: Vec<Vec<Option<TotalElectronContent>>>,
    ) -> Self {
        Self {
            epoch,
            latitude_bands,
        }
    }

    pub const fn epoch(&self) -> Timestamp {
        self.epoch
    }

    /// The value at one grid node, or [`None`] where the node is off the grid
    /// or the producer published no value for it.
    pub fn value_at(&self, point: GridPoint) -> Option<TotalElectronContent> {
        self.latitude_bands
            .get(point.latitude_index)?
            .get(point.longitude_index)
            .copied()
            .flatten()
    }

    /// Every node of the map, northernmost band first, [`None`] where the
    /// producer published no value.
    pub fn values(&self) -> impl Iterator<Item = Option<TotalElectronContent>> {
        self.latitude_bands.iter().flatten().copied()
    }

    fn interpolated_tecu(&self, latitude: AxisPosition, longitude: AxisPosition) -> Option<f64> {
        let lower = self.interpolated_band_tecu(latitude.lower_index, longitude)?;
        let upper = self.interpolated_band_tecu(latitude.upper_index, longitude)?;
        Some(lower + (upper - lower) * latitude.fraction)
    }

    /// The value along one latitude band, between its two neighbouring
    /// longitude nodes.
    fn interpolated_band_tecu(
        &self,
        latitude_index: usize,
        longitude: AxisPosition,
    ) -> Option<f64> {
        let band = self.latitude_bands.get(latitude_index)?;
        let lower = band.get(longitude.lower_index).copied().flatten()?.tecu();
        let upper = band.get(longitude.upper_index).copied().flatten()?.tecu();
        Some(lower + (upper - lower) * longitude.fraction)
    }
}

/// Both indices are equal at the last epoch, which nothing follows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EpochBracket {
    pub earlier_index: usize,
    pub later_index: usize,
    pub fraction_from_earlier: f64,
}

impl EpochBracket {
    /// The nearer of the two bracketing indices, preferring the later one
    /// halfway between two.
    pub const fn nearest_index(self) -> usize {
        if self.fraction_from_earlier < 0.5 {
            self.earlier_index
        } else {
            self.later_index
        }
    }
}

pub fn bracket_epoch(epochs: &[Timestamp], time: Timestamp) -> Option<EpochBracket> {
    bracket_by_epoch(epochs, |&epoch| epoch, time)
}

fn bracket_by_epoch<T>(
    items: &[T],
    epoch_of: impl Fn(&T) -> Timestamp,
    time: Timestamp,
) -> Option<EpochBracket> {
    let later_index = items.partition_point(|item| epoch_of(item) <= time);
    let earlier_index = later_index.checked_sub(1)?;
    let earlier = epoch_of(items.get(earlier_index)?);
    let Some(later_item) = items.get(later_index) else {
        return (earlier == time).then_some(EpochBracket {
            earlier_index,
            later_index: earlier_index,
            fraction_from_earlier: 0.0,
        });
    };
    let later = epoch_of(later_item);

    let span_ms = later.duration_since(earlier).as_millis();
    let elapsed_ms = time.duration_since(earlier).as_millis();
    Some(EpochBracket {
        earlier_index,
        later_index,
        fraction_from_earlier: if span_ms == 0 {
            0.0
        } else {
            elapsed_ms as f64 / span_ms as f64
        },
    })
}

/// The two maps a queried time falls between, and how far it stands from the
/// earlier one. Both are the same map at the file's last epoch, which nothing
/// follows.
struct TimeBracket<'a> {
    earlier: &'a TecMap,
    later: &'a TecMap,
    fraction_from_earlier: f64,
}

/// One IONEX file: the grid it declares and its maps in epoch order.
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalIonosphereMaps {
    grid: MapGrid,
    interval: SignedDuration,
    maps: Vec<TecMap>,
}

impl GlobalIonosphereMaps {
    /// Built by [`crate::parse`] from a file, and by an archive from what it
    /// stored of one. `maps` must be in epoch order, which is what
    /// [`Self::total_electron_content_at`] searches.
    pub const fn new(grid: MapGrid, interval: SignedDuration, maps: Vec<TecMap>) -> Self {
        Self {
            grid,
            interval,
            maps,
        }
    }

    pub const fn grid(&self) -> MapGrid {
        self.grid
    }

    /// The time between maps the header declares in its `INTERVAL` record.
    pub const fn interval(&self) -> SignedDuration {
        self.interval
    }

    pub fn maps(&self) -> &[TecMap] {
        &self.maps
    }

    pub fn epoch_of_first_map(&self) -> Option<Timestamp> {
        Some(self.maps.first()?.epoch())
    }

    pub fn epoch_of_last_map(&self) -> Option<Timestamp> {
        Some(self.maps.last()?.epoch())
    }

    /// The highest value in any map, [`None`] for a file whose nodes are all
    /// gaps.
    pub fn peak_total_electron_content(&self) -> Option<TotalElectronContent> {
        self.maps
            .iter()
            .flat_map(TecMap::values)
            .flatten()
            .max_by(|left, right| left.tecu().total_cmp(&right.tecu()))
    }

    /// The value at one grid node and time, interpolated between the two maps
    /// bracketing the time.
    ///
    /// [`None`] where the time falls outside the file's epochs, the node is off
    /// the grid, or either contributing map leaves it unpublished. This is what
    /// the map heatmap draws: the node values as published, interpolated in
    /// time alone.
    pub fn node_value_at(&self, point: GridPoint, time: Timestamp) -> Option<TotalElectronContent> {
        let bracket = self.bracketing_maps(time)?;
        let earlier = bracket.earlier.value_at(point)?.tecu();
        let later = bracket.later.value_at(point)?.tecu();
        Some(TotalElectronContent::from_tecu(
            earlier + (later - earlier) * bracket.fraction_from_earlier,
        ))
    }

    /// The value at a position and time: bilinear between the four
    /// surrounding grid nodes, linear between the two maps bracketing the
    /// time.
    ///
    /// [`None`] where the time falls outside the file's epochs, the latitude
    /// outside the grid, or any contributing node is a gap, which keeps a
    /// published value from being mixed with an unpublished one. A longitude
    /// missing from the grid is wrapped a full turn, so the meridian at both
    /// ends of a global grid is reached either way round.
    pub fn total_electron_content_at(
        &self,
        latitude: Latitude,
        longitude: Longitude,
        time: Timestamp,
    ) -> Option<TotalElectronContent> {
        let latitude_position = self.grid.latitudes.position_of(latitude)?;
        let longitude_position = self.grid.longitudes.position_of(longitude)?;
        let bracket = self.bracketing_maps(time)?;
        let earlier = bracket
            .earlier
            .interpolated_tecu(latitude_position, longitude_position)?;
        let later = bracket
            .later
            .interpolated_tecu(latitude_position, longitude_position)?;
        Some(TotalElectronContent::from_tecu(
            earlier + (later - earlier) * bracket.fraction_from_earlier,
        ))
    }

    /// The epoch of the map nearest `time`, the later one exactly halfway
    /// between two.
    ///
    /// [`None`] for a time outside the file's epochs, which the file says
    /// nothing about.
    pub fn nearest_epoch(&self, time: Timestamp) -> Option<Timestamp> {
        let bracket = bracket_by_epoch(&self.maps, TecMap::epoch, time)?;
        self.maps.get(bracket.nearest_index()).map(TecMap::epoch)
    }

    fn bracketing_maps(&self, time: Timestamp) -> Option<TimeBracket<'_>> {
        let bracket = bracket_by_epoch(&self.maps, TecMap::epoch, time)?;
        Some(TimeBracket {
            earlier: self.maps.get(bracket.earlier_index)?,
            later: self.maps.get(bracket.later_index)?,
            fraction_from_earlier: bracket.fraction_from_earlier,
        })
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::Date;
    use jiff::tz::Offset;
    use rstest::rstest;

    use crate::grid::{AxisDeclaration, GridAxis, LatitudeAxis, LongitudeAxis};

    use super::*;

    fn epoch(hour: i8) -> Timestamp {
        Offset::UTC
            .to_timestamp(Date::constant(2024, 5, 10).at(hour, 0, 0, 0))
            .unwrap()
    }

    fn tecu(value: f64) -> Option<TotalElectronContent> {
        Some(TotalElectronContent::from_tecu(value))
    }

    /// A grid of two latitudes and three longitudes, the last of which
    /// repeats the first meridian a full turn on.
    fn grid() -> MapGrid {
        MapGrid {
            latitudes: LatitudeAxis::new(
                GridAxis::new(AxisDeclaration {
                    first_degrees: 10.0,
                    last_degrees: 0.0,
                    step_degrees: -10.0,
                })
                .unwrap(),
            ),
            longitudes: LongitudeAxis::new(
                GridAxis::new(AxisDeclaration {
                    first_degrees: -180.0,
                    last_degrees: 180.0,
                    step_degrees: 180.0,
                })
                .unwrap(),
            ),
            shell_height_km: 450.0,
        }
    }

    fn map_at(hour: i8, latitude_bands: Vec<Vec<Option<TotalElectronContent>>>) -> TecMap {
        TecMap::new(epoch(hour), latitude_bands)
    }

    fn first_map_bands() -> Vec<Vec<Option<TotalElectronContent>>> {
        vec![
            vec![tecu(10.0), tecu(20.0), tecu(10.0)],
            vec![tecu(30.0), tecu(40.0), tecu(30.0)],
        ]
    }

    /// The same bands with the northwestern node unpublished.
    fn first_map_bands_with_a_gap() -> Vec<Vec<Option<TotalElectronContent>>> {
        vec![
            vec![None, tecu(20.0), tecu(10.0)],
            vec![tecu(30.0), tecu(40.0), tecu(30.0)],
        ]
    }

    fn second_map_bands() -> Vec<Vec<Option<TotalElectronContent>>> {
        vec![
            vec![tecu(20.0), tecu(30.0), tecu(20.0)],
            vec![tecu(40.0), tecu(50.0), tecu(40.0)],
        ]
    }

    fn maps_from(first_bands: Vec<Vec<Option<TotalElectronContent>>>) -> GlobalIonosphereMaps {
        GlobalIonosphereMaps::new(
            grid(),
            SignedDuration::from_hours(2),
            vec![map_at(0, first_bands), map_at(2, second_map_bands())],
        )
    }

    /// Two maps two hours apart, every node of the second ten TECU above the
    /// first.
    fn two_maps() -> GlobalIonosphereMaps {
        maps_from(first_map_bands())
    }

    fn value_at(
        maps: &GlobalIonosphereMaps,
        latitude: f64,
        longitude: f64,
        time: Timestamp,
    ) -> Option<f64> {
        maps.total_electron_content_at(Latitude::new(latitude), Longitude::new(longitude), time)
            .map(TotalElectronContent::tecu)
    }

    #[rstest]
    #[case::a_grid_node(10.0, -180.0, 0, 10.0)]
    #[case::halfway_along_a_longitude_row(10.0, -90.0, 0, 15.0)]
    #[case::halfway_between_two_latitudes(5.0, -180.0, 0, 20.0)]
    #[case::the_center_of_a_cell(5.0, -90.0, 0, 25.0)]
    #[case::the_repeated_meridian(10.0, 180.0, 0, 10.0)]
    #[case::the_last_epoch(10.0, -180.0, 2, 20.0)]
    fn a_value_interpolates_between_the_surrounding_nodes(
        #[case] latitude: f64,
        #[case] longitude: f64,
        #[case] hour: i8,
        #[case] expected: f64,
    ) {
        assert_eq!(
            value_at(&two_maps(), latitude, longitude, epoch(hour)),
            Some(expected)
        );
    }

    #[test]
    fn a_time_between_two_maps_interpolates_between_them() {
        let maps = two_maps();
        assert_eq!(
            value_at(
                &maps,
                10.0,
                -180.0,
                epoch(0).checked_add(SignedDuration::from_mins(30)).unwrap()
            ),
            Some(12.5)
        );
        assert_eq!(value_at(&maps, 5.0, -90.0, epoch(1)), Some(30.0));
    }

    #[rstest]
    #[case::before_the_first_map(-1)]
    #[case::after_the_last_map(3)]
    fn a_time_outside_the_file_has_no_value(#[case] hours_from_the_first_epoch: i64) {
        let time = epoch(0)
            .checked_add(SignedDuration::from_hours(hours_from_the_first_epoch))
            .unwrap();
        assert_eq!(value_at(&two_maps(), 10.0, -180.0, time), None);
    }

    /// The nearest epoch to a time, the later map exactly halfway between
    /// two, and nothing for a time the file does not reach.
    #[rstest]
    #[case::before_the_first_map(-60, None)]
    #[case::the_first_epoch(0, Some(0))]
    #[case::just_short_of_halfway(59, Some(0))]
    #[case::halfway(60, Some(2))]
    #[case::the_last_epoch(120, Some(2))]
    #[case::after_the_last_map(121, None)]
    fn a_time_reads_back_as_the_epoch_nearest_it(
        #[case] minutes_from_the_first_epoch: i64,
        #[case] expected_hour: Option<i8>,
    ) {
        let time = epoch(0)
            .checked_add(SignedDuration::from_mins(minutes_from_the_first_epoch))
            .unwrap();

        assert_eq!(two_maps().nearest_epoch(time), expected_hour.map(epoch));
    }

    #[test]
    fn a_latitude_outside_the_grid_has_no_value() {
        assert_eq!(value_at(&two_maps(), 20.0, -180.0, epoch(0)), None);
        assert_eq!(value_at(&two_maps(), -0.5, -180.0, epoch(0)), None);
    }

    /// The gap sits at the northwestern node of the first map, so it
    /// withholds every query whose cell touches that node and whose time
    /// reaches that map.
    #[rstest]
    #[case::the_gap_itself(-180.0, 0)]
    #[case::another_node_of_the_same_cell(-170.0, 0)]
    #[case::a_time_between_the_two_maps(-180.0, 1)]
    fn a_gap_withholds_every_value_it_contributes_to(#[case] longitude: f64, #[case] hour: i8) {
        let maps = maps_from(first_map_bands_with_a_gap());
        assert_eq!(value_at(&maps, 10.0, longitude, epoch(hour)), None);
    }

    /// At the last epoch only the last map contributes, and it has no gap.
    #[test]
    fn the_map_after_a_gap_returns_a_value_on_its_own_epoch() {
        let maps = maps_from(first_map_bands_with_a_gap());
        assert_eq!(value_at(&maps, 10.0, -180.0, epoch(2)), Some(20.0));
    }

    #[test]
    fn a_cell_away_from_a_gap_still_has_a_value() {
        let maps = maps_from(first_map_bands_with_a_gap());
        assert_eq!(value_at(&maps, 5.0, 90.0, epoch(0)), Some(25.0));
    }

    #[test]
    fn a_file_without_maps_has_no_values_and_no_epochs() {
        let maps = GlobalIonosphereMaps::new(grid(), SignedDuration::from_hours(2), Vec::new());
        assert_eq!(maps.epoch_of_first_map(), None);
        assert_eq!(maps.epoch_of_last_map(), None);
        assert_eq!(maps.peak_total_electron_content(), None);
        assert_eq!(value_at(&maps, 10.0, -180.0, epoch(0)), None);
    }

    #[test]
    fn a_file_of_one_map_covers_only_that_epoch() {
        let maps = GlobalIonosphereMaps::new(
            grid(),
            SignedDuration::from_hours(2),
            vec![map_at(0, first_map_bands())],
        );
        assert_eq!(value_at(&maps, 10.0, -180.0, epoch(0)), Some(10.0));
        assert_eq!(
            value_at(
                &maps,
                10.0,
                -180.0,
                epoch(0).checked_add(SignedDuration::from_secs(1)).unwrap()
            ),
            None
        );
    }

    #[test]
    fn the_peak_is_the_highest_value_in_any_map() {
        let maps = two_maps();
        assert_eq!(maps.peak_total_electron_content(), tecu(50.0));
        assert_eq!(maps.epoch_of_first_map(), Some(epoch(0)));
        assert_eq!(maps.epoch_of_last_map(), Some(epoch(2)));
        assert_eq!(maps.interval(), SignedDuration::from_hours(2));
    }

    /// A node's own value runs between the two maps bracketing the time,
    /// without the spatial interpolation the per-fix value applies.
    #[rstest]
    #[case::the_first_epoch(0, 0, Some(10.0))]
    #[case::halfway_between_the_maps(1, 0, Some(15.0))]
    #[case::the_last_epoch(2, 0, Some(20.0))]
    #[case::a_node_off_the_grid(0, 9, None)]
    fn a_node_interpolates_between_the_bracketing_maps(
        #[case] hour: i8,
        #[case] longitude_index: usize,
        #[case] expected: Option<f64>,
    ) {
        let value = two_maps().node_value_at(
            GridPoint {
                latitude_index: 0,
                longitude_index,
            },
            epoch(hour),
        );
        assert_eq!(value.map(TotalElectronContent::tecu), expected);
    }

    /// A node left unpublished by either map has no value, so a gap never
    /// mixes with a published value.
    #[rstest]
    #[case::the_map_holding_the_gap(0)]
    #[case::a_time_between_the_two_maps(1)]
    fn a_node_a_map_leaves_unpublished_has_no_value(#[case] hour: i8) {
        let maps = maps_from(first_map_bands_with_a_gap());
        assert_eq!(
            maps.node_value_at(
                GridPoint {
                    latitude_index: 0,
                    longitude_index: 0
                },
                epoch(hour)
            ),
            None
        );
    }

    #[test]
    fn a_node_reads_back_by_its_grid_position() {
        let maps = two_maps();
        let map = maps.maps().first().unwrap();
        assert_eq!(
            map.value_at(GridPoint {
                latitude_index: 1,
                longitude_index: 1
            }),
            tecu(40.0)
        );
        assert_eq!(
            map.value_at(GridPoint {
                latitude_index: 2,
                longitude_index: 0
            }),
            None
        );
        assert_eq!(map.values().count(), 6);
    }
}
