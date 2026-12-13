// SPDX-License-Identifier: GPL-3.0-or-later

//! Remote control for Open Soundcheck MT (FR-17, SPEC "Remote control").
//!
//! - [`RemoteCommand`]: what a remote can ask for (transport, markers,
//!   record, splice, a confirmed stop), delivered as a [`RemoteRequest`].
//! - [`StatusBoard`]: the [`RemoteStatus`] the app publishes for remotes.
//! - [`OscServer`]: OSC over UDP, on its own thread.
//! - [`WebServer`]: the phone page and its JSON API over HTTP, with a PIN.
//! - [`clock`]: the Big clock's lines and the phone's read-only Clock page (FR-47).
//! - [`share`]: the download-only Files page for bounces and reports (FR-43).
//! - [`phone`]: this computer's addresses, the phone link and its QR code.
//! - [`midi`]: MIDI program-change input for markers (FR-36), read-only.
//!
//! The app connects this to its controller, so remote commands follow the
//! same rules as its own buttons. No audio or GUI dependencies; nothing here
//! runs in the audio callback (NFR-01).

pub mod clock;
mod command;
mod error;
mod lockout;
pub mod midi;
pub mod osc;
pub mod phone;
pub mod share;
mod status;
pub mod web;

pub use clock::ClockStatus;
pub use command::{RemoteCommand, RemoteRequest, RemoteSource};
pub use error::{RemoteError, Result};
pub use midi::{
    program_marker_name, MidiAction, MidiConfig, MidiError, MidiEvent, MidiListener, MidiParser,
    MidiSource, MidirSource, ProgramChange, SimMidi,
};
pub use osc::{OscConfig, OscServer, WakeFn, DEFAULT_OSC_PORT};
pub use phone::{lan_addresses, phone_address, phone_url, QrMatrix};
pub use share::{
    files_url, generate_share_code, valid_share_code, ShareBoard, ShareDownload, ShareGroup,
    ShareKind, ShareList, SharedFile,
};
pub use status::{
    BackupStatus, MarkerStatus, PreflightState, PreflightStatus, RemoteMessage, RemoteStatus,
    ScheduleStatus, SetlistStatus, StatusBoard, TransportMode,
};
pub use web::{generate_pin, valid_pin, WebConfig, WebServer, DEFAULT_WEB_PORT};
