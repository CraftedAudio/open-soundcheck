// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 2 acceptance tests: hound round-trip, crash safety (NFR-04),
//! RF64 (NFR-05), markers (FR-10), bext and never-overwrite.

use std::io::{Cursor, Seek, SeekFrom};
use std::time::{Duration, UNIX_EPOCH};

use crate::test_util::{SparseSink, TestDir};
use crate::writer::{DS64_BODY_POS, DS64_ID_POS, DS64_SIZE};
use crate::*;

const RATE: u32 = 48_000;

fn spec(format: SampleFormat) -> WavSpec {
    WavSpec {
        sample_rate: RATE,
        format,
    }
}

fn bext() -> Bext {
    Bext::new(
        "Vocal Mic take 003",
        123_456,
        UNIX_EPOCH + Duration::from_secs(1_796_500_873),
    )
}

/// Options with no automatic header updates, so tests control them.
fn manual() -> WriterOptions {
    WriterOptions {
        header_interval: Duration::MAX,
        ..WriterOptions::default()
    }
}

/// A deterministic signal exactly representable in 24-bit PCM, covering both
/// extremes: value `i` is a sample counter scaled into 24-bit steps.
fn pcm24_signal(n: usize) -> Vec<f32> {
    let mut v: Vec<f32> = (0..n)
        .map(|i| pcm24_to_f32((i as i32 * 7919) % PCM24_MAX - 4_000_000))
        .collect();
    if n >= 2 {
        v[0] = -1.0;
        v[1] = pcm24_to_f32(PCM24_MAX);
    }
    v
}

fn f32_signal(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| ((i as f32) * 0.001).sin() * 1.25 + if i % 97 == 0 { -3.5 } else { 0.0 })
        .collect()
}

fn write_file(path: &std::path::Path, format: SampleFormat, samples: &[f32]) {
    let mut w = WavWriter::create_new(path, spec(format), &bext(), manual()).unwrap();
    w.write_samples(samples).unwrap();
    w.finish().unwrap();
}

fn read_all(path: &std::path::Path) -> (WavInfo, Vec<f32>) {
    let mut r = WavReader::open(path).unwrap();
    let mut out = vec![0.0; r.info().num_samples as usize];
    assert_eq!(r.read_f32(&mut out).unwrap(), out.len());
    (r.info().clone(), out)
}

// ---------------------------------------------------------------- round trip

#[test]
fn pcm24_round_trips_through_hound_sample_exact() {
    let dir = TestDir::new("pcm24");
    let path = dir.file("Kick In_001.wav");
    let signal = pcm24_signal(100_001); // odd length: exercises the pad byte
    write_file(&path, SampleFormat::Pcm24, &signal);

    let mut r = hound::WavReader::open(&path).unwrap();
    let s = r.spec();
    assert_eq!(s.channels, 1);
    assert_eq!(s.sample_rate, RATE);
    assert_eq!(s.bits_per_sample, 24);
    assert_eq!(s.sample_format, hound::SampleFormat::Int);
    let got: Vec<i32> = r.samples::<i32>().map(|x| x.unwrap()).collect();
    let want: Vec<i32> = signal.iter().map(|&x| f32_to_pcm24(x)).collect();
    assert_eq!(got, want);
    assert_eq!(std::fs::metadata(&path).unwrap().len() % 2, 0);
}

#[test]
fn f32_round_trips_through_hound_bit_exact() {
    let dir = TestDir::new("f32");
    let path = dir.file("Snare_001.wav");
    let signal = f32_signal(50_000);
    write_file(&path, SampleFormat::F32, &signal);

    let mut r = hound::WavReader::open(&path).unwrap();
    assert_eq!(r.spec().bits_per_sample, 32);
    assert_eq!(r.spec().sample_format, hound::SampleFormat::Float);
    let got: Vec<u32> = r.samples::<f32>().map(|x| x.unwrap().to_bits()).collect();
    let want: Vec<u32> = signal.iter().map(|x| x.to_bits()).collect();
    assert_eq!(got, want);
}

