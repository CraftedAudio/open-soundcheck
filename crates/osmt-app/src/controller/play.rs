// SPDX-License-Identifier: GPL-3.0-or-later

//! Play tracks in the controller (FR-31, NFR-11).
//!
//! - **Media.** Adding an audio file converts it in the background into the
//!   show's media folder (`<show> Media/`), then adds a segment. The show
//!   must be saved first: segment files are relative to it.
//! - **Output while recording.** When idle and not playing back, the
//!   recorder's play output is kept open for the show's play tracks and
//!   cued with their segments, so Record starts them at once. Opening the
//!   player closes it (one output stream at a time).
//! - **Edits.** Moving, re-tying and removing segments change the show
//!   directly (an unsaved edit); refused on a locked play track and for
//!   every segment while recording. The player re-places them at once.
//! - **Waveforms.** Peaks of each media file load on a background thread
//!   from the cache in `<show> Media/Peaks/`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crossbeam_channel::{unbounded, Receiver, Sender};
use osmt_core::segment::media_folder_name;
use osmt_core::{Anchor, ClickSettings, CoreError, Segment, Session, ShowFolder, TrackMode};
use osmt_engine::{ChannelChoice, ConvertRequest, MediaEvent, MediaJob, OutputConfig};

use super::{msg, AppError, AppResult, Controller};
use crate::waveforms::{MinMax, TrackPeaks};

/// Where a new segment goes, and which channels of the file.
#[derive(Debug, Clone, PartialEq)]
pub struct AddMedia {
    /// Play track ID.
    pub track_id: u32,
    /// Fixed time or tied song and offset.
    pub anchor: Anchor,
    /// One channel of the file, or a mono mix.
    pub channels: ChannelChoice,
}

/// A media file's waveform.
#[derive(Debug, Clone)]
pub enum MediaWave {
    /// Being read.
    Loading,
    /// Peaks, and the file's length in samples.
    Ready(TrackPeaks, u64),
    /// Missing or unreadable.
    Failed(String),
}

/// One segment as drawn on its lane.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneSegment {
    /// Segment ID.
    pub id: u32,
    /// Media file (relative to the show folder).
    pub file: String,
    /// Timeline sample where the file's first played sample sounds.
    pub at: u64,
    /// File samples skipped at the start.
    pub skip: u64,
    /// Where it must stop at the latest (end of its recording run).
    pub end: Option<u64>,
    /// A tied segment whose song has not started: drawn at the song's
    /// planned start.
    pub provisional: bool,
}

struct Job {
    job: MediaJob,
    add: AddMedia,
    name: String,
    progress: (u64, Option<u64>),
}

/// Play-track state that is not in the show config.
pub(super) struct PlayCtl {
    job: Option<Job>,
    /// The media folder's parent, located by the user.
    located: Option<PathBuf>,
    waves: HashMap<PathBuf, MediaWave>,
    wave_tx: Sender<(PathBuf, MediaWave)>,
    wave_rx: Receiver<(PathBuf, MediaWave)>,
    /// Play tracks `(id, channel)` the open play output was made for.
    output_key: Option<Vec<(u32, u32)>>,
    /// A key whose play output failed to open (not retried every frame).
    output_failed: Option<Vec<(u32, u32)>>,
    /// What the play output last cued.
    cue_key: Option<(Vec<Segment>, Option<PathBuf>)>,
    /// Segments whose media file is missing (checked when they change).
    missing: Vec<u32>,
    /// The click settings last given to the recorder (`None`: not yet).
    pub(super) click_sent: Option<Option<ClickSettings>>,
}

impl Default for PlayCtl {
    fn default() -> Self {
        let (wave_tx, wave_rx) = unbounded();
        PlayCtl {
            job: None,
            located: None,
            waves: HashMap::new(),
            wave_tx,
            wave_rx,
            output_key: None,
            output_failed: None,
            cue_key: None,
            missing: Vec::new(),
            click_sent: None,
        }
    }
}

impl std::fmt::Debug for PlayCtl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlayCtl")
            .field("located", &self.located)
            .field("output_key", &self.output_key)
            .finish_non_exhaustive()
    }
}

impl Controller {
    // ------------------------------------------------------------- media

    /// The folder segment files are relative to: one the user located, else
    /// the saved show's folder, else the folder the recording was made with.
    pub fn media_root(&self) -> Option<PathBuf> {
        if let Some(p) = &self.play.located {
            return Some(p.clone());
        }
        if let Some(dir) = self.show_path.as_ref().and_then(|p| p.parent()) {
            return Some(dir.to_path_buf());
        }
        let (folder, session) = (self.folder.as_ref()?, self.session.as_ref()?);
        session.show_folder.as_ref()?.resolve(folder.root())
    }

