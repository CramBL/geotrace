use geotrace_sdk::{BundledLogError, Error};
use pyo3::PyErr;
use pyo3::exceptions::{PyIOError, PyValueError};

#[expect(
    clippy::needless_pass_by_value,
    reason = "map_err supplies an owned SDK error"
)]
pub(crate) fn bundled_log_error(e: BundledLogError) -> PyErr {
    let msg = e.to_string();
    match e {
        BundledLogError::Io { .. } => PyIOError::new_err(msg),
        _ => PyValueError::new_err(msg),
    }
}

// Filesystem failures use `OSError`. Every content failure maps to a value error.
#[expect(
    clippy::match_same_arms,
    reason = "the wildcard arm covers the variants a later Rust SDK release adds"
)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "map_err supplies an owned SDK error"
)]
pub(crate) fn file_error(e: Error) -> PyErr {
    let msg = e.to_string();
    match e {
        Error::Io(_) => PyIOError::new_err(msg),
        Error::Hdf5(_)
        | Error::UnsupportedVersion { .. }
        | Error::UnknownConstellation { .. }
        | Error::ShapeMismatch { .. }
        | Error::InvalidNavigationTag { .. }
        | Error::InvalidNavigationColumnType { .. }
        | Error::InvalidDatasetShape { .. }
        | Error::InvalidColumnType { .. }
        | Error::MissingNavigationColumn { .. }
        | Error::MissingSatelliteColumn { .. }
        | Error::MissingSatelliteGroup { .. }
        | Error::InvalidSatelliteColumnType { .. }
        | Error::InvalidSatelliteTag { .. }
        | Error::SatelliteReportWithoutTimestamp { .. }
        | Error::MixedSatelliteLayouts
        | Error::UnknownConstellationName { .. }
        | Error::UnknownMarkerIcon { .. }
        | Error::ParseError { .. }
        | Error::UnwritableField { .. }
        | Error::UnreadableField { .. }
        | Error::FixWithoutTimestamp { .. }
        | Error::ReportWithoutTimestamp { .. }
        | Error::EventMarkerWithoutTimestamp { .. }
        | Error::EmptyField { .. }
        | Error::IndexPastTable { .. }
        | Error::DebugTimeRepairTimestampOutOfRange { .. }
        | Error::TimestampOutOfRange { .. }
        | Error::TimestampCountOutOfRange { .. }
        | Error::TimestampIsTheAbsentValue { .. }
        | Error::DatasetSizePastFileLength { .. }
        | Error::InvalidBundledLog { .. }
        | Error::InvalidBundledLogShape { .. }
        | Error::MissingBundledLogDataset { .. } => PyValueError::new_err(msg),
        // A variant a later Rust SDK release adds maps to a value error.
        _ => PyValueError::new_err(msg),
    }
}
