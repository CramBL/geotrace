/**
 * @file geotrace.h
 * @brief GeoTrace C SDK - public API for reading and writing `.gtd` navigation data files.
 *
 * Generated from the Rust FFI crate `geotrace-c`. Do not edit.
 *
 * Link against `libgeotrace_c` and include this header.
 *
 * **Thread safety:** Handles (`GtdFileBuilder*`, `GtdNavFile*`) are not thread-safe.
 * Serialise access to a single handle across threads.
 * `gtd_last_error()` is thread-local and always safe to call.
 *
 * **Ownership:** Every function that returns a handle allocates heap memory.
 * Destroy handles exactly once with the matching `gtd_*_destroy()` function.
 * Passing a destroyed handle is undefined behaviour (same contract as `FILE*`).
 * A caller may free or reuse a string, array or struct argument once the call returns, except
 * the `user_data` of `gtd_set_log_callback()`: the SDK copies all other argument data.
 */

#ifndef GEOTRACE_H
#define GEOTRACE_H

#include <stddef.h>
#include <stdint.h>

/** SDK version string. */
#define GEOTRACE_C_VERSION       "0.8.0"
#define GEOTRACE_C_VERSION_MAJOR 0
#define GEOTRACE_C_VERSION_MINOR 8
#define GEOTRACE_C_VERSION_PATCH 0

/** An absent optional unsigned count. */
#define GTD_NONE_U32 ((GtdOptU32){.value = 0, .present = 0})

/** An optional unsigned count with value @p v. */
#define GTD_SOME_U32(v) ((GtdOptU32){.value = (v), .present = 1})

/** An absent optional unsigned 64-bit value. */
#define GTD_NONE_U64 ((GtdOptU64){.value = 0, .present = 0})

/** An optional unsigned 64-bit value with value @p v. */
#define GTD_SOME_U64(v) ((GtdOptU64){.value = (v), .present = 1})

/** An absent optional double. */
#define GTD_NONE_F64 ((GtdOptF64){.value = 0.0, .present = 0})

/** An optional double with value @p v. */
#define GTD_SOME_F64(v) ((GtdOptF64){.value = (v), .present = 1})

/** An absent optional float. */
#define GTD_NONE_F32 ((GtdOptF32){.value = 0.0f, .present = 0})

/** An optional float with value @p v. */
#define GTD_SOME_F32(v) ((GtdOptF32){.value = (v), .present = 1})

/**
 * Return code for all fallible SDK functions.
 *
 * On failure, call `gtd_last_error()` for a human-readable description.
 */
typedef enum {
    /**
     * Success.
     */
    GTD_OK = 0,
    /**
     * A required pointer argument was NULL.
     */
    GTD_ERR_NULL_ARGUMENT = 1,
    /**
     * Malformed event-marker variant path.
     */
    GTD_ERR_INVALID_PATH = 2,
    /**
     * The builder has a satellite report, an annotation or an event marker and no nav fix to
     * take its position from.
     */
    GTD_ERR_NO_NAV_FIXES = 3,
    /**
     * Annotation(s) outside the nav fix time range.
     */
    GTD_ERR_ANNOTATIONS_OOB = 4,
    /**
     * I/O error (file not found, permission denied, etc.).
     */
    GTD_ERR_IO = 5,
    /**
     * HDF5 library error.
     */
    GTD_ERR_HDF5 = 6,
    /**
     * Unsupported file format version.
     */
    GTD_ERR_VERSION = 7,
    /**
     * String argument contained invalid UTF-8.
     */
    GTD_ERR_UTF8 = 8,
    /**
     * Malformed or corrupt .gtd file (decode failed).
     */
    GTD_ERR_PARSE = 9,
    /**
     * Malformed channel: a bad name or component label, a length mismatch, or a
     * string with a nul byte.
     */
    GTD_ERR_INVALID_CHANNEL = 10,
    /**
     * A string is longer than the `.gtd` field that stores it, or than the struct
     * field that a read copies it into.
     */
    GTD_ERR_FIELD_TOO_LONG = 11,
    /**
     * An argument's value is not allowed.
     */
    GTD_ERR_INVALID_ARGUMENT = 12,
    /**
     * An index is past the end of what it addresses, an output buffer is too
     * small, or a microsecond count is past the range a UTC timestamp covers.
     */
    GTD_ERR_OUT_OF_RANGE = 13,
    /**
     * A call was made in an order the API does not allow.
     */
    GTD_ERR_CALL_ORDER = 14,
    /**
     * Event marker(s) outside the nav fix time range.
     */
    GTD_ERR_EVENT_MARKERS_OOB = 15,
    /**
     * Internal error (bug in the SDK).
     */
    GTD_ERR_INTERNAL = 99,
} GtdStatus;

/**
 * GNSS constellation identifier.
 */
typedef enum {
    /**
     * GPS (USA).
     */
    GTD_CONSTELLATION_GPS = 0,
    /**
     * GLONASS (Russia).
     */
    GTD_CONSTELLATION_GLONASS = 1,
    /**
     * Galileo (EU).
     */
    GTD_CONSTELLATION_GALILEO = 2,
    /**
     * BeiDou (China).
     */
    GTD_CONSTELLATION_BEIDOU = 3,
    /**
     * NavIC / IRNSS (India).
     */
    GTD_CONSTELLATION_NAVIC = 4,
    /**
     * QZSS (Japan).
     */
    GTD_CONSTELLATION_QZSS = 5,
} GtdConstellation;

/**
 * Icon for map markers. `GTD_ICON_AUTO` means the application picks the icon:
 * `gtd_builder_add_event_marker_style()` accepts it, and
 * `gtd_nav_file_get_event_marker_style()` returns it.
 */
typedef enum {
    /**
     * Map pin.
     */
    GTD_ICON_PIN = 0,
    /**
     * Cross / X mark.
     */
    GTD_ICON_CROSS = 1,
    /**
     * Circle.
     */
    GTD_ICON_CIRCLE = 2,
    /**
     * Lightning bolt.
     */
    GTD_ICON_LIGHTNING = 3,
    /**
     * Warning triangle.
     */
    GTD_ICON_WARNING = 4,
    /**
     * Error indicator.
     */
    GTD_ICON_ERROR = 5,
    /**
     * Check mark.
     */
    GTD_ICON_CHECK = 6,
    /**
     * Satellite with signal.
     */
    GTD_ICON_SATELLITE = 7,
    /**
     * Satellite without signal.
     */
    GTD_ICON_SATELLITE_LOST = 8,
    /**
     * Gear / settings.
     */
    GTD_ICON_GEAR = 9,
    /**
     * Refresh / reload.
     */
    GTD_ICON_REFRESH = 10,
    /**
     * Download arrow.
     */
    GTD_ICON_DOWNLOAD = 11,
    /**
     * Upload arrow.
     */
    GTD_ICON_UPLOAD = 12,
    /**
     * Wrench / tool.
     */
    GTD_ICON_WRENCH = 13,
    /**
     * Let the application pick the icon for an event marker variant.
     */
    GTD_ICON_AUTO = 255,
} GtdMarkerIcon;

/**
 * Severity of a log record, with the values of the Rust `log` crate's levels.
 *
 * The SDK reports data it read or was given but could not use as written at
 * `GTD_LOG_WARN`.
 */
typedef enum {
    GTD_LOG_ERROR = 1,
    GTD_LOG_WARN = 2,
    GTD_LOG_INFO = 3,
    GTD_LOG_DEBUG = 4,
    GTD_LOG_TRACE = 5,
} GtdLogLevel;

/**
 * Platform a recording was made on, declared by the recorder.
 */
typedef enum {
    /**
     * Passenger car.
     */
    GTD_TRAVEL_MODE_CAR = 0,
    /**
     * Motorcycle.
     */
    GTD_TRAVEL_MODE_MOTORCYCLE = 1,
    /**
     * Bicycle.
     */
    GTD_TRAVEL_MODE_BICYCLE = 2,
    /**
     * On foot.
     */
    GTD_TRAVEL_MODE_PEDESTRIAN = 3,
    /**
     * Boat or ship.
     */
    GTD_TRAVEL_MODE_BOAT = 4,
    /**
     * Train or tram.
     */
    GTD_TRAVEL_MODE_RAIL = 5,
    /**
     * Aircraft.
     */
    GTD_TRAVEL_MODE_AIRCRAFT = 6,
} GtdTravelMode;

/**
 * How a channel unit label should be interpreted on the write path.
 *
 * A recognized unit has a physical quantity and a conversion factor, so a
 * GeoTrace query compares it against literals in any unit of the same
 * quantity. A custom unit is a label the catalog does not cover. It is stored
 * and shown verbatim, and its values stay unitless in queries. A file may also
 * hold a legacy label that is neither (see @ref gtd_nav_file_get_channel_unit):
 * it is readable but not writable, so neither mode accepts it.
 */
typedef enum {
    /**
     * Validate as a recognized, convertible unit.
     */
    GTD_CHANNEL_UNIT_RECOGNIZED = 0,
    /**
     * Preserve as display-only: queries treat values as unitless.
     */
    GTD_CHANNEL_UNIT_CUSTOM = 1,
} GtdChannelUnitMode;

/**
 * Zero means unreported. Other tags record explicit source facts.
 */
typedef enum {
    /**
     * Estimate without measured GNSS contribution.
     */
    GTD_SOLUTION_STATE_ESTIMATED_ONLY = 3,
    /**
     * Solution with measured GNSS contribution.
     */
    GTD_SOLUTION_STATE_FIX = 1,
    /**
     * Source-reported navigation loss.
     */
    GTD_SOLUTION_STATE_NO_FIX = 2,
    /**
     * Explicit uncertainty that blocks fallback state inference.
     */
    GTD_SOLUTION_STATE_UNKNOWN = 4,
    /**
     * No source state observation. Fallback evidence remains eligible.
     */
    GTD_SOLUTION_STATE_UNREPORTED = 0,
} GtdSolutionState;

/**
 * Zero means unreported. Other tags record explicit source facts.
 */