    /// Uses `dir` as the folder segment files are relative to (the folder
    /// holding `<show> Media/`), after the media was not found.
    pub fn locate_media(&mut self, dir: &Path) {
        self.play.located = Some(dir.to_path_buf());
        self.play.cue_key = None;
        self.play.waves.clear();
        self.refresh_play_tracks();
    }

    /// Segments whose media file is missing (FR-31): the app asks the user
    /// to locate the media folder.
    pub fn missing_media(&self) -> &[u32] {
        &self.play.missing
    }

    /// Converts `source` into the show's media folder in the background,
    /// then adds a segment (FR-31). The show must be saved first, and the
    /// track must be an unlocked play track.
    pub fn add_media(&mut self, source: &Path, add: AddMedia) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Segments are locked while recording.");
        }
        if self.play.job.is_some() {
            return msg("A file is already being converted.");
        }
        let Some(show_path) = self.show_path.clone() else {
            return msg("Save the show first: its media folder goes next to it.");
        };
        self.check_play_editable(add.track_id)?;
        let dir = show_path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
            .join(media_folder_name(&show_path));
        let stem = source
            .file_stem()
            .map_or_else(|| "Media".into(), |s| s.to_string_lossy().into_owned());
        let job = MediaJob::start(ConvertRequest {
            source: source.to_path_buf(),
            dir,
            stem: stem.clone(),
            sample_rate: self.show.sample_rate,
            channels: add.channels,
        })?;
        self.info(format!("Converting {stem}…"));
        self.play.job = Some(Job {
            job,
            add,
            name: stem,
            progress: (0, None),
        });
        Ok(())
    }

    /// The running conversion: file name and progress (0–1, `None` while
    /// the length is unknown).
    pub fn media_progress(&self) -> Option<(&str, Option<f32>)> {
        let j = self.play.job.as_ref()?;
        let frac = j
            .progress
            .1
            .filter(|&t| t > 0)
            .map(|t| (j.progress.0 as f32 / t as f32).min(1.0));
        Some((j.name.as_str(), frac))
    }

    /// Cancels the running conversion; nothing is left behind.
    pub fn cancel_media(&mut self) {
        if let Some(j) = &self.play.job {
            j.job.cancel();
        }
    }

    /// Waits for the running conversion (tests).
    pub fn wait_media(&mut self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while self.play.job.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.drain_media();
        }
        self.play.job.is_none()
    }

    pub(super) fn drain_media(&mut self) {
        let Some(j) = &mut self.play.job else {
            return;
        };
        let mut done = None;
        while let Ok(e) = j.job.events().try_recv() {
            match e {
                MediaEvent::Progress { done, total } => j.progress = (done, total),
                other => done = Some(other),
            }
        }
        let Some(event) = done else {
            return;
        };
        let Some(j) = self.play.job.take() else {
            return;
        };
        match event {
            MediaEvent::Done(c) => {
                let folder = self
                    .show_path
                    .as_deref()
                    .map(media_folder_name)
                    .unwrap_or_default();
                let name = c
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let rel = format!("{folder}/{name}");
                match self.edit_segments(|s| s.add_segment(j.add.track_id, &rel, j.add.anchor)) {
                    Ok(_) => self.info(format!("Added {name} to the play track.")),
                    Err(e) => self.error(format!("{name} was converted, but: {e}")),
                }
            }
            MediaEvent::Failed(e) => self.error(format!("Converting {}: {e}", j.name)),
            MediaEvent::Cancelled => self.info(format!("Converting {} cancelled.", j.name)),
            MediaEvent::Progress { .. } => {}
        }
    }

    // ------------------------------------------------------------- edits

    fn check_play_editable(&self, track_id: u32) -> AppResult<()> {
        let t = self
            .show
            .track(track_id)
            .ok_or(AppError::Core(CoreError::UnknownTrack(track_id)))?;
        if !t.is_play() {
            return msg(format!("{} is not a play track.", t.name));
        }
        if t.locked {
            return msg(format!(
                "{} is locked: unlock it to change its segments.",
                t.name
            ));
        }
        Ok(())
    }

    /// Changes the show's segments (refused while recording), then re-places
    /// them in the player.
    fn edit_segments<R>(
        &mut self,
        f: impl FnOnce(&mut osmt_core::ShowConfig) -> osmt_core::Result<R>,
    ) -> AppResult<R> {
        if self.rec.is_some() {
            return msg("Segments are locked while recording.");
        }
        let r = self.edit_show(f)?;
        self.refresh_play_tracks();
        Ok(r)
    }

    /// Moves, nudges or re-ties a segment (an unsaved show edit; heard at
    /// once in playback). Refused on a locked play track.
    pub fn set_segment_anchor(&mut self, id: u32, anchor: Anchor) -> AppResult<()> {
        self.edit_segments(|s| s.set_anchor(id, anchor))
    }

    /// Removes a segment (its media file is kept).
    pub fn remove_segment(&mut self, id: u32) -> AppResult<()> {
        self.edit_segments(|s| s.remove_segment(id))
    }

    /// Sets a track's mode (not while recording). A play track is never
    /// armed or recorded.
    pub fn set_track_mode(&mut self, id: u32, mode: TrackMode) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Change track modes before recording.");
        }
        self.edit_show(|s| s.set_mode(id, mode))?;
        // Back to a record track: unity on its output (FR-34).
        self.apply_output_gains(&[id]);
        Ok(())
    }

    /// Sets whether a play track is printed while recording (FR-33): what
    /// it sends is written to a file in each take. Not while recording.
    pub fn set_track_print(&mut self, id: u32, print: bool) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Change printing before recording.");
        }
        self.edit_show(|s| s.set_print(id, print))?;
        Ok(())
    }

    /// Locks or unlocks a play track's segments.
    pub fn set_track_locked(&mut self, id: u32, locked: bool) -> AppResult<()> {
        self.edit_show(|s| s.set_locked(id, locked))?;
        Ok(())
    }

    /// Sets the play-track offset for playback (ms).
    pub fn set_play_offset_ms(&mut self, ms: i32) {
        self.edit_show(|s| {
            s.play_offset_ms = ms.clamp(
                -osmt_core::MAX_PLAY_OFFSET_MS,
                osmt_core::MAX_PLAY_OFFSET_MS,
            );
        });
        self.refresh_play_tracks();
    }

    /// The session the player plays: the recording with the current show
    /// (names, channels, segments), at the recording's rate.
    pub(super) fn play_session(&self) -> Option<Session> {
        let session = self.session.as_ref()?;
        let mut s = session.clone();
        s.show = self.show.clone();
        s.show.sample_rate = session.show.sample_rate;
        Some(s)
    }

    /// Re-places segments in the player (FR-31: moves are heard at once).
    pub(super) fn refresh_play_tracks(&mut self) {
        let root = self.media_root();
        if let (Some(p), Some(s)) = (&self.player, self.play_session()) {
            p.set_play_tracks(&s, root.as_deref());
        }
    }

    // ------------------------------------------------------------- lanes

    /// Where a play track's segments are drawn: placed ones from the
    /// recording (or from 0 without one), and tied segments whose song has
    /// not started at the song's planned start (provisional).
    pub fn lane_segments(&self, track_id: u32) -> Vec<LaneSegment> {
        let session = self
            .play_session()
            .unwrap_or_else(|| Session::new(self.show.clone(), None));
        let rate = session.show.sample_rate;
        let mut runs = session.run_starts();
        if runs.is_empty() {
            runs.push(osmt_core::Run::at(0));
        }
        let starts = session.song_starts();
        let placed = osmt_core::placements(self.show.segments(), &[track_id], &runs, &starts, rate);
        let mut out: Vec<LaneSegment> = placed
            .iter()
            .map(|p| LaneSegment {
                id: p.segment,
                file: p.file.clone(),
                at: p.at,
                skip: p.skip,
                end: p.end,
                provisional: false,
            })
            .collect();
        // Tied segments still waiting for their song in the latest run.
        // Play tracks sound from the Record press, after any pre-roll.
        let last_run = runs.last().map_or(0, |r| r.pressed);
        let started: Vec<u32> = starts
            .iter()
            .filter(|&&(_, at)| at >= last_run)
            .map(|&(id, _)| id)
            .collect();
        for s in self
            .show
            .segments()
            .iter()
            .filter(|s| s.track_id == track_id)
        {
            let Anchor::Tied { song, offset_s } = s.anchor else {
                continue;
            };
            if started.contains(&song) {
                continue;
            }
            let Some(planned) = self.planned_song_start(&session, last_run, song) else {
                continue;
            };
            let wanted = planned as i64 + (offset_s * f64::from(rate)).round() as i64;
            let at = wanted.max(last_run as i64);
            out.push(LaneSegment {
                id: s.id,
                file: s.file.clone(),
                at: at as u64,
                skip: (at - wanted) as u64,
                end: None,
                provisional: true,
            });
        }
        out
    }

    /// Planned start of `song` in the run starting at `run` (SPEC
    /// "Pacing"): from the first song started in that run (else the run
    /// start, as song 1), plus the targets and changeovers in between.
    fn planned_song_start(&self, session: &Session, run: u64, song: u32) -> Option<u64> {
        let setlist = self.show.setlist.as_ref()?;
        let rate = f64::from(session.show.sample_rate);
        let k = setlist.position(song)?;
        let (base_pos, base_at) = session
            .song_starts()
            .into_iter()
            .filter(|&(_, at)| at >= run)
            .find_map(|(id, at)| setlist.position(id).map(|p| (p, at)))
            .unwrap_or((0, run));
        if k < base_pos {
            return None;
        }
        let secs: f64 = setlist.songs[base_pos..k]
            .iter()
            .map(|s| f64::from(s.target_s.unwrap_or(0) + setlist.changeover_s))
            .sum();
        Some(base_at + (secs * rate).round() as u64)
    }

    /// Where Record was pressed in the recording run holding timeline
    /// sample `pos` (fixed segments count from it, after any pre-roll,
    /// FR-35); 0 without a recording.
    pub fn run_start_at(&self, pos: u64) -> u64 {
        self.session
            .as_ref()
            .map(Session::run_starts)
            .and_then(|runs| runs.into_iter().rfind(|r| r.start <= pos))
            .map_or(0, |r| r.pressed)
    }

    /// Fixed segments that overlap on a play track (their audio is summed).
    pub fn overlapping_segments(&self, track_id: u32) -> bool {
        let rate = f64::from(self.show.sample_rate);
        let mut spans: Vec<(f64, f64)> = self
            .show
            .fixed_segments_on(track_id)
            .into_iter()
            .filter_map(|(id, at)| {
                let seg = self.show.segment(id)?;
                let len = self.media_len(&seg.file)? as f64 / rate;
                Some((at, at + len))
            })
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        spans.windows(2).any(|w| w[1].0 < w[0].1)
    }

    /// A media file's waveform (`None` until requested in `tick`).
    pub fn media_wave(&self, file: &str) -> Option<&MediaWave> {
        let root = self.media_root()?;
        self.play.waves.get(&media_path(&root, file))
    }

    /// A media file's length in samples, once its peaks are loaded.
    pub fn media_len(&self, file: &str) -> Option<u64> {
        match self.media_wave(file)? {
            MediaWave::Ready(_, n) => Some(*n),
            _ => None,
        }
    }

    /// Play underruns while recording (NFR-11; should be 0), and samples
    /// limited to full scale, while recording or playing.
    pub fn play_counters(&self) -> Option<(u64, u64)> {
        if self.rec.is_some() {
            let r = self.recorder.as_ref()?;
            (!r.play_lanes().is_empty()).then(|| (r.play_underrun_frames(), r.play_limited()))
        } else {
            let p = self.player.as_ref()?;
            p.routes()
                .iter()
                .any(|r| r.play)
                .then(|| (0, p.play_limited()))
        }
    }

    /// Whether the play tracks are cued for an instant record start.
    pub fn play_ready(&self) -> bool {
        self.recorder.as_ref().is_none_or(|r| r.play_cued())
    }

    // -------------------------------------------------------------- tick

    /// Keeps the play output open and cued while idle, loads waveforms of
    /// new media, and checks for missing files.
    pub(super) fn play_tick(&mut self) {
        self.drain_media();
        while let Ok((path, wave)) = self.play.wave_rx.try_recv() {
            self.play.waves.insert(path, wave);
        }
        let root = self.media_root();
        let key = (self.show.segments().to_vec(), root.clone());
        if self.play.cue_key.as_ref() != Some(&key) {
            self.play.missing = match &root {
                Some(r) => self
                    .show
                    .segments()
                    .iter()
                    .filter(|s| !media_path(r, &s.file).is_file())
                    .map(|s| s.id)
                    .collect(),
                None => self.show.segments().iter().map(|s| s.id).collect(),
            };
            if let Some(r) = &root {
                let paths: Vec<PathBuf> = self
                    .show
                    .segments()
                    .iter()
                    .map(|s| media_path(r, &s.file))
                    .collect();
                for p in paths {
                    self.request_wave(p);
                }
            }
        }
        self.keep_play_output(key);
        self.sync_click();
    }

    fn request_wave(&mut self, path: PathBuf) {
        if self.play.waves.contains_key(&path) {
            return;
        }
        self.play.waves.insert(path.clone(), MediaWave::Loading);
        let tx = self.play.wave_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("osmt-media-peaks".into())
            .spawn(move || {
                let wave = match osmt_engine::load_media_peaks(&path) {
                    Ok(p) => {
                        let mm: Vec<MinMax> = p
                            .peaks
                            .iter()
                            .map(|p| MinMax {
                                min: p.min,
                                max: p.max,
                            })
                            .collect();
                        let mut t = TrackPeaks::default();
                        t.set(0, &mm);
                        MediaWave::Ready(t, p.samples)
                    }
                    Err(e) => MediaWave::Failed(e.to_string()),
                };
                let _ = tx.send((path, wave));
            });
        if let Err(e) = spawned {
            tracing::warn!("media peaks thread: {e}");
        }
    }

    /// Opens, closes and re-cues the recorder's play output (idle only).
    fn keep_play_output(&mut self, cue_key: (Vec<Segment>, Option<PathBuf>)) {
        if let Some(e) = self.keep_play_output_inner(cue_key) {
            self.error(e);
        }
    }

    fn keep_play_output_inner(
        &mut self,
        cue_key: (Vec<Segment>, Option<PathBuf>),
    ) -> Option<String> {
        if self.rec.is_some() || self.player.is_some() {
            return None;
        }
        let (Some(dev), Some(rec)) = (&self.device, &mut self.recorder) else {
            self.play.output_key = None;
            return None;
        };
        let outs = u32::from(dev.info.output_channels);
        let lanes: Vec<(u32, u32)> = self
            .show
            .play_tracks(outs)
            .iter()
            .map(|t| (t.id, t.channel))
            .collect();
        if lanes.is_empty() {
            if !rec.play_lanes().is_empty() {
                let _ = rec.close_play_output();
            }
            self.play.output_key = None;
            self.play.cue_key = Some(cue_key);
            return None;
        }
        let open: Vec<(u32, u32)> = rec
            .play_lanes()
            .iter()
            .map(|l| (l.track_id, l.channel))
            .collect();
        if open != lanes {
            if self.play.output_failed.as_ref() == Some(&lanes) {
                self.play.cue_key = Some(cue_key);
                return None;
            }
            let config = OutputConfig {
                sample_rate: None,
                buffer_frames: self.settings.buffer_frames,
            };
            // A main-pair stereo mix's own stream makes way (FR-39).
            if let Some(o) = self.stereo.out_mut() {
                if matches!(o.target(), osmt_engine::StereoTarget::MainPair { .. }) {
                    o.close_stream();
                }
            }
            match rec.open_play_output(dev, &config, &self.show, cue_key.1.as_deref()) {
                Ok(_) => {
                    self.play.output_key = Some(lanes);
                    self.play.output_failed = None;
                }
                Err(e) => {
                    self.play.output_key = None;
                    self.play.output_failed = Some(lanes);
                    self.play.cue_key = Some(cue_key);
                    return Some(format!("Play tracks: cannot open the outputs: {e}"));
                }
            }
        } else if self.play.cue_key.as_ref() != Some(&cue_key) {
            if let Err(e) = rec.cue_play_tracks(&self.show, cue_key.1.as_deref()) {
                self.play.cue_key = Some(cue_key);
                return Some(format!("Play tracks: {e}"));
            }
        }
        self.play.cue_key = Some(cue_key);
        None
    }

    /// Before Record: the media folder for the session, and the play output
    /// opened if it is not yet (it then starts a moment late).
    pub(super) fn prepare_play_for_record(&mut self, session: &mut Session) {
        if let (Some(dir), Some(folder)) = (self.media_root(), &self.folder) {
            session.show_folder = Some(ShowFolder::new(&dir, folder.root()));
        }
        let key = (self.show.segments().to_vec(), self.media_root());
        self.keep_play_output(key);
    }

    /// Frees the outputs for the player.
    pub(super) fn close_play_output(&mut self) {
        if let Some(r) = &mut self.recorder {
            if !r.play_lanes().is_empty() {
                let _ = r.close_play_output();
            }
        }
        self.play.output_key = None;
    }

    /// Mutes a play track's live output too.
    pub(super) fn mute_play_output(&mut self, id: u32, muted: bool) {
        if let Some(r) = &self.recorder {
            let _ = r.set_play_mute(id, muted);
        }
    }

    /// Steps the play output of a manually clocked fake device (tests).
    #[doc(hidden)]
    pub fn step_play_output(&mut self, blocks: usize) -> AppResult<Vec<f32>> {
        match &mut self.recorder {
            Some(r) => Ok(r.step_play_output(blocks)?),
            None => msg("no recorder"),
        }
    }
}

/// A segment file's path under `root` (`/`-separated, relative).
fn media_path(root: &Path, file: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for part in file.split('/').filter(|s| !s.is_empty()) {
        p.push(part);
    }
    p
}
