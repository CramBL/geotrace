use egui::{Color32, Event, Key, Modifiers, Popup, Role, Shape};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use gt_pending_writes::WriteAccess;
use gt_store::{NavPointTimeRange, RecordingEntry};
use gt_test_utils::{By, TestHarness};
use gt_ui_theme::MIDDLE_DOT;
use jiff::civil::{Date, DateTime};
use jiff::tz::Offset;
use rstest::rstest;

use super::super::filters::{
    EDITING_DATE_MESSAGE, INVALID_DATE_FORMAT_MESSAGE, INVALID_POINT_COUNT_MESSAGE,
    POINT_COUNT_OVERFLOW_MESSAGE, PREVIOUS_RANGE_APPLIED_NOTE, REVERSED_DATE_RANGE_MESSAGE,
    REVERSED_POINT_COUNT_MESSAGE, RangeBound, UNAVAILABLE_SUCCESSOR_DATE_MESSAGE, UtcEndBound,
    UtcStartBound,
};
use super::{
    CLEAR_RANGE_FILTERS_LABEL, CLEAR_SEARCH_AND_FILTERS_LABEL, CLEAR_SEARCH_LABEL, DATE_FROM_LABEL,
    DATE_FROM_PICKER_LABEL, DATE_TO_LABEL, DATE_TO_PICKER_LABEL, EMPTY_HISTORY_LABEL,
    FILTERS_LABEL, HistoryHarness, HistorySort, MAX_POINTS_LABEL, MIN_POINTS_LABEL,
    NO_MATCHING_RECORDINGS_LABEL, SEARCH_RECORDINGS_LABEL, SortColumn, SortDirection, listing,
};

#[derive(Clone, Copy)]
struct RecordingSpec<'a> {
    identity: &'a str,
    title: Option<&'a str>,
    device: Option<&'a str>,
    started_utc: Option<DateTime>,
    nav_point_count: u64,
    size_bytes: u64,
}

impl RecordingSpec<'_> {
    fn build(self) -> RecordingEntry {
        let mut entry = listing::entry_with_identity(self.identity);
        entry.title = self.title.map(str::to_owned);
        entry.device = self.device.map(str::to_owned);
        entry.meta.time_range = self.started_utc.map(|start| {
            let start_us = Offset::UTC
                .to_timestamp(start)
                .expect("valid test timestamp")
                .as_microsecond();
            NavPointTimeRange::covering(&[start_us, start_us + 60_000_000]).expect("time range")
        });
        entry.meta.nav_point_count = self.nav_point_count;
        entry.meta.gtd_size_bytes = self.size_bytes;
        entry
    }
}

fn filter_test_entries() -> Vec<RecordingEntry> {
    vec![
        RecordingSpec {
            identity: "auto:zero_points.gtd",
            title: Some("Zero point probe"),
            device: Some("Bench logger"),
            started_utc: None,
            nav_point_count: 0,
            size_bytes: 512,
        }
        .build(),
        RecordingSpec {
            identity: "auto:day_start.gtd",
            title: Some("Morning harbor"),
            device: Some("Rover A"),
            started_utc: Some(Date::constant(2024, 5, 10).at(0, 0, 0, 0)),
            nav_point_count: 100,
            size_bytes: 1_024,
        }
        .build(),
        RecordingSpec {
            identity: "auto:day_final_us.gtd",
            title: Some("Late night run"),
            device: Some("Rover B"),
            started_utc: Some(Date::constant(2024, 5, 10).at(23, 59, 59, 999_999_000)),
            nav_point_count: 250,
            size_bytes: 2_048,
        }
        .build(),
        RecordingSpec {
            identity: "auto:next_midnight.gtd",
            title: Some("Next day start"),
            device: Some("Rover C"),
            started_utc: Some(Date::constant(2024, 5, 11).at(0, 0, 0, 0)),
            nav_point_count: 500,
            size_bytes: 4_096,
        }
        .build(),
    ]
}

fn settled_filter_harness(entries: Vec<RecordingEntry>) -> TestHarness<'static, HistoryHarness> {
    let mut state = super::history_harness(entries);
    state.write_access = WriteAccess::Owner;
    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 560.0))
        .ui_state(super::show_history, state);
    for _ in 0..6 {
        h.run();
    }
    h
}

