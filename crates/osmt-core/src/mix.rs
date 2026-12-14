// SPDX-License-Identifier: GPL-3.0-or-later
//! The listening mix (FR-38, v0.6) and the play tracks' send level (FR-34).
//!
//! Every track has a base mix: a level, a pan, a mute and a polarity. The
//! mix feeds only the stereo mix (FR-39); it never changes the device
//! outputs, what is recorded or any file. Play tracks also have a send
//! level, what the console gets on the device output.

use serde::{Deserialize, Serialize};

use crate::strip::Strip;

/// Lowest mix level in dB; a level at or below it is off (FR-38).
pub const MIX_OFF_DB: f64 = -90.0;
/// Highest mix level in dB (FR-38).
pub const MAX_MIX_DB: f64 = 10.0;
/// Lowest send level in dB (FR-34).
pub const MIN_SEND_DB: f64 = -24.0;
/// Highest send level in dB (FR-34).
pub const MAX_SEND_DB: f64 = 24.0;

/// A track's mix (FR-38): level, pan, mute and polarity. Each field is
/// omitted from JSON at its default. Values are kept in range by
/// [`TrackMix::repair`] and the setters on [`crate::ShowConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct TrackMix {
    /// Level in dB, [`MIX_OFF_DB`] (off) to [`MAX_MIX_DB`], 0.1 dB steps.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub level_db: f64,
    /// Pan, −1.0 (100 L) to 1.0 (100 R), 0.01 steps.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pan: f64,
    /// Muted in the mix (the stereo mix only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub mute: bool,
    /// Polarity inverted in the mix (the stereo mix only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub invert: bool,
}

// Levels and pans are kept finite by `repair` and the setters.
impl Eq for TrackMix {}

impl TrackMix {
    /// Whether every field is at its default (the mix is then omitted).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the fader is off.
    pub fn is_off(&self) -> bool {
        self.level_db <= MIX_OFF_DB
    }

    /// Clamps and rounds the level and pan (non-finite values become their
    /// defaults, except −∞ dB, which is off).
    pub fn repair(&mut self) {
        self.level_db = clean_mix_level(self.level_db);
        self.pan = clean_pan(self.pan);
    }

    /// The track's linear gains into the stereo mix's left and right:
    /// level × polarity × constant-power pan, 0 when muted or off.
    pub fn gains(&self) -> (f32, f32) {
        if self.mute {
            return (0.0, 0.0);
        }
        let g = mix_level_gain(self.level_db);
        let g = if self.invert { -g } else { g };
        let (l, r) = pan_gains(self.pan);
        (g * l, g * r)
    }
}

/// A track's base mix (FR-38) with its channel strip (FR-48), the track's
/// `mix` in the show file. It reads and changes like the [`TrackMix`] it
/// holds. Only the base mix has a strip: section snapshots and a console
/// grab carry a plain [`TrackMix`], so they can never change it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BaseMix {
    #[serde(flatten)]
    mix: TrackMix,
    /// The channel strip; `None`: Off, with no settings kept.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::strip::lenient"
    )]
    pub strip: Option<Strip>,
}

impl BaseMix {
    /// The strip that processes the track (FR-48): `None` when it has none
    /// or it is switched off.
    pub fn running_strip(&self) -> Option<&Strip> {
        self.strip.as_ref().filter(|s| s.is_on())
    }
}

impl BaseMix {
    /// Whether the mix is at its defaults and has no strip (it is then
    /// omitted).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Clamps and rounds the mix and the strip.
    pub fn repair(&mut self) {
        self.mix.repair();
        if let Some(s) = &mut self.strip {
            s.repair();
        }
    }
}

impl std::ops::Deref for BaseMix {
    type Target = TrackMix;

    fn deref(&self) -> &TrackMix {
        &self.mix
    }
}

impl std::ops::DerefMut for BaseMix {
    fn deref_mut(&mut self) -> &mut TrackMix {
        &mut self.mix
    }
}

/// The stereo mix's settings saved in the show (FR-38): the master level.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct StereoMix {
    /// Master level in dB, [`MIX_OFF_DB`] (off) to [`MAX_MIX_DB`].
    #[serde(default)]
    pub master_db: f64,
}

// Kept finite by `repair` and `ShowConfig::set_master_db`.
impl Eq for StereoMix {}

