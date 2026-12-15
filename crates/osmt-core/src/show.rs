// SPDX-License-Identifier: GPL-3.0-or-later

//! Show config (`.osmt`): track count, names and channel numbers (FR-18 to FR-22).

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::automark::AutoMarkerSettings;
use crate::click::ClickSettings;
use crate::console::ConsoleSettings;
use crate::error::{CoreError, Result};
use crate::mix::{clean_mix_level, clean_pan, clean_send, send_gain, BaseMix, StereoMix};
use crate::segment::{Anchor, Segment, Unplaced};
use crate::setlist::Setlist;

/// `format` value of a show config file.
pub const SHOW_FORMAT: &str = "osmt-show";
/// Show config version written by this build.
pub const SHOW_VERSION: u32 = 2;
/// Smallest track count (FR-19).
pub const MIN_TRACKS: usize = 1;
/// Largest track count (FR-19).
pub const MAX_TRACKS: usize = 256;
/// Default sample rate for new shows.
pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;

/// On-disk sample format of recordings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SampleFormat {
    /// 24-bit integer PCM (default).
    #[default]
    Pcm24,
    /// 32-bit IEEE float.
    F32,
}

/// Whether a track records or plays (FR-31).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackMode {
    /// Records its input (default).
    #[default]
    Record,
    /// Plays segments (audio files) to its output; never armed or recorded.
    Play,
}

impl TrackMode {
    fn is_record(&self) -> bool {
        *self == TrackMode::Record
    }
}

/// Which console channel strip a track's fader, name and color come from
/// (`console_channel` in the show config, v0.7.1). Without one a track
/// takes console channel N for its channel N. Needed when the recorder's
/// channels do not follow the console's strips: most digital consoles
/// (Behringer Wing and X32, Midas M32, Allen & Heath dLive, Avantis, SQ
/// and Qu, Yamaha with Dante) route their recording outputs separately
/// from their channel strips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsoleRoute {
    /// This console channel strip (1-based).
    Channel(u32),
    /// On no console channel strip (e.g. an input sent straight to the
    /// recorder): names, colors and the mix grab leave the track alone.
    None,
}

impl ConsoleRoute {
    /// The JSON text for [`ConsoleRoute::None`].
    pub const NONE_TEXT: &'static str = "none";
}

impl Serialize for ConsoleRoute {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            ConsoleRoute::Channel(n) => s.serialize_u32(*n),
            ConsoleRoute::None => s.serialize_str(Self::NONE_TEXT),
        }
    }
}

impl<'de> Deserialize<'de> for ConsoleRoute {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Number(u32),
            Text(String),
        }
        match Repr::deserialize(d)? {
            Repr::Number(n) => Ok(ConsoleRoute::Channel(n)),
            Repr::Text(t) if t.trim().eq_ignore_ascii_case(Self::NONE_TEXT) => {
                Ok(ConsoleRoute::None)
            }
            Repr::Text(t) => Err(serde::de::Error::custom(format!(
                "console_channel must be a number or \"none\", not \"{t}\""
            ))),
        }
    }
}

/// One mono track (FR-03).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// Stable ID for the life of the config; files map to tracks by it.
    pub id: u32,
    /// Display and file name; never empty (FR-18).
    pub name: String,
    /// 1-based device channel: input for recording, same-numbered output for
    /// playback (FR-20). Never changed by device mismatch (FR-22).
    pub channel: u32,
    /// Armed for recording. Only takes effect if the track is available.
    #[serde(default)]
    pub armed: bool,
    /// Muted in playback.
    #[serde(default, skip_serializing_if = "is_false")]
    pub muted: bool,
    /// Soloed in playback.
    #[serde(default, skip_serializing_if = "is_false")]
    pub solo: bool,
    /// Display color as `"#RRGGBB"` (upper case), or none (FR-25).
    /// Set with [`ShowConfig::set_color`], which validates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Record (default) or play (FR-31). Set with [`ShowConfig::set_mode`].
    #[serde(default, skip_serializing_if = "TrackMode::is_record")]
    pub mode: TrackMode,
    /// Play tracks: segments cannot be changed by hand (FR-31).
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
    /// Play tracks: while recording, what the track sends is written to a
    /// file in each take (FR-33). Set with [`ShowConfig::set_print`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub print: bool,
    /// Play tracks: the send level in dB, what the console gets on the
    /// device output (FR-34, v0.6), [`crate::MIN_SEND_DB`] to
    /// [`crate::MAX_SEND_DB`]. Always 0 on record tracks. Stored as
    /// `trim_db`, as in v0.5, so 0.5 sends the same level. Set with
    /// [`ShowConfig::set_send`].
    #[serde(rename = "trim_db", default, skip_serializing_if = "is_zero_db")]
    pub send_db: f64,
    /// The v0.5 playback polarity, read on load only: it becomes
    /// `mix.invert` (FR-34, v0.6) and is never written.
    #[serde(rename = "invert", default, skip_serializing)]
    legacy_invert: bool,
    /// The track's base mix (FR-38, v0.6) and channel strip (FR-48, v0.9),
    /// used only for the stereo mix and bounces.
    #[serde(default, skip_serializing_if = "BaseMix::is_default")]
    pub mix: BaseMix,
    /// The console channel strip this track's name, color and mix come
    /// from (v0.7.1); `None`: the strip with the track's channel number.
    /// Set with [`ShowConfig::set_console_route`].
    #[serde(
        rename = "console_channel",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub console: Option<ConsoleRoute>,
}

// Levels are kept finite by the `ShowConfig` setters and `validate`.
impl Eq for Track {}

impl Track {
    /// Whether this is a play track (FR-31).
    pub fn is_play(&self) -> bool {
        self.mode == TrackMode::Play
    }

    /// Whether the track's channel exists on a device with `device_channels`
    /// channels (FR-22).
    pub fn is_available(&self, device_channels: u32) -> bool {
        self.channel <= device_channels
    }

    /// Linear gain on the track's device output (FR-34, v0.6): a play
    /// track's send level, exactly 1.0 for record tracks. The mix never
    /// changes it.
    pub fn output_gain(&self) -> f32 {
        if self.is_play() {
            send_gain(self.send_db)
        } else {
            1.0
        }
    }

    /// The console channel strip this track takes its name, color and mix
    /// from: its own channel number unless set otherwise; `None` if it is
    /// on no strip.
    pub fn console_channel(&self) -> Option<u32> {
        match self.console {
            None => Some(self.channel),
            Some(ConsoleRoute::Channel(n)) => Some(n),
            Some(ConsoleRoute::None) => None,
        }
    }

