//! Internal read-modify-write machinery for the history database.
//!
//! This module reads existing data into an intermediate tree of owned Rust
//! types, manipulates that tree, then writes the whole thing to a new
//! `FileBuilder` in one pass.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem;
use std::path::Path;
use std::sync::Arc;

use gt_history_types::{
    ATTR_DEBUG_TAG, ATTR_END_US, ATTR_EVENT_MARKER_COUNT, ATTR_GTD_SIZE_BYTES, ATTR_IDENTITY,
    ATTR_MARKER_COUNT, ATTR_NAV_POINT_COUNT, ATTR_SAT_REPORT_COUNT, ATTR_SEG_CLOCK_SIGMAS,
    ATTR_SEG_DETECT_CLOCK, ATTR_SEG_GAP_US, ATTR_SEG_PLACEMENT_RULE, ATTR_SEG_SPLIT_RULE,
    ATTR_START_US, CURRENT_SCHEMA_VERSION, CURRENT_UI_STATE_VERSION, ChannelSummary, DatabaseRef,
    DbError, GTD_CHANNEL_COMPONENTS_ATTR, GTD_CHANNEL_DESCRIPTION_ATTR, GTD_CHANNEL_TIME_DATASET,
    GTD_CHANNEL_UNIT_ATTR, GTD_CHANNELS_GROUP, GTD_VERSION_ATTR, GTD_VERSION_FALLBACK,
    HIDDEN_TRACKS_DATASET, LogAttachmentId, LogAttachmentListingEntry, LogAttachmentReadError,
    RecordingInsert, RecordingMeta, RecordingReplacement, RecordingUiState, SCHEMA_VERSION_ATTR,
    SNAP_BLOB_DATASET, SNAP_GROUP, StoredFixPlacementRule, StoredRecording, StoredSegmentation,
    StoredTrackSplitRule, StoredTrackTable, StoredUiStateVersion, TRACK_END_DATASET,
    TRACK_START_DATASET, TRACK_STATE_DATASET, TRACKS_GROUP, TrackLayoutVisibility, TrackRange,
    TrackState, UI_STATE_GROUP, UI_STATE_VERSION_ATTR, UiStateVersionReporter,
    UnreadableTrackColumn, log_attachment,
};
use hdf5_pure::{
    AttrValue, Dataset, DatasetBuilder, Datatype, DeflateLevel, File, FileBuilder, FormatError,
    Group, GroupBuilder, StagedGroup,
};
use thiserror::Error;

use crate::attribute_owner::AttributeOwner as _;

#[derive(Debug, Error)]
pub(crate) enum InternalError {
    #[error("ambiguous stored recording {identity:?}/{group_name:?}")]
    AmbiguousRecording {
        identity: String,
        group_name: String,
    },
    #[error("{0}")]
    Conflict(String),
    #[error("the stored track table is damaged")]
    DamagedTrackTable,
    #[error(transparent)]
    Hdf5(#[from] hdf5_pure::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("no recording {identity:?}/{group_name:?} in the history database")]
    NoSuchRecording {
        identity: String,
        group_name: String,
    },
}

impl From<InternalError> for DbError {
    fn from(e: InternalError) -> Self {
        match e {
            InternalError::DamagedTrackTable => Self::StoredTrackTableDamaged,
            InternalError::Hdf5(e) => crate::classify_hdf5_error(e),
            InternalError::Io(e) => Self::Io(e),
            InternalError::Conflict(msg) => Self::Backend(msg),
            error @ (InternalError::AmbiguousRecording { .. }
            | InternalError::NoSuchRecording { .. }) => Self::Backend(error.to_string()),
        }
    }
}

enum DatasetData {
    F32(Vec<f32>),
    F64(Vec<f64>),
    I64(Vec<i64>),
    U32(Vec<u32>),
    U64(Vec<u64>),
    U8(Vec<u8>),
}

impl DatasetData {
    /// `None` for a datatype without a variant.
    fn read(dataset: &Dataset) -> Result<Option<Self>, hdf5_pure::Error> {
        // `Datatype::numeric_kind` returns `None` for an integer with unused bits.
        Ok(Some(match dataset.datatype()? {
            Datatype::FixedPoint(integer) => match (integer.size().get(), integer.signed()) {
                (8, true) => Self::I64(dataset.read()?),
                (8, false) => Self::U64(dataset.read()?),
                (4, false) => Self::U32(dataset.read()?),
                (1, false) => Self::U8(dataset.read()?),
                _ => return Ok(None),
            },
            Datatype::FloatingPoint(float) => match float.size().get() {
                8 => Self::F64(dataset.read()?),
                4 => Self::F32(dataset.read()?),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        }))
    }
}

struct DatasetNode {
    name: String,
    shape: Vec<u64>,
    data: DatasetData,
    attrs: Vec<(String, AttrValue)>,
}

struct GroupNode {
    name: String,
    unreadable_log_attachments: Vec<LogAttachmentId>,
    attrs: Vec<(String, AttrValue)>,
    datasets: Vec<DatasetNode>,
    groups: Vec<GroupNode>,
}

impl GroupNode {
    fn ui_state_version(&self) -> Option<i64> {
        self.attrs
            .iter()
            .find(|(name, _)| name == UI_STATE_VERSION_ATTR)
            .and_then(|(_, value)| value.as_i64())
    }
}

fn attr_string(attrs: &[(String, AttrValue)], name: &str) -> Option<String> {
    attrs
        .iter()
        .find(|entry| entry.0 == name)
        .and_then(|entry| entry.1.as_str())
        .map(str::to_owned)
}

fn ensure_identity_node<'a>(
    identity_nodes: &'a mut Vec<GroupNode>,
    identity: &str,
) -> Result<&'a mut GroupNode, InternalError> {
    let found = find_identity_node_index(identity_nodes, identity, None)?;
    let node = match found {
        Some(index) => {
            let node = &mut identity_nodes[index];
            if attr_string(&node.attrs, ATTR_IDENTITY).is_none() {
                node.attrs.push((
                    ATTR_IDENTITY.to_owned(),
                    AttrValue::String(identity.to_owned()),
                ));
            }
            node
        }
        None => {
            identity_nodes.push(GroupNode {
                unreadable_log_attachments: Vec::new(),
                name: new_identity_storage_name(identity_nodes, identity)?,
                attrs: vec![(
                    ATTR_IDENTITY.to_owned(),
                    AttrValue::String(identity.to_owned()),
                )],
                datasets: Vec::new(),
                groups: Vec::new(),
            });
            let index = identity_nodes.len() - 1;
            &mut identity_nodes[index]
        }
    };
    Ok(node)
}

