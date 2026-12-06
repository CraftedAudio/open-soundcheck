// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 21 app tests: the backup copy (FR-32) through the controller
//! on the fake device. Options → Backup, both copies across a splice, a
//! backup that cannot start never stops the main recording, the status for
//! remotes, and the Backup window.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use osmt_app::settings::{BackupSettings, Settings};
use osmt_app::{Controller, OsmtApp};
use osmt_core::Session;
use osmt_engine::{BackupState, Device, FakeConfig, FakeSignal, FakeSpeed};
use osmt_remote::BackupStatus;

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: u64 = 64; // frames per fake block
const WAIT: Duration = Duration::from_secs(10);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-backup-{name}-{}-{}",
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

/// A controller with a 4-track armed show and a recording folder `rec` in
/// `dir`, with the backup set as given.
fn controller(dir: &Path, backup: BackupSettings) -> Controller {
    let settings = Settings {
        backup,
        ..Settings::default()
    };
    let mut ctl = Controller::with_device(settings, fake()).unwrap();
    ctl.new_show(4).unwrap();
    ctl.edit_show(|s| s.rename_from_list("Kick\nSnare\nBass\nVocal"));
    ctl.arm_all();
    ctl.new_folder(&dir.join("rec")).unwrap();
    ctl
}

fn backup_on(root: &Path) -> BackupSettings {
    BackupSettings {
        enabled: true,
        folder: Some(root.to_path_buf()),
    }
}