typedef enum {
    /**
     * GNSS positioning without differential corrections.
     */
    GTD_SOLUTION_METHOD_AUTONOMOUS = 1,
    /**
     * Position estimation from motion measurements.
     */
    GTD_SOLUTION_METHOD_DEAD_RECKONING = 5,
    /**
     * GNSS positioning with differential corrections.
     */
    GTD_SOLUTION_METHOD_DIFFERENTIAL = 2,
    /**
     * Combined positioning with measured GNSS contribution.
     */
    GTD_SOLUTION_METHOD_HYBRID = 6,
    /**
     * Reported method outside this vocabulary.
     */
    GTD_SOLUTION_METHOD_OTHER = 7,
    /**
     * Real-time kinematic positioning with fixed ambiguities.
     */
    GTD_SOLUTION_METHOD_RTK_FIXED = 4,
    /**
     * Real-time kinematic positioning with float ambiguities.
     */
    GTD_SOLUTION_METHOD_RTK_FLOAT = 3,
    /**
     * No reported positioning method.
     */
    GTD_SOLUTION_METHOD_UNREPORTED = 0,
} GtdSolutionMethod;

/**
 * Zero means unreported. Other tags record explicit source facts.
 */
typedef enum {
    /**
     * Horizontal and vertical solution.
     */
    GTD_SOLUTION_DIMENSION_THREE_D = 2,
    /**
     * Horizontal solution.
     */
    GTD_SOLUTION_DIMENSION_TWO_D = 1,
    /**
     * No reported solution dimension.
     */
    GTD_SOLUTION_DIMENSION_UNREPORTED = 0,
} GtdSolutionDimension;

/**
 * Zero means unreported. Other tags record explicit source facts.
 */
typedef enum {
    /**
     * Coordinates generated by the SDK.
     */
    GTD_POSITION_PROVENANCE_SDK_SYNTHESIZED = 2,
    /**
     * Caller-supplied coordinates, including estimates and measurements.
     */
    GTD_POSITION_PROVENANCE_SOURCE_PROVIDED = 1,
    /**
     * Unreported coordinate origin, including legacy files.
     */
    GTD_POSITION_PROVENANCE_UNREPORTED = 0,
} GtdPositionProvenance;

/**
 * Membership is independent of satellite observations and navigation state.
 */
typedef enum {
    /**
     * The source did not establish membership.
     */
    GTD_SATELLITE_MEMBERSHIP_UNKNOWN = 0,
    /**
     * The source reported that this identity was unused.
     */
    GTD_SATELLITE_MEMBERSHIP_UNUSED = 1,
    /**
     * The source reported that this identity contributed to the solution.
     */
    GTD_SATELLITE_MEMBERSHIP_USED = 2,
} GtdSatelliteMembership;

/**
 * Coverage applies to the identity list, independently of the reported aggregate.
 */
typedef enum {
    /**
     * Complete list within scope. Omitted usage identities are known-unused.
     * Explicit unknown membership remains unknown.
     */
    GTD_SATELLITE_COVERAGE_COMPLETE = 0,
    /**
     * Omitted identities have unreported evidence.
     */
    GTD_SATELLITE_COVERAGE_PARTIAL = 1,
} GtdSatelliteCoverage;

/**
 * Global scope remains distinct from an explicit set of every supported constellation.
 */
typedef enum {
    /**
     * Explicit nonempty set of constellations.
     */
    GTD_SATELLITE_SCOPE_KIND_CONSTELLATIONS = 1,
    /**
     * All constellations, including identities omitted from complete lists.
     */
    GTD_SATELLITE_SCOPE_KIND_GLOBAL = 0,
} GtdSatelliteScopeKind;

/**
 * Opaque handle for a file-under-construction.
 *
 * Created by `gtd_builder_create()`. Freed by `gtd_builder_finish()`, whatever status it
 * returns, or by `gtd_builder_destroy()` for a builder the caller does not finish.
 */
typedef struct GtdFileBuilder GtdFileBuilder;

/**
 * Opaque handle for a parsed or freshly-built navigation file.
 */
typedef struct GtdNavFile GtdNavFile;

/**
 * UTC Unix epoch timestamp in microseconds.
 *
 * Use `gtd_ts_none()` to represent an absent timestamp.
 */
typedef struct {
    int64_t unix_micros;
} GtdTimestamp;

/**
 * An optional `double` value. Use the `GTD_SOME_F64` and `GTD_NONE_F64`
 * macros to construct values.
 */
typedef struct {
    double value;
    uint8_t present;
} GtdOptF64;

/**
 * An optional `float` value. Use the `GTD_SOME_F32` and `GTD_NONE_F32` macros
 * to construct values.
 */
typedef struct {
    float value;
    uint8_t present;
} GtdOptF32;

/**
 * A satellite entry within a report (write path, input from C).
 *
 * Pass an array of these to `gtd_builder_add_satellite_report()`.
 *
 * The ranges on @ref elevation_deg and @ref azimuth_deg are data quality
 * expectations. The SDK writes a value outside its range unchanged and counts it
 * in a satellite warning (see `gtd_nav_file_get_satellite_warning()`).
 * A NaN @ref elevation_deg, @ref azimuth_deg or @ref snr_dbhz reads back as
 * absent: the SDK stores `GTD_NONE_F32` as NaN.
 */
typedef struct {
    /**
     * GNSS constellation. A @ref GtdConstellation value.
     */
    uint32_t constellation;
    /**
     * Pseudo-random noise number (satellite ID).
     */
    uint32_t prn;
    /**
     * Non-zero if this satellite contributed to the position fix.
     */
    uint8_t in_fix;
    /**
     * Elevation above the horizon in degrees, expected in [0, 90].
     */
    GtdOptF32 elevation_deg;
    /**
     * Azimuth from true north in degrees, expected in [0, 360).
     */
    GtdOptF32 azimuth_deg;
    /**
     * Signal-to-noise ratio in dB-Hz, `GTD_NONE_F32` without a measurement. The builder writes a
     * present value unchanged: pass `GTD_NONE_F32` for a reading for which
     * `gtd_snr_is_no_data_sentinel()` returns 1.
     */
    GtdOptF32 snr_dbhz;
} GtdSatellite;

/**
 * A scalar or vector channel to add via `gtd_builder_add_channel()`.
 *
 * A scalar channel leaves @ref components NULL and @ref n_components zero. A
 * vector channel points @ref components at @ref n_components label strings.
 * @ref values is row-major: @ref n_times rows of one column (scalar) or
 * @ref n_components columns (vector), so @ref n_values must equal
 * `n_times * (n_components > 0 ? n_components : 1)`.
 *
 * Only a channel with @ref period_deg set wraps: a `deg` channel without it
 * holds an unbounded angle.
 */
typedef struct {
    /**
     * Channel name (a lowercase identifier).
     */
    const char *name;
    /**
     * Unit of the values, or NULL. See @ref GtdChannelUnitMode.
     */
    const char *unit;
    /**
     * Wrap period in degrees for an angular channel, or `GTD_NONE_F64`.
     */
    GtdOptF64 period_deg;
    /**
     * Human-readable description, or NULL.
     */
    const char *description;
    /**
     * Component labels for a vector channel, or NULL for scalar.
     */
    const char *const *components;
    /**
     * Number of component labels (0 = scalar channel).
     */
    size_t n_components;
    /**
     * Sample timestamps, one per row.
     */
    const GtdTimestamp *times;
    /**
     * Number of timestamps.
     */
    size_t n_times;
    /**
     * Row-major values, `n_times * max(n_components, 1)` of them.
     */
    const double *values;
    /**
     * Number of values.
     */
    size_t n_values;
} GtdChannel;

/**
 * `present == 0` means absent. Every `uint32_t` value is valid when present.
 */
typedef struct {
    /**
     * Reported count when present, including zero.
     */
    uint32_t value;
    /**
     * Zero for absent, nonzero for present.
     */
    uint8_t present;
} GtdOptU32;

/**
 * Raw tags use the corresponding `GtdSolution*` and `GtdPositionProvenance` constants.
 * DOP is dimensionless. Present NaN optional numbers decode as absent after serialization.
 */
typedef struct {
    /**
     * Receiver timestamp, or `gtd_ts_none()` when unreported.
     */
    GtdTimestamp gps_time;
    /**
     * Host timestamp, or `gtd_ts_none()` when unreported.
     */
    GtdTimestamp sys_time;
    /**
     * WGS-84 latitude in degrees.
     */
    double lat_deg;
    /**
     * WGS-84 longitude in degrees.
     */
    double lon_deg;
    /**
     * Compass heading in degrees, independent of navigation state.
     */
    GtdOptF64 heading_deg;
    /**
     * Ground speed in metres per second.
     */
    GtdOptF64 speed_mps;
    /**
     * Reported horizontal accuracy in metres, separate from DOP.
     */
    GtdOptF64 eph_m;
    /**
     * A `GtdSolutionState` tag. Unreported and explicit Unknown are distinct.
     */
    uint32_t state;
    /**
     * A `GtdSolutionMethod` tag. Method does not override state.
     */
    uint32_t method;
    /**
     * A `GtdSolutionDimension` tag. Dimension does not override state.
     */
    uint32_t dimension;
    /**
     * A `GtdPositionProvenance` tag. Source coordinates need not be measured.
     */
    uint32_t position_provenance;
    /**
     * Optional source-reported global used aggregate, independent of identity lists.
     */
    GtdOptU32 used_count;
    /**
     * Horizontal dilution of precision.
     */
    GtdOptF64 hdop;
    /**
     * Vertical dilution of precision.
     */
    GtdOptF64 vdop;
    /**
     * Position dilution of precision.
     */
    GtdOptF64 pdop;
} GtdNavFixV2;

/**
 * `present == 0` means absent. Units depend on the field containing this value.
 */
typedef struct {
    /**
     * Unsigned integer when present, including zero.
     */
    uint64_t value;
    /**
     * Zero for absent, nonzero for present.
     */
    uint8_t present;
} GtdOptU64;

/**
 * The navigation facts use the unchanged v2 layout.
 */
typedef struct {
    /**
     * Navigation facts in the unchanged v2 layout.
     */
    GtdNavFixV2 fix;
    /**
     * Microseconds from the producer's boot-clock origin. Zero is valid.
     * A present `u64::MAX` is invalid. Clock selection is determined by the producer.
     */
    GtdOptU64 boot_time_us;
} GtdNavFixV3;

/**
 * Global requires a zero mask. Explicit scope requires a nonzero mask.
 * Bit `1 << GtdConstellation` selects that constellation. Unsupported bits are invalid.
 */
