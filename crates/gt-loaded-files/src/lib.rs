use std::borrow::Cow;
use std::collections::BTreeMap;
use std::mem;
use std::ops::{Deref, Index, IndexMut};
use std::sync::Arc;

use gt_history_types::{
    DatabaseRef, RecordingMeta, StoredTrackSnapshot, StoredTrackSnapshotUpdate, TrackState,
};
use gt_types::{
    AddressedFix, FileIdx, FixRef, Generation, LoadedFile, LoadedTrack, NavPoint, PointIdx,
    TrackIdx, TrackRef, Versionable, Versioned,
};
use parking_lot::Mutex;
use xxhash_rust::xxh3::Xxh3;

pub use recording_names::RecordingNames;
pub use session::{
    ListRecordings, MAX_RECORDINGS_PER_PAGE, RecordingPage, RecordingSummary, SessionTrackRef,
};

mod recording_names;
mod session;
mod test_util;

/// Split an identity into its user-facing text and whether it was auto-derived.
///
/// The stored identity keeps the [`AUTO_IDENTITY_PREFIX`] marker, but that
/// marker is internal bookkeeping and must not be shown verbatim. Every place
/// that displays an identity strips it through this one helper.
pub fn display_identity(identity: &str) -> (&str, bool) {
    match identity.strip_prefix(AUTO_IDENTITY_PREFIX) {
        Some(name) => (name, true),
        None => (identity, false),
    }
}

/// Session-unique identity of a loaded file.
///
/// Unlike [`FileIdx`], which is a position and shifts when an earlier file is
/// removed, an id identifies the same file for as long as it stays loaded and
/// is never handed out twice. State that must not silently follow a shifted
/// index onto a different recording - a log's anchor above all - keys off this
/// instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LoadedFileId(u64);

impl From<LoadedFileId> for u64 {
    fn from(id: LoadedFileId) -> Self {
        id.0
    }
}

