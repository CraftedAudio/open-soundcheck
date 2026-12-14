// SPDX-License-Identifier: GPL-3.0-or-later

//! Bouncing the stereo mix (FR-42): what is rendered into which files, with
//! which names and tags. The rendering itself is in `osmt-engine`.
//!
//! A bounce is one or more **items**, each a range of the session timeline
//! that becomes one file: the whole recording, the selection, each song
//! (from its song start marker to its song end marker, else to the next
//! song start, else to the end), or each marker-to-marker section.

use chrono::{DateTime, Local, NaiveDateTime};
use serde::{Deserialize, Serialize};

use crate::naming::sanitize;
use crate::{MarkerKind, Session};

/// Default loudness target (FR-42).
pub const DEFAULT_TARGET_LUFS: f64 = -16.0;
/// Loudness targets the user can choose (FR-42).
pub const TARGET_LUFS_RANGE: (f64, f64) = (-23.0, -9.0);
/// Highest true peak of a normalized bounce (FR-42).
pub const MAX_TRUE_PEAK_DBTP: f64 = -1.0;
/// The encoder named in the tags.
pub const ENCODER: &str = "Open Soundcheck MT";
/// MP3 bit rates offered (FR-42), kbps, constant bit rate.
pub const MP3_BITRATES: [u16; 4] = [128, 192, 256, 320];
/// Default MP3 bit rate (FR-42).
pub const DEFAULT_MP3_KBPS: u16 = 256;
/// Highest sample rate of an MP3 bounce: above it, the mix is resampled
/// to this rate (FR-42).
pub const MAX_MP3_RATE: u32 = 48_000;
/// Longest file stem of a bounced file, so the full name stays under the
/// 255-byte limit of common file systems with room for `.part`.
const MAX_STEM_BYTES: usize = 200;

/// What a bounce covers (FR-42).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BounceRange {
    /// The whole recording, as one file.
    #[default]
    Whole,
    /// A timeline range (the selection, FR-24): `start..end` samples.
    Selection {
        /// First timeline sample.
        start: u64,
        /// One past the last timeline sample.
        end: u64,
    },
    /// One file per song.
    Songs,
    /// One file per marker-to-marker section.
    Sections,
}

/// File format of a bounce (FR-42).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BounceFormat {
    /// MP3 (LAME), constant bit rate, joint stereo, with a LAME/Xing
    /// header for gapless playback and ID3v2.3 tags.
    #[default]
    Mp3,
    /// 24-bit FLAC.
    Flac,
    /// 24-bit stereo WAV with a BWF time reference.
    Wav,
}

impl BounceFormat {
    /// Every format, in menu order.
    pub const ALL: [BounceFormat; 3] = [BounceFormat::Mp3, BounceFormat::Flac, BounceFormat::Wav];

    /// File extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            BounceFormat::Mp3 => "mp3",
            BounceFormat::Wav => "wav",
            BounceFormat::Flac => "flac",
        }
    }

    /// Name for menus.
    pub fn label(self) -> &'static str {
        match self {
            BounceFormat::Mp3 => "MP3",
            BounceFormat::Flac => "FLAC (24-bit)",
            BounceFormat::Wav => "WAV (24-bit)",
        }
    }

    /// Parses `mp3`, `wav` or `flac` (any case).
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "mp3" => Some(BounceFormat::Mp3),
            "wav" => Some(BounceFormat::Wav),
            "flac" => Some(BounceFormat::Flac),
            _ => None,
        }
    }

    /// The sample rate a bounce of a `rate` recording is written at: kept,
    /// except MP3 above [`MAX_MP3_RATE`].
    pub fn output_rate(self, rate: u32) -> u32 {
        match self {
            BounceFormat::Mp3 if rate > MAX_MP3_RATE => MAX_MP3_RATE,
            _ => rate,
        }
    }
}

/// The nearest offered MP3 bit rate.
pub fn clean_mp3_kbps(kbps: u16) -> u16 {
    MP3_BITRATES
        .into_iter()
        .min_by_key(|&b| b.abs_diff(kbps))
        .unwrap_or(DEFAULT_MP3_KBPS)
}

/// How a bounce is made (FR-42).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BounceSettings {
    /// What is bounced.
    pub range: BounceRange,
    /// File format.
    pub format: BounceFormat,
    /// MP3 bit rate in kbps, one of [`MP3_BITRATES`].
    pub mp3_kbps: u16,
    /// Loudness target in LUFS when normalizing; `None`: the master level
    /// and the stereo mix's safety limiter instead.
    pub normalize: Option<f64>,
    /// Include the click: the click's play track plays its printed file
    /// where it has one (decision 2026-12-09).
    pub include_click: bool,
    /// Each track's channel strip as in the stereo mix (FR-48).
    pub strips: bool,
}

