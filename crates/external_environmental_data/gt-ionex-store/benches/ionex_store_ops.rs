//! Throughput of IONEX archive day-index listing, batch product lookup,
//! full-day map reads, and 28-day quiet-time node sampling.

use std::collections::BTreeMap;
use std::hint;

use criterion::{Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_hdf5_archive::WritableDayArchive as _;
use gt_ionex::IonexProduct;
use gt_ionex::grid::{AxisDeclaration, GridAxis, GridPoint, LatitudeAxis, LongitudeAxis, MapGrid};
use gt_ionex::maps::{GlobalIonosphereMaps, TecMap};
use gt_ionex::tec::TotalElectronContent;
use gt_ionex_store::{FILE_NAME, IonexStore, ReadOnlyIonexStore};
use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{SignedDuration, Span, Timestamp};
use tempfile::TempDir;

#[derive(Clone, Copy)]
enum IndexedDays {
    Days30,
    Days365,
}

impl IndexedDays {
    const fn count(self) -> usize {
        match self {
            Self::Days30 => 30,
            Self::Days365 => 365,
        }
    }
}

impl WorkloadAxis for IndexedDays {
    const VARIANTS: &'static [Self] = &[Self::Days30, Self::Days365];

    fn case_label(self) -> &'static str {
        match self {
            Self::Days30 => "30_days",
            Self::Days365 => "365_days",
        }
    }
}

#[derive(Clone, Copy)]
enum LookupBatch {
    Window28,
    Year365,
}

impl LookupBatch {
    const fn query_days(self) -> usize {
        match self {
            Self::Window28 => 28,
            Self::Year365 => 365,
        }
    }
}

impl WorkloadAxis for LookupBatch {
    const VARIANTS: &'static [Self] = &[Self::Window28, Self::Year365];

    fn case_label(self) -> &'static str {
        match self {
            Self::Window28 => "28_days",
            Self::Year365 => "365_days",
        }
    }
}

#[derive(Clone, Copy)]
enum ProductGrid {
    Final,
    Rapid,
}

impl ProductGrid {
    const fn map_count(self) -> usize {
        match self {
            Self::Final => 13,
            Self::Rapid => 25,
        }
    }

    const fn interval_hours(self) -> i64 {
        match self {
            Self::Final => 2,
            Self::Rapid => 1,
        }
    }

    const fn product(self) -> IonexProduct {
        match self {
            Self::Final => IonexProduct::Final,
            Self::Rapid => IonexProduct::Rapid,
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "benchmark grid declarations are constant valid JPL IONEX grids"
    )]
    fn map_grid(self) -> MapGrid {
        let (lat_bounds, lon_bounds) = match self {
            Self::Final => ((87.5, -87.5, -2.5), (-180.0, 180.0, 5.0)),
            Self::Rapid => ((88.0, -88.0, -2.0), (-180.0, 180.0, 2.0)),
        };
        MapGrid {
            latitudes: LatitudeAxis::new(
                GridAxis::new(AxisDeclaration {
                    first_degrees: lat_bounds.0,
                    last_degrees: lat_bounds.1,
                    step_degrees: lat_bounds.2,
                })
                .expect("latitude axis"),
            ),
            longitudes: LongitudeAxis::new(
                GridAxis::new(AxisDeclaration {
                    first_degrees: lon_bounds.0,
                    last_degrees: lon_bounds.1,
                    step_degrees: lon_bounds.2,
                })
                .expect("longitude axis"),
            ),
            shell_height_km: 450.0,
        }
    }

    fn nodes_per_day(self) -> usize {
        let grid = self.map_grid();
        self.map_count() * grid.latitudes.node_count() * grid.longitudes.node_count()
    }
}

impl WorkloadAxis for ProductGrid {
    const VARIANTS: &'static [Self] = &[Self::Final, Self::Rapid];

    fn case_label(self) -> &'static str {
        match self {
            Self::Final => "final",
            Self::Rapid => "rapid",
        }
    }
}

#[derive(Clone, Copy)]
enum SampleSpan {
    AllDayEpochs,
    SingleEpoch,
}

impl WorkloadAxis for SampleSpan {
    const VARIANTS: &'static [Self] = &[Self::SingleEpoch, Self::AllDayEpochs];

