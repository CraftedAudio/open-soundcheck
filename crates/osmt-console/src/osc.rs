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
//!   `/ch/1…40/col` → `,sfi` (text, raw, value 1–12; 1 is the default).
//!   A strip with `/ch/N/clink` on shows its input source's name and
//!   color, so those come from `/io/in/G/K/name` and `/col` of its active
//!   input (`/ch/N/in/conn/…`, `/ch/N/in/set/altsrc`) (v0.7.2).
//!
//! Routing read (v0.9, X32/M32 firmware 4.0+, see `x32_routing`):
//! `/config/routing/routswitch`, `/config/routing/IN|PLAY|CARD/1-8`…`25-32`,
//! `/config/userrout/in|out/KK`, `/outputs/main|p16|aux/NN/src` and
//! `/ch/NN/config/source`, each → `,i`.
//!
//! Mix grab (FR-41, v0.6), sent once per channel when the user grabs:
//!
//! - X32: `/ch/NN/mix/fader` → `,f` 0.0–1.0 on the X32 fader law;
//!   `/ch/NN/mix/on` → `,i` (0 = muted); `/ch/NN/mix/pan` → `,f` 0.0–1.0.
//! - Wing: `/ch/N/fdr` → `,sff` (text, raw, dB; `-oo` / −144 = off);
//!   `/ch/N/mute` → `,sfi` (1 = muted); `/ch/N/pan` → `,sff` (−100…100).

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use rosc::{OscMessage, OscPacket, OscType};

use crate::colors::{wing_color, x32_color};
use crate::mix::{
    wing_fader_db, wing_pan, x32_fader_db, x32_pan, ChannelMix, ConsoleFader, ConsoleMixRead,
};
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
    /// `/ch/NN/mix/fader` for channel 1–32 (mix grab, FR-41).
    Fader(u32),
    /// `/ch/NN/mix/on` for channel 1–32 (mix grab, FR-41).
    On(u32),
    /// `/ch/NN/mix/pan` for channel 1–32 (mix grab, FR-41).
    Pan(u32),
    /// `/config/routing/routswitch`: 0 record, 1 playback (routing read,
    /// v0.9; firmware 4.0+).
    RoutingSwitch,
    /// `/config/routing/IN/1-8`…`25-32` for block 0–3: what feeds In 1–32.
    InputBlock(u32),
    /// `/config/routing/PLAY/1-8`…`25-32` for block 0–3: what feeds In
    /// 1–32 on playback.
    PlayBlock(u32),
    /// `/config/routing/CARD/1-8`…`25-32` for block 0–3: what the card
    /// outputs carry.
    CardBlock(u32),
    /// `/config/userrout/in/KK` for User In 1–32.
    UserIn(u32),
    /// `/config/userrout/out/KK` for User Out 1–48.
    UserOut(u32),
    /// `/outputs/main/NN/src` for Output 1–16.
    OutputSource(u32),
    /// `/outputs/p16/NN/src` for P16 output 1–16.
    P16Source(u32),
    /// `/outputs/aux/NN/src` for Aux output 1–6.
    AuxOutSource(u32),
    /// `/ch/NN/config/source` for channel 1–32: the strip's input.
    ChannelSource(u32),
}

/// The block names of `/config/routing/IN`, `PLAY` and `CARD`.
const X32_BLOCKS: [&str; 4] = ["1-8", "9-16", "17-24", "25-32"];

