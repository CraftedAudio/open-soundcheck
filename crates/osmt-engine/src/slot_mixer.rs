// SPDX-License-Identifier: GPL-3.0-or-later

//! Raw track samples to the stereo mix (FR-39, FR-40, FR-48), for the
//! stereo mix's thread and for bounces alike.
//!
//! A [`SlotMixer`] takes a batch of raw samples, interleaved by slot. It
//! runs the channel strips on it ([`run_strips`](SlotMixer::run_strips)) and
//! then mixes it step by step: every slot, or its strip's output, times its
//! left and right gain, from atomics ramped over the step or from a
//! [`Schedule`] by timeline position.
//!
//! **Alignment.** S-Channel gives its samples a fixed number of frames
//! late. While any track uses it, the sum of the other tracks is delayed by
//! as much, and an S-Channel track's gains wait as long as its samples, so
//! a section switch falls on the same sample of every track. The sum adds
//! the tracks without latency first, then the late ones, each in slot
//! order. Without strips the arithmetic is 0.8's, sample for sample.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use osmt_core::{Strip, StripKind};

use crate::section_mix::Schedule;
use crate::strip::StripProcessor;
use crate::strip_run::{StripMeters, StripPool, Work};

/// Crossfade of the other tracks when the first S-Channel comes or the
/// last one goes.
const DELAY_FADE_SECONDS: f64 = 0.01;

// --------------------------------------------------------------- gains

/// A left and right gain (f32 bits).
#[derive(Debug, Default)]
pub(crate) struct GainPair(AtomicU32, AtomicU32);

impl GainPair {
    fn set(&self, l: f32, r: f32) {
        self.0.store(l.to_bits(), Ordering::Relaxed);
        self.1.store(r.to_bits(), Ordering::Relaxed);
    }

    fn get(&self) -> (f32, f32) {
        (
            f32::from_bits(self.0.load(Ordering::Relaxed)),
            f32::from_bits(self.1.load(Ordering::Relaxed)),
        )
    }
}

/// A strip to run, as the control side asks for it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WantedStrip<'a> {
    pub(crate) track_id: u32,
    pub(crate) slot: usize,
    /// The track's own gains where several tracks can share a slot (the
    /// live inputs); the slot itself then keeps playing with its gains for
    /// the tracks without a strip. `None`: the strip takes the slot's place.
    pub(crate) gains: Option<(f32, f32)>,
    pub(crate) strip: &'a Strip,
}

#[derive(Debug, Clone)]
struct StripLine {
    track_id: u32,
    slot: usize,
    gains: Option<Arc<GainPair>>,
    strip: Strip,
    meters: Arc<StripMeters>,
}

/// Left and right gains per slot, the section schedule and the strips, set
/// by the control side and read by the mix thread.
#[derive(Debug)]
pub(crate) struct TapGains {
    slots: Box<[GainPair]>,
    /// The newest schedule, and how many were set.
    schedule: Mutex<Arc<Schedule>>,
    schedule_version: AtomicU64,
    strips: Mutex<Vec<StripLine>>,
    strips_version: AtomicU64,
}

impl TapGains {
    pub(crate) fn new(slots: usize) -> Self {
        TapGains {
            slots: (0..slots).map(|_| GainPair::default()).collect(),
            schedule: Mutex::default(),
            schedule_version: AtomicU64::new(0),
            strips: Mutex::default(),
            strips_version: AtomicU64::new(0),
        }
    }

    /// Number of slots.
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    /// Sets a slot's gains (ignored past the last slot).
    pub(crate) fn set(&self, slot: usize, l: f32, r: f32) {
        if let Some(g) = self.slots.get(slot) {
            g.set(l, r);
        }
    }

    /// Sets the section-mix schedule (FR-40), replacing the last one; an
    /// empty one goes back to the gains of [`set`](Self::set).
    pub(crate) fn set_schedule(&self, s: Schedule) {
        *self.schedule.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(s);
        self.schedule_version.fetch_add(1, Ordering::Release);
    }