#[test]
fn own_reader_round_trips_and_seeks() {
    let dir = TestDir::new("reader");
    for (format, signal) in [
        (SampleFormat::Pcm24, pcm24_signal(30_001)),
        (SampleFormat::F32, f32_signal(30_001)),
    ] {
        let path = dir.file(&format!("{format:?}.wav"));
        write_file(&path, format, &signal);
        let (info, got) = read_all(&path);
        assert_eq!(info.spec, spec(format));
        assert!(!info.rf64);
        assert_eq!(got, signal);

        let mut r = WavReader::open(&path).unwrap();
        r.seek(12_345).unwrap();
        let mut buf = [0.0f32; 10];
        assert_eq!(r.read_f32(&mut buf).unwrap(), 10);
        assert_eq!(&buf[..], &signal[12_345..12_355]);
        r.seek(u64::MAX).unwrap();
        assert_eq!(r.read_f32(&mut buf).unwrap(), 0);
    }
}

#[test]
fn reader_rejects_unsupported_files() {
    let dir = TestDir::new("unsupported");
    let path = dir.file("stereo16.wav");
    let hs = hound::WavSpec {
        channels: 2,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(&path, hs).unwrap();
    w.write_sample(0i16).unwrap();
    w.write_sample(0i16).unwrap();
    w.finalize().unwrap();
    assert!(matches!(
        WavReader::open(&path),
        Err(WavError::Unsupported(_))
    ));
    assert!(matches!(
        WavReader::new(Cursor::new(b"not a wav file".to_vec())),
        Err(WavError::Malformed(_))
    ));
}

// ------------------------------------------------------------- never overwrite

#[test]
fn never_overwrites_an_existing_file() {
    let dir = TestDir::new("exists");
    let path = dir.file("Vocal_001.wav");
    std::fs::write(&path, b"precious audio").unwrap();
    let err = WavWriter::create_new(&path, spec(SampleFormat::Pcm24), &bext(), manual());
    assert!(matches!(err, Err(WavError::AlreadyExists(p)) if p == path));
    assert_eq!(std::fs::read(&path).unwrap(), b"precious audio");
}

// ---------------------------------------------------------------- layout/bext

#[test]
fn small_file_is_riff_with_reserved_junk_and_bext() {
    let dir = TestDir::new("layout");
    let path = dir.file("a.wav");
    write_file(&path, SampleFormat::Pcm24, &pcm24_signal(1000));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize,
        bytes.len() - 8
    );
    let j = DS64_ID_POS as usize;
    assert_eq!(&bytes[j..j + 4], b"JUNK");
    assert_eq!(&bytes[j + 4..j + 8], &DS64_SIZE.to_le_bytes());
    assert!(bytes[DS64_BODY_POS as usize..j + 8 + DS64_SIZE as usize]
        .iter()
        .all(|&b| b == 0));

    let (info, _) = read_all(&path);
    let b = info.bext.unwrap();
    assert_eq!(b, bext());
    assert_eq!(b.description, "Vocal Mic take 003");
    assert_eq!(b.originator, "Open Soundcheck MT");
    assert_eq!(b.origination_date, "2026-12-05");
    assert_eq!(b.origination_time, "20:01:13");
    assert_eq!(b.time_reference, 123_456);
}

#[test]
fn bext_time_reference_above_32_bits() {
    let dir = TestDir::new("timeref");
    let path = dir.file("a.wav");
    let mut b = bext();
    b.time_reference = (1u64 << 32) + 99; // > 24 h at 48 kHz
    let mut w = WavWriter::create_new(&path, spec(SampleFormat::F32), &b, manual()).unwrap();
    w.write_samples(&[0.5]).unwrap();
    w.finish().unwrap();
    assert_eq!(
        read_all(&path).0.bext.unwrap().time_reference,
        (1u64 << 32) + 99
    );
}

// ------------------------------------------------------------------- markers

#[test]
fn markers_round_trip_and_hound_still_reads() {
    let dir = TestDir::new("markers");
    let path = dir.file("m.wav");
    let signal = pcm24_signal(48_001);
    let mut w = WavWriter::create_new(&path, spec(SampleFormat::Pcm24), &bext(), manual()).unwrap();
    w.write_samples(&signal).unwrap();
    let markers = vec![
        Marker {
            id: 1,
            position: 0,
            label: "Intro".into(),
        },
        Marker {
            id: 2,
            position: 24_000,
            label: "Song 1".into(),
        },
        Marker {
            id: 9,
            position: 48_000,
            label: "Ünïcode ✓".into(),
        },
    ];
    for m in &markers {
        w.add_marker(m.clone()).unwrap();
    }
    assert!(matches!(
        w.add_marker(Marker {
            id: 3,
            position: 1 << 32,
            label: String::new()
        }),
        Err(WavError::MarkerOutOfRange(_))
    ));
    w.finish().unwrap();

    let (info, got) = read_all(&path);
    assert_eq!(info.markers, markers);
    assert_eq!(got, signal);

    let mut r = hound::WavReader::open(&path).unwrap();
    assert_eq!(r.samples::<i32>().count(), signal.len());
}

