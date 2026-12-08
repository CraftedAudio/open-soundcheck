// SPDX-License-Identifier: GPL-3.0-or-later

//! Output streams and the playback callback (FR-08, NFR-01, NFR-07).
//!
//! The disk reader fills a playback ring with one interleaved lane per
//! track. The callback mixes each lane into the track's output channel (the
//! track's current channel number), applies mute/solo gains read from
//! atomics with a one-block ramp, and writes silence on underrun.
//!
//! Seek uses an epoch handshake: the reader bumps `flush_epoch` and stops
//! pushing; the callback empties the ring, then stores `flush_ack`; the
//! reader refills from the new position. A small side ring of [`Segment`]s
//! tells the callback the timeline position of the data, so the playhead
//! is exact even across loop jumps.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
#[cfg(feature = "fake-device")]
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

use crate::device::{Device, DeviceInner};
use crate::error::{EngineError, Result};
use crate::input::InputConfig;
use crate::meters::Meters;
use crate::stereo::{MixTap, PairOut};

/// Output stream settings (same fields as [`InputConfig`]).
pub type OutputConfig = InputConfig;

/// Frames mixed per inner step of the callback.
const MIX_FRAMES: usize = 1024;
/// Capacity of the segment ring.
const SEGMENTS: usize = 256;

/// "Data from ring frame `ring_frame` on is timeline position `pos`".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Segment {
    pub ring_frame: u64,
    pub pos: u64,
}

/// State shared by the control side, the disk reader and the callback.
#[derive(Debug)]
pub(crate) struct PlaybackShared {
    pub playing: AtomicBool,
    /// Target gain per track (f32 bits).
    pub gains: Box<[AtomicU32]>,
    pub flush_epoch: AtomicU64,
    pub flush_ack: AtomicU64,
    /// The reader has pushed everything up to the end of the range.
    pub reader_done: AtomicBool,
    /// The callback played to the end of the range (and stopped).
    pub ended: AtomicBool,
    /// Timeline position of the next frame to be played.
    pub position: AtomicU64,
    /// Sequence number of the latest seek/loop request (control side).
    pub request_seq: AtomicU64,
    /// Request whose refill reached the prefill level (reader side);
    /// `u64::MAX` until the first fill.
    pub buffered_seq: AtomicU64,
    pub underrun_frames: AtomicU64,
    pub underruns: AtomicU64,
    /// Play-track samples limited to full scale (FR-31).
    pub limited: AtomicU64,
    /// Playback level per track lane, after mute/solo (FR-11).
    pub meters: Arc<Meters>,
    pub frames: AtomicU64,
    pub errors: AtomicU64,
    /// The device outputs play (false while the playback goes to the
    /// stereo mix instead, FR-39).
    pub outputs_on: AtomicBool,
}

impl PlaybackShared {
    pub(crate) fn new(tracks: usize) -> Self {
        PlaybackShared {
            playing: AtomicBool::new(false),
            gains: (0..tracks)
                .map(|_| AtomicU32::new(1f32.to_bits()))
                .collect(),
            flush_epoch: AtomicU64::new(0),
            flush_ack: AtomicU64::new(0),
            reader_done: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            position: AtomicU64::new(0),
            request_seq: AtomicU64::new(0),
            buffered_seq: AtomicU64::new(u64::MAX),
            underrun_frames: AtomicU64::new(0),
            limited: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            meters: Arc::new(Meters::new(tracks)),
            frames: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            outputs_on: AtomicBool::new(true),
        }
    }
}

/// Reader side of the playback ring.
pub(crate) struct PlaybackProducer {
    pub audio: rtrb::Producer<f32>,
    pub segments: rtrb::Producer<Segment>,
}

/// Callback side of the playback ring.
pub(crate) struct PlaybackConsumer {
    audio: rtrb::Consumer<f32>,
    segments: rtrb::Consumer<Segment>,
}

/// A ring of `frames` frames of `tracks` interleaved lanes.
pub(crate) fn playback_ring(tracks: usize, frames: usize) -> (PlaybackProducer, PlaybackConsumer) {
    let (ap, ac) = rtrb::RingBuffer::new(tracks.max(1) * frames.max(1));
    let (sp, sc) = rtrb::RingBuffer::new(SEGMENTS);
    (
        PlaybackProducer {
            audio: ap,
            segments: sp,
        },
        PlaybackConsumer {
            audio: ac,
            segments: sc,
        },
    )
}

