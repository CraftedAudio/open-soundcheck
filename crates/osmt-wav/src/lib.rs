// SPDX-License-Identifier: GPL-3.0-or-later

//! Mono WAV / BWF / RF64 writer and reader for Open Soundcheck MT.
//!
//! - 24-bit PCM (default) or 32-bit float, one mono file per track per take.
//! - BWF `bext` chunk with a sample time reference so DAWs line files up.
//! - A `JUNK` chunk reserved at creation and turned into `ds64` in place when
//!   a file passes 4 GB (RF64, NFR-05).
//! - Header sizes rewritten periodically so a crash leaves a playable file
//!   (NFR-04).
//! - Markers in `cue ` + `LIST/adtl` chunks (FR-10).
//! - [`WavWriter::create_new`] never opens an existing file.
//! - [`peaks`]: the waveform peak cache (`.peaks` files, FR-12).
//!
//! This crate has no audio-device or GUI dependencies.

mod bext;
mod error;
mod format;
mod markers;
pub mod peaks;
mod reader;
mod writer;

#[cfg(test)]
mod test_util;
#[cfg(test)]
mod tests;

pub use bext::{utc_date_time, Bext, DEFAULT_ORIGINATOR};
pub use error::{Result, WavError};
pub use format::{f32_to_pcm24, pcm24_to_f32, SampleFormat, WavSpec, PCM24_MAX, PCM24_MIN};
pub use markers::Marker;
pub use reader::{WavInfo, WavReader};
pub use writer::{WavSink, WavWriter, WriterOptions, DEFAULT_HEADER_INTERVAL};
