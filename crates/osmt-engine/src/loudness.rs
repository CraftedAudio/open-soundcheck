// SPDX-License-Identifier: GPL-3.0-or-later

//! Loudness for bounces (FR-42): integrated loudness and true peak
//! (EBU R128 / ITU-R BS.1770, `ebur128`), and a true-peak limiter.
//!
//! The limiter estimates the peaks between samples with a 4× oversampling
//! interpolator, works out the gain each sample needs to stay under the
//! ceiling, and looks ahead [`LOOKAHEAD_SECONDS`]: a sliding minimum over
//! the look-ahead followed by a moving average of the same length makes a
//! smooth gain curve that is already down by the time a peak arrives (the
//! average of values that are each at most the gain the peak needs).
//! Release is exponential. The output is delayed by the look-ahead
//! internally; [`TruePeakLimiter`] hides this, so output frame `n` is input
//! frame `n`.

use std::collections::VecDeque;

use ebur128::{EbuR128, Mode};

/// Look-ahead of the true-peak limiter.
pub(crate) const LOOKAHEAD_SECONDS: f64 = 0.0015;
/// Release of the true-peak limiter.
const RELEASE_SECONDS: f64 = 0.1;
/// Half-length of the interpolator, in samples.
const HALF: usize = 6;
/// Interpolator taps per phase.
const TAPS: usize = 2 * HALF;
/// Oversampling factor of the peak estimate.
const OVERSAMPLE: usize = 4;

/// dB to a linear gain.
pub(crate) fn db_to_gain(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// A linear level in dB (−∞ for 0).
pub(crate) fn gain_to_db(g: f64) -> f64 {
    if g <= 0.0 {
        f64::NEG_INFINITY
    } else {
        20.0 * g.log10()
    }
}

/// Integrated loudness and true peak of a stereo signal.
pub(crate) struct Meter {
    r128: Option<EbuR128>,
}

/// What a [`Meter`] measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Measured {
    /// Integrated loudness in LUFS; −∞ for silence.
    pub(crate) lufs: f64,
    /// True peak in dBTP (both channels); −∞ for silence.
    pub(crate) true_peak_db: f64,
}

impl Meter {
    pub(crate) fn new(rate: u32) -> Self {
        Meter {
            r128: EbuR128::new(2, rate, Mode::I | Mode::TRUE_PEAK).ok(),
        }
    }

    /// Adds interleaved stereo frames.
    pub(crate) fn add(&mut self, frames: &[f32]) {
        if let Some(m) = &mut self.r128 {
            let _ = m.add_frames_f32(frames);
        }
    }

    pub(crate) fn result(&self) -> Measured {
        let Some(m) = &self.r128 else {
            return Measured {
                lufs: f64::NEG_INFINITY,
                true_peak_db: f64::NEG_INFINITY,
            };
        };
        let lufs = m.loudness_global().unwrap_or(f64::NEG_INFINITY);
        let tp = (0..2)
            .filter_map(|c| m.true_peak(c).ok())
            .fold(0.0f64, f64::max);
        Measured {
            lufs,
            true_peak_db: gain_to_db(tp),
        }
    }
}

