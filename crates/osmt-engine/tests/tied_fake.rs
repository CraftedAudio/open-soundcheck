// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 19 on the fake device: tied segments, Go and the click
//! (FR-30, FR-31, NFR-01, NFR-11).
//!
//! - Go starts a song's tied segments within one buffer, sample-exact at
//!   the marker frame (with positive and negative offsets); the pre-loaded
//!   head hands over to the disk ring on the exact sample; a repeated song
//!   plays them again; Go is started once although the writer reports it
//!   again.
//! - A slow media reader during a tied start causes play underruns but no
//!   recording dropout, and the segment stays on its samples.
//! - An auto-marker start skips exactly the elapsed samples; a song that
//!   does not allow it is not started by an auto-marker.
//! - Click beats land on exact samples, while stopped and across tempo
//!   changes at song markers (also one found late) and by hand.
//!
//! Every callback runs under `assert_no_alloc`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use osmt_core::{
    Anchor, AutoMarkerSettings, ClickSettings, ClickSound, MarkerKind, RecordingFolder, Session,
    Setlist, ShowConfig, ShowFolder, Tempo, TrackMode,
};
use osmt_engine::*;
use osmt_wav::{Bext, SampleFormat, WavReader, WavSpec, WavWriter, WriterOptions};

// Any allocation inside an audio callback aborts this test binary.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block
const RATE: u32 = 48_000;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-tied-{name}-{}-{}",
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

/// Writes a 32-bit float media file into the show's media folder; returns
/// its path relative to the show folder.
fn media(dir: &TestDir, name: &str, rate: u32, samples: &[f32]) -> String {
    let path = dir.show_dir().join("Show Media").join(name);
    let spec = WavSpec {
        sample_rate: rate,
        format: SampleFormat::F32,
    };
    let bext = Bext::new(name, 0, SystemTime::now());
    let mut w = WavWriter::create_new(&path, spec, &bext, WriterOptions::default()).unwrap();
    w.write_samples(samples).unwrap();
    w.finish().unwrap();
    format!("Show Media/{name}")
}

