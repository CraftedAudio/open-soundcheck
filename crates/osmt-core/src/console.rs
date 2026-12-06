// SPDX-License-Identifier: GPL-3.0-or-later

//! Console connection settings in the show config (FR-28, v2).
//!
//! The clients that talk to consoles live in the `osmt-console` crate; the
//! show only remembers which console and where.

use serde::{Deserialize, Serialize};

/// A console family the app can read channel names from (FR-28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ConsoleKind {
    /// Behringer X32 or Midas M32 (OSC over UDP, port 10023).
    #[default]
    #[serde(rename = "x32")]
    X32,
    /// Behringer Wing (OSC over UDP, port 2223).
    #[serde(rename = "wing")]
    Wing,
    /// Yamaha TF, QL, CL, DM3 or DM7 (text protocol over TCP, port 49280).
    #[serde(rename = "yamaha")]
    Yamaha,
    /// Allen & Heath dLive (MIDI over TCP, port 51325 on the MixRack; v0.4).
    #[serde(rename = "dlive")]
    DLive,
    /// Allen & Heath Avantis (MIDI over TCP, port 51325; v0.4).
    #[serde(rename = "avantis")]
    Avantis,
}

impl ConsoleKind {
    /// Every console kind, in menu order.
    pub const ALL: [ConsoleKind; 5] = [
        ConsoleKind::X32,
        ConsoleKind::Wing,
        ConsoleKind::Yamaha,
        ConsoleKind::DLive,
        ConsoleKind::Avantis,
    ];

    /// Name shown in the app and the CLI.
    pub fn label(self) -> &'static str {
        match self {
            ConsoleKind::X32 => "Behringer X32 / Midas M32",
            ConsoleKind::Wing => "Behringer Wing",
            ConsoleKind::Yamaha => "Yamaha TF / QL / CL / DM3 / DM7",
            ConsoleKind::DLive => "Allen & Heath dLive",
            ConsoleKind::Avantis => "Allen & Heath Avantis",
        }
    }

    /// The value used in the show file and on the command line.
    pub fn key(self) -> &'static str {
        match self {
            ConsoleKind::X32 => "x32",
            ConsoleKind::Wing => "wing",
            ConsoleKind::Yamaha => "yamaha",
            ConsoleKind::DLive => "dlive",
            ConsoleKind::Avantis => "avantis",
        }
    }

    /// Parses [`key`](Self::key) (case ignored; `m32` is accepted for X32).
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "x32" | "m32" => Some(ConsoleKind::X32),
            "wing" => Some(ConsoleKind::Wing),
            "yamaha" => Some(ConsoleKind::Yamaha),
            "dlive" => Some(ConsoleKind::DLive),
            "avantis" => Some(ConsoleKind::Avantis),
            _ => None,
        }
    }

    /// The console's control port.
    pub fn default_port(self) -> u16 {
        match self {
            ConsoleKind::X32 => 10023,
            ConsoleKind::Wing => 2223,
            ConsoleKind::Yamaha => 49280,
            ConsoleKind::DLive | ConsoleKind::Avantis => 51325,
        }
    }

    /// Whether the console speaks Allen & Heath's MIDI over TCP (v0.4).
    pub fn is_allen_heath(self) -> bool {
        matches!(self, ConsoleKind::DLive | ConsoleKind::Avantis)
    }

    /// The console's base MIDI channel when none is set: 1 for dLive, 12
    /// for Avantis (their factory settings); 1 for the others, which do not
    /// use one.
    pub fn default_midi_channel(self) -> u8 {
        match self {
            ConsoleKind::Avantis => 12,
            _ => 1,
        }
    }
}

/// Lowest and highest base MIDI channel on an Allen & Heath console.
pub const MIDI_CHANNELS: std::ops::RangeInclusive<u8> = 1..=12;

