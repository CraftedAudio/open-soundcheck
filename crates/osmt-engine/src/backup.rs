// SPDX-License-Identifier: GPL-3.0-or-later

//! Redundant recording (FR-32): a second, complete copy of a recording,
//! written by its own thread.
//!
//! The disk writer hands the backup writer everything it writes, in order
//! (take opened, audio, markers, take closed, session saves), through an
//! unbounded channel whose fill is counted in frames. Every file-system call
//! on the backup drive happens on the backup thread, so a slow, full, hung
//! or unplugged backup drive can stall only the backup, never the main
//! recording (and never the audio callback, NFR-01).
//!
//! The disk writer watches the fill: above the buffer the backup is
//! *behind*; behind for longer than the stall time (or far above the
//! buffer) it is *stopped*. The backup thread stops it itself when a write
//! fails or its drive runs low. A stopped backup closes its files (headers
//! rewritten, everything written so far playable), saves its session up to
//! the last frame it wrote, and takes no part in the rest of the recording.

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use osmt_core::{naming, BackupLink, RecordingFolder, Session, Take};
use osmt_wav::{Bext, WavSpec, WavWriter, WriterOptions};

use crate::recorder::{FreeSpaceFn, RecorderEvent};

/// Called by the backup thread before each block it writes, with the
/// frames written so far in this recording. An error is treated as a
/// failed write. For tests (a slow or failing drive); `None` in use.
pub type BackupHook = Arc<dyn Fn(u64) -> std::io::Result<()> + Send + Sync>;

/// Backup settings (FR-32).
#[derive(Clone)]
pub struct BackupOptions {
    /// Audio the backup may fall behind before it counts as behind, in
    /// seconds. Default 10, the least SPEC FR-32 allows in use (tests use
    /// less).
    pub buffer_seconds: f64,
    /// How long the backup may stay behind before it is stopped.
    pub stall: Duration,
    /// The backup stops when its drive has less recording time than this.
    pub min_free_seconds: f64,
    /// Test hook, see [`BackupHook`].
    pub hook: Option<BackupHook>,
}

impl Default for BackupOptions {
    fn default() -> Self {
        BackupOptions {
            buffer_seconds: 10.0,
            stall: Duration::from_secs(2),
            min_free_seconds: 60.0,
            hook: None,
        }
    }
}

impl std::fmt::Debug for BackupOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupOptions")
            .field("buffer_seconds", &self.buffer_seconds)
            .field("stall", &self.stall)
            .field("min_free_seconds", &self.min_free_seconds)
            .finish_non_exhaustive()
    }
}

/// State of the backup copy (FR-32).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupState {
    /// No backup for this recording (none set, or not recording).
    Off,
    /// Keeping up.
    Ok,
    /// More than the buffer behind the main recording.
    Behind,
    /// Stopped for the rest of the recording; what it wrote is kept.
    Stopped,
}

impl BackupState {
    fn to_u8(self) -> u8 {
        match self {
            BackupState::Off => 0,
            BackupState::Ok => 1,
            BackupState::Behind => 2,
            BackupState::Stopped => 3,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => BackupState::Ok,
            2 => BackupState::Behind,
            3 => BackupState::Stopped,
            _ => BackupState::Off,
        }
    }

    /// Lower-case name, as in the remote status: `off`, `ok`, `behind`,
    /// `stopped`.
    pub fn as_str(self) -> &'static str {
        match self {
            BackupState::Off => "off",
            BackupState::Ok => "ok",
            BackupState::Behind => "behind",
            BackupState::Stopped => "stopped",
        }
    }
}

/// The backup state, shared between the recorder, the disk writer and the
/// backup thread.
#[derive(Debug, Default)]
pub(crate) struct SharedState(AtomicU8);

impl SharedState {
    pub(crate) fn get(&self) -> BackupState {
        BackupState::from_u8(self.0.load(Ordering::Acquire))
    }

    fn set(&self, s: BackupState) {
        self.0.store(s.to_u8(), Ordering::Release);
    }

    pub(crate) fn set_off(&self) {
        self.set(BackupState::Off);
    }

    pub(crate) fn set_stopped(&self) {
        self.set(BackupState::Stopped);
    }

    /// Sets `s` unless the backup is already stopped.
    fn set_unless_stopped(&self, s: BackupState) {
        let stopped = BackupState::Stopped.to_u8();
        let mut cur = self.0.load(Ordering::Acquire);
        while cur != stopped {
            match self
                .0
                .compare_exchange(cur, s.to_u8(), Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(v) => cur = v,
            }
        }
    }
}

