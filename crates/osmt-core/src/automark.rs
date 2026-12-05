// SPDX-License-Identifier: GPL-3.0-or-later

//! Auto-markers (FR-27): settings and the song start/end detector.
//!
//! The detector is a plain state machine fed with short level windows (the
//! disk writer measures them; SPEC "Auto-markers"). It has no audio code and
//! never sees samples, so it can be tested with synthetic levels.

use serde::{Deserialize, Serialize};

/// Auto-marker settings, stored in the show config (`auto_markers`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoMarkerSettings {
    /// Whether auto-markers are on.
    pub enabled: bool,
    /// Tracks whose level is watched; `None` means all armed tracks.
    pub track_ids: Option<Vec<u32>>,
    /// Level threshold in dBFS (RMS).
    pub threshold_db: f64,
    /// Seconds below the threshold that count as silence between songs.
    pub silence_s: f64,
    /// Seconds above the threshold needed to start a song.
    pub min_sound_s: f64,
    /// Whether to place song end markers.
    pub mark_ends: bool,
}

// Values are always finite: `repair` replaces non-finite ones, and the app
// only sets finite ones, so equality is total.
impl Eq for AutoMarkerSettings {}

/// Allowed threshold range in dBFS.
pub const THRESHOLD_RANGE_DB: (f64, f64) = (-90.0, -6.0);
/// Allowed silence length range in seconds.
pub const SILENCE_RANGE_S: (f64, f64) = (1.0, 600.0);
/// Allowed minimum-sound range in seconds.
pub const MIN_SOUND_RANGE_S: (f64, f64) = (0.05, 30.0);

impl Default for AutoMarkerSettings {
    fn default() -> Self {
        AutoMarkerSettings {
            enabled: false,
            track_ids: None,
            threshold_db: -50.0,
            silence_s: 10.0,
            min_sound_s: 0.5,
            mark_ends: true,
        }
    }
}

impl AutoMarkerSettings {
    /// Brings every value into its allowed range; non-finite values take
    /// their default. Used when loading a (possibly hand-edited) file.
    pub fn repair(&mut self) {
        let d = AutoMarkerSettings::default();
        let fix = |v: f64, (lo, hi): (f64, f64), def: f64| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                def
            }
        };
        self.threshold_db = fix(self.threshold_db, THRESHOLD_RANGE_DB, d.threshold_db);
        self.silence_s = fix(self.silence_s, SILENCE_RANGE_S, d.silence_s);
        self.min_sound_s = fix(self.min_sound_s, MIN_SOUND_RANGE_S, d.min_sound_s);
        if let Some(ids) = &mut self.track_ids {
            ids.sort_unstable();
            ids.dedup();
        }
    }

    /// The threshold as a linear RMS amplitude (1.0 = full scale).
    pub fn threshold_linear(&self) -> f64 {
        10f64.powf(self.threshold_db / 20.0)
    }
}

/// What the detector found. Positions are in the caller's frame count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoEvent {
    /// A song started at this frame (the first window above the threshold).
    SongStart {
        /// Frame of the start.
        at: u64,
    },
    /// The song ended at this frame (where the silence began); found once
    /// the silence has lasted the silence length, so it is in the past.
    SongEnd {
        /// Frame of the end.
        at: u64,
    },
}

/// The detector's state, e.g. for a status display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoState {
    /// Recording started during sound (or just started): waiting for the
    /// first silence before a song start can be found.
    WaitingForSilence,
    /// Silence long enough: the next sound starts a song.
    Silent,
    /// In a song: a long enough silence ends it.
    InSong,
}

/// The song start/end detector (FR-27).
#[derive(Debug, Clone)]
pub struct AutoMarker {
    threshold: f64,
    silence_frames: u64,
    min_sound_frames: u64,
    mark_ends: bool,
    state: AutoState,
    /// First frame of the current run of windows below the threshold.
    below_since: Option<u64>,
    /// First frame of the current run of windows above the threshold.
    above_since: Option<u64>,
}

