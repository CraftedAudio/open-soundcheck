// SPDX-License-Identifier: GPL-3.0-or-later

//! Recorder: capture ring → disk writer thread → one WAV per armed track per
//! take (FR-05, FR-14, FR-23, NFR-03, NFR-04, NFR-09, FR-12).
//!
//! Front ends drive it with [`Recorder::record`], [`Recorder::splice`],
//! [`Recorder::add_marker`] and [`Recorder::stop`], and read
//! [`RecorderEvent`]s. Commands carry the device frame at which they were
//! issued, so record start, splices, markers and stop land on exact frames
//! regardless of how far the writer lags behind the callback.
//!
//! The writer is the only consumer of the capture ring, so a splice is
//! simply a frame boundary between two sets of files: gapless by
//! construction. The next take's files are pre-opened so the split never
//! waits for file creation.

use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender, TryRecvError};
use osmt_core::{
    naming, rfc3339_utc, Anchor, AutoEvent, AutoMarkerSettings, AutoState, BackupFolder,
    BackupLink, ClickSettings, LevelStats, MarkerKind, MarkerSource, MarkerTempo, MarkerVia,
    NewMarker, RecordingFolder, Session, Setlist, SetlistCursor, ShowConfig, Take, TakeAllocation,
    Tempo,
};
use osmt_wav::peaks::{Peak, PeakBuilder, PeakFileWriter};
use osmt_wav::{f32_to_pcm24, pcm24_to_f32, Bext, SampleFormat, WavSpec, WavWriter, WriterOptions};

use crate::automark::AutoLevels;
use crate::backup::{
    BackupOptions, BackupSetup, BackupState, BackupTrack, BackupWriter, Draining, SharedState,
};
use crate::capture::{CaptureConsumer, Dropout};
use crate::device::Device;
use crate::error::{EngineError, Result};
use crate::input::{open_capture, InputConfig, InputStream};
use crate::meters::Meters;
use crate::output::OutputConfig;
use crate::playout::{
    Cue, PlayControl, PlayLane, Playout, PlayoutOptions, PrintSource, TiedSpec, DEFAULT_HEAD_BYTES,
    DEFAULT_HEAD_SECONDS,
};
use crate::preroll::{pre_roll_plan, PreRollBuf, PreRollInfo};
use crate::slot_mixer::WantedStrip;
use crate::stereo::MixBus;

/// Default capture ring length in seconds (NFR-03 requires at least 2 s).
pub const DEFAULT_RING_SECONDS: f64 = 3.0;
/// Frames the writer processes per step.
const MAX_CHUNK: usize = 4096;
/// How long `record`/`stop` wait for the writer thread.
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);
/// Printed play tracks (FR-33): how long the writer waits for printed audio
/// that has not arrived before it writes silence instead, and the capture
/// fill (seconds) at which it stops waiting at once. Both are far inside
/// the capture ring, so waiting never causes a dropout (NFR-11).
const PRINT_WAIT: Duration = Duration::from_millis(250);
const PRINT_WAIT_SECONDS: f64 = 0.5;

/// Automatic splicing (FR-23). Off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AutoSplice {
    /// Start a new take every N minutes.
    pub every_minutes: Option<f64>,
    /// Start a new take when files reach N GB (10^9 bytes) each.
    pub every_gb: Option<f64>,
}

/// Returns free bytes on the volume holding a path.
pub type FreeSpaceFn = Arc<dyn Fn(&Path) -> std::io::Result<u64> + Send + Sync>;

/// Recorder settings.
#[derive(Clone)]
pub struct RecorderOptions {
    /// Capture ring length in seconds (≥ 2, NFR-03).
    pub ring_seconds: f64,
    /// Play-track ring length in seconds (≥ 2, NFR-03; FR-31), also each
    /// tied-segment voice's ring.
    pub play_ring_seconds: f64,
    /// Seconds of each tied segment pre-loaded in memory (FR-31).
    pub play_head_seconds: f64,
    /// Cap on the pre-loaded starts, in bytes.
    pub play_head_bytes: u64,
    /// Automatic splicing.
    pub auto_splice: AutoSplice,
    /// WAV writer settings (header rewrite interval, sync).
    pub wav: WriterOptions,
    /// Warn when this much recording time is left on the disk (NFR-09: 30 min).
    pub disk_warn_seconds: f64,
    /// Stop cleanly when less than this much recording time is left.
    pub disk_stop_seconds: f64,
    /// Stop cleanly when fewer free bytes than this are left.
    pub disk_stop_bytes: u64,
    /// How free space is measured (replaceable in tests).
    pub free_space: FreeSpaceFn,
    /// How often new waveform peaks are sent as events.
    pub peak_event_interval: Duration,
    /// How often the recovery autosave is written (FR-13: 10 s).
    pub autosave_interval: Duration,
    /// Backup copy settings (FR-32); the backup folder is given per
    /// recording, see [`Recorder::record_with_backup`].
    pub backup: BackupOptions,
    /// The stereo mix's bus (FR-39): the live inputs and the play tracks
    /// feed it while it is on. `None`: no stereo mix.
    pub mix_bus: Option<MixBus>,
}

impl Default for RecorderOptions {
    fn default() -> Self {
        RecorderOptions {
            ring_seconds: DEFAULT_RING_SECONDS,
            play_ring_seconds: DEFAULT_RING_SECONDS,
            play_head_seconds: DEFAULT_HEAD_SECONDS,
            play_head_bytes: DEFAULT_HEAD_BYTES,
            auto_splice: AutoSplice::default(),
            wav: WriterOptions::default(),
            disk_warn_seconds: 30.0 * 60.0,
            disk_stop_seconds: 60.0,
            disk_stop_bytes: 512 * 1024 * 1024,
            free_space: Arc::new(|p: &Path| fs4::available_space(p)),
            peak_event_interval: Duration::from_millis(100),
            autosave_interval: Duration::from_secs(10),
            backup: BackupOptions::default(),
            mix_bus: None,
        }
    }
}

impl std::fmt::Debug for RecorderOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecorderOptions")
            .field("ring_seconds", &self.ring_seconds)
            .field("play_ring_seconds", &self.play_ring_seconds)
            .field("play_head_seconds", &self.play_head_seconds)
            .field("play_head_bytes", &self.play_head_bytes)
            .field("auto_splice", &self.auto_splice)
            .field("wav", &self.wav)
            .field("disk_warn_seconds", &self.disk_warn_seconds)
            .field("disk_stop_seconds", &self.disk_stop_seconds)
            .field("disk_stop_bytes", &self.disk_stop_bytes)
            .field("backup", &self.backup)
            .finish_non_exhaustive()
    }
}

/// Why recording stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// [`Recorder::stop`] (or the recorder was closed).
    User,
    /// The disk was nearly full (NFR-09).
    DiskFull,
    /// A file could not be written.
    Error,
}

/// Something the recorder reports to the front end.
#[derive(Debug, Clone)]
pub enum RecorderEvent {
    /// A take began: the first one of a recording, or after a splice.
    TakeStarted {
        /// Take number.
        take: u32,
        /// Start sample relative to the first take.
        start_sample: u64,
        /// Whether it began with a splice.
        spliced: bool,
        /// Samples recorded before Record was pressed (FR-35): the
        /// pre-roll, on the first take of a recording only.
        pre_roll_samples: u64,
    },
    /// A take's files were closed.
    TakeFinished {
        /// Take number.
        take: u32,
        /// Length in samples.
        length_samples: u64,
    },
    /// New waveform peaks for one track (FR-12).
    Peaks {
        /// Take number.
        take: u32,
        /// Track ID.
        track_id: u32,
        /// Index of the first peak in the take's peak list.
        first: u64,
        /// The peaks (each covers [`osmt_wav::peaks::SAMPLES_PER_PEAK`] samples).
        peaks: Vec<Peak>,
    },
    /// A marker was placed (FR-10, FR-27).
    MarkerAdded(osmt_core::Marker),
    /// A marker was renamed or its tempo changed while recording (FR-10,
    /// FR-30): its new state.
    MarkerChanged(osmt_core::Marker),
    /// A marker was deleted while recording (FR-10).
    MarkerDeleted(u32),
    /// Auto-markers were switched on or off, or the detector's state
    /// changed (FR-27). `None` when off (or no recording track is watched).
    AutoMarkers(Option<AutoState>),
    /// The song the next song start will take (FR-29): sent when recording
    /// starts, after each song start, and when the pick or the setlist
    /// changes. `None` when there is no setlist or it is used up.
    NextSong(Option<u32>),
    /// Frames were lost and replaced by silence (NFR-03). Must not happen.
    Dropout {
        /// Frames replaced by silence.
        frames: u64,
    },
    /// Free disk space, about once a second while recording (FR-07).
    DiskSpace {
        /// Free bytes.
        free_bytes: u64,
        /// Recording time left at the current track count.
        seconds_left: f64,
    },
    /// Less than [`RecorderOptions::disk_warn_seconds`] left (NFR-09).
    DiskLow {
        /// Recording time left.
        seconds_left: f64,
    },
    /// Recording stopped (by request, full disk or error); the final session.
    Stopped {
        /// The session as saved to `session.json`.
        session: Box<Session>,
        /// Why it stopped.
        reason: StopReason,
    },
    /// A non-fatal or fatal error, as text for the log/UI.
    Error(String),
    /// The backup copy's state changed (FR-32), with a message to show
    /// when it stopped.
    Backup {
        /// New state.
        state: BackupState,
        /// Why, when it stopped.
        message: Option<String>,
    },
    /// Free space on the backup drive, about once a second (FR-32).
    BackupDisk {
        /// Free bytes.
        free_bytes: u64,
        /// Recording time left there.
        seconds_left: f64,
    },
    /// Less than [`RecorderOptions::disk_warn_seconds`] left on the backup
    /// drive.
    BackupDiskLow {
        /// Recording time left there.
        seconds_left: f64,
    },
}

enum Command {
    Record {
        folder: RecordingFolder,
        session: Box<Session>,
        backup: Option<BackupFolder>,
        /// Printed play tracks (FR-33), in the order of their samples in
        /// the print ring.
        print: Vec<u32>,
        at: u64,
        /// Take number and pre-roll samples.
        reply: Sender<Result<(u32, u64)>>,
    },
    /// Pre-roll on (channels kept, frames) or off (FR-35).
    PreRoll(Option<(Vec<usize>, usize)>),
    /// The print ring of a newly opened play output (or none).
    PrintSource(Option<PrintSource>),
    Splice {
        at: u64,
    },
    Marker {
        at: u64,
        /// `None`: named when placed (a song start from the setlist).
        name: Option<String>,
        source: MarkerSource,
        /// A song start (FR-36 MIDI song start), else decided when placed.
        kind: Option<MarkerKind>,
        /// The setlist song a Go starts.
        song: Option<u32>,
        via: Option<MarkerVia>,
    },
    EditMarker {
        id: u32,
        edit: MarkerEdit,
    },
    AutoMarkers(Option<AutoMarkerSettings>),
    NextSong(Option<u32>),
    Setlist(Option<Setlist>),
    Stop {
        at: u64,
        reply: Sender<Result<Session>>,
    },
    Pause(bool),
    Shutdown,
}