    fn case_label(self) -> &'static str {
        match self {
            Self::SingleEpoch => "single_epoch",
            Self::AllDayEpochs => "all_day_epochs",
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark date arithmetic stays within valid 2024-2025 dates"
)]
fn day(offset: i64) -> Date {
    BASE_DAY
        .checked_add(Span::new().days(offset))
        .expect("date offset")
}

#[expect(
    clippy::expect_used,
    reason = "benchmark timestamps stay within valid UTC calendar bounds"
)]
fn epoch(day: Date, hour: i64) -> Timestamp {
    Offset::UTC
        .to_timestamp(day.at(0, 0, 0, 0))
        .expect("midnight")
        .checked_add(SignedDuration::from_hours(hour))
        .expect("epoch")
}

#[expect(
    clippy::expect_used,
    reason = "benchmark fixture grid declaration is constant and valid"
)]
fn minimal_day(archived: Date) -> GlobalIonosphereMaps {
    let grid = MapGrid {
        latitudes: LatitudeAxis::new(
            GridAxis::new(AxisDeclaration {
                first_degrees: 10.0,
                last_degrees: 0.0,
                step_degrees: -10.0,
            })
            .expect("latitudes"),
        ),
        longitudes: LongitudeAxis::new(
            GridAxis::new(AxisDeclaration {
                first_degrees: -180.0,
                last_degrees: 180.0,
                step_degrees: 180.0,
            })
            .expect("longitudes"),
        ),
        shell_height_km: 450.0,
    };
    let bands = vec![
        vec![
            Some(TotalElectronContent::from_tecu(10.0)),
            Some(TotalElectronContent::from_tecu(20.0)),
            Some(TotalElectronContent::from_tecu(10.0)),
        ],
        vec![
            Some(TotalElectronContent::from_tecu(30.0)),
            Some(TotalElectronContent::from_tecu(40.0)),
            Some(TotalElectronContent::from_tecu(30.0)),
        ],
    ];
    GlobalIonosphereMaps::new(
        grid,
        SignedDuration::from_hours(2),
        vec![TecMap::new(epoch(archived, 0), bands)],
    )
}

fn synthetic_day(
    archived: Date,
    day_index: usize,
    product_grid: ProductGrid,
    gap_node: Option<(usize, GridPoint)>,
) -> GlobalIonosphereMaps {
    let grid = product_grid.map_grid();
    let lat_count = grid.latitudes.node_count();
    let lon_count = grid.longitudes.node_count();
    let step_hours = product_grid.interval_hours();
    let maps = (0..product_grid.map_count())
        .map(|map_index| {
            let base = (day_index as f64) * 1.5 + (map_index as f64) * 0.5;
            let bands = (0..lat_count)
                .map(|latitude_index| {
                    (0..lon_count)
                        .map(|longitude_index| {
                            if gap_node
                                == Some((
                                    map_index,
                                    GridPoint {
                                        latitude_index,
                                        longitude_index,
                                    },
                                ))
                            {
                                None
                            } else {
                                Some(TotalElectronContent::from_tecu(
                                    base + (latitude_index as f64) * 0.25
                                        + (longitude_index as f64) * 0.125,
                                ))
                            }
                        })
                        .collect()
                })
                .collect();
            TecMap::new(epoch(archived, map_index as i64 * step_hours), bands)
        })
        .collect();
    GlobalIonosphereMaps::new(grid, SignedDuration::from_hours(step_hours), maps)
}

#[expect(
    clippy::expect_used,
    reason = "benchmark lookup fails immediately on archive read errors"
)]
fn lookup_products(store: &ReadOnlyIonexStore, days: &[Date]) -> Vec<Option<IonexProduct>> {
    let archived = store.archived_products().expect("archived products");
    days.iter()
        .map(|target| archived.get(target).copied())
        .collect()
}

