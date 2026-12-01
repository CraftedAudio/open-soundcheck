// SPDX-License-Identifier: GPL-3.0-or-later

//! Mono WAV / BWF / RF64 reader.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::bext::Bext;
use crate::error::{Result, WavError};
use crate::format::{pcm24_to_f32, SampleFormat, WavSpec};
use crate::markers::{parse_adtl, parse_cue, Marker};

/// Largest non-audio chunk body the reader loads into memory.
const MAX_META_CHUNK: u64 = 16 * 1024 * 1024;
/// Samples converted per batch when reading.
const READ_BATCH: usize = 16 * 1024;
/// `WAVE_FORMAT_EXTENSIBLE` format tag.
const TAG_EXTENSIBLE: u16 = 0xFFFE;

/// What a WAV file contains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavInfo {
    /// Sample rate and format.
    pub spec: WavSpec,
    /// Number of samples in the data chunk (as far as the file holds them).
    pub num_samples: u64,
    /// BWF metadata, if the file has a `bext` chunk.
    pub bext: Option<Bext>,
    /// Markers from `cue ` / `LIST/adtl`, in cue-chunk order.
    pub markers: Vec<Marker>,
    /// Whether the file is RF64.
    pub rf64: bool,
}

/// Reads a mono 24-bit PCM or 32-bit float WAV / RF64 file.
pub struct WavReader<R: Read + Seek> {
    inner: R,
    info: WavInfo,
    data_start: u64,
    pos: u64,
    scratch: Vec<u8>,
}

impl WavReader<BufReader<File>> {
    /// Opens and parses the file at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::new(BufReader::new(File::open(path)?))
    }
}