/// A change to a placed marker while recording (FR-10, FR-30).
#[derive(Debug, Clone, PartialEq)]
pub enum MarkerEdit {
    /// New name (trimmed; empty is ignored).
    Rename(String),
    /// Remove the marker.
    Delete,
    /// Set or clear the section tempo.
    Tempo(Option<MarkerTempo>),
    /// Set or clear the section mix (FR-40); `session.json` only.
    Mix(Option<osmt_core::MixSnapshot>),
}

/// An input stream plus its disk writer thread, and optionally the
/// play-track output (FR-31).
pub struct Recorder {
    input: InputStream,
    cmd: Sender<Command>,
    events: Receiver<RecorderEvent>,
    thread: Option<JoinHandle<()>>,
    play_opts: PlayoutOptions,
    /// Song starts and the click (shared with the writer).
    control: Arc<PlayControl>,
    /// Output frame where the play tracks stop: set at stop, and by the
    /// writer when recording ends by itself.
    play_until: Arc<AtomicU64>,
    playout: Option<Playout>,
    /// The backup copy's state (FR-32).
    backup_state: Arc<SharedState>,
    /// Backup threads finishing the end of a recording.
    draining: Arc<Mutex<Vec<Draining>>>,
    /// Printed frames written as silence because the printed audio did not
    /// arrive in time (FR-33; should stay 0).
    print_missing: Arc<AtomicU64>,
    /// Pre-roll samples of the latest recording's first take (FR-35).
    last_pre_roll: u64,
    /// The pre-roll is on but waiting for a signal (FR-35).
    pre_waiting: Arc<AtomicBool>,
    /// The stereo mix's bus (FR-39).
    mix_bus: Option<MixBus>,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recorder")
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

impl Recorder {
    /// Opens `device` for input with a capture ring and starts the writer
    /// thread. Meters run immediately; nothing is written until
    /// [`record`](Self::record).
    pub fn open(device: &Device, config: &InputConfig, options: RecorderOptions) -> Result<Self> {
        let ring = options.ring_seconds.max(0.01);
        let play_opts = PlayoutOptions {
            ring_seconds: options.play_ring_seconds,
            head_seconds: options.play_head_seconds,
            head_bytes: options.play_head_bytes,
        };
        let mix_bus = options.mix_bus.clone();
        let (input, capture) = open_capture(device, config, ring, mix_bus.as_ref())?;
        let (cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let play_until = Arc::new(AtomicU64::new(u64::MAX));
        let errors = ev_tx.clone();
        let control = Arc::new(PlayControl::new(Arc::new(move |e: String| {
            let _ = errors.send(RecorderEvent::Error(format!("Play tracks: {e}")));
        })));
        let backup_state = Arc::new(SharedState::default());
        let draining = Arc::new(Mutex::new(Vec::new()));
        let print_missing = Arc::new(AtomicU64::new(0));
        let pre_waiting = Arc::new(AtomicBool::new(false));
        let writer = Writer::new(
            capture,
            usize::from(input.channels()),
            input.sample_rate(),
            options,
            ev_tx.clone(),
            WriterShared {
                play_until: play_until.clone(),
                control: control.clone(),
                backup_state: backup_state.clone(),
                draining: draining.clone(),
                print_missing: print_missing.clone(),
                pre_waiting: pre_waiting.clone(),
            },
        );
        let thread = std::thread::Builder::new()
            .name("osmt-disk-writer".into())
            .spawn(move || writer.run(cmd_rx))
            .map_err(|e| EngineError::Backend(format!("writer thread: {e}")))?;
        Ok(Recorder {
            input,
            cmd: cmd_tx,
            events: ev_rx,
            thread: Some(thread),
            play_opts,
            control,
            play_until,
            playout: None,
            backup_state,
            draining,
            print_missing,
            last_pre_roll: 0,
            pre_waiting,
            mix_bus,
        })
    }

    /// The input stream (meters, counters).
    pub fn input(&self) -> &InputStream {
        &self.input
    }

    /// Mutable input stream, e.g. to [`step`](InputStream::step) a manual fake device.
    pub fn input_mut(&mut self) -> &mut InputStream {
        &mut self.input
    }

    /// Recorder events. Drain regularly (the channel is unbounded).
    pub fn events(&self) -> &Receiver<RecorderEvent> {
        &self.events
    }

    /// Starts recording all of `session.show`'s recordable tracks (armed and
    /// available, FR-22) into `folder`, from the current device frame.
    /// Returns the first take number once its files exist. With pre-roll
    /// on ([`set_pre_roll`](Self::set_pre_roll)), the take starts up to the
    /// pre-roll length earlier; see
    /// [`last_pre_roll_samples`](Self::last_pre_roll_samples).
    ///
    /// With the play output open, the show's fixed segments play from the
    /// same frame (FR-31), from the media folder `session.show_folder`, and
    /// tied segments start on their songs' start markers.
    pub fn record(&mut self, folder: RecordingFolder, session: Session) -> Result<u32> {
        self.record_with_backup(folder, session, None)
    }

    /// Like [`record`](Self::record), and also writes a complete second
    /// copy into `backup` (FR-32), from [`RecordingFolder::prepare_backup`].
    /// Take numbers start at least at its `min_take`. The backup is written
    /// by its own thread: if it falls behind, fails or fills up, it stops
    /// and the recording carries on (see [`RecorderEvent::Backup`]).
    pub fn record_with_backup(
        &mut self,
        folder: RecordingFolder,
        mut session: Session,
        backup: Option<BackupFolder>,
    ) -> Result<u32> {
        // The previous recording's backup finishes first (it may write
        // into the same folder).
        if !self.wait_backup(Duration::from_secs(5)) {
            tracing::warn!("the previous recording's backup did not finish in time");
        }
        session.backup = backup.as_ref().map(|b| BackupLink {
            path: Some(b.folder.root().to_path_buf()),
            of: None,
        });
        let at = self.input.stats().frames();
        self.control.begin_recording(session.show.setlist.clone());
        let mut print = Vec::new();
        if let Some(p) = &mut self.playout {
            let root = session
                .show_folder
                .as_ref()
                .and_then(|f| f.resolve(folder.root()));
            p.cue(live_cue(&session.show, p.lanes(), p.sample_rate(), root));
            // Printed play tracks (FR-33): only lanes the output plays.
            let wanted: Vec<u32> = session
                .show
                .tracks()
                .iter()
                .filter(|t| t.is_play() && t.print)
                .map(|t| t.id)
                .collect();
            print = p.set_print(&wanted).into_iter().map(|(id, _)| id).collect();
            p.start(at);
        }
        let (reply, rx) = bounded(1);
        let r = self
            .send(Command::Record {
                folder,
                session: Box::new(session),
                backup,
                print,
                at,
                reply,
            })
            .and_then(|()| {
                rx.recv_timeout(REPLY_TIMEOUT)
                    .map_err(|_| EngineError::WriterGone)?
            });
        match r {
            Ok((take, pre_roll)) => {
                self.last_pre_roll = pre_roll;
                Ok(take)
            }
            Err(e) => {
                if let Some(p) = &mut self.playout {
                    p.stop(at);
                    p.recue();
                }
                Err(e)
            }
        }
    }

    /// Pre-roll (FR-35): while not recording, the writer keeps the last
    /// `seconds` of the device input `channels` (0-based; those past the
    /// device's channel count are ignored), and the first take of the next
    /// recording starts that much before Record (or at the oldest sample
    /// kept). `None`, or no channel, switches it off and frees the memory.
    /// Returns what it comes to, shortened to stay under 1 GiB.
    ///
    /// Changing the channels clears what was kept; changing only the length
    /// keeps the newest audio. While a pre-roll is still being written into
    /// a take, the change waits until it is written.
    pub fn set_pre_roll(
        &self,
        seconds: Option<f64>,
        channels: &[u16],
    ) -> Result<Option<PreRollInfo>> {
        let device = usize::from(self.input.channels());
        let mut cols: Vec<usize> = channels
            .iter()
            .map(|&c| usize::from(c))
            .filter(|&c| c < device)
            .collect();
        cols.sort_unstable();
        cols.dedup();
        let plan = seconds.and_then(|s| pre_roll_plan(s, cols.len(), self.input.sample_rate()));
        let setting = plan.map(|p| (cols, p.frames as usize));
        self.send(Command::PreRoll(setting))?;
        Ok(plan)
    }

    /// Samples of the latest recording's first take recorded before Record
    /// was pressed (FR-35): its pre-roll, 0 without one.
    pub fn last_pre_roll_samples(&self) -> u64 {
        self.last_pre_roll
    }

    /// Whether the pre-roll is on but still waiting for a signal (FR-35):
    /// until a kept channel reaches -80 dBFS (see [`PRE_ROLL_SIGNAL`](crate::PRE_ROLL_SIGNAL)),
    /// nothing is kept and no memory is taken. A new recorder (another
    /// device) or new channels start waiting again.
    pub fn pre_roll_waiting(&self) -> bool {
        self.pre_waiting.load(Ordering::Relaxed)
    }

    /// Splices at the current device frame (FR-23): a new take starts on
    /// every recording track at exactly this frame, with no samples lost.
    pub fn splice(&self) -> Result<()> {
        self.send(Command::Splice {
            at: self.input.stats().frames(),
        })
    }

    /// Adds a manual marker at the current device frame (FR-10).
    pub fn add_marker(&self, name: impl Into<String>) -> Result<()> {
        self.add_marker_from(name, MarkerSource::Manual)
    }

    /// Adds a marker from `source` at the current device frame. Any marker
    /// tells the auto-marker detector that a song is under way (FR-27).
    pub fn add_marker_from(&self, name: impl Into<String>, source: MarkerSource) -> Result<()> {
        self.add_marker_via(name, source, None)
    }

    /// Like [`add_marker_from`](Self::add_marker_from), noting how it
    /// arrived (e.g. a MIDI program change, FR-36).
    pub fn add_marker_via(
        &self,
        name: impl Into<String>,
        source: MarkerSource,
        via: Option<MarkerVia>,
    ) -> Result<()> {
        self.send(Command::Marker {
            at: self.input.stats().frames(),
            name: Some(name.into()),
            source,
            kind: None,
            song: None,
            via,
        })
    }

    /// A song start marker at the current device frame, from a remote
    /// (FR-36: a MIDI program change set to *Song start*). It is named
    /// after the next setlist song (else *Song N*) and starts that song's
    /// tied segments only if the song allows automatic starts.
    pub fn song_start_via(&self, source: MarkerSource, via: Option<MarkerVia>) -> Result<()> {
        self.send(Command::Marker {
            at: self.input.stats().frames(),
            name: None,
            source,
            kind: Some(MarkerKind::SongStart),
            song: None,
            via,
        })
    }

    /// Go (FR-31): a song start for setlist song `song` at the current
    /// device frame. The song is fixed now, so a next-song pick made
    /// before the writer places the marker applies to the song after.
    /// `name` is used if the song is no longer in the setlist. The song's
    /// tied segments and tempo start at once, not when the writer gets
    /// there.
    pub fn start_song(&self, name: impl Into<String>, song: u32) -> Result<()> {
        self.start_song_via(name, song, None)
    }

    /// Like [`start_song`](Self::start_song), noting how Go arrived (e.g. a
    /// MIDI program change, FR-36).
    pub fn start_song_via(
        &self,
        name: impl Into<String>,
        song: u32,
        via: Option<MarkerVia>,
    ) -> Result<()> {
        let at = self.input.stats().frames();
        self.send(Command::Marker {
            at,
            name: Some(name.into()),
            source: MarkerSource::Go,
            kind: None,
            song: Some(song),
            via,
        })?;
        self.control.song_start(song, at, MarkerSource::Go);
        Ok(())
    }

    /// Renames, deletes or sets the tempo or section mix of a marker
    /// already placed in the current recording (FR-10, FR-30, FR-40). The disk writer owns the session
    /// while recording, so the edit goes through it: a marker in the take
    /// being recorded also changes in its WAV cue lists (main and backup)
    /// when the take closes; one in a closed take changes in `session.json`
    /// only. The result arrives as [`RecorderEvent::MarkerChanged`] or
    /// [`RecorderEvent::MarkerDeleted`]; an unknown ID changes nothing.
    pub fn edit_marker(&self, id: u32, edit: MarkerEdit) -> Result<()> {
        self.send(Command::EditMarker { id, edit })
    }

    /// Switches auto-markers on (with these settings) or off for the
    /// current recording (FR-27). The detector starts over, waiting for
    /// silence. A new recording takes its settings from the show config.
    pub fn set_auto_markers(&self, settings: Option<AutoMarkerSettings>) -> Result<()> {
        self.send(Command::AutoMarkers(settings))
    }

    /// Picks the setlist song the next song start takes (FR-29), or `None`
    /// to go back to the song after the last one started.
    pub fn set_next_song(&self, song: Option<u32>) -> Result<()> {
        self.send(Command::NextSong(song))
    }

    /// Replaces the setlist of the current recording (FR-29), e.g. after
    /// it was edited. Songs already started keep their markers.
    pub fn set_setlist(&self, setlist: Option<Setlist>) -> Result<()> {
        self.control.set_setlist(setlist.clone());
        self.send(Command::Setlist(setlist))
    }

    /// Stops at the current device frame, closes every file and returns the
    /// saved session. Play tracks stop at the same frame and are cued again
    /// from the start.
    pub fn stop(&mut self) -> Result<Session> {
        let at = self.input.stats().frames();
        if let Some(p) = &mut self.playout {
            p.stop(at);
        }
        let (reply, rx) = bounded(1);
        let r = self.send(Command::Stop { at, reply }).and_then(|()| {
            rx.recv_timeout(REPLY_TIMEOUT)
                .map_err(|_| EngineError::WriterGone)?
        });
        if let Some(p) = &mut self.playout {
            p.recue();
        }
        r
    }

    // ------------------------------------------------------------ backup

    /// Printed play-track frames written as silence because the printed
    /// audio did not reach the disk writer in time (FR-33; should stay 0).
    /// Counts since the recorder opened.
    pub fn print_missing_frames(&self) -> u64 {
        self.print_missing.load(Ordering::Relaxed)
    }

    /// The backup copy's state (FR-32).
    pub fn backup_state(&self) -> BackupState {
        self.backup_state.get()
    }

    /// Whether a backup is still writing the end of a recording that has
    /// stopped (it can be up to the backup buffer behind).
    pub fn backup_busy(&self) -> bool {
        self.draining
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|d| !d.is_finished())
    }

