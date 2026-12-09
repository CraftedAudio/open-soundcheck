// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 26 app tests: pre-roll (FR-35) through the controller on the
//! fake device. The show setting reaches the recorder with the available
//! record tracks' channels, the take starts before the press, and the
//! position and recording time count from the take's start.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use osmt_app::settings::Settings;
use osmt_app::Controller;
use osmt_core::{Session, ShowConfig};
use osmt_engine::{decode_counter, Device, FakeConfig, FakeSignal, FakeSpeed};
use osmt_wav::WavReader;

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: u64 = 64; // frames per fake block

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-preroll-{name}-{}-{}",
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

fn fake() -> Device {
    Device::fake(FakeConfig {
        channels: 8,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

fn step(ctl: &mut Controller, blocks: usize) {
    for _ in 0..blocks {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
    std::thread::sleep(Duration::from_millis(20));
}

fn read_session(root: &Path) -> Session {
    serde_json::from_slice(&std::fs::read(root.join("session.json")).unwrap()).unwrap()
}

#[test]
fn the_take_starts_before_record_and_positions_count_from_it() {
    let dir = TestDir::new("take");
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(4).unwrap();
    ctl.edit_show(|s| s.rename_from_list("Kick\nSnare\nBass\nVocal"));
    ctl.set_armed(1, true).unwrap();
    ctl.set_armed(2, true).unwrap();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    // On by default in a new show: 30 s.
    assert_eq!(ctl.show().pre_roll_s, Some(30.0));
    assert_eq!(ctl.pre_roll().unwrap().frames, 30 * 48_000);

    // All four record tracks are kept, armed or not: 4 × 48000 × 4 bytes.
    ctl.set_pre_roll(Some(1.0));
    let info = ctl.pre_roll().unwrap();
    assert_eq!(info.frames, 48_000);
    assert_eq!(info.bytes, 4 * 48_000 * 4);
    assert_eq!(ctl.show().pre_roll_s, Some(1.0));
    std::thread::sleep(Duration::from_millis(50));
    // Arming Bass just before Record still gets its pre-roll.
    step(&mut ctl, 100);
    ctl.set_armed(3, true).unwrap();
    ctl.record().unwrap();
    assert_eq!(
        ctl.position(),
        100 * B,
        "the press is 100 blocks into the take"
    );
    assert!(ctl.record_elapsed().unwrap() >= Duration::from_millis(133));
    step(&mut ctl, 10);
    ctl.stop_recording().unwrap();
    assert!(!ctl.is_recording());

    let s = read_session(&dir.0.join("rec"));
    let take = &s.takes[0];
    assert_eq!(take.pre_roll_samples, 100 * B);
    assert_eq!(take.length_samples, 110 * B);
    assert_eq!(take.files.len(), 3);
    for f in &take.files {
        let path = dir.0.join("rec").join(&take.folder).join(&f.file);
        let mut r = WavReader::open(&path).unwrap();
        let mut v = vec![0.0; r.info().num_samples as usize];
        r.read_f32(&mut v).unwrap();
        assert_eq!(v.len() as u64, 110 * B);
        for (i, &x) in v.iter().enumerate() {
            assert_eq!(decode_counter(x), Some((f.track_id as u16, i as u32)));
        }
    }
    // The app's copy of the session agrees.
    assert_eq!(ctl.session().unwrap().takes[0].pre_roll_samples, 100 * B);

    // Rehearsal: stopped for a while, then Record again. The memory fills
    // again from the stop: a short break gives everything since the stop,
    // never audio already recorded.
    step(&mut ctl, 30);
    ctl.record().unwrap();
    assert_eq!(ctl.position(), 110 * B + 30 * B);
    step(&mut ctl, 5);
    ctl.stop_recording().unwrap();
    // A long break gives the full pre-roll (1 s = 750 blocks).
    step(&mut ctl, 900);
    ctl.record().unwrap();
    step(&mut ctl, 5);
    ctl.stop_recording().unwrap();
    let s = read_session(&dir.0.join("rec"));
    let pre: Vec<u64> = s.takes.iter().map(|t| t.pre_roll_samples).collect();
    assert_eq!(pre, [100 * B, 30 * B, 48_000]);
    assert_eq!(s.takes[1].length_samples, 35 * B);
    assert_eq!(s.takes[2].length_samples, 48_000 + 5 * B);

    // Saved in the show; off again frees it.
    let path = dir.0.join("show.osmt");
    ctl.save_show(Some(&path)).unwrap();
    assert_eq!(ShowConfig::load(&path).unwrap().pre_roll_s, Some(1.0));
    ctl.set_pre_roll(None);
    assert!(ctl.pre_roll().is_none());
    assert_eq!(ctl.show().pre_roll_s, None);
}

#[test]
fn no_available_record_track_keeps_nothing() {
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(2).unwrap();
    ctl.edit_show(|s| {
        s.set_channel(1, 20).unwrap();
        s.set_channel(2, 30).unwrap();
    });
    ctl.set_pre_roll(Some(10.0));
    assert_eq!(ctl.show().pre_roll_s, Some(10.0));
    assert!(ctl.pre_roll().is_none());
    // A channel change takes effect on the next tick.
    ctl.edit_show(|s| s.set_channel(2, 2).unwrap());
    ctl.tick(Instant::now());
    assert_eq!(ctl.pre_roll().unwrap().bytes, 480_000 * 4);
}

#[test]
fn silence_is_not_kept() {
    // FR-35: no signal on any input (no cable, wrong device): nothing is
    // kept, so Record starts at the press.
    let dir = TestDir::new("silence");
    let silent = Device::fake(FakeConfig {
        channels: 8,
        buffer_frames: B as u32,
        signal: FakeSignal::Silence,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    });
    let mut ctl = Controller::with_device(Settings::default(), silent).unwrap();
    ctl.new_show(4).unwrap();
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    assert!(ctl.pre_roll().is_some(), "on in a new show");
    step(&mut ctl, 200);
    assert!(ctl.pre_roll_waiting());
    ctl.record().unwrap();
    assert_eq!(ctl.position(), 0, "no silence pre-rolled");
    step(&mut ctl, 5);
    ctl.stop_recording().unwrap();
    assert_eq!(
        read_session(&dir.0.join("rec")).takes[0].pre_roll_samples,
        0
    );
}

#[test]
fn reopening_the_input_flushes_the_pre_roll() {
    // FR-35: another device (or rate, or buffer) opens a new input; audio
    // kept from the old one is never pre-rolled into the next take.
    let dir = TestDir::new("flush");
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(4).unwrap();
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    step(&mut ctl, 200);
    assert!(!ctl.pre_roll_waiting());
    ctl.reopen_input().unwrap();
    step(&mut ctl, 20);
    ctl.record().unwrap();
    assert_eq!(ctl.position(), 20 * B, "only audio from the new input");
    step(&mut ctl, 5);
    ctl.stop_recording().unwrap();
    assert_eq!(
        read_session(&dir.0.join("rec")).takes[0].pre_roll_samples,
        20 * B
    );
}
