// SPDX-License-Identifier: GPL-3.0-or-later

//! Waveform peaks for display (FR-12, NFR-10): read from the `Peaks/` cache,
//! or rebuilt from the WAV when the cache file is missing, incomplete (e.g.
//! after a crash) or does not match the WAV. Rebuilding happens on a
//! background thread ([`PeakLoader`]), never on an audio thread.

use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use crossbeam_channel::{unbounded, Receiver};
use osmt_core::{RecordingFolder, Session, Take, TakeFile};
use osmt_wav::peaks::{peaks_from_wav, read_peaks, write_peaks, Peaks};
use osmt_wav::WavReader;

use crate::error::{EngineError, Result};

/// Loads the peaks of one take file, rebuilding (and re-caching) them from
/// the WAV if the cache is unusable. The WAV is only read.
pub fn load_peaks(folder: &RecordingFolder, take: &Take, file: &TakeFile) -> Result<Peaks> {
    let wav = folder.root().join(&take.folder).join(&file.file);
    let cache = folder.peaks_path(take.id, &file.file);
    load_cached_peaks(&wav, &cache)
}

/// Loads the peaks of a play-track media file (FR-31) from its cache,
/// `Peaks/<file name>.peaks` next to it (in the show's media folder),
/// rebuilding the cache if it is unusable. The media file is only read.
pub fn load_media_peaks(media: &Path) -> Result<Peaks> {
    let name = media
        .file_name()
        .map(|n| format!("{}.peaks", n.to_string_lossy()))
        .unwrap_or_else(|| "media.peaks".into());
    let cache = media
        .parent()
        .map_or_else(|| PathBuf::from("Peaks"), |d| d.join("Peaks"))
        .join(name);
    load_cached_peaks(media, &cache)
}

fn load_cached_peaks(wav: &Path, cache: &Path) -> Result<Peaks> {
    let samples = WavReader::open(wav)?.info().num_samples;
    if let Ok(p) = read_peaks(cache, samples) {
        return Ok(p);
    }
    let peaks = peaks_from_wav(wav)?;
    // The cache file is ours and holds no audio: replace a stale one.
    let _ = std::fs::remove_file(cache);
    if let Some(dir) = cache.parent() {
        std::fs::create_dir_all(dir).map_err(|e| EngineError::Io(dir.to_path_buf(), e))?;
    }
    if let Err(e) = write_peaks(cache, &peaks) {
        tracing::warn!("could not write peak cache {}: {e}", cache.display());
    }
    Ok(peaks)
}

/// Peaks of one track in one take, from a [`PeakLoader`].
#[derive(Debug)]
pub struct PeakResult {
    /// Take number.
    pub take: u32,
    /// Track ID.
    pub track_id: u32,
    /// The peaks, or why they could not be loaded.
    pub peaks: Result<Peaks>,
}

/// Loads every take file's peaks on a background thread.
#[derive(Debug)]
pub struct PeakLoader {
    results: Receiver<PeakResult>,
    thread: Option<JoinHandle<()>>,
}

impl PeakLoader {
    /// Starts loading all files of `session` (takes in order).
    pub fn spawn(folder: RecordingFolder, session: &Session) -> Result<Self> {
        let takes = session.takes.clone();
        let (tx, rx) = unbounded();
        let thread = std::thread::Builder::new()
            .name("osmt-peaks".into())
            .spawn(move || {
                for take in &takes {
                    for file in &take.files {
                        let r = PeakResult {
                            take: take.id,
                            track_id: file.track_id,
                            peaks: load_peaks(&folder, take, file),
                        };
                        if tx.send(r).is_err() {
                            return;
                        }
                    }
                }
            })
            .map_err(|e| EngineError::Backend(format!("peak loader thread: {e}")))?;
        Ok(PeakLoader {
            results: rx,
            thread: Some(thread),
        })
    }

    /// Results as they arrive; the channel closes when all files are done.
    pub fn results(&self) -> &Receiver<PeakResult> {
        &self.results
    }
}

impl Drop for PeakLoader {
    fn drop(&mut self) {
        // Dropping the receiver makes the thread stop at its next send.
        if let Some(t) = self.thread.take() {
            drop(std::mem::replace(&mut self.results, unbounded().1));
            let _ = t.join();
        }
    }
}