impl<R: Read + Seek> WavReader<R> {
    /// Parses the WAV stream in `inner` and positions it at the first sample.
    ///
    /// A data chunk that claims more bytes than the stream holds is clamped
    /// to what is present.
    pub fn new(mut inner: R) -> Result<Self> {
        let file_len = inner.seek(SeekFrom::End(0))?;
        inner.seek(SeekFrom::Start(0))?;
        let mut head = [0u8; 12];
        inner
            .read_exact(&mut head)
            .map_err(|_| WavError::Malformed("file shorter than a RIFF header"))?;
        let rf64 = match &head[0..4] {
            b"RIFF" => false,
            b"RF64" => true,
            _ => return Err(WavError::Malformed("missing RIFF/RF64 ID")),
        };
        if &head[8..12] != b"WAVE" {
            return Err(WavError::Malformed("missing WAVE ID"));
        }

        let mut ds64_data: Option<u64> = None;
        let mut spec = None;
        let mut bext = None;
        let mut data: Option<(u64, u64)> = None;
        let mut cues = Vec::new();
        let mut labels = Default::default();

        let mut off = 12u64;
        while off + 8 <= file_len {
            inner.seek(SeekFrom::Start(off))?;
            let mut ch = [0u8; 8];
            inner.read_exact(&mut ch)?;
            let id = [ch[0], ch[1], ch[2], ch[3]];
            // After a crash, bytes past the declared data size are audio, not
            // chunks: stop at anything that is not a printable chunk ID.
            if !id.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
                break;
            }
            let size32 = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]);
            let body = off + 8;
            let mut size = u64::from(size32);
            match &id {
                b"ds64" => {
                    let b = read_body(&mut inner, size.min(MAX_META_CHUNK))?;
                    if b.len() < 16 {
                        return Err(WavError::Malformed("ds64 chunk too short"));
                    }
                    ds64_data = Some(u64_at(&b, 8));
                }
                b"fmt " => {
                    let b = read_body(&mut inner, size.min(MAX_META_CHUNK))?;
                    spec = Some(parse_fmt(&b)?);
                }
                b"bext" => {
                    let b = read_body(&mut inner, size.min(MAX_META_CHUNK))?;
                    bext = Bext::from_bytes(&b);
                }
                b"data" => {
                    if rf64 && size32 == u32::MAX {
                        size = ds64_data.ok_or(WavError::Malformed("RF64 without ds64"))?;
                    }
                    let present = file_len.saturating_sub(body);
                    data = Some((body, size.min(present)));
                }
                b"cue " => cues = parse_cue(&read_body(&mut inner, size.min(MAX_META_CHUNK))?),
                b"LIST" => labels = parse_adtl(&read_body(&mut inner, size.min(MAX_META_CHUNK))?),
                _ => {}
            }
            off = body.saturating_add(size).saturating_add(size % 2);
        }

        let spec = spec.ok_or(WavError::Malformed("missing fmt chunk"))?;
        let (data_start, data_len) = data.ok_or(WavError::Malformed("missing data chunk"))?;
        let bps = u64::from(spec.format.bytes_per_sample());
        let markers = cues
            .into_iter()
            .map(|(id, position)| Marker {
                id,
                position,
                label: labels.remove(&id).unwrap_or_default(),
            })
            .collect();
        inner.seek(SeekFrom::Start(data_start))?;
        Ok(WavReader {
            inner,
            info: WavInfo {
                spec,
                num_samples: data_len / bps,
                bext,
                markers,
                rf64,
            },
            data_start,
            pos: 0,
            scratch: Vec::with_capacity(READ_BATCH * 4),
        })
    }

    /// What the file contains.
    pub fn info(&self) -> &WavInfo {
        &self.info
    }

    /// Current read position in samples.
    pub fn position(&self) -> u64 {
        self.pos
    }

    /// Moves the read position to `sample` (clamped to the end of the data).
    pub fn seek(&mut self, sample: u64) -> Result<()> {
        let sample = sample.min(self.info.num_samples);
        let bps = u64::from(self.info.spec.format.bytes_per_sample());
        self.inner
            .seek(SeekFrom::Start(self.data_start + sample * bps))?;
        self.pos = sample;
        Ok(())
    }

    /// Reads samples as float into `buf` and returns how many were read
    /// (0 at the end of the data). 24-bit PCM is scaled exactly by `2^-23`.
    pub fn read_f32(&mut self, buf: &mut [f32]) -> Result<usize> {
        let remaining = self.info.num_samples - self.pos;
        let n = (buf.len() as u64).min(remaining) as usize;
        let bps = usize::from(self.info.spec.format.bytes_per_sample());
        for chunk in buf[..n].chunks_mut(READ_BATCH) {
            self.scratch.resize(chunk.len() * bps, 0);
            self.inner.read_exact(&mut self.scratch)?;
            match self.info.spec.format {
                SampleFormat::Pcm24 => {
                    for (dst, b) in chunk.iter_mut().zip(self.scratch.as_chunks::<3>().0) {
                        // Sign-extend the 24-bit little-endian value.
                        let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
                        *dst = pcm24_to_f32(v);
                    }
                }
                SampleFormat::F32 => {
                    for (dst, b) in chunk.iter_mut().zip(self.scratch.as_chunks::<4>().0) {
                        *dst = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    }
                }
            }
        }
        self.pos += n as u64;
        Ok(n)
    }

    /// Returns the underlying reader.
    pub fn into_inner(self) -> R {
        self.inner
    }
}

fn read_body<R: Read>(r: &mut R, len: u64) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    r.take(len).read_to_end(&mut b)?;
    Ok(b)
}

fn parse_fmt(b: &[u8]) -> Result<WavSpec> {
    if b.len() < 16 {
        return Err(WavError::Malformed("fmt chunk too short"));
    }
    let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let mut tag = u16_at(0);
    let channels = u16_at(2);
    let sample_rate = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    let block_align = u16_at(12);
    let bits = u16_at(14);
    if tag == TAG_EXTENSIBLE && b.len() >= 26 {
        // First two bytes of the SubFormat GUID hold the real format tag.
        tag = u16_at(24);
    }
    if channels != 1 {
        return Err(WavError::Unsupported(format!(
            "{channels} channels (only mono)"
        )));
    }
    let format = match (tag, bits) {
        (1, 24) => SampleFormat::Pcm24,
        (3, 32) => SampleFormat::F32,
        _ => {
            return Err(WavError::Unsupported(format!(
                "format tag {tag}, {bits} bits (only 24-bit PCM and 32-bit float)"
            )))
        }
    };
    if block_align != format.bytes_per_sample() {
        return Err(WavError::Malformed("block align does not match format"));
    }
    if sample_rate == 0 {
        return Err(WavError::Malformed("sample rate is 0"));
    }
    Ok(WavSpec {
        sample_rate,
        format,
    })
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}
