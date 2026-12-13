// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 5 acceptance tests on the fake device: takes and gapless
//! splices (FR-14, FR-23), exact markers (FR-10), FR-22, waveform peaks
//! (FR-12), dropouts (NFR-03), disk guard (NFR-09), autosave (FR-13).

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use osmt_core::{AutoState, RecordingFolder, Session, ShowConfig, Take};
use osmt_engine::*;
use osmt_wav::peaks::{peaks_from_wav, read_peaks, Peak};
use osmt_wav::WavReader;

// Any allocation inside the audio callback aborts this test binary.
// Debug builds only: assert_no_alloc compiles the checker out of release.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: u32 = 64; // frames per fake block

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-rec-{name}-{}-{}",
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

/// A show whose tracks are named T1… on the given channels, all armed.
fn show(channels: &[u32]) -> ShowConfig {
    let mut s = ShowConfig::new("test", channels.len()).unwrap();
    for (i, &ch) in channels.iter().enumerate() {
        let id = i as u32 + 1;
        s.rename(id, &format!("T{id}")).unwrap();
        s.set_channel(id, ch).unwrap();
    }
    s.arm_all(None);
    s
}

fn fake(channels: u16, signal: FakeSignal, speed: FakeSpeed) -> Device {
    Device::fake(FakeConfig {
        channels,
        buffer_frames: B,
        signal,
        speed,
        ..FakeConfig::default()
    })
}

fn manual(channels: u16) -> Device {
    fake(channels, FakeSignal::Counter, FakeSpeed::Manual)
}

fn open(dev: &Device, opts: RecorderOptions) -> Recorder {
    Recorder::open(dev, &InputConfig::default(), opts).unwrap()
}

fn folder(dir: &TestDir) -> RecordingFolder {
    RecordingFolder::create(dir.0.join("rec")).unwrap()
}