/// A real-time output renderer: the playback mixer or the play-track
/// mixer. Runs on the audio thread.
pub(crate) trait Render: Send + 'static {
    /// Fills one interleaved output block. Real-time safe.
    fn render_block<T: Copy>(&mut self, out: &mut [T], from_f32: impl Fn(f32) -> T);
    /// Whether a block of `frames` can be rendered without an underrun.
    /// For the fake device's unthrottled mode.
    #[cfg(feature = "fake-device")]
    fn ready(&self, frames: usize) -> bool;
}

impl Render for OutputProcessor {
    fn render_block<T: Copy>(&mut self, out: &mut [T], from_f32: impl Fn(f32) -> T) {
        self.process(out, from_f32);
    }

    #[cfg(feature = "fake-device")]
    fn ready(&self, frames: usize) -> bool {
        OutputProcessor::ready(self, frames)
    }
}

/// The real-time playback mixer.
pub(crate) struct OutputProcessor {
    shared: Arc<PlaybackShared>,
    ring: PlaybackConsumer,
    tracks: usize,
    out_channels: usize,
    /// 0-based output channel per track lane.
    route: Box<[usize]>,
    last_gain: Box<[f32]>,
    mix: Box<[f32]>,
    epoch: u64,
    consumed: u64,
    waiting: bool,
    prefill: usize,
    position: u64,
    /// The tracks into the stereo mix (FR-39).
    tap: Option<MixTap>,
    /// The stereo mix on a pair of these outputs (FR-39).
    pair: Option<PairOut>,
    /// Gain of the device outputs at the end of the last block.
    last_out: f32,
    /// The last block played anything.
    audible: bool,
}

impl OutputProcessor {
    pub(crate) fn new(
        shared: Arc<PlaybackShared>,
        ring: PlaybackConsumer,
        out_channels: usize,
        route: Vec<usize>,
        prefill: usize,
        tap: Option<MixTap>,
        pair: Option<PairOut>,
    ) -> Self {
        let tracks = route.len().max(1);
        let out_channels = out_channels.max(1);
        let last_gain = (0..tracks)
            .map(|t| {
                shared
                    .gains
                    .get(t)
                    .map_or(1.0, |g| f32::from_bits(g.load(Ordering::Relaxed)))
            })
            .collect();
        OutputProcessor {
            shared,
            ring,
            tracks,
            out_channels,
            route: route.into_boxed_slice(),
            last_gain,
            mix: vec![0.0; MIX_FRAMES * out_channels].into_boxed_slice(),
            epoch: 0,
            consumed: 0,
            waiting: true,
            prefill,
            position: 0,
            tap,
            pair,
            last_out: 1.0,
            audible: false,
        }
    }

    /// Whether a block of `frames` can be played without an underrun (or
    /// nothing is pending). For the fake device's unthrottled mode.
    #[cfg(feature = "fake-device")]
    pub(crate) fn ready(&self, frames: usize) -> bool {
        !self.shared.playing.load(Ordering::Relaxed)
            || self.ring.audio.slots() / self.tracks >= frames
            || self.shared.reader_done.load(Ordering::Acquire)
            || self.shared.flush_epoch.load(Ordering::Acquire) != self.epoch
    }

    /// Fills one interleaved output block. Real-time safe.
    #[inline]
    pub(crate) fn process<T: Copy>(&mut self, out: &mut [T], from_f32: impl Fn(f32) -> T) {
        assert_no_alloc::assert_no_alloc(|| self.process_block(out, &from_f32));
    }

