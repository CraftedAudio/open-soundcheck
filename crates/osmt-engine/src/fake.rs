// SPDX-License-Identifier: GPL-3.0-or-later

//! Fake audio device for tests and demos (`fake-device` feature).
//!
//! Generates deterministic multichannel signals and feeds them through the
//! same input processing as a real device, either on its own thread (real
//! time, a speed factor, or as fast as possible) or block by block when
//! stepped manually from a test.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::input::InputProcessor;

/// Name of the fake host.
pub const FAKE_HOST: &str = "Fake";
/// Bits of the frame counter in a [`FakeSignal::Counter`] sample.
pub const COUNTER_FRAME_BITS: u32 = 15;
const COUNTER_FRAME_MASK: u32 = (1 << COUNTER_FRAME_BITS) - 1;
const PCM24_SCALE: f32 = 8_388_608.0;

/// What the fake device's channels carry.
#[derive(Debug, Clone, PartialEq)]
pub enum FakeSignal {
    /// Channel and frame number encoded in each sample (see
    /// [`counter_sample`]); exact in 24-bit PCM, for checking channel
    /// mapping and lost samples.
    Counter,
    /// Channel N (1-based) is a sine at N × 100 Hz with this amplitude.
    Sine {
        /// Peak amplitude, linear.
        amplitude: f32,
    },
    /// All zeros.
    Silence,
    /// Channel N alternates between +level and -level every frame, so its
    /// peak is exactly `levels[N-1]` (0 for channels beyond the list).
    Levels(Vec<f32>),
    /// Channel N plays `clips[N-1]` in a loop (silence for channels beyond
    /// the list or with an empty clip). For demos and screenshots with
    /// realistic audio.
    Clips(Arc<Vec<Vec<f32>>>),
}

/// How fast a fake device delivers audio.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FakeSpeed {
    /// Like a real device.
    RealTime,
    /// This many times faster than real time.
    Factor(f64),
    /// As fast as the consumer keeps up: when recording, it waits for space
    /// in the capture ring instead of dropping audio.
    Unthrottled,
    /// No thread: blocks are produced only by [`crate::InputStream::step`].
    Manual,
}

/// Fake device settings.
#[derive(Debug, Clone, PartialEq)]
pub struct FakeConfig {
    /// Device name.
    pub name: String,
    /// Input (and output) channel count.
    pub channels: u16,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Frames per callback block.
    pub buffer_frames: u32,
    /// Signal on the inputs.
    pub signal: FakeSignal,
    /// Delivery speed.
    pub speed: FakeSpeed,
}

impl Default for FakeConfig {
    /// 64 channels, 48 kHz, 256-frame blocks, sines at -6 dBFS, real time.
    fn default() -> Self {
        FakeConfig {
            name: "Fake Device".to_owned(),
            channels: 64,
            sample_rate: 48_000,
            buffer_frames: 256,
            signal: FakeSignal::Sine { amplitude: 0.5 },
            speed: FakeSpeed::RealTime,
        }
    }
}

/// The [`FakeSignal::Counter`] sample for 1-based `channel` (1..=256) at
/// `frame`: channel − 1 in the top 8 bits and frame mod 2^15 in the low 15
/// bits of a non-negative 24-bit value, as a float in 0.0..1.0.
pub fn counter_sample(channel: u16, frame: u64) -> f32 {
    let ch = u32::from(channel.saturating_sub(1)) & 0xFF;
    let v = (ch << COUNTER_FRAME_BITS) | (frame as u32 & COUNTER_FRAME_MASK);
    // v < 2^23, so the conversion and the division are exact.
    v as f32 / PCM24_SCALE
}

/// Decodes a [`counter_sample`] into (1-based channel, frame mod 2^15).
/// Returns `None` if the value is not a valid counter sample.
pub fn decode_counter(sample: f32) -> Option<(u16, u32)> {
    let v = sample * PCM24_SCALE;
    if !(0.0..PCM24_SCALE).contains(&v) || v.fract() != 0.0 {
        return None;
    }
    let v = v as u32;
    Some((
        ((v >> COUNTER_FRAME_BITS) + 1) as u16,
        v & COUNTER_FRAME_MASK,
    ))
}

/// Generates the fake device's interleaved input blocks. Allocation-free
/// after construction.
#[derive(Debug)]
pub struct FakeSource {
    channels: usize,
    sample_rate: f64,
    signal: FakeSignal,
    frame: u64,
    buf: Vec<f32>,
}

impl FakeSource {
    /// A source for `cfg`, starting at frame 0.
    pub fn new(cfg: &FakeConfig) -> Self {
        let channels = usize::from(cfg.channels.max(1));
        FakeSource {
            channels,
            sample_rate: f64::from(cfg.sample_rate.max(1)),
            signal: cfg.signal.clone(),
            frame: 0,
            buf: vec![0.0; channels * cfg.buffer_frames.max(1) as usize],
        }
    }

    /// Index of the next frame to be generated.
    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// Frames per generated block.
    pub fn block_frames(&self) -> usize {
        self.buf.len() / self.channels
    }

