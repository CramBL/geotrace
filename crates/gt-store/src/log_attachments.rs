//! Attaching a log to a recording, and reading it back.
//!
//! An attachment has two halves. The history database keeps one attribute per
//! attachment, holding the log's name, its content hash and the filter stack
//! it was attached with. The log itself lives here: one zstd-compressed file
//! per attachment under [`Store::logs_path`](crate::Store::logs_path),
//! written once and checked against its attribute's content hash on every
//! read.

use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;
use std::sync::Arc;
use std::{fs, io};

use gt_history::{
    DatabaseRef, DbError, HistoryDatabase, LogAttachment, LogAttachmentEntry, LogAttachmentId,
    LogAttachmentListingEntry, LogContentHash, ReadOnlyHistoryDatabase, StoredLogFilterStack,
    StoredLogSettings, StoredYearResolution, log_attachment,
};
use jiff::Timestamp;
use thiserror::Error;

/// A log to store with a recording.
#[derive(Debug)]
pub struct LogToAttach<'a> {
    /// Name the log was loaded under.
    pub name: &'a str,

    /// The parse buffer: everything that was loaded, in one piece.
    pub text: &'a str,

    pub settings: StoredLogSettings,
}

/// A log read back from an attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedLog {
    pub name: String,
    pub text: String,
    pub settings: StoredLogSettings,
    pub parse_year_reference: Timestamp,
}

pub struct LoadedAttachedLog {
    pub entry: LogAttachmentListingEntry,
    pub log: Result<AttachedLog, LogAttachmentError>,
}

#[derive(Debug, Error)]
pub enum LogAttachmentError {
    /// The file decompressed to a different log than the one attached.
    #[error(
        "the attached log {id} is not the log it was stored as (hash {found}, expected {expected})"
    )]
    ContentHashMismatch {
        id: LogAttachmentId,
        expected: LogContentHash,
        found: LogContentHash,
    },

    #[error(transparent)]
    Database(#[from] DbError),

    #[error("could not read or write the attached log at {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },

    /// The attribute refers to a log the store no longer holds.
    #[error("the attached log at {} is missing", path.display())]
    MissingLog { id: LogAttachmentId, path: PathBuf },

    #[error("the attached log {id} is not UTF-8")]
    NotUtf8 {
        id: LogAttachmentId,
        #[source]
        source: FromUtf8Error,
    },

    /// The recording carries no attachment under this id.
    #[error("the recording has no log attachment {id}")]
    UnknownAttachment { id: LogAttachmentId },
}

/// Reading the logs stored with the recordings of a history database.
///
/// Implemented for every [`ReadOnlyHistoryDatabase`], so a read-only session
/// reads the logs of the recordings it lists.
pub trait ReadOnlyLogAttachments: ReadOnlyHistoryDatabase {
    /// Read an attachment back, checking the log against the hash it was
    /// stored under.
    fn load_attached_log(
        &self,
        db_ref: &DatabaseRef,
        id: LogAttachmentId,
    ) -> Result<AttachedLog, LogAttachmentError> {
        let entry = self
            .log_attachment(db_ref, id)?
            .ok_or(LogAttachmentError::UnknownAttachment { id })?;
        load_attached_log_entry(self, db_ref, id, &entry.attachment, &mut None)
    }

    fn load_attached_logs(&self, db_ref: &DatabaseRef) -> Result<Vec<LoadedAttachedLog>, DbError> {
        let entries = self.log_attachments(db_ref)?;
        let mut fallback_year_reference = None;
        Ok(entries
            .into_iter()
            .map(|entry| {
                let log = match &entry.attachment {
                    Ok(attachment) => load_attached_log_entry(
                        self,
                        db_ref,
                        entry.id,
                        attachment,
                        &mut fallback_year_reference,
                    ),
                    Err(source) => Err(LogAttachmentError::Database(
                        DbError::UnreadableLogAttachment {
                            recording: db_ref.clone(),
                            id: entry.id,
                            source: Arc::clone(source),
                        },
                    )),
                };
                LoadedAttachedLog { entry, log }
            })
            .collect())
    }
}

impl<T: ReadOnlyHistoryDatabase + ?Sized> ReadOnlyLogAttachments for T {}

/// Storing and removing the logs of a history database's recordings.
///
/// Implemented for every [`HistoryDatabase`]. The database holds the
/// attributes, and these operations pair each one with its compressed log.
pub trait LogAttachments: HistoryDatabase {
    /// Store `log` with a recording and return the attachment it was stored
    /// as.
    ///
    /// A failure to write the attribute removes the log again: an attachment
    /// the database does not name is one nothing could delete later.
    fn attach_log(
        &mut self,
        db_ref: &DatabaseRef,
        log: &LogToAttach<'_>,
    ) -> Result<LogAttachmentEntry, LogAttachmentError> {
        let directory = log_attachment::logs_directory_for_database(self.path());
        let id = LogAttachmentId::new_random();
        let path = id.file_path(&directory);
        write_compressed_log(&path, log.text.as_bytes()).map_err(|source| {
            LogAttachmentError::Io {
                path: path.clone(),
                source,
            }
        })?;

        let attachment = LogAttachment {
            name: log.name.to_owned(),
            content_hash: LogContentHash::of_log_bytes(log.text.as_bytes()),
            settings: log.settings.clone(),
        };
        if let Err(err) = self.write_log_attachment_attribute(db_ref, id, &attachment) {
            log_attachment::delete_files(&directory, &[id]);
            return Err(err.into());
        }

        log::info!(
            "Attached the log {:?} to the recording {:?} as {id}",
            log.name,
            db_ref.group_name
        );
        Ok(LogAttachmentEntry { id, attachment })
    }