/// A backup thread that is finishing (or was asked to stop).
pub(crate) struct Draining {
    handle: JoinHandle<()>,
    stop: Arc<AtomicBool>,
}

impl Draining {
    /// Waits up to `timeout` for the thread to finish; then asks it to stop
    /// and waits once more as long. Returns whether it finished.
    pub(crate) fn wait(self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !self.handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !self.handle.is_finished() {
            self.stop.store(true, Ordering::Release);
            let deadline = Instant::now() + timeout;
            while !self.handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        if self.handle.is_finished() {
            let _ = self.handle.join();
            true
        } else {
            false
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }
}

/// One track in the backup: device channel and name.
pub(crate) struct BackupTrack {
    pub(crate) channel_index: usize,
    pub(crate) name: String,
    /// A printed play track (FR-33).
    pub(crate) printed: bool,
}

/// What the backup thread needs to know about the recording.
pub(crate) struct BackupSetup {
    pub(crate) folder: RecordingFolder,
    /// The main copy's folder (`backup.of` in the backup session).
    pub(crate) main_root: PathBuf,
    pub(crate) tracks: Vec<BackupTrack>,
    pub(crate) channels: usize,
    pub(crate) spec: WavSpec,
    pub(crate) wav: WriterOptions,
    pub(crate) free_space: FreeSpaceFn,
    pub(crate) disk_warn_seconds: f64,
    pub(crate) opts: BackupOptions,
    pub(crate) events: Sender<RecorderEvent>,
    pub(crate) state: Arc<SharedState>,
}

enum Msg {
    /// A take starts: claim its folder and create its files.
    Open {
        number: u32,
        files: Vec<String>,
        start_sample: u64,
    },
    /// Interleaved frames for the current take.
    Audio(Vec<f32>),
    /// A marker in the current take's cue lists.
    Marker {
        take: u32,
        id: u32,
        position: u64,
        label: String,
    },
    /// A marker in the current take's cue lists is renamed (`Some`) or
    /// removed (`None`) (FR-10).
    MarkerEdit {
        take: u32,
        id: u32,
        label: Option<String>,
    },
    /// The current take ends.
    Close,
    /// Save `session.json`.
    Session(Box<Session>),
    /// Write the recovery autosave.
    Autosave(Box<Session>),
    /// The recording ended: save the session, remove the autosave, exit.
    Finish(Box<Session>),
}

/// The disk writer's handle on the backup of the current recording.
pub(crate) struct BackupWriter {
    tx: Sender<Msg>,
    queued: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    state: Arc<SharedState>,
    events: Sender<RecorderEvent>,
    channels: usize,
    buffer_frames: u64,
    hard_frames: u64,
    /// Extra frames the backup may fall behind while a pre-roll is handed
    /// over in one burst (FR-35); 0 once it has caught up.
    burst_frames: u64,
    /// Frames of that burst not handed over yet.
    burst_left: u64,
    stall: Duration,
    behind_since: Option<Instant>,
    handle: Option<JoinHandle<()>>,
}

impl BackupWriter {
    /// Starts the backup thread.
    pub(crate) fn start(setup: BackupSetup, sample_rate: u32) -> std::io::Result<Self> {
        let (tx, rx) = unbounded();
        let queued = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let rate = f64::from(sample_rate.max(1));
        let buffer_frames = (setup.opts.buffer_seconds.max(0.01) * rate) as u64;
        let hard_frames = buffer_frames + (setup.opts.stall.as_secs_f64() * rate) as u64 * 2;
        let stall = setup.opts.stall;
        let state = setup.state.clone();
        let events = setup.events.clone();
        let channels = setup.channels.max(1);
        state.set(BackupState::Ok);
        let thread = BackupThread {
            setup,
            sample_rate,
            rx,
            queued: queued.clone(),
            stop: stop.clone(),
            current: None,
            written: 0,
            takes: Vec::new(),
            prior: Vec::new(),
            last_session: None,
            last_disk: None,
            disk_warned: false,
            scratch: Vec::new(),
        };
        let handle = std::thread::Builder::new()
            .name("osmt-backup-writer".into())
            .spawn(move || thread.run())?;
        Ok(BackupWriter {
            tx,
            queued,
            stop,
            state,
            events,
            channels,
            buffer_frames,
            hard_frames,
            burst_frames: 0,
            burst_left: 0,
            stall,
            behind_since: None,
            handle: Some(handle),
        })
    }

    /// A pre-roll of `frames` is about to be handed over faster than real
    /// time (FR-35): the backup may fall that much further behind until it
    /// has caught up, so the burst alone never stops it.
    pub(crate) fn allow_burst(&mut self, frames: u64) {
        self.burst_frames = frames;
        self.burst_left = frames;
    }

    /// Whether the backup still takes part in the recording.
    pub(crate) fn active(&self) -> bool {
        !self.stop.load(Ordering::Acquire) && self.state.get() != BackupState::Stopped
    }

    fn send(&self, m: Msg) {
        if self.active() {
            let _ = self.tx.send(m);
        }
    }

    pub(crate) fn open(&self, number: u32, files: Vec<String>, start_sample: u64) {
        self.send(Msg::Open {
            number,
            files,
            start_sample,
        });
    }

    /// Hands over `n` interleaved frames (split across `a` and `b`), and
    /// checks how far behind the backup is.
    pub(crate) fn audio(&mut self, a: &[f32], b: &[f32], n: usize) {
        if !self.active() {
            return;
        }
        let mut buf = Vec::with_capacity(n * self.channels);
        buf.extend_from_slice(a);
        buf.extend_from_slice(b);
        let queued = self.queued.fetch_add(n as u64, Ordering::AcqRel) + n as u64;
        let _ = self.tx.send(Msg::Audio(buf));
        // The allowance ends once the whole burst is handed over and the
        // backup has caught up with it.
        self.burst_left = self.burst_left.saturating_sub(n as u64);
        if self.burst_left == 0 && queued <= self.buffer_frames {
            self.burst_frames = 0;
        }
        if queued > self.hard_frames + self.burst_frames {
            self.halt("the backup drive is too slow");
        } else if queued > self.buffer_frames + self.burst_frames {
            let since = *self.behind_since.get_or_insert_with(Instant::now);
            if self.state.get() == BackupState::Ok {
                self.state.set_unless_stopped(BackupState::Behind);
                self.emit(BackupState::Behind, None);
            }
            if since.elapsed() >= self.stall {
                self.halt("the backup drive is too slow");
            }
        } else if self.behind_since.take().is_some() {
            self.state.set_unless_stopped(BackupState::Ok);
            self.emit(BackupState::Ok, None);
        }
    }

    pub(crate) fn marker(&self, take: u32, id: u32, position: u64, label: String) {
        self.send(Msg::Marker {
            take,
            id,
            position,
            label,
        });
    }

    /// Renames (`Some`) or removes (`None`) a cue in the current take.
    pub(crate) fn marker_edit(&self, take: u32, id: u32, label: Option<String>) {
        self.send(Msg::MarkerEdit { take, id, label });
    }

    pub(crate) fn close(&self) {
        self.send(Msg::Close);
    }

    pub(crate) fn session(&self, s: &Session) {
        self.send(Msg::Session(Box::new(s.clone())));
    }

    pub(crate) fn autosave(&self, s: &Session) {
        self.send(Msg::Autosave(Box::new(s.clone())));
    }

    /// Ends the backup with the final session; the thread finishes writing
    /// what is queued, then exits. Returns it to wait for.
    pub(crate) fn finish(mut self, s: &Session) -> Option<Draining> {
        self.send(Msg::Finish(Box::new(s.clone())));
        self.take_draining()
    }

    fn take_draining(&mut self) -> Option<Draining> {
        self.handle.take().map(|handle| Draining {
            handle,
            stop: self.stop.clone(),
        })
    }

    /// Stops the backup for the rest of the recording.
    fn halt(&mut self, why: &str) {
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        self.state.set(BackupState::Stopped);
        self.emit(
            BackupState::Stopped,
            Some(format!(
                "Backup stopped: {why}. The main recording continues; the backup keeps what it wrote."
            )),
        );
    }

    fn emit(&self, state: BackupState, message: Option<String>) {
        let _ = self.events.send(RecorderEvent::Backup { state, message });
    }
}

impl Drop for BackupWriter {
    fn drop(&mut self) {
        // Not finished through `finish` (e.g. the recorder is closing):
        // stop the thread so it closes its files.
        if let Some(h) = self.handle.take() {
            self.stop.store(true, Ordering::Release);
            drop(h);
        }
    }
}

/// The open files of the backup's current take.
struct OpenFiles {
    number: u32,
    wavs: Vec<WavWriter<File>>,
    frames: u64,
}

struct BackupThread {
    setup: BackupSetup,
    sample_rate: u32,
    rx: Receiver<Msg>,
    queued: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    current: Option<OpenFiles>,
    /// Frames written in this recording.
    written: u64,
    /// Frames written per take, in the order the takes were opened.
    takes: Vec<(u32, u64)>,
    /// Takes this copy held before this recording (from its own
    /// `session.json`), as it recorded them.
    prior: Vec<Take>,
    /// The latest session received (to save if the backup stops early).
    last_session: Option<Box<Session>>,
    last_disk: Option<Instant>,
    disk_warned: bool,
    scratch: Vec<f32>,
}

impl BackupThread {
    fn run(mut self) {
        if let Ok(own) = self.setup.folder.load_session() {
            self.prior = own.takes;
        }
        loop {
            if self.stop.load(Ordering::Acquire) {
                self.close_early();
                return;
            }
            self.check_disk();
            if self.stop.load(Ordering::Acquire) {
                self.close_early();
                return;
            }
            let msg = match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    self.close_early();
                    return;
                }
            };
            let done = matches!(msg, Msg::Finish(_));
            if let Err(e) = self.handle(msg) {
                self.fail(&e);
                return;
            }
            if done {
                self.setup.state.set_unless_stopped(BackupState::Off);
                return;
            }
        }
    }

