// SPDX-License-Identifier: GPL-3.0-or-later

//! The remote (FR-17, SPEC "Remote control") inside the controller: starts
//! and stops the OSC and phone servers, runs their commands through the same
//! controller methods as the app's buttons, logs them with the sender and
//! publishes the status they read. Nothing here touches the audio callback
//! or the disk writer (NFR-01): the servers run on their own threads and
//! the commands run in [`Controller::tick`].

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver};
use osmt_core::setlist::bpm_text;
use osmt_core::MarkerSource;
use osmt_engine::BackupState;
use osmt_remote::{
    generate_pin, generate_share_code, valid_pin, valid_share_code, BackupStatus, MarkerStatus,
    OscConfig, OscServer, RemoteCommand, RemoteMessage, RemoteRequest, RemoteStatus, SetlistStatus,
    ShareBoard, StatusBoard, TransportMode, WakeFn, WebConfig, WebServer,
};

use super::{msg, AppResult, Controller, Mode};
use crate::settings::RemoteSettings;

/// How often the status for remotes is refreshed (the phone polls 4 times
/// a second, OSC subscribers get updates every 250 ms).
const PUBLISH_INTERVAL: Duration = Duration::from_millis(100);
/// How long a note (e.g. a refused command) stays in the remote status.
const NOTE_FOR: Duration = Duration::from_secs(5);
/// Most remote commands run in one tick; the rest wait for the next.
const MAX_PER_TICK: usize = 64;
/// Longest marker name taken from a remote, in characters.
const MAX_MARKER_NAME: usize = 100;

/// Whether the remote is listening, for the Options window and status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteState {
    /// Switched off: no port is open.
    Off,
    /// Listening.
    On {
        /// OSC address and port (UDP).
        osc: SocketAddr,
        /// Phone page address and port (TCP).
        web: SocketAddr,
    },
    /// Switched on, but it could not start (e.g. a port is in use).
    Failed(String),
}

pub(super) struct Link {
    // Dropped first: the servers stop before the channel goes away.
    /// OSC, when the remote's commands are on.
    osc: Option<OscServer>,
    /// The phone page (remote on) and the Files page (Share on).
    pub(super) web: WebServer,
    rx: Receiver<RemoteRequest>,
    board: StatusBoard,
    /// What Share offers (FR-43).
    pub(super) share: ShareBoard,
}

/// The controller's remote part.
pub(super) struct RemoteCtl {
    pub(super) link: Option<Link>,
    pub(super) error: Option<String>,
    bind: IpAddr,
    wake: Arc<OnceLock<WakeFn>>,
    note: Option<(RemoteMessage, Instant)>,
    next_note: u64,
    published: Option<Instant>,
}

impl Default for RemoteCtl {
    fn default() -> Self {
        RemoteCtl {
            link: None,
            error: None,
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            wake: Arc::new(OnceLock::new()),
            note: None,
            next_note: 1,
            published: None,
        }
    }
}