impl X32Query {
    /// The OSC address.
    pub fn address(self) -> String {
        match self {
            X32Query::Info => "/info".to_owned(),
            X32Query::ChannelName(n) => format!("/ch/{n:02}/config/name"),
            X32Query::ChannelColor(n) => format!("/ch/{n:02}/config/color"),
            X32Query::XRemote => "/xremote".to_owned(),
            X32Query::SceneName(n) => format!("/-show/showfile/scene/{n:03}/name"),
            X32Query::Fader(n) => format!("/ch/{n:02}/mix/fader"),
            X32Query::On(n) => format!("/ch/{n:02}/mix/on"),
            X32Query::Pan(n) => format!("/ch/{n:02}/mix/pan"),
            X32Query::RoutingSwitch => "/config/routing/routswitch".to_owned(),
            X32Query::InputBlock(b) => format!("/config/routing/IN/{}", x32_block(b)),
            X32Query::PlayBlock(b) => format!("/config/routing/PLAY/{}", x32_block(b)),
            X32Query::CardBlock(b) => format!("/config/routing/CARD/{}", x32_block(b)),
            X32Query::UserIn(k) => format!("/config/userrout/in/{k:02}"),
            X32Query::UserOut(k) => format!("/config/userrout/out/{k:02}"),
            X32Query::OutputSource(k) => format!("/outputs/main/{k:02}/src"),
            X32Query::P16Source(k) => format!("/outputs/p16/{k:02}/src"),
            X32Query::AuxOutSource(k) => format!("/outputs/aux/{k:02}/src"),
            X32Query::ChannelSource(n) => format!("/ch/{n:02}/config/source"),
        }
    }

    /// Every query on the list (for checks that nothing else is sent).
    pub fn all() -> Vec<X32Query> {
        let mut v = vec![X32Query::Info, X32Query::XRemote];
        for n in 1..=X32_CHANNELS {
            v.push(X32Query::ChannelName(n));
            v.push(X32Query::ChannelColor(n));
            v.extend([X32Query::Fader(n), X32Query::On(n), X32Query::Pan(n)]);
        }
        v.extend((0..X32_SCENES).map(X32Query::SceneName));
        v.push(X32Query::RoutingSwitch);
        for b in 0..X32_BLOCKS.len() as u32 {
            v.extend([
                X32Query::InputBlock(b),
                X32Query::PlayBlock(b),
                X32Query::CardBlock(b),
            ]);
        }
        v.extend((1..=crate::x32_routing::X32_USER_INS).map(X32Query::UserIn));
        v.extend((1..=crate::x32_routing::X32_USER_OUTS).map(X32Query::UserOut));
        for k in 1..=crate::x32_routing::X32_OUTPUTS {
            v.extend([X32Query::OutputSource(k), X32Query::P16Source(k)]);
        }
        v.extend((1..=crate::x32_routing::X32_AUX_OUTPUTS).map(X32Query::AuxOutSource));
        v.extend((1..=X32_CHANNELS).map(X32Query::ChannelSource));
        v
    }
}

