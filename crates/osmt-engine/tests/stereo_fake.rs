// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 31 on the fake device: the stereo mix (FR-39, NFR-12). A
//! stereo device on its own clock (200 ppm fast or slow) or at another
//! rate gets the expected gain-and-pan sum with a steady latency; in
//! playback the switch moves the playback from the device outputs to the
//! stereo mix; while recording, files, printed tracks and device outputs
//! are identical with the stereo mix on, off, stalled or failed, or its
//! thread stalled (NFR-15), with no dropouts; a main-device pair carries the mix; the limiter holds full
//! scale.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use osmt_core::strip_presets::factory_presets;
use osmt_core::{
    Anchor, RecordingFolder, Session, ShowConfig, ShowFolder, StripKind, TrackMix, TrackMode,
};
use osmt_engine::*;
use osmt_wav::{Bext, SampleFormat, WavReader, WavSpec, WavWriter, WriterOptions};

// Any allocation inside an audio callback aborts this test binary.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const RATE: u32 = 48_000;
const B: usize = 256;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-stereo-{name}-{}-{}",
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

/// Channel N carries the constant `levels[N-1]`.
fn dc(levels: &[f32]) -> FakeSignal {
    FakeSignal::Clips(Arc::new(levels.iter().map(|&v| vec![v]).collect()))
}

fn main_device(channels: u16, signal: FakeSignal) -> Device {
    Device::fake(FakeConfig {
        name: "Main".into(),
        channels,
        sample_rate: RATE,
        buffer_frames: B as u32,
        signal,
        speed: FakeSpeed::Manual,
    })
}

fn phones(rate: u32) -> Device {
    Device::fake(FakeConfig {
        name: "Phones".into(),
        channels: 2,
        sample_rate: rate,
        buffer_frames: B as u32,
        signal: FakeSignal::Silence,
        speed: FakeSpeed::Manual,
    })
}

fn mix(level_db: f64, pan: f64) -> (f32, f32) {
    TrackMix {
        level_db,
        pan,
        ..TrackMix::default()
    }
    .gains()
}

/// Frames the fake stereo device takes per step: small, so it plays
/// almost continuously as a real device's converter does.
const DEV_STEP: usize = 32;

/// Runs the main device for `seconds` and the stereo device on its own
/// clock (`ppm` fast, at `out_rate`); `main` steps
/// the main device's callbacks one block, `each` sees every stereo block
/// with the main time in seconds.
fn run(
    st: &mut StereoOut,
    seconds: f64,
    out_rate: u32,
    ppm: f64,
    mut main: impl FnMut(),
    mut each: impl FnMut(f64, &[f32], &StereoStatus),
) {
    let blocks = (seconds * f64::from(RATE) / B as f64) as u64;
    let speed = f64::from(out_rate) / f64::from(RATE) * (1.0 + ppm * 1e-6);
    let mut dev = 0u64;
    for k in 1..=blocks {
        main();
        while st.pump() > 0 {}
        let due = (k * B as u64) as f64 * speed;
        while (dev + DEV_STEP as u64) as f64 <= due {
            let out = st.step_device(DEV_STEP).unwrap();
            dev += DEV_STEP as u64;
            let t = (k * B as u64) as f64 / f64::from(RATE);
            each(t, &out, &st.status());
        }
    }
}

