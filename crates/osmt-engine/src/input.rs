// SPDX-License-Identifier: GPL-3.0-or-later

//! Input streams: the audio callback and its real-time-safe processing.
//!
//! The callback (NFR-01) only reads the device's block, updates per-channel
//! peak atomics and counters. It never allocates, locks, logs or does I/O;
//! in debug builds and tests it runs inside `assert_no_alloc`, so a binary
//! that installs `assert_no_alloc::AllocDisabler` aborts on any allocation.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

use crate::capture::{capture_ring, CaptureConsumer, CaptureProducer, Pushed};
use crate::device::{Device, DeviceInner};
use crate::error::{EngineError, Result};
use crate::meters::Meters;
use crate::mix_source::{MixTap, TAP_FRAMES};
use crate::slot_mixer::{TapGains, WantedStrip};
use crate::stereo::MixBus;

/// Requested input settings. `None` uses the device default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputConfig {
    /// Sample rate in Hz (FR-02: 44.1, 48 or 96 kHz).
    pub sample_rate: Option<u32>,
    /// Buffer size in frames. `None` keeps the driver's own setting, which is
    /// what ASIO drivers expect (FR-01).
    pub buffer_frames: Option<u32>,
}

/// Counters written by the audio callback.
#[derive(Debug, Default)]
pub struct StreamStats {
    frames: AtomicU64,
    callbacks: AtomicU64,
    errors: AtomicU64,
    dropped_frames: AtomicU64,
    dropouts: AtomicU64,
}

impl StreamStats {
    /// Frames processed so far.
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Acquire)
    }

    /// Callbacks so far.
    pub fn callbacks(&self) -> u64 {
        self.callbacks.load(Ordering::Relaxed)
    }

    /// Stream errors reported by the backend so far.
    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    /// Frames lost because the capture ring was full (NFR-03). Must stay 0.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames.load(Ordering::Relaxed)
    }

    /// Number of dropout events (blocks that did not fit the capture ring).
    pub fn dropouts(&self) -> u64 {
        self.dropouts.load(Ordering::Relaxed)
    }
}

/// Real-time input processing shared by cpal streams and the fake device.
#[derive(Debug)]
pub(crate) struct InputProcessor {
    meters: Arc<Meters>,
    stats: Arc<StreamStats>,
    channels: usize,
    block_peaks: Box<[f32]>,
    capture: Option<CaptureProducer>,
    device_frame: u64,
    /// Live inputs into the stereo mix (FR-39), by input channel.
    tap: Option<MixTap>,
}

impl std::fmt::Debug for MixTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MixTap")
    }
}

impl std::fmt::Debug for CaptureProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CaptureProducer")
    }
}

impl InputProcessor {
    pub(crate) fn new(
        channels: usize,
        meters: Arc<Meters>,
        stats: Arc<StreamStats>,
        capture: Option<CaptureProducer>,
        tap: Option<MixTap>,
    ) -> Self {
        InputProcessor {
            meters,
            stats,
            channels: channels.max(1),
            block_peaks: vec![0.0; channels.max(1)].into_boxed_slice(),
            capture,
            device_frame: 0,
            tap,
        }
    }

    /// Whether a block of `frames` frames fits the capture ring now (always
    /// true without capture). Used by the fake device's unthrottled mode.
    #[cfg(feature = "fake-device")]
    pub(crate) fn can_accept(&self, frames: usize) -> bool {
        self.capture.as_ref().is_none_or(|c| c.can_accept(frames))
    }

    /// Processes one interleaved block. Real-time safe.
    #[inline]
    pub(crate) fn process<T: Copy>(&mut self, data: &[T], to_f32: impl Fn(T) -> f32) {
        assert_no_alloc::assert_no_alloc(|| self.process_block(data, &to_f32));
    }

