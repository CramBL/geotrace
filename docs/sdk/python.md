# Python SDK

`geotrace-sdk` reads and writes `.gtd` files. MIT licensed.
Requires Python 3.12+. Distributed as `abi3` wheels (one `cp312-abi3` wheel per
platform, forward-compatible with newer CPython).

## Install

```sh
uv add geotrace-sdk
```

Or

```sh
pip install geotrace-sdk
```

Prebuilt wheels:

- Linux: `manylinux` and `musllinux`, x86-64 / ARM64 / x86 / armv7 / s390x / ppc64le.
- macOS: x86-64, ARM64.
- Windows: x64, x86, ARM64.

A platform without a matching wheel builds from the source distribution, which
requires a Rust toolchain.

## Examples

In [`sdk/python/geotrace-py/examples/`](../../sdk/python/geotrace-py/examples/).
Run with `python <name>.py`.

- [`navigation_only`](../../sdk/python/geotrace-py/examples/navigation_only.py): record available navigation facts and fix loss without satellite reports.
- [`boot_time`](../../sdk/python/geotrace-py/examples/boot_time.py): preserve boot readings and calculate system/boot clock divergence.
- [`write_basic`](../../sdk/python/geotrace-py/examples/write_basic.py): minimal write workflow: add fixes, finish, write to disk.
- [`read_file`](../../sdk/python/geotrace-py/examples/read_file.py): read a `.gtd` file and print a content summary.
- [`with_satellites`](../../sdk/python/geotrace-py/examples/with_satellites.py): pair each fix with a satellite visibility report.
- [`with_satellites_and_markers`](../../sdk/python/geotrace-py/examples/with_satellites_and_markers.py): satellite reports plus custom map annotations placed by interpolation.
- [`event_markers`](../../sdk/python/geotrace-py/examples/event_markers.py): write and read hierarchical event markers (`variant_path`).
- [`channels`](../../sdk/python/geotrace-py/examples/channels.py): attach scalar and vector sensor channels with boot readings and read them back.
- [`event_markers_flat`](../../sdk/python/geotrace-py/examples/event_markers_flat.py): typed markers via `@event_kind`, single-level paths.
- [`event_markers_nested`](../../sdk/python/geotrace-py/examples/event_markers_nested.py): typed markers via `@event_kind`, nested paths.
- [`event_markers_skip`](../../sdk/python/geotrace-py/examples/event_markers_skip.py): omit variants with `event_kind.skip`.
- [`from_csv`](../../sdk/python/geotrace-py/examples/from_csv.py): convert CSV rows into a `.gtd` file.
- [`from_multiple_sources`](../../sdk/python/geotrace-py/examples/from_multiple_sources.py): merge fixes and events from separate sources, interpolating event positions.
- [`gold_dataset`](../../sdk/python/geotrace-py/examples/gold_dataset.py): build the cross-SDK reference file from shared fixtures and verify the round-trip.

## Basic navigation recording

Start with [`navigation_only`](../../sdk/python/geotrace-py/examples/navigation_only.py) for a complete runnable producer using pre-parsed navigation facts.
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

```python
writer.add(NavFix(None, None, gps_time=time, state=SolutionState.NO_FIX))
```

Both coordinates must be `None` for a status without position, with an explicit state and a timezone-aware timestamp.
Optional counts and DOP remain ordinary keywords on the same `NavFix`.
Coordinate properties return NaN on read-back, and coordinate origin is unreported.

`NavFix` and `NavPoint` equality compares intentional missing positions semantically when both coordinates are NaN, state is explicit and coordinate origin is unreported.
All other recorded facts, including associated satellite evidence on `NavPoint`, remain part of equality.
Malformed NaNs retain ordinary inequality, including two NaNs with the default source-provided origin.
Comparison preserves the recorded coordinates.

## Boot-clock readings

Pass `boot_time_us` to `NavFix` as an integer from `0` through `2**64 - 2`.
Omission or `None` means absent, and zero is a valid reading.
`NavFix.boot_time_us` and decoded `NavPoint.boot_time_us` return the exact integer or `None`.
Negative or oversized integers raise `OverflowError`, and the reserved value `2**64 - 1` raises `ValueError`.
A receiver-only fix can retain a boot reading, while a system/boot comparison requires `sys_time`.

A channel stores one boot reading per sample.
Pass `boot_times=[...]` to `Channel`, and read the readings back with `Channel.boot_times`.
Each reading accepts `0` through `2**64 - 2`, the same range as `NavFix`'s `boot_time_us`.
The reserved value `2**64 - 1` raises `ValueError`, and a negative or oversized reading raises `OverflowError`.
A count of readings that differs from the count of samples raises `ValueError`.