#[test]
fn a_drifting_device_at_any_rate_gets_the_mix_with_a_steady_latency() {
    // FR-39: 200 ppm fast, 200 ppm slow, and 44.1 kHz against 48 kHz.
    let g1 = mix(-6.0, -0.5);
    let g2 = mix(0.0, 0.5);
    let want = (0.4 * g1.0 + 0.2 * g2.0, 0.4 * g1.1 + 0.2 * g2.1);
    for (out_rate, ppm) in [
        (48_000, 200.0),
        (48_000, -200.0),
        (44_100, 0.0),
        (44_100, 200.0),
    ] {
        let bus = MixBus::new();
        let dev = main_device(4, dc(&[0.4, 0.2, 0.9, 0.9]));
        let mut rec = Recorder::open(
            &dev,
            &InputConfig::default(),
            RecorderOptions {
                mix_bus: Some(bus.clone()),
                ..RecorderOptions::default()
            },
        )
        .unwrap();
        // Channels 3 and 4 are not in the mix.
        rec.set_mix_input_gains(&[g1, g2]);
        let ph = phones(out_rate);
        let mut st =
            StereoOut::open(&bus, RATE, &ph, StereoTarget::Device { left: 0 }, true).unwrap();
        let mut latencies = Vec::new();
        let mut corrections = Vec::new();
        let mut worst: f32 = 0.0;
        let mut last = None;
        run(
            &mut st,
            60.0,
            out_rate,
            ppm,
            || rec.input_mut().step(1).unwrap(),
            |t, out, status| {
                if t > 5.0 {
                    for f in out.chunks(2) {
                        worst = worst.max((f[0] - want.0).abs()).max((f[1] - want.1).abs());
                    }
                }
                if t > 20.0 {
                    latencies.push(status.latency_ms);
                }
                if t > 40.0 {
                    corrections.push(status.correction_ppm);
                }
                last = Some(*status);
            },
        );
        let status = last.unwrap();
        let case = format!("{out_rate} Hz, {ppm} ppm");
        assert!(worst < 2e-3, "{case}: off by {worst}");
        let (lo, hi) = latencies
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
        assert!(hi - lo < 3.0, "{case}: latency {lo:.1}..{hi:.1} ms");
        assert!(
            (lo - DEFAULT_STEREO_LATENCY_MS).abs() < 6.0,
            "{case}: latency {lo:.1} ms"
        );
        // On average it corrects the clock difference.
        let mean = corrections.iter().sum::<f64>() / corrections.len() as f64;
        assert!(
            (mean - ppm).abs() < 20.0,
            "{case}: correcting {mean:.0} ppm"
        );
        assert_eq!(status.underrun_frames, 0, "{case}");
        assert_eq!(status.overflow_frames, 0, "{case}");
        assert_eq!(status.sample_rate, out_rate);
        assert_eq!(bus.dropped_frames(), 0, "{case}");
        assert_eq!(rec.input().stats().dropouts(), 0, "{case}");
    }
}

#[test]
fn the_limiter_holds_full_scale_and_counts() {
    let bus = MixBus::new();
    let dev = main_device(2, dc(&[0.9, 0.9]));
    let mut rec = Recorder::open(
        &dev,
        &InputConfig::default(),
        RecorderOptions {
            mix_bus: Some(bus.clone()),
            ..RecorderOptions::default()
        },
    )
    .unwrap();
    // Both at +6 dB in the centre: far above full scale.
    let g = mix(6.0, 0.0);
    rec.set_mix_input_gains(&[g, g]);
    let mut st = StereoOut::open(
        &bus,
        RATE,
        &phones(RATE),
        StereoTarget::Device { left: 0 },
        true,
    )
    .unwrap();
    let mut peak: f32 = 0.0;
    run(
        &mut st,
        3.0,
        RATE,
        0.0,
        || rec.input_mut().step(1).unwrap(),
        |_, out, _| {
            peak = out.iter().fold(peak, |p, v| p.max(v.abs()));
        },
    );
    assert!(peak <= 1.0 && peak > 0.9, "peak {peak}");
    assert!(st.status().limited_frames > 0);
    // Master off: silence.
    st.set_master_gain(0.0);
    let mut loud = 0.0f32;
    run(
        &mut st,
        1.0,
        RATE,
        0.0,
        || rec.input_mut().step(1).unwrap(),
        |t, out, _| {
            if t > 0.5 {
                loud = out.iter().fold(loud, |p, v| p.max(v.abs()));
            }
        },
    );
    assert!(loud < 1e-3, "{loud}");
}

