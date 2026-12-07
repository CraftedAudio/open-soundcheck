// SPDX-License-Identifier: GPL-3.0-or-later

//! MIDI program-change markers in the controller (FR-36): Options → MIDI
//! starts a listener on the chosen port; each program change on the chosen
//! channel does the chosen action while recording, through the same
//! controller and recorder methods as remote markers and Go (so the
//! double-Go rule applies). Nothing happens while not recording, and
//! nothing is ever sent to a MIDI port.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use crossbeam_channel::{unbounded, Receiver};
use osmt_core::{MarkerSource, MarkerVia};
use osmt_remote::{
    program_marker_name, MidiAction, MidiConfig, MidiEvent, MidiListener, MidiSource, MidirSource,
    ProgramChange, WakeFn,
};

use super::{msg, AppResult, Controller, GoResult};
use crate::settings::MidiSettings;

/// The MIDI input, for the status bar and the MIDI window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MidiLink {
    /// Off (or no port chosen).
    Off,
    /// Opening the port.
    Connecting(String),
    /// The port is open.
    Connected(String),
    /// The port is missing or went away; it is opened again when it
    /// returns.
    Lost {
        /// Port name.
        port: String,
        /// Why.
        reason: String,
    },
}

struct Listening {
    // Held to keep the listener running; dropping it closes the port.
    _listener: MidiListener,
    rx: Receiver<MidiEvent>,
    /// Port and channel it listens to.
    key: (String, Option<u8>),
}

/// MIDI state in the controller.
pub(super) struct MidiCtl {
    source: Arc<dyn MidiSource>,
    listening: Option<Listening>,
    link: MidiLink,
}

impl Default for MidiCtl {
    fn default() -> Self {
        MidiCtl {
            source: Arc::new(MidirSource),
            listening: None,
            link: MidiLink::Off,
        }
    }
}

impl std::fmt::Debug for MidiCtl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MidiCtl")
            .field("link", &self.link)
            .finish_non_exhaustive()
    }
}

impl Controller {
    /// Uses another MIDI system (tests: a simulated one).
    pub fn set_midi_source(&mut self, source: Arc<dyn MidiSource>) {
        self.midi.listening = None;
        self.midi.link = MidiLink::Off;
        self.midi.source = source;
        self.midi_tick();
    }

    /// The MIDI input ports present now.
    pub fn midi_ports(&self) -> Result<Vec<String>, String> {
        self.midi.source.ports().map_err(|e| e.to_string())
    }

    /// The MIDI settings (Options → MIDI).
    pub fn midi_settings(&self) -> &MidiSettings {
        &self.settings.midi
    }

    /// Changes the MIDI settings (FR-36). On needs a port; the channel is
    /// 1–16 or `None` for all. The listener follows at once.
    pub fn set_midi(&mut self, mut m: MidiSettings) -> AppResult<()> {
        m.port = m
            .port
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        if m.enabled && m.port.is_none() {
            return msg("Choose a MIDI input port first.");
        }
        if m.channel.is_some_and(|c| !(1..=16).contains(&c)) {
            return msg("The MIDI channel is 1 to 16, or all.");
        }
        self.edit_settings(|s| s.midi = m);
        self.midi_tick();
        Ok(())
    }

    /// The MIDI input's state.
    pub fn midi_link(&self) -> &MidiLink {
        &self.midi.link
    }

    /// Starts, restarts or stops the listener to match the settings, and
    /// handles its events.
    pub(super) fn midi_tick(&mut self) {
        let m = &self.settings.midi;
        let want = m
            .enabled
            .then(|| m.port.clone().map(|p| (p, m.channel)))
            .flatten();
        let have = self.midi.listening.as_ref().map(|l| l.key.clone());
        if want != have {
            self.midi.listening = None; // closes the old port
            self.midi.link = MidiLink::Off;
            if let Some(key) = want {
                self.start_midi(key);
            }
        }
        let events: Vec<MidiEvent> = match &self.midi.listening {
            Some(l) => l.rx.try_iter().collect(),
            None => return,
        };
        for e in events {
            self.on_midi_event(e);
        }
    }

    fn start_midi(&mut self, key: (String, Option<u8>)) {
        let (tx, rx) = unbounded();
        let cell: Arc<OnceLock<WakeFn>> = self.wake_cell();
        let wake: WakeFn = Arc::new(move || {
            if let Some(w) = cell.get() {
                w();
            }
        });
        let config = MidiConfig::new(key.0.clone(), key.1);
        match MidiListener::start(self.midi.source.clone(), config, tx, wake) {
            Ok(l) => {
                self.midi.link = MidiLink::Connecting(key.0.clone());
                self.midi.listening = Some(Listening {
                    _listener: l,
                    rx,
                    key,
                });
            }
            Err(e) => self.error(format!("MIDI: {e}")),
        }
    }

    fn on_midi_event(&mut self, e: MidiEvent) {
        match e {
            MidiEvent::Connected(port) => {
                if matches!(self.midi.link, MidiLink::Lost { .. }) {
                    self.info(format!("MIDI input \"{port}\" is back."));
                } else {
                    self.info(format!("MIDI input \"{port}\" open."));
                }
                self.midi.link = MidiLink::Connected(port);
            }
            MidiEvent::Lost(port, reason) => {
                self.warn(format!(
                    "MIDI input \"{port}\": {reason}. It reconnects when the port returns."
                ));
                self.midi.link = MidiLink::Lost { port, reason };
            }
            MidiEvent::Program { change, at } => {
                if let Err(e) = self.on_program_change(change, at) {
                    self.warn(format!(
                        "MIDI program {}: {e}",
                        u32::from(change.program) + 1
                    ));
                }
            }
        }
    }

    /// A program change on the chosen channel (FR-36): the chosen action
    /// while recording, nothing otherwise.
    fn on_program_change(&mut self, change: ProgramChange, at: Instant) -> AppResult<()> {
        if self.rec.is_none() {
            tracing::debug!("MIDI program change ignored: not recording");
            return Ok(());
        }
        let n = u32::from(change.program) + 1;
        let via = Some(MarkerVia::Midi);
        match self.settings.midi.action {
            MidiAction::Marker => {
                let name = program_marker_name(change.program);
                if let Some(r) = &self.recorder {
                    r.add_marker_via(name.clone(), MarkerSource::Remote, via)?;
                }
                self.info(format!("MIDI program {n}: marker \"{name}\"."));
            }
            MidiAction::SongStart => {
                if let Some(r) = &self.recorder {
                    r.song_start_via(MarkerSource::Remote, via)?;
                }
                self.info(format!("MIDI program {n}: song start."));
            }
            MidiAction::Go => {
                // The double-Go rule, timed from when the message arrived.
                if let GoResult::Started(name) = self.go_via(at, via)? {
                    self.info(format!("MIDI program {n}: Go \"{name}\"."));
                }
            }
        }
        Ok(())
    }
}
