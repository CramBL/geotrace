"""Python bindings for geotrace-sdk - read and write .gtd navigation data files.

Quick start - writing a track::

    from datetime import datetime, timezone
    from geotrace_sdk import NavFileBuilder, NavFix

    builder = NavFileBuilder()
    builder.add(NavFix(
        lat=51.5074,
        lon=-0.1278,
        gps_time=datetime(2024, 1, 15, 9, 0, 0, tzinfo=timezone.utc),
        heading=90.0,
    ))
    nav_file = builder.finish()
    nav_file.write_to_file("track.gtd")

Quick start - reading a file::

    from geotrace_sdk import NavFile

    nav_file = NavFile.open("track.gtd")
    for point in nav_file.points:
        print(point.lat, point.lon, point.gps_time)

Reading one field of every fix::

    lons = nav_file.points.longitudes()
    lats = nav_file.points.latitudes()
"""

from importlib.metadata import PackageNotFoundError
from importlib.metadata import version as _dist_version

from geotrace_sdk._geotrace_sdk import (
    Annotation,
    BundledLog,
    BundledLogSequence,
    Channel,
    ChannelSequence,
    ChannelUnit,
    EventMarker,
    EventMarkerPoint,
    EventMarkerPointSequence,
    EventMarkerStyle,
    EventMarkerStyleSequence,
    EventTime,
    Marker,
    MarkerSequence,
    Meta,
    NavFile,
    NavFileBuilder,
    NavFix,
    NavPoint,
    NavPointSequence,
    Satellite,
    SatelliteIdentity,
    SatelliteObservation,
    SatelliteObservationReport,
    SatelliteReport,
    SatelliteScope,
    SatelliteUsage,
    SatelliteUsageReport,
    Unit,
    constellation_from_name,
    kmh_from_mps,
    knots_from_mps,
    marker_icon_from_name,
    mps_from_kmh,
    mps_from_knots,
    snr_is_no_data_sentinel,
)
from geotrace_sdk._geotrace_sdk import (
    _rust_sdk_enum_members as _rust_sdk_enum_members,
)
from geotrace_sdk.enums import (
    Constellation,
    MarkerIcon,
    PositionProvenance,
    SatelliteCoverage,
    SatelliteMembership,
    SolutionDimension,
    SolutionMethod,
    SolutionState,
    TravelMode,
)
from geotrace_sdk.event_kind import event_kind

try:
    __version__ = _dist_version("geotrace-sdk")
except PackageNotFoundError:  # running from a source tree, not an installed dist
    __version__ = "0.0.0+unknown"

__all__ = [
    "__version__",
    "Annotation",
    "BundledLog",
    "BundledLogSequence",
    "Channel",
    "ChannelSequence",
    "ChannelUnit",
    "Constellation",
    "EventMarker",
    "EventMarkerPoint",
    "EventMarkerPointSequence",
    "EventMarkerStyle",
    "EventMarkerStyleSequence",
    "EventTime",
    "Marker",
    "MarkerIcon",
    "MarkerSequence",
    "Meta",
    "NavFile",
    "NavFileBuilder",
    "NavFix",
    "NavPoint",
    "NavPointSequence",
    "Satellite",
    "SatelliteReport",
    "SatelliteIdentity",
    "SatelliteScope",
    "SatelliteUsage",
    "SatelliteObservation",
    "SatelliteUsageReport",
    "SatelliteObservationReport",
    "SolutionState",
    "SolutionMethod",
    "SolutionDimension",
    "PositionProvenance",
    "SatelliteMembership",
    "SatelliteCoverage",
    "TravelMode",
    "Unit",
    "constellation_from_name",
    "event_kind",
    "kmh_from_mps",
    "knots_from_mps",
    "marker_icon_from_name",
    "mps_from_kmh",
    "mps_from_knots",
    "snr_is_no_data_sentinel",
]
