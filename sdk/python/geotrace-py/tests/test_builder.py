"""Tests for NavFileBuilder and the data-model types."""

from __future__ import annotations

import logging
import struct
from collections.abc import Callable
from datetime import UTC, datetime, timedelta, timezone

import pytest
from geotrace_sdk import (
    Annotation,
    Constellation,
    EventMarker,
    EventTime,
    MarkerIcon,
    Meta,
    NavFileBuilder,
    NavFix,
    Satellite,
    SatelliteReport,
    TravelMode,
)

T0 = datetime(2024, 6, 1, 9, 0, 0, tzinfo=UTC)
T1 = datetime(2024, 6, 1, 9, 1, 0, tzinfo=UTC)
T2 = datetime(2024, 6, 1, 9, 2, 0, tzinfo=UTC)


def test_nav_fix_required_fields() -> None:
    fix = NavFix(lat=51.5074, lon=-0.1278, gps_time=T0)
    assert abs(fix.lat - 51.5074) < 1e-9
    assert abs(fix.lon - (-0.1278)) < 1e-9
    assert fix.gps_time is not None
    assert fix.heading is None
    assert fix.speed_mps is None
    assert fix.eph_m is None


def test_nav_fix_all_fields() -> None:
    fix = NavFix(
        lat=48.8566,
        lon=2.3522,
        gps_time=T0,
        sys_time=T0,
        heading=270.0,
        speed_mps=13.9,
        eph_m=1.5,
    )
    assert fix.heading is not None
    assert abs(fix.heading - 270.0) < 1e-9
    assert fix.speed_mps is not None
    assert abs(fix.speed_mps - 13.9) < 1e-6
    assert fix.eph_m is not None
    assert abs(fix.eph_m - 1.5) < 1e-9


def test_nav_fix_without_a_timestamp_is_rejected() -> None:
    with pytest.raises(ValueError, match="provide gps_time or sys_time"):
        NavFix(lat=51.5074, lon=-0.1278)


def test_nav_fix_with_only_a_host_timestamp() -> None:
    fix = NavFix(lat=51.5074, lon=-0.1278, sys_time=T0)
    assert fix.gps_time is None
    assert fix.sys_time == T0


def test_nav_fix_repr() -> None:
    fix = NavFix(lat=51.5, lon=-0.1, gps_time=T0)
    r = repr(fix)
    assert "NavFix" in r
    assert "51.5" in r


def test_nav_fix_eq() -> None:
    fix_a = NavFix(
        lat=51.5,
        lon=-0.1,
        gps_time=T0,
        heading=90.0,
        speed_mps=5.0,
        eph_m=2.0,
    )
    fix_b = NavFix(
        lat=51.5,
        lon=-0.1,
        gps_time=T0,
        heading=90.0,
        speed_mps=5.0,
        eph_m=2.0,
    )
    fix_c = NavFix(lat=51.5, lon=-0.2, gps_time=T0)
    assert fix_a == fix_b
    assert fix_a != fix_c


def test_satellite_minimal() -> None:
    sat = Satellite(Constellation.GPS, 12)
    assert sat.constellation == Constellation.GPS
    assert sat.prn == 12
    assert not sat.in_fix
    assert sat.elevation is None
    assert sat.snr is None


def test_satellite_all_fields() -> None:
    sat = Satellite(
        Constellation.GALILEO, 5, in_fix=True, elevation=45.0, azimuth=90.0, snr=35.5
    )
    assert sat.in_fix
    assert sat.elevation is not None
    assert abs(sat.elevation - 45.0) < 1e-4
    assert sat.azimuth is not None
    assert abs(sat.azimuth - 90.0) < 1e-4
    assert sat.snr is not None
    assert abs(sat.snr - 35.5) < 1e-4


def test_satellite_metrics_are_stored_as_32_bit_floats() -> None:
    sat = Satellite(Constellation.GPS, 12, snr=38.123456789)
    assert sat.snr == struct.unpack("f", struct.pack("f", 38.123456789))[0]