    /// Waits for backups finishing a stopped recording, up to `timeout`
    /// each; one that does not finish is asked to stop and close its files.
    /// Returns whether all finished in time.
    pub fn wait_backup(&self, timeout: Duration) -> bool {
        let all: Vec<Draining> =
            std::mem::take(&mut *self.draining.lock().unwrap_or_else(PoisonError::into_inner));
        let mut ok = true;
        for d in all {
            ok &= d.wait(timeout);
        }
        ok
    }

    // ------------------------------------------------------- play tracks

    /// Opens the device's outputs for the show's play tracks (FR-31), so
    /// their fixed segments play while recording, and cues them from
    /// `media_root` (the show's folder). Lanes are the play tracks
    /// available on the device's outputs now (FR-22); reopen after the
    /// show's play tracks change. Not while recording. Returns the lanes.
    ///
    /// Opening an output stream can disturb a running input on some drivers,
    /// so front ends open it before recording, not in the middle.
    pub fn open_play_output(
        &mut self,
        device: &Device,
        config: &OutputConfig,
        show: &ShowConfig,
        media_root: Option<&Path>,
    ) -> Result<Vec<PlayLane>> {
        if self.playout.as_ref().is_some_and(Playout::is_running) {
            return Err(EngineError::AlreadyRecording);
        }
        self.playout = None;
        let config = OutputConfig {
            sample_rate: Some(self.input.sample_rate()),
            buffer_frames: config.buffer_frames,
        };
        let (out_channels, _) = crate::output::output_format(device, &config)?;
        let lanes: Vec<PlayLane> = show
            .play_tracks(u32::from(out_channels))
            .iter()
            .map(|t| PlayLane {
                track_id: t.id,
                channel: t.channel,
            })
            .collect();
        let mut p = Playout::open(
            device,
            &config,
            lanes,
            self.input.stats().clone(),
            self.play_until.clone(),
            self.control.clone(),
            self.play_opts,
            self.mix_bus.as_ref(),
        )?;
        p.cue(live_cue(
            show,
            p.lanes(),
            p.sample_rate(),
            media_root.map(Path::to_path_buf),
        ));
        for t in show.tracks() {
            p.set_send_gain(t.id, t.output_gain());
        }
        let lanes = p.lanes().to_vec();
        let _ = self.send(Command::PrintSource(p.take_print_source()));
        self.playout = Some(p);
        Ok(lanes)
    }

    /// Closes the play-track output (e.g. so the player can use the
    /// outputs). Not while recording.
    pub fn close_play_output(&mut self) -> Result<()> {
        if self.playout.as_ref().is_some_and(Playout::is_running) {
            return Err(EngineError::AlreadyRecording);
        }
        self.playout = None;
        let _ = self.send(Command::PrintSource(None));
        Ok(())
    }

    /// Cues the show's segments again after they changed (not while
    /// recording), so the next record start plays them at once. Recording
    /// also cues them itself, a little late if they changed.
    pub fn cue_play_tracks(&mut self, show: &ShowConfig, media_root: Option<&Path>) -> Result<()> {
        let Some(p) = &mut self.playout else {
            return Ok(());
        };
        if p.is_running() {
            return Err(EngineError::AlreadyRecording);
        }
        p.cue(live_cue(
            show,
            p.lanes(),
            p.sample_rate(),
            media_root.map(Path::to_path_buf),
        ));
        Ok(())
    }

    /// Whether the play tracks are cued: the ring is filled from the start
    /// of the show's segments (or there is nothing to play), so a record
    /// start plays them from their first sample. The output stream must be
    /// running for the cue to fill. `true` without a play output.
    pub fn play_cued(&self) -> bool {
        self.playout.as_ref().is_none_or(Playout::is_cued)
    }

    /// The play-track lanes of the open play output (empty when closed).
    pub fn play_lanes(&self) -> &[PlayLane] {
        self.playout.as_ref().map_or(&[], Playout::lanes)
    }

    /// Play-track output levels, one per [`play_lanes`](Self::play_lanes)
    /// entry, after mute.
    pub fn play_meters(&self) -> Option<&Arc<Meters>> {
        self.playout.as_ref().map(Playout::meters)
    }

    /// Mutes or unmutes a play track's output. Returns whether it has a lane.
    pub fn set_play_mute(&self, track_id: u32, muted: bool) -> bool {
        self.playout
            .as_ref()
            .is_some_and(|p| p.set_mute(track_id, muted))
    }

    /// Sets the live inputs' gains into the stereo mix (FR-39), by input
    /// channel (index 0 = channel 1).
    pub fn set_mix_input_gains(&self, gains: &[(f32, f32)]) {
        self.input.set_mix_gains(gains);
    }

    /// Sets a play track's gains into the stereo mix (FR-39), taken before
    /// its send level. Returns whether it has a lane.
    pub fn set_mix_play_gain(&self, track_id: u32, l: f32, r: f32) -> bool {
        self.playout
            .as_ref()
            .is_some_and(|p| p.set_mix_gain(track_id, l, r))
    }

    /// Sets the whole stereo mix (FR-39, FR-48) as in `show`: each track's
    /// gains with the mix of `section` (`None`: the base mix) and the lane
    /// mutes and solos, and its channel strip. Record tracks play their
    /// input, unless `live_inputs` is off (a recording is played instead).
    /// Cheap when nothing changed.
    pub fn set_mix(
        &self,
        show: &osmt_core::ShowConfig,
        section: Option<&osmt_core::MixSnapshot>,
        live_inputs: bool,
    ) {
        let channels = self.input.channels();
        let mut sums = vec![(0.0f32, 0.0f32); usize::from(channels)];
        let mut strips = Vec::new();
        let gains = osmt_core::listen_gains_in(show, section);
        for (t, (id, l, r)) in show.tracks().iter().zip(gains) {
            if t.is_play() {
                self.set_mix_play_gain(id, l, r);
                continue;
            }
            if !live_inputs || !t.is_available(u32::from(channels)) {
                continue;
            }
            let Some(slot) = (t.channel as usize).checked_sub(1) else {
                continue;
            };
            if let Some(strip) = t.mix.running_strip() {
                strips.push(WantedStrip {
                    track_id: id,
                    slot,
                    gains: Some((l, r)),
                    strip,
                });
            } else if let Some(g) = sums.get_mut(slot) {
                // Tracks on one input without strips share its gain.
                g.0 += l;
                g.1 += r;
            }
        }
        self.input.set_mix_strips(&strips);
        self.input.set_mix_gains(&sums);
        if let Some(p) = &self.playout {
            p.set_strips(show);
        }
    }

    /// The meters of a track's running channel strip.
    pub fn strip_meters(&self, track_id: u32) -> Option<Arc<crate::strip_run::StripMeters>> {
        let play = self.playout.as_ref().and_then(|p| p.strip_meters(track_id));
        play.or_else(|| self.input.mix_gains()?.strip_meters(track_id))
    }

    /// Whether a play-track output stream is open on the device.
    pub fn has_play_output(&self) -> bool {
        self.playout.is_some()
    }

    /// Sets a play track's send level as a linear gain (FR-34, see
    /// [`osmt_core::Track::output_gain`]). Returns whether it
    /// has a lane. Takes effect within one buffer.
    pub fn set_send_gain(&self, track_id: u32, gain: f32) -> bool {
        self.playout
            .as_ref()
            .is_some_and(|p| p.set_send_gain(track_id, gain))
    }

    /// Play-track samples output as silence because the media reader fell
    /// behind (NFR-11: counted apart from recording dropouts; should be 0).
    pub fn play_underrun_frames(&self) -> u64 {
        self.playout.as_ref().map_or(0, Playout::underrun_frames)
    }

    /// Play-track underrun events.
    pub fn play_underruns(&self) -> u64 {
        self.playout.as_ref().map_or(0, Playout::underruns)
    }

    /// Play-track samples limited to full scale (overlapping segments, or
    /// lanes on one channel, that clipped).
    pub fn play_limited(&self) -> u64 {
        self.playout.as_ref().map_or(0, Playout::limited)
    }

