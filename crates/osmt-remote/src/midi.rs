// SPDX-License-Identifier: GPL-3.0-or-later

//! MIDI program-change markers (FR-36, SPEC "MIDI markers").
//!
//! - [`MidiSource`]: lists MIDI input ports and opens one for reading.
//!   [`MidirSource`] is the real one (`midir`); [`SimMidi`] is a simulated
//!   one for tests. The trait has no way to send: MIDI is read-only.
//! - [`MidiParser`]: raw MIDI bytes → program changes, with running status;
//!   everything else (bank select, notes, clock, SysEx) is skipped.
//! - [`MidiListener`]: a thread that keeps the chosen port open, filters by
//!   MIDI channel, reports program changes as [`MidiEvent`]s, and notices
//!   when the port goes away and comes back.
//!
//! What a program change does (marker, song start or Go) is up to the app,
//! which runs it through the same controller methods as remote markers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

use crate::osc::WakeFn;

/// Name this program uses for its MIDI client.
const CLIENT_NAME: &str = "Open Soundcheck MT";

/// A MIDI error: no MIDI system, or a port that could not be opened.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("MIDI: {0}")]
pub struct MidiError(pub String);

/// Called with each MIDI message (or chunk of bytes) a port delivers.
pub type MidiCallback = Box<dyn FnMut(&[u8]) + Send>;

/// An open MIDI input; dropping it closes the port.
pub trait MidiPort {}

/// Where MIDI input comes from. Read-only by design: there is no method
/// that sends anything.
pub trait MidiSource: Send + Sync {
    /// Names of the MIDI input ports present now.
    fn ports(&self) -> Result<Vec<String>, MidiError>;
    /// Opens the input port called `port`; `on_bytes` receives its data
    /// (on another thread) until the returned port is dropped.
    fn open(&self, port: &str, on_bytes: MidiCallback) -> Result<Box<dyn MidiPort>, MidiError>;
}

// ------------------------------------------------------------------- midir

/// MIDI input through `midir` (WinMM, CoreMIDI, ALSA).
#[derive(Debug, Clone, Copy, Default)]
pub struct MidirSource;

struct MidirPort(#[allow(dead_code)] midir::MidiInputConnection<()>);

impl MidiPort for MidirPort {}

impl MidiSource for MidirSource {
    fn ports(&self) -> Result<Vec<String>, MidiError> {
        let input = midir::MidiInput::new(CLIENT_NAME).map_err(|e| MidiError(e.to_string()))?;
        Ok(input
            .ports()
            .iter()
            .filter_map(|p| input.port_name(p).ok())
            .collect())
    }

    fn open(&self, port: &str, mut on_bytes: MidiCallback) -> Result<Box<dyn MidiPort>, MidiError> {
        let mut input = midir::MidiInput::new(CLIENT_NAME).map_err(|e| MidiError(e.to_string()))?;
        // Timing clock, active sensing and SysEx carry no program changes.
        input.ignore(midir::Ignore::All);
        let found = input
            .ports()
            .into_iter()
            .find(|p| input.port_name(p).is_ok_and(|n| n == port))
            .ok_or_else(|| MidiError(format!("no input port \"{port}\"")))?;
        let conn = input
            .connect(&found, "osmt-in", move |_, bytes, ()| on_bytes(bytes), ())
            .map_err(|e| MidiError(e.to_string()))?;
        Ok(Box::new(MidirPort(conn)))
    }
}

// ------------------------------------------------------------------ parser

/// A program change: MIDI channel 1–16 and program 0–127 (shown to people
/// as 1–128).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgramChange {
    /// MIDI channel, 1–16.
    pub channel: u8,
    /// Program number as sent, 0–127.
    pub program: u8,
}

/// Turns a byte stream into program changes (MIDI 1.0), with running
/// status. Real-time bytes may appear anywhere and are skipped; SysEx and
/// system common messages are skipped and cancel running status.
#[derive(Debug, Clone, Default)]
pub struct MidiParser {
    /// The running status byte, or a system common status being skipped.
    status: Option<u8>,
    /// Data bytes still to come for the current message.
    need: usize,
    in_sysex: bool,
}

