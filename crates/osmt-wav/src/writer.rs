// SPDX-License-Identifier: GPL-3.0-or-later

//! Crash-safe WAV / BWF / RF64 writer: mono for recordings, any channel
//! count for bounces (FR-42).
//!
//! File layout, written at creation so the file is valid from the start:
//!
//! ```text
//! RIFF|RF64 <size> WAVE
//! JUNK(28)        reserved; becomes ds64 in place when the file passes 4 GB (NFR-05)
//! fmt             PCM 24-bit (tag 1) or IEEE float 32-bit (tag 3, + fact)
//! bext(602)       BWF v1: description, originator, date/time, time reference
//! data            audio
//! [pad] cue  LIST/adtl    markers, written by finish()
//! LIST/INFO             tags (bounces), written by finish()
//! ```
//!
//! Sizes are rewritten every [`WriterOptions::header_interval`] (NFR-04).
//! Each rewrite flushes and syncs the audio first, so the header never claims
//! data that is not on disk: if the process dies, the file is playable up to
//! the last header update.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Cursor, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::bext::{Bext, BEXT_SIZE};
use crate::error::{Result, WavError};
use crate::format::{f32_to_pcm24, SampleFormat, WavSpec};
use crate::markers::{adtl_body, cue_body, Marker};

/// Offset of the RIFF/RF64 size field.
const RIFF_SIZE_POS: u64 = 4;
/// Offset of the JUNK/ds64 chunk ID.
pub(crate) const DS64_ID_POS: u64 = 12;
/// Offset of the JUNK/ds64 chunk body.
pub(crate) const DS64_BODY_POS: u64 = 20;
/// Size of a ds64 body with an empty table: riff, data, sample count (u64 each)
/// plus table length (u32).
pub(crate) const DS64_SIZE: u32 = 28;
/// Size field value meaning "see ds64" in RF64 files.
const RF64_SIZE_MARKER: u32 = u32::MAX;
/// Samples converted per batch when writing.
const CONVERT_BATCH: usize = 16 * 1024;

/// Header update default (NFR-04: "rewrite WAV headers every 5 s").
pub const DEFAULT_HEADER_INTERVAL: Duration = Duration::from_secs(5);

/// An output a [`WavWriter`] can write to: a file, or an in-memory sink in tests.
pub trait WavSink: io::Write + io::Seek {
    /// Makes written data durable (e.g. `File::sync_data`). The default does nothing.
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl WavSink for File {
    fn sync(&mut self) -> io::Result<()> {
        self.sync_data()
    }
}

impl WavSink for Cursor<Vec<u8>> {}

/// Writer tuning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriterOptions {
    /// How often sizes in the header are rewritten during writing (NFR-04).
    /// Checked after each [`WavWriter::write_samples`] call.
    pub header_interval: Duration,
    /// Sync audio data to disk before each header rewrite, so the header is
    /// never ahead of the data even if the OS crashes.
    pub sync_on_update: bool,
    /// Size of the write buffer in bytes.
    pub buffer_bytes: usize,
}

impl Default for WriterOptions {
    fn default() -> Self {
        WriterOptions {
            header_interval: DEFAULT_HEADER_INTERVAL,
            sync_on_update: true,
            buffer_bytes: 256 * 1024,
        }
    }
}

/// Byte offsets of the header fields that change while writing.
#[derive(Debug, Clone, Copy)]
struct Layout {
    fact_value_pos: Option<u64>,
    bext_body_pos: u64,
    data_size_pos: u64,
    data_start: u64,
}

/// Writes one WAV file, mono unless made with
/// [`new_multi`](Self::new_multi). See the module docs for the layout.
///
/// Call [`finish`](Self::finish) to close the file. If the writer is dropped
/// without it, `Drop` finishes the file on a best-effort basis.
pub struct WavWriter<W: WavSink> {
    out: Option<BufWriter<W>>,
    spec: WavSpec,
    channels: u16,
    opts: WriterOptions,
    layout: Layout,
    samples: u64,
    data_bytes: u64,
    rf64: bool,
    markers: Vec<Marker>,
    info: Vec<([u8; 4], String)>,
    last_update: Instant,
    scratch: Vec<u8>,
}