/// App/session-side history metadata for one loaded file.
///
/// This is not persisted history schema. It describes how the currently loaded
/// `LoadedFile` relates to history, if at all.
#[derive(Debug, Clone)]
pub enum FileHistory {
    None,
    Recording {
        identity: String,
        meta: RecordingMeta,
        db_ref: Option<DatabaseRef>,
        load_origin: RecordingLoadOrigin,
        track_snapshot: Option<Box<StoredTrackSnapshot>>,
        /// How many of the recording's stored tracks are shelved. The open
        /// from history leaves those tracks out of the [`LoadedFile`], and a
        /// recording loaded from disk has none.
        shelved_tracks: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordingLoadOrigin {
    History,
    Import,
}

impl FileHistory {
    pub fn recording(identity: String, meta: RecordingMeta, db_ref: Option<DatabaseRef>) -> Self {
        Self::recording_with_shelved_tracks(identity, meta, db_ref, 0)
    }

    pub fn recording_with_shelved_tracks(
        identity: String,
        meta: RecordingMeta,
        db_ref: Option<DatabaseRef>,
        shelved_tracks: usize,
    ) -> Self {
        Self::Recording {
            identity,
            meta,
            db_ref,
            load_origin: RecordingLoadOrigin::Import,
            track_snapshot: None,
            shelved_tracks,
        }
    }

    pub fn with_load_origin(mut self, origin: RecordingLoadOrigin) -> Self {
        if let Self::Recording { load_origin, .. } = &mut self {
            *load_origin = origin;
        }
        self
    }

    pub fn with_track_snapshot(mut self, snapshot: Option<StoredTrackSnapshot>) -> Self {
        if let Self::Recording {
            db_ref,
            track_snapshot,
            ..
        } = &mut self
        {
            *track_snapshot = snapshot
                .filter(|snapshot| Some(snapshot.recording()) == db_ref.as_ref())
                .map(Box::new);
        }
        self
    }

    pub fn is_stored(&self) -> bool {
        matches!(
            self,
            Self::Recording {
                db_ref: Some(_),
                ..
            }
        )
    }

    pub fn db_ref(&self) -> Option<&DatabaseRef> {
        match self {
            Self::Recording {
                db_ref: Some(db_ref),
                ..
            } => Some(db_ref),
            Self::None | Self::Recording { db_ref: None, .. } => None,
        }
    }

    pub fn load_origin(&self) -> Option<RecordingLoadOrigin> {
        match self {
            Self::Recording { load_origin, .. } => Some(*load_origin),
            Self::None => None,
        }
    }

    pub fn meta(&self) -> Option<RecordingMeta> {
        match self {
            Self::Recording { meta, .. } => Some(*meta),
            Self::None => None,
        }
    }

    pub fn track_snapshot(&self) -> Option<&StoredTrackSnapshot> {
        match self {
            Self::Recording { track_snapshot, .. } => track_snapshot.as_deref(),
            Self::None => None,
        }
    }

    pub fn shelved_track_count(&self) -> usize {
        match self {
            Self::Recording { shelved_tracks, .. } => *shelved_tracks,
            Self::None => 0,
        }
    }

    fn identity(&self) -> Option<&str> {
        match self {
            Self::Recording { identity, .. } => Some(identity.as_str()),
            Self::None => None,
        }
    }
}

/// Read-only view of loaded files and their app/session sidecar metadata.
///
/// `FileIdx(n)` indexes the same logical file in every method on this view:
/// `files()[n]`, `get(n)`, and `entry_for(FileIdx(n))` all refer to the same
/// file. The invariant is enforced by constructing this view only from
/// [`LoadedFiles`], whose file and history sidecar storage is private and is
/// mutated through methods that keep both vectors aligned.
#[derive(Debug, Clone, Copy)]
pub struct LoadedFilesView<'a> {
    loaded_files: &'a LoadedFiles,
}

/// One loaded file paired with its app/session sidecar metadata.
#[derive(Debug, Clone, Copy)]
pub struct LoadedFileEntry<'a> {
    id: LoadedFileId,
    fi: FileIdx,
    file: &'a LoadedFile,
    history: &'a FileHistory,
    data_generation: Generation<RecordingData>,
    placement_fingerprints: &'a Mutex<PlacementFingerprints>,
}

impl<'a> LoadedFilesView<'a> {
    pub fn generation(&self) -> Generation<IndexAlignedFiles> {
        self.loaded_files.generation()
    }

    pub fn data_generation(&self) -> Generation<RecordingData> {
        self.loaded_files.data_generation()
    }

    pub fn files(&self) -> &'a [LoadedFile] {
        self.loaded_files.files()
    }

    pub fn len(&self) -> usize {
        self.loaded_files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.loaded_files.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<LoadedFileEntry<'a>> {
        let storage = self.loaded_files.storage.get();
        let id = *storage.ids.get(index)?;
        let file = storage.files().get(index)?;
        let history = storage.history.get(index)?;
        Some(LoadedFileEntry {
            id,
            fi: FileIdx::new(index),
            file,
            history,
            data_generation: storage.files.generation(),
            placement_fingerprints: &self.loaded_files.placement_fingerprints,
        })
    }

    pub fn entry_for(&self, file: FileIdx) -> Option<LoadedFileEntry<'a>> {
        self.get(file.as_usize())
    }

    /// The file `id` names, or `None` once it has been unloaded.
    pub fn entry_for_id(&self, id: LoadedFileId) -> Option<LoadedFileEntry<'a>> {
        let storage = self.loaded_files.storage.get();
        let index = storage.ids.binary_search(&id).ok()?;
        self.get(index)
    }

    pub fn entry_for_id_number(&self, id: u64) -> Option<LoadedFileEntry<'a>> {
        self.entry_for_id(LoadedFileId(id))
    }

    pub fn entries(&self) -> impl ExactSizeIterator<Item = LoadedFileEntry<'a>> + 'a {
        let storage = self.loaded_files.storage.get();
        let data_generation = storage.files.generation();
        let placement_fingerprints = &*self.loaded_files.placement_fingerprints;
        storage
            .ids
            .iter()
            .zip(storage.files())
            .zip(&storage.history)
            .enumerate()
            .map(move |(index, ((&id, file), history))| LoadedFileEntry {
                id,
                fi: FileIdx::new(index),
                file,
                history,
                data_generation,
                placement_fingerprints,
            })
    }

    /// Where the recording stored under `db_ref` sits in the list, and
    /// [`None`] where this session has not loaded it.
    pub fn stored_recording_index(&self, db_ref: &DatabaseRef) -> Option<FileIdx> {
        self.entries()
            .find(|entry| entry.history().db_ref() == Some(db_ref))
            .map(|entry| entry.fi)
    }

    pub fn file_stored_in_history(&self, file: FileIdx) -> bool {
        self.entry_for(file)
            .is_some_and(|entry| entry.is_stored_in_history())
    }

    pub fn recording_metas(&self) -> Vec<RecordingMeta> {
        self.entries()
            .filter_map(|entry| entry.history().meta())
            .collect()
    }
}

