"""Type stubs for the geotrace-sdk Python package."""

from __future__ import annotations

from collections.abc import Iterator
from datetime import datetime, timedelta
from os import PathLike
from typing import Any, final, overload

from ._unit_catalog import UnitCatalog
from .enums import Constellation as Constellation
from .enums import MarkerIcon as MarkerIcon
from .enums import PositionProvenance as PositionProvenance
from .enums import SatelliteCoverage as SatelliteCoverage
from .enums import SatelliteMembership as SatelliteMembership
from .enums import SolutionDimension as SolutionDimension
from .enums import SolutionMethod as SolutionMethod
from .enums import SolutionState as SolutionState
from .enums import TravelMode as TravelMode

StrPath = str | bytes | PathLike[str]

__version__: str

def constellation_from_name(name: str) -> Constellation:
    """The :class:`Constellation` member named by ``name``, e.g. ``"beidou"``.

    Raises:
        ValueError: for a name outside the set.
    """
    ...

def marker_icon_from_name(name: str) -> MarkerIcon:
    """The :class:`MarkerIcon` member named by ``name``, e.g. ``"satellite_lost"``.

    Raises:
        ValueError: for a name outside the set.
    """
    ...

def mps_from_kmh(kmh: float) -> float:
    """Convert a speed in km/h to m/s, the unit :attr:`NavFix.speed_mps` takes.

    Every SDK converts ``kmh`` to the same float. ``kmh / 3.6`` differs from it
    in the last place for some values, 23.2 among them.
    """
    ...

def mps_from_knots(knots: float) -> float:
    """Convert a speed in knots to m/s, the unit :attr:`NavFix.speed_mps` takes.

    Every SDK converts ``knots`` to the same float.
    """
    ...

def kmh_from_mps(mps: float) -> float:
    """Convert a speed in m/s to km/h."""
    ...

def knots_from_mps(mps: float) -> float:
    """Convert a speed in m/s to knots."""
    ...

def snr_is_no_data_sentinel(snr: float) -> bool:
    """Whether ``snr`` is the SNR some receiver firmware sends when it has no
    measurement: 99 dB-Hz, within the tolerance the Rust SDK sets.

    The function rounds ``snr`` to a 32-bit float first, as :class:`Satellite`
    stores it.
    """
    ...

def _rust_sdk_enum_members() -> dict[str, list[tuple[str, int | str]]]:
    """The name and the ``.value`` of every ``geotrace_sdk.enums`` member the Rust SDK
    defines, keyed by class name, in the Rust SDK's variant order.
    """
    ...

@final
class Satellite:
    """One tracked satellite with optional signal metrics.

    ``elevation``, ``azimuth`` and ``snr`` are stored as 32-bit floats: a value
    read back can differ from the value written in its eighth significant digit.

    Args:
        constellation: GNSS constellation.
        prn: Satellite PRN number.
        in_fix: Whether this satellite is contributing to the current fix.
        elevation: Elevation above horizon in degrees, or ``None``.
        azimuth: Azimuth from true north in degrees, or ``None``.
        snr: Signal-to-noise ratio in dB-Hz, or ``None`` without a measurement.
            The builder writes a present value unchanged: pass ``None`` for a
            reading for which :func:`snr_is_no_data_sentinel` returns ``True``.
    """

    def __init__(
        self,
        constellation: Constellation,
        prn: int,
        *,
        in_fix: bool = False,
        elevation: float | None = None,
        azimuth: float | None = None,
        snr: float | None = None,
    ) -> None: ...
    @property
    def constellation(self) -> Constellation: ...
    @property
    def prn(self) -> int: ...
    @property
    def in_fix(self) -> bool: ...
    @property
    def elevation(self) -> float | None:
        """Elevation above horizon in degrees."""
        ...

    @property
    def azimuth(self) -> float | None:
        """Azimuth from true north in degrees."""
        ...

    @property
    def snr(self) -> float | None:
        """Signal-to-noise ratio in dB-Hz.

        The reader returns a stored value unchanged, which includes a reading for
        which :func:`snr_is_no_data_sentinel` returns ``True``.
        """
        ...

    @property
    def snr_is_no_data_sentinel(self) -> bool:
        """Whether :attr:`snr` holds a reading for which :func:`snr_is_no_data_sentinel`
        returns ``True``.
        """
        ...

    def __eq__(self, other: object) -> bool: ...

@final
class SatelliteReport:
    """A set of satellites tracked at a point in time.

    Raises ``ValueError`` when ``gps_time`` and ``sys_time`` are both ``None``.
    Both must be timezone-aware :class:`datetime.datetime` objects.

    Args:
        tracked: All satellites currently tracked.
        gps_time: GPS-domain timestamp, present when the receiver had an active fix.
        sys_time: System-clock timestamp at capture time.
    """

    def __init__(
        self,
        tracked: list[Satellite],
        *,
        gps_time: datetime | None = None,
        sys_time: datetime | None = None,
    ) -> None: ...
    @property
    def tracked(self) -> list[Satellite]: ...
    @property
    def gps_time(self) -> datetime | None:
        """GPS-domain timestamp (timezone-aware UTC), or ``None`` for a report
        constructed without one, or read from a file that stores none.
        """
        ...

    @property
    def sys_time(self) -> datetime | None:
        """System-clock timestamp at capture time (timezone-aware UTC), or
        ``None`` for a report constructed without one, or read from a file that
        stores none.
        """
        ...

    def __eq__(self, other: object) -> bool: ...

