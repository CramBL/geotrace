//! Throughput of log filter scans and live filter edits over journald-shaped logs.

use std::sync::Arc;

use criterion::{BatchSize, Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_log_view::FilterStack;
use gt_logfile::ParsedLog;
use gt_test_utils::log_fixtures;

#[derive(Clone, Copy)]
enum LogSize {
    Mib100,
    Mib16,
}

impl LogSize {
    const fn approx_bytes(self) -> usize {
        match self {
            Self::Mib16 => 16 * MIB,
            Self::Mib100 => 100 * MIB,
        }
    }
}

impl WorkloadAxis for LogSize {
    const VARIANTS: &'static [Self] = &[Self::Mib16, Self::Mib100];

    fn case_label(self) -> &'static str {
        match self {
            Self::Mib16 => "16_mib",
            Self::Mib100 => "100_mib",
        }
    }
}

#[derive(Clone, Copy)]
enum FilterKind {
    PlainTerms,
    Regex,
}

impl FilterKind {
    const fn is_regex(self) -> bool {
        match self {
            Self::PlainTerms => false,
            Self::Regex => true,
        }
    }

    const fn pattern(self) -> &'static str {
        match self {
            Self::PlainTerms => PLAIN_TERMS,
            Self::Regex => REGEX,
        }
    }
}

impl WorkloadAxis for FilterKind {
    const VARIANTS: &'static [Self] = &[Self::PlainTerms, Self::Regex];

    fn case_label(self) -> &'static str {
        match self {
            Self::PlainTerms => "plain_terms",
            Self::Regex => "regex",
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if synthetic fixture fails to parse"
)]
fn fixture(approx_bytes: usize) -> Arc<ParsedLog> {
    let text = log_fixtures::syslog_journald_log(approx_bytes, 1);
    Arc::new(
        gt_logfile::parse_log(text.into(), log_fixtures::after_the_synthetic_log())
            .expect("the fixture log parses"),
    )
}

fn prepared_stack(log: &Arc<ParsedLog>, kind: FilterKind) -> FilterStack {
    let mut stack = FilterStack::new(Arc::clone(log));
    stack.set_live_filter_regex(kind.is_regex());
    stack
}

fn run_scan(mut stack: FilterStack, pattern: &str) -> FilterStack {
    stack.set_live_filter_text(pattern);
    stack.wait_for_queries();
    stack
}

fn bench_scan(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("filter_scan");
    group.sample_size(10);

    for &size in LogSize::VARIANTS {
        let log = fixture(size.approx_bytes());
        group.throughput(Throughput::Bytes(log.text().len() as u64));

        for &kind in FilterKind::VARIANTS {
            let case = benchmark_case_name!("scan", kind, size);
            let checked = run_scan(prepared_stack(&log, kind), kind.pattern());
            assert!(
                checked.live_filter_error().is_none(),
                "{case} pattern compiles"
            );
            let visible = checked.visible_entries().len();
            assert!(
                visible > 0 && visible < log.entries().len(),
                "{case} narrows entries"
            );
            drop(checked);

            group.bench_function(&case, |bencher| {
                bencher.iter_batched(
                    || prepared_stack(&log, kind),
                    |stack| run_scan(stack, kind.pattern()),
                    BatchSize::PerIteration,
                );
            });
        }
    }

    group.finish();
}

fn bench_live_filter_edit(criterion: &mut Criterion) {
    let size = LogSize::Mib100;
    let log = fixture(size.approx_bytes());
    let case = benchmark_case_name!("refine_plain_terms", size);

    let initial = run_scan(
        prepared_stack(&log, FilterKind::PlainTerms),
        INITIAL_PLAIN_TERMS,
    );
    let initial_visible = initial.visible_entries().len();
    assert!(
        initial_visible > 0 && initial_visible < log.entries().len(),
        "{case} initial filter narrows entries"
    );
    let refined = run_scan(initial, PLAIN_TERMS);
    let refined_visible = refined.visible_entries().len();
    assert!(
        refined_visible > 0 && refined_visible <= initial_visible,
        "{case} refined filter narrows or preserves entries"
    );
    drop(refined);

    let mut group = criterion.benchmark_group("live_filter_edit");
    group.sample_size(20);
    group.throughput(Throughput::Bytes(log.text().len() as u64));
    group.bench_function(&case, |bencher| {
        bencher.iter_batched(
            || {
                run_scan(
                    prepared_stack(&log, FilterKind::PlainTerms),
                    INITIAL_PLAIN_TERMS,
                )
            },
            |stack| run_scan(stack, PLAIN_TERMS),
            BatchSize::PerIteration,
        );
    });
    group.finish();
}

const MIB: usize = 1024 * 1024;
const INITIAL_PLAIN_TERMS: &str = "navsyncd uploaded";
const PLAIN_TERMS: &str = "navsyncd uploaded queue";
const REGEX: &str = r"(gpsd|navsyncd)\[\d+\]: .*(fix|queue)\b";

benchmark_entry_point!(bench_scan, bench_live_filter_edit);
