// SPDX-License-Identifier: GPL-3.0-or-later

//! Bounce the stereo mix to files (FR-42, NFR-13).
//!
//! - **Offline.** [`MixRenderer`] reads the recorded files and the play
//!   tracks' segments on a background thread, faster than real time; no
//!   device, stream or audio callback is involved.
//! - **The stereo mix's own code.** Track gains come from
//!   [`TrackMix::gains`](osmt_core::TrackMix::gains) (mix level, polarity
//!   and the constant-power pan), section mixes from the same
//!   [`Schedule`] the playback callback reads (switch at each marker's
//!   exact sample, 10 ms ramp), the play lanes from [`PlaySources`] (the
//!   play offset and the lane limiter as in playback), and the master level
//!   and safety limiter from [`SafetyLimiter`]; the sum and the channel
//!   strips (FR-48) from the stereo mix's [`SlotMixer`]. Lane mute and solo are
//!   listening switches and are ignored.
//! - **Strips on time.** A strip with latency reads that far ahead, so a
//!   file starts and ends on its exact samples. A file that does not follow
//!   on from the one before starts its strips [`STRIP_LEAD_SECONDS`]
//!   earlier, so compressors and gates are where they would be.
//! - **The click** (decision 2026-12-09): with Include the click, the
//!   click's play track plays its printed file (FR-33) in each take that
//!   has one; elsewhere, and without the option, it plays its segments.
//! - **Loudness.** Normalizing renders the mix once into a temporary
//!   `.mix.part` file while measuring it, then plays that file through one
//!   gain and the true-peak limiter into the output, measuring again; a
//!   file more than [`LOUDNESS_TOLERANCE_LU`] off its target, or over the
//!   true-peak ceiling, is made again with a corrected gain or ceiling.
//! - **Files.** Each file is written as `<name>.part` in a new
//!   `Exports/Mix <date time>` folder and renamed when complete; nothing is
//!   overwritten, no source is changed, nothing is written outside
//!   `Exports/`. Cancel removes only the unfinished `.part` files.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{unbounded, Receiver, Sender};
use osmt_core::bounce::{
    bounce_folder_name_now, clean_target_lufs, BounceItem, BounceTags, MAX_TRUE_PEAK_DBTP,
};
use osmt_core::{
    mix_level_gain, BounceFormat, BounceSettings, GainSchedule, RecordingFolder, Session,
};
use osmt_wav::{
    f32_to_pcm24, pcm24_to_f32, Bext, SampleFormat, WavReader, WavSpec, WavWriter, WriterOptions,
};

use crate::error::{EngineError, Result};
use crate::flac::FlacWriter;
use crate::loudness::{db_to_gain, Meter, TruePeakLimiter};
use crate::media::rename_new;
use crate::mp3::Mp3Writer;
use crate::playout::PlaySources;
use crate::section_mix::{Schedule, SlotGains, RAMP_SECONDS};
use crate::slot_mixer::{Run, SlotMixer, TapGains, WantedStrip};
use crate::stereo::SafetyLimiter;
use crate::strip_run::{strip_threads, StripPool};

/// Frames rendered per step.
const BLOCK: usize = 8192;
/// How long before a file's start its channel strips start.
const STRIP_LEAD_SECONDS: u64 = 5;
/// Free space kept on the disk after a bounce.
const DISK_MARGIN: u64 = 512 * 1024 * 1024;
/// Shortest time between progress events.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
/// How far a normalized file may be from its target before it is made
/// again (the SPEC allows 0.1 LU).
pub const LOUDNESS_TOLERANCE_LU: f64 = 0.05;
/// The true-peak limiter aims this far under the ceiling: its peak
/// estimate and the meter's differ by a few hundredths of a dB.
const TRUE_PEAK_MARGIN_DB: f64 = 0.2;
/// Most output passes per normalized file.
const MAX_PASSES: usize = 4;

// ---------------------------------------------------------------- sources

/// One recorded file on the timeline.
struct TimelineFile {
    start: u64,
    len: u64,
    path: PathBuf,
    reader: Option<WavReader<BufReader<File>>>,
    failed: bool,
}

