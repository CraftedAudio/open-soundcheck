// SPDX-License-Identifier: GPL-3.0-or-later

//! Allen & Heath dLive (firmware 2.0+) and Avantis (1.10+) over A&H's MIDI
//! over TCP protocol, unencrypted port 51325 (FR-28, v0.4).
//!
//! From A&H's "dLive MIDI over TCP/IP Protocol V2.0" and "Avantis MIDI TCP
//! Protocol V1.10" (docs/decisions.md). Messages use the console's base
//! MIDI channel N (1–12; sent as `N - 1`), set on the console under Utility
//! / Control / MIDI. Input channel CH is sent as `input - 1`.
//!
//! - Get Channel Name: `F0 00 00 1A 50 10 01 00 0N 01 CH F7`, reply
//!   `… 0N 02 CH <ASCII name> F7`.
//! - Get Channel Colour: `… 0N 04 CH F7`, reply `… 0N 05 CH Col F7`, Col
//!   0–7: off, red, green, yellow, blue, purple, light blue, white.
//! - A scene recall arrives as `BN 00 BK CN SS` (bank select, then program
//!   change): scene = BK × 128 + SS + 1. The protocol has no scene names.
//! - There is no keep-alive message: a Get Channel Name for input 1 serves
//!   as the heartbeat.
//!
//! The client sends nothing but [`AhQuery`] messages. The console sends a
//! lot of other MIDI (faders, mutes…); the parser handles running status
//! and ignores everything it does not need.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use osmt_core::{ConsoleKind, MIDI_CHANNELS};

use crate::colors::ah_color;
use crate::read::ConsoleRead;
use crate::{ConsoleChannel, ConsoleError};

/// Input channels on a dLive.
pub const DLIVE_CHANNELS: u32 = 128;
/// Input channels on an Avantis.
pub const AVANTIS_CHANNELS: u32 = 64;

/// The SysEx header of every A&H dLive / Avantis message.
const HEADER: [u8; 8] = [0xF0, 0x00, 0x00, 0x1A, 0x50, 0x10, 0x01, 0x00];
/// Longest SysEx message kept; longer ones are not replies and are dropped.
const MAX_SYSEX: usize = 512;

/// Input channels on an Allen & Heath console (0 for other kinds).
pub fn ah_channel_count(kind: ConsoleKind) -> u32 {
    match kind {
        ConsoleKind::DLive => DLIVE_CHANNELS,
        ConsoleKind::Avantis => AVANTIS_CHANNELS,
        _ => 0,
    }
}

/// Every message the Allen & Heath client can send: the two Get queries
/// (FR-28). Input channels are 1-based here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AhQuery {
    /// Get Channel Name for an input (also the heartbeat, for input 1).
    ChannelName(u32),
    /// Get Channel Colour for an input.
    ChannelColour(u32),
}

impl AhQuery {
    /// The message on base MIDI channel `midi_channel` (1–12).
    pub fn bytes(self, midi_channel: u8) -> Vec<u8> {
        let (code, input) = match self {
            AhQuery::ChannelName(n) => (0x01, n),
            AhQuery::ChannelColour(n) => (0x04, n),
        };
        let mut v = HEADER.to_vec();
        v.extend([
            midi_channel.saturating_sub(1) & 0x0F,
            code,
            (input.saturating_sub(1) & 0x7F) as u8,
            0xF7,
        ]);
        v
    }

    /// The base MIDI channel and query a message was made from, if it is
    /// one ([`bytes`](Self::bytes) gives the same message back). Used to
    /// check that nothing else is sent.
    pub fn parse(message: &[u8]) -> Option<(u8, AhQuery)> {
        let rest = message.strip_prefix(&HEADER)?;
        let [n, code, ch, 0xF7] = *rest else {
            return None;
        };
        let midi_channel = n.checked_add(1).filter(|c| MIDI_CHANNELS.contains(c))?;
        if ch > 0x7F {
            return None;
        }
        let input = u32::from(ch) + 1;
        let q = match code {
            0x01 => AhQuery::ChannelName(input),
            0x04 => AhQuery::ChannelColour(input),
            _ => return None,
        };
        (q.bytes(midi_channel) == message).then_some((midi_channel, q))
    }
}

/// One complete MIDI message from the console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Midi {
    /// A SysEx message, `F0 … F7` included.
    SysEx(Vec<u8>),
    /// A channel message: the status byte and its one or two data bytes
    /// (the second is 0 for one-byte messages).
    Channel(u8, [u8; 2]),
}

