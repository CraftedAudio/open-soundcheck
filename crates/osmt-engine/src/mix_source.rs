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
//! takes the steps one by one and turns them into stereo frames: every slot
//! times its left and right gain, from atomics ramped over the step or, in
//! playback with section mixes, from a [`Schedule`] by timeline position.
//! The arithmetic is 0.8's, sample for sample.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::section_mix::Schedule;

/// Frames a tap copies per step (the callbacks' mixing block).
pub(crate) const TAP_FRAMES: usize = 1024;
/// The message ring holds the audio ring's length in steps this short, with
/// one run each.
const SHORT_STEP: usize = 16;

// --------------------------------------------------------------- gains

/// Left and right gains per tap slot (f32 bits) and the section schedule,
/// set by the control side and read by the mix thread.
#[derive(Debug)]
pub(crate) struct TapGains {
    l: Box<[AtomicU32]>,
    r: Box<[AtomicU32]>,
    /// The newest schedule, and how many were set.
    schedule: Mutex<Arc<Schedule>>,
    version: AtomicU64,
}

impl TapGains {
    fn new(slots: usize) -> Self {
        TapGains {
            l: (0..slots).map(|_| AtomicU32::new(0)).collect(),
            r: (0..slots).map(|_| AtomicU32::new(0)).collect(),
            schedule: Mutex::default(),
            version: AtomicU64::new(0),
        }
    }

    /// Number of slots.
    pub(crate) fn len(&self) -> usize {
        self.l.len()
    }

    /// Sets a slot's gains (ignored past the last slot).
    pub(crate) fn set(&self, slot: usize, l: f32, r: f32) {
        if let (Some(a), Some(b)) = (self.l.get(slot), self.r.get(slot)) {
            a.store(l.to_bits(), Ordering::Relaxed);
            b.store(r.to_bits(), Ordering::Relaxed);
        }
    }

    fn get(&self, slot: usize) -> (f32, f32) {
        (
            f32::from_bits(self.l[slot].load(Ordering::Relaxed)),
            f32::from_bits(self.r[slot].load(Ordering::Relaxed)),
        )
    }

    /// Sets the section-mix schedule (FR-40), replacing the last one; an
    /// empty one goes back to the gains of [`set`](Self::set).
    pub(crate) fn set_schedule(&self, s: Schedule) {
        *self.schedule.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(s);
        self.version.fetch_add(1, Ordering::Release);
    }
}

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

/// Frames `f0..f0 + k` of a step played timeline positions `pos..pos + k`.
#[derive(Debug, Clone, Copy, Default)]
struct Run {
    f0: u32,
    k: u32,
    pos: u64,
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

/// A tap of `slots` sources whose rings hold `frames` frames, and the mix
/// thread's end of it. The tap copies only while `enabled`, and adds the
/// frames it drops to `dropped`.
pub(crate) fn tap(
    slots: usize,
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
        raw: vec![0.0; slots * TAP_FRAMES],
        mixed: VecDeque::new(),
        mixer: SlotMixer {
            slots,
            schedule: Arc::default(),
            version: 0,
            gains,
            last: vec![(0.0, 0.0); slots],
            ramps: vec![Ramp::default(); slots],
            smooth: false,
            pieces: false,
            out: vec![0.0; 2 * TAP_FRAMES],
        },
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
    raw: Vec<f32>,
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

    /// Takes the next `n` frames (fewer if fewer are available), giving
    /// each stereo sample in order to `put`.
    pub(crate) fn take(&mut self, n: usize, put: impl FnMut(f32)) {
        while self.mixed.len() < 2 * n && self.mix_step() {}
        let k = self.mixed.len().min(2 * n);
        self.mixed.drain(..k).for_each(put);
    }

    /// Mixes the next whole step; false if there is none.
    fn mix_step(&mut self) -> bool {
        let Some(step) = self.steps.pop_front() else {
            return false;
        };
        self.queued -= step.frames;
        let len = step.frames * self.mixer.slots;
        if let Ok(c) = self.audio.read_chunk(len) {
            let (a, b) = c.as_slices();
            self.raw[..a.len()].copy_from_slice(a);
            self.raw[a.len()..len].copy_from_slice(b);
            c.commit_all();
        } else {
            // Cannot happen: the audio is pushed before its step.
            self.raw[..len].fill(0.0);
        }
        self.mixer.begin(step.frames, step.restart);
        if self.mixer.scheduled() {
            for r in self.runs.iter().take(step.runs) {
                self.mixer.run(*r, &self.raw[..len]);
            }
        } else {
            self.mixer.add(0, step.frames, &self.raw[..len]);
        }
        self.runs.drain(..step.runs);
        self.mixed.extend(&self.mixer.out[..2 * step.frames]);
        true
    }
}

/// A slot's gains over part of a step: `l + dl × x` at its frame `x`.
#[derive(Debug, Clone, Copy, Default)]
struct Ramp {
    l: f32,
    dl: f32,
    r: f32,
    dr: f32,
    live: bool,
}

/// Raw slots × gains → stereo, a step at a time.
struct SlotMixer {
    slots: usize,
    gains: Arc<TapGains>,
    schedule: Arc<Schedule>,
    version: u64,
    last: Vec<(f32, f32)>,
    ramps: Vec<Ramp>,
    /// The next piece ramps from the last gains (a new schedule while
    /// playing, or fading in after a pause).
    smooth: bool,
    /// The schedule was used in this step.
    pieces: bool,
    /// Stereo frames of the current step.
    out: Vec<f32>,
}

impl SlotMixer {
    fn scheduled(&self) -> bool {
        self.schedule.is_active()
    }

