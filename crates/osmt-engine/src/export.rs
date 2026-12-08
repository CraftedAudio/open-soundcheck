// SPDX-License-Identifier: GPL-3.0-or-later

//! Export a timeline range to stems (FR-16).
//!
//! - One new mono WAV per track with audio in the range, in a new folder
//!   under `Exports/`, named `<track name>_<export name>.wav`.
//! - Sample-exact: the range is read across take (splice) boundaries;
//!   gaps, and takes without the track, are silence.
//! - Same format as the source, with the BWF time reference set to the
//!   range start, so stems line up in a DAW. Markers inside the range
//!   become cue points, measured from the stem start.
//! - Source recordings are only read. Files are created with
//!   [`WavWriter::create_new`], so nothing existing is ever overwritten.
//! - [`Exporter`] runs a batch on a background thread with progress and
//!   cancel. A cancelled or failed section's files are removed (they are
//!   this job's own partial copies, never recordings); finished sections
//!   stay.
//! - FR-37: optionally a DAW project next to each section's stems, and
//!   [`export_daw_project`] for the whole recording. Projects reference the
//!   audio by relative path and are new files in `Exports/`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{unbounded, Receiver, Sender};
use osmt_core::{
    export_bext_description, export_file_name, naming::file_stems, write_daw_project, DawOptions,
    DawProject, ExportSection, RecordingFolder, Session, Take,
};
use osmt_wav::{Bext, Marker, SampleFormat, WavReader, WavSpec, WavWriter, WriterOptions};

use crate::error::{EngineError, Result};

/// Samples per read/write step.
const CHUNK: usize = 1 << 16;
/// Free space kept on the disk after an export (also room for headers).
const DISK_MARGIN: u64 = 512 * 1024 * 1024;
/// Shortest time between progress events.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);

/// One finished export section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportResult {
    /// Final export name (folder and file-name suffix).
    pub name: String,
    /// The export folder.
    pub dir: PathBuf,
    /// Exported range on the session timeline.
    pub range: (u64, u64),
    /// The stems written, in track order.
    pub files: Vec<PathBuf>,
    /// The DAW project written next to them, if one was asked for (FR-37).
    pub project: Option<PathBuf>,
}

/// What an export job reports.
#[derive(Debug)]
pub enum ExportEvent {
    /// Samples written so far (all tracks) out of the total.
    Progress {
        /// Done so far.
        done: u64,
        /// Total for the whole job.
        total: u64,
    },
    /// A section is complete.
    Section(ExportResult),
    /// A DAW project for the whole recording was written (FR-37).
    Project(PathBuf),
    /// The job ended: `Ok` when every section was exported.
    Done(Result<()>),
}

/// Exports every section, one after the other. `progress(done, total)` is
/// called as samples are written; `on_section` after each finished
/// section. With `daw`, each section also gets a DAW project with those
/// options for its stems (FR-37). Checks the free disk space for the whole
/// job first. Stops with [`EngineError::ExportCancelled`] when `cancel` is
/// set.
pub fn export_sections(
    folder: &RecordingFolder,
    session: &Session,
    sections: &[ExportSection],
    daw: Option<DawOptions>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
    mut on_section: impl FnMut(ExportResult),
) -> Result<()> {
    let end = session.timeline_length();
    let plans: Vec<(&ExportSection, (u64, u64), Vec<u32>)> = sections
        .iter()
        .map(|s| {
            let r = (s.start.min(end), s.end.min(end));
            let tracks = if r.1 > r.0 {
                session.tracks_with_audio(r.0, r.1)
            } else {
                Vec::new()
            };
            (s, r, tracks)
        })
        .filter(|(_, _, t)| !t.is_empty())
        .collect();
    if plans.is_empty() {
        return Err(EngineError::NothingToExport);
    }
    let total: u64 = plans
        .iter()
        .map(|(_, (a, b), t)| (b - a) * t.len() as u64)
        .sum();
    check_space(folder, session, total)?;

    let mut done = 0u64;
    for (section, range, tracks) in plans {
        let r = export_one(
            folder,
            session,
            section.name.as_deref(),
            range,
            &tracks,
            daw,
            cancel,
            &mut |n| {
                done += n;
                progress(done, total);
            },
        )?;
        on_section(r);
    }
    Ok(())
}

