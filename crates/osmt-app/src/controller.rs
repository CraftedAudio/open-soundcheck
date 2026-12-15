// SPDX-License-Identifier: GPL-3.0-or-later

//! The app's model and its link to the engine. No drawing here, so it can
//! be tested on the fake device.
//!
//! - One device is open for both directions (FR-02). Its input stream (via
//!   a [`Recorder`]) stays open so the input meters always run (FR-11).
//! - The show config being edited is separate from the recording folder's
//!   session (FR-21). Opening a recording folder loads its show snapshot;
//!   opening a show afterwards applies that show's names and channel
//!   numbers (e.g. another console) to playback and later takes.
//! - v0.1 records or plays, never both. A [`Player`] is opened on demand
//!   and dropped when recording starts or routing changes.
//! - Meters show the input while recording or idle, and each track's
//!   playback level while playing (maintainer decision).
//! - The remote (FR-17, [`remote`]) runs its commands through the same
//!   methods as the buttons, in [`Controller::tick`].
//! - The stereo mix (FR-39, [`stereo`]) is fed by the input, the play
//!   output and the player through one mix bus.

mod automark;
mod bounce;
mod click;
mod clock;
mod console;
mod grab;
mod midi;
mod play;
mod preflight;
mod preroll;
mod remote;
mod report;
mod schedule;
mod section;
mod setlist;
mod share;
mod stereo;
mod strip;
pub use console::ConsoleLink;
pub use grab::GrabTarget;
pub use midi::MidiLink;
pub use play::{AddMedia, LaneSegment, MediaWave};
pub use remote::RemoteState;
pub use schedule::ScheduleClock;
pub use section::MixSection;
pub use setlist::{GoResult, GO_GUARD};
pub use share::ShareState;
pub use stereo::{StereoLink, StereoOpener, RETRY as STEREO_RETRY};

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use osmt_core::{
    naming, rfc3339_utc, setlist::bpm_text, AutoState, DeviceInfo, ExportSection, MarkerKind,
    MarkerSource, MarkerTempo, MixEdit, NewMarker, RecordingFolder, Session, ShowConfig, Take,
    Track,
};
use osmt_engine::{
    AutoSplice, BackupState, Device, EngineError, ExportEvent, Exporter, InputConfig, MarkerEdit,
    MeterReader, MeterValue, OutputConfig, PeakLoader, Player, PlayerEvent, PlayerOptions,
    Recorder, RecorderEvent, RecorderOptions, StopReason,
};

use crate::settings::Settings;
use crate::waveforms::{MinMax, Waveforms};

/// Errors shown to the user.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// From the audio engine.
    #[error(transparent)]
    Engine(#[from] osmt_engine::EngineError),
    /// From the show / session model.
    #[error(transparent)]
    Core(#[from] osmt_core::CoreError),
    /// Anything else, as text.
    #[error("{0}")]
    Msg(String),
}

/// Result with [`AppError`].
pub type AppResult<T> = std::result::Result<T, AppError>;

fn msg<T>(s: impl Into<String>) -> AppResult<T> {
    Err(AppError::Msg(s.into()))
}

/// Severity of a [`Message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Information.
    Info,
    /// Something to look at.
    Warn,
    /// Something failed.
    Error,
}

/// A line for the status bar / log.
#[derive(Debug, Clone)]
pub struct Message {
    /// Severity.
    pub level: Level,
    /// Text.
    pub text: String,
    /// When it happened.
    pub at: Instant,
}

/// Free disk space and recording time left (FR-07).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiskStatus {
    /// Free bytes.
    pub free_bytes: u64,
    /// Recording time left at the current track count.
    pub seconds_left: f64,
    /// Below the 30-minute warning (NFR-09).
    pub low: bool,
}

/// What the meters show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterSource {
    /// Device inputs (recording, idle, line check).
    Input,
    /// Each track's playback level.
    Playback,
}

/// What the transport is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Neither recording nor playing.
    Idle,
    /// Recording.
    Recording,
    /// Playing back.
    Playing,
}

#[derive(Debug, Clone, Copy)]
struct RecState {
    start_frame: u64,
    start_pos: u64,
    started: Instant,
}

const MAX_MESSAGES: usize = 200;
const DISK_CHECK: Duration = Duration::from_secs(2);
const DISK_WARN_SECONDS: f64 = 30.0 * 60.0;
/// Shortest time between automatic input reopens after stream errors.
const REOPEN_INTERVAL: Duration = Duration::from_secs(2);

/// App state plus the engine objects.
pub struct Controller {
    settings: Settings,
    settings_path: Option<PathBuf>,
    show: ShowConfig,
    show_path: Option<PathBuf>,
    show_dirty: bool,
    device: Option<Device>,
    recorder: Option<Recorder>,
    input_meter: MeterReader,
    folder: Option<RecordingFolder>,
    session: Option<Session>,
    rec: Option<RecState>,
    player: Option<Player>,
    player_key: Vec<(u32, u32, bool)>,
    play_meter: MeterReader,
    play_take: Option<u32>,
    playhead: u64,
    loop_range: Option<(u64, u64)>,
    time_selection: Option<(u64, u64)>,
    exporter: Option<Exporter>,
    export_progress: (u64, u64),
    waves: Waveforms,
    peak_loader: Option<PeakLoader>,
    messages: Vec<Message>,
    disk: Option<DiskStatus>,
    disk_checked: Option<Instant>,
    backup_disk: Option<DiskStatus>,
    backup_refused: bool,
    dropout_frames: u64,
    pending_recovery: Vec<PathBuf>,
    input_reopened: Option<Instant>,
    input_errors_handled: u64,
    remote: remote::RemoteCtl,
    auto_state: Option<AutoState>,
    set: setlist::SetlistCtl,
    console: console::ConsoleCtl,
    play: play::PlayCtl,
    bounce: bounce::BounceState,
    report: report::ReportState,
    preflight: preflight::PreflightCtl,
    schedule: schedule::ScheduleCtl,
    share: share::ShareCtl,
    pre_roll: preroll::PreRollCtl,
    midi: midi::MidiCtl,
    stereo: stereo::StereoCtl,
    strips: strip::StripCtl,
    /// The gain schedule last sent to the player (FR-40).
    sent_schedule: Option<Option<osmt_core::GainSchedule>>,
}

impl std::fmt::Debug for Controller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Controller")
            .field("show", &self.show.name)
            .field("mode", &self.mode())
            .finish_non_exhaustive()
    }
}

impl Controller {
    /// Starts with a new 8-track show and the device from `settings`
    /// (errors become messages). `settings_path` is where settings are
    /// saved (`None` in tests).
    pub fn new(settings: Settings, settings_path: Option<PathBuf>) -> Self {
        let mut c = Self::empty(settings, settings_path);
        let (host, dev) = (c.settings.host.clone(), c.settings.device.clone());
        if let Err(e) = c.select_device(host.as_deref(), dev.as_deref()) {
            c.error(format!("Audio device: {e}"));
        }
        c.pending_recovery = c
            .settings
            .recent_folders
            .iter()
            .filter(|p| RecordingFolder::open(p).is_ok_and(|f| osmt_engine::needs_recovery(&f)))
            .cloned()
            .collect();
        // The remote comes back on if it was on when the app quit (FR-17).
        if c.settings.remote.enabled {
            c.restart_remote();
        }
        c
    }

    /// Like [`new`](Self::new) but with a given device (tests, fake device).
    pub fn with_device(settings: Settings, device: Device) -> AppResult<Self> {
        let mut c = Self::empty(settings, None);
        c.device = Some(device);
        c.fit_rate_to_device(None);
        c.reopen_input()?;
        Ok(c)
    }

