// SPDX-License-Identifier: GPL-3.0-or-later

//! The stereo mix's sources (FR-39, FR-40, NFR-15).
//!
//! Each of the main device's callbacks owns a [`MixTap`]: per step it
//! copies the raw samples of every slot (input channel, play lane or
//! playback route) into a ring, with a small record of the step and the
//! timeline positions it played. It never computes a gain and never waits:
//! what does not fit is dropped and counted.
//!
//! The other end, a [`MixSource`], belongs to the stereo mix's thread. It
//! takes the steps one by one and turns them into stereo frames with a
//! [`SlotMixer`]: channel strips, gains and section mixes.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::slot_mixer::{Run, SlotMixer, TapGains};
use crate::strip_run::StripPool;

/// Frames a tap copies per step (the callbacks' mixing block).
pub(crate) const TAP_FRAMES: usize = 1024;
/// The message ring holds the audio ring's length in steps this short, with
/// one run each.
const SHORT_STEP: usize = 16;

// ----------------------------------------------------------- callbacks

/// What the callback tells the mix thread; a step's runs come before it.
#[derive(Debug, Clone, Copy)]
enum TapMsg {
    Run(Run),
    Step {
        frames: u32,
        /// The stereo mix was off before this step: fade in.
        restart: bool,
    },
}

/// A callback's part of the stereo mix. Real-time safe: copies and ring
/// pushes that never wait.
pub(crate) struct MixTap {
    enabled: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    audio: rtrb::Producer<f32>,
    msgs: rtrb::Producer<TapMsg>,
    slots: usize,
    gains: Arc<TapGains>,
    /// The current step's samples, interleaved by slot.
    buf: Box<[f32]>,
    /// The current step's runs. Every run has a frame or more, so a step
    /// never has more than [`TAP_FRAMES`].
    runs: Box<[Run]>,
    num_runs: usize,
    n: usize,
    on: bool,
    restart: bool,
}

/// A tap of `slots` sources at `rate` whose rings hold `frames` frames,
/// and the mix thread's end of it. The tap copies only while `enabled`, and adds the
/// frames it drops to `dropped`.
pub(crate) fn tap(
    slots: usize,
    rate: u32,
    frames: usize,
    enabled: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
) -> (MixTap, MixSource) {
    let slots = slots.max(1);
    let frames = frames.max(2 * TAP_FRAMES);
    let (audio_tx, audio_rx) = rtrb::RingBuffer::new(slots * frames);
    let (msg_tx, msg_rx) = rtrb::RingBuffer::new((2 * frames / SHORT_STEP).max(2 * TAP_FRAMES));
    let gains = Arc::new(TapGains::new(slots));
    let tap = MixTap {
        enabled,
        dropped,
        audio: audio_tx,
        msgs: msg_tx,
        slots,
        gains: gains.clone(),
        buf: vec![0.0; slots * TAP_FRAMES].into_boxed_slice(),
        runs: vec![Run::default(); TAP_FRAMES].into_boxed_slice(),
        num_runs: 0,
        n: 0,
        on: false,
        restart: false,
    };
    let source = MixSource {
        audio: audio_rx,
        msgs: msg_rx,
        steps: VecDeque::new(),
        runs: VecDeque::new(),
        open_runs: 0,
        queued: 0,
        raw: Arc::default(),
        mixed: VecDeque::new(),
        mixer: SlotMixer::new(gains, rate),
    };
    (tap, source)
}

impl MixTap {
    /// The gains the control side sets.
    pub(crate) fn gains(&self) -> Arc<TapGains> {
        self.gains.clone()
    }

    /// Starts a step of `n` ≤ [`TAP_FRAMES`] frames, silent until written
    /// to; false (and nothing to do) while the stereo mix is off.
    #[inline]
    pub(crate) fn begin(&mut self, n: usize) -> bool {
        let on = n > 0 && n <= TAP_FRAMES && self.enabled.load(Ordering::Acquire);
        if !on {
            self.restart |= self.on;
            self.on = false;
            return false;
        }
        self.on = true;
        self.n = n;
        self.num_runs = 0;
        self.buf[..n * self.slots].fill(0.0);
        true
    }

    /// The step's samples to write: `n` frames of every slot, interleaved.
    #[inline]
    pub(crate) fn samples(&mut self) -> &mut [f32] {
        let len = if self.on { self.n * self.slots } else { 0 };
        &mut self.buf[..len]
    }

