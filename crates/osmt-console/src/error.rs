// SPDX-License-Identifier: GPL-3.0-or-later

//! Errors from reading a console.

/// Errors from reading channel names from a console.
#[derive(Debug, thiserror::Error)]
pub enum ConsoleError {
    /// The address could not be parsed or resolved.
    #[error("invalid console address \"{0}\"")]
    Address(String),

    /// A network error.
    #[error("{0}")]
    Io(#[from] std::io::Error),

    /// The console did not answer in time.
    #[error("no reply from the console at {0} (check the address, the network and the console's remote settings)")]
    NoReply(String),

    /// The console answered something the client does not understand.
    #[error("unexpected reply from the console: {0}")]
    Protocol(String),

    /// The console does not support this read (FR-41: no mix grab from
    /// Allen & Heath consoles).
    #[error("{0}")]
    NotSupported(String),

    /// The read was cancelled.
    #[error("cancelled")]
    Cancelled,
}