impl TimelineFile {
    /// Reads timeline frames `pos..pos + n` of this file into lane `lane`
    /// of `buf` (`stride` lanes), overwriting; frames outside the file are
    /// left alone. `shift` moves the file later on the timeline.
    #[allow(clippy::too_many_arguments)]
    fn read(
        &mut self,
        pos: u64,
        n: usize,
        buf: &mut [f32],
        stride: usize,
        lane: usize,
        shift: i64,
        tmp: &mut [f32],
    ) -> Option<String> {
        let at = self.start as i64 + shift;
        let from = (pos as i64).max(at);
        let to = (pos as i64 + n as i64).min(at + self.len as i64);
        if from >= to || self.failed {
            return None;
        }
        if self.reader.is_none() {
            match WavReader::open(&self.path) {
                Ok(r) => self.reader = Some(r),
                Err(e) => {
                    self.failed = true;
                    return Some(format!("{}: {e}", self.path.display()));
                }
            }
        }
        let r = self.reader.as_mut()?;
        let mut cur = from;
        while cur < to {
            let offset = (cur - at) as u64;
            if r.position() != offset && r.seek(offset).is_err() {
                break;
            }
            let k = ((to - cur) as usize).min(tmp.len());
            let got = r.read_f32(&mut tmp[..k]).unwrap_or(0);
            if got == 0 {
                break;
            }
            let base = (cur - pos as i64) as usize;
            for (f, &s) in tmp[..got].iter().enumerate() {
                buf[(base + f) * stride + lane] = s;
            }
            cur += got as i64;
        }
        None
    }

    /// Closes the reader once the timeline has passed the file.
    fn close_before(&mut self, pos: u64, shift: i64) {
        if self.reader.is_some() && (self.start + self.len) as i64 + shift <= pos as i64 {
            self.reader = None;
        }
    }
}

/// Renders the stereo mix of a session, offline (see the module docs).
pub(crate) struct MixRenderer {
    rate: u32,
    slots: usize,
    /// Record tracks' files: (slot, files on the timeline).
    files: Vec<(usize, Vec<TimelineFile>)>,
    /// Play tracks' segments.
    play: PlaySources,
    /// The click's printed files (slot, files), with Include the click.
    click: Option<(usize, Vec<TimelineFile>)>,
    shift: i64,
    mixer: SlotMixer,
    pool: StripPool,
    /// How many frames late the strips are.
    late: u64,
    /// Where the next render goes on from, and how far it has read.
    next: Option<u64>,
    read: u64,
    /// Stereo frames mixed from `next` on.
    ready: VecDeque<f32>,
    buf: Arc<Vec<f32>>,
    tmp: Vec<f32>,
    problems: Vec<String>,
}

impl MixRenderer {
    /// Prepares `session` (its show snapshot's tracks, mix and section
    /// mixes) from `folder`. Play-track media comes from `media_root`, or
    /// from where the session says the show was.
    pub(crate) fn open(
        folder: &RecordingFolder,
        session: &Session,
        media_root: Option<&Path>,
        include_click: bool,
        strips: bool,
    ) -> Self {
        let show = &session.show;
        let rate = show.sample_rate;
        let tracks = show.tracks();
        let slots = tracks.len().max(1);
        let slot_of = |id: u32| tracks.iter().position(|t| t.id == id);
        let shift = (i64::from(show.play_offset_ms) * i64::from(rate)) / 1000;
        let file = |take: &osmt_core::Take, f: &osmt_core::TakeFile| TimelineFile {
            start: take.start_sample,
            len: take.length_samples,
            path: folder.root().join(&take.folder).join(&f.file),
            reader: None,
            failed: false,
        };

        // Record tracks: their files in every take.
        let mut files: Vec<(usize, Vec<TimelineFile>)> = Vec::new();
        for (slot, t) in tracks.iter().enumerate() {
            if t.is_play() {
                continue;
            }
            let list: Vec<TimelineFile> = session
                .takes
                .iter()
                .flat_map(|take| {
                    take.files
                        .iter()
                        .filter(|f| f.track_id == t.id)
                        .map(move |f| file(take, f))
                })
                .collect();
            if !list.is_empty() {
                files.push((slot, list));
            }
        }

        // Play tracks: segments, as in playback.
        let lanes: Vec<(u32, usize)> = tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.is_play())
            .map(|(slot, t)| (t.id, slot))
            .collect();
        let media_root = media_root.map(Path::to_path_buf).or_else(|| {
            session
                .show_folder
                .as_ref()
                .and_then(|f| f.resolve(folder.root()))
        });
        let (play, mut problems) = if lanes.is_empty() {
            PlaySources::open(&[], &[], None, rate, 0)
        } else {
            PlaySources::open(
                &session.placements(u32::MAX),
                &lanes,
                media_root.as_deref(),
                rate,
                shift,
            )
        };

