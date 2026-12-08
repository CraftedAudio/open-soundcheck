// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 22 on the fake device: printed play tracks (FR-33). A printed
//! file holds exactly what its play track sent (fixed and tied segments,
//! the click, underrun silence), before mute, sample-aligned with the
//! recorded tracks across splices, in the main and the backup copy. A
//! play output that stops sending never delays or breaks the recording.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use osmt_core::{
    Anchor, ClickSettings, ClickSound, RecordingFolder, Session, Setlist, ShowConfig, ShowFolder,
    Tempo, TrackMode,
};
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
            "osmt-print-{name}-{}-{}",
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
fn ramp(i: u64, sign: f32) -> f32 {
    sign * (i + 1) as f32 / (1u32 << 20) as f32
}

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

/// T1, T2 record channels 1–2; P3 and P4 play on channels 3–4 and print.
/// 32-bit float, so printed samples compare exactly. Songs A (1), B (2).
fn show() -> ShowConfig {
    let mut s = ShowConfig::new("test", 4).unwrap();
    for id in 1..=4u32 {
        s.set_channel(id, id).unwrap();
    }
    s.sample_format = osmt_core::SampleFormat::F32;
    s.rename_from_list(
        "T1
T2
P3
P4",
    );
    s.arm_all(None);
    for id in [3, 4] {
        s.set_mode(id, TrackMode::Play).unwrap();
        s.set_print(id, true).unwrap();
    }
    let mut l = Setlist::default();
    l.add("A");
    l.add("B");
    s.setlist = Some(l);
    s
}