fn find_identity_node_mut<'a>(
    identity_nodes: &'a mut [GroupNode],
    identity: &str,
    recording_group: Option<&str>,
) -> Result<Option<&'a mut GroupNode>, InternalError> {
    let index = find_identity_node_index(identity_nodes, identity, recording_group)?;
    Ok(index.and_then(|index| identity_nodes.get_mut(index)))
}

fn find_identity_node_index(
    identity_nodes: &[GroupNode],
    identity: &str,
    recording_group: Option<&str>,
) -> Result<Option<usize>, InternalError> {
    let mut matching = gt_history_types::identity_group_candidates(identity).filter_map(|name| {
        identity_nodes.iter().position(|node| {
            node.name == name
                && gt_history_types::stored_identity_for_group(
                    &node.name,
                    attr_string(&node.attrs, ATTR_IDENTITY),
                ) == identity
                && recording_group.is_none_or(|name| node.groups.iter().any(|rec| rec.name == name))
        })
    });
    let selected = matching.next();
    if let Some(recording) = recording_group
        && matching.next().is_some()
    {
        return Err(InternalError::AmbiguousRecording {
            identity: identity.to_owned(),
            group_name: recording.to_owned(),
        });
    }
    Ok(selected)
}

fn new_identity_storage_name(
    identity_nodes: &[GroupNode],
    identity: &str,
) -> Result<String, InternalError> {
    let name = gt_history_types::identity_group_name(identity);
    if identity_nodes.iter().any(|node| node.name == name) {
        return Err(InternalError::Conflict(format!(
            "the storage group for identity {identity:?} belongs to another identity"
        )));
    }
    Ok(name)
}

fn find_recording_node_mut<'a>(
    identity_nodes: &'a mut [GroupNode],
    identity: &str,
    RecordingGroupName(group_name): RecordingGroupName<'_>,
) -> Result<Option<&'a mut GroupNode>, InternalError> {
    Ok(
        find_identity_node_mut(identity_nodes, identity, Some(group_name))?
            .and_then(|node| node.groups.iter_mut().find(|rec| rec.name == group_name)),
    )
}

#[derive(Clone, Copy)]
struct RecordingGroupName<'a>(&'a str);

fn find_recording_group(
    by_id: &Group,
    identity: &str,
    RecordingGroupName(recording): RecordingGroupName<'_>,
) -> Result<Option<(String, Group)>, InternalError> {
    if !gt_history_types::is_history_link_name(recording) {
        return Ok(None);
    }
    let mut selected = None;
    for name in gt_history_types::identity_group_candidates(identity) {
        let Ok(group) = by_id.group(&name) else {
            continue;
        };
        let attrs = group.decodable_attrs()?;
        let declared = attrs
            .get(ATTR_IDENTITY)
            .and_then(AttrValue::as_str)
            .map(str::to_owned);
        if gt_history_types::stored_identity_for_group(&name, declared) == identity
            && let Ok(recording_group) = group.group(recording)
            && selected
                .replace((name.into_owned(), recording_group))
                .is_some()
        {
            return Err(InternalError::AmbiguousRecording {
                identity: identity.to_owned(),
                group_name: recording.to_owned(),
            });
        }
    }
    Ok(selected)
}

fn open_recording_group(
    by_id: &Group,
    identity: &str,
    recording: RecordingGroupName<'_>,
) -> Result<Group, InternalError> {
    find_recording_group(by_id, identity, recording)?
        .map(|(_, group)| group)
        .ok_or_else(|| InternalError::NoSuchRecording {
            identity: identity.to_owned(),
            group_name: recording.0.to_owned(),
        })
}

fn configure_dataset(db: &mut DatasetBuilder, ds: &DatasetNode) {
    let chunk = chunk_for_shape(&ds.shape);
    db.with_shape(&ds.shape);
    match &ds.data {
        DatasetData::F64(v) => {
            db.with_data::<f64>(v);
        }
        DatasetData::F32(v) => {
            db.with_data::<f32>(v);
        }
        DatasetData::I64(v) => {
            db.with_data::<i64>(v);
        }
        DatasetData::U64(v) => {
            db.with_data::<u64>(v);
        }
        DatasetData::U32(v) => {
            db.with_data::<u32>(v);
        }
        DatasetData::U8(v) => {
            db.with_data::<u8>(v);
        }
    }
    for (k, v) in &ds.attrs {
        db.set_attr(k, v.clone());
    }
    db.with_chunks(&chunk);
    db.with_shuffle();
    db.with_deflate(DeflateLevel::Six);
}

fn write_group_into(parent: &mut GroupBuilder, node: &GroupNode) -> Result<(), InternalError> {
    if let Some(id) = node.unreadable_log_attachments.first() {
        return Err(InternalError::Conflict(format!(
            "Cannot rewrite group {:?}: remove attachment {id} with an unreadable attribute value first",
            node.name
        )));
    }
    let mut gb = parent.create_group(&node.name);
    for (k, v) in &node.attrs {
        gb.set_attr(k, v.clone());
    }
    for ds in &node.datasets {
        configure_dataset(gb.create_dataset(&ds.name), ds);
    }
    for child in &node.groups {
        write_group_into(&mut gb, child)?;
    }
    parent.add_group(gb.finish());
    Ok(())
}

fn snapshot_group_with_attrs(
    src: &Group,
    name: &str,
    attrs: Vec<(String, AttrValue)>,
    unreadable_log_attachments: Vec<LogAttachmentId>,
) -> Result<GroupNode, InternalError> {
    let mut node = GroupNode {
        unreadable_log_attachments,
        name: name.to_owned(),
        attrs,
        datasets: Vec::new(),
        groups: Vec::new(),
    };

    for ds_name in src.datasets()? {
        let ds = src.dataset(&ds_name)?;
        let shape = ds.shape()?;
        let attrs: Vec<(String, AttrValue)> = ds.decodable_attrs()?.into_iter().collect();
        let Some(data) = DatasetData::read(&ds)? else {
            log::warn!(
                "Skipping dataset '{ds_name}' with unsupported datatype {}",
                ds.datatype()?
            );
            continue;
        };

        node.datasets.push(DatasetNode {
            name: ds_name,
            shape,
            data,
            attrs,
        });
    }

    for sg_name in src.groups()? {
        let sg = src.group(&sg_name)?;
        node.groups.push(snapshot_group(&sg, &sg_name)?);
    }

    Ok(node)
}

