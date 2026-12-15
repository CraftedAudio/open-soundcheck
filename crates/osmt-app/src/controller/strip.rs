// SPDX-License-Identifier: GPL-3.0-or-later

//! Channel strips in the controller (FR-48).
//!
//! - A track's strip is Off, Light or S-Channel. Switching to Off keeps
//!   the settings (`"on": false`), so switching back restores them;
//!   switching between Light and S-Channel starts from the new type's
//!   defaults (the app asks first: [`Controller::strip_switch_replaces`]).
//! - Strip edits change the show's base mix only, never a section mix
//!   (FR-40), and apply at once, while recording too: the stereo mix
//!   picks them up on its next sync. They never change the recording.
//! - Presets: the factory presets in `osmt-core`, and user presets per
//!   type, one file per type in the app's settings folder (not the show).
//! - Copy strip and Paste strip to the selected tracks, and Reset.

use std::path::{Path, PathBuf};

use osmt_core::strip_presets::{factory_presets, FactoryPreset};
use osmt_core::{CoreError, PresetError, Strip, StripKind, UserPresets};
use osmt_engine::StripReading;

use super::{msg, AppError, AppResult, Controller};

/// The controller's strip state: the copied strip and the user presets.
#[derive(Debug)]
pub(super) struct StripCtl {
    clipboard: Option<Strip>,
    /// Where the user preset files are; `None`: kept in memory only.
    folder: Option<PathBuf>,
    light: PresetList,
    s_channel: PresetList,
}

/// One type's user presets and whether its file may be written.
#[derive(Debug)]
struct PresetList {
    list: UserPresets,
    /// Why the file could not be read: it is then never overwritten.
    unreadable: Option<String>,
}

