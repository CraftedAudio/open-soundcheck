// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-channel input meters (FR-11).
//!
//! [`Meters`] is shared between the audio callback (writer) and one UI
//! reader through atomics only (NFR-01). The callback records each block's
//! peak; the reader takes the peak since its last read. A second set of
//! peaks is kept for Preflight's listening (FR-45) and a third for the
//! schedule's signal and silence (FR-46), so neither takes peaks away from
//! the meters on screen or from each other. [`MeterReader`] turns
//! those readings into display values with peak hold, fall-off and clip.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// A sample at or above this magnitude counts as clipping. Catches the
/// largest positive integer codes (e.g. 32767/32768 for 16-bit), which are
/// just below 1.0.
pub const CLIP_LEVEL: f32 = 0.9999;
/// Lowest level shown, in dBFS; silence reads as this.
pub const MIN_DB: f32 = -120.0;

/// Lock-free per-channel peak and clip state.
#[derive(Debug)]
pub struct Meters {
    peaks: Box<[AtomicU32]>,
    clips: Box<[AtomicBool]>,
    listen: Box<[AtomicU32]>,
    watch: Box<[AtomicU32]>,
}

impl Meters {
    /// Meters for `channels` channels, all silent.
    pub fn new(channels: usize) -> Self {
        Meters {
            peaks: (0..channels).map(|_| AtomicU32::new(0)).collect(),
            clips: (0..channels).map(|_| AtomicBool::new(false)).collect(),
            listen: (0..channels).map(|_| AtomicU32::new(0)).collect(),
            watch: (0..channels).map(|_| AtomicU32::new(0)).collect(),
        }
    }

    /// Number of channels.
    pub fn channels(&self) -> usize {
        self.peaks.len()
    }