        // The click's printed lane.
        let click = show.click.as_ref().filter(|_| include_click).and_then(|c| {
            let t = show.track(c.track_id).filter(|t| t.is_play())?;
            let slot = slot_of(t.id)?;
            let list: Vec<TimelineFile> = session
                .takes
                .iter()
                .flat_map(|take| {
                    take.files
                        .iter()
                        .filter(|f| f.track_id == t.id)
                        .map(move |f| file(take, f))
                })
                .collect();
            Some((slot, list))
        });
        if include_click && click.as_ref().is_none_or(|(_, l)| l.is_empty()) {
            problems.push(
                "Include the click: the click's play track was not printed, so there is no click."
                    .into(),
            );
        }

        // Gains: the mix without the lane M/S, section mixes when on.
        let gains = GainSchedule::of_session_mix(session, show, show.section_mixes);
        let to_slots = |list: &[(u32, f32, f32)]| -> SlotGains {
            list.iter()
                .filter_map(|&(id, l, r)| Some((slot_of(id)?, l, r)))
                .collect()
        };
        let sections: Vec<(u64, SlotGains)> = gains
            .sections
            .iter()
            .map(|(p, g)| (*p, to_slots(g)))
            .collect();
        let ramp = (RAMP_SECONDS * f64::from(rate)).round() as u64;
        let schedule = Schedule::build(&to_slots(&gains.base), &sections, slots, ramp);
        let gains = TapGains::new(slots);
        gains.set_schedule(*schedule);
        let wanted: Vec<WantedStrip> = tracks
            .iter()
            .enumerate()
            .filter(|_| strips)
            .filter_map(|(slot, t)| {
                Some(WantedStrip {
                    track_id: t.id,
                    slot,
                    gains: None,
                    strip: t.mix.running_strip()?,
                })
            })
            .collect();
        gains.set_strips(&wanted);
        let mut mixer = SlotMixer::new(Arc::new(gains), rate);
        let late = mixer.prepare();
        mixer.set_latency(late);

