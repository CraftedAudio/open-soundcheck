// SPDX-License-Identifier: GPL-3.0-or-later

//! Play tracks (FR-31, NFR-11): media on play-track lanes, read on a
//! non-real-time thread, and the play-track output while recording.
//!
//! [`PlaySources`] reads placed segments from the show's media folder into
//! lanes; both the player (playback) and [`Playout`] (recording) use it.
//! Lane sums above full scale are limited and counted.
//!
//! While recording, the output stream runs alongside the input on the same
//! device. Lanes are fixed when the output opens (the available play
//! tracks). A reader thread *cues* the ring from timeline 0 before Record
//! is pressed, so starting only arms the callback: at the output frame that
//! matches the record start it consumes the ring. A late start, or an
//! underrun, skips exactly the elapsed samples so the segments stay on
//! their samples; underruns are counted apart from recording dropouts and
//! never touch the capture side. Recording's stop frame ends the output.
//!
//! The output stream's frame counter is set from the input's on its first
//! block (same device: the two run in step; on hardware within one buffer).

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use osmt_core::Placement;
use osmt_wav::WavReader;

use crate::device::Device;
use crate::error::{EngineError, Result};
use crate::input::StreamStats;
use crate::meters::Meters;
use crate::output::{open_output, OutputConfig, OutputStream, Render};

/// Frames read per step.
const CHUNK: usize = 4096;
/// Frames mixed per inner step of the callback.
const MIX_FRAMES: usize = 1024;

// ---------------------------------------------------------------- sources

/// One placed media file on a lane.
struct Item {
    /// Timeline frame where the item's first played sample sounds.
    at: u64,
    /// File frame played at `at`.
    skip: u64,
    /// Timeline end (exclusive).
    end: u64,
    reader: WavReader<BufReader<File>>,
}

/// Placed media of play-track lanes, read on a non-real-time thread.
pub(crate) struct PlaySources {
    /// (lane index in the interleaved buffer, items by `at`).
    lanes: Vec<(usize, Vec<Item>)>,
    end: u64,
    tmp: Vec<f32>,
}

/// A segment file's path: `file` is relative to the show folder,
/// `/`-separated.
fn media_path(root: &Path, file: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for part in file.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    p
}

