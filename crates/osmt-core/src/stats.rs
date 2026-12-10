// SPDX-License-Identifier: GPL-3.0-or-later

//! Level statistics of a recorded file (FR-44, NFR-13).
//!
//! The disk writer feeds every sample it writes to a [`LevelStats`]
//! (arithmetic only); the report measures files without stored `stats` the
//! same way from their WAVs. [`FileStats`] is what `session.json` keeps.

use serde::{Deserialize, Serialize};

/// Level of digital silence in dBFS.
pub const SILENCE_DB: f64 = -144.0;
/// A sample at or above this level (−0.1 dBFS) counts towards a clip.
pub const CLIP_LEVEL: f32 = 0.988_553_1;
/// Consecutive samples at or above [`CLIP_LEVEL`] that make a clipped run.
pub const CLIP_RUN: u32 = 2;
/// A sample at or above this level (−60 dBFS) means the track had a signal.
pub const SIGNAL_LEVEL: f32 = 0.001;

/// Running statistics over the samples of one file.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LevelStats {
    /// Largest absolute sample.
    pub peak: f32,
    /// Sum of the squared samples.
    pub sum_squares: f64,
    /// Samples seen.
    pub samples: u64,
    /// Clipped runs ([`CLIP_RUN`] or more consecutive samples at or above
    /// [`CLIP_LEVEL`]).
    pub clips: u64,
    /// Whether any sample reached [`SIGNAL_LEVEL`].
    pub signal: bool,
    /// Length of the current run of samples at or above [`CLIP_LEVEL`].
    run: u32,
}

impl LevelStats {
    /// Adds samples, in order (a clipped run may span calls).
    pub fn push(&mut self, samples: &[f32]) {
        for &x in samples {
            self.add(x);
        }
    }

    /// Adds one sample.
    #[inline]
    pub fn add(&mut self, x: f32) {
        let a = x.abs();
        if a > self.peak {
            self.peak = a;
        }
        self.sum_squares += f64::from(x) * f64::from(x);
        self.samples += 1;
        if a >= CLIP_LEVEL {
            self.run += 1;
            if self.run == CLIP_RUN {
                self.clips += 1;
            }
        } else {
            self.run = 0;
        }
        if a >= SIGNAL_LEVEL {
            self.signal = true;
        }
    }

    /// The stored form.
    pub fn file_stats(&self) -> FileStats {
        let rms = if self.samples == 0 {
            0.0
        } else {
            self.sum_squares / self.samples as f64
        };
        FileStats {
            peak_db: round2(amp_db(f64::from(self.peak))),
            rms_db: round2(power_db(rms)),
            clips: self.clips,
            signal: self.signal,
        }
    }
}

/// A file's level statistics in `session.json` (FR-44, v0.7).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FileStats {
    /// Sample peak in dBFS ([`SILENCE_DB`] for digital silence).
    pub peak_db: f64,
    /// Average (RMS) level in dBFS.
    pub rms_db: f64,
    /// Clipped runs.
    pub clips: u64,
    /// Whether any sample reached −60 dBFS.
    pub signal: bool,
}

// The levels are finite numbers (never NaN), so equality is total.
impl Eq for FileStats {}

impl FileStats {
    /// Statistics of several files of one track (its takes), weighted by
    /// their lengths in samples.
    pub fn combine(parts: &[(FileStats, u64)]) -> Option<FileStats> {
        if parts.is_empty() {
            return None;
        }
        let samples: u64 = parts.iter().map(|&(_, n)| n).sum();
        let power: f64 = parts
            .iter()
            .map(|&(s, n)| db_power(s.rms_db) * n as f64)
            .sum();
        Some(FileStats {
            peak_db: parts
                .iter()
                .map(|(s, _)| s.peak_db)
                .fold(SILENCE_DB, f64::max),
            rms_db: round2(power_db(if samples == 0 {
                0.0
            } else {
                power / samples as f64
            })),
            clips: parts.iter().map(|(s, _)| s.clips).sum(),
            signal: parts.iter().any(|(s, _)| s.signal),
        })
    }
}

fn amp_db(a: f64) -> f64 {
    if a <= 0.0 {
        SILENCE_DB
    } else {
        (20.0 * a.log10()).max(SILENCE_DB)
    }
}

fn power_db(p: f64) -> f64 {
    if p <= 0.0 {
        SILENCE_DB
    } else {
        (10.0 * p.log10()).max(SILENCE_DB)
    }
}

fn db_power(db: f64) -> f64 {
    if db <= SILENCE_DB {
        0.0
    } else {
        10f64.powf(db / 10.0)
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(x: &[f32]) -> FileStats {
        let mut s = LevelStats::default();
        s.push(x);
        s.file_stats()
    }

    #[test]
    fn silence_is_minus_144_without_signal() {
        let s = stats(&[0.0; 100]);
        assert_eq!(s.peak_db, SILENCE_DB);
        assert_eq!(s.rms_db, SILENCE_DB);
        assert_eq!(s.clips, 0);
        assert!(!s.signal);
        assert_eq!(LevelStats::default().file_stats().rms_db, SILENCE_DB);
    }

    #[test]
    fn peak_rms_and_signal() {
        let s = stats(&[0.5, -0.5, 0.5, -0.5]);
        assert_eq!(s.peak_db, -6.02);
        assert_eq!(s.rms_db, -6.02);
        assert!(s.signal);
        // −60 dBFS is a signal; just under is not.
        assert!(stats(&[0.0, SIGNAL_LEVEL]).signal);
        assert!(!stats(&[0.000_99, -0.000_99]).signal);
    }

    #[test]
    fn clipped_runs_need_two_samples_and_span_blocks() {
        // One full-scale sample is not a clip.
        assert_eq!(stats(&[0.0, 1.0, 0.0, -1.0, 0.0]).clips, 0);
        // Two in a row is one; a run of five is still one.
        assert_eq!(stats(&[1.0, -1.0]).clips, 1);
        assert_eq!(stats(&[0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0]).clips, 1);
        // Two runs.
        assert_eq!(stats(&[1.0, 1.0, 0.5, -1.0, -1.0]).clips, 2);
        // −0.1 dBFS counts, just under does not.
        assert_eq!(stats(&[CLIP_LEVEL, CLIP_LEVEL]).clips, 1);
        assert_eq!(stats(&[0.988, 0.988]).clips, 0);
        // A run across two pushes.
        let mut s = LevelStats::default();
        s.push(&[0.0, 1.0]);
        s.push(&[1.0, 0.0]);
        assert_eq!(s.file_stats().clips, 1);
    }

    #[test]
    fn combine_weights_by_length() {
        let a = stats(&[0.5; 100]);
        let b = stats(&[0.0; 300]);
        let c = FileStats::combine(&[(a, 100), (b, 300)]).unwrap();
        assert_eq!(c.peak_db, a.peak_db);
        assert!((c.rms_db - (-6.02 - 6.02)).abs() < 0.02, "{}", c.rms_db);
        assert!(c.signal);
        assert_eq!(FileStats::combine(&[]), None);
    }

    #[test]
    fn json_form() {
        let s = FileStats {
            peak_db: -3.2,
            rms_db: -24.8,
            clips: 0,
            signal: true,
        };
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(
            j,
            r#"{"peak_db":-3.2,"rms_db":-24.8,"clips":0,"signal":true}"#
        );
    }
}
