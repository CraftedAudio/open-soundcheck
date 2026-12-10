// SPDX-License-Identifier: GPL-3.0-or-later

//! Recording session (`session.json`): show snapshot, device, takes, markers.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::show::ShowConfig;

/// `format` value of a session file.
pub const SESSION_FORMAT: &str = "osmt-session";
/// Session version written by this build.
pub const SESSION_VERSION: u32 = 2;

/// The device a session was recorded on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Host API, e.g. "CoreAudio" or "ASIO".
    pub host: String,
    /// Device name.
    pub name: String,
    /// Input channel count.
    pub channels: u32,
}

/// One audio file of a take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeFile {
    /// Track the file belongs to (playback maps by this, FR-21).
    pub track_id: u32,
    /// File name inside the take folder, e.g. `Kick In_001.wav`.
    pub file: String,
    /// Level statistics measured by the disk writer (FR-44, v0.7); absent
    /// in older recordings and files of a crashed recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<crate::stats::FileStats>,
}

/// One record pass or splice segment (FR-14, FR-23).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Take {
    /// Take number, shared by all its files; never reused.
    pub id: u32,
    /// Optional user name, e.g. the song (FR-14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Start time, RFC 3339 UTC (`2026-12-05T20:01:13Z`).
    pub started_at: String,
    /// Start sample relative to the first take (FR-23).
    pub start_sample: u64,
    /// Length in samples (updated while recording and on stop).
    pub length_samples: u64,
    /// Take folder relative to the recording folder, `/`-separated
    /// (`Audio/T001`).
    pub folder: String,
    /// Whether this take began with a splice (gapless continuation).
    pub spliced: bool,
    /// Samples of the take recorded before Record was pressed (FR-35,
    /// v0.5): the pre-roll, on the first take of a recording only.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub pre_roll_samples: u64,
    /// One file per recorded track.
    pub files: Vec<TakeFile>,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// A session marker (FR-10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    /// Marker ID, unique in the session (also the WAV cue ID).
    pub id: u32,
    /// Take the marker is in.
    pub take: u32,
    /// Position in samples from the start of that take, the same offset as
    /// the cue point in the take's WAV files (docs/decisions.md).
    pub position_samples: u64,
    /// Marker name.
    pub name: String,
    /// Where the marker came from (v2; v1 markers are manual).
    #[serde(default)]
    pub source: MarkerSource,
    /// Song start or end, for markers that mark one (FR-27, FR-29).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<MarkerKind>,
    /// Setlist song ID (FR-29).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub song: Option<u32>,
    /// Tempo of the section starting here (FR-30, v0.5). Set with
    /// [`Session::set_marker_tempo`], which validates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    /// Time signature of that section; only stored with a `bpm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_sig: Option<[u8; 2]>,
    /// How a remote or Go marker arrived (v0.5): `"midi"` for a MIDI
    /// program change (FR-36). An unknown value is dropped on load.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_via"
    )]
    pub via: Option<MarkerVia>,
    /// The section mix from here on (FR-40, v0.6): copied from the song at
    /// a song start, changed by mixer edits in the section. In
    /// `session.json` only, never in a WAV.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mix: Option<crate::MixSnapshot>,
}

/// How a marker arrived, beyond its source (v0.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkerVia {
    /// A MIDI program change (FR-36), stored with source "remote" or "go"
    /// so that versions before 0.5 still load the session.
    Midi,
}

/// `via` values this version does not know are dropped rather than
/// refusing the session (unlike `source`, docs/decisions.md).
fn lenient_via<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<MarkerVia>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value(v).ok()))
}

// BPMs are kept finite by `set_marker_tempo` and `repair_markers`.
impl Eq for Marker {}

impl Marker {
    /// The section tempo set on this marker, if any (FR-30).
    pub fn tempo(&self) -> Option<MarkerTempo> {
        self.bpm.map(|bpm| MarkerTempo {
            bpm,
            time_sig: self.time_sig.unwrap_or([4, 4]),
        })
    }
}

/// A section tempo on a marker (FR-30): BPM and time signature.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkerTempo {
    /// Beats per minute, within [`crate::setlist::BPM_RANGE`].
    pub bpm: f64,
    /// Time signature (beats, note value).
    pub time_sig: [u8; 2],
}

// Built only through `new`, which keeps the BPM finite.
impl Eq for MarkerTempo {}

