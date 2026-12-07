// SPDX-License-Identifier: GPL-3.0-or-later

//! Versioned JSON load/save for show configs and sessions.
//!
//! Loading reads the JSON as a generic value first, checks `format` and
//! `version`, migrates older versions to the current one, then deserializes
//! and validates. Versions newer than this build are refused.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{io_err, CoreError, Result};
use crate::session::{Session, SESSION_FORMAT, SESSION_VERSION};
use crate::show::{ShowConfig, SHOW_FORMAT, SHOW_VERSION};

impl ShowConfig {
    /// Parses a show config from JSON (any supported version).
    pub fn from_json(json: &str) -> Result<Self> {
        show_from_value(serde_json::from_str(json)?)
    }

    /// Serializes to pretty-printed JSON (current version).
    pub fn to_json(&self) -> Result<String> {
        debug_assert_eq!(self.header(), (SHOW_FORMAT, SHOW_VERSION));
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Loads a `.osmt` file.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        Self::from_json(&std::fs::read_to_string(path).map_err(io_err(path))?)
    }

    /// Saves to a `.osmt` file, atomically (temp file + rename).
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        write_atomic(path.as_ref(), self.to_json()?.as_bytes())
    }
}

impl Session {
    /// Parses a session from JSON (any supported version).
    pub fn from_json(json: &str) -> Result<Self> {
        let mut v: Value = serde_json::from_str(json)?;
        // v1 → v2: markers gain `source` (default manual), `kind` and
        // `song` (absent); all are filled in by serde defaults.
        check_header(&v, SESSION_FORMAT, SESSION_VERSION)?;
        let show = v
            .get_mut("show")
            .map(Value::take)
            .ok_or(CoreError::WrongFormat {
                expected: SHOW_FORMAT,
                found: String::new(),
            })?;
        let show = show_from_value(show)?;
        v["show"] = serde_json::to_value(&show)?;
        v["version"] = SESSION_VERSION.into();
        let mut s: Session = serde_json::from_value(v)?;
        s.repair_markers();
        Ok(s)
    }

    /// Serializes to pretty-printed JSON (current version).
    pub fn to_json(&self) -> Result<String> {
        debug_assert_eq!(self.header(), (SESSION_FORMAT, SESSION_VERSION));
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Loads a `session.json` file.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        Self::from_json(&std::fs::read_to_string(path).map_err(io_err(path))?)
    }

    /// Saves to a session file, atomically (temp file + rename).
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        write_atomic(path.as_ref(), self.to_json()?.as_bytes())
    }
}

fn show_from_value(v: Value) -> Result<ShowConfig> {
    let version = check_header(&v, SHOW_FORMAT, SHOW_VERSION)?;
    let mut v = migrate_show(v, version);
    v["version"] = SHOW_VERSION.into();
    let mut show: ShowConfig = serde_json::from_value(v)?;
    show.validate()?;
    Ok(show)
}

/// Upgrades a show config value from `from` to the current version.
/// v1 → v2 only adds optional fields (`auto_markers`), which default to
/// absent, so the value needs no change.
fn migrate_show(v: Value, from: u64) -> Value {
    debug_assert!((1..=u64::from(SHOW_VERSION)).contains(&from));
    v
}

/// Checks `format` and `version`; returns the version.
fn check_header(v: &Value, expected: &'static str, supported: u32) -> Result<u64> {
    let found = v.get("format").and_then(Value::as_str).unwrap_or_default();
    if found != expected {
        return Err(CoreError::WrongFormat {
            expected,
            found: found.to_owned(),
        });
    }
    let version = v
        .get("version")
        .and_then(Value::as_u64)
        .ok_or(CoreError::MissingVersion)?;
    if version == 0 || version > u64::from(supported) {
        return Err(CoreError::UnsupportedVersion {
            found: version,
            supported,
        });
    }
    Ok(version)
}

/// Writes `bytes` to `path` via a synced temp file and a rename, so a crash
/// never leaves a half-written file behind.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let mut f = File::create(&tmp).map_err(io_err(&tmp))?;
    f.write_all(bytes).map_err(io_err(&tmp))?;
    f.sync_all().map_err(io_err(&tmp))?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(io_err(path))
}
