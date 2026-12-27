//! Throughput of geodesic point-set diameter across point counts and shapes.

use std::f64::consts::TAU;
use std::hint;

use criterion::{Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_types::coordinates::{Latitude, Longitude};

#[derive(Clone, Copy)]
enum PointCount {
    Count2000,
    Count50000,
}

impl PointCount {
    const fn count(self) -> usize {
        match self {
            Self::Count2000 => 2_000,
            Self::Count50000 => 50_000,
        }
    }
}

impl WorkloadAxis for PointCount {
    const VARIANTS: &'static [Self] = &[Self::Count2000, Self::Count50000];

    fn case_label(self) -> &'static str {
        match self {
            Self::Count2000 => "2000",
            Self::Count50000 => "50000",
        }
    }
}

#[derive(Clone, Copy)]
enum TrackRegion {
    Antimeridian,
    Local,
    Polar,
}

impl TrackRegion {
    fn positions(self, count: usize) -> Vec<(Latitude, Longitude)> {
        match self {
            Self::Local => winding_track(count, Latitude::new(55.6), Longitude::new(12.5)),
            Self::Antimeridian => winding_track(count, Latitude::new(0.0), Longitude::new(179.95)),
            Self::Polar => polar_track(count),
        }
    }
}

impl WorkloadAxis for TrackRegion {
    const VARIANTS: &'static [Self] = &[Self::Local, Self::Antimeridian, Self::Polar];

    fn case_label(self) -> &'static str {
        match self {
            Self::Antimeridian => "antimeridian",
            Self::Local => "local",
            Self::Polar => "polar",
        }
    }
}

fn winding_track(
    count: usize,
    center_lat: Latitude,
    center_lon: Longitude,
) -> Vec<(Latitude, Longitude)> {
    (0..count)
        .map(|i| {
            let t = i as f64 / count.max(1) as f64;
            let lat = center_lat.as_degrees()
                + 0.08 * (t * 7.0 * TAU).sin()
                + 0.03 * (t * 23.0 * TAU).cos();
            let raw_lon = center_lon.as_degrees()
                + 0.12 * (t * 5.0 * TAU).cos()
                + 0.04 * (t * 19.0 * TAU).sin();
            let lon = (raw_lon + 180.0).rem_euclid(360.0) - 180.0;
            (Latitude::new(lat), Longitude::new(lon))
        })
        .collect()
}

fn polar_track(count: usize) -> Vec<(Latitude, Longitude)> {
    (0..count)
        .map(|i| {
            let t = i as f64 / count.max(1) as f64;
            let colat = 0.04 + 0.05 * (t * 7.0 * TAU).sin().abs() + 0.02 * (t * 19.0 * TAU).cos();
            let lat = 90.0 - colat;
            let raw_lon = -180.0 + 360.0 * (t * 3.0).fract();
            let lon = (raw_lon + 180.0).rem_euclid(360.0) - 180.0;
            (Latitude::new(lat), Longitude::new(lon))
        })
        .collect()
}

fn bench_point_set_diameter(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("point_set_diameter");
    group.sample_size(20);

    for &region in TrackRegion::VARIANTS {
        for &count in PointCount::VARIANTS {
            let positions = region.positions(count.count());
            let case = benchmark_case_name!("diameter", region, count);
            let diameter_m = gt_geo_math::point_set_diameter_m(&positions);
            assert!(
                diameter_m.is_finite() && diameter_m > 5_000.0 && diameter_m < 50_000.0,
                "{case} diameter_m={diameter_m}"
            );

            group.throughput(Throughput::Elements(count.count() as u64));
            group.bench_function(&case, |bencher| {
                bencher.iter(|| gt_geo_math::point_set_diameter_m(hint::black_box(&positions)));
            });
        }
    }

    group.finish();
}

benchmark_entry_point!(bench_point_set_diameter);