struct FieldReplacement<'a> {
    label: &'a str,
    value: &'a str,
}

fn replace_text_field(
    h: &mut TestHarness<'_, HistoryHarness>,
    FieldReplacement { label, value }: FieldReplacement<'_>,
) {
    h.inner.get_by_label(label).click();
    h.inner.run_steps(2);
    h.inner.input_mut().events.push(Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    });
    if value.is_empty() {
        h.inner.input_mut().events.push(Event::Key {
            key: Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
    } else {
        h.inner
            .input_mut()
            .events
            .push(Event::Text(value.to_owned()));
    }
    h.inner.run_steps(2);
}

fn has_stroke_around_rect(
    h: &TestHarness<'_, HistoryHarness>,
    rect: egui::Rect,
    color: Color32,
) -> bool {
    h.inner.output().shapes.iter().any(|clipped| {
        matches!(
            &clipped.shape,
            Shape::Rect(rect_shape)
                if rect_shape.stroke.color == color
                    && rect_shape.stroke.width > 0.0
                    && (rect_shape.rect.left() - rect.left()).abs() <= 2.0
                    && (rect_shape.rect.right() - rect.right()).abs() <= 2.0
                    && (rect_shape.rect.top() - rect.top()).abs() <= 2.0
                    && (rect_shape.rect.bottom() - rect.bottom()).abs() <= 2.0
        )
    })
}

#[test]
fn point_count_filter_handles_zero_equal_reversed_overflow_and_deliberate_clear() {
    let mut h = settled_filter_harness(filter_test_entries());
    h.inner.get_by_label(FILTERS_LABEL).click();
    h.inner.run_steps(2);

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MIN_POINTS_LABEL,
            value: "0",
        },
    );
    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MAX_POINTS_LABEL,
            value: "0",
        },
    );
    h.inner.get_by_label("Filters (2)");
    h.inner.get_by_label("1 of 4 recordings");
    h.inner.get_by_label("Zero point probe");
    assert!(h.inner.query_by_label("Morning harbor").is_none());

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MIN_POINTS_LABEL,
            value: "100",
        },
    );
    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MAX_POINTS_LABEL,
            value: "300",
        },
    );
    h.inner.get_by_label("2 of 4 recordings");
    h.inner.get_by_label("Morning harbor");
    h.inner.get_by_label("Late night run");
    assert!(h.inner.query_by_label("Zero point probe").is_none());
    assert!(h.inner.query_by_label("Next day start").is_none());

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MIN_POINTS_LABEL,
            value: "400",
        },
    );
    let dark_mode = h.inner.ctx.global_style().visuals.dark_mode;
    let error_color = gt_ui_theme::error_indicator(dark_mode);
    let min_rect = h.inner.get_by_label(MIN_POINTS_LABEL).rect();
    let max_rect = h.inner.get_by_label(MAX_POINTS_LABEL).rect();
    assert!(has_stroke_around_rect(&h, min_rect, error_color));
    assert!(has_stroke_around_rect(&h, max_rect, error_color));
    h.inner.get_by_label_contains(REVERSED_POINT_COUNT_MESSAGE);
    h.inner.get_by_label(PREVIOUS_RANGE_APPLIED_NOTE);
    let filters_button = h.inner.get_by_label("Filters (2)");
    assert!(has_stroke_around_rect(
        &h,
        filters_button.rect(),
        error_color
    ));
    assert_eq!(
        filters_button.accesskit_node().description().as_deref(),
        Some("Points: 100–300\nA filter input is invalid and the previous range stays applied.")
    );
    h.inner.get_by_label("2 of 4 recordings");
    h.inner.get_by_label("Morning harbor");
    h.inner.get_by_label("Late night run");

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MIN_POINTS_LABEL,
            value: "abc",
        },
    );
    h.inner.get_by_label_contains(INVALID_POINT_COUNT_MESSAGE);
    h.inner.get_by_label("2 of 4 recordings");

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MIN_POINTS_LABEL,
            value: "999999999999999999999",
        },
    );
    h.inner.get_by_label_contains(POINT_COUNT_OVERFLOW_MESSAGE);
    h.inner.get_by_label("2 of 4 recordings");

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MIN_POINTS_LABEL,
            value: "",
        },
    );
    assert!(
        h.inner
            .query_by_label(PREVIOUS_RANGE_APPLIED_NOTE)
            .is_none()
    );
    h.inner.get_by_label("Filters (1)");
    h.inner.get_by_label("3 of 4 recordings");
    h.inner.get_by_label("Zero point probe");
    h.inner.get_by_label("Morning harbor");
    h.inner.get_by_label("Late night run");
    assert!(h.inner.query_by_label("Next day start").is_none());
}