        MixRenderer {
            rate,
            slots,
            files,
            play,
            click,
            shift,
            mixer,
            pool: StripPool::new(strip_threads()),
            late: late as u64,
            next: None,
            read: 0,
            ready: VecDeque::new(),
            buf: Arc::default(),
            tmp: vec![0.0; BLOCK],
            problems,
        }
    }

    /// Problems found (missing media, unreadable files, no printed click),
    /// each once.
    pub(crate) fn problems(&self) -> &[String] {
        &self.problems
    }

    fn note(&mut self, p: Option<String>) {
        if let Some(p) = p {
            if !self.problems.contains(&p) {
                tracing::warn!("bounce: {p}");
                self.problems.push(p);
            }
        }
    }

    /// Renders timeline frames `pos..pos + n` (n ≤ [`BLOCK`]) of the stereo
    /// mix, before the master level, into `out` (2n interleaved).
    pub(crate) fn render(&mut self, pos: u64, n: usize, out: &mut [f32]) {
        let n = n.min(BLOCK);
        if self.next != Some(pos) {
            self.mixer.reset();
            self.ready.clear();
            let lead = if self.mixer.has_strips() {
                STRIP_LEAD_SECONDS * u64::from(self.rate)
            } else {
                0
            };
            self.read = pos.saturating_sub(lead);
            // What comes out before `pos` only settles the strips.
            let mut skip = pos - self.read + self.late;
            while skip > 0 {
                let k = skip.min(BLOCK as u64);
                self.mix_next(k as usize);
                self.ready.clear();
                skip -= k;
            }
        }
        while self.ready.len() < 2 * n {
            self.mix_next(n - self.ready.len() / 2);
        }
        for (o, v) in out.iter_mut().zip(self.ready.drain(..2 * n)) {
            *o = v;
        }
        self.next = Some(pos + n as u64);
    }

    /// Reads and mixes the next `n` (≤ [`BLOCK`]) frames.
    fn mix_next(&mut self, n: usize) {
        let pos = self.read;
        self.read_tracks(pos, n);
        self.mixer.run_strips(&self.buf, n, &mut self.pool);
        let run = Run {
            f0: 0,
            k: n as u32,
            pos,
        };
        let mixed = self.mixer.step(&self.buf, 0, n, std::iter::once(run));
        self.ready.extend(mixed);
        self.read += n as u64;
    }

    /// Reads every track's timeline frames `pos..pos + n` into `buf`.
    fn read_tracks(&mut self, pos: u64, n: usize) {
        let slots = self.slots;
        // The strip workers have given it up; if not, take another buffer.
        if Arc::get_mut(&mut self.buf).is_none() {
            self.buf = Arc::default();
        }
        let Some(buf) = Arc::get_mut(&mut self.buf) else {
            return;
        };
        buf.clear();
        buf.resize(n * slots, 0.0);
        let mut problems = Vec::new();
        for (slot, list) in &mut self.files {
            for f in list.iter_mut() {
                f.close_before(pos, 0);
                problems.push(f.read(pos, n, buf, slots, *slot, 0, &mut self.tmp));
            }
        }
        self.play.render(pos, n, buf, slots);
        if let Some((slot, list)) = &mut self.click {
            for f in list.iter_mut() {
                f.close_before(pos, self.shift);
                problems.push(f.read(pos, n, buf, slots, *slot, self.shift, &mut self.tmp));
            }
        }
        for p in problems {
            self.note(p);
        }
    }

    /// Sample rate.
    pub(crate) fn rate(&self) -> u32 {
        self.rate
    }
}

// ---------------------------------------------------------------- output

/// The file format and its options.
#[derive(Debug, Clone, Copy)]
struct Encoding {
    format: BounceFormat,
    mp3_kbps: u16,
}

/// A bounced file being written.
enum Output {
    Wav(Box<WavWriter<File>>),
    Flac(Box<FlacWriter>),
    Mp3(Box<Mp3Writer>),
}

impl Output {
    fn create(
        path: &Path,
        enc: Encoding,
        rate: u32,
        item: &BounceItem,
        tags: &BounceTags,
    ) -> Result<Self> {
        Ok(match enc.format {
            BounceFormat::Wav => {
                let spec = WavSpec {
                    sample_rate: rate,
                    format: SampleFormat::Pcm24,
                };
                let bext = Bext::new(&tags.title, item.start, SystemTime::now());
                let mut w =
                    WavWriter::create_new_multi(path, spec, 2, &bext, WriterOptions::default())?;
                w.set_info(&[
                    (*b"INAM", tags.title.clone()),
                    (*b"IPRD", tags.album.clone()),
                    (
                        *b"ITRK",
                        tags.track.map(|n| n.to_string()).unwrap_or_default(),
                    ),
                    (*b"ICRD", tags.date.clone()),
                    (*b"ISFT", tags.encoder.clone()),
                ]);
                Output::Wav(Box::new(w))
            }
            BounceFormat::Flac => Output::Flac(Box::new(FlacWriter::create_new(path, rate, tags)?)),
            BounceFormat::Mp3 => Output::Mp3(Box::new(Mp3Writer::create_new(
                path,
                rate,
                enc.mp3_kbps,
                tags,
            )?)),
        })
    }