/// Records `seconds` of the main device's DC channels; returns the folder
/// and session.
fn record_dc(dir: &TestDir, levels: &[f32], seconds: f64) -> (RecordingFolder, Session) {
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let mut show = ShowConfig::new("dc", levels.len()).unwrap();
    show.sample_format = osmt_core::SampleFormat::F32;
    show.arm_all(None);
    let dev = main_device(levels.len() as u16, dc(levels));
    let mut rec =
        Recorder::open(&dev, &InputConfig::default(), RecorderOptions::default()).unwrap();
    rec.record(folder.clone(), Session::new(show, None))
        .unwrap();
    let blocks = (seconds * f64::from(RATE) / B as f64) as usize;
    rec.input_mut().step(blocks).unwrap();
    let s = rec.stop().unwrap();
    (folder, s)
}

#[test]
fn in_playback_the_switch_moves_the_playback_to_the_stereo_mix() {
    let dir = TestDir::new("play");
    let (folder, s) = record_dc(&dir, &[0.5, 0.25], 3.0);
    let bus = MixBus::new();
    let dev = main_device(2, FakeSignal::Silence);
    let mut p = Player::open_with_mix(
        &dev,
        &OutputConfig::default(),
        &folder,
        &s,
        PlayerOptions::default(),
        Some(&bus),
    )
    .unwrap();
    let (g1, g2) = (mix(0.0, -1.0), mix(-6.0, 1.0));
    p.set_mix_gain(1, g1.0, g1.1).unwrap();
    p.set_mix_gain(2, g2.0, g2.1).unwrap();
    assert!(p.set_mix_gain(9, 1.0, 1.0).is_err());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !p.is_buffered() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let mut st = StereoOut::open(
        &bus,
        RATE,
        &phones(RATE),
        StereoTarget::Device { left: 0 },
        true,
    )
    .unwrap();
    p.set_device_outputs(false);
    p.play();
    let mut outs = Vec::new();
    let mut stereo = Vec::new();
    run(
        &mut st,
        1.5,
        RATE,
        0.0,
        || outs.push(p.step(1).unwrap()),
        |t, out, _| {
            if t > 0.5 {
                stereo.extend_from_slice(out);
            }
        },
    );
    // The device outputs are silent from the first block (ramped down
    // over it, from silence before playing).
    assert!(outs.iter().flatten().all(|&v| v == 0.0));
    let want = (0.5 * g1.0 + 0.25 * g2.0, 0.5 * g1.1 + 0.25 * g2.1);
    for f in stereo.chunks(2) {
        assert!(
            (f[0] - want.0).abs() < 2e-3 && (f[1] - want.1).abs() < 2e-3,
            "{f:?}"
        );
    }
    // Back to the device outputs: exact again after one ramped block.
    p.set_device_outputs(true);
    p.step(1).unwrap();
    let out = p.step(1).unwrap();
    for f in out.chunks(2) {
        assert_eq!(f, [0.5, 0.25]);
    }
}

// ------------------------------------------------- identical recordings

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

/// T1, T2 record channels 1–2; P3 plays and prints on channel 3.
fn print_show(dir: &TestDir) -> ShowConfig {
    let mut s = ShowConfig::new("test", 4).unwrap();
    for id in 1..=4u32 {
        s.set_channel(id, id).unwrap();
    }
    s.sample_format = osmt_core::SampleFormat::F32;
    s.arm_all(None);
    s.set_mode(3, TrackMode::Play).unwrap();
    s.set_print(3, true).unwrap();
    s.set_send(&[3], -6.0).unwrap();
    let a: Vec<f32> = (0..20_000).map(ramp).collect();
    let f = media(dir, "a.wav", &a);
    s.add_segment(3, &f, Anchor::Fixed { time_s: 0.0 }).unwrap();
    s
}