impl StereoMix {
    /// Whether it is at its defaults (then omitted from the show).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Clamps and rounds the master level.
    pub fn repair(&mut self) {
        self.master_db = clean_mix_level(self.master_db);
    }
}

/// Each track's `(id, left, right)` gains into the stereo mix (FR-38,
/// FR-39): its mix while the lane M/S let it sound (muted, or not soloed
/// while another track is, gives silence).
pub fn listen_gains(show: &crate::ShowConfig) -> Vec<(u32, f32, f32)> {
    listen_gains_in(show, None)
}

/// [`listen_gains`] with the mix of a section (FR-40): each track's entry
/// in `snapshot`, else its base mix.
pub fn listen_gains_in(
    show: &crate::ShowConfig,
    snapshot: Option<&MixSnapshot>,
) -> Vec<(u32, f32, f32)> {
    let solo = show.tracks().iter().any(|t| t.solo);
    show.tracks()
        .iter()
        .map(|t| {
            let sounds = !t.muted && (!solo || t.solo);
            let mix = snapshot.map_or(*t.mix, |s| s.mix_for(t));
            let (l, r) = if sounds { mix.gains() } else { (0.0, 0.0) };
            (t.id, l, r)
        })
        .collect()
}

/// Each track's `(id, left, right)` gains in the mix itself, without the
/// lane M/S (FR-42: a bounce ignores the listening switches): its entry in
/// `snapshot`, else its base mix.
pub fn mix_gains_in(
    show: &crate::ShowConfig,
    snapshot: Option<&MixSnapshot>,
) -> Vec<(u32, f32, f32)> {
    show.tracks()
        .iter()
        .map(|t| {
            let (l, r) = snapshot.map_or(*t.mix, |s| s.mix_for(t)).gains();
            (t.id, l, r)
        })
        .collect()
}

/// One track's mix in a snapshot (FR-40): `track_id` plus the fields of
/// [`TrackMix`], each omitted at its default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MixEntry {
    /// The track.
    pub track_id: u32,
    /// Its mix.
    #[serde(flatten)]
    pub mix: TrackMix,
}

/// A section mix (FR-40): mix level, pan, mute and polarity for the tracks
/// it lists, on a setlist song or a marker. A track not listed uses its
/// base mix; entries for tracks that no longer exist are ignored and kept.
/// Send levels are never part of it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MixSnapshot(pub Vec<MixEntry>);

impl MixSnapshot {
    /// The base mix of every track of `show`.
    pub fn of_show(show: &crate::ShowConfig) -> Self {
        MixSnapshot(
            show.tracks()
                .iter()
                .map(|t| MixEntry {
                    track_id: t.id,
                    mix: *t.mix,
                })
                .collect(),
        )
    }

    /// The entry for `track_id`, if listed.
    pub fn get(&self, track_id: u32) -> Option<TrackMix> {
        self.0
            .iter()
            .find(|e| e.track_id == track_id)
            .map(|e| e.mix)
    }

    /// The mix of `track` in this section: its entry, else its base mix.
    pub fn mix_for(&self, track: &crate::Track) -> TrackMix {
        self.get(track.id).unwrap_or(*track.mix)
    }

    /// Sets (or adds) the entry for `track_id`.
    pub fn set(&mut self, track_id: u32, mix: TrackMix) {
        match self.0.iter_mut().find(|e| e.track_id == track_id) {
            Some(e) => e.mix = mix,
            None => self.0.push(MixEntry { track_id, mix }),
        }
    }

    /// Clamps and rounds every level and pan; a repeated track keeps its
    /// first entry.
    pub fn repair(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.0.retain(|e| seen.insert(e.track_id));
        for e in &mut self.0 {
            e.mix.repair();
        }
    }

    /// The snapshot with `edit` applied to the listed tracks of `show`,
    /// starting from this snapshot's mix of each (its entry, else the base
    /// mix). Other entries, also of tracks that no longer exist, are kept.
    pub fn edited(&self, show: &crate::ShowConfig, ids: &[u32], edit: MixEdit) -> Self {
        let mut out = self.clone();
        for t in show.tracks().iter().filter(|t| ids.contains(&t.id)) {
            let mut m = self.mix_for(t);
            edit.apply(&mut m);
            out.set(t.id, m);
        }
        out
    }

