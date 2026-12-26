use std::time::Instant;

use egui::{Color32, CursorIcon, Role, Shape};
use egui_kittest::kittest::{NodeT as _, Queryable as _};
use gt_pending_writes::{PendingWrites, WriteAccess};
use gt_store::{
    HistoryDatabase as _, HistoryEntries, IdentityRename, NavPointTimeRange, RecordingEntry,
    Recordings, RecordingsHandle, StoredTrackRowIndex, TrackRange, TrackState,
};
use gt_test_utils::{By, HarnessInteraction as _, TestHarness};
use gt_ui_theme::EM_DASH;
use rstest::rstest;

use super::super::delete_shelved_prompt::DELETE_SHELVED_WINDOW_TITLE;
use super::super::pending_deletes::{
    DELETING_RECORDING_DISABLED_HOVER, DELETING_RECORDING_LABEL, DELETING_SHELVED_TRACKS_LABEL,
};
use super::super::shelf_ui::{
    DELETE_SHELVED_TRACKS_ACTION_LABEL, HIDE_SHELVED_TRACKS_LABEL, SHELF_TRACK_HOVER_FILL,
    SHOW_SHELVED_TRACKS_LABEL, UNSHELVE_ALL_LABEL, UNSHELVE_LABEL, UNSHELVED_ALL_ACCESSIBLE_LABEL,
    UNSHELVING_ALL_LABEL,
};
use super::{
    HistoryHarness, HistorySort, HistoryWindow, OPEN_RECORDING_LABEL, RETRY_LABEL, SettledListing,
    ShelvedTracks, SortColumn, SortDirection, TotalTracks, listing,
};
use crate::app::history_db::{
    DbOp, DeleteShelvedTracksScope, HistoryWorker, IdentityRenameTargets, Response,
};
use crate::app::history_list::HistoryListCache;
use crate::app::history_row_opens::HistoryRowOpens;
use crate::app::keyboard_scope::KeyboardAccess;
use crate::app::test_util::recordings;
use crate::settings::StorageSettings;

struct EntrySpec<'a> {
    identity: &'a str,
    start_secs: i64,
    nav_points: u64,
    total_tracks: TotalTracks,
    shelved_tracks: ShelvedTracks,
}

fn entry_from_spec(
    EntrySpec {
        identity,
        start_secs,
        nav_points,
        total_tracks,
        shelved_tracks,
    }: EntrySpec<'_>,
) -> RecordingEntry {
    let mut entry = listing::entry_with_shelved_tracks(identity, total_tracks, shelved_tracks);
    entry.meta.nav_point_count = nav_points;
    entry.meta.time_range =
        NavPointTimeRange::covering(&[start_secs * 1_000_000, (start_secs + 600) * 1_000_000]);
    entry
}

#[test]
fn recording_rows_show_shelved_badge_clean_points_and_aligned_names_without_disabled_carets() {
    let with_shelved = entry_from_spec(EntrySpec {
        identity: "auto:shelved.gtd",
        start_secs: 1_715_351_520,
        nav_points: 420,
        total_tracks: TotalTracks(3),
        shelved_tracks: ShelvedTracks(2),
    });
    let without_shelved = entry_from_spec(EntrySpec {
        identity: "auto:clean.gtd",
        start_secs: 1_715_352_520,
        nav_points: 120,
        total_tracks: TotalTracks(2),
        shelved_tracks: ShelvedTracks(0),
    });
    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 500.0))
        .ui_state(
            super::show_history,
            super::history_harness(vec![without_shelved, with_shelved]),
        );
    h.inner.run_steps(6);

    let carets: Vec<_> = h
        .inner
        .query_all(
            By::new()
                .role(Role::Button)
                .label(SHOW_SHELVED_TRACKS_LABEL),
        )
        .collect();
    assert_eq!(carets.len(), 1);
    assert!(!carets[0].accesskit_node().is_disabled());

    let clean_left = h.inner.get_by_label("clean.gtd").rect().left();
    let shelved_left = h.inner.get_by_label("shelved.gtd").rect().left();
    assert!(
        (clean_left - shelved_left).abs() < 1.0,
        "names should align: clean={clean_left:.1}px, shelved={shelved_left:.1}px"
    );

    let badge = h.inner.get_by_label("2 shelved tracks");
    let shelved_name = h.inner.get_by_label("shelved.gtd").rect();
    assert!(badge.rect().left() > shelved_name.right());
    let badge_center = badge.rect().center();
    h.inner.hover_at_and_settle(badge_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    h.inner
        .get_by_label_contains("2 shelved tracks of 3 stored");

    h.inner.get_by_label("420");
    h.inner.get_by_label("120");
    assert!(h.inner.query_by_label_contains("(2/3 shelved)").is_none());
}