impl WavWriter<File> {
    /// Creates a new file at `path` and writes its header.
    ///
    /// Fails with [`WavError::AlreadyExists`] if the file exists: an existing
    /// WAV is never opened for writing.
    pub fn create_new(
        path: impl AsRef<Path>,
        spec: WavSpec,
        bext: &Bext,
        opts: WriterOptions,
    ) -> Result<Self> {
        let path = path.as_ref();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => WavError::AlreadyExists(path.to_path_buf()),
                _ => WavError::Io(e),
            })?;
        Self::new(file, spec, bext, opts)
    }

    /// [`create_new`](Self::create_new) for a file of `channels`
    /// interleaved channels.
    pub fn create_new_multi(
        path: impl AsRef<Path>,
        spec: WavSpec,
        channels: u16,
        bext: &Bext,
        opts: WriterOptions,
    ) -> Result<Self> {
        let path = path.as_ref();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => WavError::AlreadyExists(path.to_path_buf()),
                _ => WavError::Io(e),
            })?;
        Self::new_multi(file, spec, channels, bext, opts)
    }
}

impl<W: WavSink> WavWriter<W> {
    /// Starts a WAV stream on `sink` (positioned at its start) and writes the header.
    pub fn new(sink: W, spec: WavSpec, bext: &Bext, opts: WriterOptions) -> Result<Self> {
        Self::new_multi(sink, spec, 1, bext, opts)
    }

    /// [`new`](Self::new) for `channels` interleaved channels (1 to 8):
    /// [`write_samples`](Self::write_samples) then takes whole frames.
    pub fn new_multi(
        sink: W,
        spec: WavSpec,
        channels: u16,
        bext: &Bext,
        opts: WriterOptions,
    ) -> Result<Self> {
        if spec.sample_rate == 0 {
            return Err(WavError::InvalidSpec("sample rate must be > 0"));
        }
        if !(1..=8).contains(&channels) {
            return Err(WavError::InvalidSpec("channel count must be 1 to 8"));
        }
        let (header, layout) = build_header(spec, channels, bext)?;
        let mut out = BufWriter::with_capacity(opts.buffer_bytes.max(4096), sink);
        out.write_all(&header)?;
        out.flush()?;
        Ok(WavWriter {
            out: Some(out),
            spec,
            channels,
            opts,
            layout,
            samples: 0,
            data_bytes: 0,
            rf64: false,
            markers: Vec::new(),
            info: Vec::new(),
            last_update: Instant::now(),
            scratch: Vec::with_capacity(CONVERT_BATCH * 4),
        })
    }

    /// The stream format.
    pub fn spec(&self) -> WavSpec {
        self.spec
    }

    /// Number of samples written so far (all channels).
    pub fn samples_written(&self) -> u64 {
        self.samples
    }

    /// Number of channels.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Number of frames written so far (samples per channel).
    pub fn frames_written(&self) -> u64 {
        self.samples / u64::from(self.channels)
    }

    /// Sets the tags written to a `LIST/INFO` chunk by
    /// [`finish`](Self::finish), e.g. `(*b"INAM", title)`. Empty values are
    /// left out.
    pub fn set_info(&mut self, tags: &[([u8; 4], String)]) {
        self.info = tags
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .cloned()
            .collect();
    }

    /// Number of audio bytes written so far.
    pub fn data_bytes(&self) -> u64 {
        self.data_bytes
    }

    /// Whether the header has switched to RF64.
    pub fn is_rf64(&self) -> bool {
        self.rf64
    }

