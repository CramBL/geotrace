use chrono::{DateTime, FixedOffset};
use geotrace_sdk::{BootTime, NavFixTime, RecordedFixTimestamps};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

/// The `gps_time` and `sys_time` keyword arguments of one Python constructor.
/// Each clock has its own field, so a call site cannot transpose the two.
pub(crate) struct TimestampArguments {
    pub(crate) gps_time: Option<DateTime<FixedOffset>>,
    pub(crate) sys_time: Option<DateTime<FixedOffset>>,
}

pub(crate) fn nav_fix_time_or_value_error(
    TimestampArguments { gps_time, sys_time }: TimestampArguments,
) -> PyResult<NavFixTime> {
    let recorded = RecordedFixTimestamps {
        gps: gps_time.map(|t| t.to_utc()),
        sys: sys_time.map(|t| t.to_utc()),
    };
    NavFixTime::from_recorded(recorded)
        .ok_or_else(|| PyValueError::new_err("provide gps_time or sys_time"))
}

/// The boot-clock reading of one Python constructor argument, where the
/// absent-reading encoding ``u64::MAX`` raises ``ValueError``.
pub(crate) fn boot_time_or_value_error(boot_time_us: Option<u64>) -> PyResult<Option<BootTime>> {
    boot_time_us
        .map(BootTime::from_micros)
        .transpose()
        .map_err(|error| PyValueError::new_err(error.to_string()))
}