#[test]
fn grouped_shelf_renders_indented_summaries_time_spans_and_nearby_aligned_actions() {
    let mut entry = entry_from_spec(EntrySpec {
        identity: "auto:ride.gtd",
        start_secs: 1_715_351_520,
        nav_points: 40,
        total_tracks: TotalTracks(3),
        shelved_tracks: ShelvedTracks(2),
    });
    entry.meta.gtd_size_bytes = 24_000;
    let recording = entry.db_ref.clone();
    let base_us = 1_715_351_520_000_000_i64;
    let mut nav_times = vec![base_us; 40];
    for (offset, slot) in nav_times[10..25].iter_mut().enumerate() {
        *slot = base_us + (20 + offset as i64) * 1_000_000;
    }
    nav_times[10] = base_us + 90_000_000;
    nav_times[17] = base_us + 5_000_000;
    nav_times[24] = base_us + 30_000_000;
    for slot in &mut nav_times[25..40] {
        *slot = i64::MAX;
    }

    let mut harness = super::history_harness(vec![entry]);
    harness.window.shelf.set_loaded_for_test(
        recording.clone(),
        recordings::synthetic_track_table_summary(
            &recording,
            &super::one_live_a_tombstone_and_two_shelved_tracks(),
            Some(&nav_times),
        ),
    );

    let mut h = TestHarness::builder()
        .size(egui::vec2(1400.0, 600.0))
        .ui_state(super::show_history, harness);
    h.inner.run_steps(6);

    let caret = h.inner.get_by_label(HIDE_SHELVED_TRACKS_LABEL).rect();
    let track3 = h.inner.get_by_label("#3").rect();
    let track4 = h.inner.get_by_label("#4").rect();
    assert!(track3.left() > caret.right());
    assert!((track3.left() - track4.left()).abs() < 1.0);
    assert!(h.inner.query_by_label("#2").is_none());

    let span = h
        .inner
        .get_by_label("2024-05-10 14:32:05 – 14:33:30 UTC")
        .rect();
    h.inner.get_by_label(EM_DASH);

    let unshelve_first = h
        .inner
        .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
        .rect();
    let unshelve_second = h
        .inner
        .nth_matching(By::new().label(UNSHELVE_LABEL), 1)
        .rect();
    let unshelve_all = h.inner.get_by_label(UNSHELVE_ALL_LABEL).rect();
    let open_button = h.inner.get_by_label(OPEN_RECORDING_LABEL).rect();
    assert!((unshelve_first.left() - unshelve_second.left()).abs() < 1.0);
    assert!((unshelve_first.left() - unshelve_all.left()).abs() < 1.0);
    assert!(
        unshelve_first.left() - span.right() < 40.0,
        "Unshelve should sit near the time span: span_right={:.1}, unshelve_left={:.1}",
        span.right(),
        unshelve_first.left(),
    );
    assert!(
        open_button.left() - unshelve_first.right() > 100.0,
        "Unshelve should stay with the shelf group rather than in the far-right Actions column",
    );
    h.inner.get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL);
}

