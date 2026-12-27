use std::path::PathBuf;
use std::sync::Arc;

use gt_types::track::{FileSource, TravelMode};
use jiff::SignedDuration;

use crate::segment::{self, FileMeta, SegmentationConfig, TrackPartition};
use crate::test_util;

#[test]
fn build_loaded_file_empty_points() {
    let f = segment::build_loaded_file(
        "test.gtd".to_owned(),
        vec![],
        &[],
        vec![],
        vec![],
        &[],
        &SegmentationConfig::default(),
        FileSource::GtdPath(PathBuf::from("test.gtd")),
        FileMeta::default(),
        vec![],
    );
    assert!(f.tracks.is_empty());
    assert_eq!(f.metadata.filename, "test.gtd");
    assert_eq!(f.metadata.time_range, None);
}

#[test]
fn build_loaded_file_numbers_two_tracks_from_one_recording() {
    let pts = vec![
        test_util::fix_without_a_satellite_report(0),
        test_util::fix_without_a_satellite_report(60),
        test_util::fix_without_a_satellite_report(3600), // gap → new track
        test_util::fix_without_a_satellite_report(3660),
    ];
    let f = segment::build_loaded_file(
        "ride.gtd".to_owned(),
        pts,
        &[],
        vec![],
        vec![],
        &[],
        &SegmentationConfig::default(),
        FileSource::GtdPath(PathBuf::from("ride.gtd")),
        FileMeta::default(),
        vec![],
    );
    assert_eq!(f.tracks.len(), 2);
    assert_eq!(f.tracks[0].points.len(), 2);
    assert_eq!(f.tracks[1].points.len(), 2);
    assert_eq!(f.tracks[0].metadata.index, 1);
    assert_eq!(f.tracks[1].metadata.index, 2);
}

#[test]
fn build_loaded_file_carries_file_meta() {
    let pts = vec![
        test_util::fix_with_a_satellite_in_fix(0),
        test_util::fix_with_a_satellite_in_fix(60),
    ];
    let file_meta = FileMeta {
        title: Some("Morning ride".to_owned()),
        device: Some("uBlox F9P".to_owned()),
        notes: Some("cross-town".to_owned()),
        travel_mode: Some(TravelMode::Bicycle),
        debug_time_repair_threshold: None,
    };
    let f = segment::build_loaded_file(
        "ride.gtd".to_owned(),
        pts,
        &[],
        vec![],
        vec![],
        &[],
        &SegmentationConfig::default(),
        FileSource::GtdPath(PathBuf::from("ride.gtd")),
        file_meta,
        vec![],
    );
    assert_eq!(f.metadata.title.as_deref(), Some("Morning ride"));
    assert_eq!(f.metadata.device.as_deref(), Some("uBlox F9P"));
    assert_eq!(f.metadata.notes.as_deref(), Some("cross-town"));
    assert_eq!(f.metadata.travel_mode, Some(TravelMode::Bicycle));

    // Round-trip: rebuilding from the built metadata (the re-segmentation
    // path) preserves the fields.
    let recovered = FileMeta::from(&f.metadata);
    assert_eq!(recovered.title.as_deref(), Some("Morning ride"));
    assert_eq!(recovered.device.as_deref(), Some("uBlox F9P"));
    assert_eq!(recovered.notes.as_deref(), Some("cross-town"));
    assert_eq!(recovered.travel_mode, Some(TravelMode::Bicycle));
}

#[test]
fn single_track_build_moves_points_without_reallocation() {
    let pts = vec![
        test_util::fix_without_a_satellite_report(0),
        test_util::fix_without_a_satellite_report(10),
        test_util::fix_without_a_satellite_report(20),
    ];
    let original_ptr = pts.as_ptr();

    let file = segment::build_loaded_file(
        "single.gtd".to_owned(),
        pts,
        &[],
        vec![],
        vec![],
        &[],
        &SegmentationConfig::default(),
        FileSource::GtdPath(PathBuf::from("single.gtd")),
        FileMeta::default(),
        vec![],
    );

    assert_eq!(file.tracks.len(), 1);
    assert_eq!(file.tracks[0].points.as_ptr(), original_ptr);
    assert_eq!(file.tracks[0].points.len(), 3);
}

#[test]
fn track_partition_from_ranges_returns_points_when_ranges_are_invalid() {
    let pts = vec![
        test_util::fix_without_a_satellite_report(0),
        test_util::fix_without_a_satellite_report(10),
        test_util::fix_without_a_satellite_report(20),
    ];
    let original_ptr = pts.as_ptr();

    let returned = TrackPartition::from_ranges(pts, vec![0..1, 2..3])
        .err()
        .expect("gapped ranges must fail");

    assert_eq!(returned.as_ptr(), original_ptr);
    assert_eq!(returned.len(), 3);
}

#[test]
fn build_loaded_file_from_partition_splits_multi_track_ranges_in_order() {
    let pts = vec![
        test_util::fix_without_a_satellite_report(0),
        test_util::fix_without_a_satellite_report(10),
        test_util::fix_without_a_satellite_report(20),
        test_util::fix_without_a_satellite_report(30),
        test_util::fix_without_a_satellite_report(40),
    ];
    let partition =
        TrackPartition::from_ranges(pts, vec![0..2, 2..5]).expect("contiguous cover is valid");

    let file = segment::build_loaded_file_from_partition(
        "partitioned.gtd".to_owned(),
        partition,
        &[],
        vec![],
        vec![],
        &[],
        &SegmentationConfig::default(),
        FileSource::GtdPath(PathBuf::from("partitioned.gtd")),
        FileMeta::default(),
        vec![],
    );

    assert_eq!(file.tracks.len(), 2);
    let track_seconds: Vec<Vec<i64>> = file
        .tracks
        .iter()
        .map(|track| {
            track
                .points
                .iter()
                .map(|point| point.tpv.time().utc().as_second())
                .collect()
        })
        .collect();
    assert_eq!(track_seconds, vec![vec![0, 10], vec![20, 30, 40]]);
}

#[test]
fn resegment_loaded_file_moves_unique_points_and_clones_shared_points() {
    let points: Vec<_> = (0..6)
        .map(test_util::fix_without_a_satellite_report)
        .collect();
    let original_ptr = points.as_ptr();
    let config = SegmentationConfig::default();
    let file = segment::build_loaded_file(
        "reseg.gtd".to_owned(),
        points,
        &[],
        Vec::new(),
        Vec::new(),
        &[],
        &config,
        FileSource::GtdPath(PathBuf::from("reseg.gtd")),
        FileMeta::default(),
        Vec::new(),
    );
    assert_eq!(file.tracks[0].points.as_ptr(), original_ptr);

    let moved = segment::resegment_loaded_file(file, &config);
    assert_eq!(moved.tracks.len(), 1);
    assert_eq!(moved.tracks[0].points.as_ptr(), original_ptr);

    let shared_ref = Arc::clone(&moved.tracks[0].points);
    let mut split_config = config;
    split_config.track_layout.track_split_gap = SignedDuration::from_secs(1);
    let split = segment::resegment_loaded_file(moved, &split_config);
    assert_eq!(split.tracks.len(), 6);
    assert_eq!(shared_ref.len(), 6);
    assert_eq!(shared_ref.as_ptr(), original_ptr);
}