    /// Sets the strips to run (FR-48), replacing the last set. Cheap when
    /// nothing changed, so it can be called on every tick.
    pub(crate) fn set_strips(&self, wanted: &[WantedStrip]) {
        let mut lines = self.strips.lock().unwrap_or_else(PoisonError::into_inner);
        let same = lines.len() == wanted.len()
            && lines.iter().zip(wanted).all(|(l, w)| {
                l.track_id == w.track_id
                    && l.slot == w.slot
                    && l.gains.is_some() == w.gains.is_some()
                    && l.strip == *w.strip
            });
        if !same {
            let new = wanted
                .iter()
                .filter(|w| w.slot < self.slots.len())
                .map(|w| {
                    let old = lines.iter().find(|l| l.track_id == w.track_id);
                    StripLine {
                        track_id: w.track_id,
                        slot: w.slot,
                        gains: w.gains.map(|_| {
                            old.and_then(|l| l.gains.clone())
                                .unwrap_or_else(Arc::default)
                        }),
                        strip: w.strip.clone(),
                        meters: old.map_or_else(Arc::default, |l| l.meters.clone()),
                    }
                })
                .collect();
            *lines = new;
        }
        for l in lines.iter() {
            let own = wanted.iter().find(|w| w.track_id == l.track_id);
            if let (Some(g), Some((left, right))) = (&l.gains, own.and_then(|w| w.gains)) {
                g.set(left, right);
            }
        }
        if !same {
            self.strips_version.fetch_add(1, Ordering::Release);
        }
    }

    /// The meters of a track's running strip.
    pub(crate) fn strip_meters(&self, track_id: u32) -> Option<Arc<StripMeters>> {
        let lines = self.strips.lock().unwrap_or_else(PoisonError::into_inner);
        let l = lines.iter().find(|l| l.track_id == track_id)?;
        Some(l.meters.clone())
    }
}

// --------------------------------------------------------------- mixer

/// Frames `f0..f0 + k` of a step played timeline positions `pos..pos + k`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Run {
    pub(crate) f0: u32,
    pub(crate) k: u32,
    pub(crate) pos: u64,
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

impl Ramp {
    /// From `last` to `(l, r)` over `n` frames; `last` follows.
    fn to((l, r): (f32, f32), last: &mut (f32, f32), n: usize) -> Self {
        let k = n as f32;
        let (dl, dr) = ((l - last.0) / k, (r - last.1) / k);
        let ramp = Ramp {
            l: last.0 + dl,
            dl,
            r: last.1 + dr,
            dr,
            live: l != 0.0 || r != 0.0 || last.0 != 0.0 || last.1 != 0.0,
        };
        *last = (l, r);
        ramp
    }

    #[inline]
    fn at(&self, x: usize) -> [f32; 2] {
        let x = x as f32;
        [self.l + self.dl * x, self.r + self.dr * x]
    }

    /// Adds `samples` times the gains to `out` (stereo).
    #[inline]
    fn add<'a>(&self, samples: impl Iterator<Item = &'a f32>, out: &mut [f32]) {
        let frames = out.as_chunks_mut::<2>().0.iter_mut();
        for (x, (o, &s)) in frames.zip(samples).enumerate() {
            let g = self.at(x);
            o[0] += s * g[0];
            o[1] += s * g[1];
        }
    }
}

/// A running strip's place in the mix.
struct Line {
    track_id: u32,
    kind: StripKind,
    slot: usize,
    /// Its own gains and the last ones used; `None`: the slot's.
    own: Option<(Arc<GainPair>, (f32, f32))>,
    strip: Strip,
    latency: usize,
    /// With latency: this step's gains, and the ones still waiting for
    /// their samples.
    gains: Vec<[f32; 2]>,
    late: VecDeque<[f32; 2]>,
    /// Switched off: it fades out, and what it still holds plays.
    gone: Option<Tail>,
}

#[derive(Debug, Clone, Copy)]
struct Tail {
    left: usize,
    faded: bool,
}

/// Raw slots × strips × gains → stereo.
pub(crate) struct SlotMixer {
    rate: u32,
    slots: usize,
    gains: Arc<TapGains>,
    schedule: Arc<Schedule>,
    schedule_version: u64,
    strips_version: u64,
    last: Vec<(f32, f32)>,
    ramps: Vec<Ramp>,
    /// The next piece ramps from the last gains (a new schedule while
    /// playing, or fading in after a pause).
    smooth: bool,
    /// The schedule was used in this step.
    pieces: bool,
    lines: Vec<Line>,
    /// The strips themselves, one per line.
    works: Vec<Option<Work>>,
    /// The line that takes a slot's place.
    on_slot: Vec<Option<usize>>,
    delay: Delay,
    /// Stereo frames of the current step.
    out: Vec<f32>,
}

