#include <geotrace/geotrace.hpp>

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <exception>
#include <iostream>
#include <optional>
#include <string_view>

namespace {

using geotrace::Angle;
using geotrace::Constellation;
using geotrace::FileBuilder;
using geotrace::FixTime;
using geotrace::LogLevel;
using geotrace::NavFix;
using geotrace::Satellite;
using geotrace::SatelliteReport;
using geotrace::Timestamp;

constexpr std::int64_t kFixEpochSecs = 1700000000;
constexpr std::int64_t kGhostReportOffsetMs = 1500;
constexpr double kLatitudeDeg = 51.5;
constexpr double kLongitudeDeg = -0.1;
constexpr float kNominalSnrDbhz = 40.0F;
constexpr std::uint32_t kSatellitePrn = 5;
constexpr float kSentinelSnrDbhz = 99.0F;

struct LogCounts {
    std::size_t warn_count = 0;
    std::size_t debug_count = 0;
};

struct LogScenario {
    std::chrono::milliseconds report_offset;
    float snr_dbhz;
};

std::string_view log_level_name(LogLevel level) {
    switch (level) {
    case LogLevel::Error:
        return "ERROR";
    case LogLevel::Warn:
        return "WARN";
    case LogLevel::Info:
        return "INFO";
    case LogLevel::Debug:
        return "DEBUG";
    case LogLevel::Trace:
        return "TRACE";
    }
    return "UNKNOWN";
}

void build_with_satellite_report(const LogScenario &scenario) {
    const Timestamp fix_time = Timestamp::from_seconds(kFixEpochSecs);
    const std::chrono::microseconds offset = scenario.report_offset;
    const Timestamp report_time =
        Timestamp::from_micros(fix_time.as_unix_micros() + offset.count());
    const NavFix fix{
        FixTime::receiver(fix_time),
        Angle::degrees(kLatitudeDeg),
        Angle::degrees(kLongitudeDeg),
    };
    const SatelliteReport report{
        FixTime::receiver(report_time),
        {
            Satellite{
                Constellation::Gps,
                kSatellitePrn,
                true,
                std::nullopt,
                std::nullopt,
                scenario.snr_dbhz,
            },
        },
    };
    static_cast<void>(FileBuilder{}.add_nav_fix(fix).add_satellite_report(report).finish());
}

int run_scenarios(const LogCounts &counts) {
    const LogScenario warning_scenario{
        std::chrono::milliseconds{0},
        kSentinelSnrDbhz,
    };
    const LogScenario ghost_fix_scenario{
        std::chrono::milliseconds{kGhostReportOffsetMs},
        kNominalSnrDbhz,
    };

    build_with_satellite_report(warning_scenario);
    if (counts.warn_count != 1) {
        std::cerr << "expected 1 warning record at LogLevel::Warn, got " << counts.warn_count
                  << '\n';
        return 1;
    }

    build_with_satellite_report(ghost_fix_scenario);
    if (counts.debug_count != 0) {
        std::cerr << "expected 0 debug records at LogLevel::Warn, got " << counts.debug_count
                  << '\n';
        return 1;
    }

    geotrace::set_log_level(LogLevel::Debug);
    build_with_satellite_report(ghost_fix_scenario);
    if (counts.debug_count != 1) {
        std::cerr << "expected 1 debug record at LogLevel::Debug, got " << counts.debug_count
                  << '\n';
        return 1;
    }
    return 0;
}

} // namespace

int main() {
    LogCounts counts{};
    int exit_code = 1;
    try {
        geotrace::set_log_callback([&counts](LogLevel level, std::string_view target,
                                             std::string_view message) {
            if (level == LogLevel::Warn) {
                ++counts.warn_count;
            } else if (level == LogLevel::Debug) {
                ++counts.debug_count;
            }
            std::cout << '[' << log_level_name(level) << "] " << target << ": " << message << '\n';
        });
        exit_code = run_scenarios(counts);
    } catch (const std::exception &e) {
        std::cerr << "error: " << e.what() << '\n';
    }
    geotrace::clear_log_callback();
    geotrace::set_log_level(LogLevel::Warn);
    return exit_code;
}
