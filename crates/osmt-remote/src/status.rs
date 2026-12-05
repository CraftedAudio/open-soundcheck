// SPDX-License-Identifier: GPL-3.0-or-later

//! The status a remote sees (FR-17): the app writes it, the servers read it.

use std::sync::{Arc, PoisonError, RwLock};

use serde::Serialize;

/// What the transport is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportMode {
    /// Neither playing nor recording.
    #[default]
    Stopped,
    /// Playing back.
    Playing,
    /// Recording.
    Recording,
}

impl TransportMode {
    /// Lowercase name, as sent over OSC and JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            TransportMode::Stopped => "stopped",
            TransportMode::Playing => "playing",
            TransportMode::Recording => "recording",
        }
    }
}

/// A marker as a remote sees it.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct MarkerStatus {
    /// Marker name.
    pub name: String,
    /// Position on the timeline, in seconds.
    pub time: f64,
}

/// A short note for every remote, e.g. why a command was refused. Remotes
/// show each `id` once, for a few seconds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct RemoteMessage {
    /// Goes up with every new message.
    pub id: u64,
    /// The text, e.g. "Record refused: arm at least one track."
    pub text: String,
}

/// Snapshot of the app's state for remotes.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct RemoteStatus {
    /// Stopped, playing or recording.
    pub mode: TransportMode,
    /// Playhead (or record) position on the timeline, in seconds.
    pub position: f64,
    /// Take being recorded or played, if any.
    pub take: Option<u32>,
    /// Time recorded since Record was pressed, while recording.
    pub recording_time: Option<f64>,
    /// Recording time the free disk space holds, if known.
    pub disk_time_left: Option<f64>,
    /// Dropped frames in this recording.
    pub dropouts: u64,
    /// Whether a loop is on.
    pub looping: bool,
    /// Whether auto-markers are on (FR-27).
    pub auto_markers: bool,
    /// Name of the open show.
    pub show: String,
    /// Markers on the timeline, in time order.
    pub markers: Vec<MarkerStatus>,
    /// The latest note for remotes, while it is recent (the app clears it).
    pub message: Option<RemoteMessage>,
}

/// Shared [`RemoteStatus`]: cheap to clone, safe to use from any thread
/// (never from the audio callback).
#[derive(Debug, Clone, Default)]
pub struct StatusBoard(Arc<RwLock<RemoteStatus>>);

impl StatusBoard {
    /// A board holding the default (stopped, empty) status.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the status.
    pub fn set(&self, status: RemoteStatus) {
        // A panic while holding the lock cannot leave a half-written
        // snapshot that matters: the next update replaces it.
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = status;
    }

    /// Changes the status in place.
    pub fn update(&self, f: impl FnOnce(&mut RemoteStatus)) {
        f(&mut self.0.write().unwrap_or_else(PoisonError::into_inner));
    }

    /// A copy of the current status.
    pub fn get(&self) -> RemoteStatus {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