impl SlotMixer {
    pub(crate) fn new(gains: Arc<TapGains>, rate: u32) -> Self {
        let slots = gains.len();
        SlotMixer {
            rate,
            slots,
            gains,
            schedule: Arc::default(),
            schedule_version: 0,
            strips_version: 0,
            last: vec![(0.0, 0.0); slots],
            ramps: vec![Ramp::default(); slots],
            smooth: false,
            pieces: false,
            lines: Vec::new(),
            works: Vec::new(),
            on_slot: vec![None; slots],
            delay: Delay::new(rate),
            out: Vec::new(),
        }
    }

    pub(crate) fn slots(&self) -> usize {
        self.slots
    }

    /// Takes the newest strip settings and returns how many frames late
    /// its strips are. Call it between batches.
    pub(crate) fn prepare(&mut self) -> usize {
        let v = self.gains.strips_version.load(Ordering::Acquire);
        if v != self.strips_version {
            self.strips_version = v;
            let wanted = self.gains.strips.lock();
            let wanted = wanted.unwrap_or_else(PoisonError::into_inner).clone();
            self.change_strips(wanted);
        }
        self.lines.iter().map(|l| l.latency).max().unwrap_or(0)
    }

    /// Whether any strip runs.
    pub(crate) fn has_strips(&self) -> bool {
        !self.lines.is_empty()
    }

    /// Delays the tracks without latency by `frames`, to match the latest
    /// strip of the whole mix.
    pub(crate) fn set_latency(&mut self, frames: usize) {
        self.delay.set(frames);
    }

    fn change_strips(&mut self, wanted: Vec<StripLine>) {
        let mut old: Vec<(Line, Option<Work>)> = std::mem::take(&mut self.lines)
            .into_iter()
            .zip(std::mem::take(&mut self.works))
            .collect();
        for w in wanted {
            // A running strip of the same type goes on with new settings.
            let same = old.iter().position(|(l, _)| {
                l.gone.is_none()
                    && l.track_id == w.track_id
                    && l.kind == w.strip.kind()
                    && l.slot == w.slot
                    && l.own.is_some() == w.gains.is_some()
            });
            let (line, work) = match same.map(|i| old.remove(i)) {
                Some((mut line, mut work)) => {
                    if line.strip != w.strip {
                        if let Some(work) = &mut work {
                            work.strip.set(&w.strip);
                        }
                        line.strip = w.strip;
                    }
                    (line, work)
                }
                None => {
                    let strip = StripProcessor::new(&w.strip, self.rate);
                    let latency = strip.latency();
                    let line = Line {
                        track_id: w.track_id,
                        kind: w.strip.kind(),
                        slot: w.slot,
                        own: w.gains.map(|g| (g, (0.0, 0.0))),
                        strip: w.strip,
                        latency,
                        gains: Vec::new(),
                        late: vec![[0.0; 2]; latency].into(),
                        gone: None,
                    };
                    let work = Work {
                        strip,
                        slot: w.slot,
                        meters: w.meters,
                        out: Vec::new(),
                    };
                    (line, Some(work))
                }
            };
            self.lines.push(line);
            self.works.push(work);
        }
        // What is left was switched off. A strip with latency plays out
        // what it holds, one with its own gains fades; one that only stood
        // in for its slot gives it back at once.
        for (mut line, work) in old {
            if line.gone.is_none() {
                line.gone = Some(Tail {
                    left: line.latency,
                    faded: line.own.is_none(),
                });
            }
            if line.gone.is_some_and(|t| t.left > 0 || !t.faded) {
                self.lines.push(line);
                self.works.push(work);
            }
        }
        self.place_lines();
    }

    fn place_lines(&mut self) {
        self.on_slot.fill(None);
        for (i, l) in self.lines.iter().enumerate() {
            if l.gone.is_none() && l.own.is_none() {
                self.on_slot[l.slot] = Some(i);
            }
        }
    }

