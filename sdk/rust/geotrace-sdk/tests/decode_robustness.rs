//! The `.gtd` decoder must never panic on malformed input: every byte string,
//! valid or not, must yield `Ok` or `Err`, never a panic or an abort. This is
//! the always-on, stable-toolchain counterpart to the cargo-fuzz `decode`
//! target under `fuzz/` (same entry point, `NavFile::read`).

use std::fs;
use std::io::Cursor;

use geotrace_sdk::jiff::Timestamp;
use geotrace_sdk::{
    Angle, BootTime, Constellation, Error, NavFile, NavFileBuilder, NavFix, NavFixTime,
};
use geotrace_sdk_test_util as test_util;

fn valid_gtd_bytes() -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let t = "2024-06-01T08:00:00Z".parse::<Timestamp>()?;
    let mut recorder = NavFileBuilder::new().open();
    recorder.add(
        NavFix::builder()
            .time(NavFixTime::Receiver(t))
            .boot_time(BootTime::from_micros(0)?)
            .lat(Angle::degrees(51.5074))
            .lon(Angle::degrees(-0.1278))
            .build(),
    );
    recorder.add_satellite_report(test_util::report_with(0, Constellation::Gps, 7));
    Ok(test_util::to_bytes(&recorder.finish()?)?)
}

fn read(bytes: Vec<u8>) {
    // Only the absence of a panic matters. The decoded result is irrelevant.
    let _result = NavFile::read(Cursor::new(bytes));
}

#[test]
fn arbitrary_garbage_never_panics() {
    read(Vec::new());
    read(vec![0u8; 64]);
    read(vec![0xffu8; 1024]);
    read(b"\x89HDF\r\n\x1a\n".to_vec()); // HDF5 signature, nothing after it
    read(b"definitely not an hdf5 file".to_vec());
}

#[test]
fn truncated_valid_file_never_panics() {
    let valid = valid_gtd_bytes().unwrap();
    for len in 0..valid.len() {
        read(valid[..len].to_vec());
    }
}

#[test]
fn single_byte_mutations_never_panic() {
    let valid = valid_gtd_bytes().unwrap();
    for i in (0..valid.len()).step_by(7) {
        let mut mutated = valid.clone();
        mutated[i] ^= 0xff;
        read(mutated);
    }
}

/// Sweep truncations and byte flips over the real gold fixture, so the stable
/// test covers the same corpus the fuzz workflow seeds from.
#[test]
fn gold_corpus_truncations_and_mutations_never_panic() {
    let gold = fs::read(test_util::fixture_path("gold_dataset/gold.gtd")).unwrap();
    for len in (0..gold.len()).step_by(101) {
        read(gold[..len].to_vec());
    }
    for i in (0..gold.len()).step_by(97) {
        let mut mutated = gold.clone();
        mutated[i] ^= 0xff;
        read(mutated);
    }
}

/// The crash input from the 2026-09-02 scheduled fuzz run, whose
/// `tracked_sats/sat_report_idx` declares 5 497 558 139 455 elements of 8 bytes
/// and whose `nav_points/gps_time_us` does not decompress. The size check on
/// that dataset has its own test in `size_checked_file`.
#[test]
fn the_2026_09_02_fuzz_crash_input_is_rejected() {
    let bytes = fs::read(test_util::fixture_path(
        "fuzz_regressions/dataset_size_past_file_length.gtd",
    ))
    .unwrap();

    let error = NavFile::read(Cursor::new(bytes)).unwrap_err();

    assert!(matches!(error, Error::Hdf5(_)), "{error:#}");
}