    /// Repairs and migrates a loaded track (v0.5 → v0.6, FR-34): a record
    /// track's trim is dropped, the old polarity becomes the mix polarity,
    /// and levels are clamped.
    fn migrate(&mut self) {
        if std::mem::take(&mut self.legacy_invert) {
            self.mix.invert = true;
        }
        self.send_db = if self.is_play() {
            clean_send(self.send_db)
        } else {
            0.0
        };
        self.mix.repair();
        if self.console == Some(ConsoleRoute::Channel(0)) {
            self.console = None;
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_db(v: &f64) -> bool {
    *v == 0.0
}

/// A reusable show config (FR-21). Tracks are kept valid by the editing
/// methods: 1 to 256 tracks, unique non-zero IDs, channels from 1, and a
/// non-empty name on every track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShowConfig {
    format: String,
    version: u32,
    /// Show name, e.g. the tour.
    pub name: String,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Recording sample format.
    pub sample_format: SampleFormat,
    tracks: Vec<Track>,
    /// Lane display order as track IDs (FR-26); `None` means track order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lane_order: Option<Vec<u32>>,
    /// Recording folder used last, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recording_folder: Option<PathBuf>,
    /// Auto-marker settings (FR-27, v2); `None` means the defaults (off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_markers: Option<AutoMarkerSettings>,
    /// The console channel names are read from (FR-28, v2). Written as
    /// `console`, or as `allen_heath` for dLive and Avantis (v0.4), which
    /// version 0.3 ignores rather than refusing the show.
    #[serde(flatten, with = "crate::console::wire")]
    pub console: Option<ConsoleSettings>,
    /// The setlist (FR-29, v2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setlist: Option<Setlist>,
    /// The click (FR-30, v2): its track, sound, accent and level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<ClickSettings>,
    /// Audio files on play tracks (FR-31, v2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    segments: Vec<Segment>,
    /// Shifts play tracks in playback only, in ms (FR-31, v2).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub play_offset_ms: i32,
    /// Pre-roll length in seconds (FR-35, v0.5), [`MIN_PRE_ROLL_S`] to
    /// [`MAX_PRE_ROLL_S`]; `None` means pre-roll is off. Set it with
    /// [`set_pre_roll`](Self::set_pre_roll).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_roll_s: Option<f64>,
    /// The stereo mix's master level (FR-38, v0.6); omitted at 0 dB.
    #[serde(default, skip_serializing_if = "StereoMix::is_default")]
    stereo_mix: StereoMix,
    /// Section mixes switched on (FR-40, v0.6): the snapshots of setlist
    /// songs and markers apply; off, the base mix applies everywhere.
    #[serde(default, skip_serializing_if = "is_false")]
    pub section_mixes: bool,
    /// How long Preflight's signal check listens, in seconds (FR-45,
    /// v0.8); omitted at [`DEFAULT_PREFLIGHT_LISTEN_S`]. Set it with
    /// [`set_preflight_listen_s`](Self::set_preflight_listen_s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preflight_listen_s: Option<u32>,
    /// Scheduled recording (FR-46, v0.8); `None` when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<crate::schedule::Schedule>,
}

// The pre-roll is kept finite by `set_pre_roll` and `validate`; tracks are Eq.
impl Eq for ShowConfig {}

fn is_zero(v: &i32) -> bool {
    *v == 0
}

/// Largest play offset, in ms either way.
pub const MAX_PLAY_OFFSET_MS: i32 = 2000;

/// Shortest pre-roll in seconds (FR-35).
pub const MIN_PRE_ROLL_S: f64 = 1.0;
/// Longest pre-roll in seconds (FR-35).
pub const MAX_PRE_ROLL_S: f64 = 60.0;
/// Pre-roll length of a new show, and when it is switched on (FR-35).
pub const DEFAULT_PRE_ROLL_S: f64 = 30.0;

/// Preflight's default listening time in seconds (FR-45).
pub const DEFAULT_PREFLIGHT_LISTEN_S: u32 = 10;
/// Shortest listening time Preflight takes, in seconds (FR-45).
pub const MIN_PREFLIGHT_LISTEN_S: u32 = 5;
/// Longest listening time Preflight takes, in seconds (FR-45).
pub const MAX_PREFLIGHT_LISTEN_S: u32 = 60;

/// A listening time as stored: clamped to 5–60 s, `None` at the default.
fn clean_listen(seconds: Option<u32>) -> Option<u32> {
    seconds
        .map(|s| s.clamp(MIN_PREFLIGHT_LISTEN_S, MAX_PREFLIGHT_LISTEN_S))
        .filter(|&s| s != DEFAULT_PREFLIGHT_LISTEN_S)
}

/// A pre-roll length as stored (FR-35): `None` stays off; a length is
/// clamped to 1–60 s and rounded to 0.1 s; a non-finite one switches it off.
pub fn clean_pre_roll(seconds: Option<f64>) -> Option<f64> {
    let s = seconds.filter(|s| s.is_finite())?;
    Some((s.clamp(MIN_PRE_ROLL_S, MAX_PRE_ROLL_S) * 10.0).round() / 10.0)
}

/// Default name for the track at 1-based `position` in a show with `count`
/// tracks: `Track-01`, or `Track-001` when the show has more than 99 tracks.
pub fn default_track_name(position: usize, count: usize) -> String {
    if count > 99 {
        format!("Track-{position:03}")
    } else {
        format!("Track-{position:02}")
    }
}

impl ShowConfig {
    /// A new show with `track_count` tracks named `Track-01`… on channels
    /// 1…n, disarmed, at 48 kHz / 24-bit, with a 30 s pre-roll (FR-35).
    pub fn new(name: impl Into<String>, track_count: usize) -> Result<Self> {
        check_count(track_count)?;
        let mut show = ShowConfig {
            format: SHOW_FORMAT.to_owned(),
            version: SHOW_VERSION,
            name: name.into(),
            sample_rate: DEFAULT_SAMPLE_RATE,
            sample_format: SampleFormat::default(),
            tracks: Vec::new(),
            lane_order: None,
            last_recording_folder: None,
            auto_markers: None,
            console: None,
            setlist: None,
            click: None,
            segments: Vec::new(),
            play_offset_ms: 0,
            pre_roll_s: Some(DEFAULT_PRE_ROLL_S),
            stereo_mix: StereoMix::default(),
            section_mixes: false,
            preflight_listen_s: None,
            schedule: None,
        };
        show.add_tracks(track_count);
        Ok(show)
    }

    /// The tracks in track-number order (track N is at index N − 1). For
    /// display order use [`lanes`](Self::lanes).
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Number of tracks.
    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Track by ID.
    pub fn track(&self, id: u32) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    /// 1-based position of a track.
    pub fn position(&self, id: u32) -> Option<usize> {
        self.tracks.iter().position(|t| t.id == id).map(|i| i + 1)
    }

    /// Default name for a track at its current position (FR-18).
    pub fn default_name_for(&self, id: u32) -> Option<String> {
        self.position(id)
            .map(|p| default_track_name(p, self.tracks.len()))
    }

    /// Sets the total track count (FR-19). Raising it adds only the missing
    /// tracks at the end (default names, next channel numbers); existing
    /// tracks keep their names and channels. Lowering it removes from the end.
    pub fn set_track_count(&mut self, count: usize) -> Result<()> {
        check_count(count)?;
        if count > self.tracks.len() {
            self.add_tracks(count - self.tracks.len());
        } else {
            self.tracks.truncate(count);
            self.prune_lane_order();
        }
        Ok(())
    }

    /// Removes the selected tracks (FR-19). At least one track must remain.
    /// Returns how many were removed.
    pub fn remove_tracks(&mut self, ids: &[u32]) -> Result<usize> {
        let ids: HashSet<u32> = ids.iter().copied().collect();
        let remaining = self.tracks.iter().filter(|t| !ids.contains(&t.id)).count();
        check_count(remaining)?;
        let before = self.tracks.len();
        self.tracks.retain(|t| !ids.contains(&t.id));
        self.prune_lane_order();
        Ok(before - remaining)
    }

    /// Renames a track. Surrounding whitespace is trimmed; an empty name
    /// restores the default (FR-18).
    pub fn rename(&mut self, id: u32, name: &str) -> Result<()> {
        let name = name.trim();
        let name = if name.is_empty() {
            self.default_name_for(id)
                .ok_or(CoreError::UnknownTrack(id))?
        } else {
            name.to_owned()
        };
        self.track_mut(id)?.name = name;
        Ok(())
    }

    /// Renames tracks in order from a pasted list, one name per line (FR-04).
    /// Blank lines restore the default name; lines beyond the track count
    /// are ignored. Returns how many tracks were renamed.
    pub fn rename_from_list(&mut self, text: &str) -> usize {
        let ids: Vec<u32> = self.tracks.iter().map(|t| t.id).collect();
        let mut n = 0;
        for (id, line) in ids.into_iter().zip(text.lines()) {
            // The ID comes from self.tracks, so rename cannot fail.
            if self.rename(id, line).is_ok() {
                n += 1;
            }
        }
        n
    }

    /// Changes a track's channel number (FR-20). Channels start at 1.
    pub fn set_channel(&mut self, id: u32, channel: u32) -> Result<()> {
        if channel == 0 {
            return Err(CoreError::InvalidChannel {
                track_id: id,
                channel,
            });
        }
        self.track_mut(id)?.channel = channel;
        Ok(())
    }

    /// Sets which console channel strip a track's name, color and mix come
    /// from (v0.7.1): `None` for the strip with its channel number,
    /// [`ConsoleRoute::None`] for no strip. Strip numbers start at 1; one
    /// equal to the track's channel is stored as `None`.
    pub fn set_console_route(&mut self, id: u32, route: Option<ConsoleRoute>) -> Result<()> {
        if route == Some(ConsoleRoute::Channel(0)) {
            return Err(CoreError::InvalidChannel {
                track_id: id,
                channel: 0,
            });
        }
        let t = self.track_mut(id)?;
        t.console = match route {
            Some(ConsoleRoute::Channel(n)) if n == t.channel => None,
            r => r,
        };
        Ok(())
    }

    /// Channels used by more than one track, with the track IDs on each
    /// (FR-20 warning).
    pub fn duplicate_channels(&self) -> BTreeMap<u32, Vec<u32>> {
        let mut by_channel: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for t in &self.tracks {
            by_channel.entry(t.channel).or_default().push(t.id);
        }
        by_channel.retain(|_, ids| ids.len() > 1);
        by_channel
    }

    /// Arms or disarms a track. With a known device, arming a track whose
    /// channel is above the device's channel count fails (FR-22). With no
    /// device (offline setup), arming is allowed.
    pub fn set_armed(&mut self, id: u32, armed: bool, device_channels: Option<u32>) -> Result<()> {
        let track = self.track_mut(id)?;
        if armed && track.is_play() {
            return Err(CoreError::PlayTrack(id));
        }
        if let (true, Some(dc)) = (armed, device_channels) {
            if !track.is_available(dc) {
                return Err(CoreError::TrackUnavailable {
                    track_id: id,
                    channel: track.channel,
                    device_channels: dc,
                });
            }
        }
        track.armed = armed;
        Ok(())
    }

    /// Arms every available track (all tracks if the device is unknown) (FR-04).
    /// Unavailable tracks are left as they are (FR-22).
    pub fn arm_all(&mut self, device_channels: Option<u32>) {
        for t in &mut self.tracks {
            if !t.is_play() && device_channels.is_none_or(|dc| t.is_available(dc)) {
                t.armed = true;
            }
        }
    }

    /// Disarms every track (FR-04).
    pub fn disarm_all(&mut self) {
        for t in &mut self.tracks {
            t.armed = false;
        }
    }

    /// Sets a track's playback mute.
    pub fn set_muted(&mut self, id: u32, muted: bool) -> Result<()> {
        self.track_mut(id)?.muted = muted;
        Ok(())
    }

    /// Sets a track's playback solo.
    pub fn set_solo(&mut self, id: u32, solo: bool) -> Result<()> {
        self.track_mut(id)?.solo = solo;
        Ok(())
    }

    /// Sets the send level of every listed play track (FR-34), clamped to
    /// [`crate::MIN_SEND_DB`]..=[`crate::MAX_SEND_DB`] and rounded to
    /// 0.1 dB. Record tracks in the list are left alone (they always play
    /// at unity). Nothing changes if any ID is unknown.
    pub fn set_send(&mut self, ids: &[u32], db: f64) -> Result<()> {
        let db = clean_send(db);
        self.edit_tracks(ids, |t| {
            if t.is_play() {
                t.send_db = db;
            }
        })
    }

    /// Sets the mix level of every listed track (FR-38), clamped to
    /// [`crate::MIX_OFF_DB`] (off)..=[`crate::MAX_MIX_DB`] and rounded to
    /// 0.1 dB. Nothing changes if any ID is unknown.
    pub fn set_mix_level(&mut self, ids: &[u32], db: f64) -> Result<()> {
        let db = clean_mix_level(db);
        self.edit_tracks(ids, |t| t.mix.level_db = db)
    }

    /// Moves the mix level of every listed track by `delta_db` (a group
    /// fader move, FR-38): each keeps its offset to the others until it
    /// reaches the end of the range.
    pub fn move_mix_level(&mut self, ids: &[u32], delta_db: f64) -> Result<()> {
        if !delta_db.is_finite() {
            return self.check_ids(ids);
        }
        self.edit_tracks(ids, |t| {
            t.mix.level_db = clean_mix_level(t.mix.level_db + delta_db);
        })
    }

    /// Sets the mix pan (−1 = 100 L to 1 = 100 R) of every listed track
    /// (FR-38). Nothing changes if any ID is unknown.
    pub fn set_pan(&mut self, ids: &[u32], pan: f64) -> Result<()> {
        let pan = clean_pan(pan);
        self.edit_tracks(ids, |t| t.mix.pan = pan)
    }

    /// Sets the mix mute of every listed track (FR-38; the stereo mix
    /// only). Nothing changes if any ID is unknown.
    pub fn set_mix_mute(&mut self, ids: &[u32], mute: bool) -> Result<()> {
        self.edit_tracks(ids, |t| t.mix.mute = mute)
    }

    /// Sets the mix polarity of every listed track (FR-38; the stereo mix
    /// only). Nothing changes if any ID is unknown.
    pub fn set_mix_invert(&mut self, ids: &[u32], invert: bool) -> Result<()> {
        self.edit_tracks(ids, |t| t.mix.invert = invert)
    }

    /// Applies a mix change to the base mix of every listed track (FR-38).
    /// Nothing changes if any ID is unknown.
    pub fn edit_mix(&mut self, ids: &[u32], edit: crate::MixEdit) -> Result<()> {
        self.edit_tracks(ids, |t| edit.apply(&mut t.mix))
    }

    /// Sets the channel strip of every listed track (FR-48), with its
    /// values put in range; `None` removes it with its settings.
    pub fn set_strip(&mut self, ids: &[u32], strip: Option<crate::Strip>) -> Result<()> {
        let strip = strip.map(|mut s| {
            s.repair();
            s
        });
        self.edit_tracks(ids, |t| t.mix.strip.clone_from(&strip))
    }

    /// The stereo mix's settings (FR-38): the master level.
    pub fn stereo_mix(&self) -> &StereoMix {
        &self.stereo_mix
    }

    /// Sets the stereo mix's master level, clamped like a mix level.
    pub fn set_master_db(&mut self, db: f64) {
        self.stereo_mix.master_db = clean_mix_level(db);
    }

    /// Applies `edit` to every listed track; nothing changes if any ID is
    /// unknown.
    fn edit_tracks(&mut self, ids: &[u32], mut edit: impl FnMut(&mut Track)) -> Result<()> {
        self.check_ids(ids)?;
        for t in self.tracks.iter_mut().filter(|t| ids.contains(&t.id)) {
            edit(t);
        }
        Ok(())
    }

    fn check_ids(&self, ids: &[u32]) -> Result<()> {
        match ids.iter().find(|id| self.track(**id).is_none()) {
            Some(&id) => Err(CoreError::UnknownTrack(id)),
            None => Ok(()),
        }
    }

    /// Number of tracks available on a device with `device_channels`
    /// channels, for the "64 of 72 tracks available" display (FR-22).
    pub fn available_count(&self, device_channels: u32) -> usize {
        self.tracks
            .iter()
            .filter(|t| t.is_available(device_channels))
            .count()
    }

    /// Tracks that will record on this device: armed and available (FR-22).
    pub fn recordable_tracks(&self, device_channels: u32) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.armed && !t.is_play() && t.is_available(device_channels))
            .collect()
    }