    /// Forgets the sound so far: the next batch starts from silence, with
    /// the strips as new and the delay in place.
    pub(crate) fn reset(&mut self) {
        let kept = self.lines.iter().map(|l| l.gone.is_none());
        let kept: Vec<bool> = kept.collect();
        let mut k = kept.iter();
        self.lines.retain(|_| *k.next().unwrap_or(&false));
        let mut k = kept.iter();
        self.works.retain(|_| *k.next().unwrap_or(&false));
        self.place_lines();
        for l in &mut self.lines {
            l.late.iter_mut().for_each(|g| *g = [0.0; 2]);
            if let Some((_, last)) = &mut l.own {
                *last = (0.0, 0.0);
            }
        }
        for w in self.works.iter_mut().flatten() {
            w.strip.reset();
        }
        self.last.fill((0.0, 0.0));
        self.delay.reset();
    }

    /// [`reset`](Self::reset), and fade in (the stereo mix was off).
    pub(crate) fn restart(&mut self) {
        self.reset();
        self.smooth = true;
    }

    /// Runs the strips on a batch of `frames` frames of `raw`, which the
    /// next calls of [`step`](Self::step) mix.
    pub(crate) fn run_strips(&mut self, raw: &Arc<Vec<f32>>, frames: usize, pool: &mut StripPool) {
        if !self.works.is_empty() {
            pool.run(raw, self.slots, frames, &mut self.works);
        }
    }

    /// Mixes the next step: frames `base..base + n` of the batch. `runs` are
    /// the timeline positions it played; with a schedule only they sound.
    pub(crate) fn step(
        &mut self,
        raw: &[f32],
        base: usize,
        n: usize,
        runs: impl Iterator<Item = Run>,
    ) -> &[f32] {
        self.begin(n);
        if self.schedule.is_active() {
            for r in runs {
                self.run(r, raw, base);
            }
        } else {
            self.add(raw, base, 0, n);
        }
        self.add_own(base, n);
        self.delay.process(&mut self.out);
        self.add_late(base);
        self.drop_gone(n);
        &self.out
    }

    /// Takes the newest schedule; true if it changed.
    fn update_schedule(&mut self) -> bool {
        let v = self.gains.schedule_version.load(Ordering::Acquire);
        if v == self.schedule_version {
            return false;
        }
        self.schedule_version = v;
        let s = self.gains.schedule.lock();
        self.schedule = s.unwrap_or_else(PoisonError::into_inner).clone();
        true
    }

    /// Starts a step of `n` frames. Without a schedule the gains ramp from
    /// the last step's over these frames.
    fn begin(&mut self, n: usize) {
        self.out.clear();
        self.out.resize(2 * n, 0.0);
        for l in self.lines.iter_mut().filter(|l| l.latency > 0) {
            l.gains.clear();
            l.gains.resize(n, [0.0; 2]);
        }
        let sounded = std::mem::replace(&mut self.pieces, false);
        // A new schedule while playing is ramped to; one set while nothing
        // played starts exactly.
        if self.update_schedule() && sounded {
            self.smooth = true;
        }
        if self.schedule.is_active() {
            // Gains are set per piece by `run`.
            return;
        }
        for (slot, (ramp, last)) in self.ramps.iter_mut().zip(&mut self.last).enumerate() {
            *ramp = Ramp::to(self.gains.slots[slot].get(), last, n);
        }
    }