typedef struct {
    /**
     * A `GtdSatelliteScopeKind` tag.
     */
    uint32_t kind;
    /**
     * Selected constellation bits, or zero for global scope.
     */
    uint32_t constellation_mask;
} GtdSatelliteScope;

/**
 * Shared input metadata. Original clocks remain independent of recorder placement.
 * Coverage uses `GtdSatelliteCoverage` constants. Null rows with zero length are valid.
 */
typedef struct {
    /**
     * Original receiver timestamp, or `gtd_ts_none()` when unreported.
     */
    GtdTimestamp gps_time;
    /**
     * Original host timestamp, or `gtd_ts_none()` when unreported.
     */
    GtdTimestamp sys_time;
    /**
     * Scope of the aggregate and identity coverage.
     */
    GtdSatelliteScope scope;
    /**
     * A `GtdSatelliteCoverage` tag for the identity list.
     */
    uint32_t coverage;
    /**
     * Exact for the declared scope, independently of list coverage and row count.
     */
    GtdOptU32 reported_count;
} GtdSatelliteReportInput;

/**
 * Raw constellation and membership tags are checked before recording any rows.
 */
typedef struct {
    /**
     * A `GtdConstellation` tag.
     */
    uint32_t constellation;
    /**
     * Satellite identifier within the constellation.
     */
    uint32_t prn;
    /**
     * A `GtdSatelliteMembership` tag.
     */
    uint32_t membership;
} GtdSatelliteUsage;

/**
 * Shared input metadata in the unchanged v1 layout, plus an optional boot-clock reading.
 */
typedef struct {
    /**
     * Original clocks and recorded scope, coverage and aggregate.
     */
    GtdSatelliteReportInput report;
    /**
     * Microseconds from the producer's boot-clock origin. Zero is valid.
     * A present `u64::MAX` is invalid. Clock selection is determined by the producer.
     */
    GtdOptU64 boot_time_us;
} GtdSatelliteReportInputV2;

/**
 * Measurements are optional independently. Measured zero remains present.
 * Present NaN measurements decode as absent after serialization.
 */
typedef struct {
    /**
     * A `GtdConstellation` tag.
     */
    uint32_t constellation;
    /**
     * Satellite identifier within the constellation.
     */
    uint32_t prn;
    /**
     * Optional degrees above the horizon.
     */
    GtdOptF32 elevation_deg;
    /**
     * Optional degrees clockwise from true north.
     */
    GtdOptF32 azimuth_deg;
    /**
     * Optional measured signal in dB-Hz, including zero.
     */
    GtdOptF32 snr_dbhz;
} GtdSatelliteObservation;

/**
 * Called once per log record.
 *
 * @param level     Severity of the record.
 * @param target    Module path of the code that wrote the record, NUL-terminated UTF-8.
 * @param message   Text of the record, NUL-terminated UTF-8.
 * @param user_data The pointer given to `gtd_set_log_callback()`.
 */
typedef void (*GtdLogCallback)(GtdLogLevel level,
                               const char *target,
                               const char *message,
                               void *user_data);

/**
 * Bundled raw-text log returned by `gtd_nav_file_get_bundled_log()`.
 *
 * @ref name and @ref text point into the file handle and remain valid until
 * `gtd_nav_file_destroy()`. The byte after @ref text at offset
 * @ref text_length is a nul byte. @ref text_length gives the exact UTF-8 byte
 * length, including any embedded nul bytes.
 */
typedef struct {
    /**
     * HDF5-safe log name (nul-terminated UTF-8).
     */
    const char *name;
    /**
     * Raw UTF-8 log text (nul-terminated after @ref text_length bytes).
     */
    const char *text;
    /**
     * Byte length of @ref text, excluding the trailing nul byte.
     */
    size_t text_length;
} GtdBundledLogInfo;

/**
 * Channel metadata returned by `gtd_nav_file_get_channel()`.
 *
 * Every string pointer points into the file handle and is valid until
 * `gtd_nav_file_destroy()`. Sample timestamps and values are fetched separately
 * with `gtd_nav_file_channel_times()` and `gtd_nav_file_channel_values()`.
 *
 * Only a channel with @ref period_deg set wraps: a `deg` channel without it
 * holds an unbounded angle.
 */
typedef struct {
    /**
     * Channel name.
     */
    const char *name;
    /**
     * Unit of the values, or NULL for a channel without a unit.
     * `gtd_nav_file_get_channel_unit()` reports whether it is a recognized unit.
     */
    const char *unit;
    /**
     * Wrap period in degrees, or absent for a linear channel.
     */
    GtdOptF64 period_deg;
    /**
     * Description, or NULL for a channel without one.
     */
    const char *description;
    /**
     * The @ref component_count component labels of a vector channel, or NULL
     * for a scalar channel.
     */
    const char *const *components;
    /**
     * Number of vector components (0 = scalar channel).
     */
    size_t component_count;
    /**
     * Number of sample timestamps (value rows).
     */
    size_t sample_count;
} GtdChannelInfo;

/**
 * Event marker data returned by `gtd_nav_file_get_event_marker()`.
 *
 * All string fields are null-terminated.
 */
typedef struct {
    /**
     * Hierarchical event type path, e.g. `"system/startup"`.
     */
    char variant_path[257];
    /**
     * System time when the event occurred.
     */
    GtdTimestamp sys_time;
    /**
     * WGS-84 latitude of the event.
     */
    double lat_deg;
    /**
     * WGS-84 longitude of the event.
     */
    double lon_deg;
    /**
     * Non-zero if @ref annotation is set.
     */
    uint8_t has_annotation;
    /**
     * Human-readable annotation text, when @ref has_annotation.
     */
    char annotation[1024];
} GtdEventMarkerInfo;

/**
 * Map marker data returned by `gtd_nav_file_get_marker()`.
 *
 * All string fields are null-terminated.
 */
typedef struct {
    /**
     * Display label, when @ref has_label.
     */
    char label[256];
    /**
     * Non-zero if @ref label is set.
     */
    uint8_t has_label;
    /**
     * Icon the marker is drawn with. An @ref icon_code outside the
     * `GtdMarkerIcon` set gives `GTD_ICON_PIN`. The application draws such a
     * marker with the pin icon.
     */
    GtdMarkerIcon icon;
    /**
     * The icon code the file stores. A newer writer can store a code outside
     * the `GtdMarkerIcon` set.
     */
    uint8_t icon_code;
    /**
     * Time the marker is placed at.
     */
    GtdTimestamp time;
    /**
     * WGS-84 latitude, interpolated from the surrounding nav fixes.
     */
    double lat_deg;
    /**
     * WGS-84 longitude, interpolated from the surrounding nav fixes.
     */
    double lon_deg;
} GtdMarkerInfo;

/**
 * Navigation fix data returned by `gtd_nav_file_get_nav_point()`.
 *
 * All fields are caller-owned (no pointers to SDK memory).
 *
 * The ranges on @ref lat_deg, @ref lon_deg and @ref heading_deg, and
 * non-negative @ref speed_mps and @ref eph_m, are data quality expectations,
 * not parse rules.
 * The SDK returns @ref lat_deg and @ref lon_deg unchanged, NaN included.
 * A NaN @ref heading_deg, @ref speed_mps or @ref eph_m is returned as
 * `GTD_NONE_F64`: NaN is how the write path stores an absent one.
 * Checking a value against its range is the caller's job.
 */
typedef struct {
    /**
     * GPS time of the fix. Use `gtd_ts_is_none()` to check.
     */
    GtdTimestamp gps_time;
    /**
     * System (wall-clock) time of the fix.
     */
    GtdTimestamp sys_time;
    /**
     * WGS-84 latitude in degrees, expected in [-90, 90].
     */
    double lat_deg;
    /**
     * WGS-84 longitude in degrees, expected in [-180, 180].
     */
    double lon_deg;
    /**
     * Compass heading in degrees, expected in [0, 360), if known.
     */
    GtdOptF64 heading_deg;
    /**
     * Ground speed in m/s, expected to be non-negative, if known.
     */
    GtdOptF64 speed_mps;
    /**
     * Estimated horizontal position error in metres, expected to be
     * non-negative, if known.
     */
    GtdOptF64 eph_m;
    /**
     * Number of tracked satellites (0 when no satellite report present).
     */
    size_t sat_count;
    /**
     * GPS time the satellite report was captured at. `gtd_ts_none()` when the
     * fix has no report, and when the report has no receiver timestamp.
     */
    GtdTimestamp sat_report_gps_time;
    /**
     * System (wall-clock) time the satellite report was captured at.
     * `gtd_ts_none()` when the fix has no report, and when the report has no
     * host timestamp.
     */
    GtdTimestamp sat_report_sys_time;
} GtdNavPointInfo;

/**
 * Satellite data returned by `gtd_nav_file_get_satellite()`.
 *
 * The ranges on @ref elevation_deg and @ref azimuth_deg are data quality
 * expectations. The SDK returns a value outside its range unchanged and counts it
 * in a satellite warning (see `gtd_nav_file_get_satellite_warning()`).
 * Checking a value against its range is the caller's job.
 */
typedef struct {
    /**
     * GNSS constellation.
     */
    GtdConstellation constellation;
    /**
     * Pseudo-random noise number.
     */
    uint32_t prn;
    /**
     * Non-zero if this satellite contributed to the fix.
     */
    uint8_t in_fix;
    /**
     * Elevation above the horizon in degrees, expected in [0, 90], if available.
     */
    GtdOptF32 elevation_deg;
    /**
     * Azimuth from true north in degrees, expected in [0, 360), if available.
     */
    GtdOptF32 azimuth_deg;
    /**
     * SNR in dB-Hz, if available. The reader returns a stored value unchanged, which includes a
     * reading for which `gtd_snr_is_no_data_sentinel()` returns 1.
     */
    GtdOptF32 snr_dbhz;
} GtdSatInfo;

/**
 * Caller-owned navigation facts and canonical report counts.
 */
typedef struct {
    /**
     * Recorded navigation facts and coordinate origin.
     */
    GtdNavFixV2 fix;
    /**
     * Number of canonical usage samples associated with this point.
     */
    size_t usage_report_count;
    /**
     * Number of canonical observation samples associated with this point.
     */
    size_t observation_report_count;
} GtdNavPointInfoV2;

/**
 * Caller-owned navigation facts and canonical report counts.
 */