    /// Play tracks set to print that play on a device with
    /// `output_channels` outputs (FR-33, FR-22).
    pub fn printed_tracks(&self, output_channels: u32) -> Vec<&Track> {
        self.play_tracks(output_channels)
            .into_iter()
            .filter(|t| t.print)
            .collect()
    }

    /// Play tracks that play on a device with `output_channels` outputs
    /// (FR-31, FR-22).
    pub fn play_tracks(&self, output_channels: u32) -> Vec<&Track> {
        self.tracks
            .iter()
            .filter(|t| t.is_play() && t.is_available(output_channels))
            .collect()
    }

    /// Why the click cannot sound (FR-30): its track is gone or is not a
    /// play track. The settings are kept.
    pub fn click_problem(&self) -> Option<&'static str> {
        let c = self.click.as_ref()?;
        match self.track(c.track_id) {
            None => Some("The click's track no longer exists."),
            Some(t) if !t.is_play() => Some("The click's track is not a play track."),
            Some(_) => None,
        }
    }

    /// Whether the show has any play track.
    pub fn has_play_tracks(&self) -> bool {
        self.tracks.iter().any(Track::is_play)
    }

    /// Sets a track's mode (FR-31). A play track is disarmed; its segments
    /// stay with it (and are unplaced while it records).
    pub fn set_mode(&mut self, id: u32, mode: TrackMode) -> Result<()> {
        let t = self.track_mut(id)?;
        t.mode = mode;
        if mode == TrackMode::Play {
            t.armed = false;
        } else {
            t.locked = false;
            t.print = false;
            // Record tracks always play at unity (FR-34, v0.6).
            t.send_db = 0.0;
        }
        Ok(())
    }

    /// Sets whether a play track is printed while recording (FR-33).
    pub fn set_print(&mut self, id: u32, print: bool) -> Result<()> {
        let t = self.track_mut(id)?;
        if !t.is_play() {
            return Err(CoreError::NotPlayTrack(id));
        }
        t.print = print;
        Ok(())
    }

    /// Locks or unlocks a play track's segments (FR-31).
    pub fn set_locked(&mut self, id: u32, locked: bool) -> Result<()> {
        let t = self.track_mut(id)?;
        if !t.is_play() {
            return Err(CoreError::NotPlayTrack(id));
        }
        t.locked = locked;
        Ok(())
    }

    /// The segments, in the order they were added.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// A segment by ID.
    pub fn segment(&self, id: u32) -> Option<&Segment> {
        self.segments.iter().find(|s| s.id == id)
    }

    /// Why a segment cannot play, if it cannot (it is kept, FR-31).
    pub fn unplaced(&self, s: &Segment) -> Option<Unplaced> {
        match self.track(s.track_id) {
            None => return Some(Unplaced::NoTrack),
            Some(t) if !t.is_play() => return Some(Unplaced::NotPlayTrack),
            Some(_) => {}
        }
        match s.anchor.song() {
            Some(song) if self.setlist.as_ref().and_then(|l| l.song(song)).is_none() => {
                Some(Unplaced::NoSong)
            }
            _ => None,
        }
    }

    /// Fails unless `track_id` is an unlocked play track.
    fn check_editable(&self, track_id: u32) -> Result<()> {
        let t = self
            .track(track_id)
            .ok_or(CoreError::UnknownTrack(track_id))?;
        if !t.is_play() {
            return Err(CoreError::NotPlayTrack(track_id));
        }
        if t.locked {
            return Err(CoreError::TrackLocked(track_id));
        }
        Ok(())
    }

    /// Adds a segment for media `file` (relative to the show folder) on an
    /// unlocked play track. Returns its ID.
    pub fn add_segment(&mut self, track_id: u32, file: &str, anchor: Anchor) -> Result<u32> {
        self.check_editable(track_id)?;
        let id = self.segments.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        self.segments.push(Segment {
            id,
            track_id,
            file: file.replace('\\', "/"),
            anchor: anchor.repaired(),
        });
        Ok(id)
    }

    /// Sets a segment's anchor: moves, nudges or re-ties it. Refused on a
    /// locked play track.
    pub fn set_anchor(&mut self, id: u32, anchor: Anchor) -> Result<()> {
        let track = self
            .segment(id)
            .ok_or(CoreError::UnknownSegment(id))?
            .track_id;
        self.check_editable(track)?;
        if let Some(s) = self.segments.iter_mut().find(|s| s.id == id) {
            s.anchor = anchor.repaired();
        }
        Ok(())
    }

    /// Moves a segment to another unlocked play track.
    pub fn set_segment_track(&mut self, id: u32, track_id: u32) -> Result<()> {
        let from = self
            .segment(id)
            .ok_or(CoreError::UnknownSegment(id))?
            .track_id;
        self.check_editable(from)?;
        self.check_editable(track_id)?;
        if let Some(s) = self.segments.iter_mut().find(|s| s.id == id) {
            s.track_id = track_id;
        }
        Ok(())
    }

    /// Removes a segment (the media file is kept). Refused on a locked play
    /// track; an unplaced segment whose track is gone can always go.
    pub fn remove_segment(&mut self, id: u32) -> Result<()> {
        let track = self
            .segment(id)
            .ok_or(CoreError::UnknownSegment(id))?
            .track_id;
        if self.track(track).is_some_and(|t| t.is_play()) {
            self.check_editable(track)?;
        }
        self.segments.retain(|s| s.id != id);
        Ok(())
    }

    /// Fixed segments on one track as `(id, time_s)`, sorted by time, for
    /// the overlap warning (checked with the media lengths).
    pub fn fixed_segments_on(&self, track_id: u32) -> Vec<(u32, f64)> {
        let mut v: Vec<(u32, f64)> = self
            .segments
            .iter()
            .filter(|s| s.track_id == track_id)
            .filter_map(|s| match s.anchor {
                Anchor::Fixed { time_s } => Some((s.id, time_s)),
                Anchor::Tied { .. } => None,
            })
            .collect();
        v.sort_by(|a, b| a.1.total_cmp(&b.1));
        v
    }

    /// Checks invariants and repairs empty names (FR-18). Used after loading.
    pub(crate) fn validate(&mut self) -> Result<()> {
        check_count(self.tracks.len())?;
        if self.sample_rate == 0 {
            return Err(CoreError::InvalidSampleRate);
        }
        let mut seen = HashSet::new();
        for t in &self.tracks {
            if t.id == 0 || !seen.insert(t.id) {
                return Err(CoreError::InvalidTrackId(t.id));
            }
            if t.channel == 0 {
                return Err(CoreError::InvalidChannel {
                    track_id: t.id,
                    channel: 0,
                });
            }
        }
        let count = self.tracks.len();
        for (i, t) in self.tracks.iter_mut().enumerate() {
            if t.name.trim().is_empty() {
                t.name = default_track_name(i + 1, count);
            }
            // A hand-edited, invalid color is dropped rather than refusing
            // the whole show (docs/decisions.md).
            t.color = t.color.as_deref().and_then(normalize_color);
            t.migrate();
        }
        self.stereo_mix.repair();
        self.prune_lane_order();
        if let Some(a) = &mut self.auto_markers {
            a.repair();
        }
        if let Some(c) = &mut self.console {
            c.repair();
        }
        if let Some(s) = &mut self.setlist {
            s.repair();
        }
        if let Some(c) = &mut self.click {
            c.repair();
        }
        // Segments: finite anchors, unique IDs (duplicates get new ones).
        let mut ids = HashSet::new();
        let mut next = self.segments.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        for s in &mut self.segments {
            s.anchor = s.anchor.repaired();
            s.file = s.file.replace('\\', "/");
            if s.id == 0 || !ids.insert(s.id) {
                s.id = next;
                ids.insert(next);
                next += 1;
            }
        }
        self.play_offset_ms = self
            .play_offset_ms
            .clamp(-MAX_PLAY_OFFSET_MS, MAX_PLAY_OFFSET_MS);
        self.pre_roll_s = clean_pre_roll(self.pre_roll_s);
        self.preflight_listen_s = clean_listen(self.preflight_listen_s);
        if let Some(sc) = &mut self.schedule {
            sc.repair();
        }
        for t in &mut self.tracks {
            if t.is_play() {
                t.armed = false;
            } else {
                t.locked = false;
            }
        }
        Ok(())
    }

    /// How long Preflight's signal check listens, in seconds (FR-45): 5 to
    /// 60, 10 by default.
    pub fn preflight_listen_s(&self) -> u32 {
        self.preflight_listen_s
            .unwrap_or(DEFAULT_PREFLIGHT_LISTEN_S)
    }

    /// Sets Preflight's listening time (FR-45), clamped to 5–60 s.
    pub fn set_preflight_listen_s(&mut self, seconds: u32) {
        self.preflight_listen_s = clean_listen(Some(seconds));
    }

    /// Switches pre-roll off (`None`) or sets its length in seconds (FR-35),
    /// clamped to 1–60 s.
    pub fn set_pre_roll(&mut self, seconds: Option<f64>) {
        self.pre_roll_s = clean_pre_roll(seconds);
    }

    /// Device input channels (0-based, sorted, no duplicates) of the
    /// available record tracks, armed or not: what the pre-roll keeps
    /// (FR-35), so arming just before Record still gets the pre-roll.
    pub fn pre_roll_channels(&self, device_channels: u32) -> Vec<u16> {
        let mut v: Vec<u16> = self
            .tracks
            .iter()
            .filter(|t| !t.is_play() && t.is_available(device_channels))
            .filter_map(|t| u16::try_from(t.channel - 1).ok())
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// The auto-marker settings, or the defaults (off) if none are saved.
    pub fn auto_marker_settings(&self) -> AutoMarkerSettings {
        self.auto_markers.clone().unwrap_or_default()
    }

    // ------------------------------------------------ color and lanes (FR-25/26)

    /// Sets (or with `None`, clears) the color of every listed track (FR-25).
    /// `color` is `#RRGGBB` (any case; stored upper case). Nothing changes if
    /// the color or any ID is invalid.
    pub fn set_color(&mut self, ids: &[u32], color: Option<&str>) -> Result<()> {
        let color = match color {
            Some(c) => {
                Some(normalize_color(c).ok_or_else(|| CoreError::InvalidColor(c.to_owned()))?)
            }
            None => None,
        };
        if let Some(&bad) = ids.iter().find(|id| self.track(**id).is_none()) {
            return Err(CoreError::UnknownTrack(bad));
        }
        for t in self.tracks.iter_mut().filter(|t| ids.contains(&t.id)) {
            t.color.clone_from(&color);
        }
        Ok(())
    }

    /// Tracks in lane display order (FR-26): the saved lane order, then any
    /// tracks it does not list, in track order.
    pub fn lanes(&self) -> Vec<&Track> {
        self.lane_ids()
            .into_iter()
            .filter_map(|id| self.track(id))
            .collect()
    }

    /// Track IDs in lane display order.
    pub fn lane_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = Vec::with_capacity(self.tracks.len());
        let mut seen = HashSet::new();
        for &id in self.lane_order.iter().flatten() {
            if self.track(id).is_some() && seen.insert(id) {
                ids.push(id);
            }
        }
        ids.extend(
            self.tracks
                .iter()
                .map(|t| t.id)
                .filter(|id| !seen.contains(id)),
        );
        ids
    }

    /// Whether lanes are shown in track order (no custom lane order).
    pub fn has_default_lane_order(&self) -> bool {
        self.lane_order.is_none()
    }

    /// Moves the selected lanes, keeping their relative order, to just before
    /// the lane of track `before`, or to the end if `None` (FR-26). Dropping a
    /// group onto one of its own lanes changes nothing. Track numbers, names,
    /// channels and file names are never affected.
    pub fn move_lanes(&mut self, ids: &[u32], before: Option<u32>) -> Result<()> {
        if let Some(&bad) = ids
            .iter()
            .chain(before.as_ref())
            .find(|id| self.track(**id).is_none())
        {
            return Err(CoreError::UnknownTrack(bad));
        }
        if before.is_some_and(|b| ids.contains(&b)) {
            return Ok(());
        }
        let order = self.lane_ids();
        let (moved, mut rest): (Vec<u32>, Vec<u32>) =
            order.into_iter().partition(|id| ids.contains(id));
        let at = before
            .and_then(|b| rest.iter().position(|&id| id == b))
            .unwrap_or(rest.len());
        rest.splice(at..at, moved);
        self.set_lane_order(rest);
        Ok(())
    }

    /// Restores track-number order for the lanes (FR-26).
    pub fn reset_lane_order(&mut self) {
        self.lane_order = None;
    }

    /// Track IDs of the lanes from `from` to `to` inclusive, in lane order, for
    /// Shift-click range selection (FR-25). Either end may come first.
    pub fn lane_range(&self, from: u32, to: u32) -> Result<Vec<u32>> {
        let order = self.lane_ids();
        let pos = |id: u32| {
            order
                .iter()
                .position(|&x| x == id)
                .ok_or(CoreError::UnknownTrack(id))
        };
        let (a, b) = (pos(from)?, pos(to)?);
        Ok(order[a.min(b)..=a.max(b)].to_vec())
    }

    /// Stores an explicit order, or `None` when it equals track order.
    fn set_lane_order(&mut self, ids: Vec<u32>) {
        let default = ids.iter().copied().eq(self.tracks.iter().map(|t| t.id));
        self.lane_order = (!default).then_some(ids);
    }

    /// Drops removed or duplicate IDs from the saved lane order.
    fn prune_lane_order(&mut self) {
        if self.lane_order.is_some() {
            let ids = self.lane_ids();
            self.set_lane_order(ids);
        }
    }

    /// Format and version as read from or written to disk.
    pub(crate) fn header(&self) -> (&str, u32) {
        (&self.format, self.version)
    }

    fn track_mut(&mut self, id: u32) -> Result<&mut Track> {
        self.tracks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(CoreError::UnknownTrack(id))
    }

    /// Appends `n` tracks: ID = highest + 1, default name by position (sized
    /// for the final count), channel = highest + 1 (FR-19, FR-20).
    fn add_tracks(&mut self, n: usize) {
        let final_count = self.tracks.len() + n;
        for _ in 0..n {
            let id = self.tracks.iter().map(|t| t.id).max().unwrap_or(0) + 1;
            let channel = self.tracks.iter().map(|t| t.channel).max().unwrap_or(0) + 1;
            let position = self.tracks.len() + 1;
            self.tracks.push(Track {
                id,
                name: default_track_name(position, final_count),
                channel,
                armed: false,
                muted: false,
                solo: false,
                color: None,
                mode: TrackMode::Record,
                locked: false,
                print: false,
                send_db: 0.0,
                legacy_invert: false,
                mix: BaseMix::default(),
                console: None,
            });
        }
    }
}

