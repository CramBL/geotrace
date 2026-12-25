use super::*;
use crate::app::log_viewer::line_table::SourceRequest;

#[rstest]
#[case::single_entry(vec![CLICKED_ENTRY])]
#[case::multiple_entries(vec![CLICKED_ENTRY, CLICKED_ENTRY + 1])]
fn hidden_first_glyph_entries_reveal_exact_targets_and_return_to_filtered_results(
    #[case] entries: Vec<usize>,
    #[values(false, true)] source_reveal: bool,
) {
    let text = long_log(LONG_LOG_ENTRIES)
        .replace("navsyncd: entry", "navsyncd: keep entry")
        .replace("keep entry 120\n", "hidden entry 120\n");
    let mut harness = harness_of(Vec::new(), &[("long.log", &text)]);
    type_into_live_filter(&mut harness, "keep");
    let scroll = TableScroll::of(&harness);
    let id = harness.state().first_loaded_log();
    if source_reveal {
        let state = harness.state_mut();
        let log = state.logs.get_by_id(id).unwrap();
        state
            .viewer
            .navigate_to_source(log, id, SourceRequest::NavigateToEntry(CLICKED_ENTRY));
        harness.run_steps(3);
        harness.get_by_label("navsyncd: hidden entry 120");
    }
    harness.state_mut().viewer.active_state_mut().scroll_to_row = Some(10);
    harness.run_steps(3);
    let return_offset = if source_reveal {
        0.0
    } else {
        scroll.offset_px(&harness)
    };
    let visible = harness
        .state()
        .shown_log()
        .unwrap()
        .filters()
        .visible_entries()
        .clone();
    harness.state_mut().clicked_glyph = Some(LogMatchGlyph {
        log: id,
        color: LogMatchColor::LiveFilter,
        entry_indices: entries.clone(),
    });
    harness.run_steps(3);

    harness.get_by_label("navsyncd: hidden entry 120");
    assert_eq!(
        harness
            .state()
            .viewer
            .active_state()
            .source_reveal
            .unwrap()
            .entry_index(),
        Some(CLICKED_ENTRY)
    );
    assert_eq!(
        *harness
            .state()
            .shown_log()
            .unwrap()
            .filters()
            .visible_entries(),
        visible
    );
    assert_eq!(match_count(&harness), "199 of 200");
    harness.get_by_label(source_navigation_ui::REVEAL_LABEL);
    let back = harness.get_by_label(source_navigation_ui::RETURN_LABEL);
    assert!(
        harness.ctx.content_rect().contains_rect(back.rect()),
        "Return {:?}",
        back.rect()
    );
    back.click();
    harness.run_steps(3);
    assert_eq!(harness.state().viewer.active_state().source_reveal, None);
    assert!((scroll.offset_px(&harness) - return_offset).abs() < SCROLL_READING_TOLERANCE_PX);
}

#[rstest]
fn visible_first_glyph_entries_scroll_to_exact_source_rows(
    #[values(false, true)] structural: bool,
) {
    let text: String = (0..LONG_LOG_ENTRIES)
        .map(|index| {
            let separator = if index == CLICKED_ENTRY {
                "--- Device reboot ---\n"
            } else {
                ""
            };
            format!(
                "{separator}{} navsyncd: entry {index}\n",
                (log_start() + SignedDuration::from_hours(index as i64))
                    .strftime(super::super::TIMESTAMP_FORMAT)
            )
        })
        .collect();
    let mut harness = harness_of(Vec::new(), &[("days.log", &text)]);
    harness.state_mut().viewer.show_structural_lines = structural;
    harness.run_steps(3);
    let first_time = long_log_entry_timestamp(0);
    let first_y = harness.get_by_label(&first_time).rect().top();
    let row_height = harness.ctx.global_style().spacing.interact_size.y;
    let id = harness.state().first_loaded_log();
    let state = harness.state_mut();
    let log = state.logs.get_by_id(id).unwrap();
    let first_row = state
        .viewer
        .table_rows(log, id)
        .row_of_exact_entry(0)
        .unwrap();
    let target_row = state
        .viewer
        .table_rows(log, id)
        .row_of_exact_entry(CLICKED_ENTRY)
        .unwrap();
    assert!(target_row > CLICKED_ENTRY + 2);
    harness.state_mut().clicked_glyph = Some(LogMatchGlyph {
        log: id,
        color: LogMatchColor::LiveFilter,
        entry_indices: vec![CLICKED_ENTRY, CLICKED_ENTRY + 1],
    });
    harness.run_steps(3);

    let target_time = format!(
        " {}",
        (log_start() + SignedDuration::from_hours(CLICKED_ENTRY as i64))
            .strftime(super::super::TIMESTAMP_FORMAT)
    );
    let target_y = harness.get_by_label(&target_time).rect().top();
    assert!(
        (target_y - (first_y - first_row as f32 * row_height)).abs() < SCROLL_READING_TOLERANCE_PX
    );
    assert_eq!(harness.state().viewer.active_state().source_reveal, None);
}