typedef struct {
    /**
     * Recorded navigation facts and coordinate origin.
     */
    GtdNavFixV3 fix;
    /**
     * Number of canonical usage samples associated with this point.
     */
    size_t usage_report_count;
    /**
     * Number of canonical observation samples associated with this point.
     */
    size_t observation_report_count;
} GtdNavPointInfoV3;

/**
 * All fields are caller-owned.
 * Absent placement has `normalized_time == gtd_ts_none()`.
 */
typedef struct {
    /**
     * Original clocks and recorded scope, coverage and aggregate.
     */
    GtdSatelliteReportInput source;
    /**
     * Number of ordered source rows, including repeated identities.
     */
    size_t row_count;
    /**
     * Optional report placement time on the common navigation clock.
     */
    GtdTimestamp normalized_time;
    /**
     * Zero-based insertion order across both report kinds when placement is present.
     */
    uint64_t input_order;
    /**
     * Zero for absent recorder placement, nonzero for present.
     */
    uint8_t placement_present;
} GtdSatelliteReportInfo;

/**
 * All fields are caller-owned.
 * Absent placement has `normalized_time == gtd_ts_none()`.
 */
typedef struct {
    /**
     * Original clocks, boot-clock reading and recorded scope, coverage and aggregate.
     */
    GtdSatelliteReportInputV2 source;
    /**
     * Number of ordered source rows, including repeated identities.
     */
    size_t row_count;
    /**
     * Optional report placement time on the common navigation clock.
     */
    GtdTimestamp normalized_time;
    /**
     * Zero-based insertion order across both report kinds when placement is present.
     */
    uint64_t input_order;
    /**
     * Zero for absent recorder placement, nonzero for present.
     */
    uint8_t placement_present;
} GtdSatelliteReportInfoV2;

/**
 * One satellite data quality issue, returned by `gtd_nav_file_get_satellite_warning()`.
 *
 * All string fields are null-terminated.
 */
typedef struct {
    /**
     * How many satellites over all of the file's reports show the issue, or
     * how many reports where the issue is a property of a whole report.
     */
    uint32_t count;
    /**
     * What the issue is, e.g. `"satellite(s) with PRN 0"`.
     */
    char issue[128];
    /**
     * Why the value is a problem, and what a recorder should write instead.
     */
    char description[512];
} GtdSatelliteWarningInfo;

/**
 * Event marker style data returned by `gtd_nav_file_get_event_marker_style()`.
 *
 * All string fields are null-terminated.
 */
typedef struct {
    /**
     * Hierarchical event type path the style applies to, e.g. `"system/startup"`.
     */
    char variant_path[257];
    /**
     * Icon shape for the variant. `GTD_ICON_AUTO` where the style leaves the
     * icon to the application, and where @ref icon_name is outside the
     * `GtdMarkerIcon` set.
     */
    GtdMarkerIcon icon;
    /**
     * The icon name the file stores. Empty where the style leaves the icon
     * to the application, and a name outside the `GtdMarkerIcon` set where a
     * newer writer stored one.
     */
    char icon_name[32];
    /**
     * Non-zero if @ref color_hex is set.
     */
    uint8_t has_color;
    /**
     * Fill color, when @ref has_color: `#RRGGBB` unless a newer writer stored
     * another notation. Without a color the application derives one from
     * @ref variant_path.
     */
    char color_hex[8];
} GtdEventMarkerStyleInfo;

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * Convert an angle in radians to degrees.
 *
 * The Rust SDK's `Angle::radians` computes the same double.
 *
 * @param radians Angle in radians.
 *
 * @return The angle in degrees.
 */
double gtd_degrees_from_radians(double radians);

/**
 * Convert an angle in degrees to radians.
 *
 * The Rust SDK's `Angle::as_radians` computes the same double.
 *
 * @param degrees Angle in degrees.
 *
 * @return The angle in radians.
 */
double gtd_radians_from_degrees(double degrees);

/**
 * Finalise the builder and produce a `GtdNavFile` handle.
 *
 * The call **consumes** a non-null `builder` whatever status it returns, including when `out`
 * is NULL. Do not call `gtd_builder_destroy()` afterwards.
 *
 * On success, `*out` is set to the new handle.
 * On failure, `*out` is set to NULL for a non-null `out`, including when `builder` is NULL, and
 * `gtd_last_error()` describes the error.
 *
 * @param builder Builder to finalise.
 * @param out     Output parameter for the resulting file handle.
 *
 * On a builder without nav fixes, the call returns `GTD_OK` and a file with zero nav points,
 * unless the builder has a satellite report, an annotation or an event marker.
 *
 * @return `GTD_ERR_NULL_ARGUMENT` if `builder` or `out` is NULL. `gtd_last_error()` states which.
 * @return `GTD_ERR_NO_NAV_FIXES` if the builder has a satellite report, an annotation or an
 *         event marker and no nav fix, in lenient mode too. `gtd_last_error()` states the
 *         number of each.
 * @return `GTD_ERR_ANNOTATIONS_OOB` if annotations fall outside the time range (unless lenient).
 * @return `GTD_ERR_EVENT_MARKERS_OOB` if event markers fall outside the time range (unless lenient).
 * @return `GTD_ERR_INVALID_CHANNEL` if two channels share a name.
 * @return `GTD_ERR_INVALID_ARGUMENT` if two bundled logs share a name, or if the timestamp the
 *         builder computes for a ghost nav fix is past the range a timestamp covers.
 */
GtdStatus gtd_builder_finish(GtdFileBuilder *builder,
                             GtdNavFile **out);

/**
 * Add a GPS navigation fix.
 *
 * `gtd_builder_finish()` sorts the fixes by time: a caller may add them in any
 * order.
 *
 * The ranges named below are data quality expectations, not parse rules.
 * The SDK records a value outside its range, NaN included, as given: a recorder
 * that captured bad data must be able to write it.
 * A NaN @p heading_deg, @p speed_mps or @p eph_m reads back as absent: the SDK
 * stores `GTD_NONE_F64` as NaN.
 *
 * @param builder     Builder handle.
 * @param gps_time    GPS time of the fix. Use `gtd_ts_none()` when unavailable.
 * @param sys_time    System (wall-clock) time. Use `gtd_ts_none()` when unavailable.
 * @param lat_deg     WGS-84 latitude in degrees, expected in [-90, 90].
 * @param lon_deg     WGS-84 longitude in degrees, expected in [-180, 180].
 * @param heading_deg Compass heading in degrees, expected in [0, 360), or `GTD_NONE_F64`.
 * @param speed_mps   Ground speed in m/s, expected to be non-negative, or `GTD_NONE_F64`.
 * @param eph_m       Estimated horizontal position error in metres, expected to be
 *                    non-negative, or `GTD_NONE_F64`.
 *
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p gps_time and @p sys_time are both
 *         `gtd_ts_none()`.
 * @return `GTD_ERR_OUT_OF_RANGE` if @p gps_time or @p sys_time is past the
 *         range a timestamp covers, and `gtd_last_error()` states which one
 *         and its count.
 */
GtdStatus gtd_builder_add_nav_fix(GtdFileBuilder *builder,
                                  GtdTimestamp gps_time,
                                  GtdTimestamp sys_time,
                                  double lat_deg,
                                  double lon_deg,
                                  GtdOptF64 heading_deg,
                                  GtdOptF64 speed_mps,
                                  GtdOptF64 eph_m);

/**
 * Add a satellite visibility report.
 *
 * The report is associated with the nearest nav fix before or after it, within
 * the window set by `gtd_builder_set_satellite_window_us()`.
 * Passing @p n_sats as zero with a NULL @p sats pointer records an empty report.
 *
 * @param builder  Builder handle.
 * @param gps_time GPS time of the report. Use `gtd_ts_none()` when unavailable.
 * @param sys_time System (wall-clock) time of the report.
 * @param sats     Array of @p n_sats satellite entries.
 * @param n_sats   Number of elements in @p sats.
 *
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p gps_time and @p sys_time are both
 *         `gtd_ts_none()`.
 * @return `GTD_ERR_OUT_OF_RANGE` if @p gps_time or @p sys_time is past the
 *         range a timestamp covers, and `gtd_last_error()` states which one
 *         and its count.
 * @return `GTD_ERR_INVALID_ARGUMENT` if the constellation of an element of
 *         @p sats is a value no @ref GtdConstellation variant declares. The
 *         builder then keeps the reports it already has, and
 *         `gtd_last_error()` states the index of that element.
 */
GtdStatus gtd_builder_add_satellite_report(GtdFileBuilder *builder,
                                           GtdTimestamp gps_time,
                                           GtdTimestamp sys_time,
                                           const GtdSatellite *sats,
                                           size_t n_sats);

/**
 * Add a legacy map-pin annotation (optional label + icon).
 *
 * @p time must lie within the nav fix time range unless lenient mode is enabled.
 *
 * @param builder Builder handle.
 * @param time    Timestamp of the annotation. Must not be `gtd_ts_none()`.
 * @param label   Human-readable label, or NULL or an empty string to leave the marker
 *                unlabelled.
 * @param icon    Icon to display. A @ref GtdMarkerIcon value other than
 *                `GTD_ICON_AUTO`.
 *
 * @return `GTD_ERR_FIELD_TOO_LONG` if @p label is longer than 255 bytes.
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p icon is a value no
 *         @ref GtdMarkerIcon variant declares.
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p icon is `GTD_ICON_AUTO`, which only
 *         `gtd_builder_add_event_marker_style()` accepts.
 * @return `GTD_ERR_OUT_OF_RANGE` if @p time is past the range a timestamp
 *         covers.
 * @return `GTD_ERR_NULL_ARGUMENT` if @p time is `gtd_ts_none()`.
 */
GtdStatus gtd_builder_add_annotation(GtdFileBuilder *builder,
                                     GtdTimestamp time,
                                     const char *label,
                                     uint32_t icon);