    fn write(&mut self, frames: &[f32]) -> Result<()> {
        match self {
            Output::Wav(w) => Ok(w.write_samples(frames)?),
            Output::Flac(w) => w.write(frames),
            Output::Mp3(w) => w.write(frames),
        }
    }

    fn finish(self) -> Result<()> {
        match self {
            Output::Wav(w) => w.finish().map(|_| ()).map_err(Into::into),
            Output::Flac(w) => w.finish(),
            Output::Mp3(w) => w.finish(),
        }
    }
}

/// Rounds samples to 24 bits in place, as the files store them, so what
/// is measured is what is written.
fn quantize(frames: &mut [f32]) {
    for s in frames {
        *s = pcm24_to_f32(f32_to_pcm24(*s));
    }
}

/// Removes our own unfinished file, if it is there.
fn remove_part(path: &Path) {
    if path.exists() {
        if let Err(e) = std::fs::remove_file(path) {
            tracing::warn!("bounce: could not remove {}: {e}", path.display());
        }
    }
}

// ------------------------------------------------------------------ job

/// One bounced file.
#[derive(Debug, Clone, PartialEq)]
pub struct BouncedFile {
    /// The finished file.
    pub path: PathBuf,
    /// Its title tag.
    pub title: String,
    /// Length in frames.
    pub frames: u64,
    /// Integrated loudness in LUFS (−∞ for silence).
    pub lufs: f64,
    /// True peak in dBTP (−∞ for silence).
    pub true_peak_db: f64,
    /// Gain applied to reach the loudness target, when normalizing.
    pub gain_db: Option<f64>,
    /// Frames the limiter turned down (true-peak limiter when normalizing,
    /// the safety limiter otherwise).
    pub limited_frames: u64,
}

/// A finished bounce.
#[derive(Debug, Clone, PartialEq)]
pub struct BounceResult {
    /// The new folder under `Exports/`.
    pub dir: PathBuf,
    /// The files, in track-number order.
    pub files: Vec<BouncedFile>,
    /// Problems that did not stop the bounce (missing media, no printed
    /// click), each once.
    pub problems: Vec<String>,
}

/// What a bounce job reports.
#[derive(Debug)]
pub enum BounceEvent {
    /// Work done so far, 0 to 1, and the file being made (1-based).
    Progress {
        /// Fraction of the whole job.
        done: f64,
        /// File being made.
        file: usize,
        /// Files in the job.
        files: usize,
    },
    /// A file is complete.
    File(BouncedFile),
    /// The job ended.
    Done(Result<BounceResult>),
}

/// Bounces `session`'s stereo mix from `folder` with `settings` (FR-42),
/// into a new `Exports/Mix <date time>` folder. `media_root`: the show's
/// folder for play-track media (`None`: where the session says). Must not
/// run while recording (NFR-13: the caller refuses). `progress(done)` gets
/// the fraction done; `on_file` each finished file. Stops with
/// [`EngineError::BounceCancelled`] when `cancel` is set.
pub fn bounce(
    folder: &RecordingFolder,
    session: &Session,
    settings: BounceSettings,
    media_root: Option<&Path>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64, usize, usize),
    mut on_file: impl FnMut(&BouncedFile),
) -> Result<BounceResult> {
    let items = session.bounce_items(settings.range);
    if items.is_empty() {
        let why = match settings.range {
            osmt_core::BounceRange::Whole => "the recording is empty",
            osmt_core::BounceRange::Selection { .. } => "the selection is empty",
            osmt_core::BounceRange::Songs => "no song start markers",
            osmt_core::BounceRange::Sections => "no markers",
        };
        return Err(EngineError::NothingToBounce(why.into()));
    }
    let frames: u64 = items.iter().map(|i| i.end - i.start).sum();
    check_space(folder, frames, settings)?;
    let dir = folder
        .create_export_dir(Some(&bounce_folder_name_now()))?
        .dir;
    let mut renderer = MixRenderer::open(
        folder,
        session,
        media_root,
        settings.include_click,
        settings.strips,
    );
    // Work units: the render pass, plus one output pass when normalizing.
    let passes = if settings.normalize.is_some() { 2 } else { 1 };
    let total = (frames * passes).max(1) as f64;
    let mut done_units = 0u64;
    let mut files = Vec::new();
    let result = (|| {
        for (i, item) in items.iter().enumerate() {
            let tags = session.bounce_tags(item);
            let mut report = |d: u64| progress((done_units + d) as f64 / total, i + 1, items.len());
            let f = bounce_item(
                &mut renderer,
                &dir,
                item,
                &tags,
                settings,
                session.show.stereo_mix().master_db,
                cancel,
                &mut report,
            )?;
            done_units += (item.end - item.start) * passes;
            on_file(&f);
            files.push(f);
        }
        Ok(())
    })();
    if let Err(e) = result {
        // Leave nothing behind but finished files; an empty folder goes.
        let _ = std::fs::remove_dir(&dir);
        return Err(e);
    }
    progress(1.0, items.len(), items.len());
    Ok(BounceResult {
        dir,
        files,
        problems: renderer.problems().to_vec(),
    })
}