    /// A full copy of this mix in effect (FR-40: a section without a
    /// snapshot gets one before its first change): an entry for every
    /// track of `show` (its entry, else its base mix), plus the entries
    /// kept for tracks that no longer exist.
    pub fn filled(&self, show: &crate::ShowConfig) -> Self {
        let mut out = self.clone();
        for t in show.tracks() {
            if out.get(t.id).is_none() {
                out.set(t.id, *t.mix);
            }
        }
        out
    }
}

/// A change to the mix of some tracks (FR-38, FR-40).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MixEdit {
    /// Set the level (dB).
    Level(f64),
    /// Move the level by this many dB (a group fader move).
    Move(f64),
    /// Set the pan (−1 to 1).
    Pan(f64),
    /// Set the mix mute.
    Mute(bool),
    /// Set the mix polarity.
    Invert(bool),
    /// Set the whole mix (a console grab, FR-41).
    Set(TrackMix),
}

impl MixEdit {
    /// Applies the change, keeping values in range.
    pub fn apply(self, m: &mut TrackMix) {
        match self {
            MixEdit::Level(db) => m.level_db = clean_mix_level(db),
            MixEdit::Move(d) => {
                if d.is_finite() {
                    m.level_db = clean_mix_level(m.level_db + d);
                }
            }
            MixEdit::Pan(p) => m.pan = clean_pan(p),
            MixEdit::Mute(b) => m.mute = b,
            MixEdit::Invert(b) => m.invert = b,
            MixEdit::Set(new) => {
                *m = new;
                m.repair();
            }
        }
    }
}

/// Each track's `(id, left, right)` stereo-mix gains.
pub type TrackGains = Vec<(u32, f32, f32)>;

/// Stereo-mix gains that change at timeline positions, for playback with
/// section mixes (FR-40): `(track_id, left, right)` lists, the base mix
/// before the first section and each section's from its start sample.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GainSchedule {
    /// Gains before the first section.
    pub base: TrackGains,
    /// Section starts (timeline samples, ascending) and their gains.
    pub sections: Vec<(u64, TrackGains)>,
}

impl GainSchedule {
    /// The gain schedule of `session`'s markers with snapshots, with the
    /// base mix, lane mutes and solos of `show` (FR-40).
    pub fn of_session(session: &crate::Session, show: &crate::ShowConfig) -> Self {
        GainSchedule {
            base: listen_gains(show),
            sections: session
                .mix_sections()
                .into_iter()
                .map(|(pos, snap)| (pos, listen_gains_in(show, Some(snap))))
                .collect(),
        }
    }
}

impl GainSchedule {
    /// [`of_session`](Self::of_session) without the lane M/S, for bounces
    /// (FR-42). With `sections` false, the base mix everywhere.
    pub fn of_session_mix(
        session: &crate::Session,
        show: &crate::ShowConfig,
        sections: bool,
    ) -> Self {
        GainSchedule {
            base: mix_gains_in(show, None),
            sections: if sections {
                session
                    .mix_sections()
                    .into_iter()
                    .map(|(pos, snap)| (pos, mix_gains_in(show, Some(snap))))
                    .collect()
            } else {
                Vec::new()
            },
        }
    }
}

/// A mix level clamped to [`MIX_OFF_DB`]..=[`MAX_MIX_DB`] and rounded to
/// 0.1 dB. NaN becomes 0 dB; −∞ is off.
pub fn clean_mix_level(db: f64) -> f64 {
    if db.is_nan() {
        return 0.0;
    }
    round_tenth(db.clamp(MIX_OFF_DB, MAX_MIX_DB))
}

/// A pan clamped to −1..=1 and rounded to 0.01; NaN becomes the centre.
pub fn clean_pan(pan: f64) -> f64 {
    if pan.is_nan() {
        return 0.0;
    }
    let p = (pan.clamp(-1.0, 1.0) * 100.0).round() / 100.0;
    if p == 0.0 {
        0.0
    } else {
        p
    }
}

/// A send level clamped to [`MIN_SEND_DB`]..=[`MAX_SEND_DB`] and rounded
/// to 0.1 dB; a non-finite value becomes 0 dB.
pub fn clean_send(db: f64) -> f64 {
    if !db.is_finite() {
        return 0.0;
    }
    round_tenth(db.clamp(MIN_SEND_DB, MAX_SEND_DB))
}

/// Linear gain of a mix level: 0 when off, exactly 1.0 at 0 dB.
pub fn mix_level_gain(db: f64) -> f32 {
    if db <= MIX_OFF_DB {
        0.0
    } else {
        db_gain(db)
    }
}