#[test]
fn markers_renamed_or_removed_before_finish() {
    let dir = TestDir::new("marker-edit");
    let path = dir.file("m.wav");
    let signal = pcm24_signal(4_800);
    let mut w = WavWriter::create_new(&path, spec(SampleFormat::Pcm24), &bext(), manual()).unwrap();
    w.write_samples(&signal).unwrap();
    for (id, label) in [(1, "Marker 1"), (2, "Marker 2"), (3, "Marker 3")] {
        w.add_marker(Marker {
            id,
            position: u64::from(id) * 100,
            label: label.into(),
        })
        .unwrap();
    }
    assert!(w.rename_marker(2, "Guitar solo"));
    assert!(w.remove_marker(3));
    assert!(!w.rename_marker(3, "gone"));
    assert!(!w.remove_marker(7));
    w.finish().unwrap();

    let (info, got) = read_all(&path);
    let labels: Vec<_> = info
        .markers
        .iter()
        .map(|m| (m.id, m.label.as_str()))
        .collect();
    assert_eq!(labels, [(1, "Marker 1"), (2, "Guitar solo")]);
    assert_eq!(got, signal);
}

#[test]
fn drop_without_finish_still_finalizes() {
    let dir = TestDir::new("drop");
    let path = dir.file("d.wav");
    let signal = pcm24_signal(5_000);
    {
        let mut w =
            WavWriter::create_new(&path, spec(SampleFormat::Pcm24), &bext(), manual()).unwrap();
        w.write_samples(&signal).unwrap();
        w.add_marker(Marker {
            id: 1,
            position: 100,
            label: "M".into(),
        })
        .unwrap();
    }
    let (info, got) = read_all(&path);
    assert_eq!(got, signal);
    assert_eq!(info.markers.len(), 1);
}