    /// Remove one attachment: its attribute, and the log stored with it.
    ///
    /// Removing an attachment missing from the recording succeeds.
    fn detach_log(
        &mut self,
        db_ref: &DatabaseRef,
        id: LogAttachmentId,
    ) -> Result<(), LogAttachmentError> {
        let directory = log_attachment::logs_directory_for_database(self.path());
        self.delete_log_attachment_attribute(db_ref, id)?;
        log_attachment::delete_files(&directory, &[id]);
        log::info!(
            "Removed the log attachment {id} from the recording {:?}",
            db_ref.group_name
        );
        Ok(())
    }

    fn set_attached_log_settings(
        &mut self,
        db_ref: &DatabaseRef,
        id: LogAttachmentId,
        settings: StoredLogSettings,
    ) -> Result<(), LogAttachmentError> {
        update_attached_log(self, db_ref, id, |attachment| {
            attachment.settings = settings;
        })
    }

    fn set_attached_log_filters(
        &mut self,
        db_ref: &DatabaseRef,
        id: LogAttachmentId,
        filters: StoredLogFilterStack,
    ) -> Result<(), LogAttachmentError> {
        update_attached_log(self, db_ref, id, |attachment| {
            attachment.settings.filters = filters;
        })
    }

    fn set_attached_log_year_resolution(
        &mut self,
        db_ref: &DatabaseRef,
        id: LogAttachmentId,
        year_resolution: StoredYearResolution,
    ) -> Result<(), LogAttachmentError> {
        update_attached_log(self, db_ref, id, |attachment| {
            attachment.settings.year_resolution = year_resolution;
        })
    }
}

impl<T: HistoryDatabase + ?Sized> LogAttachments for T {}

fn load_attached_log_entry<T: ReadOnlyHistoryDatabase + ?Sized>(
    db: &T,
    db_ref: &DatabaseRef,
    id: LogAttachmentId,
    attachment: &LogAttachment,
    fallback_year_reference: &mut Option<Timestamp>,
) -> Result<AttachedLog, LogAttachmentError> {
    let path = id.file_path(&log_attachment::logs_directory_for_database(db.path()));
    let bytes = read_compressed_log(&path).map_err(|source| match source.kind() {
        io::ErrorKind::NotFound => LogAttachmentError::MissingLog {
            id,
            path: path.clone(),
        },
        _ => LogAttachmentError::Io {
            path: path.clone(),
            source,
        },
    })?;

    let found = LogContentHash::of_log_bytes(&bytes);
    if found != attachment.content_hash {
        return Err(LogAttachmentError::ContentHashMismatch {
            id,
            expected: attachment.content_hash,
            found,
        });
    }

    let parse_year_reference = match attachment.settings.year_reference {
        Some(reference) => reference,
        None => match *fallback_year_reference {
            Some(reference) => reference,
            None => {
                let meta = db
                    .recording_meta(db_ref)?
                    .ok_or_else(|| DbError::Backend(format!("Recording {db_ref} is missing")))?;
                let reference = Timestamp::from_microsecond(meta.stored_end_us())
                    .unwrap_or(Timestamp::UNIX_EPOCH);
                *fallback_year_reference = Some(reference);
                reference
            }
        },
    };
    Ok(AttachedLog {
        name: attachment.name.clone(),
        text: String::from_utf8(bytes)
            .map_err(|source| LogAttachmentError::NotUtf8 { id, source })?,
        settings: attachment.settings.clone(),
        parse_year_reference,
    })
}

fn update_attached_log<T: HistoryDatabase + ?Sized>(
    db: &mut T,
    db_ref: &DatabaseRef,
    id: LogAttachmentId,
    update: impl FnOnce(&mut LogAttachment),
) -> Result<(), LogAttachmentError> {
    let mut updated = db
        .log_attachment(db_ref, id)?
        .ok_or(LogAttachmentError::UnknownAttachment { id })?
        .attachment;
    update(&mut updated);
    db.write_log_attachment_attribute(db_ref, id, &updated)?;
    Ok(())
}

/// Compress `bytes` into `path`, creating the logs directory on the first
/// attachment.
fn write_compressed_log(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    fs::write(path, zstd::encode_all(bytes, COMPRESSION_LEVEL)?)
}

fn read_compressed_log(path: &Path) -> io::Result<Vec<u8>> {
    zstd::decode_all(fs::read(path)?.as_slice())
}

/// zstd's default level.
const COMPRESSION_LEVEL: i32 = 3;