def test_satellite_eq() -> None:
    sat_a = Satellite(Constellation.GPS, 3, in_fix=True, snr=40.0)
    sat_b = Satellite(Constellation.GPS, 3, in_fix=True, snr=40.0)
    sat_c = Satellite(Constellation.GPS, 4, in_fix=True, snr=40.0)
    assert sat_a == sat_b
    assert sat_a != sat_c


def test_satellite_report() -> None:
    sats = [
        Satellite(Constellation.GPS, 1, in_fix=True, snr=40.0),
        Satellite(Constellation.GLONASS, 7),
    ]
    report = SatelliteReport(sats, gps_time=T0)
    assert len(report.tracked) == 2
    assert report.tracked[0].prn == 1
    assert report.gps_time is not None


def test_satellite_report_eq() -> None:
    sats = [Satellite(Constellation.GPS, 1, in_fix=True, snr=40.0)]
    rep_a = SatelliteReport(sats, gps_time=T0)
    rep_b = SatelliteReport(sats, gps_time=T0)
    rep_c = SatelliteReport(sats, gps_time=T1)
    assert rep_a == rep_b
    assert rep_a != rep_c


def test_annotation_minimal() -> None:
    ann = Annotation(T0)
    assert ann.time.tzinfo is not None
    assert ann.label is None
    assert ann.icon == MarkerIcon.PIN


def test_annotation_all_fields() -> None:
    ann = Annotation(T0, label="Checkpoint", icon=MarkerIcon.CHECK)
    assert ann.label == "Checkpoint"
    assert ann.icon == MarkerIcon.CHECK


def test_annotation_label_past_the_field_capacity_raises() -> None:
    with pytest.raises(ValueError, match="markers/label"):
        Annotation(T0, label="l" * 256)


def test_annotation_eq() -> None:
    ann_a = Annotation(T0, label="Stop", icon=MarkerIcon.PIN)
    ann_b = Annotation(T0, label="Stop", icon=MarkerIcon.PIN)
    ann_c = Annotation(T0, label="Go")
    assert ann_a == ann_b
    assert ann_a != ann_c


def test_meta_empty() -> None:
    meta = Meta()
    assert meta.title is None
    assert meta.device is None
    assert meta.notes is None


def test_meta_full() -> None:
    meta = Meta(title="My Track", device="u-blox 9", notes="Test run")
    assert meta.title == "My Track"
    assert meta.device == "u-blox 9"
    assert meta.notes == "Test run"


def test_meta_eq() -> None:
    meta_a = Meta(title="Track", device="GPS-1")
    meta_b = Meta(title="Track", device="GPS-1")
    meta_c = Meta(title="Other")
    assert meta_a == meta_b
    assert meta_a != meta_c


def test_meta_travel_mode_enum() -> None:
    meta = Meta(travel_mode=TravelMode.BICYCLE)
    assert meta.travel_mode == TravelMode.BICYCLE


def test_meta_travel_mode_wire_name() -> None:
    meta = Meta(travel_mode="car")
    assert meta.travel_mode == TravelMode.CAR


def test_meta_travel_mode_unknown_preserved_as_str() -> None:
    meta = Meta(travel_mode="hovercraft")
    assert meta.travel_mode == "hovercraft"


def test_meta_travel_mode_absent() -> None:
    assert Meta().travel_mode is None


def test_meta_travel_mode_affects_eq() -> None:
    assert Meta(travel_mode=TravelMode.CAR) == Meta(travel_mode="car")
    assert Meta(travel_mode=TravelMode.CAR) != Meta(travel_mode=TravelMode.RAIL)
    assert Meta(travel_mode=TravelMode.CAR) != Meta()


@pytest.mark.parametrize(
    ("field", "field_name"),
    [
        ("title", "title"),
        ("device", "device"),
        ("notes", "notes"),
        ("identity", "identity"),
        ("travel_mode", "travel mode"),
    ],
)
def test_meta_with_a_nul_byte_raises(field: str, field_name: str) -> None:
    with pytest.raises(
        ValueError, match=f"^the {field_name} value has a nul byte at offset 6$"
    ):
        Meta(**{field: "before\0after"})