    /// Play output stream errors reported by the backend.
    pub fn play_stream_errors(&self) -> u64 {
        self.playout.as_ref().map_or(0, Playout::stream_errors)
    }

    /// Tied segments started since the play output opened.
    pub fn play_tied_starts(&self) -> u64 {
        self.playout.as_ref().map_or(0, Playout::tied_starts)
    }

    // ------------------------------------------------------------- click

    /// The click's settings (FR-30): its play track, sound, accent and
    /// level; `None` for no click. Kept when the play output reopens.
    pub fn set_click(&self, settings: Option<ClickSettings>) {
        self.control.set_click(settings);
    }

    /// Switches the click on or off (FR-30). It sounds on its play track's
    /// lane of the play output, also while not recording. Switched on, it
    /// goes on with the current song's tempo if that song set one (or a
    /// tempo was set by hand since), else starts now at `fallback`, with
    /// beat 1 now.
    pub fn set_click_on(&self, on: bool, fallback: Tempo) {
        self.control.set_click_on(on, fallback);
    }

    /// A tempo set by hand (tap, remote): it takes over at the next beat,
    /// keeping the bar count.
    pub fn set_click_tempo(&self, tempo: Tempo) {
        self.control.set_click_tempo(tempo);
    }

    /// Whether the click is on, and the tempo it uses (from the last song
    /// with a BPM, or set by hand).
    pub fn click(&self) -> (bool, Option<Tempo>) {
        self.control.click()
    }

    /// Click beats sounded since the play output opened (tests, status).
    pub fn click_beats(&self) -> u64 {
        self.playout.as_ref().map_or(0, Playout::click_beats)
    }

    /// Renders `blocks` blocks of the play output on a manually stepped fake
    /// device and returns the interleaved output (tests).
    pub fn step_play_output(&mut self, blocks: usize) -> Result<Vec<f32>> {
        match &mut self.playout {
            Some(p) => p.step(blocks),
            None => Err(EngineError::NotSteppable),
        }
    }

    /// Test hook: stops or resumes the play-track media reader, to provoke
    /// play underruns.
    #[doc(hidden)]
    pub fn set_play_reader_paused(&self, paused: bool) {
        if let Some(p) = &self.playout {
            p.set_reader_paused(paused);
        }
    }

    /// Test hook: pauses or resumes consuming the capture ring, to provoke
    /// dropouts deterministically.
    #[doc(hidden)]
    pub fn set_writer_paused(&self, paused: bool) -> Result<()> {
        self.send(Command::Pause(paused))
    }

    fn send(&self, c: Command) -> Result<()> {
        self.cmd.send(c).map_err(|_| EngineError::WriterGone)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Finish any recording cleanly before the stream goes away.
        let _ = self.cmd.send(Command::Pause(false));
        let (reply, rx) = bounded(1);
        if self
            .cmd
            .send(Command::Stop {
                at: self.input.stats().frames(),
                reply,
            })
            .is_ok()
        {
            let _ = rx.recv_timeout(REPLY_TIMEOUT);
        }
        let _ = self.cmd.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // Let the backup write what it still holds.
        self.wait_backup(Duration::from_secs(30));
    }
}

/// What the play lanes play while recording (FR-31): the show's fixed
/// segments (timeline 0 is the record start), and its tied segments, ready
/// for their songs' starts, in setlist order (the first songs' starts are
/// pre-loaded first). Tracks no longer in play mode stay silent; segments
/// tied to a song not in the setlist are unplaced.
fn live_cue(show: &ShowConfig, lanes: &[PlayLane], rate: u32, media_root: Option<PathBuf>) -> Cue {
    let ids: Vec<u32> = lanes
        .iter()
        .map(|l| l.track_id)
        .filter(|&id| show.track(id).is_some_and(|t| t.is_play()))
        .collect();
    let placements =
        osmt_core::placements(show.segments(), &ids, &[osmt_core::Run::at(0)], &[], rate);
    let mut tied: Vec<(usize, u32, TiedSpec)> = show
        .segments()
        .iter()
        .filter_map(|s| {
            let Anchor::Tied { song, offset_s } = s.anchor else {
                return None;
            };
            if !ids.contains(&s.track_id) {
                return None;
            }
            let lane = lanes.iter().position(|l| l.track_id == s.track_id)?;
            let pos = show.setlist.as_ref()?.position(song)?;
            let offset = (offset_s * f64::from(rate)).round() as i64;
            Some((
                pos,
                s.id,
                TiedSpec {
                    lane,
                    song,
                    offset,
                    file: s.file.clone(),
                },
            ))
        })
        .collect();
    tied.sort_by_key(|&(pos, id, _)| (pos, id));
    Cue {
        placements,
        tied: tied.into_iter().map(|(_, _, t)| t).collect(),
        media_root,
    }
}

// ------------------------------------------------------------------ writer

/// One track being recorded.
struct RecTrack {
    track_id: u32,
    /// 0-based column in the writer's frames: the device channel, or for a
    /// printed play track, the input channel count + its print lane.
    channel_index: usize,
    name: String,
    /// A printed play track (FR-33).
    printed: bool,
}

impl RecTrack {
    fn bext_description(&self, take: u32) -> String {
        if self.printed {
            naming::bext_description_printed(&self.name, take)
        } else {
            naming::bext_description(&self.name, take)
        }
    }
}

/// Printed play tracks while recording (FR-33): audio from the print ring,
/// by output frame, until the writer reaches it.
struct PrintIn {
    /// Printed lanes (samples per frame).
    lanes: usize,
    /// Samples for frames `max(from, silent_until)..next`, `lanes` per
    /// frame; frames before `silent_until` are silence.
    buf: VecDeque<f32>,
    from: u64,
    next: u64,
    /// Record press: the pre-roll before it is silent (FR-35).
    silent_until: u64,
    /// When `next` last moved.
    moved: Instant,
}

impl PrintIn {
    /// Drops printed audio before frame `f` (the writer is past it).
    fn trim(&mut self, f: u64) {
        if self.from >= f {
            return;
        }
        let first = self.from.max(self.silent_until);
        if f > first {
            let have = self.next.min(f) - first;
            self.buf.drain(..have as usize * self.lanes);
        }
        self.from = f;
        self.next = self.next.max(f);
    }
}

/// One track's open files in a take.
struct TrackFiles {
    wav: WavWriter<File>,
    peak_file: PeakFileWriter,
    builder: PeakBuilder,
    peaks_sent: u64,
    pending: Vec<Peak>,
    /// Level statistics of the samples written (FR-44).
    stats: LevelStats,
}

/// A take's open files (current, or pre-opened for the next splice).
struct OpenTake {
    alloc: TakeAllocation,
    files: Vec<TrackFiles>,
}

/// A marker waiting for the writer to reach its frame.
struct PendingMarker {
    at: u64,
    /// `None` for auto-markers: named when placed (Song N, Song N end).
    name: Option<String>,
    source: MarkerSource,
    kind: Option<MarkerKind>,
    /// The setlist song a Go starts.
    song: Option<u32>,
    via: Option<MarkerVia>,
}

/// A requested stop: the frame to stop at and who is waiting for the session.
struct PendingStop {
    at: u64,
    reply: Option<Sender<Result<Session>>>,
}

struct Recording {
    folder: RecordingFolder,
    session: Session,
    spec: WavSpec,
    tracks: Vec<RecTrack>,
    current: OpenTake,
    next: Option<OpenTake>,
    /// Device frame where recording starts (frames before are discarded).
    start_frame: u64,
    started: bool,
    /// Device frame where the current take started.
    take_start_frame: u64,
    /// Frames written to the current take.
    take_frames: u64,
    /// start_sample of the take that began at `first_frame`.
    base_sample: u64,
    first_frame: u64,
    splices: VecDeque<u64>,
    markers: Vec<PendingMarker>,
    /// Auto-marker levels and detector, if on (FR-27).
    auto: Option<AutoLevels>,
    /// The latest song starts (frame, name, setlist ID), for naming end
    /// markers, which are placed back in time after a later start may
    /// already have been placed.
    songs: VecDeque<(u64, String, Option<u32>)>,
    /// The next setlist song (FR-29).
    cursor: SetlistCursor,
    stop: Option<PendingStop>,
    auto_limit: Option<u64>,
    last_autosave: Instant,
    last_disk: Instant,
    disk_warned: bool,
    last_peaks: Instant,
    /// Lowest take number to use (free in the backup copy, FR-32).
    min_take: u32,
    /// The backup copy, while it takes part (FR-32).
    backup: Option<BackupWriter>,
    /// Recorded tracks come first in `tracks`; printed play tracks follow.
    record_count: usize,
    /// Printed play tracks (FR-33), if any.
    print: Option<PrintIn>,
}

impl Recording {
    /// ID of the setlist song the next song start takes.
    fn next_song(&self) -> Option<u32> {
        let setlist = self.session.show.setlist.as_ref()?;
        self.cursor.next(setlist).map(|s| s.id)
    }
}

/// State the writer shares with the [`Recorder`].
struct WriterShared {
    play_until: Arc<AtomicU64>,
    control: Arc<PlayControl>,
    backup_state: Arc<SharedState>,
    draining: Arc<Mutex<Vec<Draining>>>,
    print_missing: Arc<AtomicU64>,
    pre_waiting: Arc<AtomicBool>,
}

struct Writer {
    cap: CaptureConsumer,
    channels: usize,
    sample_rate: u32,
    opts: RecorderOptions,
    events: Sender<RecorderEvent>,
    next_frame: u64,
    drops: VecDeque<Dropout>,
    gap_left: u64,
    zeros: Vec<f32>,
    scratch: Vec<f32>,
    chunk_buf: Vec<f32>,
    auto_events: Vec<AutoEvent>,
    rec: Option<Recording>,
    paused: bool,
    /// Where the play tracks stop (set when recording ends).
    play_until: Arc<AtomicU64>,
    /// Song starts go to the play output (tied segments, click tempo).
    control: Arc<PlayControl>,
    backup_state: Arc<SharedState>,
    draining: Arc<Mutex<Vec<Draining>>>,
    /// The play output's print ring (FR-33).
    print_src: Option<PrintSource>,
    print_missing: Arc<AtomicU64>,
    /// Frames widened with printed lanes.
    wide_buf: Vec<f32>,
    /// Device frame of the next frame written to files: `next_frame`,
    /// or behind it while a pre-roll is being written (FR-35).
    pos: u64,
    /// The pre-roll memory (FR-35), if on.
    pre: Option<PreRollBuf>,
    /// A pre-roll change waiting until the kept audio is written.
    pre_pending: Option<Option<(Vec<usize>, usize)>>,
    /// Kept audio as full device frames, for writing.
    pre_out: Vec<f32>,
    /// Shown by [`Recorder::pre_roll_waiting`].
    pre_waiting: Arc<AtomicBool>,
}

impl Writer {
    fn new(
        cap: CaptureConsumer,
        channels: usize,
        sample_rate: u32,
        opts: RecorderOptions,
        events: Sender<RecorderEvent>,
        shared: WriterShared,
    ) -> Self {
        let WriterShared {
            play_until,
            control,
            backup_state,
            draining,
            print_missing,
            pre_waiting,
        } = shared;
        Writer {
            cap,
            channels: channels.max(1),
            sample_rate,
            opts,
            events,
            next_frame: 0,
            drops: VecDeque::new(),
            gap_left: 0,
            zeros: vec![0.0; MAX_CHUNK * channels.max(1)],
            scratch: Vec::with_capacity(MAX_CHUNK),
            chunk_buf: Vec::with_capacity(MAX_CHUNK * channels.max(1)),
            auto_events: Vec::new(),
            rec: None,
            paused: false,
            play_until,
            control,
            backup_state,
            draining,
            print_src: None,
            print_missing,
            wide_buf: Vec::new(),
            pos: 0,
            pre: None,
            pre_pending: None,
            pre_out: Vec::new(),
            pre_waiting,
        }
    }

