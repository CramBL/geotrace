use std::borrow::Cow;
use std::io;
use std::path::Path;
use std::sync::Arc;

use gt_history_types::{
    ATTR_DEBUG_TAG, ATTR_END_US, ATTR_EVENT_MARKER_COUNT, ATTR_GTD_SIZE_BYTES, ATTR_IDENTITY,
    ATTR_MARKER_COUNT, ATTR_NAV_POINT_COUNT, ATTR_SAT_REPORT_COUNT, ATTR_SEG_CLOCK_SIGMAS,
    ATTR_SEG_DETECT_CLOCK, ATTR_SEG_GAP_US, ATTR_SEG_PLACEMENT_RULE, ATTR_SEG_SPLIT_RULE,
    ATTR_START_US, CURRENT_UI_STATE_VERSION, ChannelSummary, DatabaseRef, DbError,
    GTD_CHANNEL_COMPONENTS_ATTR, GTD_CHANNEL_DESCRIPTION_ATTR, GTD_CHANNEL_TIME_DATASET,
    GTD_CHANNEL_UNIT_ATTR, GTD_CHANNELS_GROUP, GTD_META_DEVICE_ATTR, GTD_META_NOTES_ATTR,
    GTD_META_TITLE_ATTR, GTD_META_TRAVEL_MODE_ATTR, GTD_VERSION_ATTR, GTD_VERSION_FALLBACK,
    HIDDEN_TRACKS_DATASET, HistoryAccess, LogAttachmentId, LogAttachmentListingEntry,
    LogAttachmentReadError, NavPointTimeRange, RecordingDebugTag, RecordingEntry, RecordingInsert,
    RecordingMeta, RecordingReplacement, RecordingUiState, SNAP_BLOB_DATASET, SNAP_GROUP,
    StoredFixPlacementRule, StoredRecording, StoredSegmentation, StoredTrackSplitRule,
    StoredTrackTable, StoredUiStateVersion, TRACK_END_DATASET, TRACK_START_DATASET,
    TRACK_STATE_DATASET, TRACKS_GROUP, TrackLayoutVisibility, TrackRange, TrackState,
    UI_STATE_GROUP, UI_STATE_VERSION_ATTR, UiStateVersionReporter, UnreadableTrackColumn,
};
use hdf5::file::FileSpaceStrategy;
use hdf5::{Group, IndexType, IterationOrder};
use thiserror::Error;

pub(crate) use identity_rename::{
    RENAME_SCHEMA_VERSION, recording_has_independent_links, rename_identity,
};

mod identity_rename;

/// The fixed-capacity ladder the string-attribute readers share: pick the
/// smallest compile-time capacity that holds the on-disk size `$len`, then hand
/// the concrete `$fixed<CAP>` type to the `$read` macro.
///
/// libhdf5 converts between fixed string sizes but offers no fixed -> variable
/// conversion path, so a fixed-length attribute cannot be read straight into
/// `VarLenUnicode`. It must be read into a fixed buffer at least as large as the
/// on-disk capacity.
///
/// This ladder keys off the *on-disk capacity* `n` reported by the descriptor,
/// while [`write_string_attr`] chooses its capacity from the string's *byte
/// length*. The `<=` bounds here (against the `<` bounds there) make the reader
/// land in the exact bucket the writer emitted.
macro_rules! read_at_capacity {
    ($read:ident, $fixed:ident, $len:expr) => {{
        let len = $len;
        if len <= 64 {
            $read!($fixed<64>)
        } else if len <= 256 {
            $read!($fixed<256>)
        } else if len <= 1024 {
            $read!($fixed<1024>)
        } else if len <= 8192 {
            $read!($fixed<8192>)
        } else {
            return Err(InternalError::Hdf5(hdf5::Error::from(format!(
                "string attribute too long to copy in place ({len} bytes)"
            ))));
        }
    }};
}

#[derive(Debug, Error)]
pub(crate) enum InternalError {
    /// A rename could not proceed without losing or overwriting data.
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Hdf5(#[from] hdf5::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Snapshot(#[from] DbError),
}

impl From<InternalError> for DbError {
    fn from(e: InternalError) -> Self {
        match e {
            InternalError::Hdf5(e) => DbError::Backend(e.to_string()),
            InternalError::Io(e) => DbError::Io(e),
            InternalError::Conflict(msg) => DbError::Backend(msg),
            InternalError::Snapshot(error) => error,
        }
    }
}

pub(crate) fn matches_attrs(meta: &RecordingMeta, group: &Group) -> bool {
    let read_i64 = |name: &str| group.attr(name).and_then(|a| a.read_scalar::<i64>()).ok();
    let read_u64 = |name: &str| group.attr(name).and_then(|a| a.read_scalar::<u64>()).ok();

    let Some(start_us) = read_i64(ATTR_START_US) else {
        return false;
    };
    let Some(nav_point_count) = read_u64(ATTR_NAV_POINT_COUNT) else {
        return false;
    };
    let Some(sat_report_count) = read_u64(ATTR_SAT_REPORT_COUNT) else {
        return false;
    };
    let Some(marker_count) = read_u64(ATTR_MARKER_COUNT) else {
        return false;
    };
    let Some(event_marker_count) = read_u64(ATTR_EVENT_MARKER_COUNT) else {
        return false;
    };

    meta.matches(
        start_us,
        nav_point_count,
        sat_report_count,
        marker_count,
        event_marker_count,
        group
            .attr(ATTR_DEBUG_TAG)
            .and_then(|a| a.read_scalar::<u64>())
            .ok()
            .and_then(|value| RecordingDebugTag::from_attribute_value(Some(value))),
    )
}

#[derive(Clone, Copy, Default)]
struct RecordingAttrMask(u16);

impl RecordingAttrMask {
    fn all() -> Self {
        Self(u16::MAX)
    }

    fn scan(group: &Group) -> Result<Self, hdf5::Error> {
        let mut mask = Self::default();
        group.iter_attrs(IndexType::Name, IterationOrder::Native, |name, _| {
            mask.record(name);
            Ok(())
        })?;
        Ok(mask)
    }

    fn scan_with_attachments(group: &Group) -> Result<(Self, Vec<String>), hdf5::Error> {
        let mut mask = Self::default();
        let mut attachment_keys = Vec::new();
        group.iter_attrs(IndexType::Name, IterationOrder::Native, |name, _| {
            mask.record(name);
            if LogAttachmentId::from_attr_key(name).is_some() {
                attachment_keys.push(name.to_owned());
            }
            Ok(())
        })?;
        Ok((mask, attachment_keys))
    }

    fn record(&mut self, name: &str) {
        let bit = match name {
            ATTR_IDENTITY => Self::IDENTITY,
            ATTR_START_US => Self::START_US,
            ATTR_END_US => Self::END_US,
            ATTR_NAV_POINT_COUNT => Self::NAV_POINT_COUNT,
            ATTR_SAT_REPORT_COUNT => Self::SAT_REPORT_COUNT,
            ATTR_MARKER_COUNT => Self::MARKER_COUNT,
            ATTR_EVENT_MARKER_COUNT => Self::EVENT_MARKER_COUNT,
            ATTR_GTD_SIZE_BYTES => Self::GTD_SIZE_BYTES,
            ATTR_DEBUG_TAG => Self::DEBUG_TAG,
            GTD_META_TITLE_ATTR => Self::TITLE,
            GTD_META_DEVICE_ATTR => Self::DEVICE,
            GTD_META_NOTES_ATTR => Self::NOTES,
            GTD_META_TRAVEL_MODE_ATTR => Self::TRAVEL_MODE,
            _ => 0,
        };
        self.0 |= bit;
    }

    fn contains(self, bits: u16) -> bool {
        (self.0 & bits) == bits
    }

    const IDENTITY: u16 = 1 << 0;
    const START_US: u16 = 1 << 1;
    const END_US: u16 = 1 << 2;
    const NAV_POINT_COUNT: u16 = 1 << 3;
    const SAT_REPORT_COUNT: u16 = 1 << 4;
    const MARKER_COUNT: u16 = 1 << 5;
    const EVENT_MARKER_COUNT: u16 = 1 << 6;
    const GTD_SIZE_BYTES: u16 = 1 << 7;
    const DEBUG_TAG: u16 = 1 << 8;
    const TITLE: u16 = 1 << 9;
    const DEVICE: u16 = 1 << 10;
    const NOTES: u16 = 1 << 11;
    const TRAVEL_MODE: u16 = 1 << 12;

