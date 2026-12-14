// SPDX-License-Identifier: GPL-3.0-or-later

//! Play tracks (FR-30, FR-31, NFR-01, NFR-11): media on play-track lanes,
//! read on a non-real-time thread, and the play-track output while
//! recording (and the click, also while stopped).
//!
//! [`PlaySources`] reads placed segments from the show's media folder into
//! lanes; both the player (playback) and [`Playout`] (recording) use it.
//! Lane sums above full scale are limited and counted.
//!
//! While recording, the output stream runs alongside the input on the same
//! device. Lanes are fixed when the output opens (the available play
//! tracks). Three sources are mixed into the lanes:
//!
//! - **Fixed segments.** A reader thread *cues* the main ring from timeline
//!   0 before Record is pressed, so starting only arms the callback: at the
//!   output frame that matches the record start it consumes the ring.
//! - **Tied segments** start at a song's start marker (Go, a marker), too
//!   soon for a ring. When the output is cued, the reader loads the first
//!   seconds ("heads") of every tied segment into memory and hands them to
//!   the callback. A start takes one of [`VOICES`] voices: the callback
//!   plays the head from the start frame while the reader fills the
//!   voice's own ring from the file where the head ends, then hands over
//!   to the ring at that exact sample. Heads are capped in size; above the
//!   cap, the next song's heads are loaded first.
//! - **The click** ([`crate::click`]), on its play track's lane.
//!
//! A late start, or an underrun, skips exactly the elapsed samples so the
//! segments stay on their samples; underruns are counted apart from
//! recording dropouts and never touch the capture side. Recording's stop
//! frame ends every segment.
//!
//! [`PlayControl`] is where song starts and click settings come in, from
//! the control thread (Go, the click) and the disk writer (song start
//! markers). It deduplicates starts (Go is sent at once and again when the
//! writer places its marker) and is the only producer of the callback's
//! start and tempo queues. It runs on non-real-time threads only.
//!
//! The output stream's frame counter is set from the input's on its first
//! block (same device: the two run in step; on hardware within one buffer).
//!
//! **Printing (FR-33).** For play tracks set to print, the callback copies
//! each lane after its segments, click and limiter (before mute) into a
//! print ring, one [`PrintBlock`] header per block with its output frame,
//! for the frames between the record start and stop. A full ring drops the
//! block and counts it; the disk writer fills the gap with silence.

use std::collections::VecDeque;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use osmt_core::{ClickSettings, MarkerSource, Placement, Setlist, Tempo};
use osmt_wav::WavReader;

use crate::click::{ClickShared, Clicker, TempoChange, NO_LANE};
use crate::device::Device;
use crate::error::{EngineError, Result};
use crate::input::StreamStats;
use crate::meters::Meters;
use crate::mix_source::MixTap;
use crate::output::{open_output, OutputConfig, OutputStream, Render};
use crate::slot_mixer::{TapGains, WantedStrip};
use crate::stereo::{MixBus, PairOut};
use crate::strip_run::StripMeters;

/// Frames read per step.
const CHUNK: usize = 4096;
/// Frames mixed per inner step of the callback.
const MIX_FRAMES: usize = 1024;
/// Tied segments that can sound at once; a start beyond is refused.
pub const VOICES: usize = 32;
/// Default length of the pre-loaded start of each tied segment, in seconds.
pub const DEFAULT_HEAD_SECONDS: f64 = 3.0;
/// Default cap on pre-loaded starts, in bytes (256 MiB).
pub const DEFAULT_HEAD_BYTES: u64 = 256 << 20;
/// Pending starts and tempo changes the callback can be sent at once.
const QUEUE: usize = 256;
/// Print ring length in seconds (FR-33); the writer normally takes the
/// printed audio within a few blocks.
const PRINT_SECONDS: f64 = 8.0;

/// One block of printed lanes (FR-33) in the print sample ring: `frames`
/// frames from output frame `frame`, `lanes` samples per frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PrintBlock {
    pub(crate) frame: u64,
    pub(crate) frames: u32,
    pub(crate) lanes: u32,
}

/// The reading end of the print ring, for the disk writer.
pub(crate) struct PrintSource {
    pub(crate) blocks: rtrb::Consumer<PrintBlock>,
    pub(crate) samples: rtrb::Consumer<f32>,
}

/// Problems found off the audio thread, as text for the log/UI.
pub(crate) type ErrorFn = Arc<dyn Fn(String) + Send + Sync>;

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

// ---------------------------------------------------------------- tied

/// A tied segment of the cue, as the control side passes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TiedSpec {
    /// Lane index.
    pub(crate) lane: usize,
    /// Setlist song it follows.
    pub(crate) song: u32,
    /// Frames from the song's start marker to the file's first sample.
    pub(crate) offset: i64,
    /// Media file, relative to the media folder.
    pub(crate) file: String,
}

/// What the callback needs of a tied segment.
#[derive(Debug, Clone, Copy)]
struct TiedMeta {
    lane: usize,
    /// First file frame that can sound (a negative offset starts the file
    /// before its marker: that part is never heard).
    head_start: u64,
    /// File length in frames (0: the file could not be opened).
    len: u64,
}

/// The tied segments of a cue with their pre-loaded heads, handed to the
/// callback (and back to the reader to be freed).
struct HeadSet {
    epoch: u64,
    meta: Box<[TiedMeta]>,
    /// Frames from `head_start`, or `None` above the cap.
    heads: Box<[Option<Arc<[f32]>>]>,
}

impl HeadSet {
    fn empty() -> Box<HeadSet> {
        Box::new(HeadSet {
            epoch: 0,
            meta: Box::new([]),
            heads: Box::new([]),
        })
    }
}

/// A tied start for the callback.
#[derive(Debug, Clone, Copy)]
struct StartMsg {
    voice: usize,
    gen: u64,
    epoch: u64,
    /// Index of the tied segment.
    k: usize,
    /// Output frame where the file's frame 0 would sound.
    start: i64,
}

