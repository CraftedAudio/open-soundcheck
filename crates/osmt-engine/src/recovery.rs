// SPDX-License-Identifier: GPL-3.0-or-later

//! Crash recovery (FR-13, NFR-04) and disk-time estimates (FR-07).
//!
//! While recording, the writer saves `Recovery/session.autosave.json` every
//! 10 s and deletes it after a clean stop, so its presence means the app
//! died while recording. [`recover`] rebuilds `session.json` from it: every
//! take's length is set from the audio its WAV files actually hold (they
//! are readable up to the last header rewrite). The autosave is renamed,
//! never deleted, and no WAV is opened for writing.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use osmt_core::{RecordingFolder, SampleFormat, Session};
use osmt_wav::WavReader;

use crate::error::Result;

/// What [`recover`] did.
#[derive(Debug, Clone)]
pub struct Recovery {
    /// The recovered session, as saved to `session.json`.
    pub session: Session,
    /// Where the autosave was moved to.
    pub autosave_moved_to: PathBuf,
    /// Takes whose length changed (take number, old length, new length).
    pub fixed_takes: Vec<(u32, u64, u64)>,
}

/// Whether `folder` holds an autosave left by a crash.
pub fn needs_recovery(folder: &RecordingFolder) -> bool {
    folder.autosave_path().is_file()
}

/// Recovers a recording folder after a crash, if it needs it.
///
/// Takes from `session.json` and the autosave are merged (a splice after
/// the last autosave is only in `session.json`; the newest lengths and
/// markers are only in the autosave). Each take's length becomes the
/// longest of its files' readable lengths. Returns `None` if there is no
/// autosave.
pub fn recover(folder: &RecordingFolder) -> Result<Option<Recovery>> {
    let Some(auto) = folder.load_autosave()? else {
        return Ok(None);
    };
    let mut session = auto;
    if folder.session_path().is_file() {
        if let Ok(saved) = folder.load_session() {
            for t in saved.takes {
                if session.take(t.id).is_none() {
                    session.takes.push(t);
                }
            }
            for m in saved.markers {
                if !session.markers.iter().any(|x| x.id == m.id) {
                    session.markers.push(m);
                }
            }
        }
    }
    session.takes.sort_by_key(|t| t.id);
    session.markers.sort_by_key(|m| m.id);

    let mut fixed = Vec::new();
    for take in &mut session.takes {
        let mut longest = 0u64;
        for f in &take.files {
            let path = folder.root().join(&take.folder).join(&f.file);
            if let Ok(r) = WavReader::open(&path) {
                longest = longest.max(r.info().num_samples);
            }
        }
        if longest != take.length_samples {
            fixed.push((take.id, take.length_samples, longest));
            take.length_samples = longest;
        }
    }
    // Re-line takes up end to end where a take was cut short (FR-23).
    session.takes.sort_by_key(|t| t.start_sample);
    folder.save_session(&session)?;

    let stamp = osmt_core::rfc3339_utc(SystemTime::now()).replace(':', "-");
    let moved = folder
        .recovery_dir()
        .join(format!("session.autosave.recovered-{stamp}.json"));
    std::fs::rename(folder.autosave_path(), &moved)
        .map_err(|e| crate::error::EngineError::Io(moved.clone(), e))?;
    tracing::info!(
        "recovered {} ({} takes fixed)",
        folder.root().display(),
        fixed.len()
    );
    Ok(Some(Recovery {
        session,
        autosave_moved_to: moved,
        fixed_takes: fixed,
    }))
}

/// Free bytes on the volume holding `path` and the recording time they
/// hold for `tracks` mono tracks (FR-07). `path` may not exist yet; its
/// nearest existing ancestor is measured.
pub fn disk_time_left(
    path: &Path,
    tracks: usize,
    sample_rate: u32,
    format: SampleFormat,
) -> std::io::Result<(u64, f64)> {
    let mut p = path;
    while !p.exists() {
        match p.parent() {
            Some(parent) => p = parent,
            None => break,
        }
    }
    let free = fs4::available_space(p)?;
    let bytes = match format {
        SampleFormat::Pcm24 => 3.0,
        SampleFormat::F32 => 4.0,
    };
    let bytes_per_second = f64::from(sample_rate) * bytes * tracks.max(1) as f64;
    Ok((free, free as f64 / bytes_per_second.max(1.0)))
}