/// A routing block's name (`1-8`…`25-32`); blocks past 3 are clamped to 3.
fn x32_block(b: u32) -> &'static str {
    X32_BLOCKS[(b as usize).min(X32_BLOCKS.len() - 1)]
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
    /// `/ch/N/fdr` for channel 1–40 (mix grab, FR-41).
    Fader(u32),
    /// `/ch/N/mute` for channel 1–40 (mix grab, FR-41).
    Mute(u32),
    /// `/ch/N/pan` for channel 1–40 (mix grab, FR-41).
    Pan(u32),
    /// `/io/out/USB/N/grp` for USB output 1–48: its source group (routing
    /// read, v0.7.1).
    UsbOutGroup(u32),
    /// `/io/out/USB/N/in` for USB output 1–48: its source index.
    UsbOutIndex(u32),
    /// `/ch/N/in/conn/grp` for channel 1–40: main input group.
    InputGroup(u32),
    /// `/ch/N/in/conn/in` for channel 1–40: main input index.
    InputIndex(u32),
    /// `/ch/N/in/conn/altgrp` for channel 1–40: alt input group.
    AltGroup(u32),
    /// `/ch/N/in/conn/altin` for channel 1–40: alt input index.
    AltIndex(u32),
    /// `/ch/N/in/set/altsrc` for channel 1–40: 1 if the alt input is used.
    AltSwitch(u32),
    /// `/ch/N/in/set/$mode` for channel 1–40: `M`, `ST` or `M/S`.
    InputMode(u32),
    /// `/io/in/USR/K/user/grp` for User Signal or Patch 1–48: what it takes.
    UserGroup(u32),
    /// `/io/in/USR/K/user/in` for User Signal or Patch 1–48.
    UserIndex(u32),
    /// `/ch/N/clink` for channel 1–40: the strip shows its input source's
    /// name and color (v0.7.2).
    ChannelLink(u32),
    /// `/io/in/G/K/name`: an input source's name (v0.7.2).
    SourceName(WingInputGroup, u32),
    /// `/io/in/G/K/col`: an input source's color (v0.7.2).
    SourceColor(WingInputGroup, u32),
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
            WingQuery::Fader(n) => format!("/ch/{n}/fdr"),
            WingQuery::Mute(n) => format!("/ch/{n}/mute"),
            WingQuery::Pan(n) => format!("/ch/{n}/pan"),
            WingQuery::UsbOutGroup(n) => format!("/io/out/USB/{n}/grp"),
            WingQuery::UsbOutIndex(n) => format!("/io/out/USB/{n}/in"),
            WingQuery::InputGroup(n) => format!("/ch/{n}/in/conn/grp"),
            WingQuery::InputIndex(n) => format!("/ch/{n}/in/conn/in"),
            WingQuery::AltGroup(n) => format!("/ch/{n}/in/conn/altgrp"),
            WingQuery::AltIndex(n) => format!("/ch/{n}/in/conn/altin"),
            WingQuery::AltSwitch(n) => format!("/ch/{n}/in/set/altsrc"),
            WingQuery::InputMode(n) => format!("/ch/{n}/in/set/$mode"),
            WingQuery::UserGroup(k) => format!("/io/in/USR/{k}/user/grp"),
            WingQuery::UserIndex(k) => format!("/io/in/USR/{k}/user/in"),
            WingQuery::ChannelLink(n) => format!("/ch/{n}/clink"),
            WingQuery::SourceName(g, k) => format!("/io/in/{}/{k}/name", g.key()),
            WingQuery::SourceColor(g, k) => format!("/io/in/{}/{k}/col", g.key()),
        }
    }

    /// Every query on the list (for checks that nothing else is sent).
    pub fn all() -> Vec<WingQuery> {
        let mut v = vec![
            WingQuery::Subscribe,
            WingQuery::ActiveScene,
            WingQuery::ActiveSceneName,
        ];
        v.extend((1..=WING_CHANNELS).flat_map(|n| {
            [
                WingQuery::ChannelName(n),
                WingQuery::ChannelColor(n),
                WingQuery::Fader(n),
                WingQuery::Mute(n),
                WingQuery::Pan(n),
                WingQuery::InputGroup(n),
                WingQuery::InputIndex(n),
                WingQuery::AltGroup(n),
                WingQuery::AltIndex(n),
                WingQuery::AltSwitch(n),
                WingQuery::InputMode(n),
            ]
        }));
        for n in 1..=crate::wing_routing::WING_USB_OUTPUTS {
            v.extend([WingQuery::UsbOutGroup(n), WingQuery::UsbOutIndex(n)]);
        }
        v.extend((1..=WING_CHANNELS).map(WingQuery::ChannelLink));
        for g in WingInputGroup::ALL {
            for k in 1..=g.count() {
                v.extend([WingQuery::SourceName(g, k), WingQuery::SourceColor(g, k)]);
            }
        }
        for k in 1..=crate::wing_routing::WING_USER_SIGNALS {
            v.extend([WingQuery::UserGroup(k), WingQuery::UserIndex(k)]);
        }
        v
    }
}

/// A Wing input group, as named in `/io/in/G/K` (firmware 3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WingInputGroup {
    /// Local inputs 1–24.
    Lcl,
    /// Aux inputs 1–8.
    Aux,
    /// AES50 A 1–48.
    A,
    /// AES50 B 1–48.
    B,
    /// AES50 C 1–48.
    C,
    /// StageConnect 1–32.
    Sc,
    /// USB from the computer 1–48.
    Usb,
    /// Expansion card 1–64.
    Crd,
    /// Module 1–64.
    Mod,
    /// USB player 1–4.
    Play,
    /// AES/EBU 1–2.
    Aes,
    /// User Signals and Patches 1–48.
    Usr,
    /// Oscillator 1–2.
    Osc,
}