    /// Records a block peak (absolute value) for a 0-based channel.
    /// Real-time safe: atomics only.
    #[inline]
    pub fn record(&self, channel: usize, peak: f32) {
        if let (Some(p), Some(c)) = (self.peaks.get(channel), self.clips.get(channel)) {
            // For non-negative floats the bit pattern orders like the value,
            // so an integer max is a float max. NaN is never > 0.0.
            if peak > 0.0 {
                p.fetch_max(peak.to_bits(), Ordering::Relaxed);
                if let Some(l) = self.listen.get(channel) {
                    l.fetch_max(peak.to_bits(), Ordering::Relaxed);
                }
                if let Some(w) = self.watch.get(channel) {
                    w.fetch_max(peak.to_bits(), Ordering::Relaxed);
                }
            }
            if peak >= CLIP_LEVEL {
                c.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Takes the peak recorded since the last call for a 0-based channel
    /// (linear, 0.0 to ~1.0) and resets it. Use from one reader only.
    pub fn take_peak(&self, channel: usize) -> f32 {
        self.peaks
            .get(channel)
            .map_or(0.0, |p| f32::from_bits(p.swap(0, Ordering::Relaxed)))
    }

    /// Takes the peak since the last call for a 0-based channel, for
    /// Preflight's listening (FR-45): independent of
    /// [`take_peak`](Self::take_peak). Use from one reader only.
    pub fn take_listen_peak(&self, channel: usize) -> f32 {
        self.listen
            .get(channel)
            .map_or(0.0, |p| f32::from_bits(p.swap(0, Ordering::Relaxed)))
    }

    /// Takes the peak since the last call for a 0-based channel, for the
    /// schedule's signal and silence (FR-46): independent of the other two.
    /// Use from one reader only.
    pub fn take_watch_peak(&self, channel: usize) -> f32 {
        self.watch
            .get(channel)
            .map_or(0.0, |p| f32::from_bits(p.swap(0, Ordering::Relaxed)))
    }

    /// Whether the channel has clipped since the last [`reset_clips`](Self::reset_clips).
    pub fn clipped(&self, channel: usize) -> bool {
        self.clips
            .get(channel)
            .is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// Clears all clip indicators.
    pub fn reset_clips(&self) {
        for c in self.clips.iter() {
            c.store(false, Ordering::Relaxed);
        }
    }
}

/// Converts a linear magnitude to dBFS, floored at [`MIN_DB`].
pub fn to_db(linear: f32) -> f32 {
    if linear > 0.0 {
        (20.0 * linear.log10()).max(MIN_DB)
    } else {
        MIN_DB
    }
}

/// One channel's display state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterValue {
    /// Current level in dBFS (falls smoothly after a peak).
    pub level_db: f32,
    /// Held peak in dBFS.
    pub hold_db: f32,
    /// Clip indicator (sticky until reset).
    pub clip: bool,
}

#[derive(Debug, Clone, Copy)]
struct HoldState {
    level_db: f32,
    hold_db: f32,
    hold_until: Instant,
}

/// UI-side meter ballistics: peak hold and fall-off. Not real-time code.
#[derive(Debug)]
pub struct MeterReader {
    hold_time: Duration,
    fall_db_per_sec: f32,
    last: Option<Instant>,
    state: Vec<HoldState>,
    values: Vec<MeterValue>,
}

impl MeterReader {
    /// Default peak-hold time.
    pub const DEFAULT_HOLD: Duration = Duration::from_millis(1500);
    /// Default fall-off rate in dB per second.
    pub const DEFAULT_FALL_DB_PER_SEC: f32 = 20.0;

    /// A reader with the default hold time and fall-off.
    pub fn new(channels: usize) -> Self {
        Self::with_ballistics(channels, Self::DEFAULT_HOLD, Self::DEFAULT_FALL_DB_PER_SEC)
    }

    /// A reader with custom hold time and fall-off rate.
    pub fn with_ballistics(channels: usize, hold_time: Duration, fall_db_per_sec: f32) -> Self {
        let now = Instant::now();
        MeterReader {
            hold_time,
            fall_db_per_sec,
            last: None,
            state: vec![
                HoldState {
                    level_db: MIN_DB,
                    hold_db: MIN_DB,
                    hold_until: now,
                };
                channels
            ],
            values: vec![
                MeterValue {
                    level_db: MIN_DB,
                    hold_db: MIN_DB,
                    clip: false,
                };
                channels
            ],
        }
    }

    /// Reads all channels from `meters` at time `now` and returns the
    /// display values (one per channel).
    pub fn update(&mut self, meters: &Meters, now: Instant) -> &[MeterValue] {
        let dt = self
            .last
            .map_or(0.0, |l| now.saturating_duration_since(l).as_secs_f32());
        self.last = Some(now);
        let fall = self.fall_db_per_sec * dt;
        for (ch, (st, v)) in self.state.iter_mut().zip(&mut self.values).enumerate() {
            let peak_db = to_db(meters.take_peak(ch));
            st.level_db = peak_db.max(st.level_db - fall).max(MIN_DB);
            if peak_db >= st.hold_db || now >= st.hold_until {
                st.hold_db = peak_db.max(st.level_db);
                st.hold_until = now + self.hold_time;
            }
            *v = MeterValue {
                level_db: st.level_db,
                hold_db: st.hold_db,
                clip: meters.clipped(ch),
            };
        }
        &self.values
    }

    /// The values from the last [`update`](Self::update).
    pub fn values(&self) -> &[MeterValue] {
        &self.values
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_is_max_since_last_take() {
        let m = Meters::new(2);
        m.record(0, 0.25);
        m.record(0, 0.5);
        m.record(0, 0.1);
        m.record(1, f32::NAN);
        m.record(7, 1.0); // out of range: ignored
        assert_eq!(m.take_peak(0), 0.5);
        assert_eq!(m.take_peak(0), 0.0);
        // Preflight's peaks are kept apart from the screen's.
        assert_eq!(m.take_listen_peak(0), 0.5);
        assert_eq!(m.take_listen_peak(0), 0.0);
        assert_eq!(m.take_watch_peak(0), 0.5);
        assert_eq!(m.take_watch_peak(0), 0.0);
        assert_eq!(m.take_peak(1), 0.0);
        assert_eq!(m.take_peak(7), 0.0);
    }

    #[test]
    fn clip_latches_until_reset() {
        let m = Meters::new(2);
        m.record(1, 0.99);
        assert!(!m.clipped(1));
        m.record(1, 32767.0 / 32768.0);
        m.take_peak(1);
        assert!(m.clipped(1));
        assert!(!m.clipped(0));
        m.reset_clips();
        assert!(!m.clipped(1));
    }

    #[test]
    fn db_conversion() {
        assert_eq!(to_db(1.0), 0.0);
        assert!((to_db(0.5) + 6.0206).abs() < 1e-3);
        assert_eq!(to_db(0.0), MIN_DB);
        assert_eq!(to_db(1e-20), MIN_DB);
    }

    #[test]
    fn hold_and_fall_off() {
        let m = Meters::new(1);
        let mut r = MeterReader::with_ballistics(1, Duration::from_secs(1), 20.0);
        let t0 = Instant::now();
        m.record(0, 1.0); // 0 dBFS
        let v = r.update(&m, t0)[0];
        assert_eq!((v.level_db, v.hold_db), (0.0, 0.0));

        // 0.5 s later, silence: level fell 10 dB, hold still at 0 dB.
        let v = r.update(&m, t0 + Duration::from_millis(500))[0];
        assert!((v.level_db + 10.0).abs() < 1e-3, "{v:?}");
        assert_eq!(v.hold_db, 0.0);

        // After the hold time the hold drops to the current level.
        let v = r.update(&m, t0 + Duration::from_millis(1100))[0];
        assert!((v.level_db + 22.0).abs() < 1e-3, "{v:?}");
        assert_eq!(v.hold_db, v.level_db);
        assert!(v.clip);

        // A new, lower peak above the falling level shows immediately.
        m.record(0, 0.5);
        let v = r.update(&m, t0 + Duration::from_millis(1200))[0];
        assert!((v.level_db + 6.0206).abs() < 1e-3, "{v:?}");
        assert_eq!(r.values().len(), 1);
    }
}