impl Controller {
    /// Sets what wakes the window when a remote command arrives (the app
    /// passes its repaint request). Only the first call counts.
    pub fn set_remote_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        let _ = self.remote.wake.set(Arc::new(wake));
    }

    /// What wakes the window (set by [`set_remote_wake`](Self::set_remote_wake));
    /// also used for console events.
    pub(super) fn wake_cell(&self) -> Arc<OnceLock<WakeFn>> {
        Arc::clone(&self.remote.wake)
    }

    /// The address the remote listens on: all IPv4 interfaces (SPEC), or
    /// loopback in tests. Takes effect at the next start.
    pub fn set_remote_bind(&mut self, ip: IpAddr) {
        self.remote.bind = ip;
    }

    /// Whether the remote is listening.
    pub fn remote_state(&self) -> RemoteState {
        if !self.settings.remote.enabled {
            return RemoteState::Off;
        }
        match (&self.remote.link, &self.remote.error) {
            (
                Some(Link {
                    osc: Some(osc),
                    web,
                    ..
                }),
                _,
            ) => RemoteState::On {
                osc: osc.local_addr(),
                web: web.local_addr(),
            },
            (_, Some(e)) => RemoteState::Failed(e.clone()),
            _ => RemoteState::Off,
        }
    }

    /// Switches the remote on or off and remembers it. Switching on makes a
    /// PIN if there is none. A start failure (e.g. a port in use) is shown
    /// by [`remote_state`](Self::remote_state) and as an error message.
    pub fn set_remote_enabled(&mut self, on: bool) {
        self.edit_settings(|s| s.remote.enabled = on);
        self.restart_remote();
    }

    /// Changes the remote settings (ports, PIN, phone address, Share and
    /// its code), saves them and restarts the servers if needed. A PIN must
    /// be 4 digits, a share code 6 letters and digits.
    pub fn edit_remote(&mut self, f: impl FnOnce(&mut RemoteSettings)) -> AppResult<()> {
        let mut r = self.settings.remote.clone();
        f(&mut r);
        if let Some(pin) = &r.pin {
            if !valid_pin(pin) {
                return msg("The PIN must be 4 digits.");
            }
        }
        if let Some(code) = &mut r.share_code {
            if !valid_share_code(code) {
                return msg("The share code must be 6 letters and digits (no I, L, O, 0 or 1).");
            }
            *code = code.trim().to_ascii_uppercase();
        }
        if r == self.settings.remote {
            return Ok(());
        }
        let restart = r.enabled != self.settings.remote.enabled
            || r.osc_port != self.settings.remote.osc_port
            || r.web_port != self.settings.remote.web_port
            || r.pin != self.settings.remote.pin
            || r.share != self.settings.remote.share
            || r.share_code != self.settings.remote.share_code;
        self.edit_settings(|s| s.remote = r);
        if restart {
            self.restart_remote();
        }
        Ok(())
    }

    /// Starts the remote and Share as the settings say, else stops them.
    /// Called at startup and after every change. OSC runs with the remote;
    /// the web server with the remote or Share (FR-43).
    pub fn restart_remote(&mut self) {
        // Stop first, so the ports are free for the new servers.
        self.remote.link = None;
        self.remote.error = None;
        self.remote.published = None;
        let (remote_on, share_on) = (self.settings.remote.enabled, self.settings.remote.share);
        if !remote_on && !share_on {
            return;
        }
        if remote_on && !self.settings.remote.pin.as_deref().is_some_and(valid_pin) {
            let pin = generate_pin();
            self.edit_settings(|s| s.remote.pin = Some(pin));
        }
        if share_on
            && !self
                .settings
                .remote
                .share_code
                .as_deref()
                .is_some_and(valid_share_code)
        {
            let code = generate_share_code();
            self.edit_settings(|s| s.remote.share_code = Some(code));
        }
        let r = self.settings.remote.clone();
        let pin = r.pin.clone().filter(|_| remote_on);
        let share_code = r.share_code.clone().filter(|_| share_on);
        let (tx, rx) = unbounded();
        let board = StatusBoard::new();
        let share = ShareBoard::new();
        let cell = Arc::clone(&self.remote.wake);
        let wake: WakeFn = Arc::new(move || {
            if let Some(w) = cell.get() {
                w();
            }
        });
        let osc = if remote_on {
            OscServer::start(
                &OscConfig {
                    bind: self.remote.bind,
                    port: r.osc_port,
                    ..OscConfig::default()
                },
                tx.clone(),
                board.clone(),
                Arc::clone(&wake),
            )
            .map(Some)
        } else {
            Ok(None)
        };
        let started = osc.and_then(|osc| {
            let web = WebServer::start_shared(
                &WebConfig {
                    bind: self.remote.bind,
                    port: r.web_port,
                    pin,
                    share_code,
                    lockout: Duration::from_secs(60),
                },
                tx,
                board.clone(),
                share.clone(),
                wake,
            )?;
            Ok((osc, web))
        });
        match started {
            Ok((osc, web)) => {
                if let Some(osc) = &osc {
                    self.info(format!(
                        "Remote on: phone page on TCP port {}, OSC on UDP port {}.",
                        web.local_addr().port(),
                        osc.local_addr().port()
                    ));
                }
                if share_on {
                    self.info(format!(
                        "Share on: Files page on TCP port {}.",
                        web.local_addr().port()
                    ));
                }
                self.remote.link = Some(Link {
                    osc,
                    web,
                    rx,
                    board,
                    share,
                });
                self.publish_remote(Instant::now());
                self.refresh_share(true);
            }
            Err(e) => {
                let what = if remote_on { "Remote" } else { "Share" };
                let text = format!("{what} could not start: {e}");
                self.error(text.clone());
                self.remote.error = Some(text);
            }
        }
    }

    /// Runs waiting remote commands and refreshes the remote status
    /// (called from [`tick`](Self::tick)).
    pub(super) fn remote_tick(&mut self, now: Instant) {
        self.share_tick(now);
        let Some(link) = &self.remote.link else {
            return;
        };
        let requests: Vec<RemoteRequest> = link.rx.try_iter().take(MAX_PER_TICK).collect();
        let ran = !requests.is_empty();
        for req in requests {
            self.run_remote(req);
        }
        if self
            .remote
            .note
            .as_ref()
            .is_some_and(|(_, at)| now.duration_since(*at) >= NOTE_FOR)
        {
            self.remote.note = None;
        }
        let due = self
            .remote
            .published
            .is_none_or(|t| now.duration_since(t) >= PUBLISH_INTERVAL);
        if ran || due {
            self.publish_remote(now);
        }
    }

    /// Runs one remote command like the matching button and logs it with
    /// the sender. A refused command is also shown on the remotes.
    fn run_remote(&mut self, req: RemoteRequest) {
        use RemoteCommand as C;
        let recording = self.is_recording();
        // The transport buttons are greyed out while recording; so are
        // their remote versions.
        let not_recording = || -> AppResult<()> {
            if recording {
                msg("not while recording.")
            } else {
                Ok(())
            }
        };
        let label = command_label(&req.command);
        // Taps come several a second: not logged one by one.
        let quiet = matches!(req.command, C::Tap | C::TappedBpm(_));
        let result = match req.command {
            C::Play => not_recording().and_then(|()| self.play()),
            C::Pause => not_recording().map(|()| self.pause()),
            C::TogglePlay => not_recording().and_then(|()| self.toggle_play()),
            C::GoToStart => not_recording().map(|()| self.return_to_start()),
            C::PrevMarker => not_recording().map(|()| self.prev_marker()),
            C::NextMarker => not_recording().map(|()| self.next_marker()),
            C::ToggleLoop => not_recording().map(|()| self.toggle_loop()),
            C::AddMarker(name) => self.add_marker_from(name.as_deref(), MarkerSource::Remote),
            C::Record => self.record().map(|_| ()),
            C::Splice => self.splice(),
            // Confirmed by the remote (phone: held 1 s; OSC: argument 1).
            C::StopRecording => self.stop_recording(),
            C::AutoMarkers(on) => {
                self.set_auto_markers_on(on);
                Ok(())
            }
            C::Go => self.go().map(|_| ()),
            C::NextSong(n) => self.pick_next_song_number(n),
            C::Tap => {
                self.tap();
                Ok(())
            }
            C::TappedBpm(bpm) => self.set_tapped_bpm(bpm),
            C::Click(on) => self.set_click_on(on),
            C::ClickTempo(bpm) => self.set_click_bpm(bpm),
            C::SectionTempo(bpm) => self.set_section_bpm(bpm).map(|_| ()),
            C::RenameMarker { id, name } => match clean_marker_name(Some(&name)) {
                Some(n) => self.rename_marker(id, &n),
                None => msg("A marker needs a name."),
            },
            C::DeleteMarker(id) => self.delete_marker(id),
            C::GoToMarker(id) => not_recording().and_then(|()| self.go_to_marker(id)),
            C::Preflight => self.preflight(),
            C::ScheduleSkip => self.skip_schedule(),
        };
        match result {
            Ok(()) if quiet => {}
            Ok(()) => self.info(format!("Remote ({}): {label}.", req.from)),
            Err(e) => {
                let why = lower_first(&e.to_string());
                self.warn(format!("Remote ({}): {label} refused: {why}", req.from));
                self.remote_note(format!("{label} refused: {why}"));
            }
        }
    }

    /// Shows `text` on every remote for a few seconds.
    fn remote_note(&mut self, text: String) {
        let id = self.remote.next_note;
        self.remote.next_note += 1;
        self.remote.note = Some((RemoteMessage { id, text }, Instant::now()));
    }

    fn publish_remote(&mut self, now: Instant) {
        let Some(link) = &self.remote.link else {
            return;
        };
        link.board.set(self.remote_status());
        self.remote.published = Some(now);
    }

    /// What remotes see now.
    pub fn remote_status(&self) -> RemoteStatus {
        let rate = f64::from(self.timeline_rate().max(1));
        let pos = self.position();
        let mode = match self.mode() {
            Mode::Idle => TransportMode::Stopped,
            Mode::Playing => TransportMode::Playing,
            Mode::Recording => TransportMode::Recording,
        };
        let take = self.session.as_ref().and_then(|s| {
            if self.is_recording() {
                s.takes.last()
            } else {
                s.take_at(pos.min(s.timeline_length().saturating_sub(1)))
            }
            .map(|t| t.id)
        });
        let status = |s: &osmt_core::Session, m: &osmt_core::Marker| {
            let at = s.marker_timeline_position(m)?;
            Some(MarkerStatus {
                id: m.id,
                name: m.name.clone(),
                time: at as f64 / rate,
                bpm: m.bpm,
                time_sig: m.time_sig,
            })
        };
        let mut markers: Vec<MarkerStatus> = self
            .session
            .as_ref()
            .map(|s| s.markers.iter().filter_map(|m| status(s, m)).collect())
            .unwrap_or_default();
        markers.sort_by(|a, b| a.time.total_cmp(&b.time).then(a.id.cmp(&b.id)));
        let section = self
            .session
            .as_ref()
            .and_then(|s| status(s, s.section_at(pos)?));
        let last_marker = self
            .session
            .as_ref()
            .and_then(|s| status(s, s.markers.iter().max_by_key(|m| m.id)?));
        RemoteStatus {
            mode,
            position: pos as f64 / rate,
            take,
            recording_time: self.record_elapsed().map(|d| d.as_secs_f64()),
            disk_time_left: self.disk.map(|d| d.seconds_left),
            backup: match self.backup_state() {
                BackupState::Off => BackupStatus::Off,
                BackupState::Ok => BackupStatus::Ok,
                BackupState::Behind => BackupStatus::Behind,
                BackupState::Stopped => BackupStatus::Stopped,
            },
            backup_disk_time_left: self.backup_disk().map(|d| d.seconds_left),
            dropouts: self.dropout_frames,
            looping: self.loop_range.is_some(),
            auto_markers: self.auto_markers_on(),
            setlist: self.setlist_status(),
            show: self.show.name.clone(),
            markers,
            section,
            last_marker,
            message: self.remote.note.as_ref().map(|(m, _)| m.clone()),
            clock: self.clock_status(),
            preflight: self.preflight_status(),
            schedule: self.schedule_status(),
        }
    }
}