@final
class ChannelUnit:
    """A recognized channel unit or an explicit display-only custom unit.

    A recognized unit is one of the :class:`Unit` catalog entries: it has a
    physical quantity and a conversion factor, so a GeoTrace query compares it
    against unit literals. A custom unit is any other label, stored and shown
    verbatim with its values dimensionless in queries.

    A unit read back from a file is also a ``ChannelUnit``. ``is_custom`` is
    true for a label that is not a catalog unit, including a legacy label an
    older writer stored, which raises ``ValueError`` when written again.
    """

    @staticmethod
    def recognized(label: str) -> ChannelUnit:
        """Parse a catalog unit label, which queries convert and compare.

        Aliases resolve to the canonical spelling: ``"kph"`` is ``"km/h"``,
        ``"degrees"`` is ``"deg"``, ``"m/s²"`` is ``"m/s2"``. A label outside
        the catalog raises ``ValueError``: store it with :meth:`custom`.
        """
        ...

    @staticmethod
    def custom(label: str) -> ChannelUnit:
        """Construct a display-only unit treated as dimensionless in queries.

        The label is trimmed. ``ValueError`` is raised for an empty label, a
        label with a control character, or a label that spells a catalog unit:
        declare that one with :meth:`recognized`.
        """
        ...

    @property
    def label(self) -> str:
        """The canonical label as stored in the file."""
        ...

    @property
    def is_custom(self) -> bool:
        """True for a display-only custom label, false for a catalog unit."""
        ...
    def __str__(self) -> str: ...
    def __repr__(self) -> str: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

@final
class Unit(UnitCatalog):
    """A recognized, convertible channel unit.

    The catalog is exposed as class attributes named after the canonical
    spelling with ``/`` written as ``_PER_``: ``Unit.KM_PER_H`` is ``km/h``,
    ``Unit.M_PER_S2`` is ``m/s2``, ``Unit.PER_MIN`` is ``per min``. ``Unit.G``,
    ``Unit.MG`` and ``Unit.UG`` are standard gravity and its sub-scales.

    Pass one straight to :class:`Channel`, or ``Unit.MG.label`` for its
    spelling.
    """

    @property
    def label(self) -> str: ...
    def __str__(self) -> str: ...
    def __repr__(self) -> str: ...
    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

@final
class Channel:
    """A named scalar or vector sensor channel sampled at its own rate.

    Pass ``components`` for a vector channel (one column per component) or omit
    it for a scalar channel. ``values`` is row-major: ``len(times)`` rows of one
    column (scalar) or ``len(components)`` columns (vector). ``times`` must be
    timezone-aware :class:`datetime.datetime` objects.

    Args:
        name: Channel identifier (a lowercase identifier), referenced as ``@name``.
        times: Sample timestamps, one per row of ``values``.
        values: Row-major sample values.
        unit: A :class:`Unit` catalog entry, a recognized label such as
            ``"km/h"`` or ``"degrees"``, a :class:`ChannelUnit` from
            :meth:`ChannelUnit.custom` for a label outside the catalog, or
            ``None``.
        period_deg: Wrap period in degrees for an angular channel, or ``None``.
            A ``deg`` channel without a period holds an unbounded angle.
        description: Human description, or ``None``.
        components: Vector component labels, or ``None`` for a scalar channel.
        boot_times: Boot-clock readings, one per sample, each an integer number of
            microseconds from zero through ``2**64 - 2`` or ``None``, or ``None``
            for a channel without readings.

    Raises:
        ValueError: If the name or a component label is malformed, the unit is
            neither a catalog unit nor a ``ChannelUnit``, ``values`` is not
            ``len(times) * max(len(components), 1)`` long, the count of
            ``boot_times`` differs from ``len(times)``, a boot reading is the
            reserved ``2**64 - 1``, or the description has a nul byte.
        OverflowError: If a boot reading is outside the representable range.
    """

    def __init__(
        self,
        name: str,
        times: list[datetime],
        values: list[float],
        *,
        unit: str | Unit | ChannelUnit | None = None,
        period_deg: float | None = None,
        description: str | None = None,
        components: list[str] | None = None,
        boot_times: list[int | None] | None = None,
    ) -> None: ...
    @property
    def name(self) -> str: ...
    @property
    def unit(self) -> ChannelUnit | None: ...
    @property
    def period_deg(self) -> float | None: ...
    @property
    def description(self) -> str | None: ...
    @property
    def components(self) -> list[str]: ...
    @property
    def is_vector(self) -> bool: ...
    @property
    def times(self) -> list[datetime]: ...
    @property
    def values(self) -> list[float]: ...
    @property
    def boot_times(self) -> list[int | None]: ...
    def __eq__(self, other: object) -> bool: ...

@final
class BundledLog:
    """A validated raw-text log bundled inside a ``.gtd`` file under
    ``logs/<name>/text``.

    Constructors reject invalid names, invalid UTF-8, empty content, and logs
    whose head does not match a recognised timestamp format.

    Args:
        name: HDF5-safe log name stored under ``logs/<name>``. Must be
            non-empty, neither ``.`` nor ``..``, and contain no ``/`` or nul
            byte.
        text: Raw UTF-8 log text. The first ten non-empty lines must contain at
            least one recognised timestamp format (syslog, ISO 8601 with a
            space, or RFC 3339).

    Raises:
        ValueError: If ``name`` is invalid, ``text`` is empty, or ``text`` has
            no recognised timestamp format in its head.
    """

    def __init__(self, name: str, text: str) -> None: ...
    @staticmethod
    def from_utf8_bytes(name: str, data: bytes) -> BundledLog:
        """Create a validated bundled log from a log name and raw UTF-8 bytes.

        Raises:
            ValueError: If ``name`` is invalid, ``data`` is not valid UTF-8,
                the decoded text is empty, or the head has no recognised
                timestamp format.
        """
        ...

    @staticmethod
    def from_file(path: StrPath) -> BundledLog:
        """Read a raw-text log file from *path*, deriving the log name from its
        file name.

        Raises:
            OSError: If reading *path* fails.
            ValueError: If *path* has no valid UTF-8 file name, the file is not
                valid UTF-8, the file is empty, or its head has no recognised
                timestamp format.
        """
        ...

    @property
    def name(self) -> str:
        """The HDF5-safe log name stored under ``logs/<name>``."""
        ...

    @property
    def text(self) -> str:
        """The raw UTF-8 log text."""
        ...

    def __repr__(self) -> str: ...
    def __eq__(self, other: object) -> bool: ...