    fn emit(&self, e: RecorderEvent) {
        let _ = self.events.send(e);
    }

    /// Reports the next song (FR-29); the play output loads its tied
    /// segments' starts if they are not in memory yet.
    fn next_song(&self, next: Option<u32>) {
        self.control.next_song(next);
        self.emit(RecorderEvent::NextSong(next));
    }

    fn run(mut self, cmds: Receiver<Command>) {
        loop {
            loop {
                match cmds.try_recv() {
                    Ok(c) => {
                        if !self.handle(c) {
                            return;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.finish_now(StopReason::User);
                        return;
                    }
                }
            }
            let progressed = !self.paused && self.pump();
            self.periodic();
            if !progressed {
                match cmds.recv_timeout(Duration::from_millis(2)) {
                    Ok(c) => {
                        if !self.handle(c) {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        self.finish_now(StopReason::User);
                        return;
                    }
                }
            }
        }
    }

    /// Handles a command; returns false to exit the thread.
    fn handle(&mut self, c: Command) -> bool {
        match c {
            Command::Record {
                folder,
                session,
                backup,
                print,
                at,
                reply,
            } => {
                let r = self.start(folder, *session, backup, &print, at);
                let _ = reply.send(r);
            }
            Command::PreRoll(setting) => {
                self.pre_pending = Some(setting);
                self.apply_pre_roll();
            }
            Command::PrintSource(src) => self.print_src = src,
            Command::Splice { at } => {
                if let Some(rec) = &mut self.rec {
                    rec.splices.push_back(at);
                }
            }
            Command::Marker {
                at,
                name,
                source,
                kind,
                song,
                via,
            } => {
                if let Some(rec) = &mut self.rec {
                    if let Some(auto) = &mut rec.auto {
                        auto.song_started_at(at);
                    }
                    rec.markers.push(PendingMarker {
                        at,
                        name,
                        source,
                        kind,
                        song,
                        via,
                    });
                }
            }
            Command::EditMarker { id, edit } => self.edit_marker(id, edit),
            Command::AutoMarkers(settings) => {
                if let Some(rec) = &mut self.rec {
                    rec.auto = settings.filter(|s| s.enabled).and_then(|s| {
                        auto_levels(&s, self.sample_rate, &rec.tracks[..rec.record_count])
                    });
                    let state = rec.auto.as_ref().map(AutoLevels::state);
                    self.emit(RecorderEvent::AutoMarkers(state));
                }
            }
            Command::NextSong(song) => {
                if let Some(rec) = &mut self.rec {
                    rec.cursor.pick(song);
                    let next = rec.next_song();
                    self.next_song(next);
                }
            }
            Command::Setlist(setlist) => {
                if let Some(rec) = &mut self.rec {
                    rec.session.show.setlist = setlist;
                    let next = rec.next_song();
                    self.next_song(next);
                }
            }
            Command::Stop { at, reply } => match &mut self.rec {
                Some(rec) => {
                    rec.stop = Some(PendingStop {
                        at,
                        reply: Some(reply),
                    })
                }
                None => {
                    let _ = reply.send(Err(EngineError::NotRecording));
                }
            },
            Command::Pause(p) => self.paused = p,
            Command::Shutdown => {
                self.finish_now(StopReason::User);
                return false;
            }
        }
        true
    }

    // ---------------------------------------------------------------- start

    fn start(
        &mut self,
        folder: RecordingFolder,
        mut session: Session,
        backup: Option<BackupFolder>,
        print: &[u32],
        at: u64,
    ) -> Result<(u32, u64)> {
        if self.rec.is_some() {
            return Err(EngineError::AlreadyRecording);
        }
        let mut tracks: Vec<RecTrack> = session
            .show
            .recordable_tracks(self.channels as u32)
            .into_iter()
            .map(|t| RecTrack {
                track_id: t.id,
                channel_index: t.channel as usize - 1,
                name: t.name.clone(),
                printed: false,
            })
            .collect();
        if tracks.is_empty() {
            return Err(EngineError::NothingToRecord);
        }
        let record_count = tracks.len();
        // Printed play tracks (FR-33) follow, as extra columns after the
        // input channels, in print-ring order. Without a print ring there
        // is nothing to print.
        if self.print_src.is_some() {
            for (lane, &id) in print.iter().enumerate() {
                if let Some(t) = session.show.track(id) {
                    tracks.push(RecTrack {
                        track_id: id,
                        channel_index: self.channels + lane,
                        name: t.name.clone(),
                        printed: true,
                    });
                }
            }
        }
        let print_lanes = tracks.len() - record_count;
        let format = match session.show.sample_format {
            osmt_core::SampleFormat::Pcm24 => osmt_wav::SampleFormat::Pcm24,
            osmt_core::SampleFormat::F32 => osmt_wav::SampleFormat::F32,
        };
        let spec = WavSpec {
            sample_rate: self.sample_rate,
            format,
        };
        let base_sample = session
            .takes
            .iter()
            .map(|t| t.start_sample + t.length_samples)
            .max()
            .unwrap_or(0);
        let min_take = backup.as_ref().map_or(1, |b| b.min_take);
        let current = open_take(
            &folder,
            &session,
            &tracks,
            spec,
            &self.opts,
            base_sample,
            min_take,
        )?;
        // Pre-roll (FR-35): start up to its length before the press, at
        // the oldest frame kept (frames not read yet are in the ring).
        let pressed = at.max(self.next_frame);
        let mut start_frame = pressed;
        if let Some(p) = &mut self.pre {
            let oldest = if p.frames() > 0 {
                p.front()
            } else {
                self.next_frame
            };
            start_frame = pressed
                .saturating_sub(p.max_frames() as u64)
                .max(oldest)
                .min(pressed);
            p.drop_before(start_frame);
        }
        let pre_roll = pressed - start_frame;
        let mut take = new_take(&current, base_sample, false);
        take.pre_roll_samples = pre_roll;
        let number = take.id;
        session.add_take(take);
        folder.save_session(&session)?;
        let mut backup = backup.and_then(|b| {
            self.start_backup(b, &folder, &tracks, spec, &current, base_sample, &session)
        });
        if let Some(b) = &mut backup {
            b.allow_burst(pre_roll);
        }
        if backup.is_none() {
            self.backup_state.set_off();
        }

        let bytes_per_sample = u64::from(format.bytes_per_sample());
        let auto_limit = [
            self.opts
                .auto_splice
                .every_minutes
                .map(|m| (m * 60.0 * f64::from(self.sample_rate)) as u64),
            self.opts
                .auto_splice
                .every_gb
                .map(|g| (g * 1e9 / bytes_per_sample as f64) as u64),
        ]
        .into_iter()
        .flatten()
        .filter(|&n| n > 0)
        .min();

        let now = Instant::now();
        let auto_settings = session.show.auto_marker_settings();
        let auto = auto_settings
            .enabled
            .then(|| auto_levels(&auto_settings, self.sample_rate, &tracks[..record_count]))
            .flatten();
        let auto_state = auto.as_ref().map(AutoLevels::state);
        let cursor = SetlistCursor::after(session.song_starts().into_iter().map(|(id, _)| id));
        let mut rec = Recording {
            folder,
            session,
            spec,
            tracks,
            current,
            next: None,
            start_frame,
            started: false,
            take_start_frame: start_frame,
            take_frames: 0,
            base_sample,
            first_frame: start_frame,
            splices: VecDeque::new(),
            markers: Vec::new(),
            auto,
            songs: VecDeque::new(),
            cursor,
            stop: None,
            auto_limit,
            last_autosave: now,
            last_disk: now.checked_sub(Duration::from_secs(10)).unwrap_or(now),
            disk_warned: false,
            last_peaks: now,
            min_take,
            backup,
            record_count,
            // Nothing is sent to the play tracks before the press: the
            // pre-roll of printed tracks is silence (FR-35, FR-33).
            print: (print_lanes > 0).then(|| PrintIn {
                lanes: print_lanes,
                buf: VecDeque::new(),
                from: start_frame,
                next: pressed,
                silent_until: pressed,
                moved: now,
            }),
        };
        rec.next = self.preopen(&rec);
        let next_song = rec.next_song();
        self.rec = Some(rec);
        self.emit(RecorderEvent::TakeStarted {
            take: number,
            start_sample: base_sample,
            spliced: false,
            pre_roll_samples: pre_roll,
        });
        self.emit(RecorderEvent::AutoMarkers(auto_state));
        self.next_song(next_song);
        Ok((number, pre_roll))
    }

    /// Starts the backup copy of a recording (FR-32) with its first take.
    /// A backup that cannot start is reported; the recording goes on.
    #[allow(clippy::too_many_arguments)]
    fn start_backup(
        &self,
        backup: BackupFolder,
        main: &RecordingFolder,
        tracks: &[RecTrack],
        spec: WavSpec,
        first: &OpenTake,
        start_sample: u64,
        session: &Session,
    ) -> Option<BackupWriter> {
        let setup = BackupSetup {
            folder: backup.folder,
            main_root: main.root().to_path_buf(),
            tracks: tracks
                .iter()
                .map(|t| BackupTrack {
                    channel_index: t.channel_index,
                    name: t.name.clone(),
                    printed: t.printed,
                })
                .collect(),
            channels: self.channels + tracks.iter().filter(|t| t.printed).count(),
            spec,
            wav: self.opts.wav,
            free_space: self.opts.free_space.clone(),
            disk_warn_seconds: self.opts.disk_warn_seconds,
            opts: self.opts.backup.clone(),
            events: self.events.clone(),
            state: self.backup_state.clone(),
        };
        match BackupWriter::start(setup, self.sample_rate) {
            Ok(b) => {
                b.open(first.alloc.number, file_names(first), start_sample);
                b.session(session);
                self.emit(RecorderEvent::Backup {
                    state: BackupState::Ok,
                    message: None,
                });
                Some(b)
            }
            Err(e) => {
                self.backup_state.set_stopped();
                self.emit(RecorderEvent::Backup {
                    state: BackupState::Stopped,
                    message: Some(format!("Backup could not start: {e}.")),
                });
                None
            }
        }
    }

    /// Pre-opens the next take's files; on failure the splice opens them itself.
    fn preopen(&self, rec: &Recording) -> Option<OpenTake> {
        match open_take(
            &rec.folder,
            &rec.session,
            &rec.tracks,
            rec.spec,
            &self.opts,
            0,
            rec.min_take,
        ) {
            Ok(t) => Some(t),
            Err(e) => {
                self.emit(RecorderEvent::Error(format!(
                    "could not pre-open the next take: {e}"
                )));
                None
            }
        }
    }

    // ----------------------------------------------------------------- pump

    /// Moves audio from the ring into files, at most one chunk per call so
    /// that commands (markers, splices) are handled between chunks, before
    /// the writer gets far past the frame they were sent at. Returns whether
    /// anything was consumed.
    fn pump(&mut self) -> bool {
        let ring_frames = self.cap.audio.slots() / self.channels;
        // Read dropout records after the audio count: any gap before audio we
        // can see was recorded before that audio (see capture.rs).
        while let Ok(d) = self.cap.drops.pop() {
            self.drops.push_back(d);
        }
        self.apply_pre_roll();
        if self.pre_roll_active() {
            return self.pump_pre_roll(ring_frames);
        }
        self.pos = self.next_frame;
        let mut progressed = false;
        loop {
            self.apply_boundaries();
            if self.gap_left == 0 {
                if let Some(d) = self.drops.front().copied() {
                    if d.at <= self.next_frame {
                        self.drops.pop_front();
                        self.gap_left = d.frames;
                        self.emit(RecorderEvent::Dropout { frames: d.frames });
                    }
                }
            }
            let boundary = self.frames_to_boundary().unwrap_or(u64::MAX);
            // Printed play tracks (FR-33): write only frames whose printed
            // audio has arrived, or silence once it is overdue.
            let (print_limit, pad) = self.print_limit(ring_frames);
            if print_limit == 0 {
                break;
            }
            if self.gap_left > 0 {
                let n = self
                    .gap_left
                    .min(boundary)
                    .min(print_limit)
                    .min(MAX_CHUNK as u64) as usize;
                if n == 0 {
                    // Cannot happen after apply_boundaries; never spin.
                    break;
                }
                let zeros = std::mem::take(&mut self.zeros);
                self.write_frames(&zeros[..n * self.channels], n, pad);
                self.zeros = zeros;
                self.gap_left -= n as u64;
                self.next_frame += n as u64;
                self.pos = self.next_frame;
                progressed = true;
                continue;
            }
            let until_drop = self
                .drops
                .front()
                .map_or(u64::MAX, |d| d.at.saturating_sub(self.next_frame));
            let n = (ring_frames as u64)
                .min(until_drop)
                .min(boundary)
                .min(print_limit)
                .min(MAX_CHUNK as u64) as usize;
            if n == 0 {
                break;
            }
            // Copy out and release the ring space before the (slow) disk write.
            let mut buf = std::mem::take(&mut self.chunk_buf);
            buf.clear();
            match self.cap.audio.read_chunk(n * self.channels) {
                Ok(chunk) => {
                    let (a, b) = chunk.as_slices();
                    buf.extend_from_slice(a);
                    buf.extend_from_slice(b);
                    chunk.commit_all();
                }
                Err(_) => {
                    self.chunk_buf = buf;
                    break;
                }
            }
            self.write_frames(&buf, n, pad);
            self.chunk_buf = buf;
            self.next_frame += n as u64;
            self.pos = self.next_frame;
            progressed = true;
            break;
        }
        progressed
    }

    // -------------------------------------------------------------- pre-roll

    /// Whether audio goes through the pre-roll memory (FR-35): always while
    /// not recording, and while recording until the kept audio is written.
    fn pre_roll_active(&self) -> bool {
        match (&self.pre, &self.rec) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(p), Some(_)) => p.frames() > 0,
        }
    }

