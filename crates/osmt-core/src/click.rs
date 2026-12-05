// SPDX-License-Identifier: GPL-3.0-or-later

//! The click (FR-30): its settings in the show config, tempo, and the
//! beat-grid arithmetic the play output uses.
//!
//! Beats are placed on a grid: beat `n` sounds at `anchor + round(n ×
//! period)` frames, computed in `f64` from the grid's anchor every time, so
//! a long show never drifts. A song start whose song has a BPM starts a new
//! grid with beat 1 on the marker's sample; a tempo set by hand (tap, OSC)
//! takes over at the next beat and keeps the bar count.

use serde::{Deserialize, Serialize};

use crate::setlist::{valid_bpm, Setlist, Song};

/// Lowest and highest click level in dBFS.
pub const LEVEL_DB_RANGE: (f64, f64) = (-60.0, 0.0);
/// Default click level in dBFS.
pub const DEFAULT_LEVEL_DB: f64 = -6.0;
/// Tempo used when nothing else gives one.
pub const DEFAULT_BPM: f64 = 120.0;

/// The click's sound (all synthesized, no sample files).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClickSound {
    /// A short sine beep.
    #[default]
    Beep,
    /// A woodblock.
    Woodblock,
    /// A cowbell.
    Cowbell,
    /// A drumstick click.
    Stick,
    /// A closed hi-hat (`"hi-hat"` in JSON).
    HiHat,
}

impl ClickSound {
    /// Every sound, in menu order.
    pub const ALL: [ClickSound; 5] = [
        ClickSound::Beep,
        ClickSound::Woodblock,
        ClickSound::Cowbell,
        ClickSound::Stick,
        ClickSound::HiHat,
    ];

    /// Name for menus.
    pub fn label(self) -> &'static str {
        match self {
            ClickSound::Beep => "Beep",
            ClickSound::Woodblock => "Woodblock",
            ClickSound::Cowbell => "Cowbell",
            ClickSound::Stick => "Stick",
            ClickSound::HiHat => "Hi-hat",
        }
    }

    /// Position in [`ALL`](Self::ALL).
    pub fn index(self) -> usize {
        self as usize
    }

    /// The sound at a position in [`ALL`](Self::ALL) (the first if out of range).
    pub fn from_index(i: usize) -> ClickSound {
        Self::ALL.get(i).copied().unwrap_or_default()
    }
}

/// Click settings in the show config (`click`, v2). Whether the click is
/// on is not saved: it is always off when a show opens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClickSettings {
    /// The play track it is mixed into.
    pub track_id: u32,
    /// Its sound.
    #[serde(default)]
    pub sound: ClickSound,
    /// Accent on beat 1 (a higher, louder click).
    #[serde(default = "yes")]
    pub accent: bool,
    /// Level in dBFS ([`LEVEL_DB_RANGE`]).
    #[serde(default = "default_level")]
    pub level_db: f64,
}

// Levels are kept finite by `repair` (on load and on every edit).
impl Eq for ClickSettings {}

fn yes() -> bool {
    true
}

fn default_level() -> f64 {
    DEFAULT_LEVEL_DB
}

impl ClickSettings {
    /// Default settings on a track: beep, accent, −6 dB.
    pub fn new(track_id: u32) -> Self {
        ClickSettings {
            track_id,
            sound: ClickSound::default(),
            accent: true,
            level_db: DEFAULT_LEVEL_DB,
        }
    }

    /// Level finite, within [`LEVEL_DB_RANGE`], rounded to 0.1 dB.
    pub fn repair(&mut self) {
        let l = if self.level_db.is_finite() {
            self.level_db
        } else {
            DEFAULT_LEVEL_DB
        };
        self.level_db = (l.clamp(LEVEL_DB_RANGE.0, LEVEL_DB_RANGE.1) * 10.0).round() / 10.0;
    }

    /// The level as a linear gain.
    pub fn gain(&self) -> f32 {
        10f64.powf(self.level_db / 20.0) as f32
    }
}

/// A click tempo: beats per minute and beats per bar (the time
/// signature's upper number; the BPM counts its note value).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tempo {
    /// Beats per minute.
    pub bpm: f64,
    /// Beats per bar (1 = no bars: every beat is beat 1).
    pub beats_per_bar: u32,
}

impl Default for Tempo {
    /// 120 BPM in 4/4.
    fn default() -> Self {
        Tempo {
            bpm: DEFAULT_BPM,
            beats_per_bar: 4,
        }
    }
}

impl Tempo {
    /// A tempo if `bpm` is valid; `beats_per_bar` is clamped to 1–32.
    pub fn new(bpm: f64, beats_per_bar: u32) -> Option<Tempo> {
        valid_bpm(bpm).then_some(Tempo {
            bpm,
            beats_per_bar: beats_per_bar.clamp(1, 32),
        })
    }

    /// A song's tempo, if it has a BPM (time signature 4/4 if none).
    pub fn of_song(song: &Song) -> Option<Tempo> {
        Tempo::new(song.bpm?, u32::from(song.time_signature()[0]))
    }