impl MarkerTempo {
    /// A tempo if `bpm` is valid; an invalid time signature becomes 4/4.
    pub fn new(bpm: f64, time_sig: [u8; 2]) -> Option<Self> {
        let [n, d] = time_sig;
        crate::setlist::valid_bpm(bpm).then(|| Self {
            bpm,
            time_sig: if crate::setlist::valid_time_sig(n, d) {
                time_sig
            } else {
                [4, 4]
            },
        })
    }
}

/// Where a marker came from (session v2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerSource {
    /// The app's Marker button or hotkey, or the command line.
    #[default]
    Manual,
    /// A phone or OSC remote (FR-17).
    Remote,
    /// The auto-marker detector (FR-27).
    Auto,
    /// A console scene recall (FR-28).
    Console,
    /// Go: start the next song (FR-31).
    Go,
}

impl MarkerSource {
    /// Short lower-case label for display, e.g. `auto`.
    pub fn label(self) -> &'static str {
        match self {
            MarkerSource::Manual => "manual",
            MarkerSource::Remote => "remote",
            MarkerSource::Auto => "auto",
            MarkerSource::Console => "console",
            MarkerSource::Go => "go",
        }
    }
}

/// What a marker marks, beyond a plain position (session v2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerKind {
    /// A song starts here.
    SongStart,
    /// A song ends here.
    SongEnd,
}

/// A marker to add with [`Session::add_marker_with`]: everything but its ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMarker {
    /// Take the marker is in.
    pub take: u32,
    /// Position from the start of that take.
    pub position_samples: u64,
    /// Marker name.
    pub name: String,
    /// Where it came from.
    pub source: MarkerSource,
    /// Song start or end, if it marks one.
    pub kind: Option<MarkerKind>,
    /// Setlist song ID.
    pub song: Option<u32>,
    /// Section tempo (FR-30); dropped if invalid.
    pub tempo: Option<MarkerTempo>,
    /// How it arrived (FR-36).
    pub via: Option<MarkerVia>,
    /// Its section mix (FR-40), e.g. a song's, copied at its start.
    pub mix: Option<crate::MixSnapshot>,
}

/// A recording session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    format: String,
    version: u32,
    /// Snapshot of the show config in use; updated if tracks are renamed or
    /// renumbered for this recording (FR-21).
    pub show: ShowConfig,
    /// Device used for recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<DeviceInfo>,
    /// Takes in recording order.
    pub takes: Vec<Take>,
    /// Take selected for playback (FR-14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_take: Option<u32>,
    /// Markers.
    pub markers: Vec<Marker>,
    /// Where the show file was when this was recorded, for finding
    /// play-track media (FR-31, v2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_folder: Option<ShowFolder>,
    /// The other copy of a recording made with a backup folder (FR-32,
    /// v0.4). Information only: neither copy needs the other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupLink>,
}

/// Where the other copy of a recording is (FR-32): `path` in the main copy,
/// `of` in the backup copy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupLink {
    /// In the main copy: the backup copy's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// In the backup copy: the main copy's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<PathBuf>,
}

/// The folder of the `.osmt` used for a recording (session v2): segment
/// files in the show snapshot are relative to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShowFolder {
    /// Absolute path when recorded.
    pub path: PathBuf,
    /// The same folder relative to the recording folder, if there is a
    /// relative path (same drive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative: Option<PathBuf>,
}

impl ShowFolder {
    /// The show folder `show_dir` as seen from `recording_folder`.
    pub fn new(show_dir: &Path, recording_folder: &Path) -> Self {
        ShowFolder {
            path: show_dir.to_path_buf(),
            relative: relative_path(recording_folder, show_dir),
        }
    }

    /// The folder if it exists: `path`, else `relative` from
    /// `recording_folder`.
    pub fn resolve(&self, recording_folder: &Path) -> Option<PathBuf> {
        if self.path.is_dir() {
            return Some(self.path.clone());
        }
        let r = recording_folder.join(self.relative.as_ref()?);
        r.is_dir().then_some(r)
    }
}

/// `to` relative to `from` (both absolute), e.g. `../../Shows/MyTour`;
/// `None` if they share no root (another drive).
fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let a: Vec<Component> = from.components().collect();
    let b: Vec<Component> = to.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if common == 0 {
        return None;
    }
    let mut p = PathBuf::new();
    for c in &a[common..] {
        if matches!(c, Component::Normal(_)) {
            p.push("..");
        }
    }
    for c in &b[common..] {
        p.push(c.as_os_str());
    }
    Some(p)
}

