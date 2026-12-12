#!/usr/bin/env python3
"""Gold dataset reference example for the GeoTrace Python SDK.

Reads the CSV fixtures in ``tests/fixtures/gold_dataset/`` (the cross-SDK
reference data, mirrored by the Rust/C/C++ ``gold_dataset`` examples), builds a
``.gtd`` file, writes it as ``gold_py.gtd``, and verifies the round-trip.

Run it from anywhere - the repository root is located relative to this file.
"""

from __future__ import annotations

import csv
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from pathlib import Path

from geotrace_sdk import (
    Annotation,
    Channel,
    Constellation,
    EventMarker,
    EventMarkerStyle,
    EventTime,
    MarkerIcon,
    Meta,
    NavFileBuilder,
    NavFix,
    PositionProvenance,
    Satellite,
    SatelliteCoverage,
    SatelliteIdentity,
    SatelliteMembership,
    SatelliteObservation,
    SatelliteObservationReport,
    SatelliteReport,
    SatelliteScope,
    SatelliteUsage,
    SatelliteUsageReport,
    SolutionDimension,
    SolutionMethod,
    SolutionState,
    TravelMode,
    constellation_from_name,
    marker_icon_from_name,
    mps_from_kmh,
    mps_from_knots,
)

# (`gps_time`, `sys_time`) raw CSV strings -> satellites captured at that instant.
SatKey = tuple[str, str]


def _find_repo_root() -> Path:
    """Walk up from this file until a directory holding the gold fixtures."""
    for parent in Path(__file__).resolve().parents:
        if (parent / "tests" / "fixtures" / "gold_dataset").is_dir():
            return parent
    msg = "could not locate tests/fixtures/gold_dataset above this file"
    raise FileNotFoundError(msg)


def _parse_ts(value: str) -> datetime | None:
    return datetime.fromisoformat(value) if value else None


def _opt_float(value: str) -> float | None:
    return float(value) if value else None


def _rows(path: Path) -> list[list[str]]:
    """Return the data rows of a CSV file (header skipped), fields stripped."""
    # The fixtures contain UTF-8 (emoji in meta.csv), so be explicit to stop Windows
    # falling back to its cp1252 locale default and failing to decode them.
    with path.open(newline="", encoding="utf-8") as handle:
        rows = [[cell.strip() for cell in row] for row in csv.reader(handle)]
    return [row for row in rows[1:] if row and any(row)]


def _load_meta(base: Path) -> Meta:
    cols = _rows(base / "meta.csv")[0]
    return Meta(
        title=cols[0],
        device=cols[1],
        notes=cols[2],
        identity=cols[3],
        travel_mode=cols[4],
    )


def _load_event_styles(builder: NavFileBuilder, base: Path) -> None:
    for cols in _rows(base / "event_styles.csv"):
        builder.add_event_marker_style(
            EventMarkerStyle(
                cols[0],
                # An empty icon cell leaves the icon to the application.
                icon=marker_icon_from_name(cols[1]) if cols[1] else None,
                color=cols[2] or None,
            )
        )


def _load_satellites(base: Path) -> dict[SatKey, list[Satellite]]:
    reports: dict[SatKey, list[Satellite]] = {}
    for cols in _rows(base / "satellites.csv"):
        sat = Satellite(
            constellation_from_name(cols[2]),
            int(cols[3]),
            in_fix=cols[4] == "true",
            elevation=_opt_float(cols[5]),
            azimuth=_opt_float(cols[6]),
            snr=_opt_float(cols[7]),
        )
        reports.setdefault((cols[0], cols[1]), []).append(sat)
    return reports


def _speed_mps(cols: list[str]) -> float | None:
    """Return the m/s of a fix row's ``speed_kmh`` or ``speed_knots`` column."""
    speed_kmh = _opt_float(cols[6])
    speed_knots = _opt_float(cols[8])
    if speed_kmh is not None and speed_knots is not None:
        msg = f"fixes.csv row {cols} has a speed in both speed_kmh and speed_knots"
        raise ValueError(msg)
    if speed_kmh is not None:
        return mps_from_kmh(speed_kmh)
    if speed_knots is not None:
        return mps_from_knots(speed_knots)
    return None


