// SPDX-License-Identifier: GPL-3.0-or-later

//! Engine error type.

/// Errors from device discovery and streams.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// No host API with this name is compiled in.
    #[error("unknown audio host \"{0}\"")]
    UnknownHost(String),

    /// No device matched the name or index.
    #[error("no device \"{0}\" on host {1}")]
    UnknownDevice(String, String),

    /// The host has no usable input device.
    #[error("no input device on host {0}")]
    NoInputDevice(String),

    /// The device cannot run with the requested settings.
    #[error("unsupported configuration: {0}")]
    UnsupportedConfig(String),

    /// The operation needs a fake device in manual (stepped) mode.
    #[error("operation only available on a manually stepped fake device")]
    NotSteppable,

    /// An error from the audio backend (cpal).
    #[error("audio backend: {0}")]
    Backend(String),

    /// File-system error on a path.
    #[error("{0}: {1}")]
    Io(std::path::PathBuf, std::io::Error),

    /// Show/session model error (take allocation, saving the session).
    #[error(transparent)]
    Core(#[from] osmt_core::CoreError),

    /// WAV or peak file error.
    #[error(transparent)]
    Wav(#[from] osmt_wav::WavError),

    /// `record` while already recording.
    #[error("already recording")]
    AlreadyRecording,

    /// `stop` while not recording.
    #[error("not recording")]
    NotRecording,

    /// No track is armed and available on this device (FR-22).
    #[error("no armed track is available on this device")]
    NothingToRecord,

    /// No track of the session can play on this device (FR-22).
    #[error("no track of the session is available on this device's outputs")]
    NothingToPlay,

    /// No track has audio in the range to export (FR-16).
    #[error("nothing to export: no track has audio in the range")]
    NothingToExport,

    /// The export was cancelled.
    #[error("export cancelled")]
    ExportCancelled,

    /// Not enough free disk space for the export.
    #[error("not enough disk space: the export needs {:.1} GB, {:.1} GB free", *needed as f64 / 1e9, *free as f64 / 1e9)]
    NotEnoughSpace {
        /// Bytes the export needs.
        needed: u64,
        /// Bytes free.
        free: u64,
    },

    /// A media file could not be read or converted (FR-31).
    #[error("{0}")]
    Media(String),

    /// A media conversion was cancelled.
    #[error("conversion cancelled")]
    MediaCancelled,

    /// Nothing to bounce: no recording, no songs or sections, or an empty
    /// selection (FR-42).
    #[error("nothing to bounce: {0}")]
    NothingToBounce(String),
    /// The bounce was cancelled.
    #[error("bounce cancelled")]
    BounceCancelled,
    /// The report was cancelled.
    #[error("report cancelled")]
    ReportCancelled,
    /// Preflight was cancelled (FR-45): its test file is removed and no
    /// report is written.
    #[error("preflight cancelled")]
    PreflightCancelled,
    /// An encoder failed (FR-42).
    #[error("encoding {0}: {1}")]
    Encode(std::path::PathBuf, String),
    /// The disk writer thread is gone or did not answer.
    #[error("disk writer thread is not responding")]
    WriterGone,
}

impl From<cpal::Error> for EngineError {
    fn from(e: cpal::Error) -> Self {
        EngineError::Backend(e.to_string())
    }
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, EngineError>;