@final
class NavFix:
    """A single GPS/GNSS fix: position, optional heading, and optional speed.

    Raises ``ValueError`` when ``gps_time`` and ``sys_time`` are both ``None``.
    All :class:`datetime.datetime` arguments must be timezone-aware.
    The reserved ``boot_time_us=2**64 - 1`` raises ``ValueError``.
    Other out-of-range boot readings raise ``OverflowError``.

    The ranges below are data quality expectations, not parse rules.
    The SDK writes every value it is given, NaN included: a recorder that
    captured bad data must be able to write it.
    Optional floating-point fields, including dimensionless DOP, use NaN
    for absence on disk.
    A reported NaN in those fields reads back as ``None``.
    Omitted ``position_provenance`` defaults to source-provided.
    Explicit ``None`` means unreported.
    State, method, dimension and the source used count remain independent facts.
    Both coordinates may be ``None`` with an explicit state.
    Coordinate origin is then unreported.
    Equality treats two NaN coordinates as absent only with explicit state
    and unreported origin.
    Other NaN values retain ordinary inequality.

    Args:
        lat: Latitude in degrees, expected in [-90, 90].
        lon: Longitude in degrees, expected in [-180, 180].
        gps_time: GPS-receiver timestamp, or ``None`` when unreported.
        sys_time: System-clock timestamp recorded alongside this fix.
        boot_time_us: Integer microseconds from the producer's boot-clock origin,
            from zero through ``2**64 - 2``, or ``None`` when absent.
        heading: Compass heading in degrees, expected in [0, 360), or ``None``
            if unknown.
        speed_mps: Speed in m/s, expected to be non-negative, or ``None``.
        eph_m: Estimated horizontal accuracy radius in metres, expected to be
            non-negative, or ``None``.
    """

    def __init__(
        self,
        lat: float | None,
        lon: float | None,
        *,
        gps_time: datetime | None = None,
        sys_time: datetime | None = None,
        boot_time_us: int | None = None,
        heading: float | None = None,
        speed_mps: float | None = None,
        eph_m: float | None = None,
        state: SolutionState | None = None,
        method: SolutionMethod | None = None,
        dimension: SolutionDimension | None = None,
        used_count: int | None = None,
        hdop: float | None = None,
        vdop: float | None = None,
        pdop: float | None = None,
        position_provenance: PositionProvenance
        | None = PositionProvenance.SOURCE_PROVIDED,
    ) -> None:
        """Optional metadata records source facts independently of heading and
        recorded clocks.
        """
        ...
    @property
    def lat(self) -> float:
        """Latitude in degrees, expected in [-90, 90]."""
        ...

    @property
    def lon(self) -> float:
        """Longitude in degrees, expected in [-180, 180]."""
        ...

    @property
    def gps_time(self) -> datetime | None:
        """GPS-receiver timestamp (timezone-aware UTC), or ``None`` when unreported."""
        ...

    @property
    def sys_time(self) -> datetime | None:
        """System-clock timestamp (timezone-aware UTC), or ``None`` when the
        recorder did not supply one.
        """
        ...

    @property
    def boot_time_us(self) -> int | None:
        """Exact microseconds from the producer's boot-clock origin, or ``None``
        when absent.
        """
        ...

    @property
    def heading(self) -> float | None:
        """Compass heading in degrees, expected in [0, 360), or ``None``."""
        ...

    @property
    def speed_mps(self) -> float | None:
        """Speed in m/s, expected to be non-negative, or ``None``."""
        ...

    @property
    def eph_m(self) -> float | None:
        """Estimated horizontal accuracy radius in metres, expected to be
        non-negative, or ``None``.
        """
        ...

    @property
    def state(self) -> SolutionState | None:
        """Reported state, or ``None`` when unreported. Explicit
        ``SolutionState.UNKNOWN`` blocks fallback.
        """
        ...
    @property
    def method(self) -> SolutionMethod | None:
        """Reported solution method, independent of state, or ``None`` when
        unreported.
        """
        ...
    @property
    def dimension(self) -> SolutionDimension | None:
        """Reported solution dimension, independent of state, or ``None`` when
        unreported.
        """
        ...
    @property
    def used_count(self) -> int | None:
        """Reported global used count, independent of identity rows, or ``None``
        when unreported.
        """
        ...
    @property
    def hdop(self) -> float | None:
        """Dimensionless horizontal dilution of precision, or ``None`` when
        unreported.
        """
        ...
    @property
    def vdop(self) -> float | None:
        """Dimensionless vertical dilution of precision, or ``None`` when unreported."""
        ...
    @property
    def pdop(self) -> float | None:
        """Dimensionless position dilution of precision, or ``None`` when unreported."""
        ...
    @property
    def position_provenance(self) -> PositionProvenance | None:
        """Coordinate origin, or ``None`` when unreported."""
        ...
    def __eq__(self, other: object) -> bool: ...

@final
class Annotation:
    """A user-defined map annotation with an optional label and an icon.

    Args:
        time: Timezone-aware timestamp.
        label: Display label, or ``None`` or an empty string to render as
            unlabelled.
        icon: Visual icon.

    Raises:
        ValueError: If ``label`` is longer than the 255 bytes the
            ``markers/label`` field holds.
    """

    def __init__(
        self,
        time: datetime,
        *,
        label: str | None = None,
        icon: MarkerIcon = MarkerIcon.PIN,
    ) -> None: ...
    @property
    def time(self) -> datetime:
        """Timestamp (timezone-aware UTC)."""
        ...

    @property
    def label(self) -> str | None: ...
    @property
    def icon(self) -> MarkerIcon | None:
        """Visual icon.

        ``None`` for an icon code this build does not have. :attr:`icon_code`
        holds such a code.
        """
        ...

    @property
    def icon_code(self) -> int:
        """The stored code of :attr:`icon`.

        An icon code this build does not have is returned unchanged.
        :attr:`icon` reads as ``None`` for it.
        """
        ...

    def __eq__(self, other: object) -> bool: ...