/// A file to play and where to route it (FR-08, FR-21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackFile {
    /// Track the file belongs to.
    pub track_id: u32,
    /// Path relative to the recording folder, `/`-separated.
    pub path: String,
    /// Output channel: the track's current channel number.
    pub channel: u32,
    /// Track muted.
    pub muted: bool,
    /// Track soloed.
    pub solo: bool,
}

impl Session {
    /// A new, empty session for `show` recorded on `device`.
    pub fn new(show: ShowConfig, device: Option<DeviceInfo>) -> Self {
        Session {
            format: SESSION_FORMAT.to_owned(),
            version: SESSION_VERSION,
            show,
            device,
            takes: Vec::new(),
            active_take: None,
            markers: Vec::new(),
            show_folder: None,
            backup: None,
        }
    }

    /// Lowest take number that may be used next: one above the highest take
    /// ever recorded in this session (never reused, FR-14).
    pub fn next_take_number(&self) -> u32 {
        self.takes.iter().map(|t| t.id).max().unwrap_or(0) + 1
    }

    /// Take by number.
    pub fn take(&self, id: u32) -> Option<&Take> {
        self.takes.iter().find(|t| t.id == id)
    }

    /// Appends a take and makes it the active one.
    pub fn add_take(&mut self, take: Take) {
        self.active_take = Some(take.id);
        self.takes.push(take);
    }

    /// Renames a take; an empty name clears it (FR-14).
    pub fn rename_take(&mut self, id: u32, name: &str) -> Result<()> {
        let take = self
            .takes
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(CoreError::UnknownTake(id))?;
        let name = name.trim();
        take.name = (!name.is_empty()).then(|| name.to_owned());
        Ok(())
    }

    /// Adds a marker in `take` at `position_samples` from the take start and
    /// returns its ID.
    pub fn add_marker(&mut self, take: u32, position_samples: u64, name: &str) -> Result<u32> {
        self.add_marker_with(NewMarker {
            take,
            position_samples,
            name: name.to_owned(),
            source: MarkerSource::Manual,
            kind: None,
            song: None,
            tempo: None,
            via: None,
            mix: None,
        })
    }

    /// Adds a marker with its source and kind and returns its ID.
    pub fn add_marker_with(&mut self, m: NewMarker) -> Result<u32> {
        self.take(m.take).ok_or(CoreError::UnknownTake(m.take))?;
        let id = self.markers.iter().map(|m| m.id).max().unwrap_or(0) + 1;
        self.markers.push(Marker {
            id,
            take: m.take,
            position_samples: m.position_samples,
            name: m.name,
            source: m.source,
            kind: m.kind,
            song: m.song,
            bpm: None,
            time_sig: None,
            via: m.via,
            mix: m.mix.map(|mut s| {
                s.repair();
                s
            }),
        });
        if let Some(t) = m.tempo {
            self.set_marker_tempo(id, Some(t));
        }
        Ok(id)
    }

    /// Sets (or with `None`, clears) a marker's section tempo (FR-30).
    /// Returns false for an unknown marker or an invalid BPM; an invalid
    /// time signature is stored as 4/4.
    pub fn set_marker_tempo(&mut self, id: u32, tempo: Option<MarkerTempo>) -> bool {
        let tempo = match tempo {
            Some(t) => match MarkerTempo::new(t.bpm, t.time_sig) {
                Some(t) => Some(t),
                None => return false,
            },
            None => None,
        };
        match self.markers.iter_mut().find(|m| m.id == id) {
            Some(m) => {
                m.bpm = tempo.map(|t| t.bpm);
                m.time_sig = tempo.map(|t| t.time_sig);
                true
            }
            None => false,
        }
    }

    /// The marker that starts the section at timeline position `pos`: the
    /// latest marker at or before it (the highest ID wins a tie). This is the
    /// "current section" of tap tempo (FR-30).
    pub fn section_at(&self, pos: u64) -> Option<&Marker> {
        self.markers
            .iter()
            .filter_map(|m| Some((self.marker_timeline_position(m)?, m)))
            .filter(|(p, _)| *p <= pos)
            .max_by_key(|(p, m)| (*p, m.id))
            .map(|(_, m)| m)
    }

    /// Sets (or with `None`, clears) a marker's section mix (FR-40).
    /// Returns false for an unknown marker.
    pub fn set_marker_mix(&mut self, id: u32, mix: Option<crate::MixSnapshot>) -> bool {
        match self.markers.iter_mut().find(|m| m.id == id) {
            Some(m) => {
                m.mix = mix.map(|mut s| {
                    s.repair();
                    s
                });
                true
            }
            None => false,
        }
    }

