// SPDX-License-Identifier: GPL-3.0-or-later

//! Behringer X32/M32 and Wing over OSC (UDP) (FR-28).
//!
//! A query is the parameter's address with no arguments; the console
//! answers with the same address and the value. Addresses checked against
//! Patrick-Gilles Maillot's *Unofficial X32/M32 OSC Remote Protocol* and
//! *WING Remote Protocols* (docs/decisions.md).
//!
//! - X32: `/info` → `,ssss` (version, server name, model, firmware);
//!   `/ch/01…32/config/name` → `,s` (12 characters max);
//!   `/ch/01…32/config/color` → `,i` 0–15.
//! - Wing: `/ch/1…40/name` → `,s` (16 characters max);
//!   `/ch/1…40/col` → `,sfi` (text, raw, value 0–15 from firmware 3.1).

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use rosc::{OscMessage, OscPacket, OscType};

use crate::colors::{wing_color, x32_color};
use crate::read::ConsoleRead;
use crate::{ConsoleChannel, ConsoleError};

/// Input channels on an X32/M32.
pub const X32_CHANNELS: u32 = 32;
/// Input channels on a Wing.
pub const WING_CHANNELS: u32 = 40;

/// Scenes on an X32/M32 are numbered 0–99.
pub const X32_SCENES: u32 = 100;

/// Every message the X32/M32 client can send: queries and the change
/// subscription only (FR-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X32Query {
    /// `/info`: model and firmware.
    Info,
    /// `/ch/NN/config/name` for channel 1–32.
    ChannelName(u32),
    /// `/ch/NN/config/color` for channel 1–32.
    ChannelColor(u32),
    /// `/xremote`: send me changes for 10 s (renewed; scene recalls).
    XRemote,
    /// `/-show/showfile/scene/NNN/name` for scene 0–99.
    SceneName(u32),
}

impl X32Query {
    /// The OSC address.
    pub fn address(self) -> String {
        match self {
            X32Query::Info => "/info".to_owned(),
            X32Query::ChannelName(n) => format!("/ch/{n:02}/config/name"),
            X32Query::ChannelColor(n) => format!("/ch/{n:02}/config/color"),
            X32Query::XRemote => "/xremote".to_owned(),
            X32Query::SceneName(n) => format!("/-show/showfile/scene/{n:03}/name"),
        }
    }

    /// Every query on the list (for checks that nothing else is sent).
    pub fn all() -> Vec<X32Query> {
        let mut v = vec![X32Query::Info, X32Query::XRemote];
        for n in 1..=X32_CHANNELS {
            v.push(X32Query::ChannelName(n));
            v.push(X32Query::ChannelColor(n));
        }
        v.extend((0..X32_SCENES).map(X32Query::SceneName));
        v
    }
}

/// Every message the Wing client can send: queries and the change
/// subscription only (FR-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WingQuery {
    /// `/ch/N/name` for channel 1–40.
    ChannelName(u32),
    /// `/ch/N/col` for channel 1–40.
    ChannelColor(u32),
    /// `/*s`: send me changes as OSC (renewed; scene recalls).
    Subscribe,
    /// `/$ctl/lib/$actidx`: number of the loaded scene (0: none).
    ActiveScene,
    /// `/$ctl/lib/$active`: name of the loaded scene, e.g. `I:SHOW2/scene_1.snap`.
    ActiveSceneName,
}

impl WingQuery {
    /// The OSC address.
    pub fn address(self) -> String {
        match self {
            WingQuery::ChannelName(n) => format!("/ch/{n}/name"),
            WingQuery::ChannelColor(n) => format!("/ch/{n}/col"),
            WingQuery::Subscribe => "/*s".to_owned(),
            WingQuery::ActiveScene => "/$ctl/lib/$actidx".to_owned(),
            WingQuery::ActiveSceneName => "/$ctl/lib/$active".to_owned(),
        }
    }

