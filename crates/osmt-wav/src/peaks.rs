// SPDX-License-Identifier: GPL-3.0-or-later

//! Waveform peak cache (`.peaks` files, FR-12, NFR-10).
//!
//! A peak is the (min, max) of a block of [`SAMPLES_PER_PEAK`] samples, as
//! 16-bit values (full scale = ±32767). The last block may be shorter.
//! Coarser zoom levels are computed in memory with [`Peaks::downsample`].
//!
//! File layout (little-endian):
//!
//! ```text
//! 0   8  magic "OSMTPEAK"
//! 8   4  version (1)
//! 12  4  samples per peak
//! 16  4  sample rate
//! 20  8  number of source samples covered; u64::MAX while still being written
//! 28  4  reserved (0)
//! 32  …  peaks: (min i16, max i16) per block
//! ```
//!
//! The file is only a cache: [`read_peaks`] rejects anything incomplete or
//! inconsistent, and the caller rebuilds it from the WAV with
//! [`peaks_from_wav`].

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::{Result, WavError};
use crate::reader::WavReader;

/// Samples summarized by one peak.
pub const SAMPLES_PER_PEAK: u32 = 1024;
/// File extension of peak files, without the dot.
pub const PEAKS_EXTENSION: &str = "peaks";

const MAGIC: &[u8; 8] = b"OSMTPEAK";
const VERSION: u32 = 1;
const HEADER_LEN: u64 = 32;
const SAMPLES_POS: u64 = 20;
const INCOMPLETE: u64 = u64::MAX;

/// One waveform peak: min and max of a block, scaled to ±32767.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Peak {
    /// Smallest sample in the block.
    pub min: i16,
    /// Largest sample in the block.
    pub max: i16,
}

impl Peak {
    fn to_bytes(self) -> [u8; 4] {
        let [a, b] = self.min.to_le_bytes();
        let [c, d] = self.max.to_le_bytes();
        [a, b, c, d]
    }
}

fn to_i16(s: f32) -> i16 {
    if s.is_nan() {
        0
    } else {
        (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
    }
}

/// Builds peaks from a stream of samples, one block at a time.
#[derive(Debug, Clone)]
pub struct PeakBuilder {
    samples_per_peak: u32,
    count: u32,
    min: f32,
    max: f32,
}

impl Default for PeakBuilder {
    fn default() -> Self {
        Self::new(SAMPLES_PER_PEAK)
    }
}

impl PeakBuilder {
    /// A builder summarizing `samples_per_peak` samples per peak.
    pub fn new(samples_per_peak: u32) -> Self {
        PeakBuilder {
            samples_per_peak: samples_per_peak.max(1),
            count: 0,
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
        }
    }

    /// Adds samples; calls `out` for every completed peak.
    pub fn push(&mut self, samples: &[f32], mut out: impl FnMut(Peak)) {
        for &s in samples {
            let s = if s.is_nan() { 0.0 } else { s };
            self.min = self.min.min(s);
            self.max = self.max.max(s);
            self.count += 1;
            if self.count == self.samples_per_peak {
                out(self.take());
            }
        }
    }

    /// Emits the last, partial peak if any samples are pending.
    pub fn finish(&mut self) -> Option<Peak> {
        (self.count > 0).then(|| self.take())
    }

    fn take(&mut self) -> Peak {
        let p = Peak {
            min: to_i16(self.min),
            max: to_i16(self.max),
        };
        self.count = 0;
        self.min = f32::INFINITY;
        self.max = f32::NEG_INFINITY;
        p
    }
}

/// Peaks of one source file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Peaks {
    /// Samples summarized per peak.
    pub samples_per_peak: u32,
    /// Sample rate of the source.
    pub sample_rate: u32,
    /// Number of source samples covered.
    pub samples: u64,
    /// The peaks, in time order.
    pub peaks: Vec<Peak>,
}