    const REQUIRED_META: u16 = Self::START_US
        | Self::NAV_POINT_COUNT
        | Self::SAT_REPORT_COUNT
        | Self::MARKER_COUNT
        | Self::EVENT_MARKER_COUNT;
}

fn read_recording_meta_with_mask(group: &Group, mask: RecordingAttrMask) -> Option<RecordingMeta> {
    if !mask.contains(RecordingAttrMask::REQUIRED_META) {
        return None;
    }

    let read_i64 = |bit: u16, name: &str| {
        mask.contains(bit)
            .then(|| group.attr(name).and_then(|a| a.read_scalar::<i64>()).ok())
            .flatten()
    };
    let read_u64 = |bit: u16, name: &str| {
        mask.contains(bit)
            .then(|| group.attr(name).and_then(|a| a.read_scalar::<u64>()).ok())
            .flatten()
    };

    let start_us = read_i64(RecordingAttrMask::START_US, ATTR_START_US)?;
    let end_us = read_i64(RecordingAttrMask::END_US, ATTR_END_US).unwrap_or(start_us);
    let nav_point_count = read_u64(RecordingAttrMask::NAV_POINT_COUNT, ATTR_NAV_POINT_COUNT)?;

    Some(RecordingMeta {
        time_range: NavPointTimeRange::from_stored_attributes(nav_point_count, start_us..=end_us),
        nav_point_count,
        sat_report_count: read_u64(RecordingAttrMask::SAT_REPORT_COUNT, ATTR_SAT_REPORT_COUNT)?,
        marker_count: read_u64(RecordingAttrMask::MARKER_COUNT, ATTR_MARKER_COUNT)?,
        event_marker_count: read_u64(
            RecordingAttrMask::EVENT_MARKER_COUNT,
            ATTR_EVENT_MARKER_COUNT,
        )?,
        gtd_size_bytes: read_u64(RecordingAttrMask::GTD_SIZE_BYTES, ATTR_GTD_SIZE_BYTES)
            .unwrap_or(0),
        debug_tag: RecordingDebugTag::from_attribute_value(read_u64(
            RecordingAttrMask::DEBUG_TAG,
            ATTR_DEBUG_TAG,
        )),
    })
}

fn read_recording_meta(group: &Group) -> Option<RecordingMeta> {
    let mask = RecordingAttrMask::scan(group).unwrap_or_else(|_| RecordingAttrMask::all());
    read_recording_meta_with_mask(group, mask)
}

fn read_group_string_attr(group: &Group, name: &str) -> Result<String, InternalError> {
    let attr = group.attr(name)?;
    let descriptor = attr
        .dtype()?
        .to_descriptor()
        .map_err(|e| InternalError::Hdf5(hdf5::Error::from(e.to_string())))?;
    read_string_attr(&attr, &descriptor)
}

fn recording_identity(group: &Group) -> Option<String> {
    read_group_string_attr(group, ATTR_IDENTITY).ok()
}

fn identity_for_group(group: &Group, storage_name: &str) -> String {
    gt_history_types::stored_identity_for_group(
        storage_name,
        read_group_string_attr(group, ATTR_IDENTITY).ok(),
    )
}

fn ensure_identity_group(by_id: &Group, identity: &str) -> Result<Group, InternalError> {
    if let Some((_, group)) = find_identity_group(by_id, identity, None)? {
        return Ok(group);
    }
    let storage_name = gt_history_types::identity_group_name(identity);
    let id_grp = by_id
        .create_group(&storage_name)
        .or_else(|_| by_id.group(&storage_name))?;
    if identity_for_group(&id_grp, &storage_name) != identity {
        return Err(InternalError::Conflict(format!(
            "the storage group for identity {identity:?} belongs to another identity"
        )));
    }
    if id_grp.attr(ATTR_IDENTITY).is_err() {
        write_string_attr(&id_grp, ATTR_IDENTITY, identity)?;
    }
    Ok(id_grp)
}

fn matching_identity_groups<'a>(
    by_id: &'a Group,
    identity: &'a str,
    recording_group: Option<&'a str>,
) -> impl Iterator<Item = (String, Group)> + 'a {
    gt_history_types::identity_group_candidates(identity).filter_map(move |name| {
        if !by_id.link_exists(&name) {
            return None;
        }
        let group = by_id.group(&name).ok()?;
        (identity_for_group(&group, &name) == identity
            && recording_group.is_none_or(|recording| {
                gt_history_types::is_history_link_name(recording)
                    && group.link_exists(recording)
                    && group.group(recording).is_ok()
            }))
        .then(|| (name.into_owned(), group))
    })
}

pub(crate) fn find_identity_group(
    by_id: &Group,
    identity: &str,
    recording_group: Option<&str>,
) -> Result<Option<(String, Group)>, InternalError> {
    let mut matching = self::matching_identity_groups(by_id, identity, recording_group);
    let selected = matching.next();
    if let Some(recording) = recording_group {
        if matching.next().is_some() {
            return Err(InternalError::Conflict(format!(
                "ambiguous stored recording {identity:?}/{recording:?}"
            )));
        }
        if let Some((_, identity)) = &selected {
            identity_rename::require_unstaged_recording(identity, recording)?;
        }
    }
    Ok(selected)
}

fn open_identity_group(
    by_id: &Group,
    identity: &str,
    recording_group: Option<&str>,
) -> Result<Group, InternalError> {
    find_identity_group(by_id, identity, recording_group)?
        .map(|(_, group)| group)
        .ok_or_else(|| {
            let message = match recording_group {
                Some(group) => {
                    format!("no recording {identity:?}/{group:?} in the history database")
                }
                None => format!("no history identity {identity:?}"),
            };
            hdf5::Error::from(message).into()
        })
}

pub(crate) struct ExistingDatabasePlan {
    pub(crate) schema_version: i64,
    pub(crate) has_pending_rename: bool,
    pub(crate) has_replacement_stage: bool,
    pub(crate) has_persistent_fsm: bool,
    pub(crate) has_unindexed_recordings: bool,
}

impl ExistingDatabasePlan {
    pub(crate) fn needs_repair(&self) -> bool {
        self.has_pending_rename || self.has_replacement_stage || self.has_unindexed_recordings
    }
}

pub(crate) fn inspect_existing_database(
    file: &hdf5::File,
    schema_version: i64,
) -> Result<ExistingDatabasePlan, InternalError> {
    let has_pending_rename = identity_rename::validate_pending_renames(file, schema_version)?;
    let has_replacement_stage = if file.link_exists("meta")
        && let Ok(meta_grp) = file.group("meta")
    {
        meta_grp
            .member_names()?
            .iter()
            .any(|name| name.starts_with(REPLACEMENT_STAGE_PREFIX))
    } else {
        false
    };
    let has_persistent_fsm = file.fcpl().is_ok_and(|fcpl| {
        matches!(
            fcpl.file_space_strategy(),
            FileSpaceStrategy::FreeSpaceManager { persist: true, .. }
        )
    });
    let has_unindexed_recordings = if has_pending_rename || has_replacement_stage {
        false
    } else {
        let root = file.group("/")?;
        let mut unindexed = Vec::new();
        collect_unindexed_recording_paths(&root, "/", None, &mut unindexed)?;
        !unindexed.is_empty()
    };
    Ok(ExistingDatabasePlan {
        schema_version,
        has_pending_rename,
        has_replacement_stage,
        has_persistent_fsm,
        has_unindexed_recordings,
    })
}

fn indexed_identity_for_storage_name(storage_name: &str) -> Option<Cow<'_, str>> {
    if storage_name.contains('/') {
        return None;
    }
    if let Some(decoded) = gt_history_types::identity_from_group_name(storage_name)
        && gt_history_types::identity_group_name(&decoded) == storage_name
    {
        return Some(Cow::Owned(decoded));
    }
    Some(Cow::Borrowed(storage_name))
}

fn is_indexed_recording_path(path: &str, identity: &str) -> bool {
    let Some((parent, _)) = path.rsplit_once('/') else {
        return false;
    };
    let Some(storage_name) = parent.strip_prefix("/by_identity/") else {
        return false;
    };
    if storage_name.contains('/') {
        return false;
    }
    (!identity.contains('/') && storage_name == identity)
        || storage_name == gt_history_types::identity_group_name(identity)
}

fn collect_unindexed_recording_paths(
    group: &Group,
    path: &str,
    expected_identity: Option<&str>,
    out: &mut Vec<String>,
) -> Result<(), InternalError> {
    let mask = RecordingAttrMask::scan(group).unwrap_or_else(|_| RecordingAttrMask::all());
    if mask.contains(RecordingAttrMask::IDENTITY | RecordingAttrMask::REQUIRED_META)
        && let Some(identity) = recording_identity(group)
    {
        if expected_identity == Some(identity.as_str()) {
            return Ok(());
        }
        if read_recording_meta_with_mask(group, mask).is_some() {
            if !is_indexed_recording_path(path, &identity) {
                out.push(path.to_owned());
            }
            return Ok(());
        }
    }

    let children_expected_identity = path
        .strip_prefix("/by_identity/")
        .and_then(indexed_identity_for_storage_name);
    for name in group.member_names_by(IndexType::Name, IterationOrder::Native)? {
        let Ok(child) = group.group(&name) else {
            continue;
        };
        let child_path = if path == "/" {
            format!("/{name}")
        } else {
            format!("{path}/{name}")
        };
        collect_unindexed_recording_paths(
            &child,
            &child_path,
            children_expected_identity.as_deref(),
            out,
        )?;
    }
    Ok(())
}

fn find_indexed_recording(
    file: &hdf5::File,
    meta: &RecordingMeta,
) -> Result<Option<DatabaseRef>, InternalError> {
    let Ok(by_id) = file.group("by_identity") else {
        return Ok(None);
    };
    for storage_name in by_id.member_names()? {
        let Ok(id_grp) = by_id.group(&storage_name) else {
            continue;
        };
        let identity = identity_for_group(&id_grp, &storage_name);
        for rec_name in id_grp.member_names()? {
            if let Ok(rec_grp) = id_grp.group(&rec_name)
                && matches_attrs(meta, &rec_grp)
            {
                return Ok(Some(DatabaseRef {
                    identity,
                    group_name: rec_name,
                }));
            }
        }
    }
    Ok(None)
}

