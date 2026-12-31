# Rust SDK

`geotrace-sdk` reads and writes `.gtd` files. MIT licensed. Requires Rust 1.89+.

## Install

```sh
cargo add geotrace-sdk
```

## Examples

In [`sdk/rust/geotrace-sdk/examples/`](../../sdk/rust/geotrace-sdk/examples/).
Run with `cargo run -p geotrace-sdk --example <name>`.

- [`navigation_only`](../../sdk/rust/geotrace-sdk/examples/navigation_only.rs): record available navigation facts and fix loss without satellite reports.
- [`boot_timestamps`](../../sdk/rust/geotrace-sdk/examples/boot_timestamps.rs): record paired host and boot-clock readings in integer microseconds.
- [`write_basic`](../../sdk/rust/geotrace-sdk/examples/write_basic.rs): minimal write workflow: add fixes, finish, write to disk.
- [`read_file`](../../sdk/rust/geotrace-sdk/examples/read_file.rs): open a `.gtd` file and print a content summary.
- [`with_satellites`](../../sdk/rust/geotrace-sdk/examples/with_satellites.rs): pair each fix with a per-satellite signal report.
- [`event_markers`](../../sdk/rust/geotrace-sdk/examples/event_markers.rs): write and read hierarchical event markers (`variant_path`).
- [`event_markers_typed`](../../sdk/rust/geotrace-sdk/examples/event_markers_typed.rs): type-safe markers via `#[derive(EventKind)]`.
- [`channels`](../../sdk/rust/geotrace-sdk/examples/channels.rs): attach scalar and vector sensor channels and read them back.
- [`from_csv`](../../sdk/rust/geotrace-sdk/examples/from_csv.rs): convert CSV rows into a `.gtd` file.
- [`from_domain_types`](../../sdk/rust/geotrace-sdk/examples/from_domain_types.rs): feed your own structs in through `From` impls.
- [`from_multiple_sources`](../../sdk/rust/geotrace-sdk/examples/from_multiple_sources.rs): merge fixes and events from separate sources, interpolating event positions.
- [`gold_dataset`](../../sdk/rust/geotrace-sdk/examples/gold_dataset.rs): build the cross-SDK reference file from shared fixtures and verify the round-trip.
- [`demo_trip`](../../sdk/rust/geotrace-sdk/examples/demo_trip.rs): generate the demo-trip fixture with a 59 s tunnel fix-loss and reacquisition.

## Basic navigation recording

Start with [`navigation_only`](../../sdk/rust/geotrace-sdk/examples/navigation_only.rs) for a complete runnable producer using pre-parsed navigation facts.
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

```rust
recorder.add(NavFix::status_only(time, SolutionState::NoFix));
```

Set optional counts and DOP on the returned `NavFix` when reported.

## Boot timestamps

Set `NavFix::boot_time` with `BootTime::from_micros` when the producer recorded an elapsed boot-clock reading alongside the fix.
Pair it with the system timestamp from the same device and observation.
`BootTime::as_micros` returns the exact integer reading.
Zero, repeated readings and backward steps are valid recorded values.
`u64::MAX` is reserved for absence and construction rejects it.
Omitted boot readings and SDK-generated fixes have `None`.
Receiver-only fixes can retain a boot reading.

`EventMarker::builder().time(time)` takes the time of an event marker as one `EventTime`, which pairs the host timestamp with an optional boot-clock reading, and `Channel::builder().boot_times(readings)` records one reading per channel sample.
`NavRecorder::add_event` and `NavRecorder::add_event_with_note` take the time of a typed event as a host timestamp, or as an `EventTime` built with `EventTime::builder()` that pairs the host timestamp with a boot-clock reading.
`SatelliteUsageReport`, `SatelliteObservationReport` and `SatelliteReport` each have an optional `boot_time` field set with `.boot_time(BootTime::from_micros(reading_us)?)`.
Boot-clock readings on satellite reports are raw monotonic readings and do not affect satellite association or clock normalization.

The producer determines the clock's origin and suspend behavior.
The `boot_timestamps` example simulates Linux `CLOCK_BOOTTIME`, which includes suspend time.
Linux `CLOCK_MONOTONIC` excludes suspend time.
Record the selected clock in recording metadata.

The system/boot delta uses the first complete system/boot pair in stored recording order as its reference:

```text
delta_us = (system_us - reference_system_us) - (boot_us - reference_boot_us)
delta_ms = delta_us as f64 / 1_000.0
delta_seconds = delta_us as f64 / 1_000_000.0
```

Use signed `i128` intermediates for both subtractions and convert only the final result.
Positive values mean the system clock advanced farther than the boot clock since the reference.
The delta can include clock adjustments, suspend behavior and resets as well as drift.
A receiver-only fix has no system/boot delta.
Debug time repair changes system and receiver timestamps while preserving raw boot readings.

The optional version 3 dataset `/nav_points/boot_time_us` contains one unsigned 64-bit integer per navigation point.
The optional datasets `/event_markers/boot_time_us`, `/channels/<name>/boot_time_us`, `/satellite_usage_reports/boot_time_us` and `/satellite_observation_reports/boot_time_us` contain one unsigned 64-bit integer per event marker, channel sample, usage report and observation report.
Each of these columns has the units attribute `microseconds since boot`, and an absent element is `u64::MAX`.
Writers omit a column when every reading it holds is absent.
Readers interpret a missing column as absent readings.
The decoder requires a one-dimensional column with the exact row count and unsigned 64-bit type.
Earlier version 3 readers ignore the additional datasets.
An older SDK that reconstructs and rewrites a recording can drop boot readings.
New readers continue accepting versions 1, 2 and 3.

## Navigation metadata encoding

New writes use GTD version 3.
Readers accept versions 1, 2 and 3.
Versions 1 and 2 decode the new navigation fields as unreported.
All version 3 navigation columns have one element per navigation point and a one-dimensional shape.
The decoder requires the declared numeric class, width and precision, with either standard byte order.

| `nav_points` column | Numeric type | Encoding |
|---|---|---|
| `state` | `u8` | 0 absent, 1 Fix, 2 NoFix, 3 EstimatedOnly, 4 Unknown |
| `method` | `u8` | 0 absent, 1 Autonomous, 2 Differential, 3 RtkFloat, 4 RtkFixed, 5 DeadReckoning, 6 Hybrid, 7 Other |
| `dimension` | `u8` | 0 absent, 1 TwoD, 2 ThreeD |
| `position_provenance` | `u8` | 0 absent, 1 SourceProvided, 2 SdkSynthesized |
| `used_count` | `u32` | Global source-reported used count, including zero |
| `used_count_present` | `u8` | 0 absent, 1 present |
| `hdop`, `vdop`, `pdop` | `f64` | Dimensionless values, NaN absent |

An absent count has `used_count_present=0` and a zero payload.
Readers ignore that payload when presence is zero.
Optional floating-point values decode NaN as absent, matching heading, speed and accuracy.
Other numeric values retain their recorded scale.
DOP and horizontal accuracy are independent fields.

`NavFix::builder()` defaults `position_provenance` to `Some(PositionProvenance::SourceProvided)`.
Use `.position_provenance(None)` to record unreported coordinate origin.
SDK-generated positions have `Some(PositionProvenance::SdkSynthesized)`, including positions with an interpolated heading.
Heading and timestamp origins are independent of navigation state and coordinate origin.
`SolutionMethod` and `SolutionDimension` describe source facts without changing state.
`SolutionState::EstimatedOnly` means an estimate without measured GNSS contribution.
A hybrid solution with GNSS contribution uses `SolutionState::Fix`.

## Status without a position

`NavFix::status_only(time, state)` records an explicit navigation state with absent coordinates and coordinate origin.
Optional measurements remain unreported until assigned.
The GTD v3 writer preserves both coordinates as NaN.
The viewer treats two NaN coordinates as an unreported position only with an explicit state and unreported coordinate origin.
Two NaNs with `SourceProvided` or `SdkSynthesized` origin remain malformed coordinates.
The viewer may derive a display location from positioned epochs while preserving the absent source position.
A recording containing only epochs without recorded coordinates has a timeline and statistics without map geometry.

`NavFix` and `NavPoint` retain raw Rust `PartialEq`, including IEEE NaN inequality.
`NavFile::equals_ignoring_build_provenance` compares recorded content without build stamps and ignores coordinate NaN encoding differences only for intentional missing positions.

## Satellite evidence values