impl WingInputGroup {
    /// Every group.
    pub const ALL: [WingInputGroup; 13] = [
        WingInputGroup::Lcl,
        WingInputGroup::Aux,
        WingInputGroup::A,
        WingInputGroup::B,
        WingInputGroup::C,
        WingInputGroup::Sc,
        WingInputGroup::Usb,
        WingInputGroup::Crd,
        WingInputGroup::Mod,
        WingInputGroup::Play,
        WingInputGroup::Aes,
        WingInputGroup::Usr,
        WingInputGroup::Osc,
    ];

    /// The group's name in addresses (`LCL`, `A`, `CRD`…).
    pub fn key(self) -> &'static str {
        match self {
            WingInputGroup::Lcl => "LCL",
            WingInputGroup::Aux => "AUX",
            WingInputGroup::A => "A",
            WingInputGroup::B => "B",
            WingInputGroup::C => "C",
            WingInputGroup::Sc => "SC",
            WingInputGroup::Usb => "USB",
            WingInputGroup::Crd => "CRD",
            WingInputGroup::Mod => "MOD",
            WingInputGroup::Play => "PLAY",
            WingInputGroup::Aes => "AES",
            WingInputGroup::Usr => "USR",
            WingInputGroup::Osc => "OSC",
        }
    }

    /// Inputs in the group.
    pub fn count(self) -> u32 {
        match self {
            WingInputGroup::Lcl => 24,
            WingInputGroup::Aux => 8,
            WingInputGroup::A | WingInputGroup::B | WingInputGroup::C => 48,
            WingInputGroup::Sc => 32,
            WingInputGroup::Usb | WingInputGroup::Usr => 48,
            WingInputGroup::Crd | WingInputGroup::Mod => 64,
            WingInputGroup::Play => 4,
            WingInputGroup::Aes | WingInputGroup::Osc => 2,
        }
    }

    /// The group named `key` (case ignored), if it is one.
    pub fn from_key(key: &str) -> Option<Self> {
        let key = key.trim();
        Self::ALL
            .into_iter()
            .find(|g| g.key().eq_ignore_ascii_case(key))
    }
}

/// A UDP link to one console. Only [`OscLink::ask`] sends, and it only
/// sends an address with no arguments.
pub(crate) struct OscLink {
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
    pub(crate) fn open(peer: SocketAddr, timeout: Duration) -> Result<Self, ConsoleError> {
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
        self.ask_tries(address, 2)
    }