pub(crate) fn repair_unindexed_recordings(
    db_path: &Path,
    schema_version: i64,
) -> Result<(), InternalError> {
    let file = hdf5::File::open_rw(db_path)?;
    let mut invalidated = false;
    let mut before_link_change = || {
        if !invalidated {
            HistoryAccess::lock().invalidate_database_snapshots(db_path)?;
            invalidated = true;
        }
        Ok(())
    };

    // Must run before the scan below: that scan would otherwise take a stage
    // for a recording stored outside `by_identity` and file it under the
    // stage's own name.
    let mut resolved_stages = 0_usize;
    let rename_guarded = schema_version == RENAME_SCHEMA_VERSION;
    let meta = file.group("meta");
    if rename_guarded && meta.is_err() {
        return Err(identity_rename::guarded_schema_error().into());
    }
    if let Ok(meta_grp) = meta {
        let stages = meta_grp.member_names()?;
        let renames = stages
            .iter()
            .filter(|name| name.starts_with(identity_rename::STAGE_PREFIX));
        if rename_guarded && renames.clone().count() != 1 {
            return Err(identity_rename::guarded_schema_error().into());
        }
        for name in renames {
            identity_rename::recover_stage(&file, &meta_grp, name, &mut before_link_change)?;
            resolved_stages += 1;
        }
        for name in stages {
            if name.starts_with(REPLACEMENT_STAGE_PREFIX) {
                resolve_replacement_stage(&file, &name, &mut before_link_change)?;
                resolved_stages += 1;
            }
        }
    }

    let root = file.group("/")?;
    let mut paths = Vec::new();
    collect_unindexed_recording_paths(&root, "/", None, &mut paths)?;
    if paths.is_empty() {
        if resolved_stages > 0 {
            file.flush()?;
        }
        return Ok(());
    }

    let by_id = file.group("by_identity")?;
    let mut repaired = 0_usize;
    let mut removed_duplicates = 0_usize;
    for path in paths {
        let rec_grp = file.group(&path)?;
        let Some(identity) = recording_identity(&rec_grp) else {
            log::warn!("History recording at {path:?} has no identity; leaving it in place");
            continue;
        };
        if is_indexed_recording_path(&path, &identity) {
            continue;
        }

        let Some(meta) = read_recording_meta(&rec_grp) else {
            log::warn!(
                "History recording at {path:?} has incomplete metadata; leaving it in place"
            );
            continue;
        };
        let Some(rec_name) = path.rsplit('/').next().filter(|name| !name.is_empty()) else {
            log::warn!("History recording at {path:?} has no group name; leaving it in place");
            continue;
        };

        if let Some(existing) = find_indexed_recording(&file, &meta)? {
            before_link_change()?;
            file.unlink(&path)?;
            removed_duplicates += 1;
            log::warn!(
                "Removed unindexed duplicate history recording at {path:?}; indexed as identity={:?}, group={:?}",
                existing.identity,
                existing.group_name
            );
            continue;
        }

        if find_identity_group(&by_id, &identity, Some(rec_name))?.is_some() {
            before_link_change()?;
            file.unlink(&path)?;
            removed_duplicates += 1;
            log::warn!(
                "Removed unindexed history recording at {path:?}; destination group already exists for identity={identity:?}, group={rec_name:?}"
            );
            continue;
        }

        let id_grp = ensure_identity_group(&by_id, &identity)?;
        before_link_change()?;
        rec_grp.copy_to(&id_grp, rec_name)?;
        file.unlink(&path)?;
        repaired += 1;
        log::warn!(
            "Moved unindexed history recording from {path:?} into /by_identity using identity={identity:?}, group={rec_name:?}"
        );
    }

    if repaired > 0 || removed_duplicates > 0 || resolved_stages > 0 {
        file.flush()?;
    }
    if repaired > 0 || removed_duplicates > 0 {
        log::warn!(
            "Repaired history database at {}: moved {repaired} recording(s), removed {removed_duplicates} duplicate orphan(s)",
            db_path.display()
        );
    }
    Ok(())
}