#[rstest]
#[case::single_track(false)]
#[case::unshelve_all(true)]
fn correlated_unshelve_shows_local_progress_blocks_duplicates_and_recovers_via_retry(
    #[case] all_tracks: bool,
) {
    let mut harness = super::history_harness_with_stored_tracks(
        &super::one_live_a_tombstone_and_two_shelved_tracks(),
    );
    harness.load_recordings_before_first_frame();
    let recording = harness
        .entries()
        .and_then(<[_]>::first)
        .expect("seeded recording")
        .db_ref
        .clone();
    harness.window.open_shelf(recording.clone());

    let mut h = TestHarness::builder()
        .size(egui::vec2(960.0, 500.0))
        .ui_state(super::show_history, harness);
    h.inner.step();
    let Response::StoredTrackTableLoaded {
        request,
        db_ref,
        tracks,
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected initial shelf read");
    };
    h.state_mut()
        .window
        .set_shelf_track_table(request, &db_ref, tracks);
    h.inner.run_steps(3);

    if all_tracks {
        h.inner.get_by_label(UNSHELVE_ALL_LABEL).click();
    } else {
        h.inner
            .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
            .click();
    }
    h.inner.run_steps(2);

    let first_pending = h.state().window.shelf.pending_unshelve_requests();
    assert_eq!(first_pending.len(), 1);
    let first_req = first_pending[0];

    if all_tracks {
        h.inner.get_by_label(UNSHELVING_ALL_LABEL);
        assert!(
            h.inner
                .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
                .accesskit_node()
                .is_disabled()
        );
    } else {
        h.inner.get_by_label("Unshelving track #3");
        assert!(
            h.inner
                .get_by_label(UNSHELVE_ALL_LABEL)
                .accesskit_node()
                .is_disabled()
        );
    }
    assert!(
        h.inner
            .get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL)
            .accesskit_node()
            .is_disabled()
    );

    let Response::Mutated {
        op:
            DbOp::TracksUnshelved {
                request: Some(worker_req),
                rows,
                ..
            },
        ..
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected TracksUnshelved response");
    };
    assert_eq!(worker_req, first_req);
    if all_tracks {
        assert_eq!(
            rows,
            vec![StoredTrackRowIndex::new(2), StoredTrackRowIndex::new(3)]
        );
    } else {
        assert_eq!(rows, vec![StoredTrackRowIndex::new(2)]);
    }

    h.state_mut()
        .window
        .finish_shelf_unshelve(first_req, Err("database is busy".to_owned()));
    h.inner.run_steps(2);

    let expected_error = if all_tracks {
        "Failed to unshelve all tracks: database is busy"
    } else {
        "Failed to unshelve track #3: database is busy"
    };
    h.inner.get_by_label(expected_error);
    h.inner.get_by_label(RETRY_LABEL).click();
    h.inner.run_steps(2);

    let retry_pending = h.state().window.shelf.pending_unshelve_requests();
    assert_eq!(retry_pending.len(), 1);
    assert_ne!(retry_pending[0], first_req);
    assert!(h.inner.query_by_label(expected_error).is_none());

    let Response::Mutated {
        op: DbOp::TracksUnshelved {
            request: Some(retry_req),
            ..
        },
        result,
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected retried TracksUnshelved response");
    };
    assert_eq!(retry_req, retry_pending[0]);
    result.expect("retried unshelve succeeds");
    h.state_mut()
        .window
        .finish_shelf_unshelve(retry_req, Ok(()));
    h.inner.run_steps(2);
    assert!(
        h.state()
            .window
            .shelf
            .pending_unshelve_requests()
            .is_empty()
    );
    assert!(h.state().window.shelf.unshelve_failures().is_empty());
    if all_tracks {
        h.inner.get_by_label(UNSHELVED_ALL_ACCESSIBLE_LABEL);
        assert!(h.inner.query_by_label(UNSHELVE_ALL_LABEL).is_none());
        assert!(
            h.inner
                .get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL)
                .accesskit_node()
                .is_disabled()
        );
    } else {
        h.inner.get_by_label("Unshelved track #3");
    }
}