impl MidiParser {
    /// A parser with no running status.
    pub fn new() -> Self {
        Self::default()
    }

    /// Data bytes that follow a status byte.
    fn data_len(status: u8) -> usize {
        match status {
            0xC0..=0xDF => 1,
            0x80..=0xEF => 2,
            0xF1 | 0xF3 => 1,
            0xF2 => 2,
            _ => 0,
        }
    }

    /// Feeds one byte; returns a program change when one is complete.
    pub fn push(&mut self, b: u8) -> Option<ProgramChange> {
        match b {
            // Real-time: may interrupt anything, changes nothing.
            0xF8..=0xFF => None,
            0xF0 => {
                self.in_sysex = true;
                self.status = None;
                None
            }
            0xF7 => {
                self.in_sysex = false;
                self.status = None;
                None
            }
            0x80..=0xF6 => {
                self.in_sysex = false;
                self.status = Some(b);
                self.need = Self::data_len(b);
                if self.need == 0 {
                    // F4, F5, F6: no data, no running status.
                    self.status = None;
                }
                None
            }
            _ => {
                if self.in_sysex {
                    return None;
                }
                let status = self.status?;
                if self.need == 0 {
                    // Running status: a new message with the same status.
                    self.need = Self::data_len(status);
                }
                self.need -= 1;
                if self.need > 0 {
                    return None;
                }
                if status >= 0xF0 {
                    // System common: skipped, and no running status.
                    self.status = None;
                    return None;
                }
                (status & 0xF0 == 0xC0).then_some(ProgramChange {
                    channel: (status & 0x0F) + 1,
                    program: b,
                })
            }
        }
    }

    /// Feeds bytes; returns the program changes in them, in order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<ProgramChange> {
        bytes.iter().filter_map(|&b| self.push(b)).collect()
    }
}

// ---------------------------------------------------------------- settings

/// What a program change does while recording (FR-36).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiAction {
    /// A marker named *Program N* (1-based).
    #[default]
    Marker,
    /// A song start marker named from the setlist (FR-29).
    SongStart,
    /// Go: the next setlist song starts now (FR-31), with the double-Go
    /// rule.
    Go,
}

impl MidiAction {
    /// Every action, in menu order.
    pub const ALL: [MidiAction; 3] = [MidiAction::Marker, MidiAction::SongStart, MidiAction::Go];

    /// Name for menus and the CLI.
    pub fn label(self) -> &'static str {
        match self {
            MidiAction::Marker => "Marker",
            MidiAction::SongStart => "Song start",
            MidiAction::Go => "Go",
        }
    }
}

/// Name of the marker a program change places with [`MidiAction::Marker`]:
/// *Program N*, with N from 1.
pub fn program_marker_name(program: u8) -> String {
    format!("Program {}", u32::from(program) + 1)
}

// ---------------------------------------------------------------- listener

/// What to listen to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiConfig {
    /// Input port name.
    pub port: String,
    /// MIDI channel 1–16, or `None` for all.
    pub channel: Option<u8>,
    /// How often the port list is checked for a lost or returned port.
    pub poll: Duration,
}

impl MidiConfig {
    /// Listens to `port` on `channel` (`None`: all), checking the port
    /// every second.
    pub fn new(port: impl Into<String>, channel: Option<u8>) -> Self {
        MidiConfig {
            port: port.into(),
            channel,
            poll: Duration::from_secs(1),
        }
    }
}

/// Something the MIDI listener reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiEvent {
    /// A program change on the chosen channel, with when it arrived.
    Program {
        /// The program change.
        change: ProgramChange,
        /// When it arrived.
        at: Instant,
    },
    /// The port is open (at start, or back after it was lost).
    Connected(String),
    /// The port is not there (at start) or went away; the listener opens
    /// it again when it returns. Carries the port name and why.
    Lost(String, String),
}

/// Listens to one MIDI input port on its own thread (FR-36). Dropping it
/// closes the port and stops the thread.
pub struct MidiListener {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for MidiListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MidiListener").finish_non_exhaustive()
    }
}

