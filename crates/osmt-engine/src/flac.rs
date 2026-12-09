// SPDX-License-Identifier: GPL-3.0-or-later

//! Streaming 24-bit stereo FLAC writer for bounces (FR-42), on `flacenc`.
//!
//! Layout: `fLaC`, a STREAMINFO block (written with placeholders and
//! rewritten by [`FlacWriter::finish`] with the frame sizes, sample count
//! and MD5), a VORBIS_COMMENT block with the tags, then the frames. Frames
//! are encoded one block at a time, so memory stays small whatever the
//! length.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flacenc::bitsink::MemSink;
use flacenc::component::{BitRepr, StreamInfo};
use flacenc::config;
use flacenc::error::{Verified, Verify};
use flacenc::source::{Context, Fill, FrameBuf};
use osmt_core::bounce::BounceTags;
use osmt_wav::f32_to_pcm24;

use crate::error::{EngineError, Result};

/// Frames per FLAC block (the reference encoder's default).
const BLOCK: usize = 4096;
const BITS: usize = 24;
const CHANNELS: usize = 2;
/// Offset of the STREAMINFO body: after `fLaC` and its block header.
const STREAMINFO_POS: u64 = 8;

/// Writes one stereo 24-bit FLAC file.
pub(crate) struct FlacWriter {
    out: BufWriter<File>,
    path: PathBuf,
    config: Verified<config::Encoder>,
    info: StreamInfo,
    fb: FrameBuf,
    ctx: Context,
    /// Interleaved samples waiting for a full block.
    pending: Vec<i32>,
    sink: MemSink<u8>,
}

fn enc_err(path: &Path, e: impl std::fmt::Display) -> EngineError {
    EngineError::Encode(path.to_path_buf(), e.to_string())
}

fn io_err(path: &Path) -> impl Fn(std::io::Error) -> EngineError + '_ {
    move |e| EngineError::Io(path.to_path_buf(), e)
}

/// A metadata block header: last flag, type, 24-bit length.
fn block_header(last: bool, kind: u8, len: usize) -> [u8; 4] {
    let len = len.min(0xFF_FFFF) as u32;
    [
        (u8::from(last) << 7) | kind,
        (len >> 16) as u8,
        (len >> 8) as u8,
        len as u8,
    ]
}

/// Body of a VORBIS_COMMENT block with `tags` (`FIELD=value`).
fn vorbis_comment(tags: &BounceTags) -> Vec<u8> {
    let vendor = osmt_core::bounce::ENCODER;
    let mut fields: Vec<String> = vec![
        format!("TITLE={}", tags.title),
        format!("ALBUM={}", tags.album),
    ];
    if let Some(n) = tags.track {
        fields.push(format!("TRACKNUMBER={n}"));
    }
    if !tags.date.is_empty() {
        fields.push(format!("DATE={}", tags.date));
    }
    fields.push(format!("ENCODER={}", tags.encoder));
    let mut b = Vec::new();
    b.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    b.extend_from_slice(vendor.as_bytes());
    b.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for f in fields {
        b.extend_from_slice(&(f.len() as u32).to_le_bytes());
        b.extend_from_slice(f.as_bytes());
    }
    b
}

