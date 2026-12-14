// SPDX-License-Identifier: GPL-3.0-or-later

//! The stereo mix against 0.8's (FR-39, FR-48, NFR-15).
//!
//! 0.8 summed the stereo mix in the device callbacks; 0.9 sums it on the
//! stereo mix's own thread. These tests run the recorder and the player on
//! the fake device with gain changes, pauses, splices, section switches, a
//! seek and a loop, and compare every bit of the sum before the master and
//! limiter with what v0.8.0 gave: the hashes below were made by this same
//! file compiled into v0.8.0. Signals and gains are plain numbers (no
//! sines or decibels), so the result is the same on every platform.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use osmt_core::{
    Anchor, GainSchedule, RecordingFolder, Session, ShowConfig, ShowFolder, TrackMode,
};
use osmt_wav::{Bext, SampleFormat, WavSpec, WavWriter, WriterOptions};

use crate::stereo::MixBus;
use crate::*;

const RATE: u32 = 48_000;
/// Not a power of two, so ramps round.
const B: u32 = 250;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("osmt-golden-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Show").join("Show Media")).unwrap();
        TestDir(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Deterministic noise in ±0.5, 24-bit values.
fn noise(seed: u32, len: usize) -> Vec<f32> {
    let mut x = seed.wrapping_mul(2_654_435_761) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            ((x >> 9) as i32 - (1 << 22)) as f32 / (1u32 << 23) as f32
        })
        .collect()
}

fn device(channels: u16, buffer_frames: u32) -> Device {
    let clips = (0..channels)
        .map(|c| noise(u32::from(c) + 1, 9973 + 10 * usize::from(c)))
        .collect();
    Device::fake(FakeConfig {
        name: "Golden".into(),
        channels,
        sample_rate: RATE,
        buffer_frames,
        signal: FakeSignal::Clips(Arc::new(clips)),
        speed: FakeSpeed::Manual,
    })
}

/// FNV-1a over the samples' bits (−0 counts as 0).
#[derive(Debug, PartialEq)]
struct Hash(u64, usize);

impl Hash {
    fn new() -> Self {
        Hash(0xcbf2_9ce4_8422_2325, 0)
    }

