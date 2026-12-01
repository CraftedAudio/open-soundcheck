// SPDX-License-Identifier: GPL-3.0-or-later

//! Sample formats, stream spec and sample conversions.

/// Full scale of 24-bit PCM: `2^23`.
const PCM24_SCALE: f32 = 8_388_608.0;
/// Largest 24-bit PCM sample value.
pub const PCM24_MAX: i32 = 8_388_607;
/// Smallest 24-bit PCM sample value.
pub const PCM24_MIN: i32 = -8_388_608;

/// Sample formats a recording can use (SPEC.md "Audio files").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum SampleFormat {
    /// 24-bit integer PCM (the default, see docs/decisions.md).
    #[default]
    Pcm24,
    /// 32-bit IEEE float.
    F32,
}

impl SampleFormat {
    /// Bytes used by one sample on disk.
    pub const fn bytes_per_sample(self) -> u16 {
        match self {
            SampleFormat::Pcm24 => 3,
            SampleFormat::F32 => 4,
        }
    }

    /// Bits per sample as written in the `fmt ` chunk.
    pub const fn bits_per_sample(self) -> u16 {
        self.bytes_per_sample() * 8
    }
}

/// Format of a mono WAV stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WavSpec {
    /// Sample rate in Hz, e.g. 48000.
    pub sample_rate: u32,
    /// On-disk sample format.
    pub format: SampleFormat,
}

/// Converts a float sample (nominal range -1.0..1.0) to 24-bit PCM.
///
/// Values are rounded to the nearest step and clipped to the 24-bit range;
/// NaN becomes 0. Any value that is a multiple of `2^-23` within range
/// converts exactly, so `pcm24_to_f32(f32_to_pcm24(x)) == x` for those.
pub fn f32_to_pcm24(sample: f32) -> i32 {
    if sample.is_nan() {
        return 0;
    }
    // Casting a float to int saturates in Rust, and the clamp keeps it 24-bit.
    let v = (sample * PCM24_SCALE).round();
    (v as i32).clamp(PCM24_MIN, PCM24_MAX)
}

/// Converts a 24-bit PCM sample to float in the range -1.0..1.0 (exact).
pub fn pcm24_to_f32(sample: i32) -> f32 {
    sample as f32 / PCM24_SCALE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_pcm24() {
        assert_eq!(SampleFormat::default(), SampleFormat::Pcm24);
        assert_eq!(SampleFormat::Pcm24.bytes_per_sample(), 3);
        assert_eq!(SampleFormat::F32.bits_per_sample(), 32);
    }

    #[test]
    fn pcm24_conversion_clips_and_rounds() {
        assert_eq!(f32_to_pcm24(0.0), 0);
        assert_eq!(f32_to_pcm24(1.0), PCM24_MAX);
        assert_eq!(f32_to_pcm24(1.5), PCM24_MAX);
        assert_eq!(f32_to_pcm24(-1.0), PCM24_MIN);
        assert_eq!(f32_to_pcm24(-2.0), PCM24_MIN);
        assert_eq!(f32_to_pcm24(f32::NAN), 0);
        assert_eq!(f32_to_pcm24(f32::INFINITY), PCM24_MAX);
        assert_eq!(f32_to_pcm24(f32::NEG_INFINITY), PCM24_MIN);
        assert_eq!(f32_to_pcm24(0.4 / PCM24_SCALE), 0);
        assert_eq!(f32_to_pcm24(0.6 / PCM24_SCALE), 1);
    }

    #[test]
    fn pcm24_conversion_is_exact_on_grid() {
        for v in [PCM24_MIN, -1, 0, 1, 12345, -777_777, PCM24_MAX] {
            assert_eq!(f32_to_pcm24(pcm24_to_f32(v)), v);
        }
    }
}