#[test]
fn utc_start_date_filter_includes_final_microsecond_excludes_next_midnight_and_handles_errors() {
    let mut h = settled_filter_harness(filter_test_entries());
    h.inner.get_by_label(FILTERS_LABEL).click();
    h.inner.run_steps(2);

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_FROM_LABEL,
            value: "2024-05-10",
        },
    );
    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_TO_LABEL,
            value: "2024-05-10",
        },
    );
    h.inner.get_by_label("Filters (2)");
    h.inner.get_by_label("2 of 4 recordings");
    h.inner.get_by_label("Morning harbor");
    h.inner.get_by_label("Late night run");
    assert!(h.inner.query_by_label("Zero point probe").is_none());
    assert!(h.inner.query_by_label("Next day start").is_none());

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_TO_LABEL,
            value: "2024-05-",
        },
    );
    let dark_mode = h.inner.ctx.global_style().visuals.dark_mode;
    let amber = gt_ui_theme::warning_amber(dark_mode);
    let to_rect = h.inner.get_by_label(DATE_TO_LABEL).rect();
    assert!(has_stroke_around_rect(&h, to_rect, amber));
    h.inner.get_by_label_contains(EDITING_DATE_MESSAGE);
    h.inner.get_by_label(PREVIOUS_RANGE_APPLIED_NOTE);
    h.inner.get_by_label("2 of 4 recordings");

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_TO_LABEL,
            value: "2024-05-09",
        },
    );
    h.inner.get_by_label_contains(REVERSED_DATE_RANGE_MESSAGE);
    h.inner.get_by_label(PREVIOUS_RANGE_APPLIED_NOTE);
    h.inner.get_by_label("2 of 4 recordings");

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_TO_LABEL,
            value: "9999-12-31",
        },
    );
    h.inner
        .get_by_label_contains(UNAVAILABLE_SUCCESSOR_DATE_MESSAGE);
    h.inner.get_by_label(PREVIOUS_RANGE_APPLIED_NOTE);
    h.inner.get_by_label("2 of 4 recordings");

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_TO_LABEL,
            value: "bad-date",
        },
    );
    h.inner.get_by_label_contains(INVALID_DATE_FORMAT_MESSAGE);
    h.inner.get_by_label("2 of 4 recordings");

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_TO_LABEL,
            value: "",
        },
    );
    h.inner.get_by_label("Filters (1)");
    h.inner.get_by_label("3 of 4 recordings");
    h.inner.get_by_label("Morning harbor");
    h.inner.get_by_label("Late night run");
    h.inner.get_by_label("Next day start");
    assert!(h.inner.query_by_label("Zero point probe").is_none());
}

#[test]
fn reversing_upper_bound_outlines_both_fields_on_same_frame_while_other_range_is_invalid() {
    let mut h = settled_filter_harness(filter_test_entries());
    h.inner.get_by_label(FILTERS_LABEL).click();
    h.inner.run_steps(2);

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_FROM_LABEL,
            value: "bad-date",
        },
    );
    replace_text_field(
        &mut h,
        FieldReplacement {
            label: MIN_POINTS_LABEL,
            value: "200",
        },
    );
    h.inner.get_by_label(MAX_POINTS_LABEL).click();
    h.inner.run_steps(2);
    h.inner.event(Event::Text("100".to_owned()));
    h.step();

    let dark_mode = h.inner.ctx.global_style().visuals.dark_mode;
    let error_color = gt_ui_theme::error_indicator(dark_mode);
    let min_rect = h.inner.get_by_label(MIN_POINTS_LABEL).rect();
    let max_rect = h.inner.get_by_label(MAX_POINTS_LABEL).rect();
    assert!(has_stroke_around_rect(&h, min_rect, error_color));
    assert!(has_stroke_around_rect(&h, max_rect, error_color));

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_FROM_LABEL,
            value: "2024-05-11",
        },
    );
    h.inner.get_by_label(DATE_TO_LABEL).click();
    h.inner.run_steps(2);
    h.inner.event(Event::Text("2024-05-10".to_owned()));
    h.step();

    let from_rect = h.inner.get_by_label(DATE_FROM_LABEL).rect();
    let to_rect = h.inner.get_by_label(DATE_TO_LABEL).rect();
    assert!(has_stroke_around_rect(&h, from_rect, error_color));
    assert!(has_stroke_around_rect(&h, to_rect, error_color));
}