@final
class Meta:
    """Optional file-level metadata for a ``.gtd`` file.

    Args:
        title: File title, or ``None``.
        device: Sensor or device that produced the data, or ``None``.
        notes: Free-text notes, or ``None``.
        identity: Opaque producer identity string, or ``None``.
        travel_mode: Platform the recording was made on: a ``TravelMode``
            or its wire-name string (e.g. ``"car"``), or ``None``.

    Raises:
        ValueError: If a value has a nul byte.
    """

    def __init__(
        self,
        *,
        title: str | None = None,
        device: str | None = None,
        notes: str | None = None,
        identity: str | None = None,
        travel_mode: TravelMode | str | None = None,
    ) -> None: ...
    @property
    def title(self) -> str | None: ...
    @property
    def device(self) -> str | None: ...
    @property
    def notes(self) -> str | None: ...
    @property
    def identity(self) -> str | None: ...
    @property
    def travel_mode(self) -> TravelMode | str | None:
        """The declared travel mode.

        A ``TravelMode`` member for known values. A wire value outside the
        known set is preserved and returned as its raw ``str``, never
        dropped. ``None`` when absent.
        """
        ...

    @property
    def sdk_version(self) -> str | None: ...
    @property
    def sdk_git_commit(self) -> str | None: ...
    @property
    def sdk_commit_time(self) -> datetime | None:
        """Committer timestamp of :attr:`sdk_git_commit` (timezone-aware UTC)."""
        ...

    def __eq__(self, other: object) -> bool: ...

@final
class NavPoint:
    """A navigation fix with all associated independent satellite reports.

    The value ranges of :class:`NavFix` apply here too, as expectations.
    The SDK returns ``lat`` and ``lon`` unchanged, NaN included.
    Optional floating-point measurements, including DOP, return ``None``
    for an on-disk NaN.
    Checking a value against its range is the caller's job.
    Equality compares all fix and satellite facts, treating intentional
    missing positions as absent.
    Two NaN coordinates require explicit state and unreported origin
    for this comparison.
    Other NaN values retain ordinary inequality.
    """

    @property
    def lat(self) -> float:
        """Latitude in degrees, expected in [-90, 90]."""
        ...

    @property
    def lon(self) -> float:
        """Longitude in degrees, expected in [-180, 180]."""
        ...

    @property
    def gps_time(self) -> datetime | None:
        """GPS-receiver timestamp (timezone-aware UTC), or ``None`` when unreported."""
        ...

    @property
    def sys_time(self) -> datetime | None:
        """System-clock timestamp (timezone-aware UTC), or ``None`` when the
        recorder did not supply one.
        """
        ...

    @property
    def boot_time_us(self) -> int | None:
        """Exact microseconds from the producer's boot-clock origin, or ``None``
        when absent.
        """
        ...

    @property
    def heading(self) -> float | None:
        """Compass heading in degrees, expected in [0, 360), or ``None``."""
        ...

    @property
    def speed_mps(self) -> float | None:
        """Speed in m/s, expected to be non-negative, or ``None``."""
        ...

    @property
    def eph_m(self) -> float | None:
        """Estimated horizontal accuracy radius in metres, expected to be
        non-negative, or ``None``.
        """
        ...

    @property
    def state(self) -> SolutionState | None:
        """Reported state, or ``None`` when unreported. Explicit
        ``SolutionState.UNKNOWN`` blocks fallback.
        """
        ...
    @property
    def method(self) -> SolutionMethod | None:
        """Reported solution method, independent of state, or ``None`` when
        unreported.
        """
        ...
    @property
    def dimension(self) -> SolutionDimension | None:
        """Reported solution dimension, independent of state, or ``None`` when
        unreported.
        """
        ...
    @property
    def used_count(self) -> int | None:
        """Reported global used count, independent of identity rows, or ``None``
        when unreported.
        """
        ...
    @property
    def hdop(self) -> float | None:
        """Dimensionless horizontal dilution of precision, or ``None`` when
        unreported.
        """
        ...
    @property
    def vdop(self) -> float | None:
        """Dimensionless vertical dilution of precision, or ``None`` when unreported."""
        ...
    @property
    def pdop(self) -> float | None:
        """Dimensionless position dilution of precision, or ``None`` when unreported."""
        ...
    @property
    def position_provenance(self) -> PositionProvenance | None:
        """Coordinate origin, or ``None`` when unreported."""
        ...
    @property
    def satellites(self) -> SatelliteReport | None:
        """Lossless combined projection, or ``None`` for unrepresentable evidence."""
        ...
    @property
    def usage_reports(self) -> list[SatelliteUsageReport]:
        """Owned usage samples in input order, including every associated report."""
        ...
    @property
    def observation_reports(self) -> list[SatelliteObservationReport]:
        """Owned observation samples in input order, including every associated
        report.
        """
        ...
    def __eq__(self, other: object) -> bool: ...

@final
class Marker:
    """A map annotation with its interpolated position on the nav track."""

    @property
    def lat(self) -> float:
        """Interpolated latitude in degrees."""
        ...

    @property
    def lon(self) -> float:
        """Interpolated longitude in degrees."""
        ...

    @property
    def annotation(self) -> Annotation: ...
    @property
    def label(self) -> str | None:
        """Display label from the annotation, or ``None``."""
        ...

    @property
    def icon(self) -> MarkerIcon | None:
        """Visual icon from the annotation.

        ``None`` for an icon code this build does not have. :attr:`icon_code`
        holds such a code.
        """
        ...

    @property
    def icon_code(self) -> int:
        """The stored code of :attr:`icon`.

        An icon code this build does not have is returned unchanged.
        :attr:`icon` reads as ``None`` for it.
        """
        ...

    @property
    def time(self) -> datetime:
        """Annotation timestamp (timezone-aware UTC)."""
        ...

