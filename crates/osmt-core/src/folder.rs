// SPDX-License-Identifier: GPL-3.0-or-later

//! Recording folder layout and take allocation (FR-14, FR-21, FR-23).
//!
//! A recording made with a backup folder (FR-32) has a second, complete
//! copy under it with the same name; see [`RecordingFolder::prepare_backup`].
//!
//! ```text
//! <recording folder>/
//!   session.json
//!   Audio/T001/<track>_001.wav …
//!   Exports/
//!   Peaks/T001/<track>_001.peaks …   (waveform cache, FR-12)
//!   Recovery/session.autosave.json
//! ```

use std::io;
use std::path::{Path, PathBuf};

use crate::error::{io_err, CoreError, Result};
use crate::naming::{file_stems, take_file_name, take_folder_name};
use crate::session::{Session, Take, TakeFile};

/// Session file name.
pub const SESSION_FILE: &str = "session.json";
/// Audio folder name.
pub const AUDIO_DIR: &str = "Audio";
/// Exports folder name.
pub const EXPORTS_DIR: &str = "Exports";
/// Waveform peak cache folder name (FR-12).
pub const PEAKS_DIR: &str = "Peaks";
/// Recovery folder name.
pub const RECOVERY_DIR: &str = "Recovery";
/// Show reports (FR-44, v0.7), created when first needed.
pub const REPORTS_DIR: &str = "Reports";
/// Autosave file name inside the recovery folder.
pub const AUTOSAVE_FILE: &str = "session.autosave.json";

/// A recording folder on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingFolder {
    root: PathBuf,
}

/// A recording folder's backup copy (FR-32), ready to record into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFolder {
    /// The backup copy: `<backup root>/<recording folder name>`.
    pub folder: RecordingFolder,
    /// Lowest take number free in the backup copy: take numbers of the
    /// recording start at least here, so they never collide with folders
    /// already in the backup.
    pub min_take: u32,
}

/// A take number claimed on disk, with the files to create for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeAllocation {
    /// Take number.
    pub number: u32,
    /// Take folder relative to the recording folder (`Audio/T003`).
    pub folder: String,
    /// Absolute take folder (already created, empty).
    pub dir: PathBuf,
    /// One file per track, in the order requested.
    pub files: Vec<TakeFile>,
}

impl TakeAllocation {
    /// Full path of one of this take's files.
    pub fn path_of(&self, file: &TakeFile) -> PathBuf {
        self.dir.join(&file.file)
    }

    /// Turns the allocation into a session [`Take`].
    pub fn into_take(self, started_at: String, start_sample: u64, spliced: bool) -> Take {
        Take {
            id: self.number,
            name: None,
            started_at,
            start_sample,
            length_samples: 0,
            folder: self.folder,
            spliced,
            pre_roll_samples: 0,
            files: self.files,
        }
    }
}

impl RecordingFolder {
    /// Sets up a new recording folder (creating it if needed). Fails if it
    /// already holds a `session.json`: open it instead.
    pub fn create(root: impl Into<PathBuf>) -> Result<Self> {
        let folder = RecordingFolder { root: root.into() };
        if folder.session_path().exists() {
            return Err(CoreError::SessionExists(folder.root));
        }
        folder.ensure_layout()?;
        Ok(folder)
    }