    fn handle(&mut self, msg: Msg) -> Result<(), String> {
        match msg {
            Msg::Open {
                number,
                files,
                start_sample,
            } => self.open(number, &files, start_sample),
            Msg::Audio(buf) => {
                let n = buf.len() / self.setup.channels;
                let r = self.write(&buf, n);
                self.queued.fetch_sub(n as u64, Ordering::AcqRel);
                r
            }
            Msg::Marker {
                take,
                id,
                position,
                label,
            } => {
                if let Some(cur) = self.current.as_mut().filter(|c| c.number == take) {
                    for w in &mut cur.wavs {
                        let _ = w.add_marker(osmt_wav::Marker {
                            id,
                            position,
                            label: label.clone(),
                        });
                    }
                }
                Ok(())
            }
            Msg::MarkerEdit { take, id, label } => {
                if let Some(cur) = self.current.as_mut().filter(|c| c.number == take) {
                    for w in &mut cur.wavs {
                        match &label {
                            Some(l) => w.rename_marker(id, l),
                            None => w.remove_marker(id),
                        };
                    }
                }
                Ok(())
            }
            Msg::Close => self.close(),
            Msg::Session(s) => {
                let s = self.linked(s);
                self.setup
                    .folder
                    .save_session(&s)
                    .map_err(|e| format!("saving the session: {e}"))?;
                self.last_session = Some(s);
                Ok(())
            }
            Msg::Autosave(s) => {
                let mut s = self.linked(s);
                self.fix_current_length(&mut s);
                // An autosave that fails is not worth stopping the backup.
                let _ = self.setup.folder.save_autosave(&s);
                self.last_session = Some(s);
                Ok(())
            }
            Msg::Finish(s) => {
                self.close()?;
                let s = self.linked(s);
                self.setup
                    .folder
                    .save_session(&s)
                    .map_err(|e| format!("saving the session: {e}"))?;
                let _ = std::fs::remove_file(self.setup.folder.autosave_path());
                Ok(())
            }
        }
    }