impl Default for BounceSettings {
    fn default() -> Self {
        BounceSettings {
            range: BounceRange::Whole,
            format: BounceFormat::Mp3,
            mp3_kbps: DEFAULT_MP3_KBPS,
            normalize: Some(DEFAULT_TARGET_LUFS),
            include_click: false,
            strips: true,
        }
    }
}

/// A loudness target clamped to [`TARGET_LUFS_RANGE`] (NaN: the default).
pub fn clean_target_lufs(lufs: f64) -> f64 {
    if lufs.is_nan() {
        return DEFAULT_TARGET_LUFS;
    }
    lufs.clamp(TARGET_LUFS_RANGE.0, TARGET_LUFS_RANGE.1)
}

/// One file of a bounce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BounceItem {
    /// Song or section number (1-based), for the file name and the track
    /// tag; `None` for the whole recording and the selection.
    pub number: Option<u32>,
    /// Title tag.
    pub title: String,
    /// First timeline sample.
    pub start: u64,
    /// One past the last timeline sample.
    pub end: u64,
    /// File name without extension, sanitized (`01 Opener`).
    pub stem: String,
}

/// Tags of a bounced file (FR-42).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BounceTags {
    /// Title: the song, section or `<show name> <date>`.
    pub title: String,
    /// Album: `<show name> <date>`.
    pub album: String,
    /// Track number (song or section order).
    pub track: Option<u32>,
    /// The show's date, `yyyy-mm-dd`.
    pub date: String,
    /// Always [`ENCODER`].
    pub encoder: String,
}

impl Session {
    /// The local date the recording started (`yyyy-mm-dd`), from its first
    /// take; `None` without takes or with an unreadable time.
    pub fn local_date(&self) -> Option<String> {
        let first = self.takes.first()?;
        let t = DateTime::parse_from_rfc3339(&first.started_at).ok()?;
        Some(t.with_timezone(&Local).format("%Y-%m-%d").to_string())
    }

    /// `<show name> <date>`: the album tag, and the title of a whole or
    /// selection bounce.
    pub fn bounce_album(&self) -> String {
        let name = self.show.name.trim();
        let name = if name.is_empty() { "Show" } else { name };
        match self.local_date() {
            Some(d) => format!("{name} {d}"),
            None => name.to_owned(),
        }
    }

    /// The tags of `item`.
    pub fn bounce_tags(&self, item: &BounceItem) -> BounceTags {
        BounceTags {
            title: item.title.clone(),
            album: self.bounce_album(),
            track: item.number,
            date: self.local_date().unwrap_or_default(),
            encoder: ENCODER.to_owned(),
        }
    }

    /// Songs played, as `(song id, start, end)` in timeline order: from each
    /// song start marker to its song end marker (the first after it, before
    /// the next song start, for the same song or none), else to the next
    /// song start, else to the end of the recording.
    pub fn song_ranges(&self) -> Vec<(u32, u64, u64)> {
        let end = self.timeline_length();
        let starts = self.song_starts();
        let ends: Vec<(Option<u32>, u64)> = self
            .markers
            .iter()
            .filter(|m| m.kind == Some(MarkerKind::SongEnd))
            .filter_map(|m| Some((m.song, self.marker_timeline_position(m)?)))
            .collect();
        starts
            .iter()
            .enumerate()
            .filter_map(|(i, &(song, at))| {
                let next = starts.get(i + 1).map_or(end, |&(_, p)| p);
                let stop = ends
                    .iter()
                    .filter(|&&(s, p)| p > at && p <= next && s.is_none_or(|s| s == song))
                    .map(|&(_, p)| p)
                    .min()
                    .unwrap_or(next)
                    .min(end);
                (at < stop).then_some((song, at, stop))
            })
            .collect()
    }