fn check_space(folder: &RecordingFolder, frames: u64, settings: BounceSettings) -> Result<()> {
    // Output (24-bit stereo; FLAC is smaller) and, when normalizing, the
    // temporary f32 render of the largest file.
    let mut needed = frames.saturating_mul(6);
    if settings.normalize.is_some() {
        needed = needed.saturating_add(frames.saturating_mul(8));
    }
    let dir = folder.exports_dir();
    std::fs::create_dir_all(&dir).map_err(|e| EngineError::Io(dir.clone(), e))?;
    let free = fs4::available_space(&dir).map_err(|e| EngineError::Io(dir.clone(), e))?;
    if needed.saturating_add(DISK_MARGIN) > free {
        return Err(EngineError::NotEnoughSpace { needed, free });
    }
    Ok(())
}

/// Makes one file; on any error or cancel, removes its `.part` files.
#[allow(clippy::too_many_arguments)]
fn bounce_item(
    renderer: &mut MixRenderer,
    dir: &Path,
    item: &BounceItem,
    tags: &BounceTags,
    settings: BounceSettings,
    master_db: f64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<BouncedFile> {
    let name = format!("{}.{}", item.stem, settings.format.extension());
    let enc = Encoding {
        format: settings.format,
        mp3_kbps: settings.mp3_kbps,
    };
    let path = dir.join(&name);
    let part = dir.join(format!("{name}.part"));
    let mix = dir.join(format!("{}.mix.part", item.stem));
    let r = match settings.normalize {
        None => plain(
            renderer, &part, item, tags, enc, master_db, cancel, progress,
        ),
        Some(target) => normalized(
            renderer,
            &part,
            &mix,
            item,
            tags,
            enc,
            clean_target_lufs(target),
            cancel,
            progress,
        ),
    };
    remove_part(&mix);
    let mut f = match r {
        Ok(f) => f,
        Err(e) => {
            remove_part(&part);
            return Err(e);
        }
    };
    rename_new(&part, &path).map_err(|e| EngineError::Io(path.clone(), e))?;
    f.path = path;
    Ok(f)
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(EngineError::BounceCancelled)
    } else {
        Ok(())
    }
}

