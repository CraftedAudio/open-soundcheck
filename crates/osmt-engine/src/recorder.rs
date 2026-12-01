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
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender, TryRecvError};
use osmt_core::{naming, rfc3339_utc, RecordingFolder, Session, Take, TakeAllocation};
use osmt_wav::peaks::{Peak, PeakBuilder, PeakFileWriter};
use osmt_wav::{Bext, WavSpec, WavWriter, WriterOptions};

use crate::capture::{CaptureConsumer, Dropout};
use crate::device::Device;
use crate::error::{EngineError, Result};
use crate::input::{open_capture, InputConfig, InputStream};

/// Default capture ring length in seconds (NFR-03 requires at least 2 s).
pub const DEFAULT_RING_SECONDS: f64 = 3.0;
/// Frames the writer processes per step.
const MAX_CHUNK: usize = 4096;
/// How long `record`/`stop` wait for the writer thread.
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);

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
}

impl Default for RecorderOptions {
    fn default() -> Self {
        RecorderOptions {
            ring_seconds: DEFAULT_RING_SECONDS,
            auto_splice: AutoSplice::default(),
            wav: WriterOptions::default(),
            disk_warn_seconds: 30.0 * 60.0,
            disk_stop_seconds: 60.0,
            disk_stop_bytes: 512 * 1024 * 1024,
            free_space: Arc::new(|p: &Path| fs4::available_space(p)),
            peak_event_interval: Duration::from_millis(100),
            autosave_interval: Duration::from_secs(10),
        }
    }
}

impl std::fmt::Debug for RecorderOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecorderOptions")
            .field("ring_seconds", &self.ring_seconds)
            .field("auto_splice", &self.auto_splice)
            .field("wav", &self.wav)
            .field("disk_warn_seconds", &self.disk_warn_seconds)
            .field("disk_stop_seconds", &self.disk_stop_seconds)
            .field("disk_stop_bytes", &self.disk_stop_bytes)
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
    /// A marker was placed (FR-10).
    MarkerAdded(osmt_core::Marker),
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
}

enum Command {
    Record {
        folder: RecordingFolder,
        session: Box<Session>,
        at: u64,
        reply: Sender<Result<u32>>,
    },
    Splice {
        at: u64,
    },
    Marker {
        at: u64,
        name: String,
    },
    Stop {
        at: u64,
        reply: Sender<Result<Session>>,
    },
    Pause(bool),
    Shutdown,
}

/// An input stream plus its disk writer thread.
pub struct Recorder {
    input: InputStream,
    cmd: Sender<Command>,
    events: Receiver<RecorderEvent>,
    thread: Option<JoinHandle<()>>,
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
        let (input, capture) = open_capture(device, config, ring)?;
        let (cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let writer = Writer::new(
            capture,
            usize::from(input.channels()),
            input.sample_rate(),
            options,
            ev_tx,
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
    /// Returns the first take number once its files exist.
    pub fn record(&self, folder: RecordingFolder, session: Session) -> Result<u32> {
        let (reply, rx) = bounded(1);
        self.send(Command::Record {
            folder,
            session: Box::new(session),
            at: self.input.stats().frames(),
            reply,
        })?;
        rx.recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| EngineError::WriterGone)?
    }

    /// Splices at the current device frame (FR-23): a new take starts on
    /// every recording track at exactly this frame, with no samples lost.
    pub fn splice(&self) -> Result<()> {
        self.send(Command::Splice {
            at: self.input.stats().frames(),
        })
    }

    /// Adds a marker at the current device frame (FR-10).
    pub fn add_marker(&self, name: impl Into<String>) -> Result<()> {
        self.send(Command::Marker {
            at: self.input.stats().frames(),
            name: name.into(),
        })
    }

    /// Stops at the current device frame, closes every file and returns the
    /// saved session.
    pub fn stop(&self) -> Result<Session> {
        let (reply, rx) = bounded(1);
        self.send(Command::Stop {
            at: self.input.stats().frames(),
            reply,
        })?;
        rx.recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| EngineError::WriterGone)?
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
    }
}

