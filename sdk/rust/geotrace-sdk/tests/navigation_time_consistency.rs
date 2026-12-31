#![expect(
    clippy::panic_in_result_fn,
    reason = "test functions propagate setup errors and assert decoded values"
)]

use std::error::Error;

use geotrace_sdk::NavFile;
use geotrace_sdk_test_util as test_util;
use hdf5_pure::{AttrValue, Error as Hdf5Error, FileBuilder};
use rstest::rstest;

struct NavigationTimes<'a> {
    axis: &'a [i64],
    gps: Option<&'a [u64]>,
    sys: Option<&'a [u64]>,
}

impl NavigationTimes<'_> {
    fn file(&self, version: u32) -> Result<Vec<u8>, Hdf5Error> {
        let mut file = FileBuilder::new();
        file.set_attr("geotrace_version", AttrValue::String(version.to_string()));
        let mut group = file.create_group("nav_points");
        let rows = self.axis.len();
        group
            .create_dataset("time")
            .with_data::<i64>(self.axis)
            .with_shape(&[rows as u64]);
        for (name, values) in [("gps_time_us", self.gps), ("sys_time_us", self.sys)] {
            if let Some(values) = values {
                group
                    .create_dataset(name)
                    .with_data::<u64>(values)
                    .with_shape(&[values.len() as u64]);
            }
        }
        for name in ["lat", "lon", "heading", "speed_mps"] {
            group
                .create_dataset(name)
                .with_data::<f64>(&vec![0.0; rows])
                .with_shape(&[rows as u64]);
        }
        if version == 3 {
            for name in [
                "state",
                "method",
                "dimension",
                "position_provenance",
                "used_count_present",
            ] {
                group
                    .create_dataset(name)
                    .with_data::<u8>(&vec![0; rows])
                    .with_shape(&[rows as u64]);
            }
            group
                .create_dataset("used_count")
                .with_data::<u32>(&vec![u32::MAX; rows])
                .with_shape(&[rows as u64]);
            for name in ["hdop", "vdop", "pdop"] {
                group
                    .create_dataset(name)
                    .with_data::<f64>(&vec![f64::NAN; rows])
                    .with_shape(&[rows as u64]);
            }
        }
        file.add_group(group.finish());
        file.finish()
    }
}

#[rstest]
#[case::receiver(NavigationTimes { axis: &[0, 10], gps: Some(&[0, 20]), sys: None }, 20)]
#[case::host(NavigationTimes { axis: &[0, 10], gps: Some(&[0, u64::MAX]), sys: Some(&[0, 20]) }, 20)]
#[case::both(NavigationTimes { axis: &[0, 10], gps: Some(&[0, 20]), sys: Some(&[0, 10]) }, 20)]
#[case::signed(NavigationTimes { axis: &[0, 10], gps: Some(&[0, (-20_i64).cast_unsigned()]), sys: None }, -20)]
fn conflicting_navigation_time_fails(
    #[values(2, 3)] version: u32,
    #[case] times: NavigationTimes<'_>,
    #[case] expected: i64,
) -> Result<(), Box<dyn Error>> {
    let bytes = times.file(version)?;
    let error = NavFile::read(bytes.as_slice())
        .err()
        .ok_or("expected a conflict")?;
    assert_eq!(
        error.to_string(),
        format!(
            "nav_points/time: record 1 has 10 microseconds, expected {expected} from the recorded clocks"
        )
    );
    Ok(())
}

