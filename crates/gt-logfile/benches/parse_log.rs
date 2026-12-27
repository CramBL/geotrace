//! Throughput of parsing journald-shaped logs across sizes, timestamp formats,
//! and year resolution.

use std::sync::Arc;

use criterion::{BatchSize, Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_logfile::{LogFormat, YearResolution};
use gt_test_utils::log_fixtures::{self, SyntheticLogSpec, SyntheticLogTimestamps};

#[derive(Clone, Copy)]
enum LogSize {
    Mib12,
    Mib256,
    Mib64,
}

impl LogSize {
    const fn approx_bytes(self) -> usize {
        match self {
            Self::Mib12 => 12 * MIB,
            Self::Mib64 => 64 * MIB,
            Self::Mib256 => 256 * MIB,
        }
    }
}

impl WorkloadAxis for LogSize {
    // `Mib12` stays below gt-logfile's 16 MiB chunk target and exercises the sequential path.
    const VARIANTS: &'static [Self] = &[Self::Mib12, Self::Mib64, Self::Mib256];

    fn case_label(self) -> &'static str {
        match self {
            Self::Mib12 => "12_mib",
            Self::Mib64 => "64_mib",
            Self::Mib256 => "256_mib",
        }
    }
}

#[derive(Clone, Copy)]
enum TimestampFormat {
    Iso8601Space,
    SyslogShortMicro,
}

impl TimestampFormat {
    const fn synthetic_timestamps(self) -> SyntheticLogTimestamps {
        match self {
            Self::Iso8601Space => SyntheticLogTimestamps::Iso8601Space,
            Self::SyslogShortMicro => SyntheticLogTimestamps::SyslogShortMicro,
        }
    }

    const fn expected_format(self) -> LogFormat {
        match self {
            Self::Iso8601Space => LogFormat::Iso8601Space,
            Self::SyslogShortMicro => LogFormat::SyslogShortMicro,
        }
    }
}

impl WorkloadAxis for TimestampFormat {
    const VARIANTS: &'static [Self] = &[Self::SyslogShortMicro, Self::Iso8601Space];

    fn case_label(self) -> &'static str {
        match self {
            Self::Iso8601Space => "iso8601_space",
            Self::SyslogShortMicro => "syslog_short_micro",
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies synthetic log parses"
)]
fn bench_parse_log(criterion: &mut Criterion) {
    let after_log = log_fixtures::after_the_synthetic_log();
    let mut group = criterion.benchmark_group("parse_log");
    group.sample_size(10);

    for &size in LogSize::VARIANTS {
        let text: Arc<str> = Arc::from(log_fixtures::syslog_journald_log(size.approx_bytes(), 1));
        let case = benchmark_case_name!("parse", size);
        let parsed = gt_logfile::parse_log(Arc::clone(&text).into(), after_log)
            .expect("synthetic journald log parses");
        assert!(!parsed.entries().is_empty(), "{case} entries");
        assert!(parsed.boot_sessions().len() > 1, "{case} boot sessions");
        assert!(parsed.summary_block().is_some(), "{case} summary block");
        assert!(parsed.chronology().is_resolved(), "{case} resolved years");
        assert_eq!(parsed.text().len(), text.len(), "{case} text length");
        drop(parsed);

        group.throughput(Throughput::Bytes(text.len() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_batched(
                || Arc::clone(&text),
                |input| gt_logfile::parse_log(input.into(), after_log),
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies synthetic format log parses"
)]
fn bench_parse_log_formats(criterion: &mut Criterion) {
    let after_log = log_fixtures::after_the_synthetic_log();
    let size = LogSize::Mib64;
    let mut group = criterion.benchmark_group("parse_log_formats");
    group.sample_size(10);

    for &format in TimestampFormat::VARIANTS {
        let text: Arc<str> = Arc::from(log_fixtures::synthetic_journald_log(SyntheticLogSpec {
            approx_bytes: size.approx_bytes(),
            seed: 1,
            timestamps: format.synthetic_timestamps(),
        }));
        let case = benchmark_case_name!("parse", format, size);
        let parsed = gt_logfile::parse_log(Arc::clone(&text).into(), after_log)
            .expect("synthetic log parses");
        assert_eq!(parsed.format(), format.expected_format(), "{case} format");
        assert!(parsed.chronology().is_resolved(), "{case} resolved years");
        assert_eq!(parsed.text().len(), text.len(), "{case} text length");
        drop(parsed);

        group.throughput(Throughput::Bytes(text.len() as u64));
        group.bench_function(&case, |bencher| {
            bencher.iter_batched(
                || Arc::clone(&text),
                |input| gt_logfile::parse_log(input.into(), after_log),
                BatchSize::PerIteration,
            );
        });
    }

    group.finish();
}

#[expect(
    clippy::expect_used,
    reason = "benchmark pre-measurement check verifies year resolution succeeds"
)]
fn bench_resolve_years(criterion: &mut Criterion) {
    let after_log = log_fixtures::after_the_synthetic_log();
    let size = LogSize::Mib64;
    let text = log_fixtures::syslog_journald_log(size.approx_bytes(), 1);
    let parsed =
        gt_logfile::parse_log(text.into(), after_log).expect("synthetic journald log parses");
    let case = benchmark_case_name!("infer", size);
    let resolved = parsed
        .resolve_years_as(YearResolution::Infer)
        .expect("year resolution succeeds");
    assert!(resolved.chronology().is_resolved(), "{case} resolved years");
    assert_eq!(
        resolved.entries().len(),
        parsed.entries().len(),
        "{case} entries"
    );
    drop(resolved);

    let mut group = criterion.benchmark_group("resolve_years");
    group.sample_size(10);
    group.throughput(Throughput::Elements(parsed.entries().len() as u64));
    group.bench_function(&case, |bencher| {
        bencher.iter_with_large_drop(|| parsed.resolve_years_as(YearResolution::Infer));
    });
    group.finish();
}

const MIB: usize = 1024 * 1024;

benchmark_entry_point!(
    bench_parse_log,
    bench_parse_log_formats,
    bench_resolve_years
);