    /// Appends samples. Pcm24 files convert with [`f32_to_pcm24`]; f32 files
    /// store the values unchanged. Rewrites the header if
    /// [`WriterOptions::header_interval`] has passed since the last update.
    pub fn write_samples(&mut self, samples: &[f32]) -> Result<()> {
        let out = self
            .out
            .as_mut()
            .ok_or(WavError::Malformed("writer is finished"))?;
        for batch in samples.chunks(CONVERT_BATCH) {
            self.scratch.clear();
            match self.spec.format {
                SampleFormat::Pcm24 => {
                    for &s in batch {
                        self.scratch
                            .extend_from_slice(&f32_to_pcm24(s).to_le_bytes()[..3]);
                    }
                }
                SampleFormat::F32 => {
                    for &s in batch {
                        self.scratch.extend_from_slice(&s.to_le_bytes());
                    }
                }
            }
            out.write_all(&self.scratch)?;
            self.samples += batch.len() as u64;
            self.data_bytes += self.scratch.len() as u64;
        }
        if self.last_update.elapsed() >= self.opts.header_interval {
            self.update_header()?;
        }
        Ok(())
    }

    /// Rewrites the `bext` chunk in place, e.g. to set the time reference and
    /// origination time of a file that was pre-opened before its start was
    /// known (gapless splice, FR-23). The chunk has a fixed size, so no audio
    /// moves.
    pub fn update_bext(&mut self, bext: &Bext) -> Result<()> {
        let out = self
            .out
            .as_mut()
            .ok_or(WavError::Malformed("writer is finished"))?;
        out.flush()?;
        let end = self.layout.data_start + self.data_bytes;
        let sink = out.get_mut();
        put(sink, self.layout.bext_body_pos, &bext.to_bytes())?;
        sink.seek(SeekFrom::Start(end))?;
        Ok(())
    }

    /// Adds a marker, written to the `cue ` and `LIST/adtl` chunks by
    /// [`finish`](Self::finish). `position` is in samples from the file start.
    pub fn add_marker(&mut self, marker: Marker) -> Result<()> {
        if marker.position > u64::from(u32::MAX) {
            return Err(WavError::MarkerOutOfRange(marker.position));
        }
        self.markers.push(marker);
        Ok(())
    }

    /// Renames a marker added with [`add_marker`](Self::add_marker) and not
    /// yet written; returns false if there is none with that ID.
    pub fn rename_marker(&mut self, id: u32, label: &str) -> bool {
        match self.markers.iter_mut().find(|m| m.id == id) {
            Some(m) => {
                m.label = label.to_owned();
                true
            }
            None => false,
        }
    }

    /// Removes a marker added with [`add_marker`](Self::add_marker) and not
    /// yet written; returns false if there is none with that ID.
    pub fn remove_marker(&mut self, id: u32) -> bool {
        let before = self.markers.len();
        self.markers.retain(|m| m.id != id);
        self.markers.len() != before
    }

    /// Flushes (and syncs, if enabled) the audio, then rewrites the header
    /// sizes so the file is playable up to this point (NFR-04). Switches to
    /// RF64 if the file no longer fits RIFF's 32-bit sizes (NFR-05).
    pub fn update_header(&mut self) -> Result<()> {
        let mut out = self
            .out
            .take()
            .ok_or(WavError::Malformed("writer is finished"))?;
        let end = self.layout.data_start + self.data_bytes;
        let result = self
            .write_sizes(&mut out, end - 8)
            .and_then(|()| Ok(out.get_mut().seek(SeekFrom::Start(end))?));
        // Keep the sink even on error: the caller may retry or finish.
        self.out = Some(out);
        result?;
        self.last_update = Instant::now();
        Ok(())
    }

    /// Pads the data chunk, writes markers and the final header, syncs, and
    /// returns the sink.
    pub fn finish(mut self) -> Result<W> {
        self.finalize()?
            .ok_or(WavError::Malformed("writer is already finished"))
    }

