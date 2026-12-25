use geotrace_sdk::jiff::Timestamp;
use geotrace_sdk::jiff::civil::DateTime as CivilDateTime;
use geotrace_sdk::jiff::tz::Offset;
use geotrace_sdk::{BootTime, NavFixTime, RecordedFixTimestamps, SignedDuration};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{
    PyDateAccess as _, PyDateTime, PyDelta, PyDeltaAccess as _, PyTimeAccess as _, PyTzInfo,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct PyTimestamp(pub(crate) Timestamp);

impl FromPyObject<'_, '_> for PyTimestamp {
    type Error = PyErr;

    fn extract(object: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        let dt = object.cast::<PyDateTime>()?;
        let py = object.py();
        let utcoffset = dt.call_method0(intern!(py, "utcoffset"))?;
        if utcoffset.is_none() {
            return Err(PyTypeError::new_err(
                "expected a datetime with non-None tzinfo",
            ));
        }
        let offset = utcoffset.extract::<PySignedDuration>()?.0;
        let civil = CivilDateTime::new(
            i16::try_from(dt.get_year())?,
            i8::try_from(dt.get_month())?,
            i8::try_from(dt.get_day())?,
            i8::try_from(dt.get_hour())?,
            i8::try_from(dt.get_minute())?,
            i8::try_from(dt.get_second())?,
            i32::try_from(dt.get_microsecond())?.saturating_mul(NANOS_PER_MICRO),
        )
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
        let timestamp = Offset::UTC
            .to_timestamp(civil)
            .and_then(|utc| utc.checked_sub(offset))
            .map_err(|error| PyValueError::new_err(error.to_string()))?;
        Ok(Self(timestamp))
    }
}

impl<'py> IntoPyObject<'py> for PyTimestamp {
    type Target = PyDateTime;
    type Output = Bound<'py, PyDateTime>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> PyResult<Self::Output> {
        let civil = Offset::UTC.to_datetime(self.0);
        let tz = PyTzInfo::utc(py)?;
        PyDateTime::new(
            py,
            i32::from(civil.year()),
            u8::try_from(civil.month())?,
            u8::try_from(civil.day())?,
            u8::try_from(civil.hour())?,
            u8::try_from(civil.minute())?,
            u8::try_from(civil.second())?,
            u32::try_from(civil.subsec_nanosecond() / NANOS_PER_MICRO)?,
            Some(&tz),
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PySignedDuration(pub(crate) SignedDuration);

impl FromPyObject<'_, '_> for PySignedDuration {
    type Error = PyErr;

    fn extract(object: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        let delta = object.cast::<PyDelta>()?;
        let secs = i64::from(delta.get_days()) * SECONDS_PER_DAY + i64::from(delta.get_seconds());
        let nanos = delta.get_microseconds() * NANOS_PER_MICRO;
        Ok(Self(SignedDuration::new(secs, nanos)))
    }
}

/// The `gps_time` and `sys_time` keyword arguments of one Python constructor.
/// Each clock has its own field, so a call site cannot transpose the two.
pub(crate) struct TimestampArguments {
    pub(crate) gps_time: Option<PyTimestamp>,
    pub(crate) sys_time: Option<PyTimestamp>,
}

pub(crate) fn nav_fix_time_or_value_error(
    TimestampArguments { gps_time, sys_time }: TimestampArguments,
) -> PyResult<NavFixTime> {
    let recorded = RecordedFixTimestamps {
        gps: gps_time.map(|t| t.0),
        sys: sys_time.map(|t| t.0),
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

const NANOS_PER_MICRO: i32 = 1_000;
const SECONDS_PER_DAY: i64 = 86_400;
