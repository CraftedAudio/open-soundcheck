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
}

impl From<cpal::Error> for EngineError {
    fn from(e: cpal::Error) -> Self {
        EngineError::Backend(e.to_string())
    }
}

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, EngineError>;