/// A sink that starts failing every write once `fail` is set, counting attempts.
struct FailingSink {
    inner: Cursor<Vec<u8>>,
    fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl std::io::Write for FailingSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        use std::sync::atomic::Ordering::SeqCst;
        if self.fail.load(SeqCst) {
            self.failed_writes.fetch_add(1, SeqCst);
            return Err(std::io::Error::other("disk full"));
        }
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl std::io::Seek for FailingSink {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

impl WavSink for FailingSink {}

#[test]
fn failed_finish_is_not_retried_by_drop() {
    use std::sync::atomic::Ordering::SeqCst;
    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let failed_writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sink = FailingSink {
        inner: Cursor::new(Vec::new()),
        fail: fail.clone(),
        failed_writes: failed_writes.clone(),
    };
    let mut w = WavWriter::new(sink, spec(SampleFormat::Pcm24), &bext(), manual()).unwrap();
    w.write_samples(&pcm24_signal(101)).unwrap();
    w.add_marker(Marker {
        id: 1,
        position: 0,
        label: "A".into(),
    })
    .unwrap();
    fail.store(true, SeqCst);
    assert!(w.finish().is_err());
    // finish() consumed and dropped the writer; Drop must not try again.
    assert_eq!(failed_writes.load(SeqCst), 1);
}

// --------------------------------------------------------- crash safety NFR-04

#[test]
fn crash_leaves_file_readable_up_to_last_header_update() {
    let dir = TestDir::new("crash");
    for format in [SampleFormat::Pcm24, SampleFormat::F32] {
        let path = dir.file(&format!("crash-{format:?}.wav"));
        let opts = WriterOptions {
            buffer_bytes: 4096,
            ..manual()
        };
        let mut w = WavWriter::create_new(&path, spec(format), &bext(), opts).unwrap();
        let before = pcm24_signal(10_001);
        w.write_samples(&before).unwrap();
        w.update_header().unwrap();
        // Written after the last header update: much of it reaches the file
        // (small buffer) but the header does not cover it.
        w.write_samples(&pcm24_signal(20_000)).unwrap();
        w.simulate_crash();

        assert!(std::fs::metadata(&path).unwrap().len() > 10_001 * 3 + 20_000);
        let mut h = hound::WavReader::open(&path).unwrap();
        let got: Vec<f32> = match format {
            SampleFormat::Pcm24 => h
                .samples::<i32>()
                .map(|x| pcm24_to_f32(x.unwrap()))
                .collect(),
            SampleFormat::F32 => h.samples::<f32>().map(|x| x.unwrap()).collect(),
        };
        assert_eq!(got, before, "hound, {format:?}");
        assert_eq!(read_all(&path).1, before, "own reader, {format:?}");
    }
}

#[test]
fn crash_before_any_update_leaves_valid_empty_file() {
    let dir = TestDir::new("crash0");
    let path = dir.file("c.wav");
    let mut w = WavWriter::create_new(&path, spec(SampleFormat::Pcm24), &bext(), manual()).unwrap();
    w.write_samples(&pcm24_signal(1000)).unwrap();
    w.simulate_crash();
    let h = hound::WavReader::open(&path).unwrap();
    assert_eq!(h.len(), 0);
    assert_eq!(read_all(&path).0.num_samples, 0);
}

#[test]
fn header_is_rewritten_periodically() {
    assert_eq!(
        WriterOptions::default().header_interval,
        Duration::from_secs(5)
    );
    assert!(WriterOptions::default().sync_on_update);

    let dir = TestDir::new("periodic");
    let path = dir.file("p.wav");
    let opts = WriterOptions {
        header_interval: Duration::ZERO, // every write call
        ..WriterOptions::default()
    };
    let mut w = WavWriter::create_new(&path, spec(SampleFormat::Pcm24), &bext(), opts).unwrap();
    let signal = pcm24_signal(9_000);
    for block in signal.chunks(1000) {
        w.write_samples(block).unwrap();
    }
    w.simulate_crash();
    assert_eq!(read_all(&path).1, signal);
}

#[test]
fn header_update_syncs_before_rewriting() {
    let mut w = WavWriter::new(
        SparseSink::default(),
        spec(SampleFormat::F32),
        &bext(),
        manual(),
    )
    .unwrap();
    w.write_samples(&[0.25; 100]).unwrap();
    w.update_header().unwrap();
    w.update_header().unwrap();
    let sink = w.finish().unwrap();
    assert_eq!(sink.syncs, 4); // two updates, final header, final sync
}

// ------------------------------------------------------------------ RF64 NFR-05

#[test]
fn rf64_switch_past_4_gib_writes_valid_ds64() {
    const BLOCK: usize = 1 << 20;
    let zeros = vec![0.0f32; BLOCK];
    let mut w = WavWriter::new(
        SparseSink::default(),
        spec(SampleFormat::F32),
        &bext(),
        manual(),
    )
    .unwrap();

    let head = f32_signal(1000);
    w.write_samples(&head).unwrap();
    // Up to just under 4 GiB of audio: still plain RIFF.
    let target_riff = (1u64 << 32) - 64 * 1024;
    while (w.data_bytes() + (BLOCK as u64) * 4) < target_riff {
        w.write_samples(&zeros).unwrap();
    }
    w.update_header().unwrap();
    assert!(!w.is_rf64());

    // Cross 4 GiB.
    for _ in 0..2 {
        w.write_samples(&zeros).unwrap();
    }
    w.update_header().unwrap();
    assert!(w.is_rf64());
    let tail = f32_signal(1001);
    w.write_samples(&tail).unwrap();
    w.add_marker(Marker {
        id: 5,
        position: w.samples_written() - 1,
        label: "End".into(),
    })
    .unwrap();
    let samples = w.samples_written();
    let data_bytes = w.data_bytes();
    assert!(data_bytes > u64::from(u32::MAX));
    let mut sink = w.finish().unwrap();
    let len = sink.len();

    let u32_at =
        |s: &mut SparseSink, p: u64| u32::from_le_bytes(s.bytes_at(p, 4).try_into().unwrap());
    let u64_at =
        |s: &mut SparseSink, p: u64| u64::from_le_bytes(s.bytes_at(p, 8).try_into().unwrap());
    assert_eq!(sink.bytes_at(0, 4), b"RF64");
    assert_eq!(u32_at(&mut sink, 4), u32::MAX);
    assert_eq!(sink.bytes_at(DS64_ID_POS, 4), b"ds64");
    assert_eq!(u32_at(&mut sink, DS64_ID_POS + 4), DS64_SIZE);
    assert_eq!(u64_at(&mut sink, DS64_BODY_POS), len - 8, "ds64 riff size");
    assert_eq!(
        u64_at(&mut sink, DS64_BODY_POS + 8),
        data_bytes,
        "ds64 data size"
    );
    assert_eq!(
        u64_at(&mut sink, DS64_BODY_POS + 16),
        samples,
        "ds64 sample count"
    );
    assert_eq!(
        u32_at(&mut sink, DS64_BODY_POS + 24),
        0,
        "ds64 table length"
    );

    sink.seek(SeekFrom::Start(0)).unwrap();
    let mut r = WavReader::new(sink).unwrap();
    let info = r.info().clone();
    assert!(info.rf64);
    assert_eq!(info.num_samples, samples);
    assert_eq!(info.bext, Some(bext()));
    assert_eq!(info.markers.len(), 1);
    assert_eq!(info.markers[0].position, samples - 1);

    let mut buf = vec![0.0; head.len()];
    r.read_f32(&mut buf).unwrap();
    assert_eq!(buf, head);
    r.seek(samples - tail.len() as u64).unwrap();
    let mut buf = vec![0.0; tail.len() + 10];
    assert_eq!(r.read_f32(&mut buf).unwrap(), tail.len());
    assert_eq!(&buf[..tail.len()], &tail[..]);
}

#[test]
fn bext_can_be_rewritten_in_place_after_writing() {
    let dir = TestDir::new("bextupdate");
    let path = dir.file("pre.wav");
    let signal = pcm24_signal(3001);
    let mut w = WavWriter::create_new(&path, spec(SampleFormat::Pcm24), &Bext::default(), manual())
        .unwrap();
    w.write_samples(&signal[..1000]).unwrap();
    let mut b = bext();
    b.time_reference = 987_654_321;
    w.update_bext(&b).unwrap();
    w.write_samples(&signal[1000..]).unwrap();
    w.finish().unwrap();
    let (info, got) = read_all(&path);
    assert_eq!(info.bext, Some(b));
    assert_eq!(got, signal);
    let mut h = hound::WavReader::open(&path).unwrap();
    assert_eq!(h.samples::<i32>().count(), 3001);
}

#[test]
fn stereo_file_with_info_tags_round_trips_through_hound() {
    let dir = TestDir::new("stereo");
    let path = dir.file("mix.wav");
    let frames = 1001;
    let sig = pcm24_signal(2 * frames);
    let mut w = WavWriter::create_new_multi(&path, spec(SampleFormat::Pcm24), 2, &bext(), manual())
        .unwrap();
    w.set_info(&[
        (*b"INAM", "Opener".into()),
        (*b"IPRD", "Tour 2026-12-09".into()),
        (*b"ICMT", String::new()),
    ]);
    w.write_samples(&sig).unwrap();
    assert_eq!(w.frames_written(), frames as u64);
    w.finish().unwrap();

    let mut r = hound::WavReader::open(&path).unwrap();
    assert_eq!(r.spec().channels, 2);
    assert_eq!(r.spec().bits_per_sample, 24);
    assert_eq!(r.duration(), frames as u32);
    let got: Vec<f32> = r
        .samples::<i32>()
        .map(|s| pcm24_to_f32(s.unwrap()))
        .collect();
    assert_eq!(got, sig);

    // The INFO list holds the non-empty tags, NUL-terminated and padded.
    let bytes = std::fs::read(&path).unwrap();
    let at = bytes.windows(4).position(|w| w == b"INFO").unwrap();
    let list_size = u32::from_le_bytes(bytes[at - 4..at].try_into().unwrap()) as usize;
    let body = &bytes[at..at + list_size];
    assert_eq!(&body[4..8], b"INAM");
    assert_eq!(u32::from_le_bytes(body[8..12].try_into().unwrap()), 7);
    assert_eq!(&body[12..19], b"Opener\0");
    assert_eq!(body[19], 0, "padded to an even size");
    assert_eq!(&body[20..24], b"IPRD");
    assert!(
        !body.windows(4).any(|w| w == b"ICMT"),
        "empty tags left out"
    );
    // The RIFF size covers the whole file.
    let riff = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    assert_eq!(riff + 8, bytes.len());
}

#[test]
fn f32_stereo_fact_counts_frames() {
    let mut w = WavWriter::new_multi(
        Cursor::new(Vec::new()),
        spec(SampleFormat::F32),
        2,
        &bext(),
        manual(),
    )
    .unwrap();
    w.write_samples(&f32_signal(200)).unwrap();
    let bytes = w.finish().unwrap().into_inner();
    let at = bytes.windows(4).position(|w| w == b"fact").unwrap();
    assert_eq!(
        u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()),
        100
    );
    assert!(WavWriter::new_multi(
        Cursor::new(Vec::new()),
        spec(SampleFormat::F32),
        0,
        &bext(),
        manual()
    )
    .is_err());
}