/**
 * Add a structured event marker.
 *
 * Event markers use a hierarchical variant path (e.g. `"system/startup"`) to
 * identify the event type. Paths must be non-empty, consist of segments of
 * ASCII letters, digits, `-` and `_` separated by `/`, and not exceed 255 bytes.
 *
 * @param builder      Builder handle.
 * @param variant_path Hierarchical event type path.
 * @param sys_time     Time of the event. Must not be `gtd_ts_none()`.
 * @param annotation   Optional human-readable text. Pass NULL or an empty string for none.
 *
 * @return `GTD_ERR_INVALID_PATH` if @p variant_path is malformed.
 * @return `GTD_ERR_FIELD_TOO_LONG` if @p variant_path is longer than 255 bytes,
 *         or @p annotation longer than 511 bytes.
 * @return `GTD_ERR_OUT_OF_RANGE` if @p sys_time is past the range a timestamp
 *         covers.
 * @return `GTD_ERR_NULL_ARGUMENT` if @p sys_time is `gtd_ts_none()`.
 */
GtdStatus gtd_builder_add_event_marker(GtdFileBuilder *builder,
                                       const char *variant_path,
                                       GtdTimestamp sys_time,
                                       const char *annotation);

/**
 * Register a display style for an event marker variant.
 *
 * Styles are per-variant, not per-event. The builder keeps one style per variant
 * path, the style of the last call for that path. The file lists the styles in
 * variant path order.
 *
 * @param builder      Builder handle.
 * @param variant_path Hierarchical event type path (same format as in
 *                     `gtd_builder_add_event_marker()`).
 * @param icon         Icon to display. A @ref GtdMarkerIcon value.
 *                     `GTD_ICON_AUTO` uses the application default.
 * @param color_hex    Color as an `"#RRGGBB"` string, or NULL or an empty string for automatic.
 *
 * @return `GTD_ERR_INVALID_PATH` if @p variant_path is malformed.
 * @return `GTD_ERR_FIELD_TOO_LONG` if @p variant_path is longer than 255 bytes.
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p icon is a value no
 *         @ref GtdMarkerIcon variant declares, or @p color_hex is neither empty
 *         nor of the `#RRGGBB` form.
 */
GtdStatus gtd_builder_add_event_marker_style(GtdFileBuilder *builder,
                                             const char *variant_path,
                                             uint32_t icon,
                                             const char *color_hex);

/**
 * Add a scalar or vector sensor channel.
 *
 * The channel keeps its own sample timestamps. It is correlated with the nav
 * track by time at query time, not resampled here. See @ref GtdChannel for the
 * field layout, including the row-major `values` convention.
 *
 * @param builder Builder handle.
 * @param channel Channel description. Not retained after the call returns.
 *
 * @return `GTD_ERR_INVALID_CHANNEL` if the unit is unrecognized, the name or a
 *         component label is malformed, or `values` is not
 *         `n_times * max(n_components, 1)` long.
 * @return `GTD_ERR_OUT_OF_RANGE` if an element of `times` is past the range a
 *         timestamp covers, and `gtd_last_error()` states its index.
 * @return `GTD_ERR_NULL_ARGUMENT` if an element of `times` is `gtd_ts_none()`, and
 *         `gtd_last_error()` states its index.
 */
GtdStatus gtd_builder_add_channel(GtdFileBuilder *builder, const GtdChannel *channel);

/**
 * Add a channel with an explicit recognized/custom interpretation for its unit.
 *
 * This entry point preserves the layout of @ref GtdChannel while allowing a
 * display-only custom label through @ref GTD_CHANNEL_UNIT_CUSTOM.
 * `gtd_builder_add_channel()` is this call with
 * @ref GTD_CHANNEL_UNIT_RECOGNIZED. The label is validated and canonicalized as
 * in @ref gtd_channel_unit_parse, so the file stores the canonical spelling. A
 * NULL @ref GtdChannel::unit adds a channel without a unit, whatever
 * @p unit_mode says.
 *
 * @param builder   Builder handle.
 * @param channel   Channel description. Not retained after the call returns.
 * @param unit_mode A @ref GtdChannelUnitMode value.
 *
 * @return `GTD_ERR_INVALID_CHANNEL` for an invalid unit/mode combination or
 *         malformed channel metadata.
 * @return `GTD_ERR_OUT_OF_RANGE` if an element of `times` is past the range a
 *         timestamp covers, and `gtd_last_error()` states its index.
 * @return `GTD_ERR_NULL_ARGUMENT` if an element of `times` is `gtd_ts_none()`, and
 *         `gtd_last_error()` states its index.
 */
GtdStatus gtd_builder_add_channel_with_unit_mode(GtdFileBuilder *builder,
                                                 const GtdChannel *channel,
                                                 uint32_t unit_mode);

/**
 * Attach a validated raw-text log to the recording.
 *
 * @p name becomes the HDF5 group name under `logs/` and must be non-empty,
 * neither `.` nor `..`, and contain no `/` or nul byte. Duplicate log names
 * are rejected by `gtd_builder_finish()`.
 *
 * @p text is @p text_length bytes of UTF-8 log text. A trailing nul byte is
 * not required. The first ten non-empty lines must contain at least one
 * recognised timestamp format (syslog, ISO 8601 with a space, or RFC 3339).
 *
 * @param builder     Builder handle.
 * @param name        Nul-terminated UTF-8 log name.
 * @param text        Pointer to @p text_length UTF-8 bytes of log text.
 * @param text_length Byte length of @p text.
 *
 * @return `GTD_ERR_NULL_ARGUMENT` if @p builder or @p name is NULL, or if
 *         @p text is NULL with a non-zero @p text_length.
 * @return `GTD_ERR_UTF8` if @p name or @p text is not valid UTF-8.
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p name is invalid, @p text is empty,
 *         or @p text has no recognised timestamp format in its head.
 */
GtdStatus gtd_builder_add_bundled_log(GtdFileBuilder *builder,
                                      const char *name,
                                      const char *text,
                                      size_t text_length);

/**
 * Read a raw-text log file from @p path and attach it to the recording.
 *
 * The bundled log name is derived from the file name of @p path. Duplicate log
 * names are rejected by `gtd_builder_finish()`.
 *
 * @param builder Builder handle.
 * @param path    Nul-terminated UTF-8 file path to read.
 *
 * @return `GTD_ERR_NULL_ARGUMENT` if @p builder or @p path is NULL.
 * @return `GTD_ERR_UTF8` if @p path or the file content is not valid UTF-8.
 * @return `GTD_ERR_IO` if reading @p path fails.
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p path has no valid file name, the
 *         file is empty, or the file has no recognised timestamp format in its
 *         head.
 */
GtdStatus gtd_builder_add_bundled_log_from_file(GtdFileBuilder *builder, const char *path);

/**
 * Create a new file builder.
 *
 * @return A new builder handle, or NULL on allocation failure.
 *         Destroy with `gtd_builder_destroy()` on error, or consume with `gtd_builder_finish()`.
 */
GtdFileBuilder *gtd_builder_create(void);

/**
 * Free a builder without writing a file.
 *
 * Do **not** call this after `gtd_builder_finish()`: that call consumes the builder, whatever
 * status it returns.
 *
 * @param builder Builder to destroy. No-op if NULL.
 */
void gtd_builder_destroy(GtdFileBuilder *builder);

/**
 * Set the file title (optional).
 *
 * Must be called before the first `gtd_builder_add_*` call.
 *
 * @param builder Builder handle.
 * @param title   Title, NUL-terminated UTF-8.
 *
 * @return `GTD_ERR_CALL_ORDER` if data has already been added.
 */
GtdStatus gtd_builder_set_title(GtdFileBuilder *builder, const char *title);

/**
 * Set the recording device name (optional).
 *
 * Must be called before the first `gtd_builder_add_*` call.
 *
 * @param builder Builder handle.
 * @param device  Recording device name, NUL-terminated UTF-8.
 *
 * @return `GTD_ERR_CALL_ORDER` if data has already been added.
 */
GtdStatus gtd_builder_set_device(GtdFileBuilder *builder, const char *device);

/**
 * Set free-form notes (optional).
 *
 * Must be called before the first `gtd_builder_add_*` call.
 *
 * @param builder Builder handle.
 * @param notes   Notes, NUL-terminated UTF-8.
 *
 * @return `GTD_ERR_CALL_ORDER` if data has already been added.
 */
GtdStatus gtd_builder_set_notes(GtdFileBuilder *builder, const char *notes);

/**
 * Set a device/session identity string (optional).
 *
 * Must be called before the first `gtd_builder_add_*` call.
 *
 * @param builder  Builder handle.
 * @param identity Device or session identity, NUL-terminated UTF-8.
 *
 * @return `GTD_ERR_CALL_ORDER` if data has already been added.
 */
GtdStatus gtd_builder_set_identity(GtdFileBuilder *builder, const char *identity);

/**
 * Declare the platform the recording was made on (optional).
 *
 * Must be called before the first `gtd_builder_add_*` call.
 *
 * @param builder Builder handle.
 * @param mode    A @ref GtdTravelMode value.
 *
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p mode is a value no
 *         @ref GtdTravelMode variant declares.
 * @return `GTD_ERR_CALL_ORDER` if data has already been added.
 */
GtdStatus gtd_builder_set_travel_mode(GtdFileBuilder *builder, uint32_t mode);

/**
 * Enable lenient mode.
 *
 * By default `gtd_builder_finish()` returns `GTD_ERR_ANNOTATIONS_OOB` when any
 * annotation falls outside the nav fix time range, and
 * `GTD_ERR_EVENT_MARKERS_OOB` when any event marker does. Calling this function
 * clamps each to the nearest endpoint and downgrades the error to a warning.
 *
 * Must be called before the first `gtd_builder_add_*` call.
 *
 * @param builder Builder handle.
 *
 * @return `GTD_ERR_CALL_ORDER` if data has already been added.
 */
GtdStatus gtd_builder_set_lenient(GtdFileBuilder *builder);

/**
 * Set how far a satellite report may be from a nav fix to be associated with
 * it. The default is 500 ms.
 *
 * A report outside the window of every fix gets a nav fix of its own,
 * dead-reckoned from the fix before it.
 *
 * Must be called before the first `gtd_builder_add_*` call.
 *
 * @param builder       Builder handle.
 * @param window_micros Window in microseconds. A window above `INT64_MAX`
 *                      microseconds is capped there: every report is
 *                      associated with its nearest fix.
 *
 * @return `GTD_ERR_CALL_ORDER` if data has already been added.
 */
GtdStatus gtd_builder_set_satellite_window_us(GtdFileBuilder *builder, uint64_t window_micros);

/**
 * Copy a navigation fix after checking every timestamp and metadata tag.
 * The input remains caller-owned. Errors leave the builder unchanged.
 */