    /// The markers with a section mix (FR-40) at their timeline positions,
    /// in order; of markers at one position the highest ID wins, as for
    /// [`section_at`](Self::section_at).
    pub fn mix_sections(&self) -> Vec<(u64, &crate::MixSnapshot)> {
        let mut v: Vec<(u64, u32, &crate::MixSnapshot)> = self
            .markers
            .iter()
            .filter_map(|m| Some((self.marker_timeline_position(m)?, m.id, m.mix.as_ref()?)))
            .collect();
        v.sort_unstable_by_key(|&(p, id, _)| (p, id));
        let mut out: Vec<(u64, &crate::MixSnapshot)> = Vec::with_capacity(v.len());
        for (p, _, s) in v {
            match out.last_mut() {
                Some(last) if last.0 == p => last.1 = s,
                _ => out.push((p, s)),
            }
        }
        out
    }

    /// The marker whose section mix is in effect at timeline position
    /// `pos` (FR-40): the latest marker at or before it with a snapshot;
    /// `None` means the base mix.
    pub fn mix_marker_at(&self, pos: u64) -> Option<&Marker> {
        self.markers
            .iter()
            .filter(|m| m.mix.is_some())
            .filter_map(|m| Some((self.marker_timeline_position(m)?, m)))
            .filter(|(p, _)| *p <= pos)
            .max_by_key(|(p, m)| (*p, m.id))
            .map(|(_, m)| m)
    }

    /// The section mix in effect at `pos` (FR-40); `None`: the base mix.
    pub fn mix_in_effect(&self, pos: u64) -> Option<&crate::MixSnapshot> {
        self.mix_marker_at(pos).and_then(|m| m.mix.as_ref())
    }

    /// Drops invalid marker tempos (after loading): a BPM out of range is
    /// removed with its time signature; a time signature without a BPM is
    /// removed; an invalid one becomes 4/4.
    pub(crate) fn repair_markers(&mut self) {
        for m in &mut self.markers {
            if let Some(s) = &mut m.mix {
                s.repair();
            }
            match m
                .bpm
                .and_then(|b| MarkerTempo::new(b, m.time_sig.unwrap_or([4, 4])))
            {
                Some(t) => {
                    m.bpm = Some(t.bpm);
                    m.time_sig = Some(t.time_sig);
                }
                None => {
                    m.bpm = None;
                    m.time_sig = None;
                }
            }
        }
    }

    /// Renames a marker.
    pub fn rename_marker(&mut self, id: u32, name: &str) -> bool {
        match self.markers.iter_mut().find(|m| m.id == id) {
            Some(m) => {
                m.name = name.to_owned();
                true
            }
            None => false,
        }
    }

    /// Deletes a marker.
    pub fn delete_marker(&mut self, id: u32) -> bool {
        let before = self.markers.len();
        self.markers.retain(|m| m.id != id);
        self.markers.len() != before
    }

    /// A marker's position on the session timeline (takes end to end):
    /// `take.start_sample + position_samples`.
    pub fn marker_timeline_position(&self, marker: &Marker) -> Option<u64> {
        self.take(marker.take)
            .map(|t| t.start_sample + marker.position_samples)
    }

    /// Each recording run (takes not started by a splice), in order: where
    /// its first take starts and where Record was pressed, after the
    /// pre-roll (FR-35). Fixed segments count from the press (FR-31).
    pub fn run_starts(&self) -> Vec<crate::Run> {
        let mut v: Vec<crate::Run> = self
            .takes
            .iter()
            .filter(|t| !t.spliced)
            .map(|t| crate::Run {
                start: t.start_sample,
                pressed: t.start_sample + t.pre_roll_samples,
            })
            .collect();
        v.sort_unstable_by_key(|r| r.start);
        v
    }

    /// Where the show's segments play on this recording's timeline (FR-31),
    /// for play tracks available on `output_channels` outputs.
    pub fn placements(&self, output_channels: u32) -> Vec<crate::Placement> {
        let tracks: Vec<u32> = self
            .show
            .play_tracks(output_channels)
            .iter()
            .map(|t| t.id)
            .collect();
        crate::placements(
            self.show.segments(),
            &tracks,
            &self.run_starts(),
            &self.song_starts(),
            self.show.sample_rate,
        )
    }

