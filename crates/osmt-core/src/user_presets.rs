// SPDX-License-Identifier: GPL-3.0-or-later
//! The strips' user presets (FR-48).
//!
//! User presets are an app setting, not part of the show: one file per
//! strip type in the app's settings folder ([`UserPresets::file_name`]),
//! `{ "format": "osmt-strip-presets", "version": 1, "type": "light",
//! "presets": [ { "name": "My kick", "strip": { "type": "light", … } } ] }`.
//! A strip in the list is stored like a track's `mix.strip`; one this
//! version cannot read, or of the other type, is left out on load.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{CoreError, Strip, StripKind};

/// The `format` of a user preset file.
pub const USER_PRESETS_FORMAT: &str = "osmt-strip-presets";
/// The newest user preset file version this build reads and writes.
pub const USER_PRESETS_VERSION: u32 = 1;
/// The longest preset name, in characters.
pub const PRESET_NAME_MAX: usize = 64;

/// Why a user preset change or file was refused.
#[derive(Debug, thiserror::Error)]
pub enum PresetError {
    /// The file could not be read.
    #[error(transparent)]
    File(#[from] CoreError),
    /// The file is for the other strip type.
    #[error("the file holds {found} presets, not {expected}")]
    WrongType {
        /// The type the list is for.
        expected: &'static str,
        /// The type in the file.
        found: String,
    },
    /// The name is empty (after trimming).
    #[error("a preset needs a name")]
    EmptyName,
    /// The name is longer than [`PRESET_NAME_MAX`] characters.
    #[error("a preset name has at most {PRESET_NAME_MAX} characters")]
    LongName,
    /// Another preset has this name.
    #[error("a preset named \"{0}\" already exists")]
    NameTaken(String),
    /// No preset has this name.
    #[error("no preset named \"{0}\"")]
    NotFound(String),
    /// The strip is of the other type.
    #[error("a {strip} strip cannot be a {list} preset")]
    StripType {
        /// The strip's type.
        strip: &'static str,
        /// The list's type.
        list: &'static str,
    },
}

/// One user preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPreset {
    /// Its name, unique within its type (ignoring case).
    pub name: String,
    /// The strip it sets; always switched on.
    pub strip: Strip,
}

/// The user presets of one strip type, in the order they were saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPresets {
    kind: StripKind,
    presets: Vec<UserPreset>,
}

#[derive(Serialize, Deserialize)]
struct FileEntry {
    name: String,
    #[serde(deserialize_with = "crate::strip::lenient", default)]
    strip: Option<Strip>,
}

impl UserPresets {
    /// No presets of this type.
    pub fn new(kind: StripKind) -> Self {
        UserPresets {
            kind,
            presets: Vec::new(),
        }
    }

