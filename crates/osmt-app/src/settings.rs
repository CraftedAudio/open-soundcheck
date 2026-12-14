// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-user app settings: last device choice (FR-02), recent show
//! configs and recording folders (FR-13), the remote (FR-17), the
//! backup folder (FR-32), MIDI input (FR-36), the DAW export choice
//! (FR-37), the stereo mix output (FR-39) and the Big clock (FR-47). Stored as JSON in the OS config
//! directory. A missing or unreadable file gives the defaults; this file
//! never holds anything that cannot be recreated.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Entries kept in each recent list.
pub const MAX_RECENT: usize = 10;

/// App settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Last audio host, e.g. "WASAPI".
    pub host: Option<String>,
    /// Last device name.
    pub device: Option<String>,
    /// Last buffer size in frames (`None` = the driver's).
    pub buffer_frames: Option<u32>,
    /// Sample rate for new shows.
    pub sample_rate: Option<u32>,
    /// Recently used show configs, newest first.
    pub recent_shows: Vec<PathBuf>,
    /// Recently used recording folders, newest first.
    pub recent_folders: Vec<PathBuf>,
    /// Auto-splice every N minutes (FR-23; off when `None`).
    pub auto_splice_minutes: Option<f64>,
    /// Auto-splice when files reach N GB (off when `None`).
    pub auto_splice_gb: Option<f64>,
    /// OSC and phone remote (FR-17).
    pub remote: RemoteSettings,
    /// Backup copy on a second drive (FR-32).
    pub backup: BackupSettings,
    /// MIDI program-change markers (FR-36).
    pub midi: MidiSettings,
    /// DAW project export (FR-37).
    pub daw: DawSettings,
    /// Stereo mix output (FR-39).
    pub stereo: StereoSettings,
    /// Bounce choices (FR-42).
    pub bounce: BounceChoices,
    /// Show the time of day as 12-hour (`9:05:09 PM`) rather than 24-hour.
    pub clock_12h: bool,
    /// The Big clock window (FR-47).
    pub big_clock: BigClockSettings,
    /// Where scheduled recordings make their dated folders (FR-46);
    /// `None`: see [`Settings::recordings_folder`].
    pub recordings_folder: Option<PathBuf>,
}

impl Settings {
    /// The folder scheduled recordings go into (FR-46): the setting, else
    /// the parent of the last recording folder, else
    /// `Documents/Open Soundcheck MT`.
    pub fn recordings_folder(&self) -> Option<PathBuf> {
        self.recordings_folder
            .clone()
            .or_else(|| {
                self.recent_folders
                    .first()
                    .and_then(|p| p.parent())
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                directories::UserDirs::new()
                    .and_then(|u| u.document_dir().map(|d| d.join("Open Soundcheck MT")))
            })
    }
}

/// The Big clock window (FR-47): whether it is open, where, and its lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BigClockSettings {
    /// Open (it reopens at start where it was).
    pub open: bool,
    /// Its position on the desktop, in points, once moved.
    pub pos: Option<[f32; 2]>,
    /// Its inner size in points, once resized.
    pub size: Option<[f32; 2]>,
    /// Full screen.
    pub fullscreen: bool,
    /// Which lines it shows.
    pub lines: ClockLines,
}

/// The Big clock's lines, each switchable (FR-47); all on by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockLines {
    /// State and main time.
    pub main: bool,
    /// Time of day.
    pub time_of_day: bool,
    /// The current song (with a setlist).
    pub song: bool,
    /// Ahead or behind for the set (with a setlist).
    pub set: bool,
    /// The next song (with a setlist).
    pub next: bool,
    /// The warnings line (only when one applies).
    pub warnings: bool,
    /// The preflight line (v0.8, FR-45): only while a check of the latest
    /// Preflight has failed.
    pub preflight: bool,
    /// The schedule line (v0.8, FR-46): armed, countdown, waiting for
    /// signal, the silence stop.
    pub schedule: bool,
}