/// Recursively read an HDF5 group (its attributes, datasets, and subgroups) into an
/// owned `GroupNode`.
fn snapshot_group(src: &Group, name: &str) -> Result<GroupNode, InternalError> {
    snapshot_group_with_attrs(
        src,
        name,
        src.decodable_attrs()?.into_iter().collect(),
        Vec::new(),
    )
}

fn snapshot_by_identity(file: &File) -> Result<Vec<GroupNode>, InternalError> {
    let by_id = file.root().group("by_identity")?;
    let mut identity_nodes = Vec::new();
    for id_name in by_id.groups()? {
        let id_grp = by_id.group(&id_name)?;
        let mut id_node = GroupNode {
            unreadable_log_attachments: Vec::new(),
            name: id_name.clone(),
            attrs: id_grp.decodable_attrs()?.into_iter().collect(),
            datasets: Vec::new(),
            groups: Vec::new(),
        };
        for rec_name in id_grp.groups()? {
            let rec_grp = id_grp.group(&rec_name)?;
            let decoded = rec_grp.decodable_attrs_with_names()?;
            let mut unreadable_log_attachments: Vec<LogAttachmentId> = decoded
                .names
                .into_iter()
                .filter(|key| !decoded.values.contains_key(key))
                .filter_map(|key| LogAttachmentId::from_attr_key(&key))
                .collect();
            unreadable_log_attachments.sort();
            let recording = snapshot_group_with_attrs(
                &rec_grp,
                &rec_name,
                decoded.values.into_iter().collect(),
                unreadable_log_attachments,
            )?;
            id_node.groups.push(recording);
        }
        identity_nodes.push(id_node);
    }
    Ok(identity_nodes)
}

/// Build the DB-internal `__geotrace_tracks__` subgroup node holding the track
/// ranges as parallel `start`/`end`/`state` u64 datasets.
fn track_table_node(tracks: &[TrackRange]) -> GroupNode {
    let n = tracks.len() as u64;
    let (starts, ends, states) = gt_history_types::track_columns(tracks);
    GroupNode {
        unreadable_log_attachments: Vec::new(),
        name: TRACKS_GROUP.to_owned(),
        attrs: Vec::new(),
        datasets: vec![
            DatasetNode {
                name: TRACK_START_DATASET.to_owned(),
                shape: vec![n],
                data: DatasetData::U64(starts),
                attrs: Vec::new(),
            },
            DatasetNode {
                name: TRACK_END_DATASET.to_owned(),
                shape: vec![n],
                data: DatasetData::U64(ends),
                attrs: Vec::new(),
            },
            DatasetNode {
                name: TRACK_STATE_DATASET.to_owned(),
                shape: vec![n],
                data: DatasetData::U64(states),
                attrs: Vec::new(),
            },
        ],
        groups: Vec::new(),
    }
}

/// The `__geotrace_snap__` subgroup node holding one opaque byte dataset.
fn snap_blob_node(blob: &[u8]) -> GroupNode {
    GroupNode {
        unreadable_log_attachments: Vec::new(),
        name: SNAP_GROUP.to_owned(),
        attrs: Vec::new(),
        datasets: vec![DatasetNode {
            name: SNAP_BLOB_DATASET.to_owned(),
            shape: vec![blob.len() as u64],
            data: DatasetData::U8(blob.to_vec()),
            attrs: Vec::new(),
        }],
        groups: Vec::new(),
    }
}

fn build_new_recording(
    gtd_file: &File,
    rec_name: &str,
    meta: &RecordingMeta,
    identity: &str,
    tracks: &[TrackRange],
    settings: StoredSegmentation,
) -> Result<GroupNode, InternalError> {
    let gtd_root = gtd_file.root();
    let mut rec = GroupNode {
        unreadable_log_attachments: Vec::new(),
        name: rec_name.to_owned(),
        attrs: vec![
            (
                ATTR_IDENTITY.to_owned(),
                AttrValue::String(identity.to_owned()),
            ),
            (
                ATTR_START_US.to_owned(),
                AttrValue::I64(meta.stored_start_us()),
            ),
            (ATTR_END_US.to_owned(), AttrValue::I64(meta.stored_end_us())),
            (
                ATTR_NAV_POINT_COUNT.to_owned(),
                AttrValue::U64(meta.nav_point_count),
            ),
            (
                ATTR_SAT_REPORT_COUNT.to_owned(),
                AttrValue::U64(meta.sat_report_count),
            ),
            (
                ATTR_MARKER_COUNT.to_owned(),
                AttrValue::U64(meta.marker_count),
            ),
            (
                ATTR_EVENT_MARKER_COUNT.to_owned(),
                AttrValue::U64(meta.event_marker_count),
            ),
            (
                ATTR_GTD_SIZE_BYTES.to_owned(),
                AttrValue::U64(meta.gtd_size_bytes),
            ),
            (
                ATTR_SEG_GAP_US.to_owned(),
                AttrValue::I64(settings.track_split_gap_us),
            ),
            (
                ATTR_SEG_SPLIT_RULE.to_owned(),
                AttrValue::I64(settings.track_split_rule.attribute_value()),
            ),
            (
                ATTR_SEG_PLACEMENT_RULE.to_owned(),
                AttrValue::I64(settings.fix_placement_rule.attribute_value()),
            ),
            (
                ATTR_SEG_DETECT_CLOCK.to_owned(),
                AttrValue::U64(u64::from(settings.detect_clock_discontinuities)),
            ),
            (
                ATTR_SEG_CLOCK_SIGMAS.to_owned(),
                AttrValue::F64(settings.clock_discontinuity_sigmas),
            ),
        ],
        datasets: Vec::new(),
        groups: Vec::new(),
    };
    if let Some(debug_tag) = meta.debug_tag {
        rec.attrs.push((
            ATTR_DEBUG_TAG.to_owned(),
            AttrValue::U64(debug_tag.attribute_value()),
        ));
    }

    for grp_name in gtd_root.groups()? {
        let data_src = gtd_root.group(&grp_name)?;
        rec.groups.push(snapshot_group(&data_src, &grp_name)?);
    }

    // Preserve all GTD root attributes so they are restored when the recording
    // is loaded back.  Copying unconditionally means new attributes added to the
    // GTD format are carried through without any change to this function.
    for (k, v) in gtd_root.decodable_attrs()? {
        rec.attrs.push((k, v));
    }

    rec.groups.push(track_table_node(tracks));

    Ok(rec)
}