/// Reads one track's samples of a take.
fn read_track(folder: &RecordingFolder, take: &Take, track_id: u32) -> Vec<f32> {
    let f = take.files.iter().find(|f| f.track_id == track_id).unwrap();
    let path = folder.root().join(&take.folder).join(&f.file);
    let mut r = WavReader::open(&path).unwrap();
    let mut out = vec![0.0; r.info().num_samples as usize];
    assert_eq!(r.read_f32(&mut out).unwrap(), out.len());
    out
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

/// Asserts that `samples` are the Counter signal of `channel` starting at
/// device frame `first`.
fn assert_counter(samples: &[f32], channel: u16, first: u64) {
    for (i, &s) in samples.iter().enumerate() {
        let frame = first + i as u64;
        assert_eq!(
            decode_counter(s),
            Some((channel, (frame % 32_768) as u32)),
            "channel {channel}, sample {i} (device frame {frame})"
        );
    }
}

fn wait_event(
    rec: &Recorder,
    timeout: Duration,
    pred: impl Fn(&RecorderEvent) -> bool,
) -> RecorderEvent {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rec.events().recv_timeout(left) {
            Ok(e) if pred(&e) => return e,
            Ok(_) => {}
            Err(_) => panic!("timed out waiting for an event"),
        }
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

// ------------------------------------------------------------------- takes

#[test]
fn record_and_splice_on_exact_frames() {
    let dir = TestDir::new("exact");
    let folder = folder(&dir);
    let mut rec = open(&manual(4), RecorderOptions::default());
    rec.input_mut().step(10).unwrap(); // 640 frames of monitoring, not recorded
    let session = Session::new(show(&[1, 2, 3, 4]), None);
    assert_eq!(rec.record(folder.clone(), session).unwrap(), 1);
    rec.input_mut().step(100).unwrap();
    rec.splice().unwrap();
    rec.input_mut().step(50).unwrap();
    let s = rec.stop().unwrap();

    assert_eq!(s.takes.len(), 2);
    let (t1, t2) = (&s.takes[0], &s.takes[1]);
    assert_eq!(
        (t1.id, t1.start_sample, t1.length_samples, t1.spliced),
        (1, 0, 6400, false)
    );
    assert_eq!(
        (t2.id, t2.start_sample, t2.length_samples, t2.spliced),
        (2, 6400, 3200, true)
    );
    for ch in 1..=4u16 {
        let id = u32::from(ch);
        assert_counter(&read_track(&folder, t1, id), ch, 640);
        assert_counter(&read_track(&folder, t2, id), ch, 640 + 6400);
    }
    // The second take's bext carries its real start (pre-opened, then updated).
    let f = &t2.files[0];
    let info = WavReader::open(folder.root().join(&t2.folder).join(&f.file))
        .unwrap()
        .info()
        .clone();
    let bext = info.bext.unwrap();
    assert_eq!(bext.time_reference, 6400);
    assert_eq!(bext.description, "T1 - take 002");
    assert_eq!(rec.input().stats().dropped_frames(), 0);
}

#[test]
fn ten_splices_under_load_lose_zero_samples() {
    let dir = TestDir::new("load");
    let folder = folder(&dir);
    let channels: Vec<u32> = (1..=64).collect();
    let dev = fake(64, FakeSignal::Counter, FakeSpeed::Unthrottled);
    let mut rec = open(&dev, RecorderOptions::default());
    rec.record(folder.clone(), Session::new(show(&channels), None))
        .unwrap();
    // The unthrottled fake device waits for the writer (backpressure), so its
    // clock can stand still while a slow disk catches up. Two splices at one
    // frame are one splice (no empty take), so each splice waits until the
    // device has moved on. A real device's clock never stops.
    let wait_past = |frame: u64| {
        let t0 = std::time::Instant::now();
        loop {
            let now = rec.input().stats().frames();
            if now > frame {
                return now;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "device stalled");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // At or after the record start frame.
    let mut last = rec.input().stats().frames();
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(25));
        wait_past(last);
        rec.splice().unwrap();
        last = rec.input().stats().frames();
    }
    std::thread::sleep(Duration::from_millis(25));
    wait_past(last);
    let s = rec.stop().unwrap();

    assert_eq!(s.takes.len(), 11);
    assert_eq!(rec.input().stats().dropped_frames(), 0);
    let total: u64 = s.takes.iter().map(|t| t.length_samples).sum();
    assert!(total > 10_000, "only {total} frames recorded");
    // Takes line up end to end.
    for w in s.takes.windows(2) {
        assert_eq!(w[1].start_sample, w[0].start_sample + w[0].length_samples);
        assert!(w[1].spliced);
    }
    // Concatenating each track's takes reproduces the source exactly.
    for ch in [1u16, 2, 33, 63, 64] {
        let all: Vec<f32> = s
            .takes
            .iter()
            .flat_map(|t| read_track(&folder, t, u32::from(ch)))
            .collect();
        assert_eq!(all.len() as u64, total);
        let (_, first) = decode_counter(all[0]).unwrap();
        assert_counter(&all, ch, u64::from(first));
    }
    // FR-44: 24-bit statistics, with no dropouts.
    assert_eq!(rec.input().stats().dropouts(), 0);
    check_stats(folder.root(), &s);
}

#[test]
fn takes_shared_by_newly_armed_tracks() {
    // SPEC: Kick and Snare record 001 and 002; then Vocal and Bass are armed;
    // all four record 003.
    let dir = TestDir::new("shared");
    let folder = folder(&dir);
    let mut rec = open(&manual(4), RecorderOptions::default());
    let mut sh = show(&[1, 2, 3, 4]);
    sh.rename_from_list("Kick\nSnare\nVocal\nBass");
    sh.disarm_all();
    sh.set_armed(1, true, Some(4)).unwrap();
    sh.set_armed(2, true, Some(4)).unwrap();

    rec.record(folder.clone(), Session::new(sh, None)).unwrap();
    rec.input_mut().step(5).unwrap();
    rec.splice().unwrap();
    rec.input_mut().step(5).unwrap();
    let mut s = rec.stop().unwrap();
    assert_eq!(
        s.takes.iter().map(|t| t.files.len()).collect::<Vec<_>>(),
        [2, 2]
    );

    s.show.arm_all(Some(4));
    rec.input_mut().step(3).unwrap();
    assert_eq!(rec.record(folder.clone(), s).unwrap(), 3);
    rec.input_mut().step(5).unwrap();
    let s = rec.stop().unwrap();
    let t3 = s.take(3).unwrap();
    let mut files: Vec<&str> = t3.files.iter().map(|f| f.file.as_str()).collect();
    files.sort();
    assert_eq!(
        files,
        [
            "Bass_003.wav",
            "Kick_003.wav",
            "Snare_003.wav",
            "Vocal_003.wav"
        ]
    );
    // Stop + record continues the timeline end to end.
    assert_eq!(t3.start_sample, 640);
    assert_eq!(names(&folder.audio_dir()), ["T001", "T002", "T003"]);
}

#[test]
fn fr22_tracks_above_device_channels_are_skipped() {
    let dir = TestDir::new("fr22");
    let folder = folder(&dir);
    let mut rec = open(&manual(32), RecorderOptions::default());
    rec.record(folder.clone(), Session::new(show(&[1, 2, 33]), None))
        .unwrap();
    rec.input_mut().step(4).unwrap();
    let s = rec.stop().unwrap();
    let ids: Vec<u32> = s.takes[0].files.iter().map(|f| f.track_id).collect();
    assert_eq!(ids, [1, 2]);
    assert_eq!(s.show.track(3).unwrap().channel, 33);
    assert_counter(&read_track(&folder, &s.takes[0], 2), 2, 0);
}

#[test]
fn nothing_to_record_and_stop_when_idle_are_errors() {
    let dir = TestDir::new("errors");
    let folder = folder(&dir);
    let mut rec = open(&manual(2), RecorderOptions::default());
    let mut sh = show(&[1, 2]);
    sh.disarm_all();
    assert!(matches!(
        rec.record(folder.clone(), Session::new(sh, None)),
        Err(EngineError::NothingToRecord)
    ));
    assert!(matches!(rec.stop(), Err(EngineError::NotRecording)));
    assert!(names(&folder.audio_dir()).is_empty(), "no take was claimed");
}

// ----------------------------------------------------------------- markers

#[test]
fn markers_land_on_exact_frames_across_a_splice() {
    let dir = TestDir::new("markers");
    let folder = folder(&dir);
    let mut rec = open(&manual(2), RecorderOptions::default());
    rec.record(folder.clone(), Session::new(show(&[1, 2]), None))
        .unwrap();
    rec.input_mut().step(10).unwrap();
    rec.add_marker("Song 1").unwrap(); // frame 640, take 1
    rec.input_mut().step(10).unwrap();
    rec.splice().unwrap(); // frame 1280
    rec.input_mut().step(5).unwrap();
    rec.add_marker("Song 2").unwrap(); // frame 1600 = take 2 + 320
    rec.input_mut().step(5).unwrap();
    let s = rec.stop().unwrap();

    let m: Vec<(u32, u64, &str)> = s
        .markers
        .iter()
        .map(|m| (m.take, m.position_samples, m.name.as_str()))
        .collect();
    assert_eq!(m, [(1, 640, "Song 1"), (2, 320, "Song 2")]);
    assert_eq!(s.marker_timeline_position(&s.markers[1]), Some(1600));
    // Also in each take's WAV cue chunk.
    for (take, pos, name) in [(&s.takes[0], 640, "Song 1"), (&s.takes[1], 320, "Song 2")] {
        for f in &take.files {
            let info = WavReader::open(folder.root().join(&take.folder).join(&f.file))
                .unwrap()
                .info()
                .clone();
            assert_eq!(info.markers.len(), 1);
            assert_eq!(
                (info.markers[0].position, info.markers[0].label.as_str()),
                (pos, name)
            );
        }
    }
}

// ------------------------------------------------------------- auto-splice

#[test]
fn auto_splice_every_n_minutes() {
    let dir = TestDir::new("auto");
    let folder = folder(&dir);
    let opts = RecorderOptions {
        auto_splice: AutoSplice {
            every_minutes: Some(0.01), // 0.6 s = 28 800 frames at 48 kHz
            every_gb: None,
        },
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(2), opts);
    rec.record(folder.clone(), Session::new(show(&[1, 2]), None))
        .unwrap();
    rec.input_mut().step(1000).unwrap(); // 64 000 frames
    let s = rec.stop().unwrap();
    let lens: Vec<u64> = s.takes.iter().map(|t| t.length_samples).collect();
    assert_eq!(lens, [28_800, 28_800, 6_400]);
    assert_counter(&read_track(&folder, &s.takes[1], 1), 1, 28_800);
}

#[test]
fn auto_splice_by_file_size() {
    let dir = TestDir::new("autogb");
    let folder = folder(&dir);
    let opts = RecorderOptions {
        auto_splice: AutoSplice {
            every_minutes: None,
            every_gb: Some(30_000.0 / 1e9), // 30 kB of pcm24 = 10 000 samples
        },
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(1), opts);
    rec.record(folder.clone(), Session::new(show(&[1]), None))
        .unwrap();
    rec.input_mut().step(500).unwrap(); // 32 000 frames
    let s = rec.stop().unwrap();
    let lens: Vec<u64> = s.takes.iter().map(|t| t.length_samples).collect();
    assert_eq!(lens, [10_000, 10_000, 10_000, 2_000]);
}

// -------------------------------------------------------------------- peaks

#[test]
fn streamed_peaks_equal_peaks_rebuilt_from_the_wavs() {
    let dir = TestDir::new("peaks");
    let folder = folder(&dir);
    let dev = fake(2, FakeSignal::Sine { amplitude: 0.8 }, FakeSpeed::Manual);
    let mut rec = open(&dev, RecorderOptions::default());
    rec.record(folder.clone(), Session::new(show(&[1, 2]), None))
        .unwrap();
    rec.input_mut().step(150).unwrap(); // 9600 frames
    rec.splice().unwrap();
    rec.input_mut().step(33).unwrap(); // 2112 frames: partial last peak
    let s = rec.stop().unwrap();

    let mut streamed: std::collections::HashMap<(u32, u32), Vec<Peak>> = Default::default();
    for e in rec.events().try_iter() {
        if let RecorderEvent::Peaks {
            take,
            track_id,
            first,
            peaks,
        } = e
        {
            let v = streamed.entry((take, track_id)).or_default();
            assert_eq!(v.len() as u64, first, "peak events arrive in order");
            v.extend(peaks);
        }
    }
    for take in &s.takes {
        for f in &take.files {
            let wav = folder.root().join(&take.folder).join(&f.file);
            let rebuilt = peaks_from_wav(&wav).unwrap();
            let cached =
                read_peaks(folder.peaks_path(take.id, &f.file), take.length_samples).unwrap();
            assert_eq!(
                cached, rebuilt,
                "peak file, take {} track {}",
                take.id, f.track_id
            );
            assert_eq!(streamed[&(take.id, f.track_id)], rebuilt.peaks, "events");
        }
    }
    assert_eq!(names(&folder.peaks_dir()), ["T001", "T002"]);
}

// ------------------------------------------------------------------ dropouts

#[test]
fn dropout_is_filled_with_silence_at_the_exact_frame() {
    let dir = TestDir::new("dropout");
    let folder = folder(&dir);
    let opts = RecorderOptions {
        ring_seconds: 0.01, // 480 frames: holds 7 blocks of 64
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(4), opts);
    rec.record(folder.clone(), Session::new(show(&[1, 2, 3, 4]), None))
        .unwrap();
    rec.set_writer_paused(true).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    rec.input_mut().step(20).unwrap(); // 7 fit, 13 dropped
    assert_eq!(rec.input().stats().dropped_frames(), 13 * 64);
    assert_eq!(rec.input().stats().dropouts(), 13);
    rec.set_writer_paused(false).unwrap();
    // Wait until the writer has filled every gap, so the ring is empty again.
    let mut filled = 0;
    while filled < 13 * 64 {
        if let RecorderEvent::Dropout { frames } = wait_event(&rec, Duration::from_secs(10), |e| {
            matches!(e, RecorderEvent::Dropout { .. })
        }) {
            filled += frames;
        }
    }
    // The ring is empty again; 5 blocks fit (the ring holds 7).
    rec.input_mut().step(5).unwrap();
    let s = rec.stop().unwrap();
    assert_eq!(
        rec.input().stats().dropped_frames(),
        13 * 64,
        "no further drops"
    );

    let t = &s.takes[0];
    assert_eq!(t.length_samples, 25 * 64, "timeline length kept");
    for ch in 1..=4u16 {
        let x = read_track(&folder, t, u32::from(ch));
        assert_counter(&x[..448], ch, 0);
        assert!(x[448..1280].iter().all(|&v| v == 0.0), "gap is silence");
        assert_counter(&x[1280..], ch, 1280);
    }
}

// ------------------------------------------------------------- disk / files

#[test]
fn disk_nearly_full_stops_cleanly() {
    let dir = TestDir::new("disk");
    let folder = folder(&dir);
    let opts = RecorderOptions {
        free_space: Arc::new(|_: &Path| Ok(100 * 1024 * 1024)), // below the 512 MB floor
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(2), opts);
    rec.record(folder.clone(), Session::new(show(&[1, 2]), None))
        .unwrap();
    rec.input_mut().step(10).unwrap();
    let low = wait_event(&rec, Duration::from_secs(10), |e| {
        matches!(e, RecorderEvent::DiskLow { .. })
    });
    assert!(matches!(low, RecorderEvent::DiskLow { seconds_left } if seconds_left < 1800.0));
    let stopped = wait_event(&rec, Duration::from_secs(10), |e| {
        matches!(e, RecorderEvent::Stopped { .. })
    });
    let RecorderEvent::Stopped { session, reason } = stopped else {
        unreachable!()
    };
    assert_eq!(reason, StopReason::DiskFull);
    // Files and session are complete and readable.
    let saved = folder.load_session().unwrap();
    assert_eq!(saved, *session);
    let x = read_track(&folder, &saved.takes[0], 1);
    assert_eq!(x.len() as u64, saved.takes[0].length_samples);
    assert!(matches!(rec.stop(), Err(EngineError::NotRecording)));
}

#[test]
fn disk_warning_only_keeps_recording() {
    let dir = TestDir::new("diskwarn");
    let folder = folder(&dir);
    // 2 tracks × 3 bytes × 48 kHz = 288 kB/s; 200 MB ≈ 11.6 min: warn, no stop.
    let opts = RecorderOptions {
        free_space: Arc::new(|_: &Path| Ok(200_000_000)),
        disk_stop_bytes: 0,
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(2), opts);
    rec.record(folder.clone(), Session::new(show(&[1, 2]), None))
        .unwrap();
    rec.input_mut().step(10).unwrap();
    wait_event(&rec, Duration::from_secs(10), |e| {
        matches!(e, RecorderEvent::DiskLow { .. })
    });
    rec.input_mut().step(10).unwrap();
    let s = rec.stop().unwrap();
    assert_eq!(s.takes[0].length_samples, 1280);
}

#[test]
fn autosave_while_recording_and_unused_take_removed_on_stop() {
    let dir = TestDir::new("autosave");
    let folder = folder(&dir);
    let opts = RecorderOptions {
        autosave_interval: Duration::from_millis(1),
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(2), opts);
    rec.record(folder.clone(), Session::new(show(&[1, 2]), None))
        .unwrap();
    // session.json exists from the first take on; the next take is pre-opened.
    assert_eq!(folder.load_session().unwrap().takes.len(), 1);
    assert_eq!(names(&folder.audio_dir()), ["T001", "T002"]);
    rec.input_mut().step(10).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while folder
        .load_autosave()
        .ok()
        .flatten()
        .is_none_or(|s| s.takes[0].length_samples == 0)
    {
        assert!(Instant::now() < deadline, "no autosave with progress");
        std::thread::sleep(Duration::from_millis(5));
    }
    let s = rec.stop().unwrap();
    // The unused pre-opened take is gone; the clean stop removed the autosave.
    assert_eq!(names(&folder.audio_dir()), ["T001"]);
    assert_eq!(names(&folder.peaks_dir()), ["T001"]);
    assert_eq!(folder.load_autosave().unwrap(), None);
    assert_eq!(folder.load_session().unwrap(), s);
}

#[test]
fn dropping_the_recorder_finishes_the_recording() {
    let dir = TestDir::new("drop");
    let folder = folder(&dir);
    {
        let mut rec = open(&manual(2), RecorderOptions::default());
        rec.record(folder.clone(), Session::new(show(&[1, 2]), None))
            .unwrap();
        rec.input_mut().step(7).unwrap();
    }
    let s = folder.load_session().unwrap();
    assert_eq!(s.takes[0].length_samples, 7 * 64);
    assert_counter(&read_track(&folder, &s.takes[0], 2), 2, 0);
    assert_eq!(names(&folder.audio_dir()), ["T001"]);
}

#[test]
fn recover_after_a_crash_fixes_take_lengths_from_the_wavs() {
    let dir = TestDir::new("recover");
    let folder = folder(&dir);
    let mut rec = open(&manual(2), RecorderOptions::default());
    rec.record(folder.clone(), Session::new(show(&[1, 2]), None))
        .unwrap();
    rec.input_mut().step(10).unwrap();
    rec.splice().unwrap();
    rec.input_mut().step(5).unwrap();
    rec.add_marker("late").unwrap();
    rec.input_mut().step(1).unwrap();
    let full = rec.stop().unwrap();
    drop(rec);
    assert!(!needs_recovery(&folder));
    assert_eq!(recover(&folder).unwrap().map(|r| r.session), None);

    // A crash: session.json was saved at the splice (take 2 empty); the
    // last autosave lacks take 2 and has a stale take 1 length.
    let mut at_splice = full.clone();
    at_splice.takes[1].length_samples = 0;
    at_splice.markers.clear();
    folder.save_session(&at_splice).unwrap();
    let mut auto = full.clone();
    auto.takes.truncate(1);
    auto.takes[0].length_samples = 100;
    folder.save_autosave(&auto).unwrap();
    assert!(needs_recovery(&folder));

    let r = recover(&folder).unwrap().unwrap();
    assert_eq!(r.session.takes, full.takes);
    assert_eq!(r.fixed_takes, vec![(1, 100, 640), (2, 0, 6 * 64)]);
    assert_eq!(folder.load_session().unwrap(), r.session);
    assert!(!needs_recovery(&folder), "autosave moved");
    assert!(r.autosave_moved_to.is_file());
    // Nothing to do a second time; the WAVs were never touched.
    assert!(recover(&folder).unwrap().is_none());
    assert_counter(&read_track(&folder, &r.session.takes[1], 2), 2, 640);
}

#[test]
fn disk_time_left_measures_an_existing_ancestor() {
    let dir = TestDir::new("disk");
    let (free, secs) = disk_time_left(
        &dir.0.join("not/yet"),
        2,
        48_000,
        osmt_core::SampleFormat::Pcm24,
    )
    .unwrap();
    assert!(free > 0);
    assert!((secs - free as f64 / (48_000.0 * 3.0 * 2.0)).abs() < 1e-6);
}

// ------------------------------------------------------- auto-markers (FR-27)

const AUTO_RATE: u32 = 8_000;

/// A manual fake device at 8 kHz whose channel 1 plays `parts` (seconds,
/// loud?) once from frame 0, then loops; channel 2 is silent.
fn auto_device(parts: &[(f64, bool)]) -> Device {
    let mut clip = Vec::new();
    for &(secs, loud) in parts {
        let n = (secs * f64::from(AUTO_RATE)) as usize;
        clip.extend((0..n).map(|i| match (loud, i % 2) {
            (false, _) => 0.0,
            (true, 0) => 0.3,
            (true, _) => -0.3,
        }));
    }
    Device::fake(FakeConfig {
        channels: 2,
        sample_rate: AUTO_RATE,
        buffer_frames: B,
        signal: FakeSignal::Clips(Arc::new(vec![clip])),
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

fn auto_show(enabled: bool) -> ShowConfig {
    let mut s = show(&[1, 2]);
    s.sample_rate = AUTO_RATE;
    s.auto_markers = Some(osmt_core::AutoMarkerSettings {
        enabled,
        ..Default::default()
    });
    s
}

fn step_seconds(rec: &mut Recorder, secs: f64) {
    let blocks = (secs * f64::from(AUTO_RATE) / f64::from(B)).round() as usize;
    rec.input_mut().step(blocks).unwrap();
}

fn wait_marker(rec: &Recorder, name: &str) {
    wait_event(
        rec,
        Duration::from_secs(20),
        |e| matches!(e, RecorderEvent::MarkerAdded(m) if m.name == name),
    );
}

fn cue_labels(folder: &RecordingFolder, take: &Take) -> Vec<(u64, String)> {
    let f = &take.files[0];
    let info = WavReader::open(folder.root().join(&take.folder).join(&f.file))
        .unwrap()
        .info()
        .clone();
    info.markers
        .iter()
        .map(|m| (m.position, m.label.clone()))
        .collect()
}

#[test]
fn auto_markers_find_songs_and_place_ends_back_across_a_splice() {
    use osmt_core::{MarkerKind, MarkerSource};
    let dir = TestDir::new("automark");
    let folder = folder(&dir);
    let dev = auto_device(&[
        (12.0, false),
        (20.0, true),
        (12.0, false),
        (10.0, true),
        (20.0, false),
    ]);
    let opts = RecorderOptions {
        ring_seconds: 80.0,
        // A splice at 36 s, in the silence after song 1 and before its end
        // marker is found (at 42 s).
        auto_splice: AutoSplice {
            every_minutes: Some(0.6),
            every_gb: None,
        },
        ..RecorderOptions::default()
    };
    let mut rec = open(&dev, opts);
    rec.record(folder.clone(), Session::new(auto_show(true), None))
        .unwrap();
    wait_event(&rec, Duration::from_secs(5), |e| {
        matches!(
            e,
            RecorderEvent::AutoMarkers(Some(AutoState::WaitingForSilence))
        )
    });
    step_seconds(&mut rec, 65.0);
    wait_marker(&rec, "Song 2 end");
    let s = rec.stop().unwrap();

    let r = u64::from(AUTO_RATE);
    let got: Vec<_> = s
        .markers
        .iter()
        .map(|m| {
            (
                m.name.as_str(),
                m.take,
                s.marker_timeline_position(m).unwrap(),
                m.source,
                m.kind,
            )
        })
        .collect();
    let start = Some(MarkerKind::SongStart);
    let end = Some(MarkerKind::SongEnd);
    let auto = MarkerSource::Auto;
    assert_eq!(
        got,
        [
            ("Song 1", 1, 12 * r, auto, start),
            ("Song 1 end", 1, 32 * r, auto, end),
            ("Song 2", 2, 44 * r, auto, start),
            ("Song 2 end", 2, 54 * r, auto, end),
        ]
    );
    assert_eq!(s.takes[1].start_sample, 36 * r);
    // Take 1 was closed before its end marker was found: the marker is in
    // the session only. Take 2's markers are in its WAV cue chunks too.
    assert_eq!(
        cue_labels(&folder, &s.takes[0]),
        [(12 * r, "Song 1".into())]
    );
    assert_eq!(
        cue_labels(&folder, &s.takes[1]),
        [(8 * r, "Song 2".into()), (18 * r, "Song 2 end".into())]
    );
    // The audio itself is untouched.
    let t1 = read_track(&folder, &s.takes[0], 1);
    assert_eq!(t1.len() as u64, 36 * r);
    assert!(t1[..(12 * r) as usize].iter().all(|&x| x == 0.0));
    assert!((t1[(12 * r) as usize] - 0.3).abs() < 1e-6);
}

#[test]
fn manual_markers_start_songs_and_auto_markers_switch_off_live() {
    use osmt_core::{MarkerKind, MarkerSource};
    let dir = TestDir::new("automark-live");
    let folder = folder(&dir);
    let dev = auto_device(&[
        (15.0, false),
        (10.0, true),
        (15.0, false),
        (5.0, true),
        (15.0, false),
    ]);
    let opts = RecorderOptions {
        ring_seconds: 80.0,
        ..RecorderOptions::default()
    };
    let mut rec = open(&dev, opts);
    rec.record(folder.clone(), Session::new(auto_show(true), None))
        .unwrap();
    step_seconds(&mut rec, 15.0);
    wait_event(&rec, Duration::from_secs(20), |e| {
        matches!(e, RecorderEvent::AutoMarkers(Some(AutoState::Silent)))
    });
    // The engineer marks the song by hand just before the band starts.
    rec.add_marker("Opener").unwrap(); // frame 15 s
    step_seconds(&mut rec, 21.0); // to 36 s: the end is found at 35 s
    wait_marker(&rec, "Opener end");
    rec.set_auto_markers(None).unwrap();
    wait_event(&rec, Duration::from_secs(5), |e| {
        matches!(e, RecorderEvent::AutoMarkers(None))
    });
    step_seconds(&mut rec, 24.0); // a second song at 40 s: not marked
    let s = rec.stop().unwrap();

    let r = u64::from(AUTO_RATE);
    let got: Vec<_> = s
        .markers
        .iter()
        .map(|m| (m.name.as_str(), m.position_samples, m.source, m.kind))
        .collect();
    assert_eq!(
        got,
        [
            // It started a song for the detector, so it is a song start
            // (FR-27, FR-29), named by hand as there is no setlist.
            (
                "Opener",
                15 * r,
                MarkerSource::Manual,
                Some(MarkerKind::SongStart)
            ),
            (
                "Opener end",
                25 * r,
                MarkerSource::Auto,
                Some(MarkerKind::SongEnd)
            ),
        ]
    );
}

#[test]
fn go_and_auto_markers_name_songs_from_the_setlist() {
    use osmt_core::{MarkerKind, MarkerSource, Setlist};
    let dir = TestDir::new("setlist");
    let folder = folder(&dir);
    let dev = auto_device(&[
        (12.0, false),
        (10.0, true), // auto start: Opener
        (14.0, false),
        (10.0, true), // after Go at 34 s: Closer (picked)
        (14.0, false),
        (5.0, true), // setlist used up: Song 3
        (15.0, false),
    ]);
    let opts = RecorderOptions {
        ring_seconds: 100.0,
        ..RecorderOptions::default()
    };
    let mut show = auto_show(true);
    let mut setlist = Setlist::default();
    for name in ["Opener", "Ballad", "Closer"] {
        setlist.add(name);
    }
    show.setlist = Some(setlist);
    let mut rec = open(&dev, opts);
    rec.record(folder.clone(), Session::new(show, None))
        .unwrap();
    wait_event(&rec, Duration::from_secs(5), |e| {
        matches!(e, RecorderEvent::NextSong(Some(1)))
    });
    step_seconds(&mut rec, 33.0);
    wait_marker(&rec, "Opener end");
    rec.set_next_song(Some(3)).unwrap();
    wait_event(&rec, Duration::from_secs(5), |e| {
        matches!(e, RecorderEvent::NextSong(Some(3)))
    });
    step_seconds(&mut rec, 1.0);
    rec.add_marker_from("Go", MarkerSource::Go).unwrap(); // 34 s
    step_seconds(&mut rec, 46.0);
    wait_marker(&rec, "Song 3 end");
    let s = rec.stop().unwrap();

    let r = u64::from(AUTO_RATE);
    let start = Some(MarkerKind::SongStart);
    let end = Some(MarkerKind::SongEnd);
    let (auto, go) = (MarkerSource::Auto, MarkerSource::Go);
    let got: Vec<_> = s
        .markers
        .iter()
        .map(|m| {
            (
                m.name.as_str(),
                m.position_samples,
                m.source,
                m.kind,
                m.song,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("Opener", 12 * r, auto, start, Some(1)),
            ("Opener end", 22 * r, auto, end, Some(1)),
            ("Closer", 34 * r, go, start, Some(3)),
            ("Closer end", 46 * r, auto, end, Some(3)),
            ("Song 3", 60 * r, auto, start, None),
            ("Song 3 end", 65 * r, auto, end, None),
        ]
    );
    assert_eq!(s.song_starts(), [(1, 12 * r), (3, 34 * r)]);
    // The WAV cue names match the session.
    let cues = cue_labels(&folder, &s.takes[0]);
    let want: Vec<(u64, String)> = s
        .markers
        .iter()
        .map(|m| (m.position_samples, m.name.clone()))
        .collect();
    assert_eq!(cues, want);
}

#[test]
fn auto_markers_off_in_the_show_place_nothing() {
    let dir = TestDir::new("automark-off");
    let folder = folder(&dir);
    let dev = auto_device(&[(12.0, false), (5.0, true), (12.0, false)]);
    let opts = RecorderOptions {
        ring_seconds: 40.0,
        ..RecorderOptions::default()
    };
    let mut rec = open(&dev, opts);
    rec.record(folder.clone(), Session::new(auto_show(false), None))
        .unwrap();
    wait_event(&rec, Duration::from_secs(5), |e| {
        matches!(e, RecorderEvent::AutoMarkers(None))
    });
    step_seconds(&mut rec, 30.0);
    let s = rec.stop().unwrap();
    assert!(s.markers.is_empty());
}

// ------------------------------------------------------------------ report

#[test]
fn show_report_after_stop_and_for_an_older_recording() {
    let dir = TestDir::new("report");
    let folder = folder(&dir);
    let mut rec = open(&manual(4), RecorderOptions::default());
    rec.record(folder.clone(), Session::new(show(&[1, 2, 3, 4]), None))
        .unwrap();
    rec.input_mut().step(100).unwrap();
    rec.splice().unwrap();
    rec.input_mut().step(50).unwrap();
    let s = rec.stop().unwrap();
    check_stats(folder.root(), &s);
    let session_json = std::fs::read(folder.session_path()).unwrap();
    let audio_before = names(&folder.root().join("Audio/T001"));

    // At the stop: the writer's statistics, nothing measured.
    let no = std::sync::atomic::AtomicBool::new(false);
    let run = osmt_core::ReportRun {
        dropout_frames: 0,
        backup_stopped: None,
        print_silence_frames: 0,
        schedule: Vec::new(),
    };
    let a = make_report(&folder, &s, Some(run), &no, &mut |_| {}).unwrap();
    assert_eq!(a.parent().unwrap(), folder.reports_dir());
    let name = a.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("Show report ") && name.ends_with(".html"),
        "{name}"
    );
    let html_a = std::fs::read_to_string(&a).unwrap();
    assert!(html_a.contains("<tr><th>Dropouts</th><td>none</td></tr>"));

    // An older recording (no `stats`): measured from the WAVs, the same
    // track table; session.json is not changed.
    let mut old = s.clone();
    for t in &mut old.takes {
        for f in &mut t.files {
            f.stats = None;
        }
    }
    let mut seen = Vec::new();
    let b = make_report(&folder, &old, None, &no, &mut |d| seen.push(d)).unwrap();
    assert_ne!(a, b, "never overwrites");
    assert_eq!(seen.last(), Some(&1.0));
    assert!(
        seen.windows(2).all(|w| w[0] <= w[1]),
        "progress only goes up"
    );
    let html_b = std::fs::read_to_string(&b).unwrap();
    let tracks = |h: &str| h[h.find("<h2>Tracks</h2>").unwrap()..].to_owned();
    assert_eq!(tracks(&html_a), tracks(&html_b));
    assert!(html_b.contains("not known: this report was made after the recording"));
    assert_eq!(std::fs::read(folder.session_path()).unwrap(), session_json);
    assert_eq!(names(&folder.root().join("Audio/T001")), audio_before);
    assert_eq!(names(&folder.reports_dir()).len(), 2, "no .part left");
    assert_eq!(
        latest_report(&folder).as_deref().map(|p| p.parent()),
        Some(Some(folder.reports_dir().as_path()))
    );

    // A missing file is reported, not fatal; Cancel writes nothing.
    std::fs::remove_file(
        folder
            .root()
            .join(&old.takes[1].folder)
            .join(&old.takes[1].files[0].file),
    )
    .unwrap();
    let c = make_report(&folder, &old, None, &no, &mut |_| {}).unwrap();
    assert!(std::fs::read_to_string(&c)
        .unwrap()
        .contains("Not measured: Audio/T002/T1_002.wav"));
    let yes = std::sync::atomic::AtomicBool::new(true);
    assert!(matches!(
        make_report(&folder, &old, None, &yes, &mut |_| {}),
        Err(EngineError::ReportCancelled)
    ));
    assert_eq!(names(&folder.reports_dir()).len(), 3);
}
