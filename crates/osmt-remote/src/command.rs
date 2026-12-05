// SPDX-License-Identifier: GPL-3.0-or-later

//! What a remote can ask for (FR-17, SPEC "Remote control").

use std::fmt;
use std::net::SocketAddr;

/// A transport or marker command from a remote. The app runs it through the
/// same controller methods as its own buttons and hotkeys.
#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRequest {
    /// What to do.
    pub command: RemoteCommand,
    /// Who asked.
    pub from: RemoteSource,
}
