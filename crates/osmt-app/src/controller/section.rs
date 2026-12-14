// SPDX-License-Identifier: GPL-3.0-or-later

//! Section mixes in the controller (FR-40).
//!
//! - With **Section mixes** on (saved in the show), the mix in effect is
//!   the snapshot of the latest marker at or before the current position
//!   that has one, else the base mix. The current position is the record
//!   position while recording, else the playhead.
//! - Mixer edits go to the **current section** (the latest marker at or
//!   before that position; the base mix before the first marker): a
//!   section without a snapshot first gets a full copy of the mix in
//!   effect. While recording they go through the disk writer, which owns
//!   the session; otherwise into `session.json` at once. Never a WAV.
//! - In playback the player gets a gain schedule of every section, so the
//!   stereo mix switches at each marker's exact sample; while recording or
//!   idle the stereo mix follows the mix in effect every tick.
//! - **Save to song** copies the mix in effect to the setlist song of the
//!   current section's marker, in the show only.

use osmt_core::{
    CoreError, GainSchedule, Marker, MarkerKind, MixEdit, MixSnapshot, Song, Track, TrackMix,
};
use osmt_engine::MarkerEdit;

use super::{msg, AppResult, Controller};

/// The section the mixer edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MixSection {
    /// Section mixes are off: the base mix everywhere.
    Off,
    /// Before the first marker: the base mix.
    Base,
    /// The section starting at this marker.
    Marker {
        /// Marker ID.
        id: u32,
        /// Marker name.
        name: String,
        /// Whether the marker has its own snapshot (else it continues the
        /// mix before it).
        own: bool,
    },
}

impl Controller {
    /// Whether section mixes are on (FR-40).
    pub fn section_mixes(&self) -> bool {
        self.show.section_mixes
    }

    /// Switches section mixes on or off (saved in the show). Off, the base
    /// mix applies everywhere and snapshots stay stored.
    pub fn set_section_mixes(&mut self, on: bool) {
        if self.show.section_mixes != on {
            self.show.section_mixes = on;
            self.show_dirty = true;
        }
    }

    /// The current section's marker, with section mixes on.
    fn mix_marker(&self) -> Option<&Marker> {
        if !self.show.section_mixes {
            return None;
        }
        self.section_marker()
    }

    /// The section mixer edits go to (FR-40).
    pub fn mix_section(&self) -> MixSection {
        if !self.show.section_mixes {
            return MixSection::Off;
        }
        match self.mix_marker() {
            Some(m) => MixSection::Marker {
                id: m.id,
                name: m.name.clone(),
                own: m.mix.is_some(),
            },
            None => MixSection::Base,
        }
    }

    /// The snapshot in effect (FR-40); `None`: the base mix.
    pub fn mix_in_effect(&self) -> Option<&MixSnapshot> {
        if !self.show.section_mixes {
            return None;
        }
        self.session.as_ref()?.mix_in_effect(self.position())
    }

    /// A track's mix as it is in effect now (the mixer shows this).
    pub fn track_mix(&self, t: &Track) -> TrackMix {
        self.mix_in_effect().map_or(*t.mix, |s| s.mix_for(t))
    }

    /// Applies a mixer change to the listed tracks: to the base mix, or to
    /// the current section (FR-40). Nothing changes if any ID is unknown.
    pub(crate) fn edit_mix(&mut self, ids: &[u32], edit: MixEdit) -> AppResult<()> {
        if let Some(&id) = ids.iter().find(|id| self.show.track(**id).is_none()) {
            return Err(CoreError::UnknownTrack(id).into());
        }
        let Some((marker, own)) = self.mix_marker().map(|m| (m.id, m.mix.clone())) else {
            self.show.edit_mix(ids, edit)?;
            self.show_dirty = true;
            return Ok(());
        };
        let snap = match own {
            Some(s) => s,
            None => self
                .mix_in_effect()
                .cloned()
                .unwrap_or_default()
                .filled(&self.show),
        };
        let new = snap.edited(&self.show, ids, edit);
        self.set_marker_mix(marker, Some(new))
    }

    /// Sets or clears a marker's snapshot (FR-40): through the disk writer
    /// while recording, else in `session.json` at once.
    pub fn set_marker_mix(&mut self, id: u32, mix: Option<MixSnapshot>) -> AppResult<()> {
        if self.rec.is_some() {
            self.edit_recording_marker(id, MarkerEdit::Mix(mix.clone()))?;
            // Shown at once; the writer's event confirms it.
            if let Some(s) = &mut self.session {
                s.set_marker_mix(id, mix);
            }
            return Ok(());
        }
        self.edit_session(|s| {
            if s.set_marker_mix(id, mix) {
                Ok(())
            } else {
                msg("No such marker.")
            }
        })
    }

    /// The setlist song of the current section's marker, if it starts one
    /// (for **Save to song**).
    pub fn section_song(&self) -> Option<&Song> {
        let m = self.mix_marker()?;
        if m.kind == Some(MarkerKind::SongEnd) {
            return None;
        }
        self.show.setlist.as_ref()?.song(m.song?)
    }

    /// Whether **Save to song** can run: the section's marker belongs to a
    /// setlist song and a snapshot is in effect.
    pub fn can_save_to_song(&self) -> bool {
        self.section_song().is_some() && self.mix_in_effect().is_some()
    }

    /// Copies the mix in effect to the current section's setlist song
    /// (FR-40), in the show only, so the next show starts from it.
    pub fn save_section_to_song(&mut self) -> AppResult<()> {
        let Some(song) = self.section_song().map(|s| s.id) else {
            return msg("The current section is not a setlist song's.");
        };
        let Some(snap) = self.mix_in_effect().cloned() else {
            return msg("The section has no mix of its own yet.");
        };
        let name = self.set_song_mix(song, Some(snap))?;
        self.info(format!("Mix saved to \"{name}\"."));
        Ok(())
    }

    /// Sets or clears a setlist song's snapshot (FR-40); returns the song's
    /// name. Applies to the current recording's next starts at once.
    pub fn set_song_mix(&mut self, song: u32, mix: Option<MixSnapshot>) -> AppResult<String> {
        if self.setlist().and_then(|l| l.song(song)).is_none() {
            return msg("No such song.");
        }
        let mix = mix.map(|mut m| {
            m.repair();
            m
        });
        Ok(self.edit_setlist(|l| {
            let s = l.songs.iter_mut().find(|s| s.id == song);
            s.map(|s| {
                s.mix = mix;
                s.name.clone()
            })
            .unwrap_or_default()
        }))
    }

    /// The gain schedule the player should have (FR-40): with section
    /// mixes on and a snapshot on some marker.
    fn wanted_schedule(&self) -> Option<GainSchedule> {
        if !self.show.section_mixes {
            return None;
        }
        let s = self.session.as_ref()?;
        if !s.markers.iter().any(|m| m.mix.is_some()) {
            return None;
        }
        Some(GainSchedule::of_session(s, &self.show))
    }

    /// Keeps the player's gain schedule up to date (from the tick, while
    /// the stereo mix is on).
    pub(super) fn section_sync_player(&mut self) {
        let wanted = self.wanted_schedule();
        let Some(p) = &mut self.player else {
            self.sent_schedule = None;
            return;
        };
        if self.sent_schedule.as_ref() != Some(&wanted) {
            p.set_mix_schedule(wanted.as_ref());
            self.sent_schedule = Some(wanted);
        }
        p.flush_mix_schedule();
    }
}
