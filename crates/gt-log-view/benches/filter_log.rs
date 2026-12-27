//! Throughput of log filter scans, structured filters, source search, visible
//! entry composition, and clock tick computation over journald-shaped logs.

use std::sync::Arc;
use std::thread;

use criterion::{BatchSize, Criterion, Throughput};
use gt_bench_util::{WorkloadAxis, benchmark_case_name, benchmark_entry_point};
use gt_log_view::{
    ClockTicks, FilterScope, FilterStack, LoadedLog, LoadedLogs, SourceSearch, SourceSearchScope,
    SourceSearchStatus, TableFilterApplication, VisibleEntries,
};
use gt_logfile::{HostnameColumn, ParsedLog};
use gt_test_utils::log_fixtures;
use gt_types::AssociationWindow;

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

#[derive(Clone, Copy)]
enum StructuredKind {
    Hostname,
    Service,
}

impl StructuredKind {
    const fn scope(self) -> FilterScope {
        match self {
            Self::Hostname => FilterScope::Hostname,
            Self::Service => FilterScope::Service,
        }
    }

    const fn value(self) -> &'static str {
        match self {
            Self::Hostname => log_fixtures::PRIMARY_SYNTHETIC_HOSTNAME,
            Self::Service => SERVICE_FILTER,
        }
    }
}

impl WorkloadAxis for StructuredKind {
    const VARIANTS: &'static [Self] = &[Self::Service, Self::Hostname];

    fn case_label(self) -> &'static str {
        match self {
            Self::Hostname => "hostname",
            Self::Service => "service",
        }
    }
}

#[derive(Clone, Copy)]
enum SearchScopeAxis {
    FilteredEntries,
    WholeLog,
}

impl SearchScopeAxis {
    const fn scope(self) -> SourceSearchScope {
        match self {
            Self::FilteredEntries => SourceSearchScope::SearchFilteredEntries,
            Self::WholeLog => SourceSearchScope::SearchWholeLog,
        }
    }
}

impl WorkloadAxis for SearchScopeAxis {
    const VARIANTS: &'static [Self] = &[Self::WholeLog, Self::FilteredEntries];

    fn case_label(self) -> &'static str {
        match self {
            Self::FilteredEntries => "filtered_entries",
            Self::WholeLog => "whole_log",
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if synthetic fixture fails to parse"
)]
fn parse_fixture(approx_bytes: usize) -> ParsedLog {
    let text = log_fixtures::syslog_journald_log(approx_bytes, 1);
    gt_logfile::parse_log(text.into(), log_fixtures::after_the_synthetic_log())
        .expect("the fixture log parses")
}

fn fixture(approx_bytes: usize) -> Arc<ParsedLog> {
    Arc::new(parse_fixture(approx_bytes))
}

#[expect(
    clippy::expect_used,
    reason = "benchmark setup fails immediately if synthetic hostname fixture fails to parse"
)]
fn fixture_with_hostnames(approx_bytes: usize) -> Arc<ParsedLog> {
    let text = log_fixtures::syslog_journald_log_with_hostnames(approx_bytes, 1);
    let parsed = gt_logfile::parse_log(text.into(), log_fixtures::after_the_synthetic_log())
        .expect("the hostname fixture log parses");
    assert_eq!(parsed.hostname_column(), HostnameColumn::Present);
    Arc::new(parsed)
}

fn prepared_stack(log: &Arc<ParsedLog>, kind: FilterKind) -> FilterStack {
    let mut stack = FilterStack::new(Arc::clone(log));
    stack.set_live_filter_regex(kind.is_regex());
    stack
}

fn prepared_structured_stack(log: &Arc<ParsedLog>, kind: StructuredKind) -> FilterStack {
    let mut stack = FilterStack::new(Arc::clone(log));
    stack.set_live_filter_scope(kind.scope());
    stack
}

fn run_scan(mut stack: FilterStack, pattern: &str) -> FilterStack {
    stack.set_live_filter_text(pattern);
    stack.wait_for_queries();
    stack
}