    /// Says that frames `f0..f0 + k` of the step play timeline positions
    /// `pos..pos + k` (playback only). With section mixes, only these
    /// frames sound.
    #[inline]
    pub(crate) fn run(&mut self, f0: usize, k: usize, pos: u64) {
        if !self.on || k == 0 {
            return;
        }
        if let Some(r) = self.runs.get_mut(self.num_runs) {
            *r = Run {
                f0: f0 as u32,
                k: k as u32,
                pos,
            };
            self.num_runs += 1;
        }
    }

    /// Ends the step: pushes it, or drops and counts it when the mix thread
    /// is behind. Never waits.
    #[inline]
    pub(crate) fn end(&mut self) {
        if !self.on {
            return;
        }
        let len = self.n * self.slots;
        if self.audio.slots() < len || self.msgs.slots() < self.num_runs + 1 {
            self.dropped.fetch_add(self.n as u64, Ordering::Relaxed);
            return;
        }
        if let Ok(chunk) = self.audio.write_chunk_uninit(len) {
            chunk.fill_from_iter(self.buf[..len].iter().copied());
        }
        // None of these can fail: checked for room, and this is the only
        // producer. The audio is in its ring before the step is announced.
        for r in &self.runs[..self.num_runs] {
            let _ = self.msgs.push(TapMsg::Run(*r));
        }
        let _ = self.msgs.push(TapMsg::Step {
            frames: self.n as u32,
            restart: self.restart,
        });
        self.restart = false;
    }
}

// ---------------------------------------------------------- mix thread

#[derive(Debug, Clone, Copy)]
struct Step {
    frames: usize,
    restart: bool,
    runs: usize,
}

/// The mix thread's end of a tap: raw steps in, stereo frames out.
pub(crate) struct MixSource {
    audio: rtrb::Consumer<f32>,
    msgs: rtrb::Consumer<TapMsg>,
    /// Announced steps and their runs, not mixed yet.
    steps: VecDeque<Step>,
    runs: VecDeque<Run>,
    /// Runs taken whose step has not arrived yet.
    open_runs: usize,
    /// Frames in `steps`.
    queued: usize,
    /// The batch being mixed, shared with the strip workers.
    raw: Arc<Vec<f32>>,
    /// Stereo frames mixed and not taken yet.
    mixed: VecDeque<f32>,
    mixer: SlotMixer,
}

impl MixSource {
    /// Frames that can be taken now.
    pub(crate) fn available(&mut self) -> usize {
        while let Ok(m) = self.msgs.pop() {
            match m {
                TapMsg::Run(r) => {
                    self.runs.push_back(r);
                    self.open_runs += 1;
                }
                TapMsg::Step { frames, restart } => {
                    let frames = frames as usize;
                    self.queued += frames;
                    self.steps.push_back(Step {
                        frames,
                        restart,
                        runs: std::mem::take(&mut self.open_runs),
                    });
                }
            }
        }
        self.queued + self.mixed.len() / 2
    }

    /// Whether the callback is gone and everything it sent was taken.
    pub(crate) fn finished(&mut self) -> bool {
        self.msgs.is_abandoned() && self.available() == 0
    }

    /// Takes the newest strip settings; returns how many frames late the
    /// strips are. Call before [`take`](Self::take).
    pub(crate) fn prepare(&mut self) -> usize {
        self.mixer.prepare()
    }

    /// How many frames late the whole mix is: the latest strip of every
    /// source.
    pub(crate) fn set_latency(&mut self, frames: usize) {
        self.mixer.set_latency(frames);
    }

    /// Takes the next `n` frames (fewer if fewer are available), giving
    /// each stereo sample in order to `put`.
    pub(crate) fn take(&mut self, n: usize, pool: &mut StripPool, put: impl FnMut(f32)) {
        while self.mixed.len() < 2 * n && self.mix_batch(n - self.mixed.len() / 2, pool) {}
        let k = self.mixed.len().min(2 * n);
        self.mixed.drain(..k).for_each(put);
    }

    /// Drops the next `n` frames, without running the strips on whole
    /// steps of them (the mix thread is behind).
    pub(crate) fn skip(&mut self, n: usize, pool: &mut StripPool) {
        let k = self.mixed.len().min(2 * n);
        self.mixed.drain(..k);
        let mut left = n - k / 2;
        while let Some(step) = self.steps.front().copied().filter(|s| s.frames <= left) {
            self.steps.pop_front();
            self.runs.drain(..step.runs);
            self.queued -= step.frames;
            left -= step.frames;
            if let Ok(c) = self.audio.read_chunk(step.frames * self.mixer.slots()) {
                c.commit_all();
            }
            if let Some(next) = self.steps.front_mut().filter(|_| step.restart) {
                next.restart = true;
            }
        }
        if left > 0 {
            self.take(left, pool, |_| {});
        }
    }

