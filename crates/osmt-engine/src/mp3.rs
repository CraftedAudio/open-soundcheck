// SPDX-License-Identifier: GPL-3.0-or-later

//! MP3 writer for bounces (FR-42), on LAME (`mp3lame-encoder`).
//!
//! Layout: an ID3v2.3 tag written by the app, LAME's Info (Xing) frame,
//! then the audio frames. LAME first emits a placeholder Info frame; when
//! the stream is complete, [`Mp3Writer::finish`] writes LAME's final one
//! over it, holding the frame count and the encoder delay and padding, so
//! players that read it play the file gaplessly, sample-aligned with the
//! mix. Constant bit rate, joint stereo.
//!
//! Mixes above 48 kHz are resampled to 48 kHz first (each channel through
//! the media converter's resampler, which trims its own delay, so the
//! output stays aligned and is `ceil(frames × ratio)` long).

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use mp3lame_encoder::{
    max_required_buffer_size, Bitrate, Builder, Encoder, FlushGap, InterleavedPcm, Mode, Quality,
    VbrMode,
};
use osmt_core::bounce::{clean_mp3_kbps, BounceTags};
use osmt_core::BounceFormat;

use crate::error::{EngineError, Result};
use crate::media::Resample;

/// Frames passed to LAME at a time.
const CHUNK: usize = 4096;

fn enc_err(path: &Path, e: impl std::fmt::Debug) -> EngineError {
    EngineError::Encode(path.to_path_buf(), format!("{e:?}"))
}

fn io_err(path: &Path) -> impl Fn(std::io::Error) -> EngineError + '_ {
    move |e| EngineError::Io(path.to_path_buf(), e)
}

fn bitrate(kbps: u16) -> Bitrate {
    match clean_mp3_kbps(kbps) {
        128 => Bitrate::Kbps128,
        192 => Bitrate::Kbps192,
        320 => Bitrate::Kbps320,
        _ => Bitrate::Kbps256,
    }
}

/// One ID3v2.3 text frame: encoding 1 (UTF-16 with BOM).
fn text_frame(id: &[u8; 4], text: &str) -> Vec<u8> {
    let mut body = vec![1u8, 0xFF, 0xFE];
    for u in text.encode_utf16() {
        body.extend_from_slice(&u.to_le_bytes());
    }
    let mut f = id.to_vec();
    f.extend_from_slice(&(body.len() as u32).to_be_bytes());
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(&body);
    f
}

/// An ID3v2.3 tag with the bounce's tags (FR-42): title, album, track,
/// year and date, encoder.
pub(crate) fn id3v2_3(tags: &BounceTags) -> Vec<u8> {
    let mut frames = Vec::new();
    frames.extend(text_frame(b"TIT2", &tags.title));
    frames.extend(text_frame(b"TALB", &tags.album));
    if let Some(n) = tags.track {
        frames.extend(text_frame(b"TRCK", &n.to_string()));
    }
    // yyyy-mm-dd: TYER is the year, TDAT is DDMM.
    let d = tags.date.as_bytes();
    if d.len() == 10 && d[4] == b'-' && d[7] == b'-' {
        frames.extend(text_frame(b"TYER", &tags.date[..4]));
        frames.extend(text_frame(
            b"TDAT",
            &format!("{}{}", &tags.date[8..10], &tags.date[5..7]),
        ));
    }
    frames.extend(text_frame(b"TSSE", &tags.encoder));
    let size = frames.len() as u32;
    let mut t = b"ID3".to_vec();
    t.extend_from_slice(&[3, 0, 0]);
    // Sync-safe size: 7 bits per byte.
    t.extend_from_slice(&[
        ((size >> 21) & 0x7F) as u8,
        ((size >> 14) & 0x7F) as u8,
        ((size >> 7) & 0x7F) as u8,
        (size & 0x7F) as u8,
    ]);
    t.extend(frames);
    t
}

/// Stereo resampling to the MP3 rate.
struct StereoResample {
    ch: [Resample; 2],
    out: [Vec<f32>; 2],
    written: u64,
}

impl StereoResample {
    fn new(from: u32, to: u32) -> Result<Self> {
        Ok(StereoResample {
            ch: [Resample::new(from, to)?, Resample::new(from, to)?],
            out: [Vec::new(), Vec::new()],
            written: 0,
        })
    }

    /// Feeds interleaved frames; returns the interleaved frames ready.
    fn push(&mut self, frames: &[f32], ready: &mut Vec<f32>) -> Result<()> {
        let mut mono = Vec::with_capacity(frames.len() / 2);
        for c in 0..2 {
            mono.clear();
            mono.extend(frames.iter().skip(c).step_by(2));
            let out = &mut self.out[c];
            self.ch[c].push(&mono, &mut |b: &[f32]| {
                out.extend_from_slice(b);
                Ok(())
            })?;
        }
        self.take(ready);
        Ok(())
    }

    fn finish(&mut self, ready: &mut Vec<f32>) -> Result<()> {
        for c in 0..2 {
            let out = &mut self.out[c];
            let already = self.written + out.len() as u64;
            self.ch[c].finish(already, &mut |b: &[f32]| {
                out.extend_from_slice(b);
                Ok(())
            })?;
        }
        self.take(ready);
        Ok(())
    }

    fn take(&mut self, ready: &mut Vec<f32>) {
        let n = self.out[0].len().min(self.out[1].len());
        for i in 0..n {
            ready.push(self.out[0][i]);
            ready.push(self.out[1][i]);
        }
        self.out[0].drain(..n);
        self.out[1].drain(..n);
        self.written += n as u64;
    }
}