`SatelliteUsageReport` records used, unused or unknown membership for each constellation/PRN identity.
`SatelliteObservationReport` records identities with optional elevation, azimuth and SNR.
Both builders require a timestamp, scope and coverage.
Each report has an optional `reported_count` that is exact for its declared scope, including zero.
The aggregate and identity rows remain independent when they conflict.

`SatelliteScope::Global` declares global scope explicitly.
`SatelliteScope::Constellations` requires a nonempty `ConstellationSet`.
A set of all supported constellations remains distinct from global scope.
Complete usage coverage makes omitted identities known-unused within that scope.
An explicit unknown row remains unknown.
Partial coverage leaves omitted identities unknown.
A complete empty observation report establishes zero seen identities within its scope.
An absent report is unreported evidence.

`NavPoint::satellite_evidence()` returns its canonical collection of independent usage and observation samples.
`NavPoint::satellites()` returns a borrowed optional combined report through the conservative projection.
`NavPoint::new(fix, evidence)` constructs a point with canonical evidence.
`NavPoint::from_legacy(fix, report)` converts an optional combined report.
`NavPoint::set_satellite_evidence(evidence)` replaces the samples and updates the legacy projection.
`NavFile::nav_points_mut()` permits point edits before writing.
`SatelliteEvidence::from(&report)` creates one complete global report of each kind at the original timestamps.
The conversion preserves duplicate rows, measurements and each row's Boolean membership.
Legacy `in_fix=false` becomes known-unused membership.

`SatelliteEvidence::legacy_report()` returns a combined report for one complete global pair with identical recorded timestamps.
Normalized times must also match when placement metadata is present.
Every observed identity requires known membership, and every used identity must be observed.
Reported aggregates must equal the distinct identity counts.
Conflicting duplicate memberships require matching row order in both reports.
The projection preserves the original rows for a converted legacy report.
The method returns `None` for other evidence combinations.

## Independent report ingestion

`NavRecorder::add()` accepts navigation fixes, usage reports and observation reports.
The typed methods are `add_satellite_usage_report()` and `add_satellite_observation_report()`.
The legacy `add_satellite_report()` converts each combined report into complete global usage and observation samples.

Each report associates independently with the nearest submitted fix inside the inclusive association window, which defaults to 500ms.
An equal-distance report associates with the earlier fix.
Several reports can associate with one fix.
Their source timestamps and input order remain available after writing and reading.
Host-only reports compare host timestamps when the candidate fix has a host timestamp.
A receiver-only candidate uses a clock delta from the nearest dual-clock fix, or the raw host time when no delta exists.

`report.placement` records the normalized report time and its zero-based input order across report kinds.
A report at 10.4s associated with a fix at 10s retains its 10.4s normalized time.
Unmatched reports with equal normalized times share one synthesized position.
Their source timestamps remain unchanged.
Interpolation and endpoint placement use the existing coordinate rules.
An observation-only synthesized position has absent navigation state.

## Satellite evidence encoding

Version 3 writers store independent samples in `satellite_usage_reports` and `satellite_observation_reports`.
Each report table has the following one-dimensional columns.

| Column | Numeric type | Encoding |
|---|---|---|
| `nav_point_idx` | `u64` | Zero-based navigation point reference, repeated references permitted |
| `gps_time_us`, `sys_time_us` | `u64` | Original microseconds since Unix epoch, two's-complement signed count, `u64::MAX` absent |
| `scope` | `u32` | 0 global, otherwise constellation-set bit mask |
| `coverage` | `u8` | 0 complete, 1 partial |
| `reported_count` | `u32` | Exact aggregate within the declared scope |
| `reported_count_present` | `u8` | 0 absent, 1 present |
| `normalized_time_us` | `u64` | Common navigation clock, signed microseconds, `u64::MAX` absent |
| `input_order` | `u64` | Zero-based recorder insertion order across report kinds |

The placement columns form an optional pair for earlier version 3 files.
Both absent columns decode as absent placement metadata.
When normalized time is absent, readers ignore the input-order payload.
A converted legacy pair has the same input order in both report tables.

Scope bits use the constellation wire codes: GPS bit 0, GLONASS bit 1, Galileo bit 2, BeiDou bit 3, NavIC bit 4 and QZSS bit 5.
The decoder rejects other bits.
A mask of 63 remains a constellation set.
At least one original timestamp must be present.
An absent count has a zero payload when written.
Readers ignore the payload when presence is zero.