impl Default for ClockLines {
    fn default() -> Self {
        ClockLines {
            main: true,
            time_of_day: true,
            song: true,
            set: true,
            next: true,
            warnings: true,
            preflight: true,
            schedule: true,
        }
    }
}

/// Bounce mix choices (FR-42), remembered for the next bounce.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BounceChoices {
    /// File format (default MP3).
    pub format: osmt_core::BounceFormat,
    /// MP3 bit rate in kbps.
    pub mp3_kbps: u16,
    /// Normalize to `target_lufs` (on by default).
    pub normalize: bool,
    /// Loudness target in LUFS.
    pub target_lufs: f64,
    /// Include the click (off by default).
    pub include_click: bool,
}

impl Default for BounceChoices {
    fn default() -> Self {
        BounceChoices {
            format: osmt_core::BounceFormat::Mp3,
            mp3_kbps: osmt_core::bounce::DEFAULT_MP3_KBPS,
            normalize: true,
            target_lufs: osmt_core::bounce::DEFAULT_TARGET_LUFS,
            include_click: false,
        }
    }
}

impl BounceChoices {
    /// The engine's settings for a bounce of `range`, with out-of-range
    /// values (from a hand-edited settings file) cleaned.
    pub fn settings(&self, range: osmt_core::BounceRange) -> osmt_core::BounceSettings {
        osmt_core::BounceSettings {
            range,
            format: self.format,
            mp3_kbps: osmt_core::bounce::clean_mp3_kbps(self.mp3_kbps),
            normalize: self
                .normalize
                .then(|| osmt_core::bounce::clean_target_lufs(self.target_lufs)),
            include_click: self.include_click,
            strips: true,
        }
    }
}

/// Where the stereo mix plays (FR-39, SPEC "Mixer and stereo mix"). Kept
/// per computer; the Stereo mix switch itself is off at each start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StereoSettings {
    /// Play on a pair of the main device's outputs instead of another
    /// device.
    pub main_pair: bool,
    /// The other device's host (`None`: WASAPI when the main host is ASIO,
    /// else the default host).
    pub host: Option<String>,
    /// The other device's name (`None`: the host's default output).
    pub device: Option<String>,
    /// The pair's left channel, 1-based (default 1: outputs 1–2).
    pub left: u16,
}

impl Default for StereoSettings {
    fn default() -> Self {
        StereoSettings {
            main_pair: false,
            host: None,
            device: None,
            left: 1,
        }
    }
}

/// DAW project export choices (FR-37), remembered for the next export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DawSettings {
    /// Project format.
    pub format: osmt_core::DawFormat,
    /// Selection and section exports also write a project for their stems.
    pub with_stems: bool,
    /// Include the mix (FR-37, v0.6): on by default.
    pub include_mix: bool,
}

impl Default for DawSettings {
    fn default() -> Self {
        DawSettings {
            format: osmt_core::DawFormat::default(),
            with_stems: false,
            include_mix: true,
        }
    }
}

impl DawSettings {
    /// What a DAW export writes with these choices.
    pub fn options(&self) -> osmt_core::DawOptions {
        osmt_core::DawOptions {
            format: self.format,
            mix: self.include_mix,
        }
    }
}

/// MIDI program-change markers (FR-36, SPEC "MIDI markers"). Kept per
/// computer, like the remote: the port is this computer's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MidiSettings {
    /// Listening (off by default).
    pub enabled: bool,
    /// Input port name.
    pub port: Option<String>,
    /// MIDI channel 1–16, or `None` for all.
    pub channel: Option<u8>,
    /// What a program change does while recording.
    pub action: osmt_remote::MidiAction,
}

/// Redundant recording settings (FR-32, SPEC "Redundant recording").
/// Kept per computer, not in the show: each computer has its own drives.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupSettings {
    /// Write a backup copy (off by default).
    pub enabled: bool,
    /// The backup folder; each recording folder gets a folder with the
    /// same name inside it.
    pub folder: Option<PathBuf>,
}