    /// The file a type's presets are kept in, inside the settings folder.
    pub fn file_name(kind: StripKind) -> &'static str {
        match kind {
            StripKind::Light => "strip-presets-light.json",
            StripKind::SChannel => "strip-presets-s-channel.json",
        }
    }

    /// The type.
    pub fn kind(&self) -> StripKind {
        self.kind
    }

    /// The presets.
    pub fn presets(&self) -> &[UserPreset] {
        &self.presets
    }

    /// The preset with this name (ignoring case).
    pub fn get(&self, name: &str) -> Option<&UserPreset> {
        self.position(name).map(|i| &self.presets[i])
    }

    fn position(&self, name: &str) -> Option<usize> {
        let name = name.trim().to_lowercase();
        self.presets
            .iter()
            .position(|p| p.name.to_lowercase() == name)
    }

    /// Saves `strip` as `name`, replacing a preset of that name (that is
    /// how a preset is updated). The preset is stored switched on.
    pub fn save(&mut self, name: &str, strip: &Strip) -> Result<(), PresetError> {
        let name = clean_name(name)?;
        if strip.kind() != self.kind {
            return Err(PresetError::StripType {
                strip: strip.kind().label(),
                list: self.kind.label(),
            });
        }
        let mut strip = strip.clone();
        strip.set_on(true);
        strip.repair();
        match self.position(&name) {
            Some(i) => self.presets[i] = UserPreset { name, strip },
            None => self.presets.push(UserPreset { name, strip }),
        }
        Ok(())
    }

    /// Renames a preset; refused if another one has the new name.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), PresetError> {
        let to = clean_name(to)?;
        let i = self
            .position(from)
            .ok_or_else(|| PresetError::NotFound(from.trim().to_owned()))?;
        match self.position(&to) {
            Some(j) if j != i => Err(PresetError::NameTaken(self.presets[j].name.clone())),
            _ => {
                self.presets[i].name = to;
                Ok(())
            }
        }
    }

    /// Deletes a preset.
    pub fn delete(&mut self, name: &str) -> Result<(), PresetError> {
        let i = self
            .position(name)
            .ok_or_else(|| PresetError::NotFound(name.trim().to_owned()))?;
        self.presets.remove(i);
        Ok(())
    }

    /// The file's JSON.
    pub fn to_json(&self) -> Result<Vec<u8>, PresetError> {
        let entries: Vec<FileEntry> = self
            .presets
            .iter()
            .map(|p| FileEntry {
                name: p.name.clone(),
                strip: Some(p.strip.clone()),
            })
            .collect();
        let v = serde_json::json!({
            "format": USER_PRESETS_FORMAT,
            "version": USER_PRESETS_VERSION,
            "type": self.kind.id(),
            "presets": entries,
        });
        Ok(serde_json::to_vec_pretty(&v).map_err(CoreError::from)?)
    }

    /// Reads a file of `kind`'s presets. Refuses another format, a newer
    /// version and the other type's file; leaves out presets it cannot
    /// read, of the other type, without a name or with a name already
    /// listed.
    pub fn from_json(bytes: &[u8], kind: StripKind) -> Result<Self, PresetError> {
        let v: Value = serde_json::from_slice(bytes).map_err(CoreError::from)?;
        let format = v.get("format").and_then(Value::as_str).unwrap_or_default();
        if format != USER_PRESETS_FORMAT {
            return Err(CoreError::WrongFormat {
                expected: USER_PRESETS_FORMAT,
                found: format.to_owned(),
            }
            .into());
        }
        let version = v
            .get("version")
            .and_then(Value::as_u64)
            .ok_or(CoreError::MissingVersion)?;
        if version == 0 || version > u64::from(USER_PRESETS_VERSION) {
            return Err(CoreError::UnsupportedVersion {
                found: version,
                supported: USER_PRESETS_VERSION,
            }
            .into());
        }
        let found = v.get("type").and_then(Value::as_str).unwrap_or_default();
        if found != kind.id() {
            return Err(PresetError::WrongType {
                expected: kind.label(),
                found: found.to_owned(),
            });
        }
        let mut out = UserPresets::new(kind);
        let entries = v.get("presets").and_then(Value::as_array);
        for e in entries.into_iter().flatten() {
            let Ok(FileEntry {
                name,
                strip: Some(strip),
            }) = FileEntry::deserialize(e)
            else {
                continue;
            };
            if strip.kind() == kind && out.get(&name).is_none() {
                // A name that is not allowed is skipped like an unreadable
                // entry.
                let _ = out.save(&name, &strip);
            }
        }
        Ok(out)
    }
}