    /// Mixes the next whole steps, `want` frames or more; false if there
    /// are none. They go through the strips as one batch, which ends where
    /// the stereo mix was off.
    fn mix_batch(&mut self, want: usize, pool: &mut StripPool) -> bool {
        let Some(first) = self.steps.front() else {
            return false;
        };
        if first.restart {
            self.mixer.restart();
        }
        let (mut steps, mut frames) = (0, 0);
        for s in &self.steps {
            if steps > 0 && (frames >= want || s.restart) {
                break;
            }
            steps += 1;
            frames += s.frames;
        }
        let len = frames * self.mixer.slots();
        // The workers have given it up; if not, take another buffer.
        if Arc::get_mut(&mut self.raw).is_none() {
            self.raw = Arc::default();
        }
        if let Some(raw) = Arc::get_mut(&mut self.raw) {
            raw.clear();
            // Always there: the audio is pushed before its step.
            if let Ok(c) = self.audio.read_chunk(len) {
                let (a, b) = c.as_slices();
                raw.extend_from_slice(a);
                raw.extend_from_slice(b);
                c.commit_all();
            }
            raw.resize(len, 0.0);
        }
        self.mixer.run_strips(&self.raw, frames, pool);
        let mut base = 0;
        for step in self.steps.drain(..steps) {
            let runs = self.runs.drain(..step.runs);
            self.mixed
                .extend(self.mixer.step(&self.raw, base, step.frames, runs));
            base += step.frames;
        }
        self.queued -= frames;
        true
    }
}