#[expect(
    clippy::expect_used,
    reason = "benchmark sampling fails immediately on archive read errors"
)]
fn sample_quiet_time_nodes(
    store: &ReadOnlyIonexStore,
    queries: &[(Date, GridPoint, Timestamp)],
) -> Vec<Option<TotalElectronContent>> {
    let mut by_day: BTreeMap<Date, Vec<(usize, GridPoint, Timestamp)>> = BTreeMap::new();
    for (position, &(query_day, node, instant)) in queries.iter().enumerate() {
        by_day
            .entry(query_day)
            .or_default()
            .push((position, node, instant));
    }

    let mut results = vec![None; queries.len()];
    for (query_day, day_queries) in by_day {
        let maps = store.day_maps(query_day).expect("day maps");
        for (position, node, instant) in day_queries {
            if let Some(slot) = results.get_mut(position) {
                *slot = maps
                    .as_ref()
                    .and_then(|maps| maps.node_value_at(node, instant));
            }
        }
    }
    results
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if archive creation fails"
)]
fn bench_archived_days(criterion: &mut Criterion) {
    let dir = TempDir::new().expect("temp dir");
    let mut group = criterion.benchmark_group("ionex_archived_days");

    for &indexed_days in IndexedDays::VARIANTS {
        let day_count = indexed_days.count();
        let path = dir.path().join(format!("archived_days_{day_count}.h5"));
        let store = IonexStore::open_or_create(&path).expect("create archive");
        let half = day_count / 2;
        for step in 0..day_count {
            // Interleave upper and lower halves so index rows are unsorted on disk.
            let offset = if step % 2 == 0 {
                half + step / 2
            } else {
                step / 2
            };
            let archived = day(offset as i64);
            let product = if offset % 5 == 0 {
                IonexProduct::Rapid
            } else {
                IonexProduct::Final
            };
            store
                .insert_or_replace_day(
                    archived,
                    BENCH_HOST,
                    Timestamp::UNIX_EPOCH,
                    product,
                    &minimal_day(archived),
                )
                .expect("insert day");
        }

        let case = benchmark_case_name!("archived_days", indexed_days);
        let listed = store.archived_days().expect("archived days");
        assert_eq!(listed.len(), day_count, "{case} day count");
        assert_eq!(
            listed.first().map(|entry| entry.day),
            Some(day(0)),
            "{case} oldest day"
        );
        assert_eq!(
            listed.last().map(|entry| entry.day),
            Some(day(day_count as i64 - 1)),
            "{case} newest day"
        );

        group.throughput(Throughput::Elements(day_count as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter(|| store.archived_days().expect("archived days"));
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if archive creation fails"
)]
fn bench_product_lookup(criterion: &mut Criterion) {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join(FILE_NAME);
    let store = IonexStore::open_or_create(&path).expect("create archive");

    for offset in 0..PRODUCT_ARCHIVE_DAYS {
        let archived = day(offset as i64);
        let product = if offset % 4 == 0 {
            IonexProduct::Rapid
        } else {
            IonexProduct::Final
        };
        store
            .insert_or_replace_day(
                archived,
                BENCH_HOST,
                Timestamp::UNIX_EPOCH,
                product,
                &minimal_day(archived),
            )
            .expect("insert day");
    }

    let mut group = criterion.benchmark_group("ionex_product_lookup");
    for &batch in LookupBatch::VARIANTS {
        let query_count = batch.query_days();
        let queried_days: Vec<Date> = (0..query_count).map(|offset| day(offset as i64)).collect();
        let case = benchmark_case_name!("product_lookup", batch);
        let products = lookup_products(&store, &queried_days);
        assert_eq!(products.len(), query_count, "{case} len");
        let expected_archived = query_count.min(PRODUCT_ARCHIVE_DAYS);
        assert_eq!(
            products.iter().flatten().count(),
            expected_archived,
            "{case} archived count"
        );
        assert_eq!(
            products.first().copied(),
            Some(Some(IonexProduct::Rapid)),
            "{case} first product"
        );

        group.throughput(Throughput::Elements(query_count as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter(|| lookup_products(&store, hint::black_box(&queried_days)));
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if archive creation fails"
)]
fn bench_day_maps(criterion: &mut Criterion) {
    let dir = TempDir::new().expect("temp dir");
    let mut group = criterion.benchmark_group("ionex_day_maps");

    for &product_grid in ProductGrid::VARIANTS {
        let path = dir
            .path()
            .join(format!("day_maps_{}.h5", product_grid.case_label()));
        let store = IonexStore::open_or_create(&path).expect("create archive");
        let target_day = day(1);
        let gap = (0, TARGET_NODE);

        for offset in 0..3 {
            let archived = day(offset as i64);
            let maps = synthetic_day(
                archived,
                offset,
                product_grid,
                (archived == target_day).then_some(gap),
            );
            store
                .insert_or_replace_day(
                    archived,
                    BENCH_HOST,
                    Timestamp::UNIX_EPOCH,
                    product_grid.product(),
                    &maps,
                )
                .expect("insert day");
        }

        let case = benchmark_case_name!("day_maps", product_grid);
        let read = store
            .day_maps(target_day)
            .expect("day maps")
            .expect("archived day");
        assert_eq!(read.maps().len(), product_grid.map_count(), "{case} maps");
        assert_eq!(read.grid(), product_grid.map_grid(), "{case} grid");
        assert_eq!(
            read.maps()
                .first()
                .and_then(|map| map.value_at(TARGET_NODE)),
            None,
            "{case} gap preserved"
        );
        assert!(
            read.maps()
                .get(1)
                .and_then(|map| map.value_at(TARGET_NODE))
                .is_some(),
            "{case} published node"
        );

        group.throughput(Throughput::Elements(product_grid.nodes_per_day() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_with_large_drop(|| {
                store
                    .day_maps(hint::black_box(target_day))
                    .expect("day maps")
            });
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if archive creation fails"
)]
fn bench_quiet_time_sample(criterion: &mut Criterion) {
    let dir = TempDir::new().expect("temp dir");
    let mut group = criterion.benchmark_group("ionex_quiet_time_sample");
    group.sample_size(QUIET_TIME_SAMPLE_SIZE);

    for &product_grid in ProductGrid::VARIANTS {
        let path = dir
            .path()
            .join(format!("quiet_time_{}.h5", product_grid.case_label()));
        let store = IonexStore::open_or_create(&path).expect("create archive");

        for offset in 0..QUIET_TIME_ARCHIVED_DAYS {
            let archived = day(offset as i64);
            let gap = (offset == GAP_DAY_INDEX).then_some((0, TARGET_NODE));
            let maps = synthetic_day(archived, offset, product_grid, gap);
            store
                .insert_or_replace_day(
                    archived,
                    BENCH_HOST,
                    Timestamp::UNIX_EPOCH,
                    product_grid.product(),
                    &maps,
                )
                .expect("insert day");
        }

        let step_hours = product_grid.interval_hours();
        for &span in SampleSpan::VARIANTS {
            let hours: Vec<i64> = match span {
                SampleSpan::SingleEpoch => vec![12],
                SampleSpan::AllDayEpochs => (0..product_grid.map_count())
                    .map(|index| index as i64 * step_hours)
                    .collect(),
            };
            let mut queries = Vec::with_capacity(QUIET_TIME_WINDOW_DAYS * hours.len());
            for offset in 0..QUIET_TIME_WINDOW_DAYS {
                let query_day = day(offset as i64);
                for &hour in &hours {
                    queries.push((query_day, TARGET_NODE, epoch(query_day, hour)));
                }
            }

            let case = benchmark_case_name!("quiet_time_sample", product_grid, span);
            let sampled = sample_quiet_time_nodes(&store, &queries);
            assert_eq!(sampled.len(), queries.len(), "{case} result count");
            let expected_missing =
                hours.len() + usize::from(matches!(span, SampleSpan::AllDayEpochs));
            assert_eq!(
                sampled.iter().filter(|value| value.is_none()).count(),
                expected_missing,
                "{case} missing and gap count"
            );

            group.throughput(Throughput::Elements(queries.len() as u64));
            group.bench_function(&case, |bencher| {
                bencher.iter(|| sample_quiet_time_nodes(&store, hint::black_box(&queries)));
            });
        }
    }

    group.finish();
}

const BASE_DAY: Date = Date::constant(2024, 5, 1);
const BENCH_HOST: &str = "https://sideshow.jpl.nasa.gov/pub/iono_daily";
const PRODUCT_ARCHIVE_DAYS: usize = 300;
const QUIET_TIME_WINDOW_DAYS: usize = 28;
const QUIET_TIME_ARCHIVED_DAYS: usize = 27;
const GAP_DAY_INDEX: usize = 5;
const QUIET_TIME_SAMPLE_SIZE: usize = 10;
const TARGET_NODE: GridPoint = GridPoint {
    latitude_index: 13,
    longitude_index: 38,
};

benchmark_entry_point!(
    bench_archived_days,
    bench_product_lookup,
    bench_day_maps,
    bench_quiet_time_sample,
);