impl PresetList {
    fn load(kind: StripKind, folder: Option<&Path>) -> Self {
        let empty = PresetList {
            list: UserPresets::new(kind),
            unreadable: None,
        };
        let Some(path) = folder.map(|f| f.join(UserPresets::file_name(kind))) else {
            return empty;
        };
        match std::fs::read(&path) {
            Ok(bytes) => match UserPresets::from_json(&bytes, kind) {
                Ok(list) => PresetList {
                    list,
                    unreadable: None,
                },
                Err(e) => {
                    tracing::warn!("ignoring strip presets {}: {e}", path.display());
                    PresetList {
                        unreadable: Some(format!("{}: {e}", path.display())),
                        ..empty
                    }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => empty,
            Err(e) => PresetList {
                unreadable: Some(format!("{}: {e}", path.display())),
                ..empty
            },
        }
    }
}

impl StripCtl {
    /// The user presets from `folder`.
    pub(super) fn new(folder: Option<PathBuf>) -> Self {
        StripCtl {
            clipboard: None,
            light: PresetList::load(StripKind::Light, folder.as_deref()),
            s_channel: PresetList::load(StripKind::SChannel, folder.as_deref()),
            folder,
        }
    }

    fn list(&self, kind: StripKind) -> &PresetList {
        match kind {
            StripKind::Light => &self.light,
            StripKind::SChannel => &self.s_channel,
        }
    }

    fn list_mut(&mut self, kind: StripKind) -> &mut PresetList {
        match kind {
            StripKind::Light => &mut self.light,
            StripKind::SChannel => &mut self.s_channel,
        }
    }
}

fn preset_error(e: PresetError) -> AppError {
    match e {
        PresetError::File(e) => AppError::Core(e),
        e => AppError::Msg(e.to_string()),
    }
}

impl Controller {
    /// A track's strip as stored, also when it is switched Off with its
    /// settings kept.
    pub fn track_strip(&self, id: u32) -> Option<&Strip> {
        self.show.track(id)?.mix.strip.as_ref()
    }

    /// The type a track's strip plays as: `None` for Off.
    pub fn strip_choice(&self, id: u32) -> Option<StripKind> {
        let t = self.show.track(id)?;
        t.mix.running_strip().map(Strip::kind)
    }

    /// The listed tracks whose strip of the other type choosing `kind`
    /// would replace (on or off): the app asks first (FR-48).
    pub fn strip_switch_replaces(&self, ids: &[u32], kind: StripKind) -> Vec<u32> {
        ids.iter()
            .copied()
            .filter(|&id| self.track_strip(id).is_some_and(|s| s.kind() != kind))
            .collect()
    }

    /// Sets the strip type of every listed track (FR-48). Off (`None`)
    /// switches the strip off and keeps its settings. A type switches on a
    /// strip of that type with its settings, or starts from the type's
    /// defaults (no strip yet, or one of the other type, which is
    /// replaced: ask first with [`strip_switch_replaces`]). Nothing
    /// changes if any ID is unknown.
    ///
    /// [`strip_switch_replaces`]: Self::strip_switch_replaces
    pub fn set_strip_kind(&mut self, ids: &[u32], kind: Option<StripKind>) -> AppResult<()> {
        self.check_strip_ids(ids)?;
        for &id in ids {
            let strip = match (self.track_strip(id).cloned(), kind) {
                (None, None) => continue,
                (Some(mut s), None) => {
                    s.set_on(false);
                    s
                }
                (Some(mut s), Some(k)) if s.kind() == k => {
                    s.set_on(true);
                    s
                }
                (_, Some(k)) => Strip::new(k),
            };
            self.show.set_strip(&[id], Some(strip))?;
        }
        self.show_dirty = true;
        Ok(())
    }

    /// Replaces one track's strip settings (the editor; FR-48). Takes
    /// effect at once in the stereo mix, also while recording.
    pub fn set_track_strip(&mut self, id: u32, strip: Strip) -> AppResult<()> {
        self.show.set_strip(&[id], Some(strip))?;
        self.show_dirty = true;
        Ok(())
    }

    /// Puts every listed track's strip back to its type's defaults, switched
    /// on (FR-48 Reset). Tracks without a strip are left Off.
    pub fn reset_strip(&mut self, ids: &[u32]) -> AppResult<()> {
        self.check_strip_ids(ids)?;
        for &id in ids {
            if let Some(kind) = self.track_strip(id).map(Strip::kind) {
                self.show.set_strip(&[id], Some(Strip::new(kind)))?;
            }
        }
        self.show_dirty = true;
        Ok(())
    }

    /// Copies a track's strip, also one switched Off (FR-48 Copy strip).
    pub fn copy_strip(&mut self, id: u32) -> AppResult<()> {
        if self.show.track(id).is_none() {
            return Err(CoreError::UnknownTrack(id).into());
        }
        match self.track_strip(id).cloned() {
            Some(s) => {
                self.strips.clipboard = Some(s);
                Ok(())
            }
            None => msg("This track has no strip to copy."),
        }
    }

    /// The copied strip.
    pub fn strip_clipboard(&self) -> Option<&Strip> {
        self.strips.clipboard.as_ref()
    }

    /// The listed tracks whose strip of the other type a paste would
    /// replace: the app asks first, as when switching the type.
    pub fn paste_replaces(&self, ids: &[u32]) -> Vec<u32> {
        match &self.strips.clipboard {
            Some(c) => self.strip_switch_replaces(ids, c.kind()),
            None => Vec::new(),
        }
    }

    /// Puts the copied strip on every listed track (FR-48 Paste strip),
    /// replacing their strips.
    pub fn paste_strip(&mut self, ids: &[u32]) -> AppResult<()> {
        let Some(strip) = self.strips.clipboard.clone() else {
            return msg("Copy a strip first.");
        };
        self.check_strip_ids(ids)?;
        self.show.set_strip(ids, Some(strip))?;
        self.show_dirty = true;
        Ok(())
    }

    /// The factory presets of a type (FR-48), in their listed order.
    pub fn factory_strip_presets(&self, kind: StripKind) -> Vec<FactoryPreset> {
        factory_presets(kind)
    }

    /// Puts a preset (factory or user) on a track: its strip becomes the
    /// preset, switched on. Ask first if it replaces the other type.
    pub fn apply_strip_preset(&mut self, id: u32, preset: &Strip) -> AppResult<()> {
        let mut s = preset.clone();
        s.set_on(true);
        self.set_track_strip(id, s)
    }

    /// The user presets of a type (FR-48).
    pub fn user_strip_presets(&self, kind: StripKind) -> &UserPresets {
        &self.strips.list(kind).list
    }

    /// Where the user presets of a type are kept (`None`: in memory only).
    pub fn user_presets_path(&self, kind: StripKind) -> Option<PathBuf> {
        let dir = self.strips.folder.as_ref()?;
        Some(dir.join(UserPresets::file_name(kind)))
    }

    /// Keeps the user presets in `folder` (the settings folder; tests use
    /// their own) and loads them from there.
    pub fn set_presets_folder(&mut self, folder: Option<PathBuf>) {
        let clipboard = self.strips.clipboard.take();
        self.strips = StripCtl::new(folder);
        self.strips.clipboard = clipboard;
    }

    /// Saves `strip` as a user preset of its type; a preset of that name
    /// is replaced.
    pub fn save_user_preset(&mut self, name: &str, strip: &Strip) -> AppResult<()> {
        self.edit_user_presets(strip.kind(), |l| l.save(name, strip))
    }

    /// Renames a user preset.
    pub fn rename_user_preset(&mut self, kind: StripKind, from: &str, to: &str) -> AppResult<()> {
        self.edit_user_presets(kind, |l| l.rename(from, to))
    }

    /// Deletes a user preset.
    pub fn delete_user_preset(&mut self, kind: StripKind, name: &str) -> AppResult<()> {
        self.edit_user_presets(kind, |l| l.delete(name))
    }

    /// Changes a type's user presets and writes its file (a temporary
    /// file, then renamed). A file that could not be read is never
    /// overwritten; nothing changes if writing fails.
    fn edit_user_presets(
        &mut self,
        kind: StripKind,
        edit: impl FnOnce(&mut UserPresets) -> Result<(), PresetError>,
    ) -> AppResult<()> {
        if let Some(why) = &self.strips.list(kind).unreadable {
            return msg(format!(
                "The {} presets file could not be read, so it is not changed: {why}",
                kind.label()
            ));
        }
        let mut list = self.strips.list(kind).list.clone();
        edit(&mut list).map_err(preset_error)?;
        if let Some(path) = self.user_presets_path(kind) {
            let json = list.to_json().map_err(preset_error)?;
            write_atomically(&path, &json)
                .map_err(|e| AppError::Msg(format!("Could not save {}: {e}", path.display())))?;
        }
        self.strips.list_mut(kind).list = list;
        Ok(())
    }

    /// A track's strip meters since the last call (FR-48): gain reduction
    /// and peaks from the mix thread. `None` while its strip is not
    /// running in the stereo mix.
    pub fn strip_reading(&self, id: u32) -> Option<StripReading> {
        let meters = match &self.player {
            Some(p) => p.strip_meters(id),
            None => self.recorder.as_ref()?.strip_meters(id),
        };
        meters.map(|m| m.take())
    }

    fn check_strip_ids(&self, ids: &[u32]) -> AppResult<()> {
        match ids.iter().find(|&&id| self.show.track(id).is_none()) {
            Some(&id) => Err(CoreError::UnknownTrack(id).into()),
            None => Ok(()),
        }
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}
