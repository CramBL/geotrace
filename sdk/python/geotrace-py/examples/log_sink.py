#!/usr/bin/env python3
"""Attach a logging handler to the geotrace_sdk logger and change its level."""

from __future__ import annotations

import logging
import sys
from datetime import UTC, datetime, timedelta

from geotrace_sdk import (
    Constellation,
    NavFileBuilder,
    NavFix,
    Satellite,
    SatelliteReport,
)

FIX_TIME = datetime(2024, 6, 1, 8, 0, 0, tzinfo=UTC)
GHOST_REPORT_OFFSET = timedelta(milliseconds=1500)
LATITUDE_DEG = 51.5
LONGITUDE_DEG = -0.1
NOMINAL_SNR_DBHZ = 40.0
SATELLITE_PRN = 5
SENTINEL_SNR_DBHZ = 99.0


class CountingHandler(logging.Handler):
    def __init__(self) -> None:
        super().__init__()
        self.warn_count = 0
        self.debug_count = 0

    def emit(self, record: logging.LogRecord) -> None:
        if record.levelno == logging.WARNING:
            self.warn_count += 1
        elif record.levelno == logging.DEBUG:
            self.debug_count += 1
        line = f"[{record.levelname}] {record.name}: {record.getMessage()}"
        encoding = sys.stdout.encoding or "utf-8"
        # Escape characters absent from the stdout encoding, such as U+2248 on cp1252.
        print(line.encode(encoding, errors="backslashreplace").decode(encoding))


def build_with_satellite_report(report_offset: timedelta, snr_dbhz: float) -> None:
    builder = NavFileBuilder()
    builder.add(NavFix(lat=LATITUDE_DEG, lon=LONGITUDE_DEG, gps_time=FIX_TIME))
    builder.add(
        SatelliteReport(
            [
                Satellite(
                    Constellation.GPS,
                    SATELLITE_PRN,
                    in_fix=True,
                    snr=snr_dbhz,
                )
            ],
            gps_time=FIX_TIME + report_offset,
        )
    )
    builder.finish()


logger = logging.getLogger("geotrace_sdk")
previous_level = logger.level
previous_propagate = logger.propagate
handler = CountingHandler()
logger.setLevel(logging.WARNING)
logger.propagate = False
logger.addHandler(handler)

try:
    build_with_satellite_report(timedelta(), SENTINEL_SNR_DBHZ)
    assert handler.warn_count == 1, (
        f"expected 1 warning record at WARNING, got {handler.warn_count}"
    )

    build_with_satellite_report(GHOST_REPORT_OFFSET, NOMINAL_SNR_DBHZ)
    assert handler.debug_count == 0, (
        f"expected 0 debug records at WARNING, got {handler.debug_count}"
    )

    logger.setLevel(logging.DEBUG)
    build_with_satellite_report(GHOST_REPORT_OFFSET, NOMINAL_SNR_DBHZ)
    assert handler.debug_count == 1, (
        f"expected 1 debug record at DEBUG, got {handler.debug_count}"
    )
finally:
    logger.removeHandler(handler)
    logger.setLevel(previous_level)
    logger.propagate = previous_propagate