impl AutoMarker {
    /// A detector for `settings` at `sample_rate`, waiting for silence.
    pub fn new(settings: &AutoMarkerSettings, sample_rate: u32) -> Self {
        let mut s = settings.clone();
        s.repair();
        let frames = |secs: f64| (secs * f64::from(sample_rate)).round().max(1.0) as u64;
        AutoMarker {
            threshold: s.threshold_linear(),
            silence_frames: frames(s.silence_s),
            min_sound_frames: frames(s.min_sound_s),
            mark_ends: s.mark_ends,
            state: AutoState::WaitingForSilence,
            below_since: None,
            above_since: None,
        }
    }

    /// The current state.
    pub fn state(&self) -> AutoState {
        self.state
    }

    /// Feeds one level window: `frames` frames from `first`, with `level`
    /// the RMS amplitude (1.0 = full scale) of the loudest watched track.
    /// Windows must be fed in order without gaps.
    pub fn push_window(&mut self, first: u64, frames: u64, level: f64) -> Option<AutoEvent> {
        let end = first + frames;
        if level >= self.threshold {
            self.below_since = None;
            let since = *self.above_since.get_or_insert(first);
            if self.state == AutoState::Silent && end - since >= self.min_sound_frames {
                self.state = AutoState::InSong;
                self.above_since = None;
                return Some(AutoEvent::SongStart { at: since });
            }
        } else {
            // A short sound while silent (a drum hit, a shout) ends here
            // without a song; the state stays Silent, so the silence already
            // counted stays valid.
            self.above_since = None;
            let since = *self.below_since.get_or_insert(first);
            if end - since >= self.silence_frames {
                match self.state {
                    AutoState::WaitingForSilence => self.state = AutoState::Silent,
                    AutoState::InSong => {
                        self.state = AutoState::Silent;
                        self.above_since = None;
                        if self.mark_ends {
                            return Some(AutoEvent::SongEnd { at: since });
                        }
                    }
                    AutoState::Silent => {}
                }
            }
        }
        None
    }

