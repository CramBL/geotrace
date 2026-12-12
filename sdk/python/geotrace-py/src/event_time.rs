use chrono::{DateTime, FixedOffset};
use geotrace_sdk::{BootTime, EventTime};
use pyo3::prelude::*;

use crate::timestamps;

/// The time of one event marker.
///
/// ``sys_time`` must be a timezone-aware ``datetime.datetime``.
/// ``boot_time_us`` accepts ``0..=2**64 - 2``, or ``None`` for absence.
/// The reserved ``2**64 - 1`` raises ``ValueError``. Other out-of-range integers raise ``OverflowError``.
#[pyclass(frozen, name = "EventTime")]
#[derive(Clone, Copy, Debug)]
pub struct PyEventTime {
    pub(crate) inner: EventTime,
}

#[pymethods]
impl PyEventTime {
    #[new]
    #[pyo3(signature = (sys_time, *, boot_time_us=None))]
    fn new(sys_time: DateTime<FixedOffset>, boot_time_us: Option<u64>) -> PyResult<Self> {
        let inner = EventTime::builder()
            .sys_time(sys_time.to_utc())
            .maybe_boot_time(timestamps::boot_time_or_value_error(boot_time_us)?)
            .build();
        Ok(Self { inner })
    }

    /// Host-clock timestamp (timezone-aware UTC).
    #[getter]
    fn sys_time(&self) -> DateTime<FixedOffset> {
        self.inner.sys_time.fixed_offset()
    }

    /// Exact microseconds from the producer's boot-clock origin, or ``None`` when absent.
    #[getter]
    fn boot_time_us(&self) -> Option<u64> {
        self.inner.boot_time.map(BootTime::as_micros)
    }

    fn __eq__(&self, other: &Self) -> bool {
        self.inner == other.inner
    }

    fn __repr__(&self) -> String {
        match self.inner.boot_time {
            Some(boot_time) => format!(
                "EventTime(sys_time={:?}, boot_time_us={})",
                self.inner.sys_time,
                boot_time.as_micros()
            ),
            None => format!(
                "EventTime(sys_time={:?}, boot_time_us=None)",
                self.inner.sys_time
            ),
        }
    }
}