def _three_point_builder() -> NavFileBuilder:
    b = NavFileBuilder()
    for i, (lat, lon) in enumerate([(51.5, -0.1), (51.51, -0.11), (51.52, -0.12)]):
        b.add(
            NavFix(lat=lat, lon=lon, gps_time=datetime(2024, 1, 1, 0, i, 0, tzinfo=UTC))
        )
    return b


def test_builder_produces_nav_file() -> None:
    b = _three_point_builder()
    f = b.finish()
    assert len(f.points) == 3


def test_builder_with_meta() -> None:
    b = NavFileBuilder()
    b.with_meta(Meta(title="Test track"))
    for i, (lat, lon) in enumerate([(51.5, -0.1), (51.51, -0.11), (51.52, -0.12)]):
        b.add(
            NavFix(lat=lat, lon=lon, gps_time=datetime(2024, 1, 1, 0, i, 0, tzinfo=UTC))
        )
    f = b.finish()
    assert len(f.points) == 3


def test_builder_chaining() -> None:
    f = (
        NavFileBuilder()
        .with_title("Chained")
        .add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
        .add(NavFix(lat=51.51, lon=-0.11, gps_time=T1))
        .finish()
    )
    assert len(f.points) == 2
    assert f.meta.title == "Chained"


def test_builder_with_title_device_notes() -> None:
    f = (
        NavFileBuilder()
        .with_title("My Track")
        .with_device("GPS-1")
        .with_notes("test run")
        .add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
        .finish()
    )
    assert f.meta.title == "My Track"
    assert f.meta.device == "GPS-1"
    assert f.meta.notes == "test run"


def test_builder_with_title_only() -> None:
    f = (
        NavFileBuilder()
        .with_title("Solo title")
        .add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
        .finish()
    )
    assert f.meta.title == "Solo title"
    assert f.meta.device is None
    assert f.meta.notes is None


@pytest.mark.parametrize(
    ("set_value", "field"),
    [
        (NavFileBuilder.with_title, "title"),
        (NavFileBuilder.with_device, "device"),
        (NavFileBuilder.with_notes, "notes"),
    ],
)
def test_a_builder_setter_with_a_nul_byte_raises_and_leaves_the_builder_usable(
    set_value: Callable[[NavFileBuilder, str], NavFileBuilder], field: str
) -> None:
    builder = NavFileBuilder()
    with pytest.raises(
        ValueError, match=f"^the {field} value has a nul byte at offset 6$"
    ):
        set_value(builder, "before\0after")

    nav_file = builder.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0)).finish()
    assert getattr(nav_file.meta, field) is None


def test_builder_with_satellite_reports() -> None:
    b = NavFileBuilder()
    b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    b.add(
        SatelliteReport(
            [Satellite(Constellation.GPS, 3, in_fix=True, snr=38.0)],
            gps_time=T0,
        )
    )
    f = b.finish()
    assert len(f.points) == 1
    assert f.points[0].satellites is not None


def test_satellite_report_without_a_timestamp_is_rejected() -> None:
    with pytest.raises(ValueError, match="provide gps_time or sys_time"):
        SatelliteReport([Satellite(Constellation.GPS, 3, in_fix=True)])


def test_satellite_report_with_only_a_host_timestamp() -> None:
    report = SatelliteReport(
        [Satellite(Constellation.GPS, 3, in_fix=True)], sys_time=T0
    )
    assert report.gps_time is None
    assert report.sys_time == T0


def test_builder_warns_on_the_geotrace_sdk_logger_about_an_snr_sentinel(
    caplog: pytest.LogCaptureFixture,
) -> None:
    b = NavFileBuilder()
    b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    b.add(
        SatelliteReport(
            [Satellite(Constellation.GPS, 3, in_fix=True, snr=99.0)], gps_time=T0
        )
    )

    with caplog.at_level(logging.WARNING, logger="geotrace_sdk"):
        b.finish()

    assert [(r.name, r.levelname, r.getMessage()) for r in caplog.records] == [
        (
            "geotrace_sdk.builder",
            "WARNING",
            "1 satellite(s) with SNR ≈ 99 dB-Hz - common firmware sentinel for "
            "unavailable signal strength; omit the SNR field when no measurement "
            "is available",
        )
    ]


