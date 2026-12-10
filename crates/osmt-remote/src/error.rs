// SPDX-License-Identifier: GPL-3.0-or-later

use std::net::SocketAddr;

/// Errors starting a remote server.
#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    /// The port could not be opened, e.g. another program uses it.
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        /// The address that was asked for.
        addr: SocketAddr,
        /// The OS error.
        source: std::io::Error,
    },
    /// The web remote's PIN is not 4 digits.
    #[error("the remote PIN must be 4 digits")]
    InvalidPin,
    /// The share code is not 6 characters from the share alphabet.
    #[error("the share code must be 6 letters and digits")]
    InvalidShareCode,
    /// Another socket or thread error.
    #[error("remote server: {0}")]
    Io(#[from] std::io::Error),
}

/// Result type of this crate.
pub type Result<T> = std::result::Result<T, RemoteError>;