pub(crate) fn is_duplicate(
    db_path: &std::path::Path,
    meta: &RecordingMeta,
) -> Result<bool, InternalError> {
    let file = hdf5::File::open(db_path)?;
    if let Ok(by_id) = file.group("by_identity") {
        for id_name in by_id.member_names()? {
            if let Ok(id_grp) = by_id.group(&id_name) {
                for rec_name in id_grp.member_names()? {
                    if let Ok(rec_grp) = id_grp.group(&rec_name)
                        && matches_attrs(meta, &rec_grp)
                    {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

/// HDF5's metadata checksum (Jenkins `lookup3`, little-endian, `initval = 0`),
/// matching libhdf5's `H5_checksum_lookup3`.
///
/// Needed because clearing the superblock status flag changes a byte the
/// superblock checksum covers. libhdf5 exposes no API to do this (only the
/// standalone `h5clear` tool, which is not bundled), so the checksum must be
/// recomputed by hand.
fn jenkins_lookup3(data: &[u8]) -> u32 {
    fn rot(x: u32, k: u32) -> u32 {
        x.rotate_left(k)
    }
    let byte = |i: usize| -> u32 { data.get(i).copied().map_or(0, u32::from) };

    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    let mut a = 0xdead_beef_u32.wrapping_add(len);
    let mut b = a;
    let mut c = a;

    let mut pos = 0usize;
    let mut remaining = data.len();
    while remaining > 12 {
        a = a.wrapping_add(
            byte(pos) | byte(pos + 1) << 8 | byte(pos + 2) << 16 | byte(pos + 3) << 24,
        );
        b = b.wrapping_add(
            byte(pos + 4) | byte(pos + 5) << 8 | byte(pos + 6) << 16 | byte(pos + 7) << 24,
        );
        c = c.wrapping_add(
            byte(pos + 8) | byte(pos + 9) << 8 | byte(pos + 10) << 16 | byte(pos + 11) << 24,
        );
        a = a.wrapping_sub(c);
        a ^= rot(c, 4);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a);
        b ^= rot(a, 6);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b);
        c ^= rot(b, 8);
        b = b.wrapping_add(a);
        a = a.wrapping_sub(c);
        a ^= rot(c, 16);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a);
        b ^= rot(a, 19);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b);
        c ^= rot(b, 4);
        b = b.wrapping_add(a);
        pos += 12;
        remaining -= 12;
    }
    if remaining == 0 {
        return c;
    }
    // Add the final 1..=12 bytes (the C `switch` with fall-through).
    if remaining >= 12 {
        c = c.wrapping_add(byte(pos + 11) << 24);
    }
    if remaining >= 11 {
        c = c.wrapping_add(byte(pos + 10) << 16);
    }
    if remaining >= 10 {
        c = c.wrapping_add(byte(pos + 9) << 8);
    }
    if remaining >= 9 {
        c = c.wrapping_add(byte(pos + 8));
    }
    if remaining >= 8 {
        b = b.wrapping_add(byte(pos + 7) << 24);
    }
    if remaining >= 7 {
        b = b.wrapping_add(byte(pos + 6) << 16);
    }
    if remaining >= 6 {
        b = b.wrapping_add(byte(pos + 5) << 8);
    }
    if remaining >= 5 {
        b = b.wrapping_add(byte(pos + 4));
    }
    if remaining >= 4 {
        a = a.wrapping_add(byte(pos + 3) << 24);
    }
    if remaining >= 3 {
        a = a.wrapping_add(byte(pos + 2) << 16);
    }
    if remaining >= 2 {
        a = a.wrapping_add(byte(pos + 1) << 8);
    }
    a = a.wrapping_add(byte(pos));

    c ^= b;
    c = c.wrapping_sub(rot(b, 14));
    a ^= c;
    a = a.wrapping_sub(rot(c, 11));
    b ^= a;
    b = b.wrapping_sub(rot(a, 25));
    c ^= b;
    c = c.wrapping_sub(rot(b, 16));
    a ^= c;
    a = a.wrapping_sub(rot(c, 4));
    b ^= a;
    b = b.wrapping_sub(rot(a, 14));
    c ^= b;
    c = c.wrapping_sub(rot(b, 24));
    c
}

/// Clear the superblock "open for write" status flags (the repair `h5clear -s`
/// performs), recomputing the superblock checksum so libhdf5 will open the file
/// again. Returns `true` if a flag was actually cleared.
///
/// Only version-2/3 superblocks (standard 8-byte offsets) hold these flags.
/// Anything else is left untouched.
pub(crate) fn clear_write_lock(db_path: &Path) -> Result<bool, InternalError> {
    use std::io::{Read, Seek, SeekFrom, Write};

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(db_path)?;
    let mut sb = [0_u8; SUPERBLOCK_V2_LEN];
    if file.read_exact(&mut sb).is_err() {
        return Ok(false);
    }
    if sb.get(..8) != Some(&HDF5_SIGNATURE[..]) {
        return Ok(false);
    }
    let version = sb.get(8).copied().unwrap_or(0);
    let size_of_offsets = sb.get(9).copied().unwrap_or(0);
    let status_flags = sb.get(11).copied().unwrap_or(0);
    if version < 2 || size_of_offsets != 8 || status_flags == 0 {
        return Ok(false);
    }

    if let Some(slot) = sb.get_mut(11) {
        *slot = 0;
    }
    let checksum = jenkins_lookup3(sb.get(..44).unwrap_or(&[]));
    if let Some(slot) = sb.get_mut(44..48) {
        slot.copy_from_slice(&checksum.to_le_bytes());
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&sb)?;
    file.flush()?;
    Ok(true)
}

/// Returns `true` if libhdf5 can create (and remove) a group in `db_path`.
///
/// Files written by the pure-Rust backend can be read by libhdf5 but not
/// extended, so a successful probe is what distinguishes a native database from
/// a legacy one that needs migrating.
pub(crate) fn is_native_writable(db_path: &Path) -> bool {
    let Ok(file) = hdf5::File::open_rw(db_path) else {
        return false;
    };
    let mut probe_name = WRITE_PROBE_GROUP.to_owned();
    while file.link_exists(&probe_name) {
        probe_name = format!("{WRITE_PROBE_GROUP}{}", uuid::Uuid::new_v4());
    }
    match file.create_group(&probe_name) {
        Ok(probe_group) => {
            drop(probe_group);
            file.unlink(&probe_name).ok();
            true
        }
        Err(create_err) => {
            log::debug!(
                "History database at {} is not native-writable: {create_err}",
                db_path.display()
            );
            false
        }
    }
}

/// Create a new database file with the persistent free-space manager, matching
/// how a fresh database is created.
fn create_native_file(path: &Path) -> Result<hdf5::File, InternalError> {
    hdf5::File::with_options()
        .with_fcpl(|fcpl| {
            fcpl.file_space_strategy(hdf5::file::FileSpaceStrategy::FreeSpaceManager {
                paged: false,
                persist: true,
                threshold: 1,
            })
        })
        .create(path)
        .map_err(InternalError::Hdf5)
}

/// Copy one recording group into `dst_parent` as a freshly created (native)
/// group: a plain `H5Ocopy` would preserve the legacy object header, which
/// libhdf5 cannot later add attributes to. The recording attributes are
/// re-written and the leaf data groups are object-copied.
fn copy_recording_native(
    src_rec: &Group,
    dst_parent: &Group,
    name: &str,
) -> Result<(), InternalError> {
    let dst_rec = dst_parent.create_group(name)?;
    copy_attrs(src_rec, &dst_rec, |_| true)?;
    // Data subtrees (`nav_points`, `sat_reports`, …) are never modified after
    // import, so object-copying them faithfully is fine.
    copy_members(src_rec, &dst_rec)?;
    Ok(())
}

/// Rewrite a legacy (pure-Rust-written) database into a libhdf5-native file in
/// place, preserving all recordings, their data, and the root attributes.
///
/// The structural groups (`by_identity`, each identity, each recording) are
/// re-created natively so libhdf5 can extend them later. Only the leaf data is
/// object-copied. The rebuilt file then atomically replaces the original.
pub(crate) fn migrate_to_native(db_path: &Path) -> Result<(), InternalError> {
    let src = hdf5::File::open(db_path)?;
    let tmp = tempfile::NamedTempFile::new_in(db_path.parent().unwrap_or_else(|| Path::new(".")))?;
    {
        let dst = create_native_file(tmp.path())?;
        let dst_root = dst.group("/")?;
        copy_attrs(&src.group("/")?, &dst_root, |_| true)?;

        let dst_by_id = dst_root.create_group("by_identity")?;
        if let Ok(src_by_id) = src.group("by_identity") {
            for id_name in src_by_id.member_names()? {
                let Ok(src_id) = src_by_id.group(&id_name) else {
                    continue;
                };
                let dst_id = dst_by_id.create_group(&id_name)?;
                copy_attrs(&src_id, &dst_id, |_| true)?;
                for rec_name in src_id.member_names()? {
                    if let Ok(src_rec) = src_id.group(&rec_name) {
                        copy_recording_native(&src_rec, &dst_id, &rec_name)?;
                    }
                }
            }
        }

        let dst_meta = dst_root.create_group("meta")?;
        if let Ok(src_meta) = src.group("meta") {
            copy_attrs(&src_meta, &dst_meta, |_| true)?;
            copy_members(&src_meta, &dst_meta)?;
        }

        dst.flush()?;
    }
    drop(src);

    // Replace the original with the migrated copy.
    tmp.persist(db_path)
        .map_err(|e| InternalError::Io(e.error))?;
    Ok(())
}

pub(crate) fn insert_recording(
    db_path: &std::path::Path,
    identity: &str,
    meta: &RecordingMeta,
    tracks: &[TrackRange],
    settings: StoredSegmentation,
    gtd_bytes: &[u8],
) -> Result<RecordingInsert, InternalError> {
    let file = hdf5::File::open_rw(db_path)?;

    // Duplicate check: re-storing a recording already present returns its
    // existing group unchanged, keeping its current track table.
    if let Ok(by_id) = file.group("by_identity") {
        for id_name in by_id.member_names()? {
            if let Ok(id_grp) = by_id.group(&id_name) {
                let existing_identity = identity_for_group(&id_grp, &id_name);
                for rec_name in id_grp.member_names()? {
                    if let Ok(rec_grp) = id_grp.group(&rec_name)
                        && matches_attrs(meta, &rec_grp)
                    {
                        log::debug!(
                            "Recording already in history as identity={existing_identity:?}, group={rec_name:?}"
                        );
                        return Ok(RecordingInsert::Existing(DatabaseRef {
                            identity: existing_identity,
                            group_name: rec_name,
                        }));
                    }
                }
            }
        }
    }

    let by_id = file.group("by_identity")?;
    let id_grp = ensure_identity_group(&by_id, identity)?;
    let group_name = gt_history_types::make_group_name(
        meta.stored_start_us(),
        &uuid::Uuid::new_v4().to_string(),
    );
    let rec_grp = id_grp.create_group(&group_name)?;

    write_meta_attrs(&rec_grp, identity, meta)?;
    write_segmentation_attrs(&rec_grp, settings)?;

    // libhdf5's object copy works between open files, so stage the GTD bytes in
    // a temporary file and copy its objects straight into the recording group.
    let tmp = tempfile::NamedTempFile::new_in(db_path.parent().unwrap_or_else(|| Path::new(".")))?;
    std::fs::write(tmp.path(), gtd_bytes)?;
    let gtd_file = hdf5::File::open(tmp.path())?;

    // Preserve the GTD file's root attributes, then faithfully copy each data
    // group/dataset (datatypes, attributes, chunking, and compression) into the
    // recording group.
    copy_attrs(&gtd_file, &rec_grp, |_| true)?;
    copy_members(&gtd_file, &rec_grp)?;

    write_track_table(&rec_grp, tracks)?;

    Ok(RecordingInsert::Created(DatabaseRef {
        identity: identity.to_owned(),
        group_name,
    }))
}

fn read_complete_replacement(stage: &Group, stage_name: &str) -> Option<DatabaseRef> {
    let group_name = stage_name.strip_prefix(REPLACEMENT_STAGE_PREFIX)?;
    let identity = recording_identity(stage)?;
    read_recording_meta(stage)?;
    Some(DatabaseRef {
        identity,
        group_name: group_name.to_owned(),
    })
}

/// Resolve one replacement stage, in each of the three states an interrupted
/// [`replace_recording`] leaves one in.
///
/// A stage without recording metadata was interrupted while it was being
/// built: the stored recording is as it was, and the stage is dropped. A
/// complete stage whose recording is still stored under its own name was
/// interrupted before the swap: the recording is as it was, and the stage is
/// dropped. A complete stage whose recording is missing from `by_identity` was
/// interrupted between the unlink and the relink: the stage is linked in under
/// the recording's own name, and the recording is stored as the re-encode left
/// it.
fn resolve_replacement_stage(
    file: &hdf5::File,
    stage_name: &str,
    before_link_change: impl FnOnce() -> io::Result<()>,
) -> Result<(), InternalError> {
    if !stage_name.starts_with(REPLACEMENT_STAGE_PREFIX) {
        return Ok(());
    }
    let meta_grp = file.group("meta")?;
    let stage = meta_grp.group(stage_name)?;
    let by_id = file.group("by_identity")?;

    let Some(DatabaseRef {
        identity,
        group_name,
    }) = self::read_complete_replacement(&stage, stage_name)
    else {
        return meta_grp.unlink(stage_name).map_err(Into::into);
    };

    if find_identity_group(&by_id, &identity, Some(&group_name))?.is_some() {
        return meta_grp.unlink(stage_name).map_err(Into::into);
    }
    let identity_name = if let Some((name, _)) = find_identity_group(&by_id, &identity, None)? {
        name
    } else {
        ensure_identity_group(&by_id, &identity)?;
        gt_history_types::identity_group_name(&identity)
    };
    before_link_change()?;
    file.relink(
        &format!("meta/{stage_name}"),
        &format!("by_identity/{identity_name}/{group_name}"),
    )?;
    log::warn!(
        "Restored history recording identity={identity:?}, group={group_name:?} from the stage of an interrupted replacement"
    );
    Ok(())
}

/// [`resolve_replacement_stage`] restores the replacement if relinking fails
/// after the original group is removed.
pub(crate) fn replace_recording(
    db_path: &std::path::Path,
    db_ref: &DatabaseRef,
    replacement: RecordingReplacement<'_>,
) -> Result<(), InternalError> {
    let visibility = replacement.visibility();
    let RecordingReplacement {
        meta,
        tracks,
        settings,
        bytes,
        ..
    } = replacement;
    let file = hdf5::File::open_rw(db_path)?;
    let by_id = file.group("by_identity")?;
    let meta_grp = file.group("meta").or_else(|_| file.create_group("meta"))?;
    let stage_name = format!("{REPLACEMENT_STAGE_PREFIX}{}", db_ref.group_name);
    if meta_grp.link_exists(&stage_name) {
        resolve_replacement_stage(&file, &stage_name, || {
            HistoryAccess::lock().invalidate_database_snapshots(db_path)
        })?;
    }

    let (identity_name, id_grp) =
        find_identity_group(&by_id, &db_ref.identity, Some(&db_ref.group_name))?
            .ok_or_else(|| hdf5::Error::from(format!("no history recording {db_ref}")))?;
    let stage_path = format!("meta/{stage_name}");
    let recording_path = format!("by_identity/{identity_name}/{}", db_ref.group_name);
    let rec_grp = id_grp.group(&db_ref.group_name)?;

    let tmp = tempfile::NamedTempFile::new_in(db_path.parent().unwrap_or_else(|| Path::new(".")))?;
    std::fs::write(tmp.path(), bytes)?;
    let gtd_file = hdf5::File::open(tmp.path())?;

    let stage = meta_grp.create_group(&stage_name)?;
    copy_attrs(&gtd_file, &stage, |_| true)?;
    copy_members(&gtd_file, &stage)?;
    write_track_table(&stage, tracks)?;
    if visibility == TrackLayoutVisibility::Preserve && rec_grp.link_exists(UI_STATE_GROUP) {
        // Keep the original targets of HDF5 object references.
        stage.link_hard(
            &format!("/{recording_path}/{UI_STATE_GROUP}"),
            UI_STATE_GROUP,
        )?;
    }
    copy_attrs(&rec_grp, &stage, |name| {
        LogAttachmentId::from_attr_key(name).is_some()
    })?;
    write_segmentation_attrs(&stage, settings)?;
    // Written last: until it has these, the stage is no recording to
    // `repair_unindexed_recordings`.
    write_meta_attrs(&stage, &db_ref.identity, meta)?;

    drop(rec_grp);
    id_grp.unlink(&db_ref.group_name)?;
    file.relink(&stage_path, &recording_path)?;

    file.flush()?;
    Ok(())
}

/// Write (creating or overwriting) the segmentation settings the stored tracks
/// were built with.
fn write_segmentation_attrs(
    group: &Group,
    settings: StoredSegmentation,
) -> Result<(), InternalError> {
    let upsert_i64 = |name: &str, val: i64| -> Result<(), InternalError> {
        let attr = match group.attr(name) {
            Ok(attr) => attr,
            Err(_) => group.new_attr::<i64>().create(name)?,
        };
        attr.write_scalar(&val)?;
        Ok(())
    };
    let upsert_u64 = |name: &str, val: u64| -> Result<(), InternalError> {
        let attr = match group.attr(name) {
            Ok(attr) => attr,
            Err(_) => group.new_attr::<u64>().create(name)?,
        };
        attr.write_scalar(&val)?;
        Ok(())
    };
    let upsert_f64 = |name: &str, val: f64| -> Result<(), InternalError> {
        let attr = match group.attr(name) {
            Ok(attr) => attr,
            Err(_) => group.new_attr::<f64>().create(name)?,
        };
        attr.write_scalar(&val)?;
        Ok(())
    };
    upsert_i64(ATTR_SEG_GAP_US, settings.track_split_gap_us)?;
    upsert_i64(
        ATTR_SEG_SPLIT_RULE,
        settings.track_split_rule.attribute_value(),
    )?;
    upsert_i64(
        ATTR_SEG_PLACEMENT_RULE,
        settings.fix_placement_rule.attribute_value(),
    )?;
    upsert_u64(
        ATTR_SEG_DETECT_CLOCK,
        u64::from(settings.detect_clock_discontinuities),
    )?;
    upsert_f64(ATTR_SEG_CLOCK_SIGMAS, settings.clock_discontinuity_sigmas)?;
    Ok(())
}

/// (Re)write the `__geotrace_tracks__` subgroup holding the track ranges.
fn write_track_table(rec_grp: &Group, tracks: &[TrackRange]) -> Result<(), InternalError> {
    if rec_grp.link_exists(TRACKS_GROUP) {
        rec_grp.unlink(TRACKS_GROUP)?;
    }
    let grp = rec_grp.create_group(TRACKS_GROUP)?;
    let (starts, ends, states) = gt_history_types::track_columns(tracks);
    for (name, col) in [
        (TRACK_START_DATASET, &starts),
        (TRACK_END_DATASET, &ends),
        (TRACK_STATE_DATASET, &states),
    ] {
        grp.new_dataset::<u64>()
            .shape([col.len()])
            .create(name)?
            .write_raw(col)?;
    }
    Ok(())
}

fn stored_track_table(rec_grp: &Group) -> StoredTrackTable {
    if !rec_grp.link_exists(TRACKS_GROUP) {
        return StoredTrackTable::Missing;
    }
    let Ok(group) = rec_grp.group(TRACKS_GROUP) else {
        return StoredTrackTable::Damaged;
    };
    StoredTrackTable::decode_present(|name| {
        if !group.link_exists(name) {
            return Ok(None);
        }
        group
            .dataset(name)
            .and_then(|dataset| dataset.read_raw::<u64>())
            .map(Some)
            .map_err(|_| UnreadableTrackColumn)
    })
}

/// The tracks a recording has: its [`stored_track_table`] without the
/// [`TrackState::Deleted`] tombstones a permanent delete leaves.
fn read_track_table(rec_grp: &Group) -> Vec<TrackRange> {
    stored_track_table(rec_grp)
        .into_present_rows()
        .unwrap_or_default()
        .into_iter()
        .filter(|track| track.state != TrackState::Deleted)
        .collect()
}

/// Summarize the recording's ad-hoc sensor channels for the History listing.
///
/// Reads only each channel's metadata attributes and its `time` dataset shape -
/// never its samples - so listing a database of channel-rich recordings stays
/// cheap. Recordings without channels have no [`GTD_CHANNELS_GROUP`] and
/// summarize to nothing. Sorted by name, matching how the SDK's reader orders
/// them.
fn read_channel_summaries(rec_grp: &Group) -> Vec<ChannelSummary> {
    if !rec_grp.link_exists(GTD_CHANNELS_GROUP) {
        return Vec::new();
    }
    let Ok(root) = rec_grp.group(GTD_CHANNELS_GROUP) else {
        return Vec::new();
    };
    let Ok(names) = root.member_names() else {
        return Vec::new();
    };

    let mut summaries: Vec<ChannelSummary> = names
        .into_iter()
        .filter_map(|name| {
            let grp = root.group(&name).ok()?;
            let sample_count = if grp.link_exists(GTD_CHANNEL_TIME_DATASET) {
                grp.dataset(GTD_CHANNEL_TIME_DATASET)
                    .ok()
                    .and_then(|d| d.shape().first().copied())
                    .unwrap_or(0) as u64
            } else {
                0
            };
            let mut has_unit = false;
            let mut has_description = false;
            let mut has_components = false;
            if grp
                .iter_attrs(IndexType::Name, IterationOrder::Native, |attr_name, _| {
                    match attr_name {
                        GTD_CHANNEL_UNIT_ATTR => has_unit = true,
                        GTD_CHANNEL_DESCRIPTION_ATTR => has_description = true,
                        GTD_CHANNEL_COMPONENTS_ATTR => has_components = true,
                        _ => {}
                    }
                    Ok(())
                })
                .is_err()
            {
                has_unit = true;
                has_description = true;
                has_components = true;
            }
            Some(ChannelSummary {
                name,
                unit: has_unit
                    .then(|| read_group_string_attr(&grp, GTD_CHANNEL_UNIT_ATTR).ok())
                    .flatten(),
                description: has_description
                    .then(|| read_group_string_attr(&grp, GTD_CHANNEL_DESCRIPTION_ATTR).ok())
                    .flatten(),
                components: if has_components {
                    read_group_string_array_attr(&grp, GTD_CHANNEL_COMPONENTS_ATTR)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                },
                sample_count,
            })
        })
        .collect();
    ChannelSummary::sort_by_name(&mut summaries);
    summaries
}

/// Read the stored segmentation settings, if present.
fn read_segmentation(rec_grp: &Group) -> Option<StoredSegmentation> {
    let gap = rec_grp
        .attr(ATTR_SEG_GAP_US)
        .and_then(|a| a.read_scalar::<i64>())
        .ok()?;
    let detect = rec_grp
        .attr(ATTR_SEG_DETECT_CLOCK)
        .and_then(|a| a.read_scalar::<u64>())
        .ok()?;
    let sigmas = rec_grp
        .attr(ATTR_SEG_CLOCK_SIGMAS)
        .and_then(|a| a.read_scalar::<f64>())
        .ok()?;
    let split_rule = rec_grp
        .attr(ATTR_SEG_SPLIT_RULE)
        .and_then(|a| a.read_scalar::<i64>())
        .ok();
    let placement_rule = rec_grp
        .attr(ATTR_SEG_PLACEMENT_RULE)
        .and_then(|a| a.read_scalar::<i64>())
        .ok();
    Some(StoredSegmentation {
        track_split_gap_us: gap,
        track_split_rule: StoredTrackSplitRule::from_attribute_value(split_rule),
        fix_placement_rule: StoredFixPlacementRule::from_attribute_value(placement_rule),
        detect_clock_discontinuities: detect != 0,
        clock_discontinuity_sigmas: sigmas,
    })
}

fn write_meta_attrs(
    group: &Group,
    identity: &str,
    meta: &RecordingMeta,
) -> Result<(), InternalError> {
    let write_str = |name: &str, val: &str| -> Result<(), InternalError> {
        if group.attr(name).is_ok() {
            return Ok(());
        }
        write_string_attr(group, name, val)
    };
    let write_i64 = |name: &str, val: i64| -> Result<(), InternalError> {
        if group.attr(name).is_ok() {
            return Ok(());
        }
        let attr = group.new_attr::<i64>().create(name)?;
        attr.write_scalar(&val)?;
        Ok(())
    };
    let write_u64 = |name: &str, val: u64| -> Result<(), InternalError> {
        if group.attr(name).is_ok() {
            return Ok(());
        }
        let attr = group.new_attr::<u64>().create(name)?;
        attr.write_scalar(&val)?;
        Ok(())
    };

    write_str(ATTR_IDENTITY, identity)?;
    write_i64(ATTR_START_US, meta.stored_start_us())?;
    write_i64(ATTR_END_US, meta.stored_end_us())?;
    write_u64(ATTR_NAV_POINT_COUNT, meta.nav_point_count)?;
    write_u64(ATTR_SAT_REPORT_COUNT, meta.sat_report_count)?;
    write_u64(ATTR_MARKER_COUNT, meta.marker_count)?;
    write_u64(ATTR_EVENT_MARKER_COUNT, meta.event_marker_count)?;
    write_u64(ATTR_GTD_SIZE_BYTES, meta.gtd_size_bytes)?;
    if let Some(debug_tag) = meta.debug_tag {
        write_u64(ATTR_DEBUG_TAG, debug_tag.attribute_value())?;
    }

    Ok(())
}

/// Faithfully copy every member object of `src` into `dst` using the HDF5
/// object-copy primitive (`H5Ocopy`).
///
/// Preserves every member's datatype, shape, attributes, chunking and
/// compression for the whole subtree. It copies across open files, so it works
/// for both storing a GTD file into the database and extracting a recording back
/// out.
fn copy_members(src: &Group, dst: &Group) -> Result<(), InternalError> {
    for name in src.member_names()? {
        // Never copy DB-internal bookkeeping (the track table) as GTD data.
        if gt_history_types::is_db_internal_group(&name) {
            continue;
        }
        if let Ok(grp) = src.group(&name) {
            grp.copy_to(dst, &name)?;
        } else if let Ok(ds) = src.dataset(&name) {
            ds.copy_to(dst, &name)?;
        }
    }
    Ok(())
}

/// Copy the group-level attributes of `src` onto `dst`, skipping any whose name
/// `keep` rejects and any already present on `dst`.
fn copy_attrs(src: &Group, dst: &Group, keep: impl Fn(&str) -> bool) -> Result<(), InternalError> {
    for attr_name in src.attr_names()? {
        if !keep(&attr_name) || dst.attr(&attr_name).is_ok() {
            continue;
        }
        copy_attr(src, dst, &attr_name)?;
    }
    Ok(())
}

fn copy_attr(src: &Group, dst: &Group, name: &str) -> Result<(), InternalError> {
    use hdf5::types::TypeDescriptor;
    let attr = src.attr(name)?;
    let descriptor = attr
        .dtype()?
        .to_descriptor()
        .map_err(|e| InternalError::Hdf5(hdf5::Error::from(e.to_string())))?;

    match descriptor {
        TypeDescriptor::VarLenUnicode
        | TypeDescriptor::VarLenAscii
        | TypeDescriptor::FixedUnicode(_)
        | TypeDescriptor::FixedAscii(_) => {
            // Re-store every string attribute as fixed-length (see
            // `write_string_attr`) so its space is reclaimed when the recording is
            // deleted. Reading the original is the subtle part (see `read_string_attr`).
            let s = read_string_attr(&attr, &descriptor)?;
            write_string_attr(dst, name, &s)?;
        }
        TypeDescriptor::Integer(hdf5::types::IntSize::U8) => {
            let v: i64 = attr.read_scalar()?;
            dst.new_attr::<i64>().create(name)?.write_scalar(&v)?;
        }
        TypeDescriptor::Unsigned(hdf5::types::IntSize::U8) => {
            let v: u64 = attr.read_scalar()?;
            dst.new_attr::<u64>().create(name)?.write_scalar(&v)?;
        }
        _ => log::warn!("Skipping attribute '{name}' with unsupported type"),
    }
    Ok(())
}

/// Write a string attribute as **fixed-length**, choosing the smallest capacity
/// that holds `val` (64/256/1024/8192 bytes), falling back to variable-length only
/// for strings of 8 KiB or more.
///
/// Fixed-length string data lives in the object header, whose space libhdf5 reuses
/// when the owning object is deleted. Variable-length strings live in the global
/// heap, which libhdf5 does NOT reclaim across open/close sessions - so writing
/// them per recording made the database file grow without bound as recordings
/// churned. The >= 8 KiB fall-back keeps a pathologically long string from being
/// truncated. One such string is far too rare to reintroduce unbounded growth.
///
/// Every per-recording string attribute must be written through this function so
/// none lands in the global heap. Do not call `new_attr::<VarLenUnicode>()`
/// directly on a recording group. The bounded-file invariant is guarded by
/// `gt_history`'s `file_size_stays_bounded_across_delete_reinsert_cycles` test.
fn write_string_attr(group: &Group, name: &str, val: &str) -> Result<(), InternalError> {
    macro_rules! write_fixed {
        ($cap:literal) => {{
            let s = val
                .parse::<hdf5::types::FixedUnicode<$cap>>()
                .map_err(|e| {
                    InternalError::Hdf5(hdf5::Error::from(format!("invalid attribute string: {e}")))
                })?;
            group
                .new_attr::<hdf5::types::FixedUnicode<$cap>>()
                .create(name)?
                .write_scalar(&s)?;
        }};
    }

    let len = val.len();
    if len < 64 {
        write_fixed!(64);
    } else if len < 256 {
        write_fixed!(256);
    } else if len < 1024 {
        write_fixed!(1024);
    } else if len < 8192 {
        write_fixed!(8192);
    } else {
        let v = val.parse::<hdf5::types::VarLenUnicode>().map_err(|e| {
            InternalError::Hdf5(hdf5::Error::from(format!("invalid attribute string: {e}")))
        })?;
        group
            .new_attr::<hdf5::types::VarLenUnicode>()
            .create(name)?
            .write_scalar(&v)?;
    }
    Ok(())
}

/// Read a string attribute (fixed- or variable-length, Unicode or ASCII) into an
/// owned `String`. See [`read_at_capacity`] for why fixed-length attributes need
/// the capacity ladder.
fn read_string_attr(
    attr: &hdf5::Attribute,
    descriptor: &hdf5::types::TypeDescriptor,
) -> Result<String, InternalError> {
    use hdf5::types::{FixedAscii, FixedUnicode, TypeDescriptor, VarLenAscii, VarLenUnicode};

    macro_rules! scalar {
        ($t:ty) => {
            attr.read_scalar::<$t>()?.as_str().to_owned()
        };
    }

    Ok(match descriptor {
        TypeDescriptor::VarLenUnicode => scalar!(VarLenUnicode),
        TypeDescriptor::VarLenAscii => scalar!(VarLenAscii),
        TypeDescriptor::FixedUnicode(n) => read_at_capacity!(scalar, FixedUnicode, *n),
        TypeDescriptor::FixedAscii(n) => read_at_capacity!(scalar, FixedAscii, *n),
        other => {
            return Err(InternalError::Hdf5(hdf5::Error::from(format!(
                "attribute is not a string type: {other:?}"
            ))));
        }
    })
}

/// Read a 1-D array-of-strings attribute (a channel's component labels) into
/// owned `String`s, over the same element types and capacity ladder as
/// [`read_string_attr`].
fn read_string_array_attr(
    attr: &hdf5::Attribute,
    descriptor: &hdf5::types::TypeDescriptor,
) -> Result<Vec<String>, InternalError> {
    use hdf5::types::{FixedAscii, FixedUnicode, TypeDescriptor, VarLenAscii, VarLenUnicode};

    macro_rules! rows {
        ($t:ty) => {
            attr.read_1d::<$t>()?
                .iter()
                .map(|s| s.as_str().to_owned())
                .collect()
        };
    }

    Ok(match descriptor {
        TypeDescriptor::VarLenUnicode => rows!(VarLenUnicode),
        TypeDescriptor::VarLenAscii => rows!(VarLenAscii),
        TypeDescriptor::FixedUnicode(n) => read_at_capacity!(rows, FixedUnicode, *n),
        TypeDescriptor::FixedAscii(n) => read_at_capacity!(rows, FixedAscii, *n),
        other => {
            return Err(InternalError::Hdf5(hdf5::Error::from(format!(
                "attribute is not a string type: {other:?}"
            ))));
        }
    })
}

/// Read a group's array-of-strings attribute, or an error when it is absent or
/// not a string type.
fn read_group_string_array_attr(group: &Group, name: &str) -> Result<Vec<String>, InternalError> {
    let attr = group.attr(name)?;
    let descriptor = attr
        .dtype()?
        .to_descriptor()
        .map_err(|e| InternalError::Hdf5(hdf5::Error::from(e.to_string())))?;
    read_string_array_attr(&attr, &descriptor)
}

pub(crate) fn load_recording(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
) -> Result<StoredRecording, InternalError> {
    let tmp = tempfile::NamedTempFile::new_in(db_path.parent().unwrap_or_else(|| Path::new(".")))?;

    // Reconstruct the GTD file in the sibling temp file, then read it back below.
    // Every libhdf5 handle on the temp file (`out` and its `root` group) must be
    // closed before `std::fs::read`: on Windows libhdf5 holds a mandatory
    // byte-range lock for as long as any handle to the file is open, so reading a
    // locked range otherwise fails with ERROR_LOCK_VIOLATION. The enclosing scope
    // drops every handle before the read.
    let (meta, track_table, segmentation, debug_tag) = {
        let db = hdf5::File::open(db_path)?;
        let by_id = db.group("by_identity")?;
        let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
        let rec_grp = id_grp.group(group_name)?;

        let meta = read_recording_meta(&rec_grp);
        let track_table = stored_track_table(&rec_grp);
        let segmentation = read_segmentation(&rec_grp);
        let debug_tag = rec_grp
            .attr(ATTR_DEBUG_TAG)
            .and_then(|a| a.read_scalar::<u64>())
            .ok()
            .and_then(|value| RecordingDebugTag::from_attribute_value(Some(value)));

        // The log viewer compares GTD bytes from separate History reads.
        let out = hdf5::File::with_options()
            .with_fcpl(|properties| properties.obj_track_times(false))
            .create(tmp.path())?;
        let root = out.group("/")?;

        // Copy the data groups/datasets back to the root (the track table is
        // skipped by `copy_members`), and restore the original GTD root
        // attributes (skipping the database's own recording metadata).
        copy_members(&rec_grp, &root)?;
        copy_attrs(&rec_grp, &root, |name| {
            !gt_history_types::is_db_recording_attr(name)
        })?;

        // Fall back to the default version for recordings stored before
        // attribute preservation existed.
        if root.attr(GTD_VERSION_ATTR).is_err() {
            let version: hdf5::types::VarLenUnicode =
                GTD_VERSION_FALLBACK.parse().map_err(|e| {
                    InternalError::Hdf5(hdf5::Error::from(format!("invalid version literal: {e}")))
                })?;
            root.new_attr::<hdf5::types::VarLenUnicode>()
                .create(GTD_VERSION_ATTR)?
                .write_scalar(&version)?;
        }

        out.flush().map_err(InternalError::Hdf5)?;
        (meta, track_table, segmentation, debug_tag)
    };

    Ok(StoredRecording {
        bytes: std::fs::read(tmp.path())?,
        meta,
        track_table,
        segmentation,
        debug_tag,
    })
}

/// Replace a recording's track table and segmentation settings.
pub(crate) fn set_tracks(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
    tracks: &[TrackRange],
    settings: StoredSegmentation,
    visibility: TrackLayoutVisibility,
) -> Result<(), InternalError> {
    let file = hdf5::File::open_rw(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
    let rec_grp = id_grp.group(group_name)?;
    let reset_group = if visibility == TrackLayoutVisibility::Clear
        && rec_grp.link_exists(UI_STATE_GROUP)
    {
        let group = rec_grp.group(UI_STATE_GROUP)?;
        let version = StoredUiStateVersion::from_attribute_value(stored_ui_state_version(&group));
        (group.link_exists(HIDDEN_TRACKS_DATASET)
            && !matches!(version, StoredUiStateVersion::Newer(_)))
        .then_some(group)
    } else {
        None
    };
    write_track_table(&rec_grp, tracks)?;
    write_segmentation_attrs(&rec_grp, settings)?;
    if let Some(group) = reset_group {
        group.unlink(HIDDEN_TRACKS_DATASET)?;
    }
    Ok(())
}

/// Replace a recording's stored snap run with the opaque bytes in `blob`.
///
/// A fixed-shape `u8` dataset in the `__geotrace_snap__` subgroup,
/// unlinked and recreated on rewrite - variable-length values leak in
/// libhdf5's global heap across rewrite cycles, fixed-shape datasets are
/// reclaimed by the free-space manager.
pub(crate) fn set_snap_blob(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
    blob: &[u8],
) -> Result<(), InternalError> {
    let file = hdf5::File::open_rw(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
    let rec_grp = id_grp.group(group_name)?;
    if rec_grp.link_exists(SNAP_GROUP) {
        rec_grp.unlink(SNAP_GROUP)?;
    }
    let grp = rec_grp.create_group(SNAP_GROUP)?;
    grp.new_dataset::<u8>()
        .shape([blob.len()])
        .create(SNAP_BLOB_DATASET)?
        .write_raw(blob)?;
    Ok(())
}

/// The stored snap run bytes of a recording, `None` when it carries none.
pub(crate) fn snap_blob(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
) -> Result<Option<Vec<u8>>, InternalError> {
    let file = hdf5::File::open(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
    let rec_grp = id_grp.group(group_name)?;
    let Ok(grp) = rec_grp.group(SNAP_GROUP) else {
        return Ok(None);
    };
    let Ok(dataset) = grp.dataset(SNAP_BLOB_DATASET) else {
        return Ok(None);
    };
    Ok(dataset.read_raw::<u8>().ok())
}

/// The UI state stored with a recording, and the default for one whose
/// [`UI_STATE_GROUP`] is absent or was written at a higher version.
pub(crate) fn recording_ui_state(
    db_path: &Path,
    db_ref: &DatabaseRef,
    reporter: &UiStateVersionReporter,
) -> Result<RecordingUiState, InternalError> {
    let file = hdf5::File::open(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, &db_ref.identity, Some(&db_ref.group_name))?;
    let rec_grp = id_grp.group(&db_ref.group_name)?;
    let Ok(grp) = rec_grp.group(UI_STATE_GROUP) else {
        return Ok(RecordingUiState::default());
    };

    if let StoredUiStateVersion::Newer(found) =
        StoredUiStateVersion::from_attribute_value(stored_ui_state_version(&grp))
    {
        reporter.report_too_new(db_ref, found);
        return Ok(RecordingUiState::default());
    }

    let hidden_track_numbers = grp
        .dataset(HIDDEN_TRACKS_DATASET)
        .and_then(|dataset| dataset.read_raw::<u64>())
        .unwrap_or_default();
    Ok(RecordingUiState::with_hidden_track_numbers(
        hidden_track_numbers,
    ))
}

/// Store `ui_state` as the recording's UI state at
/// [`CURRENT_UI_STATE_VERSION`]. A no-op when the recording is absent.
pub(crate) fn set_recording_ui_state(
    db_path: &Path,
    db_ref: &DatabaseRef,
    ui_state: &RecordingUiState,
    reporter: &UiStateVersionReporter,
) -> Result<(), InternalError> {
    let file = hdf5::File::open_rw(db_path)?;
    let by_id = file.group("by_identity")?;
    let Some((_, id_grp)) =
        find_identity_group(&by_id, &db_ref.identity, Some(&db_ref.group_name))?
    else {
        return Ok(());
    };
    let Ok(rec_grp) = id_grp.group(&db_ref.group_name) else {
        return Ok(());
    };

    let stored_version = rec_grp
        .group(UI_STATE_GROUP)
        .ok()
        .and_then(|grp| stored_ui_state_version(&grp));
    match StoredUiStateVersion::from_attribute_value(stored_version) {
        StoredUiStateVersion::Newer(found) => reporter.report_too_new(db_ref, found),
        StoredUiStateVersion::Current => {
            write_hidden_tracks(&rec_grp.group(UI_STATE_GROUP)?, ui_state)?;
        }
        StoredUiStateVersion::Older(_) => {
            if rec_grp.link_exists(UI_STATE_GROUP) {
                rec_grp.unlink(UI_STATE_GROUP)?;
            }
            let grp = rec_grp.create_group(UI_STATE_GROUP)?;
            grp.new_attr::<i64>()
                .create(UI_STATE_VERSION_ATTR)?
                .write_scalar(&CURRENT_UI_STATE_VERSION)?;
            write_hidden_tracks(&grp, ui_state)?;
        }
    }
    Ok(())
}

fn stored_ui_state_version(grp: &Group) -> Option<i64> {
    grp.attr(UI_STATE_VERSION_ATTR)
        .and_then(|attr| attr.read_scalar::<i64>())
        .ok()
}

/// (Re)write the hidden track numbers of a [`UI_STATE_GROUP`], leaving the
/// group's other datasets where they are.
fn write_hidden_tracks(grp: &Group, ui_state: &RecordingUiState) -> Result<(), InternalError> {
    if grp.link_exists(HIDDEN_TRACKS_DATASET) {
        grp.unlink(HIDDEN_TRACKS_DATASET)?;
    }
    let hidden_track_numbers: Vec<u64> = ui_state.hidden_track_numbers().iter().copied().collect();
    grp.new_dataset::<u64>()
        .shape([hidden_track_numbers.len()])
        .create(HIDDEN_TRACKS_DATASET)?
        .write_raw(&hidden_track_numbers)?;
    Ok(())
}

/// Every row of a recording's stored track table, tombstones and all. Empty
/// for a recording stored before per-track storage existed, and for one whose
/// columns are inconsistent.
pub(crate) fn stored_track_table_of_recording(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
) -> Result<Vec<TrackRange>, InternalError> {
    let file = hdf5::File::open(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
    let rec_grp = id_grp.group(group_name)?;
    Ok(stored_track_table(&rec_grp)
        .into_present_rows()
        .unwrap_or_default())
}

pub(crate) fn stored_track_table_with_nav_times_of_recording(
    db_path: &Path,
    identity: &str,
    group_name: &str,
) -> Result<(Vec<TrackRange>, Option<Vec<i64>>), InternalError> {
    let file = hdf5::File::open(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
    let rec_grp = id_grp.group(group_name)?;
    let rows = match stored_track_table(&rec_grp) {
        StoredTrackTable::Present(rows) => rows,
        StoredTrackTable::Missing => Vec::new(),
        StoredTrackTable::Damaged => {
            return Err(InternalError::Snapshot(DbError::StoredTrackTableDamaged));
        }
    };
    let nav_times = if rec_grp.link_exists("nav_points") {
        let nav_grp = rec_grp.group("nav_points")?;
        if nav_grp.link_exists("time") {
            Some(nav_grp.dataset("time")?.read_raw::<i64>()?)
        } else {
            None
        }
    } else {
        None
    };
    Ok((rows, nav_times))
}

/// Every log attached to a recording, in the order
/// [`LogAttachmentListingEntry::sort_by_name_then_id`] puts them.
pub(crate) fn log_attachments(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
) -> Result<Vec<LogAttachmentListingEntry>, InternalError> {
    let file = hdf5::File::open(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
    let rec_grp = id_grp.group(group_name)?;
    let attr_names = rec_grp.attr_names()?;
    Ok(log_attachments_in_attrs(&rec_grp, attr_names))
}

/// The attachments the attributes `attr_names` of a recording hold, for a
/// caller that has read those names already.
fn log_attachments_in_attrs(
    rec_grp: &Group,
    attr_names: Vec<String>,
) -> Vec<LogAttachmentListingEntry> {
    let mut entries = Vec::new();
    for key in attr_names {
        let Some(id) = LogAttachmentId::from_attr_key(&key) else {
            continue;
        };
        let entry = match read_group_string_attr(rec_grp, &key) {
            Ok(json) => LogAttachmentListingEntry::from_attribute_json(id, &json),
            Err(err) => LogAttachmentListingEntry {
                id,
                attachment: Err(Arc::new(LogAttachmentReadError::ReadAttribute(
                    err.to_string(),
                ))),
            },
        };
        entries.push(entry);
    }
    LogAttachmentListingEntry::sort_by_name_then_id(&mut entries);
    entries
}

/// Store one attachment's attribute JSON on a recording, replacing whatever
/// was stored under the same id.
pub(crate) fn set_log_attachment_attribute(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
    id: LogAttachmentId,
    attribute_json: &str,
) -> Result<(), InternalError> {
    let file = hdf5::File::open_rw(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
    let rec_grp = id_grp.group(group_name)?;

    let key = id.attr_key();
    if rec_grp.attr(&key).is_ok() {
        rec_grp.delete_attr(&key)?;
    }
    write_string_attr(&rec_grp, &key, attribute_json)
}

/// Remove one attachment's attribute. A recording that carries no such
/// attachment, or that is gone entirely, leaves nothing to remove.
pub(crate) fn delete_log_attachment_attribute(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
    id: LogAttachmentId,
) -> Result<(), InternalError> {
    let file = hdf5::File::open_rw(db_path)?;
    let by_id = file.group("by_identity")?;
    let recording = find_identity_group(&by_id, identity, Some(group_name))?
        .and_then(|(_, id_grp)| id_grp.group(group_name).ok());
    let Some(rec_grp) = recording else {
        log::warn!(
            "Removing log attachment {id} from {identity}/{group_name}, which is not in the database"
        );
        return Ok(());
    };

    let key = id.attr_key();
    if rec_grp.attr(&key).is_ok() {
        rec_grp.delete_attr(&key)?;
    }
    Ok(())
}

/// The attachments of a recording group, for deleting their logs with it.
pub(crate) fn log_attachment_ids(rec_grp: &Group) -> Vec<LogAttachmentId> {
    match rec_grp.attr_names() {
        Ok(keys) => keys
            .iter()
            .map(String::as_str)
            .filter_map(LogAttachmentId::from_attr_key)
            .collect(),
        Err(err) => {
            log::warn!("Could not read the attributes of a recording being deleted: {err}");
            Vec::new()
        }
    }
}

/// Shelve or unshelve the tracks in the stored table rows `rows`.
///
/// A recording whose table predates [`TRACK_STATE_DATASET`] comes out of this
/// with a state column: the whole table is rewritten, tombstones and all.
pub(crate) fn set_tracks_shelved(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
    rows: &[usize],
    shelved: bool,
) -> Result<(), InternalError> {
    let file = hdf5::File::open_rw(db_path)?;
    let by_id = file.group("by_identity")?;
    let id_grp = open_identity_group(&by_id, identity, Some(group_name))?;
    let rec_grp = id_grp.group(group_name)?;
    let Some(mut tracks) = stored_track_table(&rec_grp).into_present_rows() else {
        log::warn!("Shelving tracks of {identity}/{group_name}, which has no track table");
        return Ok(());
    };
    let state = if shelved {
        TrackState::Shelved
    } else {
        TrackState::Live
    };
    for row in gt_history_types::set_state_of_stored_rows(&mut tracks, rows, state) {
        log::warn!(
            "Track row {row} of {identity}/{group_name} holds no live or shelved track: it is past the end of the stored track table, or it holds a permanently deleted one"
        );
    }
    write_track_table(&rec_grp, &tracks)
}

/// Whether the identity group of `identity` holds a link named `group_name`.
/// False where the database has no group for that identity.
pub(crate) fn contains_recording(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
) -> Result<bool, InternalError> {
    let file = hdf5::File::open(db_path)?;
    let Ok(by_id) = file.group("by_identity") else {
        return Ok(false);
    };
    Ok(find_identity_group(&by_id, identity, Some(group_name))?.is_some())
}

pub(crate) fn recording_meta(
    db_path: &Path,
    db_ref: &DatabaseRef,
) -> Result<Option<RecordingMeta>, InternalError> {
    let file = hdf5::File::open(db_path)?;
    let Ok(by_id) = file.group("by_identity") else {
        return Ok(None);
    };
    let Some((_, id_grp)) =
        find_identity_group(&by_id, &db_ref.identity, Some(&db_ref.group_name))?
    else {
        return Ok(None);
    };
    let rec_grp = id_grp.group(&db_ref.group_name)?;
    Ok(read_recording_meta(&rec_grp))
}

pub(crate) fn list_recordings(
    db_path: &std::path::Path,
) -> Result<Vec<RecordingEntry>, InternalError> {
    let file = hdf5::File::open(db_path)?;
    let by_id = file.group("by_identity")?;
    let mut entries = Vec::new();
    for storage_name in by_id.member_names_by(IndexType::Name, IterationOrder::Native)? {
        if let Ok(id_grp) = by_id.group(&storage_name) {
            let identity = identity_for_group(&id_grp, &storage_name);
            for rec_name in id_grp.member_names_by(IndexType::Name, IterationOrder::Native)? {
                if let Ok(rec_grp) = id_grp.group(&rec_name) {
                    let (mask, attachment_keys) = match RecordingAttrMask::scan_with_attachments(
                        &rec_grp,
                    ) {
                        Ok(scanned) => scanned,
                        Err(err) => {
                            log::error!(
                                "Could not read the attributes of the history recording identity={identity:?}, group={rec_name:?}: it is listed with none of the logs stored with it: {err}"
                            );
                            (RecordingAttrMask::all(), Vec::new())
                        }
                    };
                    let Some(meta) = read_recording_meta_with_mask(&rec_grp, mask) else {
                        log::warn!(
                            "Skipping malformed history recording identity={identity:?}, group={rec_name:?}: missing metadata"
                        );
                        continue;
                    };
                    let tracks = read_track_table(&rec_grp);
                    let shelved_tracks = tracks
                        .iter()
                        .filter(|t| t.state == TrackState::Shelved)
                        .count();
                    let read_optional_string = |bit: u16, attr: &str| {
                        mask.contains(bit)
                            .then(|| read_group_string_attr(&rec_grp, attr).ok())
                            .flatten()
                    };
                    let title = read_optional_string(RecordingAttrMask::TITLE, GTD_META_TITLE_ATTR);
                    let device =
                        read_optional_string(RecordingAttrMask::DEVICE, GTD_META_DEVICE_ATTR);
                    let notes = read_optional_string(RecordingAttrMask::NOTES, GTD_META_NOTES_ATTR);
                    let travel_mode = read_optional_string(
                        RecordingAttrMask::TRAVEL_MODE,
                        GTD_META_TRAVEL_MODE_ATTR,
                    );
                    let log_attachments = if attachment_keys.is_empty() {
                        Vec::new()
                    } else {
                        log_attachments_in_attrs(&rec_grp, attachment_keys)
                    };

                    entries.push(RecordingEntry {
                        db_ref: gt_history_types::DatabaseRef {
                            identity: identity.clone(),
                            group_name: rec_name,
                        },
                        meta,
                        total_tracks: tracks.len(),
                        shelved_tracks,
                        title,
                        device,
                        notes,
                        travel_mode,
                        channels: read_channel_summaries(&rec_grp),
                        log_attachments,
                    });
                }
            }
        }
    }
    entries.sort_unstable_by_key(|e| std::cmp::Reverse(e.meta.stored_start_us()));
    Ok(entries)
}

/// Set the superblock status flags a crashed writer leaves behind, the
/// mirror of [`clear_write_lock`].
///
/// libhdf5 clears the flags on close and, within one process, tracks that it
/// already holds the file, so the state cannot be reached by opening one.
#[cfg(test)]
pub(crate) fn mark_write_locked(db_path: &Path) -> Result<(), InternalError> {
    use std::io::{Read, Seek, SeekFrom, Write};

    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(db_path)?;
    let mut sb = [0_u8; SUPERBLOCK_V2_LEN];
    file.read_exact(&mut sb)?;
    if let Some(slot) = sb.get_mut(11) {
        *slot = WRITER_FLAGS;
    }
    let checksum = jenkins_lookup3(sb.get(..44).unwrap_or(&[]));
    if let Some(slot) = sb.get_mut(44..48) {
        slot.copy_from_slice(&checksum.to_le_bytes());
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&sb)?;
    file.flush()?;
    Ok(())
}

/// The 8-byte magic that begins every HDF5 file (and its superblock).
const HDF5_SIGNATURE: [u8; 8] = [0x89, b'H', b'D', b'F', b'\r', b'\n', 0x1a, b'\n'];
/// Length of a version-2/3 superblock with 8-byte offsets and lengths: the
/// fixed prefix (12) + four 8-byte addresses (32) + the 4-byte checksum.
const SUPERBLOCK_V2_LEN: usize = 48;

/// Name of the throwaway group used to probe whether libhdf5 can write to a file.
const WRITE_PROBE_GROUP: &str = "__geotrace_write_probe__";

/// Name of the group [`replace_recording`] builds a recording's replacement
/// in, under `/meta` and one per recording.
///
/// A stage stays out of the listing: [`list_recordings`] reads the recordings
/// under `by_identity`. [`resolve_replacement_stage`] resolves a stage, from
/// [`replace_recording`] on the next replacement of that recording, and from
/// [`repair_unindexed_recordings`] ahead of its own scan on the next open.
const REPLACEMENT_STAGE_PREFIX: &str = "__geotrace_replacement__";

/// The status flags an interrupted SWMR writer leaves: open for write, plus
/// the SWMR marker. Observed on a file `hdf5-pure` flagged and abandoned.
#[cfg(test)]
const WRITER_FLAGS: u8 = 5;

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{SUPERBLOCK_V2_LEN, WRITER_FLAGS};

    /// The repair round trip: flags set by an interrupted writer are cleared,
    /// the superblock checksum is left valid, and the file still opens.
    ///
    /// Deliberately does not assert that the flagged file is rejected before
    /// clearing. libhdf5 opens a flagged v2 superblock read-write, which is
    /// what [`super::create_native_file`] writes. Only a v3 superblock is rejected.
    /// The path that reaches [`crate::classify_open_error`] for these files is
    /// covered by `clear_write_lock_repairs_an_unreadable_superblock` in
    /// `gt-history`.
    #[test]
    fn clearing_the_write_lock_resets_the_status_flags() {
        use std::io::Read as _;

        let tmp = tempfile::NamedTempFile::new().expect("temp file");
        drop(super::create_native_file(tmp.path()).expect("create"));
        super::mark_write_locked(tmp.path()).expect("set the flags");

        let flags = |tag: &str| {
            let mut file = std::fs::File::open(tmp.path()).unwrap_or_else(|e| panic!("{tag}: {e}"));
            let mut sb = [0_u8; SUPERBLOCK_V2_LEN];
            file.read_exact(&mut sb)
                .unwrap_or_else(|e| panic!("{tag}: {e}"));
            sb.get(11).copied().unwrap_or(0)
        };
        assert_eq!(flags("after marking"), WRITER_FLAGS);

        assert!(
            super::clear_write_lock(tmp.path()).expect("clear"),
            "a flag was set"
        );
        assert_eq!(flags("after clearing"), 0);
        hdf5::File::open_rw(tmp.path()).expect("opens once cleared");
    }

    /// Clearing a file that carries no flags reports that nothing was done
    /// and leaves it readable.
    #[test]
    fn clearing_an_unflagged_file_changes_nothing() {
        let tmp = tempfile::NamedTempFile::new().expect("temp file");
        drop(super::create_native_file(tmp.path()).expect("create"));

        assert!(
            !super::clear_write_lock(tmp.path()).expect("clear"),
            "no flag was set"
        );
        hdf5::File::open_rw(tmp.path()).expect("still writable");
    }

    /// Strings written fixed-length by `write_string_attr` must read back exactly
    /// via `read_string_attr`, especially at the capacity-ladder boundaries where
    /// the two ladders' bucket choices meet. Covers the fixed buckets and the
    /// `>= 8 KiB` variable-length fall-back.
    #[test]
    fn string_attr_round_trips_at_capacity_boundaries() {
        let tmp = tempfile::NamedTempFile::new().expect("temp file");
        let file = hdf5::File::create(tmp.path()).expect("create");
        let group = file.create_group("g").expect("group");

        for len in [0_usize, 1, 63, 64, 255, 256, 1023, 1024, 8191, 8192, 9000] {
            let value = "x".repeat(len);
            let name = format!("attr_{len}");
            super::write_string_attr(&group, &name, &value).expect("write");

            let attr = group.attr(&name).expect("attr");
            let descriptor = attr
                .dtype()
                .expect("dtype")
                .to_descriptor()
                .expect("descriptor");
            let got = super::read_string_attr(&attr, &descriptor).expect("read");
            assert_eq!(got, value, "string of length {len} must round-trip");
        }
    }

    #[test]
    fn jenkins_lookup3_matches_known_vectors() {
        // Canonical Jenkins lookup3 (`hashlittle`) self-test vectors with
        // `initval` 0, matching libhdf5's `H5_checksum_lookup3`.
        assert_eq!(super::jenkins_lookup3(b""), 0xdead_beef);
        assert_eq!(
            super::jenkins_lookup3(b"Four score and seven years ago"),
            0x1777_0551
        );
    }

    /// The expected digests come from libhdf5's `H5_checksum_lookup3` over the
    /// first `length` bytes of [`CHECKSUM_INPUT`] with an `initval` of 0.
    /// A length of 13 to 24 runs one mixing block and leaves a tail of 1 to 12
    /// bytes, which is every case of the trailing byte block.
    #[rstest]
    #[case(13, 0xd261_82d5)]
    #[case(14, 0xf740_1155)]
    #[case(15, 0xc4d0_d1c1)]
    #[case(16, 0x99e4_30b5)]
    #[case(17, 0x7000_3614)]
    #[case(18, 0x17d6_cd17)]
    #[case(19, 0xe4bf_5e2b)]
    #[case(20, 0x3207_64dc)]
    #[case(21, 0xfb67_bae1)]
    #[case(22, 0x7a88_f494)]
    #[case(23, 0x87bb_79a0)]
    #[case(24, 0xa2f3_46b5)]
    fn jenkins_lookup3_matches_libhdf5_at_every_tail_length(
        #[case] length: usize,
        #[case] expected: u32,
    ) {
        let data = CHECKSUM_INPUT.get(..length).expect("a prefix of the input");
        assert_eq!(super::jenkins_lookup3(data), expected);
    }

    const CHECKSUM_INPUT: [u8; 24] = [
        0x89, 0x48, 0x44, 0x46, 0x0d, 0x0a, 0x1a, 0x0a, 0x03, 0x08, 0x08, 0x00, 0x01, 0xff, 0x80,
        0x7f, 0xfe, 0x10, 0x20, 0x40, 0xc3, 0xa5, 0x5a, 0x96,
    ];
}
