"""Channel tests: scalar and vector sensor channels round-trip and validate."""

from __future__ import annotations

import tempfile
from datetime import UTC, datetime, timedelta
from pathlib import Path

import pytest
from geotrace_sdk import Channel, ChannelUnit, NavFile, NavFileBuilder, NavFix, Unit

T0 = datetime(2024, 6, 1, 9, 0, 0, tzinfo=UTC)
T1 = T0 + timedelta(seconds=1)


def _write_and_read(builder: NavFileBuilder) -> NavFile:
    """Serialise to a temp file and re-open it."""
    with tempfile.NamedTemporaryFile(suffix=".gtd", delete=False) as f:
        path = f.name
    try:
        builder.finish().write_to_file(path)
        return NavFile.open(path)
    finally:
        Path(path).unlink()


def test_scalar_and_vector_channels_round_trip() -> None:
    accel_channel = Channel(
        "accel",
        [T0, T1],
        [0.1, 0.2, 0.98, -0.1, 0.3, 1.02],
        unit="g",
        components=["x", "y", "z"],
    )
    incline_channel = Channel(
        "incline",
        [T0, T1],
        [1.5, 2.0],
        unit="deg",
        period_deg=360.0,
        description="boom",
    )

    b = NavFileBuilder()
    # add() returns the builder, so calls chain.
    assert b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0)) is b
    b.add(incline_channel).add(accel_channel)

    channels = _write_and_read(b).channels
    assert len(channels) == 2

    # Channels sort by name: accel (vector) then incline (scalar).
    accel, incline = channels
    assert accel == accel_channel  # whole-value round-trip
    assert accel.is_vector
    assert accel.components == ["x", "y", "z"]
    assert accel.period_deg is None

    assert incline == incline_channel
    assert not incline.is_vector
    assert incline.components == []
    incline_unit = incline.unit
    assert incline_unit is not None
    assert incline_unit.label == "deg"
    assert not incline_unit.is_custom
    assert incline.period_deg == 360.0
    assert incline.description == "boom"
    assert incline.values == [1.5, 2.0]
    assert incline.times == [T0, T1]


def test_bare_channel_has_no_optional_fields() -> None:
    b = NavFileBuilder()
    b.add(Channel("temp", [T0], [20.0]))
    channel = _write_and_read(b).channels[0]
    assert channel.name == "temp"
    assert channel.unit is None
    assert channel.description is None
    assert channel.period_deg is None
    assert channel.components == []


def test_channel_boot_readings_survive_a_write_and_a_read_back() -> None:
    readings: list[int | None] = [0, 1_000_001]
    channel = Channel("incline", [T0, T1], [1.5, 2.0], boot_times=readings)
    assert channel.boot_times == readings

    builder = NavFileBuilder()
    builder.add(channel)
    loaded = _write_and_read(builder).channels[0]
    assert loaded.boot_times == readings
    assert loaded == channel


def test_a_vector_channel_keeps_the_sample_without_a_reading() -> None:
    channel = Channel(
        "accel",
        [T0, T1],
        [0.1, 0.2, 0.98, -0.1, 0.3, 1.02],
        components=["x", "y", "z"],
        boot_times=[7, None],
    )

    builder = NavFileBuilder()
    builder.add(channel)
    loaded = _write_and_read(builder).channels[0]
    assert loaded.boot_times == [7, None]
    assert loaded == channel


def test_a_channel_without_readings_reads_back_without_any() -> None:
    builder = NavFileBuilder()
    builder.add(Channel("temp", [T0, T1], [20.0, 21.0]))
    loaded = _write_and_read(builder).channels[0]
    assert loaded.boot_times == [None, None]


def test_a_boot_reading_count_that_differs_from_the_sample_count_raises() -> None:
    with pytest.raises(
        ValueError,
        match=r'^channel "incline": expected 2 boot readings but got 3$',
    ):
        Channel("incline", [T0, T1], [1.5, 2.0], boot_times=[1, 2, 3])


@pytest.mark.parametrize(
    ("reading", "expected_error"),
    [
        (-1, OverflowError),
        (2**64 - 1, ValueError),
        (2**64, OverflowError),
    ],
)
def test_a_boot_reading_outside_the_representable_range_raises(
    reading: int, expected_error: type[Exception]
) -> None:
    with pytest.raises(expected_error):
        Channel("incline", [T0], [1.5], boot_times=[reading])


def test_malformed_channel_raises() -> None:
    with pytest.raises(ValueError):  # a name that is not a lowercase identifier
        Channel("Bad Name", [T0], [1.0])
    with pytest.raises(ValueError):  # values not times * columns long
        Channel("accel", [T0], [1.0, 2.0])
    with pytest.raises(ValueError):  # a duplicate component label
        Channel("accel", [T0], [1.0, 2.0], components=["x", "x"])
    with pytest.raises(ValueError):
        Channel("accel", [T0], [1.0], unit="gm")


def test_a_channel_description_with_a_nul_byte_raises() -> None:
    with pytest.raises(
        ValueError,
        match='^channel "speed": the description has a nul byte at offset 6$',
    ):
        Channel("speed", [T0], [1.0], description="before\0after")


def test_custom_channel_unit_is_an_explicit_escape_hatch() -> None:
    rpm = ChannelUnit.custom("rpm")
    channel = Channel("shaft_speed", [T0], [1200.0], unit=rpm)
    unit = channel.unit
    assert unit is not None
    assert unit.label == "rpm"
    assert unit.is_custom
    assert unit == rpm
    assert hash(unit) == hash(rpm)


def test_recognized_unit_constants_are_first_class_values() -> None:
    channel = Channel("accel", [T0], [980.0], unit=Unit.MG)
    unit = channel.unit
    assert unit is not None
    assert unit == ChannelUnit.recognized("mg")
    assert unit.label == Unit.MG.label


def test_generated_recognized_unit_catalog_is_complete() -> None:
    units = {
        value.label
        for name in dir(Unit)
        if name.isupper() and isinstance((value := getattr(Unit, name)), Unit)
    }
    assert units == {
        "%",
        "cm",
        "cm/s",
        "cm/s2",
        "deg",
        "g",
        "h",
        "km",
        "km/h",
        "km/h/s",
        "kn",
        "m",
        "m/s",
        "m/s2",
        "mg",
        "min",
        "mm",
        "mm/s",
        "mm/s2",
        "ms",
        "nm",
        "ns",
        "per h",
        "per min",
        "per s",
        "s",
        "ug",
        "um",
        "us",
    }


def test_long_custom_unit_round_trips_losslessly() -> None:
    label = "x" * 159
    builder = NavFileBuilder()
    builder.add(Channel("quality", [T0], [1.0], unit=ChannelUnit.custom(label)))
    unit = _write_and_read(builder).channels[0].unit
    assert unit is not None
    assert unit.label == label
    assert unit.is_custom


def test_duplicate_channel_name_raises_at_finish() -> None:
    b = NavFileBuilder()
    b.add(Channel("accel", [T0], [1.0]))
    b.add(Channel("accel", [T0], [2.0]))
    with pytest.raises(ValueError):
        b.finish()