    /// Every query on the list (for checks that nothing else is sent).
    pub fn all() -> Vec<WingQuery> {
        let mut v = vec![
            WingQuery::Subscribe,
            WingQuery::ActiveScene,
            WingQuery::ActiveSceneName,
        ];
        v.extend(
            (1..=WING_CHANNELS)
                .flat_map(|n| [WingQuery::ChannelName(n), WingQuery::ChannelColor(n)]),
        );
        v
    }
}

/// A UDP link to one console. Only [`OscLink::ask`] sends, and it only
/// sends an address with no arguments.
struct OscLink {
    sock: UdpSocket,
    peer: SocketAddr,
    timeout: Duration,
    buf: Vec<u8>,
}

/// A UDP socket connected to `peer` (only its datagrams are received).
pub(crate) fn udp_to(peer: SocketAddr) -> Result<UdpSocket, ConsoleError> {
    let bind: SocketAddr = if peer.is_ipv4() {
        SocketAddr::from(([0, 0, 0, 0], 0))
    } else {
        SocketAddr::from(([0u16; 8], 0))
    };
    let sock = UdpSocket::bind(bind)?;
    sock.connect(peer)?;
    Ok(sock)
}

/// An OSC message with `address` and no arguments (a query).
pub(crate) fn query_bytes(address: &str) -> Result<Vec<u8>, ConsoleError> {
    let packet = OscPacket::Message(OscMessage {
        addr: address.to_owned(),
        args: Vec::new(),
    });
    rosc::encoder::encode(&packet)
        .map_err(|e| ConsoleError::Protocol(format!("cannot encode {address}: {e}")))
}

/// Every message in `packet` (bundles flattened).
pub(crate) fn messages(packet: OscPacket, out: &mut Vec<OscMessage>) {
    match packet {
        OscPacket::Message(m) => out.push(m),
        OscPacket::Bundle(b) => {
            for p in b.content {
                messages(p, out);
            }
        }
    }
}

impl OscLink {
    fn open(peer: SocketAddr, timeout: Duration) -> Result<Self, ConsoleError> {
        let sock = udp_to(peer)?;
        Ok(OscLink {
            sock,
            peer,
            timeout,
            buf: vec![0; 65_536],
        })
    }

    /// Sends the query `address` (no arguments) and returns the arguments of
    /// the reply with the same address; asks twice before giving up.
    fn ask(&mut self, address: &str) -> Result<Option<Vec<OscType>>, ConsoleError> {
        let bytes = query_bytes(address)?;
        for _ in 0..2 {
            self.sock.send(&bytes)?;
            if let Some(args) = self.wait_for(address)? {
                return Ok(Some(args));
            }
        }
        Ok(None)
    }

    fn wait_for(&mut self, address: &str) -> Result<Option<Vec<OscType>>, ConsoleError> {
        let deadline = Instant::now() + self.timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.sock.set_read_timeout(Some(left))?;
            let n = match self.sock.recv(&mut self.buf) {
                Ok(n) => n,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Ok(None)
                }
                // Windows reports an ICMP "port unreachable" this way: nothing
                // is listening at the address.
                Err(e) if e.kind() == ErrorKind::ConnectionReset => {
                    std::thread::sleep(left.min(Duration::from_millis(50)));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let Ok((_, packet)) = rosc::decoder::decode_udp(&self.buf[..n]) else {
                continue;
            };
            if let Some(args) = find_reply(packet, address) {
                return Ok(Some(args));
            }
        }
    }

    fn no_reply(&self) -> ConsoleError {
        ConsoleError::NoReply(self.peer.to_string())
    }
}

/// The arguments of the message with `address` in `packet` (bundles searched).
fn find_reply(packet: OscPacket, address: &str) -> Option<Vec<OscType>> {
    match packet {
        OscPacket::Message(m) if m.addr == address => Some(m.args),
        OscPacket::Message(_) => None,
        OscPacket::Bundle(b) => b.content.into_iter().find_map(|p| find_reply(p, address)),
    }
}