@final
class EventTime:
    """The time of one event marker.

    Args:
        sys_time: Timezone-aware host-clock timestamp of the event.
        boot_time_us: Integer microseconds from the producer's boot-clock origin,
            from zero through ``2**64 - 2``, or ``None`` when absent.

    Raises:
        ValueError: If ``boot_time_us`` is the reserved ``2**64 - 1``.
        OverflowError: If ``boot_time_us`` is outside the representable range.
    """

    def __init__(
        self,
        sys_time: datetime,
        *,
        boot_time_us: int | None = None,
    ) -> None: ...
    @property
    def sys_time(self) -> datetime:
        """Host-clock timestamp (timezone-aware UTC)."""
        ...
    @property
    def boot_time_us(self) -> int | None:
        """Exact microseconds from the producer's boot-clock origin, or ``None``
        when absent.
        """
        ...
    def __eq__(self, other: object) -> bool: ...
    def __repr__(self) -> str: ...

@final
class EventMarker:
    """An event marker to add to the nav track.

    Args:
        variant_path: Slash-separated path, e.g. ``"power/boot"``, or ``None`` /
            ``event_kind.skip`` to skip this marker.
        time: The :class:`EventTime` of the event.
        annotation: Optional free-text note shown on hover, or ``None`` or an
            empty string for none. At most 511 bytes.

    Raises:
        TypeError: If ``variant_path`` is of any other type.
        ValueError: If ``variant_path`` is a malformed string, or if
            ``annotation`` is past 511 bytes for a marker that is not skipped.
    """

    def __init__(
        self,
        variant_path: str | _SkipSentinel | None,
        time: EventTime,
        *,
        annotation: str | None = None,
    ) -> None: ...
    @property
    def variant_path(self) -> str | None: ...
    @property
    def time(self) -> EventTime: ...
    @property
    def annotation(self) -> str | None: ...

@final
class EventMarkerStyle:
    """Per-variant icon and color style stored in the file.

    Args:
        variant_path: Must exactly match a ``variant_path`` used in an event marker.
        icon: Icon shape, or ``None`` for the application default (Pin).
        color: Fill color as ``#RRGGBB``, or ``None`` or an empty string for the
            deterministic hash color.

    Raises:
        ValueError: If ``variant_path`` is malformed, or ``color`` is neither
            empty nor of the ``#RRGGBB`` form.
    """

    def __init__(
        self,
        variant_path: str,
        *,
        icon: MarkerIcon | None = None,
        color: str | None = None,
    ) -> None: ...
    @property
    def variant_path(self) -> str: ...
    @property
    def icon(self) -> MarkerIcon | None:
        """Icon shape.

        ``None`` for the application default and for an icon name this build
        does not have. :attr:`icon_name` holds such a name.
        """
        ...

    @property
    def icon_name(self) -> str | None:
        """The stored name of :attr:`icon`.

        ``None`` where the style leaves the icon to the application. For an icon
        name this build does not have, this property holds the name verbatim.
        :attr:`icon` reads as ``None`` for it.
        """
        ...

    @property
    def color(self) -> str | None:
        """Fill color as ``#RRGGBB``, or ``None`` for the hash-derived color.

        A file written by a newer build can hold a color in another notation.
        Such a color reads back verbatim.
        """
        ...

@final
class EventMarkerPoint:
    """A resolved event marker as read from a :class:`NavFile`.

    Includes an interpolated position.
    """

    @property
    def variant_path(self) -> str: ...
    @property
    def time(self) -> EventTime:
        """The time of the event, with the boot-clock reading when the producer
        recorded one.
        """
        ...
    @property
    def lat(self) -> float:
        """Interpolated latitude in degrees."""
        ...

    @property
    def lon(self) -> float:
        """Interpolated longitude in degrees."""
        ...

    @property
    def annotation(self) -> str | None: ...

@final
class NavPointSequence:
    """The nav points of a :class:`NavFile`, in chronological order.

    Supports ``len()``, indexing, slicing and iteration, and builds one
    :class:`NavPoint` per element read. The sequence keeps working after the
    :class:`NavFile` object is gone.
    """

    def __len__(self) -> int: ...
    @overload
    def __getitem__(self, key: int) -> NavPoint: ...
    @overload
    def __getitem__(self, key: slice) -> list[NavPoint]: ...
    def __iter__(self) -> Iterator[NavPoint]: ...
    def latitudes(self) -> list[float]:
        """Every point's latitude in degrees."""
        ...

    def longitudes(self) -> list[float]:
        """Every point's longitude in degrees."""
        ...

    def gps_times(self) -> list[datetime | None]:
        """Every point's GPS-receiver timestamp.

        ``None`` when unreported.
        """
        ...

    def sys_times(self) -> list[datetime | None]:
        """Every point's system-clock timestamp.

        ``None`` where the recorder supplied none.
        """
        ...

    def headings(self) -> list[float | None]:
        """Every point's heading in degrees, or ``None`` for a fix without one."""
        ...

    def speeds_mps(self) -> list[float | None]:
        """Every point's speed in m/s, or ``None`` for a fix without one."""
        ...

    def eph_m_values(self) -> list[float | None]:
        """Every point's horizontal accuracy radius in metres.

        ``None`` for a fix without one.
        """
        ...

@final
class MarkerSequence:
    """The map markers of a :class:`NavFile` with their interpolated positions.

    Supports ``len()``, indexing, slicing and iteration, and builds one
    :class:`Marker` per element read. The sequence keeps working after the
    :class:`NavFile` object is gone.
    """

    def __len__(self) -> int: ...
    @overload
    def __getitem__(self, key: int) -> Marker: ...
    @overload
    def __getitem__(self, key: slice) -> list[Marker]: ...
    def __iter__(self) -> Iterator[Marker]: ...

