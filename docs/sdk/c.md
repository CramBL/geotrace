# C SDK

A C99 API over the `.gtd` encoder/decoder. MIT licensed.
Full API surface: [`sdk/c/geotrace.h`](../../sdk/c/geotrace.h).
Consuming via CMake requires CMake 3.21+. On Windows the released library is
built with MSVC.

## Install

The release archive and the Homebrew formula install the same relocatable tree:
headers, the static library, and the `GeoTraceC` CMake package config. The
[C++ SDK](cpp.md) ships in the same archive. The released libraries are static.

### Homebrew (Linux, macOS)

```sh
brew install CramBK/homebrew-tap/geotrace-c
```

### Release archive (Linux, macOS, Windows)

Download the archive for your target from the [releases page](https://github.com/CramBK/geotrace/releases),
extract it, and add the extracted root to `CMAKE_PREFIX_PATH`.

| Target | Archive |
| --- | --- |
| Linux x86-64 | `geotrace-sdk-x86_64-unknown-linux-gnu.tar.gz` |
| Linux ARM64 | `geotrace-sdk-aarch64-unknown-linux-gnu.tar.gz` |
| macOS x86-64 | `geotrace-sdk-x86_64-apple-darwin.tar.gz` |
| macOS ARM64 | `geotrace-sdk-aarch64-apple-darwin.tar.gz` |
| Windows x64 | `geotrace-sdk-x86_64-pc-windows-msvc.zip` |
| Windows ARM64 | `geotrace-sdk-aarch64-pc-windows-msvc.zip` |

## Consume

```cmake
find_package(GeoTraceC REQUIRED)
target_link_libraries(my_target PRIVATE GeoTrace::C)
```

From an archive URL with FetchContent (no Rust toolchain). Replace the URL and
hash with those from the [releases page](https://github.com/CramBK/geotrace/releases):

```cmake
include(FetchContent)
FetchContent_Declare(geotrace_c
    URL      https://github.com/CramBK/geotrace/releases/download/geotrace-sdk-v0.8.0/geotrace-sdk-x86_64-unknown-linux-gnu.tar.gz
    URL_HASH SHA256=<hash>)
FetchContent_MakeAvailable(geotrace_c)
list(APPEND CMAKE_PREFIX_PATH "${geotrace_c_SOURCE_DIR}")
find_package(GeoTraceC REQUIRED)
target_link_libraries(my_target PRIVATE GeoTrace::C)
```

On Windows, configure with `-A x64` or `-A ARM64`.

### Static linking

The released archives and the Homebrew formula are static, so `find_package`
yields a static `GeoTrace::C`. On Windows it is always static. The static library
links the system libraries it needs (`ntdll`, `userenv`, `ws2_32`, `advapi32`,
`bcrypt`) through the package config. For a source build, select static with
`-DGEOTRACE_C_STATIC=ON` (see below).

## Build from source

Requires a Rust toolchain.
`cargo build` writes both the static and the shared library.
`-DGEOTRACE_C_STATIC=ON` selects the static one for the `GeoTrace::C` target and for `cmake --install`.
Without it, Linux and macOS use the shared library.
Windows always uses the static library.

```sh
cargo build -p geotrace-c --release
cmake -S sdk/c -B build -DGEOTRACE_C_STATIC=ON -DCMAKE_INSTALL_PREFIX=prefix
cmake --install build
```

## Logging

The SDK logs a record for input data that it cannot use as written, such as a satellite SNR of 99 dB-Hz, an unknown travel mode in a file, or an annotation that lenient mode clamps.
The function that logs the record returns `GTD_OK`.
`gtd_set_log_callback()` registers one callback for the whole process, and the SDK passes it every record at `GTD_LOG_WARN` and above.
`gtd_set_log_level()` sets that level, and `gtd_clear_log_callback()` removes the callback.

```c
static void print_log_record(GtdLogLevel level, const char *target, const char *message,
                             void *user_data) {
    (void)level;
    (void)user_data;
    fprintf(stderr, "%s: %s\n", target, message);
}

GtdStatus status = gtd_set_log_callback(print_log_record, NULL);
if (status != GTD_OK) {
    fprintf(stderr, "set_log_callback: %s\n", gtd_last_error());
}
```

The callback runs on the thread that wrote the record.
The `target` and `message` pointers are valid only for the duration of the call.

## Examples

In [`sdk/c/examples/`](../../sdk/c/examples/). Configure the C SDK with
`-DGEOTRACE_C_BUILD_EXAMPLES=ON` to build them.

- [`navigation_only`](../../sdk/c/examples/navigation_only.c): record available navigation facts and fix loss without satellite reports.
- [`write_basic`](../../sdk/c/examples/write_basic.c): minimal write workflow: add fixes, finish, write to disk.
- [`read_file`](../../sdk/c/examples/read_file.c): open a `.gtd` file and print a content summary.
- [`with_satellites`](../../sdk/c/examples/with_satellites.c): pair each fix with a per-satellite signal report.
- [`event_markers`](../../sdk/c/examples/event_markers.c): write and read hierarchical event markers (`variant_path`).
- [`channels`](../../sdk/c/examples/channels.c): attach scalar and vector sensor channels and read them back.
- [`from_csv`](../../sdk/c/examples/from_csv.c): convert CSV rows into a `.gtd` file.
- [`from_multiple_sources`](../../sdk/c/examples/from_multiple_sources.c): merge fixes and events from separate sources, interpolating event positions.
- [`gold_dataset`](../../sdk/c/examples/gold_dataset.c): build the cross-SDK reference file from shared fixtures, write it, and check the metadata and the counts of the built file handle.

## Basic navigation recording

`V2` identifies the expanded C binary ABI navigation structure and entry points, independently of the GTD format version.
New SDK writers emit GTD v3.
The older C entry point remains available for compatibility.

Start with [`navigation_only`](../../sdk/c/examples/navigation_only.c) for a complete runnable producer using pre-parsed navigation facts.
It writes a positioned Fix with eight used satellites and HDOP 0.9, a status-only NoFix two seconds later, and a positioned Fix at five seconds.
No satellite identities, report builders, scopes or coverage flags are required.
Set explicit Fix or NoFix from the source's validity indication.
Omitted state is unreported: coordinates alone do not establish a GNSS fix.
When explicit state is unavailable, a genuinely global used count establishes Fix when positive and NoFix when zero.
An omitted count remains absent.
Use `heading` for direction of travel when course over ground is appropriate.
Course over ground is distinct from physical compass or antenna heading at rest.
Ground speed uses metres per second: convert km/h or knots before assigning the basic numeric speed field.
HDOP is dimensionless, while `eph_m` is independently reported horizontal accuracy in metres.
GeoTrace displays the used count independently of an unavailable seen count.
The navigation symbol shows resolved state, and reported methods such as RTK fixed remain visible in the point summary.
Count colours describe satellite counts independently of positional accuracy.
The viewer labels a display location for a status-only epoch as derived when position anchors are available.

```c
GtdNavFixV2 status = gtd_nav_fix_v2_status_only_init(GTD_SOLUTION_STATE_NO_FIX);
status.gps_time = time;
gtd_builder_add_nav_fix_v2(builder, &status);
```

Set optional counts and DOP on the same `GtdNavFixV2` when reported.
Both clocks are initially absent: ingestion validates the supplied clock and raw state tag.

## Boot-clock readings

Use `GtdNavFixV3` and `gtd_builder_add_nav_fix_v3()` to record optional boot-clock microseconds.
The `fix` field uses the unchanged `GtdNavFixV2` layout.
Read the values with `gtd_nav_file_get_nav_point_v3()` into `GtdNavPointInfoV3`.
Use `GtdSatelliteReportInputV2`, `gtd_builder_add_satellite_usage_report_v2()` and `gtd_builder_add_satellite_observation_report_v2()` to record optional boot-clock microseconds on satellite usage and observation reports.
Initialize `GtdSatelliteReportInputV2` with `gtd_satellite_report_input_v2_init()`.
Read the values with `gtd_nav_file_get_satellite_usage_report_v2()` and `gtd_nav_file_get_satellite_observation_report_v2()` into `GtdSatelliteReportInfoV2`.
Existing input APIs produce absent boot time.

```c
GtdNavFixV3 fix = gtd_nav_fix_v3_init();
gtd_ts_from_seconds(1700000000, &fix.fix.sys_time);
fix.fix.lat_deg = 55.67;
fix.fix.lon_deg = 12.56;
fix.boot_time_us = GTD_SOME_U64(UINT64_C(12000000));
gtd_builder_add_nav_fix_v3(builder, &fix);
```

This example assumes the producer obtained the boot reading from Linux `CLOCK_BOOTTIME`, which includes suspend, alongside the system reading.
`CLOCK_MONOTONIC` excludes suspend.
Choose and document the clock at the producer.
Zero, repeated and decreasing readings are valid.
`GTD_NONE_U64` means absent, while a present `UINT64_MAX` is rejected.
A receiver-only fix can store boot time, but a system/boot comparison requires a system reading.

For the first complete system/boot pair `(S0, B0)` in stored order, the delta is `(S - S0) - (B - B0)` in microseconds.
Positive values mean system time has advanced farther than boot time.
Divide the signed integer result by 1,000 for milliseconds.
The delta can include suspend behavior, clock adjustments and resets.
The optional column extends GTD v3.
Older SDKs that decode and rewrite a recording may drop it.

## Navigation and independent polling

These examples use the unreleased SDK APIs.
A position without heading can report Fix, eight used satellites and HDOP 0.9 without an observation list.
Add usage identities when membership is available, then independent observations when geometry or signal measurements are available.
The same API accepts facts from text protocols, binary protocols and asynchronous polling.
Counts and DOP remain independent of identity lists and horizontal accuracy.
The following example records host-clock positions and a later poll at its own timestamp.

```c
#include <geotrace.h>
#include <stdio.h>

int main(void) {
    GtdFileBuilder *builder = gtd_builder_create();
    GtdNavFile *file = NULL;
    GtdNavFixV2 fix = gtd_nav_fix_v2_init();
    fix.state = GTD_SOLUTION_STATE_FIX;
    fix.used_count = GTD_SOME_U32(8);
    fix.hdop = GTD_SOME_F64(0.9);
    if (gtd_ts_from_seconds(1700000000, &fix.sys_time) != GTD_OK ||
        gtd_builder_add_nav_fix_v2(builder, &fix) != GTD_OK) {
        goto fail;
    }
    fix.lon_deg = 10;
    if (gtd_ts_from_seconds(1700000010, &fix.sys_time) != GTD_OK ||
        gtd_builder_add_nav_fix_v2(builder, &fix) != GTD_OK) {
        goto fail;
    }
    GtdSatelliteReportInput poll = {0};
    poll.gps_time = gtd_ts_none();
    poll.scope.kind = GTD_SATELLITE_SCOPE_KIND_GLOBAL;
    poll.coverage = GTD_SATELLITE_COVERAGE_PARTIAL;
    poll.reported_count = GTD_SOME_U32(12);
    GtdSatelliteObservation row = {GTD_CONSTELLATION_GPS, 1, GTD_NONE_F32, GTD_NONE_F32,
                                   GTD_SOME_F32(40)};
    if (gtd_ts_from_seconds(1700000002, &poll.sys_time) != GTD_OK ||
        gtd_builder_add_satellite_observation_report(builder, &poll, &row, 1) != GTD_OK) {
        goto fail;
    }
    GtdStatus status = gtd_builder_finish(builder, &file);
    builder = NULL;
    if (status != GTD_OK || gtd_nav_file_write_to_path(file, "navigation_polling.gtd") != GTD_OK) {
        goto fail;
    }
    gtd_nav_file_destroy(file);
    return 0;
fail:
    fprintf(stderr, "%s\n", gtd_last_error());
    gtd_builder_destroy(builder);
    gtd_nav_file_destroy(file);
    return 1;
}
```

Explicit state, including Unknown, takes precedence over counts and membership.
An absent state permits fallback from eligible used aggregates or known membership.
A known-used identity can establish Fix in a partial report.
Only global evidence can establish NoFix from zero usage.
An omitted aggregate remains unreported.
A present aggregate, including zero, is exact for its declared scope.
Complete coverage describes the identity list within that scope.
A partial list retains omitted identities as unknown.
Each report preserves its original clocks and normalized placement time.
The poll at second 2 becomes a synthesized carrier at longitude 2° between these host-clock positions.

Legacy combined-report accessors return a report only when the independent evidence can be represented without losing membership, scope or timestamps.
Observation-only and partial independent reports remain available through the new report collections.
See the [Rust model and format reference](rust.md#satellite-evidence-values) for the complete coverage and projection rules.

New writers use GTD v3.
GeoTrace 0.20.0 (`app/v0.20.0`) and later read GTD v3 files.
App 0.19.0 and earlier require GTD v1/v2 files.

## Bundled raw-text logs

Attach raw UTF-8 text logs to a builder with `gtd_builder_add_bundled_log()` or `gtd_builder_add_bundled_log_from_file()`.
Read stored logs back in sorted name order with `gtd_nav_file_bundled_log_count()` and `gtd_nav_file_get_bundled_log()`.

```c
const char *text = "2024-06-01 09:00:00 gnss: lock acquired\n";
if (gtd_builder_add_bundled_log(builder, "gnss.log", text, strlen(text)) != GTD_OK) {
    goto fail;
}
if (gtd_builder_add_bundled_log_from_file(builder, "modem.log") != GTD_OK) {
    goto fail;
}

size_t count = gtd_nav_file_bundled_log_count(file);
for (size_t i = 0; i < count; i++) {
    GtdBundledLogInfo info = {0};
    if (gtd_nav_file_get_bundled_log(file, i, &info) == GTD_OK) {
        printf("%s (%zu bytes)\n", info.name, info.text_length);
    }
}
```

The `name` and `text` pointers in `GtdBundledLogInfo` point into the `GtdNavFile` handle and remain valid until `gtd_nav_file_destroy()`.
`text_length` gives the exact UTF-8 byte length, and a trailing nul byte follows at `text[text_length]`.
Validation rejects invalid names, invalid UTF-8, empty content, and logs without a recognised timestamp format (syslog, ISO 8601 with a space, or RFC 3339) in the first ten non-empty lines.
`gtd_builder_finish()` rejects duplicate log names with `GTD_ERR_INVALID_ARGUMENT`.