fn device() -> Device {
    Device::fake(FakeConfig {
        channels: OUTS as u16,
        sample_rate: RATE,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// Steps the output, then the input (in step, like one duplex device),
/// `blocks` times; returns the output.
fn step(rec: &mut Recorder, blocks: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(blocks * B * OUTS);
    for _ in 0..blocks {
        out.extend(rec.step_play_output(1).unwrap());
        rec.input_mut().step(1).unwrap();
    }
    out
}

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

fn read_wav(path: &Path) -> (Vec<f32>, String) {
    let mut r = WavReader::open(path).unwrap();
    let desc = r.info().bext.as_ref().unwrap().description.clone();
    let mut v = vec![0.0; r.info().num_samples as usize];
    let n = r.read_f32(&mut v).unwrap();
    v.truncate(n);
    (v, desc)
}

fn session(dir: &TestDir, folder: &RecordingFolder, show: ShowConfig) -> Session {
    let mut s = Session::new(show, None);
    s.show_folder = Some(ShowFolder::new(&dir.show_dir(), folder.root()));
    s
}

/// Track `id`'s files across all takes, joined, with each take's bext
/// description; checks every take holds the same length on every track.
fn joined(root: &Path, s: &Session, id: u32) -> (Vec<f32>, Vec<String>) {
    let mut all = Vec::new();
    let mut descs = Vec::new();
    for take in &s.takes {
        let f = take
            .files
            .iter()
            .find(|f| f.track_id == id)
            .unwrap_or_else(|| panic!("track {id} in take {}", take.id));
        let (v, d) = read_wav(&root.join(&take.folder).join(&f.file));
        assert_eq!(v.len() as u64, take.length_samples, "take {}", take.id);
        all.extend(v);
        descs.push(d);
    }
    (all, descs)
}

/// Recorded track `id` holds the exact counter from `start`.
fn check_counter(v: &[f32], id: u32, start: u64) {
    for (i, &x) in v.iter().enumerate() {
        let frame = start + i as u64;
        assert_eq!(
            decode_counter(x),
            Some((id as u16, (frame % 32_768) as u32)),
            "track {id} sample {i}"
        );
    }
}

/// Opens a recorder with the play output for `sh`, cued.
fn open(dir: &TestDir, dev: &Device, sh: &ShowConfig) -> Recorder {
    let opts = RecorderOptions {
        ring_seconds: 10.0,
        play_head_seconds: 0.02,
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(dev, &InputConfig::default(), opts).unwrap();
    rec.input_mut().step(7).unwrap(); // monitoring, not recorded
    rec.open_play_output(dev, &OutputConfig::default(), sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    rec
}

#[test]
fn printed_files_hold_what_was_sent_aligned_across_splices() {
    let dir = TestDir::new("sent");
    let a: Vec<f32> = (0..3000).map(|i| ramp(i, 1.0)).collect();
    let c: Vec<f32> = (0..5000).map(|i| ramp(i + 7000, -1.0)).collect();
    let mut sh = show();
    // P3: `a` fixed at 20 ms; `c` tied to song A, 2 ms before its marker
    // (the start of `c` is skipped). P4: the click.
    let fa = media(&dir, "a.wav", &a);
    let fc = media(&dir, "c.wav", &c);
    sh.add_segment(3, &fa, Anchor::Fixed { time_s: 0.02 })
        .unwrap();
    sh.add_segment(
        3,
        &fc,
        Anchor::Tied {
            song: 1,
            offset_s: -0.002,
        },
    )
    .unwrap();
    let dev = device();
    let mut rec = open(&dir, &dev, &sh);
    rec.set_click(Some(ClickSettings {
        track_id: 4,
        sound: ClickSound::Beep,
        accent: true,
        level_db: -6.0,
    }));
    rec.set_click_on(true, Tempo::new(240.0, 4).unwrap());

    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh.clone()))
        .unwrap();
    let mut out = step(&mut rec, 30);
    rec.splice().unwrap();
    out.extend(step(&mut rec, 40));
    rec.start_song("A", 1).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    out.extend(step(&mut rec, 50));
    rec.splice().unwrap();
    out.extend(step(&mut rec, 60));
    let s = rec.stop().unwrap();
    assert_eq!(rec.input().stats().dropouts(), 0);
    assert_eq!(rec.print_missing_frames(), 0);
    assert_eq!(s.takes.len(), 3);

    let root = folder.root();
    let total = out.len() / OUTS;
    // Recorded tracks: the counter from the record start, through splices.
    for id in [1, 2] {
        let (v, _) = joined(root, &s, id);
        assert_eq!(v.len(), total);
        check_counter(&v, id, start);
    }
    // Printed tracks: exactly what their channels sent, frame for frame.
    let (p3, d3) = joined(root, &s, 3);
    let (p4, d4) = joined(root, &s, 4);
    let sent3 = channel(&out, 2);
    let sent4 = channel(&out, 3);
    assert_eq!(p3, sent3, "P3 printed = sent");
    assert_eq!(p4, sent4, "P4 printed = sent (the click)");
    // What was sent is what the show asked for: `a` at 960, `c` from Go.
    assert_eq!(&p3[960..3960], &a[..]);
    let go = p3[3960..].iter().position(|&v| v != 0.0).unwrap() + 3960;
    assert_eq!(&p3[go..go + 4904], &c[96..]);
    assert!(p4.iter().any(|&v| v != 0.0), "clicks were printed");
    for (i, d) in d3.iter().enumerate() {
        assert_eq!(*d, format!("P3 - take {:03} - printed play track", i + 1));
    }
    assert!(d4.iter().all(|d| d.ends_with("printed play track")));
    // Printed files are listed with the take like recorded ones.
    let names: Vec<&str> = s.takes[0].files.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(
        names,
        ["T1_001.wav", "T2_001.wav", "P3_001.wav", "P4_001.wav"]
    );
}

#[test]
fn print_is_before_mute_and_off_tracks_get_no_file() {
    let dir = TestDir::new("mute");
    let a: Vec<f32> = (0..2000).map(|i| ramp(i, 1.0)).collect();
    let mut sh = show();
    sh.set_print(4, false).unwrap();
    let fa = media(&dir, "a.wav", &a);
    sh.add_segment(3, &fa, Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    sh.add_segment(4, &fa, Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    let dev = device();
    let mut rec = open(&dir, &dev, &sh);
    assert!(rec.set_play_mute(3, true));
    step(&mut rec, 1); // the mute fades over one block
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    let out = step(&mut rec, 50);
    let s = rec.stop().unwrap();
    assert!(channel(&out, 2).iter().all(|&v| v == 0.0), "P3 muted");
    assert_eq!(&channel(&out, 3)[..2000], &a[..], "P4 sounds");
    let (p3, _) = joined(folder.root(), &s, 3);
    assert_eq!(&p3[..2000], &a[..], "printed before mute");
    assert!(p3[2000..].iter().all(|&v| v == 0.0));
    assert!(
        s.takes[0].files.iter().all(|f| f.track_id != 4),
        "P4 does not print"
    );
}

#[test]
fn underrun_silence_is_printed_and_never_touches_the_recording() {
    let dir = TestDir::new("underrun");
    let long: Vec<f32> = (0..RATE as u64 * 20)
        .map(|i| ramp(i % 50_000, 1.0))
        .collect();
    let mut sh = show();
    let f = media(&dir, "long.wav", &long);
    sh.add_segment(3, &f, Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    let dev = device();
    let mut rec = open(&dir, &dev, &sh);
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    let mut out = step(&mut rec, 20);
    rec.set_play_reader_paused(true);
    // Run the ring dry (it holds a few seconds).
    let deadline = Instant::now() + Duration::from_secs(30);
    while rec.play_underrun_frames() == 0 {
        assert!(Instant::now() < deadline, "no underrun");
        out.extend(step(&mut rec, 50));
    }
    out.extend(step(&mut rec, 30));
    rec.set_play_reader_paused(false);
    std::thread::sleep(Duration::from_millis(50));
    out.extend(step(&mut rec, 40));
    let s = rec.stop().unwrap();
    assert_eq!(rec.input().stats().dropouts(), 0);
    let (p3, _) = joined(folder.root(), &s, 3);
    assert_eq!(p3, channel(&out, 2), "printed = sent, silence included");
    assert!(p3.contains(&0.0) && p3.iter().any(|&v| v != 0.0));
    let (t1, _) = joined(folder.root(), &s, 1);
    check_counter(&t1, 1, start);
}

#[test]
fn the_backup_copy_holds_the_printed_files_too() {
    let dir = TestDir::new("backup");
    let a: Vec<f32> = (0..4000).map(|i| ramp(i, -1.0)).collect();
    let mut sh = show();
    let fa = media(&dir, "a.wav", &a);
    sh.add_segment(3, &fa, Anchor::Fixed { time_s: 0.01 })
        .unwrap();
    let dev = device();
    let mut rec = open(&dir, &dev, &sh);
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let backup = folder.prepare_backup(&dir.0.join("backup")).unwrap();
    let copy = backup.folder.clone();
    rec.record_with_backup(folder.clone(), session(&dir, &folder, sh), Some(backup))
        .unwrap();
    let mut out = step(&mut rec, 40);
    rec.splice().unwrap();
    out.extend(step(&mut rec, 40));
    let s = rec.stop().unwrap();
    assert!(rec.wait_backup(Duration::from_secs(10)));
    let b = Session::from_json(&std::fs::read_to_string(copy.session_path()).unwrap()).unwrap();
    for id in [1, 3, 4] {
        let (main, dm) = joined(folder.root(), &s, id);
        let (copy, dc) = joined(copy.root(), &b, id);
        assert_eq!(main, copy, "track {id}");
        assert_eq!(dm, dc);
    }
    let (p3, _) = joined(folder.root(), &s, 3);
    assert_eq!(p3, channel(&out, 2));
}

#[test]
fn a_play_output_that_stops_sending_never_holds_up_the_recording() {
    let dir = TestDir::new("stall");
    let a: Vec<f32> = (0..RATE as u64).map(|i| ramp(i, 1.0)).collect();
    let mut sh = show();
    let fa = media(&dir, "a.wav", &a);
    sh.add_segment(3, &fa, Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    let dev = device();
    let mut rec = open(&dir, &dev, &sh);
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    let out = step(&mut rec, 20);
    // The output stops (e.g. its stream died); the input goes on.
    for _ in 0..40 {
        rec.input_mut().step(1).unwrap();
        std::thread::sleep(Duration::from_millis(10));
    }
    let s = rec.stop().unwrap();
    assert_eq!(rec.input().stats().dropouts(), 0);
    assert_eq!(rec.print_missing_frames(), 40 * B as u64);
    let (t1, _) = joined(folder.root(), &s, 1);
    assert_eq!(t1.len(), 60 * B);
    check_counter(&t1, 1, start);
    let (p3, _) = joined(folder.root(), &s, 3);
    assert_eq!(&p3[..20 * B], &channel(&out, 2)[..]);
    assert!(p3[20 * B..].iter().all(|&v| v == 0.0), "then silence");
}

#[test]
fn without_a_play_output_nothing_is_printed() {
    let dir = TestDir::new("nooutput");
    let sh = show();
    let dev = device();
    let mut rec =
        Recorder::open(&dev, &InputConfig::default(), RecorderOptions::default()).unwrap();
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    rec.input_mut().step(10).unwrap();
    let s = rec.stop().unwrap();
    let ids: Vec<u32> = s.takes[0].files.iter().map(|f| f.track_id).collect();
    assert_eq!(ids, [1, 2]);
}

#[test]
fn play_tracks_send_their_level_whatever_the_mix() {
    // FR-34 v0.6: a play track's send level applies before the lane
    // limiter, so the printed file (FR-33) holds what was sent; 0 dB is
    // sample-exact. The mix (FR-38) changes neither the device outputs nor
    // the recorded and printed files (NFR-12).
    let dir = TestDir::new("send");
    let a: Vec<f32> = (0..2000).map(|i| ramp(i, 1.0)).collect();
    let mut sh = show();
    let fa = media(&dir, "a.wav", &a);
    for id in [3, 4] {
        sh.add_segment(id, &fa, Anchor::Fixed { time_s: 0.0 })
            .unwrap();
    }
    // Every kind of mix setting on every track.
    sh.set_mix_level(&[1, 2, 3, 4], -20.0).unwrap();
    sh.set_pan(&[1, 3], -1.0).unwrap();
    sh.set_mix_mute(&[2, 4], true).unwrap();
    sh.set_mix_invert(&[1, 3], true).unwrap();
    sh.set_master_db(-30.0);
    sh.set_send(&[4], -6.0).unwrap();
    let g = sh.track(4).unwrap().output_gain();
    let dev = device();
    let mut rec = open(&dir, &dev, &sh);
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    let out = step(&mut rec, 40);
    let s = rec.stop().unwrap();
    let sent: Vec<f32> = a.iter().map(|v| v * g).collect();
    assert_eq!(&channel(&out, 2)[..2000], &a[..], "0 dB send is exact");
    assert_eq!(&channel(&out, 3)[..2000], &sent[..]);
    assert_eq!(&joined(folder.root(), &s, 3).0[..2000], &a[..]);
    assert_eq!(&joined(folder.root(), &s, 4).0[..2000], &sent[..]);
    for id in [1, 2] {
        check_counter(&joined(folder.root(), &s, id).0, id, start);
    }

    // Changed live: back to 0 dB within one block.
    assert!(rec.set_send_gain(4, 1.0));
    assert!(!rec.set_send_gain(1, 1.0), "record tracks have no lane");
}
