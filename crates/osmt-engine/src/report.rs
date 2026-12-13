// SPDX-License-Identifier: GPL-3.0-or-later

//! The show report (FR-44, NFR-13): measures the files that have no stored
//! level statistics from their WAVs, renders the page
//! ([`osmt_core::report_html`]) and writes it into `Reports/`.
//!
//! - Runs after the recording stopped, on its own thread ([`Reporter`]),
//!   never on the audio callbacks or the disk writer.
//! - Measured statistics are not written back into `session.json`.
//! - The report is the only file written: `Reports/Show report <yyyy-mm-dd
//!   hh-mm>.html` (` 2`, ` 3`… if it exists), first as `.part`; a WAV is
//!   only ever opened for reading, nothing is overwritten.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use chrono::Local;
use crossbeam_channel::{unbounded, Receiver};
use osmt_core::{
    report_file_name, report_html, FileStats, LevelStats, RecordingFolder, ReportInput, ReportRun,
    Session,
};
use osmt_wav::WavReader;

use crate::error::{EngineError, Result};
use crate::media::rename_new;

/// Samples read per step when measuring.
const BLOCK: usize = 65_536;

/// Level statistics of a mono WAV, measured like the disk writer does
/// (FR-44). `progress(n)` gets the samples read so far.
pub fn measure_wav(
    path: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<FileStats> {
    let mut r = WavReader::open(path)?;
    let mut stats = LevelStats::default();
    let mut buf = vec![0.0f32; BLOCK];
    let mut read = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(EngineError::ReportCancelled);
        }
        let n = r.read_f32(&mut buf)?;
        if n == 0 {
            break;
        }
        stats.push(&buf[..n]);
        read += n as u64;
        progress(read);
    }
    Ok(stats.file_stats())
}

/// Makes a show report for `session` in `folder`'s `Reports/` and returns
/// its path. `run`: what the recorder knows about the recording that just
/// stopped (`None` for a report made later). Files without `stats` are
/// measured from their WAVs; `progress` gets the fraction done.
pub fn make_report(
    folder: &RecordingFolder,
    session: &Session,
    run: Option<ReportRun>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<PathBuf> {
    let mut session = session.clone();
    let total: u64 = session
        .takes
        .iter()
        .map(|t| t.length_samples * t.files.iter().filter(|f| f.stats.is_none()).count() as u64)
        .sum();
    let mut done = 0u64;
    let mut unreadable = Vec::new();
    for take in &mut session.takes {
        let dir = take
            .folder
            .split('/')
            .fold(folder.root().to_path_buf(), |p, c| p.join(c));
        for f in take.files.iter_mut().filter(|f| f.stats.is_none()) {
            let path = dir.join(&f.file);
            let base = done;
            let r = measure_wav(&path, cancel, &mut |n| {
                if total > 0 {
                    progress(((base + n) as f64 / total as f64).min(1.0));
                }
            });
            match r {
                Ok(s) => f.stats = Some(s),
                Err(EngineError::ReportCancelled) => return Err(EngineError::ReportCancelled),
                Err(e) => unreadable.push(format!("{}/{}: {e}", take.folder, f.file)),
            }
            done += take.length_samples;
        }
    }
    let now = Local::now();
    let html = report_html(&ReportInput {
        session: &session,
        folder: folder.root(),
        made_at: now.fixed_offset(),
        run,
        unreadable,
        preflight: latest_named(folder, "Preflight ")
            .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned())),
    });
    let path = write_new(
        &folder.reports_dir(),
        &report_file_name(now.naive_local()),
        html.as_bytes(),
    )?;
    progress(1.0);
    Ok(path)
}

/// Writes `bytes` as a new file `name` in `dir` (created if needed), or
/// `<stem> 2.<ext>`… if it exists; never overwrites.
pub(crate) fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).map_err(|e| EngineError::Io(dir.to_path_buf(), e))?;
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    for k in 1u32.. {
        let file = match k {
            1 => name.to_owned(),
            _ => format!("{stem} {k}.{ext}"),
        };
        let path = dir.join(&file);
        if path.exists() {
            continue;
        }
        let part = dir.join(format!("{file}.part"));
        let mut f = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
        {
            Ok(f) => f,
            // Another report is being written under that name.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(EngineError::Io(part, e)),
        };
        let written = f.write_all(bytes).and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written {
            let _ = std::fs::remove_file(&part);
            return Err(EngineError::Io(part, e));
        }
        match rename_new(&part, &path) {
            Ok(()) => return Ok(path),
            Err(_) if path.exists() => {
                let _ = std::fs::remove_file(&part);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                return Err(EngineError::Io(path, e));
            }
        }
    }
    unreachable!("u32 report names exhausted")
}

/// The newest show report in `folder`'s `Reports/`, by modification time.
pub fn latest_report(folder: &RecordingFolder) -> Option<PathBuf> {
    latest_named(folder, "Show report ")
}

/// The newest `<prefix>….html` in `folder`'s `Reports/`, by modification
/// time.
pub(crate) fn latest_named(folder: &RecordingFolder, prefix: &str) -> Option<PathBuf> {
    std::fs::read_dir(folder.reports_dir())
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(prefix) && n.ends_with(".html")
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()
        .map(|(_, p)| p)
}

/// What a report job reports.
#[derive(Debug)]
pub enum ReportEvent {
    /// Fraction done (measuring older files).
    Progress(f64),
    /// The job ended with the report's path.
    Done(Result<PathBuf>),
}

/// Runs [`make_report`] on a background thread.
#[derive(Debug)]
pub struct Reporter {
    events: Receiver<ReportEvent>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Reporter {
    /// Starts making a report (see [`make_report`]).
    pub fn spawn(
        folder: RecordingFolder,
        session: &Session,
        run: Option<ReportRun>,
    ) -> Result<Self> {
        let session = session.clone();
        let (tx, rx) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("osmt-report".into())
            .spawn(move || {
                let mut last = -1.0f64;
                let r = make_report(&folder, &session, run, &flag, &mut |d| {
                    if d - last >= 0.01 || d >= 1.0 {
                        last = d;
                        let _ = tx.send(ReportEvent::Progress(d));
                    }
                });
                if let Err(e) = &r {
                    tracing::warn!("report: {e}");
                }
                let _ = tx.send(ReportEvent::Done(r));
            })
            .map_err(|e| EngineError::Backend(format!("report thread: {e}")))?;
        Ok(Reporter {
            events: rx,
            cancel,
            thread: Some(thread),
        })
    }

    /// Progress and the result.
    pub fn events(&self) -> &Receiver<ReportEvent> {
        &self.events
    }

    /// Asks the job to stop; nothing is written.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_new_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("osmt-report-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = write_new(&dir, "Show report x.html", b"a").unwrap();
        let b = write_new(&dir, "Show report x.html", b"b").unwrap();
        assert_eq!(a.file_name().unwrap(), "Show report x.html");
        assert_eq!(b.file_name().unwrap(), "Show report x 2.html");
        assert_eq!(std::fs::read(&a).unwrap(), b"a");
        assert_eq!(std::fs::read(&b).unwrap(), b"b");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(names.len(), 2, "no .part left");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