#[test]
fn failed_unshelve_retargets_on_identity_rename_and_retires_when_track_becomes_live() {
    let mut harness = super::history_harness_with_stored_tracks(
        &super::one_live_a_tombstone_and_two_shelved_tracks(),
    );
    harness.load_recordings_before_first_frame();
    let recording = harness
        .entries()
        .and_then(<[_]>::first)
        .expect("seeded recording")
        .db_ref
        .clone();
    harness.window.open_shelf(recording.clone());

    let mut h = TestHarness::builder()
        .size(egui::vec2(960.0, 500.0))
        .ui_state(super::show_history, harness);
    h.inner.step();
    let Response::StoredTrackTableLoaded {
        request,
        db_ref,
        tracks,
    } = recordings::next_response(&h.state().worker)
    else {
        panic!("expected initial shelf read");
    };
    h.state_mut()
        .window
        .set_shelf_track_table(request, &db_ref, tracks);
    h.inner.run_steps(3);

    h.inner
        .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
        .click();
    h.inner.run_steps(2);
    let req = h.state().window.shelf.pending_unshelve_requests()[0];
    let _ = recordings::next_response(&h.state().worker);
    h.state_mut()
        .window
        .finish_shelf_unshelve(req, Err("write conflict".to_owned()));
    h.inner.run_steps(2);
    h.inner
        .get_by_label("Failed to unshelve track #3: write conflict");

    let targets = IdentityRenameTargets::new(
        IdentityRename {
            source: &recording.identity,
            destination: "auto:renamed.gtd",
        },
        None,
    );
    h.state_mut().window.apply_identity_rename(targets);
    assert_eq!(
        h.state()
            .window
            .shelf
            .recording()
            .map(|r| r.identity.as_str()),
        Some("auto:renamed.gtd")
    );
    assert_eq!(h.state().window.shelf.unshelve_failures().len(), 1);
    assert_eq!(
        h.state().window.shelf.unshelve_failures()[0]
            .target
            .recording()
            .identity,
        "auto:renamed.gtd"
    );

    let live_only = entry_from_spec(EntrySpec {
        identity: "auto:renamed.gtd",
        start_secs: 1_715_351_520,
        nav_points: 40,
        total_tracks: TotalTracks(3),
        shelved_tracks: ShelvedTracks(0),
    });
    h.state_mut().window.reconcile_listing(&[live_only]);
    assert!(!h.state().window.shelf.is_open());
    assert!(h.state().window.shelf.unshelve_failures().is_empty());
}

#[test]
fn shelf_read_reports_out_of_bounds_stored_range_with_retry_in_group() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("bad_range.h5");
    let bytes = recordings::bytes_starting_at(1_715_351_520, 20);
    let recording = recordings::store_recording(
        &path,
        &bytes,
        &[
            TrackRange {
                start: 0,
                end: 10,
                state: TrackState::Live,
            },
            TrackRange {
                start: 10,
                end: 50,
                state: TrackState::Shelved,
            },
        ],
    );
    let db = Recordings::open_or_create(&path).expect("open db");
    let worker = HistoryWorker::spawn(
        RecordingsHandle::Owner(db),
        egui::Context::default(),
        PendingWrites::default(),
    );
    let mut window = HistoryWindow::new();
    window.open_shelf(recording);
    let harness = HistoryHarness {
        window,
        listing: HistoryListCache::default(),
        loaded_metas: Vec::new(),
        row_opens: HistoryRowOpens::default(),
        now: Instant::now(),
        worker,
        storage: StorageSettings {
            auto_prune_max_bytes: 0,
            ..StorageSettings::default()
        },
        databases_opening: false,
        write_access: WriteAccess::Owner,
        keyboard_access: KeyboardAccess::Permit,
        opened_log: None,
        opened_recordings: Vec::new(),
        _dir: dir,
    };

    let mut h = TestHarness::builder()
        .size(egui::vec2(960.0, 500.0))
        .ui_state(super::pump_history, harness);
    assert!(
        h.inner.step_until(|h| h
            .query_by_label_contains("out-of-bounds navigation range")
            .is_some()),
        "malformed out-of-bounds track range should fail visibly inside the shelf group"
    );
    h.inner.get_by_label(RETRY_LABEL);
}