    /// The files of a bounce of `range`, in track-number order. Empty when
    /// there is nothing to bounce (no recording, no songs, no sections, an
    /// empty selection).
    pub fn bounce_items(&self, range: BounceRange) -> Vec<BounceItem> {
        let end = self.timeline_length();
        let album = self.bounce_album();
        let whole = |title: String, start: u64, stop: u64| -> Vec<BounceItem> {
            if start >= stop {
                return Vec::new();
            }
            vec![BounceItem {
                number: None,
                stem: file_stem(None, &title),
                title,
                start,
                end: stop,
            }]
        };
        let numbered = |list: Vec<(String, u64, u64)>| -> Vec<BounceItem> {
            let width = if list.len() > 99 { 3 } else { 2 };
            list.into_iter()
                .enumerate()
                .map(|(i, (title, start, stop))| {
                    let n = i as u32 + 1;
                    BounceItem {
                        number: Some(n),
                        stem: file_stem(Some((n, width)), &title),
                        title,
                        start,
                        end: stop,
                    }
                })
                .collect()
        };
        match range {
            BounceRange::Whole => whole(album, 0, end),
            BounceRange::Selection { start, end: stop } => {
                let stop = stop.min(end);
                let rate = self.show.sample_rate;
                let title = format!(
                    "{album} {}-{}",
                    clock_text(start, rate),
                    clock_text(stop, rate)
                );
                whole(title, start, stop)
            }
            BounceRange::Sections => numbered(
                self.marker_sections()
                    .into_iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let title = s
                            .name
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| format!("Section {}", i + 1));
                        (title, s.start, s.end)
                    })
                    .collect(),
            ),
            BounceRange::Songs => numbered(self.songs_in_setlist_order()),
        }
    }

    /// Song ranges as `(title, start, end)`, in setlist order (a song played
    /// twice in timeline order, the second titled `Name (2)`); songs no
    /// longer in the setlist follow, named after their marker.
    fn songs_in_setlist_order(&self) -> Vec<(String, u64, u64)> {
        let setlist = self.show.setlist.as_ref();
        let index = |id: u32| {
            setlist
                .and_then(|s| s.songs.iter().position(|song| song.id == id))
                .unwrap_or(usize::MAX)
        };
        let mut ranges = self.song_ranges();
        ranges.sort_by_key(|&(id, at, _)| (index(id), at));
        let mut seen: Vec<(u32, u32)> = Vec::new();
        ranges
            .into_iter()
            .map(|(id, at, stop)| {
                let name = setlist
                    .and_then(|s| s.song(id))
                    .map(|s| s.name.clone())
                    .or_else(|| self.song_marker_name(id, at))
                    .unwrap_or_else(|| format!("Song {id}"));
                let count = match seen.iter_mut().find(|(s, _)| *s == id) {
                    Some((_, c)) => {
                        *c += 1;
                        *c
                    }
                    None => {
                        seen.push((id, 1));
                        1
                    }
                };
                let title = if count > 1 {
                    format!("{name} ({count})")
                } else {
                    name
                };
                (title, at, stop)
            })
            .collect()
    }

    /// Name of the song start marker of `song` at `at`.
    fn song_marker_name(&self, song: u32, at: u64) -> Option<String> {
        self.markers
            .iter()
            .find(|m| {
                m.kind == Some(MarkerKind::SongStart)
                    && m.song == Some(song)
                    && self.marker_timeline_position(m) == Some(at)
            })
            .map(|m| m.name.clone())
    }
}