impl<'a> LoadedFileEntry<'a> {
    pub fn id(&self) -> LoadedFileId {
        self.id
    }

    pub fn file_index(&self) -> FileIdx {
        self.fi
    }

    pub fn file(&self) -> &'a LoadedFile {
        self.file
    }

    pub fn history(&self) -> &'a FileHistory {
        self.history
    }

    /// The recording identity, or `None` for files not associated with history.
    pub fn identity(&self) -> Option<&'a str> {
        self.history.identity()
    }

    pub fn is_stored_in_history(&self) -> bool {
        self.history.is_stored()
    }

    pub fn shelved_track_count(&self) -> usize {
        self.history.shelved_track_count()
    }

    /// [`LoadedFileEntry::nav_points`] with the position each fix is drawn at
    /// and the address it is reached by, leaving out the fixes of a track that
    /// has no geometry.
    pub fn addressed_fixes(&self) -> impl Iterator<Item = AddressedFix<'a>> {
        let fi = self.fi;
        self.file
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(ti, track)| Some((TrackIdx::new(ti), track.placed_points()?)))
            .flat_map(move |(ti, placed)| {
                placed
                    .iter()
                    .enumerate()
                    .map(move |(pi, placed)| AddressedFix {
                        fix: FixRef::new(TrackRef::new(fi, ti), PointIdx::new(pi)),
                        placed,
                    })
            })
    }

    pub fn fix_placement_fingerprint(&self) -> FixPlacementFingerprint {
        let mut cache = self.placement_fingerprints.lock();
        if cache.data_generation != Some(self.data_generation) {
            cache.data_generation = Some(self.data_generation);
            cache.by_file.clear();
        }
        *cache.by_file.entry(self.id).or_insert_with(|| {
            let mut digest = Xxh3::new();
            for addressed in self.addressed_fixes() {
                let (latitude, longitude) = addressed.placed.resolved_position();
                let time = addressed.placed.fix.tpv.time().utc();
                digest.update(&(addressed.fix.track.index.as_usize() as u64).to_le_bytes());
                digest.update(&(addressed.fix.point.as_usize() as u64).to_le_bytes());
                digest.update(&time.as_second().to_le_bytes());
                digest.update(&time.subsec_nanosecond().to_le_bytes());
                digest.update(&latitude.as_degrees().to_le_bytes());
                digest.update(&longitude.as_degrees().to_le_bytes());
            }
            FixPlacementFingerprint(digest.digest128())
        })
    }

    /// Every fix of the file, its tracks concatenated in track order and
    /// borrowed whenever the file holds a single track.
    ///
    /// Segmentation cuts one time-ordered stream of fixes into tracks, so the
    /// concatenation is time-ordered too - which is what lets callers binary
    /// search it.
    pub fn nav_points(&self) -> Cow<'a, [NavPoint]> {
        debug_assert!(
            tracks_are_time_ordered(&self.file.tracks),
            "the tracks of {:?} are not in ascending time order",
            self.file.metadata.filename
        );
        match self.file.tracks.as_slice() {
            [] => Cow::Borrowed(&[]),
            [only] => Cow::Borrowed(&only.points),
            tracks => Cow::Owned(
                tracks
                    .iter()
                    .flat_map(|track| track.points.iter().cloned())
                    .collect(),
            ),
        }
    }
}