@final
class EventMarkerPointSequence:
    """The event markers of a :class:`NavFile` with their interpolated positions.

    Supports ``len()``, indexing, slicing and iteration, and builds one
    :class:`EventMarkerPoint` per element read. The sequence keeps working
    after the :class:`NavFile` object is gone.
    """

    def __len__(self) -> int: ...
    @overload
    def __getitem__(self, key: int) -> EventMarkerPoint: ...
    @overload
    def __getitem__(self, key: slice) -> list[EventMarkerPoint]: ...
    def __iter__(self) -> Iterator[EventMarkerPoint]: ...

@final
class ChannelSequence:
    """The sensor channels of a :class:`NavFile`, sorted by name.

    Supports ``len()``, indexing, slicing and iteration, and builds one
    :class:`Channel` per element read. The sequence keeps working after the
    :class:`NavFile` object is gone.
    """

    def __len__(self) -> int: ...
    @overload
    def __getitem__(self, key: int) -> Channel: ...
    @overload
    def __getitem__(self, key: slice) -> list[Channel]: ...
    def __iter__(self) -> Iterator[Channel]: ...

@final
class BundledLogSequence:
    """The bundled raw-text logs of a :class:`NavFile`, sorted by name.

    Supports ``len()``, indexing, slicing and iteration, and builds one
    :class:`BundledLog` per element read. The sequence keeps working after the
    :class:`NavFile` object is gone.
    """

    def __len__(self) -> int: ...
    @overload
    def __getitem__(self, key: int) -> BundledLog: ...
    @overload
    def __getitem__(self, key: slice) -> list[BundledLog]: ...
    def __iter__(self) -> Iterator[BundledLog]: ...

@final
class EventMarkerStyleSequence:
    """The per-variant event marker styles of a :class:`NavFile`.

    Supports ``len()``, indexing, slicing and iteration, and builds one
    :class:`EventMarkerStyle` per element read. The sequence keeps working
    after the :class:`NavFile` object is gone.
    """

    def __len__(self) -> int: ...
    @overload
    def __getitem__(self, key: int) -> EventMarkerStyle: ...
    @overload
    def __getitem__(self, key: slice) -> list[EventMarkerStyle]: ...
    def __iter__(self) -> Iterator[EventMarkerStyle]: ...

@final
class NavFile:
    """A parsed ``.gtd`` navigation data file.

    Construct via :meth:`NavFileBuilder.finish` to write, or
    :meth:`NavFile.open` to read.
    """

    @staticmethod
    def open(path: StrPath) -> NavFile:
        """Open and parse a ``.gtd`` file at *path*."""
        ...

    @staticmethod
    def from_bytes(data: bytes) -> NavFile:
        """Parse a ``.gtd`` file from raw bytes."""
        ...

    def write_to_file(self, path: StrPath) -> None:
        """Write this file to *path*. Appends ``.gtd`` if *path* has no extension."""
        ...

    def to_bytes(self) -> bytes:
        """Serialise the file to a ``bytes`` object."""
        ...

    @property
    def meta(self) -> Meta:
        """File-level metadata."""
        ...

    @property
    def points(self) -> NavPointSequence:
        """All nav points in chronological order."""
        ...

    @property
    def markers(self) -> MarkerSequence:
        """All map markers with their interpolated positions.

        Reading this attribute raises a ``UserWarning`` for a marker with an
        icon code unknown to this build. Its ``icon`` reads as ``None``. Its
        ``icon_code`` contains the code.
        """
        ...

    @property
    def event_markers(self) -> EventMarkerPointSequence:
        """All event markers with their interpolated positions."""
        ...

    @property
    def event_marker_styles(self) -> EventMarkerStyleSequence:
        """Per-variant style overrides stored in the file.

        Reading this attribute raises a ``UserWarning`` for a style with an icon
        unknown to this build. Its ``icon`` reads as ``None``. Its ``icon_name``
        contains the name.
        """
        ...

    @property
    def channels(self) -> ChannelSequence:
        """All ad-hoc sensor channels, sorted by name."""
        ...

    @property
    def bundled_logs(self) -> BundledLogSequence:
        """All bundled raw-text logs, sorted by name."""
        ...