#[rstest]
#[case::from_closed_pending_listing(true)]
#[case::from_open_scrolled_top(false)]
fn external_open_shelf_reveals_offscreen_recording_clears_filters_and_preserves_sort(
    #[case] start_closed_and_pending: bool,
) {
    let build_entries = || -> Vec<RecordingEntry> {
        (0_u32..60)
            .map(|index| {
                let shelved = usize::from(index == 45);
                entry_from_spec(EntrySpec {
                    identity: &format!("auto:route_{index:02}.gtd"),
                    start_secs: 1_715_351_520 + i64::from(index) * 1_000,
                    nav_points: (u64::from(index) + 1) * 10,
                    total_tracks: TotalTracks(2),
                    shelved_tracks: ShelvedTracks(shelved),
                })
            })
            .collect()
    };
    let entries = build_entries();
    let target_ref = entries[45].db_ref.clone();
    let target_summary = recordings::synthetic_track_table_summary(
        &target_ref,
        &[
            TrackRange {
                start: 0,
                end: 10,
                state: TrackState::Live,
            },
            TrackRange {
                start: 10,
                end: 25,
                state: TrackState::Shelved,
            },
        ],
        None,
    );

    let mut harness = super::history_harness(if start_closed_and_pending {
        Vec::new()
    } else {
        build_entries()
    });
    harness.window.sort = HistorySort {
        column: SortColumn::Points,
        direction: SortDirection::Ascending,
    };
    if start_closed_and_pending {
        harness.listing = HistoryListCache::default();
        harness.window.open = false;
    }

    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 420.0))
        .ui_state(super::show_history, harness);
    if !start_closed_and_pending {
        h.inner.run_steps(6);
        assert!(
            h.inner.query_by_label("route_45.gtd").is_none(),
            "target recording should start scrolled below the fold"
        );
    }

    h.state_mut().window.filters.set_search("route_00");
    h.state_mut().window.open_shelf(target_ref.clone());
    assert!(h.state().window.open);
    assert!(h.state().window.filters.search().is_empty());
    assert_eq!(
        h.state().window.sort,
        HistorySort {
            column: SortColumn::Points,
            direction: SortDirection::Ascending,
        }
    );

    if start_closed_and_pending {
        h.inner.step();
        let state = h.state_mut();
        if state.listing.active_request().is_none() {
            state.listing.request_if_needed(&state.worker);
        }
        let req = state
            .listing
            .active_request()
            .expect("listing request active");
        let _ = state
            .listing
            .accept_response(req, Ok(HistoryEntries::new(build_entries())));
        state.window.reconcile_listing(&build_entries());
    }

    h.inner.run_steps(4);
    let read_req = h
        .state()
        .window
        .shelf
        .active_request()
        .expect("shelf read requested");
    h.state_mut()
        .window
        .set_shelf_track_table(read_req, &target_ref, Ok(target_summary));
    h.inner.run_steps(4);

    assert_eq!(h.state().window.selected_recording(), Some(&target_ref));
    let row_rect = h.inner.get_by_label("route_45.gtd").rect();
    let window_rect = super::window_rect(&h);
    assert!(
        window_rect.contains_rect(row_rect),
        "revealed recording {row_rect:?} should be visible inside window {window_rect:?}"
    );
    h.inner.get_by_label("#2");
    h.inner.get_by_label("15 points");
}

#[test]
fn ordinary_shelf_expansion_keeps_columns_and_viewport_scroll_stable() {
    let entries: Vec<RecordingEntry> = (0_u32..30)
        .map(|index| {
            entry_from_spec(EntrySpec {
                identity: &format!("auto:rec_{index:02}.gtd"),
                start_secs: 1_715_351_520 + i64::from(index) * 1_000,
                nav_points: (u64::from(index) + 1) * 20,
                total_tracks: TotalTracks(3),
                shelved_tracks: ShelvedTracks(usize::from(index == 28)),
            })
        })
        .collect();
    let target_ref = entries[28].db_ref.clone();
    let target_summary = recordings::synthetic_track_table_summary(
        &target_ref,
        &super::one_live_a_tombstone_and_two_shelved_tracks(),
        None,
    );
    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 420.0))
        .ui_state(super::show_history, super::history_harness(entries));
    h.inner.run_steps(6);

    let settled = SettledListing::read(&h);
    let row_top_before = h.inner.get_by_label("rec_28.gtd").rect().top();

    h.inner.get_by_label(SHOW_SHELVED_TRACKS_LABEL).click();
    h.inner.run_steps(2);
    let read_req = h
        .state()
        .window
        .shelf
        .active_request()
        .expect("shelf read requested");
    h.state_mut()
        .window
        .set_shelf_track_table(read_req, &target_ref, Ok(target_summary));
    h.inner.run_steps(4);

    settled.assert_the_listing_stands_where_it_settled(&h, "after ordinary shelf expansion");
    let row_top_after = h.inner.get_by_label("rec_28.gtd").rect().top();
    assert!(
        (row_top_after - row_top_before).abs() < 1.0,
        "ordinary shelf expansion should not shift the parent row: before={row_top_before:.1}, after={row_top_after:.1}"
    );
    assert_eq!(h.state().window.selected_recording(), None);
}