    /// Generates the next block (interleaved, `buffer_frames` frames).
    pub fn next_block(&mut self) -> &[f32] {
        let ch = self.channels;
        let start = self.frame;
        for (i, frame) in self.buf.chunks_exact_mut(ch).enumerate() {
            let n = start + i as u64;
            for (c, s) in frame.iter_mut().enumerate() {
                *s = match &self.signal {
                    FakeSignal::Counter => counter_sample(c as u16 + 1, n),
                    FakeSignal::Sine { amplitude } => {
                        let f = (c as f64 + 1.0) * 100.0;
                        let phase = (n as f64 * f / self.sample_rate).fract();
                        amplitude * (std::f64::consts::TAU * phase).sin() as f32
                    }
                    FakeSignal::Silence => 0.0,
                    FakeSignal::Levels(levels) => {
                        let l = levels.get(c).copied().unwrap_or(0.0);
                        if n.is_multiple_of(2) {
                            l
                        } else {
                            -l
                        }
                    }
                    FakeSignal::Clips(clips) => match clips.get(c) {
                        Some(clip) if !clip.is_empty() => clip[(n % clip.len() as u64) as usize],
                        _ => 0.0,
                    },
                };
            }
        }
        self.frame += (self.buf.len() / ch) as u64;
        &self.buf
    }
}

/// A fake device running on its own thread. Stops and joins on drop.
#[derive(Debug)]
pub(crate) struct FakeThread {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeThread {
    pub(crate) fn spawn(cfg: &FakeConfig, mut processor: InputProcessor) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = FakeSource::new(cfg);
        let rate = f64::from(cfg.sample_rate.max(1));
        let factor = match cfg.speed {
            FakeSpeed::RealTime => Some(1.0),
            FakeSpeed::Factor(f) if f > 0.0 => Some(f),
            _ => None,
        };
        let thread_stop = stop.clone();
        let handle = std::thread::Builder::new()
            .name("osmt-fake-device".into())
            .spawn(move || {
                let start = Instant::now();
                let block = source.block_frames();
                while !thread_stop.load(Ordering::Relaxed) {
                    if factor.is_none() && !processor.can_accept(block) {
                        // Unthrottled: wait for the consumer (backpressure),
                        // so fast tests never produce dropouts.
                        std::thread::sleep(Duration::from_micros(200));
                        continue;
                    }
                    processor.process(source.next_block(), |s| s);
                    match factor {
                        Some(f) => {
                            let due = Duration::from_secs_f64(source.frame() as f64 / (rate * f));
                            if let Some(wait) = due.checked_sub(start.elapsed()) {
                                std::thread::sleep(wait);
                            }
                        }
                        None => std::thread::yield_now(),
                    }
                }
            })?;
        Ok(FakeThread {
            stop,
            handle: Some(handle),
        })
    }
}

impl Drop for FakeThread {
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

    #[test]
    fn counter_round_trips() {
        for ch in [1u16, 2, 64, 255, 256] {
            for frame in [0u64, 1, 32_767, 32_768, 1_000_003] {
                let s = counter_sample(ch, frame);
                assert_eq!(
                    decode_counter(s),
                    Some((ch, (frame % 32_768) as u32)),
                    "ch {ch} frame {frame}"
                );
                // Exact in 24-bit PCM.
                assert_eq!((s * PCM24_SCALE).fract(), 0.0);
                assert!(s < 1.0);
            }
        }
        assert_eq!(decode_counter(-0.5), None);
        assert_eq!(decode_counter(1.0), None);
        assert_eq!(decode_counter(0.3 / PCM24_SCALE), None);
    }

    #[test]
    fn counter_blocks_are_continuous_and_channel_tagged() {
        let cfg = FakeConfig {
            channels: 3,
            buffer_frames: 100,
            signal: FakeSignal::Counter,
            ..FakeConfig::default()
        };
        let mut src = FakeSource::new(&cfg);
        let mut expected = 0u64;
        for _ in 0..400 {
            let block = src.next_block().to_vec();
            for frame in block.as_chunks::<3>().0 {
                for (c, &s) in frame.iter().enumerate() {
                    assert_eq!(
                        decode_counter(s),
                        Some((c as u16 + 1, (expected % 32_768) as u32))
                    );
                }
                expected += 1;
            }
        }
        assert_eq!(src.frame(), 40_000);
    }

    #[test]
    fn sine_and_levels_peaks() {
        let cfg = FakeConfig {
            channels: 4,
            buffer_frames: 4800,
            signal: FakeSignal::Sine { amplitude: 0.5 },
            ..FakeConfig::default()
        };
        let mut src = FakeSource::new(&cfg);
        let block = src.next_block();
        for c in 0..4 {
            let peak = block
                .iter()
                .skip(c)
                .step_by(4)
                .fold(0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.49 && peak <= 0.5, "ch {c}: {peak}");
        }
        let mut src = FakeSource::new(&FakeConfig {
            signal: FakeSignal::Levels(vec![0.1, 0.2]),
            ..cfg
        });
        let block = src.next_block();
        assert_eq!(&block[..8], &[0.1, 0.2, 0.0, 0.0, -0.1, -0.2, -0.0, -0.0]);
    }

    #[test]
    fn clips_loop_per_channel() {
        let mut src = FakeSource::new(&FakeConfig {
            channels: 3,
            buffer_frames: 5,
            signal: FakeSignal::Clips(Arc::new(vec![vec![1.0, 2.0], vec![]])),
            ..FakeConfig::default()
        });
        let block = src.next_block();
        let ch1: Vec<f32> = block.iter().step_by(3).copied().collect();
        assert_eq!(ch1, [1.0, 2.0, 1.0, 2.0, 1.0]);
        assert!(block.iter().skip(1).step_by(3).all(|&v| v == 0.0));
        assert!(block.iter().skip(2).step_by(3).all(|&v| v == 0.0));
    }
}
