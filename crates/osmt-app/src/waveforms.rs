// SPDX-License-Identifier: GPL-3.0-or-later

//! Waveform store for the track lanes (FR-12, NFR-10).
//!
//! Peaks arrive from the recorder while recording (live) or from the peak
//! loader for playback; each covers [`SAMPLES_PER_PEAK`] samples. For fast
//! drawing at any zoom, each track keeps a pyramid of levels, each level
//! merging [`FACTOR`] entries of the one below, updated incrementally as
//! peaks arrive. A query for a pixel column reads a handful of entries.

use std::collections::HashMap;

/// Samples covered by one level-0 peak (the peak-cache resolution).
pub const SAMPLES_PER_PEAK: u64 = 1024;
/// Entries merged per pyramid level.
pub const FACTOR: usize = 4;

/// Dynamic range of the lane waveforms: the lane edge is 0 dBFS, the centre
/// line this many dB below.
pub const WAVE_RANGE_DB: f32 = 60.0;

/// Vertical position of a peak value in a lane, from -1 (bottom edge) to 1
/// (top edge), on a dB scale ([`WAVE_RANGE_DB`]).
///
/// Live inputs usually peak well below full scale (−20 to −40 dBFS before
/// the console's gain is set), which a linear scale draws as a flat line;
/// on this scale −30 dBFS fills half the lane and silence stays flat.
pub fn wave_height(v: i16) -> f32 {
    let a = f32::from(v).abs() / 32767.0;
    if a <= 0.0 {
        return 0.0;
    }
    let h = (1.0 + 20.0 * a.log10() / WAVE_RANGE_DB).clamp(0.0, 1.0);
    h.copysign(f32::from(v))
}

/// Min/max of a block of samples, as 16-bit values (full scale ±32767).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MinMax {
    /// Smallest sample.
    pub min: i16,
    /// Largest sample.
    pub max: i16,
}

impl MinMax {
    /// No samples.
    const EMPTY: MinMax = MinMax {
        min: i16::MAX,
        max: i16::MIN,
    };

    fn merge(self, o: MinMax) -> MinMax {
        MinMax {
            min: self.min.min(o.min),
            max: self.max.max(o.max),
        }
    }

    /// Whether this covers no samples.
    pub fn is_empty(&self) -> bool {
        self.min > self.max
    }
}

/// One track's peaks in one take, with its pyramid.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackPeaks {
    levels: Vec<Vec<MinMax>>,
}

impl TrackPeaks {
    /// Level-0 peak count.
    pub fn len(&self) -> usize {
        self.levels.first().map_or(0, Vec::len)
    }

    /// Whether there are no peaks.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Writes level-0 peaks starting at index `first` (later chunks may
    /// arrive with gaps; gaps read as empty) and updates the pyramid.
    pub fn set(&mut self, first: usize, peaks: &[MinMax]) {
        if peaks.is_empty() {
            return;
        }
        if self.levels.is_empty() {
            self.levels.push(Vec::new());
        }
        let l0 = &mut self.levels[0];
        let end = first + peaks.len();
        if l0.len() < end {
            l0.resize(end, MinMax::EMPTY);
        }
        l0[first..end].copy_from_slice(peaks);

        // Recompute the affected entries of each higher level.
        let (mut lo, mut hi) = (first, end);
        let mut k = 0;
        while self.levels[k].len() > 1 {
            let below_len = self.levels[k].len();
            let (plo, phi) = (lo / FACTOR, hi.div_ceil(FACTOR));
            if self.levels.len() == k + 1 {
                self.levels.push(Vec::new());
            }
            let want = below_len.div_ceil(FACTOR);
            let (below, above) = self.levels.split_at_mut(k + 1);
            let (below, up) = (&below[k], &mut above[0]);
            if up.len() < want {
                up.resize(want, MinMax::EMPTY);
            }
            for (i, slot) in up.iter_mut().enumerate().take(phi).skip(plo) {
                let a = i * FACTOR;
                let b = (a + FACTOR).min(below_len);
                *slot = below[a..b]
                    .iter()
                    .fold(MinMax::EMPTY, |acc, &p| acc.merge(p));
            }
            lo = plo;
            hi = phi;
            k += 1;
        }
    }

    /// Min/max over samples `[from, to)` of the take, or `None` if there
    /// are no peaks there. Uses the coarsest level whose entries are no
    /// longer than the range, so the cost per query is small; the result
    /// covers whole peak blocks.
    pub fn query(&self, from: u64, to: u64) -> Option<MinMax> {
        let l0 = self.levels.first()?;
        let span = to.saturating_sub(from).max(1);
        let mut k = 0;
        let mut size = SAMPLES_PER_PEAK;
        while k + 1 < self.levels.len() && size * FACTOR as u64 <= span {
            k += 1;
            size *= FACTOR as u64;
        }
        let level = &self.levels[k];
        let a = (from / size) as usize;
        let b = (to.max(from + 1).div_ceil(size) as usize).min(level.len());
        if a >= b || a >= l0.len().div_ceil(FACTOR.pow(k as u32)) {
            return None;
        }
        let r = level[a..b]
            .iter()
            .fold(MinMax::EMPTY, |acc, &p| acc.merge(p));
        (!r.is_empty()).then_some(r)
    }
}