#[test]
fn shelved_badge_button_toggles_shelf_without_selecting_or_opening() {
    let entry = entry_from_spec(EntrySpec {
        identity: "auto:ride.gtd",
        start_secs: 1_715_351_520,
        nav_points: 40,
        total_tracks: TotalTracks(3),
        shelved_tracks: ShelvedTracks(2),
    });
    let recording = entry.db_ref.clone();
    let mut h = TestHarness::builder()
        .size(egui::vec2(1000.0, 500.0))
        .ui_state(super::show_history, super::history_harness(vec![entry]));
    h.inner.run_steps(6);

    let badge = h
        .inner
        .get(By::new().role(Role::Button).label("2 shelved tracks"));
    let badge_center = badge.rect().center();
    h.inner.hover_at_and_settle(badge_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    assert_eq!(
        h.inner.output().platform_output.cursor_icon,
        CursorIcon::PointingHand
    );
    h.inner
        .get_by_label("2 shelved tracks of 3 stored. Click to show them.");

    h.inner.click_at(badge_center);
    h.inner.run_steps(3);
    assert!(h.state().window.shelf.is_open_on(&recording));
    assert_eq!(h.state().window.selected_recording(), None);
    assert!(h.state().opened_recordings.is_empty());

    h.inner.hover_at_and_settle(badge_center, 3);
    h.inner.run_steps(gt_test_utils::TOOLTIP_LAYOUT_FRAMES);
    h.inner
        .get_by_label("2 shelved tracks of 3 stored. Click to hide them.");

    h.inner.click_at(badge_center);
    h.inner.run_steps(3);
    assert!(!h.state().window.shelf.is_open());
    assert_eq!(h.state().window.selected_recording(), None);
    assert!(h.state().opened_recordings.is_empty());

    h.inner.double_click_at(badge_center);
    h.inner.run_steps(3);
    assert!(h.state().window.shelf.is_open_on(&recording));
    assert_eq!(h.state().window.selected_recording(), None);
    assert!(h.state().opened_recordings.is_empty());
}

fn shelf_open_harness(write_access: WriteAccess) -> TestHarness<'static, HistoryHarness> {
    let mut entry = entry_from_spec(EntrySpec {
        identity: "auto:ride.gtd",
        start_secs: 1_715_351_520,
        nav_points: 40,
        total_tracks: TotalTracks(3),
        shelved_tracks: ShelvedTracks(2),
    });
    entry.meta.gtd_size_bytes = 24_000;
    let recording = entry.db_ref.clone();
    let base_us = 1_715_351_520_000_000_i64;
    let mut nav_times = vec![base_us; 40];
    for (offset, slot) in nav_times[10..25].iter_mut().enumerate() {
        *slot = base_us + (20 + offset as i64) * 1_000_000;
    }
    nav_times[10] = base_us + 90_000_000;
    nav_times[17] = base_us + 5_000_000;
    nav_times[24] = base_us + 30_000_000;

    let mut harness = super::history_harness(vec![entry]);
    harness.write_access = write_access;
    harness.window.shelf.set_loaded_for_test(
        recording.clone(),
        recordings::synthetic_track_table_summary(
            &recording,
            &super::one_live_a_tombstone_and_two_shelved_tracks(),
            Some(&nav_times),
        ),
    );
    let mut h = TestHarness::builder()
        .size(egui::vec2(1200.0, 520.0))
        .ui_state(super::show_history, harness);
    h.inner.run_steps(6);
    h
}

fn has_filled_rect_covering_y(h: &TestHarness<'_, HistoryHarness>, y: f32, fill: Color32) -> bool {
    h.inner.output().shapes.iter().any(|clipped| {
        matches!(
            &clipped.shape,
            Shape::Rect(rect_shape)
                if rect_shape.fill == fill
                    && rect_shape.rect.top() <= y
                    && rect_shape.rect.bottom() >= y
        )
    })
}

fn has_horizontal_connector_at(h: &TestHarness<'_, HistoryHarness>, origin: egui::Pos2) -> bool {
    h.inner.output().shapes.iter().any(|clipped| {
        matches!(
            &clipped.shape,
            Shape::LineSegment { points: [a, b], .. }
                if (a.y - b.y).abs() < 0.5
                    && (a.y - origin.y).abs() < 6.0
                    && a.x.min(b.x) <= origin.x + 1.0
                    && a.x.max(b.x) > origin.x + 4.0
        )
    })
}

fn trash_button_has_warning_amber(h: &TestHarness<'_, HistoryHarness>) -> bool {
    let trash_rect = h
        .inner
        .get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL)
        .rect();
    let amber = gt_ui_theme::warning_amber(h.inner.ctx.global_style().visuals.dark_mode);
    h.inner.output().shapes.iter().any(|clipped| {
        let Shape::Text(text_shape) = &clipped.shape else {
            return false;
        };
        if !trash_rect.expand(4.0).contains(text_shape.pos) {
            return false;
        }
        text_shape.override_text_color == Some(amber)
            || text_shape
                .galley
                .job
                .sections
                .iter()
                .any(|section| section.format.color == amber)
    })
}

