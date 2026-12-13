// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 42 (FR-45, NFR-14): Preflight on the fake device and temp
//! folders: silent and clipping tracks, unavailable tracks, a slow
//! simulated drive, a missing backup drive, missing media, the front
//! end's checks; the write test leaves no file and never touches `Audio/`;
//! cancelling writes nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use osmt_core::{
    Anchor, Check, CheckKind, CheckStatus, DeviceFacts, PreflightResult, RecordingFolder,
    ShowConfig, TrackMode,
};
use osmt_engine::*;

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("osmt-preflight-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Kick fine, Snare silent, Bass clipping, Vox on channel 20 (above the
/// device's 8 inputs, unarmed), all at 48 kHz.
fn show() -> ShowConfig {
    let mut s = ShowConfig::new("Preflight test", 4).unwrap();
    s.rename_from_list("Kick\nSnare\nBass\nVox");
    for id in 1..=3 {
        s.set_armed(id, true, None).unwrap();
    }
    s.set_channel(4, 20).unwrap();
    s
}

fn input() -> InputStream {
    let dev = Device::fake(FakeConfig {
        channels: 8,
        signal: FakeSignal::Levels(vec![0.5, 0.0, 1.0]),
        speed: FakeSpeed::RealTime,
        ..FakeConfig::default()
    });
    open_input(&dev, &InputConfig::default()).unwrap()
}

fn facts(s: &InputStream) -> DeviceFacts {
    DeviceFacts {
        host: FAKE_HOST.to_owned(),
        name: "Fake Device".to_owned(),
        sample_rate: s.sample_rate(),
        buffer_frames: s.buffer_frames(),
        inputs: u32::from(s.channels()),
    }
}

fn request(
    show: ShowConfig,
    folder: &RecordingFolder,
    s: Option<&InputStream>,
) -> PreflightRequest {
    PreflightRequest {
        show,
        show_path: None,
        folder: folder.clone(),
        backup: None,
        device: s.map(facts),
        device_error: s.is_none().then(|| "not connected".to_owned()),
        outputs: s.map(|s| u32::from(s.channels())),
        meters: s.map(|s| Arc::clone(s.meters())),
        listen: Duration::from_millis(300),
        write_test: WriteTest {
            seconds: 0.2,
            open: None,
        },
        extra: None,
    }
}

fn check(r: &PreflightResult, kind: CheckKind) -> &Check {
    r.checks
        .iter()
        .find(|c| c.kind == kind)
        .unwrap_or_else(|| panic!("no {kind:?} check in {:#?}", r.checks))
}

fn files_in(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn run(req: PreflightRequest) -> (PreflightResult, Option<PathBuf>) {
    run_preflight(req, &AtomicBool::new(false), &mut |_, _| {}).unwrap()
}

#[test]
fn signal_tracks_device_and_report() {
    let root = temp("signal");
    let folder = RecordingFolder::create(root.join("rec")).unwrap();
    let s = input();
    let (r, report) = run(request(show(), &folder, Some(&s)));

    let device = check(&r, CheckKind::Device);
    // The fake host is not ASIO: a warning on Windows only.
    let want = if cfg!(windows) {
        CheckStatus::Warning
    } else {
        CheckStatus::Passed
    };
    assert_eq!(device.status, want, "{device:?}");
    assert_eq!(check(&r, CheckKind::Tracks).status, CheckStatus::Passed);

    let signal = check(&r, CheckKind::Signal);
    assert_eq!(signal.status, CheckStatus::Warning, "{signal:?}");
    assert_eq!(
        signal.reason,
        "1 track with no signal, 1 track clipped in 0 s."
    );
    assert_eq!(r.levels.len(), 3);
    assert!(!r.levels[0].no_signal() && !r.levels[0].clipped);
    assert!(r.levels[1].no_signal());
    assert!(r.levels[2].clipped);

    // The main drive was tested and the test file is gone.
    let main = &r.drives[0];
    assert!(main.write_bytes_per_s.unwrap() > 0.0);
    assert!(
        files_in(&folder.recovery_dir()).is_empty(),
        "test file left"
    );
    assert!(files_in(&folder.audio_dir()).is_empty(), "Audio/ touched");
    for kind in [CheckKind::MainDrive, CheckKind::Memory, CheckKind::Power] {
        check(&r, kind);
    }
    // Checks come in report order.
    let kinds: Vec<CheckKind> = r.checks.iter().map(|c| c.kind).collect();
    let mut sorted = kinds.clone();
    sorted.sort();
    assert_eq!(kinds, sorted);

    let report = report.unwrap();
    assert_eq!(report.parent().unwrap(), folder.reports_dir());
    let name = report.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("Preflight ") && name.ends_with(".html"),
        "{name}"
    );
    let html = std::fs::read_to_string(&report).unwrap();
    assert!(html.contains("<td>Snare</td>"));
    assert_eq!(latest_preflight(&folder), Some(report));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn unavailable_armed_track_and_no_device() {
    let root = temp("tracks");
    let folder = RecordingFolder::create(root.join("rec")).unwrap();
    let s = input();
    let mut sh = show();
    sh.set_armed(4, true, None).unwrap();
    let (r, _) = run(request(sh, &folder, Some(&s)));
    let tracks = check(&r, CheckKind::Tracks);
    assert_eq!(tracks.status, CheckStatus::Failed);
    assert_eq!(
        tracks.details,
        ["Track 4 \"Vox\": channel 20 is above the device's 8 inputs"]
    );
    // Vox was not heard: not counted as silent.
    assert_eq!(r.levels[3].peak_db, None);

    let (r, _) = run(request(show(), &folder, None));
    assert_eq!(check(&r, CheckKind::Device).status, CheckStatus::Failed);
    assert!(check(&r, CheckKind::Device)
        .reason
        .contains("not connected"));
    assert_eq!(check(&r, CheckKind::Signal).status, CheckStatus::Warning);
    let _ = std::fs::remove_dir_all(&root);
}

/// A drive that writes at `bytes_per_s`, counting the files it opened.
fn slow_drive(bytes_per_s: f64, opened: Arc<AtomicUsize>) -> OpenTestFile {
    struct Slow {
        file: std::fs::File,
        rate: f64,
    }
    impl Write for Slow {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            std::thread::sleep(Duration::from_secs_f64(buf.len() as f64 / self.rate));
            self.file.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.file.flush()
        }
    }
    impl TestFile for Slow {
        fn sync(&mut self) -> std::io::Result<()> {
            self.file.sync_all()
        }
    }
    Arc::new(move |p: &Path| {
        opened.fetch_add(1, Ordering::Relaxed);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p)?;
        Ok(Box::new(Slow {
            file,
            rate: bytes_per_s,
        }) as Box<dyn TestFile>)
    })
}