    /// Finalizes the file at most once: the sink is taken out first, so a
    /// failed finish is not retried by `Drop` (which could append duplicate
    /// trailing chunks), and on failure the unwritten buffer is discarded so
    /// nothing more reaches the sink. The file then stays playable up to the
    /// last successful header update.
    fn finalize(&mut self) -> Result<Option<W>> {
        let Some(mut out) = self.out.take() else {
            return Ok(None);
        };
        match self.write_trailer(&mut out) {
            Ok(end) => {
                let mut sink = out.into_inner().map_err(|e| e.into_error())?;
                sink.seek(SeekFrom::Start(end))?;
                sink.sync()?;
                Ok(Some(sink))
            }
            Err(e) => {
                // Drop the sink without BufWriter's flush-on-drop.
                let _ = out.into_parts();
                Err(e)
            }
        }
    }

    /// Writes the pad byte, marker chunks and final sizes; returns the file end.
    fn write_trailer(&mut self, out: &mut BufWriter<W>) -> Result<u64> {
        let mut end = self.layout.data_start + self.data_bytes;
        if self.data_bytes % 2 == 1 {
            out.write_all(&[0])?;
            end += 1;
        }
        let mut chunks: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
        if !self.markers.is_empty() {
            chunks.push((b"cue ", cue_body(&self.markers)));
            chunks.push((b"LIST", adtl_body(&self.markers)));
        }
        if !self.info.is_empty() {
            chunks.push((b"LIST", info_body(&self.info)));
        }
        for (id, body) in chunks {
            out.write_all(id)?;
            out.write_all(&(body.len() as u32).to_le_bytes())?;
            out.write_all(&body)?;
            end += 8 + body.len() as u64;
            if body.len() % 2 == 1 {
                out.write_all(&[0])?;
                end += 1;
            }
        }
        self.write_sizes(out, end - 8)?;
        Ok(end)
    }

    /// Flushes buffered audio, optionally syncs, then writes all size fields
    /// for a RIFF payload of `riff_size` bytes.
    fn write_sizes(&mut self, out: &mut BufWriter<W>, riff_size: u64) -> Result<()> {
        out.flush()?;
        let sink = out.get_mut();
        if self.opts.sync_on_update {
            sink.sync()?;
        }
        let needs_rf64 = riff_size > u64::from(u32::MAX);
        if needs_rf64 && !self.rf64 {
            // In-place switch to RF64. Order matters for crash safety: the ds64
            // body is filled while the chunk is still named JUNK (ignored by
            // readers), then renamed, then the 32-bit sizes are set to the
            // "see ds64" marker and the RIFF ID is changed last.
            write_ds64(sink, riff_size, self.data_bytes, self.frames_written())?;
            put(sink, DS64_ID_POS, b"ds64")?;
            put(
                sink,
                self.layout.data_size_pos,
                &RF64_SIZE_MARKER.to_le_bytes(),
            )?;
            if let Some(pos) = self.layout.fact_value_pos {
                put(sink, pos, &RF64_SIZE_MARKER.to_le_bytes())?;
            }
            put(sink, 0, b"RF64")?;
            put(sink, RIFF_SIZE_POS, &RF64_SIZE_MARKER.to_le_bytes())?;
            self.rf64 = true;
        } else if self.rf64 {
            write_ds64(sink, riff_size, self.data_bytes, self.frames_written())?;
        } else {
            // Fits in 32 bits: checked above for riff_size, and the data and
            // sample counts are smaller than the RIFF payload.
            put(sink, RIFF_SIZE_POS, &(riff_size as u32).to_le_bytes())?;
            put(
                sink,
                self.layout.data_size_pos,
                &(self.data_bytes as u32).to_le_bytes(),
            )?;
            if let Some(pos) = self.layout.fact_value_pos {
                put(sink, pos, &(self.frames_written() as u32).to_le_bytes())?;
            }
        }
        sink.flush()?;
        Ok(())
    }

    /// Test hook: simulates the process dying. Buffered audio that was never
    /// flushed is lost and nothing is finalized.
    #[cfg(test)]
    pub(crate) fn simulate_crash(mut self) {
        if let Some(out) = self.out.take() {
            let (sink, _lost) = out.into_parts();
            drop(sink);
        }
    }
}

impl<W: WavSink> Drop for WavWriter<W> {
    fn drop(&mut self) {
        // Best effort: an error here cannot be reported, and the file is
        // still playable up to the last header update.
        let _ = self.finalize();
    }
}