    /// Song-start markers that name a setlist song, as `(song id, timeline
    /// sample)` in timeline order (FR-29, FR-30). Feeds [`crate::pacing`]
    /// and [`crate::SetlistCursor::after`].
    pub fn song_starts(&self) -> Vec<(u32, u64)> {
        let mut starts: Vec<(u32, u64)> = self
            .markers
            .iter()
            .filter(|m| m.kind == Some(MarkerKind::SongStart))
            .filter_map(|m| Some((m.song?, self.marker_timeline_position(m)?)))
            .collect();
        starts.sort_by_key(|&(_, at)| at);
        starts
    }

    /// Files to play for `take`, mapped to tracks by `track_id` and routed to
    /// each track's **current** channel in `self.show` (FR-21). Files whose
    /// track no longer exists, or whose channel is above `device_channels`
    /// (FR-22), are skipped.
    pub fn playback_plan(&self, take: u32, device_channels: u32) -> Result<Vec<PlaybackFile>> {
        let t = self.take(take).ok_or(CoreError::UnknownTake(take))?;
        Ok(t.files
            .iter()
            .filter_map(|f| {
                let track = self.show.track(f.track_id)?;
                track.is_available(device_channels).then(|| PlaybackFile {
                    track_id: f.track_id,
                    path: format!("{}/{}", t.folder, f.file),
                    channel: track.channel,
                    muted: track.muted,
                    solo: track.solo,
                })
            })
            .collect())
    }

    // ------------------------------------------------- timeline (FR-09, FR-12)

    /// Length of the session timeline in samples: the end of the latest take.
    /// Takes are laid end to end by their `start_sample` (FR-23).
    pub fn timeline_length(&self) -> u64 {
        self.takes
            .iter()
            .map(|t| t.start_sample + t.length_samples)
            .max()
            .unwrap_or(0)
    }

    /// Timeline range `[start, end)` of a take.
    pub fn take_range(&self, take: u32) -> Option<(u64, u64)> {
        self.take(take)
            .map(|t| (t.start_sample, t.start_sample + t.length_samples))
    }

    /// The take covering timeline position `pos`, if any.
    pub fn take_at(&self, pos: u64) -> Option<&Take> {
        self.takes
            .iter()
            .find(|t| pos >= t.start_sample && pos < t.start_sample + t.length_samples)
    }

    /// Marker timeline positions, sorted, without duplicates.
    pub fn marker_positions(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self
            .markers
            .iter()
            .filter_map(|m| self.marker_timeline_position(m))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// First marker strictly after `pos` (FR-09 next marker).
    pub fn next_marker(&self, pos: u64) -> Option<u64> {
        self.marker_positions().into_iter().find(|&m| m > pos)
    }

    /// Last marker strictly before `pos` (FR-09 previous marker).
    pub fn prev_marker(&self, pos: u64) -> Option<u64> {
        self.marker_positions().into_iter().rev().find(|&m| m < pos)
    }

    /// The section between the markers around `pos`, for "loop between two
    /// markers" (FR-09): from the last marker at or before `pos` (or 0) to
    /// the next marker after it (or the end of the timeline).
    pub fn marker_section(&self, pos: u64) -> (u64, u64) {
        let marks = self.marker_positions();
        let start = marks
            .iter()
            .rev()
            .find(|&&m| m <= pos)
            .copied()
            .unwrap_or(0);
        let end = marks
            .iter()
            .find(|&&m| m > start)
            .copied()
            .unwrap_or_else(|| self.timeline_length());
        (start, end.max(start))
    }

    /// Format and version as read from or written to disk.
    pub(crate) fn header(&self) -> (&str, u32) {
        (&self.format, self.version)
    }
}

/// Formats `at` as RFC 3339 UTC with second precision, e.g.
/// `2026-12-05T20:01:13Z`. Times before 1970 map to the epoch.
pub fn rfc3339_utc(at: SystemTime) -> String {
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let sod = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        sod / 3600,
        (sod / 60) % 60,
        sod % 60
    )
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian
/// (Howard Hinnant's `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn rfc3339() {
        assert_eq!(rfc3339_utc(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            rfc3339_utc(UNIX_EPOCH + Duration::from_secs(1_796_500_873)),
            "2026-12-05T20:01:13Z"
        );
    }

    fn take(id: u32, start: u64, files: &[(u32, &str)]) -> Take {
        Take {
            id,
            name: None,
            started_at: "2026-12-05T20:01:13Z".into(),
            start_sample: start,
            length_samples: 0,
            folder: format!("Audio/T{id:03}"),
            spliced: false,
            pre_roll_samples: 0,
            files: files
                .iter()
                .map(|&(track_id, f)| TakeFile {
                    track_id,
                    file: f.into(),
                    stats: None,
                })
                .collect(),
        }
    }