    /// Frames between beats at `sample_rate`.
    pub fn period_frames(&self, sample_rate: u32) -> f64 {
        f64::from(sample_rate) * 60.0 / self.bpm
    }
}

/// The frame of beat `n` of a grid starting at `anchor` with `period`
/// frames per beat.
pub fn beat_frame(anchor: u64, period: f64, n: u64) -> u64 {
    anchor + (n as f64 * period).round() as u64
}

/// The first beat of a grid at or after `frame`.
pub fn next_beat(anchor: u64, period: f64, frame: u64) -> u64 {
    if frame <= anchor || period <= 0.0 {
        return 0;
    }
    let mut n = ((frame - anchor) as f64 / period).floor() as u64;
    while n > 0 && beat_frame(anchor, period, n - 1) >= frame {
        n -= 1;
    }
    while beat_frame(anchor, period, n) < frame {
        n += 1;
    }
    n
}

/// The tempo the click starts with when switched on away from a song with
/// a BPM: the current song's, else the next song's, else the last tempo
/// used, else 120 BPM in 4/4.
pub fn initial_tempo(
    setlist: Option<&Setlist>,
    current: Option<u32>,
    next: Option<u32>,
    last: Option<Tempo>,
) -> Tempo {
    let of = |id: Option<u32>| {
        let song = setlist?.song(id?)?;
        Tempo::of_song(song)
    };
    of(current)
        .or_else(|| of(next))
        .or(last)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_repair() {
        let c: ClickSettings = serde_json::from_str(
            r#"{ "track_id": 41, "sound": "woodblock", "accent": true, "level_db": -6.0 }"#,
        )
        .unwrap();
        assert_eq!(c.sound, ClickSound::Woodblock);
        let c: ClickSettings = serde_json::from_str(r#"{ "track_id": 3 }"#).unwrap();
        assert_eq!(c, ClickSettings::new(3));
        assert_eq!(
            serde_json::to_string(&ClickSound::HiHat).unwrap(),
            r#""hi-hat""#
        );
        let mut c = ClickSettings::new(1);
        c.level_db = f64::NAN;
        c.repair();
        assert_eq!(c.level_db, DEFAULT_LEVEL_DB);
        c.level_db = 12.0;
        c.repair();
        assert_eq!(c.level_db, 0.0);
        assert!((c.gain() - 1.0).abs() < 1e-6);
        for (i, s) in ClickSound::ALL.iter().enumerate() {
            assert_eq!(ClickSound::from_index(i), *s);
            assert_eq!(s.index(), i);
        }
    }

    #[test]
    fn beats_are_exact_and_do_not_drift() {
        // 128 BPM at 48 kHz: 22 500 frames per beat.
        let t = Tempo::new(128.0, 4).unwrap();
        let p = t.period_frames(48_000);
        assert_eq!(p, 22_500.0);
        assert_eq!(beat_frame(1000, p, 3), 1000 + 67_500);
        // An awkward period: an hour of beats stays on the rounded grid.
        let p = Tempo::new(123.0, 4).unwrap().period_frames(44_100);
        let n = 123 * 60;
        assert_eq!(
            beat_frame(0, p, n),
            (n as f64 * 44_100.0 * 60.0 / 123.0).round() as u64
        );
        assert_eq!(next_beat(100, 10.0, 100), 0);
        assert_eq!(next_beat(100, 10.0, 50), 0);
        assert_eq!(next_beat(100, 10.0, 101), 1);
        assert_eq!(next_beat(100, 10.0, 110), 1);
        assert_eq!(next_beat(100, 10.0, 111), 2);
        let p = 1000.0 / 3.0;
        for f in 0..3000 {
            let n = next_beat(0, p, f);
            assert!(beat_frame(0, p, n) >= f);
            assert!(n == 0 || beat_frame(0, p, n - 1) < f);
        }
    }

    #[test]
    fn tempo_rules() {
        assert!(Tempo::new(10.0, 4).is_none());
        assert_eq!(Tempo::new(90.0, 0).unwrap().beats_per_bar, 1);
        let mut l = Setlist::default();
        let a = l.add("A");
        let b = l.add("B");
        let c = l.add("C");
        l.songs[1].bpm = Some(140.0);
        l.songs[1].time_sig = Some([6, 8]);
        l.songs[2].bpm = Some(90.0);
        let last = Tempo::new(100.0, 3);
        let t = |cur, next| initial_tempo(Some(&l), cur, next, last);
        assert_eq!(t(Some(c), Some(b)).bpm, 90.0, "the current song's");
        let tb = t(Some(a), Some(b));
        assert_eq!(
            (tb.bpm, tb.beats_per_bar),
            (140.0, 6),
            "else the next song's"
        );
        assert_eq!(t(Some(a), None).bpm, 100.0, "else the last one used");
        assert_eq!(initial_tempo(None, None, None, None), Tempo::default());
    }
}