@final
class NavFileBuilder:
    """Assembles nav fixes, satellite reports, and annotations into a :class:`NavFile`.

    All mutating methods return ``self`` to allow chaining::

        nav_file = (
            NavFileBuilder()
            .with_meta(Meta(title="My Track"))
            .add(NavFix(lat=51.5, lon=-0.1, gps_time=...))
            .finish()
        )
        nav_file.write_to_file("track.gtd")

    Calling :meth:`finish` consumes the builder. Further method calls raise
    :class:`RuntimeError`.
    """

    def __init__(self) -> None: ...
    def with_meta(self, meta: Meta) -> NavFileBuilder:
        """Attach file-level metadata.

        Must be called before ``add()``. Returns ``self``.
        """
        ...

    def with_title(self, title: str) -> NavFileBuilder:
        """Set the file title. Must be called before ``add()``. Returns ``self``.

        Raises:
            ValueError: If the title has a nul byte.
        """
        ...

    def with_device(self, device: str) -> NavFileBuilder:
        """Set the device or sensor name.

        Must be called before ``add()``. Returns ``self``.

        Raises:
            ValueError: If the device name has a nul byte.
        """
        ...

    def with_notes(self, notes: str) -> NavFileBuilder:
        """Set free-text notes. Must be called before ``add()``. Returns ``self``.

        Raises:
            ValueError: If the notes have a nul byte.
        """
        ...

    def with_lenient_errors(self) -> NavFileBuilder:
        """Clamp an annotation outside the nav fix time range to the nearest fix.

        The strict build raises :class:`ValueError` for such an annotation.
        Must be called before ``add()``. Returns ``self``.
        """
        ...

    def with_satellite_window(self, window: timedelta) -> NavFileBuilder:
        """Set how far a satellite report may be from a nav fix to associate them.

        The default is 500 ms. A report outside the window of every fix gets a
        nav fix of its own. Must be called before ``add()``. Returns ``self``.

        Raises:
            ValueError: For a negative window.
            RuntimeError: If data has already been added.
        """
        ...

    def add(
        self,
        item: NavFix
        | SatelliteReport
        | SatelliteUsageReport
        | SatelliteObservationReport
        | Annotation
        | EventMarker
        | Channel
        | BundledLog,
    ) -> NavFileBuilder:
        """Add a nav fix, satellite report, annotation, event marker, channel,
        or bundled log.

        Returns ``self``.

        Passing an :class:`EventMarker` whose ``variant_path`` is ``None`` or
        ``event_kind.skip`` is a silent no-op.
        """
        ...

    def add_bundled_log(self, log: BundledLog) -> NavFileBuilder:
        """Attach a validated raw-text log to the file.

        Duplicate log names are rejected by :meth:`finish`. Returns ``self``.
        """
        ...

    def add_bundled_log_from_file(self, path: StrPath) -> NavFileBuilder:
        """Read a raw-text log file from *path* and attach it to the file.

        The bundled log name is derived from the file name of *path*. Duplicate
        log names are rejected by :meth:`finish`. Returns ``self``.

        Raises:
            OSError: If reading *path* fails.
            ValueError: If *path* has no valid UTF-8 file name, the file is not
                valid UTF-8, the file is empty, or its head has no recognised
                timestamp format.
            RuntimeError: If the builder has already been consumed by
                :meth:`finish`.
        """
        ...

    def add_event_marker_style(self, style: EventMarkerStyle) -> NavFileBuilder:
        """Add a per-variant style override. Returns ``self``.

        The builder keeps one style per variant path, the style of the last
        call for that path. The file lists the styles in variant path order.
        A style from :attr:`NavFile.event_marker_styles` is written back
        verbatim, a color outside the ``#RRGGBB`` form included.
        """
        ...

    def finish(self) -> NavFile:
        """Process all data and return a :class:`NavFile`.

        Raises:
            RuntimeError: If called more than once.
            ValueError: If the data is invalid, such as a satellite report, an
                annotation or an event marker without a nav fix.
        """
        ...

class _EventKindNamespace:
    """Resolved event-kind namespace. Attributes are strings or nested namespaces."""

    def __getattr__(self, name: str) -> Any: ...
    def all_paths(self) -> list[str]:
        """Return all non-skip leaf path strings, sorted."""
        ...

class _SkipSentinel:
    """Sentinel that marks an event-kind attribute as skipped."""

    ...

@final
class _Rename:
    """The variant path segment ``event_kind.rename`` sets for an attribute, or for
    the inner class it decorates."""

    def __call__(self, namespace_class: type) -> _Rename: ...

@final
class _EventKindDecorator:
    """Class decorator that converts each attribute to its snake_case event path string.

    Attributes in the class body become path strings, and inner classes become
    nested namespaces.
    A capital starts a word after a lower-case letter or a digit, and so does the
    last capital of a run before a lower-case letter: ``GPS3Lock`` gives
    ``gps3_lock`` and ``HTTPError`` gives ``http_error``, the segments the Rust
    ``#[derive(EventKind)]`` derives.
    An attribute set to ``event_kind.skip`` returns the skip sentinel. Passing it to
    :class:`EventMarker` or :meth:`NavFileBuilder.add` is a silent no-op.
    ``event_kind.rename("<segment>")`` sets the segment of an attribute, or of the
    inner class it decorates.

    Raises:
        ValueError: If an attribute's segment has a character outside ASCII
            letters, digits, ``-`` and ``_``, or is past 255 bytes, or if two
            attributes of one class have the same segment. :class:`EventMarker`
            raises for a nested path past 255 bytes.

    Example::

        @event_kind
        class Event:
            boot = None
            battery_low = None
            Größe = event_kind.rename("groesse")

            class Connectivity:
                class Agps:
                    request = None

        assert Event.boot == "boot"
        assert Event.Größe == "groesse"
        assert Event.Connectivity.Agps.request == "connectivity/agps/request"
    """

    def __call__(self, cls: type) -> _EventKindNamespace: ...
    @property
    def skip(self) -> _SkipSentinel: ...
    def rename(self, segment: str) -> _Rename:
        """Sets the variant path segment of an attribute, as
        ``Größe = event_kind.rename("groesse")``, or of an inner class it decorates,
        in place of the segment derived from its name."""
        ...

event_kind: _EventKindDecorator

@final
class SatelliteIdentity:
    """Constellation and PRN identify one satellite within a report. PRN
    values are unsigned 32-bit integers.
    """

    def __init__(self, constellation: Constellation, prn: int) -> None:
        """PRN values are unsigned 32-bit integers."""
        ...
    @property
    def constellation(self) -> Constellation:
        """GNSS constellation of the satellite."""
        ...
    @property
    def prn(self) -> int:
        """Unsigned 32-bit identifier within the constellation."""
        ...
    def __eq__(self, other: object) -> bool: ...

@final
class SatelliteScope:
    """Global scope remains distinct from an explicit set of all
    constellations.
    """

    @staticmethod
    def global_() -> SatelliteScope:
        """Declare global scope independently of the identity list."""
        ...
    @staticmethod
    def constellations(values: list[Constellation]) -> SatelliteScope:
        """An empty list raises ``ValueError``. Duplicate entries are removed in
        Rust declaration order.
        """
        ...
    @property
    def is_global(self) -> bool:
        """True only for explicitly declared global scope."""
        ...
    @property
    def constellation_set(self) -> list[Constellation]:
        """Declared constellations in Rust declaration order, or an empty list
        for global scope.
        """
        ...
    def __eq__(self, other: object) -> bool: ...