/// The 16 preset track colors offered in the color picker (FR-25), chosen
/// to stay distinct on dark and light themes.
pub const PRESET_COLORS: [&str; 16] = [
    "#E5484D", // red
    "#F76B15", // orange
    "#FFB224", // amber
    "#F5D90A", // yellow
    "#99D52A", // lime
    "#46A758", // green
    "#12A594", // teal
    "#00A2C7", // cyan
    "#0090FF", // blue
    "#3E63DD", // indigo
    "#8E4EC6", // violet
    "#AB4ABA", // purple
    "#D6409F", // pink
    "#A18072", // brown
    "#8B8D98", // gray
    "#D9D9D9", // light gray
];

/// Names of the [`PRESET_COLORS`], in the same order (CSV import, FR-28).
pub const PRESET_NAMES: [&str; 16] = [
    "red",
    "orange",
    "amber",
    "yellow",
    "lime",
    "green",
    "teal",
    "cyan",
    "blue",
    "indigo",
    "violet",
    "purple",
    "pink",
    "brown",
    "gray",
    "light gray",
];

/// The preset color named `name` (case, spaces, `-` and `_` ignored;
/// `grey`, `white` and `magenta` are accepted too), as `#RRGGBB`.
pub fn preset_color(name: &str) -> Option<&'static str> {
    let key: String = name
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect();
    let key = match key.as_str() {
        "grey" => "gray",
        "lightgrey" | "white" => "lightgray",
        "magenta" => "purple",
        k => k,
    };
    PRESET_NAMES
        .iter()
        .position(|n| n.replace(' ', "") == key)
        .map(|i| PRESET_COLORS[i])
}