/// Whether no track of `tracks` starts before the one before it ended.
fn tracks_are_time_ordered(tracks: &[LoadedTrack]) -> bool {
    tracks.windows(2).all(|pair| match pair {
        [before, after] => match (before.points.last(), after.points.first()) {
            (Some(before), Some(after)) => before.tpv.time() <= after.tpv.time(),
            (None, _) | (_, None) => true,
        },
        _ => true,
    })
}

/// The three vectors of [`LoadedFiles`] that stay index-aligned: index `n` is
/// one loaded file in `files`, its app/session history in `history` and its
/// session id in `ids`.
///
/// Public as the type parameter of the [`Generation`] that
/// [`LoadedFiles::generation`] returns. The fields stay private.
#[derive(Debug, Clone, Default)]
pub struct IndexAlignedFiles {
    files: Versioned<RecordingData>,
    history: Vec<FileHistory>,
    // IDs increase in file order, including across removals.
    ids: Vec<LoadedFileId>,
}

impl IndexAlignedFiles {
    fn files(&self) -> &[LoadedFile] {
        &self.files.get().0
    }

    fn files_mut(&mut self) -> &mut Vec<LoadedFile> {
        &mut self.files.get_mut().0
    }
}

impl Versionable for IndexAlignedFiles {}

#[derive(Debug, Clone, Default)]
pub struct RecordingData(Vec<LoadedFile>);

impl Versionable for RecordingData {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FixPlacementFingerprint(u128);

#[derive(Debug, Default)]
struct PlacementFingerprints {
    data_generation: Option<Generation<RecordingData>>,
    by_file: BTreeMap<LoadedFileId, FixPlacementFingerprint>,
}

/// Loaded files plus app/session metadata that must remain index-aligned.
///
/// The backing vectors are private so callers cannot construct mismatched file
/// and history sidecar slices. Use [`LoadedFiles::view`] when read-only
/// consumers need both the files and their sidecar metadata.
#[derive(Debug, Clone, Default)]
pub struct LoadedFiles {
    storage: Versioned<IndexAlignedFiles>,
    next_id: u64,
    placement_fingerprints: Arc<Mutex<PlacementFingerprints>>,
}

impl LoadedFiles {
    pub fn new() -> Self {
        Self::default()
    }

    /// The revision a cache over the loaded files keys on. Every method that
    /// writes to the files, to their history entries or to their ids takes a
    /// new one, through [`Versioned::get_mut`]. A call that writes nothing,
    /// such as [`LoadedFiles::remove_file`] with an out-of-range index, keeps
    /// the generation it had.
    pub fn generation(&self) -> Generation<IndexAlignedFiles> {
        self.storage.generation()
    }

    /// A new generation follows a mutable borrow of the files or a change to their indices.
    pub fn data_generation(&self) -> Generation<RecordingData> {
        self.storage.get().files.generation()
    }

    pub fn len(&self) -> usize {
        self.files().len()
    }

    pub fn is_empty(&self) -> bool {
        self.files().is_empty()
    }

    pub fn files(&self) -> &[LoadedFile] {
        self.storage.get().files()
    }

    pub fn view(&self) -> LoadedFilesView<'_> {
        let storage = self.storage.get();
        debug_assert_eq!(storage.files().len(), storage.history.len());
        debug_assert_eq!(storage.files().len(), storage.ids.len());
        LoadedFilesView { loaded_files: self }
    }