/// Write `identity_nodes` (the full `by_identity` tree) to a new database file at `db_path`.
///
/// The caller drops every open [`File`] on `db_path` first: `FileBuilder::write`
/// fails with `FileLocked` while any reader handle holds `File::open`'s shared OS lock.
fn write_db(identity_nodes: &[GroupNode], db_path: &std::path::Path) -> Result<(), InternalError> {
    let mut fb = FileBuilder::new();
    fb.set_attr(SCHEMA_VERSION_ATTR, AttrValue::I64(CURRENT_SCHEMA_VERSION));

    let meta_gb = fb.create_group("meta");
    fb.add_group(meta_gb.finish());

    let mut by_id_gb = fb.create_group("by_identity");
    for id_node in identity_nodes {
        let mut id_gb = by_id_gb.create_group(&id_node.name);
        for (k, v) in &id_node.attrs {
            id_gb.set_attr(k, v.clone());
        }
        for rec_node in &id_node.groups {
            write_group_into(&mut id_gb, rec_node)?;
        }
        by_id_gb.add_group(id_gb.finish());
    }
    fb.add_group(by_id_gb.finish());

    fb.write(db_path)?;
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
    let existing_db = File::open(db_path)?;

    // Duplicate check: re-storing a recording already present returns its
    // existing group unchanged (keeping its current track table).
    let duplicate = {
        let root = existing_db.root();
        let mut found = None;
        if let Ok(by_id) = root.group("by_identity") {
            'search: for storage_name in by_id.groups()? {
                let Ok(id_grp) = by_id.group(&storage_name) else {
                    continue;
                };
                let id_attrs = id_grp.decodable_attrs()?;
                let existing_identity = id_attrs
                    .get(ATTR_IDENTITY)
                    .and_then(AttrValue::as_str)
                    .map(str::to_owned)
                    .or_else(|| gt_history_types::identity_from_group_name(&storage_name))
                    .unwrap_or_else(|| storage_name.clone());
                for rec_name in id_grp.groups()? {
                    if let Ok(rec_grp) = id_grp.group(&rec_name)
                        && let Ok(attrs) = rec_grp.decodable_attrs()
                        && crate::matches_attrs(meta, &attrs)
                    {
                        found = Some(DatabaseRef {
                            identity: existing_identity,
                            group_name: rec_name,
                        });
                        break 'search;
                    }
                }
            }
        }
        found
    };

    if let Some(db_ref) = duplicate {
        log::debug!(
            "Recording already in history as identity={:?}, group={:?}",
            db_ref.identity,
            db_ref.group_name
        );
        return Ok(RecordingInsert::Existing(db_ref));
    }

    let mut identity_nodes = snapshot_by_identity(&existing_db)?;

    let rec_name = gt_history_types::make_group_name(
        meta.stored_start_us(),
        &uuid::Uuid::new_v4().to_string(),
    );

    let gtd_file = File::from_bytes(gtd_bytes.to_vec())?;
    let new_recording =
        build_new_recording(&gtd_file, &rec_name, meta, identity, tracks, settings)?;

    ensure_identity_node(&mut identity_nodes, identity)?
        .groups
        .push(new_recording);

    drop(existing_db);
    write_db(&identity_nodes, db_path)?;
    log::info!("Stored recording identity={identity:?}, group={rec_name:?} in history database");
    Ok(RecordingInsert::Created(DatabaseRef {
        identity: identity.to_owned(),
        group_name: rec_name,
    }))
}

pub(crate) fn replace_recording(
    db_path: &Path,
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
    let gtd_file = File::from_bytes(bytes.to_vec())?;
    let replacement = build_new_recording(
        &gtd_file,
        &db_ref.group_name,
        meta,
        &db_ref.identity,
        tracks,
        settings,
    )?;

    match visibility {
        TrackLayoutVisibility::Clear => rewrite_recording(db_path, db_ref, replacement)?,
        TrackLayoutVisibility::Preserve => compact_recording(db_path, db_ref, replacement)?,
    }
    log::info!(
        "Replaced recording identity={:?}, group={:?} in history database",
        db_ref.identity,
        db_ref.group_name
    );
    Ok(())
}

fn rewrite_recording(
    db_path: &Path,
    db_ref: &DatabaseRef,
    mut replacement: GroupNode,
) -> Result<(), InternalError> {
    let existing_db = File::open(db_path)?;
    let mut identity_nodes = snapshot_by_identity(&existing_db)?;
    drop(existing_db);
    let Some(stored) = find_recording_node_mut(
        &mut identity_nodes,
        &db_ref.identity,
        RecordingGroupName(&db_ref.group_name),
    )?
    else {
        return Err(InternalError::NoSuchRecording {
            identity: db_ref.identity.clone(),
            group_name: db_ref.group_name.clone(),
        });
    };
    replacement.attrs.extend(
        stored
            .attrs
            .iter()
            .filter(|(key, _)| LogAttachmentId::from_attr_key(key).is_some())
            .cloned(),
    );
    replacement.unreadable_log_attachments = mem::take(&mut stored.unreadable_log_attachments);
    *stored = replacement;
    write_db(&identity_nodes, db_path)
}

fn compact_recording(
    db_path: &Path,
    db_ref: &DatabaseRef,
    replacement: GroupNode,
) -> Result<(), InternalError> {
    let database = File::open_rw(db_path)?;
    let by_identity = database.root().group("by_identity")?;
    let recording = open_recording_group(
        &by_identity,
        &db_ref.identity,
        RecordingGroupName(&db_ref.group_name),
    )?;
    let previous_members = recording
        .groups()?
        .into_iter()
        .chain(recording.datasets()?)
        .chain(recording.named_datatypes()?);
    for name in previous_members.filter(|name| name != UI_STATE_GROUP) {
        recording.delete(&name)?;
    }
    for name in recording.attr_datatypes()?.into_keys() {
        if LogAttachmentId::from_attr_key(&name).is_none()
            && !replacement.attrs.iter().any(|(key, _)| key == &name)
        {
            recording.remove_attr(&name)?;
        }
    }
    for (name, value) in replacement.attrs {
        recording.set_attr(&name, value)?;
    }
    for dataset in &replacement.datasets {
        recording.create_dataset(&dataset.name, |builder| configure_dataset(builder, dataset))?;
    }
    for child in &replacement.groups {
        recording.create_group_with(&child.name, |group| stage_group_contents(group, child))?;
    }
    database.close()?;
    Ok(())
}

