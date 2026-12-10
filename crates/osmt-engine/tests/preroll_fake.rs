// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 26 on the fake device: pre-roll (FR-35). A pre-rolled take
//! starts exactly N samples before the Record frame and is sample-exact on
//! every track, in the backup copy and in printed files (silent before the
//! press); a recording started before the memory is full starts at the
//! oldest sample kept; splices are never pre-rolled; fixed play-track
//! segments still start at the Record frame; auto-markers find a song
//! start inside the pre-roll; no dropouts.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use osmt_core::{
    Anchor, MarkerKind, MarkerSource, RecordingFolder, Session, ShowConfig, ShowFolder, Take,
    TrackMode,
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
const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-preroll-{name}-{}-{}",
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

fn device(channels: u16, rate: u32, signal: FakeSignal) -> Device {
    Device::fake(FakeConfig {
        channels,
        sample_rate: rate,
        buffer_frames: B as u32,
        signal,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

fn open(dev: &Device) -> Recorder {
    let opts = RecorderOptions {
        ring_seconds: 60.0,
        play_head_seconds: 0.02,
        ..RecorderOptions::default()
    };
    Recorder::open(dev, &InputConfig::default(), opts).unwrap()
}

/// Sets the pre-roll and gives the writer time to take it.
fn pre_roll(rec: &Recorder, seconds: Option<f64>, show: &ShowConfig) -> Option<PreRollInfo> {
    let channels = u32::from(rec.input().channels());
    let info = rec
        .set_pre_roll(seconds, &show.pre_roll_channels(channels))
        .unwrap();
    std::thread::sleep(Duration::from_millis(50));
    info
}

/// Steps the input in small batches, letting the writer keep up.
fn step_in(rec: &mut Recorder, blocks: usize) {
    let mut left = blocks;
    while left > 0 {
        let n = left.min(16);
        rec.input_mut().step(n).unwrap();
        left -= n;
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn read_wav(path: &Path) -> (Vec<f32>, u64) {
    let mut r = WavReader::open(path).unwrap();
    let time_ref = r.info().bext.as_ref().unwrap().time_reference;
    let mut v = vec![0.0; r.info().num_samples as usize];
    let n = r.read_f32(&mut v).unwrap();
    v.truncate(n);
    (v, time_ref)
}

fn track_file(root: &Path, take: &Take, id: u32) -> PathBuf {
    let f = take.files.iter().find(|f| f.track_id == id).unwrap();
    root.join(&take.folder).join(&f.file)
}

/// FR-44: the writer's statistics of every file equal those measured from
/// the finished WAV, and `session.json` holds them.
fn check_stats(root: &Path, s: &Session) {
    let no = std::sync::atomic::AtomicBool::new(false);
    let mut n = 0;
    for take in &s.takes {
        for f in &take.files {
            let path = root.join(&take.folder).join(&f.file);
            let m = measure_wav(&path, &no, &mut |_| {}).unwrap();
            assert_eq!(f.stats, Some(m), "take {} {}", take.id, f.file);
            n += 1;
        }
    }
    assert!(n > 0);
    let saved = RecordingFolder::open(root).unwrap().load_session().unwrap();
    assert_eq!(saved.takes, s.takes, "stats in session.json");
}

/// Track `id` across all takes, joined; checks each take's length and
/// BWF time reference.
fn joined(root: &Path, s: &Session, id: u32) -> Vec<f32> {
    let mut all = Vec::new();
    for take in &s.takes {
        let (v, time_ref) = read_wav(&track_file(root, take, id));
        assert_eq!(v.len() as u64, take.length_samples, "take {}", take.id);
        assert_eq!(
            time_ref, take.start_sample,
            "take {} time reference",
            take.id
        );
        all.extend(v);
    }
    all
}

/// Recorded track `id` holds the exact counter from device frame `start`.
fn check_counter(v: &[f32], id: u32, start: u64) {
    for (i, &x) in v.iter().enumerate() {
        let frame = start + i as u64;
        assert_eq!(
            decode_counter(x),
            Some((id as u16, (frame % 32_768) as u32)),
            "track {id} sample {i} (device frame {frame})"
        );
    }
}

/// Media sample `i` of a ramp: exact in f32 and never 0.
fn ramp(i: u64) -> f32 {
    (i + 1) as f32 / (1u32 << 20) as f32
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
fn play_show() -> ShowConfig {
    let mut s = ShowConfig::new("test", 4).unwrap();
    for id in 1..=4u32 {
        s.set_channel(id, id).unwrap();
    }
    s.sample_format = osmt_core::SampleFormat::F32;
    s.rename_from_list("T1\nT2\nP3\nP4");
    s.arm_all(None);
    for id in [3, 4] {
        s.set_mode(id, TrackMode::Play).unwrap();
        s.set_print(id, true).unwrap();
    }
    s
}

/// Steps the output, then the input, `blocks` times; returns the output.
fn step_both(rec: &mut Recorder, blocks: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(blocks * B * OUTS);
    for _ in 0..blocks {
        out.extend(rec.step_play_output(1).unwrap());
        rec.input_mut().step(1).unwrap();
        if out.len() % (16 * B * OUTS) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    out
}

#[test]
fn a_pre_rolled_take_starts_n_samples_early_in_every_copy() {
    let dir = TestDir::new("copies");
    let a: Vec<f32> = (0..3000).map(ramp).collect();
    let mut sh = play_show();
    let fa = media(&dir, "a.wav", &a);
    sh.add_segment(3, &fa, Anchor::Fixed { time_s: 0.02 })
        .unwrap();
    let dev = device(OUTS as u16, RATE, FakeSignal::Counter);
    let mut rec = open(&dev);
    rec.input_mut().step(7).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    let deadline = Instant::now() + WAIT;
    while !rec.play_cued() {
        assert!(Instant::now() < deadline, "cue never filled");
        step_both(&mut rec, 1);
        std::thread::sleep(Duration::from_millis(1));
    }
    // Only the record tracks' channels are kept: 2 × 4800 × 4 bytes.
    // 0.1 s keeps the test short (the show's setting starts at 1 s).
    let info = pre_roll(&rec, Some(0.1), &sh).unwrap();
    assert_eq!(info.frames, 4800);
    assert_eq!(info.bytes, 2 * 4800 * 4);
    assert!(!info.shortened);
    step_both(&mut rec, 120);

    let main = RecordingFolder::create(dir.0.join("main").join("Rec")).unwrap();
    let backup = main.prepare_backup(&dir.0.join("backup")).unwrap();
    let broot = backup.folder.clone();
    let mut session = Session::new(sh, None);
    session.show_folder = Some(ShowFolder::new(&dir.show_dir(), main.root()));
    let pressed = rec.input().stats().frames();
    rec.record_with_backup(main.clone(), session, Some(backup))
        .unwrap();
    assert_eq!(rec.last_pre_roll_samples(), 4800);
    let mut out = step_both(&mut rec, 30);
    rec.splice().unwrap();
    out.extend(step_both(&mut rec, 40));
    let s = rec.stop().unwrap();
    assert!(rec.wait_backup(WAIT), "backup did not finish");
    assert_eq!(rec.input().stats().dropouts(), 0);
    assert_eq!(rec.input().stats().dropped_frames(), 0);
    assert_eq!(rec.print_missing_frames(), 0);
    // FR-44: statistics include the pre-roll, splices and printed files,
    // in both copies.
    check_stats(main.root(), &s);
    let p4 = s.takes[0].files.iter().find(|f| f.track_id == 4).unwrap();
    assert!(!p4.stats.unwrap().signal, "the silent printed click");
    assert!(s.takes[0].files[0].stats.unwrap().signal);

    // Take 1 holds the pre-roll; the splice is never pre-rolled.
    assert_eq!(s.takes.len(), 2);
    assert_eq!(s.takes[0].pre_roll_samples, 4800);
    assert_eq!(s.takes[1].pre_roll_samples, 0);
    assert_eq!(s.takes[0].start_sample, 0);
    let total = 4800 + out.len() / OUTS;
    assert_eq!(
        s.takes[0].length_samples + s.takes[1].length_samples,
        total as u64
    );
    assert_eq!(
        s.run_starts(),
        [osmt_core::Run {
            start: 0,
            pressed: 4800
        }]
    );

    // Recorded tracks: the counter from 4800 frames before the press.
    for id in [1, 2] {
        let v = joined(main.root(), &s, id);
        assert_eq!(v.len(), total);
        check_counter(&v, id, pressed - 4800);
    }
    // Printed tracks: silence in the pre-roll, then exactly what was sent;
    // the fixed segment starts 20 ms after the press, as without pre-roll.
    let sent3: Vec<f32> = out.chunks(OUTS).map(|f| f[2]).collect();
    assert_eq!(&sent3[960..3960], &a[..]);
    let p3 = joined(main.root(), &s, 3);
    assert!(p3[..4800].iter().all(|&x| x == 0.0));
    assert_eq!(&p3[4800..], &sent3[..]);
    let p4 = joined(main.root(), &s, 4);
    assert!(p4.iter().all(|&x| x == 0.0));

    // The backup copy is the same, take for take.
    let b = broot.load_session().unwrap();
    assert_eq!(b.takes, s.takes);
    for id in 1..=4 {
        assert_eq!(
            joined(broot.root(), &b, id),
            joined(main.root(), &s, id),
            "track {id}"
        );
    }
}

#[test]
fn a_pre_roll_burst_never_stops_the_backup() {
    // The backup may fall 0.5 s behind (0.1 s buffer plus twice the 0.2 s
    // stall); the 1 s pre-roll reaches it in one burst, faster than real
    // time.
    let dir = TestDir::new("burst");
    let mut sh = ShowConfig::new("test", 2).unwrap();
    sh.arm_all(None);
    let dev = device(2, RATE, FakeSignal::Counter);
    let opts = RecorderOptions {
        backup: BackupOptions {
            buffer_seconds: 0.1,
            stall: Duration::from_millis(200),
            // A drive a little slower than the burst while the pre-roll is
            // written, so the queue really grows past the normal limit.
            hook: Some(Arc::new(|written: u64| {
                if written < 48_000 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            })),
            ..BackupOptions::default()
        },
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(&dev, &InputConfig::default(), opts).unwrap();
    pre_roll(&rec, Some(1.0), &sh).unwrap();
    step_in(&mut rec, 800);
    let main = RecordingFolder::create(dir.0.join("main").join("Rec")).unwrap();
    let backup = main.prepare_backup(&dir.0.join("backup")).unwrap();
    let broot = backup.folder.clone();
    let pressed = rec.input().stats().frames();
    rec.record_with_backup(main.clone(), Session::new(sh, None), Some(backup))
        .unwrap();
    step_in(&mut rec, 40);
    std::thread::sleep(Duration::from_millis(200));
    assert_ne!(rec.backup_state(), BackupState::Stopped);
    step_in(&mut rec, 10);
    let s = rec.stop().unwrap();
    assert!(rec.wait_backup(WAIT));
    while let Ok(e) = rec.events().try_recv() {
        assert!(
            !matches!(
                e,
                RecorderEvent::Backup {
                    state: BackupState::Stopped,
                    ..
                }
            ),
            "the backup stopped: {e:?}"
        );
    }
    let b = broot.load_session().unwrap();
    assert_eq!(b.takes, s.takes);
    for id in [1, 2] {
        let v = joined(broot.root(), &b, id);
        assert_eq!(v.len(), 48_000 + 50 * B);
        check_counter(&v, id, pressed - 48_000);
    }
}

#[test]
fn a_recording_started_early_starts_at_the_oldest_sample() {
    let dir = TestDir::new("oldest");
    let mut sh = ShowConfig::new("test", 2).unwrap();
    sh.arm_all(None);
    let dev = device(2, RATE, FakeSignal::Counter);
    let mut rec = open(&dev);
    // 1 s of pre-roll, but the input runs only 10 blocks before Record.
    pre_roll(&rec, Some(1.0), &sh).unwrap();
    let first = rec.input().stats().frames();
    step_in(&mut rec, 10);
    let folder = RecordingFolder::create(dir.0.join("Rec")).unwrap();
    rec.record(folder.clone(), Session::new(sh.clone(), None))
        .unwrap();
    assert_eq!(rec.last_pre_roll_samples(), 640);
    step_in(&mut rec, 20);
    let s = rec.stop().unwrap();
    let stopped = rec.input().stats().frames();
    assert_eq!(s.takes[0].pre_roll_samples, 640);
    for id in [1, 2] {
        let v = joined(folder.root(), &s, id);
        assert_eq!(v.len(), 30 * B);
        check_counter(&v, id, first);
    }

    // Record again soon after: only the audio since the stop is kept.
    step_in(&mut rec, 5);
    rec.record(folder.clone(), s).unwrap();
    step_in(&mut rec, 5);
    let s = rec.stop().unwrap();
    assert_eq!(s.takes.len(), 2);
    assert_eq!(s.takes[1].pre_roll_samples, 320);
    assert_eq!(s.takes[1].start_sample, 30 * B as u64);
    let (v, _) = read_wav(&track_file(folder.root(), &s.takes[1], 2));
    assert_eq!(v.len(), 10 * B);
    check_counter(&v, 2, stopped);

    // Switched off: no pre-roll, memory freed.
    assert!(pre_roll(&rec, None, &sh).is_none());
    step_in(&mut rec, 20);
    rec.record(folder.clone(), s).unwrap();
    assert_eq!(rec.last_pre_roll_samples(), 0);
    step_in(&mut rec, 3);
    let s = rec.stop().unwrap();
    assert_eq!(s.takes[2].pre_roll_samples, 0);
    assert_eq!(rec.input().stats().dropouts(), 0);
}

#[test]
fn a_long_pre_roll_goes_to_disk_without_dropouts() {
    // 30 s of 8 channels at 48 kHz written while input keeps arriving.
    let dir = TestDir::new("long");
    let mut sh = ShowConfig::new("test", 8).unwrap();
    sh.arm_all(None);
    let dev = device(8, RATE, FakeSignal::Counter);
    let mut rec = open(&dev);
    pre_roll(&rec, Some(30.0), &sh).unwrap();
    let first = rec.input().stats().frames();
    let blocks = (31 * RATE) as usize / B;
    rec.input_mut().step(blocks).unwrap();
    let folder = RecordingFolder::create(dir.0.join("Rec")).unwrap();
    let pressed = rec.input().stats().frames();
    rec.record(folder.clone(), Session::new(sh, None)).unwrap();
    assert_eq!(rec.last_pre_roll_samples(), 30 * u64::from(RATE));
    // Input goes on in real-time-sized steps while the pre-roll is written.
    for _ in 0..200 {
        rec.input_mut().step(8).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    let s = rec.stop().unwrap();
    assert_eq!(rec.input().stats().dropouts(), 0);
    assert!(pressed - first >= 30 * u64::from(RATE));
    for id in [1, 8] {
        let v = joined(folder.root(), &s, id);
        assert_eq!(v.len() as u64, 30 * u64::from(RATE) + 1600 * B as u64);
        check_counter(&v, id, pressed - 30 * u64::from(RATE));
    }
}

#[test]
fn auto_markers_find_a_song_start_inside_the_pre_roll() {
    const R: u32 = 8_000;
    let dir = TestDir::new("automark");
    // Channel 1: 12 s of silence (a -60 dBFS noise floor, so the pre-roll
    // has a signal), then a song.
    let mut clip: Vec<f32> = (0..12 * R as usize)
        .map(|i| if i % 2 == 0 { 0.001 } else { -0.001 })
        .collect();
    clip.extend((0..30 * R as usize).map(|i| if i % 2 == 0 { 0.3 } else { -0.3 }));
    let dev = device(2, R, FakeSignal::Clips(Arc::new(vec![clip])));
    let mut sh = ShowConfig::new("test", 2).unwrap();
    sh.arm_all(None);
    sh.sample_rate = R;
    // 5 s of silence arms the detector: the 7 s before the song in the
    // pre-roll. Without pre-roll, recording starts mid-song and no start
    // could be found.
    sh.auto_markers = Some(osmt_core::AutoMarkerSettings {
        enabled: true,
        silence_s: 5.0,
        ..Default::default()
    });
    let mut rec = open(&dev);
    pre_roll(&rec, Some(10.0), &sh).unwrap();
    // Record is pressed 3 s into the song: the pre-roll goes back to 5 s.
    step_in(&mut rec, 15 * R as usize / B);
    let folder = RecordingFolder::create(dir.0.join("Rec")).unwrap();
    rec.record(folder.clone(), Session::new(sh, None)).unwrap();
    step_in(&mut rec, 5 * R as usize / B);
    let deadline = Instant::now() + WAIT;
    let marker = loop {
        assert!(Instant::now() < deadline, "no song start");
        match rec.events().recv_timeout(Duration::from_millis(100)) {
            Ok(RecorderEvent::MarkerAdded(m)) => break m,
            _ => continue,
        }
    };
    let s = rec.stop().unwrap();
    assert_eq!(s.takes[0].pre_roll_samples, u64::from(10 * R));
    assert_eq!(
        (marker.name.as_str(), marker.source, marker.kind),
        ("Song 1", MarkerSource::Auto, Some(MarkerKind::SongStart))
    );
    // 12 s into the device's audio is 7 s into the take.
    assert_eq!(s.marker_timeline_position(&marker), Some(u64::from(7 * R)));
}

#[test]
fn the_pre_roll_waits_for_a_signal() {
    const R: u32 = 8_000;
    let dir = TestDir::new("waits");
    // Channel 1: 20 s of digital silence (no cable), then a signal.
    let mut clip = vec![0.0; 20 * R as usize];
    clip.extend((0..10 * R as usize).map(|i| if i % 2 == 0 { 0.3 } else { -0.3 }));
    let dev = device(2, R, FakeSignal::Clips(Arc::new(vec![clip])));
    let mut sh = ShowConfig::new("test", 2).unwrap();
    sh.arm_all(None);
    sh.sample_rate = R;
    let mut rec = open(&dev);
    pre_roll(&rec, Some(10.0), &sh).unwrap();
    step_in(&mut rec, 15 * R as usize / B);
    assert!(rec.pre_roll_waiting(), "silence is not kept");
    // The signal starts at 20 s; Record is pressed at 22 s: the take
    // starts at the first sample with a signal, 2 s early.
    step_in(&mut rec, 7 * R as usize / B);
    let deadline = Instant::now() + WAIT;
    while rec.pre_roll_waiting() {
        assert!(Instant::now() < deadline, "the signal opens the pre-roll");
        std::thread::sleep(Duration::from_millis(5));
    }
    let folder = RecordingFolder::create(dir.0.join("Rec")).unwrap();
    rec.record(folder.clone(), Session::new(sh.clone(), None))
        .unwrap();
    assert_eq!(rec.last_pre_roll_samples(), u64::from(2 * R));
    step_in(&mut rec, R as usize / B);
    let s = rec.stop().unwrap();
    assert_eq!(s.takes[0].pre_roll_samples, u64::from(2 * R));
    let v = joined(folder.root(), &s, 1);
    assert!((v[0] - 0.3).abs() < 1e-4, "the take starts on the signal");
    // A new recorder (another device) starts waiting again.
    drop(rec);
    let mut rec = open(&device(
        2,
        R,
        FakeSignal::Clips(Arc::new(vec![vec![0.0; R as usize]])),
    ));
    pre_roll(&rec, Some(10.0), &sh).unwrap();
    step_in(&mut rec, 3 * R as usize / B);
    assert!(rec.pre_roll_waiting());
    assert_eq!(rec.input().stats().dropouts(), 0);
}

#[test]
fn channels_past_the_device_are_ignored_and_memory_is_capped() {
    let sh = ShowConfig::new("test", 4).unwrap();
    let dev = device(2, RATE, FakeSignal::Counter);
    let rec = open(&dev);
    // Tracks 3 and 4 are unavailable on 2 channels.
    let info = rec
        .set_pre_roll(Some(10.0), &[0, 1, 2, 3])
        .unwrap()
        .unwrap();
    assert_eq!(info.bytes, 2 * 480_000 * 4);
    assert_eq!(sh.pre_roll_channels(2), [0, 1]);
    assert!(rec.set_pre_roll(Some(10.0), &[5, 9]).unwrap().is_none());
    assert!(pre_roll_plan(60.0, 256, 192_000).unwrap().bytes <= PRE_ROLL_MAX_BYTES);
}
