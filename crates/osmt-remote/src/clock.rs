// SPDX-License-Identifier: GPL-3.0-or-later

//! The Big clock (FR-47, SPEC "Big clock"): its lines as the app's window
//! and the phone's read-only Clock page show them.
//!
//! The app fills a [`ClockStatus`] from the same controller state as the
//! transport; the web server serves it at `GET /api/clock` with the PIN or
//! the share code. The Clock page only reads it: it has no buttons and the
//! server takes no command from it.

use serde::Serialize;

use crate::status::TransportMode;

/// The Clock page (no PIN or code needed: it holds no show data).
pub const CLOCK_PAGE: &str = include_str!("clock.html");

/// The Big clock's lines, as text ready to show. Song, Set and Next are
/// only shown with a setlist ([`setlist`](Self::setlist)); the warning only
/// when one applies.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ClockStatus {
    /// Stopped (grey), playing (green) or recording (red, "REC").
    pub mode: TransportMode,
    /// The main time: the record position while recording (from the
    /// take's start, including the pre-roll), the playhead in playback,
    /// the last position when stopped, e.g. `0:12:34.5`.
    pub main: String,
    /// Time of day, 24-hour (`21:05:09`) or 12-hour (`9:05:09 PM`).
    pub time_of_day: String,
    /// Whether the show has a setlist (FR-29).
    pub setlist: bool,
    /// The current song, empty before the first song.
    pub song: String,
    /// Time in the song against its planned length, e.g. `3:12 / 4:00`.
    pub song_time: String,
    /// Whether the song is past its planned length (amber).
    pub song_over: bool,
    /// Ahead or behind for the set, e.g. `1:20 behind`; empty when unknown.
    pub set: String,
    /// Whether the set is behind.
    pub behind: bool,
    /// The next song and whether it waits for Go, e.g. `Encore (waits
    /// for Go)`; empty when there is none.
    pub next: String,
    /// The most serious warning that applies, if any.
    pub warning: Option<String>,
    /// The preflight line (v0.8, FR-45): shown in red while a check of the
    /// latest Preflight has failed, e.g. `Preflight failed: Main drive`.
    pub preflight: Option<String>,
    /// The schedule line (v0.8, FR-46), e.g. `Armed: starts in 12:40`.
    pub schedule: Option<String>,
}