Pass `boot_time_us` to `SatelliteUsageReport` and `SatelliteObservationReport` to record optional boot-clock readings on satellite usage and observation reports.
Read the readings back with `SatelliteUsageReport.boot_time_us` and `SatelliteObservationReport.boot_time_us`, using the same range and error rules as `NavFix`.

Pair system and boot readings from the same device and observation.
The producer selects the boot clock: Linux `CLOCK_BOOTTIME` includes suspend, while `CLOCK_MONOTONIC` excludes it.
The [boot-time example](../../sdk/python/geotrace-py/examples/boot_time.py) uses synthetic `CLOCK_BOOTTIME` readings.
The delta can include suspend behavior, system-clock adjustments and boot-clock resets as well as drift.

Choose the first complete system/boot pair in the full recording's stored order as `(S0, B0)`.
Calculate with integer microseconds before converting the result:

```text
delta_us = (system_us - S0_us) - (boot_us - B0_us)
delta_ms = delta_us / 1_000
delta_seconds = delta_us / 1_000_000
```

Positive means system time has advanced farther than boot time since the reference.
Keep the reference across missing values and boot-clock backward steps.
GTD v3 stores boot readings in an optional column, which earlier v3 readers ignore.
An older SDK can discard that column when reconstructing and rewriting a recording.

## Event markers

An event marker records a named event on the track.
`EventMarker(variant_path, time, annotation=...)` takes a slash-separated path such as `"power/boot"` and an `EventTime`.
`EventTime(sys_time)` takes the host timestamp of the event.
`EventTime(sys_time, boot_time_us=...)` adds a boot-clock reading, which accepts the same range as `NavFix` and raises the same errors.
`NavFileBuilder.add()` writes the marker into the file.
`NavFile.event_markers` reads the markers back, each with an interpolated position and its `EventMarkerPoint.time`.

## Navigation and independent polling

These examples use the unreleased SDK APIs.
A position without heading can report Fix, eight used satellites and HDOP 0.9 without an observation list.
Add usage identities when membership is available, then independent observations when geometry or signal measurements are available.
The same API accepts facts from text protocols, binary protocols and asynchronous polling.
Counts and DOP remain independent of identity lists and horizontal accuracy.
The following example records host-clock positions and a later poll at its own timestamp.

```python
from datetime import UTC, datetime, timedelta
from geotrace_sdk import (
    Constellation, NavFileBuilder, NavFix, SatelliteCoverage, SatelliteIdentity,
    SatelliteObservation, SatelliteObservationReport, SatelliteScope, SolutionState,
)

start = datetime(2023, 11, 14, 22, 13, 20, tzinfo=UTC)
builder = NavFileBuilder()
for second in [0, 10]:
    builder.add(NavFix(0, second, sys_time=start + timedelta(seconds=second),
        state=SolutionState.FIX, used_count=8, hdop=0.9))
builder.add(SatelliteObservationReport(
    [SatelliteObservation(SatelliteIdentity(Constellation.GPS, 1), snr=40)],
    sys_time=start + timedelta(seconds=2), scope=SatelliteScope.global_(),
    coverage=SatelliteCoverage.PARTIAL, reported_count=12))
builder.finish().write_to_file("navigation_polling.gtd")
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

Attach raw UTF-8 text logs to a recording with `BundledLog`.
Construct one from a string with `BundledLog(name, text)`, from raw bytes with `BundledLog.from_utf8_bytes(name, data)`, or from disk with `BundledLog.from_file(path)`.
Pass the log to `NavFileBuilder.add()` or `NavFileBuilder.add_bundled_log()`, or read and attach directly with `NavFileBuilder.add_bundled_log_from_file(path)`.
Read stored logs back in sorted name order through `NavFile.bundled_logs`.

```python
from geotrace_sdk import BundledLog, NavFile, NavFileBuilder

nav_file = (
    NavFileBuilder()
    .add(BundledLog("gnss.log", "2024-06-01 09:00:00 gnss: lock acquired\n"))
    .add_bundled_log_from_file("modem.log")
    .finish()
)
nav_file.write_to_file("recording.gtd")

reopened = NavFile.open("recording.gtd")
for log in reopened.bundled_logs:
    print(f"{log.name} ({len(log.text)} chars)")
```

Validation raises `ValueError` for invalid names, invalid UTF-8, empty content, and logs without a recognised timestamp format (syslog, ISO 8601 with a space, or RFC 3339) in the first ten non-empty lines.
Filesystem failures in `BundledLog.from_file()` and `NavFileBuilder.add_bundled_log_from_file()` raise `OSError`.
`NavFileBuilder.finish()` raises `ValueError` when two bundled logs share a name.
