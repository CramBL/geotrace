use gt_store::{
    DatabaseRef, DbError, HistoryDatabase, PruneMode, ReadOnlyHistoryDatabase, Recordings,
};

pub enum AutoPruneOutcome {
    /// A failed batch can leave some recordings deleted.
    DeleteAttempt(Result<usize, DbError>),
    /// Caller must present the user with a confirmation dialog before deleting.
    NeedsConfirmation(Vec<DatabaseRef>),
    /// Total stored size is within the limit, nothing to delete.
    NotNeeded,
}

/// Check whether the database exceeds `max_bytes` and prune the oldest
/// recordings if it does.
///
/// When `confirm` is `true` the database is not touched - candidates are
/// returned so the caller can prompt for confirmation first.
/// Returns `Err` if reading deletion candidates fails.
pub fn run(
    db: &mut Recordings,
    max_bytes: u64,
    confirm: bool,
) -> Result<AutoPruneOutcome, DbError> {
    let candidates = db.prune_candidates(&PruneMode::ByTotalSize { max_bytes })?;
    if candidates.is_empty() {
        return Ok(AutoPruneOutcome::NotNeeded);
    }
    if confirm {
        return Ok(AutoPruneOutcome::NeedsConfirmation(candidates));
    }
    let n = candidates.len();
    Ok(AutoPruneOutcome::DeleteAttempt(
        db.delete_batch(&candidates).map(|()| n),
    ))
}

#[cfg(test)]
mod tests {
    use geotrace_sdk::jiff::Timestamp;
    use geotrace_sdk::{Angle, NavFileBuilder, NavFix, NavFixTime, SignedDuration};

    use crate::app::test_util::recordings;

    use super::*;

    fn make_gtd(start_secs: i64, n: u32) -> Vec<u8> {
        let t0 = Timestamp::from_second(start_secs).expect("valid timestamp");
        let mut recorder = NavFileBuilder::new().open();
        for i in 0..n {
            recorder.add_nav_fix(
                NavFix::builder()
                    .time(NavFixTime::Receiver(
                        t0 + SignedDuration::from_secs(i as i64),
                    ))
                    .lat(Angle::degrees(51.5))
                    .lon(Angle::degrees(-0.1))
                    .heading(Angle::degrees(0.0))
                    .build(),
            );
        }
        let nav_file = recorder.finish().expect("valid nav file");
        let mut bytes = Vec::new();
        nav_file.write(&mut bytes).expect("write bytes");
        bytes
    }

    #[test]
    fn not_needed_when_under_limit() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut db = Recordings::open_or_create(&dir.path().join("h.h5")).expect("db");
        let bytes = make_gtd(1_000_000, 2);
        recordings::insert_recording_as_one_whole_file_track(&mut db, "dev", &bytes);

        let outcome = run(&mut db, bytes.len() as u64 * 10, false).expect("run");
        assert!(matches!(outcome, AutoPruneOutcome::NotNeeded));
        assert_eq!(db.list_recordings().expect("list").len(), 1);
    }

    #[test]
    fn not_needed_on_empty_db() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut db = Recordings::open_or_create(&dir.path().join("h.h5")).expect("db");

        let outcome = run(&mut db, 1, false).expect("run");
        assert!(matches!(outcome, AutoPruneOutcome::NotNeeded));
    }

    #[test]
    fn prunes_silently_when_over_limit() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut db = Recordings::open_or_create(&dir.path().join("h.h5")).expect("db");
        let bytes_a = make_gtd(1_000_000, 2);
        let bytes_b = make_gtd(2_000_000, 2);
        recordings::insert_recording_as_one_whole_file_track(&mut db, "dev", &bytes_a);
        recordings::insert_recording_as_one_whole_file_track(&mut db, "dev", &bytes_b);
        let total = bytes_a.len() as u64 + bytes_b.len() as u64;

        // Limit just under total - should remove the oldest recording.
        let outcome = run(&mut db, total - 1, false).expect("run");
        assert!(
            matches!(outcome, AutoPruneOutcome::DeleteAttempt(Ok(1))),
            "expected one deleted recording"
        );
        assert_eq!(
            db.list_recordings().expect("list").len(),
            1,
            "one recording should remain"
        );
    }

    #[test]
    fn returns_candidates_when_confirm_true() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut db = Recordings::open_or_create(&dir.path().join("h.h5")).expect("db");
        let bytes_a = make_gtd(1_000_000, 2);
        let bytes_b = make_gtd(2_000_000, 2);
        recordings::insert_recording_as_one_whole_file_track(&mut db, "dev", &bytes_a);
        recordings::insert_recording_as_one_whole_file_track(&mut db, "dev", &bytes_b);
        let total = bytes_a.len() as u64 + bytes_b.len() as u64;

        let outcome = run(&mut db, total - 1, true).expect("run");
        let AutoPruneOutcome::NeedsConfirmation(refs) = outcome else {
            panic!("expected NeedsConfirmation");
        };
        assert_eq!(refs.len(), 1, "one candidate expected");
        // Nothing deleted - caller must confirm.
        assert_eq!(
            db.list_recordings().expect("list").len(),
            2,
            "no recordings should be deleted before confirmation"
        );
    }

    #[test]
    fn prunes_all_when_limit_is_zero() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut db = Recordings::open_or_create(&dir.path().join("h.h5")).expect("db");
        let bytes_a = make_gtd(1_000_000, 2);
        let bytes_b = make_gtd(2_000_000, 2);
        recordings::insert_recording_as_one_whole_file_track(&mut db, "dev", &bytes_a);
        recordings::insert_recording_as_one_whole_file_track(&mut db, "dev", &bytes_b);

        let outcome = run(&mut db, 0, false).expect("run");
        assert!(
            matches!(outcome, AutoPruneOutcome::DeleteAttempt(Ok(2))),
            "expected two deleted recordings"
        );
        assert_eq!(db.list_recordings().expect("list").len(), 0);
    }
}
