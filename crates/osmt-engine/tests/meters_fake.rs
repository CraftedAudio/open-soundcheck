// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 4 acceptance tests: meters on the fake device (FR-11), channel
//! identity, clip, speed, and the callback staying allocation-free (NFR-01).

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::{Duration, Instant};

use osmt_engine::*;

// Any allocation inside the audio callback (wrapped in assert_no_alloc)
// aborts this test binary.
// Debug builds only: assert_no_alloc compiles the checker out of release.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

fn manual(channels: u16, signal: FakeSignal) -> FakeConfig {
    FakeConfig {
        channels,
        buffer_frames: 64,
        signal,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    }
}

/// Waits until the stream has processed `frames` frames (or panics after 20 s).
fn wait_frames(stream: &InputStream, frames: u64) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while stream.stats().frames() < frames {
        assert!(Instant::now() < deadline, "fake device too slow");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn each_meter_shows_its_own_channel() {
    // Channel N carries level N/1000: any channel offset shows up.
    let levels: Vec<f32> = (1..=64).map(|n| n as f32 / 1000.0).collect();
    let dev = Device::fake(manual(64, FakeSignal::Levels(levels.clone())));
    let mut s = open_input(&dev, &InputConfig::default()).unwrap();
    assert_eq!(s.channels(), 64);
    s.step(10).unwrap();
    assert_eq!(s.stats().frames(), 640);
    assert_eq!(s.stats().callbacks(), 10);
    for (ch, want) in levels.iter().enumerate() {
        assert_eq!(s.meters().take_peak(ch), *want, "channel {}", ch + 1);
    }
    assert!((0..64).all(|ch| !s.meters().clipped(ch)));
}

#[test]
fn clip_shows_on_the_clipping_channel_only() {
    let dev = Device::fake(manual(4, FakeSignal::Levels(vec![0.5, 0.9, 1.0, 0.25])));
    let mut s = open_input(&dev, &InputConfig::default()).unwrap();
    s.step(1).unwrap();
    let clipped: Vec<bool> = (0..4).map(|c| s.meters().clipped(c)).collect();
    assert_eq!(clipped, [false, false, true, false]);
    s.meters().reset_clips();
    assert!(!s.meters().clipped(2));
}

#[test]
fn meter_reader_on_sine_device() {
    let dev = Device::fake(FakeConfig {
        channels: 8,
        signal: FakeSignal::Sine { amplitude: 0.5 },
        speed: FakeSpeed::Unthrottled,
        ..FakeConfig::default()
    });
    let stream = open_input(&dev, &InputConfig::default()).unwrap();
    wait_frames(&stream, 48_000);
    let mut reader = MeterReader::new(8);
    let values = reader.update(stream.meters(), Instant::now());
    for (ch, v) in values.iter().enumerate() {
        // A -6.02 dBFS sine reads within 0.1 dB.
        assert!((v.level_db + 6.02).abs() < 0.1, "ch {}: {v:?}", ch + 1);
        assert!(!v.clip);
    }
}

#[test]
fn silence_reads_floor() {
    let dev = Device::fake(manual(2, FakeSignal::Silence));
    let mut s = open_input(&dev, &InputConfig::default()).unwrap();
    s.step(3).unwrap();
    let mut reader = MeterReader::new(2);
    let v = reader.update(s.meters(), Instant::now())[0];
    assert_eq!(v.level_db, MIN_DB);
}

#[test]
fn faster_than_real_time() {
    let dev = Device::fake(FakeConfig {
        channels: 64,
        buffer_frames: 480,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Unthrottled,
        ..FakeConfig::default()
    });
    let start = Instant::now();
    let stream = open_input(&dev, &InputConfig::default()).unwrap();
    // 10 s of 64-channel audio.
    wait_frames(&stream, 480_000);
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn real_time_speed_is_paced() {
    let dev = Device::fake(FakeConfig {
        channels: 2,
        buffer_frames: 480,
        speed: FakeSpeed::RealTime,
        ..FakeConfig::default()
    });
    let stream = open_input(&dev, &InputConfig::default()).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let frames = stream.stats().frames();
    // ~24 000 frames in 0.5 s at 48 kHz; generous bounds for busy CI runners.
    assert!((4_800..=48_000).contains(&frames), "{frames} frames");
    drop(stream); // stops and joins the device thread
}

#[test]
fn input_config_overrides_rate_and_buffer() {
    let dev = Device::fake(manual(2, FakeSignal::Silence));
    let mut s = open_input(
        &dev,
        &InputConfig {
            sample_rate: Some(96_000),
            buffer_frames: Some(32),
        },
    )
    .unwrap();
    assert_eq!((s.sample_rate(), s.buffer_frames()), (96_000, Some(32)));
    s.step(2).unwrap();
    assert_eq!(s.stats().frames(), 64);
    assert_eq!(s.poll_errors(), 0);
}

#[test]
fn stepping_a_threaded_stream_is_refused() {
    let dev = Device::fake(FakeConfig {
        speed: FakeSpeed::Unthrottled,
        ..FakeConfig::default()
    });
    let mut s = open_input(&dev, &InputConfig::default()).unwrap();
    assert!(matches!(s.step(1), Err(EngineError::NotSteppable)));
}

#[test]
fn fake_host_lists_and_opens() {
    let devices = list_devices(FAKE_HOST).unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].input_channels, 64);
    let dev = open_device(Some("fake"), None).unwrap();
    assert_eq!(dev.info.host, FAKE_HOST);
    assert!(matches!(
        open_device(Some("NoSuchHost"), None),
        Err(EngineError::UnknownHost(_))
    ));
}