/// Splits the console's byte stream into MIDI messages, with running
/// status. System real-time bytes are skipped wherever they appear;
/// system common messages are skipped and cancel running status.
#[derive(Debug, Default)]
pub(crate) struct MidiParser {
    sysex: Option<Vec<u8>>,
    running: Option<u8>,
    data: [u8; 2],
    have: usize,
}

impl MidiParser {
    /// Feeds bytes; complete messages are added to `out`.
    pub(crate) fn feed(&mut self, bytes: &[u8], out: &mut VecDeque<Midi>) {
        for &b in bytes {
            self.byte(b, out);
        }
    }

    fn byte(&mut self, b: u8, out: &mut VecDeque<Midi>) {
        match b {
            0xF8..=0xFF => {} // real-time: no effect on anything else
            0xF0 => {
                self.sysex = Some(vec![0xF0]);
                self.running = None;
            }
            0xF7 => {
                if let Some(mut s) = self.sysex.take() {
                    s.push(0xF7);
                    out.push_back(Midi::SysEx(s));
                }
            }
            0xF1..=0xF6 => {
                self.sysex = None;
                self.running = None;
            }
            0x80..=0xEF => {
                self.sysex = None;
                self.running = Some(b);
                self.have = 0;
            }
            _ => {
                if let Some(s) = &mut self.sysex {
                    if s.len() < MAX_SYSEX {
                        s.push(b);
                    } else {
                        self.sysex = None;
                    }
                    return;
                }
                let Some(status) = self.running else {
                    return; // data with no status: dropped
                };
                self.data[self.have] = b;
                self.have += 1;
                let len = if matches!(status & 0xF0, 0xC0 | 0xD0) {
                    1
                } else {
                    2
                };
                if self.have == len {
                    let data = if len == 1 {
                        [self.data[0], 0]
                    } else {
                        self.data
                    };
                    out.push_back(Midi::Channel(status, data));
                    self.have = 0;
                }
            }
        }
    }
}

/// A reply to one of the [`AhQuery`] messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AhReply {
    /// Input (1-based) and its name.
    Name(u32, String),
    /// Input (1-based) and its colour value.
    Colour(u32, u8),
}

/// The reply in a SysEx message on base MIDI channel `midi_channel`.
pub(crate) fn parse_reply(sysex: &[u8], midi_channel: u8) -> Option<AhReply> {
    let rest = sysex.strip_prefix(&HEADER)?.strip_suffix(&[0xF7])?;
    let [n, code, ch, data @ ..] = rest else {
        return None;
    };
    if *n != midi_channel.saturating_sub(1) || *ch > 0x7F {
        return None;
    }
    let input = u32::from(*ch) + 1;
    match (code, data) {
        (0x02, name) => {
            let name: String = name
                .iter()
                .filter(|&&c| (0x20..0x7F).contains(&c))
                .map(|&c| char::from(c))
                .collect();
            Some(AhReply::Name(input, name.trim().to_owned()))
        }
        (0x05, [col]) => Some(AhReply::Colour(input, *col)),
        _ => None,
    }
}

/// Turns bank selects and program changes on the base MIDI channel into
/// scene numbers.
#[derive(Debug)]
pub(crate) struct SceneTracker {
    /// The base channel as sent (0–11).
    n: u8,
    bank: u32,
}

impl SceneTracker {
    pub(crate) fn new(midi_channel: u8) -> Self {
        SceneTracker {
            n: midi_channel.saturating_sub(1) & 0x0F,
            bank: 0,
        }
    }

    /// The scene (1-based) a message recalls, if it does.
    pub(crate) fn feed(&mut self, m: &Midi) -> Option<u32> {
        let Midi::Channel(status, [d1, d2]) = *m else {
            return None;
        };
        if status & 0x0F != self.n {
            return None;
        }
        match status & 0xF0 {
            0xB0 if d1 == 0 => {
                self.bank = u32::from(d2);
                None
            }
            0xC0 => Some(self.bank * 128 + u32::from(d1) + 1),
            _ => None,
        }
    }
}

/// A TCP connection to an A&H console. Only [`AhLink::send`] writes, and
/// only [`AhQuery`] messages.
pub(crate) struct AhLink {
    stream: TcpStream,
    parser: MidiParser,
    messages: VecDeque<Midi>,
    buf: Vec<u8>,
    midi_channel: u8,
    peer: SocketAddr,
}

