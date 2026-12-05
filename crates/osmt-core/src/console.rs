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
}

impl ConsoleKind {
    /// Every console kind, in menu order.
    pub const ALL: [ConsoleKind; 3] = [ConsoleKind::X32, ConsoleKind::Wing, ConsoleKind::Yamaha];

    /// Name shown in the app and the CLI.
    pub fn label(self) -> &'static str {
        match self {
            ConsoleKind::X32 => "Behringer X32 / Midas M32",
            ConsoleKind::Wing => "Behringer Wing",
            ConsoleKind::Yamaha => "Yamaha TF / QL / CL / DM3 / DM7",
        }
    }

    /// The value used in the show file and on the command line.
    pub fn key(self) -> &'static str {
        match self {
            ConsoleKind::X32 => "x32",
            ConsoleKind::Wing => "wing",
            ConsoleKind::Yamaha => "yamaha",
        }
    }

    /// Parses [`key`](Self::key) (case ignored; `m32` is accepted for X32).
    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "x32" | "m32" => Some(ConsoleKind::X32),
            "wing" => Some(ConsoleKind::Wing),
            "yamaha" => Some(ConsoleKind::Yamaha),
            _ => None,
        }
    }

    /// The console's control port.
    pub fn default_port(self) -> u16 {
        match self {
            ConsoleKind::X32 => 10023,
            ConsoleKind::Wing => 2223,
            ConsoleKind::Yamaha => 49280,
        }
    }
}

/// The console the show reads names from (`console` in the show config).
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
    }
}