/// `h-mm-ss` of a timeline position (a file-name-safe clock).
fn clock_text(samples: u64, rate: u32) -> String {
    let s = samples / u64::from(rate.max(1));
    format!("{}-{:02}-{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// `NN Title` (or `Title`), sanitized like a track file name (FR-05) and
/// shortened; never empty.
fn file_stem(number: Option<(u32, usize)>, title: &str) -> String {
    let mut stem = sanitize(title);
    if stem.len() > MAX_STEM_BYTES {
        let mut end = MAX_STEM_BYTES;
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        stem = sanitize(&stem[..end]);
    }
    if stem.is_empty() {
        stem = "Mix".to_owned();
    }
    match number {
        Some((n, width)) => format!("{n:0width$} {stem}"),
        None => stem,
    }
}

/// Name of a new bounce folder: `Mix yyyy-mm-dd hh-mm` (local time).
pub fn bounce_folder_name(at: NaiveDateTime) -> String {
    format!("Mix {}", at.format("%Y-%m-%d %H-%M"))
}

/// [`bounce_folder_name`] for the current local time.
pub fn bounce_folder_name_now() -> String {
    bounce_folder_name(Local::now().naive_local())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_are_numbered_and_sanitized() {
        assert_eq!(file_stem(Some((1, 2)), "Opener"), "01 Opener");
        assert_eq!(file_stem(Some((7, 3)), "A/B: C?"), "007 A-B- C-");
        assert_eq!(file_stem(None, " ..."), "Mix");
        assert!(file_stem(None, &"x".repeat(400)).len() <= MAX_STEM_BYTES);
        assert_eq!(clock_text(48_000 * 3_725, 48_000), "1-02-05");
    }

    #[test]
    fn folder_names_use_the_local_minute() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 9)
            .and_then(|d| d.and_hms_opt(21, 5, 59))
            .unwrap();
        assert_eq!(bounce_folder_name(at), "Mix 2026-12-09 21-05");
    }

    /// One 100 s take with song markers `(position s, kind, song)`.
    fn session(marks: &[(u64, MarkerKind, u32)]) -> Session {
        let mut show = crate::ShowConfig::new("Tour", 2).unwrap();
        let mut l = crate::Setlist::default();
        let a = l.add("A");
        let b = l.add("B");
        assert_eq!((a, b), (1, 2));
        show.setlist = Some(l);
        let mut s = Session::new(show, None);
        s.takes.push(crate::Take {
            id: 1,
            name: None,
            started_at: "2026-12-09T20:00:00Z".into(),
            start_sample: 0,
            length_samples: 100 * 48_000,
            folder: "Audio/T001".into(),
            spliced: false,
            pre_roll_samples: 0,
            files: Vec::new(),
        });
        for &(at, kind, song) in marks {
            s.add_marker_with(crate::NewMarker {
                take: 1,
                position_samples: at * 48_000,
                name: format!("m{at}"),
                source: crate::MarkerSource::Manual,
                kind: Some(kind),
                song: Some(song),
                tempo: None,
                via: None,
                mix: None,
            })
            .unwrap();
        }
        s
    }

    #[test]
    fn song_ranges_follow_their_end_markers() {
        use MarkerKind::{SongEnd, SongStart};
        let k = 48_000;
        // A's end marker for another song does not end A; B plays twice; a
        // song no longer in the setlist (9) comes last, named after its
        // marker.
        let s = session(&[
            (10, SongStart, 1),
            (20, SongEnd, 2),
            (30, SongStart, 2),
            (40, SongEnd, 2),
            (50, SongStart, 9),
            (60, SongStart, 2),
        ]);
        assert_eq!(
            s.song_ranges(),
            [
                (1, 10 * k, 30 * k),
                (2, 30 * k, 40 * k),
                (9, 50 * k, 60 * k),
                (2, 60 * k, 100 * k)
            ]
        );
        let items = s.bounce_items(BounceRange::Songs);
        let stems: Vec<&str> = items.iter().map(|i| i.stem.as_str()).collect();
        assert_eq!(stems, ["01 A", "02 B", "03 B (2)", "04 m50"]);
        assert_eq!(items[3].number, Some(4));
        let tags = s.bounce_tags(&items[1]);
        assert_eq!(tags.track, Some(2));
        assert!(tags.album.starts_with("Tour 2026-12-"));
        assert_eq!(tags.encoder, ENCODER);
        // No songs, an empty selection: nothing to bounce.
        let empty = session(&[]);
        assert!(empty.bounce_items(BounceRange::Songs).is_empty());
        assert!(empty
            .bounce_items(BounceRange::Selection { start: 5, end: 5 })
            .is_empty());
        assert_eq!(empty.bounce_items(BounceRange::Whole).len(), 1);
    }

    #[test]
    fn targets_are_clamped() {
        assert_eq!(clean_target_lufs(-30.0), -23.0);
        assert_eq!(clean_target_lufs(-3.0), -9.0);
        assert_eq!(clean_target_lufs(f64::NAN), DEFAULT_TARGET_LUFS);
        assert_eq!(clean_target_lufs(-14.0), -14.0);
        assert_eq!(BounceFormat::parse("FLAC"), Some(BounceFormat::Flac));
        assert_eq!(BounceFormat::parse("mp4"), None);
        assert_eq!(BounceFormat::parse("Mp3"), Some(BounceFormat::Mp3));
        assert_eq!(BounceFormat::Mp3.output_rate(96_000), 48_000);
        assert_eq!(BounceFormat::Mp3.output_rate(44_100), 44_100);
        assert_eq!(BounceFormat::Flac.output_rate(96_000), 96_000);
        assert_eq!(clean_mp3_kbps(250), 256);
        assert_eq!(clean_mp3_kbps(0), 128);
        assert_eq!(
            serde_json::to_string(&BounceFormat::Mp3).unwrap(),
            r#""mp3""#
        );
    }
}
