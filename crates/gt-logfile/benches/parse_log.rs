//! Throughput of parsing journald-shaped logs across single-chunk and multi-chunk sizes.

use std::sync::Arc;

use criterion::{BatchSize, Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_test_utils::log_fixtures;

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

const MIB: usize = 1024 * 1024;

benchmark_entry_point!(bench_parse_log);