    fn empty(settings: Settings, settings_path: Option<PathBuf>) -> Self {
        // 8 is within MIN_TRACKS..=MAX_TRACKS, so `new` cannot fail.
        #[allow(clippy::expect_used)]
        let mut show = ShowConfig::new("Untitled show", 8).expect("8 tracks is a valid show");
        if let Some(r) = settings.sample_rate {
            show.sample_rate = r;
        }
        // User strip presets live beside the settings (FR-48).
        let strips = strip::StripCtl::new(
            settings_path
                .as_deref()
                .and_then(std::path::Path::parent)
                .map(std::path::Path::to_path_buf),
        );
        Controller {
            settings,
            settings_path,
            show,
            show_path: None,
            show_dirty: false,
            device: None,
            recorder: None,
            input_meter: MeterReader::new(0),
            folder: None,
            session: None,
            rec: None,
            player: None,
            player_key: Vec::new(),
            play_meter: MeterReader::new(0),
            play_take: None,
            playhead: 0,
            loop_range: None,
            time_selection: None,
            exporter: None,
            export_progress: (0, 0),
            waves: Waveforms::default(),
            peak_loader: None,
            messages: Vec::new(),
            disk: None,
            disk_checked: None,
            backup_disk: None,
            backup_refused: false,
            dropout_frames: 0,
            pending_recovery: Vec::new(),
            input_reopened: None,
            input_errors_handled: 0,
            remote: remote::RemoteCtl::default(),
            auto_state: None,
            set: setlist::SetlistCtl::default(),
            console: console::ConsoleCtl::default(),
            play: play::PlayCtl::default(),
            bounce: bounce::BounceState::default(),
            report: report::ReportState::default(),
            preflight: preflight::PreflightCtl::default(),
            schedule: schedule::ScheduleCtl::default(),
            share: share::ShareCtl::default(),
            pre_roll: preroll::PreRollCtl::default(),
            midi: midi::MidiCtl::default(),
            stereo: stereo::StereoCtl::default(),
            strips,
            sent_schedule: None,
        }
    }

    // ------------------------------------------------------------ messages

    fn push(&mut self, level: Level, text: String) {
        match level {
            Level::Info => tracing::info!("{text}"),
            Level::Warn => tracing::warn!("{text}"),
            Level::Error => tracing::error!("{text}"),
        }
        self.messages.push(Message {
            level,
            text,
            at: Instant::now(),
        });
        if self.messages.len() > MAX_MESSAGES {
            self.messages.remove(0);
        }
    }

    /// Adds an info message.
    pub fn info(&mut self, text: impl Into<String>) {
        self.push(Level::Info, text.into());
    }

    /// Adds a warning.
    pub fn warn(&mut self, text: impl Into<String>) {
        self.push(Level::Warn, text.into());
    }

    /// Adds an error message.
    pub fn error(&mut self, text: impl Into<String>) {
        self.push(Level::Error, text.into());
    }

    /// All messages, oldest first.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    // ------------------------------------------------------------ settings

    /// App settings.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Changes settings and saves them.
    pub fn edit_settings(&mut self, f: impl FnOnce(&mut Settings)) {
        f(&mut self.settings);
        self.save_settings();
    }

