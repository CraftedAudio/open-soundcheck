// SPDX-License-Identifier: GPL-3.0-or-later

//! The status a remote sees (FR-17): the app writes it, the servers read it.

use std::sync::{Arc, PoisonError, RwLock};

use serde::Serialize;

use crate::clock::ClockStatus;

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

/// The backup copy's state (FR-32).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupStatus {
    /// No backup (switched off, or not recording).
    #[default]
    Off,
    /// The backup keeps up.
    Ok,
    /// The backup drive is falling behind.
    Behind,
    /// The backup stopped for the rest of this recording; the main
    /// recording carries on.
    Stopped,
}

impl BackupStatus {
    /// Lowercase name, as sent over OSC and JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            BackupStatus::Off => "off",
            BackupStatus::Ok => "ok",
            BackupStatus::Behind => "behind",
            BackupStatus::Stopped => "stopped",
        }
    }
}

/// A marker as a remote sees it.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct MarkerStatus {
    /// Marker ID, for renaming and deleting it (FR-10).
    pub id: u32,
    /// Marker name.
    pub name: String,
    /// Position on the timeline, in seconds.
    pub time: f64,
    /// Tempo of the section starting here (FR-30), if set.
    pub bpm: Option<f64>,
    /// Its time signature, with `bpm`.
    pub time_sig: Option<[u8; 2]>,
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

/// The setlist as a remote sees it (FR-29, FR-30).
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct SetlistStatus {
    /// Song names in setlist order (setlist number = index + 1); empty
    /// without a setlist.
    pub songs: Vec<String>,
    /// The song under way (the last song started), if any.
    pub current: Option<String>,
    /// The song the next song start takes, if any.
    pub next: Option<String>,
    /// Setlist number (1-based) of the next song.
    pub next_number: Option<u32>,
    /// Whether the next song was picked rather than following on.
    pub next_picked: bool,
    /// Whether the next song waits for Go (it does not start by itself
    /// from an auto-marker).
    pub waiting_for_go: bool,
    /// Time in the current song, in seconds.
    pub song_time: Option<f64>,
    /// The current song's target duration, in seconds.
    pub song_target: Option<f64>,
    /// Ahead (positive) or behind (negative) the set, in seconds.
    pub ahead: Option<f64>,
    /// The same as text, e.g. "1:20 behind"; empty when unknown.
    pub pacing: String,
    /// The current song's BPM (else the next song's, before the first song).
    pub bpm: Option<f64>,
    /// The last tapped BPM (tap tempo).
    pub tapped_bpm: Option<f64>,
    /// Whether the click is on (FR-30).
    pub click: bool,
    /// The click's tempo in BPM, once it has one.
    pub click_bpm: Option<f64>,
    /// Whether there is a click to switch on (its play track is set).
    pub click_available: bool,
}

/// Where Preflight stands (FR-45).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PreflightState {
    /// Not run since the app started, or cleared by Record.
    #[default]
    None,
    /// Running now.
    Running,
    /// Every check passed.
    Passed,
    /// No failure, some warnings.
    Warnings,
    /// A check failed (Record still works).
    Failed,
}

/// The latest Preflight as a remote sees it (FR-45).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct PreflightStatus {
    /// Not run, running, passed, warnings or failed.
    pub state: PreflightState,
    /// One line, e.g. `Failed: Main drive (and 1 warning)`; empty when
    /// not run.
    pub summary: String,
    /// When it ran (local time, `19:30`), empty when not run.
    pub at: String,
    /// The failed checks' names.
    pub failed: Vec<String>,
    /// The checks with a warning.
    pub warnings: Vec<String>,
}

/// The schedule as a remote sees it (FR-46).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ScheduleStatus {
    /// `off`, `waiting`, `armed`, `recording`, `done` or `skipped`.
    pub state: String,
    /// One line, e.g. `Armed: starts in 12:40`; empty without a schedule.
    pub line: String,
    /// What happens next: `arms`, `starts`, `starts at the latest` or
    /// `silence counts`; empty when nothing is due.
    pub next: String,
    /// When, local time `yyyy-mm-dd HH:MM`; empty when nothing is due.
    pub next_at: String,
    /// Whether Skip today would do something.
    pub can_skip: bool,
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
    /// The backup copy's state (FR-32).
    pub backup: BackupStatus,
    /// Recording time the backup drive holds, when the backup is on.
    pub backup_disk_time_left: Option<f64>,
    /// Dropped frames in this recording.
    pub dropouts: u64,
    /// Whether a loop is on.
    pub looping: bool,
    /// Whether auto-markers are on (FR-27).
    pub auto_markers: bool,
    /// Setlist and pacing (FR-29, FR-30).
    pub setlist: SetlistStatus,
    /// Name of the open show.
    pub show: String,
    /// Markers on the timeline, in time order.
    pub markers: Vec<MarkerStatus>,
    /// The marker that starts the current section (FR-30): the latest at
    /// or before the position.
    pub section: Option<MarkerStatus>,
    /// The marker placed last (highest ID), for the phone's Show page.
    pub last_marker: Option<MarkerStatus>,
    /// The latest note for remotes, while it is recent (the app clears it).
    pub message: Option<RemoteMessage>,
    /// The Big clock's lines (FR-47), also served alone to the Clock page.
    pub clock: ClockStatus,
    /// The latest Preflight (FR-45, v0.8).
    pub preflight: PreflightStatus,
    /// The schedule (FR-46, v0.8).
    pub schedule: ScheduleStatus,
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