    /// The session as the backup copy saves it: linked to the main copy,
    /// with only the takes this copy holds files for (those it had before
    /// this recording, as it had them, and those it opened since).
    fn linked(&self, mut s: Box<Session>) -> Box<Session> {
        s.backup = Some(BackupLink {
            path: None,
            of: Some(self.setup.main_root.clone()),
        });
        let opened = &self.takes;
        let prior = &self.prior;
        s.takes.retain(|t| {
            opened.iter().any(|(n, _)| *n == t.id) || prior.iter().any(|p| p.id == t.id)
        });
        for t in &mut s.takes {
            if !opened.iter().any(|(n, _)| *n == t.id) {
                if let Some(p) = prior.iter().find(|p| p.id == t.id) {
                    *t = p.clone();
                }
            }
        }
        let ids: Vec<u32> = s.takes.iter().map(|t| t.id).collect();
        s.markers.retain(|m| ids.contains(&m.take));
        if s.active_take.is_some_and(|a| !ids.contains(&a)) {
            s.active_take = ids.last().copied();
        }
        s
    }

    /// Sets the open take's length to what the backup has written.
    fn fix_current_length(&self, s: &mut Session) {
        if let Some(cur) = &self.current {
            if let Some(t) = s.takes.iter_mut().find(|t| t.id == cur.number) {
                t.length_samples = cur.frames;
            }
        }
    }