impl FlacWriter {
    /// Creates `path` (never an existing file) and writes the header.
    pub(crate) fn create_new(path: &Path, sample_rate: u32, tags: &BounceTags) -> Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(io_err(path))?;
        let mut config = config::Encoder::default();
        config.multithread = false;
        let config = config.into_verified().map_err(|(_, e)| enc_err(path, e))?;
        let info =
            StreamInfo::new(sample_rate as usize, CHANNELS, BITS).map_err(|e| enc_err(path, e))?;
        let fb = FrameBuf::with_size(CHANNELS, BLOCK).map_err(|e| enc_err(path, e))?;
        let mut w = FlacWriter {
            out: BufWriter::with_capacity(1 << 20, file),
            path: path.to_path_buf(),
            config,
            info,
            fb,
            ctx: Context::new(BITS, CHANNELS),
            pending: Vec::with_capacity(BLOCK * CHANNELS),
            sink: MemSink::new(),
        };
        let comment = vorbis_comment(tags);
        let streaminfo = w.streaminfo_bytes()?;
        let mut head = b"fLaC".to_vec();
        head.extend_from_slice(&block_header(false, 0, streaminfo.len()));
        head.extend_from_slice(&streaminfo);
        head.extend_from_slice(&block_header(true, 4, comment.len()));
        head.extend_from_slice(&comment);
        w.out.write_all(&head).map_err(io_err(path))?;
        Ok(w)
    }

    fn streaminfo_bytes(&mut self) -> Result<Vec<u8>> {
        self.sink.clear();
        self.info
            .write(&mut self.sink)
            .map_err(|e| enc_err(&self.path, format!("{e:?}")))?;
        Ok(self.sink.as_slice().to_vec())
    }

    /// Appends interleaved stereo frames (quantized to 24 bits like the
    /// WAV writer, so FLAC and WAV hold the same samples).
    pub(crate) fn write(&mut self, frames: &[f32]) -> Result<()> {
        for &s in frames {
            self.pending.push(f32_to_pcm24(s));
            if self.pending.len() == BLOCK * CHANNELS {
                self.encode_pending()?;
            }
        }
        Ok(())
    }

    fn encode_pending(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let mut both = (&mut self.fb, &mut self.ctx);
        both.fill_interleaved(&self.pending)
            .map_err(|e| enc_err(&self.path, e))?;
        self.pending.clear();
        let n = self.ctx.current_frame_number().unwrap_or(0);
        let frame = flacenc::encode_fixed_size_frame(&self.config, &self.fb, n, &self.info)
            .map_err(|e| enc_err(&self.path, e))?;
        self.info.update_frame_info(&frame);
        self.sink.clear();
        frame
            .write(&mut self.sink)
            .map_err(|e| enc_err(&self.path, format!("{e:?}")))?;
        self.out
            .write_all(self.sink.as_slice())
            .map_err(io_err(&self.path))
    }

    /// Encodes the last block, writes the final STREAMINFO and syncs.
    pub(crate) fn finish(mut self) -> Result<()> {
        self.encode_pending()?;
        // A fixed-block-size stream: STREAMINFO's block sizes leave out the
        // short last block (FLAC format; strict readers check it).
        self.info
            .set_block_sizes(BLOCK, BLOCK)
            .map_err(|e| enc_err(&self.path, e))?;
        self.info.set_md5_digest(&self.ctx.md5_digest());
        self.info.set_total_samples(self.ctx.total_samples());
        let body = self.streaminfo_bytes()?;
        let path = self.path.clone();
        self.out.flush().map_err(io_err(&path))?;
        let file = self.out.get_mut();
        file.seek(SeekFrom::Start(STREAMINFO_POS))
            .and_then(|_| file.write_all(&body))
            .and_then(|()| file.sync_data())
            .map_err(io_err(&path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_read_back_with_their_length() {
        let dir = std::env::temp_dir().join(format!("osmt-flac-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tags = BounceTags {
            title: "Opener".into(),
            album: "Tour 2026-12-09".into(),
            track: Some(1),
            date: "2026-12-09".into(),
            encoder: osmt_core::bounce::ENCODER.into(),
        };
        // Ends mid-block; shorter than one block.
        for frames in [10_000usize, 1_000] {
            let path = dir.join(format!("{frames}.flac"));
            let _ = std::fs::remove_file(&path);
            let mut w = FlacWriter::create_new(&path, 48_000, &tags).unwrap();
            let x: Vec<f32> = (0..2 * frames)
                .map(|i| ((i as f32) * 0.01).sin() * 0.3)
                .collect();
            w.write(&x).unwrap();
            w.finish().unwrap();
            let info = crate::media::probe(&path).unwrap();
            assert_eq!(info.channels, 2);
            assert_eq!(info.frames, Some(frames as u64));
            assert!(
                FlacWriter::create_new(&path, 48_000, &tags).is_err(),
                "never overwrites"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