/// Feeds `blocks` blocks of input and lets the writer catch up.
fn step(ctl: &mut Controller, blocks: usize) {
    for _ in 0..blocks {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
}

/// Ticks until `done` holds.
fn tick_until(ctl: &mut Controller, what: &str, mut done: impl FnMut(&Controller) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        ctl.tick(Instant::now());
        if done(ctl) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// `Audio/T###/<file>` paths below `root`, sorted, relative to `root`.
fn audio_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for take in std::fs::read_dir(root.join("Audio")).unwrap() {
        let take = take.unwrap().path();
        for f in std::fs::read_dir(&take).unwrap() {
            let f = f.unwrap().path();
            out.push(f.strip_prefix(root).unwrap().to_path_buf());
        }
    }
    out.sort();
    out
}

fn samples(path: &Path) -> Vec<i32> {
    hound::WavReader::open(path)
        .unwrap()
        .into_samples::<i32>()
        .map(Result::unwrap)
        .collect()
}

fn read_session(root: &Path) -> Session {
    serde_json::from_slice(&std::fs::read(root.join("session.json")).unwrap()).unwrap()
}

#[test]
fn backup_is_off_by_default_and_needs_a_folder() {
    let dir = TestDir::new("default");
    let mut ctl = controller(&dir.0, BackupSettings::default());
    assert!(!ctl.settings().backup.enabled);
    assert_eq!(ctl.backup_state(), BackupState::Off);
    assert!(ctl.backup_disk().is_none());
    // On without a folder is refused; a folder inside the recording is too.
    assert!(ctl.set_backup(true, None).is_err());
    let inside = dir.0.join("rec").join("copy");
    assert!(ctl.set_backup(true, Some(inside)).is_err());
    assert!(!ctl.settings().backup.enabled);

    let root = dir.0.join("backup");
    std::fs::create_dir_all(&root).unwrap();
    ctl.set_backup(true, Some(root.clone())).unwrap();
    assert_eq!(ctl.settings().backup, backup_on(&root));
    // The backup drive's time shows once the disk check has run.
    tick_until(&mut ctl, "backup disk time", |c| c.backup_disk().is_some());

    // Not while recording.
    ctl.record().unwrap();
    assert!(ctl.set_backup(false, None).is_err());
    assert!(ctl.settings().backup.enabled);
    step(&mut ctl, 4);
    ctl.stop_recording().unwrap();
    assert!(ctl.wait_backup(WAIT));
    ctl.set_backup(false, Some(root.clone())).unwrap();
    assert_eq!(ctl.settings().backup.folder, Some(root));
    assert!(ctl.backup_disk().is_none());
}

#[test]
fn both_copies_hold_the_same_takes_across_a_splice() {
    let dir = TestDir::new("copies");
    let root = dir.0.join("backup");
    std::fs::create_dir_all(&root).unwrap();
    let mut ctl = controller(&dir.0, backup_on(&root));

    ctl.record().unwrap();
    tick_until(&mut ctl, "backup ok", |c| {
        c.backup_state() == BackupState::Ok
    });
    step(&mut ctl, 50);
    ctl.add_marker().unwrap();
    step(&mut ctl, 10);
    ctl.splice().unwrap();
    step(&mut ctl, 40);
    let status = ctl.remote_status();
    assert_eq!(status.backup, BackupStatus::Ok);
    ctl.stop_recording().unwrap();
    assert!(ctl.wait_backup(WAIT));
    assert!(!ctl.backup_finishing());
    assert_eq!(ctl.backup_state(), BackupState::Off);

    let main = dir.0.join("rec");
    let copy = root.join("rec");
    let files = audio_files(&main);
    assert_eq!(files.len(), 8, "4 tracks x 2 takes: {files:?}");
    assert_eq!(audio_files(&copy), files);
    for f in &files {
        let a = samples(&main.join(f));
        assert!(!a.is_empty());
        assert_eq!(a, samples(&copy.join(f)), "{}", f.display());
    }
    let (m, b) = (read_session(&main), read_session(&copy));
    let takes = |s: &Session| {
        s.takes
            .iter()
            .map(|t| (t.id, t.start_sample, t.length_samples))
            .collect::<Vec<_>>()
    };
    assert_eq!(takes(&m), takes(&b));
    assert_eq!(m.markers.len(), 1);
    assert_eq!(b.markers.len(), 1);
    assert_eq!(m.markers[0].name, b.markers[0].name);
    // Each copy names the other.
    assert_eq!(
        m.backup.as_ref().and_then(|l| l.path.clone()),
        Some(std::path::absolute(&copy).unwrap())
    );
    assert!(b.backup.as_ref().and_then(|l| l.of.clone()).is_some());

    // The next recording, started at once, continues both copies with the
    // next take.
    ctl.record().unwrap();
    step(&mut ctl, 20);
    ctl.stop_recording().unwrap();
    assert!(ctl.wait_backup(WAIT));
    assert_eq!(audio_files(&copy), audio_files(&main));
    assert_eq!(audio_files(&main).len(), 12);
}

#[test]
fn a_backup_that_cannot_start_never_stops_the_recording() {
    let dir = TestDir::new("refused");
    // The backup "folder" is a file: the copy cannot be made.
    let root = dir.0.join("not-a-folder");
    std::fs::write(&root, b"x").unwrap();
    let mut ctl = controller(&dir.0, backup_on(&root));

    ctl.record().unwrap();
    assert!(ctl.is_recording());
    assert_eq!(ctl.backup_state(), BackupState::Stopped);
    assert_eq!(ctl.remote_status().backup, BackupStatus::Stopped);
    assert!(ctl
        .messages()
        .iter()
        .any(|m| m.text.starts_with("No backup copy for this recording")));
    step(&mut ctl, 30);
    ctl.stop_recording().unwrap();
    assert_eq!(ctl.dropout_frames(), 0);
    assert_eq!(audio_files(&dir.0.join("rec")).len(), 4);
    assert!(std::fs::metadata(&root).unwrap().is_file());
}

fn frame(ctx: &egui::Context, app: &mut OsmtApp) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600.0, 1000.0),
        )),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| app.draw(ui));
    out.textures_delta.clear(); // no GPU here
    assert!(!ctx.tessellate(out.shapes, out.pixels_per_point).is_empty());
}

#[test]
fn backup_window_and_status_bar_draw() {
    let dir = TestDir::new("window");
    let root = dir.0.join("backup");
    std::fs::create_dir_all(&root).unwrap();
    let ctl = controller(&dir.0, backup_on(&root));
    let mut app = OsmtApp::new(ctl);
    app.backup.open = true;
    let ctx = egui::Context::default();
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    app.ctl.record().unwrap();
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    assert!(app.backup.open);
    app.ctl.stop_recording().unwrap();
    assert!(app.ctl.wait_backup(WAIT));
}