#[test]
fn shelf_connector_stops_at_last_track_divider_separates_trash_and_read_only_trash_is_neutral() {
    let h_owner = shelf_open_harness(WriteAccess::Owner);
    let caret_x = h_owner
        .inner
        .get_by_label(HIDE_SHELVED_TRACKS_LABEL)
        .rect()
        .center()
        .x;
    let track3_y = h_owner.inner.get_by_label("#3").rect().center().y;
    let track4_y = h_owner.inner.get_by_label("#4").rect().center().y;
    let footer_node = h_owner
        .inner
        .query_all(By::new().label_contains("2 shelved tracks"))
        .find(|node| node.rect().top() > track4_y)
        .expect("shelf footer count");
    let footer_row_y = footer_node.rect().center().y;

    assert!(has_horizontal_connector_at(
        &h_owner,
        egui::pos2(caret_x, track3_y)
    ));
    assert!(has_horizontal_connector_at(
        &h_owner,
        egui::pos2(caret_x, track4_y)
    ));
    assert!(
        !has_horizontal_connector_at(&h_owner, egui::pos2(caret_x, footer_row_y)),
        "tree connector must stop at the last ShelvedTrack row and not branch into the footer"
    );

    let unshelve_all_rect = h_owner.inner.get_by_label(UNSHELVE_ALL_LABEL).rect();
    let trash_rect = h_owner
        .inner
        .get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL)
        .rect();
    assert!(
        trash_rect.left() - unshelve_all_rect.right() > 14.0,
        "Unshelve all and trash icon should have clear visual separation: gap={:.1}",
        trash_rect.left() - unshelve_all_rect.right()
    );
    let has_vertical_divider = h_owner.inner.output().shapes.iter().any(|clipped| {
        matches!(
            &clipped.shape,
            Shape::LineSegment { points: [a, b], .. }
                if (a.x - b.x).abs() < 0.5
                    && a.x > unshelve_all_rect.right()
                    && a.x < trash_rect.left()
                    && (b.y - a.y).abs() >= 6.0
        )
    });
    assert!(
        has_vertical_divider,
        "expected a vertical divider between Unshelve all and the trash button"
    );
    assert!(trash_button_has_warning_amber(&h_owner));

    let h_readonly = shelf_open_harness(WriteAccess::ReadOnly);
    assert!(
        !trash_button_has_warning_amber(&h_readonly),
        "disabled shelf trash icon in read-only mode must render neutrally without warning_amber"
    );
}

#[test]
fn hovering_shelved_track_row_highlights_band_and_respects_covering_dialogs() {
    let mut h = shelf_open_harness(WriteAccess::Owner);
    let dark_mode = h.inner.ctx.global_style().visuals.dark_mode;
    let hover_fill = SHELF_TRACK_HOVER_FILL.resolve(dark_mode);
    let track3_pos = h.inner.get_by_label("#3").rect().center();
    let track4_pos = h.inner.get_by_label("#4").rect().center();
    let unshelve3_pos = h
        .inner
        .nth_matching(By::new().label(UNSHELVE_LABEL), 0)
        .rect()
        .center();

    h.inner.hover_at_and_settle(track3_pos, 2);
    assert!(has_filled_rect_covering_y(&h, track3_pos.y, hover_fill));
    assert!(!has_filled_rect_covering_y(&h, track4_pos.y, hover_fill));

    h.inner.hover_at_and_settle(unshelve3_pos, 2);
    assert!(has_filled_rect_covering_y(&h, track3_pos.y, hover_fill));
    assert!(!has_filled_rect_covering_y(&h, track4_pos.y, hover_fill));

    h.inner
        .get_by_label(DELETE_SHELVED_TRACKS_ACTION_LABEL)
        .click();
    h.inner.run_steps(4);
    let dialog_rect = h
        .inner
        .get_by_role_and_label(Role::Window, DELETE_SHELVED_WINDOW_TITLE)
        .rect();
    let covered_x = dialog_rect.left().max(track3_pos.x) + 8.0;
    let covered_pos = egui::pos2(covered_x, track3_pos.y);
    assert!(
        dialog_rect.contains(covered_pos) && covered_x <= unshelve3_pos.x,
        "probe {covered_pos:?} should lie inside both dialog {dialog_rect:?} and track #3 shelf band"
    );
    h.inner.hover_at_and_settle(covered_pos, 2);
    assert!(
        !has_filled_rect_covering_y(&h, track3_pos.y, hover_fill),
        "a covering confirmation dialog must block shelved-track row hover beneath it"
    );
}

