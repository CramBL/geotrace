//! The status codes and the last error message.

use std::cell::RefCell;
use std::ffi::{CString, c_char};

pub(crate) fn set_last_error(msg: impl std::fmt::Display) {
    let s = CString::new(msg.to_string()).unwrap_or_else(|_| {
        CString::new("(error message contained a null byte)").unwrap_or_default()
    });
    LAST_ERROR.with(|e| *e.borrow_mut() = Some(s));
}

pub(crate) fn last_error_ptr() -> *const c_char {
    LAST_ERROR.with(|e| {
        e.borrow()
            .as_ref()
            .map_or(std::ptr::null(), |cs| cs.as_c_str().as_ptr())
    })
}

pub(crate) fn run_catching_panics<F: FnOnce() -> GtdStatus>(f: F) -> GtdStatus {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(s) => s,
        Err(_) => {
            set_last_error("internal panic in geotrace-c");
            GtdStatus::GTD_ERR_INTERNAL
        }
    }
}

/// Return code for all fallible SDK functions.
///
/// On failure, call `gtd_last_error()` for a human-readable description.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtdStatus {
    /// Success.
    GTD_OK = 0,
    /// A required pointer argument was NULL.
    GTD_ERR_NULL_ARGUMENT = 1,
    /// Malformed event-marker variant path.
    GTD_ERR_INVALID_PATH = 2,
    /// The builder has a satellite report, an annotation or an event marker and no nav fix to
    /// take its position from.
    GTD_ERR_NO_NAV_FIXES = 3,
    /// Annotation(s) outside the nav fix time range.
    GTD_ERR_ANNOTATIONS_OOB = 4,
    /// I/O error (file not found, permission denied, etc.).
    GTD_ERR_IO = 5,
    /// HDF5 library error.
    GTD_ERR_HDF5 = 6,
    /// Unsupported file format version.
    GTD_ERR_VERSION = 7,
    /// String argument contained invalid UTF-8.
    GTD_ERR_UTF8 = 8,
    /// Malformed or corrupt .gtd file (decode failed).
    GTD_ERR_PARSE = 9,
    /// Malformed channel: a bad name or component label, a length mismatch, or a
    /// string with a nul byte.
    GTD_ERR_INVALID_CHANNEL = 10,
    /// A string is longer than the `.gtd` field that stores it, or than the struct
    /// field that a read copies it into.
    GTD_ERR_FIELD_TOO_LONG = 11,
    /// An argument's value is not allowed.
    GTD_ERR_INVALID_ARGUMENT = 12,
    /// An index is past the end of what it addresses, an output buffer is too
    /// small, or a microsecond count is past the range a UTC timestamp covers.
    GTD_ERR_OUT_OF_RANGE = 13,
    /// A call was made in an order the API does not allow.
    GTD_ERR_CALL_ORDER = 14,
    /// Event marker(s) outside the nav fix time range.
    GTD_ERR_EVENT_MARKERS_OOB = 15,
    /// Internal error (bug in the SDK).
    GTD_ERR_INTERNAL = 99,
}

/// Map a core SDK error to its C status code. Decode failures (malformed or
/// corrupt file content) map to `ErrParse`, not `ErrInternal` (which means an
/// SDK bug). Every variant listed here chooses a code, and the last arm covers
/// the variants a later Rust SDK release adds.
#[expect(
    clippy::match_same_arms,
    reason = "the wildcard arm covers the variants a later Rust SDK release adds"
)]
pub(crate) fn status_for_error(e: &geotrace_sdk::Error) -> GtdStatus {
    use geotrace_sdk::Error;
    match e {
        Error::Io(_) => GtdStatus::GTD_ERR_IO,
        Error::Hdf5(_) => GtdStatus::GTD_ERR_HDF5,
        Error::UnsupportedVersion { .. } => GtdStatus::GTD_ERR_VERSION,
        Error::UnknownConstellation { .. }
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
        | Error::UnreadableField { .. }
        | Error::FixWithoutTimestamp { .. }
        | Error::ReportWithoutTimestamp { .. }
        | Error::EventMarkerWithoutTimestamp { .. }
        | Error::EmptyField { .. }
        | Error::IndexPastTable { .. }
        | Error::TimestampOutOfRange { .. }
        | Error::DatasetSizePastFileLength { .. }
        | Error::InvalidBundledLog { .. }
        | Error::InvalidBundledLogShape { .. }
        | Error::MissingBundledLogDataset { .. } => GtdStatus::GTD_ERR_PARSE,
        Error::DebugTimeRepairTimestampOutOfRange { .. }
        | Error::TimestampCountOutOfRange { .. } => GtdStatus::GTD_ERR_OUT_OF_RANGE,
        Error::UnwritableField { .. } => GtdStatus::GTD_ERR_FIELD_TOO_LONG,
        Error::TimestampIsTheAbsentValue { .. } => GtdStatus::GTD_ERR_INVALID_ARGUMENT,
        // A variant a later Rust SDK release adds maps to a decode failure.
        _ => GtdStatus::GTD_ERR_PARSE,
    }
}

