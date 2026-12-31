# geotrace-sdk

The official Rust SDK for generating and reading `.gtd` data files compatible with GeoTrace.

```rust,no_run
use std::error::Error;

use geotrace_sdk::{Angle, NavFileBuilder, NavFix, NavFixTime, jiff};

fn main() -> Result<(), Box<dyn Error>> {
    let mut recorder = NavFileBuilder::new().open();
    // add() dispatches by type: pass any NavRecord, such as a NavFix or a SatelliteReport.
    recorder.add(
        NavFix::builder()
            .time(NavFixTime::Receiver(jiff::Timestamp::now()))
            .lat(Angle::degrees(51.5074))
            .lon(Angle::degrees(-0.1278))
            .heading(Angle::degrees(90.0))
            .build(),
    );
    let nav_file = recorder.finish()?;
    nav_file.write_to_file("track.gtd")?;
    Ok(())
}
```

## Boot timestamps

Use `.boot_time(BootTime::from_micros(reading_us)?)` for a boot-clock reading paired with the host timestamp of a fix or a satellite report, and `.boot_times(readings)` for a channel's samples.
An event marker takes the time as one `EventTime`, which pairs the host timestamp with an optional boot-clock reading.
Omission means absent, and zero is valid.
`BootTime::as_micros` preserves the exact integer value.
The producer determines the clock's origin and suspend behavior.
See [boot timestamp semantics and encoding](https://github.com/CramBK/geotrace/blob/trunk/docs/sdk/rust.md#boot-timestamps) and the `boot_timestamps` example.

## Channel units

Use a recognized `Unit` so GeoTrace can dimension-check and convert channel values in queries.
Values stay in their declared scale for storage and plotting, so a channel declared as `Unit::MG` should contain and display milli-g values.

```rust
use std::error::Error;

use geotrace_sdk::{Channel, ChannelUnit, SignedDuration, Unit, jiff};

fn main() -> Result<(), Box<dyn Error>> {
    let now = jiff::Timestamp::now();
    let times = vec![now, now + SignedDuration::from_secs(1)];
    let milli_g_values = vec![0.0, 1.0];
    let scores = vec![0.9, 0.8];

    let acceleration = Channel::builder()
        .name("accel")
        .unit(Unit::MG)
        .times(times.clone())
        .values(milli_g_values)
        .build()?;
    assert_eq!(acceleration.unit().map(ChannelUnit::label), Some("mg"));

    let vendor_measurement = Channel::builder()
        .name("quality")
        .unit(ChannelUnit::custom("vendor score")?)
        .times(times)
        .values(scores)
        .build()?;
    assert_eq!(vendor_measurement.unit().map(ChannelUnit::label), Some("vendor score"));

    Ok(())
}
```

Custom units are preserved for display but treated as dimensionless because GeoTrace has no safe conversion rule for them.
Unknown labels in existing files are matched against recognized aliases first and otherwise preserved as custom units.

## Examples

Runnable examples are in
[`sdk/rust/geotrace-sdk/examples`](https://github.com/CramBK/geotrace/tree/trunk/sdk/rust/geotrace-sdk/examples).
Run one with `cargo run -p geotrace-sdk --example <name>`.

The list, with a line on each:
[`docs/sdk/rust.md`](https://github.com/CramBK/geotrace/blob/trunk/docs/sdk/rust.md).

## License

This SDK is licensed under the **MIT License**.

You are free to use, modify, and distribute this SDK in both open-source and closed-source commercial projects.
Using this crate to generate data files does not subject your application to the AGPL license used by the main GeoTrace application.

See the [LICENSE](https://github.com/CramBK/geotrace/blob/trunk/sdk/rust/geotrace-sdk/LICENSE) file for details.