    /// Takes the newest schedule; true if it changed.
    fn update(&mut self) -> bool {
        let v = self.gains.version.load(Ordering::Acquire);
        if v == self.version {
            return false;
        }
        self.version = v;
        let s = self.gains.schedule.lock();
        self.schedule = s.unwrap_or_else(PoisonError::into_inner).clone();
        true
    }

    /// Starts a step of `n` frames. Without a schedule the gains ramp from
    /// the last step's over these frames; after a pause they fade in from
    /// silence.
    fn begin(&mut self, n: usize, restart: bool) {
        if restart {
            self.last.fill((0.0, 0.0));
            self.smooth = true;
        }
        self.out[..2 * n].fill(0.0);
        let sounded = std::mem::replace(&mut self.pieces, false);
        // A new schedule while playing is ramped to; one set while nothing
        // played starts exactly.
        if self.update() && sounded {
            self.smooth = true;
        }
        if self.scheduled() {
            // Gains are set per piece by `run`.
            return;
        }
        let k = n as f32;
        for (slot, (ramp, last)) in self.ramps.iter_mut().zip(&mut self.last).enumerate() {
            let (l, r) = self.gains.get(slot);
            let (dl, dr) = ((l - last.0) / k, (r - last.1) / k);
            *ramp = Ramp {
                l: last.0 + dl,
                dl,
                r: last.1 + dr,
                dr,
                live: l != 0.0 || r != 0.0 || last.0 != 0.0 || last.1 != 0.0,
            };
            *last = (l, r);
        }
    }

    /// Mixes a run with the schedule's gains, switching at each section's
    /// exact position.
    fn run(&mut self, run: Run, raw: &[f32]) {
        let (mut f0, mut left, mut pos) = (run.f0 as usize, run.k as usize, run.pos);
        while left > 0 {
            let piece = usize::try_from(self.schedule.piece(pos)).unwrap_or(usize::MAX);
            let k = left.min(piece);
            self.set_piece(k, pos);
            self.add(f0, k, raw);
            f0 += k;
            left -= k;
            pos += k as u64;
        }
    }

    /// Sets the gains of `k` frames from timeline position `pos`.
    fn set_piece(&mut self, k: usize, pos: u64) {
        let end = (k - 1) as f32;
        for (slot, (ramp, last)) in self.ramps.iter_mut().zip(&mut self.last).enumerate() {
            let (l, r, dl, dr) = self.schedule.at(slot, pos);
            let (l1, r1) = (l + dl * end, r + dr * end);
            let (l, dl, r, dr) = if self.smooth {
                // From the last gains to where the schedule is at the end.
                let kf = k as f32;
                let (sl, sr) = ((l1 - last.0) / kf, (r1 - last.1) / kf);
                (last.0 + sl, sl, last.1 + sr, sr)
            } else {
                (l, dl, r, dr)
            };
            *ramp = Ramp {
                l,
                dl,
                r,
                dr,
                live: l != 0.0 || r != 0.0 || l1 != 0.0 || r1 != 0.0,
            };
            *last = (l1, r1);
        }
        self.smooth = false;
        self.pieces = true;
    }

    /// Adds frames `f0..f0 + k` of every live slot, in slot order.
    fn add(&mut self, f0: usize, k: usize, raw: &[f32]) {
        let raw = &raw[f0 * self.slots..(f0 + k) * self.slots];
        let out = &mut self.out[2 * f0..2 * (f0 + k)];
        for (slot, g) in self.ramps.iter().enumerate().filter(|(_, g)| g.live) {
            let samples = raw.iter().skip(slot).step_by(self.slots);
            for (x, (o, &s)) in out
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(samples)
                .enumerate()
            {
                let x = x as f32;
                o[0] += s * (g.l + g.dl * x);
                o[1] += s * (g.r + g.dr * x);
            }
        }
    }
}

#[cfg(test)]
impl MixSource {
    /// Everything sent so far, as stereo frames.
    pub(crate) fn drain_for_test(&mut self) -> Vec<f32> {
        let n = self.available();
        let mut v = Vec::with_capacity(2 * n);
        self.take(n, |s| v.push(s));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::section_mix::SlotGains;

    fn pair(slots: usize, frames: usize) -> (MixTap, MixSource, Arc<AtomicBool>, Arc<AtomicU64>) {
        let on = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let (t, s) = tap(slots, frames, on.clone(), dropped.clone());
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
            src.take(n, |s| got.push(s));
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
