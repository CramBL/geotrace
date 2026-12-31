//! Adding nav fixes, satellite reports, markers, channels and bundled logs to a builder.

use std::ffi::c_char;
use std::slice;

use geotrace_sdk::{
    Angle, Annotation, BundledLog, Channel, ChannelUnit, EventMarker, EventMarkerStyle,
    SatelliteReport, Velocity,
};

use super::GtdFileBuilder;
use crate::error::{self, GtdStatus};
use crate::navigation::TimestampArguments;
use crate::{GtdChannel, GtdChannelUnitMode, GtdMarkerIcon, GtdOptF64, GtdSatellite, GtdTimestamp};

/// Add a GPS navigation fix.
///
/// `gtd_builder_finish()` sorts the fixes by time: a caller may add them in any
/// order.
///
/// The ranges named below are data quality expectations, not parse rules.
/// The SDK records a value outside its range, NaN included, as given: a recorder
/// that captured bad data must be able to write it.
/// A NaN @p heading_deg, @p speed_mps or @p eph_m reads back as absent: the SDK
/// stores `GTD_NONE_F64` as NaN.
///
/// @param builder     Builder handle.
/// @param gps_time    GPS time of the fix. Use `gtd_ts_none()` when unavailable.
/// @param sys_time    System (wall-clock) time. Use `gtd_ts_none()` when unavailable.
/// @param lat_deg     WGS-84 latitude in degrees, expected in [-90, 90].
/// @param lon_deg     WGS-84 longitude in degrees, expected in [-180, 180].
/// @param heading_deg Compass heading in degrees, expected in [0, 360), or `GTD_NONE_F64`.
/// @param speed_mps   Ground speed in m/s, expected to be non-negative, or `GTD_NONE_F64`.
/// @param eph_m       Estimated horizontal position error in metres, expected to be
///                    non-negative, or `GTD_NONE_F64`.
///
/// @return `GTD_ERR_INVALID_ARGUMENT` if @p gps_time and @p sys_time are both
///         `gtd_ts_none()`.
/// @return `GTD_ERR_OUT_OF_RANGE` if @p gps_time or @p sys_time is past the
///         range a timestamp covers, and `gtd_last_error()` states which one
///         and its count.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_nav_fix(
    builder: *mut GtdFileBuilder,
    gps_time: GtdTimestamp,
    sys_time: GtdTimestamp,
    lat_deg: f64,
    lon_deg: f64,
    heading_deg: GtdOptF64,
    speed_mps: GtdOptF64,
    eph_m: GtdOptF64,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let timestamps = TimestampArguments { gps_time, sys_time };
        let time = match timestamps.into_nav_fix_time("a fix") {
            Ok(time) => time,
            Err(status) => return status,
        };
        builder.recorder_mut().add_nav_fix(
            geotrace_sdk::NavFix::builder()
                .time(time)
                .lat(Angle::degrees(lat_deg))
                .lon(Angle::degrees(lon_deg))
                .maybe_heading(heading_deg.to_opt().map(Angle::degrees))
                .maybe_speed(speed_mps.to_opt().map(Velocity::meter_per_second))
                .maybe_eph_m(eph_m.to_opt())
                .build(),
        );
        GtdStatus::GTD_OK
    })
}

