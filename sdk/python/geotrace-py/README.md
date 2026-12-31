# geotrace-sdk

Python bindings for the GeoTrace SDK: read and write `.gtd` GNSS/GPS navigation
data files.

`.gtd` is the open binary recording format used by
[GeoTrace](https://github.com/CramBK/geotrace), a desktop application for
visualizing GPS/GNSS navigation data: position traces on a map, satellite signal
quality, event markers, and filtering.

MIT licensed. Requires Python 3.12+.

## Install

```sh
uv add geotrace-sdk
```

Or

```sh
pip install geotrace-sdk
```

Distributed as `abi3` wheels (one `cp312-abi3` wheel per platform,
forward-compatible with newer CPython) for Linux (manylinux and musllinux),
macOS, and Windows. A platform without a matching wheel builds from the source
distribution, which requires a Rust toolchain.

## Write a track

```python
from datetime import datetime, timezone
from geotrace_sdk import NavFileBuilder, NavFix

builder = NavFileBuilder()
builder.add(
    NavFix(
        lat=51.5074,
        lon=-0.1278,
        gps_time=datetime(2024, 1, 15, 9, 0, 0, tzinfo=timezone.utc),
        heading=90.0,
    )
)
builder.finish().write_to_file("track.gtd")
```

`add()` also accepts satellite reports, map annotations, and event markers.
A satellite's elevation, azimuth and SNR are stored as 32-bit floats: a value read back can differ from the value written in its eighth significant digit.

`NavFix(..., boot_time_us=0)` records an optional integer boot-clock reading in microseconds.
Valid values are `0` through `2**64 - 2`, with `None` for absence.
Input fixes and decoded points expose the exact value as `boot_time_us`.
Pair the reading with `sys_time` from the same device and observation.
The producer selects the boot clock and its suspend behavior.
See the [boot-time example](examples/boot_time.py) and [clock comparison reference](../../../docs/sdk/python.md#boot-clock-readings).

An event marker takes an `EventTime`, which pairs a host timestamp with an optional boot reading.
`EventMarker("power/boot", EventTime(..., boot_time_us=0))` writes a marker with a boot reading.
`EventMarker.time` and `EventMarkerPoint.time` return the value.

A sensor channel stores one boot reading per sample: pass `boot_times=[...]` to `Channel`, and read the readings back with `Channel.boot_times`.

`SatelliteUsageReport` and `SatelliteObservationReport` also take an optional `boot_time_us` argument and expose the reading as `boot_time_us`.

## Read a file

```python
from geotrace_sdk import NavFile

nav_file = NavFile.open("track.gtd")
print(len(nav_file.points), "points,", len(nav_file.markers), "markers")
for point in nav_file.points:
    print(point.lat, point.lon, point.gps_time)
```

`points` has a method per field that returns the value of every fix as a list, for plotting and analysis:

```python
lons = nav_file.points.longitudes()
lats = nav_file.points.latitudes()
speeds = nav_file.points.speeds_mps()  # None for a fix without one
```

## Logging

The SDK does not raise on unexpected data.
It accepts the value and logs what it saw.
It keeps an unknown `travel_mode` as it read it.
It also accepts a satellite SNR of 99 dB-Hz: a receiver writes that value when it has no reading.
In both cases the call succeeds and the SDK writes a `logging` record saying what it did.

Each record goes to a logger named after the module that wrote it, such as `geotrace_sdk.builder`.
All of them sit under `geotrace_sdk`, so a single handler there receives every one.

```python
import logging

logging.basicConfig()
logging.getLogger("geotrace_sdk").setLevel(logging.DEBUG)
```

## Examples

Runnable examples are in
[`sdk/python/geotrace-py/examples`](https://github.com/CramBK/geotrace/tree/trunk/sdk/python/geotrace-py/examples):

- [`write_basic`](https://github.com/CramBK/geotrace/blob/trunk/sdk/python/geotrace-py/examples/write_basic.py): minimal write workflow.
- [`read_file`](https://github.com/CramBK/geotrace/blob/trunk/sdk/python/geotrace-py/examples/read_file.py): read a `.gtd` file and print a content summary.
- [`with_satellites`](https://github.com/CramBK/geotrace/blob/trunk/sdk/python/geotrace-py/examples/with_satellites.py): pair each fix with a satellite visibility report.
- [`event_markers`](https://github.com/CramBK/geotrace/blob/trunk/sdk/python/geotrace-py/examples/event_markers.py): write and read hierarchical event markers.
- [`from_csv`](https://github.com/CramBK/geotrace/blob/trunk/sdk/python/geotrace-py/examples/from_csv.py): convert CSV rows into a `.gtd` file.
- [`from_multiple_sources`](https://github.com/CramBK/geotrace/blob/trunk/sdk/python/geotrace-py/examples/from_multiple_sources.py): merge fixes and events from separate sources.
- [`gold_dataset`](https://github.com/CramBK/geotrace/blob/trunk/sdk/python/geotrace-py/examples/gold_dataset.py): build the cross-SDK reference file and verify the round-trip.

Full list and per-platform notes:
[`docs/sdk/python.md`](https://github.com/CramBK/geotrace/blob/trunk/docs/sdk/python.md).

## Links

- Source and issues: <https://github.com/CramBK/geotrace>
- Changelog: <https://github.com/CramBK/geotrace/blob/trunk/CHANGELOG_SDK.md>