def test_a_log_level_lowered_after_the_first_record_applies(
    caplog: pytest.LogCaptureFixture,
) -> None:
    builder_warning_about_an_snr_sentinel = NavFileBuilder()
    builder_warning_about_an_snr_sentinel.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    builder_warning_about_an_snr_sentinel.add(
        SatelliteReport(
            [Satellite(Constellation.GPS, 3, in_fix=True, snr=99.0)], gps_time=T0
        )
    )
    builder_warning_about_an_snr_sentinel.finish()
    caplog.clear()

    builder_creating_a_ghost_fix = NavFileBuilder()
    builder_creating_a_ghost_fix.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    builder_creating_a_ghost_fix.add(
        SatelliteReport([Satellite(Constellation.GPS, 3, in_fix=True)], gps_time=T1)
    )
    with caplog.at_level(logging.DEBUG, logger="geotrace_sdk"):
        builder_creating_a_ghost_fix.finish()

    assert [r.levelname for r in caplog.records] == ["DEBUG"]


def test_builder_with_annotation() -> None:
    b = NavFileBuilder()
    b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    b.add(NavFix(lat=51.51, lon=-0.11, gps_time=T2))
    b.add(Annotation(T1, label="Middle point"))
    f = b.finish()
    assert len(f.markers) == 1
    assert f.markers[0].annotation.label == "Middle point"


def test_lenient_errors_clamps_an_annotation_outside_the_nav_fix_time_range() -> None:
    b = NavFileBuilder().with_lenient_errors()
    b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    b.add(NavFix(lat=51.51, lon=-0.11, gps_time=T1))
    b.add(Annotation(T2, label="After the last fix"))

    f = b.finish()

    assert len(f.markers) == 1
    assert f.markers[0].lat == pytest.approx(51.51)


def test_an_annotation_outside_the_nav_fix_time_range_fails_the_build() -> None:
    b = NavFileBuilder()
    b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    b.add(NavFix(lat=51.51, lon=-0.11, gps_time=T1))
    b.add(Annotation(T2, label="After the last fix"))

    with pytest.raises(ValueError, match="outside the nav fix time range"):
        b.finish()


def test_lenient_errors_clamps_an_event_marker_outside_the_nav_fix_time_range() -> None:
    b = NavFileBuilder().with_lenient_errors()
    b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    b.add(NavFix(lat=51.51, lon=-0.11, gps_time=T1))
    b.add(EventMarker("power/boot", EventTime(T2)))

    f = b.finish()

    assert len(f.event_markers) == 1
    assert f.event_markers[0].lat == pytest.approx(51.51)


def test_an_event_marker_outside_the_nav_fix_time_range_fails_the_build() -> None:
    b = NavFileBuilder()
    b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    b.add(NavFix(lat=51.51, lon=-0.11, gps_time=T1))
    b.add(EventMarker("power/boot", EventTime(T2)))

    with pytest.raises(ValueError, match="outside the nav fix time range"):
        b.finish()


def test_an_event_marker_without_a_nav_fix_fails_the_build() -> None:
    b = NavFileBuilder()
    b.add(EventMarker("power/boot", EventTime(T0)))

    with pytest.raises(ValueError, match=r"^1 event marker\(s\) have no nav fix"):
        b.finish()


def test_satellite_reports_without_a_nav_fix_fail_the_build() -> None:
    b = NavFileBuilder()
    b.add(SatelliteReport([Satellite(Constellation.GPS, 7, in_fix=False)], gps_time=T0))
    b.add(SatelliteReport([Satellite(Constellation.GPS, 7, in_fix=False)], gps_time=T1))

    with pytest.raises(
        ValueError,
        match=r"^2 satellite report\(s\) have no nav fix to take a position from: "
        r"at least one nav fix is required$",
    ):
        b.finish()