    fn process_block<T: Copy>(&mut self, out: &mut [T], from_f32: &impl Fn(f32) -> T) {
        let oc = self.out_channels;
        let frames = out.len() / oc;
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(MIX_FRAMES);
            self.render(n);
            for (o, &m) in out[done * oc..(done + n) * oc]
                .iter_mut()
                .zip(self.mix.iter())
            {
                *o = from_f32(m);
            }
            done += n;
        }
        for o in &mut out[frames * oc..] {
            *o = from_f32(0.0);
        }
        self.shared
            .frames
            .fetch_add(frames as u64, Ordering::Relaxed);
    }

    /// Mixes `n` frames (n ≤ MIX_FRAMES) into `self.mix`; the tracks also
    /// go to the stereo mix (FR-39), whose switch silences the device
    /// outputs (ramped) while the stereo mix plays the playback.
    fn render(&mut self, n: usize) {
        let tap_on = self.tap.as_mut().is_some_and(|t| t.begin(n));
        let audible = self.render_tracks(n, tap_on);
        if let Some(t) = &mut self.tap {
            t.end();
        }
        let oc = self.out_channels;
        let target = if self.shared.outputs_on.load(Ordering::Relaxed) {
            1.0
        } else {
            0.0
        };
        if !self.audible {
            // Silent before this block: no ramp needed.
            self.last_out = target;
        }
        self.audible = audible;
        if target != 1.0 || self.last_out != 1.0 {
            let from = self.last_out;
            let step = (target - from) / n as f32;
            for (f, frame) in self.mix[..n * oc].chunks_exact_mut(oc).enumerate() {
                let g = from + step * (f + 1) as f32;
                for v in frame {
                    *v *= g;
                }
            }
            self.last_out = target;
        }
        if let Some(p) = &mut self.pair {
            p.write(&mut self.mix, oc, n);
        }
    }

    /// Mixes the tracks; returns whether any frame played.
    fn render_tracks(&mut self, n: usize, tap_on: bool) -> bool {
        let oc = self.out_channels;
        let tracks = self.tracks;
        self.mix[..n * oc].fill(0.0);
        let mut tap = self.tap.as_mut().filter(|_| tap_on);

        let epoch = self.shared.flush_epoch.load(Ordering::Acquire);
        if epoch != self.epoch {
            let k = self.ring.audio.slots();
            if let Ok(c) = self.ring.audio.read_chunk(k) {
                c.commit_all();
            }
            while self.ring.segments.pop().is_ok() {}
            self.epoch = epoch;
            self.consumed = 0;
            self.waiting = true;
            self.shared.flush_ack.store(epoch, Ordering::Release);
            return false;
        }
        if !self.shared.playing.load(Ordering::Acquire) {
            return false;
        }
        if self.waiting {
            let have = self.ring.audio.slots() / tracks;
            if have >= self.prefill || self.shared.reader_done.load(Ordering::Acquire) {
                self.waiting = false;
            } else {
                return false;
            }
        }

        let mut i = 0;
        while i < n {
            while let Ok(seg) = self.ring.segments.peek() {
                if seg.ring_frame <= self.consumed {
                    self.position = seg.pos;
                    let _ = self.ring.segments.pop();
                } else {
                    break;
                }
            }
            let avail = self.ring.audio.slots() / tracks;
            if avail == 0 {
                break;
            }
            let until_seg = self
                .ring
                .segments
                .peek()
                .map_or(usize::MAX, |s| (s.ring_frame - self.consumed) as usize);
            // Section mixes switch at an exact position (FR-40).
            let until_gain = tap
                .as_deref()
                .map_or(usize::MAX, |t| t.piece_len(self.position));
            let k = (n - i).min(avail).min(until_seg).min(until_gain);
            let Ok(chunk) = self.ring.audio.read_chunk(k * tracks) else {
                break;
            };
            if let Some(tp) = tap.as_mut() {
                tp.set_piece(i, k, self.position);
            }
            let (a, b) = chunk.as_slices();
            for t in 0..tracks {
                let target = f32::from_bits(self.shared.gains[t].load(Ordering::Relaxed));
                let start = self.last_gain[t];
                let step = (target - start) / n as f32;
                let ch = self.route[t];
                let mut peak = 0.0f32;
                for f in 0..k {
                    let idx = f * tracks + t;
                    let s = if idx < a.len() {
                        a[idx]
                    } else {
                        b[idx - a.len()]
                    };
                    let g = start + step * (i + f + 1) as f32;
                    let v = s * g;
                    peak = peak.max(v.abs());
                    self.mix[(i + f) * oc + ch] += v;
                    if let Some(tp) = tap.as_mut() {
                        // Before the send level and mute (FR-39).
                        tp.add(t, i + f, s);
                    }
                }
                self.shared.meters.record(t, peak);
            }
            chunk.commit_all();
            self.consumed += k as u64;
            self.position += k as u64;
            i += k;
        }
        for t in 0..tracks {
            self.last_gain[t] = f32::from_bits(self.shared.gains[t].load(Ordering::Relaxed));
        }
        self.shared.position.store(self.position, Ordering::Release);
        if i < n {
            let done =
                self.shared.reader_done.load(Ordering::Acquire) && self.ring.audio.is_empty();
            if done {
                self.shared.playing.store(false, Ordering::Release);
                self.shared.ended.store(true, Ordering::Release);
            } else {
                self.shared
                    .underrun_frames
                    .fetch_add((n - i) as u64, Ordering::Relaxed);
                self.shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        i > 0
    }
}

/// A running output stream; stops when dropped.
pub(crate) struct OutputStream {
    pub channels: u16,
    pub sample_rate: u32,
    pub sample_format: String,
    kind: OutKind,
}

/// Held to keep the stream running; never read.
#[allow(dead_code)]
enum OutKind {
    Cpal(cpal::Stream),
    #[cfg(feature = "fake-device")]
    FakeThread(FakeOutThread),
    /// Renders one block of the given length (frames × channels).
    #[cfg(feature = "fake-device")]
    FakeManual(ManualRender, usize),
}

/// A manually stepped fake output's renderer.
#[cfg(feature = "fake-device")]
type ManualRender = Box<dyn FnMut(&mut [f32]) + Send>;

impl OutputStream {
    /// Renders `frames` frames (one callback of that size) on a manually
    /// stepped fake device and returns the interleaved output.
    pub(crate) fn step_frames(&mut self, frames: usize) -> Result<Vec<f32>> {
        match &mut self.kind {
            #[cfg(feature = "fake-device")]
            OutKind::FakeManual(render, _) => {
                let mut out = vec![0.0f32; frames * usize::from(self.channels)];
                render(&mut out);
                Ok(out)
            }
            _ => {
                let _ = frames;
                Err(EngineError::NotSteppable)
            }
        }
    }

    /// Renders `blocks` blocks on a manually stepped fake device and returns
    /// the interleaved output.
    pub(crate) fn step(&mut self, blocks: usize) -> Result<Vec<f32>> {
        match &mut self.kind {
            #[cfg(feature = "fake-device")]
            OutKind::FakeManual(render, block) => {
                let ch = usize::from(self.channels);
                let mut out = vec![0.0f32; blocks * *block * ch];
                for b in out.chunks_mut(*block * ch) {
                    render(b);
                }
                Ok(out)
            }
            _ => {
                let _ = blocks;
                Err(EngineError::NotSteppable)
            }
        }
    }
}

/// Output channel count of a device and the sample rate a stream would use.
pub(crate) fn output_format(device: &Device, config: &OutputConfig) -> Result<(u16, u32)> {
    match &device.inner {
        DeviceInner::Cpal(dev) => {
            let channels = dev
                .supported_output_configs()?
                .map(|r| r.channels())
                .max()
                .ok_or_else(|| EngineError::UnsupportedConfig("device has no outputs".into()))?;
            let rate = match config.sample_rate {
                Some(r) => r,
                None => dev.default_output_config()?.sample_rate(),
            };
            Ok((channels, rate))
        }
        #[cfg(feature = "fake-device")]
        DeviceInner::Fake(f) => Ok((f.channels, config.sample_rate.unwrap_or(f.sample_rate))),
    }
}

const PREFERRED_FORMATS: [cpal::SampleFormat; 5] = [
    cpal::SampleFormat::F32,
    cpal::SampleFormat::I32,
    cpal::SampleFormat::I24,
    cpal::SampleFormat::I16,
    cpal::SampleFormat::F64,
];

/// Opens and starts an output stream on all of `device`'s output channels.
/// `on_error` counts backend errors (it may run on the audio thread).
pub(crate) fn open_output<P: Render>(
    device: &Device,
    config: &OutputConfig,
    processor: P,
    on_error: impl Fn() + Send + 'static,
) -> Result<OutputStream> {
    let (channels, rate) = output_format(device, config)?;
    match &device.inner {
        DeviceInner::Cpal(dev) => {
            let ranges: Vec<_> = dev.supported_output_configs()?.collect();
            let range = PREFERRED_FORMATS
                .iter()
                .find_map(|fmt| {
                    ranges.iter().find(|r| {
                        r.channels() == channels
                            && r.sample_format() == *fmt
                            && r.contains_rate(rate)
                    })
                })
                .ok_or_else(|| {
                    EngineError::UnsupportedConfig(format!(
                        "no supported output format at {rate} Hz with {channels} channels"
                    ))
                })?;
            let buffer_size = match config.buffer_frames {
                None => cpal::BufferSize::Default,
                Some(n) => {
                    if let cpal::SupportedBufferSize::Range { min, max } = range.buffer_size() {
                        if !(*min..=*max).contains(&n) {
                            return Err(EngineError::UnsupportedConfig(format!(
                                "buffer size {n} outside the device range {min}..={max}"
                            )));
                        }
                    }
                    cpal::BufferSize::Fixed(n)
                }
            };
            let sc = cpal::StreamConfig {
                channels,
                sample_rate: rate,
                buffer_size,
            };
            let format = range.sample_format();
            let stream = match format {
                cpal::SampleFormat::F32 => build::<f32, _, _>(dev, sc, processor, on_error),
                cpal::SampleFormat::F64 => build::<f64, _, _>(dev, sc, processor, on_error),
                cpal::SampleFormat::I16 => build::<i16, _, _>(dev, sc, processor, on_error),
                cpal::SampleFormat::I24 => build::<cpal::I24, _, _>(dev, sc, processor, on_error),
                cpal::SampleFormat::I32 => build::<i32, _, _>(dev, sc, processor, on_error),
                other => Err(EngineError::UnsupportedConfig(format!(
                    "sample format {other}"
                ))),
            }?;
            stream.play()?;
            Ok(OutputStream {
                channels,
                sample_rate: rate,
                sample_format: format.to_string(),
                kind: OutKind::Cpal(stream),
            })
        }
        #[cfg(feature = "fake-device")]
        DeviceInner::Fake(f) => {
            let block = config.buffer_frames.unwrap_or(f.buffer_frames).max(1) as usize;
            let kind = if f.speed == crate::fake::FakeSpeed::Manual {
                let _ = on_error;
                let mut processor = processor;
                OutKind::FakeManual(Box::new(move |b| processor.render_block(b, |x| x)), block)
            } else {
                OutKind::FakeThread(
                    FakeOutThread::spawn(f.speed, rate, usize::from(channels), block, processor)
                        .map_err(|e| EngineError::Backend(format!("fake device thread: {e}")))?,
                )
            };
            Ok(OutputStream {
                channels,
                sample_rate: rate,
                sample_format: "f32".into(),
                kind,
            })
        }
    }
}

fn build<T, P, E>(
    dev: &cpal::Device,
    config: cpal::StreamConfig,
    mut processor: P,
    on_error: E,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
    P: Render,
    E: Fn() + Send + 'static,
{
    let _host = crate::device::host_lock();
    Ok(dev.build_output_stream::<T, _, _>(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            processor.render_block(data, T::from_sample);
        },
        // May run on the audio thread: count only.
        move |_err| on_error(),
        None,
    )?)
}

/// A fake output device running on its own thread. Stops on drop.
#[cfg(feature = "fake-device")]
pub(crate) struct FakeOutThread {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(feature = "fake-device")]
impl FakeOutThread {
    fn spawn<P: Render>(
        speed: crate::fake::FakeSpeed,
        rate: u32,
        channels: usize,
        block: usize,
        mut processor: P,
    ) -> std::io::Result<Self> {
        use crate::fake::FakeSpeed;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let factor = match speed {
            FakeSpeed::RealTime => Some(1.0),
            FakeSpeed::Factor(f) if f > 0.0 => Some(f),
            _ => None,
        };
        let handle = std::thread::Builder::new()
            .name("osmt-fake-output".into())
            .spawn(move || {
                let mut buf = vec![0.0f32; block * channels];
                let start = Instant::now();
                let mut frames = 0u64;
                while !thread_stop.load(Ordering::Relaxed) {
                    if factor.is_none() && !processor.ready(block) {
                        std::thread::sleep(Duration::from_micros(200));
                        continue;
                    }
                    processor.render_block(&mut buf, |x| x);
                    frames += block as u64;
                    match factor {
                        Some(f) => {
                            let due =
                                Duration::from_secs_f64(frames as f64 / (f64::from(rate) * f));
                            if let Some(wait) = due.checked_sub(start.elapsed()) {
                                std::thread::sleep(wait);
                            }
                        }
                        None => std::thread::yield_now(),
                    }
                }
            })?;
        Ok(FakeOutThread {
            stop,
            handle: Some(handle),
        })
    }
}

#[cfg(feature = "fake-device")]
impl Drop for FakeOutThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(
        tracks: usize,
        out: usize,
        route: Vec<usize>,
    ) -> (PlaybackProducer, OutputProcessor, Arc<PlaybackShared>) {
        let shared = Arc::new(PlaybackShared::new(tracks));
        let (p, c) = playback_ring(tracks, 1024);
        let proc = OutputProcessor::new(shared.clone(), c, out, route, 0, None, None);
        (p, proc, shared)
    }

    fn push(p: &mut PlaybackProducer, data: &[f32]) {
        p.audio
            .write_chunk_uninit(data.len())
            .unwrap()
            .fill_from_iter(data.iter().copied());
    }

    #[test]
    fn routes_sums_and_silence_when_stopped() {
        // 3 tracks: t0 → out 2, t1 → out 0, t2 → out 0 (shared channel: summed).
        let (mut p, mut proc, shared) = setup(3, 3, vec![2, 0, 0]);
        p.segments
            .push(Segment {
                ring_frame: 0,
                pos: 100,
            })
            .unwrap();
        push(&mut p, &[0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
        let mut out = [9.0f32; 6];
        proc.process(&mut out, |x| x);
        assert_eq!(out, [0.0; 6], "not playing: silence, nothing consumed");
        shared.playing.store(true, Ordering::Relaxed);
        shared.reader_done.store(true, Ordering::Relaxed);
        proc.process(&mut out, |x| x);
        let r = |x: f32| (x * 1e6).round() / 1e6;
        assert_eq!(out.map(r), [0.5, 0.0, 0.1, 1.1, 0.0, 0.4].map(r));
        assert_eq!(shared.position.load(Ordering::Relaxed), 102);
        // Ring empty and reader done: the end is reached, not an underrun.
        proc.process(&mut out, |x| x);
        assert!(shared.ended.load(Ordering::Relaxed));
        assert!(!shared.playing.load(Ordering::Relaxed));
        assert_eq!(shared.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn underrun_is_counted_and_gain_ramps() {
        let (mut p, mut proc, shared) = setup(1, 1, vec![0]);
        shared.playing.store(true, Ordering::Relaxed);
        push(&mut p, &[1.0; 4]);
        shared.gains[0].store(0f32.to_bits(), Ordering::Relaxed);
        let mut out = [0.0f32; 8];
        proc.process(&mut out, |x| x);
        // Ramp from 1 to 0 over the 8-frame block; then 4 frames of underrun.
        assert_eq!(&out[..4], &[0.875, 0.75, 0.625, 0.5]);
        assert_eq!(&out[4..], &[0.0; 4]);
        assert_eq!(shared.underrun_frames.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn flush_empties_the_ring_and_acks() {
        let (mut p, mut proc, shared) = setup(1, 1, vec![0]);
        shared.playing.store(true, Ordering::Relaxed);
        push(&mut p, &[0.5; 8]);
        shared.flush_epoch.store(1, Ordering::Relaxed);
        let mut out = [0.0f32; 4];
        proc.process(&mut out, |x| x);
        assert_eq!(shared.flush_ack.load(Ordering::Relaxed), 1);
        assert!(p.audio.slots() == 1024, "ring emptied");
        assert_eq!(out, [0.0; 4]);
    }
}