/// Add a satellite visibility report.
///
/// The report is associated with the nearest nav fix before or after it, within
/// the window set by `gtd_builder_set_satellite_window_us()`.
/// Passing @p n_sats as zero with a NULL @p sats pointer records an empty report.
///
/// @param builder  Builder handle.
/// @param gps_time GPS time of the report. Use `gtd_ts_none()` when unavailable.
/// @param sys_time System (wall-clock) time of the report.
/// @param sats     Array of @p n_sats satellite entries.
/// @param n_sats   Number of elements in @p sats.
///
/// @return `GTD_ERR_INVALID_ARGUMENT` if @p gps_time and @p sys_time are both
///         `gtd_ts_none()`.
/// @return `GTD_ERR_OUT_OF_RANGE` if @p gps_time or @p sys_time is past the
///         range a timestamp covers, and `gtd_last_error()` states which one
///         and its count.
/// @return `GTD_ERR_INVALID_ARGUMENT` if the constellation of an element of
///         @p sats is a value no @ref GtdConstellation variant declares. The
///         builder then keeps the reports it already has, and
///         `gtd_last_error()` states the index of that element.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_satellite_report(
    builder: *mut GtdFileBuilder,
    gps_time: GtdTimestamp,
    sys_time: GtdTimestamp,
    sats: *const GtdSatellite,
    n_sats: usize,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        if n_sats > 0 && sats.is_null() {
            error::set_last_error("sats is null but n_sats > 0");
            return GtdStatus::GTD_ERR_NULL_ARGUMENT;
        }
        let timestamps = TimestampArguments { gps_time, sys_time };
        let time = match timestamps.into_nav_fix_time("a satellite report") {
            Ok(time) => time,
            Err(status) => return status,
        };
        let slice = if n_sats == 0 {
            &[][..]
        } else {
            // SAFETY: sats is non-null (checked above), `n_sats` is the element count
            unsafe { std::slice::from_raw_parts(sats, n_sats) }
        };
        let mut tracked = Vec::with_capacity(n_sats);
        for (index, sat) in slice.iter().enumerate() {
            let Some(sat) = sat.to_sdk_satellite() else {
                error::set_last_error(format!(
                    "sats[{index}].constellation is not a valid GtdConstellation"
                ));
                return GtdStatus::GTD_ERR_INVALID_ARGUMENT;
            };
            tracked.push(sat);
        }
        builder
            .recorder_mut()
            .add_satellite_report(SatelliteReport {
                time,
                boot_time: None,
                tracked,
            });
        GtdStatus::GTD_OK
    })
}

/// Add a legacy map-pin annotation (optional label + icon).
///
/// @p time must lie within the nav fix time range unless lenient mode is enabled.
///
/// @param builder Builder handle.
/// @param time    Timestamp of the annotation. Must not be `gtd_ts_none()`.
/// @param label   Human-readable label, or NULL or an empty string to leave the marker
///                unlabelled.
/// @param icon    Icon to display. A @ref GtdMarkerIcon value other than
///                `GTD_ICON_AUTO`.
///
/// @return `GTD_ERR_FIELD_TOO_LONG` if @p label is longer than 255 bytes.
/// @return `GTD_ERR_INVALID_ARGUMENT` if @p icon is a value no
///         @ref GtdMarkerIcon variant declares.
/// @return `GTD_ERR_INVALID_ARGUMENT` if @p icon is `GTD_ICON_AUTO`, which only
///         `gtd_builder_add_event_marker_style()` accepts.
/// @return `GTD_ERR_OUT_OF_RANGE` if @p time is past the range a timestamp
///         covers.
/// @return `GTD_ERR_NULL_ARGUMENT` if @p time is `gtd_ts_none()`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_annotation(
    builder: *mut GtdFileBuilder,
    time: GtdTimestamp,
    label: *const c_char,
    icon: u32,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let ann_time = match time.to_required_datetime("time") {
            Ok(ann_time) => ann_time,
            Err(status) => return status,
        };
        let Some(icon) = GtdMarkerIcon::from_abi_value(icon) else {
            error::set_last_error("icon is not a valid GtdMarkerIcon");
            return GtdStatus::GTD_ERR_INVALID_ARGUMENT;
        };
        let Some(marker_icon) = icon.to_marker_icon() else {
            error::set_last_error(
                "an annotation's icon is a marker icon: GTD_ICON_AUTO is only accepted by \
                 gtd_builder_add_event_marker_style()",
            );
            return GtdStatus::GTD_ERR_INVALID_ARGUMENT;
        };
        let annotation = match Annotation::builder()
            .time(ann_time)
            .maybe_label(cstr_opt!(label).map(str::to_owned))
            .icon(marker_icon)
            .build()
        {
            Ok(annotation) => annotation,
            Err(e) => {
                let status = error::status_for_error(&e);
                error::set_last_error(e);
                return status;
            }
        };
        builder.recorder_mut().add_annotation(annotation);
        GtdStatus::GTD_OK
    })
}