    /// Sends the query `address` up to `tries` times, waiting for the reply
    /// each time.
    pub(crate) fn ask_tries(
        &mut self,
        address: &str,
        tries: usize,
    ) -> Result<Option<Vec<OscType>>, ConsoleError> {
        let bytes = query_bytes(address)?;
        for _ in 0..tries {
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

    pub(crate) fn no_reply(&self) -> ConsoleError {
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

/// A numeric value: the last float (Wing sends `,sff`: text, raw, value),
/// else an int, else the text (`-oo` is −∞).
pub(crate) fn number_arg(args: &[OscType]) -> Option<f64> {
    let last_float = args.iter().rev().find_map(|a| match a {
        OscType::Float(f) => Some(f64::from(*f)),
        OscType::Double(d) => Some(*d),
        _ => None,
    });
    if let Some(f) = last_float {
        return Some(f);
    }
    if let Some(i) = args.iter().find_map(|a| match a {
        OscType::Int(i) => Some(*i),
        _ => None,
    }) {
        return Some(f64::from(i));
    }
    let s = string_arg(args)?;
    if s == "-oo" {
        return Some(f64::NEG_INFINITY);
    }
    s.parse().ok()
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

/// A Wing setting's number as the console shows it: the text of a `,sfi`
/// reply, else the int. For colors and input numbers the Wing's int is the
/// 0-based position in the list (color 7 comes back as `"7"`, 6): a Wing
/// read on 2026-12-11 had every name and color one strip off.
pub(crate) fn wing_number_arg(args: &[OscType]) -> Option<i32> {
    string_arg(args)
        .and_then(|s| s.parse().ok())
        .or_else(|| int_arg(args))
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

/// Reads a Wing (see the module docs). A strip with channel link on
/// (`/ch/N/clink`) shows its active input source's name and color, so
/// those are read instead of the strip's own (often stale) ones; without
/// a link, an answer, or a source, the strip's own are used.
pub(crate) fn read_wing(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleRead, ConsoleError> {
    let mut link = OscLink::open(addr, timeout)?;
    let total = WING_CHANNELS as usize;
    let mut channels = Vec::with_capacity(total);
    // `None` until strip 1 answers (or not: older firmware, never asked again).
    let mut has_link: Option<bool> = None;
    let mut sources: std::collections::HashMap<(WingInputGroup, u32), (String, Option<String>)> =
        std::collections::HashMap::new();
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
        let mut channel = ConsoleChannel {
            channel: n,
            name: string_arg(&name).unwrap_or_default(),
            color: wing_number_arg(&color).and_then(wing_color),
        };
        if has_link != Some(false) {
            let tries = if has_link.is_none() { 2 } else { 1 };
            let linked = link.ask_tries(&WingQuery::ChannelLink(n).address(), tries)?;
            if has_link.is_none() {
                has_link = Some(linked.is_some());
            }
            if linked.as_deref().and_then(bool_arg) == Some(true) {
                if let Some(src) = active_source(&mut link, n)? {
                    if let std::collections::hash_map::Entry::Vacant(e) = sources.entry(src) {
                        let (g, k) = src;
                        let name = link
                            .ask_tries(&WingQuery::SourceName(g, k).address(), 1)?
                            .and_then(|a| string_arg(&a));
                        let color = link
                            .ask_tries(&WingQuery::SourceColor(g, k).address(), 1)?
                            .and_then(|a| wing_number_arg(&a))
                            .and_then(wing_color);
                        if let Some(name) = name {
                            e.insert((name, color));
                        }
                    }
                    if let Some((name, color)) = sources.get(&src) {
                        channel.name = name.clone();
                        channel.color = color.clone();
                    }
                }
            }
        }
        channels.push(channel);
    }
    progress(total, total);
    Ok(ConsoleRead {
        model: Some("Wing".to_owned()),
        channels,
    })
}

/// The input source strip `n` mixes now (main, or alt when its alt switch
/// is on), if it has one in a known group.
fn active_source(
    link: &mut OscLink,
    n: u32,
) -> Result<Option<(WingInputGroup, u32)>, ConsoleError> {
    let alt = link
        .ask_tries(&WingQuery::AltSwitch(n).address(), 1)?
        .as_deref()
        .and_then(bool_arg)
        .unwrap_or(false);
    let (gq, iq) = if alt {
        (WingQuery::AltGroup(n), WingQuery::AltIndex(n))
    } else {
        (WingQuery::InputGroup(n), WingQuery::InputIndex(n))
    };
    let Some(group) = link
        .ask_tries(&gq.address(), 1)?
        .and_then(|a| string_arg(&a))
        .and_then(|g| WingInputGroup::from_key(&g))
    else {
        return Ok(None);
    };
    let index = link
        .ask_tries(&iq.address(), 1)?
        .and_then(|a| wing_number_arg(&a))
        .and_then(|i| u32::try_from(i).ok())
        .filter(|i| (1..=group.count()).contains(i));
    Ok(index.map(|i| (group, i)))
}

/// An on/off value: an int (`,sfi` value or `,i`), an OSC bool, or text
/// (`1`, `ON`, `true`).
pub(crate) fn bool_arg(args: &[OscType]) -> Option<bool> {
    for a in args {
        match a {
            OscType::Int(i) => return Some(*i != 0),
            OscType::Bool(b) => return Some(*b),
            _ => {}
        }
    }
    let s = string_arg(args)?;
    match s.to_ascii_uppercase().as_str() {
        "1" | "ON" | "TRUE" => Some(true),
        "0" | "OFF" | "FALSE" => Some(false),
        _ => None,
    }
}

/// A reply's type tags and values as text, e.g. `,sfi "3" 0.2 3`
/// (diagnostics: what the console actually sent).
pub fn reply_text(args: &[OscType]) -> String {
    let mut tags = String::from(",");
    let mut vals = Vec::new();
    for a in args {
        let (t, v) = match a {
            OscType::String(s) => ('s', format!("{s:?}")),
            OscType::Int(i) => ('i', i.to_string()),
            OscType::Long(i) => ('h', i.to_string()),
            OscType::Float(f) => ('f', f.to_string()),
            OscType::Double(d) => ('d', d.to_string()),
            OscType::Bool(b) => (if *b { 'T' } else { 'F' }, String::new()),
            OscType::Nil => ('N', String::new()),
            other => ('?', format!("{other:?}")),
        };
        tags.push(t);
        if !v.is_empty() {
            vals.push(v);
        }
    }
    if vals.is_empty() {
        tags
    } else {
        format!("{tags} {}", vals.join(" "))
    }
}

/// Sends each of `queries` (all from the Wing's fixed list) once and
/// returns its address with the reply as [`reply_text`] (`None`: no reply
/// within `timeout`), for checking reply formats on a real Wing. No reply
/// to the first query is an error. Blocking; `progress(done, total)`
/// returning `false` cancels.
pub fn read_wing_raw(
    console: &crate::ConsoleSettings,
    queries: &[WingQuery],
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<Vec<(String, Option<String>)>, ConsoleError> {
    if console.kind != crate::ConsoleKind::Wing {
        return Err(ConsoleError::NotSupported(format!(
            "the raw read works with a Behringer Wing, not {}",
            console.kind.label()
        )));
    }
    let addr = crate::read::resolve_address(console.kind, &console.address)?;
    let mut link = OscLink::open(addr, timeout)?;
    let mut out = Vec::with_capacity(queries.len());
    for (i, q) in queries.iter().enumerate() {
        if !progress(i, queries.len()) {
            return Err(ConsoleError::Cancelled);
        }
        let address = q.address();
        let reply = link.ask_tries(&address, if i == 0 { 2 } else { 1 })?;
        if i == 0 && reply.is_none() {
            return Err(link.no_reply());
        }
        out.push((address, reply.as_deref().map(reply_text)));
    }
    progress(queries.len(), queries.len());
    Ok(out)
}

/// One channel's fader, on/mute and pan replies, asked once each
/// (FR-41): `None` if any of them did not come.
fn ask_mix(
    link: &mut OscLink,
    queries: [String; 3],
) -> Result<Option<[Vec<OscType>; 3]>, ConsoleError> {
    let mut out: [Vec<OscType>; 3] = Default::default();
    for (slot, q) in out.iter_mut().zip(queries) {
        match link.ask_tries(&q, 1)? {
            Some(args) => *slot = args,
            None => return Ok(None),
        }
    }
    Ok(Some(out))
}

/// Reads every input channel's fader, mute and pan from an X32/M32
/// (FR-41). A channel that does not answer within `timeout` is `None`.
pub(crate) fn read_x32_mix(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleMixRead, ConsoleError> {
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
        let q = [X32Query::Fader(n), X32Query::On(n), X32Query::Pan(n)].map(X32Query::address);
        let mix = ask_mix(&mut link, q)?.and_then(|[f, on, pan]| {
            ConsoleFader::new(
                x32_fader_db(number_arg(&f)?),
                x32_pan(number_arg(&pan)?),
                int_arg(&on)? == 0,
            )
        });
        channels.push(ChannelMix { channel: n, mix });
    }
    progress(total, total);
    Ok(ConsoleMixRead { model, channels })
}

/// Reads every input channel's fader, mute and pan from a Wing (FR-41).
/// A channel that does not answer within `timeout` is `None`; no answer
/// at all is an error.
pub(crate) fn read_wing_mix(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleMixRead, ConsoleError> {
    let mut link = OscLink::open(addr, timeout)?;
    let total = WING_CHANNELS as usize;
    let mut channels = Vec::with_capacity(total);
    for n in 1..=WING_CHANNELS {
        if !progress(channels.len(), total) {
            return Err(ConsoleError::Cancelled);
        }
        let q =
            [WingQuery::Fader(n), WingQuery::Mute(n), WingQuery::Pan(n)].map(WingQuery::address);
        let mix = ask_mix(&mut link, q)?.and_then(|[f, mute, pan]| {
            ConsoleFader::new(
                wing_fader_db(number_arg(&f)?),
                wing_pan(number_arg(&pan)?),
                int_arg(&mute)? != 0,
            )
        });
        channels.push(ChannelMix { channel: n, mix });
    }
    if channels.iter().all(|c| c.mix.is_none()) {
        return Err(link.no_reply());
    }
    progress(total, total);
    Ok(ConsoleMixRead {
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
        assert_eq!(X32Query::Fader(3).address(), "/ch/03/mix/fader");
        assert_eq!(X32Query::On(12).address(), "/ch/12/mix/on");
        assert_eq!(X32Query::Pan(32).address(), "/ch/32/mix/pan");
        assert_eq!(WingQuery::Fader(1).address(), "/ch/1/fdr");
        assert_eq!(WingQuery::Mute(40).address(), "/ch/40/mute");
        assert_eq!(WingQuery::Pan(7).address(), "/ch/7/pan");
        assert_eq!(X32Query::all().len(), 262 + 1 + 12 + 32 + 48 + 32 + 6 + 32);
        assert_eq!(
            X32Query::RoutingSwitch.address(),
            "/config/routing/routswitch"
        );
        assert_eq!(X32Query::InputBlock(0).address(), "/config/routing/IN/1-8");
        assert_eq!(
            X32Query::PlayBlock(3).address(),
            "/config/routing/PLAY/25-32"
        );
        assert_eq!(
            X32Query::CardBlock(1).address(),
            "/config/routing/CARD/9-16"
        );
        assert_eq!(X32Query::UserIn(7).address(), "/config/userrout/in/07");
        assert_eq!(X32Query::UserOut(48).address(), "/config/userrout/out/48");
        assert_eq!(X32Query::OutputSource(1).address(), "/outputs/main/01/src");
        assert_eq!(X32Query::P16Source(16).address(), "/outputs/p16/16/src");
        assert_eq!(X32Query::AuxOutSource(6).address(), "/outputs/aux/06/src");
        assert_eq!(
            X32Query::ChannelSource(32).address(),
            "/ch/32/config/source"
        );
        assert_eq!(
            WingQuery::all().len(),
            203 + 40 * 6 + 48 * 2 + 48 * 2 + 40 + 440 * 2
        );
        assert_eq!(WingQuery::ChannelLink(5).address(), "/ch/5/clink");
        assert_eq!(
            WingQuery::SourceName(WingInputGroup::A, 1).address(),
            "/io/in/A/1/name"
        );
        assert_eq!(
            WingQuery::SourceColor(WingInputGroup::Crd, 64).address(),
            "/io/in/CRD/64/col"
        );
        assert_eq!(WingInputGroup::from_key(" crd "), Some(WingInputGroup::Crd));
        assert_eq!(WingInputGroup::from_key("OFF"), None);
        assert_eq!(WingQuery::UsbOutGroup(48).address(), "/io/out/USB/48/grp");
        assert_eq!(WingQuery::InputIndex(1).address(), "/ch/1/in/conn/in");
        assert_eq!(WingQuery::AltSwitch(2).address(), "/ch/2/in/set/altsrc");
        assert_eq!(WingQuery::InputMode(3).address(), "/ch/3/in/set/$mode");
        assert_eq!(WingQuery::UserGroup(25).address(), "/io/in/USR/25/user/grp");
    }

    #[test]
    fn wing_numbers_come_from_the_text() {
        let args = vec![
            OscType::String("9".into()),
            OscType::Float(0.7),
            OscType::Int(9),
        ];
        assert_eq!(int_arg(&args), Some(9));
        assert_eq!(int_arg(&[OscType::String(" 4 ".into())]), Some(4));
        assert_eq!(int_arg(&[]), None);
        let pos = [
            OscType::String("7".into()),
            OscType::Float(0.5),
            OscType::Int(6),
        ];
        assert_eq!(wing_number_arg(&pos), Some(7));
        assert_eq!(wing_number_arg(&[OscType::Int(3)]), Some(3));
        assert_eq!(wing_number_arg(&[OscType::String("OFF".into())]), None);
        assert_eq!(bool_arg(&[OscType::String("OFF".into())]), Some(false));
        assert_eq!(bool_arg(&[OscType::Bool(true)]), Some(true));
        assert_eq!(bool_arg(&args), Some(true));
        assert_eq!(reply_text(&args), ",sfi \"9\" 0.7 9");
        assert_eq!(reply_text(&[]), ",");
    }
}