GtdStatus gtd_builder_add_nav_fix_v2(GtdFileBuilder *builder, const GtdNavFixV2 *fix);

/**
 * Copy a navigation fix after checking every timestamp and metadata tag.
 * The input remains caller-owned. Errors leave the builder unchanged.
 */
GtdStatus gtd_builder_add_nav_fix_v3(GtdFileBuilder *builder, const GtdNavFixV3 *fix);

/**
 * Copy all source rows in order after checking the complete report.
 * A null @p rows pointer is valid when @p row_count is zero.
 * Errors leave the builder unchanged. Input buffers may be released after this call.
 */
GtdStatus gtd_builder_add_satellite_usage_report(GtdFileBuilder *builder,
                                                 const GtdSatelliteReportInput *report,
                                                 const GtdSatelliteUsage *rows,
                                                 size_t row_count);

/**
 * Copy all source rows in order after checking the complete report, including optional boot time.
 * A null @p rows pointer is valid when @p row_count is zero.
 * Errors leave the builder unchanged. Input buffers may be released after this call.
 */
GtdStatus gtd_builder_add_satellite_usage_report_v2(GtdFileBuilder *builder,
                                                    const GtdSatelliteReportInputV2 *report,
                                                    const GtdSatelliteUsage *rows,
                                                    size_t row_count);

/**
 * Copy all source rows in order after checking the complete report.
 * A null @p rows pointer is valid when @p row_count is zero.
 * Errors leave the builder unchanged. Input buffers may be released after this call.
 */
GtdStatus gtd_builder_add_satellite_observation_report(GtdFileBuilder *builder,
                                                       const GtdSatelliteReportInput *report,
                                                       const GtdSatelliteObservation *rows,
                                                       size_t row_count);

/**
 * Copy all source rows in order after checking the complete report, including optional boot time.
 * A null @p rows pointer is valid when @p row_count is zero.
 * Errors leave the builder unchanged. Input buffers may be released after this call.
 */
GtdStatus gtd_builder_add_satellite_observation_report_v2(GtdFileBuilder *builder,
                                                          const GtdSatelliteReportInputV2 *report,
                                                          const GtdSatelliteObservation *rows,
                                                          size_t row_count);

/**
 * Validate and canonicalize a channel unit label.
 *
 * Call with @p out NULL and @p out_capacity zero to query the required byte
 * length, including the terminating NUL, then call again with a large enough
 * buffer. Validation and Unicode handling are identical to the Rust SDK.
 *
 * Under `GTD_CHANNEL_UNIT_RECOGNIZED` the label is trimmed and aliases are
 * resolved, so `"kph"`, `"degrees"` and `"m/s²"` come back as `"km/h"`,
 * `"deg"` and `"m/s2"`. Under `GTD_CHANNEL_UNIT_CUSTOM` the label is only
 * trimmed, and a label matching a recognized unit is rejected: it belongs in
 * `GTD_CHANNEL_UNIT_RECOGNIZED`, which keeps its conversion factor.
 *
 * @param label           Unit label to validate, NUL-terminated UTF-8.
 * @param unit_mode       A @ref GtdChannelUnitMode value.
 * @param out             Buffer for the canonical label, or NULL to size it.
 * @param out_capacity    Bytes writable at @p out.
 * @param required_length Receives the canonical byte length including the NUL.
 *
 * @return `GTD_ERR_INVALID_CHANNEL` if the label is invalid for @p unit_mode or
 *         @p unit_mode is not a @ref GtdChannelUnitMode, `GTD_ERR_UTF8` if
 *         @p label is not UTF-8, `GTD_ERR_OUT_OF_RANGE` if @p out is too small
 *         for the canonical label.
 */
GtdStatus gtd_channel_unit_parse(const char *label,
                                 uint32_t unit_mode,
                                 char *out,
                                 size_t out_capacity,
                                 size_t *required_length);

/**
 * Parse the wire name of a constellation, e.g. `"beidou"`.
 *
 * @param name Wire name, NUL-terminated, lower case.
 * @param out  Caller-allocated result, written on success.
 *
 * @return `GTD_ERR_PARSE` if @p name is not a known constellation.
 */
GtdStatus gtd_constellation_from_name(const char *name, GtdConstellation *out);

/**
 * Returns the last error message for the current thread, or NULL if none.
 *
 * The pointer is valid until the next SDK call on this thread.
 */
const char *gtd_last_error(void);

/**
 * Parse the wire name of a marker icon, e.g. `"satellite_lost"`.
 *
 * @param name Wire name, NUL-terminated, lower `snake_case`.
 * @param out  Caller-allocated result, written on success.
 *
 * @return `GTD_ERR_PARSE` if @p name is not a known marker icon,
 *         `GTD_ICON_AUTO` included: it has no wire name.
 */
GtdStatus gtd_marker_icon_from_name(const char *name, GtdMarkerIcon *out);

/**
 * Register @p callback as the destination for the SDK's log records.
 *
 * The SDK reports what it did with data it could not use as written: a
 * satellite SNR of 99 dB-Hz, an unknown travel mode, an unrecognized icon.
 * Without a callback none of those records reach the caller.
 *
 * Records of `GTD_LOG_WARN` and above reach the callback until
 * `gtd_set_log_level()` says otherwise. A record below the level costs nothing:
 * the SDK never formats it.
 *
 * The callback runs on the thread that wrote the record, and its @p target and
 * @p message pointers are valid only for the duration of the call. Copy what
 * the callback keeps.
 *
 * A second call replaces the callback and its user data. A NULL @p callback
 * clears it, as `gtd_clear_log_callback()` does.
 *
 * @param callback  Function to call per record, or NULL to stop forwarding.
 * @param user_data Passed to every call. The SDK stores the pointer and never dereferences it.
 *                  The data at @p user_data must stay valid until a later
 *                  `gtd_set_log_callback()` call or `gtd_clear_log_callback()` removes the
 *                  pointer.
 *
 * @return `GTD_ERR_INTERNAL` if the SDK could not install its log sink, in
 *         which case the callback receives no records.
 */
GtdStatus gtd_set_log_callback(GtdLogCallback callback, void *user_data);

/**
 * Forward records of @p level and above, dropping the rest.
 *
 * The level holds until the next call, a clear of the callback included, and
 * is `GTD_LOG_WARN` until this is called.
 *
 * @param level Lowest severity to forward. A @ref GtdLogLevel value.
 *
 * @return `GTD_ERR_INVALID_ARGUMENT` if @p level is a value no
 *         @ref GtdLogLevel variant declares, and the level set before the call
 *         stays in force.
 */
GtdStatus gtd_set_log_level(uint32_t level);

/**
 * Stop forwarding log records.
 *
 * Keep the user data alive as long as another thread may still write a record:
 * a callback already running when this call clears it runs to completion.
 */
void gtd_clear_log_callback(void);

/**
 * Return the number of bundled logs in the file.
 *
 * @param file File handle. Returns 0 if NULL.
 */
size_t gtd_nav_file_bundled_log_count(const GtdNavFile *file);

/**
 * Fill @p out with the name and text of the bundled log at @p index.
 *
 * Bundled logs are sorted by name.
 *
 * @param file  File handle.
 * @param index Zero-based index. Must be less than
 *              `gtd_nav_file_bundled_log_count(file)`.
 * @param out   Caller-allocated struct to fill.
 *
 * @return `GTD_ERR_NULL_ARGUMENT` if @p file or @p out is NULL.
 * @return `GTD_ERR_OUT_OF_RANGE` if @p index is past the last bundled log.
 */
GtdStatus gtd_nav_file_get_bundled_log(const GtdNavFile *file,
                                       size_t index,
                                       GtdBundledLogInfo *out);

/**
 * Return the number of channels in the file.
 *
 * @param file File handle. Returns 0 if NULL.
 */
size_t gtd_nav_file_channel_count(const GtdNavFile *file);

/**
 * Fill @p out with metadata for the channel at @p index.
 *
 * @param file  File handle.
 * @param index Zero-based index. Must be less than `gtd_nav_file_channel_count(file)`.
 * @param out   Caller-allocated struct to fill.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p index is past the last channel.
 * @return `GTD_ERR_INVALID_CHANNEL` if a string of the channel has a nul byte.
 *         `gtd_last_error()` states the string and the byte offset.
 */
GtdStatus gtd_nav_file_get_channel(const GtdNavFile *file, size_t index, GtdChannelInfo *out);

/**
 * Copy the unit label of the channel at @p index into @p out, and report whether
 * it is a recognized unit.
 *
 * Pass NULL @p out and zero @p out_capacity to query the required byte length,
 * including the trailing null byte. A channel without a unit reports zero.
 * With a non-zero @p out_capacity below the required length, the SDK leaves
 * @p out unwritten and returns `GTD_ERR_OUT_OF_RANGE`.
 *
 * @p is_custom is non-zero for any label that is not a recognized unit. That
 * covers both a custom label and a legacy label an older writer stored, which
 * this SDK reports verbatim and rejects on the write path: passing such a label
 * to @ref gtd_builder_add_channel_with_unit_mode returns
 * `GTD_ERR_INVALID_CHANNEL`.
 *
 * @param file            File handle.
 * @param index           Zero-based channel index.
 * @param out             Buffer for the unit label, or NULL to size it.
 * @param out_capacity    Bytes writable at @p out.
 * @param required_length Receives the label's byte length including the null byte.
 * @param is_custom       Receives the recognized/custom distinction. May be NULL.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p index is past the last channel or
 *         @p out_capacity is below the required length.
 */
GtdStatus gtd_nav_file_get_channel_unit(const GtdNavFile *file,
                                        size_t index,
                                        char *out,
                                        size_t out_capacity,
                                        size_t *required_length,
                                        uint8_t *is_custom);

/**
 * Copy up to @p out_capacity sample timestamps of the channel at @p channel_index into @p out.
 *
 * @param file          File handle. Returns 0 if NULL.
 * @param channel_index Zero-based channel index. Returns 0 if past the last channel.
 * @param out           Caller-allocated array of @p out_capacity timestamps, or NULL.
 * @param out_capacity  Capacity of @p out in elements.
 *
 * @return The channel's total sample count (independent of @p out_capacity). Pass a NULL
 *         @p out or zero @p out_capacity to query the count without copying.
 */
