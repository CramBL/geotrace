#include "../geotrace.h"
#include <stdint.h>
#include <stdio.h>

#define FIX_EPOCH_SECS         1700000000
#define GHOST_REPORT_OFFSET_MS 1500
#define LATITUDE_DEG           51.5
#define LONGITUDE_DEG          (-0.1)
#define NOMINAL_SNR_DBHZ       40.0F
#define SATELLITE_PRN          5
#define SENTINEL_SNR_DBHZ      99.0F

typedef struct {
    size_t warn_count;
    size_t debug_count;
} LogCounts;

typedef struct {
    int64_t fix_secs;
    int64_t report_millis;
    float snr_dbhz;
} LogScenario;

static const char *log_level_name(GtdLogLevel level) {
    switch (level) {
    case GTD_LOG_ERROR:
        return "ERROR";
    case GTD_LOG_WARN:
        return "WARN";
    case GTD_LOG_INFO:
        return "INFO";
    case GTD_LOG_DEBUG:
        return "DEBUG";
    case GTD_LOG_TRACE:
        return "TRACE";
    default:
        return "UNKNOWN";
    }
}

/* NOLINTBEGIN(bugprone-easily-swappable-parameters): the C SDK fixes the log
   callback signature. */
static void on_log_record(GtdLogLevel level, const char *target, const char *message,
                          void *user_data) {
    /* NOLINTEND(bugprone-easily-swappable-parameters) */
    LogCounts *counts = (LogCounts *)user_data;
    if (level == GTD_LOG_WARN) {
        counts->warn_count++;
    } else if (level == GTD_LOG_DEBUG) {
        counts->debug_count++;
    }
    printf("[%s] %s: %s\n", log_level_name(level), target, message);
}

static GtdStatus build_with_satellite_report(const LogScenario *scenario) {
    GtdFileBuilder *builder = gtd_builder_create();
    GtdNavFile *file = NULL;
    GtdTimestamp fix_time;
    GtdTimestamp report_time;
    GtdStatus status = gtd_ts_from_seconds(scenario->fix_secs, &fix_time);
    if (status != GTD_OK) {
        goto cleanup;
    }
    status = gtd_ts_from_millis(scenario->report_millis, &report_time);
    if (status != GTD_OK) {
        goto cleanup;
    }
    status = gtd_builder_add_nav_fix(builder, fix_time, gtd_ts_none(), LATITUDE_DEG, LONGITUDE_DEG,
                                     GTD_NONE_F64, GTD_NONE_F64, GTD_NONE_F64);
    if (status != GTD_OK) {
        goto cleanup;
    }
    GtdSatellite satellite = {
        GTD_CONSTELLATION_GPS, SATELLITE_PRN, 1,
        GTD_NONE_F32,          GTD_NONE_F32,  GTD_SOME_F32(scenario->snr_dbhz),
    };
    status = gtd_builder_add_satellite_report(builder, report_time, gtd_ts_none(), &satellite, 1);
    if (status != GTD_OK) {
        goto cleanup;
    }
    status = gtd_builder_finish(builder, &file);
    builder = NULL;

cleanup:
    gtd_builder_destroy(builder);
    gtd_nav_file_destroy(file);
    return status;
}

int main(void) {
    const LogScenario warning_scenario = {
        .fix_secs = FIX_EPOCH_SECS,
        .report_millis = (int64_t)FIX_EPOCH_SECS * 1000,
        .snr_dbhz = SENTINEL_SNR_DBHZ,
    };
    const LogScenario ghost_fix_scenario = {
        .fix_secs = FIX_EPOCH_SECS,
        .report_millis = ((int64_t)FIX_EPOCH_SECS * 1000) + GHOST_REPORT_OFFSET_MS,
        .snr_dbhz = NOMINAL_SNR_DBHZ,
    };
    LogCounts counts = {0};
    int exit_code = 1;

    if (gtd_set_log_callback(on_log_record, &counts) != GTD_OK) {
        fprintf(stderr, "gtd_set_log_callback: %s\n", gtd_last_error());
        return 1;
    }
    if (build_with_satellite_report(&warning_scenario) != GTD_OK) {
        fprintf(stderr, "build warning scenario: %s\n", gtd_last_error());
        goto cleanup;
    }
    if (counts.warn_count != 1) {
        fprintf(stderr, "expected 1 warning record at GTD_LOG_WARN, got %zu\n", counts.warn_count);
        goto cleanup;
    }

    if (build_with_satellite_report(&ghost_fix_scenario) != GTD_OK) {
        fprintf(stderr, "build ghost fix scenario: %s\n", gtd_last_error());
        goto cleanup;
    }
    if (counts.debug_count != 0) {
        fprintf(stderr, "expected 0 debug records at GTD_LOG_WARN, got %zu\n", counts.debug_count);
        goto cleanup;
    }

    if (gtd_set_log_level(GTD_LOG_DEBUG) != GTD_OK) {
        fprintf(stderr, "gtd_set_log_level: %s\n", gtd_last_error());
        goto cleanup;
    }
    if (build_with_satellite_report(&ghost_fix_scenario) != GTD_OK) {
        fprintf(stderr, "build ghost fix scenario at debug: %s\n", gtd_last_error());
        goto cleanup;
    }
    if (counts.debug_count != 1) {
        fprintf(stderr, "expected 1 debug record at GTD_LOG_DEBUG, got %zu\n", counts.debug_count);
        goto cleanup;
    }
    exit_code = 0;

cleanup:
    gtd_clear_log_callback();
    (void)gtd_set_log_level(GTD_LOG_WARN);
    return exit_code;
}