impl Controller {
    /// The setlist and pacing as remotes see them (FR-29, FR-30).
    pub fn setlist_status(&self) -> SetlistStatus {
        let Some(setlist) = self.setlist() else {
            return SetlistStatus {
                tapped_bpm: self.tapped_bpm(),
                click: self.click_on(),
                click_bpm: self.click_tempo().map(|t| t.bpm),
                click_available: self.click_problem().is_none(),
                ..SetlistStatus::default()
            };
        };
        let pace = self.pacing();
        let current = self.current_song();
        let next = self.next_song();
        let ahead = pace.as_ref().and_then(|p| p.ahead_s);
        SetlistStatus {
            songs: setlist.songs.iter().map(|s| s.name.clone()).collect(),
            current: current.map(|s| s.name.clone()),
            next: next.map(|s| s.name.clone()),
            next_number: next
                .and_then(|s| setlist.position(s.id))
                .map(|i| i as u32 + 1),
            next_picked: self.picked_song().is_some(),
            waiting_for_go: self.waiting_for_go(),
            song_time: pace
                .as_ref()
                .filter(|p| p.current.is_some())
                .map(|p| p.elapsed_s),
            song_target: current.and_then(|s| s.target_s).map(f64::from),
            ahead,
            pacing: ahead
                .map(osmt_core::setlist::ahead_text)
                .unwrap_or_default(),
            bpm: self.tap_song().and_then(|s| s.bpm),
            tapped_bpm: self.tapped_bpm(),
            click: self.click_on(),
            click_bpm: self.click_tempo().map(|t| t.bpm),
            click_available: self.click_problem().is_none(),
        }
    }
}