/// Windowed-sinc phases of the 4× interpolator: `PHASES[k - 1][m]` weighs
/// sample `n + m - HALF + 1` for the point `n + k / 4`.
fn phases() -> [[f32; TAPS]; OVERSAMPLE - 1] {
    let mut out = [[0.0f32; TAPS]; OVERSAMPLE - 1];
    for (k, phase) in out.iter_mut().enumerate() {
        let frac = (k + 1) as f64 / OVERSAMPLE as f64;
        let mut sum = 0.0;
        let mut taps = [0.0f64; TAPS];
        for (m, t) in taps.iter_mut().enumerate() {
            // Distance from the point to sample n + m - HALF + 1.
            let x = frac - (m as f64 - HALF as f64 + 1.0);
            let sinc = if x == 0.0 {
                1.0
            } else {
                (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
            };
            // Blackman window over ±HALF.
            let w = (x / HALF as f64).clamp(-1.0, 1.0);
            let a = std::f64::consts::PI * (w + 1.0);
            let window = 0.42 - 0.5 * a.cos() + 0.08 * (2.0 * a).cos();
            *t = sinc * window;
            sum += *t;
        }
        for (p, t) in phase.iter_mut().zip(taps) {
            *p = (t / sum) as f32;
        }
    }
    out
}

/// A stereo true-peak limiter with look-ahead (see the module docs).
///
/// Frame indices: the peak estimate made when input frame `t` arrives
/// covers frame `c = t - HALF` (and the points up to `c + 1`). The gain of
/// frame `c` is known once the needed gain of frame `c + L - 1` is (`L`:
/// the look-ahead), so a frame leaves `HALF + L - 1` frames after it came
/// in. [`finish`](Self::finish) feeds silence until every frame is out.
/// `L - 1` silent lead-in frames go first and are dropped on the way out.
pub(crate) struct TruePeakLimiter {
    ceiling: f32,
    phases: [[f32; TAPS]; OVERSAMPLE - 1],
    lookahead: usize,
    release: f64,
    /// Last `TAPS` input frames, for the interpolator.
    history: VecDeque<(f32, f32)>,
    /// Frames waiting for their gain, from `next_out` on.
    delay: VecDeque<(f32, f32)>,
    /// Sliding minimum of the needed gains: (frame, gain).
    mins: VecDeque<(u64, f32)>,
    /// Released gains of the last `lookahead` frames, and their sum.
    window: VecDeque<f64>,
    window_sum: f64,
    released: f64,
    /// Input frames taken.
    taken: u64,
    /// Frames whose needed gain is known.
    reqs: u64,
    /// Frames given out.
    given: u64,
    /// Lead-in frames still to drop.
    skip: u64,
    /// Frames turned down.
    limited: u64,
}

impl TruePeakLimiter {
    /// A limiter keeping the true peak under `ceiling_db` dBTP.
    pub(crate) fn new(rate: u32, ceiling_db: f64) -> Self {
        let lookahead = ((LOOKAHEAD_SECONDS * f64::from(rate)).ceil() as usize).max(8);
        let mut history = VecDeque::with_capacity(TAPS + 1);
        history.extend(std::iter::repeat_n((0.0, 0.0), TAPS));
        let mut lim = TruePeakLimiter {
            ceiling: db_to_gain(ceiling_db) as f32,
            phases: phases(),
            lookahead,
            release: 1.0 - (-1.0 / (RELEASE_SECONDS * f64::from(rate.max(1)))).exp(),
            history,
            delay: VecDeque::new(),
            mins: VecDeque::new(),
            window: VecDeque::with_capacity(lookahead + 1),
            window_sum: 0.0,
            released: 1.0,
            taken: 0,
            reqs: 0,
            given: 0,
            skip: lookahead as u64 - 1,
            limited: 0,
        };
        // Lead-in: L - 1 silent frames, dropped on the way out, so the
        // first real frames are averaged over gains that already see them.
        let mut none = Vec::new();
        for _ in 0..lookahead - 1 {
            lim.step(0.0, 0.0, &mut none);
        }
        lim
    }

    /// Frames turned down so far.
    pub(crate) fn limited(&self) -> u64 {
        self.limited
    }

    /// The estimated true peak of frame `t - HALF` (the history's middle)
    /// and the points between it and the next frame.
    fn peak(&self) -> f32 {
        let mid = self.history[HALF - 1];
        let mut p = mid.0.abs().max(mid.1.abs());
        for phase in &self.phases {
            let (mut l, mut r) = (0.0f32, 0.0f32);
            for (w, s) in phase.iter().zip(self.history.iter()) {
                l += w * s.0;
                r += w * s.1;
            }
            p = p.max(l.abs()).max(r.abs());
        }
        p
    }

    fn step(&mut self, l: f32, r: f32, out: &mut Vec<f32>) {
        self.history.pop_front();
        self.history.push_back((l, r));
        self.taken += 1;
        if self.taken <= HALF as u64 {
            return;
        }
        // Needed gain of frame k = t - HALF.
        let peak = self.peak();
        let req = if peak > self.ceiling {
            self.ceiling / peak
        } else {
            1.0
        };
        let k = self.reqs;
        self.reqs += 1;
        while self.mins.back().is_some_and(|&(_, g)| g >= req) {
            self.mins.pop_back();
        }
        self.mins.push_back((k, req));
        self.delay.push_back(self.history[HALF - 1]);
        let la = self.lookahead as u64;
        if k + 1 < la {
            return;
        }
        // Frame c = k - L + 1: its forward minimum covers c..=k.
        let c = k + 1 - la;
        while self.mins.front().is_some_and(|&(i, _)| i < c) {
            self.mins.pop_front();
        }
        let m = f64::from(self.mins.front().map_or(1.0, |&(_, g)| g));
        self.released = (self.released + (1.0 - self.released) * self.release).min(m);
        self.window.push_back(self.released);
        self.window_sum += self.released;
        if self.window.len() > self.lookahead {
            self.window_sum -= self.window.pop_front().unwrap_or(1.0);
        }
        let g = ((self.window_sum / self.window.len() as f64).min(1.0)) as f32;
        let (a, b) = self.delay.pop_front().unwrap_or((0.0, 0.0));
        self.given += 1;
        if self.skip > 0 {
            // A lead-in frame (see `new`).
            self.skip -= 1;
            return;
        }
        if g < 1.0 {
            self.limited += 1;
        }

        out.push(a * g);
        out.push(b * g);
    }

    /// Limits interleaved stereo `frames`, appending the frames that are
    /// ready to `out` (fewer at first: the look-ahead).
    pub(crate) fn process(&mut self, frames: &[f32], out: &mut Vec<f32>) {
        for f in frames.as_chunks::<2>().0 {
            self.step(f[0], f[1], out);
        }
    }

    /// Appends the frames still inside, so that every frame taken has been
    /// given out.
    pub(crate) fn finish(&mut self, out: &mut Vec<f32>) {
        let real = self.taken;
        while self.given < real {
            self.step(0.0, 0.0, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f64, amp: f32, secs: f64) -> Vec<f32> {
        let n = (secs * f64::from(rate)) as usize;
        (0..n)
            .flat_map(|i| {
                let v = amp
                    * (2.0 * std::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin() as f32;
                [v, v * 0.5]
            })
            .collect()
    }

    #[test]
    fn quiet_audio_passes_unchanged_and_aligned() {
        let x = sine(48_000, 997.0, 0.25, 0.5);
        let mut lim = TruePeakLimiter::new(48_000, -1.0);
        let mut out = Vec::new();
        for c in x.chunks(1000) {
            lim.process(c, &mut out);
        }
        lim.finish(&mut out);
        assert_eq!(out, x);
        assert_eq!(lim.limited(), 0);
    }

    #[test]
    fn loud_audio_stays_under_the_ceiling() {
        // A sine near fs/4 with a phase that puts its peaks between
        // samples: the sample peak understates the true peak.
        let rate = 48_000;
        let x: Vec<f32> = sine(rate, 11_025.0, 1.4, 1.0);
        let mut lim = TruePeakLimiter::new(rate, -1.0);
        let mut out = Vec::new();
        lim.process(&x, &mut out);
        lim.finish(&mut out);
        assert_eq!(out.len(), x.len());
        assert!(lim.limited() > 0);
        let mut m = Meter::new(rate);
        m.add(&out);
        let tp = m.result().true_peak_db;
        let sp = out.iter().fold(0f32, |a, &b| a.max(b.abs()));
        let sp_in = x.iter().fold(0f32, |a, &b| a.max(b.abs()));
        assert!(
            tp <= -0.9,
            "true peak {tp} dBTP, sample peak {sp} (in {sp_in}), limited {}",
            lim.limited()
        );
    }

    #[test]
    fn meter_reads_a_full_scale_sine() {
        // A 997 Hz sine at -20 dBFS on both channels reads about -20 LUFS
        // (BS.1770: a 1 kHz full-scale stereo sine is about -0.7 LUFS + 3).
        let rate = 48_000;
        let n = 5 * rate as usize;
        let amp = db_to_gain(-20.0) as f32;
        let x: Vec<f32> = (0..n)
            .flat_map(|i| {
                let v = amp
                    * (2.0 * std::f64::consts::PI * 997.0 * i as f64 / f64::from(rate)).sin()
                        as f32;
                [v, v]
            })
            .collect();
        let mut m = Meter::new(rate);
        m.add(&x);
        let r = m.result();
        assert!((r.lufs - (-20.0)).abs() < 0.3, "{}", r.lufs);
        assert!((r.true_peak_db - (-20.0)).abs() < 0.1);
    }
}