#[test]
fn shelf_pending_delete_scopes_affect_only_covered_recordings_and_recording_delete_disables_open_shelf()
 {
    let alpha = entry_from_spec(EntrySpec {
        identity: "auto:alpha.gtd",
        start_secs: 1_715_351_520,
        nav_points: 40,
        total_tracks: TotalTracks(3),
        shelved_tracks: ShelvedTracks(2),
    });
    let beta = entry_from_spec(EntrySpec {
        identity: "auto:beta.gtd",
        start_secs: 1_715_352_520,
        nav_points: 40,
        total_tracks: TotalTracks(3),
        shelved_tracks: ShelvedTracks(2),
    });
    let alpha_ref = alpha.db_ref.clone();
    let beta_ref = beta.db_ref.clone();
    let alpha_summary = recordings::synthetic_track_table_summary(
        &alpha_ref,
        &super::one_live_a_tombstone_and_two_shelved_tracks(),
        None,
    );
    let beta_summary = recordings::synthetic_track_table_summary(
        &beta_ref,
        &super::one_live_a_tombstone_and_two_shelved_tracks(),
        None,
    );

    let mut harness = super::history_harness(vec![alpha, beta]);
    harness
        .window
        .shelf
        .set_loaded_for_test(beta_ref.clone(), beta_summary.clone());
    let single_req = harness
        .window
        .track_shelved_delete_for_test(DeleteShelvedTracksScope::OneRecording(alpha_ref.clone()));

    let mut h = TestHarness::builder()
        .size(egui::vec2(1200.0, 600.0))
        .ui_state(super::show_history, harness);
    h.inner.run_steps(4);

    assert!(
        !h.inner
            .get_by_role_and_label(Role::Button, UNSHELVE_ALL_LABEL)
            .accesskit_node()
            .is_disabled(),
        "single-recording shelved delete on alpha must leave beta's shelf enabled"
    );

    h.state_mut()
        .window
        .track_shelved_delete_for_test(DeleteShelvedTracksScope::EveryRecording);
    h.inner.run_steps(3);
    assert!(
        h.inner
            .get_by_role_and_label(Role::Button, UNSHELVE_ALL_LABEL)
            .accesskit_node()
            .is_disabled(),
        "global shelved delete must disable every recording's shelf"
    );
    assert!(
        h.inner
            .query_all(By::new().role(Role::Button).label(UNSHELVE_LABEL))
            .all(|button| button.accesskit_node().is_disabled())
    );
    assert!(
        h.inner
            .get_by_role_and_label(Role::Button, DELETE_SHELVED_TRACKS_ACTION_LABEL)
            .accesskit_node()
            .is_disabled()
    );
    h.inner
        .get_by_role_and_label(Role::ProgressIndicator, DELETING_SHELVED_TRACKS_LABEL);

    h.state_mut()
        .window
        .finish_shelved_tracks_delete(single_req, super::DeleteOutcome::Failed);
    h.state_mut().window.reset_pending_deletes();
    h.state_mut()
        .window
        .shelf
        .set_loaded_for_test(alpha_ref.clone(), alpha_summary);
    h.state_mut()
        .window
        .track_recording_delete_for_test(vec![alpha_ref]);
    h.inner.run_steps(3);

    assert_eq!(
        h.inner
            .query_all(
                By::new()
                    .role(Role::ProgressIndicator)
                    .label(DELETING_RECORDING_LABEL)
            )
            .count(),
        2,
        "recording delete should show deleting progress on both the row and its open shelf"
    );
    let unshelve_all = h
        .inner
        .get_by_role_and_label(Role::Button, UNSHELVE_ALL_LABEL);
    assert!(unshelve_all.accesskit_node().is_disabled());
    let unshelve_all_center = unshelve_all.rect().center();
    h.inner.hover_at_and_settle(unshelve_all_center, 4);
    h.inner.get_by_label(DELETING_RECORDING_DISABLED_HOVER);
}