    pub fn files_mut(&mut self) -> &mut [LoadedFile] {
        self.storage.get_mut().files_mut()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, LoadedFile> {
        self.files().iter()
    }

    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, LoadedFile> {
        self.files_mut().iter_mut()
    }

    pub fn get(&self, index: usize) -> Option<&LoadedFile> {
        self.files().get(index)
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut LoadedFile> {
        self.files_mut().get_mut(index)
    }

    pub fn push(&mut self, file: LoadedFile, history: FileHistory) {
        assert!(self.next_id < u64::MAX, "loaded file ids exhausted");
        let id = LoadedFileId(self.next_id);
        self.next_id += 1;
        let storage = self.storage.get_mut();
        storage.files_mut().push(file);
        storage.history.push(history);
        storage.ids.push(id);
        debug_assert_eq!(storage.files().len(), storage.history.len());
        debug_assert_eq!(storage.files().len(), storage.ids.len());
    }

    /// Replace the file at `index` and the history entry beside it, keeping
    /// that entry's position in the list and its [`LoadedFileId`]. Leaves the
    /// list as it is where `index` is past the end.
    #[expect(
        clippy::indexing_slicing,
        reason = "the early return leaves index inside both vectors, which hold one entry each per loaded file"
    )]
    pub fn replace_file(&mut self, index: usize, file: LoadedFile, history: FileHistory) {
        if index >= self.len() {
            return;
        }
        let storage = self.storage.get_mut();
        storage.files_mut()[index] = file;
        storage.history[index] = history;
        debug_assert_eq!(storage.files().len(), storage.history.len());
        debug_assert_eq!(storage.files().len(), storage.ids.len());
    }

    /// `resegment` partitions each file's existing fixes in their original order.
    pub fn resegment_files(&mut self, mut resegment: impl FnMut(LoadedFile) -> LoadedFile) {
        let IndexAlignedFiles { files, history, .. } = self.storage.get_mut();
        let files_vec = &mut files.get_mut().0;
        let existing_files = mem::take(files_vec);
        files_vec.reserve(existing_files.len());
        for (file, history) in existing_files.into_iter().zip(history) {
            let before_rows: Vec<(usize, usize)> = file
                .tracks
                .iter()
                .map(|track| (track.metadata.index, track.points.len()))
                .collect();
            let resegmented = resegment(file);
            let same_rows = before_rows.len() == resegmented.tracks.len()
                && before_rows
                    .iter()
                    .zip(&resegmented.tracks)
                    .all(|(&(index, len), after)| {
                        index == after.metadata.index && len == after.points.len()
                    });
            if !same_rows && let FileHistory::Recording { track_snapshot, .. } = history {
                *track_snapshot = None;
            }
            files_vec.push(resegmented);
        }
    }

    /// A later mutation can invalidate an intermediate snapshot before the view receives it.
    pub fn apply_track_snapshot_updates<'a>(
        &mut self,
        updates: &'a [StoredTrackSnapshotUpdate],
    ) -> Vec<(LoadedFileId, &'a StoredTrackSnapshotUpdate)> {
        if updates.is_empty() {
            return Vec::new();
        }
        let mut updates_by_recording: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for update in updates {
            updates_by_recording
                .entry(update.before().recording())
                .or_default()
                .push(update);
        }
        let IndexAlignedFiles {
            files,
            history,
            ids,
        } = self.storage.get_mut();
        let mut adopted = Vec::new();
        for ((file, history), &id) in files.get().0.iter().zip(history).zip(ids.iter()) {
            let FileHistory::Recording {
                identity,
                db_ref,
                track_snapshot: Some(snapshot),
                ..
            } = history
            else {
                continue;
            };
            let Some(updates) = updates_by_recording.get(snapshot.recording()) else {
                continue;
            };
            for update in updates {
                if db_ref.as_ref() == Some(update.before().recording())
                    && snapshot.same_layout_and_payload(update.before())
                    && file.tracks.iter().all(|track| {
                        track
                            .metadata
                            .index
                            .checked_sub(1)
                            .and_then(|row| update.after().rows().get(row))
                            .is_some_and(|row| row.state != TrackState::Deleted)
                    })
                {
                    if update.before().recording() != update.after().recording() {
                        let recording = update.after().recording();
                        identity.clone_from(&recording.identity);
                        *db_ref = Some(recording.clone());
                    }
                    **snapshot = update.after().clone();
                    adopted.push((id, *update));
                }
            }
        }
        adopted
    }

    pub fn remove_file(&mut self, index: usize) -> Option<(LoadedFile, FileHistory)> {
        if index >= self.len() {
            return None;
        }
        let storage = self.storage.get_mut();
        let file = storage.files_mut().remove(index);
        let history = storage.history.remove(index);
        storage.ids.remove(index);
        debug_assert_eq!(storage.files().len(), storage.history.len());
        debug_assert_eq!(storage.files().len(), storage.ids.len());
        Some((file, history))
    }
}

