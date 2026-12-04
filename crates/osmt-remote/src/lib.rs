// SPDX-License-Identifier: GPL-3.0-or-later

//! Remote control for Open Soundcheck MT (FR-17, SPEC "Remote control").
//!
//! - [`RemoteCommand`]: what a remote can ask for (transport, markers,
//!   record, splice, a confirmed stop), delivered as a [`RemoteRequest`].
//! - [`StatusBoard`]: the [`RemoteStatus`] the app publishes for remotes.
//! - [`OscServer`]: OSC over UDP, on its own thread.
//!
//! The app connects this to its controller, so remote commands follow the
//! same rules as its own buttons. No audio or GUI dependencies; nothing here
//! runs in the audio callback (NFR-01).

mod command;
mod error;
pub mod osc;
mod status;

pub use command::{RemoteCommand, RemoteRequest, RemoteSource};
pub use error::{RemoteError, Result};
pub use osc::{OscConfig, OscServer, WakeFn, DEFAULT_OSC_PORT};
pub use status::{MarkerStatus, RemoteStatus, StatusBoard, TransportMode};