impl Peaks {
    /// A coarser level combining `factor` peaks into one (for zoomed-out views).
    pub fn downsample(&self, factor: u32) -> Peaks {
        let factor = factor.max(1) as usize;
        Peaks {
            samples_per_peak: self.samples_per_peak.saturating_mul(factor as u32),
            sample_rate: self.sample_rate,
            samples: self.samples,
            peaks: self
                .peaks
                .chunks(factor)
                .map(|c| Peak {
                    min: c.iter().map(|p| p.min).min().unwrap_or(0),
                    max: c.iter().map(|p| p.max).max().unwrap_or(0),
                })
                .collect(),
        }
    }
}

/// Number of peaks covering `samples` samples.
pub fn peak_count(samples: u64, samples_per_peak: u32) -> u64 {
    samples.div_ceil(u64::from(samples_per_peak.max(1)))
}

/// Appends peaks to a new `.peaks` file while recording.
#[derive(Debug)]
pub struct PeakFileWriter {
    out: BufWriter<File>,
}

impl PeakFileWriter {
    /// Creates a new peak file (never overwrites; fails with
    /// [`WavError::AlreadyExists`]). The header is marked incomplete until
    /// [`finish`](Self::finish).
    pub fn create_new(path: impl AsRef<Path>, sample_rate: u32) -> Result<Self> {
        let path = path.as_ref();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => WavError::AlreadyExists(path.to_path_buf()),
                _ => WavError::Io(e),
            })?;
        let mut out = BufWriter::new(file);
        out.write_all(&header(SAMPLES_PER_PEAK, sample_rate, INCOMPLETE))?;
        Ok(PeakFileWriter { out })
    }

    /// Appends peaks.
    pub fn append(&mut self, peaks: &[Peak]) -> Result<()> {
        for p in peaks {
            self.out.write_all(&p.to_bytes())?;
        }
        Ok(())
    }

    /// Marks the file complete for `samples` source samples.
    pub fn finish(mut self, samples: u64) -> Result<()> {
        self.out.flush()?;
        let f = self.out.get_mut();
        f.seek(SeekFrom::Start(SAMPLES_POS))?;
        f.write_all(&samples.to_le_bytes())?;
        f.flush()?;
        Ok(())
    }
}

fn header(samples_per_peak: u32, sample_rate: u32, samples: u64) -> [u8; HEADER_LEN as usize] {
    let mut h = [0u8; HEADER_LEN as usize];
    h[0..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h[12..16].copy_from_slice(&samples_per_peak.to_le_bytes());
    h[16..20].copy_from_slice(&sample_rate.to_le_bytes());
    h[20..28].copy_from_slice(&samples.to_le_bytes());
    h
}

/// Writes a complete peak file (e.g. after rebuilding from a WAV). Fails if
/// the file exists; delete a stale cache file first.
pub fn write_peaks(path: impl AsRef<Path>, peaks: &Peaks) -> Result<()> {
    let mut w = PeakFileWriter::create_new(path, peaks.sample_rate)?;
    w.append(&peaks.peaks)?;
    w.finish(peaks.samples)
}

/// Reads a peak file and checks it against the WAV it caches: version,
/// sample count and length must match, else the cache is stale and an error
/// is returned (rebuild with [`peaks_from_wav`]).
pub fn read_peaks(path: impl AsRef<Path>, expected_samples: u64) -> Result<Peaks> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    if bytes.len() < HEADER_LEN as usize || &bytes[0..8] != MAGIC {
        return Err(WavError::Malformed("not a peak file"));
    }
    let u32_at =
        |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    if u32_at(8) != VERSION {
        return Err(WavError::Unsupported(format!(
            "peak file version {}",
            u32_at(8)
        )));
    }
    let samples_per_peak = u32_at(12);
    let sample_rate = u32_at(16);
    let mut s = [0u8; 8];
    s.copy_from_slice(&bytes[20..28]);
    let samples = u64::from_le_bytes(s);
    if samples == INCOMPLETE {
        return Err(WavError::Malformed("peak file incomplete"));
    }
    if samples != expected_samples || samples_per_peak == 0 {
        return Err(WavError::Malformed("peak file does not match its WAV"));
    }
    let body = &bytes[HEADER_LEN as usize..];
    if body.len() as u64 != peak_count(samples, samples_per_peak) * 4 {
        return Err(WavError::Malformed("peak file has the wrong length"));
    }
    let peaks = body
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| Peak {
            min: i16::from_le_bytes([c[0], c[1]]),
            max: i16::from_le_bytes([c[2], c[3]]),
        })
        .collect();
    Ok(Peaks {
        samples_per_peak,
        sample_rate,
        samples,
        peaks,
    })
}