/// Validates a `#RRGGBB` color and returns it upper case, or `None`.
pub fn normalize_color(color: &str) -> Option<String> {
    let hex = color.trim().strip_prefix('#')?;
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| format!("#{}", hex.to_ascii_uppercase()))
}

fn check_count(n: usize) -> Result<()> {
    if (MIN_TRACKS..=MAX_TRACKS).contains(&n) {
        Ok(())
    } else {
        Err(CoreError::InvalidTrackCount(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(s: &ShowConfig) -> Vec<&str> {
        s.tracks().iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn new_show_defaults() {
        let s = ShowConfig::new("Tour", 3).unwrap();
        assert_eq!(names(&s), ["Track-01", "Track-02", "Track-03"]);
        let chans: Vec<u32> = s.tracks().iter().map(|t| t.channel).collect();
        assert_eq!(chans, [1, 2, 3]);
        let ids: Vec<u32> = s.tracks().iter().map(|t| t.id).collect();
        assert_eq!(ids, [1, 2, 3]);
        assert_eq!(s.sample_rate, 48_000);
        assert_eq!(s.sample_format, SampleFormat::Pcm24);
    }

    #[test]
    fn track_count_limits() {
        assert!(matches!(
            ShowConfig::new("x", 0),
            Err(CoreError::InvalidTrackCount(0))
        ));
        assert!(ShowConfig::new("x", 257).is_err());
        let mut s = ShowConfig::new("x", 256).unwrap();
        assert_eq!(s.tracks()[255].name, "Track-256");
        assert!(s.set_track_count(0).is_err());
        assert!(s.remove_tracks(&(1..=256).collect::<Vec<_>>()).is_err());
        assert_eq!(s.track_count(), 256);
    }

    #[test]
    fn three_digit_names_above_99_tracks() {
        assert_eq!(default_track_name(7, 99), "Track-07");
        assert_eq!(default_track_name(7, 100), "Track-007");
        let s = ShowConfig::new("x", 120).unwrap();
        assert_eq!(s.tracks()[0].name, "Track-001");
        assert_eq!(s.tracks()[119].name, "Track-120");
    }

    #[test]
    fn raising_count_adds_only_missing_tracks() {
        let mut s = ShowConfig::new("x", 4).unwrap();
        s.rename(1, "Kick In").unwrap();
        s.set_channel(1, 17).unwrap();
        s.set_channel(4, 9).unwrap();
        s.set_track_count(6).unwrap();
        assert_eq!(
            names(&s),
            ["Kick In", "Track-02", "Track-03", "Track-04", "Track-05", "Track-06"]
        );
        let chans: Vec<u32> = s.tracks().iter().map(|t| t.channel).collect();
        // New tracks continue after the highest channel in use (17).
        assert_eq!(chans, [17, 2, 3, 9, 18, 19]);

        // Growing past 99: existing names stay as they are.
        s.set_track_count(101).unwrap();
        assert_eq!(s.tracks()[1].name, "Track-02");
        assert_eq!(s.tracks()[6].name, "Track-007");
        assert_eq!(s.tracks()[100].name, "Track-101");
    }

    #[test]
    fn spec_example_next_channel_is_highest_plus_one() {
        let mut s = ShowConfig::new("x", 4).unwrap();
        for (id, ch) in [(1, 1), (2, 2), (3, 5), (4, 33)] {
            s.set_channel(id, ch).unwrap();
        }
        s.set_track_count(5).unwrap();
        assert_eq!(s.tracks()[4].channel, 34);
        assert_eq!(s.tracks()[4].id, 5);
    }

    #[test]
    fn lowering_count_and_removing_by_selection() {
        let mut s = ShowConfig::new("x", 5).unwrap();
        s.set_track_count(4).unwrap();
        assert_eq!(s.track_count(), 4);
        assert_eq!(s.remove_tracks(&[2, 3, 99]).unwrap(), 2);
        assert_eq!(names(&s), ["Track-01", "Track-04"]);
        // Removed IDs are not reused unless they were the highest.
        s.set_track_count(3).unwrap();
        assert_eq!(s.tracks()[2].id, 5);
    }

    #[test]
    fn clearing_a_name_restores_default() {
        let mut s = ShowConfig::new("x", 3).unwrap();
        s.rename(2, "  Snare Top ").unwrap();
        assert_eq!(s.tracks()[1].name, "Snare Top");
        s.rename(2, "   ").unwrap();
        assert_eq!(s.tracks()[1].name, "Track-02");
        assert!(matches!(s.rename(9, "x"), Err(CoreError::UnknownTrack(9))));
    }

    #[test]
    fn rename_from_pasted_list() {
        let mut s = ShowConfig::new("x", 4).unwrap();
        let n = s.rename_from_list("Kick In\r\nKick Out\n\nVocal 1\nExtra\n");
        assert_eq!(n, 4);
        assert_eq!(names(&s), ["Kick In", "Kick Out", "Track-03", "Vocal 1"]);
        assert_eq!(s.rename_from_list("Only one"), 1);
        assert_eq!(s.tracks()[1].name, "Kick Out");
    }

    #[test]
    fn duplicate_channels_warn() {
        let mut s = ShowConfig::new("x", 4).unwrap();
        assert!(s.duplicate_channels().is_empty());
        s.set_channel(3, 1).unwrap();
        s.set_channel(4, 1).unwrap();
        assert_eq!(s.duplicate_channels(), BTreeMap::from([(1, vec![1, 3, 4])]));
        assert!(s.set_channel(1, 0).is_err());
    }

    #[test]
    fn fr22_unavailable_tracks_cannot_be_armed() {
        let mut s = ShowConfig::new("x", 4).unwrap();
        s.set_channel(4, 33).unwrap();
        assert_eq!(s.available_count(32), 3);
        assert!(matches!(
            s.set_armed(4, true, Some(32)),
            Err(CoreError::TrackUnavailable { channel: 33, .. })
        ));
        // Offline setup can arm it; it still is not recorded on a 32-ch device.
        s.set_armed(4, true, None).unwrap();
        s.arm_all(Some(32));
        let rec: Vec<u32> = s.recordable_tracks(32).iter().map(|t| t.id).collect();
        assert_eq!(rec, [1, 2, 3]);
        assert!(
            s.track(4).unwrap().armed,
            "arm_all leaves unavailable tracks alone"
        );
        s.arm_all(None);
        assert_eq!(s.recordable_tracks(64).len(), 4);
        assert_eq!(s.track(4).unwrap().channel, 33);
        s.disarm_all();
        assert!(s.recordable_tracks(64).is_empty());
    }

    fn lane_ids(s: &ShowConfig) -> Vec<u32> {
        s.lanes().iter().map(|t| t.id).collect()
    }

    #[test]
    fn colors_validate_and_apply_to_a_group() {
        assert_eq!(normalize_color(" #e5484d "), Some("#E5484D".into()));
        for bad in ["E5484D", "#E5484", "#E5484DD", "#GG0000", ""] {
            assert_eq!(normalize_color(bad), None, "{bad}");
        }
        assert!(PRESET_COLORS
            .iter()
            .all(|c| normalize_color(c).as_deref() == Some(*c)));
        let unique: HashSet<_> = PRESET_COLORS.iter().collect();
        assert_eq!(unique.len(), 16);
        for (name, color) in PRESET_NAMES.iter().zip(PRESET_COLORS) {
            assert_eq!(preset_color(name), Some(color), "{name}");
        }
        assert_eq!(preset_color("Light-Grey"), Some(PRESET_COLORS[15]));
        assert_eq!(preset_color("WHITE"), Some(PRESET_COLORS[15]));
        assert_eq!(preset_color("chartreuse"), None);

        let mut s = ShowConfig::new("x", 4).unwrap();
        s.set_color(&[1, 3], Some("#0090ff")).unwrap();
        let colors: Vec<Option<&str>> = s.tracks().iter().map(|t| t.color.as_deref()).collect();
        assert_eq!(colors, [Some("#0090FF"), None, Some("#0090FF"), None]);
        // Invalid color or unknown ID: nothing changes.
        assert!(matches!(
            s.set_color(&[2], Some("blue")),
            Err(CoreError::InvalidColor(_))
        ));
        assert!(matches!(
            s.set_color(&[2, 99], Some("#FFFFFF")),
            Err(CoreError::UnknownTrack(99))
        ));
        assert_eq!(s.track(2).unwrap().color, None);
        s.set_color(&[1, 3], None).unwrap();
        assert!(s.tracks().iter().all(|t| t.color.is_none()));
    }

    #[test]
    fn moving_lanes_keeps_track_numbers() {
        let mut s = ShowConfig::new("x", 6).unwrap();
        assert!(s.has_default_lane_order());
        // Group 5 and 2 (kept in their lane order: 2 then 5) before track 1.
        s.move_lanes(&[5, 2], Some(1)).unwrap();
        assert_eq!(lane_ids(&s), [2, 5, 1, 3, 4, 6]);
        // Track numbers, default names and channels are untouched.
        let ids: Vec<u32> = s.tracks().iter().map(|t| t.id).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6]);
        assert_eq!(s.position(5), Some(5));
        assert_eq!(s.default_name_for(5).unwrap(), "Track-05");
        assert_eq!(s.track(5).unwrap().channel, 5);

        // To the end, and a no-op drop onto the group itself.
        s.move_lanes(&[1], None).unwrap();
        assert_eq!(lane_ids(&s), [2, 5, 3, 4, 6, 1]);
        s.move_lanes(&[3, 4], Some(4)).unwrap();
        assert_eq!(lane_ids(&s), [2, 5, 3, 4, 6, 1]);
        assert!(matches!(
            s.move_lanes(&[9], None),
            Err(CoreError::UnknownTrack(9))
        ));
        assert!(s.move_lanes(&[1], Some(9)).is_err());

        // Shift-click range follows lane order, either direction.
        assert_eq!(s.lane_range(5, 6).unwrap(), [5, 3, 4, 6]);
        assert_eq!(s.lane_range(6, 5).unwrap(), [5, 3, 4, 6]);

        s.reset_lane_order();
        assert_eq!(lane_ids(&s), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn lane_order_back_to_track_order_is_stored_as_default() {
        let mut s = ShowConfig::new("x", 3).unwrap();
        s.move_lanes(&[3], Some(1)).unwrap();
        assert!(!s.has_default_lane_order());
        s.move_lanes(&[3], None).unwrap();
        assert!(s.has_default_lane_order());
    }

    #[test]
    fn new_tracks_go_last_and_removed_tracks_leave_the_lane_order() {
        let mut s = ShowConfig::new("x", 4).unwrap();
        s.move_lanes(&[4], Some(1)).unwrap();
        s.set_track_count(6).unwrap();
        assert_eq!(lane_ids(&s), [4, 1, 2, 3, 5, 6]);
        s.remove_tracks(&[1, 5]).unwrap();
        assert_eq!(lane_ids(&s), [4, 2, 3, 6]);
        // Lowering the count removes from the end of the track numbers
        // (FR-19), not the end of the lanes: tracks 2 and 3 remain.
        s.set_track_count(2).unwrap();
        let ids: Vec<u32> = s.tracks().iter().map(|t| t.id).collect();
        assert_eq!(ids, [2, 3]);
        assert_eq!(lane_ids(&s), [2, 3]);
        assert!(s.has_default_lane_order());
    }
}
