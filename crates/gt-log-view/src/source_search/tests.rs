use std::fmt::Write as _;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

use gt_logfile::YearResolution;
use rstest::rstest;

use super::*;
use crate::{FilterEffect, LoadedLog, test_util};

struct Fixture {
    logs: LoadedLogs,
    id: LoadedLogId,
}

impl Fixture {
    fn of(text: &str) -> Self {
        let mut logs = LoadedLogs::default();
        let id = logs
            .push(LoadedLog::new(
                None,
                test_util::parsed_log_of_text(text),
                test_util::association_window(),
            ))
            .id();
        Self { logs, id }
    }

    fn finish(&self, search: &mut SourceSearch, text: &str, scope: SourceSearchScope) {
        search
            .request(&self.logs, text, scope)
            .unwrap()
            .run(&search.shared);
        assert!(search.take_completed());
        assert_eq!(search.status(), &SourceSearchStatus::ShowResults);
    }
}

#[rstest]
#[case::timestamp("2026-01-01", vec![(1, 0..10), (4, 0..10)])]
#[case::unicode("café", vec![(1, 25..30), (1, 31..36)])]
#[case::repeated("aba", vec![(1, 37..40), (1, 41..44)])]
#[case::literal("[x]", vec![(1, 45..48)])]
#[case::raw("\t", vec![(2, 1..2)])]
#[case::structural("reboot", vec![(3, 11..17)])]
#[case::missing("missing", vec![])]
fn source_search_returns_original_physical_spans(
    #[case] text: &str,
    #[case] expected: Vec<(u32, Range<usize>)>,
) {
    let fixture = Fixture::of(SOURCE);
    let mut search = SourceSearch::new(fixture.id);
    fixture.finish(&mut search, text, SourceSearchScope::SearchWholeLog);
    assert_eq!(
        search
            .occurrences()
            .iter()
            .map(|hit| (hit.line_number(), hit.byte_range()))
            .collect::<Vec<_>>(),
        expected
    );
    for hit in search.occurrences() {
        assert_eq!(hit.log(), fixture.id);
        assert_eq!(
            hit.matched_text(&fixture.logs).unwrap().to_lowercase(),
            text.to_lowercase()
        );
    }
    assert!(
        search
            .request(&fixture.logs, text, SourceSearchScope::SearchWholeLog)
            .is_none()
    );
}

#[test]
fn navigation_wraps_and_empty_queries_cancel_pending_work() {
    let fixture = Fixture::of(SOURCE);
    let mut search = SourceSearch::new(fixture.id);
    fixture.finish(&mut search, "aba", SourceSearchScope::SearchWholeLog);
    assert_eq!(search.current_index(), Some(0));
    assert_eq!(search.select_previous().unwrap().byte_range(), 41..44);
    assert_eq!(search.select_next().unwrap().byte_range(), 37..40);
    let work = search
        .request(&fixture.logs, "beta", SourceSearchScope::SearchWholeLog)
        .unwrap();
    assert!(
        search
            .request(&fixture.logs, "", SourceSearchScope::SearchWholeLog)
            .is_none()
    );
    work.run(&search.shared);
    assert!(!search.take_completed());
    assert_eq!(search.status(), &SourceSearchStatus::ReportEmptyQuery);
    assert_eq!(search.select_next(), None);
    assert_eq!(search.select_previous(), None);
}

#[test]
fn obsolete_jobs_and_completions_cannot_replace_newer_results() {
    let fixture = Fixture::of(SOURCE);
    let mut search = SourceSearch::new(fixture.id);
    let first = search
        .request(&fixture.logs, "aba", SourceSearchScope::SearchWholeLog)
        .unwrap();
    let old_result = first.scan(&|| true).unwrap();
    let generation = first.generation;
    let latest = search
        .request(&fixture.logs, "beta", SourceSearchScope::SearchWholeLog)
        .unwrap();
    first.run(&search.shared);
    search.shared.complete(generation, old_result);
    assert!(!search.take_completed());
    latest.run(&search.shared);
    assert!(search.take_completed());
    assert_eq!(
        search.current().unwrap().matched_text(&fixture.logs),
        Some("beta")
    );
    let work = search
        .request(&fixture.logs, "a", SourceSearchScope::SearchWholeLog)
        .unwrap();
    let checks = AtomicUsize::new(0);
    assert_eq!(
        work.scan_in_chunks_of(
            &|| checks.fetch_add(1, Ordering::Relaxed) < 2,
            NonZeroUsize::new(1).expect("positive chunk size"),
        ),
        None
    );
    let shared = Arc::clone(&search.shared);
    drop(search);
    work.run(&shared);
    assert!(shared.result.lock().is_none());
}