impl MidiListener {
    /// Starts listening to `config.port` from `source`. Events go to
    /// `events`, and `wake` is called after each one (to wake the UI).
    pub fn start(
        source: Arc<dyn MidiSource>,
        config: MidiConfig,
        events: Sender<MidiEvent>,
        wake: WakeFn,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::Builder::new()
            .name("osmt-midi-in".into())
            .spawn(move || run(source.as_ref(), &config, &events, &wake, &flag))?;
        Ok(MidiListener {
            stop,
            handle: Some(handle),
        })
    }
}

impl Drop for MidiListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run(
    source: &dyn MidiSource,
    config: &MidiConfig,
    events: &Sender<MidiEvent>,
    wake: &WakeFn,
    stop: &AtomicBool,
) {
    let send = |e: MidiEvent| {
        let _ = events.send(e);
        wake();
    };
    let mut open: Option<Box<dyn MidiPort>> = None;
    // Report a missing port once, not at every check.
    let mut reported_missing = false;
    let mut next_check = Instant::now();
    while !stop.load(Ordering::Acquire) {
        if Instant::now() >= next_check {
            next_check = Instant::now() + config.poll;
            let present = match source.ports() {
                Ok(p) => p.contains(&config.port),
                Err(_) => false,
            };
            if open.is_some() && !present {
                open = None;
                reported_missing = true;
                tracing::warn!("MIDI input \"{}\" went away", config.port);
                send(MidiEvent::Lost(
                    config.port.clone(),
                    "the port went away".into(),
                ));
            } else if open.is_none() && present {
                match source.open(&config.port, callback(config, events.clone(), wake.clone())) {
                    Ok(p) => {
                        open = Some(p);
                        reported_missing = false;
                        tracing::info!("MIDI input \"{}\" open", config.port);
                        send(MidiEvent::Connected(config.port.clone()));
                    }
                    Err(e) if !reported_missing => {
                        reported_missing = true;
                        send(MidiEvent::Lost(config.port.clone(), e.0));
                    }
                    Err(_) => {}
                }
            } else if open.is_none() && !reported_missing {
                reported_missing = true;
                send(MidiEvent::Lost(
                    config.port.clone(),
                    "the port is not connected".into(),
                ));
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The port callback: parses bytes and sends program changes on the
/// chosen channel.
fn callback(config: &MidiConfig, events: Sender<MidiEvent>, wake: WakeFn) -> MidiCallback {
    let channel = config.channel;
    let mut parser = MidiParser::new();
    Box::new(move |bytes: &[u8]| {
        for change in parser.feed(bytes) {
            if channel.is_none_or(|c| c == change.channel) {
                let _ = events.send(MidiEvent::Program {
                    change,
                    at: Instant::now(),
                });
                wake();
            }
        }
    })
}

// --------------------------------------------------------------- simulated

/// A simulated MIDI system for tests (FR-36): ports appear and disappear on
/// request, and bytes are delivered to whoever has a port open. Like the
/// real one, it has no way to send MIDI out.
#[derive(Clone, Default)]
pub struct SimMidi {
    inner: Arc<Mutex<SimInner>>,
    next_id: Arc<AtomicU64>,
}

#[derive(Default)]
struct SimInner {
    ports: Vec<String>,
    /// Open connections: port → (connection ID, callback).
    open: HashMap<String, Vec<(u64, MidiCallback)>>,
}

struct SimPort {
    inner: Arc<Mutex<SimInner>>,
    port: String,
    id: u64,
}

impl MidiPort for SimPort {}

impl Drop for SimPort {
    fn drop(&mut self) {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(v) = g.open.get_mut(&self.port) {
            v.retain(|(id, _)| *id != self.id);
        }
    }
}

impl std::fmt::Debug for SimMidi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SimMidi").finish_non_exhaustive()
    }
}

impl SimMidi {
    /// A simulated MIDI system with these input ports.
    pub fn with_ports(ports: &[&str]) -> Self {
        let s = SimMidi::default();
        for p in ports {
            s.plug(p);
        }
        s
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SimInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A port appears (e.g. a USB MIDI interface plugged in).
    pub fn plug(&self, port: &str) {
        let mut g = self.lock();
        if !g.ports.iter().any(|p| p == port) {
            g.ports.push(port.to_owned());
        }
    }

    /// A port disappears; its open connections stop receiving.
    pub fn unplug(&self, port: &str) {
        let mut g = self.lock();
        g.ports.retain(|p| p != port);
        g.open.remove(port);
    }

    /// Sends `bytes` into the computer on `port` (as if a console sent
    /// them). Returns how many open connections received them.
    pub fn receive(&self, port: &str, bytes: &[u8]) -> usize {
        let mut g = self.lock();
        let Some(v) = g.open.get_mut(port) else {
            return 0;
        };
        for (_, cb) in v.iter_mut() {
            cb(bytes);
        }
        v.len()
    }

    /// Open connections on `port`.
    pub fn open_count(&self, port: &str) -> usize {
        self.lock().open.get(port).map_or(0, Vec::len)
    }
}

impl MidiSource for SimMidi {
    fn ports(&self) -> Result<Vec<String>, MidiError> {
        Ok(self.lock().ports.clone())
    }

    fn open(&self, port: &str, on_bytes: MidiCallback) -> Result<Box<dyn MidiPort>, MidiError> {
        let mut g = self.lock();
        if !g.ports.iter().any(|p| p == port) {
            return Err(MidiError(format!("no input port \"{port}\"")));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        g.open
            .entry(port.to_owned())
            .or_default()
            .push((id, on_bytes));
        Ok(Box::new(SimPort {
            inner: self.inner.clone(),
            port: port.to_owned(),
            id,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(channel: u8, program: u8) -> ProgramChange {
        ProgramChange { channel, program }
    }

    #[test]
    fn program_changes_with_running_status() {
        let mut p = MidiParser::new();
        // Program 5 on channel 1, then 6 and 7 by running status.
        assert_eq!(p.feed(&[0xC0, 5, 6, 7]), [pc(1, 5), pc(1, 6), pc(1, 7)]);
        // Channel 16.
        assert_eq!(p.feed(&[0xCF, 127]), [pc(16, 127)]);
    }

    #[test]
    fn everything_else_is_skipped() {
        let mut p = MidiParser::new();
        // Bank select (CC 0 and 32) then the program change: only the PC.
        assert_eq!(p.feed(&[0xB2, 0, 1, 32, 0, 0xC2, 9]), [pc(3, 9)]);
        // Notes with running status, a pitch bend, channel pressure.
        assert!(p
            .feed(&[0x90, 60, 100, 62, 100, 0xE0, 0, 64, 0xD0, 50])
            .is_empty());
        // SysEx data (a status byte would end it, as in MIDI 1.0), then a PC.
        assert_eq!(
            p.feed(&[0xF0, 0x43, 0x10, 12, 0x7F, 0xF7, 0xC4, 2]),
            [pc(5, 2)]
        );
        // Clock bytes in the middle of a program change.
        assert_eq!(p.feed(&[0xC1, 0xF8, 3, 0xFE]), [pc(2, 3)]);
        // Song position (system common) cancels running status.
        assert_eq!(p.feed(&[0xC1, 4, 0xF2, 1, 2, 5]), [pc(2, 4)]);
        // Data with no status at all.
        let mut q = MidiParser::new();
        assert!(q.feed(&[1, 2, 3]).is_empty());
        // Split across calls.
        assert!(q.feed(&[0xC7]).is_empty());
        assert_eq!(q.feed(&[42]), [pc(8, 42)]);
    }

    #[test]
    fn names_and_actions() {
        assert_eq!(program_marker_name(0), "Program 1");
        assert_eq!(program_marker_name(127), "Program 128");
        assert_eq!(MidiAction::default(), MidiAction::Marker);
        assert_eq!(
            serde_json::to_string(&MidiAction::SongStart).unwrap(),
            "\"song_start\""
        );
    }
}
