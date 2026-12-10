// SPDX-License-Identifier: GPL-3.0-or-later

//! Sharing to phones in the controller (FR-43, NFR-13).
//!
//! - **Share** (Options → Remote) runs the web server's Files page with its
//!   own share code, even with the remote's commands off.
//! - **The list** is made here, from the open recording folder only: each
//!   bounce folder the app makes (`Exports/Mix …`) with its finished MP3,
//!   FLAC and WAV files, and the show reports the app writes
//!   (`Reports/Show report ….html`). `.part` files are never listed. The
//!   server serves only this list, by number.
//! - **Recording** empties the list and cuts running downloads off at the
//!   Record press; they are allowed again after the stop.
//! - Downloads are logged in the messages with the phone's address.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use osmt_remote::{files_url, generate_share_code, ShareGroup, ShareKind, ShareList, SharedFile};

use super::{AppResult, Controller};

/// How often the list is read again while Share is on.
const REFRESH: Duration = Duration::from_secs(5);
/// Audio files offered from a bounce folder.
const AUDIO: [&str; 3] = ["mp3", "flac", "wav"];

/// Whether Share is running, for the Options window and status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareState {
    /// Switched off.
    Off,
    /// The Files page is served.
    On {
        /// The web server's address and port.
        web: SocketAddr,
        /// The share code.
        code: String,
    },
    /// Switched on, but the server could not start.
    Failed(String),
}

/// The controller's share part.
#[derive(Debug, Default)]
pub(super) struct ShareCtl {
    /// Audio lengths by path, with the size and time they were read at.
    lengths: HashMap<PathBuf, (u64, Option<SystemTime>, Option<f64>)>,
    refreshed: Option<Instant>,
    folder: Option<PathBuf>,
}

impl Controller {
    /// Whether Share is running.
    pub fn share_state(&self) -> ShareState {
        let s = &self.settings.remote;
        if !s.share {
            return ShareState::Off;
        }
        match (&self.remote.link, &self.remote.error) {
            (Some(l), _) => ShareState::On {
                web: l.web.local_addr(),
                code: s.share_code.clone().unwrap_or_default(),
            },
            (None, Some(e)) => ShareState::Failed(e.clone()),
            (None, None) => ShareState::Off,
        }
    }

    /// Switches Share on or off and remembers it; switching on makes a
    /// share code if there is none (FR-43).
    pub fn set_share_enabled(&mut self, on: bool) {
        if on != self.settings.remote.share {
            self.edit_settings(|s| s.remote.share = on);
            self.restart_remote();
        }
    }

    /// A new random share code; phones must enter it again.
    pub fn new_share_code(&mut self) -> AppResult<()> {
        let code = generate_share_code();
        self.edit_remote(|r| r.share_code = Some(code))
    }

    /// The Files page link with the code (for the QR code), on the chosen
    /// one of this computer's addresses `ips` (see
    /// [`lan_addresses`](osmt_remote::lan_addresses)); `None` when Share is
    /// off or there is no address.
    pub fn share_link(&self, ips: &[Ipv4Addr]) -> Option<String> {
        let ShareState::On { web, code } = self.share_state() else {
            return None;
        };
        let chosen = self.settings.remote.address;
        let ip: Ipv4Addr = chosen
            .filter(|c| ips.contains(c))
            .or_else(|| ips.first().copied())?;
        Some(files_url(IpAddr::V4(ip), web.port(), &code))
    }

