// SPDX-License-Identifier: GPL-3.0-or-later

//! Player: disk reader thread → playback ring → outputs by current channel
//! number (FR-08, FR-09, FR-14, FR-21, FR-22).
//!
//! The session timeline is played: takes end to end by `start_sample`, so a
//! show split by splices plays straight through. Files map to tracks by
//! `track_id`; each track is routed to its **current** channel in the
//! session's show, so a recording can be played into another console after
//! renumbering. Tracks whose channel is above the device's output count are
//! skipped (FR-22).
//!
//! Play tracks (FR-31) play their segments from their current positions
//! ([`Session::placements`]) out of the show's media folder, shifted by the
//! show's `play_offset_ms`; whatever a play track once recorded is not
//! played. [`Player::set_play_tracks`] re-places them at once.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver, Sender, TryRecvError};
use osmt_core::{GainSchedule, Placement, RecordingFolder, Session};
use osmt_wav::WavReader;

use crate::device::Device;
use crate::error::{EngineError, Result};
use crate::mix_source::MixTap;
use crate::output::{
    open_output, output_format, playback_ring, OutputConfig, OutputProcessor, OutputStream,
    PlaybackProducer, PlaybackShared, Segment,
};
use crate::playout::PlaySources;
use crate::section_mix::{Schedule, SlotGains, RAMP_SECONDS};
use crate::slot_mixer::{TapGains, WantedStrip};
use crate::stereo::MixBus;
use crate::strip_run::StripMeters;

/// Default playback ring length in seconds.
pub const DEFAULT_PLAYBACK_RING_SECONDS: f64 = 3.0;
/// Frames the reader reads per step.
const CHUNK: usize = 4096;

/// Player settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerOptions {
    /// Playback ring length in seconds (the reader keeps it full).
    pub ring_seconds: f64,
    /// Audio buffered after start/seek before sound starts.
    pub prefill_seconds: f64,
    /// Timeline range to play, `[start, end)`; `None` = the whole session.
    /// Use [`Session::take_range`] to play one take (FR-14).
    pub range: Option<(u64, u64)>,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        PlayerOptions {
            ring_seconds: DEFAULT_PLAYBACK_RING_SECONDS,
            prefill_seconds: 0.25,
            range: None,
        }
    }
}

/// Where a track plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// Track ID.
    pub track_id: u32,
    /// Track name.
    pub name: String,
    /// 1-based output channel (the track's current channel number).
    pub channel: u32,
    /// A play track (FR-31): plays its segments.
    pub play: bool,
}

/// Something the player reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerEvent {
    /// Playback reached the end of the range and stopped.
    Ended,
    /// A file could not be read (it plays as silence).
    Error(String),
}

/// Play-track media to place, and the shift in frames.
struct PlaySpec {
    placements: Vec<Placement>,
    media_root: Option<PathBuf>,
    shift: i64,
}

enum ReaderCmd {
    Seek(u64, u64),
    SetPlay(PlaySpec, u64),
    SetLoop(Option<(u64, u64)>, u64),
    Pause(bool),
    Shutdown,
}

/// Plays a recording session.
pub struct Player {
    output: OutputStream,
    shared: Arc<PlaybackShared>,
    cmd: Sender<ReaderCmd>,
    events: Receiver<PlayerEvent>,
    thread: Option<JoinHandle<()>>,
    routes: Vec<Route>,
    muted: Vec<bool>,
    solo: Vec<bool>,
    /// Linear gain per route on its device output (FR-34, v0.6): 1.0 for
    /// record tracks, the send level for play tracks.
    trims: Vec<f32>,
    range: (u64, u64),
    loop_range: Option<(u64, u64)>,
    recording_folder: PathBuf,
    /// The routes' gains into the stereo mix (FR-39).
    mix_gains: Option<Arc<TapGains>>,
}