/// A marker name from a remote: trimmed and capped; empty means none.
pub(super) fn clean_marker_name(name: Option<&str>) -> Option<String> {
    let n: String = name?.trim().chars().take(MAX_MARKER_NAME).collect();
    let n = n.trim_end().to_string();
    (!n.is_empty()).then_some(n)
}

/// How a command is named in the log, e.g. `Add marker "Chorus"`.
fn command_label(c: &RemoteCommand) -> String {
    use RemoteCommand as C;
    match c {
        C::Play => "Play".into(),
        C::Pause => "Pause".into(),
        C::TogglePlay => "Play/pause".into(),
        C::GoToStart => "Go to start".into(),
        C::PrevMarker => "Previous marker".into(),
        C::NextMarker => "Next marker".into(),
        C::ToggleLoop => "Loop".into(),
        C::AddMarker(None) => "Add marker".into(),
        C::AddMarker(Some(n)) => match clean_marker_name(Some(n)) {
            Some(n) => format!("Add marker \"{n}\""),
            None => "Add marker".into(),
        },
        C::Record => "Record".into(),
        C::Splice => "Splice".into(),
        C::StopRecording => "Stop recording".into(),
        C::AutoMarkers(true) => "Auto-markers on".into(),
        C::AutoMarkers(false) => "Auto-markers off".into(),
        C::Go => "Go".into(),
        C::NextSong(None) => "Next song: in order".into(),
        C::NextSong(Some(n)) => format!("Next song: {n}"),
        C::Tap => "Tap".into(),
        C::TappedBpm(bpm) => format!("Tapped {} BPM", bpm_text(*bpm)),
        C::Click(true) => "Click on".into(),
        C::Click(false) => "Click off".into(),
        C::ClickTempo(bpm) => format!("Click tempo {} BPM", bpm_text(*bpm)),
        C::SectionTempo(bpm) => format!("Section tempo {} BPM", bpm_text(*bpm)),
        C::RenameMarker { name, .. } => format!(
            "Rename marker to \"{}\"",
            clean_marker_name(Some(name)).unwrap_or_default()
        ),
        C::DeleteMarker(_) => "Delete marker".into(),
        C::GoToMarker(_) => "Go to marker".into(),
        C::Preflight => "Preflight".into(),
        C::ScheduleSkip => "Skip today's schedule".into(),
    }
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_names_from_remotes_are_cleaned() {
        assert_eq!(clean_marker_name(None), None);
        assert_eq!(clean_marker_name(Some("   ")), None);
        assert_eq!(clean_marker_name(Some("  Chorus ")), Some("Chorus".into()));
        let long = "x".repeat(300);
        assert_eq!(clean_marker_name(Some(&long)).map(|n| n.len()), Some(100));
        assert_eq!(
            command_label(&RemoteCommand::AddMarker(Some(" Solo ".into()))),
            "Add marker \"Solo\""
        );
        assert_eq!(lower_first("Not recording."), "not recording.");
    }
}