#[test]
fn date_picker_and_text_input_synchronize_bidirectionally() {
    let mut h = settled_filter_harness(filter_test_entries());
    h.inner.get_by_label(FILTERS_LABEL).click();
    h.inner.run_steps(2);

    replace_text_field(
        &mut h,
        FieldReplacement {
            label: DATE_FROM_LABEL,
            value: "2024-05-10",
        },
    );
    assert_eq!(
        h.inner
            .get_by_label(DATE_FROM_PICKER_LABEL)
            .accesskit_node()
            .value()
            .as_deref(),
        Some("2024-05-10")
    );

    h.inner.get_by_label(DATE_FROM_PICKER_LABEL).click();
    h.inner.run_steps(2);
    assert!(h.inner.query_all_by_value("2024").next().is_some());
    assert!(h.inner.query_all_by_value("May").next().is_some());
    h.inner.get_by_label("Save");

    h.inner.get_by_label(">").click();
    h.inner.run_steps(2);
    h.inner.get_by_label("Save").click();
    h.inner.run_steps(2);

    assert!(Popup::is_any_open(&h.inner.ctx));
    assert_eq!(
        h.state().window.filters.dates().draft(RangeBound::Lower),
        "2024-05-11"
    );
    assert_eq!(
        h.state()
            .window
            .filters
            .dates()
            .applied()
            .from()
            .map(UtcStartBound::date),
        Some(Date::constant(2024, 5, 11))
    );
    h.inner.get_by_label("1 of 4 recordings");
    h.inner.get_by_label("Next day start");
    assert!(h.inner.query_by_label("Morning harbor").is_none());

    h.inner.get_by_label(DATE_TO_PICKER_LABEL).click();
    h.inner.run_steps(2);
    h.inner.get_by_label("Save").click();
    h.inner.run_steps(2);

    assert_eq!(
        h.state().window.filters.dates().draft(RangeBound::Upper),
        "2024-05-11"
    );
    assert_eq!(
        h.state()
            .window
            .filters
            .dates()
            .applied()
            .to()
            .map(UtcEndBound::date),
        Some(Date::constant(2024, 5, 11))
    );
    h.inner.get_by_label("Filters (2)");
}

#[test]
fn escape_dismisses_date_picker_before_filters_popover_and_history_window() {
    let mut h = settled_filter_harness(filter_test_entries());
    h.inner.get_by_label(FILTERS_LABEL).click();
    h.inner.run_steps(2);
    h.inner.get_by_label(DATE_TO_PICKER_LABEL).click();
    h.inner.run_steps(2);
    h.inner.get_by_label("Save");

    h.inner.key_press(Key::Escape);
    h.inner.run_steps(2);
    assert!(h.inner.query_by_label("Save").is_none());
    assert!(Popup::is_any_open(&h.inner.ctx));
    assert!(h.state().window.open);

    h.inner.key_press(Key::Escape);
    h.inner.run_steps(2);
    assert!(!Popup::is_any_open(&h.inner.ctx));
    assert!(h.state().window.open);

    h.inner.key_press(Key::Escape);
    h.inner.run_steps(2);
    assert!(!h.state().window.open);
}