    /// Opens an existing recording folder, recreating any missing subfolders.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let folder = RecordingFolder { root: root.into() };
        folder.ensure_layout()?;
        Ok(folder)
    }

    fn ensure_layout(&self) -> Result<()> {
        for dir in [
            self.audio_dir(),
            self.exports_dir(),
            self.peaks_dir(),
            self.recovery_dir(),
        ] {
            std::fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        }
        Ok(())
    }

    /// The folder itself.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `session.json`.
    pub fn session_path(&self) -> PathBuf {
        self.root.join(SESSION_FILE)
    }

    /// `Recovery/session.autosave.json`.
    pub fn autosave_path(&self) -> PathBuf {
        self.recovery_dir().join(AUTOSAVE_FILE)
    }

    /// `Audio/`.
    pub fn audio_dir(&self) -> PathBuf {
        self.root.join(AUDIO_DIR)
    }

    /// `Exports/`.
    pub fn exports_dir(&self) -> PathBuf {
        self.root.join(EXPORTS_DIR)
    }

    /// `Reports/` (FR-44): show reports; created when first needed.
    pub fn reports_dir(&self) -> PathBuf {
        self.root.join(REPORTS_DIR)
    }

    /// `Peaks/`.
    pub fn peaks_dir(&self) -> PathBuf {
        self.root.join(PEAKS_DIR)
    }

    /// `Peaks/T###/` for a take number.
    pub fn take_peaks_dir(&self, take: u32) -> PathBuf {
        self.peaks_dir().join(take_folder_name(take))
    }

    /// Peak cache file for one of a take's WAV files:
    /// `Peaks/T###/<wav file name>.peaks`.
    pub fn peaks_path(&self, take: u32, wav_file: &str) -> PathBuf {
        self.take_peaks_dir(take).join(format!("{wav_file}.peaks"))
    }

    /// `Recovery/`.
    pub fn recovery_dir(&self) -> PathBuf {
        self.root.join(RECOVERY_DIR)
    }

    /// `Audio/T###/` for a take number.
    pub fn take_dir(&self, take: u32) -> PathBuf {
        self.audio_dir().join(take_folder_name(take))
    }

    /// Loads `session.json`.
    pub fn load_session(&self) -> Result<Session> {
        Session::load(self.session_path())
    }

    /// Saves `session.json` atomically.
    pub fn save_session(&self, session: &Session) -> Result<()> {
        session.save(self.session_path())
    }

    /// Writes the recovery autosave (every 10 s while recording, FR-13).
    pub fn save_autosave(&self, session: &Session) -> Result<()> {
        session.save(self.autosave_path())
    }

    /// Loads the recovery autosave, if there is one.
    pub fn load_autosave(&self) -> Result<Option<Session>> {
        let path = self.autosave_path();
        if path.exists() {
            Session::load(path).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Claims the next take number for the given tracks (FR-14, FR-23) and
    /// creates its empty folder.
    ///
    /// Starts at [`Session::next_take_number`] so numbers only go up and are
    /// never reused. A number whose folder already exists on disk (left by a
    /// crash, or copied in) is skipped: creating the folder is what claims
    /// the number. Every track gets the same take number; file names come
    /// from [`file_stems`] over the session's show.
    pub fn allocate_take(&self, session: &Session, track_ids: &[u32]) -> Result<TakeAllocation> {
        self.allocate_take_from(session, track_ids, 1)
    }

    /// Like [`allocate_take`](Self::allocate_take), but never below take
    /// number `min` (e.g. [`BackupFolder::min_take`], FR-32).
    pub fn allocate_take_from(
        &self,
        session: &Session,
        track_ids: &[u32],
        min: u32,
    ) -> Result<TakeAllocation> {
        let stems = file_stems(&session.show);
        for id in track_ids {
            if !stems.contains_key(id) {
                return Err(CoreError::UnknownTrack(*id));
            }
        }
        let audio = self.audio_dir();
        std::fs::create_dir_all(&audio).map_err(io_err(&audio))?;

        let mut number = session.next_take_number().max(min);
        loop {
            let dir = self.take_dir(number);
            match std::fs::create_dir(&dir) {
                Ok(()) => {
                    let files: Vec<TakeFile> = track_ids
                        .iter()
                        .map(|id| TakeFile {
                            track_id: *id,
                            file: take_file_name(&stems[id], number),
                            stats: None,
                        })
                        .collect();
                    return Ok(TakeAllocation {
                        number,
                        folder: format!("{AUDIO_DIR}/{}", take_folder_name(number)),
                        dir,
                        files,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    number = number
                        .checked_add(1)
                        .ok_or(CoreError::TakeNumbersExhausted)?;
                }
                Err(e) => return Err(io_err(&dir)(e)),
            }
        }
    }

    /// Creates the folder for take `number` in this (backup) copy, with
    /// the same `Audio/T###` name as in the main copy (FR-32). Fails if it
    /// already exists: a backup never writes into an existing take.
    pub fn claim_take_dir(&self, number: u32) -> Result<PathBuf> {
        let audio = self.audio_dir();
        std::fs::create_dir_all(&audio).map_err(io_err(&audio))?;
        let dir = self.take_dir(number);
        match std::fs::create_dir(&dir) {
            Ok(()) => Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Err(CoreError::BackupTakeExists(dir))
            }
            Err(e) => Err(io_err(&dir)(e)),
        }
    }

    /// Sets up this recording's backup copy under `backup_root` (FR-32):
    /// `<backup_root>/<this folder's name>`, created if needed. A folder
    /// that holds a different recording is refused: its `session.json`
    /// must say it is a backup of this folder, or have the same first take.
    /// Returns the copy and the lowest take number free in it.
    pub fn prepare_backup(&self, backup_root: &Path) -> Result<BackupFolder> {
        let name = self
            .root
            .file_name()
            .ok_or_else(|| CoreError::BackupInsideRecording(backup_root.to_path_buf()))?;
        let dir = backup_root.join(name);
        let main = std::path::absolute(&self.root).unwrap_or_else(|_| self.root.clone());
        let abs = std::path::absolute(&dir).unwrap_or_else(|_| dir.clone());
        if abs.starts_with(&main) {
            return Err(CoreError::BackupInsideRecording(dir));
        }
        let copy = RecordingFolder { root: dir };
        if copy.session_path().exists() {
            let theirs = copy.load_session()?;
            let ours = self.load_session().ok();
            let of = theirs.backup.as_ref().and_then(|b| b.of.as_ref());
            let same_of =
                of.is_some_and(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()) == main);
            let same_first = match (
                ours.as_ref().and_then(|s| s.takes.first()),
                theirs.takes.first(),
            ) {
                (Some(a), Some(b)) => a.id == b.id && a.started_at == b.started_at,
                _ => false,
            };
            if !same_of && !same_first {
                return Err(CoreError::BackupMismatch(copy.root));
            }
        }
        copy.ensure_layout()?;
        let mut highest = 0;
        if copy.session_path().exists() {
            highest = copy.load_session()?.next_take_number() - 1;
        }
        let audio = copy.audio_dir();
        for entry in std::fs::read_dir(&audio).map_err(io_err(&audio))?.flatten() {
            let n = entry.file_name();
            let n = n.to_string_lossy();
            if let Some(num) = n.strip_prefix('T').and_then(|d| d.parse::<u32>().ok()) {
                highest = highest.max(num);
            }
        }
        let min_take = highest
            .checked_add(1)
            .ok_or(CoreError::TakeNumbersExhausted)?;
        Ok(BackupFolder {
            folder: copy,
            min_take,
        })
    }
}
