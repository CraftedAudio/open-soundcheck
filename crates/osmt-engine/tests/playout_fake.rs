// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 18 on the fake device: play tracks while recording (FR-31,
//! NFR-11). Fixed segments land on exact output samples from the record
//! start while recorded tracks stay sample-exact; play tracks are not
//! recorded; stopping stops them; a slow media reader causes play
//! underruns but no recording dropout, and the segments stay on their
//! samples afterwards; overlapping segments are summed and limited.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use osmt_core::{Anchor, RecordingFolder, Session, ShowConfig, ShowFolder, TrackMode};
use osmt_engine::*;
use osmt_wav::{Bext, SampleFormat, WavReader, WavSpec, WavWriter, WriterOptions};

// Any allocation inside an audio callback aborts this test binary.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block
const RATE: u32 = 48_000;
const OUTS: usize = 4;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-playout-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Show").join("Show Media")).unwrap();
        TestDir(dir)
    }

    fn show_dir(&self) -> PathBuf {
        self.0.join("Show")
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Media sample `i` of a ramp: exact in f32 and never 0.
fn ramp(i: u64) -> f32 {
    (i + 1) as f32 / (1u32 << 20) as f32
}

/// Writes a 32-bit float media file into the show's media folder; returns
/// its path relative to the show folder.
fn media(dir: &TestDir, name: &str, samples: &[f32]) -> String {
    let path = dir.show_dir().join("Show Media").join(name);
    let spec = WavSpec {
        sample_rate: RATE,
        format: SampleFormat::F32,
    };
    let bext = Bext::new(name, 0, SystemTime::now());
    let mut w = WavWriter::create_new(&path, spec, &bext, WriterOptions::default()).unwrap();
    w.write_samples(samples).unwrap();
    w.finish().unwrap();
    format!("Show Media/{name}")
}

/// T1, T2 record on channels 1–2; P3, P4 play on channels 3–4.
fn show() -> ShowConfig {
    let mut s = ShowConfig::new("test", 4).unwrap();
    for id in 1..=4u32 {
        s.set_channel(id, id).unwrap();
    }
    s.arm_all(None);
    s.set_mode(3, TrackMode::Play).unwrap();
    s.set_mode(4, TrackMode::Play).unwrap();
    s
}

fn manual() -> Device {
    Device::fake(FakeConfig {
        channels: OUTS as u16,
        sample_rate: RATE,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// Steps the output, then the input, `blocks` times (in step, like one
/// duplex device), returning the output.
fn step(rec: &mut Recorder, blocks: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(blocks * B * OUTS);
    for _ in 0..blocks {
        out.extend(rec.step_play_output(1).unwrap());
        rec.input_mut().step(1).unwrap();
    }
    out
}

/// Steps until the play tracks are cued.
fn wait_cued(rec: &mut Recorder) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !rec.play_cued() {
        assert!(Instant::now() < deadline, "cue never filled");
        step(rec, 1);
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn channel(out: &[f32], ch: usize) -> Vec<f32> {
    out.chunks(OUTS).map(|f| f[ch]).collect()
}

fn read_wav(path: &Path) -> Vec<f32> {
    let mut r = WavReader::open(path).unwrap();
    let mut v = vec![0.0; r.info().num_samples as usize];
    let n = r.read_f32(&mut v).unwrap();
    v.truncate(n);
    v
}

fn session(dir: &TestDir, folder: &RecordingFolder, show: ShowConfig) -> Session {
    let mut s = Session::new(show, None);
    s.show_folder = Some(ShowFolder::new(&dir.show_dir(), folder.root()));
    s
}

#[test]
fn fixed_segments_play_on_exact_samples_while_recording() {
    let dir = TestDir::new("exact");
    let a: Vec<f32> = (0..1000).map(ramp).collect();
    let b: Vec<f32> = (0..300).map(|i| -ramp(i)).collect();
    let mut sh = show();
    // P3: at 10 ms (480 frames); P4: at the record start, and again at 50 ms.
    let fa = media(&dir, "a.wav", &a);
    let fb = media(&dir, "b.wav", &b);
    sh.add_segment(3, &fa, Anchor::Fixed { time_s: 0.01 })
        .unwrap();
    sh.add_segment(4, &fb, Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    sh.add_segment(4, &fb, Anchor::Fixed { time_s: 0.05 })
        .unwrap();

    let dev = manual();
    let mut rec =
        Recorder::open(&dev, &InputConfig::default(), RecorderOptions::default()).unwrap();
    rec.input_mut().step(10).unwrap(); // monitoring, not recorded
    let lanes = rec
        .open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    assert_eq!(
        lanes,
        [
            PlayLane {
                track_id: 3,
                channel: 3
            },
            PlayLane {
                track_id: 4,
                channel: 4
            }
        ]
    );
    wait_cued(&mut rec);
    let before = step(&mut rec, 3);
    assert!(before.iter().all(|&s| s == 0.0), "silent until Record");

    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh.clone()))
        .unwrap();
    let blocks = 60; // 3840 frames
    let out = step(&mut rec, blocks);
    let s = rec.stop().unwrap();
    let after = step(&mut rec, 5);

    // Output frame k of `out` is device frame `start + k`.
    let p3 = channel(&out, 2);
    let p4 = channel(&out, 3);
    let mut want3 = vec![0.0f32; blocks * B];
    want3[480..1480].copy_from_slice(&a);
    let mut want4 = vec![0.0f32; blocks * B];
    want4[..300].copy_from_slice(&b);
    want4[2400..2700].copy_from_slice(&b);
    assert_eq!(p3, want3, "P3 on its exact samples");
    assert_eq!(p4, want4, "P4 on its exact samples, twice");
    assert!(
        channel(&out, 0).iter().all(|&s| s == 0.0),
        "record tracks are not output"
    );
    assert!(
        after.iter().all(|&s| s == 0.0),
        "stopping stops the play tracks"
    );
    assert_eq!(rec.play_underrun_frames(), 0);
    assert_eq!(rec.play_limited(), 0);

    // Recorded tracks: sample-exact counters from the record start; play
    // tracks are not recorded.
    let take = &s.takes[0];
    assert_eq!(take.files.len(), 2);
    for f in &take.files {
        let v = read_wav(&folder.root().join(&take.folder).join(&f.file));
        assert_eq!(v.len(), blocks * B);
        for (i, &x) in v.iter().enumerate() {
            let frame = start + i as u64;
            assert_eq!(
                decode_counter(x),
                Some((f.track_id as u16, (frame % 32_768) as u32)),
                "track {} sample {i}",
                f.track_id
            );
        }
    }
    assert_eq!(rec.input().stats().dropouts(), 0);

    // The next recording plays the segments again from its own start.
    wait_cued(&mut rec);
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    let out = step(&mut rec, 10);
    rec.stop().unwrap();
    assert_eq!(&channel(&out, 3)[..300], &b[..], "re-cued for the next run");
}

#[test]
fn a_slow_media_reader_causes_play_underruns_but_no_recording_dropout() {
    let dir = TestDir::new("slow");
    let len = 4 * RATE as u64; // longer than the 3 s ring
    let m: Vec<f32> = (0..len).map(ramp).collect();
    let mut sh = show();
    let f = media(&dir, "long.wav", &m);
    sh.add_segment(3, &f, Anchor::Fixed { time_s: 0.0 })
        .unwrap();

    let dev = manual();
    // Manual stepping outruns the writer: a capture ring for all of it.
    let opts = RecorderOptions {
        ring_seconds: 10.0,
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(&dev, &InputConfig::default(), opts).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    rec.set_play_reader_paused(true);
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();

    // 3.2 s with the reader stopped: the ring runs dry.
    let blocks = (3.2 * f64::from(RATE)) as usize / B;
    let out = step(&mut rec, blocks);
    assert!(rec.play_underrun_frames() > 0, "underrun counted");
    let p3 = channel(&out, 2);
    // What played came from the cue, on its exact samples.
    let played = p3.iter().take_while(|&&s| s != 0.0).count();
    assert!(played >= 2 * RATE as usize, "the cue held ≥ 2 s");
    for (i, &x) in p3[..played].iter().enumerate() {
        assert_eq!(x, m[i], "sample {i}");
    }
    assert!(
        p3[played..].iter().all(|&s| s == 0.0),
        "silence on underrun"
    );

    // The reader catches up: the segment continues on its exact samples.
    rec.set_play_reader_paused(false);
    std::thread::sleep(Duration::from_millis(200));
    let t0 = blocks * B;
    let out = step(&mut rec, 20);
    let p3 = channel(&out, 2);
    for (i, &x) in p3.iter().enumerate() {
        assert_eq!(x, m[t0 + i], "after the underrun, sample {}", t0 + i);
    }
    let s = rec.stop().unwrap();

    // Recording was never affected (NFR-11).
    assert_eq!(rec.input().stats().dropouts(), 0);
    let take = &s.takes[0];
    let total = (blocks + 20) * B;
    for f in &take.files {
        let v = read_wav(&folder.root().join(&take.folder).join(&f.file));
        assert_eq!(v.len(), total);
        for (i, &x) in v.iter().enumerate() {
            let frame = start + i as u64;
            assert_eq!(
                decode_counter(x),
                Some((f.track_id as u16, (frame % 32_768) as u32))
            );
        }
    }
}

#[test]
fn overlapping_segments_are_summed_and_limited_and_mute_works() {
    let dir = TestDir::new("limit");
    let loud = media(&dir, "loud.wav", &[0.75; 200]);
    let mut sh = show();
    sh.add_segment(3, &loud, Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    // Starts 96 frames (2 ms; anchors keep 0.1 ms) after the first, so they
    // overlap by 104 frames: 1.5 there, limited to 1.0.
    sh.add_segment(3, &loud, Anchor::Fixed { time_s: 0.002 })
        .unwrap();
    sh.add_segment(4, &loud, Anchor::Fixed { time_s: 0.0 })
        .unwrap();

    let dev = manual();
    let mut rec =
        Recorder::open(&dev, &InputConfig::default(), RecorderOptions::default()).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    assert!(rec.set_play_mute(4, true));
    assert!(!rec.set_play_mute(1, true), "a record track has no lane");
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    let out = step(&mut rec, 10);
    rec.stop().unwrap();
    let p3 = channel(&out, 2);
    assert_eq!(&p3[..96], &[0.75; 96][..]);
    assert_eq!(&p3[96..200], &[1.0; 104][..]);
    assert_eq!(&p3[200..296], &[0.75; 96][..]);
    assert_eq!(p3[296], 0.0);
    assert_eq!(rec.play_limited(), 104);
    assert!(channel(&out, 3)[B..].iter().all(|&s| s == 0.0), "P4 muted");
}

#[test]
fn missing_media_is_reported_and_recording_goes_on() {
    let dir = TestDir::new("missing");
    let mut sh = show();
    sh.add_segment(3, "Show Media/gone.wav", Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    let dev = manual();
    let mut rec =
        Recorder::open(&dev, &InputConfig::default(), RecorderOptions::default()).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    let err = rec
        .events()
        .recv_timeout(Duration::from_secs(5))
        .expect("an error event");
    assert!(
        matches!(&err, RecorderEvent::Error(e) if e.contains("gone.wav")),
        "{err:?}"
    );
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    let out = step(&mut rec, 4);
    let s = rec.stop().unwrap();
    assert!(out.iter().all(|&x| x == 0.0));
    assert_eq!(s.takes[0].length_samples, 4 * B as u64);
}
