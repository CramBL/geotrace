//! Days written into an archive.

use chrono::NaiveDate;
use gt_store::{
    EnvironmentArchive, GeomagneticIndexArchive, InterferenceArchive, SolarFlareArchive,
    TecMapArchive,
};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::app::{civil_date, environment_storage};

/// Archive `day` in `store` with no aircraft observations. The fetch worker
/// writes an empty day when the service reports none.
pub fn archive_an_empty_interference_day(store: &InterferenceArchive, day: NaiveDate) {
    environment_storage::archive_one_day(
        store,
        EnvironmentArchive::AircraftInterference.day_insert_registration(day),
        |archive| archive.insert_day(civil_date::to_jiff(day), "host", Timestamp::now(), &[]),
    );
}

/// A Kp day archived as the fetch worker leaves one: eight three-hour periods,
/// each at `first_period_index` plus the period number modulo five.
pub fn archive_kp_day(store: &GeomagneticIndexArchive, day: NaiveDate, first_period_index: f64) {
    let kp_day = civil_date::to_jiff(day);
    let midnight = Offset::UTC
        .to_timestamp(kp_day.at(0, 0, 0, 0))
        .expect("a calendar date");
    let samples = (0..8_u32)
        .map(|period| gt_solar::series::KpSample {
            period_start: midnight
                .checked_add(SignedDuration::from_hours(i64::from(period) * 3))
                .expect("an epoch in range"),
            activity: gt_solar::activity::GeomagneticActivity::from_published_value(
                gt_solar::GeomagneticIndex::Kp,
                first_period_index + f64::from(period % 5),
            ),
            status: gt_solar::series::KpStatus::Definitive,
        })
        .collect();
    environment_storage::archive_one_day(
        store,
        EnvironmentArchive::GeomagneticIndices.day_insert_registration(day),
        |archive| {
            archive.insert_or_replace_kp_day(
                kp_day,
                "host",
                Timestamp::now(),
                &gt_solar::series::KpSeries { samples },
            )?;
            archive.insert_or_replace_hp30_day(
                kp_day,
                "host",
                Timestamp::now(),
                &gt_solar::series::Hp30Series { samples: vec![] },
            )
        },
    );
}

/// Archive one UTC day of TEC maps over the recording's own position, every
/// node standing at `tecu`, two hours apart.
pub fn archive_tec_day(store: &TecMapArchive, day: NaiveDate, tecu: f64) {
    let axis = |first_degrees: f64, last_degrees: f64, step_degrees: f64| {
        gt_ionex::grid::GridAxis::new(gt_ionex::grid::AxisDeclaration {
            first_degrees,
            last_degrees,
            step_degrees,
        })
        .expect("axis")
    };
    let grid = gt_ionex::grid::MapGrid {
        latitudes: gt_ionex::grid::LatitudeAxis::new(axis(55.0, 50.0, -2.5)),
        longitudes: gt_ionex::grid::LongitudeAxis::new(axis(-5.0, 5.0, 5.0)),
        shell_height_km: 450.0,
    };
    let tec_day = civil_date::to_jiff(day);
    let midnight = Offset::UTC
        .to_timestamp(tec_day.at(0, 0, 0, 0))
        .expect("a calendar date");
    let maps = (0..=12)
        .map(|step| {
            gt_ionex::maps::TecMap::new(
                midnight
                    .checked_add(SignedDuration::from_hours(step * 2))
                    .expect("an epoch in range"),
                vec![vec![Some(gt_ionex::tec::TotalElectronContent::from_tecu(tecu)); 3]; 3],
            )
        })
        .collect();
    environment_storage::archive_one_day(
        store,
        EnvironmentArchive::IonosphericTec.day_insert_registration(day),
        |archive| {
            archive.insert_or_replace_day(
                tec_day,
                "host",
                Timestamp::now(),
                gt_ionex::IonexProduct::Final,
                &gt_ionex::maps::GlobalIonosphereMaps::new(
                    grid,
                    SignedDuration::from_hours(2),
                    maps,
                ),
            )
        },
    );
}

/// The flares of the May 2024 storm, as the fetch worker archives a day:
/// classes spread across the scale so each marker colour is drawn.
pub fn archive_flare_day(store: &SolarFlareArchive, day: NaiveDate, peaks: &[(u32, &str)]) {
    let flare_day = civil_date::to_jiff(day);
    let flares: Vec<gt_flare::SolarFlare> = peaks
        .iter()
        .map(|&(hour, class_type)| {
            let hour = i8::try_from(hour).expect("hour of day");
            let peak = Offset::UTC
                .to_timestamp(flare_day.at(hour, 13, 0, 0))
                .expect("peak timestamp");
            gt_flare::SolarFlare {
                id: format!("{peak}-FLR-001"),
                begin: peak
                    .checked_sub(SignedDuration::from_mins(28))
                    .expect("begin timestamp"),
                peak,
                end: Some(
                    peak.checked_add(SignedDuration::from_mins(23))
                        .expect("end timestamp"),
                ),
                classification: class_type.parse().expect("a published class"),
                source_location: Some("S20W25".to_owned()),
                active_region: Some(13664),
            }
        })
        .collect();
    environment_storage::archive_one_day(
        store,
        EnvironmentArchive::SolarFlares.day_insert_registration(day),
        |archive| archive.insert_or_replace_day(flare_day, "host", Timestamp::now(), &flares),
    );
}
