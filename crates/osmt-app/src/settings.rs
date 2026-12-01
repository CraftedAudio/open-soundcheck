// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-user app settings: last device choice (FR-02) and recent show
//! configs and recording folders (FR-13). Stored as JSON in the OS config
//! directory. A missing or unreadable file gives the defaults; this file
//! never holds anything that cannot be recreated.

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
}