impl Deref for LoadedFiles {
    type Target = [LoadedFile];

    fn deref(&self) -> &Self::Target {
        self.files()
    }
}

impl Index<usize> for LoadedFiles {
    type Output = LoadedFile;

    #[expect(
        clippy::indexing_slicing,
        reason = "Index follows Vec indexing semantics"
    )]
    fn index(&self, index: usize) -> &Self::Output {
        &self.files()[index]
    }
}

impl IndexMut<usize> for LoadedFiles {
    #[expect(
        clippy::indexing_slicing,
        reason = "IndexMut follows Vec indexing semantics"
    )]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.files_mut()[index]
    }
}

impl<'a> IntoIterator for &'a LoadedFiles {
    type Item = &'a LoadedFile;
    type IntoIter = std::slice::Iter<'a, LoadedFile>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut LoadedFiles {
    type Item = &'a mut LoadedFile;
    type IntoIter = std::slice::IterMut<'a, LoadedFile>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// Prefix marking an identity that GeoTrace derived automatically from the
/// recording's title/device/filename. An identity the SDK supplied is stored
/// unprefixed. Produced by `gt_loader::derive_identity`.
pub const AUTO_IDENTITY_PREFIX: &str = "auto:";

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gt_test_utils::fixtures;
    use jiff::{SignedDuration, Timestamp};
    use rstest::rstest;

    use super::{FileHistory, LoadedFiles};
    use crate::test_util;

    #[test]
    fn identity_is_some_for_recordings_and_none_otherwise() {
        let recording = FileHistory::recording(
            "auto:ride.gtd".to_owned(),
            test_util::empty_recording_meta(),
            None,
        );
        assert_eq!(recording.identity(), Some("auto:ride.gtd"));
        assert_eq!(FileHistory::None.identity(), None);
    }

    #[test]
    fn display_identity_strips_auto_prefix() {
        assert_eq!(
            super::display_identity("auto:Morning ride"),
            ("Morning ride", true)
        );
        assert_eq!(
            super::display_identity("explicit-id"),
            ("explicit-id", false)
        );
    }

    /// An id must name the same file for as long as it stays loaded, and must
    /// never be handed out again once its file is unloaded: a log's association
    /// target is keyed by it, while [`gt_types::FileIdx`] shifts on a removal.
    #[test]
    fn a_file_keeps_its_id_when_an_earlier_file_is_removed() {
        let mut files = LoadedFiles::new();
        files.push(test_util::empty_file(), FileHistory::None);
        files.push(test_util::empty_file(), FileHistory::None);
        let second = files.view().get(1).map(|entry| entry.id());

        files.remove_file(0);
        files.push(test_util::empty_file(), FileHistory::None);

        assert_eq!(files.view().get(0).map(|entry| entry.id()), second);
        assert_ne!(
            files.view().get(1).map(|entry| entry.id()),
            second,
            "the id of a removed file is never handed out again"
        );
    }

