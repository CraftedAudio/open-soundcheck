// SPDX-License-Identifier: GPL-3.0-or-later

//! Error type for the show/session model.

use std::path::PathBuf;

/// Errors from loading, saving and editing show configs and sessions.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// File-system error on `path`.
    #[error("{path}: {source}")]
    Io {
        /// File or folder involved.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },

    /// The JSON could not be parsed or does not match the schema.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// The file's `format` field is not the expected one
    /// (e.g. a session opened as a show config).
    #[error("expected a \"{expected}\" file, found \"{found}\"")]
    WrongFormat {
        /// Expected `format` value.
        expected: &'static str,
        /// Found `format` value (empty if missing).
        found: String,
    },

    /// The file has no numeric `version` field.
    #[error("missing or invalid \"version\" field")]
    MissingVersion,

    /// The file's version is newer than this build understands, or unknown.
    #[error("unsupported version {found} (this build reads up to version {supported})")]
    UnsupportedVersion {
        /// Version in the file.
        found: u64,
        /// Newest version this build reads.
        supported: u32,
    },

    /// Track count outside 1..=256 (FR-19).
    #[error("track count {0} is outside 1..={max}", max = crate::MAX_TRACKS)]
    InvalidTrackCount(usize),

    /// Two tracks share an ID, or an ID is 0.
    #[error("invalid or duplicate track id {0}")]
    InvalidTrackId(u32),

    /// Channel numbers are 1-based (FR-20).
    #[error("track {track_id}: channel {channel} is invalid (channels start at 1)")]
    InvalidChannel {
        /// Track ID.
        track_id: u32,
        /// Rejected channel number.
        channel: u32,
    },

    /// Sample rate is 0.
    #[error("sample rate must be greater than 0")]
    InvalidSampleRate,

    /// A track color is not `#RRGGBB` (FR-25).
    #[error("invalid color \"{0}\" (expected #RRGGBB)")]
    InvalidColor(String),

    /// No track with this ID.
    #[error("no track with id {0}")]
    UnknownTrack(u32),

    /// No take with this number.
    #[error("no take {0}")]
    UnknownTake(u32),

    /// The track's channel is above the device's channel count, so it cannot
    /// be armed (FR-22).
    #[error(
        "track {track_id} is unavailable: channel {channel} > device channels {device_channels}"
    )]
    TrackUnavailable {
        /// Track ID.
        track_id: u32,
        /// Track's channel number.
        channel: u32,
        /// Device channel count.
        device_channels: u32,
    },

    /// A recording folder already holds a session.
    #[error("{0} already contains a session; open it instead")]
    SessionExists(PathBuf),

    /// The backup folder holds a different recording (FR-32): a backup is
    /// never written into it.
    #[error("{0} holds a different recording; choose another backup folder")]
    BackupMismatch(PathBuf),

    /// The backup copy would be the recording folder itself, or inside it.
    #[error("the backup folder {0} is the recording folder or inside it")]
    BackupInsideRecording(PathBuf),

    /// A take folder already exists in the backup copy (FR-32): it is never
    /// overwritten.
    #[error("{0} already exists in the backup copy")]
    BackupTakeExists(PathBuf),

    /// No free take number is left.
    #[error("no free take number")]
    TakeNumbersExhausted,

    /// The track is a play track, which is never armed or recorded (FR-31).
    #[error("track {0} is a play track: it is not recorded")]
    PlayTrack(u32),

    /// The track is a record track, which carries no segments (FR-31).
    #[error("track {0} is not a play track")]
    NotPlayTrack(u32),

    /// The play track is locked: its segments cannot be changed by hand (FR-31).
    #[error("the play track is locked; unlock it to change its segments")]
    TrackLocked(u32),

    /// No segment with this ID.
    #[error("no segment with id {0}")]
    UnknownSegment(u32),

    /// No free export folder name is left.
    #[error("no free export folder name")]
    ExportNamesExhausted,
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, CoreError>;

/// Attaches a path to an I/O error.
pub(crate) fn io_err(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> CoreError {
    let path = path.into();
    move |source| CoreError::Io { path, source }
}