def _load_fixes(
    builder: NavFileBuilder,
    base: Path,
    satellites: dict[SatKey, list[Satellite]],
) -> None:
    for cols in _rows(base / "fixes.csv"):
        gps_time = _parse_ts(cols[1])
        sys_time = _parse_ts(cols[2])
        builder.add(
            NavFix(
                lat=float(cols[3]),
                lon=float(cols[4]),
                gps_time=gps_time,
                sys_time=sys_time,
                heading=_opt_float(cols[5]),
                speed_mps=_speed_mps(cols),
                eph_m=_opt_float(cols[7]),
            )
        )

        tracked = satellites.pop((cols[1], cols[2]), None)
        if tracked:
            builder.add(SatelliteReport(tracked, gps_time=gps_time, sys_time=sys_time))

    # Reports at a time no fix row holds. The builder gives each one a ghost fix.
    for (gps_col, sys_col), tracked in satellites.items():
        builder.add(
            SatelliteReport(
                tracked, gps_time=_parse_ts(gps_col), sys_time=_parse_ts(sys_col)
            )
        )


def _load_markers(builder: NavFileBuilder, base: Path) -> None:
    for cols in _rows(base / "markers.csv"):
        time = _parse_ts(cols[0])
        if time is None:
            continue
        builder.add(
            Annotation(
                time=time, label=cols[1] or None, icon=marker_icon_from_name(cols[2])
            )
        )


def _load_events(builder: NavFileBuilder, base: Path) -> None:
    for cols in _rows(base / "events.csv"):
        time = _parse_ts(cols[0])
        if time is None:
            continue
        builder.add(EventMarker(cols[1], EventTime(time), annotation=cols[2] or None))


@dataclass
class _ChannelAcc:
    """Accumulates one channel's metadata and samples across its CSV rows."""

    unit: str | None
    period_deg: float | None
    description: str | None
    components: list[str] | None
    times: list[datetime] = field(default_factory=list)
    values: list[float] = field(default_factory=list)


def _load_channels(builder: NavFileBuilder, base: Path) -> None:
    accumulators: dict[str, _ChannelAcc] = {}
    order: list[str] = []
    for cols in _rows(base / "channels.csv"):
        # cols: `name`, `unit`, `period_deg`, `description`, `components`,
        # `time`, `values`
        if len(cols) < 7:
            continue
        name = cols[0]
        acc = accumulators.get(name)
        if acc is None:
            acc = _ChannelAcc(
                unit=cols[1] or None,
                period_deg=float(cols[2]) if cols[2] else None,
                description=cols[3] or None,
                components=cols[4].split(";") if cols[4] else None,
            )
            accumulators[name] = acc
            order.append(name)
        time = _parse_ts(cols[5])
        if time is None:
            raise ValueError("channels.csv: invalid timestamp")
        acc.times.append(time)
        acc.values.extend(float(v) for v in cols[6].split(";"))

    for name in order:
        acc = accumulators[name]
        builder.add(
            Channel(
                name,
                acc.times,
                acc.values,
                unit=acc.unit,
                period_deg=acc.period_deg,
                description=acc.description,
                components=acc.components,
            )
        )


def _verify(path: Path) -> None:
    from geotrace_sdk import NavFile

    file = NavFile.open(path)

    meta = file.meta
    assert meta.title is not None and "Gold Dataset 🏆" in meta.title
    assert meta.device is not None and "Synthetic Generator 🧬" in meta.device
    assert meta.notes is not None and "🛰️" in meta.notes
    assert meta.travel_mode == TravelMode.BICYCLE

    points = file.points
    assert len(points) == 209, f"expected 209 nav points, got {len(points)}"

    antimeridian = [p for p in points if p.lon > 179.9 or p.lon < -179.9]
    assert len(antimeridian) == 10, f"antimeridian points: {len(antimeridian)}"

    stationary = [p for p in points if abs(p.lat - (-10.0)) < 1e-6]
    assert len(stationary) == 20, f"stationary points: {len(stationary)}"
    assert all(p.speed_mps == 0.0 for p in stationary)

    markers = file.markers
    assert len(markers) == 16, f"expected 16 markers, got {len(markers)}"
    assert markers[0].label == "File Boundary Start"
    assert markers[0].icon == MarkerIcon.CHECK

    events = file.event_markers
    assert len(events) == 7, f"expected 7 event markers, got {len(events)}"

    styles = {s.variant_path: s for s in file.event_marker_styles}
    assert styles["style/custom-icon"].icon == MarkerIcon.LIGHTNING
    assert styles["style/custom-color"].color == "#FF00FF"

    channels = {c.name: c for c in file.channels}
    assert len(channels) == 2, f"expected 2 channels, got {len(channels)}"
    assert channels["accel"].is_vector
    assert channels["accel"].components == ["x", "y", "z"]
    assert channels["heading_raw"].period_deg == 360.0