size_t gtd_nav_file_channel_times(const GtdNavFile *file,
                                  size_t channel_index,
                                  GtdTimestamp *out,
                                  size_t out_capacity);

/**
 * Copy up to @p out_capacity values of the channel at @p channel_index into @p out (row-major).
 *
 * @param file          File handle. Returns 0 if NULL.
 * @param channel_index Zero-based channel index. Returns 0 if past the last channel.
 * @param out           Caller-allocated array of @p out_capacity values, or NULL.
 * @param out_capacity  Capacity of @p out in elements.
 *
 * @return The channel's total value count, `sample_count * max(component_count, 1)`
 *         (independent of @p out_capacity). Pass a NULL @p out or zero
 *         @p out_capacity to query the count without copying.
 */
size_t gtd_nav_file_channel_values(const GtdNavFile *file,
                                   size_t channel_index,
                                   double *out,
                                   size_t out_capacity);

/**
 * Return the number of event markers in the file.
 *
 * @param file File handle. Returns 0 if NULL.
 */
size_t gtd_nav_file_event_marker_count(const GtdNavFile *file);

/**
 * Fill @p out with data for the event marker at @p index.
 *
 * @param file  File handle.
 * @param index Zero-based index. Must be less than `gtd_nav_file_event_marker_count(file)`.
 * @param out   Caller-allocated struct to fill.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p index is past the last event marker.
 */
GtdStatus gtd_nav_file_get_event_marker(const GtdNavFile *file,
                                        size_t index,
                                        GtdEventMarkerInfo *out);

/**
 * Return the number of map markers in the file.
 *
 * @param file File handle. Returns 0 if NULL.
 */
size_t gtd_nav_file_marker_count(const GtdNavFile *file);

/**
 * Fill @p out with data for the map marker at @p index.
 *
 * @param file  File handle.
 * @param index Zero-based index. Must be less than `gtd_nav_file_marker_count(file)`.
 * @param out   Caller-allocated struct to fill.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p index is past the last map marker.
 */
GtdStatus gtd_nav_file_get_marker(const GtdNavFile *file, size_t index, GtdMarkerInfo *out);

/**
 * Return the file title, or NULL if not set.
 *
 * Returns NULL for a title with a nul byte. `gtd_nav_file_title_with_length()` returns the whole
 * title.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_title(const GtdNavFile *file);

/**
 * Return the file title and write its byte length to @p length, or return NULL if not set.
 *
 * Returns the whole title, nul bytes included. The byte after the title is 0.
 *
 * @param file   File handle. Returns NULL if NULL.
 * @param length Receives the byte length of the title, or 0 with a NULL return. May be NULL.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_title_with_length(const GtdNavFile *file, size_t *length);

/**
 * Return the recording device name, or NULL if not set.
 *
 * Returns NULL for a device name with a nul byte. `gtd_nav_file_device_with_length()` returns
 * the whole device name.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_device(const GtdNavFile *file);

/**
 * Return the recording device name and write its byte length to @p length, or return NULL if
 * not set.
 *
 * Returns the whole device name, nul bytes included. The byte after the device name is 0.
 *
 * @param file   File handle. Returns NULL if NULL.
 * @param length Receives the byte length of the device name, or 0 with a NULL return. May be
 *               NULL.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_device_with_length(const GtdNavFile *file, size_t *length);

/**
 * Return the notes string, or NULL if not set.
 *
 * Returns NULL for notes with a nul byte. `gtd_nav_file_notes_with_length()` returns the whole
 * notes string.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_notes(const GtdNavFile *file);

/**
 * Return the notes string and write its byte length to @p length, or return NULL if not set.
 *
 * Returns the whole notes string, nul bytes included. The byte after the notes string is 0.
 *
 * @param file   File handle. Returns NULL if NULL.
 * @param length Receives the byte length of the notes string, or 0 with a NULL return. May be
 *               NULL.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_notes_with_length(const GtdNavFile *file, size_t *length);

/**
 * Return the identity string, or NULL if not set.
 *
 * Returns NULL for an identity with a nul byte. `gtd_nav_file_identity_with_length()` returns
 * the whole identity.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_identity(const GtdNavFile *file);

/**
 * Return the identity string and write its byte length to @p length, or return NULL if not set.
 *
 * Returns the whole identity, nul bytes included. The byte after the identity is 0.
 *
 * @param file   File handle. Returns NULL if NULL.
 * @param length Receives the byte length of the identity, or 0 with a NULL return. May be NULL.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_identity_with_length(const GtdNavFile *file, size_t *length);

/**
 * Return the travel mode wire name, or NULL if not set.
 *
 * The value is the raw wire string (e.g. `"car"`). Pass it to
 * `gtd_travel_mode_from_name()` for the typed `GtdTravelMode`. A file written
 * by a newer SDK may carry a wire name that fails to parse - such values are
 * still returned here verbatim, never dropped.
 *
 * Returns NULL for a wire name with a nul byte. `gtd_nav_file_travel_mode_with_length()`
 * returns the whole wire name.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_travel_mode(const GtdNavFile *file);

/**
 * Return the travel mode wire name and write its byte length to @p length, or return NULL if not
 * set.
 *
 * Returns the whole wire name, nul bytes included. The byte after the wire name is 0.
 *
 * @param file   File handle. Returns NULL if NULL.
 * @param length Receives the byte length of the wire name, or 0 with a NULL return. May be NULL.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_travel_mode_with_length(const GtdNavFile *file, size_t *length);

/**
 * Return the version of the SDK build that wrote the file, or NULL if not set.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_sdk_version(const GtdNavFile *file);

/**
 * Return the commit of the `geotrace` repository the writing SDK was built from,
 * or NULL if not set.
 *
 * The returned pointer is valid for the lifetime of @p file.
 */
const char *gtd_nav_file_sdk_git_commit(const GtdNavFile *file);

/**
 * Return the committer timestamp of `gtd_nav_file_sdk_git_commit()`.
 *
 * `gtd_ts_none()` if not set. Use `gtd_ts_is_none()` to check.
 *
 * @param file File handle. Returns `gtd_ts_none()` if NULL.
 */
GtdTimestamp gtd_nav_file_sdk_commit_time(const GtdNavFile *file);

/**
 * Return the number of navigation fixes in the file.
 *
 * @param file File handle. Returns 0 if NULL.
 */
size_t gtd_nav_file_nav_point_count(const GtdNavFile *file);

/**
 * Fill @p out with data for the navigation fix at @p index.
 *
 * @param file  File handle.
 * @param index Zero-based index. Must be less than `gtd_nav_file_nav_point_count(file)`.
 * @param out   Caller-allocated struct to fill.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p index is past the last nav fix.
 */
GtdStatus gtd_nav_file_get_nav_point(const GtdNavFile *file, size_t index, GtdNavPointInfo *out);

/**
 * Fill @p out with satellite data for a specific satellite within a nav fix.
 *
 * @param file            File handle.
 * @param nav_point_index Nav fix index.
 * @param satellite_index Satellite index within that fix. Must be less than
 *                        `GtdNavPointInfo::sat_count`.
 * @param out             Caller-allocated struct to fill.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if either index is past the end, or the nav
 *         fix has no satellite report.
 */
GtdStatus gtd_nav_file_get_satellite(const GtdNavFile *file,
                                     size_t nav_point_index,
                                     size_t satellite_index,
                                     GtdSatInfo *out);

/**
 * Fill caller-owned @p out on success. Errors leave @p out unchanged.
 * Canonical counts include every independent sample even without a legacy projection.
 */
GtdStatus gtd_nav_file_get_nav_point_v2(const GtdNavFile *file,
                                        size_t index,
                                        GtdNavPointInfoV2 *out);

/**
 * Fill caller-owned @p out on success. Errors leave @p out unchanged.
 * Canonical counts include every independent sample even without a legacy projection.
 */
GtdStatus gtd_nav_file_get_nav_point_v3(const GtdNavFile *file,
                                        size_t index,
                                        GtdNavPointInfoV3 *out);

/**
 * Return one canonical usage sample's metadata in caller-owned @p out.
 * Errors leave @p out unchanged and identify the invalid navigation or report index.
 */
GtdStatus gtd_nav_file_get_satellite_usage_report(const GtdNavFile *file,
                                                  size_t nav_point_index,
                                                  size_t report_index,
                                                  GtdSatelliteReportInfo *out);

/**
 * Return one canonical usage sample's metadata, including optional boot time, in @p out.
 * Errors leave @p out unchanged and identify the invalid navigation or report index.
 */
GtdStatus gtd_nav_file_get_satellite_usage_report_v2(const GtdNavFile *file,
                                                     size_t nav_point_index,
                                                     size_t report_index,
                                                     GtdSatelliteReportInfoV2 *out);

/**
 * Copy one ordered source row into caller-owned @p out.
 * Errors leave @p out unchanged and identify the invalid navigation, report or row index.
 */
GtdStatus gtd_nav_file_get_satellite_usage(const GtdNavFile *file,
                                           size_t nav_point_index,
                                           size_t report_index,
                                           size_t row_index,
                                           GtdSatelliteUsage *out);

/**
 * Return one canonical observation sample's metadata in caller-owned @p out.
 * Errors leave @p out unchanged and identify the invalid navigation or report index.
 */
GtdStatus gtd_nav_file_get_satellite_observation_report(const GtdNavFile *file,
                                                        size_t nav_point_index,
                                                        size_t report_index,
                                                        GtdSatelliteReportInfo *out);

/**
 * Return one canonical observation sample's metadata, including optional boot time, in @p out.
 * Errors leave @p out unchanged and identify the invalid navigation or report index.
 */
GtdStatus gtd_nav_file_get_satellite_observation_report_v2(const GtdNavFile *file,
                                                           size_t nav_point_index,
                                                           size_t report_index,
                                                           GtdSatelliteReportInfoV2 *out);

/**
 * Copy one ordered source row into caller-owned @p out.
 * Errors leave @p out unchanged and identify the invalid navigation, report or row index.
 */
GtdStatus gtd_nav_file_get_satellite_observation(const GtdNavFile *file,
                                                 size_t nav_point_index,
                                                 size_t report_index,
                                                 size_t row_index,
                                                 GtdSatelliteObservation *out);