/// Add a structured event marker.
///
/// Event markers use a hierarchical variant path (e.g. `"system/startup"`) to
/// identify the event type. Paths must be non-empty, consist of segments of
/// ASCII letters, digits, `-` and `_` separated by `/`, and not exceed 255 bytes.
///
/// @param builder      Builder handle.
/// @param variant_path Hierarchical event type path.
/// @param sys_time     Time of the event. Must not be `gtd_ts_none()`.
/// @param annotation   Optional human-readable text. Pass NULL or an empty string for none.
///
/// @return `GTD_ERR_INVALID_PATH` if @p variant_path is malformed.
/// @return `GTD_ERR_FIELD_TOO_LONG` if @p variant_path is longer than 255 bytes,
///         or @p annotation longer than 511 bytes.
/// @return `GTD_ERR_OUT_OF_RANGE` if @p sys_time is past the range a timestamp
///         covers.
/// @return `GTD_ERR_NULL_ARGUMENT` if @p sys_time is `gtd_ts_none()`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_event_marker(
    builder: *mut GtdFileBuilder,
    variant_path: *const c_char,
    sys_time: GtdTimestamp,
    annotation: *const c_char,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let path = cstr!(variant_path);
        let ann = cstr_opt!(annotation).map(str::to_owned);
        let dt = match sys_time.to_required_datetime("sys_time") {
            Ok(dt) => dt,
            Err(status) => return status,
        };
        let marker = match EventMarker::builder()
            .variant_path(path)
            .time(dt)
            .maybe_annotation(ann)
            .build()
        {
            Ok(m) => m,
            Err(e) => {
                let status = error::status_for_event_marker_error(&e);
                error::set_last_error(e);
                return status;
            }
        };
        builder.recorder_mut().add_event_marker(marker);
        GtdStatus::GTD_OK
    })
}

/// Register a display style for an event marker variant.
///
/// Styles are per-variant, not per-event. The builder keeps one style per variant
/// path, the style of the last call for that path. The file lists the styles in
/// variant path order.
///
/// @param builder      Builder handle.
/// @param variant_path Hierarchical event type path (same format as in
///                     `gtd_builder_add_event_marker()`).
/// @param icon         Icon to display. A @ref GtdMarkerIcon value.
///                     `GTD_ICON_AUTO` uses the application default.
/// @param color_hex    Color as an `"#RRGGBB"` string, or NULL or an empty string for automatic.
///
/// @return `GTD_ERR_INVALID_PATH` if @p variant_path is malformed.
/// @return `GTD_ERR_FIELD_TOO_LONG` if @p variant_path is longer than 255 bytes.
/// @return `GTD_ERR_INVALID_ARGUMENT` if @p icon is a value no
///         @ref GtdMarkerIcon variant declares, or @p color_hex is neither empty
///         nor of the `#RRGGBB` form.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_event_marker_style(
    builder: *mut GtdFileBuilder,
    variant_path: *const c_char,
    icon: u32,
    color_hex: *const c_char,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let path = cstr!(variant_path);
        let Some(icon) = GtdMarkerIcon::from_abi_value(icon) else {
            error::set_last_error("icon is not a valid GtdMarkerIcon");
            return GtdStatus::GTD_ERR_INVALID_ARGUMENT;
        };
        let style = match EventMarkerStyle::builder()
            .variant_path(path)
            .icon(icon.to_icon_choice())
            .maybe_color(cstr_opt!(color_hex))
            .build()
        {
            Ok(style) => style,
            Err(e) => {
                let status = error::status_for_event_marker_style_error(&e);
                error::set_last_error(e);
                return status;
            }
        };
        builder.recorder_mut().add_event_marker_style(style);
        GtdStatus::GTD_OK
    })
}

/// Add a scalar or vector sensor channel.
///
/// The channel keeps its own sample timestamps. It is correlated with the nav
/// track by time at query time, not resampled here. See @ref GtdChannel for the
/// field layout, including the row-major `values` convention.
///
/// @param builder Builder handle.
/// @param channel Channel description. Not retained after the call returns.
///
/// @return `GTD_ERR_INVALID_CHANNEL` if the unit is unrecognized, the name or a
///         component label is malformed, or `values` is not
///         `n_times * max(n_components, 1)` long.
/// @return `GTD_ERR_OUT_OF_RANGE` if an element of `times` is past the range a
///         timestamp covers, and `gtd_last_error()` states its index.
/// @return `GTD_ERR_NULL_ARGUMENT` if an element of `times` is `gtd_ts_none()`, and
///         `gtd_last_error()` states its index.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_channel(
    builder: *mut GtdFileBuilder,
    channel: *const GtdChannel,
) -> GtdStatus {
    // SAFETY: this forwards the caller's pointers unchanged.
    unsafe { gtd_builder_add_channel_with_unit_mode(builder, channel, 0) }
}

