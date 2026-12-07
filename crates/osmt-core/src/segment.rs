// SPDX-License-Identifier: GPL-3.0-or-later

//! Play-track segments (FR-31): audio files placed on a play track's lane,
//! fixed at a time from the record start or tied to a setlist song, and
//! where they play on a recording's timeline.
//!
//! Where a segment actually played is not stored: playback places segments
//! from their current positions (docs/decisions.md, 2026-12-05), so their
//! timing can be adjusted by reviewing a recording.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::naming;

/// Longest time or offset a segment can have, in seconds (24 h).
pub const MAX_SEGMENT_SECONDS: f64 = 86_400.0;

/// Where a segment plays.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Anchor {
    /// Tied to a setlist song: starts at each start marker of the song,
    /// plus `offset_s` (may be negative: the file starts before the song).
    Tied {
        /// Setlist song ID.
        song: u32,
        /// Seconds from the song's start marker.
        #[serde(default)]
        offset_s: f64,
    },
    /// Fixed: seconds from the record start (of each recording run).
    Fixed {
        /// Seconds from the record start.
        time_s: f64,
    },
}

impl Anchor {
    /// The song a tied segment follows.
    pub fn song(&self) -> Option<u32> {
        match *self {
            Anchor::Tied { song, .. } => Some(song),
            Anchor::Fixed { .. } => None,
        }
    }

    /// The anchor with its time or offset moved by `delta_s` (fixed times
    /// never go below 0).
    pub fn shifted(&self, delta_s: f64) -> Anchor {
        let mut a = *self;
        match &mut a {
            Anchor::Tied { offset_s, .. } => *offset_s += delta_s,
            Anchor::Fixed { time_s } => *time_s += delta_s,
        }
        a.repaired()
    }

    /// Finite, within ±24 h, fixed times at 0 or later, rounded to 0.1 ms.
    pub fn repaired(&self) -> Anchor {
        let clean = |v: f64, min: f64| {
            let v = if v.is_finite() { v } else { 0.0 };
            (v.clamp(min, MAX_SEGMENT_SECONDS) * 10_000.0).round() / 10_000.0
        };
        match *self {
            Anchor::Tied { song, offset_s } => Anchor::Tied {
                song,
                offset_s: clean(offset_s, -MAX_SEGMENT_SECONDS),
            },
            Anchor::Fixed { time_s } => Anchor::Fixed {
                time_s: clean(time_s, 0.0),
            },
        }
    }
}

/// An audio file on a play track's lane (FR-31).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    /// Stable ID, unique in the show.
    pub id: u32,
    /// The play track it is on.
    pub track_id: u32,
    /// The converted media file, relative to the show's folder (the folder
    /// of the `.osmt`), `/`-separated.
    pub file: String,
    /// Where it plays.
    pub anchor: Anchor,
}

// Anchors are repaired to finite values on load and on every edit, so
// equality is reflexive.
impl Eq for Segment {}

impl Segment {
    /// The media file's path under `show_folder`.
    pub fn path(&self, show_folder: &Path) -> PathBuf {
        let mut p = show_folder.to_path_buf();
        for part in self.file.split('/').filter(|s| !s.is_empty()) {
            p.push(part);
        }
        p
    }

    /// The file name without folder and extension, for display.
    pub fn display_name(&self) -> &str {
        let name = self.file.rsplit('/').next().unwrap_or(&self.file);
        name.strip_suffix(".wav").unwrap_or(name)
    }
}

/// Why a segment cannot play (it is kept and shown as unplaced).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unplaced {
    /// Its track no longer exists.
    NoTrack,
    /// Its track is a record track.
    NotPlayTrack,
    /// It is tied to a song that is not in the setlist.
    NoSong,
}

/// Where one segment plays on a recording's timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// Segment ID.
    pub segment: u32,
    /// Play track ID.
    pub track_id: u32,
    /// Media file, relative to the show folder.
    pub file: String,
    /// Timeline sample where the file's first played sample sounds.
    pub at: u64,
    /// Samples skipped at the start of the file (a start before the
    /// timeline or the recording run began).
    pub skip: u64,
    /// Timeline sample where it must stop at the latest: the end of its
    /// recording run (recording stopped there), `None` for the last run.
    pub end: Option<u64>,
}

/// One recording run on a timeline (FR-31, FR-35): from one Record to
/// its stop, splices included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// Timeline sample where its first take starts.
    pub start: u64,
    /// Timeline sample where Record was pressed: after the pre-roll, if
    /// any (FR-35), else `start`. Play tracks sound from here.
    pub pressed: u64,
}