    fn open(&mut self, number: u32, files: &[String], start_sample: u64) -> Result<(), String> {
        self.close()?;
        let dir = self
            .setup
            .folder
            .claim_take_dir(number)
            .map_err(|e| e.to_string())?;
        let now = SystemTime::now();
        let mut wavs = Vec::with_capacity(files.len());
        for (track, file) in self.setup.tracks.iter().zip(files) {
            let bext = Bext::new(
                if track.printed {
                    naming::bext_description_printed(&track.name, number)
                } else {
                    naming::bext_description(&track.name, number)
                },
                start_sample,
                now,
            );
            let w = WavWriter::create_new(dir.join(file), self.setup.spec, &bext, self.setup.wav)
                .map_err(|e| format!("creating {file}: {e}"))?;
            wavs.push(w);
        }
        self.current = Some(OpenFiles {
            number,
            wavs,
            frames: 0,
        });
        self.takes.push((number, 0));
        Ok(())
    }

    fn write(&mut self, buf: &[f32], n: usize) -> Result<(), String> {
        let Some(cur) = self.current.as_mut() else {
            return Ok(());
        };
        if let Some(hook) = &self.setup.opts.hook {
            hook(self.written).map_err(|e| format!("writing: {e}"))?;
        }
        let ch = self.setup.channels;
        for (track, w) in self.setup.tracks.iter().zip(cur.wavs.iter_mut()) {
            self.scratch.clear();
            self.scratch
                .extend(buf.chunks_exact(ch).map(|f| f[track.channel_index]));
            w.write_samples(&self.scratch)
                .map_err(|e| format!("writing {}: {e}", track.name))?;
        }
        cur.frames += n as u64;
        self.written += n as u64;
        if let Some(t) = self.takes.last_mut() {
            t.1 = cur.frames;
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        let Some(cur) = self.current.take() else {
            return Ok(());
        };
        let mut first_err = None;
        for (track, w) in self.setup.tracks.iter().zip(cur.wavs) {
            if let Err(e) = w.finish() {
                first_err.get_or_insert(format!("closing {}: {e}", track.name));
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Checks the backup drive once a second (FR-32, NFR-09).
    fn check_disk(&mut self) {
        let now = Instant::now();
        if self
            .last_disk
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(1))
        {
            return;
        }
        self.last_disk = Some(now);
        let free = match (self.setup.free_space)(self.setup.folder.root()) {
            Ok(f) => f,
            Err(_) => return,
        };
        let bps = f64::from(self.sample_rate)
            * f64::from(self.setup.spec.format.bytes_per_sample())
            * self.setup.tracks.len().max(1) as f64;
        let seconds_left = free as f64 / bps.max(1.0);
        let _ = self.setup.events.send(RecorderEvent::BackupDisk {
            free_bytes: free,
            seconds_left,
        });
        if seconds_left < self.setup.disk_warn_seconds && !self.disk_warned {
            self.disk_warned = true;
            let _ = self
                .setup
                .events
                .send(RecorderEvent::BackupDiskLow { seconds_left });
        }
        if seconds_left < self.setup.opts.min_free_seconds {
            self.stop_with("the backup drive is nearly full");
        }
    }

    /// Stops the backup on its own (write error, full drive).
    fn stop_with(&mut self, why: &str) {
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        self.setup.state.set(BackupState::Stopped);
        let _ = self.setup.events.send(RecorderEvent::Backup {
            state: BackupState::Stopped,
            message: Some(format!(
                "Backup stopped: {why}. The main recording continues; the backup keeps what it wrote."
            )),
        });
    }

    fn fail(&mut self, e: &str) {
        self.stop_with(e);
        self.close_early();
    }

    /// Closes what is open and saves the session up to the last frame the
    /// backup wrote; later takes and their markers are left out.
    fn close_early(&mut self) {
        let _ = self.close();
        // Drop what is still queued.
        while self.rx.try_recv().is_ok() {}
        if let Some(mut s) = self.last_session.take() {
            // `linked` already left out takes this copy has no files for;
            // the ones it wrote now are as long as it wrote them.
            let written = &self.takes;
            for t in &mut s.takes {
                if let Some((_, frames)) = written.iter().find(|(n, _)| *n == t.id) {
                    t.length_samples = *frames;
                }
            }
            let ids: Vec<u32> = s.takes.iter().map(|t| t.id).collect();
            s.markers.retain(|m| ids.contains(&m.take));
            if s.active_take.is_some_and(|a| !ids.contains(&a)) {
                s.active_take = ids.last().copied();
            }
            let _ = self.setup.folder.save_session(&s);
        }
    }
}