#[rstest]
#[case::receiver(NavigationTimes { axis: &[-20], gps: Some(&[(-20_i64).cast_unsigned()]), sys: None }, ExpectedClocks { gps_us: Some(-20), sys_us: None })]
#[case::host(NavigationTimes { axis: &[-20], gps: Some(&[u64::MAX]), sys: Some(&[(-20_i64).cast_unsigned()]) }, ExpectedClocks { gps_us: None, sys_us: Some(-20) })]
#[case::both(NavigationTimes { axis: &[-20], gps: Some(&[(-20_i64).cast_unsigned()]), sys: Some(&[10]) }, ExpectedClocks { gps_us: Some(-20), sys_us: Some(10) })]
#[case::legacy_axis(NavigationTimes { axis: &[-20], gps: None, sys: None }, ExpectedClocks { gps_us: Some(-20), sys_us: None })]
#[case::legacy_axis_with_host(NavigationTimes { axis: &[-20], gps: None, sys: Some(&[10]) }, ExpectedClocks { gps_us: Some(-20), sys_us: Some(10) })]
fn consistent_navigation_time_preserves_clocks(
    #[values(2, 3)] version: u32,
    #[case] times: NavigationTimes<'_>,
    #[case] expected: ExpectedClocks,
) -> Result<(), Box<dyn Error>> {
    let bytes = times.file(version)?;
    let file = NavFile::read(bytes.as_slice())?;
    let time = file
        .nav_points()
        .first()
        .ok_or("missing navigation point")?
        .fix
        .time;
    assert_eq!(
        time.gps_time().map(|time| time.as_microsecond()),
        expected.gps_us
    );
    assert_eq!(
        time.sys_time().map(|time| time.as_microsecond()),
        expected.sys_us
    );
    let times: Vec<_> = file
        .nav_points()
        .iter()
        .map(|point| point.fix.time)
        .collect();
    assert_eq!(
        times
            .iter()
            .map(|time| time.effective().as_microsecond())
            .collect::<Vec<_>>(),
        [-20]
    );
    let round_trip = test_util::round_trip(&file)?;
    assert_eq!(
        round_trip
            .nav_points()
            .iter()
            .map(|point| point.fix.time)
            .collect::<Vec<_>>(),
        times
    );
    Ok(())
}

#[test]
fn version_one_preserves_legacy_timestamp_precedence() -> Result<(), Box<dyn Error>> {
    let bytes = NavigationTimes {
        axis: &[10],
        gps: Some(&[20]),
        sys: Some(&[30]),
    }
    .file(1)?;
    let file = NavFile::read(bytes.as_slice())?;
    assert_eq!(
        file.nav_points()
            .first()
            .ok_or("missing navigation point")?
            .fix
            .effective_gps_time()
            .as_microsecond(),
        20
    );
    Ok(())
}

#[rstest]
#[case::length(
    NavigationTimes { axis: &[10], gps: Some(&[20, 30]), sys: None },
    "dataset \"gps_time_us\" in group \"nav_points\": expected 1 rows but found 2"
)]
#[case::receiver_range(
    NavigationTimes { axis: &[10], gps: Some(&[i64::MAX.cast_unsigned()]), sys: None },
    "nav_points/gps_time_us: record 0 holds 9223372036854775807 microseconds, past the range a UTC timestamp covers"
)]
#[case::host_range(
    NavigationTimes { axis: &[10], gps: Some(&[20]), sys: Some(&[i64::MAX.cast_unsigned()]) },
    "nav_points/sys_time_us: record 0 holds 9223372036854775807 microseconds, past the range a UTC timestamp covers"
)]
#[case::absent(
    NavigationTimes { axis: &[10], gps: Some(&[u64::MAX]), sys: Some(&[u64::MAX]) },
    "nav point 0 has neither a receiver nor a host timestamp"
)]
fn navigation_timestamp_errors_precede_consistency(
    #[case] times: NavigationTimes<'_>,
    #[case] expected: &str,
) -> Result<(), Box<dyn Error>> {
    let bytes = times.file(2)?;
    let error = NavFile::read(bytes.as_slice())
        .err()
        .ok_or("expected a timestamp error")?;
    assert_eq!(error.to_string(), expected);
    Ok(())
}

struct ExpectedClocks {
    gps_us: Option<i64>,
    sys_us: Option<i64>,
}