    fn add(&mut self, v: &[f32]) {
        for s in v {
            for b in (s + 0.0).to_bits().to_le_bytes() {
                self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        self.1 += v.len();
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !ok() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A gain between −1.2 and 1.2 that is no round number.
fn gain(k: u32) -> f32 {
    ((k * 7919) % 2401) as f32 / 1000.5 - 1.2
}

#[test]
fn live_inputs_of_every_block_size_sum_like_0_8() {
    let mut h = Hash::new();
    // Below, at and above the mixing step.
    for block in [37, 250, 1024, 2500] {
        let bus = MixBus::new();
        let mut rec = Recorder::open(
            &device(5, block),
            &InputConfig::default(),
            RecorderOptions {
                mix_bus: Some(bus.clone()),
                ..RecorderOptions::default()
            },
        )
        .unwrap();
        for k in 0..40u32 {
            if k == 20 {
                // The last channel leaves the mix, another one joins.
                rec.set_mix_input_gains(&[(0.5, 0.5), (0.0, 0.0), (0.1, 0.0), (0.0, -0.3)]);
            } else if k % 3 == 0 {
                let g: Vec<_> = (0..5).map(|c| (gain(k + c), gain(k * 5 + c))).collect();
                rec.set_mix_input_gains(&g);
            }
            if k == 2 {
                bus.enable_for_test();
            }
            rec.input_mut().step(1).unwrap();
            h.add(&bus.drain_for_test(0));
        }
    }
    assert_eq!(h, LIVE);
}

fn media(dir: &TestDir, samples: &[f32]) -> String {
    let path = dir.0.join("Show").join("Show Media").join("a.wav");
    let spec = WavSpec {
        sample_rate: RATE,
        format: SampleFormat::F32,
    };
    let bext = Bext::new("a", 0, SystemTime::UNIX_EPOCH);
    let mut w = WavWriter::create_new(&path, spec, &bext, WriterOptions::default()).unwrap();
    w.write_samples(samples).unwrap();
    w.finish().unwrap();
    "Show Media/a.wav".into()
}

/// Records four inputs with a play track on channel 5 for 240 blocks,
/// with splices after 70 and 151; also returns the play track's sum.
fn record(dir: &TestDir) -> (RecordingFolder, Session, Hash) {
    let mut show = ShowConfig::new("golden", 5).unwrap();
    show.sample_format = osmt_core::SampleFormat::F32;
    show.arm_all(None);
    show.set_mode(5, TrackMode::Play).unwrap();
    let f = media(dir, &noise(99, 40_000));
    show.add_segment(5, &f, Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    let show_dir = dir.0.join("Show");
    let dev = device(5, B);
    let bus = MixBus::new();
    let mut rec = Recorder::open(
        &dev,
        &InputConfig::default(),
        RecorderOptions {
            mix_bus: Some(bus.clone()),
            ..RecorderOptions::default()
        },
    )
    .unwrap();
    rec.open_play_output(&dev, &OutputConfig::default(), &show, Some(&show_dir))
        .unwrap();
    // A fixed number of blocks, however long the cue takes: the recording
    // always starts at the same input and output frame.
    for _ in 0..300 {
        rec.step_play_output(1).unwrap();
        rec.input_mut().step(1).unwrap();
        if !rec.play_cued() {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(rec.play_cued(), "cue never filled");
    bus.enable_for_test();
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let mut session = Session::new(show, None);
    session.show_folder = Some(ShowFolder::new(&show_dir, folder.root()));
    rec.record(folder.clone(), session).unwrap();
    let (mut play, mut length) = (Hash::new(), 0);
    for k in 0..240u32 {
        if k % 17 == 0 {
            rec.set_mix_play_gain(5, gain(k), gain(k + 3));
        }
        rec.step_play_output(1).unwrap();
        rec.input_mut().step(1).unwrap();
        length += bus.drain_for_test(0).len();
        play.add(&bus.drain_for_test(1));
        if k == 70 || k == 151 {
            rec.splice().unwrap();
        }
    }
    assert_eq!(length, 2 * 240 * B as usize);
    let s = rec.stop().unwrap();
    assert_eq!(s.takes.len(), 3);
    (folder, s, play)
}

#[test]
fn play_tracks_and_playback_with_splices_and_sections_sum_like_0_8() {
    let dir = TestDir::new("play");
    let (folder, s, play) = record(&dir);
    let length = s.timeline_length();
    let bus = MixBus::new();
    let mut p = Player::open_with_mix(
        &device(5, B),
        &OutputConfig::default(),
        &folder,
        &s,
        PlayerOptions {
            ring_seconds: 8.0,
            prefill_seconds: 6.0,
            range: None,
        },
        Some(&bus),
    )
    .unwrap();
    for id in 1..=5 {
        p.set_mix_gain(id, gain(id), gain(id + 40)).unwrap();
    }
    bus.enable_for_test();
    let mut h = Hash::new();
    let mut block = |p: &mut Player| {
        p.step(1).unwrap();
        h.add(&bus.drain_for_test(0));
    };
    wait("not buffered", || p.is_buffered());
    p.play();
    // The base mix, from the atomics, with a change on the way.
    for k in 0..30 {
        if k == 11 {
            p.set_mix_gain(2, 0.0, 0.7).unwrap();
            p.set_mix_gain(4, 0.0, 0.0).unwrap();
        }
        block(&mut p);
    }
    // Section mixes while playing: ramped to, then a section start inside a
    // block, one within another's ramp, one at the first splice.
    let list = |k: u32| -> Vec<(u32, f32, f32)> {
        (1..=5).map(|id| (id, gain(k + id), gain(k * id))).collect()
    };
    let splice = s.takes[1].start_sample;
    let mut sched = GainSchedule {
        base: list(3),
        sections: vec![
            (10_111, list(10)),
            (10_333, list(20)),
            (splice, list(30)),
            (splice + 5_001, vec![(1, 0.0, 0.0), (3, 0.25, 0.5)]),
        ],
    };
    p.set_mix_schedule(Some(&sched));
    for _ in 30..110 {
        block(&mut p);
    }
    // Another schedule, then pause, seek into a ramp, play on.
    sched.sections[3].1 = list(77);
    sched.sections.push((s.takes[2].start_sample, list(50)));
    p.set_mix_schedule(Some(&sched));
    for _ in 0..20 {
        block(&mut p);
    }
    p.pause();
    block(&mut p);
    p.seek(10_120);
    let end = Instant::now() + Duration::from_secs(20);
    while !p.is_buffered() {
        assert!(Instant::now() < end, "not buffered after the seek");
        p.step(1).unwrap();
        bus.drain_for_test(0);
        std::thread::sleep(Duration::from_millis(1));
    }
    p.play();
    for _ in 0..200 {
        block(&mut p);
    }
    // Back to the atomics' gains, from a loop across the second splice.
    p.pause();
    block(&mut p);
    let cut = s.takes[2].start_sample;
    p.set_loop(Some((cut - 2000, cut + 10_001)));
    p.seek(cut - 900);
    let end = Instant::now() + Duration::from_secs(20);
    while !p.is_buffered() {
        assert!(Instant::now() < end, "not buffered after the loop");
        p.step(1).unwrap();
        bus.drain_for_test(0);
        std::thread::sleep(Duration::from_millis(1));
    }
    p.play();
    for k in 0..120 {
        if k == 85 {
            p.set_mix_schedule(None);
        }
        block(&mut p);
    }
    assert_eq!(p.underrun_frames(), 0);
    assert_eq!(length, 240 * u64::from(B));
    assert_eq!((play, h), (PLAY, PLAYBACK));
}

// What v0.8.0 gives (FNV-1a of the samples, number of samples).
const LIVE: Hash = Hash(14_945_052_016_468_285_103, 289_636);
const PLAY: Hash = Hash(12_918_419_380_474_432_739, 120_000);
const PLAYBACK: Hash = Hash(9_817_792_698_461_557_589, 226_000);