#[rstest]
#[case::search_only(Some("no-such-recording"), None, CLEAR_SEARCH_LABEL)]
#[case::range_only(None, Some("99999"), CLEAR_RANGE_FILTERS_LABEL)]
#[case::combined_search_and_range(Some("harbor"), Some("99999"), CLEAR_SEARCH_AND_FILTERS_LABEL)]
fn no_matches_empty_state_is_distinct_clears_active_filters_and_preserves_columns_and_sort(
    #[case] search: Option<&str>,
    #[case] min_points: Option<&str>,
    #[case] expected_clear_label: &str,
) {
    let mut h = settled_filter_harness(filter_test_entries());

    super::click_header(&h, SortColumn::Points.title());
    h.inner.run_steps(4);
    let expected_sort = HistorySort {
        column: SortColumn::Points,
        direction: SortDirection::Descending,
    };
    assert_eq!(h.state().window.sort, expected_sort);
    let settled_headers: Vec<(String, egui::Rect)> = [
        SortColumn::Recording,
        SortColumn::Started,
        SortColumn::Duration,
        SortColumn::Points,
        SortColumn::Size,
    ]
    .into_iter()
    .map(|column| {
        (
            column.title().to_owned(),
            super::header_node(&h, column.title()).rect(),
        )
    })
    .collect();

    if let Some(query) = search {
        replace_text_field(
            &mut h,
            FieldReplacement {
                label: SEARCH_RECORDINGS_LABEL,
                value: query,
            },
        );
    }
    if let Some(min) = min_points {
        h.inner.get_by_label(FILTERS_LABEL).click();
        h.inner.run_steps(2);
        replace_text_field(
            &mut h,
            FieldReplacement {
                label: MIN_POINTS_LABEL,
                value: min,
            },
        );
        replace_text_field(
            &mut h,
            FieldReplacement {
                label: DATE_FROM_LABEL,
                value: "bad-date",
            },
        );
        h.inner.key_press(Key::Escape);
        h.inner.run_steps(2);
    }

    h.inner.get_by_label("0 of 4 recordings");
    let heading_bottom = h
        .inner
        .get_by_label_contains(NO_MATCHING_RECORDINGS_LABEL)
        .rect()
        .bottom();
    assert!(h.inner.query_by_label(EMPTY_HISTORY_LABEL).is_none());
    h.inner
        .get_by_label(format!("4 recordings {MIDDLE_DOT} 7.5 KB").as_str());

    h.inner
        .query_all(By::new().role(Role::Button).label(expected_clear_label))
        .find(|node| node.rect().top() > heading_bottom)
        .expect("empty-state clear button with scope-specific label")
        .click();
    h.inner.run_steps(4);

    assert!(h.state().window.filters.search().is_empty());
    assert!(
        h.state()
            .window
            .filters
            .points()
            .draft(RangeBound::Lower)
            .is_empty()
    );
    assert!(
        h.state()
            .window
            .filters
            .points()
            .draft(RangeBound::Upper)
            .is_empty()
    );
    assert!(
        h.state()
            .window
            .filters
            .dates()
            .draft(RangeBound::Lower)
            .is_empty()
    );
    assert!(
        h.state()
            .window
            .filters
            .dates()
            .draft(RangeBound::Upper)
            .is_empty()
    );
    assert!(!h.state().window.filters.applied().is_active());
    assert_eq!(h.state().window.sort, expected_sort);

    h.inner.get_by_label("4 recordings");
    h.inner.get_by_label("Morning harbor");
    h.inner.get_by_label("Next day start");
    assert!(
        h.inner
            .query_by_label_contains(NO_MATCHING_RECORDINGS_LABEL)
            .is_none()
    );

    for (title, before_rect) in settled_headers {
        let after_rect = super::header_node(&h, &title).rect();
        assert!(
            (after_rect.left() - before_rect.left()).abs() <= 1.0
                && (after_rect.width() - before_rect.width()).abs() <= 1.0,
            "column {title:?} width shifted across no-matches empty state: before={before_rect:?}, after={after_rect:?}"
        );
    }
}

#[test]
fn genuinely_empty_history_stays_separate_from_no_matches_state() {
    let h = settled_filter_harness(Vec::new());

    h.inner.get_by_label(EMPTY_HISTORY_LABEL);
    assert!(
        h.inner
            .query_by_label_contains(NO_MATCHING_RECORDINGS_LABEL)
            .is_none()
    );
    for clear_label in [
        CLEAR_SEARCH_LABEL,
        CLEAR_RANGE_FILTERS_LABEL,
        CLEAR_SEARCH_AND_FILTERS_LABEL,
    ] {
        assert!(h.inner.query_by_label(clear_label).is_none());
    }
}
