// SPDX-License-Identifier: GPL-3.0-or-later

//! Error type for WAV writing and reading.

use std::path::PathBuf;

/// Errors returned by [`crate::WavWriter`] and [`crate::WavReader`].
#[derive(Debug, thiserror::Error)]
pub enum WavError {
    /// An I/O error from the underlying file or sink.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The target file already exists. The writer never opens an existing
    /// WAV for writing (CLAUDE.md "Never lose or overwrite audio").
    #[error("refusing to overwrite existing file: {0}")]
    AlreadyExists(PathBuf),

    /// The writer was configured with invalid parameters.
    #[error("invalid writer configuration: {0}")]
    InvalidSpec(&'static str),

    /// A marker position does not fit in a `cue ` chunk (32-bit sample offset).
    #[error("marker position {0} does not fit in a 32-bit cue sample offset")]
    MarkerOutOfRange(u64),

    /// The file is not a RIFF/RF64 WAVE file, or its structure is broken.
    #[error("not a valid WAV file: {0}")]
    Malformed(&'static str),

    /// The file is a valid WAV file but uses a format this crate does not read
    /// (only mono 24-bit PCM and mono 32-bit float are supported).
    #[error("unsupported WAV format: {0}")]
    Unsupported(String),
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, WavError>;