def test_a_satellite_window_wider_than_the_default_associates_a_late_report() -> None:
    report_time = T0 + timedelta(milliseconds=1500)

    with_the_default_window = NavFileBuilder()
    with_the_default_window.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    with_the_default_window.add(
        SatelliteReport(
            [Satellite(Constellation.GPS, 7, in_fix=True)], gps_time=report_time
        )
    )
    assert len(with_the_default_window.finish().points) == 2

    with_a_two_second_window = NavFileBuilder().with_satellite_window(
        timedelta(seconds=2)
    )
    with_a_two_second_window.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
    with_a_two_second_window.add(
        SatelliteReport(
            [Satellite(Constellation.GPS, 7, in_fix=True)], gps_time=report_time
        )
    )
    assert len(with_a_two_second_window.finish().points) == 1


@pytest.mark.parametrize(
    "window",
    [timedelta(seconds=-1), timedelta(microseconds=-1)],
)
def test_a_negative_satellite_window_is_rejected(window: timedelta) -> None:
    with pytest.raises(ValueError, match="zero or longer"):
        NavFileBuilder().with_satellite_window(window)


def test_aware_timestamps_preserve_microseconds_and_return_utc() -> None:
    offset_plus = timezone(timedelta(hours=5, minutes=30))
    offset_minus = timezone(timedelta(hours=-4))
    post_epoch = datetime(2024, 6, 1, 14, 30, 0, 123456, tzinfo=offset_plus)
    pre_epoch = datetime(1969, 12, 31, 19, 59, 59, 654321, tzinfo=offset_minus)

    nav_file = (
        NavFileBuilder()
        .add(NavFix(lat=51.5, lon=-0.1, gps_time=post_epoch))
        .add(NavFix(lat=51.6, lon=-0.2, gps_time=pre_epoch))
        .finish()
    )

    first = nav_file.points[0].gps_time
    second = nav_file.points[1].gps_time
    assert first == pre_epoch.astimezone(UTC)
    assert first is not None and first.tzinfo == UTC
    assert second == post_epoch.astimezone(UTC)
    assert second is not None and second.tzinfo == UTC


def test_a_builder_option_after_a_fix_raises() -> None:
    b = NavFileBuilder()
    b.add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))

    with pytest.raises(RuntimeError, match="with_lenient_errors"):
        b.with_lenient_errors()
    with pytest.raises(RuntimeError, match="with_satellite_window"):
        b.with_satellite_window(timedelta(seconds=2))


def test_builder_consumed_after_finish() -> None:
    b = _three_point_builder()
    b.finish()
    with pytest.raises(RuntimeError, match="consumed"):
        b.finish()


def test_builder_add_after_finish_raises() -> None:
    b = _three_point_builder()
    b.finish()
    with pytest.raises(RuntimeError, match="consumed"):
        b.add(NavFix(lat=0.0, lon=0.0, gps_time=T0))


def test_nav_file_meta() -> None:
    f = (
        NavFileBuilder()
        .with_title("Meta Test")
        .with_device("sensor-1")
        .add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
        .finish()
    )
    assert f.meta.title == "Meta Test"
    assert f.meta.device == "sensor-1"


def test_nav_file_to_bytes() -> None:
    f = NavFileBuilder().add(NavFix(lat=51.5, lon=-0.1, gps_time=T0)).finish()
    data = f.to_bytes()
    assert isinstance(data, bytes)
    assert len(data) > 0


def test_marker_convenience_accessors() -> None:
    f = (
        NavFileBuilder()
        .add(NavFix(lat=51.5, lon=-0.1, gps_time=T0))
        .add(NavFix(lat=51.52, lon=-0.12, gps_time=T2))
        .add(Annotation(T1, label="Waypoint", icon=MarkerIcon.PIN))
        .finish()
    )
    m = f.markers[0]
    assert m.label == "Waypoint"
    assert m.icon == MarkerIcon.PIN
    assert m.time is not None
    assert m.label == m.annotation.label
    assert m.icon == m.annotation.icon