fn run_source_search(
    logs: &LoadedLogs,
    mut search: SourceSearch,
    query: &str,
    scope: SourceSearchScope,
) -> SourceSearch {
    search.update(logs, query, scope);
    while matches!(search.status(), SourceSearchStatus::AwaitSearch) {
        thread::yield_now();
        search.update(logs, query, scope);
    }
    search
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

fn bench_structured_scan(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("structured_filter_scan");
    group.sample_size(10);

    for &size in LogSize::VARIANTS {
        let log = fixture_with_hostnames(size.approx_bytes());
        group.throughput(Throughput::Elements(log.entries().len() as u64));

        for &kind in StructuredKind::VARIANTS {
            let case = benchmark_case_name!("scan", kind, size);
            let checked = run_scan(prepared_structured_stack(&log, kind), kind.value());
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
                    || prepared_structured_stack(&log, kind),
                    |stack| run_scan(stack, kind.value()),
                    BatchSize::PerIteration,
                );
            });
        }
    }

    group.finish();
}

fn bench_source_search(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("source_search");
    group.sample_size(10);

    for &size in LogSize::VARIANTS {
        let parsed = parse_fixture(size.approx_bytes());
        let bytes = parsed.text().len() as u64;
        let mut logs = LoadedLogs::default();
        let id = logs
            .push(LoadedLog::new(None, parsed, AssociationWindow::ZERO))
            .id();
        if let Some((stack, _)) = logs.filter_stack_mut_by_id(id) {
            stack.set_live_filter_text(INITIAL_PLAIN_TERMS);
            stack.wait_for_queries();
        }
        group.throughput(Throughput::Bytes(bytes));

        for &scope_axis in SearchScopeAxis::VARIANTS {
            let case = benchmark_case_name!("search", scope_axis, size);
            let checked = run_source_search(
                &logs,
                SourceSearch::new(id),
                SOURCE_SEARCH_QUERY,
                scope_axis.scope(),
            );
            assert_eq!(
                checked.status(),
                &SourceSearchStatus::ShowResults,
                "{case} completes"
            );
            assert!(!checked.occurrences().is_empty(), "{case} finds matches");
            drop(checked);

            group.bench_function(&case, |bencher| {
                bencher.iter_batched(
                    || SourceSearch::new(id),
                    |search| {
                        run_source_search(&logs, search, SOURCE_SEARCH_QUERY, scope_axis.scope())
                    },
                    BatchSize::PerIteration,
                );
            });
        }
    }

    group.finish();
}

fn bench_recompose_and_clock_ticks(criterion: &mut Criterion) {
    let size = LogSize::Mib100;
    let log = fixture(size.approx_bytes());

    let mut recompose_group = criterion.benchmark_group("recompose_visible");
    recompose_group.sample_size(20);
    let paused_stack = || {
        let mut stack = run_scan(
            prepared_stack(&log, FilterKind::PlainTerms),
            INITIAL_PLAIN_TERMS,
        );
        let chip = stack.add_live_filter_as_chip();
        assert!(chip.is_some(), "single table chip added");
        stack.set_table_application(TableFilterApplication::Paused);
        stack
    };
    let mut checked_stack = paused_stack();
    checked_stack.set_table_application(TableFilterApplication::Active);
    let matching_count = checked_stack.visible_entries().len();
    assert!(
        matching_count > 0 && matching_count < log.entries().len(),
        "chip narrows entries"
    );
    drop(checked_stack);

    let recompose_case = benchmark_case_name!("single_condition", size);
    recompose_group.throughput(Throughput::Elements(matching_count as u64));
    recompose_group.bench_function(&recompose_case, |bencher| {
        bencher.iter_batched(
            paused_stack,
            |mut stack| {
                stack.set_table_application(TableFilterApplication::Active);
                stack
            },
            BatchSize::PerIteration,
        );
    });
    recompose_group.finish();

    let all_visible = VisibleEntries::All {
        entry_count: log.entries().len(),
    };
    let ticks_case = benchmark_case_name!("all_entries", size);
    let checked = ClockTicks::of(&log, &all_visible);
    assert!(
        !checked.day_dividers().is_empty(),
        "{ticks_case} spans multiple days"
    );
    drop(checked);

    let mut ticks_group = criterion.benchmark_group("clock_ticks");
    ticks_group.sample_size(20);
    ticks_group.throughput(Throughput::Elements(log.entries().len() as u64));
    ticks_group.bench_function(&ticks_case, |bencher| {
        bencher.iter_with_large_drop(|| ClockTicks::of(&log, &all_visible));
    });
    ticks_group.finish();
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
const SERVICE_FILTER: &str = "navsyncd";
const SOURCE_SEARCH_QUERY: &str = "queue empty";

benchmark_entry_point!(
    bench_scan,
    bench_structured_scan,
    bench_source_search,
    bench_recompose_and_clock_ticks,
    bench_live_filter_edit
);