pub(crate) fn string_arg(args: &[OscType]) -> Option<String> {
    args.iter().find_map(|a| match a {
        OscType::String(s) => Some(s.trim().to_owned()),
        _ => None,
    })
}

pub(crate) fn int_arg(args: &[OscType]) -> Option<i32> {
    // Wing sends `,sfi` (text, raw, value): the int is the value.
    if let Some(i) = args.iter().find_map(|a| match a {
        OscType::Int(i) => Some(*i),
        _ => None,
    }) {
        return Some(i);
    }
    string_arg(args).and_then(|s| s.parse().ok())
}

/// Reads an X32/M32 (see the module docs).
pub(crate) fn read_x32(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleRead, ConsoleError> {
    let mut link = OscLink::open(addr, timeout)?;
    let info = link
        .ask(&X32Query::Info.address())?
        .ok_or_else(|| link.no_reply())?;
    let model = match info.as_slice() {
        [_, _, OscType::String(m), ..] => Some(m.trim().to_owned()),
        _ => None,
    };
    let total = X32_CHANNELS as usize;
    let mut channels = Vec::with_capacity(total);
    for n in 1..=X32_CHANNELS {
        if !progress(channels.len(), total) {
            return Err(ConsoleError::Cancelled);
        }
        let name = link
            .ask(&X32Query::ChannelName(n).address())?
            .ok_or_else(|| link.no_reply())?;
        let color = link
            .ask(&X32Query::ChannelColor(n).address())?
            .ok_or_else(|| link.no_reply())?;
        channels.push(ConsoleChannel {
            channel: n,
            name: string_arg(&name).unwrap_or_default(),
            color: int_arg(&color).and_then(x32_color),
        });
    }
    progress(total, total);
    Ok(ConsoleRead { model, channels })
}

/// Reads a Wing (see the module docs).
pub(crate) fn read_wing(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleRead, ConsoleError> {
    let mut link = OscLink::open(addr, timeout)?;
    let total = WING_CHANNELS as usize;
    let mut channels = Vec::with_capacity(total);
    for n in 1..=WING_CHANNELS {
        if !progress(channels.len(), total) {
            return Err(ConsoleError::Cancelled);
        }
        let name = link
            .ask(&WingQuery::ChannelName(n).address())?
            .ok_or_else(|| link.no_reply())?;
        let color = link
            .ask(&WingQuery::ChannelColor(n).address())?
            .ok_or_else(|| link.no_reply())?;
        channels.push(ConsoleChannel {
            channel: n,
            name: string_arg(&name).unwrap_or_default(),
            color: int_arg(&color).and_then(wing_color),
        });
    }
    progress(total, total);
    Ok(ConsoleRead {
        model: Some("Wing".to_owned()),
        channels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_addresses() {
        assert_eq!(X32Query::ChannelName(1).address(), "/ch/01/config/name");
        assert_eq!(X32Query::ChannelColor(32).address(), "/ch/32/config/color");
        assert_eq!(WingQuery::ChannelName(40).address(), "/ch/40/name");
        assert_eq!(WingQuery::ChannelColor(1).address(), "/ch/1/col");
        assert_eq!(
            X32Query::SceneName(7).address(),
            "/-show/showfile/scene/007/name"
        );
        assert_eq!(X32Query::all().len(), 166);
        assert_eq!(WingQuery::all().len(), 83);
    }

    #[test]
    fn wing_color_reply_uses_the_int_value() {
        let args = vec![
            OscType::String("9".into()),
            OscType::Float(0.7),
            OscType::Int(9),
        ];
        assert_eq!(int_arg(&args), Some(9));
        assert_eq!(int_arg(&[OscType::String(" 4 ".into())]), Some(4));
        assert_eq!(int_arg(&[]), None);
    }
}