Identity tables are `satellite_usage` and `satellite_observations`.
Both have `report_idx: u64`, `constellation: u8` and `prn: u32` columns.
`satellite_usage/report_idx` references `satellite_usage_reports`.
`satellite_observations/report_idx` references `satellite_observation_reports`.
Usage rows also have `membership: u8`, encoded as 0 unknown, 1 unused and 2 used.
Observation rows have `elevation`, `azimuth` and `snr` as `f32`, with NaN for absence.
Elevation and azimuth are degrees, and SNR is dB-Hz.
Measured zero and other non-NaN values remain present.

Every report and identity column requires the exact numeric class, width and precision, with either standard byte order.
Row order and repeated identities remain unchanged.
A report table and its identity table must both exist, including an empty identity table for empty reports.
An absent report kind has neither table.
Readers also accept the combined `sat_reports` and `tracked_sats` layout from versions 1, 2 and earlier version 3 writers.
Files with both satellite layouts produce an error.

## Navigation and independent polling

These examples use the unreleased SDK APIs.
A position without heading can report Fix, eight used satellites and HDOP 0.9 without an observation list.
Add usage identities when membership is available, then independent observations when geometry or signal measurements are available.
The same API accepts facts from text protocols, binary protocols and asynchronous polling.
Counts and DOP remain independent of identity lists and horizontal accuracy.
The following example records host-clock positions and a later poll at its own timestamp.

```rust
use geotrace_sdk::jiff::Timestamp;
use geotrace_sdk::{Angle, Constellation, NavFileBuilder, NavFix, NavFixTime,
    SatelliteCoverage, SatelliteIdentity, SatelliteObservation,
    SatelliteObservationReport, SatelliteScope, SignedDuration, SolutionState};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let start = Timestamp::from_second(1_700_000_000)?;
    let mut recorder = NavFileBuilder::new().open();
    for second in [0, 10] {
        recorder.add(NavFix::builder()
            .time(NavFixTime::Host(start + SignedDuration::from_secs(second)))
            .lat(Angle::degrees(0.0)).lon(Angle::degrees(second as f64))
            .state(SolutionState::Fix).used_count(8).hdop(0.9).build());
    }
    recorder.add(SatelliteObservationReport::builder()
        .time(NavFixTime::Host(start + SignedDuration::from_secs(2)))
        .scope(SatelliteScope::Global).coverage(SatelliteCoverage::Partial)
        .reported_count(12).satellites(vec![SatelliteObservation::builder()
            .identity(SatelliteIdentity::new(Constellation::Gps, 1)).snr(40.0).build()])
        .build());
    recorder.finish()?.write_to_file("navigation_polling.gtd")?;
    Ok(())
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

Attach raw UTF-8 text logs (such as `journalctl` or syslog exports) directly inside a `.gtd` file with `BundledLog`.
Construct one from a string with `BundledLog::new(name, text)`, from raw bytes with `BundledLog::from_utf8_bytes(name, bytes)`, or from disk with `BundledLog::from_file(path)` (which derives the log name from the file name).
Pass the log to `NavRecorder::add` or `NavRecorder::add_bundled_log`, and read all stored logs back in sorted name order through `NavFile::bundled_logs`.

```rust
use geotrace_sdk::{BundledLog, NavFile, NavFileBuilder};

let mut recorder = NavFileBuilder::new().open();
recorder.add(BundledLog::new(
    "gnss.log",
    "2024-06-01 09:00:00 gnss: lock acquired\n",
)?);
recorder.add_bundled_log(BundledLog::from_file("modem.log")?);

let nav_file = recorder.finish()?;
nav_file.write_to_file("recording.gtd")?;

let reopened = NavFile::open("recording.gtd")?;
for log in reopened.bundled_logs() {
    println!("{} ({} bytes)", log.name(), log.text().len());
}
```

Each log is stored as a one-dimensional UTF-8 byte dataset at `/logs/<name>/text`.
A log name must be non-empty, neither `.` nor `..`, and contain no `/` or nul byte.
The content must be valid UTF-8 with at least one non-empty line, and at least one of the first ten non-empty lines must begin with a recognised timestamp format (syslog, ISO 8601 with a space, or RFC 3339).
`NavRecorder::finish` rejects duplicate log names with `BuildError::DuplicateBundledLogName`.