/// Writes `bytes` at absolute offset `pos`.
fn put<S: Write + Seek>(sink: &mut S, pos: u64, bytes: &[u8]) -> io::Result<()> {
    sink.seek(SeekFrom::Start(pos))?;
    sink.write_all(bytes)
}

/// Body of a `LIST/INFO` chunk: `INFO`, then each tag as a chunk holding
/// a NUL-terminated string, padded to an even size.
fn info_body(tags: &[([u8; 4], String)]) -> Vec<u8> {
    let mut b = b"INFO".to_vec();
    for (id, value) in tags {
        let mut v = value.replace('\0', "").into_bytes();
        v.push(0);
        b.extend_from_slice(id);
        b.extend_from_slice(&(v.len() as u32).to_le_bytes());
        let odd = v.len() % 2 == 1;
        b.extend_from_slice(&v);
        if odd {
            b.push(0);
        }
    }
    b
}

fn write_ds64<S: Write + Seek>(sink: &mut S, riff: u64, data: u64, samples: u64) -> io::Result<()> {
    let mut body = [0u8; DS64_SIZE as usize];
    body[0..8].copy_from_slice(&riff.to_le_bytes());
    body[8..16].copy_from_slice(&data.to_le_bytes());
    body[16..24].copy_from_slice(&samples.to_le_bytes());
    // body[24..28]: table length 0.
    put(sink, DS64_BODY_POS, &body)
}

/// Builds the initial header (zero-length data) and the offsets of its
/// size fields.
fn build_header(spec: WavSpec, channels: u16, bext: &Bext) -> Result<(Vec<u8>, Layout)> {
    let bytes = spec.format.bytes_per_sample() * channels;
    let byte_rate = spec
        .sample_rate
        .checked_mul(u32::from(bytes))
        .ok_or(WavError::InvalidSpec("sample rate too high"))?;

    let mut h = Vec::with_capacity(720);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&0u32.to_le_bytes()); // set below
    h.extend_from_slice(b"WAVE");

    h.extend_from_slice(b"JUNK");
    h.extend_from_slice(&DS64_SIZE.to_le_bytes());
    h.resize(h.len() + DS64_SIZE as usize, 0);

    let (tag, fmt_size): (u16, u32) = match spec.format {
        SampleFormat::Pcm24 => (1, 16),
        SampleFormat::F32 => (3, 18),
    };
    h.extend_from_slice(b"fmt ");
    h.extend_from_slice(&fmt_size.to_le_bytes());
    h.extend_from_slice(&tag.to_le_bytes());
    h.extend_from_slice(&channels.to_le_bytes());
    h.extend_from_slice(&spec.sample_rate.to_le_bytes());
    h.extend_from_slice(&byte_rate.to_le_bytes());
    h.extend_from_slice(&bytes.to_le_bytes()); // block align
    h.extend_from_slice(&spec.format.bits_per_sample().to_le_bytes());

    let mut fact_value_pos = None;
    if spec.format == SampleFormat::F32 {
        h.extend_from_slice(&0u16.to_le_bytes()); // cbSize
        h.extend_from_slice(b"fact");
        h.extend_from_slice(&4u32.to_le_bytes());
        fact_value_pos = Some(h.len() as u64);
        h.extend_from_slice(&0u32.to_le_bytes());
    }

    h.extend_from_slice(b"bext");
    h.extend_from_slice(&(BEXT_SIZE as u32).to_le_bytes());
    let bext_body_pos = h.len() as u64;
    h.extend_from_slice(&bext.to_bytes());

    h.extend_from_slice(b"data");
    let data_size_pos = h.len() as u64;
    h.extend_from_slice(&0u32.to_le_bytes());
    let data_start = h.len() as u64;

    let riff_size = (data_start - 8) as u32;
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());

    Ok((
        h,
        Layout {
            fact_value_pos,
            bext_body_pos,
            data_size_pos,
            data_start,
        },
    ))
}
