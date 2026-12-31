use std::mem;
use std::slice;

use geotrace_sdk::{
    BootTime, NavFix, NavFixTime, SatelliteCoverage, SatelliteObservation,
    SatelliteObservationReport, SatelliteScope, SatelliteUsage, SatelliteUsageReport,
};

use super::GtdFileBuilder;
use crate::error::{self, GtdStatus};
use crate::navigation::TimestampArguments;
use crate::{
    GtdNavFixV2, GtdNavFixV3, GtdOptU64, GtdSatelliteObservation, GtdSatelliteReportInput,
    GtdSatelliteReportInputV2, GtdSatelliteUsage,
};

/// Copy a navigation fix after checking every timestamp and metadata tag.
/// The input remains caller-owned. Errors leave the builder unchanged.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_nav_fix_v2(
    builder: *mut GtdFileBuilder,
    fix: *const GtdNavFixV2,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let fix = nonnull_ref!(fix);
        builder.ingest_parsed_nav_fix(fix.to_sdk())
    })
}

/// Copy a navigation fix after checking every timestamp and metadata tag.
/// The input remains caller-owned. Errors leave the builder unchanged.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_nav_fix_v3(
    builder: *mut GtdFileBuilder,
    fix: *const GtdNavFixV3,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let fix = nonnull_ref!(fix);
        builder.ingest_parsed_nav_fix(fix.to_sdk())
    })
}

/// Copy all source rows in order after checking the complete report.
/// A null @p rows pointer is valid when @p row_count is zero.
/// Errors leave the builder unchanged. Input buffers may be released after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_satellite_usage_report(
    builder: *mut GtdFileBuilder,
    report: *const GtdSatelliteReportInput,
    rows: *const GtdSatelliteUsage,
    row_count: usize,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let report = nonnull_ref!(report);
        // SAFETY: the caller supplies `row_count` readable rows for a non-null pointer.
        let parsed = unsafe {
            GtdSatelliteReportInputV2 {
                report: *report,
                boot_time_us: GtdOptU64::from(None),
            }
            .parse_rows(rows, row_count, GtdSatelliteUsage::to_sdk)
        };
        builder.ingest_parsed_usage_report(parsed)
    })
}

/// Copy all source rows in order after checking the complete report, including optional boot time.
/// A null @p rows pointer is valid when @p row_count is zero.
/// Errors leave the builder unchanged. Input buffers may be released after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_satellite_usage_report_v2(
    builder: *mut GtdFileBuilder,
    report: *const GtdSatelliteReportInputV2,
    rows: *const GtdSatelliteUsage,
    row_count: usize,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let report = nonnull_ref!(report);
        // SAFETY: the caller supplies `row_count` readable rows for a non-null pointer.
        let parsed = unsafe { report.parse_rows(rows, row_count, GtdSatelliteUsage::to_sdk) };
        builder.ingest_parsed_usage_report(parsed)
    })
}

/// Copy all source rows in order after checking the complete report.
/// A null @p rows pointer is valid when @p row_count is zero.
/// Errors leave the builder unchanged. Input buffers may be released after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_satellite_observation_report(
    builder: *mut GtdFileBuilder,
    report: *const GtdSatelliteReportInput,
    rows: *const GtdSatelliteObservation,
    row_count: usize,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let report = nonnull_ref!(report);
        // SAFETY: the caller supplies `row_count` readable rows for a non-null pointer.
        let parsed = unsafe {
            GtdSatelliteReportInputV2 {
                report: *report,
                boot_time_us: GtdOptU64::from(None),
            }
            .parse_rows(rows, row_count, GtdSatelliteObservation::to_sdk)
        };
        builder.ingest_parsed_observation_report(parsed)
    })
}