    /// Mixes a run with the schedule's gains, switching at each section's
    /// exact position.
    fn run(&mut self, run: Run, raw: &[f32], base: usize) {
        let (mut f0, mut left, mut pos) = (run.f0 as usize, run.k as usize, run.pos);
        while left > 0 {
            let piece = usize::try_from(self.schedule.piece(pos)).unwrap_or(usize::MAX);
            let k = left.min(piece);
            self.set_piece(k, pos);
            self.add(raw, base, f0, k);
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

    /// Adds frames `f0..f0 + k` of every live slot, in slot order: raw, or
    /// as its strip gives it. Late ones only note their gains.
    fn add(&mut self, raw: &[f32], base: usize, f0: usize, k: usize) {
        let out = &mut self.out[2 * f0..2 * (f0 + k)];
        for (slot, g) in self.ramps.iter().enumerate().filter(|(_, g)| g.live) {
            match self.on_slot[slot] {
                None => {
                    let from = (base + f0) * self.slots + slot;
                    g.add(raw[from..].iter().step_by(self.slots), out);
                }
                Some(i) if self.lines[i].latency == 0 => {
                    if let Some(w) = &self.works[i] {
                        g.add(w.out[base + f0..].iter(), out);
                    }
                }
                Some(i) => {
                    let to = &mut self.lines[i].gains[f0..f0 + k];
                    for (x, to) in to.iter_mut().enumerate() {
                        *to = g.at(x);
                    }
                }
            }
        }
    }

    /// Adds the strips with gains of their own.
    fn add_own(&mut self, base: usize, n: usize) {
        for (l, w) in self.lines.iter_mut().zip(&self.works) {
            let Some((gains, last)) = &mut l.own else {
                continue;
            };
            let target = if l.gone.is_some() {
                (0.0, 0.0)
            } else {
                gains.get()
            };
            let g = Ramp::to(target, last, n);
            if !g.live {
                continue;
            }
            if l.latency > 0 {
                for (x, to) in l.gains.iter_mut().enumerate() {
                    *to = g.at(x);
                }
            } else if let Some(w) = w {
                g.add(w.out[base..].iter(), &mut self.out);
            }
        }
    }

    /// Adds the late strips: each sample with the gain it had when it went
    /// in.
    fn add_late(&mut self, base: usize) {
        for (l, w) in self.lines.iter_mut().zip(&self.works) {
            let Some(w) = w.as_ref().filter(|_| l.latency > 0) else {
                continue;
            };
            let frames = self.out.as_chunks_mut::<2>().0.iter_mut();
            for ((o, &new), &s) in frames.zip(&l.gains).zip(&w.out[base..]) {
                l.late.push_back(new);
                // Holds `latency` gains, so there always is one.
                if let Some(g) = l.late.pop_front() {
                    o[0] += s * g[0];
                    o[1] += s * g[1];
                }
            }
        }
    }

    /// Forgets strips switched off once they have played out.
    fn drop_gone(&mut self, n: usize) {
        let mut done = false;
        for t in self.lines.iter_mut().filter_map(|l| l.gone.as_mut()) {
            if t.faded {
                t.left = t.left.saturating_sub(n);
            }
            t.faded = true;
            done |= t.left == 0;
        }
        if !done {
            return;
        }
        let mut i = 0;
        while i < self.lines.len() {
            if self.lines[i].gone.is_some_and(|t| t.left == 0) {
                self.lines.remove(i);
                self.works.remove(i);
            } else {
                i += 1;
            }
        }
        self.place_lines();
    }
}

// --------------------------------------------------------------- delay

/// The delay of the tracks without latency. It keeps what went through, so
/// changing its length crossfades between two places in the same sound.
struct Delay {
    past: Vec<[f32; 2]>,
    pos: usize,
    from: usize,
    to: usize,
    /// Frames of the crossfade done.
    faded: usize,
    fade: usize,
    /// Nothing went through yet: a new length starts at once.
    fresh: bool,
}

impl Delay {
    fn new(rate: u32) -> Self {
        Delay {
            past: vec![[0.0; 2]; 1024],
            pos: 0,
            from: 0,
            to: 0,
            faded: 0,
            fade: ((DELAY_FADE_SECONDS * f64::from(rate)) as usize).max(1),
            fresh: true,
        }
    }

    fn set(&mut self, frames: usize) {
        if frames == self.to {
            return;
        }
        if frames >= self.past.len() {
            // Longer than any strip is late; what went through is lost.
            self.past = vec![[0.0; 2]; frames + 1];
            self.pos = 0;
        }
        self.from = if self.fresh { frames } else { self.to };
        self.to = frames;
        self.faded = 0;
    }

    fn reset(&mut self) {
        self.past.fill([0.0; 2]);
        self.from = self.to;
        self.fresh = true;
    }

    fn process(&mut self, frames: &mut [f32]) {
        self.fresh = false;
        let len = self.past.len();
        for o in frames.as_chunks_mut::<2>().0 {
            self.past[self.pos] = *o;
            if self.from != self.to {
                let a = self.past[(self.pos + len - self.from) % len];
                let b = self.past[(self.pos + len - self.to) % len];
                self.faded += 1;
                let x = self.faded as f32 / self.fade as f32;
                *o = [a[0] + (b[0] - a[0]) * x, a[1] + (b[1] - a[1]) * x];
                if self.faded >= self.fade {
                    self.from = self.to;
                }
            } else if self.to > 0 {
                *o = self.past[(self.pos + len - self.to) % len];
            }
            self.pos = (self.pos + 1) % len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmt_core::strip_presets::factory_presets;

    const RATE: u32 = 48_000;
    const LATE: usize = 111;

    fn preset(kind: StripKind, i: usize) -> Strip {
        factory_presets(kind)[i].strip.clone()
    }

    fn noise(seed: u32, len: usize) -> Vec<f32> {
        let mut x = seed.wrapping_mul(2_654_435_761) | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x >> 9) as f32 / (1u32 << 23) as f32 - 0.5
            })
            .collect()
    }

    fn interleave(tracks: &[Vec<f32>]) -> Arc<Vec<f32>> {
        let len = tracks[0].len();
        Arc::new(
            (0..len)
                .flat_map(|f| tracks.iter().map(move |t| t[f]))
                .collect(),
        )
    }

    /// A strip run offline on its track.
    fn offline(strip: &Strip, x: &[f32]) -> Vec<f32> {
        let mut p = StripProcessor::new(strip, RATE);
        x.iter().map(|&v| p.process(v)).collect()
    }

    /// Mixes `raw` in batches of `batch` frames, each in steps of `step`.
    fn mix(m: &mut SlotMixer, raw: &[f32], batch: usize, step: usize) -> Vec<f32> {
        let slots = m.slots();
        let mut pool = StripPool::new(3);
        let mut out = Vec::new();
        let mut at = 0u64;
        for part in raw.chunks(batch * slots) {
            let part = Arc::new(part.to_vec());
            let frames = part.len() / slots;
            let late = m.prepare();
            m.set_latency(late);
            m.run_strips(&part, frames, &mut pool);
            let mut base = 0;
            while base < frames {
                let n = step.min(frames - base);
                let run = Run {
                    f0: 0,
                    k: n as u32,
                    pos: at,
                };
                out.extend(m.step(&part, base, n, std::iter::once(run)));
                base += n;
                at += n as u64;
            }
        }
        out
    }

    #[test]
    fn the_mix_is_each_strip_offline_then_summed_sample_exact() {
        // Off, Light, S-Channel, S-Channel, Off; a section switch at 10 000
        // and steps that do not divide it: the switch falls on the same
        // sample of every track's source.
        let tracks: Vec<Vec<f32>> = (1..=5).map(|s| noise(s, 24_000)).collect();
        let strips = [
            None,
            Some(preset(StripKind::Light, 5)),
            Some(preset(StripKind::SChannel, 0)),
            Some(preset(StripKind::SChannel, 4)),
            None,
        ];
        let gains = Arc::new(TapGains::new(5));
        let base: Vec<_> = (0..5).map(|s| (s, 0.25 + 0.125 * s as f32, 0.5)).collect();
        let next: Vec<_> = (0..5).map(|s| (s, 0.75, 0.125 * s as f32)).collect();
        // A ramp of one frame: from the switch on, the new gains exactly.
        gains.set_schedule(*Schedule::build(&base, &[(10_000, next.clone())], 5, 1));
        let wanted: Vec<WantedStrip> = strips
            .iter()
            .enumerate()
            .filter_map(|(slot, s)| {
                Some(WantedStrip {
                    track_id: slot as u32 + 1,
                    slot,
                    gains: None,
                    strip: s.as_ref()?,
                })
            })
            .collect();
        gains.set_strips(&wanted);
        let wet: Vec<Vec<f32>> = tracks
            .iter()
            .zip(&strips)
            .map(|(t, s)| s.as_ref().map_or_else(|| t.clone(), |s| offline(s, t)))
            .collect();
        let gain = |slot: usize, f: usize| {
            let (_, l, r) = if f < 10_000 { base[slot] } else { next[slot] };
            (l, r)
        };
        let mut want = vec![0.0f32; 48_000];
        for (f, o) in want.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let Some(src) = f.checked_sub(LATE) else {
                continue;
            };
            for slot in [0, 1, 4] {
                let (l, r) = gain(slot, src);
                o[0] += wet[slot][src] * l;
                o[1] += wet[slot][src] * r;
            }
            for slot in [2, 3] {
                let (l, r) = gain(slot, src);
                o[0] += wet[slot][f] * l;
                o[1] += wet[slot][f] * r;
            }
        }
        let raw = interleave(&tracks);
        for (batch, step) in [(1000, 333), (8192, 8192), (64, 64), (2048, 1024)] {
            let mut m = SlotMixer::new(gains.clone(), RATE);
            let got = mix(&mut m, &raw, batch, step);
            assert_eq!(got.len(), want.len());
            for (i, (g, w)) in got.iter().zip(&want).enumerate() {
                assert!(g == w, "{batch}/{step}: sample {i}: {g} vs {w}");
            }
        }
        // Meters of the strips that ran.
        assert!(gains.strip_meters(2).unwrap().take().output > 0.0);
        assert!(gains.strip_meters(1).is_none());
    }

