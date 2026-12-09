// SPDX-License-Identifier: GPL-3.0-or-later

//! Play-track media (FR-31): reading WAV, AIFF, FLAC, MP3, OGG Vorbis and
//! M4A/AAC files (`symphonia`), taking one channel or a mono mix,
//! resampling to the show's rate (`rubato`) and writing a 32-bit float mono
//! WAV into the show's media folder.
//!
//! The original is only ever opened for reading. The new file is written as
//! `<name>.wav.partial` (created new, never over an existing file) and
//! renamed to a name that does not exist yet when complete; a failed or
//! cancelled conversion leaves nothing behind. Runs on its own thread,
//! never on the audio thread (NFR-11).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use crossbeam_channel::{unbounded, Receiver, Sender};
use osmt_core::segment::unique_media_name;
use osmt_wav::{Bext, SampleFormat, WavSpec, WavWriter, WriterOptions};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::error::{EngineError, Result};

/// Frames per resampler chunk.
const CHUNK: usize = 4096;
/// How often progress is reported, in source frames.
const PROGRESS_EVERY: u64 = 48_000;

/// What a media file holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaInfo {
    /// Channel count.
    pub channels: usize,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Length in frames, if the file says.
    pub frames: Option<u64>,
}

/// Which audio of a multichannel file to keep (FR-31).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelChoice {
    /// One channel, 0-based.
    Channel(usize),
    /// The average of all channels.
    MonoMix,
}

/// A conversion to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertRequest {
    /// The original file (read only).
    pub source: PathBuf,
    /// The media folder to write into (created if missing).
    pub dir: PathBuf,
    /// Name for the new file, without `.wav` (made unique: `Stem 2`…).
    pub stem: String,
    /// The show's sample rate.
    pub sample_rate: u32,
    /// Channel or mono mix.
    pub channels: ChannelChoice,
}

/// A finished conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// The new WAV.
    pub path: PathBuf,
    /// Its length in frames at the show's rate.
    pub frames: u64,
    /// The source's format.
    pub source: MediaInfo,
}

/// Progress and result of a [`MediaJob`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaEvent {
    /// Source frames decoded so far, of `total` if known.
    Progress {
        /// Frames decoded.
        done: u64,
        /// Frames in the file, if known.
        total: Option<u64>,
    },
    /// The file is ready.
    Done(Converted),
    /// The conversion failed; nothing was left behind.
    Failed(String),
    /// Cancelled; nothing was left behind.
    Cancelled,
}

struct Source {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::audio::AudioDecoder>,
    track_id: u32,
    info: MediaInfo,
}

fn media_err(path: &Path, e: impl std::fmt::Display) -> EngineError {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    EngineError::Media(format!("{name}: {e}"))
}

fn open_source(path: &Path) -> Result<Source> {
    let file = File::open(path).map_err(|e| EngineError::Io(path.to_path_buf(), e))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let reader = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| media_err(path, format!("not a supported audio file ({e})")))?;
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or_else(|| media_err(path, "no audio in the file"))?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| media_err(path, "unknown audio format"))?
        .clone();
    let track_id = track.id;
    let frames = track.num_frames;
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| media_err(path, format!("unsupported codec ({e})")))?;
    let sample_rate = params
        .sample_rate
        .ok_or_else(|| media_err(path, "unknown sample rate"))?;
    let channels = params.channels.as_ref().map_or(0, |c| c.count());
    Ok(Source {
        reader,
        decoder,
        track_id,
        info: MediaInfo {
            channels,
            sample_rate,
            frames,
        },
    })
}

/// Reads a media file's format (channels, rate, length) without decoding it.
pub fn probe(path: &Path) -> Result<MediaInfo> {
    open_source(path).map(|s| s.info)
}

/// Decodes `source` and calls `out` with mono blocks (the chosen channel
/// or the mix). Returns the source format with the real channel count.
fn decode(
    source: &mut Source,
    choice: ChannelChoice,
    cancel: &AtomicBool,
    path: &Path,
    mut out: impl FnMut(&[f32]) -> Result<()>,
) -> Result<()> {
    let mut inter: Vec<f32> = Vec::new();
    let mut mono: Vec<f32> = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(EngineError::MediaCancelled);
        }
        let packet = match source.reader.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(()),
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok(())
            }
            Err(e) => return Err(media_err(path, e)),
        };
        if packet.track_id != source.track_id {
            continue;
        }
        let buf = match source.decoder.decode(&packet) {
            Ok(b) => b,
            // A damaged packet is skipped, as players do.
            Err(SymError::DecodeError(e)) => {
                tracing::warn!("{}: skipped a damaged packet: {e}", path.display());
                continue;
            }
            Err(e) => return Err(media_err(path, e)),
        };
        let ch = buf.spec().channels().count().max(1);
        source.info.channels = ch;
        inter.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut inter[..]);
        mono.clear();
        match choice {
            ChannelChoice::Channel(c) if c < ch => {
                mono.extend(inter.chunks_exact(ch).map(|f| f[c]));
            }
            ChannelChoice::Channel(c) => {
                return Err(media_err(
                    path,
                    format!("has {ch} channels, channel {} was chosen", c + 1),
                ))
            }
            ChannelChoice::MonoMix => {
                let scale = 1.0 / ch as f32;
                mono.extend(
                    inter
                        .chunks_exact(ch)
                        .map(|f| f.iter().sum::<f32>() * scale),
                );
            }
        }
        out(&mono)?;
    }
}