    /// A recording's fixes are read as one time-ordered slice, whatever number
    /// of tracks segmentation cut them into.
    #[rstest]
    #[case::without_tracks(&[], &[])]
    #[case::one_track(&[(0, 2)], &[0, 1])]
    #[case::several_tracks(&[(0, 2), (10, 3)], &[0, 1, 10, 11, 12])]
    fn nav_points_join_a_files_tracks_in_time_order(
        #[case] tracks: &[(i64, usize)],
        #[case] expected_seconds: &[i64],
    ) {
        let mut file = test_util::empty_file();
        file.tracks = tracks
            .iter()
            .map(|(first_second, count)| {
                gt_test_utils::loaded_track_with_points(fixtures::nav_points_from(
                    Timestamp::UNIX_EPOCH + SignedDuration::from_secs(*first_second),
                    *count,
                    1,
                ))
            })
            .collect();
        let mut files = LoadedFiles::new();
        files.push(file, FileHistory::None);

        let joined = files
            .view()
            .get(0)
            .map(|entry| entry.nav_points().into_owned())
            .expect("the fixture file is loaded");

        assert_eq!(
            joined
                .iter()
                .map(|point| point.tpv.time().utc().as_second())
                .collect::<Vec<_>>(),
            expected_seconds
        );
    }

    /// Every path that can change a fix, a track or the file list takes its
    /// mutable borrow through [`Versioned::get_mut`], which takes a new
    /// generation. A cache over the files compares generations to skip
    /// recomputing while nothing changed.
    #[rstest]
    #[case::push(|files: &mut LoadedFiles| files.push(test_util::empty_file(), FileHistory::None))]
    #[case::remove_file(|files: &mut LoadedFiles| {
        assert!(files.remove_file(0).is_some());
    })]
    #[case::replace_file(|files: &mut LoadedFiles| {
        files.replace_file(0, test_util::empty_file(), FileHistory::None);
    })]
    #[case::files_mut(|files: &mut LoadedFiles| {
        for file in files.files_mut() {
            file.tracks.clear();
        }
    })]
    #[case::iter_mut(|files: &mut LoadedFiles| {
        for file in files.iter_mut() {
            file.tracks.clear();
        }
    })]
    #[case::get_mut(|files: &mut LoadedFiles| {
        if let Some(file) = files.get_mut(0) {
            file.tracks.clear();
        }
    })]
    #[case::index_mut(|files: &mut LoadedFiles| files[0].tracks.clear())]
    fn recording_data_mutations_take_new_generations(#[case] mutate: fn(&mut LoadedFiles)) {
        let mut files = LoadedFiles::new();
        files.push(test_util::empty_file(), FileHistory::None);
        let before = files.generation();
        let data_before = files.data_generation();

        mutate(&mut files);

        assert_ne!(files.generation(), before);
        assert_ne!(files.data_generation(), data_before);
    }

    #[test]
    fn removing_a_file_that_is_not_loaded_keeps_the_generation() {
        let mut files = LoadedFiles::new();
        files.push(test_util::empty_file(), FileHistory::None);
        let before = files.generation();

        assert!(files.remove_file(1).is_none());

        assert_eq!(files.generation(), before);
    }

    #[test]
    fn replacing_a_file_that_is_not_loaded_keeps_the_generation() {
        let mut files = LoadedFiles::new();
        files.push(test_util::empty_file(), FileHistory::None);
        let before = files.generation();

        files.replace_file(1, test_util::empty_file(), FileHistory::None);

        assert_eq!(files.generation(), before);
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn resegment_files_hands_ownership_so_unique_track_points_unwrap_without_cloning() {
        let points = fixtures::nav_points_from(Timestamp::UNIX_EPOCH, 4, 1);
        let original_ptr = points.as_ptr();
        let mut file = test_util::empty_file();
        file.tracks = vec![gt_test_utils::loaded_track_with_points(points)];

        let mut files = LoadedFiles::new();
        files.push(file, FileHistory::None);

        let mut unwrapped_ptr = None;
        files.resegment_files(|mut owned| {
            let track = owned.tracks.pop().expect("one track");
            let pts = Arc::try_unwrap(track.points).expect("uniquely owned track points");
            unwrapped_ptr = Some(pts.as_ptr());
            owned
                .tracks
                .push(gt_test_utils::loaded_track_with_points(pts));
            owned
        });

        assert_eq!(unwrapped_ptr, Some(original_ptr));
        assert_eq!(files.files()[0].tracks[0].points.as_ptr(), original_ptr);
    }
}
