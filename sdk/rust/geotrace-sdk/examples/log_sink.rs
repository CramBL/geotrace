#![allow(
    clippy::restriction,
    clippy::disallowed_methods,
    clippy::allow_attributes,
    reason = "SDK example"
)]

use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};

use geotrace_sdk::jiff::Timestamp;
use geotrace_sdk::{
    Angle, Constellation, NavFileBuilder, NavFix, NavFixTime, Satellite, SatelliteReport,
    SignedDuration,
};
use log::{Level, LevelFilter, Log, Metadata, Record};

struct StdoutLogger {
    warn_count: AtomicUsize,
    debug_count: AtomicUsize,
}

impl Log for StdoutLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        match record.level() {
            Level::Warn => {
                self.warn_count.fetch_add(1, Ordering::Relaxed);
            }
            Level::Debug => {
                self.debug_count.fetch_add(1, Ordering::Relaxed);
            }
            Level::Error | Level::Info | Level::Trace => {}
        }
        println!(
            "[{}] {}: {}",
            record.level(),
            record.target(),
            record.args()
        );
    }

    fn flush(&self) {}
}

fn build_with_satellite_report(
    fix_time: Timestamp,
    report_offset_ms: i64,
    snr_dbhz: f32,
) -> Result<(), Box<dyn Error>> {
    let report_time = fix_time + SignedDuration::from_millis(report_offset_ms);
    let mut builder = NavFileBuilder::new().open();
    builder.add(
        NavFix::builder()
            .time(NavFixTime::Receiver(fix_time))
            .lat(Angle::degrees(LATITUDE_DEG))
            .lon(Angle::degrees(LONGITUDE_DEG))
            .build(),
    );
    builder.add(
        SatelliteReport::builder()
            .time(NavFixTime::Receiver(report_time))
            .tracked(vec![
                Satellite::builder()
                    .constellation(Constellation::Gps)
                    .prn(SATELLITE_PRN)
                    .in_fix(true)
                    .snr(snr_dbhz)
                    .build(),
            ])
            .build(),
    );
    builder.finish()?;
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    log::set_logger(&LOGGER).map_err(|err| err.to_string())?;
    log::set_max_level(LevelFilter::Warn);

    let fix_time = Timestamp::from_second(FIX_EPOCH_SECS)?;
    let result = (|| -> Result<(), Box<dyn Error>> {
        build_with_satellite_report(fix_time, 0, SENTINEL_SNR_DBHZ)?;
        if LOGGER.warn_count.load(Ordering::Relaxed) != 1 {
            return Err("expected 1 warning record at LevelFilter::Warn".into());
        }

        build_with_satellite_report(fix_time, GHOST_REPORT_OFFSET_MS, NOMINAL_SNR_DBHZ)?;
        if LOGGER.debug_count.load(Ordering::Relaxed) != 0 {
            return Err("expected 0 debug records at LevelFilter::Warn".into());
        }

        log::set_max_level(LevelFilter::Debug);
        build_with_satellite_report(fix_time, GHOST_REPORT_OFFSET_MS, NOMINAL_SNR_DBHZ)?;
        if LOGGER.debug_count.load(Ordering::Relaxed) != 1 {
            return Err("expected 1 debug record at LevelFilter::Debug".into());
        }
        Ok(())
    })();

    // Set the max level to Off to stop forwarding. The log crate keeps a registered logger for
    // the process lifetime.
    log::set_max_level(LevelFilter::Off);
    result
}

static LOGGER: StdoutLogger = StdoutLogger {
    warn_count: AtomicUsize::new(0),
    debug_count: AtomicUsize::new(0),
};

const FIX_EPOCH_SECS: i64 = 1_700_000_000;
const GHOST_REPORT_OFFSET_MS: i64 = 1_500;
const LATITUDE_DEG: f64 = 51.5;
const LONGITUDE_DEG: f64 = -0.1;
const NOMINAL_SNR_DBHZ: f32 = 40.0;
const SATELLITE_PRN: u32 = 5;
const SENTINEL_SNR_DBHZ: f32 = 99.0;