#[test]
fn slow_drive_fails_and_leaves_no_file() {
    let root = temp("slow");
    let folder = RecordingFolder::create(root.join("rec")).unwrap();
    let sh = show();
    // 3 armed tracks need 432 kB/s; the drive writes 300 kB/s.
    let need = osmt_core::preflight::bytes_per_second(&sh);
    assert_eq!(need, 432_000.0);
    let opened = Arc::new(AtomicUsize::new(0));
    let mut req = request(sh, &folder, None);
    req.write_test.open = Some(slow_drive(300_000.0, Arc::clone(&opened)));
    let (r, _) = run(req);
    let main = check(&r, CheckKind::MainDrive);
    assert_eq!(main.status, CheckStatus::Failed, "{main:?}");
    assert!(main.reason.starts_with("Writes only"), "{}", main.reason);
    assert_eq!(opened.load(Ordering::Relaxed), 1);
    assert!(
        files_in(&folder.recovery_dir()).is_empty(),
        "test file left"
    );

    // Fast enough: 3 × need is 1.3 MB/s.
    let opened = Arc::new(AtomicUsize::new(0));
    let mut req = request(show(), &folder, None);
    req.write_test.open = Some(slow_drive(20_000_000.0, opened));
    let (r, _) = run(req);
    let main = check(&r, CheckKind::MainDrive);
    assert!(!main.reason.starts_with("Writes only"), "{main:?}");
    assert!(files_in(&folder.recovery_dir()).is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn backup_missing_present_and_on_the_same_drive() {
    let root = temp("backup");
    let folder = RecordingFolder::create(root.join("rec")).unwrap();
    let mut req = request(show(), &folder, None);
    req.backup = Some(root.join("not-plugged-in"));
    let (r, _) = run(req);
    let b = check(&r, CheckKind::BackupDrive);
    assert_eq!(b.status, CheckStatus::Failed);
    assert!(
        b.reason.contains("is the backup drive connected"),
        "{}",
        b.reason
    );

    // A backup folder next to the recording: tested, same drive.
    let backup = root.join("backup");
    std::fs::create_dir_all(&backup).unwrap();
    let mut req = request(show(), &folder, None);
    req.backup = Some(backup.clone());
    let (r, _) = run(req);
    let b = check(&r, CheckKind::BackupDrive);
    assert!(r.drives[1].write_bytes_per_s.is_some(), "{b:?}");
    if r.drives[0].mount.is_some() {
        assert!(
            b.reason.contains("same drive") || b.details.iter().any(|d| d.contains("same drive")),
            "{b:?}"
        );
    }
    assert!(files_in(&backup.join("rec").join("Recovery")).is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn missing_media_and_extra_checks() {
    let root = temp("media");
    let folder = RecordingFolder::create(root.join("rec")).unwrap();
    let mut sh = show();
    sh.set_mode(4, TrackMode::Play).unwrap();
    sh.add_segment(4, "Show Media/Intro.wav", Anchor::Fixed { time_s: 0.0 })
        .unwrap();
    let show_path = root.join("Show.osmt");
    let mut req = request(sh.clone(), &folder, None);
    req.show_path = Some(show_path.clone());
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    req.extra = Some(Box::new(move |_| {
        flag.store(true, Ordering::Relaxed);
        vec![Check::warning(CheckKind::Console, "Wing did not answer")]
    }));
    let (r, _) = run(req);
    let media = check(&r, CheckKind::Media);
    assert_eq!(media.status, CheckStatus::Failed);
    assert_eq!(media.reason, "Missing: Show Media/Intro.wav");
    assert!(ran.load(Ordering::Relaxed));
    assert_eq!(check(&r, CheckKind::Console).reason, "Wing did not answer");

    std::fs::create_dir_all(root.join("Show Media")).unwrap();
    std::fs::write(root.join("Show Media").join("Intro.wav"), b"x").unwrap();
    let mut req = request(sh, &folder, None);
    req.show_path = Some(show_path);
    let (r, _) = run(req);
    assert_eq!(check(&r, CheckKind::Media).status, CheckStatus::Passed);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cancel_removes_the_test_file_and_writes_no_report() {
    let root = temp("cancel");
    let folder = RecordingFolder::create(root.join("rec")).unwrap();
    let opened = Arc::new(AtomicUsize::new(0));
    let mut req = request(show(), &folder, None);
    // A slow drive and a long test: still running when cancelled.
    req.write_test = WriteTest {
        seconds: 30.0,
        open: Some(slow_drive(50_000.0, Arc::clone(&opened))),
    };
    let job = PreflightJob::spawn(req).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while opened.load(Ordering::Relaxed) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "write test never started"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    job.cancel();
    let done = loop {
        match job.events().recv_timeout(Duration::from_secs(60)).unwrap() {
            PreflightEvent::Done(r) => break r,
            PreflightEvent::Progress(..) => {}
        }
    };
    assert!(
        matches!(done, Err(EngineError::PreflightCancelled)),
        "{done:?}"
    );
    drop(job);
    assert!(
        files_in(&folder.recovery_dir()).is_empty(),
        "test file left"
    );
    assert!(files_in(&folder.reports_dir()).is_empty(), "report written");
    let _ = std::fs::remove_dir_all(&root);
}