/// Copy all source rows in order after checking the complete report, including optional boot time.
/// A null @p rows pointer is valid when @p row_count is zero.
/// Errors leave the builder unchanged. Input buffers may be released after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gtd_builder_add_satellite_observation_report_v2(
    builder: *mut GtdFileBuilder,
    report: *const GtdSatelliteReportInputV2,
    rows: *const GtdSatelliteObservation,
    row_count: usize,
) -> GtdStatus {
    error::run_catching_panics(|| {
        let builder = nonnull_mut!(builder);
        let report = nonnull_ref!(report);
        // SAFETY: the caller supplies `row_count` readable rows for a non-null pointer.
        let parsed = unsafe { report.parse_rows(rows, row_count, GtdSatelliteObservation::to_sdk) };
        builder.ingest_parsed_observation_report(parsed)
    })
}

impl GtdFileBuilder {
    fn ingest_parsed_nav_fix(&mut self, fix: Result<NavFix, GtdStatus>) -> GtdStatus {
        match fix {
            Ok(fix) => {
                self.recorder_mut().add_nav_fix(fix);
                GtdStatus::GTD_OK
            }
            Err(status) => status,
        }
    }

    fn ingest_parsed_usage_report(
        &mut self,
        parsed: Result<ParsedSatelliteReport<SatelliteUsage>, GtdStatus>,
    ) -> GtdStatus {
        match parsed {
            Ok(report) => {
                self.recorder_mut().add_satellite_usage_report(
                    SatelliteUsageReport::builder()
                        .time(report.time)
                        .maybe_boot_time(report.boot_time)
                        .scope(report.scope)
                        .coverage(report.coverage)
                        .maybe_reported_count(report.reported_count)
                        .satellites(report.rows)
                        .build(),
                );
                GtdStatus::GTD_OK
            }
            Err(status) => status,
        }
    }

    fn ingest_parsed_observation_report(
        &mut self,
        parsed: Result<ParsedSatelliteReport<SatelliteObservation>, GtdStatus>,
    ) -> GtdStatus {
        match parsed {
            Ok(report) => {
                self.recorder_mut().add_satellite_observation_report(
                    SatelliteObservationReport::builder()
                        .time(report.time)
                        .maybe_boot_time(report.boot_time)
                        .scope(report.scope)
                        .coverage(report.coverage)
                        .maybe_reported_count(report.reported_count)
                        .satellites(report.rows)
                        .build(),
                );
                GtdStatus::GTD_OK
            }
            Err(status) => status,
        }
    }
}

struct ParsedSatelliteReport<Row> {
    time: NavFixTime,
    boot_time: Option<BootTime>,
    scope: SatelliteScope,
    coverage: SatelliteCoverage,
    reported_count: Option<u32>,
    rows: Vec<Row>,
}

impl GtdSatelliteReportInputV2 {
    unsafe fn parse_rows<Input: Copy, Row>(
        self,
        rows: *const Input,
        row_count: usize,
        convert: impl Fn(Input, usize) -> Result<Row, GtdStatus>,
    ) -> Result<ParsedSatelliteReport<Row>, GtdStatus> {
        if row_count > 0 && rows.is_null() {
            error::set_last_error("rows is null with positive row_count");
            return Err(GtdStatus::GTD_ERR_NULL_ARGUMENT);
        }
        if row_count > isize::MAX as usize / mem::size_of::<Input>() {
            error::set_last_error("row_count exceeds the addressable array length");
            return Err(GtdStatus::GTD_ERR_OUT_OF_RANGE);
        }
        let time = TimestampArguments {
            gps_time: self.report.gps_time,
            sys_time: self.report.sys_time,
        }
        .into_nav_fix_time("a satellite report")?;
        let boot_time = self.boot_time_us.to_boot_time()?;
        let scope = self.report.scope.to_sdk()?;
        let coverage = self.report.coverage()?;
        let rows = if row_count == 0 {
            &[][..]
        } else {
            // SAFETY: size and null checks passed. The caller supplies `row_count` readable elements.
            unsafe { slice::from_raw_parts(rows, row_count) }
        };
        let rows = rows
            .iter()
            .enumerate()
            .map(|(index, row)| convert(*row, index))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ParsedSatelliteReport {
            time,
            boot_time,
            scope,
            coverage,
            reported_count: self.report.reported_count.to_opt(),
            rows,
        })
    }
}

#[cfg(test)]
mod tests;