    /// Applies a waiting pre-roll change once no kept audio still has to
    /// be written. New channels start empty; a new length keeps the newest
    /// audio. Off frees the memory.
    fn apply_pre_roll(&mut self) {
        if self.pre_pending.is_none() {
            return;
        }
        let writing = self.rec.is_some() && self.pre.as_ref().is_some_and(|p| p.frames() > 0);
        if writing {
            return;
        }
        let Some(setting) = self.pre_pending.take() else {
            return;
        };
        match setting {
            None => self.pre = None,
            Some((cols, frames)) => match &mut self.pre {
                Some(p) if p.cols() == cols.as_slice() => p.set_max_frames(frames, MAX_CHUNK),
                _ => {
                    self.pre = None;
                    self.pre = Some(PreRollBuf::new(cols, frames, MAX_CHUNK));
                }
            },
        }
        self.show_pre_waiting();
    }

    /// Publishes whether the pre-roll waits for a signal.
    fn show_pre_waiting(&self) {
        let waiting = self.pre.as_ref().is_some_and(PreRollBuf::waiting);
        self.pre_waiting.store(waiting, Ordering::Relaxed);
    }

    /// One step with the pre-roll memory (FR-35): while recording, writes
    /// a chunk of the kept audio to the files; then reads a chunk of the
    /// capture ring into the memory, so the ring never fills while the
    /// pre-roll goes to disk (NFR-03). Not recording, only the newest
    /// pre-roll length is kept.
    fn pump_pre_roll(&mut self, ring_frames: usize) -> bool {
        let mut progressed = false;
        if self.rec.is_some() {
            if let Some(p) = &self.pre {
                self.pos = p.front();
            }
            self.apply_boundaries();
            let started = self.rec.as_ref().is_some_and(|r| r.started);
            let kept = self.pre.as_ref().map_or(0, PreRollBuf::frames);
            if started && kept > 0 {
                let boundary = self.frames_to_boundary().unwrap_or(u64::MAX);
                let (print_limit, pad) = self.print_limit(ring_frames);
                let n = (kept as u64)
                    .min(boundary)
                    .min(print_limit)
                    .min(MAX_CHUNK as u64) as usize;
                if n > 0 {
                    let mut out = std::mem::take(&mut self.pre_out);
                    if let Some(p) = &mut self.pre {
                        p.take_frames(n, self.channels, &mut out);
                    }
                    self.write_frames(&out, n, pad);
                    self.pre_out = out;
                    self.pos += n as u64;
                    progressed = true;
                }
            }
        }
        // Read on behind the kept audio.
        let recording = self.rec.is_some();
        let Some(room) = self.pre.as_ref().map(PreRollBuf::room) else {
            return progressed;
        };
        if self.gap_left == 0 {
            if let Some(d) = self.drops.front().copied() {
                if d.at <= self.next_frame {
                    self.drops.pop_front();
                    self.gap_left = d.frames;
                    self.emit(RecorderEvent::Dropout { frames: d.frames });
                }
            }
        }
        let room = if recording { room } else { MAX_CHUNK };
        if self.gap_left > 0 {
            let n = self.gap_left.min(room as u64).min(MAX_CHUNK as u64) as usize;
            if n > 0 {
                if let Some(p) = &mut self.pre {
                    p.push_silence(self.next_frame, n);
                }
                self.gap_left -= n as u64;
                self.next_frame += n as u64;
                progressed = true;
            }
        } else {
            let until_drop = self
                .drops
                .front()
                .map_or(u64::MAX, |d| d.at.saturating_sub(self.next_frame));
            let n = (ring_frames as u64)
                .min(until_drop)
                .min(room as u64)
                .min(MAX_CHUNK as u64) as usize;
            if n > 0 {
                if let Ok(chunk) = self.cap.audio.read_chunk(n * self.channels) {
                    let (a, b) = chunk.as_slices();
                    if let Some(p) = &mut self.pre {
                        let split = a.len() / self.channels;
                        p.push(self.next_frame, a, self.channels, split);
                        p.push(self.next_frame + split as u64, b, self.channels, n - split);
                    }
                    chunk.commit_all();
                    self.next_frame += n as u64;
                    progressed = true;
                }
            }
        }
        if !recording {
            if let Some(p) = &mut self.pre {
                p.trim();
            }
        }
        self.show_pre_waiting();
        progressed
    }

    /// Frames until the next frame where something must happen (start,
    /// splice, auto-splice, stop). `None` if nothing is scheduled.
    fn frames_to_boundary(&self) -> Option<u64> {
        let rec = self.rec.as_ref()?;
        let f = self.pos;
        let mut at: Vec<u64> = Vec::with_capacity(4);
        if !rec.started {
            at.push(rec.start_frame);
        } else {
            at.extend(rec.splices.front());
            at.extend(rec.stop.as_ref().map(|s| s.at));
            if let Some(limit) = rec.auto_limit {
                at.push(rec.take_start_frame + limit);
            }
        }
        at.into_iter().map(|x| x.saturating_sub(f)).min()
    }

    /// Printed play tracks (FR-33): how many frames from the writer's
    /// position may be written now, and whether missing printed audio is
    /// written as silence (it is overdue). `u64::MAX` when nothing prints.
    fn print_limit(&mut self, ring_frames: usize) -> (u64, bool) {
        self.drain_print();
        let f = self.pos;
        let Some(pi) = self
            .rec
            .as_mut()
            .filter(|r| r.started)
            .and_then(|r| r.print.as_mut())
        else {
            return (u64::MAX, false);
        };
        pi.trim(f);
        let ready = pi.next.saturating_sub(f);
        if ready > 0 {
            return (ready, false);
        }
        let overdue = ring_frames as f64 >= PRINT_WAIT_SECONDS * f64::from(self.sample_rate)
            || pi.moved.elapsed() >= PRINT_WAIT;
        if overdue {
            (u64::MAX, true)
        } else {
            (0, false)
        }
    }

    /// Takes printed audio from the print ring (FR-33). Blocks before the
    /// writer's position are dropped; a gap (the ring was full) becomes
    /// silence. Nothing is taken while not recording, so a recording that
    /// is about to start finds its first blocks.
    fn drain_print(&mut self) {
        let (Some(src), Some(rec)) = (self.print_src.as_mut(), self.rec.as_mut()) else {
            return;
        };
        let Some(pi) = rec.print.as_mut() else {
            return;
        };
        let lanes = pi.lanes;
        let mut missing = 0u64;
        while let Ok(b) = src.blocks.pop() {
            let total = b.frames as usize * b.lanes as usize;
            // The samples were pushed before their block.
            let Ok(chunk) = src.samples.read_chunk(total) else {
                continue;
            };
            let end = b.frame + u64::from(b.frames);
            if b.lanes as usize != lanes || end <= pi.next {
                chunk.commit_all();
                continue;
            }
            if b.frame > pi.next {
                let gap = b.frame - pi.next;
                pi.buf
                    .extend(std::iter::repeat_n(0.0, gap as usize * lanes));
                missing += gap;
                pi.next = b.frame;
            }
            let skip = (pi.next - b.frame) as usize * lanes;
            let (x, y) = chunk.as_slices();
            pi.buf.extend(x.iter().chain(y).skip(skip).copied());
            chunk.commit_all();
            pi.next = end;
            pi.moved = Instant::now();
        }
        if missing > 0 {
            self.print_missing.fetch_add(missing, Ordering::Relaxed);
        }
    }