/**
 * Open and parse a `.gtd` navigation file.
 *
 * On success, `*out` is set to a new handle.
 * On failure, `*out` is set to NULL for a non-null `out`, including when `path` is NULL or not
 * valid UTF-8, and `gtd_last_error()` describes the error.
 *
 * @param path File path to open.
 * @param out  Output parameter for the file handle.
 *
 * @return `GTD_ERR_VERSION` if the file uses an unsupported format version.
 */
GtdStatus gtd_nav_file_open(const char *path, GtdNavFile **out);

/**
 * Parse a navigation file from an in-memory buffer.
 *
 * The caller retains ownership of @p data. It may be freed after this call returns.
 *
 * On success, `*out` is set to a new handle.
 * On failure, `*out` is set to NULL for a non-null `out`, and `gtd_last_error()` describes the
 * error.
 *
 * @param data   Pointer to the serialised file data.
 * @param length Length of the data in bytes.
 * @param out    Output parameter for the file handle.
 */
GtdStatus gtd_nav_file_from_bytes(const uint8_t *data, size_t length, GtdNavFile **out);

/**
 * Return the number of satellite data warnings for the file.
 *
 * These are the checks `gtd_builder_finish()` runs over the satellite reports
 * it is given, one warning per issue found, and they are computed when the
 * file handle is created.
 *
 * @param file File handle. Returns 0 if NULL.
 */
size_t gtd_nav_file_satellite_warning_count(const GtdNavFile *file);

/**
 * Fill @p out with the satellite data warning at @p index.
 *
 * @param file  File handle.
 * @param index Zero-based index. Must be less than
 *              `gtd_nav_file_satellite_warning_count(file)`.
 * @param out   Caller-allocated struct to fill.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p index is past the last warning.
 */
GtdStatus gtd_nav_file_get_satellite_warning(const GtdNavFile *file,
                                             size_t index,
                                             GtdSatelliteWarningInfo *out);

/**
 * Return the number of event marker styles in the file.
 *
 * @param file File handle. Returns 0 if NULL.
 */
size_t gtd_nav_file_event_marker_style_count(const GtdNavFile *file);

/**
 * Fill @p out with data for the event marker style at @p index.
 *
 * @param file  File handle.
 * @param index Zero-based index. Must be less than
 *              `gtd_nav_file_event_marker_style_count(file)`.
 * @param out   Caller-allocated struct to fill.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p index is past the last event marker style.
 * @return `GTD_ERR_FIELD_TOO_LONG` if a string of the style is longer than its
 *         field of @ref GtdEventMarkerStyleInfo. `gtd_last_error()` states the field.
 */
GtdStatus gtd_nav_file_get_event_marker_style(const GtdNavFile *file,
                                              size_t index,
                                              GtdEventMarkerStyleInfo *out);

/**
 * Write the navigation file to disk.
 *
 * The `.gtd` extension is appended automatically if @p path has no extension.
 *
 * @param file File handle (not consumed, the caller must still call `gtd_nav_file_destroy()`).
 * @param path Destination file path.
 *
 * @return `GTD_ERR_FIELD_TOO_LONG` if an event marker style holds a variant path
 *         or color longer than its field.
 */
GtdStatus gtd_nav_file_write_to_path(const GtdNavFile *file, const char *path);

/**
 * Serialise the navigation file into a heap-allocated byte buffer.
 *
 * On success, `*buffer` points to a buffer of `*length` bytes that the caller must
 * free with `gtd_free_bytes(*buffer, *length)`.
 *
 * @param file   File handle (not consumed).
 * @param buffer Output: pointer to the allocated buffer.
 * @param length Output: number of bytes in the buffer.
 *
 * @return `GTD_ERR_FIELD_TOO_LONG` if an event marker style holds a variant path
 *         or color longer than its field.
 */
GtdStatus gtd_nav_file_to_bytes(const GtdNavFile *file, uint8_t **buffer, size_t *length);

/**
 * Free a byte buffer returned by `gtd_nav_file_to_bytes()`.
 *
 * @p buffer and @p length must match the values written by `gtd_nav_file_to_bytes()`.
 * No-op if @p buffer is NULL.
 *
 * @param buffer Pointer to the buffer.
 * @param length Number of bytes in the buffer.
 */
void gtd_free_bytes(uint8_t *buffer, size_t length);

/**
 * Destroy a navigation file handle and free all associated memory.
 *
 * @param file Handle to destroy. No-op if NULL.
 */
void gtd_nav_file_destroy(GtdNavFile *file);

/**
 * Initialize absent metadata with `GTD_POSITION_PROVENANCE_SOURCE_PROVIDED`.
 * Set at least one timestamp and the coordinates before ingestion.
 */
GtdNavFixV2 gtd_nav_fix_v2_init(void);

/**
 * Initialize an explicit status with absent coordinates and coordinate origin.
 * Set at least one timestamp before ingestion, which validates the raw state tag.
 */
GtdNavFixV2 gtd_nav_fix_v2_status_only_init(uint32_t state);

/**
 * Initialize absent boot time and navigation metadata with source-provided coordinates.
 * Set at least one timestamp and the coordinates before ingestion.
 */
GtdNavFixV3 gtd_nav_fix_v3_init(void);

/**
 * Initialize an explicit status with absent coordinates, coordinate origin and boot time.
 * Set at least one timestamp before ingestion.
 */
GtdNavFixV3 gtd_nav_fix_v3_status_only_init(uint32_t state);

/**
 * Initialize global complete report metadata with absent timestamps, count and boot time.
 * Set at least one timestamp before ingestion.
 */
GtdSatelliteReportInputV2 gtd_satellite_report_input_v2_init(void);

/**
 * Whether @p snr_dbhz is the SNR some receiver firmware sends when it has no measurement:
 * 99 dB-Hz, within the tolerance of the Rust SDK's `snr::is_no_data_sentinel`.
 *
 * @param snr_dbhz SNR in dB-Hz.
 *
 * @return 1 for such a reading, 0 for any other.
 */
uint8_t gtd_snr_is_no_data_sentinel(float snr_dbhz);

/**
 * Construct a timestamp from whole seconds since the Unix epoch.
 *
 * @param seconds Seconds since the Unix epoch, negative before it.
 * @param out     Caller-allocated result, written on success.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p seconds is past the range a timestamp
 *         covers.
 */
GtdStatus gtd_ts_from_seconds(int64_t seconds, GtdTimestamp *out);

/**
 * Construct a timestamp from milliseconds since the Unix epoch.
 *
 * @param millis Milliseconds since the Unix epoch, negative before it.
 * @param out    Caller-allocated result, written on success.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p millis is past the range a timestamp
 *         covers.
 */
GtdStatus gtd_ts_from_millis(int64_t millis, GtdTimestamp *out);

/**
 * Construct a timestamp from microseconds since the Unix epoch.
 *
 * @param micros Microseconds since the Unix epoch, negative before it.
 * @param out    Caller-allocated result, written on success.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p micros is past the range a timestamp
 *         covers.
 */
GtdStatus gtd_ts_from_micros(int64_t micros, GtdTimestamp *out);

/**
 * Construct a timestamp from nanoseconds since the Unix epoch, truncated
 * towards zero to whole microseconds.
 *
 * @param nanos Nanoseconds since the Unix epoch, negative before it.
 * @param out   Caller-allocated result, written on success.
 *
 * @return `GTD_ERR_OUT_OF_RANGE` if @p nanos is past the range a timestamp
 *         covers.
 */
GtdStatus gtd_ts_from_nanos(int64_t nanos, GtdTimestamp *out);

/**
 * Parse an ISO 8601 / RFC 3339 timestamp, such as `"2026-02-01T15:00:00+00:00"`.
 *
 * A leap second (`:60`) converts to the microsecond count of the second
 * after it.
 *
 * @param text An ISO 8601 timestamp with a timezone designator,
 *             NUL-terminated.
 * @param out  Caller-allocated result, written on success.
 *
 * @return `GTD_ERR_PARSE` if @p text is not an ISO 8601 timestamp, which
 *         includes one with no timezone designator and one whose year is past
 *         the range a timestamp covers.
 */
GtdStatus gtd_ts_from_iso8601(const char *text, GtdTimestamp *out);

/**
 * The timestamp value that represents an absent timestamp.
 */
GtdTimestamp gtd_ts_none(void);

/**
 * Returns non-zero if @p timestamp is the absent timestamp.
 *
 * @param timestamp Timestamp to test.
 */
uint8_t gtd_ts_is_none(GtdTimestamp timestamp);

/**
 * Wire name of a travel mode, e.g. `GTD_TRAVEL_MODE_CAR` -> `"car"`.
 *
 * The returned pointer is a static string and always valid.
 *
 * @param mode A @ref GtdTravelMode value.
 *
 * @return `"unknown"` if @p mode is a value no @ref GtdTravelMode variant
 *         declares.
 */
const char *gtd_travel_mode_name(uint32_t mode);

/**
 * Parse a wire name (as produced by `gtd_travel_mode_name()` or read from
 * `gtd_nav_file_travel_mode()`) back into a travel mode.
 *
 * @param name Wire name, e.g. `"bicycle"`, NUL-terminated.
 * @param out  Caller-allocated result, written on success.
 *
 * @return `GTD_ERR_PARSE` if @p name is not a known travel mode.
 */
GtdStatus gtd_travel_mode_from_name(const char *name, GtdTravelMode *out);

/**
 * Convert a speed in km/h to m/s.
 *
 * Every SDK converts @p kmh to the same double. `kmh / 3.6` differs from it
 * in the last place for some values, 23.2 among them.
 *
 * @param kmh Speed in km/h.
 *
 * @return The speed in m/s.
 */
double gtd_mps_from_kmh(double kmh);

/**
 * Convert a speed in knots to m/s.
 *
 * Every SDK converts @p knots to the same double.
 *
 * @param knots Speed in knots, nautical miles of 1852 m per hour.
 *
 * @return The speed in m/s.
 */
double gtd_mps_from_knots(double knots);

/**
 * Convert a speed in m/s to km/h.
 *
 * @param mps Speed in m/s.
 *
 * @return The speed in km/h.
 */
double gtd_kmh_from_mps(double mps);

/**
 * Convert a speed in m/s to knots.
 *
 * @param mps Speed in m/s.
 *
 * @return The speed in knots.
 */
double gtd_knots_from_mps(double mps);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* GEOTRACE_H */
