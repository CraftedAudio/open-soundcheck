// SPDX-License-Identifier: GPL-3.0-or-later

//! The click on the play output (FR-30, NFR-01).
//!
//! Every sound is synthesized once into memory when the play output opens
//! (normal and accent, at the output rate). The audio callback only places
//! copies of them: beat `n` of the current grid at `anchor + round(n ×
//! period)` ([`osmt_core::click::beat_frame`]). Tempo changes reach the
//! callback through a lock-free queue, each with the output frame where it
//! takes effect (a song start marker: beat 1 on its sample) or "at the next
//! beat" (a tempo set by hand: the bar count goes on). A change whose frame
//! has already passed joins its grid where it is now; a beat that began at
//! most one sound's length ago sounds with the elapsed part skipped, like a
//! late segment start.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use osmt_core::click::{beat_frame, next_beat};
use osmt_core::ClickSound;

/// No click lane (the click's track has no lane, or there is no click).
pub(crate) const NO_LANE: u32 = u32::MAX;

/// Synthesizes a click sound at `sample_rate` (deterministic). The accent
/// is higher and louder; peaks are 1.0 (accent) and 0.6.
pub fn click_sound(sound: ClickSound, accent: bool, sample_rate: u32) -> Vec<f32> {
    let rate = f64::from(sample_rate.max(1));
    let tau = |s: f64| s * rate;
    // (partials (Hz, amplitude), noise amount, decay time constant in s,
    // high-pass the noise)
    let (partials, noise, decay, bright): (&[(f64, f64)], f64, f64, bool) = match (sound, accent) {
        (ClickSound::Beep, false) => (&[(1000.0, 1.0)], 0.0, 0.012, false),
        (ClickSound::Beep, true) => (&[(1500.0, 1.0)], 0.0, 0.012, false),
        (ClickSound::Woodblock, false) => (&[(1100.0, 1.0), (2950.0, 0.25)], 0.05, 0.010, false),
        (ClickSound::Woodblock, true) => (&[(1450.0, 1.0), (3900.0, 0.25)], 0.05, 0.010, false),
        (ClickSound::Cowbell, false) => (
            &[(562.0, 1.0), (845.0, 0.8), (1690.0, 0.2)],
            0.0,
            0.045,
            false,
        ),
        (ClickSound::Cowbell, true) => (
            &[(675.0, 1.0), (1014.0, 0.8), (2028.0, 0.2)],
            0.0,
            0.050,
            false,
        ),
        (ClickSound::Stick, false) => (&[(2500.0, 0.6)], 1.0, 0.004, true),
        (ClickSound::Stick, true) => (&[(3200.0, 0.6)], 1.0, 0.005, true),
        (ClickSound::HiHat, false) => (&[], 1.0, 0.012, true),
        (ClickSound::HiHat, true) => (&[], 1.0, 0.022, true),
    };
    let attack = tau(0.0008).max(1.0);
    // Until the envelope is below −80 dB.
    let len = (tau(decay) * 9.2 + attack).ceil() as usize;
    let mut seed: u32 = 0x1234_5678 ^ (sound.index() as u32) << 8 ^ u32::from(accent);
    let mut prev = 0.0f64;
    let mut prev2 = 0.0f64;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let t = (i as f64 + 0.5) / rate;
        let env =
            ((i + 1) as f64 / attack).min(1.0) * (-(i as f64 - attack).max(0.0) / tau(decay)).exp();
        let mut v: f64 = partials
            .iter()
            .map(|&(f, a)| a * (std::f64::consts::TAU * f * t).sin())
            .sum();
        if noise > 0.0 {
            // xorshift: deterministic white noise.
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let w = f64::from(seed) / f64::from(u32::MAX) * 2.0 - 1.0;
            // Twice differentiated for the bright sounds: mostly highs.
            let n = if bright { w - 2.0 * prev + prev2 } else { w };
            prev2 = prev;
            prev = w;
            v += noise * n;
        }
        out.push((v * env) as f32);
    }
    let peak = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let target = if accent { 1.0 } else { 0.6 };
    if peak > 0.0 {
        for v in &mut out {
            *v *= target / peak;
        }
    }
    out
}