    #[test]
    fn tracks_on_one_input_have_strips_and_gains_of_their_own() {
        // Input 1 feeds a track without a strip (0.5 left), one with Light
        // (right) and one with S-Channel (left).
        let x = noise(7, 6000);
        let (light, s) = (preset(StripKind::Light, 0), preset(StripKind::SChannel, 1));
        let gains = Arc::new(TapGains::new(1));
        let want = |l: f32| {
            [
                WantedStrip {
                    track_id: 2,
                    slot: 0,
                    gains: Some((0.0, l)),
                    strip: &light,
                },
                WantedStrip {
                    track_id: 3,
                    slot: 0,
                    gains: Some((0.25, 0.0)),
                    strip: &s,
                },
            ]
        };
        gains.set(0, 0.5, 0.0);
        gains.set_strips(&want(0.1));
        // Gains alone change nothing about the strips.
        let v = gains.strips_version.load(Ordering::Relaxed);
        gains.set_strips(&want(1.0));
        assert_eq!(gains.strips_version.load(Ordering::Relaxed), v);
        let mut m = SlotMixer::new(gains, RATE);
        let got = mix(&mut m, &x, 500, 500);
        let (a, b) = (offline(&light, &x), offline(&s, &x));
        // After the fade in of the first step.
        for f in 500 + LATE..6000 {
            let want = [x[f - LATE] * 0.5 + b[f] * 0.25, a[f - LATE]];
            assert_eq!(got[2 * f..2 * f + 2], want, "frame {f}");
        }
    }