/// The console the show reads names from (`console` in the show config;
/// `allen_heath` for dLive and Avantis, so that version 0.3, which does not
/// know those kinds, still opens the show: see [`crate::Show`]).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConsoleSettings {
    /// Console family.
    #[serde(default)]
    pub kind: ConsoleKind,
    /// IP address or host name, optionally with `:port`.
    #[serde(default)]
    pub address: String,
    /// Place a marker on each scene recall while recording (Milestone 16).
    #[serde(default)]
    pub markers_on_scene_recall: bool,
    /// Allen & Heath: the console's base MIDI channel, 1–12 (v0.4). `None`
    /// means the kind's default ([`ConsoleKind::default_midi_channel`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub midi_channel: Option<u8>,
}

impl ConsoleSettings {
    /// Settings for the console `kind` at `address`, everything else at
    /// its default.
    pub fn new(kind: ConsoleKind, address: &str) -> Self {
        ConsoleSettings {
            kind,
            address: address.to_owned(),
            ..ConsoleSettings::default()
        }
    }

    /// The base MIDI channel to use (1–12): the one set, or the kind's
    /// default.
    pub fn midi_channel(&self) -> u8 {
        self.midi_channel
            .filter(|c| MIDI_CHANNELS.contains(c))
            .unwrap_or_else(|| self.kind.default_midi_channel())
    }

    /// Trims the address and drops a MIDI channel that is out of range or
    /// on a console that does not use one.
    pub fn repair(&mut self) {
        self.address = self.address.trim().to_owned();
        if !self.kind.is_allen_heath()
            || !self
                .midi_channel
                .is_some_and(|c| MIDI_CHANNELS.contains(&c))
        {
            self.midi_channel = None;
        }
    }
}

/// How the show's console is written to and read from JSON: kinds that
/// version 0.3 knows go under `console`, Allen & Heath under `allen_heath`
/// (which 0.3 ignores), so every v0.4 show and session still opens in 0.3
/// (docs/decisions.md, 2026-12-05).
pub(crate) mod wire {
    use super::ConsoleSettings;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize, Default)]
    struct Wire {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        console: Option<ConsoleSettings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allen_heath: Option<ConsoleSettings>,
    }

    pub fn serialize<S: Serializer>(c: &Option<ConsoleSettings>, s: S) -> Result<S::Ok, S::Error> {
        let mut w = Wire::default();
        match c {
            Some(c) if c.kind.is_allen_heath() => {
                let mut c = c.clone();
                c.midi_channel = Some(c.midi_channel());
                w.allen_heath = Some(c);
            }
            Some(c) => {
                let mut c = c.clone();
                c.midi_channel = None;
                w.console = Some(c);
            }
            None => {}
        }
        w.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<ConsoleSettings>, D::Error> {
        let w = Wire::deserialize(d)?;
        // `allen_heath` wins: when 0.3 saves the show it keeps `console`
        // as it was and drops `allen_heath`, so both are only present in a
        // file v0.4 wrote by hand or merged.
        Ok(w.allen_heath.or(w.console))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        for k in ConsoleKind::ALL {
            assert_eq!(ConsoleKind::from_key(k.key()), Some(k));
            let json = serde_json::to_string(&k).unwrap_or_default();
            assert_eq!(json, format!("\"{}\"", k.key()));
        }
        assert_eq!(ConsoleKind::from_key(" M32 "), Some(ConsoleKind::X32));
        assert_eq!(ConsoleKind::from_key("yamaha-tf"), None);
        assert_eq!(ConsoleKind::from_key("dLive"), Some(ConsoleKind::DLive));
    }

    #[test]
    fn midi_channels_default_by_kind_and_stay_in_range() {
        let mut s = ConsoleSettings::new(ConsoleKind::Avantis, " 10.0.0.9 ");
        assert_eq!(s.midi_channel(), 12);
        s.kind = ConsoleKind::DLive;
        assert_eq!(s.midi_channel(), 1);
        s.midi_channel = Some(13);
        assert_eq!(s.midi_channel(), 1, "out of range: the default");
        s.repair();
        assert_eq!((s.midi_channel, s.address.as_str()), (None, "10.0.0.9"));
        s.midi_channel = Some(4);
        s.repair();
        assert_eq!(s.midi_channel(), 4);
        s.kind = ConsoleKind::X32;
        s.repair();
        assert_eq!(s.midi_channel, None, "only A&H consoles use one");
    }
}