/// Click controls shared with the callback.
#[derive(Debug)]
pub(crate) struct ClickShared {
    pub(crate) on: AtomicBool,
    /// [`ClickSound::index`].
    pub(crate) sound: AtomicU32,
    pub(crate) accent: AtomicBool,
    /// Linear gain (f32 bits).
    pub(crate) gain: AtomicU32,
    /// Lane the click is mixed into, or [`NO_LANE`].
    pub(crate) lane: AtomicU32,
    /// Beats sounded.
    pub(crate) beats: AtomicU64,
}

impl ClickShared {
    pub(crate) fn new() -> Self {
        ClickShared {
            on: AtomicBool::new(false),
            sound: AtomicU32::new(0),
            accent: AtomicBool::new(true),
            gain: AtomicU32::new(0.5f32.to_bits()),
            lane: AtomicU32::new(NO_LANE),
            beats: AtomicU64::new(0),
        }
    }
}

/// A tempo change for the callback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TempoChange {
    /// Output frame of the new grid's beat 1; `None`: at the next beat of
    /// the current grid, keeping the bar count (or now, without a grid).
    pub(crate) at: Option<u64>,
    /// Frames per beat.
    pub(crate) period: f64,
    pub(crate) beats_per_bar: u32,
}

#[derive(Debug, Clone, Copy)]
struct Grid {
    anchor: u64,
    period: f64,
    beats_per_bar: u32,
    /// Position in the bar (0 = beat 1) of the grid's beat 0.
    first: u32,
    /// Index of the next beat to sound.
    n: u64,
}

impl Grid {
    fn frame(&self, n: u64) -> u64 {
        beat_frame(self.anchor, self.period, n)
    }

    fn bar_pos(&self, n: u64) -> u32 {
        ((u64::from(self.first) + n) % u64::from(self.beats_per_bar.max(1))) as u32
    }
}

/// The callback's click: grid, sounds and the sound playing.
pub(crate) struct Clicker {
    shared: std::sync::Arc<ClickShared>,
    /// `[sound][accent]`.
    sounds: Box<[[Box<[f32]>; 2]]>,
    changes: rtrb::Consumer<TempoChange>,
    grid: Option<Grid>,
    /// The sound playing: (sound, accent, next sample).
    voice: Option<(usize, usize, usize)>,
}

impl Clicker {
    pub(crate) fn new(
        shared: std::sync::Arc<ClickShared>,
        changes: rtrb::Consumer<TempoChange>,
        sample_rate: u32,
    ) -> Self {
        let sounds = ClickSound::ALL
            .iter()
            .map(|&s| {
                [
                    click_sound(s, false, sample_rate).into_boxed_slice(),
                    click_sound(s, true, sample_rate).into_boxed_slice(),
                ]
            })
            .collect();
        Self::with_sounds(shared, changes, sounds)
    }

    /// With given sounds (`[sound][accent]`, none empty).
    fn with_sounds(
        shared: std::sync::Arc<ClickShared>,
        changes: rtrb::Consumer<TempoChange>,
        sounds: Box<[[Box<[f32]>; 2]]>,
    ) -> Self {
        Clicker {
            shared,
            sounds,
            changes,
            grid: None,
            voice: None,
        }
    }

    /// Starts a grid with beat 1 at `anchor`, joined at `now`.
    fn set_grid(&mut self, anchor: u64, c: TempoChange, first: u32, now: u64) {
        let mut g = Grid {
            anchor,
            period: c.period.max(1.0),
            beats_per_bar: c.beats_per_bar.max(1),
            first,
            n: 0,
        };
        g.n = next_beat(anchor, g.period, now);
        // A beat that began just now sounds with its start skipped.
        if g.n > 0 {
            let b = g.frame(g.n - 1);
            let pos = (now - b) as usize;
            self.voice = None;
            let accent = usize::from(g.bar_pos(g.n - 1) == 0);
            self.trigger(accent, pos);
        }
        self.grid = Some(g);
    }