    /// Writes `n` frames of input (`channels` per frame), with the printed
    /// lanes added as extra columns while play tracks print (FR-33).
    /// `pad`: printed audio that has not arrived is written as silence.
    fn write_frames(&mut self, input: &[f32], n: usize, pad: bool) {
        let ch = self.channels;
        let Some(pi) = self
            .rec
            .as_mut()
            .filter(|r| r.started)
            .and_then(|r| r.print.as_mut())
        else {
            self.consume(input, &[], n, ch);
            return;
        };
        let lanes = pi.lanes;
        let mut wide = std::mem::take(&mut self.wide_buf);
        wide.clear();
        let mut missing = 0u64;
        for (k, frame) in input.chunks_exact(ch).take(n).enumerate() {
            wide.extend_from_slice(frame);
            if pi.from + (k as u64) < pi.silent_until {
                wide.extend(std::iter::repeat_n(0.0, lanes));
            } else if pi.buf.len() >= lanes {
                wide.extend(pi.buf.drain(..lanes));
            } else {
                // Only when overdue (`pad`): print_limit never lets the
                // writer past printed audio otherwise.
                debug_assert!(pad);
                pi.buf.clear();
                wide.extend(std::iter::repeat_n(0.0, lanes));
                missing += 1;
            }
        }
        pi.from += n as u64;
        pi.next = pi.next.max(pi.from);
        if missing > 0 {
            self.print_missing.fetch_add(missing, Ordering::Relaxed);
        }
        self.consume(&wide, &[], n, ch + lanes);
        self.wide_buf = wide;
    }

    /// Writes `n` interleaved frames of `stride` columns (split across `a`
    /// and `b`) to the current take, if recording.
    fn consume(&mut self, a: &[f32], b: &[f32], n: usize, stride: usize) {
        let Some(rec) = self.rec.as_mut() else {
            return;
        };
        if !rec.started {
            return;
        }
        let ch = stride;
        let mut failed = None;
        // Statistics see the samples as the file stores them (FR-44).
        let pcm24 = rec.spec.format == SampleFormat::Pcm24;
        if let Some(auto) = &mut rec.auto {
            auto.begin_block(self.pos);
        }
        for (i, (track, files)) in rec
            .tracks
            .iter()
            .zip(rec.current.files.iter_mut())
            .enumerate()
        {
            self.scratch.clear();
            for part in [a, b] {
                self.scratch.extend(
                    part.chunks_exact(ch)
                        .map(|frame| frame[track.channel_index]),
                );
            }
            if let Err(e) = files.wav.write_samples(&self.scratch) {
                failed = Some(format!("writing {}: {e}", track.name));
                break;
            }
            if i < rec.record_count {
                if let Some(auto) = &mut rec.auto {
                    auto.add(i, &self.scratch);
                }
            }
            if pcm24 {
                for &x in &self.scratch {
                    files.stats.add(pcm24_to_f32(f32_to_pcm24(x)));
                }
            } else {
                files.stats.push(&self.scratch);
            }
            let TrackFiles {
                builder, pending, ..
            } = files;
            builder.push(&self.scratch, |p| pending.push(p));
        }
        rec.take_frames += n as u64;
        if let Some(msg) = failed {
            self.fail(msg);
            return;
        }
        if let Some(backup) = &mut rec.backup {
            backup.audio(a, b, n);
        }
        if let Some(auto) = &mut rec.auto {
            let before = auto.state();
            auto.end_block(n, &mut self.auto_events);
            let after = auto.state();
            for e in self.auto_events.drain(..) {
                let (at, kind) = match e {
                    AutoEvent::SongStart { at } => (at, MarkerKind::SongStart),
                    AutoEvent::SongEnd { at } => (at, MarkerKind::SongEnd),
                };
                rec.markers.push(PendingMarker {
                    at,
                    name: None,
                    source: MarkerSource::Auto,
                    kind: Some(kind),
                    song: None,
                    via: None,
                });
            }
            if before != after {
                let _ = self.events.send(RecorderEvent::AutoMarkers(Some(after)));
            }
        }
    }

    // ----------------------------------------------------------- boundaries

    fn apply_boundaries(&mut self) {
        let f = self.pos;
        let Some(rec) = self.rec.as_mut() else {
            return;
        };
        if !rec.started {
            if rec.start_frame > f {
                return;
            }
            rec.started = true;
            rec.take_start_frame = f;
            rec.first_frame = f;
        }
        let stop_due = rec.stop.as_ref().is_some_and(|s| s.at <= f);
        self.place_markers(stop_due);
        let Some(rec) = self.rec.as_mut() else {
            return;
        };
        if stop_due {
            let reply = rec.stop.take().and_then(|s| s.reply);
            self.finish(StopReason::User, reply);
            return;
        }
        let mut splice = false;
        while rec.splices.front().is_some_and(|&s| s <= f) {
            rec.splices.pop_front();
            splice = true;
        }
        if rec.auto_limit.is_some_and(|l| rec.take_frames >= l) {
            splice = true;
        }
        if splice && rec.take_frames > 0 {
            self.splice();
        }
    }

    /// Places pending markers that are behind the writer (or at the stop
    /// frame), in frame order. A marker in the current take goes into the
    /// session and the take's WAV cue lists; one in an earlier, already
    /// closed take (an auto-marker placed back in time, FR-27) goes into the
    /// session only, since a finished WAV is never reopened.
    fn place_markers(&mut self, stop_due: bool) {
        let f = self.pos;
        let Some(rec) = self.rec.as_mut() else {
            return;
        };
        let (mut due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut rec.markers)
            .into_iter()
            .partition(|m| m.at < f || (stop_due && m.at <= f));
        rec.markers = later;
        due.sort_by_key(|m| m.at);
        for m in due {
            // Song starts (FR-27, FR-29): auto starts and Go always; any other
            // marker when it put the detector into a song. Each answer from
            // the detector is taken once, so ask for every named marker.
            let started_detector = m.name.is_some()
                && rec
                    .auto
                    .as_mut()
                    .is_some_and(|a| a.marker_started_song(m.at));
            if started_detector {
                let _ = self
                    .events
                    .send(RecorderEvent::AutoMarkers(Some(AutoState::InSong)));
            }
            let song_start = match m.kind {
                Some(MarkerKind::SongStart) => true,
                Some(MarkerKind::SongEnd) => false,
                None => started_detector || m.source == MarkerSource::Go,
            };
            let (name, kind, song) = if song_start {
                let starts = rec
                    .session
                    .markers
                    .iter()
                    .filter(|m| m.kind == Some(MarkerKind::SongStart))
                    .count();
                let setlist_song = match rec.session.show.setlist.as_ref() {
                    Some(setlist) => match m.song.and_then(|id| setlist.song(id)) {
                        Some(s) => {
                            rec.cursor.started(s.id);
                            Some(s.clone())
                        }
                        None => rec.cursor.start(setlist),
                    },
                    None => None,
                };
                let (name, id) = match setlist_song {
                    Some(s) => (s.name, Some(s.id)),
                    None => (
                        m.name.unwrap_or_else(|| format!("Song {}", starts + 1)),
                        None,
                    ),
                };
                if rec.songs.len() >= 8 {
                    rec.songs.pop_front();
                }
                rec.songs.push_back((m.at, name.clone(), id));
                // Tied segments and the click tempo (FR-30, FR-31); Go
                // already started them at once (counted once). A song
                // start from MIDI (FR-36) starts tied segments only if the
                // song allows automatic starts, like an auto-marker.
                if let Some(id) = id {
                    let gate = if m.via.is_some() && m.source != MarkerSource::Go {
                        MarkerSource::Auto
                    } else {
                        m.source
                    };
                    self.control.song_start(id, m.at, gate);
                }
                let next = rec.next_song();
                self.control.next_song(next);
                let _ = self.events.send(RecorderEvent::NextSong(next));
                (name, Some(MarkerKind::SongStart), id)
            } else if m.kind == Some(MarkerKind::SongEnd) {
                let started = rec.songs.iter().rev().find(|(at, ..)| *at <= m.at);
                let name = format!(
                    "{} end",
                    started.map_or("Song", |(_, name, _)| name.as_str())
                );
                (name, m.kind, started.and_then(|&(_, _, id)| id))
            } else {
                (m.name.unwrap_or_default(), None, None)
            };
            let in_current = m.at >= rec.take_start_frame;
            let (take, pos) = if in_current {
                let pos = (m.at - rec.take_start_frame).min(rec.take_frames);
                (rec.current.alloc.number, pos)
            } else {
                let timeline = rec.base_sample + m.at.saturating_sub(rec.first_frame);
                match rec.session.take_at(timeline) {
                    Some(t) => (t.id, timeline - t.start_sample),
                    None => (rec.current.alloc.number, 0),
                }
            };
            // A song start copies its song's tempo (FR-30).
            let tempo = (kind == Some(MarkerKind::SongStart))
                .then(|| {
                    let s = rec.session.show.setlist.as_ref()?.song(song?)?;
                    MarkerTempo::new(s.bpm?, s.time_signature())
                })
                .flatten();
            // And its section mix (FR-40).
            let mix = (kind == Some(MarkerKind::SongStart))
                .then(|| rec.session.show.setlist.as_ref()?.song(song?)?.mix.clone())
                .flatten();
            let Ok(id) = rec.session.add_marker_with(NewMarker {
                take,
                position_samples: pos,
                name: name.clone(),
                source: m.source,
                kind,
                song,
                tempo,
                via: m.via,
                mix,
            }) else {
                continue;
            };
            if take == rec.current.alloc.number {
                for files in &mut rec.current.files {
                    let _ = files.wav.add_marker(osmt_wav::Marker {
                        id,
                        position: pos,
                        label: name.clone(),
                    });
                }
                if let Some(b) = &rec.backup {
                    b.marker(take, id, pos, name.clone());
                }
            }
            if let Some(m) = rec.session.markers.iter().find(|m| m.id == id) {
                let _ = self.events.send(RecorderEvent::MarkerAdded(m.clone()));
            }
        }
    }

    /// Applies a marker edit while recording (FR-10, FR-30).
    fn edit_marker(&mut self, id: u32, edit: MarkerEdit) {
        let Some(rec) = self.rec.as_mut() else {
            return;
        };
        let Some(take) = rec
            .session
            .markers
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.take)
        else {
            return;
        };
        let open = take == rec.current.alloc.number;
        let cue = match edit {
            MarkerEdit::Rename(name) => {
                let name = name.trim();
                if name.is_empty() || !rec.session.rename_marker(id, name) {
                    return;
                }
                Some(Some(name.to_owned()))
            }
            MarkerEdit::Delete => {
                if !rec.session.delete_marker(id) {
                    return;
                }
                Some(None)
            }
            MarkerEdit::Tempo(t) => {
                if !rec.session.set_marker_tempo(id, t) {
                    return;
                }
                None
            }
            MarkerEdit::Mix(mix) => {
                if !rec.session.set_marker_mix(id, mix) {
                    return;
                }
                None
            }
        };
        if let (true, Some(label)) = (open, cue) {
            for files in &mut rec.current.files {
                match &label {
                    Some(l) => files.wav.rename_marker(id, l),
                    None => files.wav.remove_marker(id),
                };
            }
            if let Some(b) = &rec.backup {
                b.marker_edit(take, id, label);
            }
        }
        let event = match rec.session.markers.iter().find(|m| m.id == id) {
            Some(m) => RecorderEvent::MarkerChanged(m.clone()),
            None => RecorderEvent::MarkerDeleted(id),
        };
        let _ = self.events.send(event);
    }