fn device(channels: usize, rate: u32, signal: FakeSignal) -> Device {
    Device::fake(FakeConfig {
        channels: channels as u16,
        sample_rate: rate,
        buffer_frames: B as u32,
        signal,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// Steps the output, then the input (in step, like one duplex device),
/// `blocks` times; returns the output.
fn step(rec: &mut Recorder, blocks: usize) -> Vec<f32> {
    let mut out = Vec::new();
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

/// Channel `ch` (0-based) of interleaved output with `outs` channels.
fn channel(out: &[f32], outs: usize, ch: usize) -> Vec<f32> {
    out.chunks(outs).map(|f| f[ch]).collect()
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

/// Waits until the writer has placed `n` song start markers, stepping.
fn wait_song_starts(rec: &mut Recorder, n: usize) -> Vec<f32> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen = 0;
    let mut out = Vec::new();
    while seen < n {
        assert!(Instant::now() < deadline, "song starts never placed");
        while let Ok(e) = rec.events().try_recv() {
            if matches!(&e, RecorderEvent::MarkerAdded(m) if m.kind == Some(MarkerKind::SongStart))
            {
                seen += 1;
            }
        }
        out.extend(step(rec, 1));
        std::thread::sleep(Duration::from_millis(1));
    }
    out
}

/// Recorded tracks hold the exact counter from `start` (NFR-11: never
/// touched by the play side).
fn check_recording(folder: &RecordingFolder, s: &Session, start: u64) {
    let take = &s.takes[0];
    for f in &take.files {
        let v = read_wav(&folder.root().join(&take.folder).join(&f.file));
        assert!(!v.is_empty());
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
}

/// T1, T2 record on channels 1–2; P3, P4 play on channels 3–4; songs A
/// (id 1) and B (id 2).
fn show4() -> ShowConfig {
    let mut s = ShowConfig::new("test", 4).unwrap();
    for id in 1..=4u32 {
        s.set_channel(id, id).unwrap();
    }
    s.arm_all(None);
    s.set_mode(3, TrackMode::Play).unwrap();
    s.set_mode(4, TrackMode::Play).unwrap();
    let mut l = Setlist::default();
    l.add("A");
    l.add("B");
    s.setlist = Some(l);
    s
}

fn tied(song: u32, offset_s: f64) -> Anchor {
    Anchor::Tied { song, offset_s }
}

#[test]
fn go_starts_tied_segments_sample_exact_and_heads_hand_over_to_the_ring() {
    let dir = TestDir::new("go");
    let a: Vec<f32> = (0..6000).map(|i| ramp(i, 1.0)).collect();
    let b: Vec<f32> = (0..3000).map(|i| ramp(i, -1.0)).collect();
    let c: Vec<f32> = (0..4000).map(|i| ramp(i + 10_000, 1.0)).collect();
    let mut sh = show4();
    let fa = media(&dir, "a.wav", RATE, &a);
    let fb = media(&dir, "b.wav", RATE, &b);
    let fc = media(&dir, "c.wav", RATE, &c);
    // Song A: `a` on P3 at the marker, `b` on P4 10 ms (480 frames) after;
    // song B: `c` on P3 starting 4 ms (192 frames) before its marker.
    sh.add_segment(3, &fa, tied(1, 0.0)).unwrap();
    sh.add_segment(4, &fb, tied(1, 0.01)).unwrap();
    sh.add_segment(3, &fc, tied(2, -0.004)).unwrap();

    let dev = device(4, RATE, FakeSignal::Counter);
    // Heads of 20 ms (960 frames): the rest of `a` comes from its ring.
    let opts = RecorderOptions {
        ring_seconds: 10.0,
        play_head_seconds: 0.02,
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(&dev, &InputConfig::default(), opts).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh.clone()))
        .unwrap();
    let out = step(&mut rec, 10);
    assert!(out.iter().all(|&v| v == 0.0), "tied segments wait for Go");

    // Go: song A from this frame on.
    rec.start_song("A", 1).unwrap();
    // The heads cover 960 frames; give the reader time to fill the rings
    // (a race with a slow reader is the next test).
    let settle = || std::thread::sleep(Duration::from_millis(50));
    settle();
    let out = step(&mut rec, 150); // 9600 frames
    let p3 = channel(&out, 4, 2);
    let p4 = channel(&out, 4, 3);
    let mut want3 = vec![0.0f32; 9600];
    want3[..6000].copy_from_slice(&a);
    let mut want4 = vec![0.0f32; 9600];
    want4[480..3480].copy_from_slice(&b);
    assert_eq!(
        p3, want3,
        "a from the Go frame, through the hand-over at 960"
    );
    assert_eq!(p4, want4, "b 480 frames after Go");

    // Go: song B; `c` began 192 frames before the marker: skipped.
    rec.start_song("B", 2).unwrap();
    settle();
    let out = step(&mut rec, 100);
    let p3 = channel(&out, 4, 2);
    assert_eq!(&p3[..3808], &c[192..]);
    assert!(p3[3808..].iter().all(|&v| v == 0.0));

    // Song A again: its segments play again.
    rec.start_song("A", 1).unwrap();
    settle();
    let out = step(&mut rec, 20);
    assert_eq!(&channel(&out, 4, 2)[..1280], &a[..1280]);

    // The writer reports each Go again: still started once each.
    let _ = wait_song_starts(&mut rec, 3);
    step(&mut rec, 5);
    assert_eq!(rec.play_tied_starts(), 5);
    assert_eq!(rec.play_underrun_frames(), 0);
    let s = rec.stop().unwrap();
    let after = step(&mut rec, 5);
    assert!(after.iter().all(|&v| v == 0.0), "Stop ends them");
    assert_eq!(rec.input().stats().dropouts(), 0);
    check_recording(&folder, &s, start);
    // The song starts are at the Go frames.
    let starts = s.song_starts();
    assert_eq!(starts.len(), 3);
    assert_eq!(starts[0], (1, 10 * B as u64));
}

#[test]
fn a_slow_reader_during_a_tied_start_underruns_without_recording_dropouts() {
    let dir = TestDir::new("slow");
    let a: Vec<f32> = (0..20_000).map(|i| ramp(i, 1.0)).collect();
    let mut sh = show4();
    let fa = media(&dir, "a.wav", RATE, &a);
    sh.add_segment(3, &fa, tied(1, 0.0)).unwrap();

    let dev = device(4, RATE, FakeSignal::Counter);
    let opts = RecorderOptions {
        ring_seconds: 10.0,
        play_head_seconds: 0.02,
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(&dev, &InputConfig::default(), opts).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    rec.set_play_reader_paused(true);
    rec.start_song("A", 1).unwrap();
    let out = step(&mut rec, 60); // 3840 frames
    let p3 = channel(&out, 4, 2);
    assert_eq!(&p3[..960], &a[..960], "the head plays from memory");
    assert!(p3[960..].iter().all(|&v| v == 0.0), "then silence");
    assert!(rec.play_underrun_frames() > 0, "counted");

    rec.set_play_reader_paused(false);
    std::thread::sleep(Duration::from_millis(200));
    let out = step(&mut rec, 100);
    let p3 = channel(&out, 4, 2);
    assert_eq!(&p3[..], &a[3840..3840 + 6400], "back on its samples");
    let s = rec.stop().unwrap();
    assert_eq!(rec.input().stats().dropouts(), 0);
    check_recording(&folder, &s, start);
}

#[test]
fn above_the_cap_the_next_songs_starts_are_loaded() {
    let dir = TestDir::new("cap");
    let a: Vec<f32> = (0..2000).map(|i| ramp(i, 1.0)).collect();
    let c: Vec<f32> = (0..4000).map(|i| ramp(i, -1.0)).collect();
    let mut sh = show4();
    let fa = media(&dir, "a.wav", RATE, &a);
    let fc = media(&dir, "c.wav", RATE, &c);
    sh.add_segment(3, &fa, tied(1, 0.0)).unwrap();
    sh.add_segment(3, &fc, tied(2, -0.004)).unwrap();

    let dev = device(4, RATE, FakeSignal::Counter);
    // Room for one 960-frame head only.
    let opts = RecorderOptions {
        ring_seconds: 10.0,
        play_head_seconds: 0.02,
        play_head_bytes: 960 * 4,
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(&dev, &InputConfig::default(), opts).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    let warned = rec
        .events()
        .try_iter()
        .any(|e| matches!(&e, RecorderEvent::Error(m) if m.contains("no pre-loaded start")));
    assert!(warned, "the cap is reported");
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    rec.start_song("A", 1).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let out = step(&mut rec, 40);
    assert_eq!(&channel(&out, 4, 2)[..2000], &a[..]);
    // A has ended and B is next: its start is loaded in A's place.
    let _ = wait_song_starts(&mut rec, 1);
    step(&mut rec, 5);
    std::thread::sleep(Duration::from_millis(200));
    // With the reader stopped, only memory can play it.
    rec.set_play_reader_paused(true);
    std::thread::sleep(Duration::from_millis(20));
    rec.start_song("B", 2).unwrap();
    let out = step(&mut rec, 10);
    assert_eq!(&channel(&out, 4, 2)[..], &c[192..192 + 640], "from memory");
    rec.set_play_reader_paused(false);
    rec.stop().unwrap();
}

/// Output frames of `out` (from output frame `first`) where the click
/// should sound: beats `(frame, accent)`, each sound cut by the next.
fn expected_click(
    first: u64,
    len: usize,
    beats: &[(u64, bool)],
    sound: ClickSound,
    gain: f32,
    rate: u32,
) -> Vec<f32> {
    let normal = click_sound(sound, false, rate);
    let accent = click_sound(sound, true, rate);
    let mut v = vec![0.0f32; len];
    for (i, &(b, acc)) in beats.iter().enumerate() {
        let s = if acc { &accent } else { &normal };
        let stop = beats.get(i + 1).map_or(u64::MAX, |n| n.0);
        for (j, &x) in s.iter().enumerate() {
            let f = b + j as u64;
            if f >= stop || f < first || f >= first + len as u64 {
                continue;
            }
            v[(f - first) as usize] = x * gain;
        }
    }
    v
}

fn beats(anchor: u64, t: Tempo, rate: u32, from_n: u64, count: u64) -> Vec<(u64, bool)> {
    let p = t.period_frames(rate);
    (from_n..from_n + count)
        .map(|n| {
            (
                osmt_core::click::beat_frame(anchor, p, n),
                n.is_multiple_of(u64::from(t.beats_per_bar)),
            )
        })
        .collect()
}

#[test]
fn click_beats_land_on_exact_samples_stopped_at_go_and_by_hand() {
    let dir = TestDir::new("click");
    let mut sh = show4();
    sh.setlist.as_mut().unwrap().songs[0].bpm = Some(100.0);
    sh.setlist.as_mut().unwrap().songs[0].time_sig = Some([3, 4]);
    let settings = ClickSettings {
        track_id: 3,
        sound: ClickSound::Woodblock,
        accent: true,
        level_db: -6.0,
    };
    let gain = settings.gain();
    sh.click = Some(settings.clone());

    let dev = device(4, RATE, FakeSignal::Counter);
    let opts = RecorderOptions {
        ring_seconds: 30.0,
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(&dev, &InputConfig::default(), opts).unwrap();
    rec.set_click(Some(settings));
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);

    // Practice while stopped: 120 BPM in 4/4, beat 1 now.
    let t120 = Tempo::new(120.0, 4).unwrap();
    let c0 = rec.input().stats().frames();
    rec.set_click_on(true, t120);
    assert_eq!(rec.click(), (true, Some(t120)));
    let out = step(&mut rec, 1500); // 2 s
    let want = expected_click(
        c0,
        out.len() / 4,
        &beats(c0, t120, RATE, 0, 5),
        ClickSound::Woodblock,
        gain,
        RATE,
    );
    assert_eq!(channel(&out, 4, 2), want, "beats at 0, 0.5, 1, 1.5 s");
    assert_eq!(rec.click_beats(), 4);
    assert!(
        channel(&out, 4, 3).iter().all(|&v| v == 0.0),
        "only its track"
    );

    // Recording; Go on song A (100 BPM, 3/4) between beats: beat 1 there.
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    let out0 = step(&mut rec, 100);
    let g = rec.input().stats().frames();
    rec.start_song("A", 1).unwrap();
    let out = step(&mut rec, 2250); // 3 s
    let first = g - 100 * B as u64;
    let mut all = channel(&out0, 4, 2);
    all.extend(channel(&out, 4, 2));
    let t100 = Tempo::new(100.0, 3).unwrap();
    let mut grid: Vec<(u64, bool)> = beats(c0, t120, RATE, 0, 20)
        .into_iter()
        .filter(|&(b, _)| b < g)
        .collect();
    grid.extend(beats(g, t100, RATE, 0, 6));
    let want = expected_click(first, all.len(), &grid, ClickSound::Woodblock, gain, RATE);
    assert_eq!(all, want, "the song's tempo from the Go frame");
    assert_eq!(rec.click(), (true, Some(t100)));

    // By hand (tap): 150 BPM from the next beat on, keeping the bar.
    let now = rec.input().stats().frames();
    let p100 = t100.period_frames(RATE);
    let next = osmt_core::click::next_beat(g, p100, now);
    let next_frame = osmt_core::click::beat_frame(g, p100, next);
    let bar = next % 3;
    let t150 = Tempo::new(150.0, 3).unwrap();
    rec.set_click_tempo(t150);
    let out = step(&mut rec, 1500);
    let mut grid: Vec<(u64, bool)> = beats(g, t100, RATE, 0, 40)
        .into_iter()
        .filter(|&(b, _)| b < next_frame)
        .collect();
    grid.extend(
        beats(next_frame, t150, RATE, 0, 8)
            .into_iter()
            .enumerate()
            .map(|(i, (b, _))| (b, (bar + i as u64).is_multiple_of(3))),
    );
    let want = expected_click(now, out.len() / 4, &grid, ClickSound::Woodblock, gain, RATE);
    assert_eq!(channel(&out, 4, 2), want, "150 BPM from the next beat");

    // Off: silence at once.
    rec.set_click_on(false, t120);
    let out = step(&mut rec, 100);
    assert!(out.iter().all(|&v| v == 0.0));
    rec.stop().unwrap();
    assert_eq!(rec.play_underrun_frames(), 0);
    assert_eq!(rec.input().stats().dropouts(), 0);
}

const AUTO_RATE: u32 = 8_000;

#[test]
fn an_auto_marker_start_skips_exactly_the_elapsed_samples() {
    let dir = TestDir::new("auto");
    // Channel 1: 1.5 s silence, 3 s sound, 1.5 s silence, 2 s sound.
    let mut clip = Vec::new();
    for (secs, loud) in [(1.5, false), (3.0, true), (1.5, false), (2.0, true)] {
        let n = (secs * f64::from(AUTO_RATE)) as usize;
        clip.extend((0..n).map(|i| match (loud, i % 2) {
            (false, _) => 0.0f32,
            (true, 0) => 0.3,
            (true, _) => -0.3,
        }));
    }
    let dev = device(3, AUTO_RATE, FakeSignal::Clips(Arc::new(vec![clip])));
    // T1 records channel 1; P2 (segments) and P3 (click) play.
    let mut sh = ShowConfig::new("auto", 3).unwrap();
    sh.sample_rate = AUTO_RATE;
    sh.arm_all(None);
    sh.set_mode(2, TrackMode::Play).unwrap();
    sh.set_mode(3, TrackMode::Play).unwrap();
    sh.auto_markers = Some(AutoMarkerSettings {
        enabled: true,
        silence_s: 1.0,
        min_sound_s: 0.5,
        ..AutoMarkerSettings::default()
    });
    let mut l = Setlist::default();
    let s1 = l.add("Allowed");
    let s2 = l.add("Waits for Go");
    l.songs[0].auto_start = true;
    l.songs[0].bpm = Some(120.0); // 4000 frames per beat
    sh.setlist = Some(l);
    let m1: Vec<f32> = (0..16_000).map(|i| ramp(i, 1.0)).collect();
    let f1 = media(&dir, "m1.wav", AUTO_RATE, &m1);
    let f2 = media(&dir, "m2.wav", AUTO_RATE, &m1);
    sh.add_segment(2, &f1, tied(s1, 0.0)).unwrap();
    sh.add_segment(2, &f2, tied(s2, 0.0)).unwrap();
    let click = ClickSettings {
        track_id: 3,
        sound: ClickSound::Stick,
        accent: true,
        level_db: 0.0,
    };

    let opts = RecorderOptions {
        ring_seconds: 30.0,
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(&dev, &InputConfig::default(), opts).unwrap();
    rec.set_click(Some(click));
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    rec.set_click_on(true, Tempo::new(60.0, 4).unwrap());
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let start = rec.input().stats().frames();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();

    // Step until the writer reports the first song start; the callback
    // has it from the next block on.
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    let joined = loop {
        assert!(Instant::now() < deadline, "no auto-marker");
        let mut found = false;
        while let Ok(e) = rec.events().try_recv() {
            if matches!(&e, RecorderEvent::MarkerAdded(m) if m.kind == Some(MarkerKind::SongStart))
            {
                found = true;
            }
        }
        if found {
            break start + (out.len() / 3) as u64;
        }
        out.extend(step(&mut rec, 1));
        std::thread::sleep(Duration::from_micros(300));
    };
    // To the end of the clip's second sound.
    let left = (8 * AUTO_RATE as usize).saturating_sub((joined - start) as usize) / B;
    for _ in 0..left {
        out.extend(step(&mut rec, 1));
        std::thread::sleep(Duration::from_micros(200));
    }
    let _ = wait_song_starts(&mut rec, 1);
    let s = rec.stop().unwrap();

    // The song start: where the sound began (found 0.5 s later or more).
    let starts = s.song_starts();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert_eq!(starts[0].0, s1);
    let at = start + starts[0].1;
    assert!(at < joined, "found after it began");
    let p2 = channel(&out, 3, 1);
    let j = (joined - start) as usize;
    let k = (at - start) as usize;
    // It starts once the start reaches the callback (by `joined`), late:
    // from there sample-exact, with the elapsed part skipped.
    let first = p2.iter().position(|&v| v != 0.0).unwrap();
    assert!(first > k && first <= j, "{k} < {first} <= {j}");
    let len = 16_000 - (first - k);
    assert_eq!(
        &p2[first..first + len],
        &m1[first - k..],
        "skips exactly the elapsed samples"
    );
    assert!(
        p2[first + len..].iter().all(|&v| v == 0.0),
        "song 2 does not allow auto starts"
    );
    assert_eq!(rec.play_tied_starts(), 1);

    // The click joined song 1's grid (beat 1 on its marker) where it was.
    let t = Tempo::new(120.0, 4).unwrap();
    let p3 = channel(&out, 3, 2);
    let first_beat = osmt_core::click::next_beat(at, 4000.0, joined);
    let grid = beats(at, t, AUTO_RATE, first_beat, 20);
    let tail = &p3[j..];
    let mut want = expected_click(joined, tail.len(), &grid, ClickSound::Stick, 1.0, AUTO_RATE);
    // A beat that began just before it was found sounds with its start cut.
    let prev = osmt_core::click::beat_frame(at, 4000.0, first_beat - 1);
    let sound = click_sound(
        ClickSound::Stick,
        (first_beat - 1).is_multiple_of(4),
        AUTO_RATE,
    );
    for (i, &x) in sound.iter().enumerate() {
        let f = prev + i as u64;
        if f >= joined {
            want[(f - joined) as usize] = x;
        }
    }
    assert_eq!(tail, &want[..], "beats on song 1's grid");
    assert_eq!(rec.input().stats().dropouts(), 0);
}

#[test]
fn a_midi_song_start_starts_tied_segments_only_if_the_song_allows_it() {
    // FR-36: a program change set to "Song start" is a song start marker
    // named from the setlist; like an auto-marker, it starts the song's
    // tied segments only if the song allows automatic starts.
    let dir = TestDir::new("midi");
    let a: Vec<f32> = (0..2000).map(|i| ramp(i, 1.0)).collect();
    let mut sh = show4();
    if let Some(l) = &mut sh.setlist {
        l.songs[0].auto_start = true; // A starts by itself; B waits for Go
    }
    let fa = media(&dir, "a.wav", RATE, &a);
    sh.add_segment(3, &fa, tied(1, 0.0)).unwrap();
    sh.add_segment(3, &fa, tied(2, 0.0)).unwrap();
    let dev = device(4, RATE, FakeSignal::Counter);
    let opts = RecorderOptions {
        ring_seconds: 10.0,
        ..RecorderOptions::default()
    };
    let mut rec = Recorder::open(&dev, &InputConfig::default(), opts).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    wait_cued(&mut rec);
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    rec.record(folder.clone(), session(&dir, &folder, sh))
        .unwrap();
    step(&mut rec, 5);
    let via = Some(osmt_core::MarkerVia::Midi);
    rec.song_start_via(osmt_core::MarkerSource::Remote, via)
        .unwrap();
    let _ = wait_song_starts(&mut rec, 1);
    step(&mut rec, 60);
    assert_eq!(rec.play_tied_starts(), 1, "song A allows auto starts");
    rec.song_start_via(osmt_core::MarkerSource::Remote, via)
        .unwrap();
    let _ = wait_song_starts(&mut rec, 1);
    let out = step(&mut rec, 60);
    assert_eq!(rec.play_tied_starts(), 1, "song B waits for Go");
    assert!(channel(&out, 4, 2).iter().all(|&v| v == 0.0));
    let s = rec.stop().unwrap();
    let got: Vec<_> = s
        .markers
        .iter()
        .map(|m| (m.name.as_str(), m.kind, m.source, m.via))
        .collect();
    let start = Some(MarkerKind::SongStart);
    let r = osmt_core::MarkerSource::Remote;
    assert_eq!(got, [("A", start, r, via), ("B", start, r, via)]);
}