    /// Starts a click sound `pos` samples in (when on).
    fn trigger(&mut self, accent: usize, pos: usize) {
        if !self.shared.on.load(Ordering::Relaxed) {
            return;
        }
        let s = (self.shared.sound.load(Ordering::Relaxed) as usize).min(self.sounds.len() - 1);
        let a = if self.shared.accent.load(Ordering::Relaxed) {
            accent
        } else {
            0
        };
        if pos < self.sounds[s][a].len() {
            self.voice = Some((s, a, pos));
            if pos == 0 {
                self.shared.beats.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Adds the click to `buf` (`stride` lanes interleaved) for output
    /// frames `frame..frame + n`.
    pub(crate) fn render(&mut self, frame: u64, n: usize, buf: &mut [f32], stride: usize) {
        let end = frame + n as u64;
        let lane = self.shared.lane.load(Ordering::Relaxed) as usize;
        let gain = f32::from_bits(self.shared.gain.load(Ordering::Relaxed));
        if !self.shared.on.load(Ordering::Relaxed) {
            self.voice = None;
        }
        let mut cur = frame;
        loop {
            // Changes that are due (or have no frame and nothing to wait for).
            let mut change_at = None;
            while let Ok(&c) = self.changes.peek() {
                match c.at {
                    Some(a) if a <= cur => {
                        let _ = self.changes.pop();
                        self.set_grid(a, c, 0, cur);
                    }
                    None if self.grid.is_none() => {
                        let _ = self.changes.pop();
                        self.set_grid(cur, c, 0, cur);
                    }
                    Some(a) => {
                        change_at = Some(a);
                        break;
                    }
                    None => break,
                }
            }
            let beat_at = self.grid.map(|g| g.frame(g.n));
            let next = [beat_at, change_at, Some(end)]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(end)
                .max(cur);
            self.mix(frame, cur, next, buf, stride, lane, gain);
            cur = next;
            if cur >= end {
                return;
            }
            if change_at == Some(cur) {
                continue;
            }
            if beat_at == Some(cur) {
                if let Some(g) = self.grid {
                    // A tempo set by hand takes over at this beat.
                    if let Ok(&c) = self.changes.peek() {
                        if c.at.is_none() {
                            let _ = self.changes.pop();
                            let pos = g.bar_pos(g.n);
                            self.set_grid(cur, c, pos % c.beats_per_bar.max(1), cur);
                            continue;
                        }
                    }
                    let accent = usize::from(g.bar_pos(g.n) == 0);
                    self.trigger(accent, 0);
                    if let Some(g) = &mut self.grid {
                        g.n += 1;
                    }
                }
            }
        }
    }

    /// Mixes the sounding click into frames `from..to`.
    #[allow(clippy::too_many_arguments)]
    fn mix(
        &mut self,
        frame: u64,
        from: u64,
        to: u64,
        buf: &mut [f32],
        stride: usize,
        lane: usize,
        gain: f32,
    ) {
        let Some((s, a, pos)) = self.voice else {
            return;
        };
        let sound = &self.sounds[s][a];
        let k = ((to - from) as usize).min(sound.len() - pos);
        if lane < stride {
            let base = (from - frame) as usize;
            for (j, &v) in sound[pos..pos + k].iter().enumerate() {
                buf[(base + j) * stride + lane] += v * gain;
            }
        }
        self.voice = (pos + k < sound.len()).then_some((s, a, pos + k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const NORMAL: [f32; 3] = [0.5, 0.25, 0.125];
    const ACCENT: [f32; 3] = [1.0, 0.5, 0.25];

    fn shared() -> Arc<ClickShared> {
        let shared = Arc::new(ClickShared::new());
        shared.lane.store(0, Ordering::Relaxed);
        shared.gain.store(1f32.to_bits(), Ordering::Relaxed);
        shared.on.store(true, Ordering::Relaxed);
        shared
    }

    /// A clicker whose every sound is [`NORMAL`] / [`ACCENT`].
    fn clicker() -> (Clicker, rtrb::Producer<TempoChange>, Arc<ClickShared>) {
        let shared = shared();
        let (tx, rx) = rtrb::RingBuffer::new(8);
        let sounds = ClickSound::ALL
            .iter()
            .map(|_| [Box::from(&NORMAL[..]), Box::from(&ACCENT[..])])
            .collect();
        (Clicker::with_sounds(shared.clone(), rx, sounds), tx, shared)
    }

    fn run(c: &mut Clicker, from: u64, frames: usize, block: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames];
        let mut f = 0;
        while f < frames {
            let n = block.min(frames - f);
            assert_no_alloc::assert_no_alloc(|| {
                c.render(from + f as u64, n, &mut out[f..f + n], 1);
            });
            f += n;
        }
        out
    }

    /// Frames where a click starts, and whether it is accented.
    fn onsets(out: &[f32]) -> Vec<(usize, bool)> {
        let mut v = Vec::new();
        let mut i = 0;
        while i < out.len() {
            if out[i] != 0.0 {
                let rest = &out[i..(i + 3).min(out.len())];
                let acc = ACCENT.starts_with(rest);
                assert!(acc || NORMAL.starts_with(rest), "a whole click at {i}");
                v.push((i, acc));
                i += 3;
            } else {
                i += 1;
            }
        }
        v
    }

    #[test]
    fn sounds_are_short_and_distinct() {
        for s in ClickSound::ALL {
            let n = click_sound(s, false, 48_000);
            let a = click_sound(s, true, 48_000);
            assert!(n.len() < 48_000 / 2 && a.len() < 48_000 / 2, "{s:?}");
            assert_ne!(n, a);
            let peak = a.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!((peak - 1.0).abs() < 1e-6);
            assert_eq!(click_sound(s, true, 48_000), a, "deterministic");
        }
    }

    #[test]
    fn beats_land_on_exact_frames_across_tempo_changes() {
        // At 1 kHz, 120 BPM is 500 frames per beat.
        let (mut c, mut tx, shared) = clicker();
        // Beat 1 at frame 100, 3/4 at 120 BPM.
        tx.push(TempoChange {
            at: Some(100),
            period: 500.0,
            beats_per_bar: 3,
        })
        .unwrap();
        // A song at frame 1700 with 4/4 at 90 BPM (666.67 frames).
        tx.push(TempoChange {
            at: Some(1700),
            period: 1000.0 * 60.0 / 90.0,
            beats_per_bar: 4,
        })
        .unwrap();
        let out = run(&mut c, 0, 4500, 37);
        let got = onsets(&out);
        let p = 1000.0 * 60.0 / 90.0;
        let mut want = vec![(100, true), (600, false), (1100, false), (1600, true)];
        for n in 0..5u64 {
            want.push((beat_frame(1700, p, n) as usize, n % 4 == 0));
        }
        assert_eq!(got.len(), want.len(), "{got:?}");
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g, w);
        }
        assert_eq!(shared.beats.load(Ordering::Relaxed), want.len() as u64);
    }

    #[test]
    fn a_change_in_the_past_joins_its_grid_and_hand_tempo_keeps_the_bar() {
        let (mut c, mut tx, shared) = clicker();
        // Rendering is at frame 1000; the marker was at 700 (auto-marker):
        // beats at 700, 1200, 1700… → the first heard is 1200 (beat 2).
        run(&mut c, 0, 1000, 64);
        tx.push(TempoChange {
            at: Some(700),
            period: 500.0,
            beats_per_bar: 4,
        })
        .unwrap();
        let out = run(&mut c, 1000, 2000, 64);
        let got = onsets(&out);
        assert_eq!(
            got,
            [(200, false), (700, false), (1200, false), (1700, true)]
        );

        // A hand tempo (250 frames per beat) from the next beat on: the next
        // beat at 3200 (beat 2 of the bar), then every 250 frames.
        tx.push(TempoChange {
            at: None,
            period: 250.0,
            beats_per_bar: 4,
        })
        .unwrap();
        let out = run(&mut c, 3000, 1000, 64);
        let got = onsets(&out);
        assert_eq!(
            got,
            [(200, false), (450, false), (700, false), (950, true)],
            "{got:?}"
        );
        // Off: silence, the grid goes on.
        shared.on.store(false, Ordering::Relaxed);
        assert!(run(&mut c, 4000, 1000, 64).iter().all(|&v| v == 0.0));
        shared.on.store(true, Ordering::Relaxed);
        let out = run(&mut c, 5000, 250, 64);
        assert_eq!(onsets(&out), [(200, false)]);
    }

    #[test]
    fn a_beat_that_just_began_sounds_with_its_start_skipped() {
        let rate = 48_000;
        let (tx, rx) = rtrb::RingBuffer::new(8);
        let mut tx = tx;
        let mut c = Clicker::new(shared(), rx, rate);
        let accent = click_sound(ClickSound::Beep, true, rate);
        run(&mut c, 0, 1000, 64);
        tx.push(TempoChange {
            at: Some(990),
            period: 24_000.0,
            beats_per_bar: 4,
        })
        .unwrap();
        let out = run(&mut c, 1000, 200, 64);
        assert_eq!(&out[..], &accent[10..210]);
    }
}