    /// Closes the current take at the current frame and continues in the
    /// pre-opened next take (FR-23).
    fn splice(&mut self) {
        let f = self.pos;
        let Some(mut rec) = self.rec.take() else {
            return;
        };
        let start_sample = rec.base_sample + (f - rec.first_frame);
        let next = match rec.next.take() {
            Some(t) => Ok(t),
            None => open_take(
                &rec.folder,
                &rec.session,
                &rec.tracks,
                rec.spec,
                &self.opts,
                start_sample,
                rec.min_take,
            ),
        };
        let mut next = match next {
            Ok(t) => t,
            Err(e) => {
                self.rec = Some(rec);
                self.fail(format!("splice: could not open the next take: {e}"));
                return;
            }
        };
        // Set the real start in the pre-opened files' bext.
        let now = SystemTime::now();
        for (track, files) in rec.tracks.iter().zip(next.files.iter_mut()) {
            let bext = Bext::new(track.bext_description(next.alloc.number), start_sample, now);
            if let Err(e) = files.wav.update_bext(&bext) {
                self.emit(RecorderEvent::Error(format!(
                    "bext for {}: {e}",
                    track.name
                )));
            }
        }
        let old = std::mem::replace(&mut rec.current, next);
        let old_frames = rec.take_frames;
        rec.take_frames = 0;
        rec.take_start_frame = f;
        self.close_take(&mut rec, old, old_frames);

        let mut take = new_take(&rec.current, start_sample, true);
        take.started_at = rfc3339_utc(now);
        let number = take.id;
        rec.session.add_take(take);
        if let Err(e) = rec.folder.save_session(&rec.session) {
            self.emit(RecorderEvent::Error(format!("saving session: {e}")));
        }
        if let Some(b) = &rec.backup {
            b.close();
            b.open(number, file_names(&rec.current), start_sample);
            b.session(&rec.session);
        }
        rec.next = self.preopen(&rec);
        self.rec = Some(rec);
        self.emit(RecorderEvent::TakeStarted {
            take: number,
            start_sample,
            spliced: true,
            pre_roll_samples: 0,
        });
    }

    /// Finishes a take's files and records its length in the session.
    fn close_take(&self, rec: &mut Recording, mut take: OpenTake, frames: u64) {
        let number = take.alloc.number;
        store_stats(&mut rec.session, &rec.tracks, &take);
        for files in &mut take.files {
            files.pending.extend(files.builder.finish());
        }
        self.flush_peaks(&rec.tracks, &mut take);
        for (track, files) in rec.tracks.iter().zip(take.files) {
            if let Err(e) = files.wav.finish() {
                self.emit(RecorderEvent::Error(format!("closing {}: {e}", track.name)));
            }
            if let Err(e) = files.peak_file.finish(frames) {
                self.emit(RecorderEvent::Error(format!(
                    "peaks for {}: {e}",
                    track.name
                )));
            }
        }
        if let Some(t) = rec.session.takes.iter_mut().find(|t| t.id == number) {
            t.length_samples = frames;
        }
        self.emit(RecorderEvent::TakeFinished {
            take: number,
            length_samples: frames,
        });
    }

    /// Sends pending peaks as events and appends them to the peak files.
    fn flush_peaks(&self, tracks: &[RecTrack], take: &mut OpenTake) {
        for (track, files) in tracks.iter().zip(take.files.iter_mut()) {
            if files.pending.is_empty() {
                continue;
            }
            let peaks = std::mem::take(&mut files.pending);
            if let Err(e) = files.peak_file.append(&peaks) {
                self.emit(RecorderEvent::Error(format!(
                    "peaks for {}: {e}",
                    track.name
                )));
            }
            let first = files.peaks_sent;
            files.peaks_sent += peaks.len() as u64;
            self.emit(RecorderEvent::Peaks {
                take: take.alloc.number,
                track_id: track.track_id,
                first,
                peaks,
            });
        }
    }

    /// Stops recording: closes the current take, discards the unused
    /// pre-opened take, saves the session.
    fn finish(&mut self, reason: StopReason, reply: Option<Sender<Result<Session>>>) {
        let Some(mut rec) = self.rec.take() else {
            if let Some(r) = reply {
                let _ = r.send(Err(EngineError::NotRecording));
            }
            return;
        };
        // Stopping the recording stops all play tracks (FR-31).
        self.play_until.fetch_min(self.pos, Ordering::AcqRel);
        let placeholder = OpenTake {
            alloc: rec.current.alloc.clone(),
            files: Vec::new(),
        };
        let current = std::mem::replace(&mut rec.current, placeholder);
        let frames = rec.take_frames;
        self.close_take(&mut rec, current, frames);
        if let Some(next) = rec.next.take() {
            discard_unused_take(&rec.folder, next);
        }
        let saved = rec.folder.save_session(&rec.session);
        match &saved {
            // A clean stop: the recovery autosave is no longer needed.
            Ok(()) => {
                let _ = std::fs::remove_file(rec.folder.autosave_path());
            }
            Err(e) => self.emit(RecorderEvent::Error(format!("saving session: {e}"))),
        }
        if let Some(b) = rec.backup.take() {
            if let Some(d) = b.finish(&rec.session) {
                self.draining
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(d);
            }
        }
        let session = rec.session;
        self.emit(RecorderEvent::Stopped {
            session: Box::new(session.clone()),
            reason,
        });
        if let Some(r) = reply {
            let _ = r.send(saved.map(|()| session).map_err(EngineError::from));
        }
    }

    /// Stops right away at the current frame (shutdown, closed channel).
    fn finish_now(&mut self, reason: StopReason) {
        if self.rec.is_some() {
            self.finish(reason, None);
        }
    }

    /// A write failed: report it and stop recording, keeping what was written.
    fn fail(&mut self, msg: String) {
        self.emit(RecorderEvent::Error(msg));
        let reply = self
            .rec
            .as_mut()
            .and_then(|r| r.stop.take())
            .and_then(|s| s.reply);
        self.finish(StopReason::Error, reply);
    }

    // -------------------------------------------------------------- periodic

    fn periodic(&mut self) {
        let now = Instant::now();
        let Some(mut rec) = self.rec.take() else {
            return;
        };
        if now.duration_since(rec.last_peaks) >= self.opts.peak_event_interval {
            rec.last_peaks = now;
            self.flush_peaks(&rec.tracks, &mut rec.current);
        }
        if now.duration_since(rec.last_autosave) >= self.opts.autosave_interval {
            rec.last_autosave = now;
            let number = rec.current.alloc.number;
            let frames = rec.take_frames;
            if let Some(t) = rec.session.takes.iter_mut().find(|t| t.id == number) {
                t.length_samples = frames;
            }
            store_stats(&mut rec.session, &rec.tracks, &rec.current);
            if let Err(e) = rec.folder.save_autosave(&rec.session) {
                self.emit(RecorderEvent::Error(format!("autosave: {e}")));
            }
            if let Some(b) = &rec.backup {
                b.autosave(&rec.session);
            }
        }
        let mut disk_full = false;
        if now.duration_since(rec.last_disk) >= Duration::from_secs(1) {
            rec.last_disk = now;
            match (self.opts.free_space)(rec.folder.root()) {
                Ok(free) => {
                    let bps = f64::from(self.sample_rate)
                        * f64::from(rec.spec.format.bytes_per_sample())
                        * rec.tracks.len() as f64;
                    let seconds_left = free as f64 / bps.max(1.0);
                    self.emit(RecorderEvent::DiskSpace {
                        free_bytes: free,
                        seconds_left,
                    });
                    if seconds_left < self.opts.disk_warn_seconds && !rec.disk_warned {
                        rec.disk_warned = true;
                        self.emit(RecorderEvent::DiskLow { seconds_left });
                    }
                    disk_full = free < self.opts.disk_stop_bytes
                        || seconds_left < self.opts.disk_stop_seconds;
                }
                Err(e) => self.emit(RecorderEvent::Error(format!("free space: {e}"))),
            }
        }
        self.rec = Some(rec);
        if disk_full {
            self.emit(RecorderEvent::Error(
                "disk nearly full: recording stopped".into(),
            ));
            let reply = self
                .rec
                .as_mut()
                .and_then(|r| r.stop.take())
                .and_then(|s| s.reply);
            self.finish(StopReason::DiskFull, reply);
        }
    }
}

/// Auto-marker levels for the recording tracks, if any is watched.
fn auto_levels(
    settings: &AutoMarkerSettings,
    sample_rate: u32,
    tracks: &[RecTrack],
) -> Option<AutoLevels> {
    let ids: Vec<u32> = tracks.iter().map(|t| t.track_id).collect();
    AutoLevels::new(settings, sample_rate, &ids)
}

/// Claims the next take number and creates its WAV and peak files.
fn open_take(
    folder: &RecordingFolder,
    session: &Session,
    tracks: &[RecTrack],
    spec: WavSpec,
    opts: &RecorderOptions,
    start_sample: u64,
    min_take: u32,
) -> Result<OpenTake> {
    let ids: Vec<u32> = tracks.iter().map(|t| t.track_id).collect();
    let alloc = folder.allocate_take_from(session, &ids, min_take)?;
    let peaks_dir = folder.take_peaks_dir(alloc.number);
    std::fs::create_dir_all(&peaks_dir).map_err(|e| EngineError::Io(peaks_dir.clone(), e))?;
    let now = SystemTime::now();
    let mut files = Vec::with_capacity(tracks.len());
    for (track, file) in tracks.iter().zip(&alloc.files) {
        let bext = Bext::new(track.bext_description(alloc.number), start_sample, now);
        let wav = WavWriter::create_new(alloc.path_of(file), spec, &bext, opts.wav)?;
        let peak_file = PeakFileWriter::create_new(
            folder.peaks_path(alloc.number, &file.file),
            spec.sample_rate,
        )?;
        files.push(TrackFiles {
            wav,
            peak_file,
            builder: PeakBuilder::default(),
            peaks_sent: 0,
            pending: Vec::new(),
            stats: LevelStats::default(),
        });
    }
    Ok(OpenTake { alloc, files })
}

/// Puts the level statistics of `take`'s files so far into the session
/// (FR-44).
fn store_stats(session: &mut Session, tracks: &[RecTrack], take: &OpenTake) {
    let Some(t) = session.takes.iter_mut().find(|t| t.id == take.alloc.number) else {
        return;
    };
    for (track, files) in tracks.iter().zip(&take.files) {
        if let Some(f) = t.files.iter_mut().find(|f| f.track_id == track.track_id) {
            f.stats = Some(files.stats.file_stats());
        }
    }
}

/// The file names of a take's tracks, in track order.
fn file_names(t: &OpenTake) -> Vec<String> {
    t.alloc.files.iter().map(|f| f.file.clone()).collect()
}

fn new_take(t: &OpenTake, start_sample: u64, spliced: bool) -> Take {
    t.alloc
        .clone()
        .into_take(rfc3339_utc(SystemTime::now()), start_sample, spliced)
}

/// Removes a pre-opened take that never received audio: header-only WAVs
/// and empty peak files this writer created, then their folders if empty.
/// Never touches a file that holds audio.
fn discard_unused_take(folder: &RecordingFolder, take: OpenTake) {
    let number = take.alloc.number;
    for (file, files) in take.alloc.files.iter().zip(take.files) {
        let empty = files.wav.samples_written() == 0;
        let _ = files.wav.finish();
        drop(files.peak_file);
        if empty {
            let _ = std::fs::remove_file(take.alloc.path_of(file));
            let _ = std::fs::remove_file(folder.peaks_path(number, &file.file));
        }
    }
    let _ = std::fs::remove_dir(&take.alloc.dir);
    let _ = std::fs::remove_dir(folder.take_peaks_dir(number));
}