impl AhLink {
    pub(crate) fn open(
        peer: SocketAddr,
        midi_channel: u8,
        connect_timeout: Duration,
    ) -> Result<Self, ConsoleError> {
        let stream = match TcpStream::connect_timeout(&peer, connect_timeout) {
            Ok(s) => s,
            Err(e) if e.kind() == ErrorKind::TimedOut => {
                return Err(ConsoleError::NoReply(peer.to_string()))
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_nodelay(true)?;
        Ok(AhLink {
            stream,
            parser: MidiParser::default(),
            messages: VecDeque::new(),
            buf: vec![0; 4096],
            midi_channel,
            peer,
        })
    }

    pub(crate) fn midi_channel(&self) -> u8 {
        self.midi_channel
    }

    pub(crate) fn send(&mut self, q: AhQuery) -> Result<(), ConsoleError> {
        self.stream.write_all(&q.bytes(self.midi_channel))?;
        Ok(())
    }

    /// The next message, waiting up to `wait` for bytes; `None` if none
    /// came in time.
    pub(crate) fn next(&mut self, wait: Duration) -> Result<Option<Midi>, ConsoleError> {
        if let Some(m) = self.messages.pop_front() {
            return Ok(Some(m));
        }
        let wait = wait.max(Duration::from_millis(1));
        self.stream.set_read_timeout(Some(wait))?;
        match self.stream.read(&mut self.buf) {
            Ok(0) => Err(ConsoleError::Protocol(
                "the console closed the connection".into(),
            )),
            Ok(n) => {
                self.parser.feed(&self.buf[..n], &mut self.messages);
                Ok(self.messages.pop_front())
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Sends `q` and waits up to `timeout` for its reply.
    fn ask(&mut self, q: AhQuery, timeout: Duration) -> Result<Option<AhReply>, ConsoleError> {
        self.send(q)?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let Some(Midi::SysEx(s)) = self.next(left)? else {
                continue;
            };
            let reply = parse_reply(&s, self.midi_channel);
            let answers = match (&reply, q) {
                (Some(AhReply::Name(i, _)), AhQuery::ChannelName(n)) => *i == n,
                (Some(AhReply::Colour(i, _)), AhQuery::ChannelColour(n)) => *i == n,
                _ => false,
            };
            if answers {
                return Ok(reply);
            }
        }
    }

    fn no_reply(&self) -> ConsoleError {
        ConsoleError::NoReply(format!(
            "{} on MIDI channel {}",
            self.peer, self.midi_channel
        ))
    }
}

/// Reads an Allen & Heath console (see the module docs).
pub(crate) fn read_allen_heath(
    kind: ConsoleKind,
    midi_channel: u8,
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleRead, ConsoleError> {
    let mut link = AhLink::open(addr, midi_channel, timeout)?;
    let total = ah_channel_count(kind);
    let mut colours = true;
    let mut channels = Vec::with_capacity(total as usize);
    for n in 1..=total {
        if !progress(channels.len(), total as usize) {
            return Err(ConsoleError::Cancelled);
        }
        let name = match link.ask(AhQuery::ChannelName(n), timeout)? {
            Some(AhReply::Name(_, name)) => name,
            _ => return Err(link.no_reply()),
        };
        // A console that does not answer colour queries is asked once.
        let color = if colours {
            match link.ask(AhQuery::ChannelColour(n), timeout)? {
                Some(AhReply::Colour(_, c)) => ah_color(c),
                _ => {
                    colours = false;
                    None
                }
            }
        } else {
            None
        };
        channels.push(ConsoleChannel {
            channel: n,
            name,
            color,
        });
    }
    progress(channels.len(), channels.len());
    Ok(ConsoleRead {
        model: None,
        channels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(bytes: &[u8]) -> Vec<Midi> {
        let mut p = MidiParser::default();
        let mut out = VecDeque::new();
        p.feed(bytes, &mut out);
        out.into()
    }

    #[test]
    fn query_bytes_match_the_protocol() {
        assert_eq!(
            AhQuery::ChannelName(1).bytes(1),
            [0xF0, 0, 0, 0x1A, 0x50, 0x10, 0x01, 0x00, 0x00, 0x01, 0x00, 0xF7]
        );
        assert_eq!(
            AhQuery::ChannelColour(64).bytes(12),
            [0xF0, 0, 0, 0x1A, 0x50, 0x10, 0x01, 0x00, 0x0B, 0x04, 0x3F, 0xF7]
        );
        assert_eq!(AhQuery::ChannelName(128).bytes(1)[10], 0x7F);
    }

    #[test]
    fn queries_parse_back_and_nothing_else_does() {
        for c in MIDI_CHANNELS {
            for n in 1..=DLIVE_CHANNELS {
                for q in [AhQuery::ChannelName(n), AhQuery::ChannelColour(n)] {
                    assert_eq!(AhQuery::parse(&q.bytes(c)), Some((c, q)));
                }
            }
        }
        let mut name = AhQuery::ChannelName(3).bytes(1);
        for bad in [
            {
                // a Set Channel Name (code 03) with a name
                let mut v = HEADER.to_vec();
                v.extend([0x00, 0x03, 0x02, b'x', 0xF7]);
                v
            },
            {
                // a reply code
                name[9] = 0x02;
                name.clone()
            },
            {
                // MIDI channel 13
                let mut v = AhQuery::ChannelName(1).bytes(1);
                v[8] = 0x0C;
                v
            },
            vec![0xB0, 0x00, 0x01, 0xC0, 0x05], // a scene recall
            vec![0x90, 0x20, 0x7F],             // a mute
            AhQuery::ChannelName(1).bytes(1)[..11].to_vec(),
        ] {
            assert_eq!(AhQuery::parse(&bad), None, "{bad:02X?}");
        }
    }

    #[test]
    fn name_and_colour_replies() {
        let mut name = HEADER.to_vec();
        name.extend([0x0B, 0x02, 0x04]);
        name.extend(b"Kick In\0\0");
        name.push(0xF7);
        assert_eq!(
            parse_reply(&name, 12),
            Some(AhReply::Name(5, "Kick In".into()))
        );
        assert_eq!(parse_reply(&name, 1), None, "other MIDI channel");
        let mut col = HEADER.to_vec();
        col.extend([0x00, 0x05, 0x7F, 0x06, 0xF7]);
        assert_eq!(parse_reply(&col, 1), Some(AhReply::Colour(128, 6)));
        let mut empty = HEADER.to_vec();
        empty.extend([0x00, 0x02, 0x00, 0xF7]);
        assert_eq!(
            parse_reply(&empty, 1),
            Some(AhReply::Name(1, String::new()))
        );
    }

    #[test]
    fn parser_handles_running_status_realtime_and_sysex() {
        let mut bytes = vec![0xB0, 0x00, 0x02, 0xC0, 0x05, 0x07]; // PC 5, then PC 7 (running)
        bytes.extend([0x90, 0x10, 0xF8, 0x7F, 0x11, 0x00]); // note on with a clock inside, running
        bytes.extend(AhQuery::ChannelName(1).bytes(1));
        bytes.extend([0x22, 0x33]); // running status was cancelled by the SysEx
        bytes.extend([0xF2, 0x01, 0x02]); // song position: skipped
        bytes.extend([0xB0, 0x63, 0x01]); // NRPN MSB on the same channel
        assert_eq!(
            parse_all(&bytes),
            [
                Midi::Channel(0xB0, [0x00, 0x02]),
                Midi::Channel(0xC0, [0x05, 0]),
                Midi::Channel(0xC0, [0x07, 0]),
                Midi::Channel(0x90, [0x10, 0x7F]),
                Midi::Channel(0x90, [0x11, 0x00]),
                Midi::SysEx(AhQuery::ChannelName(1).bytes(1)),
                Midi::Channel(0xB0, [0x63, 0x01]),
            ]
        );
        // Split anywhere, the same messages come out.
        for cut in 0..bytes.len() {
            let mut p = MidiParser::default();
            let mut out = VecDeque::new();
            p.feed(&bytes[..cut], &mut out);
            p.feed(&bytes[cut..], &mut out);
            assert_eq!(Vec::from(out), parse_all(&bytes), "cut at {cut}");
        }
    }

    #[test]
    fn scene_numbers_from_all_four_banks() {
        let mut t = SceneTracker::new(12);
        let mut scenes = Vec::new();
        let stream = [
            0xBB, 0x00, 0x00, 0xCB, 0x00, // bank 0, program 0 → 1
            0xBB, 0x00, 0x01, 0xCB, 0x05, // bank 1, program 5 → 134
            0xBB, 0x00, 0x02, 0xCB, 0x7F, // bank 2, program 127 → 384
            0xBB, 0x00, 0x03, 0xCB, 0x73, // bank 3, program 115 → 500
            0xB0, 0x00, 0x01, 0xC0, 0x01, // another MIDI channel
            0xBB, 0x07, 0x40, 0xCB, 0x02, // CC 7 is not a bank select: bank 3 kept → 387
        ];
        for m in parse_all(&stream) {
            scenes.extend(t.feed(&m));
        }
        assert_eq!(scenes, [1, 134, 384, 500, 387]);
    }

    #[test]
    fn channel_counts() {
        assert_eq!(ah_channel_count(ConsoleKind::DLive), 128);
        assert_eq!(ah_channel_count(ConsoleKind::Avantis), 64);
        assert_eq!(ah_channel_count(ConsoleKind::X32), 0);
    }
}