@final
class SatelliteUsage:
    """One identity's source-reported used, unused or unknown membership."""

    def __init__(
        self, identity: SatelliteIdentity, membership: SatelliteMembership
    ) -> None:
        """Membership is required independently of observation measurements."""
        ...
    @property
    def identity(self) -> SatelliteIdentity:
        """Constellation and PRN for this membership row."""
        ...
    @property
    def membership(self) -> SatelliteMembership:
        """``USED`` and ``UNUSED`` are known memberships. ``UNKNOWN`` remains
        uncertain under complete coverage.
        """
        ...
    def __eq__(self, other: object) -> bool: ...

@final
class SatelliteObservation:
    """Each geometry and signal measurement is optional. A measured zero
    remains present. Measurements use 32-bit floats.
    """

    def __init__(
        self,
        identity: SatelliteIdentity,
        *,
        elevation: float | None = None,
        azimuth: float | None = None,
        snr: float | None = None,
    ) -> None:
        """Geometry uses degrees and signal uses dB-Hz. Measurements are stored
        as 32-bit floats.
        """
        ...
    @property
    def identity(self) -> SatelliteIdentity:
        """Constellation and PRN for this observation row."""
        ...
    @property
    def elevation(self) -> float | None:
        """Degrees above the horizon, or ``None`` when unreported."""
        ...
    @property
    def azimuth(self) -> float | None:
        """Degrees clockwise from true north, or ``None`` when unreported."""
        ...
    @property
    def snr(self) -> float | None:
        """Signal in dB-Hz, or ``None`` when unreported. A measured zero remains
        present.
        """
        ...
    def __eq__(self, other: object) -> bool: ...

@final
class SatelliteUsageReport:
    """Independent satellite report with original source clocks and ordered
    rows. Equality includes source rows, metadata and optional recorder
    placement. At least one timezone-aware source timestamp is required.
    """

    def __init__(
        self,
        satellites: list[SatelliteUsage],
        *,
        scope: SatelliteScope,
        coverage: SatelliteCoverage,
        reported_count: int | None = None,
        gps_time: datetime | None = None,
        sys_time: datetime | None = None,
        boot_time_us: int | None = None,
    ) -> None:
        """Copy ordered rows with independent source clocks. At least one
        timezone-aware timestamp is required.
        """
        ...
    @property
    def satellites(self) -> list[SatelliteUsage]:
        """Copies of the source rows in input order, including repeated identities."""
        ...
    @property
    def scope(self) -> SatelliteScope:
        """Scope of both identity coverage and the reported aggregate."""
        ...
    @property
    def coverage(self) -> SatelliteCoverage:
        """``COMPLETE`` makes omitted identities unused within scope. Explicit
        ``UNKNOWN`` rows remain unknown.
        """
        ...
    @property
    def reported_count(self) -> int | None:
        """Exact source count for scope, independent of list coverage or
        conflicting rows. ``None`` means unreported.
        """
        ...
    @property
    def gps_time(self) -> datetime | None:
        """Original receiver timestamp in UTC, or ``None`` when unreported."""
        ...
    @property
    def sys_time(self) -> datetime | None:
        """Original host timestamp in UTC, or ``None`` when unreported."""
        ...
    @property
    def boot_time_us(self) -> int | None:
        """Exact microseconds from the producer's boot-clock origin, or ``None``
        when absent.
        """
        ...
    @property
    def normalized_time(self) -> datetime | None:
        """Placement timestamp on the common navigation clock, or ``None`` when
        placement is unreported.
        """
        ...
    @property
    def input_order(self) -> int | None:
        """Zero-based insertion order across usage and observation reports, or
        ``None`` when placement is unreported.
        """
        ...
    def __eq__(self, other: object) -> bool: ...

@final
class SatelliteObservationReport:
    """Independent satellite report with original source clocks and ordered
    rows. Equality includes source rows, metadata and optional recorder
    placement. At least one timezone-aware source timestamp is required.
    """

    def __init__(
        self,
        satellites: list[SatelliteObservation],
        *,
        scope: SatelliteScope,
        coverage: SatelliteCoverage,
        reported_count: int | None = None,
        gps_time: datetime | None = None,
        sys_time: datetime | None = None,
        boot_time_us: int | None = None,
    ) -> None:
        """Copy ordered rows with independent source clocks. At least one
        timezone-aware timestamp is required.
        """
        ...
    @property
    def satellites(self) -> list[SatelliteObservation]:
        """Copies of the source rows in input order, including repeated identities."""
        ...
    @property
    def scope(self) -> SatelliteScope:
        """Scope of both identity coverage and the reported aggregate."""
        ...
    @property
    def coverage(self) -> SatelliteCoverage:
        """``COMPLETE`` declares every observed identity in scope. ``PARTIAL``
        leaves omitted identities unreported.
        """
        ...
    @property
    def reported_count(self) -> int | None:
        """Exact source count for scope, independent of list coverage or
        conflicting rows. ``None`` means unreported.
        """
        ...
    @property
    def gps_time(self) -> datetime | None:
        """Original receiver timestamp in UTC, or ``None`` when unreported."""
        ...
    @property
    def sys_time(self) -> datetime | None:
        """Original host timestamp in UTC, or ``None`` when unreported."""
        ...
    @property
    def boot_time_us(self) -> int | None:
        """Exact microseconds from the producer's boot-clock origin, or ``None``
        when absent.
        """
        ...
    @property
    def normalized_time(self) -> datetime | None:
        """Placement timestamp on the common navigation clock, or ``None`` when
        placement is unreported.
        """
        ...
    @property
    def input_order(self) -> int | None:
        """Zero-based insertion order across usage and observation reports, or
        ``None`` when placement is unreported.
        """
        ...
    def __eq__(self, other: object) -> bool: ...
