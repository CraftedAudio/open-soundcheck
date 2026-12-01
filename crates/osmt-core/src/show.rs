// SPDX-License-Identifier: GPL-3.0-or-later

//! Show config (`.osmt`): track count, names and channel numbers (FR-18 to FR-22).

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

/// `format` value of a show config file.
pub const SHOW_FORMAT: &str = "osmt-show";
/// Show config version written by this build.
pub const SHOW_VERSION: u32 = 1;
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

/// One mono track (FR-03).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

impl Track {
    /// Whether the track's channel exists on a device with `device_channels`
    /// channels (FR-22).
    pub fn is_available(&self, device_channels: u32) -> bool {
        self.channel <= device_channels
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A reusable show config (FR-21). Tracks are kept valid by the editing
/// methods: 1 to 256 tracks, unique non-zero IDs, channels from 1, and a
/// non-empty name on every track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Recording folder used last, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recording_folder: Option<PathBuf>,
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
    /// 1…n, disarmed, at 48 kHz / 24-bit.
    pub fn new(name: impl Into<String>, track_count: usize) -> Result<Self> {
        check_count(track_count)?;
        let mut show = ShowConfig {
            format: SHOW_FORMAT.to_owned(),
            version: SHOW_VERSION,
            name: name.into(),
            sample_rate: DEFAULT_SAMPLE_RATE,
            sample_format: SampleFormat::default(),
            tracks: Vec::new(),
            last_recording_folder: None,
        };
        show.add_tracks(track_count);
        Ok(show)
    }

    /// The tracks, in display order.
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
            if device_channels.is_none_or(|dc| t.is_available(dc)) {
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
            .filter(|t| t.armed && t.is_available(device_channels))
            .collect()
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
        }
        Ok(())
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
            });
        }
    }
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
}