fn read_wav(path: &Path) -> Vec<f32> {
    let mut r = WavReader::open(path).unwrap();
    let mut v = vec![0.0; r.info().num_samples as usize];
    let n = r.read_f32(&mut v).unwrap();
    v.truncate(n);
    v
}

/// What a recording produced: the device outputs, every file's samples by
/// track, the dropouts and the printed silence.
#[derive(Debug, PartialEq)]
struct Outcome {
    outputs: Vec<f32>,
    files: Vec<(u32, Vec<f32>)>,
    dropouts: u64,
    print_missing: u64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Stereo {
    Off,
    /// On, the stereo device never plays (stalled), then fails and is
    /// dropped half-way.
    StalledThenFailed,
    /// On, playing on a second device.
    Playing,
    /// On, but the mix thread never runs: its rings fill up (NFR-15).
    MixThreadStalled,
    /// On, with a channel strip on every track (FR-48).
    Strips,
    /// The same, but the strips are too much for the computer: only part
    /// of the audio that arrives is mixed.
    StripsOverloaded,
}

impl Stereo {
    fn strips(self) -> bool {
        matches!(self, Stereo::Strips | Stereo::StripsOverloaded)
    }
}

fn record_with(stereo: Stereo) -> Outcome {
    let dir = TestDir::new("same");
    let sh = print_show(&dir);
    let dev = main_device(4, FakeSignal::Counter);
    let bus = MixBus::new();
    let mut rec = Recorder::open(
        &dev,
        &InputConfig::default(),
        RecorderOptions {
            ring_seconds: 10.0,
            play_head_seconds: 0.02,
            mix_bus: (stereo != Stereo::Off).then(|| bus.clone()),
            ..RecorderOptions::default()
        },
    )
    .unwrap();
    rec.input_mut().step(3).unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !rec.play_cued() {
        assert!(Instant::now() < deadline, "cue never filled");
        rec.step_play_output(1).unwrap();
        rec.input_mut().step(1).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    let g = mix(-3.0, 0.3);
    rec.set_mix_input_gains(&[g, g, g, g]);
    assert_eq!(rec.set_mix_play_gain(3, g.0, g.1), stereo != Stereo::Off);
    let mut st = (stereo != Stereo::Off).then(|| {
        StereoOut::open(
            &bus,
            RATE,
            &phones(44_100),
            StereoTarget::Device { left: 0 },
            true,
        )
        .unwrap()
    });
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    if stereo.strips() {
        let mut show = sh.clone();
        for (id, kind) in [
            (1, StripKind::Light),
            (2, StripKind::SChannel),
            (3, StripKind::SChannel),
            (4, StripKind::Light),
        ] {
            let strip = factory_presets(kind)[0].strip.clone();
            show.set_strip(&[id], Some(strip)).unwrap();
        }
        rec.set_mix(&show, None, true);
    }
    let mut session = Session::new(sh, None);
    session.show_folder = Some(ShowFolder::new(&dir.show_dir(), folder.root()));
    rec.record(folder.clone(), session).unwrap();
    let mut outputs = Vec::new();
    for k in 0..400 {
        outputs.extend(rec.step_play_output(1).unwrap());
        rec.input_mut().step(1).unwrap();
        if let Some(s) = st.as_mut().filter(|_| stereo != Stereo::MixThreadStalled) {
            if stereo == Stereo::StripsOverloaded {
                // At most 1024 frames for every 1280.
                if k % 5 == 0 {
                    s.pump();
                }
            } else {
                while s.pump() > 0 {}
            }
            if matches!(stereo, Stereo::Playing | Stereo::Strips) {
                s.step_device(B * 441 / 480).unwrap();
            }
        }
        if k == 200 && stereo == Stereo::StalledThenFailed {
            let s = st.take().unwrap();
            s.simulate_error();
            drop(s);
        }
        if k == 300 {
            rec.splice().unwrap();
        }
    }
    if let Some(st) = &mut st {
        let dropped = st.status().dropped_frames;
        if stereo == Stereo::MixThreadStalled {
            // Counted, for both taps, and it carries on when it runs again.
            assert!(dropped > 2 * 50_000, "{dropped}");
            assert_eq!(dropped, bus.dropped_frames());
            assert!(st.pump() > 0);
        } else if stereo == Stereo::StripsOverloaded {
            // Too slow: frames are dropped, long before the rings are full.
            assert!(dropped > 10_000, "{dropped}");
            assert_eq!(bus.dropped_frames(), 0);
        } else {
            assert_eq!(dropped, 0);
        }
    }
    for id in [1, 2, 3] {
        let ran = rec.strip_meters(id).map(|m| m.take().output > 0.0);
        assert_eq!(ran, stereo.strips().then_some(true), "strip of track {id}");
    }
    let s = rec.stop().unwrap();
    let mut files = Vec::new();
    for id in [1, 2, 3] {
        let mut all = Vec::new();
        for take in &s.takes {
            let f = take.files.iter().find(|f| f.track_id == id).unwrap();
            all.extend(read_wav(&folder.root().join(&take.folder).join(&f.file)));
        }
        files.push((id, all));
    }
    Outcome {
        outputs,
        files,
        dropouts: rec.input().stats().dropouts(),
        print_missing: rec.print_missing_frames(),
    }
}

#[test]
fn recordings_and_outputs_are_identical_with_the_stereo_mix_on_off_or_failing() {
    // NFR-12.
    let off = record_with(Stereo::Off);
    assert_eq!(off.dropouts, 0);
    assert_eq!(off.print_missing, 0);
    assert!(off.files.iter().all(|(_, v)| v.len() > 50_000));
    assert!(off.outputs.iter().any(|&v| v != 0.0));
    for case in [
        Stereo::Playing,
        Stereo::StalledThenFailed,
        Stereo::MixThreadStalled,
        Stereo::Strips,
        Stereo::StripsOverloaded,
    ] {
        let on = record_with(case);
        assert!(on == off, "{case:?} differs");
    }
}

#[test]
fn a_main_device_pair_carries_the_mix_and_leaves_the_other_outputs() {
    let dir = TestDir::new("pair");
    let mut sh = print_show(&dir);
    sh.set_channel(4, 4).unwrap();
    // Two DC inputs, the play track on output 3; the pair is outputs 1–2.
    let dev = main_device(4, dc(&[0.4, 0.2, 0.0, 0.0]));
    let bus = MixBus::new();
    let mut rec = Recorder::open(
        &dev,
        &InputConfig::default(),
        RecorderOptions {
            play_head_seconds: 0.02,
            mix_bus: Some(bus.clone()),
            ..RecorderOptions::default()
        },
    )
    .unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &sh, Some(&dir.show_dir()))
        .unwrap();
    let (g1, g2) = (mix(0.0, -1.0), mix(0.0, 1.0));
    rec.set_mix_input_gains(&[g1, g2]);
    let mut st =
        StereoOut::open(&bus, RATE, &dev, StereoTarget::MainPair { left: 0 }, false).unwrap();
    assert!(!st.has_stream());
    let mut tail = Vec::new();
    for k in 0..400 {
        let out = rec.step_play_output(1).unwrap();
        rec.input_mut().step(1).unwrap();
        while st.pump() > 0 {}
        if k > 300 {
            tail.extend(out);
        }
    }
    for f in tail.chunks(4) {
        assert!(
            (f[0] - 0.4).abs() < 2e-3 && (f[1] - 0.2).abs() < 2e-3,
            "{f:?}"
        );
        assert_eq!(f[3], 0.0, "output 4 untouched");
    }
    assert_eq!(st.status().underrun_frames, 0);
    // Off: the pair is the device outputs again.
    drop(st);
    let out = rec.step_play_output(1).unwrap();
    assert!(out.chunks(4).all(|f| f[0] == 0.0 && f[1] == 0.0));
}
