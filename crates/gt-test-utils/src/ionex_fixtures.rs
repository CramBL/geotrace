//! Ionospheric maps for tests that archive or read a TEC day.

use gt_ionex::grid::{AxisDeclaration, GridAxis, LatitudeAxis, LongitudeAxis, MapGrid};
use gt_ionex::maps::{GlobalIonosphereMaps, TecMap};
use gt_ionex::tec::TotalElectronContent;
use jiff::SignedDuration;
use jiff::civil::Date;
use jiff::tz::Offset;

/// Maps of `day` whose every node holds one value, at the whole hours listed
/// in `samples`, counted from that day's midnight. Hour 24 is the map at the
/// end of the day, which a published file dates to the next day's midnight.
#[expect(
    clippy::expect_used,
    reason = "Test fixture: fixed grid axes and valid in-range calendar epochs"
)]
pub fn uniform_maps(day: Date, samples: &[(i64, f64)]) -> GlobalIonosphereMaps {
    let midnight = Offset::UTC
        .to_timestamp(day.at(0, 0, 0, 0))
        .expect("a calendar date");
    let axis = |first_degrees, last_degrees, step_degrees| {
        GridAxis::new(AxisDeclaration {
            first_degrees,
            last_degrees,
            step_degrees,
        })
        .expect("axis")
    };
    let grid = MapGrid {
        latitudes: LatitudeAxis::new(axis(57.5, 52.5, -2.5)),
        longitudes: LongitudeAxis::new(axis(10.0, 15.0, 5.0)),
        shell_height_km: 450.0,
    };
    let maps = samples
        .iter()
        .map(|&(hours, tecu)| {
            TecMap::new(
                midnight
                    .checked_add(SignedDuration::from_hours(hours))
                    .expect("an epoch in range"),
                vec![vec![Some(TotalElectronContent::from_tecu(tecu)); 2]; 3],
            )
        })
        .collect();
    GlobalIonosphereMaps::new(grid, SignedDuration::from_hours(2), maps)
}