    /// Sets the backup copy (FR-32): on/off and the backup folder. Takes
    /// effect at the next record start; refused while recording.
    pub fn set_backup(&mut self, enabled: bool, folder: Option<PathBuf>) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Change the backup when not recording.");
        }
        if enabled && folder.is_none() {
            return msg("Choose a backup folder first.");
        }
        if let (Some(f), Some(main)) = (&folder, &self.folder) {
            if f.starts_with(main.root()) {
                return msg("The backup folder cannot be inside the recording folder.");
            }
        }
        self.edit_settings(|s| {
            s.backup.enabled = enabled;
            s.backup.folder = folder;
        });
        self.disk_checked = None;
        self.backup_disk = None;
        Ok(())
    }

    /// Saves settings (errors become messages).
    pub fn save_settings(&mut self) {
        if let Some(p) = self.settings_path.clone() {
            if let Err(e) = self.settings.save(&p) {
                self.warn(format!("Could not save settings {}: {e}", p.display()));
            }
        }
    }

    // -------------------------------------------------------------- device

    /// The open device's description.
    pub fn device_info(&self) -> Option<&osmt_engine::DeviceInfo> {
        self.device.as_ref().map(|d| &d.info)
    }

    /// Input channel count of the open input stream.
    pub fn input_channels(&self) -> Option<u32> {
        self.recorder
            .as_ref()
            .map(|r| u32::from(r.input().channels()))
    }

    /// Output channel count of the device.
    pub fn output_channels(&self) -> Option<u32> {
        self.device
            .as_ref()
            .map(|d| u32::from(d.info.output_channels))
    }

    /// Channel count used for track availability (FR-22): the outputs while
    /// a player is open, else the inputs. `None` without a device (offline
    /// setup: every track counts as available).
    pub fn device_channels(&self) -> Option<u32> {
        if self.player.is_some() {
            self.output_channels()
        } else {
            self.input_channels()
        }
    }

    /// Whether a track can be recorded / played on the current device.
    pub fn is_available(&self, t: &Track) -> bool {
        self.device_channels().is_none_or(|n| t.is_available(n))
    }

    /// Input sample rate in use.
    pub fn input_sample_rate(&self) -> Option<u32> {
        self.recorder.as_ref().map(|r| r.input().sample_rate())
    }

    /// Opens a device (by host and name; `None` = defaults) for input and
    /// output, and remembers the choice (FR-02).
    pub fn select_device(&mut self, host: Option<&str>, name: Option<&str>) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording before changing the device.");
        }
        // The stereo mix may hold a stream on the old device; it reopens
        // on the next tick.
        self.stereo.close();
        self.player = None;
        self.recorder = None;
        self.device = None;
        let dev = osmt_engine::open_device(host, name)?;
        self.settings.host = Some(dev.info.host.clone());
        self.settings.device = Some(dev.info.name.clone());
        self.save_settings();
        self.device = Some(dev);
        self.fit_rate_to_device(self.folder_rate());
        self.reopen_input()
    }

    /// Sample rate fixed by the open recording folder: the rate of its
    /// takes. Every take in a folder shares one rate.
    pub fn folder_rate(&self) -> Option<u32> {
        self.session
            .as_ref()
            .filter(|s| !s.takes.is_empty())
            .map(|s| s.show.sample_rate)
    }

    /// Whether the open device reports supporting `rate` (`true` when the
    /// device or its rate list is unknown).
    pub fn device_supports_rate(&self, rate: u32) -> bool {
        self.device_info()
            .is_none_or(|d| d.sample_rates.is_empty() || d.sample_rates.contains(&rate))
    }

    /// When the device does not support the show's sample rate, switches
    /// the show to one it does (FR-02): the device's default rate, else
    /// the closest supported one. Not when a recording folder with takes
    /// fixes the rate (`fixed`); then a warning explains why the input
    /// won't open.
    fn fit_rate_to_device(&mut self, fixed: Option<u32>) {
        let Some(info) = self.device_info() else {
            return;
        };
        let current = self.show.sample_rate;
        let Some(rate) = pick_rate(current, info) else {
            return;
        };
        let name = info.name.clone();
        if let Some(fixed) = fixed {
            self.warn(format!(
                "{name} does not support {fixed} Hz, the rate of the open recording folder."
            ));
            return;
        }
        self.show.sample_rate = rate;
        self.show_dirty = true;
        self.settings.sample_rate = Some(rate);
        self.save_settings();
        self.info(format!(
            "{name} does not support {current} Hz; sample rate set to {rate} Hz."
        ));
    }

    /// Whether the open device is an ASIO driver (it has a control panel).
    pub fn is_asio(&self) -> bool {
        self.device_info()
            .is_some_and(|d| d.host.eq_ignore_ascii_case("ASIO"))
    }

    /// Opens the ASIO driver's control panel (FR-01). A change there that
    /// resets the driver reopens the device automatically (see `tick`).
    pub fn open_control_panel(&mut self) -> AppResult<()> {
        #[cfg(windows)]
        {
            // The driver is loaded only while a stream holds it.
            if self.recorder.is_none() {
                self.reopen_input()?;
            }
            let (Some(dev), Some(_)) = (&self.device, &self.recorder) else {
                return msg("No audio device is open.");
            };
            osmt_engine::open_asio_control_panel(dev)?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            msg("ASIO control panels exist only on Windows.")
        }
    }

    /// Changes the buffer size (`None` = the driver's) and reopens.
    pub fn set_buffer_frames(&mut self, frames: Option<u32>) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording before changing the buffer size.");
        }
        self.settings.buffer_frames = frames;
        self.save_settings();
        self.player = None;
        self.reopen_input()
    }

    /// Reopens the input stream with the show's sample rate and the
    /// current settings (not while recording).
    pub fn reopen_input(&mut self) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Cannot reopen the input while recording.");
        }
        self.recorder = None;
        self.input_errors_handled = 0; // a new stream counts from 0
        let Some(dev) = &self.device else {
            return Ok(());
        };
        let opts = RecorderOptions {
            auto_splice: AutoSplice {
                every_minutes: self.settings.auto_splice_minutes,
                every_gb: self.settings.auto_splice_gb,
            },
            disk_warn_seconds: DISK_WARN_SECONDS,
            mix_bus: Some(self.stereo.bus.clone()),
            ..RecorderOptions::default()
        };
        let rec = Recorder::open(
            dev,
            &InputConfig {
                sample_rate: Some(self.show.sample_rate),
                buffer_frames: self.settings.buffer_frames,
            },
            opts,
        )?;
        self.input_meter = MeterReader::new(usize::from(rec.input().channels()));
        self.recorder = Some(rec);
        // A new recorder: the click settings go to it (and it starts off).
        self.play.click_sent = None;
        self.sync_click();
        // And the pre-roll (FR-35), which starts empty.
        self.pre_roll.reset();
        self.sync_pre_roll();
        Ok(())
    }

    // ---------------------------------------------------------------- show

    /// The show config being edited.
    pub fn show(&self) -> &ShowConfig {
        &self.show
    }

    /// Where the show was loaded from / saved to.
    pub fn show_path(&self) -> Option<&Path> {
        self.show_path.as_deref()
    }

    /// Whether the show has unsaved changes.
    pub fn show_dirty(&self) -> bool {
        self.show_dirty
    }

    /// Edits the show. Routing changes (track IDs or channels) close the
    /// player, which reopens with the new routing on the next play.
    pub fn edit_show<R>(&mut self, f: impl FnOnce(&mut ShowConfig) -> R) -> R {
        let rate = self.show.sample_rate;
        let r = f(&mut self.show);
        self.show_dirty = true;
        if self.player.is_some() && self.player_key != routing_key(&self.show) {
            self.close_player();
        }
        if self.show.sample_rate != rate && self.rec.is_none() {
            if let Err(e) = self.reopen_input() {
                self.error(format!("Input at {} Hz: {e}", self.show.sample_rate));
            }
        }
        r
    }

    /// Mutes or unmutes a track (show state plus the playing player).
    pub fn set_muted(&mut self, id: u32, muted: bool) {
        let _ = self.show.set_muted(id, muted);
        self.show_dirty = true;
        if let Some(p) = &mut self.player {
            let _ = p.set_mute(id, muted);
        }
        self.mute_play_output(id, muted);
    }

    /// Solos or unsolos a track.
    pub fn set_solo(&mut self, id: u32, solo: bool) {
        let _ = self.show.set_solo(id, solo);
        self.show_dirty = true;
        if let Some(p) = &mut self.player {
            let _ = p.set_solo(id, solo);
        }
    }

    /// Sets the send level (dB, clamped to ±24 and rounded to 0.1) of
    /// every listed play track (FR-34); record tracks in the list are left
    /// at unity. Takes effect at once, also while playing or recording;
    /// recorded files never change.
    pub fn set_send(&mut self, ids: &[u32], db: f64) -> AppResult<()> {
        self.show.set_send(ids, db)?;
        self.show_dirty = true;
        self.apply_output_gains(ids);
        Ok(())
    }

    /// Sends the listed tracks' device-output gains (FR-34: unity, or a
    /// play track's send level) to the player and the play-track output.
    pub(crate) fn apply_output_gains(&mut self, ids: &[u32]) {
        for &id in ids {
            let Some(gain) = self.show.track(id).map(Track::output_gain) else {
                continue;
            };
            if let Some(p) = &mut self.player {
                let _ = p.set_output_gain(id, gain);
            }
            if let Some(r) = &self.recorder {
                r.set_send_gain(id, gain);
            }
        }
    }

    /// Sets the mix level of every listed track (FR-38; the stereo mix
    /// only, never the device outputs or any file): the base mix, or with
    /// section mixes on the current section (FR-40).
    pub fn set_mix_level(&mut self, ids: &[u32], db: f64) -> AppResult<()> {
        self.edit_mix(ids, MixEdit::Level(db))
    }

    /// Moves the mix level of every listed track by `delta_db`, keeping
    /// their offsets (a group fader move, FR-38).
    pub fn move_mix_level(&mut self, ids: &[u32], delta_db: f64) -> AppResult<()> {
        self.edit_mix(ids, MixEdit::Move(delta_db))
    }

    /// Sets the mix pan of every listed track (FR-38).
    pub fn set_pan(&mut self, ids: &[u32], pan: f64) -> AppResult<()> {
        self.edit_mix(ids, MixEdit::Pan(pan))
    }

    /// Sets the mix mute of every listed track (FR-38; the stereo mix only,
    /// unlike the lane M).
    pub fn set_mix_mute(&mut self, ids: &[u32], mute: bool) -> AppResult<()> {
        self.edit_mix(ids, MixEdit::Mute(mute))
    }

    /// Sets the mix polarity of every listed track (FR-38; the stereo mix
    /// only).
    pub fn set_mix_invert(&mut self, ids: &[u32], invert: bool) -> AppResult<()> {
        self.edit_mix(ids, MixEdit::Invert(invert))
    }

    /// Sets the stereo mix's master level (FR-38).
    pub fn set_master_db(&mut self, db: f64) {
        self.show.set_master_db(db);
        self.show_dirty = true;
    }

    /// Arms or disarms a track (not while recording; unavailable tracks
    /// cannot be armed, FR-22).
    pub fn set_armed(&mut self, id: u32, armed: bool) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Arm tracks before recording; changes apply to the next record.");
        }
        let ch = self.input_channels();
        self.show.set_armed(id, armed, ch)?;
        self.show_dirty = true;
        Ok(())
    }

    /// Arms every available track (FR-04).
    pub fn arm_all(&mut self) {
        if self.rec.is_none() {
            let ch = self.input_channels();
            self.show.arm_all(ch);
            self.show_dirty = true;
        }
    }

    /// Disarms every track (FR-04).
    pub fn disarm_all(&mut self) {
        if self.rec.is_none() {
            self.show.disarm_all();
            self.show_dirty = true;
        }
    }

    /// Starts a new show with `tracks` tracks.
    pub fn new_show(&mut self, tracks: usize) -> AppResult<()> {
        let mut show = ShowConfig::new("Untitled show", tracks)?;
        show.sample_rate = self.settings.sample_rate.unwrap_or(show.sample_rate);
        let fixed = self.folder_rate();
        self.replace_show(show, None, fixed)
    }

    /// Opens a show config (FR-21).
    pub fn open_show(&mut self, path: &Path) -> AppResult<()> {
        let show = ShowConfig::load(path)?;
        let fixed = self.folder_rate();
        self.replace_show(show, Some(path.to_path_buf()), fixed)?;
        self.settings.add_recent_show(path);
        self.save_settings();
        Ok(())
    }

    /// `fixed_rate`: the sample rate of the recording folder that will be
    /// open afterwards, if its takes fix one.
    fn replace_show(
        &mut self,
        show: ShowConfig,
        path: Option<PathBuf>,
        fixed_rate: Option<u32>,
    ) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording before opening another show.");
        }
        let old_rate = self.show.sample_rate;
        self.show = show;
        self.show_path = path;
        self.show_dirty = false;
        self.close_player();
        self.fit_rate_to_device(fixed_rate);
        if self.show.sample_rate != old_rate {
            self.reopen_input()?;
        }
        Ok(())
    }

    /// Saves the show to `path`, or to where it came from.
    pub fn save_show(&mut self, path: Option<&Path>) -> AppResult<()> {
        let Some(path) = path
            .map(Path::to_path_buf)
            .or_else(|| self.show_path.clone())
        else {
            return msg("Choose where to save the show.");
        };
        self.show.save(&path)?;
        self.show_path = Some(path.clone());
        self.show_dirty = false;
        self.settings.add_recent_show(&path);
        self.save_settings();
        Ok(())
    }

    // ------------------------------------------------------------- folders

    /// The recording folder in use.
    pub fn folder(&self) -> Option<&RecordingFolder> {
        self.folder.as_ref()
    }

    /// The recording folder's session (with live takes while recording).
    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// Uses a new, empty recording folder for the next recording (FR-21).
    pub fn new_folder(&mut self, path: &Path) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording before changing the recording folder.");
        }
        if path.join(osmt_core::SESSION_FILE).exists() {
            return msg(format!(
                "{} already holds a recording. Use Open recording folder to continue it.",
                path.display()
            ));
        }
        let folder = RecordingFolder::create(path)?;
        self.set_folder(folder, None);
        self.settings.add_recent_folder(path);
        self.save_settings();
        Ok(())
    }

    /// Opens an existing recording folder: recovers it after a crash if
    /// needed, loads its session and its show snapshot, and loads the
    /// waveforms in the background.
    pub fn open_folder(&mut self, path: &Path) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording before opening another folder.");
        }
        let folder = RecordingFolder::open(path)?;
        if let Some(r) = osmt_engine::recover(&folder)? {
            self.warn(format!(
                "Recovered {} after an unexpected exit ({} take(s) fixed). The autosave was kept as {}.",
                path.display(),
                r.fixed_takes.len(),
                r.autosave_moved_to.display()
            ));
        }
        let session = folder.load_session()?;
        self.pending_recovery.retain(|p| p != path);
        let fixed = (!session.takes.is_empty()).then_some(session.show.sample_rate);
        self.replace_show(session.show.clone(), None, fixed)?;
        self.set_folder(folder, Some(session));
        self.settings.add_recent_folder(path);
        self.save_settings();
        Ok(())
    }

    fn set_folder(&mut self, folder: RecordingFolder, session: Option<Session>) {
        self.close_player();
        self.waves.clear();
        self.peak_loader = None;
        if let Some(s) = &session {
            match PeakLoader::spawn(folder.clone(), s) {
                Ok(l) => self.peak_loader = Some(l),
                Err(e) => self.error(format!("Waveforms: {e}")),
            }
        }
        self.folder = Some(folder);
        self.session = session;
        self.play_take = None;
        self.playhead = 0;
        self.loop_range = None;
        self.time_selection = None;
        self.disk_checked = None;
        self.dropout_frames = 0;
    }

    /// Recording folders left by a crash (from the recent list).
    pub fn pending_recovery(&self) -> &[PathBuf] {
        &self.pending_recovery
    }

    /// Forgets the crash-recovery prompt (the folders are recovered when
    /// next opened).
    pub fn dismiss_recovery(&mut self) {
        self.pending_recovery.clear();
    }

    // ----------------------------------------------------------- recording

    /// What the transport is doing.
    pub fn mode(&self) -> Mode {
        if self.rec.is_some() {
            Mode::Recording
        } else if self.player.as_ref().is_some_and(Player::is_playing) {
            Mode::Playing
        } else {
            Mode::Idle
        }
    }

    /// Whether recording.
    pub fn is_recording(&self) -> bool {
        self.rec.is_some()
    }

    /// Starts recording every armed, available track into the recording
    /// folder (FR-05). Continues the folder's session with new takes.
    pub fn record(&mut self) -> AppResult<u32> {
        if self.rec.is_some() {
            return msg("Already recording.");
        }
        let Some(folder) = self.folder.clone() else {
            return msg("Choose a recording folder first.");
        };
        let Some(rec) = &self.recorder else {
            return msg("No input device is open.");
        };
        let channels = u32::from(rec.input().channels());
        let rate = rec.input().sample_rate();
        if let Some(fixed) = self.folder_rate().filter(|&f| f != rate) {
            return msg(format!(
                "This recording folder is at {fixed} Hz and the input is at {rate} Hz. Set the rate to {fixed} Hz or start a new recording folder."
            ));
        }
        if self.show.recordable_tracks(channels).is_empty() {
            return msg("Arm at least one available track.");
        }
        self.close_player();
        if let Some(ex) = self.exporter.take() {
            // Recording comes first: the disk is needed for the show.
            ex.cancel();
            self.warn("Export cancelled: recording started.");
        }
        self.cancel_bounce_for_recording();
        self.report_on_record();
        self.preflight_on_record();
        self.share_on_record();
        let mut session = match &self.session {
            Some(s) => {
                let mut s = s.clone();
                s.show = self.show.clone();
                s
            }
            None => {
                let info = self.device.as_ref().map(|d| DeviceInfo {
                    host: d.info.host.clone(),
                    name: d.info.name.clone(),
                    channels,
                });
                Session::new(self.show.clone(), info)
            }
        };
        let start_pos = session.timeline_length();
        // Play tracks (FR-31): the media folder, and the outputs cued.
        self.prepare_play_for_record(&mut session);
        let Some(rec) = &mut self.recorder else {
            return msg("No input device is open.");
        };
        let start_frame = rec.input().stats().frames();
        // The backup copy (FR-32): a backup that cannot start never stops
        // the main recording; it is reported and the recording goes on.
        self.backup_refused = false;
        let mut backup_warning = None;
        let backup = match self.settings.backup.active_folder() {
            Some(root) => match folder.prepare_backup(root) {
                Ok(b) => Some(b),
                Err(e) => {
                    self.backup_refused = true;
                    backup_warning = Some(format!("No backup copy for this recording: {e}."));
                    None
                }
            },
            None => None,
        };
        let take = rec.record_with_backup(folder, session.clone(), backup)?;
        // With pre-roll (FR-35) the take began before the press: positions
        // and the recording time count from the take's start.
        let pre_roll = rec.last_pre_roll_samples();
        let rate = f64::from(rec.input().sample_rate().max(1));
        let start_frame = start_frame.saturating_sub(pre_roll);
        let now = Instant::now();
        let started = now
            .checked_sub(Duration::from_secs_f64(pre_roll as f64 / rate))
            .unwrap_or(now);
        if let Some(w) = backup_warning {
            self.warn(w);
        }
        self.session = Some(session);
        self.play_take = None;
        self.loop_range = None;
        self.dropout_frames = 0;
        self.rec = Some(RecState {
            start_frame,
            start_pos,
            started,
        });
        self.on_record_started();
        self.info(format!("Recording take {}.", naming::take_label(take)));
        Ok(take)
    }

    /// Splices: a gapless new take on every recording track (FR-23).
    pub fn splice(&mut self) -> AppResult<()> {
        match (&self.rec, &self.recorder) {
            (Some(_), Some(r)) => Ok(r.splice()?),
            _ => msg("Splice works while recording."),
        }
    }

    /// Stops recording (the UI has already confirmed, FR-06).
    pub fn stop_recording(&mut self) -> AppResult<()> {
        let Some(r) = &mut self.recorder else {
            return msg("Not recording.");
        };
        if self.rec.is_none() {
            return msg("Not recording.");
        }
        let result = r.stop();
        self.rec = None;
        self.auto_state = None;
        // The writer has finished: handle its last events now, so a stale
        // `Stopped` cannot end a recording started before the next tick.
        self.drain_recorder();
        let session = result?;
        self.playhead = 0;
        self.session = Some(session);
        self.report_after_stop();
        if self.backup_finishing() {
            self.info("Recording stopped. The backup copy is finishing its last seconds.");
        } else {
            self.info("Recording stopped.");
        }
        Ok(())
    }

    /// Adds a marker at the playhead (FR-10): at the exact frame while
    /// recording, else at the playback position. Markers added after
    /// recording go into `session.json` only (WAVs are never rewritten).
    pub fn add_marker(&mut self) -> AppResult<()> {
        self.add_marker_named(None)
    }

    /// [`add_marker`](Self::add_marker) with a name (from a remote); no
    /// name, or a blank one, gives `Marker N`.
    pub fn add_marker_named(&mut self, name: Option<&str>) -> AppResult<()> {
        self.add_marker_from(name, MarkerSource::Manual)
    }

    /// [`add_marker_named`](Self::add_marker_named), saving where the
    /// marker came from (session v2).
    pub fn add_marker_from(&mut self, name: Option<&str>, source: MarkerSource) -> AppResult<()> {
        let n = self.session.as_ref().map_or(0, |s| s.markers.len()) + 1;
        let name = remote::clean_marker_name(name).unwrap_or_else(|| format!("Marker {n}"));
        if self.rec.is_some() {
            if let Some(r) = &self.recorder {
                r.add_marker_from(name, source)?;
            }
            return Ok(());
        }
        let pos = self.position();
        let (Some(folder), Some(s)) = (&self.folder, &mut self.session) else {
            return msg("Open a recording first.");
        };
        let Some(take) = s.take_at(pos).map(|t| (t.id, t.start_sample)) else {
            return msg("The playhead is not on a take.");
        };
        s.add_marker_with(NewMarker {
            take: take.0,
            position_samples: pos - take.1,
            name,
            source,
            kind: None,
            song: None,
            tempo: None,
            via: None,
            mix: None,
        })?;
        folder.save_session(s)?;
        Ok(())
    }

    /// Renames a take (FR-14); saved to `session.json`.
    pub fn rename_take(&mut self, id: u32, name: &str) -> AppResult<()> {
        self.edit_session(|s| s.rename_take(id, name).map_err(AppError::from))
    }

    /// Renames a marker (FR-10). While recording the disk writer makes the
    /// change (also in the open take's WAV cues); stopped, `session.json`
    /// only, since finished WAVs are never reopened.
    pub fn rename_marker(&mut self, id: u32, name: &str) -> AppResult<()> {
        let name = name.trim();
        if name.is_empty() {
            return msg("A marker needs a name.");
        }
        if self.rec.is_some() {
            return self.edit_recording_marker(id, MarkerEdit::Rename(name.to_owned()));
        }
        self.edit_session(|s| {
            if s.rename_marker(id, name) {
                Ok(())
            } else {
                msg("No such marker.")
            }
        })
    }

    /// Deletes a marker (FR-10); as [`rename_marker`](Self::rename_marker).
    pub fn delete_marker(&mut self, id: u32) -> AppResult<()> {
        if self.rec.is_some() {
            return self.edit_recording_marker(id, MarkerEdit::Delete);
        }
        self.edit_session(|s| {
            if s.delete_marker(id) {
                Ok(())
            } else {
                msg("No such marker.")
            }
        })
    }

    /// Moves the playhead to a marker (the phone's marker list).
    pub fn go_to_marker(&mut self, id: u32) -> AppResult<()> {
        let pos = self.session.as_ref().and_then(|s| {
            let m = s.markers.iter().find(|m| m.id == id)?;
            s.marker_timeline_position(m)
        });
        match pos {
            Some(p) => {
                self.seek(p);
                Ok(())
            }
            None => msg("No such marker."),
        }
    }

    /// Sets or clears a marker's section tempo (FR-30); `session.json` only
    /// (through the disk writer while recording).
    pub fn set_marker_tempo(&mut self, id: u32, tempo: Option<MarkerTempo>) -> AppResult<()> {
        if let Some(t) = tempo {
            if MarkerTempo::new(t.bpm, t.time_sig).is_none() {
                return msg(format!("{} BPM is out of range.", bpm_text(t.bpm)));
            }
        }
        if self.rec.is_some() {
            return self.edit_recording_marker(id, MarkerEdit::Tempo(tempo));
        }
        self.edit_session(|s| {
            if s.set_marker_tempo(id, tempo) {
                Ok(())
            } else {
                msg("No such marker.")
            }
        })
    }

    fn edit_recording_marker(&mut self, id: u32, edit: MarkerEdit) -> AppResult<()> {
        if !self
            .session
            .as_ref()
            .is_some_and(|s| s.markers.iter().any(|m| m.id == id))
        {
            return msg("No such marker.");
        }
        match &self.recorder {
            Some(r) => Ok(r.edit_marker(id, edit)?),
            None => msg("No recording is open."),
        }
    }

    fn edit_session(&mut self, f: impl FnOnce(&mut Session) -> AppResult<()>) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Wait until recording stops.");
        }
        let (Some(folder), Some(s)) = (&self.folder, &mut self.session) else {
            return msg("No recording is open.");
        };
        f(s)?;
        folder.save_session(s)?;
        Ok(())
    }

    /// Recording time so far.
    pub fn record_elapsed(&self) -> Option<Duration> {
        self.rec.map(|r| r.started.elapsed())
    }

    /// Frames replaced by silence because the disk fell behind (must stay 0).
    pub fn dropout_frames(&self) -> u64 {
        self.dropout_frames
    }

    /// Disk space and recording time left.
    pub fn disk(&self) -> Option<DiskStatus> {
        self.disk
    }

    /// Disk space and recording time left on the backup drive (FR-32),
    /// when the backup is on.
    pub fn backup_disk(&self) -> Option<DiskStatus> {
        self.settings.backup.active_folder().and(self.backup_disk)
    }

    /// The backup copy's state (FR-32): [`BackupState::Off`] when the
    /// backup is off or not recording.
    pub fn backup_state(&self) -> BackupState {
        if self.rec.is_none() || self.settings.backup.active_folder().is_none() {
            return BackupState::Off;
        }
        if self.backup_refused {
            return BackupState::Stopped;
        }
        self.recorder
            .as_ref()
            .map_or(BackupState::Off, Recorder::backup_state)
    }

    /// Whether the backup is still writing the end of a stopped recording.
    pub fn backup_finishing(&self) -> bool {
        self.recorder.as_ref().is_some_and(Recorder::backup_busy)
    }

    /// Waits up to `timeout` for the backup to finish the end of a stopped
    /// recording (quit, tests). Returns whether it finished.
    pub fn wait_backup(&self, timeout: Duration) -> bool {
        self.recorder
            .as_ref()
            .is_none_or(|r| r.wait_backup(timeout))
    }

    // ------------------------------------------------------------ playback

    /// Sample rate of the timeline (the recording's, else the show's).
    pub fn timeline_rate(&self) -> u32 {
        self.session
            .as_ref()
            .map_or(self.show.sample_rate, |s| s.show.sample_rate)
    }

    /// Timeline length, growing while recording.
    pub fn timeline_length(&self) -> u64 {
        match self.rec {
            Some(_) => self.rec_position(),
            None => self.session.as_ref().map_or(0, Session::timeline_length),
        }
    }

    fn rec_position(&self) -> u64 {
        match (&self.rec, &self.recorder) {
            (Some(st), Some(r)) => {
                st.start_pos + r.input().stats().frames().saturating_sub(st.start_frame)
            }
            _ => 0,
        }
    }

    /// The playhead: the record position while recording, else the
    /// playback position.
    pub fn position(&self) -> u64 {
        if self.rec.is_some() {
            self.rec_position()
        } else if let Some(p) = &self.player {
            p.position()
        } else {
            self.playhead
        }
    }

    /// The range that plays: one take, or the whole timeline (FR-14).
    pub fn play_range(&self) -> (u64, u64) {
        let Some(s) = &self.session else {
            return (0, 0);
        };
        self.play_take
            .and_then(|t| s.take_range(t))
            .unwrap_or((0, s.timeline_length()))
    }

    /// The take chosen for playback (`None` = all takes end to end).
    pub fn play_take(&self) -> Option<u32> {
        self.play_take
    }

    /// Chooses which take plays (FR-14).
    pub fn set_play_take(&mut self, take: Option<u32>) {
        if self.play_take != take {
            self.play_take = take;
            self.close_player();
            self.loop_range = None;
            self.playhead = self.play_range().0;
        }
    }

    fn close_player(&mut self) {
        if let Some(p) = self.player.take() {
            self.playhead = p.position();
        }
        self.player_key.clear();
        self.sent_schedule = None;
    }

    fn ensure_player(&mut self) -> AppResult<()> {
        if self.player.is_some() {
            return Ok(());
        }
        if self.rec.is_some() {
            return msg("Stop recording to play back.");
        }
        let (Some(_), Some(_), Some(session)) = (&self.device, &self.folder, &self.session) else {
            return msg("Open a recording and a device to play back.");
        };
        if session.takes.is_empty() {
            return msg("The recording has no takes yet.");
        }
        // Route by the show's current channel numbers (FR-21), at the
        // recording's sample rate.
        let mut s = session.clone();
        s.show = self.show.clone();
        s.show.sample_rate = session.show.sample_rate;
        let range = self.play_take.and_then(|t| s.take_range(t));
        // One output stream at a time: the play tracks' live output closes,
        // and with it the click (FR-30: not in playback).
        if self.click_on() {
            if let Some(r) = &self.recorder {
                r.set_click_on(false, osmt_core::Tempo::default());
            }
            self.info("Click off: it does not play in playback.");
        }
        self.close_play_output();
        self.stereo_free_main_outputs();
        let (Some(dev), Some(folder)) = (&self.device, &self.folder) else {
            return msg("Open a recording and a device to play back.");
        };
        let mut p = Player::open_with_mix(
            dev,
            &OutputConfig {
                sample_rate: None,
                buffer_frames: self.settings.buffer_frames,
            },
            folder,
            &s,
            PlayerOptions {
                range,
                ..PlayerOptions::default()
            },
            Some(&self.stereo.bus),
        )?;
        // The stereo switch decides at once whether the outputs play.
        p.set_device_outputs(!self.stereo_on());
        if s.show.has_play_tracks() {
            p.set_play_tracks(&s, self.media_root().as_deref());
        }
        if self.loop_range.is_some() {
            p.set_loop(self.loop_range);
        }
        p.seek(self.playhead);
        self.play_meter = MeterReader::new(p.routes().len());
        self.player_key = routing_key(&self.show);
        self.player = Some(p);
        self.sent_schedule = None;
        self.stereo_tick(Instant::now());
        Ok(())
    }

    /// Starts playback from the playhead (FR-08).
    pub fn play(&mut self) -> AppResult<()> {
        self.ensure_player()?;
        if let Some(p) = &self.player {
            p.play();
        }
        Ok(())
    }

    /// Pauses playback.
    pub fn pause(&mut self) {
        if let Some(p) = &self.player {
            p.pause();
            self.playhead = p.position();
        }
    }

    /// Play/pause (Space, FR-09).
    pub fn toggle_play(&mut self) -> AppResult<()> {
        if self.mode() == Mode::Playing {
            self.pause();
            Ok(())
        } else {
            self.play()
        }
    }

    /// Moves the playhead (not while recording).
    pub fn seek(&mut self, pos: u64) {
        if self.rec.is_some() {
            return;
        }
        let (a, b) = self.play_range();
        self.playhead = pos.clamp(a, b);
        if let Some(p) = &self.player {
            p.seek(self.playhead);
            self.playhead = p.position();
        }
    }

    /// Back to the start of the range (FR-09).
    pub fn return_to_start(&mut self) {
        let a = self.play_range().0;
        self.seek(a);
    }

    /// Jumps to the next marker (FR-09).
    pub fn next_marker(&mut self) {
        let pos = self.position();
        if let Some(m) = self.session.as_ref().and_then(|s| s.next_marker(pos)) {
            self.seek(m);
        }
    }

    /// Jumps to the previous marker (half a second of grace, so repeated
    /// presses keep going back while playing).
    pub fn prev_marker(&mut self) {
        let grace = u64::from(self.timeline_rate() / 2);
        let pos = self.position().saturating_sub(grace);
        let target = self.session.as_ref().and_then(|s| s.prev_marker(pos));
        self.seek(target.unwrap_or(self.play_range().0));
    }

    /// The loop, if any.
    pub fn loop_range(&self) -> Option<(u64, u64)> {
        self.loop_range
    }

    /// Loops the section between the markers around the playhead, or stops
    /// looping (FR-09).
    pub fn toggle_loop_section(&mut self) {
        if self.loop_range.is_some() {
            self.set_loop(None);
        } else if let Some(s) = &self.session {
            let section = s.marker_section(self.position());
            self.set_loop(Some(section));
        }
    }

    /// L: loops the time selection if there is one, else the section
    /// between the markers around the playhead; stops looping if a loop is
    /// on (FR-09, FR-24).
    pub fn toggle_loop(&mut self) {
        match (self.loop_range, self.time_selection) {
            (Some(_), _) => self.set_loop(None),
            (None, Some(sel)) => self.set_loop(Some(sel)),
            (None, None) => self.toggle_loop_section(),
        }
    }

    /// Sets or clears the loop.
    pub fn set_loop(&mut self, range: Option<(u64, u64)>) {
        if self.rec.is_some() {
            return;
        }
        self.loop_range = range.filter(|(a, b)| b > a);
        if let Some(p) = &mut self.player {
            p.set_loop(self.loop_range);
            self.loop_range = p.loop_range();
        }
    }

    // ------------------------------------------------- selection (FR-24)

    /// The time selection `[start, end)` on the session timeline.
    pub fn time_selection(&self) -> Option<(u64, u64)> {
        self.time_selection
    }

    /// Sets the time selection (ends in any order, clamped to the
    /// timeline; empty clears it). A loop that was on the old selection
    /// follows it.
    pub fn set_time_selection(&mut self, sel: Option<(u64, u64)>) {
        let len = self.session.as_ref().map_or(0, Session::timeline_length);
        let sel = sel
            .map(|(a, b)| (a.min(b).min(len), a.max(b).min(len)))
            .filter(|(a, b)| b > a);
        let follow = self.loop_range.is_some() && self.loop_range == self.time_selection;
        self.time_selection = sel;
        if follow {
            self.set_loop(sel);
        }
    }

    /// I: selection start at the playhead. The end stays if it is later,
    /// else it moves to the end of the timeline.
    pub fn set_selection_in(&mut self) {
        let pos = self.position();
        let end = self
            .time_selection
            .map(|(_, b)| b)
            .filter(|&b| b > pos)
            .unwrap_or_else(|| self.timeline_length());
        self.set_time_selection(Some((pos, end)));
    }

    /// O: selection end at the playhead. The start stays if it is earlier,
    /// else it moves to the start of the timeline.
    pub fn set_selection_out(&mut self) {
        let pos = self.position();
        let start = self
            .time_selection
            .map(|(a, _)| a)
            .filter(|&a| a < pos)
            .unwrap_or(0);
        self.set_time_selection(Some((start, pos)));
    }

    /// Selects the section between the two markers around `pos` (double
    /// click, FR-24).
    pub fn select_section_at(&mut self, pos: u64) {
        if let Some(s) = &self.session {
            let section = s.marker_section(pos);
            self.set_time_selection(Some(section));
        }
    }

    // ---------------------------------------------------- export (FR-16)

    /// Default name for exporting the selection: the marker at its start,
    /// else the next free `Export NNN`.
    pub fn default_export_name(&self) -> String {
        let at = self.time_selection.map(|(a, _)| a);
        let marker = self
            .session
            .as_ref()
            .zip(at)
            .and_then(|(s, a)| s.marker_name_at(a))
            .map(str::trim)
            .filter(|n| !n.is_empty());
        match (marker, &self.folder) {
            (Some(m), _) => m.to_owned(),
            (None, Some(f)) => f.next_export_name(),
            (None, None) => osmt_core::numbered_export_name(1),
        }
    }

    /// Every marker-to-marker section, for batch export.
    pub fn export_sections(&self) -> Vec<ExportSection> {
        self.session
            .as_ref()
            .map(Session::marker_sections)
            .unwrap_or_default()
    }

    /// Tracks that would get a stem for `range`.
    pub fn export_track_count(&self, (a, b): (u64, u64)) -> usize {
        self.export_session()
            .map_or(0, |s| s.tracks_with_audio(a, b).len())
    }

    /// The session with the current show's track names (like playback,
    /// FR-21), at the recording's rate.
    fn export_session(&self) -> Option<Session> {
        let session = self.session.as_ref()?;
        let mut s = session.clone();
        s.show = self.show.clone();
        s.show.sample_rate = session.show.sample_rate;
        Some(s)
    }

    /// Exports the time selection as stems named `name` (FR-16).
    pub fn export_selection(&mut self, name: &str) -> AppResult<()> {
        let Some((start, end)) = self.time_selection else {
            return msg("Select a time range first: drag on the ruler.");
        };
        self.start_export(vec![ExportSection {
            name: Some(name.to_owned()),
            start,
            end,
        }])
    }

    /// Exports every marker-to-marker section, one folder each (FR-16).
    pub fn export_all_sections(&mut self) -> AppResult<()> {
        let sections = self.export_sections();
        if sections.is_empty() {
            return msg("Add markers first: each marker starts a section.");
        }
        self.start_export(sections)
    }

    fn start_export(&mut self, sections: Vec<ExportSection>) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording to export.");
        }
        if self.exporter.is_some() {
            return msg("An export is already running.");
        }
        let (Some(folder), Some(session)) = (self.folder.clone(), self.export_session()) else {
            return msg("Open a recording folder first.");
        };
        let n = sections.len();
        let d = self.settings.daw;
        let daw = d.with_stems.then(|| d.options());
        self.exporter = Some(Exporter::spawn(folder, &session, sections, daw)?);
        self.export_progress = (0, 0);
        self.info(if n == 1 {
            "Exporting…".to_owned()
        } else {
            format!("Exporting {n} sections…")
        });
        Ok(())
    }

    /// The DAW export choices (FR-37).
    pub fn daw_settings(&self) -> crate::settings::DawSettings {
        self.settings.daw
    }

    /// Changes the DAW export choices; kept in the settings.
    pub fn set_daw_settings(&mut self, d: crate::settings::DawSettings) {
        if d != self.settings.daw {
            self.edit_settings(|s| s.daw = d);
        }
    }

    /// Whether the open recording has takes to place in a DAW project.
    pub fn can_export_daw(&self) -> bool {
        self.folder.is_some() && self.session.as_ref().is_some_and(|s| !s.takes.is_empty())
    }

    /// Writes a DAW project for the whole recording in `Exports/`, in the
    /// chosen format, with the mix if Include the mix is ticked, on the
    /// export thread (FR-37). Audio is referenced,
    /// never copied; no file is overwritten.
    pub fn export_daw_project(&mut self) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording to export.");
        }
        if self.exporter.is_some() {
            return msg("An export is already running.");
        }
        let (Some(folder), Some(session)) = (self.folder.clone(), self.export_session()) else {
            return msg("Open a recording folder first.");
        };
        let options = self.settings.daw.options();
        self.exporter = Some(Exporter::spawn_project(folder, &session, options)?);
        self.export_progress = (0, 0);
        self.info(format!("Writing a {} project…", options.format.label()));
        Ok(())
    }

    /// Progress of the running export as (done, total) samples.
    pub fn export_progress(&self) -> Option<(u64, u64)> {
        self.exporter.as_ref().map(|_| self.export_progress)
    }

    /// Stops the running export; its unfinished section is removed.
    pub fn cancel_export(&mut self) {
        if let Some(ex) = &self.exporter {
            ex.cancel();
        }
    }

    fn drain_export(&mut self) {
        let Some(ex) = &self.exporter else {
            return;
        };
        let mut done = None;
        let mut lines = Vec::new();
        while let Ok(e) = ex.events().try_recv() {
            match e {
                ExportEvent::Progress { done, total } => self.export_progress = (done, total),
                ExportEvent::Section(r) => {
                    lines.push(format!(
                        "Exported {} stem(s) to {}.",
                        r.files.len(),
                        r.dir.display()
                    ));
                    if let Some(p) = r.project {
                        lines.push(format!("DAW project: {}.", p.display()));
                    }
                }
                ExportEvent::Project(p) => {
                    lines.push(format!("DAW project written: {}.", p.display()));
                }
                ExportEvent::Done(r) => done = Some(r),
            }
        }
        for l in lines {
            self.info(l);
        }
        match done {
            None => {}
            Some(r) => {
                self.exporter = None;
                match r {
                    Ok(()) => self.info("Export finished."),
                    Err(EngineError::ExportCancelled) => self.info("Export cancelled."),
                    Err(e) => self.error(format!("Export: {e}")),
                }
            }
        }
    }

    /// Waits for the running export (tests).
    pub fn wait_export(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.exporter.is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            self.drain_export();
        }
        self.exporter.is_none()
    }

    /// Frames of silence played because the disk reader fell behind.
    pub fn underrun_frames(&self) -> u64 {
        self.player.as_ref().map_or(0, Player::underrun_frames)
    }

    // -------------------------------------------------------------- meters

    /// What the meters currently show.
    pub fn meter_source(&self) -> MeterSource {
        if self.rec.is_none() && self.player.as_ref().is_some_and(Player::is_playing) {
            MeterSource::Playback
        } else {
            MeterSource::Input
        }
    }

    /// A track's meter: its playback level while playing, else its input
    /// channel. `None` if the track has no signal path.
    pub fn track_meter(&self, t: &Track) -> Option<MeterValue> {
        match self.meter_source() {
            MeterSource::Playback => {
                let p = self.player.as_ref()?;
                let i = p.routes().iter().position(|r| r.track_id == t.id)?;
                self.play_meter.values().get(i).copied()
            }
            // A play track's channel is an output: no input meter.
            MeterSource::Input if t.is_play() => None,
            MeterSource::Input => {
                let i = usize::try_from(t.channel).ok()?.checked_sub(1)?;
                self.input_meter.values().get(i).copied()
            }
        }
    }

    /// Clears the clip indicators.
    pub fn reset_clips(&mut self) {
        if let Some(r) = &self.recorder {
            r.input().meters().reset_clips();
        }
        if let Some(p) = &self.player {
            p.meters().reset_clips();
        }
    }

    // ----------------------------------------------------------- waveforms

    /// Waveform peaks of every take and track.
    pub fn waves(&self) -> &Waveforms {
        &self.waves
    }

    /// Length of a take on the timeline (live for the recording take).
    pub fn take_length(&self, t: &Take) -> u64 {
        let live = self.rec.is_some()
            && self
                .session
                .as_ref()
                .and_then(|s| s.takes.last())
                .is_some_and(|l| l.id == t.id);
        if live {
            self.rec_position().saturating_sub(t.start_sample)
        } else {
            t.length_samples
        }
    }

    // ---------------------------------------------------------------- tick

    /// Called every UI frame: drains engine events, updates meters and the
    /// disk estimate.
    pub fn tick(&mut self, now: Instant) {
        self.drain_recorder();
        self.sync_pre_roll();
        self.settle_tap(now);
        self.drain_player();
        self.drain_peaks();
        self.drain_export();
        self.drain_bounce();
        self.drain_report();
        self.drain_preflight();
        let mut input_errors = 0;
        if let Some(r) = &mut self.recorder {
            input_errors = r.input_mut().poll_errors();
            self.input_meter.update(r.input().meters(), now);
        }
        if input_errors > self.input_errors_handled {
            self.on_input_errors(input_errors, now);
        }
        // After the meters: the schedule takes its own peaks (FR-46).
        self.schedule_tick();
        // The output stream ends the same way: close the player; the next
        // play opens a new one.
        if self.player.as_ref().is_some_and(|p| p.stream_errors() > 0) {
            tracing::warn!("output stream reported errors; closing the player");
            self.close_player();
            self.warn("The audio driver stopped playback; press Play to continue.");
        }
        if let Some(p) = &self.player {
            self.play_meter.update(p.meters(), now);
            if !p.is_playing() {
                self.playhead = p.position();
            }
        }
        self.check_disk(now);
        self.remote_tick(now);
        self.console_tick();
        self.midi_tick();
        self.play_tick();
        self.stereo_tick(now);
    }

    /// The input stream reported errors. A driver reset (e.g. after a change
    /// in the ASIO control panel) ends the stream, so when not recording the
    /// input is reopened, at most every [`REOPEN_INTERVAL`], to pick up the
    /// driver's new settings (FR-01). While recording, the take is left
    /// alone and the user is warned. `total`: the stream's error count.
    fn on_input_errors(&mut self, total: u64, now: Instant) {
        if self.rec.is_some() {
            self.input_errors_handled = total;
            self.error(
                "The audio driver reported an input error while recording; the take may have a gap.",
            );
            return;
        }
        if self
            .input_reopened
            .is_some_and(|t| now.duration_since(t) < REOPEN_INTERVAL)
        {
            return; // try again on a later tick
        }
        self.input_reopened = Some(now);
        self.close_player();
        match self.reopen_input() {
            Ok(()) => self.info("The audio driver reset its streams; the device was reopened."),
            Err(e) => self.error(format!("Reopening the device after a driver reset: {e}")),
        }
    }

    fn drain_recorder(&mut self) {
        let Some(r) = &self.recorder else { return };
        let events: Vec<RecorderEvent> = r.events().try_iter().collect();
        for e in events {
            match e {
                RecorderEvent::TakeStarted {
                    take,
                    start_sample,
                    spliced,
                    pre_roll_samples,
                } => {
                    if let Some(s) = &mut self.session {
                        if let Some(prev) = s.takes.last_mut() {
                            if prev.start_sample < start_sample && prev.length_samples == 0 {
                                prev.length_samples = start_sample - prev.start_sample;
                            }
                        }
                        if s.take(take).is_none() {
                            s.takes.push(Take {
                                id: take,
                                name: None,
                                started_at: rfc3339_utc(std::time::SystemTime::now()),
                                start_sample,
                                length_samples: 0,
                                folder: naming::take_folder_name(take),
                                spliced,
                                pre_roll_samples,
                                files: Vec::new(),
                            });
                        }
                    }
                    if spliced {
                        self.info(format!("Spliced: take {}.", naming::take_label(take)));
                    }
                }
                RecorderEvent::TakeFinished {
                    take,
                    length_samples,
                } => {
                    if let Some(t) = self
                        .session
                        .as_mut()
                        .and_then(|s| s.takes.iter_mut().find(|t| t.id == take))
                    {
                        t.length_samples = length_samples;
                    }
                }
                RecorderEvent::Peaks {
                    take,
                    track_id,
                    first,
                    peaks,
                } => {
                    let mm: Vec<MinMax> = peaks
                        .iter()
                        .map(|p| MinMax {
                            min: p.min,
                            max: p.max,
                        })
                        .collect();
                    self.waves
                        .append(take, track_id, usize::try_from(first).unwrap_or(0), &mm);
                }
                RecorderEvent::MarkerAdded(m) => {
                    if m.source == MarkerSource::Auto {
                        let what = match m.kind {
                            Some(MarkerKind::SongEnd) => "song end",
                            _ => "song start",
                        };
                        self.info(format!("Auto-marker: {what} \"{}\".", m.name));
                    }
                    self.on_marker_added(m.kind);
                    if let Some(s) = &mut self.session {
                        s.markers.push(m);
                    }
                }
                RecorderEvent::MarkerChanged(m) => {
                    if let Some(old) = self
                        .session
                        .as_mut()
                        .and_then(|s| s.markers.iter_mut().find(|o| o.id == m.id))
                    {
                        *old = m;
                    }
                }
                RecorderEvent::MarkerDeleted(id) => {
                    if let Some(s) = &mut self.session {
                        s.markers.retain(|m| m.id != id);
                    }
                }
                RecorderEvent::AutoMarkers(state) => self.auto_state = state,
                RecorderEvent::NextSong(next) => self.set.writer_next = next,
                RecorderEvent::Dropout { frames } => {
                    self.dropout_frames += frames;
                    self.error(format!(
                        "DROPOUT: {frames} frames replaced by silence (the disk fell behind)."
                    ));
                }
                RecorderEvent::DiskSpace {
                    free_bytes,
                    seconds_left,
                } => {
                    self.disk = Some(DiskStatus {
                        free_bytes,
                        seconds_left,
                        low: seconds_left < DISK_WARN_SECONDS,
                    });
                }
                RecorderEvent::DiskLow { seconds_left } => {
                    self.warn(format!(
                        "Disk nearly full: {:.0} minutes of recording left.",
                        seconds_left / 60.0
                    ));
                }
                RecorderEvent::Backup { state, message } => {
                    if let Some(m) = message {
                        if state == BackupState::Stopped {
                            self.error(format!("{m} The main recording carries on."));
                        } else {
                            self.warn(m);
                        }
                    }
                }
                RecorderEvent::BackupDisk {
                    free_bytes,
                    seconds_left,
                } => {
                    self.backup_disk = Some(DiskStatus {
                        free_bytes,
                        seconds_left,
                        low: seconds_left < DISK_WARN_SECONDS,
                    });
                }
                RecorderEvent::BackupDiskLow { seconds_left } => {
                    self.warn(format!(
                        "Backup disk nearly full: {:.0} minutes left.",
                        seconds_left / 60.0
                    ));
                }
                RecorderEvent::Stopped { session, reason } => {
                    let was = self.rec.take().is_some();
                    self.auto_state = None;
                    self.session = Some(*session);
                    match reason {
                        StopReason::User => {}
                        StopReason::DiskFull => self.error(
                            "Recording stopped: the disk is nearly full. All files were closed.",
                        ),
                        StopReason::Error => self
                            .error("Recording stopped after a write error. All files were closed."),
                    }
                    if was {
                        self.playhead = 0;
                        // Stopped by the writer (disk full, write error).
                        self.report_after_stop();
                    }
                }
                RecorderEvent::Error(e) => self.error(e),
            }
        }
    }

    fn drain_player(&mut self) {
        let Some(p) = &self.player else { return };
        let events: Vec<PlayerEvent> = p.events().try_iter().collect();
        for e in events {
            match e {
                PlayerEvent::Ended => {}
                PlayerEvent::Error(m) => self.error(format!("Playback: {m}")),
            }
        }
    }

    fn drain_peaks(&mut self) {
        let Some(l) = &self.peak_loader else { return };
        let mut done = false;
        let mut results = Vec::new();
        loop {
            match l.results().try_recv() {
                Ok(r) => results.push(r),
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        for r in results {
            match r.peaks {
                Ok(p) => {
                    let mm: Vec<MinMax> = p
                        .peaks
                        .iter()
                        .map(|p| MinMax {
                            min: p.min,
                            max: p.max,
                        })
                        .collect();
                    self.waves.set_all(r.take, r.track_id, &mm);
                }
                Err(e) => self.warn(format!(
                    "Waveform for take {} track {}: {e}",
                    r.take, r.track_id
                )),
            }
        }
        if done {
            self.peak_loader = None;
        }
    }

    fn check_disk(&mut self, now: Instant) {
        if self.rec.is_some() {
            return; // the recorder reports it
        }
        if self
            .disk_checked
            .is_some_and(|t| now.saturating_duration_since(t) < DISK_CHECK)
        {
            return;
        }
        self.disk_checked = Some(now);
        let Some(folder) = &self.folder else {
            self.disk = None;
            return;
        };
        // Printed play tracks record too (FR-33).
        let printed = self
            .show
            .tracks()
            .iter()
            .filter(|t| t.is_play() && t.print)
            .count();
        let tracks = printed
            + match self.input_channels() {
                Some(ch) => self.show.recordable_tracks(ch).len(),
                None => self.show.tracks().iter().filter(|t| t.armed).count(),
            };
        let status = |root: &Path| {
            osmt_engine::disk_time_left(
                root,
                tracks.max(1),
                self.show.sample_rate,
                self.show.sample_format,
            )
            .ok()
            .map(|(free_bytes, seconds_left)| DiskStatus {
                free_bytes,
                seconds_left,
                low: seconds_left < DISK_WARN_SECONDS,
            })
        };
        let disk = status(folder.root());
        let backup = self.settings.backup.active_folder().and_then(status);
        self.disk = disk;
        self.backup_disk = backup;
    }

    // -------------------------------------------------------- test helpers

    /// Simulates a driver reset on the fake input (tests).
    #[doc(hidden)]
    pub fn simulate_input_error(&self) {
        if let Some(r) = &self.recorder {
            r.input().simulate_stream_error();
        }
    }

    /// Steps a manually clocked fake input device (tests).
    #[doc(hidden)]
    pub fn step_input(&mut self, blocks: usize) -> AppResult<()> {
        match &mut self.recorder {
            Some(r) => Ok(r.input_mut().step(blocks)?),
            None => msg("no input"),
        }
    }

    /// Steps a manually clocked fake output device (tests); returns the
    /// interleaved output.
    #[doc(hidden)]
    pub fn step_output(&mut self, blocks: usize) -> AppResult<Vec<f32>> {
        match &mut self.player {
            Some(p) => Ok(p.step(blocks)?),
            None => msg("no player"),
        }
    }

    /// Whether the player has buffered after the latest seek (tests).
    #[doc(hidden)]
    pub fn player_buffered(&self) -> Option<bool> {
        self.player.as_ref().map(Player::is_buffered)
    }

    /// Stops recording and closes the streams (app exit).
    pub fn shutdown(&mut self) {
        if self.rec.is_some() {
            if let Err(e) = self.stop_recording() {
                self.error(format!("Stopping: {e}"));
            }
        }
        // Dropping the exporter cancels it; its unfinished section is removed.
        self.exporter = None;
        self.drop_bounce();
        self.drop_report();
        self.drop_preflight();
        self.set_stereo_on(false);
        self.player = None;
        self.recorder = None;
        self.save_settings();
    }
}

/// Track IDs and channel numbers: what a player's routing depends on.
/// The rate to switch to when a device lacks `current` (`None` when it
/// supports it, or reports no rates): the device's default rate if it is
/// in the list, else the supported rate closest to `current`.
pub fn pick_rate(current: u32, info: &osmt_engine::DeviceInfo) -> Option<u32> {
    let rates = &info.sample_rates;
    if rates.is_empty() || rates.contains(&current) {
        return None;
    }
    info.default_sample_rate
        .filter(|r| rates.contains(r))
        .or_else(|| rates.iter().copied().min_by_key(|r| r.abs_diff(current)))
}

fn routing_key(show: &ShowConfig) -> Vec<(u32, u32, bool)> {
    show.tracks()
        .iter()
        .map(|t| (t.id, t.channel, t.is_play()))
        .collect()
}