impl BackupSettings {
    /// The backup folder when the backup is on and a folder is set.
    pub fn active_folder(&self) -> Option<&Path> {
        if self.enabled {
            self.folder.as_deref()
        } else {
            None
        }
    }
}

/// Remote control settings (FR-17, SPEC "Remote control").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteSettings {
    /// Listening (off by default, NFR-08). Remembered across restarts.
    pub enabled: bool,
    /// OSC UDP port.
    pub osc_port: u16,
    /// Phone page TCP port.
    pub web_port: u16,
    /// The phone page's 4-digit PIN; made when the remote is first
    /// switched on.
    pub pin: Option<String>,
    /// The address shown for the phone when the computer has several
    /// (`None`: the first one found).
    pub address: Option<Ipv4Addr>,
    /// Share bounces and reports to phones (FR-43; off by default).
    pub share: bool,
    /// The download-only share code; made when Share is first switched on.
    pub share_code: Option<String>,
}

impl Default for RemoteSettings {
    fn default() -> Self {
        RemoteSettings {
            enabled: false,
            osc_port: osmt_remote::DEFAULT_OSC_PORT,
            web_port: osmt_remote::DEFAULT_WEB_PORT,
            pin: None,
            address: None,
            share: false,
            share_code: None,
        }
    }
}

impl Settings {
    /// `<config dir>/Open Soundcheck MT/settings.json`, if the OS has a
    /// config directory.
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("org", "CraftedAudio", "Open Soundcheck MT")
            .map(|d| d.config_dir().join("settings.json"))
    }

    /// Loads settings; a missing or invalid file gives the defaults.
    pub fn load(path: &Path) -> Settings {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("ignoring invalid settings {}: {e}", path.display());
                Settings::default()
            }),
            Err(_) => Settings::default(),
        }
    }

    /// Saves settings atomically (write a temporary file, then rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// Puts a show config at the top of the recent list.
    pub fn add_recent_show(&mut self, path: &Path) {
        push_recent(&mut self.recent_shows, path);
    }

    /// Puts a recording folder at the top of the recent list.
    pub fn add_recent_folder(&mut self, path: &Path) {
        push_recent(&mut self.recent_folders, path);
    }
}

fn push_recent(list: &mut Vec<PathBuf>, path: &Path) {
    list.retain(|p| p != path);
    list.insert(0, path.to_path_buf());
    list.truncate(MAX_RECENT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_recent_lists() {
        let dir = std::env::temp_dir().join(format!("osmt-settings-{}", std::process::id()));
        let path = dir.join("sub").join("settings.json");
        assert_eq!(Settings::load(&path), Settings::default());

        let mut s = Settings {
            host: Some("Fake".into()),
            buffer_frames: Some(256),
            remote: RemoteSettings {
                enabled: true,
                osc_port: 9100,
                web_port: 8100,
                pin: Some("0427".into()),
                address: Some(Ipv4Addr::new(192, 168, 1, 20)),
                share: true,
                share_code: Some("K7M2QX".into()),
            },
            ..Settings::default()
        };
        for i in 0..12 {
            s.add_recent_folder(Path::new(&format!("f{i}")));
        }
        s.add_recent_folder(Path::new("f5"));
        assert_eq!(s.recent_folders.len(), MAX_RECENT);
        assert_eq!(s.recent_folders[0], Path::new("f5"));
        assert_eq!(s.recent_folders[1], Path::new("f11"));
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);

        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_is_off_by_default_and_old_files_load() {
        let r = Settings::default().remote;
        assert!(!r.enabled);
        assert_eq!((r.osc_port, r.web_port), (9010, 8010));
        assert_eq!(r.pin, None);
        // A v0.1 settings file has no "remote".
        let old: Settings = serde_json::from_str(r#"{"host": "ASIO"}"#).unwrap();
        assert_eq!(old.remote, RemoteSettings::default());
        let partial: Settings = serde_json::from_str(r#"{"remote": {"enabled": true}}"#).unwrap();
        assert!(partial.remote.enabled);
        assert_eq!(partial.remote.web_port, 8010);
    }
}