impl PlaySources {
    /// Opens the media of `placements` for `lanes` (`(track id, lane
    /// index)`), with files relative to `media_root`, shifted by `shift`
    /// frames (the play-track offset in playback). Returns the problems as
    /// text (each once); their segments are silent.
    pub(crate) fn open(
        placements: &[Placement],
        lanes: &[(u32, usize)],
        media_root: Option<&Path>,
        sample_rate: u32,
        shift: i64,
    ) -> (Self, Vec<String>) {
        let mut errors: Vec<String> = Vec::new();
        let mut note = |e: String| {
            if !errors.contains(&e) {
                errors.push(e);
            }
        };
        let mut out: Vec<(usize, Vec<Item>)> =
            lanes.iter().map(|&(_, l)| (l, Vec::new())).collect();
        let mut end = 0;
        for p in placements {
            let Some(li) = lanes.iter().position(|&(id, _)| id == p.track_id) else {
                continue;
            };
            let Some(root) = media_root else {
                note("The show's media folder was not found: play tracks are silent.".into());
                continue;
            };
            let path = media_path(root, &p.file);
            let reader = match WavReader::open(&path) {
                Ok(r) => r,
                Err(e) => {
                    note(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            let rate = reader.info().spec.sample_rate;
            if rate != sample_rate {
                note(format!(
                    "{}: {rate} Hz, the output runs at {sample_rate} Hz (convert it again)",
                    path.display()
                ));
                continue;
            }
            let len = reader.info().num_samples;
            let wanted = p.at as i64 + shift;
            let at = wanted.max(0) as u64;
            let skip = p.skip + (at as i64 - wanted) as u64;
            if skip >= len {
                continue;
            }
            let mut item_end = at + (len - skip);
            if let Some(stop) = p.end {
                item_end = item_end.min((stop as i64 + shift).max(0) as u64);
            }
            if item_end <= at {
                continue;
            }
            end = end.max(item_end);
            out[li].1.push(Item {
                at,
                skip,
                end: item_end,
                reader,
            });
        }
        for (_, items) in &mut out {
            items.sort_by_key(|i| i.at);
        }
        let sources = PlaySources {
            lanes: out,
            end,
            tmp: vec![0.0; CHUNK],
        };
        (sources, errors)
    }

    /// Timeline frame after the last sample of any segment.
    pub(crate) fn end(&self) -> u64 {
        self.end
    }

    /// Adds `n` frames from timeline frame `pos` to the lanes of `buf`
    /// (`stride` lanes interleaved). Where segments overlap on a lane they
    /// are summed; a lane sum above full scale is limited to it. Returns
    /// the number of samples limited.
    pub(crate) fn render(&mut self, pos: u64, n: usize, buf: &mut [f32], stride: usize) -> u64 {
        let PlaySources { lanes, tmp, .. } = self;
        let stop = pos + n as u64;
        let mut limited = 0;
        for (lane, items) in lanes.iter_mut() {
            let lane = *lane;
            let mut touched = false;
            for it in items.iter_mut() {
                if it.end <= pos || it.at >= stop {
                    continue;
                }
                touched = true;
                let mut cur = pos.max(it.at);
                let to = stop.min(it.end);
                while cur < to {
                    let k = ((to - cur) as usize).min(tmp.len());
                    let offset = it.skip + (cur - it.at);
                    if it.reader.position() != offset && it.reader.seek(offset).is_err() {
                        break;
                    }
                    let got = it.reader.read_f32(&mut tmp[..k]).unwrap_or(0);
                    if got == 0 {
                        break;
                    }
                    let base = (cur - pos) as usize;
                    for (f, &s) in tmp[..got].iter().enumerate() {
                        buf[(base + f) * stride + lane] += s;
                    }
                    cur += got as u64;
                }
            }
            if touched {
                for f in 0..n {
                    let s = &mut buf[f * stride + lane];
                    if s.abs() > 1.0 {
                        *s = s.clamp(-1.0, 1.0);
                        limited += 1;
                    }
                }
            }
        }
        limited
    }
}

// ---------------------------------------------------------------- shared

/// State shared by the control side, the reader and the callback.
#[derive(Debug)]
pub(crate) struct PlayoutShared {
    flush_epoch: AtomicU64,
    flush_ack: AtomicU64,
    /// The epoch armed to play (`start` is valid for it).
    armed: AtomicU64,
    /// Output frame where timeline frame 0 sounds.
    start: AtomicU64,
    /// Output frame where the output stops (recording stopped).
    until: Arc<AtomicU64>,
    /// Timeline end of all media of the cued epoch (`u64::MAX` unknown).
    end: AtomicU64,
    /// Epoch whose cue filled the ring (or reached the end of its media).
    cued: AtomicU64,
    /// Target gain per lane (f32 bits): mute.
    gains: Box<[AtomicU32]>,
    meters: Arc<Meters>,
    underrun_frames: AtomicU64,
    underruns: AtomicU64,
    limited: AtomicU64,
    errors: AtomicU64,
}

const NOT_ARMED: u64 = u64::MAX;

// ---------------------------------------------------------------- callback

/// The real-time play-track mixer.
pub(crate) struct PlayoutProcessor {
    shared: Arc<PlayoutShared>,
    ring: rtrb::Consumer<f32>,
    input: Arc<StreamStats>,
    lanes: usize,
    out_channels: usize,
    /// 0-based output channel per lane.
    route: Box<[usize]>,
    last_gain: Box<[f32]>,
    mix: Box<[f32]>,
    epoch: u64,
    /// Output frame of the next block; set from the input's on the first.
    frame: Option<u64>,
    /// Timeline frame of the next sample in the ring.
    pos: u64,
}

impl Render for PlayoutProcessor {
    fn render_block<T: Copy>(&mut self, out: &mut [T], from_f32: impl Fn(f32) -> T) {
        assert_no_alloc::assert_no_alloc(|| self.process_block(out, &from_f32));
    }

    #[cfg(feature = "fake-device")]
    fn ready(&self, _frames: usize) -> bool {
        true
    }
}

impl PlayoutProcessor {
    fn process_block<T: Copy>(&mut self, out: &mut [T], from_f32: &impl Fn(f32) -> T) {
        let oc = self.out_channels;
        let frames = out.len() / oc;
        let input = &self.input;
        let mut frame = *self.frame.get_or_insert_with(|| input.frames());
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(MIX_FRAMES);
            self.render(frame, n);
            for (o, &m) in out[done * oc..(done + n) * oc]
                .iter_mut()
                .zip(self.mix.iter())
            {
                *o = from_f32(m);
            }
            done += n;
            frame += n as u64;
        }
        for o in &mut out[frames * oc..] {
            *o = from_f32(0.0);
        }
        self.frame = Some(frame);
    }

    /// Mixes `n` frames (≤ MIX_FRAMES) starting at output frame `frame`.
    fn render(&mut self, frame: u64, n: usize) {
        let oc = self.out_channels;
        let lanes = self.lanes;
        self.mix[..n * oc].fill(0.0);

        let epoch = self.shared.flush_epoch.load(Ordering::Acquire);
        if epoch != self.epoch {
            let k = self.ring.slots();
            if let Ok(c) = self.ring.read_chunk(k) {
                c.commit_all();
            }
            self.epoch = epoch;
            self.pos = 0;
            self.shared.flush_ack.store(epoch, Ordering::Release);
            return;
        }
        if self.shared.armed.load(Ordering::Acquire) != self.epoch {
            return;
        }
        let start = self.shared.start.load(Ordering::Acquire);
        let until = self.shared.until.load(Ordering::Acquire);
        let end = self.shared.end.load(Ordering::Acquire);

        let mut i = 0usize;
        while i < n {
            let f = frame + i as u64;
            if f >= until {
                break;
            }
            if f < start {
                i = (start - frame).min(n as u64) as usize;
                continue;
            }
            let t = f - start;
            if t >= end {
                break;
            }
            let mut avail = self.ring.slots() / lanes;
            if self.pos < t {
                // Late start or after an underrun: skip what has passed.
                let d = (t - self.pos).min(avail as u64) as usize;
                if let Ok(c) = self.ring.read_chunk(d * lanes) {
                    c.commit_all();
                }
                self.pos += d as u64;
                avail -= d;
            }
            let k = ((n - i) as u64).min(end - t).min(until - f) as usize;
            if self.pos != t || avail == 0 {
                // Underrun: silence now; the samples are skipped later.
                self.shared
                    .underrun_frames
                    .fetch_add(k as u64, Ordering::Relaxed);
                self.shared.underruns.fetch_add(1, Ordering::Relaxed);
                break;
            }
            let k = k.min(avail);
            let Ok(chunk) = self.ring.read_chunk(k * lanes) else {
                break;
            };
            let (a, b) = chunk.as_slices();
            for l in 0..lanes {
                let target = f32::from_bits(self.shared.gains[l].load(Ordering::Relaxed));
                let from = self.last_gain[l];
                let step = (target - from) / n as f32;
                let ch = self.route[l];
                let mut peak = 0.0f32;
                for j in 0..k {
                    let idx = j * lanes + l;
                    let s = if idx < a.len() {
                        a[idx]
                    } else {
                        b[idx - a.len()]
                    };
                    let v = s * (from + step * (i + j + 1) as f32);
                    peak = peak.max(v.abs());
                    self.mix[(i + j) * oc + ch] += v;
                }
                self.shared.meters.record(l, peak);
            }
            chunk.commit_all();
            self.pos += k as u64;
            i += k;
        }
        for l in 0..lanes {
            self.last_gain[l] = f32::from_bits(self.shared.gains[l].load(Ordering::Relaxed));
        }
        // Lanes that share an output channel are summed: limit and count.
        let mut limited = 0u64;
        for s in &mut self.mix[..n * oc] {
            if s.abs() > 1.0 {
                *s = s.clamp(-1.0, 1.0);
                limited += 1;
            }
        }
        if limited > 0 {
            self.shared.limited.fetch_add(limited, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------- reader

enum ReaderCmd {
    Cue {
        epoch: u64,
        placements: Vec<Placement>,
        media_root: Option<PathBuf>,
    },
    Pause(bool),
    Shutdown,
}

struct Reader {
    shared: Arc<PlayoutShared>,
    prod: rtrb::Producer<f32>,
    lanes: usize,
    sample_rate: u32,
    lane_ids: Vec<(u32, usize)>,
    errors: Box<dyn Fn(String) + Send>,
    /// The cue being served: its epoch and sources.
    cue: Option<(u64, PlaySources)>,
    /// Timeline frame of the next frame to push.
    pos: u64,
    buf: Vec<f32>,
    paused: bool,
}

impl Reader {
    fn run(mut self, cmds: Receiver<ReaderCmd>) {
        loop {
            let progressed = !self.paused && self.fill();
            let wait = if progressed {
                Duration::ZERO
            } else {
                Duration::from_millis(2)
            };
            match cmds.recv_timeout(wait) {
                Ok(ReaderCmd::Cue {
                    epoch,
                    placements,
                    media_root,
                }) => {
                    let (sources, errors) = PlaySources::open(
                        &placements,
                        &self.lane_ids,
                        media_root.as_deref(),
                        self.sample_rate,
                        0,
                    );
                    for e in errors {
                        (self.errors)(e);
                    }
                    self.shared.end.store(sources.end(), Ordering::Release);
                    self.cue = Some((epoch, sources));
                    self.pos = 0;
                }
                Ok(ReaderCmd::Pause(p)) => self.paused = p,
                Ok(ReaderCmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Pushes media while the ring has room. Returns whether it did.
    fn fill(&mut self) -> bool {
        let Some((epoch, sources)) = &mut self.cue else {
            return false;
        };
        // Push only after the callback emptied the ring for this cue.
        if self.shared.flush_ack.load(Ordering::Acquire) != *epoch {
            return false;
        }
        let lanes = self.lanes;
        let mut progressed = false;
        loop {
            let left = sources.end().saturating_sub(self.pos);
            let free = self.prod.slots() / lanes;
            let n = (CHUNK as u64).min(left).min(free as u64) as usize;
            if n == 0 {
                self.shared.cued.store(*epoch, Ordering::Release);
                return progressed;
            }
            self.buf[..n * lanes].fill(0.0);
            let limited = sources.render(self.pos, n, &mut self.buf, lanes);
            if limited > 0 {
                self.shared.limited.fetch_add(limited, Ordering::Relaxed);
            }
            let Ok(chunk) = self.prod.write_chunk_uninit(n * lanes) else {
                return progressed;
            };
            chunk.fill_from_iter(self.buf[..n * lanes].iter().copied());
            self.pos += n as u64;
            progressed = true;
        }
    }
}

// ---------------------------------------------------------------- control

/// A play-track lane while recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayLane {
    /// Play track ID.
    pub track_id: u32,
    /// 1-based output channel.
    pub channel: u32,
}

/// The play-track output while recording: output stream, reader thread.
pub(crate) struct Playout {
    output: OutputStream,
    shared: Arc<PlayoutShared>,
    cmd: Sender<ReaderCmd>,
    thread: Option<JoinHandle<()>>,
    lanes: Vec<PlayLane>,
    epoch: u64,
    /// What is cued: placements and media folder.
    cued: Option<(Vec<Placement>, Option<PathBuf>)>,
    /// The cue has not been started yet.
    fresh: bool,
}

impl Playout {
    /// Opens `device`'s outputs for `lanes`. `input` is the input stream's
    /// counters (the output's frames count from the input's); `until` is
    /// the stop frame shared with the disk writer; `on_error` gets problems
    /// found while cueing (missing media…).
    pub(crate) fn open(
        device: &Device,
        config: &OutputConfig,
        lanes: Vec<PlayLane>,
        input: Arc<StreamStats>,
        until: Arc<AtomicU64>,
        ring_seconds: f64,
        on_error: impl Fn(String) + Send + 'static,
    ) -> Result<Self> {
        let (out_channels, rate) = crate::output::output_format(device, config)?;
        if lanes.is_empty() {
            return Err(EngineError::NothingToPlay);
        }
        let n = lanes.len();
        let shared = Arc::new(PlayoutShared {
            flush_epoch: AtomicU64::new(0),
            flush_ack: AtomicU64::new(0),
            armed: AtomicU64::new(NOT_ARMED),
            start: AtomicU64::new(0),
            until,
            end: AtomicU64::new(0),
            cued: AtomicU64::new(u64::MAX),
            gains: (0..n).map(|_| AtomicU32::new(1f32.to_bits())).collect(),
            meters: Arc::new(Meters::new(n)),
            underrun_frames: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            limited: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        });
        let frames = (f64::from(rate) * ring_seconds.max(2.0)).ceil() as usize;
        let (prod, cons) = rtrb::RingBuffer::new(n * frames);
        let oc = usize::from(out_channels);
        let processor = PlayoutProcessor {
            shared: shared.clone(),
            ring: cons,
            input,
            lanes: n,
            out_channels: oc,
            route: lanes
                .iter()
                .map(|l| (l.channel as usize).clamp(1, oc) - 1)
                .collect(),
            last_gain: vec![1.0; n].into_boxed_slice(),
            mix: vec![0.0; MIX_FRAMES * oc].into_boxed_slice(),
            epoch: 0,
            frame: None,
            pos: 0,
        };
        let errors = shared.clone();
        let output = open_output(device, config, processor, move || {
            errors.errors.fetch_add(1, Ordering::Relaxed);
        })?;
        let (cmd_tx, cmd_rx) = unbounded();
        let reader = Reader {
            shared: shared.clone(),
            prod,
            lanes: n,
            sample_rate: rate,
            lane_ids: lanes
                .iter()
                .enumerate()
                .map(|(i, l)| (l.track_id, i))
                .collect(),
            errors: Box::new(on_error),
            cue: None,
            pos: 0,
            buf: vec![0.0; CHUNK * n],
            paused: false,
        };
        let thread = std::thread::Builder::new()
            .name("osmt-play-reader".into())
            .spawn(move || reader.run(cmd_rx))
            .map_err(|e| EngineError::Backend(format!("play reader thread: {e}")))?;
        Ok(Playout {
            output,
            shared,
            cmd: cmd_tx,
            thread: Some(thread),
            lanes,
            epoch: 0,
            cued: None,
            fresh: false,
        })
    }

    pub(crate) fn lanes(&self) -> &[PlayLane] {
        &self.lanes
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.output.sample_rate
    }

    /// Cues `placements` (timeline 0 = the record start) from the start,
    /// unless exactly these are cued already and not yet played.
    pub(crate) fn cue(&mut self, placements: Vec<Placement>, media_root: Option<PathBuf>) {
        let what = (placements, media_root);
        if self.fresh && self.cued.as_ref() == Some(&what) {
            return;
        }
        self.recue_with(what);
    }

    /// Whether the cue has filled the ring: a record start now plays every
    /// segment from its first sample.
    pub(crate) fn is_cued(&self) -> bool {
        self.shared.cued.load(Ordering::Acquire) == self.epoch
    }

    /// Whether the cue is playing (started, not stopped).
    pub(crate) fn is_running(&self) -> bool {
        !self.fresh
            && self.shared.armed.load(Ordering::Acquire) == self.epoch
            && self.shared.until.load(Ordering::Acquire) == u64::MAX
    }

    fn recue_with(&mut self, what: (Vec<Placement>, Option<PathBuf>)) {
        self.epoch += 1;
        self.shared.armed.store(NOT_ARMED, Ordering::Release);
        self.shared.end.store(u64::MAX, Ordering::Release);
        self.shared.flush_epoch.store(self.epoch, Ordering::Release);
        let _ = self.cmd.send(ReaderCmd::Cue {
            epoch: self.epoch,
            placements: what.0.clone(),
            media_root: what.1.clone(),
        });
        self.cued = Some(what);
        self.fresh = true;
    }

    /// Plays the cue from output frame `at` (the record start frame).
    pub(crate) fn start(&mut self, at: u64) {
        self.shared.start.store(at, Ordering::Release);
        self.shared.until.store(u64::MAX, Ordering::Release);
        self.shared.armed.store(self.epoch, Ordering::Release);
        self.fresh = false;
    }

    /// Stops at output frame `at` (or earlier, if the writer stopped).
    pub(crate) fn stop(&mut self, at: u64) {
        self.shared.until.fetch_min(at, Ordering::AcqRel);
    }

    /// After a recording: cue the same placements again from the start.
    pub(crate) fn recue(&mut self) {
        if let Some(what) = self.cued.take() {
            self.recue_with(what);
        }
    }

    pub(crate) fn set_mute(&self, track_id: u32, muted: bool) -> bool {
        let mut found = false;
        for (i, l) in self.lanes.iter().enumerate() {
            if l.track_id == track_id {
                let g = if muted { 0f32 } else { 1f32 };
                self.shared.gains[i].store(g.to_bits(), Ordering::Release);
                found = true;
            }
        }
        found
    }

    pub(crate) fn meters(&self) -> &Arc<Meters> {
        &self.shared.meters
    }

    pub(crate) fn underrun_frames(&self) -> u64 {
        self.shared.underrun_frames.load(Ordering::Relaxed)
    }

    pub(crate) fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    pub(crate) fn limited(&self) -> u64 {
        self.shared.limited.load(Ordering::Relaxed)
    }

    pub(crate) fn stream_errors(&self) -> u64 {
        self.shared.errors.load(Ordering::Relaxed)
    }

    pub(crate) fn step(&mut self, blocks: usize) -> Result<Vec<f32>> {
        self.output.step(blocks)
    }

    pub(crate) fn set_reader_paused(&self, paused: bool) {
        let _ = self.cmd.send(ReaderCmd::Pause(paused));
    }
}

impl Drop for Playout {
    fn drop(&mut self) {
        let _ = self.cmd.send(ReaderCmd::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