fn stage_group_contents(group: &mut StagedGroup<'_>, node: &GroupNode) {
    for (name, value) in &node.attrs {
        group.set_attr(name, value.clone());
    }
    for dataset in &node.datasets {
        group.create_dataset(&dataset.name, |builder| configure_dataset(builder, dataset));
    }
    for child in &node.groups {
        group.create_group_with(&child.name, |group| stage_group_contents(group, child));
    }
}

pub(crate) fn delete_batch(db_path: &Path, refs: &[DatabaseRef]) -> Result<(), InternalError> {
    let database = File::open_rw(db_path)?;
    let by_identity = database.root().group("by_identity")?;
    let mut removed_groups = HashMap::new();
    let mut attachments = Vec::new();
    for db_ref in refs {
        let Some((identity, recording)) = find_recording_group(
            &by_identity,
            &db_ref.identity,
            RecordingGroupName(&db_ref.group_name),
        )?
        else {
            continue;
        };
        if removed_groups
            .entry(identity)
            .or_insert_with(HashSet::new)
            .insert(db_ref.group_name.as_str())
        {
            attachments.extend(
                recording
                    .attr_datatypes()?
                    .into_keys()
                    .filter_map(|key| LogAttachmentId::from_attr_key(&key)),
            );
        }
    }

    for (identity, recordings) in removed_groups {
        let identity_group = by_identity.group(&identity)?;
        if identity_group.groups()?.len() == recordings.len() {
            by_identity.delete(&identity)?;
        } else {
            for recording in recordings {
                identity_group.delete(recording)?;
            }
        }
    }
    database.close()?;
    log_attachment::delete_files(
        &log_attachment::logs_directory_for_database(db_path),
        &attachments,
    );
    log::info!("Deleted {} recording(s) in batch prune", refs.len());
    Ok(())
}

/// Overwrite (or add) the `identity` string attribute on a node.
fn set_identity_attr(node: &mut GroupNode, identity: &str) {
    node.attrs.retain(|(k, _)| k != ATTR_IDENTITY);
    node.attrs.push((
        ATTR_IDENTITY.to_owned(),
        AttrValue::String(identity.to_owned()),
    ));
}

/// Rename an identity: move all its recordings under the `new` identity group,
/// rewriting the `identity` attribute on the identity group and every recording.
///
/// If `new` already exists the recordings merge into it. A no-op when `old` is
/// absent or equal to `new`. The whole database is rewritten (as with every pure
/// mutation), so no stale space is left behind.
pub(crate) fn rename_identity(
    db_path: &std::path::Path,
    old: &str,
    new: &str,
) -> Result<(), InternalError> {
    if old == new {
        return Ok(());
    }
    if new.trim().is_empty() {
        log::warn!("rename_identity: not renaming {old:?} to an empty identity");
        return Ok(());
    }

    let existing_db = File::open(db_path)?;
    let mut identity_nodes = snapshot_by_identity(&existing_db)?;
    drop(existing_db);

    let Some(old_idx) = find_identity_node_index(&identity_nodes, old, None)? else {
        log::warn!("rename_identity: identity {old:?} not found");
        return Ok(());
    };
    let mut old_node = identity_nodes.remove(old_idx);
    for rec in &mut old_node.groups {
        if find_identity_node_index(&identity_nodes, new, Some(&rec.name))?.is_some() {
            return Err(InternalError::Conflict(format!(
                "cannot merge identity {old:?} into {new:?}: recording {:?} exists in both",
                rec.name
            )));
        }
        set_identity_attr(rec, new);
    }

    match find_identity_node_mut(&mut identity_nodes, new, None)? {
        Some(target) => {
            target.groups.append(&mut old_node.groups);
        }
        None => {
            old_node.name = new_identity_storage_name(&identity_nodes, new)?;
            set_identity_attr(&mut old_node, new);
            identity_nodes.push(old_node);
        }
    }

    identity_nodes.retain(|n| !n.groups.is_empty());
    write_db(&identity_nodes, db_path)?;
    log::info!("Renamed history identity {old:?} to {new:?}");
    Ok(())
}

/// Shelve or unshelve the tracks in the stored table rows `rows`, via a
/// read-modify-write cycle.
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
    let existing_db = File::open(db_path)?;
    let stored_tracks = if let Ok(by_id) = existing_db.root().group("by_identity")
        && let Some((_, recording)) =
            find_recording_group(&by_id, identity, RecordingGroupName(group_name))?
    {
        stored_track_table(&recording).into_present_rows()
    } else {
        None
    };
    let Some(mut tracks) = stored_tracks else {
        log::warn!("Shelving tracks of {identity}/{group_name}, which has no track table");
        return Ok(());
    };
    let mut identity_nodes = snapshot_by_identity(&existing_db)?;
    drop(existing_db);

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
    if let Some(rec) = find_recording_node_mut(
        &mut identity_nodes,
        identity,
        RecordingGroupName(group_name),
    )? {
        rec.groups.retain(|g| g.name != TRACKS_GROUP);
        rec.groups.push(track_table_node(&tracks));
    }

    write_db(&identity_nodes, db_path)?;
    Ok(())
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
    let existing_db = File::open(db_path)?;
    let mut identity_nodes = snapshot_by_identity(&existing_db)?;
    drop(existing_db);

    if let Some(rec) = find_recording_node_mut(
        &mut identity_nodes,
        identity,
        RecordingGroupName(group_name),
    )? {
        rec.groups.retain(|g| g.name != TRACKS_GROUP);
        rec.groups.push(track_table_node(tracks));
        if visibility == TrackLayoutVisibility::Clear
            && let Some(ui_state) = rec
                .groups
                .iter_mut()
                .find(|group| group.name == UI_STATE_GROUP)
            && !matches!(
                StoredUiStateVersion::from_attribute_value(ui_state.ui_state_version()),
                StoredUiStateVersion::Newer(_)
            )
        {
            ui_state
                .datasets
                .retain(|dataset| dataset.name != HIDDEN_TRACKS_DATASET);
        }
        let debug_tag = recording_debug_tag(rec);
        rec.attrs.retain(|(k, _)| {
            k != ATTR_SEG_GAP_US
                && k != ATTR_SEG_SPLIT_RULE
                && k != ATTR_SEG_PLACEMENT_RULE
                && k != ATTR_SEG_DETECT_CLOCK
                && k != ATTR_SEG_CLOCK_SIGMAS
                && k != ATTR_DEBUG_TAG
        });
        if let Some(debug_tag) = debug_tag {
            rec.attrs.push((
                ATTR_DEBUG_TAG.to_owned(),
                AttrValue::U64(debug_tag.attribute_value()),
            ));
        }
        rec.attrs.push((
            ATTR_SEG_GAP_US.to_owned(),
            AttrValue::I64(settings.track_split_gap_us),
        ));
        rec.attrs.push((
            ATTR_SEG_SPLIT_RULE.to_owned(),
            AttrValue::I64(settings.track_split_rule.attribute_value()),
        ));
        rec.attrs.push((
            ATTR_SEG_PLACEMENT_RULE.to_owned(),
            AttrValue::I64(settings.fix_placement_rule.attribute_value()),
        ));
        rec.attrs.push((
            ATTR_SEG_DETECT_CLOCK.to_owned(),
            AttrValue::U64(u64::from(settings.detect_clock_discontinuities)),
        ));
        rec.attrs.push((
            ATTR_SEG_CLOCK_SIGMAS.to_owned(),
            AttrValue::F64(settings.clock_discontinuity_sigmas),
        ));
    } else {
        return Err(InternalError::NoSuchRecording {
            identity: identity.to_owned(),
            group_name: group_name.to_owned(),
        });
    }

    write_db(&identity_nodes, db_path)?;
    Ok(())
}