    #[test]
    fn switching_strips_keeps_the_other_tracks_and_leaves_nothing_behind() {
        // Track 1 is a steady 0.5 without a strip; track 2's strip comes
        // and goes with no sound of its own.
        let raw: Vec<f32> = (0..4000).flat_map(|_| [0.5, 0.0]).collect();
        let gains = Arc::new(TapGains::new(2));
        gains.set(0, 1.0, 1.0);
        gains.set(1, 1.0, 1.0);
        let mut m = SlotMixer::new(gains.clone(), RATE);
        let s = Strip::new(StripKind::SChannel);
        let light = Strip::new(StripKind::Light);
        mix(&mut m, &raw, 500, 250);
        let mut on = |strip: Option<&Strip>| {
            let wanted: Vec<_> = strip
                .map(|strip| WantedStrip {
                    track_id: 2,
                    slot: 1,
                    gains: None,
                    strip,
                })
                .into_iter()
                .collect();
            gains.set_strips(&wanted);
            let out = mix(&mut m, &raw, 500, 250);
            assert!(out.iter().all(|v| (v - 0.5).abs() < 1e-6));
            (m.prepare(), m.lines.len())
        };
        assert_eq!(on(Some(&s)), (LATE, 1));
        assert_eq!(on(Some(&light)), (0, 1), "the S-Channel played out");
        assert_eq!(on(Some(&s)), (LATE, 1));
        assert_eq!(on(None), (0, 0));
    }

    #[test]
    fn a_restart_forgets_the_strips_sound() {
        let x = noise(3, 3000);
        let s = preset(StripKind::SChannel, 0);
        let gains = Arc::new(TapGains::new(1));
        gains.set(0, 1.0, 1.0);
        gains.set_strips(&[WantedStrip {
            track_id: 1,
            slot: 0,
            gains: None,
            strip: &s,
        }]);
        let mut m = SlotMixer::new(gains, RATE);
        let first = mix(&mut m, &x, 300, 300);
        m.restart();
        assert!(mix(&mut m, &x, 300, 300) == first);
    }
}
