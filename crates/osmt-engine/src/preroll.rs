// SPDX-License-Identifier: GPL-3.0-or-later

//! Pre-roll (FR-35): the disk writer keeps the last few seconds of input
//! in memory while not recording, so a take can start before Record was
//! pressed. Never touched by the audio callback (NFR-01).

use std::collections::VecDeque;

/// Most memory the pre-roll may use (FR-35): 1 GiB.
pub const PRE_ROLL_MAX_BYTES: u64 = 1 << 30;

/// Bytes per kept sample (`f32`).
const SAMPLE_BYTES: u64 = 4;

/// Signal level that opens the pre-roll (FR-35): a sample on a kept channel
/// at or above -80 dBFS. Until one arrives (no cable, the wrong device,
/// digital silence) nothing is kept and no memory is taken.
pub const PRE_ROLL_SIGNAL: f32 = 1.0e-4;

/// What a pre-roll setting comes to on a device (FR-35).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PreRollInfo {
    /// Frames kept: the pre-roll length, shortened to fit the memory cap.
    pub frames: u64,
    /// The pre-roll length in seconds (after shortening).
    pub seconds: f64,
    /// Memory it uses, in bytes.
    pub bytes: u64,
    /// Whether it was shortened to stay under [`PRE_ROLL_MAX_BYTES`].
    pub shortened: bool,
}

/// How many frames a pre-roll of `seconds` keeps for `channels` channels
/// at `sample_rate`, shortened to stay under [`PRE_ROLL_MAX_BYTES`].
/// `None` when nothing is kept (no channels, no length).
pub fn pre_roll_plan(seconds: f64, channels: usize, sample_rate: u32) -> Option<PreRollInfo> {
    if channels == 0 || sample_rate == 0 || !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    let rate = f64::from(sample_rate);
    let wanted = (seconds * rate).round() as u64;
    let cap = PRE_ROLL_MAX_BYTES / (SAMPLE_BYTES * channels as u64);
    let frames = wanted.min(cap);
    if frames == 0 {
        return None;
    }
    Some(PreRollInfo {
        frames,
        seconds: frames as f64 / rate,
        bytes: frames * channels as u64 * SAMPLE_BYTES,
        shortened: frames < wanted,
    })
}

/// The writer's pre-roll memory: the kept channels of consecutive device
/// frames `front..end()`.
pub(crate) struct PreRollBuf {
    /// Device channels kept (0-based), one column each.
    cols: Vec<usize>,
    /// Frames kept while not recording.
    max_frames: usize,
    /// Most frames held at once: `max_frames` plus room for one chunk.
    cap_frames: usize,
    buf: VecDeque<f32>,
    /// Device frame of the first kept frame (of the next frame when empty
    /// and waiting for a signal).
    front: u64,
    /// Waiting for a signal: input is dropped until a kept channel reaches
    /// [`PRE_ROLL_SIGNAL`], and the memory is not taken yet.
    waiting: bool,
}

impl PreRollBuf {
    /// An empty buffer keeping `cols` for `max_frames` frames, waiting for
    /// a signal. The memory for `max_frames + chunk` frames is taken when
    /// the signal arrives, so it never grows after that.
    pub(crate) fn new(cols: Vec<usize>, max_frames: usize, chunk: usize) -> Self {
        PreRollBuf {
            cols,
            max_frames,
            cap_frames: max_frames + chunk,
            buf: VecDeque::new(),
            front: 0,
            waiting: true,
        }
    }

    /// Whether it is still waiting for a signal (nothing kept yet).
    pub(crate) fn waiting(&self) -> bool {
        self.waiting
    }

    /// Takes the memory for the whole length.
    fn reserve(&mut self) {
        let want = self.cap_frames * self.cols.len();
        if self.buf.capacity() < want {
            self.buf.reserve_exact(want - self.buf.len());
        }
    }

    /// The kept channels.
    pub(crate) fn cols(&self) -> &[usize] {
        &self.cols
    }

    /// Frames kept while not recording.
    pub(crate) fn max_frames(&self) -> usize {
        self.max_frames
    }

    /// Changes the length, dropping the oldest frames if it shrank.
    pub(crate) fn set_max_frames(&mut self, max_frames: usize, chunk: usize) {
        self.max_frames = max_frames;
        self.cap_frames = max_frames + chunk;
        self.trim();
        if !self.waiting {
            self.reserve();
        }
    }

    /// Frames held.
    pub(crate) fn frames(&self) -> usize {
        self.buf.len() / self.cols.len().max(1)
    }

    /// Device frame of the oldest frame held.
    pub(crate) fn front(&self) -> u64 {
        self.front
    }

    /// Frames that can be added before the buffer is full.
    pub(crate) fn room(&self) -> usize {
        self.cap_frames.saturating_sub(self.frames())
    }

    /// Adds `n` frames of `channels` interleaved samples, which are device
    /// frames `at..at + n` (right after the frames held, or anywhere when
    /// empty). While waiting for a signal, the frames before the first one
    /// with a signal on a kept channel are dropped.
    pub(crate) fn push(&mut self, at: u64, input: &[f32], channels: usize, n: usize) {
        let frames = input.chunks_exact(channels).take(n);
        let mut skip = 0;
        if self.waiting {
            let cols = &self.cols;
            let first = frames
                .clone()
                .position(|f| cols.iter().any(|&c| f[c].abs() >= PRE_ROLL_SIGNAL));
            let Some(first) = first else {
                self.front = at + n as u64;
                return;
            };
            self.waiting = false;
            self.reserve();
            skip = first;
        }
        self.start_at(at + skip as u64);
        for frame in frames.skip(skip) {
            self.buf.extend(self.cols.iter().map(|&c| frame[c]));
        }
    }

