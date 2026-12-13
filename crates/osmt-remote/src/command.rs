// SPDX-License-Identifier: GPL-3.0-or-later

//! What a remote can ask for (FR-17, SPEC "Remote control").

use std::fmt;
use std::net::SocketAddr;

/// A transport or marker command from a remote. The app runs it through the
/// same controller methods as its own buttons and hotkeys.
#[derive(Debug, Clone, PartialEq)]
pub enum RemoteCommand {
    /// Start playback.
    Play,
    /// Pause playback.
    Pause,
    /// Play if paused, pause if playing.
    TogglePlay,
    /// Move the playhead to the start.
    GoToStart,
    /// Move the playhead to the previous marker.
    PrevMarker,
    /// Move the playhead to the next marker.
    NextMarker,
    /// Loop on/off: the selection, else the section around the playhead.
    ToggleLoop,
    /// Add a marker at the playhead or record position, with an optional
    /// name (trimmed, never empty).
    AddMarker(Option<String>),
    /// Start recording.
    Record,
    /// Splice: start a new take gaplessly while recording.
    Splice,
    /// Stop recording. Only produced after the record-safe confirmation
    /// (OSC argument `1`, or the phone's 1 s hold).
    StopRecording,
    /// Switch auto-markers on (`true`) or off (FR-27).
    AutoMarkers(bool),
    /// Go: start the next setlist song with a marker now (FR-31, FR-29).
    /// Refused when not recording or at the end of the setlist; a second
    /// Go within 2 s is ignored.
    Go,
    /// Choose the next song by its setlist number (1-based), or `None` for
    /// the song after the last one started (FR-29).
    NextSong(Option<u32>),
    /// One tap of tap tempo, timed when it arrives (OSC; FR-30).
    Tap,
    /// A BPM tapped and timed on the phone (FR-30): only the result is
    /// sent, so network delay does not change it.
    TappedBpm(f64),
    /// Switch the click on (`true`) or off (FR-30).
    Click(bool),
    /// Set the click tempo in BPM (FR-30): it takes over at the next beat.
    ClickTempo(f64),
    /// Set the current section's tempo in BPM (FR-30, v0.5): written to the
    /// latest marker at or before the playhead or record position.
    SectionTempo(f64),
    /// Rename a marker (FR-10), also while recording. Phone only.
    RenameMarker {
        /// Marker ID (from the status).
        id: u32,
        /// New name (trimmed, never empty).
        name: String,
    },
    /// Delete a marker (FR-10), also while recording. Phone only, after
    /// the page's confirmation.
    DeleteMarker(u32),
    /// Move the playhead to a marker (not while recording). Phone only,
    /// from its marker list.
    GoToMarker(u32),
    /// Run Preflight (FR-45, v0.8). Phone only; refused while recording.
    Preflight,
    /// Skip today's schedule (FR-46, v0.8): disarms, or cancels the
    /// schedule's stop; never stops a recording. OSC needs the int `1`.
    ScheduleSkip,
}

/// Where a remote command came from, for the app's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteSource {
    /// An OSC message from this address.
    Osc(SocketAddr),
    /// The phone web page at this address.
    Web(SocketAddr),
}

impl fmt::Display for RemoteSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteSource::Osc(a) => write!(f, "OSC {a}"),
            RemoteSource::Web(a) => write!(f, "phone {}", a.ip()),
        }
    }
}

/// A command and its sender, as delivered to the app.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRequest {
    /// What to do.
    pub command: RemoteCommand,
    /// Who asked.
    pub from: RemoteSource,
}