    /// What the Files page offers now (empty without a recording folder).
    pub fn share_list(&mut self) -> ShareList {
        let Some(root) = self.folder.as_ref().map(|f| f.root().to_path_buf()) else {
            return ShareList::default();
        };
        let mut groups = Vec::new();
        // Bounce folders, newest first.
        let mut mixes: Vec<(SystemTime, PathBuf, String)> =
            read_dir(&root.join(osmt_core::EXPORTS_DIR))
                .into_iter()
                .filter(|(p, name)| name.starts_with("Mix ") && p.is_dir())
                .map(|(p, name)| (modified(&p).unwrap_or(SystemTime::UNIX_EPOCH), p, name))
                .collect();
        mixes.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.2.cmp(&a.2)));
        for (_, dir, name) in mixes {
            let mut files: Vec<SharedFile> = read_dir(&dir)
                .into_iter()
                .filter(|(p, n)| is_audio(n) && p.is_file())
                .filter_map(|(p, n)| self.shared_file(p, n, true))
                .collect();
            files.sort_by(|a, b| a.name.cmp(&b.name));
            if !files.is_empty() {
                groups.push(ShareGroup {
                    kind: ShareKind::Bounce,
                    name,
                    files,
                });
            }
        }
        // Show reports, newest first.
        let mut reports: Vec<(SystemTime, SharedFile)> =
            read_dir(&root.join(osmt_core::REPORTS_DIR))
                .into_iter()
                .filter(|(p, n)| {
                    n.starts_with("Show report ") && n.ends_with(".html") && p.is_file()
                })
                .filter_map(|(p, n)| {
                    let t = modified(&p).unwrap_or(SystemTime::UNIX_EPOCH);
                    self.shared_file(p, n, false).map(|f| (t, f))
                })
                .collect();
        reports.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.name.cmp(&a.1.name)));
        if !reports.is_empty() {
            groups.push(ShareGroup {
                kind: ShareKind::Report,
                name: "Show reports".into(),
                files: reports.into_iter().map(|(_, f)| f).collect(),
            });
        }
        ShareList { groups }
    }

    fn shared_file(&mut self, path: PathBuf, name: String, audio: bool) -> Option<SharedFile> {
        let meta = std::fs::metadata(&path).ok()?;
        let size = meta.len();
        let time = meta.modified().ok();
        let length_s = if audio {
            match self.share.lengths.get(&path) {
                Some(&(s, t, l)) if s == size && t == time => l,
                _ => {
                    let l = osmt_engine::probe(&path)
                        .ok()
                        .and_then(|i| i.frames.map(|f| f as f64 / f64::from(i.sample_rate.max(1))));
                    self.share.lengths.insert(path.clone(), (size, time, l));
                    l
                }
            }
        } else {
            None
        };
        Some(SharedFile {
            name,
            path,
            size,
            length_s,
        })
    }

    /// Publishes the list now if `force`, else when it is due.
    pub(super) fn refresh_share(&mut self, force: bool) {
        if !self.settings.remote.share {
            return;
        }
        let folder = self.folder.as_ref().map(|f| f.root().to_path_buf());
        let now = Instant::now();
        let due = force
            || folder != self.share.folder
            || self
                .share
                .refreshed
                .is_none_or(|t| now.duration_since(t) >= REFRESH);
        if !due || self.remote.link.is_none() {
            return;
        }
        let list = self.share_list();
        if let Some(l) = &self.remote.link {
            l.share.set_list(list);
        }
        self.share.refreshed = Some(now);
        self.share.folder = folder;
    }

    /// Cuts downloads off at the Record press (NFR-13).
    pub(super) fn share_on_record(&mut self) {
        if let Some(l) = &self.remote.link {
            l.share.set_recording(true);
        }
    }

    /// Follows recording, refreshes the list and logs downloads (from
    /// [`tick`](Self::tick)).
    pub(super) fn share_tick(&mut self, _now: Instant) {
        let Some(l) = &self.remote.link else {
            return;
        };
        l.share.set_recording(self.rec.is_some());
        let log = l.share.take_log();
        for d in log {
            if d.complete {
                self.info(format!("Share: {} downloaded by {}.", d.what, d.from.ip()));
            } else {
                self.warn(format!(
                    "Share: download of {} by {} did not finish.",
                    d.what,
                    d.from.ip()
                ));
            }
        }
        self.refresh_share(false);
    }
}

fn read_dir(dir: &Path) -> Vec<(PathBuf, String)> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| Some((e.path(), e.file_name().into_string().ok()?)))
                .collect()
        })
        .unwrap_or_default()
}

fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn is_audio(name: &str) -> bool {
    !name.ends_with(".part")
        && name
            .rsplit_once('.')
            .is_some_and(|(_, e)| AUDIO.contains(&e.to_ascii_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_names() {
        assert!(is_audio("01 Opener.mp3"));
        assert!(is_audio("Show.FLAC"));
        assert!(!is_audio("01 Opener.mp3.part"));
        assert!(!is_audio("Show.mix.part"));
        assert!(!is_audio("notes.txt"));
        assert!(!is_audio("mp3"));
    }
}
