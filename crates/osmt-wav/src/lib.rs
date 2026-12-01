// SPDX-License-Identifier: GPL-3.0-or-later

//! Mono WAV / BWF / RF64 writer and reader for Open Soundcheck MT.
//!
//! Will provide 24-bit PCM and 32-bit float mono files with a BWF `bext`
//! chunk, a reserved `JUNK` chunk for in-place RF64 promotion (NFR-05),
//! periodic header rewrites (NFR-04) and `cue ` markers (FR-10).
//! Implemented in Milestone 2.

/// Sample formats a recording can use (SPEC.md "Audio files").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SampleFormat {
    /// 24-bit integer PCM (the default).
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_pcm24() {
        assert_eq!(SampleFormat::default(), SampleFormat::Pcm24);
        assert_eq!(SampleFormat::Pcm24.bytes_per_sample(), 3);
        assert_eq!(SampleFormat::F32.bytes_per_sample(), 4);
    }
}