/// Streams mono audio through an FFT resampler (fixed ratio), trimming its
/// start-up delay, so the output has `ceil(input × ratio)` frames lined
/// up with the input.
pub(crate) struct Resample {
    fft: Fft<f32>,
    pending: Vec<f32>,
    out_buf: Vec<f32>,
    to_trim: usize,
    frames_in: u64,
    ratio: f64,
}

impl Resample {
    pub(crate) fn new(from: u32, to: u32) -> Result<Self> {
        let fft = Fft::<f32>::new(from as usize, to as usize, CHUNK, 1, FixedSync::Input)
            .map_err(|e| EngineError::Media(format!("resampler: {e}")))?;
        let to_trim = fft.output_delay();
        let out_buf = vec![0.0; fft.output_frames_max()];
        Ok(Resample {
            fft,
            pending: Vec::with_capacity(CHUNK * 2),
            out_buf,
            to_trim,
            frames_in: 0,
            ratio: f64::from(to) / f64::from(from),
        })
    }

    fn run_chunk(
        &mut self,
        partial: Option<usize>,
        out: &mut impl FnMut(&[f32]) -> Result<()>,
    ) -> Result<usize> {
        let need = self.fft.input_frames_next();
        let input_len = partial.unwrap_or(need);
        if self.pending.len() < need {
            self.pending.resize(need, 0.0);
        }
        let input = InterleavedSlice::new(&self.pending[..need], 1, need)
            .map_err(|e| EngineError::Media(format!("resampler: {e}")))?;
        let frames_out = self.out_buf.len();
        let mut output = InterleavedSlice::new_mut(&mut self.out_buf[..], 1, frames_out)
            .map_err(|e| EngineError::Media(format!("resampler: {e}")))?;
        let indexing = Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: partial,
            active_channels_mask: None,
        };
        let (_, produced) = self
            .fft
            .process_into_buffer(&input, &mut output, Some(&indexing))
            .map_err(|e| EngineError::Media(format!("resampler: {e}")))?;
        self.pending.drain(..input_len.min(self.pending.len()));
        let skip = self.to_trim.min(produced);
        self.to_trim -= skip;
        out(&self.out_buf[skip..produced])?;
        Ok(produced - skip)
    }

    pub(crate) fn push(
        &mut self,
        mono: &[f32],
        out: &mut impl FnMut(&[f32]) -> Result<()>,
    ) -> Result<()> {
        self.frames_in += mono.len() as u64;
        self.pending.extend_from_slice(mono);
        while self.pending.len() >= self.fft.input_frames_next() {
            self.run_chunk(None, out)?;
        }
        Ok(())
    }

    /// Flushes the rest; returns the output length `ceil(input × ratio)`.
    pub(crate) fn finish(
        &mut self,
        written: u64,
        out: &mut impl FnMut(&[f32]) -> Result<()>,
    ) -> Result<u64> {
        let want = (self.frames_in as f64 * self.ratio).ceil() as u64;
        let mut written = written;
        let mut first = true;
        while written < want {
            let partial = if first { self.pending.len() } else { 0 };
            first = false;
            let mut capped = |b: &[f32]| {
                let n = (want - written).min(b.len() as u64) as usize;
                written += n as u64;
                out(&b[..n])
            };
            self.run_chunk(Some(partial), &mut capped)?;
        }
        Ok(want)
    }
}