fn recording_debug_tag(rec: &GroupNode) -> Option<gt_history_types::RecordingDebugTag> {
    gt_history_types::RecordingDebugTag::from_attribute_value(
        rec.attrs
            .iter()
            .find(|(key, _)| key == ATTR_DEBUG_TAG)
            .and_then(|(_, value)| value.as_u64()),
    )
}

/// Replace a recording's stored snap run with the opaque bytes in `blob`.
/// A no-op when the recording is absent, like [`set_tracks`].
pub(crate) fn set_snap_blob(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
    blob: &[u8],
) -> Result<(), InternalError> {
    let existing_db = File::open(db_path)?;
    let mut identity_nodes = snapshot_by_identity(&existing_db)?;
    drop(existing_db);

    if let Some(rec) = find_recording_node_mut(
        &mut identity_nodes,
        identity,
        RecordingGroupName(group_name),
    )? {
        rec.groups.retain(|g| g.name != SNAP_GROUP);
        rec.groups.push(snap_blob_node(blob));
    }

    write_db(&identity_nodes, db_path)?;
    Ok(())
}

/// Whether the identity group of `identity` holds a group named `group_name`.
/// False where the database has no group for that identity.
pub(crate) fn contains_recording(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
) -> Result<bool, InternalError> {
    let file = File::open(db_path)?;
    let root = file.root();
    let Ok(by_id) = root.group("by_identity") else {
        return Ok(false);
    };
    Ok(find_recording_group(&by_id, identity, RecordingGroupName(group_name))?.is_some())
}

pub(crate) fn recording_meta(
    db_path: &Path,
    db_ref: &DatabaseRef,
) -> Result<Option<RecordingMeta>, InternalError> {
    let file = File::open(db_path)?;
    let Ok(by_id) = file.root().group("by_identity") else {
        return Ok(None);
    };
    let Some((_, rec_grp)) = find_recording_group(
        &by_id,
        &db_ref.identity,
        RecordingGroupName(&db_ref.group_name),
    )?
    else {
        return Ok(None);
    };
    let attrs = rec_grp.decodable_attrs()?;
    Ok(crate::recording_meta_from_attrs(&attrs))
}

/// The stored snap run bytes of a recording, `None` when it carries none.
pub(crate) fn snap_blob(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
) -> Result<Option<Vec<u8>>, InternalError> {
    let file = File::open(db_path)?;
    let root = file.root();
    let by_id = root.group("by_identity")?;
    let rec_grp = open_recording_group(&by_id, identity, RecordingGroupName(group_name))?;
    let Ok(grp) = rec_grp.group(SNAP_GROUP) else {
        return Ok(None);
    };
    let Ok(dataset) = grp.dataset(SNAP_BLOB_DATASET) else {
        return Ok(None);
    };
    Ok(dataset.read::<u8>().ok())
}

/// The UI state stored with a recording, and the default for one whose
/// [`UI_STATE_GROUP`] is absent or was written at a higher version.
pub(crate) fn recording_ui_state(
    db_path: &std::path::Path,
    db_ref: &DatabaseRef,
    reporter: &UiStateVersionReporter,
) -> Result<RecordingUiState, InternalError> {
    let file = File::open(db_path)?;
    let root = file.root();
    let by_id = root.group("by_identity")?;
    let rec_grp = open_recording_group(
        &by_id,
        &db_ref.identity,
        RecordingGroupName(&db_ref.group_name),
    )?;
    let Ok(grp) = rec_grp.group(UI_STATE_GROUP) else {
        return Ok(RecordingUiState::default());
    };

    let attrs = grp.decodable_attrs()?;
    let version = attrs.get(UI_STATE_VERSION_ATTR).and_then(AttrValue::as_i64);
    if let StoredUiStateVersion::Newer(found) = StoredUiStateVersion::from_attribute_value(version)
    {
        reporter.report_too_new(db_ref, found);
        return Ok(RecordingUiState::default());
    }

    let hidden_track_numbers = grp
        .dataset(HIDDEN_TRACKS_DATASET)
        .and_then(|dataset| dataset.read::<u64>())
        .unwrap_or_default();
    Ok(RecordingUiState::with_hidden_track_numbers(
        hidden_track_numbers,
    ))
}

