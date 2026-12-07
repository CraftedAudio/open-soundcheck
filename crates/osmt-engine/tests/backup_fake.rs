// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 21 acceptance tests on the fake device: redundant recording
//! (FR-32). The backup copy matches the main copy across splices; a backup
//! that fails, falls behind or fills up stops alone and keeps what it
//! wrote, while the main recording stays sample-exact with no dropouts;
//! take numbers never collide in either copy; each copy recovers after a
//! crash.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use osmt_core::{BackupFolder, RecordingFolder, Session, ShowConfig, Take};
use osmt_engine::*;
use osmt_wav::{WavReader, WriterOptions};

// Any allocation inside the audio callback aborts this test binary.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: u32 = 64; // frames per fake block
const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-backup-{name}-{}-{}",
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

fn manual(channels: u16) -> Device {
    Device::fake(FakeConfig {
        channels,
        buffer_frames: B,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

fn open(dev: &Device, opts: RecorderOptions) -> Recorder {
    Recorder::open(dev, &InputConfig::default(), opts).unwrap()
}

/// Main folder `<dir>/main/Show` and its backup under `<dir>/backup`.
fn folders(dir: &TestDir) -> (RecordingFolder, BackupFolder) {
    let main = RecordingFolder::create(dir.0.join("main").join("Show")).unwrap();
    let backup = main.prepare_backup(&dir.0.join("backup")).unwrap();
    (main, backup)
}

fn read_track(folder: &RecordingFolder, take: &Take, track_id: u32) -> Vec<f32> {
    let f = take.files.iter().find(|f| f.track_id == track_id).unwrap();
    let path = folder.root().join(&take.folder).join(&f.file);
    let mut r = WavReader::open(&path).unwrap();
    let mut out = vec![0.0; r.info().num_samples as usize];
    assert_eq!(r.read_f32(&mut out).unwrap(), out.len());
    out
}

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

/// Waits for an event matching `pred`, returning it.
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

fn backup_stopped(e: &RecorderEvent) -> bool {
    matches!(
        e,
        RecorderEvent::Backup {
            state: BackupState::Stopped,
            ..
        }
    )
}

/// Steps the manual device in small batches, letting the writer keep up.
fn step(rec: &mut Recorder, blocks: usize) {
    let mut left = blocks;
    while left > 0 {
        let n = left.min(16);
        rec.input_mut().step(n).unwrap();
        left -= n;
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Steps until the backup stops; returns its message.
fn step_until_stopped(rec: &mut Recorder) -> String {
    let t0 = Instant::now();
    loop {
        assert!(t0.elapsed() < WAIT, "backup never stopped");
        step(rec, 8);
        while let Ok(e) = rec.events().try_recv() {
            if let RecorderEvent::Backup {
                state: BackupState::Stopped,
                message,
            } = e
            {
                return message.unwrap_or_default();
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The main copy's audio is exactly the source: one continuous counter
/// from `first`, across all takes.
fn assert_main_exact(main: &RecordingFolder, s: &Session, channels: u16, first: u64) {
    for ch in 1..=channels {
        let all: Vec<f32> = s
            .takes
            .iter()
            .flat_map(|t| read_track(main, t, u32::from(ch)))
            .collect();
        assert_eq!(
            all.len() as u64,
            s.takes.iter().map(|t| t.length_samples).sum::<u64>()
        );
        assert_counter(&all, ch, first);
    }
}

#[test]
fn backup_matches_the_main_copy_across_ten_splices() {
    let dir = TestDir::new("match");
    let (main, backup) = folders(&dir);
    let broot = backup.folder.clone();
    let mut rec = open(&manual(4), RecorderOptions::default());
    rec.input_mut().step(3).unwrap();
    let n = rec
        .record_with_backup(
            main.clone(),
            Session::new(show(&[1, 2, 3, 4]), None),
            Some(backup),
        )
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(rec.backup_state(), BackupState::Ok);
    for i in 0..10 {
        step(&mut rec, 7 + i);
        if i == 4 {
            rec.add_marker("Chorus").unwrap();
            step(&mut rec, 2);
        }
        rec.splice().unwrap();
    }
    step(&mut rec, 5);
    let s = rec.stop().unwrap();
    assert!(rec.wait_backup(WAIT), "backup did not finish");
    assert_eq!(rec.backup_state(), BackupState::Off);
    assert_eq!(rec.input().stats().dropped_frames(), 0);

    assert_eq!(s.takes.len(), 11);
    assert_eq!(
        s.backup.as_ref().and_then(|b| b.path.clone()).as_deref(),
        Some(broot.root())
    );
    let b = broot.load_session().unwrap();
    assert_eq!(b.takes, s.takes, "same takes, lengths and file names");
    assert_eq!(b.markers, s.markers);
    assert_eq!(
        b.backup.as_ref().and_then(|l| l.of.clone()).as_deref(),
        Some(main.root())
    );
    assert!(broot.load_autosave().unwrap().is_none());
    assert_main_exact(&main, &s, 4, 3 * 64);
    for t in &s.takes {
        for ch in 1..=4u32 {
            assert_eq!(read_track(&broot, t, ch), read_track(&main, t, ch));
        }
        // Same BWF time reference, description and cue markers.
        let f = &t.files[0];
        let a = WavReader::open(main.root().join(&t.folder).join(&f.file))
            .unwrap()
            .info()
            .clone();
        let c = WavReader::open(broot.root().join(&t.folder).join(&f.file))
            .unwrap()
            .info()
            .clone();
        let (ab, cb) = (a.bext.unwrap(), c.bext.unwrap());
        assert_eq!(
            (ab.time_reference, ab.description),
            (cb.time_reference, cb.description)
        );
        assert_eq!(a.markers, c.markers);
    }
    assert!(s.markers.iter().any(|m| m.name == "Chorus"));
    // No peak files in the backup: they are rebuilt when it is opened.
    assert!(std::fs::read_dir(broot.peaks_dir())
        .unwrap()
        .next()
        .is_none());
}

#[test]
fn a_failing_backup_stops_alone_and_keeps_what_it_wrote() {
    let dir = TestDir::new("fail");
    let (main, backup) = folders(&dir);
    let broot = backup.folder.clone();
    let opts = RecorderOptions {
        backup: BackupOptions {
            // The first block is written, the second fails.
            hook: Some(Arc::new(|written: u64| {
                if written > 0 {
                    Err(std::io::Error::other("drive removed"))
                } else {
                    Ok(())
                }
            })),
            ..BackupOptions::default()
        },
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(2), opts);
    rec.record_with_backup(
        main.clone(),
        Session::new(show(&[1, 2]), None),
        Some(backup),
    )
    .unwrap();
    let message = step_until_stopped(&mut rec);
    assert!(message.contains("drive removed"));
    assert_eq!(rec.backup_state(), BackupState::Stopped);
    // The recording carries on, across a splice.
    rec.splice().unwrap();
    step(&mut rec, 30);
    let s = rec.stop().unwrap();
    rec.wait_backup(WAIT);
    assert_eq!(rec.input().stats().dropped_frames(), 0);
    assert_eq!(s.takes.len(), 2);
    assert_main_exact(&main, &s, 2, 0);

    // The backup's files are playable and its session matches them.
    let b = broot.load_session().unwrap();
    assert_eq!(b.takes.len(), 1);
    let t = &b.takes[0];
    assert!(t.length_samples > 0 && t.length_samples < s.takes[0].length_samples);
    for ch in 1..=2u16 {
        let x = read_track(&broot, t, u32::from(ch));
        assert_eq!(x.len() as u64, t.length_samples);
        assert_counter(&x, ch, 0);
    }
}

#[test]
fn a_slow_backup_goes_behind_then_stops() {
    let dir = TestDir::new("slow");
    let (main, backup) = folders(&dir);
    let broot = backup.folder.clone();
    let opts = RecorderOptions {
        backup: BackupOptions {
            buffer_seconds: 0.05, // 2400 frames
            stall: Duration::from_millis(150),
            hook: Some(Arc::new(|_| {
                std::thread::sleep(Duration::from_millis(40));
                Ok(())
            })),
            ..BackupOptions::default()
        },
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(2), opts);
    rec.record_with_backup(
        main.clone(),
        Session::new(show(&[1, 2]), None),
        Some(backup),
    )
    .unwrap();
    let mut behind = false;
    let mut stopped = false;
    let t0 = Instant::now();
    while !stopped {
        assert!(t0.elapsed() < WAIT, "backup never stopped");
        step(&mut rec, 32);
        std::thread::sleep(Duration::from_millis(10));
        while let Ok(e) = rec.events().try_recv() {
            match e {
                RecorderEvent::Backup {
                    state: BackupState::Behind,
                    ..
                } => behind = true,
                RecorderEvent::Backup {
                    state: BackupState::Stopped,
                    message,
                } => {
                    assert!(message.unwrap().contains("too slow"));
                    stopped = true;
                }
                _ => {}
            }
        }
    }
    assert!(behind, "behind before stopped");
    step(&mut rec, 20);
    let s = rec.stop().unwrap();
    assert!(rec.wait_backup(WAIT));
    assert_eq!(rec.input().stats().dropped_frames(), 0);
    assert_main_exact(&main, &s, 2, 0);
    let b = broot.load_session().unwrap();
    let t = &b.takes[0];
    assert!(t.length_samples < s.takes[0].length_samples);
    let x = read_track(&broot, t, 2);
    assert_eq!(x.len() as u64, t.length_samples);
    assert_counter(&x, 2, 0);
}

#[test]
fn a_full_backup_drive_stops_only_the_backup() {
    let dir = TestDir::new("full");
    let (main, backup) = folders(&dir);
    let backup_dir = dir.0.join("backup");
    let opts = RecorderOptions {
        free_space: Arc::new(move |p: &Path| {
            if p.starts_with(&backup_dir) {
                Ok(5_000_000) // 2 tracks × 3 bytes × 48 kHz: about 17 s
            } else {
                Ok(1 << 40)
            }
        }),
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(2), opts);
    rec.record_with_backup(
        main.clone(),
        Session::new(show(&[1, 2]), None),
        Some(backup),
    )
    .unwrap();
    step(&mut rec, 10);
    let low = wait_event(&rec, WAIT, |e| {
        matches!(e, RecorderEvent::BackupDiskLow { .. })
    });
    assert!(matches!(low, RecorderEvent::BackupDiskLow { seconds_left } if seconds_left < 60.0));
    let e = wait_event(&rec, WAIT, backup_stopped);
    let RecorderEvent::Backup { message, .. } = e else {
        unreachable!()
    };
    assert!(message.unwrap().contains("nearly full"));
    step(&mut rec, 10);
    let s = rec.stop().unwrap();
    rec.wait_backup(WAIT);
    assert_eq!(s.takes[0].length_samples, 20 * 64);
    assert_main_exact(&main, &s, 2, 0);
}

#[test]
fn take_numbers_never_collide_in_either_copy() {
    let dir = TestDir::new("numbers");
    let (main, _) = folders(&dir);
    // The backup already holds take folders 1 to 3 (e.g. a crash before
    // its session was saved): this recording starts at take 4 in both.
    let bdir = dir.0.join("backup").join("Show").join("Audio");
    for t in ["T001", "T002", "T003"] {
        std::fs::create_dir_all(bdir.join(t)).unwrap();
    }
    let backup = main.prepare_backup(&dir.0.join("backup")).unwrap();
    assert_eq!(backup.min_take, 4);
    let broot = backup.folder.clone();
    let mut rec = open(&manual(2), RecorderOptions::default());
    let n = rec
        .record_with_backup(
            main.clone(),
            Session::new(show(&[1, 2]), None),
            Some(backup),
        )
        .unwrap();
    assert_eq!(n, 4);
    step(&mut rec, 5);
    // A take folder that appears in the backup mid-recording is never
    // written into: the backup stops at the splice, the recording goes on.
    std::fs::create_dir_all(bdir.join("T005")).unwrap();
    std::fs::write(bdir.join("T005").join("keep.txt"), b"precious").unwrap();
    rec.splice().unwrap();
    step(&mut rec, 5);
    let e = wait_event(&rec, WAIT, backup_stopped);
    let RecorderEvent::Backup { message, .. } = e else {
        unreachable!()
    };
    assert!(message.unwrap().contains("already exists"));
    let s = rec.stop().unwrap();
    rec.wait_backup(WAIT);
    assert_eq!(s.takes.iter().map(|t| t.id).collect::<Vec<_>>(), vec![4, 5]);
    assert_eq!(
        std::fs::read(bdir.join("T005").join("keep.txt")).unwrap(),
        b"precious"
    );
    let b = broot.load_session().unwrap();
    assert_eq!(b.takes.iter().map(|t| t.id).collect::<Vec<_>>(), vec![4]);
    assert_eq!(b.takes[0].length_samples, 5 * 64);

    // Recording into the same folders again goes on above both.
    let backup = main.prepare_backup(&dir.0.join("backup")).unwrap();
    assert_eq!(backup.min_take, 6);
    let session = main.load_session().unwrap();
    let n = rec
        .record_with_backup(main.clone(), session, Some(backup))
        .unwrap();
    assert_eq!(n, 6);
    step(&mut rec, 3);
    rec.stop().unwrap();
    assert!(rec.wait_backup(WAIT));
    let b = broot.load_session().unwrap();
    assert_eq!(b.takes.iter().map(|t| t.id).collect::<Vec<_>>(), vec![4, 6]);
}

#[test]
fn each_copy_recovers_after_a_crash() {
    let dir = TestDir::new("crash");
    let (main, backup) = folders(&dir);
    let broot = backup.folder.clone();
    let opts = RecorderOptions {
        autosave_interval: Duration::from_millis(1),
        wav: WriterOptions {
            header_interval: Duration::from_millis(1),
            ..WriterOptions::default()
        },
        ..RecorderOptions::default()
    };
    let mut rec = open(&manual(2), opts);
    rec.record_with_backup(
        main.clone(),
        Session::new(show(&[1, 2]), None),
        Some(backup),
    )
    .unwrap();
    step(&mut rec, 10);
    rec.splice().unwrap();
    step(&mut rec, 6);
    // Wait until both autosaves show the second take with audio.
    let deadline = Instant::now() + WAIT;
    for f in [&main, &broot] {
        while f
            .load_autosave()
            .ok()
            .flatten()
            .is_none_or(|s| s.takes.len() < 2 || s.takes[1].length_samples < 6 * 64)
        {
            assert!(Instant::now() < deadline, "no autosave with progress");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    // The crash: nothing is closed or saved cleanly.
    std::mem::forget(rec);

    for f in [&main, &broot] {
        assert!(needs_recovery(f));
        let r = recover(f).unwrap().unwrap();
        let lengths: Vec<u64> = r.session.takes.iter().map(|t| t.length_samples).collect();
        assert_eq!(lengths, vec![10 * 64, 6 * 64]);
        let x = read_track(f, &r.session.takes[1], 2);
        assert_counter(&x, 2, 10 * 64);
    }
}

/// Cue labels of a take's first file, in `root`.
fn cues(root: &RecordingFolder, take: &Take) -> Vec<(u32, u64, String)> {
    let f = &take.files[0];
    WavReader::open(root.root().join(&take.folder).join(&f.file))
        .unwrap()
        .info()
        .markers
        .iter()
        .map(|m| (m.id, m.position, m.label.clone()))
        .collect()
}

#[test]
fn markers_edited_while_recording_reach_both_copies() {
    // FR-10, FR-30: renames, deletes and tempos while recording. The open
    // take's cues change in both copies; a closed take's only in the session.
    let dir = TestDir::new("edit");
    let (main, backup) = folders(&dir);
    let broot = backup.folder.clone();
    let mut rec = open(&manual(2), RecorderOptions::default());
    rec.record_with_backup(
        main.clone(),
        Session::new(show(&[1, 2]), None),
        Some(backup),
    )
    .unwrap();
    let mut ids = Vec::new();
    for (i, name) in ["M1", "M2", "M3", "M4", "M5"].into_iter().enumerate() {
        if i == 3 {
            rec.splice().unwrap();
            step(&mut rec, 4);
        }
        rec.add_marker(name).unwrap();
        step(&mut rec, 4);
        let e = wait_event(&rec, WAIT, |e| matches!(e, RecorderEvent::MarkerAdded(_)));
        let RecorderEvent::MarkerAdded(m) = e else {
            unreachable!()
        };
        assert_eq!(m.name, name);
        ids.push(m.id);
    }
    let tempo = osmt_core::MarkerTempo::new(124.0, [3, 4]);
    rec.edit_marker(ids[0], MarkerEdit::Rename("  Intro ".into()))
        .unwrap();
    rec.edit_marker(ids[1], MarkerEdit::Delete).unwrap();
    rec.edit_marker(ids[3], MarkerEdit::Rename("Guitar solo".into()))
        .unwrap();
    rec.edit_marker(ids[3], MarkerEdit::Tempo(tempo)).unwrap();
    rec.edit_marker(ids[4], MarkerEdit::Delete).unwrap();
    // Ignored: unknown ID, empty name.
    rec.edit_marker(99, MarkerEdit::Delete).unwrap();
    rec.edit_marker(ids[2], MarkerEdit::Rename("  ".into()))
        .unwrap();
    let mut changed = Vec::new();
    while changed.len() < 5 {
        match wait_event(&rec, WAIT, |e| {
            matches!(
                e,
                RecorderEvent::MarkerChanged(_) | RecorderEvent::MarkerDeleted(_)
            )
        }) {
            RecorderEvent::MarkerChanged(m) => changed.push((m.id, Some(m.name))),
            RecorderEvent::MarkerDeleted(id) => changed.push((id, None)),
            _ => unreachable!(),
        }
    }
    assert_eq!(
        changed,
        [
            (ids[0], Some("Intro".into())),
            (ids[1], None),
            (ids[3], Some("Guitar solo".into())),
            (ids[3], Some("Guitar solo".into())),
            (ids[4], None),
        ]
    );
    step(&mut rec, 4);
    let s = rec.stop().unwrap();
    assert!(rec.wait_backup(WAIT), "backup did not finish");
    assert_eq!(rec.input().stats().dropped_frames(), 0);

    let names: Vec<_> = s.markers.iter().map(|m| (m.id, m.name.as_str())).collect();
    assert_eq!(
        names,
        [(ids[0], "Intro"), (ids[2], "M3"), (ids[3], "Guitar solo")]
    );
    assert_eq!(s.markers[2].tempo(), tempo);
    assert_eq!(main.load_session().unwrap().markers, s.markers);
    assert_eq!(broot.load_session().unwrap().markers, s.markers);

    // Take 1 was closed before the edits: its cues are as recorded.
    let t1: Vec<_> = cues(&main, &s.takes[0])
        .into_iter()
        .map(|(id, _, l)| (id, l))
        .collect();
    assert_eq!(
        t1,
        [
            (ids[0], "M1".to_owned()),
            (ids[1], "M2".to_owned()),
            (ids[2], "M3".to_owned())
        ]
    );
    // Take 2 was open: the rename and the delete are in its cues.
    let t2 = cues(&main, &s.takes[1]);
    assert_eq!(t2.len(), 1);
    assert_eq!((t2[0].0, t2[0].2.as_str()), (ids[3], "Guitar solo"));
    for t in &s.takes {
        assert_eq!(cues(&broot, t), cues(&main, t), "backup take {}", t.id);
    }
}