/// Converts a media file into a 32-bit float mono WAV at the show's rate
/// (FR-31). `progress` gets the source frames decoded so far; `cancel`
/// stops it. Blocking: run it on a background thread ([`MediaJob`]).
pub fn convert(
    req: &ConvertRequest,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<Converted> {
    let mut source = open_source(&req.source)?;
    if let ChannelChoice::Channel(c) = req.channels {
        if source.info.channels > 0 && c >= source.info.channels {
            return Err(media_err(
                &req.source,
                format!(
                    "has {} channels, channel {} was chosen",
                    source.info.channels,
                    c + 1
                ),
            ));
        }
    }
    if req.sample_rate == 0 {
        return Err(EngineError::UnsupportedConfig("sample rate 0".into()));
    }
    std::fs::create_dir_all(&req.dir).map_err(|e| EngineError::Io(req.dir.clone(), e))?;
    let name = unique_media_name(&req.dir, &req.stem)
        .ok_or_else(|| EngineError::Media("no free media file name".into()))?;
    let partial = req.dir.join(format!("{name}.partial"));
    let result = write_partial(req, &mut source, &partial, cancel, &mut progress);
    let frames = match result {
        Ok(f) => f,
        Err(e) => {
            // Our own partial file: never a finished or existing one.
            let _ = std::fs::remove_file(&partial);
            return Err(e);
        }
    };
    // The name our partial file reserved, unless it was taken meanwhile:
    // then pick again, never overwrite.
    let final_name = if req.dir.join(&name).exists() {
        unique_media_name(&req.dir, &req.stem)
            .ok_or_else(|| EngineError::Media("no free media file name".into()))?
    } else {
        name
    };
    let path = req.dir.join(&final_name);
    if let Err(e) = rename_new(&partial, &path) {
        let _ = std::fs::remove_file(&partial);
        return Err(EngineError::Io(path, e));
    }
    Ok(Converted {
        path,
        frames,
        source: source.info,
    })
}

/// Renames without replacing an existing file.
pub(crate) fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    // hard_link fails if `to` exists; then the partial is removed.
    std::fs::hard_link(from, to)
        .and_then(|()| std::fs::remove_file(from))
        .or_else(|e| {
            if to.exists() {
                Err(e)
            } else {
                // File systems without hard links (FAT/exFAT): plain rename,
                // checked just before.
                std::fs::rename(from, to)
            }
        })
}

fn write_partial(
    req: &ConvertRequest,
    source: &mut Source,
    partial: &Path,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(u64, Option<u64>),
) -> Result<u64> {
    let spec = WavSpec {
        sample_rate: req.sample_rate,
        format: SampleFormat::F32,
    };
    let src_name = req
        .source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bext = Bext::new(src_name, 0, SystemTime::now());
    let mut wav = WavWriter::create_new(partial, spec, &bext, WriterOptions::default())?;
    let total = source.info.frames;
    let from = source.info.sample_rate;
    let mut decoded = 0u64;
    let mut reported = 0u64;
    let written = std::cell::Cell::new(0u64);
    let path = req.source.clone();
    let mut write = |b: &[f32]| -> Result<()> {
        written.set(written.get() + b.len() as u64);
        wav.write_samples(b).map_err(EngineError::from)
    };
    if from == req.sample_rate {
        decode(source, req.channels, cancel, &path, |mono| {
            decoded += mono.len() as u64;
            if decoded - reported >= PROGRESS_EVERY {
                reported = decoded;
                progress(decoded, total);
            }
            write(mono)
        })?;
    } else {
        let mut rs = Resample::new(from, req.sample_rate)?;
        decode(source, req.channels, cancel, &path, |mono| {
            decoded += mono.len() as u64;
            if decoded - reported >= PROGRESS_EVERY {
                reported = decoded;
                progress(decoded, total);
            }
            rs.push(mono, &mut write)
        })?;
        let done = written.get();
        rs.finish(done, &mut write)?;
    }
    progress(decoded, total);
    if cancel.load(Ordering::Relaxed) {
        return Err(EngineError::MediaCancelled);
    }
    let frames = wav.samples_written();
    wav.finish()?;
    Ok(frames)
}

/// A conversion on its own thread, with progress events.
pub struct MediaJob {
    cancel: Arc<AtomicBool>,
    events: Receiver<MediaEvent>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for MediaJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaJob").finish_non_exhaustive()
    }
}

impl MediaJob {
    /// Starts converting `req` on a background thread.
    pub fn start(req: ConvertRequest) -> Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = unbounded();
        let c = cancel.clone();
        let thread = std::thread::Builder::new()
            .name("osmt-media".into())
            .spawn(move || run_job(&req, &c, &tx))
            .map_err(|e| EngineError::Backend(format!("media thread: {e}")))?;
        Ok(MediaJob {
            cancel,
            events: rx,
            thread: Some(thread),
        })
    }

    /// Progress and the result.
    pub fn events(&self) -> &Receiver<MediaEvent> {
        &self.events
    }

    /// Stops the conversion; a [`MediaEvent::Cancelled`] follows.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Waits for the result (tests, the command line).
    pub fn wait(mut self, timeout: Duration) -> Option<MediaEvent> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.events.recv_timeout(left) {
                Ok(MediaEvent::Progress { .. }) => {}
                Ok(e) => {
                    if let Some(t) = self.thread.take() {
                        let _ = t.join();
                    }
                    return Some(e);
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for MediaJob {
    fn drop(&mut self) {
        // The thread notices, removes its partial file and ends.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn run_job(req: &ConvertRequest, cancel: &AtomicBool, tx: &Sender<MediaEvent>) {
    let r = convert(req, cancel, |done, total| {
        let _ = tx.send(MediaEvent::Progress { done, total });
    });
    let _ = tx.send(match r {
        Ok(c) => MediaEvent::Done(c),
        Err(EngineError::MediaCancelled) => MediaEvent::Cancelled,
        Err(e) => MediaEvent::Failed(e.to_string()),
    });
}