/// A preset name trimmed, refused when empty or too long.
fn clean_name(name: &str) -> Result<String, PresetError> {
    let name = name.trim();
    if name.is_empty() {
        Err(PresetError::EmptyName)
    } else if name.chars().count() > PRESET_NAME_MAX {
        Err(PresetError::LongName)
    } else {
        Ok(name.to_owned())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::strip_presets::factory_presets;

    fn light(edit: impl FnOnce(&mut crate::LightStrip)) -> Strip {
        let mut s = Strip::new(StripKind::Light);
        if let Strip::Light(l) = &mut s {
            edit(l);
        }
        s
    }

    #[test]
    fn save_rename_delete_and_name_rules() {
        let mut p = UserPresets::new(StripKind::Light);
        let a = light(|l| l.hpf_hz = Some(100.0));
        p.save("  Kick in ", &a).unwrap();
        assert_eq!(p.presets()[0].name, "Kick in");
        assert!(matches!(p.save(" ", &a), Err(PresetError::EmptyName)));
        assert!(matches!(
            p.save(&"x".repeat(65), &a),
            Err(PresetError::LongName)
        ));
        assert!(matches!(
            p.save("S", &Strip::new(StripKind::SChannel)),
            Err(PresetError::StripType { .. })
        ));
        // Same name, any case: replaced, still stored switched on.
        let mut off = light(|l| l.hpf_hz = Some(120.0));
        off.set_on(false);
        p.save("KICK IN", &off).unwrap();
        assert_eq!(p.presets().len(), 1);
        assert_eq!(p.presets()[0].name, "KICK IN");
        assert!(p.presets()[0].strip.is_on());
        p.save("Snare", &a).unwrap();
        assert!(matches!(
            p.rename("snare", "kick in"),
            Err(PresetError::NameTaken(_))
        ));
        p.rename("snare", "Snare top").unwrap();
        p.rename("Snare top", "snare TOP").unwrap();
        assert!(p.get("SNARE top").is_some());
        assert!(matches!(p.delete("nope"), Err(PresetError::NotFound(_))));
        p.delete("kick in").unwrap();
        assert_eq!(p.presets().len(), 1);
    }

    #[test]
    fn files_round_trip_and_refuse_what_they_must() {
        for kind in [StripKind::Light, StripKind::SChannel] {
            let mut p = UserPresets::new(kind);
            for f in factory_presets(kind) {
                p.save(f.name, &f.strip).unwrap();
            }
            let json = p.to_json().unwrap();
            assert_eq!(UserPresets::from_json(&json, kind).unwrap(), p);
            let other = match kind {
                StripKind::Light => StripKind::SChannel,
                StripKind::SChannel => StripKind::Light,
            };
            assert!(matches!(
                UserPresets::from_json(&json, other),
                Err(PresetError::WrongType { .. })
            ));
        }
        let newer = br#"{"format":"osmt-strip-presets","version":2,"type":"light","presets":[]}"#;
        assert!(matches!(
            UserPresets::from_json(newer, StripKind::Light),
            Err(PresetError::File(CoreError::UnsupportedVersion { .. }))
        ));
        let show = br#"{"format":"osmt-show","version":2}"#;
        assert!(matches!(
            UserPresets::from_json(show, StripKind::Light),
            Err(PresetError::File(CoreError::WrongFormat { .. }))
        ));
        // Unreadable, other-type, nameless and repeated entries are left
        // out; values out of range are clamped.
        let mixed = br#"{"format":"osmt-strip-presets","version":1,"type":"light","presets":[
            {"name":"A","strip":{"type":"light","output_db":99}},
            {"name":"B","strip":{"type":"s_channel"}},
            {"name":"C","strip":{"type":"later"}},
            {"name":" ","strip":{"type":"light"}},
            {"name":"a","strip":{"type":"light"}},
            {"strip":{"type":"light"}},
            {"name":"D","strip":{"type":"light","on":false}}]}"#;
        let p = UserPresets::from_json(mixed, StripKind::Light).unwrap();
        let names: Vec<_> = p.presets().iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["A", "D"]);
        let Strip::Light(a) = &p.presets()[0].strip else {
            panic!()
        };
        assert_eq!(a.output_db, 24.0);
        assert!(p.presets()[1].strip.is_on());
    }
}