impl Run {
    /// A run without pre-roll, starting at `start`.
    pub fn at(start: u64) -> Self {
        Run {
            start,
            pressed: start,
        }
    }
}

/// Where segments play on a recording's timeline (FR-31): fixed segments
/// at `time_s` from each run's Record press (`runs`, in timeline order),
/// tied segments at each start of their song (`song_starts`: `(song id,
/// timeline sample)`) plus `offset_s`. Nothing sounds before its run's
/// press, and each placement ends where the next run starts. Segments that
/// are unplaced, or whose track is not in `play_tracks`, are left out.
pub fn placements(
    segments: &[Segment],
    play_tracks: &[u32],
    runs: &[Run],
    song_starts: &[(u32, u64)],
    sample_rate: u32,
) -> Vec<Placement> {
    let rate = f64::from(sample_rate);
    let run_of = |t: u64| -> (u64, Option<u64>) {
        let i = runs.partition_point(|r| r.start <= t);
        let start = if i == 0 { 0 } else { runs[i - 1].pressed };
        (start, runs.get(i).map(|r| r.start))
    };
    let mut out = Vec::new();
    for s in segments {
        if !play_tracks.contains(&s.track_id) {
            continue;
        }
        let mut place = |base: u64, offset_s: f64| {
            let (run_start, run_end) = run_of(base);
            let offset = (offset_s * rate).round() as i64;
            let wanted = base as i64 + offset;
            // Nothing sounds before its run started.
            let at = wanted.max(run_start as i64);
            let skip = (at - wanted) as u64;
            let at = at as u64;
            if run_end.is_some_and(|e| at >= e) {
                return;
            }
            out.push(Placement {
                segment: s.id,
                track_id: s.track_id,
                file: s.file.clone(),
                at,
                skip,
                end: run_end,
            });
        };
        match s.anchor {
            Anchor::Fixed { time_s } => {
                for r in runs {
                    place(r.pressed, time_s);
                }
            }
            Anchor::Tied { song, offset_s } => {
                for &(id, at) in song_starts {
                    if id == song {
                        place(at, offset_s);
                    }
                }
            }
        }
    }
    out.sort_by_key(|p| (p.at, p.segment));
    out
}

/// The media folder for a show file: `<show stem> Media/` next to it
/// (FR-31), e.g. `MyTour Media`.
pub fn media_folder_name(show_path: &Path) -> String {
    let stem = show_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = naming::sanitize(&stem);
    if stem.is_empty() {
        "Show Media".to_owned()
    } else {
        format!("{stem} Media")
    }
}