fn check_space(folder: &RecordingFolder, session: &Session, total_samples: u64) -> Result<()> {
    let bytes = match session.show.sample_format {
        osmt_core::SampleFormat::Pcm24 => 3,
        osmt_core::SampleFormat::F32 => 4,
    };
    let needed = total_samples.saturating_mul(bytes);
    let dir = folder.exports_dir();
    std::fs::create_dir_all(&dir).map_err(|e| EngineError::Io(dir.clone(), e))?;
    let free = fs4::available_space(&dir).map_err(|e| EngineError::Io(dir.clone(), e))?;
    if needed.saturating_add(DISK_MARGIN) > free {
        return Err(EngineError::NotEnoughSpace { needed, free });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn export_one(
    folder: &RecordingFolder,
    session: &Session,
    name: Option<&str>,
    (start, end): (u64, u64),
    tracks: &[u32],
    daw: Option<DawOptions>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<ExportResult> {
    let out = folder.create_export_dir(name)?;
    let stems = file_stems(&session.show);
    let mut files = Vec::new();
    let mut written: Vec<(u32, String)> = Vec::new();
    let mut project = None;
    let r = (|| {
        for &id in tracks {
            let (Some(stem), Some(track)) = (stems.get(&id), session.show.track(id)) else {
                continue;
            };
            let file = export_file_name(stem, &out.name);
            let path = out.dir.join(&file);
            files.push(path.clone());
            written.push((id, file));
            let bext = Bext::new(
                export_bext_description(&track.name, &out.name),
                start,
                SystemTime::now(),
            );
            export_track(
                folder,
                session,
                id,
                (start, end),
                &path,
                &bext,
                cancel,
                progress,
            )?;
        }
        if let Some(o) = daw {
            let p = DawProject::for_stems(session, &out.name, (start, end), &written, o.mix);
            project = Some(write_daw_project(&out.dir, &out.name, o.format, &p)?);
        }
        Ok(())
    })();
    if let Err(e) = r {
        // Remove only this section's own new files, then its folder if empty.
        for f in files.iter().chain(&project) {
            let _ = std::fs::remove_file(f);
        }
        let _ = std::fs::remove_dir(&out.dir);
        return Err(e);
    }
    tracing::info!(
        "exported {} stems to {} ({}..{})",
        files.len(),
        out.dir.display(),
        start,
        end
    );
    Ok(ExportResult {
        name: out.name,
        dir: out.dir,
        range: (start, end),
        files,
        project,
    })
}

/// Writes a DAW project for the whole recording (FR-37) into `Exports/`,
/// named after the recording folder (`2026-12-05_Seattle.RPP`; a name in
/// use gets ` 2`, ` 3`…). Every take of every track with audio is placed
/// at its `start_sample` and referenced as `../Audio/T###/<file>.wav`,
/// with the mix if `options.mix` (FR-38, FR-40). Only the new project file
/// is written.
pub fn export_daw_project(
    folder: &RecordingFolder,
    session: &Session,
    options: DawOptions,
) -> Result<PathBuf> {
    let name = folder
        .root()
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let project = DawProject::for_recording(session, &name, options.mix);
    if project.tracks.is_empty() {
        return Err(EngineError::NothingToExport);
    }
    let dir = folder.exports_dir();
    std::fs::create_dir_all(&dir).map_err(|e| EngineError::Io(dir.clone(), e))?;
    let path = write_daw_project(&dir, &name, options.format, &project)?;
    tracing::info!("wrote DAW project {}", path.display());
    Ok(path)
}

/// The track's file in `take`, if it has one.
fn source(folder: &RecordingFolder, take: &Take, track_id: u32) -> Option<PathBuf> {
    take.files
        .iter()
        .find(|f| f.track_id == track_id)
        .map(|f| folder.root().join(&take.folder).join(&f.file))
}

#[allow(clippy::too_many_arguments)]
fn export_track(
    folder: &RecordingFolder,
    session: &Session,
    track_id: u32,
    (start, end): (u64, u64),
    path: &Path,
    bext: &Bext,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<()> {
    let rate = session.show.sample_rate;
    let mut takes: Vec<&Take> = session
        .takes
        .iter()
        .filter(|t| t.start_sample < end && t.start_sample + t.length_samples > start)
        .collect();
    takes.sort_by_key(|t| t.start_sample);

    // Same format as the source: the first source file in the range.
    let mut format = match session.show.sample_format {
        osmt_core::SampleFormat::Pcm24 => SampleFormat::Pcm24,
        osmt_core::SampleFormat::F32 => SampleFormat::F32,
    };
    if let Some(p) = takes.iter().find_map(|t| source(folder, t, track_id)) {
        format = WavReader::open(&p)?.info().spec.format;
    }
    let mut w = WavWriter::create_new(
        path,
        WavSpec {
            sample_rate: rate,
            format,
        },
        bext,
        WriterOptions::default(),
    )?;
    for m in &session.markers {
        if let Some(p) = session.marker_timeline_position(m) {
            if (start..end).contains(&p) {
                // A cue beyond 2^32 samples (about a day) cannot be stored.
                let _ = w.add_marker(Marker {
                    id: m.id,
                    position: p - start,
                    label: m.name.clone(),
                });
            }
        }
    }

    let mut buf = vec![0f32; CHUNK];
    let mut cur = start;
    while cur < end {
        // The take covering `cur`, else silence up to the next take.
        let take = takes
            .iter()
            .find(|t| cur >= t.start_sample && cur < t.start_sample + t.length_samples);
        let seg_end = match take {
            Some(t) => end.min(t.start_sample + t.length_samples),
            None => takes
                .iter()
                .map(|t| t.start_sample)
                .filter(|&s| s > cur)
                .min()
                .unwrap_or(end)
                .min(end),
        };
        let mut reader = match take.and_then(|t| source(folder, t, track_id)) {
            Some(p) => {
                let mut r = WavReader::open(&p)?;
                if r.info().spec.sample_rate != rate {
                    return Err(EngineError::UnsupportedConfig(format!(
                        "{}: {} Hz, the recording is {rate} Hz",
                        p.display(),
                        r.info().spec.sample_rate
                    )));
                }
                // `take` is Some here.
                let offset = take.map_or(0, |t| cur - t.start_sample);
                r.seek(offset)?;
                Some(r)
            }
            None => None,
        };
        while cur < seg_end {
            if cancel.load(Ordering::Relaxed) {
                return Err(EngineError::ExportCancelled);
            }
            let n = (CHUNK as u64).min(seg_end - cur) as usize;
            buf[..n].fill(0.0);
            if let Some(r) = &mut reader {
                // A file shorter than its take (e.g. after a crash) reads
                // as silence past its end.
                let mut got = 0;
                while got < n {
                    let k = r.read_f32(&mut buf[got..n])?;
                    if k == 0 {
                        break;
                    }
                    got += k;
                }
            }
            w.write_samples(&buf[..n])?;
            cur += n as u64;
            progress(n as u64);
        }
    }
    w.finish()?;
    Ok(())
}

/// Runs [`export_sections`] on a background thread.
#[derive(Debug)]
pub struct Exporter {
    events: Receiver<ExportEvent>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Exporter {
    /// Starts exporting `sections` of `session` from `folder`, each with a
    /// DAW project if `daw` is set (FR-37).
    pub fn spawn(
        folder: RecordingFolder,
        session: &Session,
        sections: Vec<ExportSection>,
        daw: Option<DawOptions>,
    ) -> Result<Self> {
        let session = session.clone();
        Self::start(move |flag, tx| run(&folder, &session, &sections, daw, flag, tx))
    }

    /// Starts writing a DAW project for the whole recording (FR-37); it
    /// reports [`ExportEvent::Project`] and then `Done`.
    pub fn spawn_project(
        folder: RecordingFolder,
        session: &Session,
        options: DawOptions,
    ) -> Result<Self> {
        let session = session.clone();
        Self::start(move |_, tx| {
            let r = export_daw_project(&folder, &session, options).map(|p| {
                let _ = tx.send(ExportEvent::Project(p));
            });
            if let Err(e) = &r {
                tracing::warn!("DAW export ended: {e}");
            }
            let _ = tx.send(ExportEvent::Done(r));
        })
    }

    fn start(job: impl FnOnce(&AtomicBool, &Sender<ExportEvent>) + Send + 'static) -> Result<Self> {
        let (tx, rx) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("osmt-export".into())
            .spawn(move || job(&flag, &tx))
            .map_err(|e| EngineError::Backend(format!("export thread: {e}")))?;
        Ok(Exporter {
            events: rx,
            cancel,
            thread: Some(thread),
        })
    }

    /// Progress, finished sections and the final result.
    pub fn events(&self) -> &Receiver<ExportEvent> {
        &self.events
    }

    /// Asks the job to stop; it then reports
    /// `Done(Err(ExportCancelled))`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn run(
    folder: &RecordingFolder,
    session: &Session,
    sections: &[ExportSection],
    daw: Option<DawOptions>,
    cancel: &AtomicBool,
    tx: &Sender<ExportEvent>,
) {
    let mut last = None::<Instant>;
    let r = export_sections(
        folder,
        session,
        sections,
        daw,
        cancel,
        |done, total| {
            let now = Instant::now();
            if done == total || last.is_none_or(|l| now - l >= PROGRESS_INTERVAL) {
                last = Some(now);
                let _ = tx.send(ExportEvent::Progress { done, total });
            }
        },
        |r| {
            let _ = tx.send(ExportEvent::Section(r));
        },
    );
    if let Err(e) = &r {
        tracing::warn!("export ended: {e}");
    }
    let _ = tx.send(ExportEvent::Done(r));
}

impl Drop for Exporter {
    fn drop(&mut self) {
        self.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