def _write_navigation_evidence(base: Path) -> None:
    start = datetime(2025, 1, 1, tzinfo=UTC)
    builder = NavFileBuilder()
    for second, latitude, state, count, provenance in [
        (0, 55.0, SolutionState.FIX, 8, PositionProvenance.SOURCE_PROVIDED),
        (1, 55.5, None, None, None),
        (2, 55.1, SolutionState.UNKNOWN, 0, PositionProvenance.SOURCE_PROVIDED),
        (3, 55.2, SolutionState.NO_FIX, 12, PositionProvenance.SDK_SYNTHESIZED),
    ]:
        gps = start + timedelta(seconds=second)
        builder.add(
            NavFix(
                latitude,
                12.0 + second * 0.1,
                gps_time=gps,
                sys_time=gps + timedelta(seconds=10),
                state=state,
                used_count=count,
                hdop=0.9,
                vdop=1.2,
                pdop=1.5,
                method=SolutionMethod.RTK_FIXED,
                dimension=SolutionDimension.THREE_D,
                position_provenance=provenance,
            )
        )
    first = SatelliteIdentity(Constellation.GPS, 1)
    builder.add(
        SatelliteUsageReport(
            [
                SatelliteUsage(first, SatelliteMembership.UNUSED),
                SatelliteUsage(first, SatelliteMembership.USED),
                SatelliteUsage(
                    SatelliteIdentity(Constellation.GPS, 2), SatelliteMembership.UNKNOWN
                ),
            ],
            gps_time=start + timedelta(seconds=0.4),
            scope=SatelliteScope.global_(),
            coverage=SatelliteCoverage.PARTIAL,
            reported_count=8,
        )
    )
    builder.add(
        SatelliteObservationReport(
            [SatelliteObservation(first, azimuth=90, snr=0)],
            sys_time=start + timedelta(seconds=10.4),
            scope=SatelliteScope.global_(),
            coverage=SatelliteCoverage.PARTIAL,
        )
    )
    builder.add(
        SatelliteObservationReport(
            [],
            gps_time=start + timedelta(seconds=2.4),
            scope=SatelliteScope.constellations([Constellation.GPS]),
            coverage=SatelliteCoverage.COMPLETE,
            reported_count=0,
        )
    )
    builder.add(
        SatelliteUsageReport(
            [],
            gps_time=start + timedelta(seconds=4.5),
            scope=SatelliteScope.global_(),
            coverage=SatelliteCoverage.COMPLETE,
            reported_count=0,
        )
    )
    builder.add(
        SatelliteObservationReport(
            [],
            sys_time=start + timedelta(seconds=14.5),
            scope=SatelliteScope.global_(),
            coverage=SatelliteCoverage.PARTIAL,
        )
    )
    builder.add(
        SatelliteUsageReport(
            [],
            gps_time=start + timedelta(seconds=3),
            scope=SatelliteScope.constellations(list(Constellation)),
            coverage=SatelliteCoverage.PARTIAL,
            reported_count=2**32 - 1,
        )
    )
    builder.finish().write_to_file(base / "navigation_evidence_py.gtd")

    polling = NavFileBuilder()
    for second in [0, 10]:
        polling.add(
            NavFix(
                0,
                second,
                sys_time=start + timedelta(seconds=second),
                state=SolutionState.FIX,
                used_count=8,
                hdop=0.9,
            )
        )
    time = start + timedelta(seconds=2)
    polling.add(
        SatelliteUsageReport(
            [],
            sys_time=time,
            scope=SatelliteScope.global_(),
            coverage=SatelliteCoverage.PARTIAL,
            reported_count=8,
        )
    )
    polling.add(
        SatelliteObservationReport(
            [],
            sys_time=time,
            scope=SatelliteScope.global_(),
            coverage=SatelliteCoverage.PARTIAL,
            reported_count=12,
        )
    )
    polling.finish().write_to_file(base / "host_clock_py.gtd")


def main() -> None:
    base = _find_repo_root() / "tests" / "fixtures" / "gold_dataset"

    builder = NavFileBuilder().with_meta(_load_meta(base))
    _load_event_styles(builder, base)
    _load_fixes(builder, base, _load_satellites(base))
    _load_markers(builder, base)
    _load_events(builder, base)
    _load_channels(builder, base)

    nav_file = builder.finish()

    out = base / "gold_py.gtd"
    nav_file.write_to_file(out)

    print(f"Gold dataset generated successfully: {out}")
    print(f"  Nav points:    {len(nav_file.points)}")
    print(f"  Markers:       {len(nav_file.markers)}")
    print(f"  Event markers: {len(nav_file.event_markers)}")
    print(f"  Channels:      {len(nav_file.channels)}")

    print("Verifying round-trip integrity...")
    _verify(out)
    _write_navigation_evidence(base)
    print("Verified!")


if __name__ == "__main__":
    main()