    /// A song was started some other way (a manual, remote or Go marker):
    /// the detector is now in a song, so it does not mark the same song
    /// again. Returns whether this started a song (the detector was not
    /// already in one).
    pub fn song_started_elsewhere(&mut self) -> bool {
        let started = self.state != AutoState::InSong;
        self.state = AutoState::InSong;
        self.below_since = None;
        self.above_since = None;
        started
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000; // 1 frame = 1 ms, windows of 10 frames
    const WIN: u64 = 10;
    const LOUD: f64 = 0.1; // −20 dBFS
    const QUIET: f64 = 0.0001; // −80 dBFS

    /// Feeds `secs` seconds of `level` starting at `*at`; returns the events.
    fn feed(d: &mut AutoMarker, at: &mut u64, secs: f64, level: f64) -> Vec<AutoEvent> {
        let mut out = Vec::new();
        let end = *at + (secs * f64::from(RATE)) as u64;
        while *at < end {
            out.extend(d.push_window(*at, WIN, level));
            *at += WIN;
        }
        out
    }

    fn detector(f: impl FnOnce(&mut AutoMarkerSettings)) -> AutoMarker {
        let mut s = AutoMarkerSettings {
            enabled: true,
            ..Default::default()
        };
        f(&mut s);
        AutoMarker::new(&s, RATE)
    }

    #[test]
    fn song_start_after_silence_and_end_placed_back_in_time() {
        let mut d = detector(|_| {});
        let mut at = 0;
        assert!(feed(&mut d, &mut at, 12.0, QUIET).is_empty());
        assert_eq!(d.state(), AutoState::Silent);
        // The start is the first loud window, found 0.5 s later.
        let ev = feed(&mut d, &mut at, 60.0, LOUD);
        assert_eq!(ev, [AutoEvent::SongStart { at: 12_000 }]);
        assert_eq!(d.state(), AutoState::InSong);
        // The end is where the silence began, found 10 s later.
        let ev = feed(&mut d, &mut at, 10.0, QUIET);
        assert_eq!(ev, [AutoEvent::SongEnd { at: 72_000 }]);
        assert_eq!(d.state(), AutoState::Silent);
        // The next song needs no further silence.
        let ev = feed(&mut d, &mut at, 1.0, LOUD);
        assert_eq!(ev, [AutoEvent::SongStart { at: 82_000 }]);
    }

    #[test]
    fn short_sounds_and_short_gaps_are_ignored() {
        let mut d = detector(|_| {});
        let mut at = 0;
        feed(&mut d, &mut at, 11.0, QUIET);
        // A 0.3 s drum hit, then quiet again: no song.
        assert!(feed(&mut d, &mut at, 0.3, LOUD).is_empty());
        assert!(feed(&mut d, &mut at, 2.0, QUIET).is_empty());
        assert_eq!(d.state(), AutoState::Silent);
        let start = at;
        assert_eq!(
            feed(&mut d, &mut at, 5.0, LOUD),
            [AutoEvent::SongStart { at: start }]
        );
        // A 9 s gap inside a song (a quiet intro or a pause) does not end it.
        assert!(feed(&mut d, &mut at, 9.0, QUIET).is_empty());
        assert!(feed(&mut d, &mut at, 5.0, LOUD).is_empty());
        assert_eq!(d.state(), AutoState::InSong);
    }

    #[test]
    fn recording_that_starts_mid_song_waits_for_silence() {
        let mut d = detector(|_| {});
        let mut at = 0;
        // Loud from the start: no start marker, and no end either.
        assert!(feed(&mut d, &mut at, 30.0, LOUD).is_empty());
        assert!(feed(&mut d, &mut at, 15.0, QUIET).is_empty());
        assert_eq!(d.state(), AutoState::Silent);
        let start = at;
        assert_eq!(
            feed(&mut d, &mut at, 1.0, LOUD),
            [AutoEvent::SongStart { at: start }]
        );
    }

    #[test]
    fn a_song_started_elsewhere_is_not_marked_again() {
        let mut d = detector(|_| {});
        let mut at = 0;
        feed(&mut d, &mut at, 12.0, QUIET);
        // A manual marker during the silence, then the band starts.
        assert!(d.song_started_elsewhere());
        assert!(!d.song_started_elsewhere(), "already in a song");
        assert!(feed(&mut d, &mut at, 30.0, LOUD).is_empty());
        // The song still ends normally.
        let end = at;
        assert_eq!(
            feed(&mut d, &mut at, 10.0, QUIET),
            [AutoEvent::SongEnd { at: end }]
        );
    }

    #[test]
    fn ends_can_be_switched_off_and_silence_length_set() {
        let mut d = detector(|s| {
            s.mark_ends = false;
            s.silence_s = 3.0;
        });
        let mut at = 0;
        feed(&mut d, &mut at, 3.0, QUIET);
        assert_eq!(d.state(), AutoState::Silent);
        assert_eq!(feed(&mut d, &mut at, 1.0, LOUD).len(), 1);
        assert!(feed(&mut d, &mut at, 3.0, QUIET).is_empty());
        assert_eq!(d.state(), AutoState::Silent, "song over, no end marker");
        assert_eq!(feed(&mut d, &mut at, 1.0, LOUD).len(), 1);
    }

    #[test]
    fn threshold_is_in_dbfs() {
        let mut d = detector(|s| s.threshold_db = -30.0);
        let mut at = 0;
        feed(&mut d, &mut at, 11.0, 0.01); // −40 dBFS: silence at −30
        assert_eq!(d.state(), AutoState::Silent);
        assert!(feed(&mut d, &mut at, 2.0, 0.02).is_empty()); // −34 dBFS
        assert_eq!(feed(&mut d, &mut at, 1.0, 0.05).len(), 1); // −26 dBFS
    }

    #[test]
    fn repair_clamps_and_defaults() {
        let mut s = AutoMarkerSettings {
            threshold_db: f64::NAN,
            silence_s: 0.0,
            min_sound_s: 1e9,
            track_ids: Some(vec![3, 1, 3]),
            ..Default::default()
        };
        s.repair();
        assert_eq!(s.threshold_db, -50.0);
        assert_eq!(s.silence_s, SILENCE_RANGE_S.0);
        assert_eq!(s.min_sound_s, MIN_SOUND_RANGE_S.1);
        assert_eq!(s.track_ids, Some(vec![1, 3]));
    }
}