/// One voice's hand-over between the control side, the reader and the
/// callback. A start claims a free voice (`busy`) with a new `gen`; the
/// callback sets `ended` when the segment ends; the reader then stops
/// filling the voice's ring and sets `released`; the callback empties the
/// ring and frees the voice.
#[derive(Debug, Default)]
struct VoiceSlot {
    busy: AtomicBool,
    gen: AtomicU64,
    ended: AtomicU64,
    released: AtomicU64,
    /// File frame of the first sample the reader put in the ring.
    ring_from: AtomicU64,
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
    /// Epoch of the tied heads the callback holds.
    heads_ack: AtomicU64,
    voices: Box<[VoiceSlot]>,
    click: Arc<ClickShared>,
    /// Target gain per lane (f32 bits): mute.
    gains: Box<[AtomicU32]>,
    /// Target send gain per lane (f32 bits): the send level (FR-34),
    /// applied before the lane limiter, so printing includes it.
    sends: Box<[AtomicU32]>,
    /// Lanes printed while recording (FR-33).
    print: Box<[AtomicBool]>,
    /// Printed frames dropped because the print ring was full.
    print_dropped: AtomicU64,
    meters: Arc<Meters>,
    underrun_frames: AtomicU64,
    underruns: AtomicU64,
    limited: AtomicU64,
    errors: AtomicU64,
    /// Tied segments started.
    tied_starts: AtomicU64,
}

const NOT_ARMED: u64 = u64::MAX;

