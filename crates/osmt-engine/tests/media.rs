// SPDX-License-Identifier: GPL-3.0-or-later

//! Media conversion for play tracks (FR-31, Milestone 18): every supported
//! format decodes and resamples to the show's rate and matches the
//! reference signal within tolerance; channels and mono mix; originals
//! untouched; no media file overwritten; failures and cancels leave
//! nothing behind. Fixtures: tests/fixtures (make_fixtures.sh).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use osmt_engine::{
    convert, probe, ChannelChoice, ConvertRequest, EngineError, MediaEvent, MediaJob,
};
use osmt_wav::{SampleFormat, WavReader};

const RATE: u32 = 48_000;
const SECONDS: f64 = 0.5;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-media-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TestDir(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn request(src: &str, dir: &Path, channels: ChannelChoice) -> ConvertRequest {
    ConvertRequest {
        source: fixture(src),
        dir: dir.join("MyTour Media"),
        stem: "Tone".into(),
        sample_rate: RATE,
        channels,
    }
}

fn read(path: &Path) -> Vec<f32> {
    let mut r = WavReader::open(path).unwrap();
    assert_eq!(r.info().spec.sample_rate, RATE);
    assert_eq!(r.info().spec.format, SampleFormat::F32, "32-bit float");
    let mut v = vec![0.0; r.info().num_samples as usize];
    let n = r.read_f32(&mut v).unwrap();
    v.truncate(n);
    v
}

/// `amp * sin(2π f t)` at the show's rate.
fn tone(amp: f64, f: f64, n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| (amp * (2.0 * std::f64::consts::PI * f * i as f64 / f64::from(RATE)).sin()) as f32)
        .collect()
}

/// Error of `got` against `want`, in dB relative to `want`, over the middle
/// of the signal (edges excluded: resampler and codec edges), after shifting
/// `got` by the best lag within ±`max_lag` (codec delay).
fn error_db(got: &[f32], want: &[f32], max_lag: i64) -> (f64, i64) {
    let edge = 2048usize;
    let range = edge..want.len().saturating_sub(edge);
    let mut best = (f64::INFINITY, 0);
    for lag in -max_lag..=max_lag {
        let mut err = 0.0f64;
        let mut sig = 0.0f64;
        for i in range.clone() {
            let j = i as i64 + lag;
            let g = if j >= 0 && (j as usize) < got.len() {
                f64::from(got[j as usize])
            } else {
                0.0
            };
            let w = f64::from(want[i]);
            err += (g - w) * (g - w);
            sig += w * w;
        }
        let db = 10.0 * (err / sig).log10();
        if db < best.0 {
            best = (db, lag);
        }
    }
    best
}

fn hash(path: &Path) -> (u64, Vec<u8>) {
    let b = std::fs::read(path).unwrap();
    (b.len() as u64, b)
}