/// Linear gain of a send level: exactly 1.0 at 0 dB.
pub fn send_gain(db: f64) -> f32 {
    db_gain(db)
}

/// Constant-power pan gains (left, right): (1, 0) at 100 L, both
/// √½ (−3 dB) at the centre, (0, 1) at 100 R.
pub fn pan_gains(pan: f64) -> (f32, f32) {
    if pan == 0.0 {
        return (
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        );
    }
    let a = (pan.clamp(-1.0, 1.0) + 1.0) * std::f64::consts::FRAC_PI_4;
    (a.cos() as f32, a.sin() as f32)
}

fn db_gain(db: f64) -> f32 {
    if db == 0.0 {
        1.0
    } else {
        10f64.powf(db / 20.0) as f32
    }
}

fn round_tenth(v: f64) -> f64 {
    let t = (v * 10.0).round() / 10.0;
    // No negative zero in files.
    if t == 0.0 {
        0.0
    } else {
        t
    }
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_clamp_round_and_switch_off() {
        assert_eq!(clean_mix_level(-3.54), -3.5);
        assert_eq!(clean_mix_level(20.0), MAX_MIX_DB);
        assert_eq!(clean_mix_level(-200.0), MIX_OFF_DB);
        assert_eq!(clean_mix_level(f64::NEG_INFINITY), MIX_OFF_DB);
        assert_eq!(clean_mix_level(f64::NAN), 0.0);
        assert_eq!(clean_mix_level(-0.01).to_bits(), 0f64.to_bits());
        assert_eq!(mix_level_gain(MIX_OFF_DB), 0.0);
        assert_eq!(mix_level_gain(0.0), 1.0);
        assert!((mix_level_gain(-6.0) - 0.501_187).abs() < 1e-6);
        assert_eq!(clean_send(30.0), MAX_SEND_DB);
        assert_eq!(clean_send(f64::INFINITY), 0.0);
        assert_eq!(send_gain(0.0), 1.0);
    }

    #[test]
    fn pans_are_constant_power() {
        assert_eq!(clean_pan(-1.5), -1.0);
        assert_eq!(clean_pan(0.333), 0.33);
        assert_eq!(clean_pan(f64::NAN), 0.0);
        let (l, r) = pan_gains(0.0);
        assert!((20.0 * l.log10() + 3.0103).abs() < 1e-3, "−3 dB centre");
        assert_eq!(l, r);
        let (l, r) = pan_gains(-1.0);
        assert!((l - 1.0).abs() < 1e-7 && r.abs() < 1e-7);
        let (l, r) = pan_gains(1.0);
        assert!(l.abs() < 1e-7 && (r - 1.0).abs() < 1e-7);
        for p in [-0.7, -0.2, 0.4, 0.9] {
            let (l, r) = pan_gains(p);
            assert!((l * l + r * r - 1.0).abs() < 1e-6, "power at {p}");
        }
    }

    #[test]
    fn listening_follows_the_lane_mute_and_solo() {
        let mut show = crate::ShowConfig::new("T", 3).unwrap();
        let c = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(listen_gains(&show), vec![(1, c, c), (2, c, c), (3, c, c)]);
        show.set_muted(1, true).unwrap();
        show.set_mix_mute(&[3], true).unwrap();
        assert_eq!(
            listen_gains(&show),
            vec![(1, 0.0, 0.0), (2, c, c), (3, 0.0, 0.0)]
        );
        show.set_solo(3, true).unwrap();
        assert_eq!(listen_gains(&show)[1], (2, 0.0, 0.0), "not soloed");
    }

    #[test]
    fn gains_combine_level_polarity_pan_and_mute() {
        let mut m = TrackMix::default();
        assert!(m.is_default());
        let c = std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(m.gains(), (c, c));
        m.invert = true;
        assert_eq!(m.gains(), (-c, -c));
        m.pan = -1.0;
        m.level_db = -6.0;
        let (l, r) = m.gains();
        assert!((l + mix_level_gain(-6.0)).abs() < 1e-6 && r.abs() < 1e-7);
        m.mute = true;
        assert_eq!(m.gains(), (0.0, 0.0));
        let off = TrackMix {
            level_db: MIX_OFF_DB,
            ..TrackMix::default()
        };
        assert!(off.is_off());
        assert_eq!(off.gains(), (0.0, 0.0));
    }
}