/// Add a channel with an explicit recognized/custom interpretation for its unit.
///
/// This entry point preserves the layout of @ref GtdChannel while allowing a
/// display-only custom label through @ref GTD_CHANNEL_UNIT_CUSTOM.
/// `gtd_builder_add_channel()` is this call with
/// @ref GTD_CHANNEL_UNIT_RECOGNIZED. The label is validated and canonicalized as
/// in @ref gtd_channel_unit_parse, so the file stores the canonical spelling. A
/// NULL @ref GtdChannel::unit adds a channel without a unit, whatever
/// @p unit_mode says.
///
/// @param builder   Builder handle.
/// @param channel   Channel description. Not retained after the call returns.
/// @param unit_mode A @ref GtdChannelUnitMode value.
///
/// @return `GTD_ERR_INVALID_CHANNEL` for an invalid unit/mode combination or
///         malformed channel metadata.
/// @return `GTD_ERR_OUT_OF_RANGE` if an element of `times` is past the range a
///         timestamp covers, and `gtd_last_error()` states its index.
/// @return `GTD_ERR_NULL_ARGUMENT` if an element of `times` is `gtd_ts_none()`, and
///         `gtd_last_error()` states its index.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_channel_with_unit_mode(
    builder: *mut GtdFileBuilder,
    channel: *const GtdChannel,
    unit_mode: u32,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let ch = nonnull_ref!(channel);

        let name = cstr!(ch.name);
        let unit_label = cstr_opt!(ch.unit);
        let unit = match parse_channel_unit(unit_label, unit_mode) {
            Ok(unit) => unit,
            Err(status) => return status,
        };
        let description = cstr_opt!(ch.description).map(str::to_owned);

        // A null or empty component list is a scalar channel.
        let components = if ch.n_components == 0 {
            None
        } else if ch.components.is_null() {
            error::set_last_error("components is null but n_components > 0");
            return GtdStatus::GTD_ERR_NULL_ARGUMENT;
        } else {
            // SAFETY: components is non-null with `n_components` elements (checked).
            let ptrs = unsafe { std::slice::from_raw_parts(ch.components, ch.n_components) };
            let mut labels = Vec::with_capacity(ch.n_components);
            for &ptr in ptrs {
                if ptr.is_null() {
                    error::set_last_error("a component label pointer is null");
                    return GtdStatus::GTD_ERR_NULL_ARGUMENT;
                }
                // SAFETY: `ptr` is a non-null C string (checked).
                match unsafe { std::ffi::CStr::from_ptr(ptr) }.to_str() {
                    Ok(label) => labels.push(label.to_owned()),
                    Err(_) => {
                        error::set_last_error("a component label is not valid UTF-8");
                        return GtdStatus::GTD_ERR_UTF8;
                    }
                }
            }
            Some(labels)
        };

        if ch.n_times > 0 && ch.times.is_null() {
            error::set_last_error("times is null but n_times > 0");
            return GtdStatus::GTD_ERR_NULL_ARGUMENT;
        }
        let time_slice = if ch.n_times == 0 {
            &[][..]
        } else {
            // SAFETY: times is non-null with `n_times` elements (checked above).
            unsafe { std::slice::from_raw_parts(ch.times, ch.n_times) }
        };
        let times = match time_slice
            .iter()
            .enumerate()
            .map(|(index, time)| time.to_required_datetime(format_args!("times[{index}]")))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(times) => times,
            Err(status) => return status,
        };

        if ch.n_values > 0 && ch.values.is_null() {
            error::set_last_error("values is null but n_values > 0");
            return GtdStatus::GTD_ERR_NULL_ARGUMENT;
        }
        let values = if ch.n_values == 0 {
            Vec::new()
        } else {
            // SAFETY: values is non-null with `n_values` elements (checked above).
            unsafe { std::slice::from_raw_parts(ch.values, ch.n_values) }.to_vec()
        };

        let built = Channel::builder()
            .name(name)
            .maybe_unit(unit)
            .maybe_period(ch.period_deg.to_opt().map(Angle::degrees))
            .maybe_description(description)
            .maybe_components(components)
            .times(times)
            .values(values)
            .build();
        match built {
            Ok(built) => {
                builder.recorder_mut().add_channel(built);
                GtdStatus::GTD_OK
            }
            Err(e) => {
                error::set_last_error(e);
                GtdStatus::GTD_ERR_INVALID_CHANNEL
            }
        }
    })
}

