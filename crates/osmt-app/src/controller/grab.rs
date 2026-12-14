// SPDX-License-Identifier: GPL-3.0-or-later

//! Grabbing the mix from the console (FR-41): where a grab goes, each
//! track's mix there now (for the preview), and applying the changes.
//!
//! - From the mixer a grab fills the base mix, or the current section's
//!   snapshot with section mixes on (FR-40); from the Setlist window, a
//!   song's snapshot (the user recalls that song's scene on the console
//!   first: the app never recalls a scene).
//! - Only level, pan and mute change; polarity is kept and a play track's
//!   send level (FR-34) is never touched.
//! - The console is read on a background thread by the app; this module
//!   never talks to the console.

use osmt_console::MixPlan;
use osmt_core::{MixEdit, MixSnapshot, Track, TrackMix};

use super::{msg, AppResult, Controller, MixSection};

/// Where a mix grab goes (FR-41).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrabTarget {
    /// The base mix.
    Base,
    /// The section starting at this marker.
    Marker(u32),
    /// A setlist song's snapshot.
    Song(u32),
}

impl Controller {
    /// Where a grab from the mixer goes: the section the mixer edits.
    pub fn mixer_grab_target(&self) -> GrabTarget {
        match self.mix_section() {
            MixSection::Off | MixSection::Base => GrabTarget::Base,
            MixSection::Marker { id, .. } => GrabTarget::Marker(id),
        }
    }

    /// The target in words, e.g. `the base mix`, `section "Verse"`.
    pub fn grab_target_text(&self, target: GrabTarget) -> String {
        match target {
            GrabTarget::Base => "the base mix".to_owned(),
            GrabTarget::Marker(id) => {
                let name = self
                    .session
                    .as_ref()
                    .and_then(|s| s.markers.iter().find(|m| m.id == id))
                    .map_or_else(|| format!("marker {id}"), |m| m.name.clone());
                format!("section \"{name}\"")
            }
            GrabTarget::Song(id) => {
                let name = self
                    .setlist()
                    .and_then(|l| l.song(id))
                    .map_or_else(|| format!("song {id}"), |s| s.name.clone());
                format!("song \"{name}\"")
            }
        }
    }

    /// The snapshot the target has now (`None`: the base mix applies).
    fn grab_snapshot(&self, target: GrabTarget) -> Option<MixSnapshot> {
        match target {
            GrabTarget::Base => None,
            GrabTarget::Marker(id) => {
                let s = self.session.as_ref()?;
                let m = s.markers.iter().find(|m| m.id == id)?;
                match &m.mix {
                    Some(own) => Some(own.clone()),
                    None => s.mix_in_effect(s.marker_timeline_position(m)?).cloned(),
                }
            }
            GrabTarget::Song(id) => self.setlist()?.song(id)?.mix.clone(),
        }
    }

    /// Each track's mix in the target now, for [`MixPlan::new`].
    pub fn grab_current(&self, target: GrabTarget) -> impl Fn(&Track) -> TrackMix {
        let snap = self.grab_snapshot(target);
        move |t: &Track| snap.as_ref().map_or(*t.mix, |s| s.mix_for(t))
    }

    /// Applies a grab preview to its target (FR-41). Returns how many
    /// tracks changed. A section or song gets a full snapshot (its mix in
    /// effect, with the grabbed values); a section's goes through the disk
    /// writer while recording, never into a WAV.
    pub fn apply_grab(&mut self, target: GrabTarget, plan: &MixPlan) -> AppResult<usize> {
        let changes = plan.changes();
        let changes: Vec<(u32, TrackMix)> = changes
            .into_iter()
            .filter(|(id, _)| self.show.track(*id).is_some())
            .collect();
        let n = changes.len();
        match target {
            GrabTarget::Base => {
                self.edit_show(|s| {
                    for (id, m) in &changes {
                        s.edit_mix(&[*id], MixEdit::Set(*m))?;
                    }
                    Ok::<_, osmt_core::CoreError>(())
                })?;
            }
            GrabTarget::Marker(id) => {
                if self
                    .session
                    .as_ref()
                    .is_none_or(|s| !s.markers.iter().any(|m| m.id == id))
                {
                    return msg("The section's marker no longer exists.");
                }
                let snap = self.grabbed_snapshot(target, &changes);
                self.set_marker_mix(id, Some(snap))?;
            }
            GrabTarget::Song(id) => {
                let snap = self.grabbed_snapshot(target, &changes);
                self.set_song_mix(id, Some(snap))?;
            }
        }
        let text = self.grab_target_text(target);
        self.info(format!(
            "Mix grabbed from the console into {text}: {n} tracks changed."
        ));
        Ok(n)
    }

    /// The target's mix in effect as a full snapshot, with `changes`.
    fn grabbed_snapshot(&self, target: GrabTarget, changes: &[(u32, TrackMix)]) -> MixSnapshot {
        let mut snap = self
            .grab_snapshot(target)
            .unwrap_or_default()
            .filled(&self.show);
        for (id, m) in changes {
            let mut m = *m;
            m.repair();
            snap.set(*id, m);
        }
        snap
    }
}