#[test]
fn filtered_search_waits_for_scan_landings_and_preserves_selected_source() {
    let mut fixture = Fixture::of(SOURCE);
    let mut search = SourceSearch::new(fixture.id);
    fixture.finish(
        &mut search,
        "2026",
        SourceSearchScope::SearchFilteredEntries,
    );
    search.select_next();
    let selected = search.current().unwrap().clone();
    let old = search
        .request(
            &fixture.logs,
            "beta",
            SourceSearchScope::SearchFilteredEntries,
        )
        .unwrap();
    let (stack, _) = fixture.logs.filter_stack_mut_by_id(fixture.id).unwrap();
    stack.set_live_filter_text("beta");
    assert!(
        search
            .request(
                &fixture.logs,
                "2026",
                SourceSearchScope::SearchFilteredEntries
            )
            .is_none()
    );
    assert_eq!(search.status(), &SourceSearchStatus::AwaitFilters);
    old.run(&search.shared);
    assert!(!search.take_completed());
    fixture
        .logs
        .filter_stack_mut_by_id(fixture.id)
        .unwrap()
        .0
        .wait_for_queries();
    fixture.finish(
        &mut search,
        "2026",
        SourceSearchScope::SearchFilteredEntries,
    );
    assert_eq!(search.current(), Some(&selected));
    assert_eq!(search.occurrences().len(), 1);
    let (stack, _) = fixture.logs.filter_stack_mut_by_id(fixture.id).unwrap();
    stack.set_live_filter_effect(FilterEffect::Map);
    stack.set_live_filter_text("aba");
    stack.wait_for_queries();
    fixture.finish(
        &mut search,
        "2026",
        SourceSearchScope::SearchFilteredEntries,
    );
    let before = fixture
        .logs
        .get_by_id(fixture.id)
        .unwrap()
        .filters()
        .to_stored_stack();
    fixture.finish(&mut search, "reboot", SourceSearchScope::SearchWholeLog);
    assert_eq!(search.current().unwrap().line_number(), 3);
    assert_eq!(
        fixture
            .logs
            .get_by_id(fixture.id)
            .unwrap()
            .filters()
            .to_stored_stack(),
        before
    );
}

#[test]
fn chronology_rebuilds_preserve_source_results_and_unload_cancels_work() {
    let mut fixture = Fixture::of(gt_test_utils::UNRESOLVED_LEAP_DAYS_LOG);
    let mut search = SourceSearch::new(fixture.id);
    fixture.finish(&mut search, "Feb", SourceSearchScope::SearchWholeLog);
    let selected = search.select_previous().unwrap().clone();
    let files = test_util::loaded(Vec::new());
    assert!(
        fixture
            .logs
            .get_mut_by_id(fixture.id)
            .unwrap()
            .resolve_years_as(YearResolution::PlaceLastEntryInYear(2024), &files.view())
    );
    assert!(
        search
            .request(&fixture.logs, "Feb", SourceSearchScope::SearchWholeLog)
            .is_none()
    );
    assert_eq!(search.current(), Some(&selected));
    let work = search
        .request(&fixture.logs, "29", SourceSearchScope::SearchWholeLog)
        .unwrap();
    fixture.logs.remove_by_id(fixture.id);
    assert!(
        search
            .request(&fixture.logs, "29", SourceSearchScope::SearchWholeLog)
            .is_none()
    );
    work.run(&search.shared);
    assert!(!search.take_completed());
    assert_eq!(search.status(), &SourceSearchStatus::ReportUnavailableLog);
    assert_eq!(selected.source_text(&fixture.logs), None);
    let mut empty = SourceSearch::new(fixture.id);
    assert!(empty.update(&fixture.logs, "", SourceSearchScope::SearchWholeLog));
    assert_eq!(empty.status(), &SourceSearchStatus::ReportUnavailableLog);
}

#[rstest]
#[case::kelvin_sign("k", format!("2026-01-01 00:00:00 svc: 300{KELVIN_SIGN} and K\n"), vec![(1, 28..31), (1, 36..37)])]
#[case::long_s("s", format!("2026-01-01 00:00:00 svc: ma{LONG_S}s\n"), vec![(1, 20..21), (1, 27..29), (1, 29..30)])]
#[case::unicode_query("größe", "2026-01-01 00:00:00 svc: Größe GRÖSSE\n".to_owned(), vec![(1, 25..32)])]
fn ascii_fast_path_falls_back_for_unicode_case_folding(
    #[case] query: &str,
    #[case] text: String,
    #[case] expected: Vec<(u32, Range<usize>)>,
) {
    let fixture = Fixture::of(&text);
    let mut search = SourceSearch::new(fixture.id);
    fixture.finish(&mut search, query, SourceSearchScope::SearchWholeLog);
    assert_eq!(
        search
            .occurrences()
            .iter()
            .map(|hit| (hit.line_number(), hit.byte_range()))
            .collect::<Vec<_>>(),
        expected
    );
}

const KELVIN_SIGN: &str = "K";

const LONG_S: &str = "ſ";

#[rstest]
#[case::whole_log(SourceSearchScope::SearchWholeLog)]
#[case::filtered_entries(SourceSearchScope::SearchFilteredEntries)]
fn parallel_chunked_scan_preserves_ascending_line_and_byte_order(#[case] scope: SourceSearchScope) {
    let mut text = String::new();
    for line in 0..10_000_usize {
        if line % 2 == 0 {
            writeln!(text, "2026-01-01 00:00:00 svc: hit alpha HIT {line}").ok();
        } else {
            writeln!(text, "2026-01-01 00:00:00 svc: hit beta HIT {line}").ok();
        }
    }
    let mut fixture = Fixture::of(&text);
    if scope == SourceSearchScope::SearchFilteredEntries {
        let (stack, _) = fixture.logs.filter_stack_mut_by_id(fixture.id).unwrap();
        stack.set_live_filter_text("alpha");
        stack.wait_for_queries();
    }
    let mut search = SourceSearch::new(fixture.id);
    let work = search.request(&fixture.logs, "hit", scope).unwrap();
    let parallel = work.scan(&|| true).unwrap().unwrap();
    let single_chunk = work
        .scan_in_chunks_of(
            &|| true,
            NonZeroUsize::new(usize::MAX).expect("positive chunk size"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(parallel, single_chunk);
    assert!(!parallel.is_empty());
    assert!(parallel.windows(2).all(|pair| {
        let (first, second) = (&pair[0], &pair[1]);
        (first.line_number(), first.byte_range().start)
            < (second.line_number(), second.byte_range().start)
    }));
}

const SOURCE: &str = "2026-01-01 00:00:00 svc: café CAFÉ aba aba [x]\r\n \t\r\n--- Device reboot ---\n2026-01-01 00:00:01 svc: beta\n";