    fn process_block<T: Copy>(&mut self, data: &[T], to_f32: &impl Fn(T) -> f32) {
        self.block_peaks.fill(0.0);
        let mut frames = 0u64;
        for frame in data.chunks_exact(self.channels) {
            for (p, &s) in self.block_peaks.iter_mut().zip(frame) {
                let a = to_f32(s).abs();
                if a > *p {
                    *p = a;
                }
            }
            frames += 1;
        }
        for (ch, &p) in self.block_peaks.iter().enumerate() {
            self.meters.record(ch, p);
        }
        if let Some(tap) = &mut self.tap {
            tap_inputs(tap, data, self.channels, frames as usize, to_f32);
        }
        if let Some(capture) = &mut self.capture {
            let pushed = capture.push(data, frames as usize, self.device_frame, to_f32);
            if pushed == Pushed::Dropped {
                self.stats
                    .dropped_frames
                    .fetch_add(frames, Ordering::Relaxed);
                self.stats.dropouts.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.device_frame += frames;
        // Published last: once a reader sees `frames` = F, every frame before F
        // is in the capture ring or recorded as dropped.
        self.stats.frames.fetch_add(frames, Ordering::Release);
        self.stats.callbacks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Copies the live inputs for the stereo mix (FR-39), in steps of at most
/// [`TAP_FRAMES`].
#[inline]
fn tap_inputs<T: Copy>(
    tap: &mut MixTap,
    data: &[T],
    channels: usize,
    frames: usize,
    to_f32: &impl Fn(T) -> f32,
) {
    let mut f0 = 0;
    while f0 < frames {
        let n = (frames - f0).min(TAP_FRAMES);
        if !tap.begin(n) {
            return;
        }
        let from = &data[f0 * channels..(f0 + n) * channels];
        for (d, &s) in tap.samples().iter_mut().zip(from) {
            *d = to_f32(s);
        }
        tap.end();
        f0 += n;
    }
}

/// The running stream. The handles are never read: holding them keeps the
/// stream running, and dropping them stops it.
#[allow(dead_code)]
enum StreamKind {
    Cpal(cpal::Stream),
    #[cfg(feature = "fake-device")]
    FakeThread(crate::fake::FakeThread),
    #[cfg(feature = "fake-device")]
    FakeManual(Box<(crate::fake::FakeSource, InputProcessor)>),
}

/// A running input stream on all of a device's input channels.
/// Stops when dropped.
pub struct InputStream {
    meters: Arc<Meters>,
    stats: Arc<StreamStats>,
    channels: u16,
    sample_rate: u32,
    buffer_frames: Option<u32>,
    sample_format: String,
    errors_logged: u64,
    kind: StreamKind,
    /// The live inputs' gains into the stereo mix, by channel (FR-39).
    mix_gains: Option<Arc<TapGains>>,
}

impl std::fmt::Debug for InputStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputStream")
            .field("channels", &self.channels)
            .field("sample_rate", &self.sample_rate)
            .field("buffer_frames", &self.buffer_frames)
            .field("sample_format", &self.sample_format)
            .finish_non_exhaustive()
    }
}

impl InputStream {
    /// Per-channel meters (index 0 = channel 1).
    pub fn meters(&self) -> &Arc<Meters> {
        &self.meters
    }

    /// Callback counters.
    pub fn stats(&self) -> &Arc<StreamStats> {
        &self.stats
    }

    /// Sets the live inputs' gains into the stereo mix (FR-39): `gains[i]`
    /// is input channel i + 1's left and right gain; channels not listed
    /// get none. Nothing happens without a mix bus.
    pub fn set_mix_gains(&self, gains: &[(f32, f32)]) {
        if let Some(g) = &self.mix_gains {
            for slot in 0..g.len() {
                let (l, r) = gains.get(slot).copied().unwrap_or((0.0, 0.0));
                g.set(slot, l, r);
            }
        }
    }

    /// Sets the channel strips on the live inputs (FR-48): tracks with a
    /// strip have gains of their own, left out of
    /// [`set_mix_gains`](Self::set_mix_gains).
    pub(crate) fn set_mix_strips(&self, strips: &[WantedStrip]) {
        if let Some(g) = &self.mix_gains {
            g.set_strips(strips);
        }
    }

    /// The live inputs' gains and strips.
    pub(crate) fn mix_gains(&self) -> Option<&TapGains> {
        self.mix_gains.as_deref()
    }

    /// Number of input channels.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Buffer size in frames if fixed, `None` if the driver decides.
    pub fn buffer_frames(&self) -> Option<u32> {
        self.buffer_frames
    }

    /// The device's native sample format, e.g. "f32" or "i32".
    pub fn sample_format(&self) -> &str {
        &self.sample_format
    }

    /// Logs stream errors reported since the last call (from this non-real-time
    /// thread) and returns the total count.
    pub fn poll_errors(&mut self) -> u64 {
        let total = self.stats.errors();
        if total > self.errors_logged {
            tracing::warn!(
                new = total - self.errors_logged,
                total,
                "audio input stream reported errors"
            );
            self.errors_logged = total;
        }
        total
    }

    /// Test hook: counts one stream error, as a backend reports when a driver
    /// resets (fake device only).
    #[cfg(feature = "fake-device")]
    pub fn simulate_stream_error(&self) {
        self.stats.errors.fetch_add(1, Ordering::Relaxed);
    }

    /// Produces `blocks` blocks on a fake device opened with
    /// [`FakeSpeed::Manual`](crate::FakeSpeed::Manual).
    pub fn step(&mut self, blocks: usize) -> Result<()> {
        match &mut self.kind {
            #[cfg(feature = "fake-device")]
            StreamKind::FakeManual(state) => {
                let (source, processor) = &mut **state;
                for _ in 0..blocks {
                    processor.process(source.next_block(), |s| s);
                }
                Ok(())
            }
            _ => {
                let _ = blocks;
                Err(EngineError::NotSteppable)
            }
        }
    }
}

/// Input sample formats we accept, in order of preference.
const PREFERRED_FORMATS: [cpal::SampleFormat; 5] = [
    cpal::SampleFormat::F32,
    cpal::SampleFormat::I32,
    cpal::SampleFormat::I24,
    cpal::SampleFormat::I16,
    cpal::SampleFormat::F64,
];

/// Opens and starts an input stream on all of `device`'s input channels
/// (meters only, no capture ring).
pub fn open_input(device: &Device, config: &InputConfig) -> Result<InputStream> {
    open_stream(device, config, None, None).map(|(s, _)| s)
}

/// Opens an input stream that also feeds a capture ring of `ring_seconds`.
pub(crate) fn open_capture(
    device: &Device,
    config: &InputConfig,
    ring_seconds: f64,
    bus: Option<&MixBus>,
) -> Result<(InputStream, CaptureConsumer)> {
    let (s, c) = open_stream(device, config, Some(ring_seconds), bus)?;
    let c = c.ok_or_else(|| EngineError::Backend("capture ring missing".into()))?;
    Ok((s, c))
}

fn open_stream(
    device: &Device,
    config: &InputConfig,
    ring_seconds: Option<f64>,
    bus: Option<&MixBus>,
) -> Result<(InputStream, Option<CaptureConsumer>)> {
    match &device.inner {
        DeviceInner::Cpal(dev) => open_cpal(dev, config, ring_seconds, bus),
        #[cfg(feature = "fake-device")]
        DeviceInner::Fake(fake) => open_fake(fake, config, ring_seconds, bus),
    }
}

/// The processor's shared state and optional capture ring for a new stream.
type ProcessorParts = (
    InputProcessor,
    Arc<Meters>,
    Arc<StreamStats>,
    Option<CaptureConsumer>,
    Option<Arc<TapGains>>,
);

/// Builds the processor (and capture ring, if wanted) for a stream.
fn make_processor(
    channels: usize,
    sample_rate: u32,
    ring_seconds: Option<f64>,
    bus: Option<&MixBus>,
) -> ProcessorParts {
    let meters = Arc::new(Meters::new(channels));
    let stats = Arc::new(StreamStats::default());
    let (producer, consumer) = match ring_seconds {
        Some(secs) => {
            let frames = (f64::from(sample_rate) * secs).ceil().max(1.0) as usize;
            let (p, c) = capture_ring(channels, frames);
            (Some(p), Some(c))
        }
        None => (None, None),
    };
    let tap = bus.map(|b| b.tap(channels, sample_rate));
    let gains = tap.as_ref().map(MixTap::gains);
    let processor = InputProcessor::new(channels, meters.clone(), stats.clone(), producer, tap);
    (processor, meters, stats, consumer, gains)
}

fn open_cpal(
    dev: &cpal::Device,
    config: &InputConfig,
    ring_seconds: Option<f64>,
    bus: Option<&MixBus>,
) -> Result<(InputStream, Option<CaptureConsumer>)> {
    let ranges: Vec<cpal::SupportedStreamConfigRange> = dev.supported_input_configs()?.collect();
    let channels = ranges
        .iter()
        .map(|r| r.channels())
        .max()
        .ok_or_else(|| EngineError::UnsupportedConfig("device has no inputs".into()))?;
    let rate = match config.sample_rate {
        Some(r) => r,
        None => dev.default_input_config()?.sample_rate(),
    };
    let range = PREFERRED_FORMATS
        .iter()
        .find_map(|fmt| {
            ranges.iter().find(|r| {
                r.channels() == channels && r.sample_format() == *fmt && r.contains_rate(rate)
            })
        })
        .ok_or_else(|| {
            EngineError::UnsupportedConfig(format!(
                "no supported sample format at {rate} Hz with {channels} channels"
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
    let stream_config = cpal::StreamConfig {
        channels,
        sample_rate: rate,
        buffer_size,
    };
    let (processor, meters, stats, consumer, mix_gains) =
        make_processor(usize::from(channels), rate, ring_seconds, bus);
    let format = range.sample_format();
    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32>(dev, stream_config, processor, &stats),
        cpal::SampleFormat::F64 => build::<f64>(dev, stream_config, processor, &stats),
        cpal::SampleFormat::I16 => build::<i16>(dev, stream_config, processor, &stats),
        cpal::SampleFormat::I24 => build::<cpal::I24>(dev, stream_config, processor, &stats),
        cpal::SampleFormat::I32 => build::<i32>(dev, stream_config, processor, &stats),
        other => Err(EngineError::UnsupportedConfig(format!(
            "sample format {other}"
        ))),
    }?;
    stream.play()?;
    Ok((
        InputStream {
            meters,
            stats,
            channels,
            sample_rate: rate,
            buffer_frames: config.buffer_frames,
            sample_format: format.to_string(),
            errors_logged: 0,
            kind: StreamKind::Cpal(stream),
            mix_gains,
        },
        consumer,
    ))
}

fn build<T>(
    dev: &cpal::Device,
    config: cpal::StreamConfig,
    mut processor: InputProcessor,
    stats: &Arc<StreamStats>,
) -> Result<cpal::Stream>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let err_stats = stats.clone();
    let _host = crate::device::host_lock();
    Ok(dev.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            processor.process(data, |s| s.to_sample::<f32>());
        },
        // May run on the audio thread: count only, logged by poll_errors().
        move |_err| {
            err_stats.errors.fetch_add(1, Ordering::Relaxed);
        },
        None,
    )?)
}

#[cfg(feature = "fake-device")]
fn open_fake(
    fake: &crate::fake::FakeConfig,
    config: &InputConfig,
    ring_seconds: Option<f64>,
    bus: Option<&MixBus>,
) -> Result<(InputStream, Option<CaptureConsumer>)> {
    use crate::fake::{FakeSource, FakeSpeed, FakeThread};
    let mut cfg = fake.clone();
    if let Some(r) = config.sample_rate {
        cfg.sample_rate = r;
    }
    if let Some(n) = config.buffer_frames {
        cfg.buffer_frames = n;
    }
    if cfg.sample_rate == 0 || cfg.buffer_frames == 0 || cfg.channels == 0 {
        return Err(EngineError::UnsupportedConfig(
            "fake device needs channels, sample rate and buffer size > 0".into(),
        ));
    }
    let channels = usize::from(cfg.channels);
    let (processor, meters, stats, consumer, mix_gains) =
        make_processor(channels, cfg.sample_rate, ring_seconds, bus);
    let kind = if cfg.speed == FakeSpeed::Manual {
        StreamKind::FakeManual(Box::new((FakeSource::new(&cfg), processor)))
    } else {
        StreamKind::FakeThread(
            FakeThread::spawn(&cfg, processor)
                .map_err(|e| EngineError::Backend(format!("fake device thread: {e}")))?,
        )
    };
    Ok((
        InputStream {
            meters,
            stats,
            channels: cfg.channels,
            sample_rate: cfg.sample_rate,
            buffer_frames: Some(cfg.buffer_frames),
            sample_format: "f32".into(),
            errors_logged: 0,
            kind,
            mix_gains,
        },
        consumer,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpal::Sample;

    fn processor(ch: usize) -> (InputProcessor, Arc<Meters>, Arc<StreamStats>) {
        let m = Arc::new(Meters::new(ch));
        let s = Arc::new(StreamStats::default());
        (
            InputProcessor::new(ch, m.clone(), s.clone(), None, None),
            m,
            s,
        )
    }

    #[test]
    fn integer_formats_convert_and_clip() {
        let (mut p, m, s) = processor(2);
        // ch1 at half scale, ch2 at full-scale negative (clips).
        p.process(&[16_384i16, -32_768, -16_384, 0], |x| x.to_sample::<f32>());
        assert_eq!(m.take_peak(0), 0.5);
        assert_eq!(m.take_peak(1), 1.0);
        assert!(!m.clipped(0));
        assert!(m.clipped(1));
        assert_eq!((s.frames(), s.callbacks()), (2, 1));

        let (mut p, m, _) = processor(1);
        p.process(&[i32::MAX, 0], |x| x.to_sample::<f32>());
        assert!(m.clipped(0), "largest positive i32 counts as a clip");
    }

    #[test]
    fn partial_trailing_frame_is_ignored() {
        let (mut p, m, s) = processor(3);
        p.process(&[0.1f32, 0.2, 0.3, 0.9], |x| x);
        assert_eq!(s.frames(), 1);
        assert_eq!(m.take_peak(0), 0.1);
    }
}