// ------------------------------------------------------------------ writer

/// One track being recorded.
struct RecTrack {
    track_id: u32,
    /// 0-based device channel.
    channel_index: usize,
    name: String,
}

/// One track's open files in a take.
struct TrackFiles {
    wav: WavWriter<File>,
    peak_file: PeakFileWriter,
    builder: PeakBuilder,
    peaks_sent: u64,
    pending: Vec<Peak>,
}

/// A take's open files (current, or pre-opened for the next splice).
struct OpenTake {
    alloc: TakeAllocation,
    files: Vec<TrackFiles>,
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
    markers: Vec<(u64, String)>,
    stop: Option<PendingStop>,
    auto_limit: Option<u64>,
    last_autosave: Instant,
    last_disk: Instant,
    disk_warned: bool,
    last_peaks: Instant,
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
    rec: Option<Recording>,
    paused: bool,
}

impl Writer {
    fn new(
        cap: CaptureConsumer,
        channels: usize,
        sample_rate: u32,
        opts: RecorderOptions,
        events: Sender<RecorderEvent>,
    ) -> Self {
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
            rec: None,
            paused: false,
        }
    }

    fn emit(&self, e: RecorderEvent) {
        let _ = self.events.send(e);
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
                at,
                reply,
            } => {
                let r = self.start(folder, *session, at);
                let _ = reply.send(r);
            }
            Command::Splice { at } => {
                if let Some(rec) = &mut self.rec {
                    rec.splices.push_back(at);
                }
            }
            Command::Marker { at, name } => {
                if let Some(rec) = &mut self.rec {
                    rec.markers.push((at, name));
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

    fn start(&mut self, folder: RecordingFolder, mut session: Session, at: u64) -> Result<u32> {
        if self.rec.is_some() {
            return Err(EngineError::AlreadyRecording);
        }
        let tracks: Vec<RecTrack> = session
            .show
            .recordable_tracks(self.channels as u32)
            .into_iter()
            .map(|t| RecTrack {
                track_id: t.id,
                channel_index: t.channel as usize - 1,
                name: t.name.clone(),
            })
            .collect();
        if tracks.is_empty() {
            return Err(EngineError::NothingToRecord);
        }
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
        let current = open_take(&folder, &session, &tracks, spec, &self.opts, base_sample)?;
        let take = new_take(&current, base_sample, false);
        let number = take.id;
        session.add_take(take);
        folder.save_session(&session)?;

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

        let start_frame = at.max(self.next_frame);
        let now = Instant::now();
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
            stop: None,
            auto_limit,
            last_autosave: now,
            last_disk: now.checked_sub(Duration::from_secs(10)).unwrap_or(now),
            disk_warned: false,
            last_peaks: now,
        };
        rec.next = self.preopen(&rec);
        self.rec = Some(rec);
        self.emit(RecorderEvent::TakeStarted {
            take: number,
            start_sample: base_sample,
            spliced: false,
        });
        Ok(number)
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

    /// Moves available audio from the ring into files. Returns whether
    /// anything was consumed.
    fn pump(&mut self) -> bool {
        let mut ring_frames = self.cap.audio.slots() / self.channels;
        // Read dropout records after the audio count: any gap before audio we
        // can see was recorded before that audio (see capture.rs).
        while let Ok(d) = self.cap.drops.pop() {
            self.drops.push_back(d);
        }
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
            if self.gap_left > 0 {
                let n = self.gap_left.min(boundary).min(MAX_CHUNK as u64) as usize;
                if n == 0 {
                    // Cannot happen after apply_boundaries; never spin.
                    break;
                }
                let zeros = std::mem::take(&mut self.zeros);
                self.consume(&zeros[..n * self.channels], &[], n);
                self.zeros = zeros;
                self.gap_left -= n as u64;
                self.next_frame += n as u64;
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
            self.consume(&buf, &[], n);
            self.chunk_buf = buf;
            ring_frames -= n;
            self.next_frame += n as u64;
            progressed = true;
        }
        progressed
    }

    /// Frames until the next frame where something must happen (start,
    /// splice, auto-splice, stop). `None` if nothing is scheduled.
    fn frames_to_boundary(&self) -> Option<u64> {
        let rec = self.rec.as_ref()?;
        let f = self.next_frame;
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

    /// Writes `n` interleaved frames (split across `a` and `b`) to the
    /// current take, if recording.
    fn consume(&mut self, a: &[f32], b: &[f32], n: usize) {
        let Some(rec) = self.rec.as_mut() else {
            return;
        };
        if !rec.started {
            return;
        }
        let ch = self.channels;
        let mut failed = None;
        for (track, files) in rec.tracks.iter().zip(rec.current.files.iter_mut()) {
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
            let TrackFiles {
                builder, pending, ..
            } = files;
            builder.push(&self.scratch, |p| pending.push(p));
        }
        rec.take_frames += n as u64;
        if let Some(msg) = failed {
            self.fail(msg);
        }
    }

    // ----------------------------------------------------------- boundaries

    fn apply_boundaries(&mut self) {
        let f = self.next_frame;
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
    /// frame) into the current take, in the session and the WAV cue lists.
    fn place_markers(&mut self, stop_due: bool) {
        let f = self.next_frame;
        let Some(rec) = self.rec.as_mut() else {
            return;
        };
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut rec.markers)
            .into_iter()
            .partition(|(at, _)| *at < f || (stop_due && *at <= f));
        rec.markers = later;
        for (at, name) in due {
            let take = rec.current.alloc.number;
            let pos = at.saturating_sub(rec.take_start_frame).min(rec.take_frames);
            let Ok(id) = rec.session.add_marker(take, pos, &name) else {
                continue;
            };
            for files in &mut rec.current.files {
                let _ = files.wav.add_marker(osmt_wav::Marker {
                    id,
                    position: pos,
                    label: name.clone(),
                });
            }
            if let Some(m) = rec.session.markers.iter().find(|m| m.id == id) {
                let _ = self.events.send(RecorderEvent::MarkerAdded(m.clone()));
            }
        }
    }

    /// Closes the current take at the current frame and continues in the
    /// pre-opened next take (FR-23).
    fn splice(&mut self) {
        let f = self.next_frame;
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
            let bext = Bext::new(
                naming::bext_description(&track.name, next.alloc.number),
                start_sample,
                now,
            );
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
        rec.next = self.preopen(&rec);
        self.rec = Some(rec);
        self.emit(RecorderEvent::TakeStarted {
            take: number,
            start_sample,
            spliced: true,
        });
    }

    /// Finishes a take's files and records its length in the session.
    fn close_take(&self, rec: &mut Recording, mut take: OpenTake, frames: u64) {
        let number = take.alloc.number;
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
            if let Err(e) = rec.folder.save_autosave(&rec.session) {
                self.emit(RecorderEvent::Error(format!("autosave: {e}")));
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

/// Claims the next take number and creates its WAV and peak files.
fn open_take(
    folder: &RecordingFolder,
    session: &Session,
    tracks: &[RecTrack],
    spec: WavSpec,
    opts: &RecorderOptions,
    start_sample: u64,
) -> Result<OpenTake> {
    let ids: Vec<u32> = tracks.iter().map(|t| t.track_id).collect();
    let alloc = folder.allocate_take(session, &ids)?;
    let peaks_dir = folder.take_peaks_dir(alloc.number);
    std::fs::create_dir_all(&peaks_dir).map_err(|e| EngineError::Io(peaks_dir.clone(), e))?;
    let now = SystemTime::now();
    let mut files = Vec::with_capacity(tracks.len());
    for (track, file) in tracks.iter().zip(&alloc.files) {
        let bext = Bext::new(
            naming::bext_description(&track.name, alloc.number),
            start_sample,
            now,
        );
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
        });
    }
    Ok(OpenTake { alloc, files })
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