#[cfg(test)]
impl MixSource {
    /// Everything sent so far, as stereo frames.
    pub(crate) fn drain_for_test(&mut self) -> Vec<f32> {
        let n = self.available();
        let mut v = Vec::with_capacity(2 * n);
        let late = self.prepare();
        self.set_latency(late);
        self.take(n, &mut StripPool::new(1), |s| v.push(s));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::section_mix::{Schedule, SlotGains};

    fn pair(slots: usize, frames: usize) -> (MixTap, MixSource, Arc<AtomicBool>, Arc<AtomicU64>) {
        let on = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let (t, s) = tap(slots, 48_000, frames, on.clone(), dropped.clone());
        (t, s, on, dropped)
    }

    #[test]
    fn a_tap_copies_and_the_source_ramps() {
        let (mut tap, mut src, on, _) = pair(2, 4096);
        tap.gains().set(0, 1.0, 0.0);
        tap.gains().set(1, 0.0, 0.5);
        // Off: nothing is pushed.
        assert!(!tap.begin(4));
        tap.samples().fill(1.0);
        tap.end();
        assert_eq!(src.available(), 0);
        on.store(true, Ordering::Relaxed);
        assert_no_alloc::assert_no_alloc(|| {
            assert!(tap.begin(4));
            tap.samples().fill(1.0);
            tap.end();
            // The gains are reached: no ramp in the next step.
            assert!(tap.begin(2));
            tap.samples().fill(0.5);
            tap.end();
        });
        assert_eq!(src.available(), 6);
        // Faded in from silence over the first step, whatever the pieces
        // it is taken in.
        let mut got = Vec::new();
        for n in [1, 4, 5] {
            src.take(n, &mut StripPool::new(1), |s| got.push(s));
        }
        assert_eq!(
            got,
            [0.25, 0.125, 0.5, 0.25, 0.75, 0.375, 1.0, 0.5, 0.5, 0.25, 0.5, 0.25]
        );
        assert!(!src.finished());
        drop(tap);
        assert!(src.finished());
    }

    #[test]
    fn a_full_ring_drops_whole_steps_and_counts() {
        // By the audio ring (long steps) and by the message ring (steps of
        // one frame).
        for n in [1000, 1] {
            let (mut tap, mut src, on, dropped) = pair(3, 2048);
            on.store(true, Ordering::Relaxed);
            tap.gains().set(2, 1.0, 1.0);
            let mut sent = 0;
            assert_no_alloc::assert_no_alloc(|| {
                while dropped.load(Ordering::Relaxed) == 0 {
                    assert!(tap.begin(n));
                    tap.samples().fill(1.0);
                    tap.run(0, n, sent as u64);
                    tap.end();
                    sent += n;
                    assert!(sent < 10_000);
                }
            });
            assert_eq!(dropped.load(Ordering::Relaxed), n as u64);
            let got = src.drain_for_test();
            assert_eq!(got.len(), 2 * (sent - n), "whole steps only");
            assert!(got[2 * n..].iter().all(|&v| v == 1.0));
            // Room again: it carries on without a new fade.
            assert!(tap.begin(n));
            tap.samples().fill(1.0);
            tap.end();
            assert!(src.drain_for_test().iter().all(|&v| v == 1.0));
        }
    }

    #[test]
    fn skipping_drops_exactly_that_many_frames() {
        let (mut tap, mut src, on, _) = pair(1, 4096);
        tap.gains().set(0, 1.0, 1.0);
        on.store(true, Ordering::Relaxed);
        for k in 0..10 {
            assert!(tap.begin(100));
            for (f, s) in tap.samples().iter_mut().enumerate() {
                *s = (k * 100 + f) as f32;
            }
            tap.end();
        }
        let pool = &mut StripPool::new(1);
        src.available();
        let mut got = Vec::new();
        src.take(130, pool, |s| got.push(s));
        src.skip(20, pool);
        src.skip(425, pool);
        assert_eq!(src.available(), 1000 - 130 - 20 - 425);
        src.take(1000, pool, |s| got.push(s));
        // Past the fade in, frame f is the number f.
        let left: Vec<f32> = got.chunks(2).skip(100).map(|f| f[0]).collect();
        let want: Vec<f32> = (100..130).chain(575..1000).map(|f| f as f32).collect();
        assert_eq!(left, want);
    }

    /// 0.8's tap, which did this arithmetic in the callback: the reference.
    #[derive(Default)]
    struct Tap08 {
        gains: Vec<(f32, f32)>,
        last: Vec<(f32, f32)>,
        /// `l, dl, r, dr, f0, live`.
        ramps: Vec<(f32, f32, f32, f32, usize, bool)>,
        buf: Vec<f32>,
        on: bool,
        schedule: Option<Schedule>,
        new: Option<Schedule>,
        smooth: bool,
        pieces: bool,
    }

    impl Tap08 {
        fn begin(&mut self, n: usize, enabled: bool) -> bool {
            if !enabled {
                if self.on {
                    self.last.fill((0.0, 0.0));
                    self.smooth = true;
                }
                self.on = false;
                return false;
            }
            self.on = true;
            self.buf = vec![0.0; 2 * n];
            let sounded = std::mem::replace(&mut self.pieces, false);
            if let Some(s) = self.new.take() {
                self.schedule = Some(s);
                if sounded {
                    self.smooth = true;
                }
            }
            if self.schedule.as_ref().is_some_and(Schedule::is_active) {
                for r in &mut self.ramps {
                    r.5 = false;
                }
                return true;
            }
            let k = n as f32;
            for (slot, (ramp, last)) in self.ramps.iter_mut().zip(&mut self.last).enumerate() {
                let (l, r) = self.gains[slot];
                let (dl, dr) = ((l - last.0) / k, (r - last.1) / k);
                let live = l != 0.0 || r != 0.0 || last.0 != 0.0 || last.1 != 0.0;
                *ramp = (last.0 + dl, dl, last.1 + dr, dr, 0, live);
                *last = (l, r);
            }
            true
        }

        fn piece_len(&self, pos: u64) -> usize {
            match &self.schedule {
                Some(s) if s.is_active() => s.piece(pos) as usize,
                _ => usize::MAX,
            }
        }

        fn set_piece(&mut self, f0: usize, k: usize, pos: u64) {
            let Some(s) = self.schedule.as_ref().filter(|s| s.is_active()) else {
                return;
            };
            let end = (k - 1) as f32;
            for (slot, (ramp, last)) in self.ramps.iter_mut().zip(&mut self.last).enumerate() {
                let (l, r, dl, dr) = s.at(slot, pos);
                let (l1, r1) = (l + dl * end, r + dr * end);
                *ramp = if self.smooth {
                    let kf = k as f32;
                    let (sl, sr) = ((l1 - last.0) / kf, (r1 - last.1) / kf);
                    (last.0 + sl, sl, last.1 + sr, sr, f0, true)
                } else {
                    (l, dl, r, dr, f0, true)
                };
                ramp.5 = ramp.0 != 0.0 || ramp.2 != 0.0 || l1 != 0.0 || r1 != 0.0;
                *last = (l1, r1);
            }
            self.smooth = false;
            self.pieces = true;
        }

        fn add(&mut self, slot: usize, f: usize, s: f32) {
            let r = self.ramps[slot];
            if !r.5 {
                return;
            }
            let x = f.saturating_sub(r.4) as f32;
            self.buf[2 * f] += s * (r.0 + r.1 * x);
            self.buf[2 * f + 1] += s * (r.2 + r.3 * x);
        }
    }

    /// Often silent, else between −0.6 and 1.2.
    fn gain(v: u32) -> f32 {
        if v < 300 {
            0.0
        } else {
            v as f32 / 700.3 - 1.0
        }
    }

    #[test]
    fn every_bit_equals_0_8_whatever_happens() {
        const SLOTS: usize = 7;
        let mut x = 0x9E37_79B9u32;
        let mut rnd = move |n: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 4) % n
        };
        let (mut tap, mut src, on, dropped) = pair(SLOTS, 24_000);
        let gains = tap.gains();
        let mut old = Tap08 {
            gains: vec![(0.0, 0.0); SLOTS],
            last: vec![(0.0, 0.0); SLOTS],
            ramps: vec![Default::default(); SLOTS],
            ..Tap08::default()
        };
        let (mut enabled, mut pos) = (false, 0u64);
        let (mut scheduled, mut plain) = (0, 0);
        for _ in 0..3000 {
            if rnd(20) == 0 {
                enabled = !enabled;
                on.store(enabled, Ordering::Relaxed);
            }
            if rnd(4) == 0 {
                let s = rnd(SLOTS as u32) as usize;
                let (l, r) = (gain(rnd(1500)), gain(rnd(1500)));
                gains.set(s, l, r);
                old.gains[s] = (l, r);
            }
            if enabled && rnd(15) == 0 {
                let p = pos + u64::from(rnd(900));
                let mut list = || -> SlotGains {
                    (0..SLOTS)
                        .map(|s| (s, gain(rnd(1500)), gain(rnd(1500))))
                        .collect()
                };
                let base = list();
                let sections = [(p, list()), (p + 333, list()), (p + 5000, list())];
                let none = rnd(3) == 0;
                let new = || {
                    if none {
                        Schedule::default()
                    } else {
                        *Schedule::build(&base, &sections, SLOTS, 480)
                    }
                };
                gains.set_schedule(new());
                old.new = Some(new());
            }
            let n = 1 + rnd(TAP_FRAMES as u32) as usize;
            // What plays: all of the step or its start, with jumps.
            let stop = if rnd(6) == 0 {
                rnd(n as u32) as usize
            } else {
                n
            };
            let mut runs = Vec::new();
            let mut f = 0;
            while f < stop {
                let k = (1 + rnd(600) as usize).min(stop - f);
                runs.push((f, k, pos));
                f += k;
                pos += k as u64;
                if rnd(5) == 0 {
                    pos = u64::from(rnd(20_000));
                }
            }
            let raw: Vec<f32> = (0..stop * SLOTS)
                .map(|_| rnd(1 << 20) as f32 / 600_000.7 - 0.8)
                .collect();
            let was = old.begin(n, enabled);
            assert_eq!(tap.begin(n), was);
            if !was {
                continue;
            }
            for &(f0, len, start) in &runs {
                tap.run(f0, len, start);
                let mut i = 0;
                while i < len {
                    let p = start + i as u64;
                    let k = old.piece_len(p).min(len - i);
                    old.set_piece(f0 + i, k, p);
                    for s in 0..SLOTS {
                        for f in f0 + i..f0 + i + k {
                            old.add(s, f, raw[f * SLOTS + s]);
                        }
                    }
                    i += k;
                }
            }
            tap.samples()[..raw.len()].copy_from_slice(&raw);
            tap.end();
            if old.schedule.as_ref().is_some_and(Schedule::is_active) {
                scheduled += 1;
            } else {
                plain += 1;
            }
            let got = src.drain_for_test();
            assert_eq!(got.len(), old.buf.len());
            assert!(
                got.iter()
                    .zip(&old.buf)
                    .all(|(a, b)| a.to_bits() == (b + 0.0).to_bits()),
                "differs from 0.8"
            );
        }
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        assert!(scheduled > 200 && plain > 200, "{scheduled} {plain}");
    }
}