/// A WAV name in `dir` for media named `stem` that does not exist yet:
/// `Intro Stem.wav`, then `Intro Stem 2.wav`… (no media file is ever
/// overwritten). `None` only if 9999 names are taken.
pub fn unique_media_name(dir: &Path, stem: &str) -> Option<String> {
    let stem = naming::sanitize(stem);
    let stem = if stem.is_empty() {
        "Media".to_owned()
    } else {
        stem
    };
    (1..10_000).find_map(|n| {
        let name = if n == 1 {
            format!("{stem}.wav")
        } else {
            format!("{stem} {n}.wav")
        };
        let taken = dir.join(&name).exists() || dir.join(format!("{name}.partial")).exists();
        (!taken).then_some(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: u32 = 1000;

    fn seg(id: u32, track: u32, anchor: Anchor) -> Segment {
        Segment {
            id,
            track_id: track,
            file: format!("Show Media/S{id}.wav"),
            anchor,
        }
    }

    #[test]
    fn anchors_round_trip_and_repair() {
        let fixed: Anchor = serde_json::from_str(r#"{ "time_s": 1.5 }"#).unwrap();
        assert_eq!(fixed, Anchor::Fixed { time_s: 1.5 });
        let tied: Anchor = serde_json::from_str(r#"{ "song": 2 }"#).unwrap();
        assert_eq!(
            tied,
            Anchor::Tied {
                song: 2,
                offset_s: 0.0
            }
        );
        assert_eq!(
            serde_json::to_string(&Anchor::Tied {
                song: 1,
                offset_s: -0.25
            })
            .unwrap(),
            r#"{"song":1,"offset_s":-0.25}"#
        );
        assert_eq!(
            Anchor::Fixed { time_s: -3.0 }.repaired(),
            Anchor::Fixed { time_s: 0.0 }
        );
        assert_eq!(
            Anchor::Fixed { time_s: f64::NAN }.repaired(),
            Anchor::Fixed { time_s: 0.0 }
        );
        assert_eq!(
            Anchor::Fixed { time_s: 1.0 }.shifted(0.0123456),
            Anchor::Fixed { time_s: 1.0123 }
        );
        assert_eq!(
            Anchor::Tied {
                song: 1,
                offset_s: 0.0
            }
            .shifted(-0.01),
            Anchor::Tied {
                song: 1,
                offset_s: -0.01
            }
        );
    }

    #[test]
    fn fixed_segments_play_from_each_run_and_stop_at_its_end() {
        let segs = [seg(1, 10, Anchor::Fixed { time_s: 2.0 })];
        // Runs at 0 and 5 s: 2 s into each, the first ends at 5 s.
        let p = placements(&segs, &[10], &runs(&[0, 5000]), &[], R);
        assert_eq!(
            p.iter().map(|p| (p.at, p.skip, p.end)).collect::<Vec<_>>(),
            [(2000, 0, Some(5000)), (7000, 0, None)]
        );
        // A run shorter than the time: not placed in it.
        let p = placements(&segs, &[10], &runs(&[0, 1000]), &[], R);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].at, 3000);
        // Not a play track (or unavailable): nothing.
        assert!(placements(&segs, &[11], &runs(&[0]), &[], R).is_empty());
    }

    fn runs(starts: &[u64]) -> Vec<Run> {
        starts.iter().map(|&s| Run::at(s)).collect()
    }

    #[test]
    fn fixed_segments_count_from_the_record_press_after_a_pre_roll() {
        // FR-35: the second run has 1 s of pre-roll before Record.
        let segs = [
            seg(1, 10, Anchor::Fixed { time_s: 2.0 }),
            seg(2, 10, Anchor::Fixed { time_s: -0.5 }),
        ];
        let runs = [
            Run::at(0),
            Run {
                start: 5000,
                pressed: 6000,
            },
        ];
        let p = placements(&segs, &[10], &runs, &[], R);
        let got: Vec<_> = p.iter().map(|p| (p.segment, p.at, p.skip, p.end)).collect();
        assert_eq!(
            got,
            [
                (2, 0, 500, Some(5000)),
                (1, 2000, 0, Some(5000)),
                // Nothing sounds in the pre-roll, before the press.
                (2, 6000, 500, None),
                (1, 8000, 0, None),
            ]
        );
    }

    #[test]
    fn tied_segments_follow_every_start_of_their_song() {
        let segs = [
            seg(
                1,
                10,
                Anchor::Tied {
                    song: 3,
                    offset_s: 0.5,
                },
            ),
            seg(
                2,
                10,
                Anchor::Tied {
                    song: 3,
                    offset_s: -2.0,
                },
            ),
            seg(
                3,
                10,
                Anchor::Tied {
                    song: 9,
                    offset_s: 0.0,
                },
            ),
        ];
        let starts = [(3, 4000), (1, 9000), (3, 12_000)];
        let p = placements(&segs, &[10], &runs(&[0, 11_000]), &starts, R);
        let got: Vec<_> = p.iter().map(|p| (p.segment, p.at, p.skip, p.end)).collect();
        assert_eq!(
            got,
            [
                // The −2 s one starts 2 s before the song.
                (2, 2000, 0, Some(11_000)),
                (1, 4500, 0, Some(11_000)),
                // The encore, in the second run, which began at 11 s: the
                // −2 s segment is cut to the run start, its first 1 s skipped.
                (2, 11_000, 1000, None),
                (1, 12_500, 0, None),
            ]
        );
    }

    #[test]
    fn media_names() {
        assert_eq!(
            media_folder_name(Path::new("/shows/MyTour.osmt")),
            "MyTour Media"
        );
        let dir = std::env::temp_dir().join(format!("osmt-media-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            unique_media_name(&dir, "Intro: Stem").as_deref(),
            Some("Intro- Stem.wav")
        );
        std::fs::write(dir.join("Intro- Stem.wav"), b"x").unwrap();
        std::fs::write(dir.join("Intro- Stem 2.wav.partial"), b"x").unwrap();
        assert_eq!(
            unique_media_name(&dir, "Intro: Stem").as_deref(),
            Some("Intro- Stem 3.wav")
        );
        let s = seg(1, 1, Anchor::Fixed { time_s: 0.0 });
        assert_eq!(s.display_name(), "S1");
        assert_eq!(
            s.path(Path::new("base")),
            Path::new("base").join("Show Media").join("S1.wav")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