/// Store `ui_state` as the recording's UI state at
/// [`CURRENT_UI_STATE_VERSION`]. A no-op when the recording is absent, like
/// [`set_tracks`].
pub(crate) fn set_recording_ui_state(
    db_path: &std::path::Path,
    db_ref: &DatabaseRef,
    ui_state: &RecordingUiState,
    reporter: &UiStateVersionReporter,
) -> Result<(), InternalError> {
    let file = File::open_rw(db_path)?;
    let by_identity = file.root().group("by_identity")?;
    let Some((_, recording)) = find_recording_group(
        &by_identity,
        &db_ref.identity,
        RecordingGroupName(&db_ref.group_name),
    )?
    else {
        return Ok(());
    };
    let group = match recording.group(UI_STATE_GROUP) {
        Ok(group) => Some(group),
        Err(hdf5_pure::Error::Format(FormatError::PathNotFound(_))) => None,
        Err(error) => return Err(error.into()),
    };
    let version = group
        .as_ref()
        .map(Group::decodable_attrs)
        .transpose()?
        .and_then(|attrs| attrs.get(UI_STATE_VERSION_ATTR).and_then(AttrValue::as_i64));

    let hidden_track_numbers: Vec<u64> = ui_state.hidden_track_numbers().iter().copied().collect();
    let shape = [hidden_track_numbers.len() as u64];
    match (StoredUiStateVersion::from_attribute_value(version), group) {
        (StoredUiStateVersion::Newer(found), _) => {
            reporter.report_too_new(db_ref, found);
            return Ok(());
        }
        (StoredUiStateVersion::Current, Some(group)) => {
            match group.dataset(HIDDEN_TRACKS_DATASET) {
                Ok(dataset) => {
                    if dataset
                        .read::<u64>()
                        .is_ok_and(|saved| saved == hidden_track_numbers)
                    {
                        return Ok(());
                    }
                    group.delete(HIDDEN_TRACKS_DATASET)?;
                }
                Err(hdf5_pure::Error::Format(FormatError::PathNotFound(_))) => {}
                Err(error) => return Err(error.into()),
            }
            group.create_dataset(HIDDEN_TRACKS_DATASET, |dataset| {
                dataset
                    .with_shape(&shape)
                    .with_data::<u64>(&hidden_track_numbers);
            })?;
        }
        (_, old_group) => {
            if old_group.is_some() {
                recording.delete(UI_STATE_GROUP)?;
            }
            recording.create_group_with(UI_STATE_GROUP, |group| {
                group.set_attr(
                    UI_STATE_VERSION_ATTR,
                    AttrValue::I64(CURRENT_UI_STATE_VERSION),
                );
                group.create_dataset(HIDDEN_TRACKS_DATASET, |dataset| {
                    dataset
                        .with_shape(&shape)
                        .with_data::<u64>(&hidden_track_numbers);
                });
            })?;
        }
    }
    file.close()?;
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
    let file = File::open(db_path)?;
    let root = file.root();
    let by_id = root.group("by_identity")?;
    let rec_grp = open_recording_group(&by_id, identity, RecordingGroupName(group_name))?;
    Ok(stored_track_table(&rec_grp)
        .into_present_rows()
        .unwrap_or_default())
}