/// Map an event marker build error to its C status code: a malformed variant path gets the status
/// of [`status_for_variant_path_error`], an annotation past the capacity of its field
/// `ErrFieldTooLong`, any other error `ErrInvalidArgument`.
pub(crate) fn status_for_event_marker_error(e: &geotrace_sdk::EventMarkerError) -> GtdStatus {
    use geotrace_sdk::EventMarkerError;
    match e {
        EventMarkerError::InvalidVariantPath { source } => status_for_variant_path_error(source),
        EventMarkerError::UnwritableAnnotation { .. } => GtdStatus::GTD_ERR_FIELD_TOO_LONG,
        _ => GtdStatus::GTD_ERR_INVALID_ARGUMENT,
    }
}

/// Map an event marker style build error to its C status code: a malformed variant path gets the
/// status of [`status_for_variant_path_error`], any other error `ErrInvalidArgument`.
pub(crate) fn status_for_event_marker_style_error(
    e: &geotrace_sdk::EventMarkerStyleError,
) -> GtdStatus {
    use geotrace_sdk::EventMarkerStyleError;
    match e {
        EventMarkerStyleError::InvalidVariantPath { source } => {
            status_for_variant_path_error(source)
        }
        _ => GtdStatus::GTD_ERR_INVALID_ARGUMENT,
    }
}

/// Map a malformed variant path to its C status code: a path past the capacity of its field gets
/// `ErrFieldTooLong`, any other `ErrInvalidPath`.
pub(crate) fn status_for_variant_path_error(e: &geotrace_sdk::VariantPathError) -> GtdStatus {
    use geotrace_sdk::VariantPathError;
    match e {
        VariantPathError::TooLong { .. } => GtdStatus::GTD_ERR_FIELD_TOO_LONG,
        _ => GtdStatus::GTD_ERR_INVALID_PATH,
    }
}

/// Map `BundledLogError::InvalidUtf8` to `GTD_ERR_UTF8`, `BundledLogError::Io` to `GTD_ERR_IO`,
/// and any other variant to `GTD_ERR_INVALID_ARGUMENT`.
pub(crate) fn status_for_bundled_log_error(e: &geotrace_sdk::BundledLogError) -> GtdStatus {
    use geotrace_sdk::BundledLogError;
    match e {
        BundledLogError::InvalidUtf8 { .. } => GtdStatus::GTD_ERR_UTF8,
        BundledLogError::Io { .. } => GtdStatus::GTD_ERR_IO,
        _ => GtdStatus::GTD_ERR_INVALID_ARGUMENT,
    }
}

/// Returns the last error message for the current thread, or NULL if none.
///
/// The pointer is valid until the next SDK call on this thread.
#[unsafe(no_mangle)]
pub extern "C" fn gtd_last_error() -> *const c_char {
    last_error_ptr()
}

thread_local! {
    static LAST_ERROR: RefCell<Option<CString>> = const { RefCell::new(None) };
}

// Pin every discriminant at compile time. These are the C ABI numbers, which a
// reordering of the variants must not change.
const _: () = {
    assert!(GtdStatus::GTD_OK as u32 == 0);
    assert!(GtdStatus::GTD_ERR_NULL_ARGUMENT as u32 == 1);
    assert!(GtdStatus::GTD_ERR_INVALID_PATH as u32 == 2);
    assert!(GtdStatus::GTD_ERR_NO_NAV_FIXES as u32 == 3);
    assert!(GtdStatus::GTD_ERR_ANNOTATIONS_OOB as u32 == 4);
    assert!(GtdStatus::GTD_ERR_IO as u32 == 5);
    assert!(GtdStatus::GTD_ERR_HDF5 as u32 == 6);
    assert!(GtdStatus::GTD_ERR_VERSION as u32 == 7);
    assert!(GtdStatus::GTD_ERR_UTF8 as u32 == 8);
    assert!(GtdStatus::GTD_ERR_PARSE as u32 == 9);
    assert!(GtdStatus::GTD_ERR_INVALID_CHANNEL as u32 == 10);
    assert!(GtdStatus::GTD_ERR_FIELD_TOO_LONG as u32 == 11);
    assert!(GtdStatus::GTD_ERR_INVALID_ARGUMENT as u32 == 12);
    assert!(GtdStatus::GTD_ERR_OUT_OF_RANGE as u32 == 13);
    assert!(GtdStatus::GTD_ERR_CALL_ORDER as u32 == 14);
    assert!(GtdStatus::GTD_ERR_EVENT_MARKERS_OOB as u32 == 15);
    assert!(GtdStatus::GTD_ERR_INTERNAL as u32 == 99);
};