/// Computes peaks by reading a whole WAV file (background rebuild).
pub fn peaks_from_wav(path: impl AsRef<Path>) -> Result<Peaks> {
    let mut r = WavReader::open(path)?;
    let info = r.info().clone();
    let mut builder = PeakBuilder::default();
    let mut peaks = Vec::with_capacity(peak_count(info.num_samples, SAMPLES_PER_PEAK) as usize);
    let mut buf = vec![0f32; 64 * SAMPLES_PER_PEAK as usize];
    loop {
        let n = r.read_f32(&mut buf)?;
        if n == 0 {
            break;
        }
        builder.push(&buf[..n], |p| peaks.push(p));
    }
    peaks.extend(builder.finish());
    Ok(Peaks {
        samples_per_peak: SAMPLES_PER_PEAK,
        sample_rate: info.spec.sample_rate,
        samples: info.num_samples,
        peaks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestDir;

    #[test]
    fn builder_blocks_and_partial_tail() {
        let mut b = PeakBuilder::new(4);
        let mut out = Vec::new();
        b.push(&[0.0, 0.5, -0.25, 1.5, 0.1, f32::NAN], |p| out.push(p));
        assert_eq!(
            out,
            [Peak {
                min: -8192,
                max: 32767
            }]
        );
        assert_eq!(b.finish(), Some(Peak { min: 0, max: 3277 }));
        assert_eq!(b.finish(), None);
    }

    #[test]
    fn downsample_combines() {
        let p = Peaks {
            samples_per_peak: 10,
            sample_rate: 48_000,
            samples: 25,
            peaks: vec![
                Peak { min: -1, max: 1 },
                Peak { min: -5, max: 2 },
                Peak { min: 0, max: 9 },
            ],
        };
        let d = p.downsample(2);
        assert_eq!(d.samples_per_peak, 20);
        assert_eq!(d.peaks, [Peak { min: -5, max: 2 }, Peak { min: 0, max: 9 }]);
    }

    #[test]
    fn file_round_trip_and_staleness_checks() {
        let dir = TestDir::new("peaks");
        let path = dir.file("a.peaks");
        let peaks = Peaks {
            samples_per_peak: SAMPLES_PER_PEAK,
            sample_rate: 48_000,
            samples: 2049,
            peaks: vec![Peak { min: -3, max: 4 }; 3],
        };
        write_peaks(&path, &peaks).unwrap();
        assert_eq!(read_peaks(&path, 2049).unwrap(), peaks);
        assert!(read_peaks(&path, 2048).is_err(), "sample count mismatch");
        assert!(matches!(
            write_peaks(&path, &peaks),
            Err(WavError::AlreadyExists(_))
        ));

        // Unfinished (crash while recording): rejected.
        let path2 = dir.file("b.peaks");
        let mut w = PeakFileWriter::create_new(&path2, 48_000).unwrap();
        w.append(&peaks.peaks).unwrap();
        drop(w);
        assert!(read_peaks(&path2, 2049).is_err());

        // Truncated body: rejected.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 2);
        let path3 = dir.file("c.peaks");
        std::fs::write(&path3, bytes).unwrap();
        assert!(read_peaks(&path3, 2049).is_err());
    }
}