/// Attach a validated raw-text log to the recording.
///
/// @p name becomes the HDF5 group name under `logs/` and must be non-empty,
/// neither `.` nor `..`, and contain no `/` or nul byte. Duplicate log names
/// are rejected by `gtd_builder_finish()`.
///
/// @p text is @p text_length bytes of UTF-8 log text. A trailing nul byte is
/// not required. The first ten non-empty lines must contain at least one
/// recognised timestamp format (syslog, ISO 8601 with a space, or RFC 3339).
///
/// @param builder     Builder handle.
/// @param name        Nul-terminated UTF-8 log name.
/// @param text        Pointer to @p text_length UTF-8 bytes of log text.
/// @param text_length Byte length of @p text.
///
/// @return `GTD_ERR_NULL_ARGUMENT` if @p builder or @p name is NULL, or if
///         @p text is NULL with a non-zero @p text_length.
/// @return `GTD_ERR_UTF8` if @p name or @p text is not valid UTF-8.
/// @return `GTD_ERR_INVALID_ARGUMENT` if @p name is invalid, @p text is empty,
///         or @p text has no recognised timestamp format in its head.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_bundled_log(
    builder: *mut GtdFileBuilder,
    name: *const c_char,
    text: *const c_char,
    text_length: usize,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let name = cstr!(name);
        if text_length > 0 && text.is_null() {
            error::set_last_error("text is null but text_length > 0");
            return GtdStatus::GTD_ERR_NULL_ARGUMENT;
        }
        let bytes = if text_length == 0 {
            &[][..]
        } else {
            // SAFETY: `text` is non-null with `text_length` readable bytes (checked above).
            unsafe { slice::from_raw_parts(text.cast::<u8>(), text_length) }
        };
        match BundledLog::from_utf8_bytes(name, bytes) {
            Ok(log) => {
                builder.recorder_mut().add_bundled_log(log);
                GtdStatus::GTD_OK
            }
            Err(e) => {
                let status = error::status_for_bundled_log_error(&e);
                error::set_last_error(e);
                status
            }
        }
    })
}

/// Read a raw-text log file from @p path and attach it to the recording.
///
/// The bundled log name is derived from the file name of @p path. Duplicate log
/// names are rejected by `gtd_builder_finish()`.
///
/// @param builder Builder handle.
/// @param path    Nul-terminated UTF-8 file path to read.
///
/// @return `GTD_ERR_NULL_ARGUMENT` if @p builder or @p path is NULL.
/// @return `GTD_ERR_UTF8` if @p path or the file content is not valid UTF-8.
/// @return `GTD_ERR_IO` if reading @p path fails.
/// @return `GTD_ERR_INVALID_ARGUMENT` if @p path has no valid file name, the
///         file is empty, or the file has no recognised timestamp format in its
///         head.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_bundled_log_from_file(
    builder: *mut GtdFileBuilder,
    path: *const c_char,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let path = cstr!(path);
        match BundledLog::from_file(path) {
            Ok(log) => {
                builder.recorder_mut().add_bundled_log(log);
                GtdStatus::GTD_OK
            }
            Err(e) => {
                let status = error::status_for_bundled_log_error(&e);
                error::set_last_error(e);
                status
            }
        }
    })
}

fn parse_channel_unit(
    label: Option<&str>,
    unit_mode: u32,
) -> Result<Option<ChannelUnit>, GtdStatus> {
    let Some(label) = label else {
        return Ok(None);
    };
    let Some(unit_mode) = GtdChannelUnitMode::from_abi_value(unit_mode) else {
        error::set_last_error("unit_mode is not a valid GtdChannelUnitMode");
        return Err(GtdStatus::GTD_ERR_INVALID_CHANNEL);
    };
    unit_mode.parse_label(label).map(Some).map_err(|error| {
        error::set_last_error(error);
        GtdStatus::GTD_ERR_INVALID_CHANNEL
    })
}