#[test]
fn every_format_decodes_and_resamples_to_the_reference() {
    let n = (SECONDS * f64::from(RATE)) as usize;
    let left = tone(0.5, 440.0, n);
    let right = tone(0.25, 1000.0, n);
    // (file, lossless?): lossless formats are compared sample-aligned and
    // tightly; lossy ones after finding the codec's delay, more loosely.
    for (file, lossless) in [
        ("tone.wav", true),
        ("tone.aiff", true),
        ("tone.flac", true),
        ("tone.mp3", false),
        ("tone.ogg", false),
        ("tone.m4a", false),
    ] {
        let dir = TestDir::new("formats");
        let before = hash(&fixture(file));
        let info = probe(&fixture(file)).unwrap();
        assert_eq!(info.sample_rate, 44_100, "{file}");
        assert_eq!(info.channels, 2, "{file}");

        let cancel = AtomicBool::new(false);
        let mut reports = 0;
        let c = convert(
            &request(file, &dir.0, ChannelChoice::Channel(0)),
            &cancel,
            |_, _| reports += 1,
        )
        .unwrap();
        assert!(reports >= 1, "{file}: progress");
        assert_eq!(c.path, dir.0.join("MyTour Media").join("Tone.wav"));
        let got = read(&c.path);
        assert_eq!(got.len() as u64, c.frames);
        // Measured: MP3 about -30 dB, Vorbis -41 dB, AAC -25 dB (its 1 kHz
        // channel at -12 dBFS over only 0.5 s is the weakest), so -20 dB for
        // lossy formats catches a wrong channel, rate or gain with margin.
        let (max_lag, limit_db) = if lossless { (0, -60.0) } else { (3000, -20.0) };
        // Lossy codecs may add or drop a little at the ends.
        let len_slack = if lossless { 2 } else { 3000 };
        assert!(
            (got.len() as i64 - n as i64).abs() <= len_slack,
            "{file}: {} frames, want {n}",
            got.len()
        );
        let (db, lag) = error_db(&got, &left, max_lag);
        assert!(db < limit_db, "{file} left: {db:.1} dB at lag {lag}");

        // The right channel, and the mono mix.
        let c = convert(
            &request(file, &dir.0, ChannelChoice::Channel(1)),
            &cancel,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(c.path, dir.0.join("MyTour Media").join("Tone 2.wav"));
        let (db, lag) = error_db(&read(&c.path), &right, max_lag);
        assert!(db < limit_db, "{file} right: {db:.1} dB at lag {lag}");
        let c = convert(
            &request(file, &dir.0, ChannelChoice::MonoMix),
            &cancel,
            |_, _| {},
        )
        .unwrap();
        let mix: Vec<f32> = left
            .iter()
            .zip(&right)
            .map(|(l, r)| (l + r) / 2.0)
            .collect();
        let (db, lag) = error_db(&read(&c.path), &mix, max_lag);
        assert!(db < limit_db, "{file} mix: {db:.1} dB at lag {lag}");

        assert_eq!(hash(&fixture(file)), before, "{file}: original untouched");
    }
}

#[test]
fn a_file_at_the_show_rate_is_copied_sample_exact() {
    let dir = TestDir::new("same-rate");
    let c = convert(
        &request("tone48-mono.wav", &dir.0, ChannelChoice::MonoMix),
        &AtomicBool::new(false),
        |_, _| {},
    )
    .unwrap();
    assert_eq!(c.source.channels, 1);
    let got = read(&c.path);
    let mut r = WavReader::open(fixture("tone48-mono.wav")).unwrap();
    let mut want = vec![0.0; r.info().num_samples as usize];
    r.read_f32(&mut want).unwrap();
    assert_eq!(got, want);
}

#[test]
fn existing_media_is_never_overwritten() {
    let dir = TestDir::new("names");
    let media = dir.0.join("MyTour Media");
    std::fs::create_dir_all(&media).unwrap();
    std::fs::write(media.join("Tone.wav"), b"someone's file").unwrap();
    let c = convert(
        &request("tone.flac", &dir.0, ChannelChoice::MonoMix),
        &AtomicBool::new(false),
        |_, _| {},
    )
    .unwrap();
    assert_eq!(c.path, media.join("Tone 2.wav"));
    assert_eq!(
        std::fs::read(media.join("Tone.wav")).unwrap(),
        b"someone's file"
    );
}

#[test]
fn failures_and_cancels_leave_nothing_behind() {
    let dir = TestDir::new("fail");
    let media = dir.0.join("MyTour Media");
    // Not audio.
    let junk = dir.0.join("notes.mp3");
    std::fs::write(&junk, b"this is not an mp3 file at all").unwrap();
    let e = convert(
        &ConvertRequest {
            source: junk,
            ..request("tone.wav", &dir.0, ChannelChoice::MonoMix)
        },
        &AtomicBool::new(false),
        |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(e, EngineError::Media(_)), "{e}");
    // A channel the file does not have.
    let e = convert(
        &request("tone.wav", &dir.0, ChannelChoice::Channel(2)),
        &AtomicBool::new(false),
        |_, _| {},
    )
    .unwrap_err();
    assert!(e.to_string().contains("2 channels"), "{e}");
    // Cancelled before it starts.
    let e = convert(
        &request("tone.flac", &dir.0, ChannelChoice::MonoMix),
        &AtomicBool::new(true),
        |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(e, EngineError::MediaCancelled));
    let left: Vec<_> = std::fs::read_dir(&media)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");

    // On a thread: progress, then the result.
    let job = MediaJob::start(request("tone.m4a", &dir.0, ChannelChoice::MonoMix)).unwrap();
    match job.wait(Duration::from_secs(30)) {
        Some(MediaEvent::Done(c)) => assert!(c.path.exists()),
        e => panic!("{e:?}"),
    }
}