/// Without normalizing: the mix × master level through the safety
/// limiter, straight into the file.
#[allow(clippy::too_many_arguments)]
fn plain(
    renderer: &mut MixRenderer,
    part: &Path,
    item: &BounceItem,
    tags: &BounceTags,
    enc: Encoding,
    master_db: f64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<BouncedFile> {
    let rate = renderer.rate();
    let master = mix_level_gain(master_db);
    let mut out = Output::create(part, enc, rate, item, tags)?;
    let mut limiter = SafetyLimiter::with_master(rate, master);
    let mut meter = Meter::new(rate);
    let mut block = vec![0.0f32; 2 * BLOCK];
    let mut limited = 0;
    let mut pos = item.start;
    while pos < item.end {
        check_cancel(cancel)?;
        let n = ((item.end - pos) as usize).min(BLOCK);
        renderer.render(pos, n, &mut block);
        limited += limiter.process(&mut block[..2 * n], master).0;
        quantize(&mut block[..2 * n]);
        meter.add(&block[..2 * n]);
        out.write(&block[..2 * n])?;
        pos += n as u64;
        progress(pos - item.start);
    }
    out.finish()?;
    let m = meter.result();
    Ok(BouncedFile {
        path: part.to_path_buf(),
        title: tags.title.clone(),
        frames: item.end - item.start,
        lufs: m.lufs,
        true_peak_db: m.true_peak_db,
        gain_db: None,
        limited_frames: limited,
    })
}

/// Normalizing: render once into `mix` while measuring, then gain and
/// true-peak limiter into the file, made again if it misses the target.
#[allow(clippy::too_many_arguments)]
fn normalized(
    renderer: &mut MixRenderer,
    part: &Path,
    mix: &Path,
    item: &BounceItem,
    tags: &BounceTags,
    enc: Encoding,
    target: f64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<BouncedFile> {
    let rate = renderer.rate();
    let len = item.end - item.start;
    // Pass 1: the raw mix into a temporary file, measured.
    let mut meter = Meter::new(rate);
    {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(mix)
            .map_err(|e| EngineError::Io(mix.to_path_buf(), e))?;
        let mut w = BufWriter::with_capacity(1 << 20, file);
        let mut block = vec![0.0f32; 2 * BLOCK];
        let mut bytes = Vec::with_capacity(8 * BLOCK);
        let mut pos = item.start;
        while pos < item.end {
            check_cancel(cancel)?;
            let n = ((item.end - pos) as usize).min(BLOCK);
            renderer.render(pos, n, &mut block);
            meter.add(&block[..2 * n]);
            bytes.clear();
            for s in &block[..2 * n] {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            w.write_all(&bytes)
                .map_err(|e| EngineError::Io(mix.to_path_buf(), e))?;
            pos += n as u64;
            progress(pos - item.start);
        }
        w.flush()
            .map_err(|e| EngineError::Io(mix.to_path_buf(), e))?;
    }
    let raw = meter.result().lufs;
    // Silence stays silence: no gain.
    let mut gain_db = if raw.is_finite() { target - raw } else { 0.0 };
    let mut ceiling = MAX_TRUE_PEAK_DBTP - TRUE_PEAK_MARGIN_DB;

    // Output passes.
    let mut pass = 0;
    loop {
        pass += 1;
        let (m, limited) = output_pass(
            mix,
            part,
            item,
            tags,
            enc,
            rate,
            gain_db,
            ceiling,
            cancel,
            &mut |d| {
                progress(len + d.min(len));
            },
        )?;
        let loud_ok = !m.lufs.is_finite() || (m.lufs - target).abs() <= LOUDNESS_TOLERANCE_LU;
        let peak_ok = m.true_peak_db <= MAX_TRUE_PEAK_DBTP;
        if (loud_ok && peak_ok) || pass >= MAX_PASSES {
            if !(loud_ok && peak_ok) {
                tracing::warn!(
                    "bounce {}: {:.2} LUFS, {:.2} dBTP after {pass} passes",
                    tags.title,
                    m.lufs,
                    m.true_peak_db
                );
            }
            return Ok(BouncedFile {
                path: part.to_path_buf(),
                title: tags.title.clone(),
                frames: len,
                lufs: m.lufs,
                true_peak_db: m.true_peak_db,
                gain_db: Some(gain_db),
                limited_frames: limited,
            });
        }
        // Try again: our own unfinished file goes first.
        remove_part(part);
        if !loud_ok {
            gain_db += target - m.lufs;
        }
        if !peak_ok {
            ceiling -= m.true_peak_db - MAX_TRUE_PEAK_DBTP + 0.05;
        }
    }
}

/// Reads the temporary mix, applies the gain and the true-peak limiter,
/// writes the file and measures it.
#[allow(clippy::too_many_arguments)]
fn output_pass(
    mix: &Path,
    part: &Path,
    item: &BounceItem,
    tags: &BounceTags,
    enc: Encoding,
    rate: u32,
    gain_db: f64,
    ceiling_db: f64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(crate::loudness::Measured, u64)> {
    let gain = db_to_gain(gain_db) as f32;
    let mut src = BufReader::with_capacity(
        1 << 20,
        File::open(mix).map_err(|e| EngineError::Io(mix.to_path_buf(), e))?,
    );
    let mut out = Output::create(part, enc, rate, item, tags)?;
    let mut limiter = TruePeakLimiter::new(rate, ceiling_db);
    let mut meter = Meter::new(rate);
    let mut bytes = vec![0u8; 8 * BLOCK];
    let mut block = vec![0.0f32; 2 * BLOCK];
    let mut limited_out = Vec::with_capacity(2 * BLOCK + 1024);
    let len = item.end - item.start;
    let mut read = 0u64;
    let mut emit = |frames: &mut Vec<f32>, out: &mut Output| -> Result<()> {
        quantize(frames);
        meter.add(frames);
        out.write(frames)?;
        frames.clear();
        Ok(())
    };
    while read < len {
        check_cancel(cancel)?;
        let n = ((len - read) as usize).min(BLOCK);
        src.read_exact(&mut bytes[..8 * n])
            .map_err(|e| EngineError::Io(mix.to_path_buf(), e))?;
        let (words, _) = bytes[..8 * n].as_chunks::<4>();
        for (s, b) in block[..2 * n].iter_mut().zip(words) {
            *s = f32::from_le_bytes(*b) * gain;
        }
        limiter.process(&block[..2 * n], &mut limited_out);
        emit(&mut limited_out, &mut out)?;
        read += n as u64;
        progress(read);
    }
    limiter.finish(&mut limited_out);
    emit(&mut limited_out, &mut out)?;
    out.finish()?;
    Ok((meter.result(), limiter.limited()))
}

// --------------------------------------------------------------- thread

/// Runs [`bounce`] on a background thread.
#[derive(Debug)]
pub struct Bouncer {
    events: Receiver<BounceEvent>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Bouncer {
    /// Starts bouncing `session` from `folder` (see [`bounce`]).
    pub fn spawn(
        folder: RecordingFolder,
        session: &Session,
        settings: BounceSettings,
        media_root: Option<PathBuf>,
    ) -> Result<Self> {
        let session = session.clone();
        let (tx, rx) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("osmt-bounce".into())
            .spawn(move || run(&folder, &session, settings, media_root, &flag, &tx))
            .map_err(|e| EngineError::Backend(format!("bounce thread: {e}")))?;
        Ok(Bouncer {
            events: rx,
            cancel,
            thread: Some(thread),
        })
    }

    /// Progress, finished files and the final result.
    pub fn events(&self) -> &Receiver<BounceEvent> {
        &self.events
    }

    /// Asks the job to stop; it then reports
    /// `Done(Err(BounceCancelled))`, and only finished files remain.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn run(
    folder: &RecordingFolder,
    session: &Session,
    settings: BounceSettings,
    media_root: Option<PathBuf>,
    cancel: &AtomicBool,
    tx: &Sender<BounceEvent>,
) {
    let mut last = None::<Instant>;
    let r = bounce(
        folder,
        session,
        settings,
        media_root.as_deref(),
        cancel,
        |done, file, files| {
            let now = Instant::now();
            if done >= 1.0 || last.is_none_or(|l| now - l >= PROGRESS_INTERVAL) {
                last = Some(now);
                let _ = tx.send(BounceEvent::Progress { done, file, files });
            }
        },
        |f| {
            let _ = tx.send(BounceEvent::File(f.clone()));
        },
    );
    if let Err(e) = &r {
        tracing::warn!("bounce ended: {e}");
    }
    let _ = tx.send(BounceEvent::Done(r));
}

impl Drop for Bouncer {
    fn drop(&mut self) {
        self.cancel();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