pub(crate) fn stored_track_table_with_nav_times_of_recording(
    db_path: &Path,
    identity: &str,
    group_name: &str,
) -> Result<(Vec<TrackRange>, Option<Vec<i64>>), InternalError> {
    let file = File::open(db_path)?;
    let root = file.root();
    let by_id = root.group("by_identity")?;
    let rec_grp = open_recording_group(&by_id, identity, RecordingGroupName(group_name))?;
    let rows = match stored_track_table(&rec_grp) {
        StoredTrackTable::Present(rows) => rows,
        StoredTrackTable::Missing => Vec::new(),
        StoredTrackTable::Damaged => return Err(InternalError::DamagedTrackTable),
    };
    let nav_times = match rec_grp.group("nav_points") {
        Ok(nav_grp) => match nav_grp.dataset("time") {
            Ok(dataset) => Some(dataset.read::<i64>()?),
            Err(hdf5_pure::Error::Format(FormatError::PathNotFound(_))) => None,
            Err(error) => return Err(error.into()),
        },
        Err(hdf5_pure::Error::Format(FormatError::PathNotFound(_))) => None,
        Err(error) => return Err(error.into()),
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
    let file = File::open(db_path)?;
    let root = file.root();
    let by_id = root.group("by_identity")?;
    let rec_grp = open_recording_group(&by_id, identity, RecordingGroupName(group_name))?;
    let decoded = rec_grp.decodable_attrs_with_names()?;
    Ok(log_attachments_in_attrs(&decoded.values, &decoded.names))
}

/// The attachments a recording's attributes hold, for a caller that has read
/// those attributes already.
pub(crate) fn log_attachments_in_attrs(
    attrs: &BTreeMap<String, AttrValue>,
    attribute_names: &[String],
) -> Vec<LogAttachmentListingEntry> {
    let mut entries = Vec::new();
    for key in attribute_names {
        let Some(id) = LogAttachmentId::from_attr_key(key) else {
            continue;
        };
        let entry = match attrs.get(key).and_then(AttrValue::as_str) {
            Some(json) => LogAttachmentListingEntry::from_attribute_json(id, json),
            None => {
                let error = if attrs.contains_key(key) {
                    LogAttachmentReadError::NonTextAttribute
                } else {
                    LogAttachmentReadError::ReadAttribute(
                        "stored attribute value could not be decoded".to_owned(),
                    )
                };
                LogAttachmentListingEntry {
                    id,
                    attachment: Err(Arc::new(error)),
                }
            }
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
    let existing_db = File::open(db_path)?;
    let mut identity_nodes = snapshot_by_identity(&existing_db)?;
    drop(existing_db);

    let key = id.attr_key();
    let Some(rec) = find_recording_node_mut(
        &mut identity_nodes,
        identity,
        RecordingGroupName(group_name),
    )?
    else {
        return Err(InternalError::NoSuchRecording {
            identity: identity.to_owned(),
            group_name: group_name.to_owned(),
        });
    };
    rec.attrs.retain(|(existing, _)| *existing != key);
    rec.attrs
        .push((key, AttrValue::String(attribute_json.to_owned())));

    write_db(&identity_nodes, db_path)
}

/// Remove one attachment's attribute. A recording that carries no such
/// attachment, or that is gone entirely, leaves nothing to remove.
pub(crate) fn delete_log_attachment_attribute(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
    id: LogAttachmentId,
) -> Result<(), InternalError> {
    let file = File::open_rw(db_path)?;
    let by_id = file.root().group("by_identity")?;
    let Some((_, group)) = find_recording_group(&by_id, identity, RecordingGroupName(group_name))?
    else {
        return Ok(());
    };
    let key = id.attr_key();
    if group.attr_datatypes()?.contains_key(&key) {
        group.remove_attr(&key)?;
        file.commit()?;
    }
    Ok(())
}

fn stored_track_table(rec_grp: &Group) -> StoredTrackTable {
    let group = match rec_grp.group(TRACKS_GROUP) {
        Ok(group) => group,
        Err(hdf5_pure::Error::Format(FormatError::PathNotFound(_))) => {
            return StoredTrackTable::Missing;
        }
        Err(_) => return StoredTrackTable::Damaged,
    };
    StoredTrackTable::decode_present(|name| match group.dataset(name) {
        Ok(dataset) => dataset
            .read::<u64>()
            .map(Some)
            .map_err(|_| UnreadableTrackColumn),
        Err(hdf5_pure::Error::Format(FormatError::PathNotFound(_))) => Ok(None),
        Err(_) => Err(UnreadableTrackColumn),
    })
}

/// The tracks a recording has: its [`stored_track_table`] without the
/// [`TrackState::Deleted`] tombstones a permanent delete leaves.
pub(crate) fn read_track_table(rec_grp: &Group) -> Vec<TrackRange> {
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
pub(crate) fn read_channel_summaries(rec_grp: &Group) -> Vec<ChannelSummary> {
    let Ok(root) = rec_grp.group(GTD_CHANNELS_GROUP) else {
        return Vec::new();
    };
    let Ok(names) = root.groups() else {
        return Vec::new();
    };

    let mut summaries: Vec<ChannelSummary> = names
        .into_iter()
        .filter_map(|name| {
            let grp = root.group(&name).ok()?;
            let attrs = grp.decodable_attrs().unwrap_or_default();
            let sample_count = grp
                .dataset(GTD_CHANNEL_TIME_DATASET)
                .and_then(|d| d.shape())
                .ok()
                .and_then(|shape| shape.first().copied())
                .unwrap_or(0);
            Some(ChannelSummary {
                name,
                unit: crate::string_attr(&attrs, GTD_CHANNEL_UNIT_ATTR),
                description: crate::string_attr(&attrs, GTD_CHANNEL_DESCRIPTION_ATTR),
                components: attr_string_array_value(&attrs, GTD_CHANNEL_COMPONENTS_ATTR),
                sample_count,
            })
        })
        .collect();
    ChannelSummary::sort_by_name(&mut summaries);
    summaries
}

/// An array-of-strings attribute's values, or empty when it is absent or
/// another type.
fn attr_string_array_value(attrs: &BTreeMap<String, AttrValue>, name: &str) -> Vec<String> {
    attrs
        .get(name)
        .and_then(AttrValue::as_strings)
        .map(<[String]>::to_vec)
        .unwrap_or_default()
}

/// Read the stored segmentation settings from a recording's attributes, if present.
fn read_segmentation(attrs: &BTreeMap<String, AttrValue>) -> Option<StoredSegmentation> {
    Some(StoredSegmentation {
        track_split_gap_us: attrs.get(ATTR_SEG_GAP_US).and_then(AttrValue::as_i64)?,
        track_split_rule: StoredTrackSplitRule::from_attribute_value(
            attrs.get(ATTR_SEG_SPLIT_RULE).and_then(AttrValue::as_i64),
        ),
        fix_placement_rule: StoredFixPlacementRule::from_attribute_value(
            attrs
                .get(ATTR_SEG_PLACEMENT_RULE)
                .and_then(AttrValue::as_i64),
        ),
        detect_clock_discontinuities: attrs
            .get(ATTR_SEG_DETECT_CLOCK)
            .and_then(AttrValue::as_u64)?
            != 0,
        clock_discontinuity_sigmas: attrs
            .get(ATTR_SEG_CLOCK_SIGMAS)
            .and_then(AttrValue::as_f64)?,
    })
}

/// Read a recording back: reconstructed GTD bytes plus its stored tracks/settings.
pub(crate) fn load_recording(
    db_path: &std::path::Path,
    identity: &str,
    group_name: &str,
) -> Result<StoredRecording, InternalError> {
    let db = File::open(db_path)?;
    let by_id = db.root().group("by_identity")?;
    let rec_grp = open_recording_group(&by_id, identity, RecordingGroupName(group_name))?;

    let track_table = stored_track_table(&rec_grp);

    // Snapshot all child data groups (`nav_points`, `sat_reports`, etc.) and
    // write them as a fresh GTD-format HDF5 file.
    let mut fb = FileBuilder::new();

    // Restore GTD root attributes.  Every attribute on the recording group that
    // is not a DB-internal field is a GTD root attribute and belongs on the file
    // root.  The denylist restores newly added GTD attributes automatically.
    // Fall back to geotrace_version="1" for recordings stored by older code that
    // predates attribute preservation.
    let rec_attrs = rec_grp.decodable_attrs()?;
    let meta = crate::recording_meta_from_attrs(&rec_attrs);
    let segmentation = read_segmentation(&rec_attrs);
    let debug_tag = gt_history_types::RecordingDebugTag::from_attribute_value(
        rec_attrs.get(ATTR_DEBUG_TAG).and_then(AttrValue::as_u64),
    );
    let mut has_version = false;
    for (k, v) in &rec_attrs {
        if !gt_history_types::is_db_recording_attr(k) {
            fb.set_attr(k, v.clone());
            if k == GTD_VERSION_ATTR {
                has_version = true;
            }
        }
    }
    if !has_version {
        fb.set_attr(
            GTD_VERSION_ATTR,
            AttrValue::String(GTD_VERSION_FALLBACK.to_owned()),
        );
    }

    for child_name in rec_grp.groups()? {
        // Skip the DB-internal groups. They are not part of the GTD file.
        if gt_history_types::is_db_internal_group(&child_name) {
            continue;
        }
        let child = rec_grp.group(&child_name)?;
        let node = snapshot_group(&child, &child_name)?;
        let mut gb = fb.create_group(&node.name);
        for (k, v) in &node.attrs {
            gb.set_attr(k, v.clone());
        }
        for ds in &node.datasets {
            configure_dataset(gb.create_dataset(&ds.name), ds);
        }
        for sg in &node.groups {
            write_group_into(&mut gb, sg)?;
        }
        fb.add_group(gb.finish());
    }

    Ok(StoredRecording {
        bytes: fb.finish()?,
        meta,
        track_table,
        segmentation,
        debug_tag,
    })
}

/// Rewrite the database preserving all data but updating the `schema_version`
/// root attribute to `CURRENT_SCHEMA_VERSION`.
///
/// Called after a successful migration to stamp the new version.
pub(crate) fn write_schema_version(db_path: &std::path::Path) -> Result<(), InternalError> {
    let existing_db = File::open(db_path)?;
    let identity_nodes = snapshot_by_identity(&existing_db)?;
    drop(existing_db);
    write_db(&identity_nodes, db_path)
}

fn chunk_for_shape(shape: &[u64]) -> Vec<u64> {
    match shape {
        [] => vec![CHUNK_SIZE],
        [n] => vec![CHUNK_SIZE.min(*n).max(1)],
        [_rows, cols] => vec![(CHUNK_SIZE / cols).max(1), *cols],
        _ => shape.to_vec(),
    }
}

const CHUNK_SIZE: u64 = 8_192;
