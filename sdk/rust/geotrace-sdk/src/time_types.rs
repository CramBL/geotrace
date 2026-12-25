use jiff::Timestamp;

/// GPS-receiver clock timestamp distinct from host time inside SDK processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct GpsTime(Timestamp);

impl GpsTime {
    pub(crate) fn from_utc(ts: Timestamp) -> Self {
        Self(ts)
    }

    pub(crate) fn utc(self) -> Timestamp {
        self.0
    }

    pub(crate) fn timestamp_micros(self) -> i64 {
        self.0.as_microsecond()
    }
}

/// Host system-clock timestamp distinct from GPS-receiver time inside SDK processing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SysTime(Timestamp);

impl SysTime {
    pub(crate) fn from_utc(ts: Timestamp) -> Self {
        Self(ts)
    }

    pub(crate) fn timestamp_micros(self) -> i64 {
        self.0.as_microsecond()
    }
}