/// Writes one MP3 file.
pub(crate) struct Mp3Writer {
    out: BufWriter<File>,
    path: PathBuf,
    enc: Encoder,
    /// Where LAME's Info frame starts (after the ID3 tag).
    info_pos: u64,
    resample: Option<StereoResample>,
    ready: Vec<f32>,
    bytes: Vec<u8>,
}

impl Mp3Writer {
    /// Creates `path` (never an existing file) for a mix at `rate`, with
    /// the tags written first.
    pub(crate) fn create_new(path: &Path, rate: u32, kbps: u16, tags: &BounceTags) -> Result<Self> {
        let out_rate = BounceFormat::Mp3.output_rate(rate);
        let mut b = Builder::new().ok_or_else(|| enc_err(path, "LAME could not start"))?;
        b.set_num_channels(2).map_err(|e| enc_err(path, e))?;
        b.set_sample_rate(out_rate).map_err(|e| enc_err(path, e))?;
        b.set_output_sample_rate(std::num::NonZeroU32::new(out_rate))
            .map_err(|e| enc_err(path, e))?;
        b.set_vbr_mode(VbrMode::Off).map_err(|e| enc_err(path, e))?;
        b.set_brate(bitrate(kbps)).map_err(|e| enc_err(path, e))?;
        b.set_mode(Mode::JointStereo)
            .map_err(|e| enc_err(path, e))?;
        b.set_quality(Quality::NearBest)
            .map_err(|e| enc_err(path, e))?;
        b.set_to_write_vbr_tag(true).map_err(|e| enc_err(path, e))?;
        let enc = b.build().map_err(|e| enc_err(path, e))?;
        let resample = if out_rate != rate {
            Some(StereoResample::new(rate, out_rate)?)
        } else {
            None
        };
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(io_err(path))?;
        let mut out = BufWriter::with_capacity(1 << 20, file);
        let tag = id3v2_3(tags);
        out.write_all(&tag).map_err(io_err(path))?;
        Ok(Mp3Writer {
            out,
            path: path.to_path_buf(),
            enc,
            info_pos: tag.len() as u64,
            resample,
            ready: Vec::new(),
            bytes: Vec::new(),
        })
    }

    /// Appends interleaved stereo frames at the mix's rate.
    pub(crate) fn write(&mut self, frames: &[f32]) -> Result<()> {
        match &mut self.resample {
            Some(r) => {
                let mut ready = std::mem::take(&mut self.ready);
                r.push(frames, &mut ready)?;
                self.encode(&ready)?;
                ready.clear();
                self.ready = ready;
                Ok(())
            }
            None => self.encode(frames),
        }
    }

    fn encode(&mut self, frames: &[f32]) -> Result<()> {
        for chunk in frames.chunks(2 * CHUNK) {
            self.bytes.clear();
            self.bytes
                .reserve(max_required_buffer_size(chunk.len() / 2));
            self.enc
                .encode_to_vec(InterleavedPcm(chunk), &mut self.bytes)
                .map_err(|e| enc_err(&self.path, e))?;
            self.out
                .write_all(&self.bytes)
                .map_err(io_err(&self.path))?;
        }
        Ok(())
    }

    /// Flushes LAME, writes its final Info frame over the placeholder and
    /// syncs.
    pub(crate) fn finish(mut self) -> Result<()> {
        if let Some(mut r) = self.resample.take() {
            let mut ready = Vec::new();
            r.finish(&mut ready)?;
            self.encode(&ready)?;
        }
        self.bytes.clear();
        self.bytes.reserve(7200 * 2);
        self.enc
            .flush_to_vec::<FlushGap>(&mut self.bytes)
            .map_err(|e| enc_err(&self.path, e))?;
        self.out
            .write_all(&self.bytes)
            .map_err(io_err(&self.path))?;
        let mut info = Vec::with_capacity(self.enc.lame_tag_size());
        let have_info = self.enc.lame_tag_encode_to_vec(&mut info).is_some();
        let path = self.path.clone();
        self.out.flush().map_err(io_err(&path))?;
        let file = self.out.get_mut();
        if have_info {
            file.seek(SeekFrom::Start(self.info_pos))
                .and_then(|_| file.write_all(&info))
                .map_err(io_err(&path))?;
        }
        file.sync_data().map_err(io_err(&path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id3_tag_layout() {
        let t = id3v2_3(&BounceTags {
            title: "Opener é".into(),
            album: "Tour 2026-12-09".into(),
            track: Some(3),
            date: "2026-12-09".into(),
            encoder: "Open Soundcheck MT".into(),
        });
        assert_eq!(&t[..6], b"ID3\x03\x00\x00");
        let size = (u32::from(t[6]) << 21)
            | (u32::from(t[7]) << 14)
            | (u32::from(t[8]) << 7)
            | u32::from(t[9]);
        assert_eq!(size as usize, t.len() - 10);
        assert_eq!(&t[10..14], b"TIT2");
        let has = |id: &[u8]| t.windows(4).any(|w| w == id);
        for id in [b"TALB", b"TRCK", b"TYER", b"TDAT", b"TSSE"] {
            assert!(has(id));
        }
        // TDAT is DDMM.
        let at = t.windows(4).position(|w| w == b"TDAT").unwrap() + 10 + 3;
        let ddmm: Vec<u8> = t[at..at + 8].iter().step_by(2).copied().collect();
        assert_eq!(ddmm, b"0912");
    }
}