impl PlayoutShared {
    fn underrun(&self, frames: u64) {
        if frames > 0 {
            self.underrun_frames.fetch_add(frames, Ordering::Relaxed);
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------- callback

enum VoiceState {
    Idle,
    Playing {
        gen: u64,
        k: usize,
        start: i64,
        /// File frame of the next sample in the ring, once known.
        ring_pos: Option<u64>,
    },
    Draining {
        gen: u64,
    },
}

struct Voice {
    ring: rtrb::Consumer<f32>,
    state: VoiceState,
}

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
    last_send: Box<[f32]>,
    /// Lanes before gain, `MIX_FRAMES × lanes`.
    lane_buf: Box<[f32]>,
    mix: Box<[f32]>,
    epoch: u64,
    /// Output frame of the next block; set from the input's on the first.
    frame: Option<u64>,
    /// Timeline frame of the next sample in the ring.
    pos: u64,
    voices: Box<[Voice]>,
    starts: rtrb::Consumer<StartMsg>,
    heads: Box<HeadSet>,
    heads_rx: rtrb::Consumer<Box<HeadSet>>,
    trash: rtrb::Producer<Box<HeadSet>>,
    clicker: Clicker,
    /// Print flags read at the start of each block.
    print_on: Box<[bool]>,
    /// Printed lanes in this block.
    print_lanes: usize,
    /// Printed lanes of the block, `MIX_FRAMES × lanes` (FR-33).
    print_buf: Box<[f32]>,
    print_blocks: rtrb::Producer<PrintBlock>,
    print_samples: rtrb::Producer<f32>,
    /// The lanes into the stereo mix, before their send level (FR-39).
    tap: Option<MixTap>,
    /// The stereo mix on a pair of these outputs (FR-39).
    pair: Option<PairOut>,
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
        self.lane_buf[..n * self.lanes].fill(0.0);
        let until = self.shared.until.load(Ordering::Acquire);
        self.take_heads();
        let epoch = self.shared.flush_epoch.load(Ordering::Acquire);
        if epoch != self.epoch {
            let k = self.ring.slots();
            if let Ok(c) = self.ring.read_chunk(k) {
                c.commit_all();
            }
            self.epoch = epoch;
            self.pos = 0;
            self.end_all_voices();
            self.shared.flush_ack.store(epoch, Ordering::Release);
        }
        let armed = self.shared.armed.load(Ordering::Acquire) == self.epoch;
        if armed {
            self.render_ring(frame, n, until);
        }
        self.take_starts();
        self.render_voices(frame, n, until);
        self.clicker
            .render(frame, n, &mut self.lane_buf[..n * self.lanes], self.lanes);
        self.print_lanes = 0;
        for (on, flag) in self.print_on.iter_mut().zip(self.shared.print.iter()) {
            *on = flag.load(Ordering::Relaxed);
            self.print_lanes += usize::from(*on);
        }
        self.mix_out(n);
        if let Some(p) = &mut self.pair {
            p.write(&mut self.mix, self.out_channels, n);
        }
        if armed {
            self.push_print(frame, n, until);
        }
    }

    /// Sends the printed lanes of the frames between the record start and
    /// stop to the disk writer (FR-33). Never waits: a full ring drops the
    /// block and counts it.
    fn push_print(&mut self, frame: u64, n: usize, until: u64) {
        let p = self.print_lanes;
        if p == 0 {
            return;
        }
        let start = self.shared.start.load(Ordering::Acquire);
        let a = frame.max(start);
        let b = (frame + n as u64).min(until);
        if a >= b {
            return;
        }
        let k = (b - a) as usize;
        let off = (a - frame) as usize;
        if self.print_blocks.slots() == 0 || self.print_samples.slots() < k * p {
            self.shared
                .print_dropped
                .fetch_add(k as u64, Ordering::Relaxed);
            return;
        }
        if let Ok(chunk) = self.print_samples.write_chunk_uninit(k * p) {
            chunk.fill_from_iter(self.print_buf[off * p..(off + k) * p].iter().copied());
        }
        // Cannot fail: checked for a free slot, and this is the only producer.
        let _ = self.print_blocks.push(PrintBlock {
            frame: a,
            frames: k as u32,
            lanes: p as u32,
        });
    }

    /// Fixed segments from the main ring.
    fn render_ring(&mut self, frame: u64, n: usize, until: u64) {
        let lanes = self.lanes;
        let start = self.shared.start.load(Ordering::Acquire);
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
                self.shared.underrun(k as u64);
                break;
            }
            let k = k.min(avail);
            let Ok(chunk) = self.ring.read_chunk(k * lanes) else {
                break;
            };
            let (a, b) = chunk.as_slices();
            let dst = &mut self.lane_buf[i * lanes..(i + k) * lanes];
            dst[..a.len()].copy_from_slice(a);
            dst[a.len()..].copy_from_slice(b);
            chunk.commit_all();
            self.pos += k as u64;
            i += k;
        }
    }

    /// Takes a new set of tied heads, handing the old one back to the
    /// reader (never freed here).
    fn take_heads(&mut self) {
        if self.trash.slots() == 0 {
            return;
        }
        if let Ok(new) = self.heads_rx.pop() {
            let old = std::mem::replace(&mut self.heads, new);
            self.shared
                .heads_ack
                .store(self.heads.epoch, Ordering::Release);
            // Cannot fail: checked for a free slot, and this is the only producer.
            let _ = self.trash.push(old);
        }
    }

    fn end_all_voices(&mut self) {
        for (v, slot) in self.voices.iter_mut().zip(self.shared.voices.iter()) {
            if let VoiceState::Playing { gen, .. } = v.state {
                slot.ended.store(gen, Ordering::Release);
                v.state = VoiceState::Draining { gen };
            }
        }
    }

    fn take_starts(&mut self) {
        while let Ok(m) = self.starts.pop() {
            let (Some(v), Some(slot)) = (
                self.voices.get_mut(m.voice),
                self.shared.voices.get(m.voice),
            ) else {
                continue;
            };
            let valid =
                m.epoch == self.epoch && m.epoch == self.heads.epoch && m.k < self.heads.meta.len();
            if valid {
                v.state = VoiceState::Playing {
                    gen: m.gen,
                    k: m.k,
                    start: m.start,
                    ring_pos: None,
                };
                self.shared.tied_starts.fetch_add(1, Ordering::Relaxed);
            } else {
                // From an older cue: its voice is handed back at once.
                slot.ended.store(m.gen, Ordering::Release);
                v.state = VoiceState::Draining { gen: m.gen };
            }
        }
    }

    fn render_voices(&mut self, frame: u64, n: usize, until: u64) {
        let lanes = self.lanes;
        for (v, slot) in self.voices.iter_mut().zip(self.shared.voices.iter()) {
            play_voice(
                v,
                slot,
                &self.heads,
                &mut self.lane_buf[..n * lanes],
                lanes,
                frame,
                until,
                &self.shared,
            );
        }
    }

    /// Lanes → outputs: apply each lane's send level (FR-34) and limit
    /// it, apply its gain (both ramped over the block), meter it, sum into
    /// its output channel, limit that.
    fn mix_out(&mut self, n: usize) {
        let oc = self.out_channels;
        let lanes = self.lanes;
        self.mix[..n * oc].fill(0.0);
        let mut limited = 0u64;
        let pl = self.print_lanes;
        let mut printed = 0usize;
        if let Some(t) = self.tap.as_mut() {
            if t.begin(n) {
                // The lanes as summed, before their send levels (FR-39).
                t.samples().copy_from_slice(&self.lane_buf[..n * lanes]);
                t.end();
            }
        }
        for l in 0..lanes {
            let target = f32::from_bits(self.shared.gains[l].load(Ordering::Relaxed));
            let from = self.last_gain[l];
            let step = (target - from) / n as f32;
            let send = f32::from_bits(self.shared.sends[l].load(Ordering::Relaxed));
            let send_from = self.last_send[l];
            let send_step = (send - send_from) / n as f32;
            let ch = self.route[l];
            let mut peak = 0.0f32;
            let print = self.print_on[l].then(|| {
                printed += 1;
                printed - 1
            });
            for j in 0..n {
                let mut s = self.lane_buf[j * lanes + l] * (send_from + send_step * (j + 1) as f32);
                if s.abs() > 1.0 {
                    s = s.clamp(-1.0, 1.0);
                    limited += 1;
                }
                // Printed after the limiter, before mute (FR-33).
                if let Some(p) = print {
                    self.print_buf[j * pl + p] = s;
                }
                let v = s * (from + step * (j + 1) as f32);
                peak = peak.max(v.abs());
                self.mix[j * oc + ch] += v;
            }
            self.shared.meters.record(l, peak);
            self.last_gain[l] = target;
            self.last_send[l] = send;
        }
        // Lanes that share an output channel are summed: limit and count.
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

/// Adds one voice to `buf` (`lanes` interleaved) for output frames
/// `frame..frame + buf.len() / lanes`: from its head, then from its ring.
#[allow(clippy::too_many_arguments)]
fn play_voice(
    v: &mut Voice,
    slot: &VoiceSlot,
    heads: &HeadSet,
    buf: &mut [f32],
    lanes: usize,
    frame: u64,
    until: u64,
    shared: &PlayoutShared,
) {
    if let VoiceState::Draining { gen } = v.state {
        if slot.released.load(Ordering::Acquire) == gen {
            let k = v.ring.slots();
            if let Ok(c) = v.ring.read_chunk(k) {
                c.commit_all();
            }
            v.state = VoiceState::Idle;
            slot.busy.store(false, Ordering::Release);
        }
        return;
    }
    let n = buf.len() / lanes;
    let VoiceState::Playing {
        gen,
        k,
        start,
        ring_pos,
    } = &mut v.state
    else {
        return;
    };
    let gen = *gen;
    let (Some(meta), Some(head)) = (heads.meta.get(*k), heads.heads.get(*k)) else {
        slot.ended.store(gen, Ordering::Release);
        v.state = VoiceState::Draining { gen };
        return;
    };
    let head: &[f32] = head.as_deref().unwrap_or(&[]);
    let head_end = meta.head_start + head.len() as u64;
    let lane = meta.lane;
    let mut ended = false;
    let mut i = 0usize;
    while i < n {
        let f = frame + i as u64;
        if f >= until {
            ended = true;
            break;
        }
        let p = f as i64 - *start;
        if p < meta.head_start as i64 {
            // Before its first sample.
            let wait = (meta.head_start as i64 - p) as u64;
            i += wait.min((n - i) as u64) as usize;
            continue;
        }
        let p = p as u64;
        if p >= meta.len {
            ended = true;
            break;
        }
        let room = ((n - i) as u64).min(meta.len - p).min(until - f);
        if p < head_end {
            let k2 = room.min(head_end - p) as usize;
            let from = (p - meta.head_start) as usize;
            for (j, &s) in head[from..from + k2].iter().enumerate() {
                buf[(i + j) * lanes + lane] += s;
            }
            i += k2;
            continue;
        }
        let mut avail = v.ring.slots();
        let mut rp = match *ring_pos {
            Some(r) => r,
            None if avail == 0 => {
                shared.underrun(room);
                break;
            }
            // Written before the ring's first sample, so visible now.
            None => slot.ring_from.load(Ordering::Acquire),
        };
        if rp < p {
            // Late, or after an underrun: skip what has passed.
            let d = (p - rp).min(avail as u64) as usize;
            if let Ok(c) = v.ring.read_chunk(d) {
                c.commit_all();
            }
            rp += d as u64;
            avail -= d;
        }
        *ring_pos = Some(rp);
        if rp > p {
            // The reader started further on: silence until there.
            let w = (rp - p).min(room) as usize;
            shared.underrun(w as u64);
            i += w;
            continue;
        }
        if avail == 0 {
            shared.underrun(room);
            break;
        }
        let k2 = (room as usize).min(avail);
        let Ok(chunk) = v.ring.read_chunk(k2) else {
            break;
        };
        let (a, b) = chunk.as_slices();
        for (j, &s) in a.iter().chain(b.iter()).enumerate() {
            buf[(i + j) * lanes + lane] += s;
        }
        chunk.commit_all();
        *ring_pos = Some(rp + k2 as u64);
        i += k2;
    }
    if ended {
        slot.ended.store(gen, Ordering::Release);
        v.state = VoiceState::Draining { gen };
    }
}

// ---------------------------------------------------------------- reader

enum ReaderCmd {
    Cue {
        epoch: u64,
        placements: Vec<Placement>,
        tied: Vec<TiedSpec>,
        media_root: Option<PathBuf>,
    },
    Voice {
        voice: usize,
        gen: u64,
        epoch: u64,
        k: usize,
        start: i64,
    },
    NextSong(Option<u32>),
    Pause(bool),
    Shutdown,
}

/// A voice's ring being filled from its file.
struct Job {
    gen: u64,
    k: usize,
    reader: WavReader<BufReader<File>>,
    pos: u64,
    len: u64,
}

/// The reader's view of the cue's tied segments.
struct TiedCue {
    epoch: u64,
    specs: Vec<TiedSpec>,
    meta: Vec<TiedMeta>,
    paths: Vec<Option<PathBuf>>,
    heads: Vec<Option<Arc<[f32]>>>,
    next_song: Option<u32>,
}

struct Reader {
    shared: Arc<PlayoutShared>,
    prod: rtrb::Producer<f32>,
    lanes: usize,
    sample_rate: u32,
    lane_ids: Vec<(u32, usize)>,
    errors: ErrorFn,
    input: Arc<StreamStats>,
    /// The cue being served: its epoch and sources.
    cue: Option<(u64, PlaySources)>,
    /// Timeline frame of the next frame to push.
    pos: u64,
    buf: Vec<f32>,
    paused: bool,
    tied: Option<TiedCue>,
    head_frames: u64,
    head_bytes: u64,
    heads_tx: rtrb::Producer<Box<HeadSet>>,
    /// A set the callback has no room for yet.
    heads_pending: Option<Box<HeadSet>>,
    trash: rtrb::Consumer<Box<HeadSet>>,
    voice_rings: Vec<rtrb::Producer<f32>>,
    jobs: Vec<Option<Job>>,
}

impl Reader {
    fn run(mut self, cmds: Receiver<ReaderCmd>) {
        loop {
            while self.trash.pop().is_ok() {}
            self.release_jobs();
            self.send_heads();
            let progressed = !self.paused && (self.fill() | self.fill_voices());
            let wait = if progressed {
                Duration::ZERO
            } else {
                Duration::from_millis(2)
            };
            match cmds.recv_timeout(wait) {
                Ok(ReaderCmd::Cue {
                    epoch,
                    placements,
                    tied,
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
                    self.cue_tied(epoch, tied, media_root.as_deref());
                }
                Ok(ReaderCmd::Voice {
                    voice,
                    gen,
                    epoch,
                    k,
                    start,
                }) => self.start_voice(voice, gen, epoch, k, start),
                Ok(ReaderCmd::NextSong(song)) => self.next_song(song),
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

    // ------------------------------------------------------- tied heads

    /// Opens the cue's tied segments and loads their heads (in the given
    /// order, which puts the first songs first, up to the cap).
    fn cue_tied(&mut self, epoch: u64, specs: Vec<TiedSpec>, root: Option<&Path>) {
        let mut meta = Vec::with_capacity(specs.len());
        let mut paths = Vec::with_capacity(specs.len());
        let mut errors: Vec<String> = Vec::new();
        for s in &specs {
            let head_start = (-s.offset).max(0) as u64;
            let opened = match root {
                None => {
                    Err("The show's media folder was not found: play tracks are silent.".into())
                }
                Some(r) => {
                    let path = media_path(r, &s.file);
                    match WavReader::open(&path) {
                        Err(e) => Err(format!("{}: {e}", path.display())),
                        Ok(w) if w.info().spec.sample_rate != self.sample_rate => Err(format!(
                            "{}: {} Hz, the output runs at {} Hz (convert it again)",
                            path.display(),
                            w.info().spec.sample_rate,
                            self.sample_rate
                        )),
                        Ok(w) => Ok((path, w.info().num_samples)),
                    }
                }
            };
            match opened {
                Ok((path, len)) => {
                    meta.push(TiedMeta {
                        lane: s.lane,
                        head_start,
                        len,
                    });
                    paths.push(Some(path));
                }
                Err(e) => {
                    if !errors.contains(&e) {
                        errors.push(e);
                    }
                    meta.push(TiedMeta {
                        lane: s.lane,
                        head_start,
                        len: 0,
                    });
                    paths.push(None);
                }
            }
        }
        for e in errors {
            (self.errors)(e);
        }
        let n = specs.len();
        self.tied = Some(TiedCue {
            epoch,
            specs,
            meta,
            paths,
            heads: vec![None; n],
            next_song: None,
        });
        self.load_heads(None);
    }

    /// Bytes of a segment's head.
    fn head_size(&self, m: &TiedMeta) -> u64 {
        m.len.saturating_sub(m.head_start).min(self.head_frames) * 4
    }

    /// Loads missing heads: `first`'s song first, then in cue order, up to
    /// the cap. Others than `first`'s and those playing are dropped first
    /// when `first`'s do not fit. Sends the callback the new set.
    fn load_heads(&mut self, first: Option<u32>) {
        let Some(t) = &self.tied else {
            return;
        };
        let n = t.specs.len();
        let is_first = |k: usize| first.is_some() && Some(t.specs[k].song) == first;
        let order: Vec<usize> = (0..n)
            .filter(|&k| is_first(k))
            .chain((0..n).filter(|&k| !is_first(k)))
            .collect();
        let playing: Vec<usize> = self.jobs.iter().flatten().map(|j| j.k).collect();
        let mut heads = t.heads.clone();
        let mut used: u64 = (0..n)
            .filter(|&k| heads[k].is_some())
            .map(|k| self.head_size(&t.meta[k]))
            .sum();
        let mut missing = 0usize;
        for &k in &order {
            let m = t.meta[k];
            if heads[k].is_some() || m.len <= m.head_start {
                continue;
            }
            let size = self.head_size(&m);
            if used + size > self.head_bytes && Some(t.specs[k].song) == first {
                // Make room: drop heads of other songs that are not playing.
                for d in (0..n).rev() {
                    if used + size <= self.head_bytes {
                        break;
                    }
                    if heads[d].is_some() && Some(t.specs[d].song) != first && !playing.contains(&d)
                    {
                        heads[d] = None;
                        used -= self.head_size(&t.meta[d]);
                    }
                }
            }
            if used + size > self.head_bytes {
                missing += 1;
                continue;
            }
            let Some(path) = &t.paths[k] else {
                continue;
            };
            let frames = (size / 4) as usize;
            let mut v = vec![0.0f32; frames];
            let read = WavReader::open(path).and_then(|mut r| {
                r.seek(m.head_start)?;
                let mut got = 0;
                while got < frames {
                    let k = r.read_f32(&mut v[got..])?;
                    if k == 0 {
                        break;
                    }
                    got += k;
                }
                Ok(got)
            });
            match read {
                Ok(got) => {
                    v.truncate(got);
                    used += got as u64 * 4;
                    heads[k] = Some(Arc::from(v));
                }
                Err(e) => (self.errors)(format!("{}: {e}", path.display())),
            }
        }
        if missing > 0 && first.is_none() {
            (self.errors)(format!(
                "{missing} tied segment(s) have no pre-loaded start (more than {} MB): \
                 each is loaded when its song is next; a song started before that \
                 starts them late.",
                self.head_bytes >> 20
            ));
        }
        let Some(t) = &mut self.tied else {
            return;
        };
        t.heads = heads;
        self.heads_pending = Some(Box::new(HeadSet {
            epoch: t.epoch,
            meta: t.meta.clone().into_boxed_slice(),
            heads: t.heads.clone().into_boxed_slice(),
        }));
        self.send_heads();
    }

    fn send_heads(&mut self) {
        if let Some(set) = self.heads_pending.take() {
            if let Err(rtrb::PushError::Full(set)) = self.heads_tx.push(set) {
                self.heads_pending = Some(set);
            }
        }
    }

    /// The next song changed: make sure its heads are loaded.
    fn next_song(&mut self, song: Option<u32>) {
        let Some(t) = &mut self.tied else {
            return;
        };
        t.next_song = song;
        let lacking = (0..t.specs.len()).any(|k| {
            Some(t.specs[k].song) == song
                && t.heads[k].is_none()
                && t.meta[k].len > t.meta[k].head_start
        });
        if lacking {
            self.load_heads(song);
        }
    }

    // ------------------------------------------------------- voices

    fn start_voice(&mut self, voice: usize, gen: u64, epoch: u64, k: usize, start: i64) {
        let Some(slot) = self.shared.voices.get(voice) else {
            return;
        };
        let job = self.tied.as_ref().and_then(|t| {
            if t.epoch != epoch {
                return None;
            }
            let m = t.meta.get(k)?;
            let path = t.paths.get(k)?.as_ref()?;
            let head_len = t.heads[k].as_ref().map_or(0, |h| h.len() as u64);
            let mut from = m.head_start + head_len;
            // Already past the head (a late start): read from where it is now.
            let now = self.input.frames() as i64 - start;
            if now > from as i64 {
                from = now as u64;
            }
            let from = from.min(m.len);
            let mut reader = WavReader::open(path).ok()?;
            reader.seek(from).ok()?;
            Some(Job {
                gen,
                k,
                reader,
                pos: from,
                len: m.len,
            })
        });
        match job {
            Some(j) => {
                slot.ring_from.store(j.pos, Ordering::Release);
                self.jobs[voice] = Some(j);
            }
            None => {
                // Nothing to read: the voice plays what it has, then ends.
                self.jobs[voice] = None;
                slot.released.store(gen, Ordering::Release);
            }
        }
    }

    /// Stops filling voices whose segment ended; hands them back. Room
    /// freed by a segment that ended goes to the next song's heads.
    fn release_jobs(&mut self) {
        let mut released = false;
        for (job, slot) in self.jobs.iter_mut().zip(self.shared.voices.iter()) {
            if let Some(j) = job {
                if slot.ended.load(Ordering::Acquire) == j.gen {
                    slot.released.store(j.gen, Ordering::Release);
                    *job = None;
                    released = true;
                }
            }
        }
        if released {
            if let Some(next) = self.tied.as_ref().map(|t| t.next_song) {
                self.next_song(next);
            }
        }
    }

    fn fill_voices(&mut self) -> bool {
        let mut progressed = false;
        for (job, ring) in self.jobs.iter_mut().zip(self.voice_rings.iter_mut()) {
            let Some(j) = job else {
                continue;
            };
            loop {
                let n = (CHUNK as u64).min(j.len - j.pos).min(ring.slots() as u64) as usize;
                if n == 0 {
                    break;
                }
                let got = j.reader.read_f32(&mut self.buf[..n]).unwrap_or(0);
                if got == 0 {
                    // A short file: nothing more to give.
                    j.len = j.pos;
                    break;
                }
                let Ok(chunk) = ring.write_chunk_uninit(got) else {
                    break;
                };
                chunk.fill_from_iter(self.buf[..got].iter().copied());
                j.pos += got as u64;
                progressed = true;
            }
        }
        progressed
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

/// The open play output's queues, as [`PlayControl`] uses them.
struct Link {
    epoch: u64,
    /// `(song, offset)` per tied segment of the cue.
    tied: Vec<(u32, i64)>,
    lane_ids: Vec<u32>,
    rate: u32,
    starts: rtrb::Producer<StartMsg>,
    tempo: rtrb::Producer<TempoChange>,
    reader: Sender<ReaderCmd>,
    shared: Arc<PlayoutShared>,
    input: Arc<StreamStats>,
}

#[derive(Default)]
struct ControlState {
    link: Option<Link>,
    setlist: Option<Setlist>,
    /// Recent song starts `(song, frame)`, so Go is started once.
    recent: VecDeque<(u32, u64)>,
    click: Option<ClickSettings>,
    click_on: bool,
    /// The tempo last sent.
    tempo: Option<Tempo>,
    /// The click's grid is the current song's (or set by hand since it
    /// started): switching the click on keeps it.
    keep_grid: bool,
}

/// Song starts and click settings for the play output (see the module
/// docs). Non-real-time threads only.
pub(crate) struct PlayControl {
    state: Mutex<ControlState>,
    errors: ErrorFn,
}

impl PlayControl {
    pub(crate) fn new(errors: ErrorFn) -> Self {
        PlayControl {
            state: Mutex::new(ControlState::default()),
            errors,
        }
    }

    fn lock(&self) -> MutexGuard<'_, ControlState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn attach(&self, link: Link) {
        let mut g = self.lock();
        g.link = Some(link);
        Self::apply_click(&mut g);
        if g.click_on {
            let t = g.tempo.unwrap_or_default();
            g.tempo = Some(t);
            self.push_tempo_now(&mut g, t);
        }
    }

    fn detach(&self) {
        self.lock().link = None;
    }

    fn set_cue(&self, epoch: u64, tied: Vec<(u32, i64)>) {
        if let Some(l) = &mut self.lock().link {
            l.epoch = epoch;
            l.tied = tied;
        }
    }

    /// A recording starts with this setlist: no song is under way.
    pub(crate) fn begin_recording(&self, setlist: Option<Setlist>) {
        let mut g = self.lock();
        g.recent.clear();
        g.setlist = setlist;
    }

    /// The setlist changed.
    pub(crate) fn set_setlist(&self, setlist: Option<Setlist>) {
        self.lock().setlist = setlist;
    }

    /// The next song changed: its heads are loaded if they are not.
    pub(crate) fn next_song(&self, song: Option<u32>) {
        if let Some(l) = &self.lock().link {
            let _ = l.reader.send(ReaderCmd::NextSong(song));
        }
    }

    /// Song `song` starts at device frame `at` (a song start marker, or Go
    /// at once): its tied segments start (an auto-marker only if the song
    /// allows it), and its tempo, if it has one, becomes the click's with
    /// beat 1 at `at`. A second call for the same song and frame does
    /// nothing.
    pub(crate) fn song_start(&self, song: u32, at: u64, source: MarkerSource) {
        let mut g = self.lock();
        let g = &mut *g;
        if g.recent.contains(&(song, at)) {
            return;
        }
        if g.recent.len() >= 16 {
            g.recent.pop_front();
        }
        g.recent.push_back((song, at));
        let s = g.setlist.as_ref().and_then(|l| l.song(song));
        let tempo = s.and_then(Tempo::of_song);
        let allowed = source != MarkerSource::Auto || s.is_some_and(|s| s.auto_start);
        match tempo {
            Some(t) => {
                g.tempo = Some(t);
                g.keep_grid = true;
                if let Some(l) = &mut g.link {
                    self.push_tempo(l, Some(at), t);
                }
            }
            None => g.keep_grid = false,
        }
        let Some(l) = &mut g.link else {
            return;
        };
        if !allowed {
            return;
        }
        for (k, &(sg, offset)) in l.tied.iter().enumerate() {
            if sg != song {
                continue;
            }
            let free = l.shared.voices.iter().position(|v| {
                v.busy
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            });
            let Some(voice) = free else {
                (self.errors)(format!(
                    "more than {VOICES} tied segments at once: one did not start."
                ));
                break;
            };
            let slot = &l.shared.voices[voice];
            let gen = slot.gen.fetch_add(1, Ordering::AcqRel) + 1;
            let start = at as i64 + offset;
            let msg = StartMsg {
                voice,
                gen,
                epoch: l.epoch,
                k,
                start,
            };
            if l.starts.push(msg).is_err() {
                slot.busy.store(false, Ordering::Release);
                (self.errors)("too many starts at once: one did not start.".into());
                continue;
            }
            let _ = l.reader.send(ReaderCmd::Voice {
                voice,
                gen,
                epoch: l.epoch,
                k,
                start,
            });
        }
    }

    fn push_tempo(&self, l: &mut Link, at: Option<u64>, t: Tempo) {
        let c = TempoChange {
            at,
            period: t.period_frames(l.rate),
            beats_per_bar: t.beats_per_bar,
        };
        if l.tempo.push(c).is_err() {
            (self.errors)("click: too many tempo changes at once.".into());
        }
    }

    fn push_tempo_now(&self, g: &mut ControlState, t: Tempo) {
        if let Some(l) = &mut g.link {
            let now = l.input.frames();
            self.push_tempo(l, Some(now), t);
        }
    }

    fn apply_click(g: &mut ControlState) {
        let Some(l) = &g.link else {
            return;
        };
        let c = &l.shared.click;
        let lane = g
            .click
            .as_ref()
            .and_then(|s| l.lane_ids.iter().position(|&id| id == s.track_id))
            .map_or(NO_LANE, |i| i as u32);
        c.lane.store(lane, Ordering::Relaxed);
        if let Some(s) = &g.click {
            c.sound.store(s.sound.index() as u32, Ordering::Relaxed);
            c.accent.store(s.accent, Ordering::Relaxed);
            c.gain.store(s.gain().to_bits(), Ordering::Relaxed);
        }
        c.on.store(g.click_on, Ordering::Release);
    }

    /// The click's settings (track, sound, accent, level).
    pub(crate) fn set_click(&self, settings: Option<ClickSettings>) {
        let mut g = self.lock();
        g.click = settings;
        Self::apply_click(&mut g);
    }

    /// Switches the click on or off. On: the current song's grid goes on
    /// if there is one (or a tempo set by hand since it started), else the
    /// click starts now at `fallback` with beat 1 now.
    pub(crate) fn set_click_on(&self, on: bool, fallback: Tempo) {
        let mut g = self.lock();
        if on && !g.click_on && !(g.keep_grid && g.tempo.is_some()) {
            g.tempo = Some(fallback);
            g.keep_grid = true;
            self.push_tempo_now(&mut g, fallback);
        }
        g.click_on = on;
        Self::apply_click(&mut g);
    }

    /// A tempo set by hand (tap, remote): from the next beat on, keeping
    /// the bar count.
    pub(crate) fn set_click_tempo(&self, t: Tempo) {
        let mut g = self.lock();
        g.tempo = Some(t);
        g.keep_grid = true;
        if let Some(l) = &mut g.link {
            self.push_tempo(l, None, t);
        }
    }

    /// Whether the click is on, and its tempo.
    pub(crate) fn click(&self) -> (bool, Option<Tempo>) {
        let g = self.lock();
        (g.click_on, g.tempo)
    }
}

/// Sizes of the play output's rings and heads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PlayoutOptions {
    pub(crate) ring_seconds: f64,
    pub(crate) head_seconds: f64,
    pub(crate) head_bytes: u64,
}

/// The play-track output while recording: output stream, reader thread.
pub(crate) struct Playout {
    output: OutputStream,
    shared: Arc<PlayoutShared>,
    control: Arc<PlayControl>,
    cmd: Sender<ReaderCmd>,
    thread: Option<JoinHandle<()>>,
    lanes: Vec<PlayLane>,
    epoch: u64,
    /// What is cued: placements, tied segments and media folder.
    cued: Option<Cue>,
    /// The cue has not been started yet.
    fresh: bool,
    /// The print ring's reading end until the writer takes it (FR-33).
    print: Option<PrintSource>,
    /// The lanes' gains into the stereo mix (FR-39).
    mix_gains: Option<Arc<TapGains>>,
}

/// What a cue plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cue {
    pub(crate) placements: Vec<Placement>,
    pub(crate) tied: Vec<TiedSpec>,
    pub(crate) media_root: Option<PathBuf>,
}

impl Playout {
    /// Opens `device`'s outputs for `lanes`. `input` is the input stream's
    /// counters (the output's frames count from the input's); `until` is
    /// the stop frame shared with the disk writer; `control` gets the
    /// queues for song starts and the click; `bus` the stereo mix's
    /// (FR-39).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open(
        device: &Device,
        config: &OutputConfig,
        lanes: Vec<PlayLane>,
        input: Arc<StreamStats>,
        until: Arc<AtomicU64>,
        control: Arc<PlayControl>,
        opts: PlayoutOptions,
        bus: Option<&MixBus>,
    ) -> Result<Self> {
        let (out_channels, rate) = crate::output::output_format(device, config)?;
        if lanes.is_empty() {
            return Err(EngineError::NothingToPlay);
        }
        let n = lanes.len();
        let click = Arc::new(ClickShared::new());
        let shared = Arc::new(PlayoutShared {
            flush_epoch: AtomicU64::new(0),
            flush_ack: AtomicU64::new(0),
            armed: AtomicU64::new(NOT_ARMED),
            start: AtomicU64::new(0),
            until,
            end: AtomicU64::new(0),
            cued: AtomicU64::new(u64::MAX),
            heads_ack: AtomicU64::new(0),
            voices: (0..VOICES).map(|_| VoiceSlot::default()).collect(),
            click: click.clone(),
            gains: (0..n).map(|_| AtomicU32::new(1f32.to_bits())).collect(),
            sends: (0..n).map(|_| AtomicU32::new(1f32.to_bits())).collect(),
            print: (0..n).map(|_| AtomicBool::new(false)).collect(),
            print_dropped: AtomicU64::new(0),
            meters: Arc::new(Meters::new(n)),
            underrun_frames: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            limited: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            tied_starts: AtomicU64::new(0),
        });
        let frames = (f64::from(rate) * opts.ring_seconds.max(2.0)).ceil() as usize;
        let (prod, cons) = rtrb::RingBuffer::new(n * frames);
        let (voice_rings, voice_cons): (Vec<_>, Vec<_>) =
            (0..VOICES).map(|_| rtrb::RingBuffer::new(frames)).unzip();
        let (starts_tx, starts_rx) = rtrb::RingBuffer::new(QUEUE);
        let (tempo_tx, tempo_rx) = rtrb::RingBuffer::new(QUEUE);
        let (heads_tx, heads_rx) = rtrb::RingBuffer::new(2);
        let (trash_tx, trash_rx) = rtrb::RingBuffer::new(4);
        let print_frames = (f64::from(rate) * PRINT_SECONDS).ceil() as usize;
        let (print_samples, print_samples_rx) = rtrb::RingBuffer::new(n * print_frames);
        let (print_blocks, print_blocks_rx) = rtrb::RingBuffer::new(print_frames / 16 + 64);
        let oc = usize::from(out_channels);
        let tap = bus.map(|b| b.tap(n, rate));
        let mix_gains = tap.as_ref().map(MixTap::gains);
        let processor = PlayoutProcessor {
            shared: shared.clone(),
            ring: cons,
            input: input.clone(),
            lanes: n,
            out_channels: oc,
            route: lanes
                .iter()
                .map(|l| (l.channel as usize).clamp(1, oc) - 1)
                .collect(),
            last_gain: vec![1.0; n].into_boxed_slice(),
            last_send: vec![1.0; n].into_boxed_slice(),
            lane_buf: vec![0.0; MIX_FRAMES * n].into_boxed_slice(),
            mix: vec![0.0; MIX_FRAMES * oc].into_boxed_slice(),
            epoch: 0,
            frame: None,
            pos: 0,
            voices: voice_cons
                .into_iter()
                .map(|ring| Voice {
                    ring,
                    state: VoiceState::Idle,
                })
                .collect(),
            starts: starts_rx,
            heads: HeadSet::empty(),
            heads_rx,
            trash: trash_tx,
            clicker: Clicker::new(click, tempo_rx, rate),
            print_on: vec![false; n].into_boxed_slice(),
            print_lanes: 0,
            print_buf: vec![0.0; MIX_FRAMES * n].into_boxed_slice(),
            print_blocks,
            print_samples,
            tap,
            pair: bus.map(|b| b.pair_out(rate)),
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
            errors: control.errors.clone(),
            input: input.clone(),
            cue: None,
            pos: 0,
            buf: vec![0.0; CHUNK * n],
            paused: false,
            tied: None,
            head_frames: (f64::from(rate) * opts.head_seconds.max(0.0)).ceil() as u64,
            head_bytes: opts.head_bytes,
            heads_tx,
            heads_pending: None,
            trash: trash_rx,
            voice_rings,
            jobs: (0..VOICES).map(|_| None).collect(),
        };
        let thread = std::thread::Builder::new()
            .name("osmt-play-reader".into())
            .spawn(move || reader.run(cmd_rx))
            .map_err(|e| EngineError::Backend(format!("play reader thread: {e}")))?;
        control.attach(Link {
            epoch: 0,
            tied: Vec::new(),
            lane_ids: lanes.iter().map(|l| l.track_id).collect(),
            rate,
            starts: starts_tx,
            tempo: tempo_tx,
            reader: cmd_tx.clone(),
            shared: shared.clone(),
            input,
        });
        Ok(Playout {
            output,
            shared,
            control,
            cmd: cmd_tx,
            thread: Some(thread),
            lanes,
            epoch: 0,
            cued: None,
            fresh: false,
            print: Some(PrintSource {
                blocks: print_blocks_rx,
                samples: print_samples_rx,
            }),
            mix_gains,
        })
    }

    /// The reading end of the print ring (FR-33), once, for the disk writer.
    pub(crate) fn take_print_source(&mut self) -> Option<PrintSource> {
        self.print.take()
    }

    /// Sets which play tracks print from now on (FR-33). Returns
    /// `(track id, lane)` of the printed lanes, in lane order: the order of
    /// their samples in each [`PrintBlock`].
    pub(crate) fn set_print(&self, track_ids: &[u32]) -> Vec<(u32, usize)> {
        let mut out = Vec::new();
        for (i, l) in self.lanes.iter().enumerate() {
            let on = track_ids.contains(&l.track_id);
            self.shared.print[i].store(on, Ordering::Release);
            if on {
                out.push((l.track_id, i));
            }
        }
        out
    }

    pub(crate) fn lanes(&self) -> &[PlayLane] {
        &self.lanes
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.output.sample_rate
    }

    /// Cues `cue` (timeline 0 = the record start) from the start, unless
    /// exactly this is cued already and not yet played.
    pub(crate) fn cue(&mut self, cue: Cue) {
        if self.fresh && self.cued.as_ref() == Some(&cue) {
            return;
        }
        self.recue_with(cue);
    }

    /// Whether the cue has filled the ring and the callback has the tied
    /// heads: a record start now plays every segment from its first sample.
    pub(crate) fn is_cued(&self) -> bool {
        self.shared.cued.load(Ordering::Acquire) == self.epoch
            && self.shared.heads_ack.load(Ordering::Acquire) == self.epoch
    }

    /// Whether the cue is playing (started, not stopped).
    pub(crate) fn is_running(&self) -> bool {
        !self.fresh
            && self.shared.armed.load(Ordering::Acquire) == self.epoch
            && self.shared.until.load(Ordering::Acquire) == u64::MAX
    }

    fn recue_with(&mut self, cue: Cue) {
        self.epoch += 1;
        self.shared.armed.store(NOT_ARMED, Ordering::Release);
        self.shared.end.store(u64::MAX, Ordering::Release);
        self.shared.flush_epoch.store(self.epoch, Ordering::Release);
        self.control.set_cue(
            self.epoch,
            cue.tied.iter().map(|t| (t.song, t.offset)).collect(),
        );
        let _ = self.cmd.send(ReaderCmd::Cue {
            epoch: self.epoch,
            placements: cue.placements.clone(),
            tied: cue.tied.clone(),
            media_root: cue.media_root.clone(),
        });
        self.cued = Some(cue);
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

    /// After a recording: cue the same again from the start.
    pub(crate) fn recue(&mut self) {
        if let Some(cue) = self.cued.take() {
            self.recue_with(cue);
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

    /// Sets a play track's send level as a linear gain (FR-34);
    /// returns whether it has a lane. Takes effect within one buffer.
    pub(crate) fn set_send_gain(&self, track_id: u32, gain: f32) -> bool {
        let mut found = false;
        for (i, l) in self.lanes.iter().enumerate() {
            if l.track_id == track_id {
                self.shared.sends[i].store(gain.to_bits(), Ordering::Release);
                found = true;
            }
        }
        found
    }

    /// Sets a play track's gains into the stereo mix (FR-39); returns
    /// whether it has a lane.
    pub(crate) fn set_mix_gain(&self, track_id: u32, l: f32, r: f32) -> bool {
        let Some(g) = &self.mix_gains else {
            return false;
        };
        let mut found = false;
        for (i, lane) in self.lanes.iter().enumerate() {
            if lane.track_id == track_id {
                g.set(i, l, r);
                found = true;
            }
        }
        found
    }

    /// Sets the play tracks' channel strips (FR-48) as in `show`.
    pub(crate) fn set_strips(&self, show: &osmt_core::ShowConfig) {
        let Some(g) = &self.mix_gains else { return };
        let strips: Vec<WantedStrip> = self
            .lanes
            .iter()
            .enumerate()
            .filter_map(|(slot, l)| {
                Some(WantedStrip {
                    track_id: l.track_id,
                    slot,
                    gains: None,
                    strip: show.track(l.track_id)?.mix.running_strip()?,
                })
            })
            .collect();
        g.set_strips(&strips);
    }

    /// A play track's running strip's meters.
    pub(crate) fn strip_meters(&self, track_id: u32) -> Option<Arc<StripMeters>> {
        self.mix_gains.as_ref()?.strip_meters(track_id)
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

    pub(crate) fn tied_starts(&self) -> u64 {
        self.shared.tied_starts.load(Ordering::Relaxed)
    }

    pub(crate) fn click_beats(&self) -> u64 {
        self.shared.click.beats.load(Ordering::Relaxed)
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
        self.control.detach();
        let _ = self.cmd.send(ReaderCmd::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