/// Peaks of every track in every take.
#[derive(Debug, Clone, Default)]
pub struct Waveforms {
    tracks: HashMap<(u32, u32), TrackPeaks>,
}

impl Waveforms {
    /// Forgets everything (another recording folder was opened).
    pub fn clear(&mut self) {
        self.tracks.clear();
    }

    /// Adds peaks for `track_id` in `take` at level-0 index `first`.
    pub fn append(&mut self, take: u32, track_id: u32, first: usize, peaks: &[MinMax]) {
        self.tracks
            .entry((take, track_id))
            .or_default()
            .set(first, peaks);
    }

    /// Replaces a track's peaks in a take (loaded from the peak cache).
    pub fn set_all(&mut self, take: u32, track_id: u32, peaks: &[MinMax]) {
        let mut t = TrackPeaks::default();
        t.set(0, peaks);
        self.tracks.insert((take, track_id), t);
    }

    /// A track's peaks in a take.
    pub fn get(&self, take: u32, track_id: u32) -> Option<&TrackPeaks> {
        self.tracks.get(&(take, track_id))
    }

    /// Number of (take, track) entries.
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Whether nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize) -> Vec<MinMax> {
        (0..n)
            .map(|i| {
                let v = ((i * 7919) % 2000) as i16 - 1000;
                MinMax {
                    min: v - (i % 13) as i16,
                    max: v + (i % 5) as i16,
                }
            })
            .collect()
    }

    fn brute(d: &[MinMax], a: usize, b: usize) -> MinMax {
        d[a..b.min(d.len())]
            .iter()
            .fold(MinMax::EMPTY, |acc, &p| acc.merge(p))
    }

    #[test]
    fn live_chunks_build_the_same_pyramid_as_one_load() {
        let d = data(1000);
        let mut whole = TrackPeaks::default();
        whole.set(0, &d);
        let mut live = TrackPeaks::default();
        let mut i = 0;
        for n in [1, 3, 4, 5, 16, 17, 100, 250].iter().cycle() {
            if i >= d.len() {
                break;
            }
            let e = (i + n).min(d.len());
            live.set(i, &d[i..e]);
            i = e;
        }
        assert_eq!(live, whole);
        assert_eq!(whole.len(), 1000);
    }

    #[test]
    fn queries_match_brute_force_on_block_boundaries() {
        let d = data(5000);
        let mut t = TrackPeaks::default();
        t.set(0, &d);
        let s = SAMPLES_PER_PEAK;
        // Exactly one level-0 block, and a sub-block range inside it.
        assert_eq!(t.query(3 * s, 4 * s), Some(d[3]));
        assert_eq!(t.query(3 * s + 10, 3 * s + 20), Some(d[3]));
        // Ranges aligned to coarser levels read those levels exactly.
        for (a, n) in [
            (0usize, 4usize),
            (16, 16),
            (64, 64),
            (1024, 1024),
            (4096, 904),
        ] {
            let got = t.query(a as u64 * s, (a + n) as u64 * s).unwrap();
            assert_eq!(got, brute(&d, a, a + n), "range {a}+{n}");
        }
        // Unaligned ranges may include whole neighbouring blocks (at most
        // about one pixel at drawing zoom), never less than the range.
        let got = t.query(256 * s, 1280 * s).unwrap();
        let want = brute(&d, 256, 1280);
        assert!(got.min <= want.min && got.max >= want.max);
        // Past the end.
        assert_eq!(t.query(5000 * s, 5001 * s), None);
        assert_eq!(TrackPeaks::default().query(0, 10), None);
    }

    #[test]
    fn wave_height_is_on_a_db_scale() {
        let close = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(close(wave_height(32767), 1.0));
        assert!(close(wave_height(-32767), -1.0));
        // −30 dBFS (≈ 1036): half the lane, keeping the sign.
        assert!(close(wave_height(1036), 0.5));
        assert!(close(wave_height(-1036), -0.5));
        // −52 dBFS, as quiet as a mic with no gain: still visible.
        assert!(wave_height(82) > 0.1);
        // At or below −60 dBFS, and zero: on the centre line.
        assert_eq!(wave_height(16), 0.0);
        assert_eq!(wave_height(0), 0.0);
        // Monotonic.
        let hs: Vec<f32> = (0..=32767).step_by(97).map(wave_height).collect();
        assert!(hs.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn gaps_read_as_empty() {
        let mut t = TrackPeaks::default();
        let d = data(8);
        t.set(4, &d[4..]);
        assert_eq!(t.query(0, 4 * SAMPLES_PER_PEAK), None);
        assert_eq!(t.query(0, 8 * SAMPLES_PER_PEAK), Some(brute(&d, 4, 8)));
        let mut w = Waveforms::default();
        w.append(1, 2, 0, &d);
        w.set_all(1, 3, &d);
        assert_eq!(w.get(1, 2), w.get(1, 3));
        assert_eq!(w.len(), 2);
    }
}
