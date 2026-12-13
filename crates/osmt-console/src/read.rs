// SPDX-License-Identifier: GPL-3.0-or-later

//! Reading channel names from a console (FR-28).

use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

use osmt_core::{ConsoleKind, ConsoleSettings};

use crate::{allen_heath, osc, yamaha, ConsoleChannel, ConsoleError};

/// How long to wait for each reply by default.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(1500);

/// What was read from a console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleRead {
    /// Model as the console reports it (e.g. `X32`, `TF5`), if it does.
    pub model: Option<String>,
    /// Input channels 1…n in order.
    pub channels: Vec<ConsoleChannel>,
}

/// Resolves `address` (`host`, `host:port` or `[v6]:port`) with the kind's
/// default port.
pub fn resolve_address(kind: ConsoleKind, address: &str) -> Result<SocketAddr, ConsoleError> {
    let address = address.trim();
    if address.is_empty() {
        return Err(ConsoleError::Address(String::new()));
    }
    if let Ok(a) = address.parse::<SocketAddr>() {
        return Ok(a);
    }
    let resolved = if address.contains(':') && !address.contains("::") {
        address.to_socket_addrs()
    } else {
        (address.trim_matches(['[', ']']), kind.default_port()).to_socket_addrs()
    };
    resolved
        .ok()
        .and_then(|mut it| it.next())
        .ok_or_else(|| ConsoleError::Address(address.to_owned()))
}

/// Reads every input channel's name and color from the console at `address`
/// (an Allen & Heath console on its default MIDI channel; see
/// [`read_console`]). Blocking: run it on a background thread. `timeout`
/// is the wait for each reply. `progress(done, total)` is called as
/// channels arrive; returning `false` cancels the read. Only the queries on
/// the console's fixed list are sent.
pub fn read_channels(
    kind: ConsoleKind,
    address: &str,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleRead, ConsoleError> {
    read_console(&ConsoleSettings::new(kind, address), timeout, progress)
}

/// Preflight's console check (FR-45): reads the show's console's channel
/// names (the same read-only queries as the name import) and compares them
/// with the tracks' names, each on its console channel. `None` when the
/// show has no console. Blocking; `cancel` stops the read.
pub fn preflight_console(
    show: &osmt_core::ShowConfig,
    timeout: Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> Option<osmt_core::Check> {
    let console = show.console.as_ref()?;
    let label = console.kind.label();
    let read = read_console(console, timeout, &mut |_, _| {
        !cancel.load(std::sync::atomic::Ordering::Relaxed)
    });
    let names: Vec<(u32, String)> = match &read {
        Ok(r) => r
            .channels
            .iter()
            .map(|c| (c.channel, c.name.clone()))
            .collect(),
        Err(_) => Vec::new(),
    };
    Some(osmt_core::preflight::check_console(
        show,
        label,
        read.as_ref()
            .map(|_| names.as_slice())
            .map_err(|e| format!("{e} ({})", console.address.trim())),
    ))
}

/// [`read_channels`] for the console in `console`: its kind, address and
/// (Allen & Heath) base MIDI channel.
pub fn read_console(
    console: &ConsoleSettings,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleRead, ConsoleError> {
    let kind = console.kind;
    let addr = resolve_address(kind, &console.address)?;
    tracing::info!("reading channel names from {} at {addr}", kind.label());
    match kind {
        ConsoleKind::X32 => osc::read_x32(addr, timeout, progress),
        ConsoleKind::Wing => osc::read_wing(addr, timeout, progress),
        ConsoleKind::Yamaha => yamaha::read_yamaha(addr, timeout, progress),
        ConsoleKind::DLive | ConsoleKind::Avantis => {
            allen_heath::read_allen_heath(kind, console.midi_channel(), addr, timeout, progress)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_get_the_default_port() {
        let a = resolve_address(ConsoleKind::X32, " 192.168.1.50 ").ok();
        assert_eq!(a, "192.168.1.50:10023".parse().ok());
        let a = resolve_address(ConsoleKind::Yamaha, "10.0.0.2:5000").ok();
        assert_eq!(a, "10.0.0.2:5000".parse().ok());
        let a = resolve_address(ConsoleKind::Wing, "::1").ok();
        assert_eq!(a, "[::1]:2223".parse().ok());
        let a = resolve_address(ConsoleKind::DLive, "10.0.0.9").ok();
        assert_eq!(a, "10.0.0.9:51325".parse().ok());
        assert!(resolve_address(ConsoleKind::Wing, "").is_err());
        assert!(resolve_address(ConsoleKind::Wing, "1.2.3.4:notaport").is_err());
    }
}