impl std::fmt::Debug for Player {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Player")
            .field("routes", &self.routes)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

impl Player {
    /// Opens `device` for output at the session's sample rate (unless
    /// `config` sets one) and starts buffering from the start of the range.
    /// Playback starts with [`play`](Self::play).
    pub fn open(
        device: &Device,
        config: &OutputConfig,
        folder: &RecordingFolder,
        session: &Session,
        options: PlayerOptions,
    ) -> Result<Self> {
        Self::open_with_mix(device, config, folder, session, options, None)
    }

    /// [`open`](Self::open), with the tracks also feeding the stereo mix of
    /// `bus` (FR-39) while it is on.
    pub fn open_with_mix(
        device: &Device,
        config: &OutputConfig,
        folder: &RecordingFolder,
        session: &Session,
        options: PlayerOptions,
        bus: Option<&MixBus>,
    ) -> Result<Self> {
        let config = OutputConfig {
            sample_rate: config.sample_rate.or(Some(session.show.sample_rate)),
            buffer_frames: config.buffer_frames,
        };
        let (out_channels, rate) = output_format(device, &config)?;
        let routes: Vec<Route> = session
            .show
            .tracks()
            .iter()
            .filter(|t| t.is_available(u32::from(out_channels)))
            .map(|t| Route {
                track_id: t.id,
                name: t.name.clone(),
                channel: t.channel,
                play: t.is_play(),
            })
            .collect();
        if routes.is_empty() {
            return Err(EngineError::NothingToPlay);
        }
        let length = session.timeline_length();
        let range = match options.range {
            Some((a, b)) => (a.min(length), b.min(length).max(a.min(length))),
            None => (0, length),
        };

        let tracks = routes.len();
        let shared = Arc::new(PlaybackShared::new(tracks));
        shared.position.store(range.0, Ordering::Relaxed);
        let track = |r: &Route| session.show.track(r.track_id);
        let muted: Vec<bool> = routes
            .iter()
            .map(|r| track(r).is_some_and(|t| t.muted))
            .collect();
        let solo: Vec<bool> = routes
            .iter()
            .map(|r| track(r).is_some_and(|t| t.solo))
            .collect();
        let trims: Vec<f32> = routes
            .iter()
            .map(|r| track(r).map_or(1.0, osmt_core::Track::output_gain))
            .collect();
        // Before the processor reads them, so the first block is not ramped.
        store_gains(&shared.gains, &muted, &solo, &trims);
        let ring_frames = (f64::from(rate) * options.ring_seconds.max(0.01)).ceil() as usize;
        let prefill =
            ((f64::from(rate) * options.prefill_seconds.max(0.0)) as usize).min(ring_frames);
        let (producer, consumer) = playback_ring(tracks, ring_frames);
        let tap = bus.map(|b| b.tap(tracks, rate));
        let mix_gains = tap.as_ref().map(MixTap::gains);
        let processor = OutputProcessor::new(
            shared.clone(),
            consumer,
            usize::from(out_channels),
            routes.iter().map(|r| r.channel as usize - 1).collect(),
            prefill,
            tap,
            bus.map(|b| b.pair_out(rate)),
        );
        let errors = shared.clone();
        let output = open_output(device, &config, processor, move || {
            errors.errors.fetch_add(1, Ordering::Relaxed);
        })?;

        let takes = session
            .takes
            .iter()
            .map(|t| TakeFiles {
                start: t.start_sample,
                len: t.length_samples,
                files: routes
                    .iter()
                    .map(|r| {
                        t.files
                            .iter()
                            .filter(|_| !r.play)
                            .find(|f| f.track_id == r.track_id)
                            .map(|f| folder.root().join(&t.folder).join(&f.file))
                    })
                    .collect(),
            })
            .collect();
        let (cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let play_lanes: Vec<(u32, usize)> = routes
            .iter()
            .enumerate()
            .filter(|(_, r)| r.play)
            .map(|(i, r)| (r.track_id, i))
            .collect();
        let play = play_spec(session, folder.root(), None, rate, out_channels);
        let (play, errors) = PlaySources::open(
            &play.placements,
            &play_lanes,
            play.media_root.as_deref(),
            rate,
            play.shift,
        );
        for e in errors {
            let _ = ev_tx.send(PlayerEvent::Error(e));
        }
        let reader = Reader {
            play,
            play_lanes,
            takes,
            tracks,
            sample_rate: rate,
            prod: producer,
            shared: shared.clone(),
            events: ev_tx,
            range,
            loop_range: None,
            pos: range.0,
            pushed: 0,
            epoch: 0,
            flushing: None,
            need_segment: true,
            prefill: prefill as u64,
            seq: 0,
            open: None,
            buf: vec![0.0; CHUNK * tracks],
            tmp: vec![0.0; CHUNK],
            paused: false,
        };
        let thread = std::thread::Builder::new()
            .name("osmt-disk-reader".into())
            .spawn(move || reader.run(cmd_rx))
            .map_err(|e| EngineError::Backend(format!("reader thread: {e}")))?;

        let mut player = Player {
            output,
            shared,
            cmd: cmd_tx,
            events: ev_rx,
            thread: Some(thread),
            muted,
            solo,
            trims,
            routes,
            range,
            loop_range: None,
            recording_folder: folder.root().to_path_buf(),
            mix_gains,
        };
        player.update_gains();
        Ok(player)
    }

    /// Places the play tracks' segments again (FR-31), after they moved or
    /// the play offset changed: `session`'s placements (its show's segments,
    /// takes and song starts), with media from `media_root` (the show's
    /// folder; `None`: the session's `show_folder`), shifted by the show's
    /// `play_offset_ms`. Takes effect at once: audio is re-read from the
    /// playhead. Play tracks are those of the player's routes.
    pub fn set_play_tracks(&self, session: &Session, media_root: Option<&Path>) {
        if !self.routes.iter().any(|r| r.play) {
            return;
        }
        let spec = play_spec(
            session,
            &self.recording_folder,
            media_root,
            self.output.sample_rate,
            self.output.channels,
        );
        let seq = self.shared.request_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.cmd.send(ReaderCmd::SetPlay(spec, seq));
    }

    /// Play-track samples limited to full scale (overlapping segments that
    /// clipped, FR-31).
    pub fn play_limited(&self) -> u64 {
        self.shared.limited.load(Ordering::Relaxed)
    }

    /// Tracks that play and their output channels (FR-22: tracks above the
    /// output count are not listed).
    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    /// Output channel count of the device.
    pub fn output_channels(&self) -> u16 {
        self.output.channels
    }

    /// Output sample rate.
    pub fn sample_rate(&self) -> u32 {
        self.output.sample_rate
    }

    /// The device's native output format, e.g. "f32".
    pub fn sample_format(&self) -> &str {
        &self.output.sample_format
    }

    /// The timeline range being played.
    pub fn range(&self) -> (u64, u64) {
        self.range
    }

    /// Timeline position of the next sample to be played.
    pub fn position(&self) -> u64 {
        self.shared.position.load(Ordering::Acquire)
    }

    /// Whether audio is playing.
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    /// Starts or resumes playback. At the end of the range (without a loop)
    /// it starts again from the beginning.
    pub fn play(&self) {
        if self.loop_range.is_none() && self.position() >= self.range.1 {
            self.seek(self.range.0);
        }
        self.shared.ended.store(false, Ordering::Release);
        self.shared.playing.store(true, Ordering::Release);
    }

    /// Pauses at the current position.
    pub fn pause(&self) {
        self.shared.playing.store(false, Ordering::Release);
    }

    /// Toggles play/pause (Space, FR-09).
    pub fn toggle(&self) {
        if self.is_playing() {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Moves the playhead (clamped to the range, or into the loop).
    pub fn seek(&self, pos: u64) {
        let pos = self.clamp(pos);
        self.shared.position.store(pos, Ordering::Release);
        let seq = self.shared.request_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.cmd.send(ReaderCmd::Seek(pos, seq));
    }

    /// Loops `[a, b)` seamlessly (FR-09), or stops looping with `None`.
    /// Restarts reading at the current playhead (moved into the loop).
    pub fn set_loop(&mut self, range: Option<(u64, u64)>) {
        let range = range
            .map(|(a, b)| {
                (
                    a.clamp(self.range.0, self.range.1),
                    b.clamp(self.range.0, self.range.1),
                )
            })
            .filter(|(a, b)| b > a);
        self.loop_range = range;
        let pos = self.clamp(self.position());
        self.shared.position.store(pos, Ordering::Release);
        let seq = self.shared.request_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.cmd.send(ReaderCmd::SetLoop(range, seq));
    }

    /// The current loop.
    pub fn loop_range(&self) -> Option<(u64, u64)> {
        self.loop_range
    }

    fn clamp(&self, pos: u64) -> u64 {
        match self.loop_range {
            Some((a, b)) if pos < a || pos >= b => a,
            _ => pos.clamp(self.range.0, self.range.1),
        }
    }

    /// Mutes or unmutes a track (FR-08). Takes effect within one buffer.
    pub fn set_mute(&mut self, track_id: u32, muted: bool) -> Result<()> {
        let i = self.route_index(track_id)?;
        self.muted[i] = muted;
        self.update_gains();
        Ok(())
    }

    /// Solos or unsolos a track (FR-08). With any track soloed, only soloed
    /// tracks play.
    pub fn set_solo(&mut self, track_id: u32, solo: bool) -> Result<()> {
        let i = self.route_index(track_id)?;
        self.solo[i] = solo;
        self.update_gains();
        Ok(())
    }

    /// Sets a track's gain on its device output (FR-34, see
    /// [`osmt_core::Track::output_gain`]: the send level of a play track).
    /// Takes effect within one buffer, ramped.
    pub fn set_output_gain(&mut self, track_id: u32, gain: f32) -> Result<()> {
        let i = self.route_index(track_id)?;
        self.trims[i] = gain;
        self.update_gains();
        Ok(())
    }

    /// Sets a track's gains into the stereo mix (FR-39), taken before its
    /// send level and mute (the stereo mix's own gains carry those).
    pub fn set_mix_gain(&self, track_id: u32, l: f32, r: f32) -> Result<()> {
        let i = self.route_index(track_id)?;
        if let Some(g) = &self.mix_gains {
            g.set(i, l, r);
        }
        Ok(())
    }

    /// Sets the stereo-mix gains by timeline position (FR-40: section
    /// mixes), or with `None` goes back to the gains of
    /// [`set_mix_gain`](Self::set_mix_gain). The mix switches at each
    /// section's exact start sample with a ramp of
    /// [`SECTION_RAMP_SECONDS`](crate::SECTION_RAMP_SECONDS), through seeks,
    /// loops and splices; a new schedule takes over within one buffer,
    /// ramped. Tracks that do not play are ignored.
    pub fn set_mix_schedule(&self, schedule: Option<&GainSchedule>) {
        let slots = self.routes.len();
        let ramp = (f64::from(self.output.sample_rate) * RAMP_SECONDS).round() as u64;
        let slot_of = |list: &[(u32, f32, f32)]| -> SlotGains {
            list.iter()
                .filter_map(|&(id, l, r)| {
                    let i = self.routes.iter().position(|x| x.track_id == id)?;
                    Some((i, l, r))
                })
                .collect()
        };
        let s = match schedule {
            Some(g) => {
                let sections: Vec<(u64, SlotGains)> =
                    g.sections.iter().map(|(p, l)| (*p, slot_of(l))).collect();
                *Schedule::build(&slot_of(&g.base), &sections, slots, ramp)
            }
            None => Schedule::default(),
        };
        if let Some(g) = &self.mix_gains {
            g.set_schedule(s);
        }
    }

    /// Sets the tracks' channel strips in the stereo mix (FR-48) as in
    /// `show`. Cheap when nothing changed; a strip that stays of the same
    /// type takes new settings without a break in the sound.
    pub fn set_strips(&self, show: &osmt_core::ShowConfig) {
        let Some(g) = &self.mix_gains else { return };
        let strips: Vec<WantedStrip> = self
            .routes
            .iter()
            .enumerate()
            .filter_map(|(slot, r)| {
                Some(WantedStrip {
                    track_id: r.track_id,
                    slot,
                    gains: None,
                    strip: show.track(r.track_id)?.mix.running_strip()?,
                })
            })
            .collect();
        g.set_strips(&strips);
    }

    /// The meters of a track's running channel strip.
    pub fn strip_meters(&self, track_id: u32) -> Option<Arc<StripMeters>> {
        self.mix_gains.as_ref()?.strip_meters(track_id)
    }

    /// Whether the device outputs play (FR-39: off while the stereo mix
    /// plays the playback instead). Ramped over one buffer.
    pub fn set_device_outputs(&self, on: bool) {
        self.shared.outputs_on.store(on, Ordering::Relaxed);
    }

    /// Whether a track is muted / soloed.
    pub fn mute_solo(&self, track_id: u32) -> Option<(bool, bool)> {
        self.route_index(track_id)
            .ok()
            .map(|i| (self.muted[i], self.solo[i]))
    }

    fn route_index(&self, track_id: u32) -> Result<usize> {
        self.routes
            .iter()
            .position(|r| r.track_id == track_id)
            .ok_or(EngineError::Core(osmt_core::CoreError::UnknownTrack(
                track_id,
            )))
    }

    fn update_gains(&mut self) {
        store_gains(&self.shared.gains, &self.muted, &self.solo, &self.trims);
    }

    /// Whether enough audio is buffered after the latest open, seek or loop
    /// change (it plays as soon as it is).
    pub fn is_buffered(&self) -> bool {
        self.shared.buffered_seq.load(Ordering::Acquire)
            == self.shared.request_seq.load(Ordering::Acquire)
    }

    /// Playback level meters, one per entry of [`routes`](Self::routes)
    /// (same order), measured after mute/solo (FR-11).
    pub fn meters(&self) -> &Arc<crate::meters::Meters> {
        &self.shared.meters
    }

    /// Frames of silence played because the reader fell behind (must stay 0).
    pub fn underrun_frames(&self) -> u64 {
        self.shared.underrun_frames.load(Ordering::Relaxed)
    }

    /// Output stream errors reported by the backend.
    pub fn stream_errors(&self) -> u64 {
        self.shared.errors.load(Ordering::Relaxed)
    }

    /// Player events.
    pub fn events(&self) -> &Receiver<PlayerEvent> {
        &self.events
    }

    /// Renders `blocks` blocks on a manually stepped fake device and returns
    /// the interleaved output (tests).
    pub fn step(&mut self, blocks: usize) -> Result<Vec<f32>> {
        self.output.step(blocks)
    }

    /// Test hook: stops or resumes the disk reader, to provoke underruns.
    #[doc(hidden)]
    pub fn set_reader_paused(&self, paused: bool) {
        let _ = self.cmd.send(ReaderCmd::Pause(paused));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.playing.store(false, Ordering::Release);
        let _ = self.cmd.send(ReaderCmd::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What the play tracks of `session` play, in frames at `rate`.
fn play_spec(
    session: &Session,
    recording_folder: &Path,
    media_root: Option<&Path>,
    rate: u32,
    out_channels: u16,
) -> PlaySpec {
    let media_root = media_root.map(Path::to_path_buf).or_else(|| {
        session
            .show_folder
            .as_ref()
            .and_then(|f| f.resolve(recording_folder))
    });
    PlaySpec {
        placements: session.placements(u32::from(out_channels)),
        media_root,
        shift: (i64::from(session.show.play_offset_ms) * i64::from(rate)) / 1000,
    }
}

// ------------------------------------------------------------------ reader

struct TakeFiles {
    start: u64,
    len: u64,
    /// One optional file per route.
    files: Vec<Option<PathBuf>>,
}

struct OpenTake {
    index: usize,
    readers: Vec<Option<WavReader<BufReader<File>>>>,
}

struct Reader {
    /// Play-track media (FR-31).
    play: PlaySources,
    /// (play track ID, route index).
    play_lanes: Vec<(u32, usize)>,
    takes: Vec<TakeFiles>,
    tracks: usize,
    sample_rate: u32,
    prod: PlaybackProducer,
    shared: Arc<PlaybackShared>,
    events: Sender<PlayerEvent>,
    range: (u64, u64),
    loop_range: Option<(u64, u64)>,
    /// Timeline position of the next frame to push.
    pos: u64,
    /// Frames pushed since the last flush.
    pushed: u64,
    epoch: u64,
    /// A flush is waiting for the callback's ack; then continue here.
    flushing: Option<u64>,
    need_segment: bool,
    prefill: u64,
    /// The seek/loop request being served.
    seq: u64,
    open: Option<OpenTake>,
    buf: Vec<f32>,
    tmp: Vec<f32>,
    paused: bool,
}

impl Reader {
    fn run(mut self, cmds: Receiver<ReaderCmd>) {
        loop {
            loop {
                match cmds.try_recv() {
                    Ok(ReaderCmd::Seek(p, seq)) => {
                        self.seq = seq;
                        self.start_flush(p);
                    }
                    Ok(ReaderCmd::SetPlay(spec, seq)) => {
                        let (play, errors) = PlaySources::open(
                            &spec.placements,
                            &self.play_lanes,
                            spec.media_root.as_deref(),
                            self.sample_rate,
                            spec.shift,
                        );
                        for e in errors {
                            let _ = self.events.send(PlayerEvent::Error(e));
                        }
                        self.play = play;
                        self.seq = seq;
                        let p = self.shared.position.load(Ordering::Acquire);
                        self.start_flush(p);
                    }
                    Ok(ReaderCmd::SetLoop(l, seq)) => {
                        self.seq = seq;
                        self.loop_range = l;
                        let p = self.shared.position.load(Ordering::Acquire);
                        self.start_flush(p);
                    }
                    Ok(ReaderCmd::Pause(p)) => self.paused = p,
                    Ok(ReaderCmd::Shutdown) | Err(TryRecvError::Disconnected) => return,
                    Err(TryRecvError::Empty) => break,
                }
            }
            if self.shared.ended.load(Ordering::Acquire)
                && !self.shared.playing.load(Ordering::Acquire)
            {
                // Report the end once per playthrough.
                if self.shared.ended.swap(false, Ordering::AcqRel) {
                    let _ = self.events.send(PlayerEvent::Ended);
                }
            }
            let progressed = !self.paused && self.fill();
            if !progressed {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    fn start_flush(&mut self, target: u64) {
        let target = match self.loop_range {
            Some((a, b)) if target < a || target >= b => a,
            _ => target.clamp(self.range.0, self.range.1),
        };
        self.shared.reader_done.store(false, Ordering::Release);
        self.epoch += 1;
        self.flushing = Some(target);
        self.shared.flush_epoch.store(self.epoch, Ordering::Release);
    }

    /// End of the region currently being read: the loop end while inside
    /// the loop (including exactly at its end, where it wraps), else the
    /// range end.
    fn region_end(&self) -> u64 {
        match self.loop_range {
            Some((a, b)) if self.pos >= a && self.pos <= b => b,
            _ => self.range.1,
        }
    }

    /// Pushes audio while the ring has room. Returns whether anything happened.
    fn fill(&mut self) -> bool {
        if let Some(target) = self.flushing {
            if self.shared.flush_ack.load(Ordering::Acquire) != self.epoch {
                return false;
            }
            self.flushing = None;
            self.pos = target;
            self.pushed = 0;
            self.need_segment = true;
        }
        let mut progressed = false;
        loop {
            let end = self.region_end();
            if self.pos >= end {
                if let Some((a, _)) = self.loop_range.filter(|(a, b)| self.pos == *b && *b > *a) {
                    self.pos = a;
                    self.need_segment = true;
                    continue;
                }
                if !self.shared.reader_done.load(Ordering::Acquire) {
                    self.shared.reader_done.store(true, Ordering::Release);
                    self.shared.buffered_seq.store(self.seq, Ordering::Release);
                }
                return progressed;
            }
            let free = self.prod.audio.slots() / self.tracks;
            let n = (CHUNK as u64).min(end - self.pos).min(free as u64) as usize;
            if n == 0 {
                return progressed;
            }
            if self.need_segment {
                if self
                    .prod
                    .segments
                    .push(Segment {
                        ring_frame: self.pushed,
                        pos: self.pos,
                    })
                    .is_err()
                {
                    return progressed;
                }
                self.need_segment = false;
            }
            self.read_into_buf(self.pos, n);
            let Ok(chunk) = self.prod.audio.write_chunk_uninit(n * self.tracks) else {
                return progressed;
            };
            chunk.fill_from_iter(self.buf[..n * self.tracks].iter().copied());
            self.pushed += n as u64;
            self.pos += n as u64;
            if self.pushed >= self.prefill {
                self.shared.buffered_seq.store(self.seq, Ordering::Release);
            }
            progressed = true;
        }
    }

    /// Reads `n` frames of every track from timeline position `pos` into
    /// `buf` (interleaved by track); gaps and missing files are silence.
    fn read_into_buf(&mut self, pos: u64, n: usize) {
        let tracks = self.tracks;
        self.buf[..n * tracks].fill(0.0);
        let mut cur = pos;
        let end = pos + n as u64;
        while cur < end {
            let Some(ti) = self
                .takes
                .iter()
                .position(|t| cur >= t.start && cur < t.start + t.len)
            else {
                // Gap: silence until the next take (or the end of this read).
                let next = self
                    .takes
                    .iter()
                    .map(|t| t.start)
                    .filter(|&s| s > cur)
                    .min()
                    .unwrap_or(end)
                    .min(end);
                cur = next.max(cur + 1).min(end);
                continue;
            };
            let take_start = self.takes[ti].start;
            let seg_end = end.min(take_start + self.takes[ti].len);
            let len = (seg_end - cur) as usize;
            let offset = cur - take_start;
            self.ensure_open(ti);
            let base = (cur - pos) as usize;
            if let Some(open) = &mut self.open {
                for (t, reader) in open.readers.iter_mut().enumerate() {
                    let Some(r) = reader else {
                        continue;
                    };
                    if r.position() != offset && r.seek(offset).is_err() {
                        continue;
                    }
                    let got = r.read_f32(&mut self.tmp[..len]).unwrap_or(0);
                    for (f, &s) in self.tmp[..got].iter().enumerate() {
                        self.buf[(base + f) * tracks + t] = s;
                    }
                }
            }
            cur = seg_end;
        }
        let limited = self.play.render(pos, n, &mut self.buf, tracks);
        if limited > 0 {
            self.shared.limited.fetch_add(limited, Ordering::Relaxed);
        }
    }

    /// Opens the readers of take `ti` (closing the previous take's).
    fn ensure_open(&mut self, ti: usize) {
        if self.open.as_ref().is_some_and(|o| o.index == ti) {
            return;
        }
        let rate = self.sample_rate;
        let readers = self.takes[ti]
            .files
            .iter()
            .map(|f| {
                let path = f.as_ref()?;
                match WavReader::open(path) {
                    Ok(r) if r.info().spec.sample_rate == rate => Some(r),
                    Ok(r) => {
                        let _ = self.events.send(PlayerEvent::Error(format!(
                            "{}: {} Hz, output runs at {rate} Hz",
                            path.display(),
                            r.info().spec.sample_rate
                        )));
                        None
                    }
                    Err(e) => {
                        let _ = self
                            .events
                            .send(PlayerEvent::Error(format!("{}: {e}", path.display())));
                        None
                    }
                }
            })
            .collect();
        self.open = Some(OpenTake { index: ti, readers });
    }
}

/// Each route's output gain: unity or its send level (FR-34), or 0 when muted
/// or another track is soloed (FR-08).
fn store_gains(gains: &[AtomicU32], muted: &[bool], solo: &[bool], trims: &[f32]) {
    let any_solo = solo.iter().any(|&s| s);
    for (i, g) in gains.iter().enumerate() {
        let on = !muted[i] && (!any_solo || solo[i]);
        let gain = if on { trims[i] } else { 0.0 };
        g.store(gain.to_bits(), Ordering::Release);
    }
}