    /// Adds `n` frames of silence (a dropout) at device frame `at`; dropped
    /// while waiting for a signal.
    pub(crate) fn push_silence(&mut self, at: u64, n: usize) {
        if self.waiting {
            self.front = at + n as u64;
            return;
        }
        self.start_at(at);
        self.buf
            .extend(std::iter::repeat_n(0.0, n * self.cols.len()));
    }

    fn start_at(&mut self, at: u64) {
        if self.buf.is_empty() {
            self.front = at;
        }
        debug_assert_eq!(at, self.front + self.frames() as u64);
    }

    /// Keeps only the newest `max_frames` frames.
    pub(crate) fn trim(&mut self) {
        let extra = self.frames().saturating_sub(self.max_frames);
        self.pop(extra);
    }

    /// Drops the frames before device frame `at` (all if `at` is past them).
    pub(crate) fn drop_before(&mut self, at: u64) {
        let n = at.saturating_sub(self.front).min(self.frames() as u64);
        self.pop(n as usize);
    }

    fn pop(&mut self, frames: usize) {
        self.buf.drain(..frames * self.cols.len());
        self.front += frames as u64;
    }

    /// Takes the oldest `n` frames into `out` as full device frames of
    /// `channels` samples (channels not kept are silent).
    pub(crate) fn take_frames(&mut self, n: usize, channels: usize, out: &mut Vec<f32>) {
        let n = n.min(self.frames());
        out.clear();
        out.resize(n * channels, 0.0);
        let mut kept = self.buf.iter();
        for frame in out.chunks_exact_mut(channels) {
            for &c in &self.cols {
                // n ≤ frames(), so every frame has all its columns.
                frame[c] = kept.next().copied().unwrap_or(0.0);
            }
        }
        self.pop(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_is_capped_at_1_gib() {
        // SPEC: 64 tracks × 48 kHz × 10 s ≈ 123 MB.
        let p = pre_roll_plan(10.0, 64, 48_000).unwrap();
        assert_eq!(p.frames, 480_000);
        assert_eq!(p.bytes, 122_880_000);
        assert!(!p.shortened);
        // 256 tracks × 96 kHz × 60 s would be 5.9 GB: shortened to fit.
        let p = pre_roll_plan(60.0, 256, 96_000).unwrap();
        assert!(p.shortened);
        assert!(p.bytes <= PRE_ROLL_MAX_BYTES);
        assert_eq!(p.frames, PRE_ROLL_MAX_BYTES / (4 * 256));
        assert!((p.seconds - p.frames as f64 / 96_000.0).abs() < 1e-12);
        assert!(pre_roll_plan(10.0, 0, 48_000).is_none());
        assert!(pre_roll_plan(0.0, 4, 48_000).is_none());
        assert!(pre_roll_plan(f64::NAN, 4, 48_000).is_none());
    }

    #[test]
    fn keeps_the_newest_frames_of_its_channels() {
        let mut b = PreRollBuf::new(vec![0, 2], 3, 4);
        // Frames 10..15 of 3 channels: sample = frame * 10 + channel.
        let input: Vec<f32> = (10..15)
            .flat_map(|f| (0..3).map(move |c| (f * 10 + c) as f32))
            .collect();
        b.push(10, &input, 3, 5);
        assert_eq!((b.front(), b.frames()), (10, 5));
        b.trim();
        assert_eq!((b.front(), b.frames()), (12, 3));
        b.push_silence(15, 1);
        b.drop_before(13);
        assert_eq!((b.front(), b.frames()), (13, 3));
        let mut out = Vec::new();
        b.take_frames(2, 3, &mut out);
        assert_eq!(out, [130.0, 0.0, 132.0, 140.0, 0.0, 142.0]);
        b.take_frames(9, 3, &mut out);
        assert_eq!(out, [0.0, 0.0, 0.0]);
        assert_eq!((b.front(), b.frames()), (16, 0));
        // Empty: the next push starts anywhere.
        b.push(100, &input[..3], 3, 1);
        assert_eq!((b.front(), b.frames()), (100, 1));
        b.drop_before(1000);
        assert_eq!(b.frames(), 0);
    }

    #[test]
    fn keeps_nothing_until_a_signal_arrives() {
        let mut b = PreRollBuf::new(vec![1], 4, 2);
        assert!(b.waiting());
        assert_eq!(b.buf.capacity(), 0, "no memory while waiting");
        // Signal only on channel 0, which is not kept: still waiting.
        b.push(0, &[0.5, 0.0, 0.5, 0.0], 2, 2);
        b.push_silence(2, 3);
        b.push(5, &[0.0, PRE_ROLL_SIGNAL / 2.0], 2, 1);
        assert!(b.waiting());
        assert_eq!((b.front(), b.frames()), (6, 0));
        // The first frame with a signal on channel 1 is frame 7.
        b.push(6, &[0.0, 0.0, 0.0, -PRE_ROLL_SIGNAL, 0.0, 0.0], 2, 3);
        assert!(!b.waiting());
        assert!(b.buf.capacity() >= 6);
        assert_eq!((b.front(), b.frames()), (7, 2));
        // Open stays open: silence is kept now.
        b.push_silence(9, 1);
        assert_eq!(b.frames(), 3);
    }
}