    #[test]
    fn markers_are_take_relative() {
        let mut s = Session::new(ShowConfig::new("x", 2).unwrap(), None);
        s.add_take(take(1, 0, &[]));
        s.add_take(take(2, 1_000_000, &[]));
        assert_eq!(s.active_take, Some(2));
        let id = s.add_marker(2, 480_000, "Song 2").unwrap();
        let m = s.markers.iter().find(|m| m.id == id).unwrap().clone();
        assert_eq!(s.marker_timeline_position(&m), Some(1_480_000));
        assert!(s.add_marker(9, 0, "x").is_err());
        assert!(s.rename_marker(id, "Song Two"));
        assert_eq!(s.markers[0].name, "Song Two");
        assert!(s.delete_marker(id));
        assert!(!s.delete_marker(id));
    }

    #[test]
    fn take_rename_and_next_number() {
        let mut s = Session::new(ShowConfig::new("x", 1).unwrap(), None);
        assert_eq!(s.next_take_number(), 1);
        s.add_take(take(1, 0, &[]));
        s.add_take(take(4, 0, &[]));
        assert_eq!(s.next_take_number(), 5);
        s.rename_take(4, " Song 1 ").unwrap();
        assert_eq!(s.take(4).unwrap().name.as_deref(), Some("Song 1"));
        s.rename_take(4, "").unwrap();
        assert_eq!(s.take(4).unwrap().name, None);
        assert!(s.rename_take(2, "x").is_err());
    }

    #[test]
    fn playback_routes_by_track_id_to_current_channel() {
        let mut show = ShowConfig::new("x", 3).unwrap();
        show.rename(1, "Kick").unwrap();
        let mut s = Session::new(show, None);
        s.add_take(take(
            1,
            0,
            &[
                (1, "Kick_001.wav"),
                (2, "Track-02_001.wav"),
                (3, "Track-03_001.wav"),
            ],
        ));

        // Different console: Kick moves from ch 1 to ch 17; track 3 to ch 40.
        s.show.set_channel(1, 17).unwrap();
        s.show.set_channel(3, 40).unwrap();
        s.show.set_muted(2, true).unwrap();
        let plan = s.playback_plan(1, 32).unwrap();
        assert_eq!(
            plan,
            vec![
                PlaybackFile {
                    track_id: 1,
                    path: "Audio/T001/Kick_001.wav".into(),
                    channel: 17,
                    muted: false,
                    solo: false
                },
                PlaybackFile {
                    track_id: 2,
                    path: "Audio/T001/Track-02_001.wav".into(),
                    channel: 2,
                    muted: true,
                    solo: false
                },
            ],
            "track 3 (ch 40) is unavailable on a 32-ch device"
        );
        // A removed track's file is skipped.
        s.show.remove_tracks(&[1]).unwrap();
        assert_eq!(s.playback_plan(1, 64).unwrap().len(), 2);
    }

    #[test]
    fn timeline_and_marker_navigation() {
        let mut s = Session::new(ShowConfig::new("x", 1).unwrap(), None);
        assert_eq!(s.timeline_length(), 0);
        let mut t1 = take(1, 0, &[]);
        t1.length_samples = 1000;
        let mut t2 = take(2, 1000, &[]);
        t2.length_samples = 500;
        s.add_take(t1);
        s.add_take(t2);
        assert_eq!(s.timeline_length(), 1500);
        assert_eq!(s.take_range(2), Some((1000, 1500)));
        assert_eq!(s.take_at(999).unwrap().id, 1);
        assert_eq!(s.take_at(1000).unwrap().id, 2);
        assert!(s.take_at(1500).is_none());

        s.add_marker(1, 200, "A").unwrap();
        s.add_marker(2, 100, "B").unwrap(); // timeline 1100
        s.add_marker(1, 200, "dup").unwrap();
        assert_eq!(s.marker_positions(), [200, 1100]);
        assert_eq!(s.next_marker(0), Some(200));
        assert_eq!(s.next_marker(200), Some(1100));
        assert_eq!(s.next_marker(1100), None);
        assert_eq!(s.prev_marker(1100), Some(200));
        assert_eq!(s.prev_marker(200), None);
        assert_eq!(s.marker_section(50), (0, 200));
        assert_eq!(s.marker_section(200), (200, 1100));
        assert_eq!(s.marker_section(1200), (1100, 1500));
    }
}
