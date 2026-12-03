// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 8 acceptance tests: export to stems (FR-16) on the fake
//! device. A counter signal is recorded with a splice, then exported and
//! decoded sample by sample.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use osmt_core::{ExportSection, RecordingFolder, SampleFormat, Session, ShowConfig};
use osmt_engine::*;
use osmt_wav::WavReader;

// Debug builds only: assert_no_alloc compiles the checker out of release.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-export-{name}-{}-{}",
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

fn recorder(n: u16) -> Recorder {
    let dev = Device::fake(FakeConfig {
        channels: n,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    });
    Recorder::open(&dev, &InputConfig::default(), RecorderOptions::default()).unwrap()
}

/// Tracks 1..=n on channels 1..=n: `first` blocks, a splice, `second`
/// blocks. Timeline position p of track c is `counter_sample(c, p)`.
fn record(
    dir: &TestDir,
    n: u16,
    format: SampleFormat,
    first: usize,
    second: usize,
) -> (RecordingFolder, Session) {
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let mut show = ShowConfig::new("export", usize::from(n)).unwrap();
    show.sample_format = format;
    show.arm_all(None);
    let mut rec = recorder(n);
    rec.record(folder.clone(), Session::new(show, None))
        .unwrap();
    rec.input_mut().step(first).unwrap();
    rec.splice().unwrap();
    rec.input_mut().step(second).unwrap();
    let s = rec.stop().unwrap();
    assert_eq!(s.takes.len(), 2);
    (folder, s)
}

fn section(name: &str, start: u64, end: u64) -> ExportSection {
    ExportSection {
        name: Some(name.into()),
        start,
        end,
    }
}

fn export(
    folder: &RecordingFolder,
    s: &Session,
    sections: &[ExportSection],
) -> Result<Vec<ExportResult>> {
    let mut out = Vec::new();
    let cancel = AtomicBool::new(false);
    export_sections(folder, s, sections, &cancel, |_, _| {}, |r| out.push(r))?;
    Ok(out)
}

fn read_all(path: &Path) -> (osmt_wav::WavInfo, Vec<f32>) {
    let mut r = WavReader::open(path).unwrap();
    let mut v = vec![0.0; r.info().num_samples as usize];
    assert_eq!(r.read_f32(&mut v).unwrap(), v.len());
    (r.info().clone(), v)
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut m = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            m.extend(snapshot(&p));
        } else {
            m.insert(p.clone(), std::fs::read(&p).unwrap());
        }
    }
    m
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn export_across_a_splice_is_sample_exact() {
    for format in [SampleFormat::Pcm24, SampleFormat::F32] {
        let dir = TestDir::new("exact");
        let (folder, mut s) = record(&dir, 3, format, 100, 100); // takes at 0 and 6400
        s.add_marker(2, 1000, "Chorus").unwrap(); // timeline 7400
        s.add_marker(1, 100, "Before").unwrap(); // outside the range
        let audio_before = snapshot(&folder.audio_dir());

        let r = export(&folder, &s, &[section("Song 1", 5000, 9000)]).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].name, "Song 1");
        assert_eq!(r[0].range, (5000, 9000));
        assert_eq!(r[0].dir, folder.exports_dir().join("Song 1"));
        assert_eq!(
            names(&r[0].dir),
            [
                "Track-01_Song 1.wav",
                "Track-02_Song 1.wav",
                "Track-03_Song 1.wav"
            ]
        );
        for (i, path) in r[0].files.iter().enumerate() {
            let ch = i as u16 + 1;
            let (info, v) = read_all(path);
            assert_eq!(v.len(), 4000);
            let want = match format {
                SampleFormat::Pcm24 => osmt_wav::SampleFormat::Pcm24,
                SampleFormat::F32 => osmt_wav::SampleFormat::F32,
            };
            assert_eq!(info.spec.format, want);
            for (k, &x) in v.iter().enumerate() {
                assert_eq!(x, counter_sample(ch, 5000 + k as u64), "ch {ch} sample {k}");
            }
            let bext = info.bext.unwrap();
            assert_eq!(bext.time_reference, 5000, "original position");
            assert_eq!(
                bext.description,
                format!("Track-{:02} - Song 1", ch),
                "track and export name"
            );
            assert_eq!(info.markers.len(), 1);
            assert_eq!(info.markers[0].position, 2400);
            assert_eq!(info.markers[0].label, "Chorus");
        }
        assert_eq!(
            snapshot(&folder.audio_dir()),
            audio_before,
            "sources untouched"
        );
    }
}

#[test]
fn batch_export_makes_one_folder_per_marker_section() {
    let dir = TestDir::new("batch");
    let (folder, mut s) = record(&dir, 2, SampleFormat::Pcm24, 100, 100);
    s.add_marker(1, 1000, "Song 1").unwrap();
    s.add_marker(2, 600, "Song 2").unwrap(); // timeline 7000
    s.add_marker(2, 3000, "Song 2").unwrap(); // same name, timeline 9400
    let sections = s.marker_sections();
    assert_eq!(sections.len(), 3);
    let mut progress = Vec::new();
    let mut out = Vec::new();
    export_sections(
        &folder,
        &s,
        &sections,
        &AtomicBool::new(false),
        |d, t| progress.push((d, t)),
        |r| out.push(r),
    )
    .unwrap();
    assert_eq!(
        names(&folder.exports_dir()),
        ["Song 1", "Song 2", "Song 2 2"]
    );
    let ranges: Vec<_> = out.iter().map(|r| r.range).collect();
    assert_eq!(ranges, [(1000, 7000), (7000, 9400), (9400, 12800)]);
    for r in &out {
        for (i, f) in r.files.iter().enumerate() {
            let (_, v) = read_all(f);
            assert_eq!(v.len() as u64, r.range.1 - r.range.0);
            assert_eq!(v[0], counter_sample(i as u16 + 1, r.range.0));
            assert_eq!(v[v.len() - 1], counter_sample(i as u16 + 1, r.range.1 - 1));
        }
    }
    assert!(out[2].files[0].ends_with("Song 2 2/Track-01_Song 2 2.wav"));
    let total = 2 * (12800 - 1000);
    assert_eq!(progress.last(), Some(&(total, total)));
    assert!(progress.windows(2).all(|w| w[0].0 <= w[1].0));
}

#[test]
fn an_existing_export_is_never_written_into() {
    let dir = TestDir::new("exists");
    let (folder, s) = record(&dir, 1, SampleFormat::Pcm24, 20, 20);
    let old = folder.exports_dir().join("Song 1");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("Track-01_Song 1.wav"), b"keep me").unwrap();
    let r = export(&folder, &s, &[section("Song 1", 0, 1000)]).unwrap();
    assert_eq!(r[0].name, "Song 1 2");
    assert_eq!(
        std::fs::read(old.join("Track-01_Song 1.wav")).unwrap(),
        b"keep me"
    );
    assert_eq!(names(&r[0].dir), ["Track-01_Song 1 2.wav"]);
}

#[test]
fn unnamed_exports_are_numbered() {
    let dir = TestDir::new("numbered");
    let (folder, s) = record(&dir, 1, SampleFormat::Pcm24, 20, 20);
    let unnamed = ExportSection {
        name: None,
        start: 0,
        end: 100,
    };
    let a = export(&folder, &s, std::slice::from_ref(&unnamed)).unwrap();
    let b = export(&folder, &s, &[unnamed]).unwrap();
    assert_eq!(a[0].name, "Export 001");
    assert_eq!(b[0].name, "Export 002");
}

#[test]
fn tracks_without_audio_are_skipped_and_missing_parts_are_silence() {
    let dir = TestDir::new("partial");
    let folder = RecordingFolder::create(dir.0.join("rec")).unwrap();
    let mut show = ShowConfig::new("x", 3).unwrap();
    show.set_armed(1, true, None).unwrap();
    show.set_armed(2, true, None).unwrap();
    let mut rec = recorder(3);
    rec.record(folder.clone(), Session::new(show, None))
        .unwrap();
    rec.input_mut().step(50).unwrap(); // take 1: tracks 1, 2; 0..3200
    let mut s = rec.stop().unwrap();
    s.show.set_armed(3, true, None).unwrap();
    rec.record(folder.clone(), s).unwrap();
    rec.input_mut().step(50).unwrap(); // take 2: tracks 1-3; 3200..6400
    let s = rec.stop().unwrap();
    assert_eq!(s.take_range(2), Some((3200, 6400)));

    let r = export(&folder, &s, &[section("A", 0, 3200)]).unwrap();
    assert_eq!(r[0].files.len(), 2, "track 3 has no audio in take 1");

    let r = export(&folder, &s, &[section("B", 3000, 3400)]).unwrap();
    assert_eq!(r[0].files.len(), 3);
    let (_, t3) = read_all(&r[0].files[2]);
    assert_eq!(t3.len(), 400);
    assert!(t3[..200].iter().all(|&x| x == 0.0), "silence before take 2");
    let src = folder
        .root()
        .join(&s.takes[1].folder)
        .join(&s.takes[1].files[2].file);
    let (_, take2) = read_all(&src);
    assert_eq!(&t3[200..], &take2[..200]);
}

#[test]
fn nothing_to_export_and_cancel_leave_no_files() {
    let dir = TestDir::new("cancel");
    let (folder, s) = record(&dir, 2, SampleFormat::Pcm24, 20, 20);
    assert!(matches!(
        export(&folder, &s, &[section("Late", 10_000, 20_000)]),
        Err(EngineError::NothingToExport)
    ));
    let cancelled = export_sections(
        &folder,
        &s,
        &[section("Gone", 0, 2000)],
        &AtomicBool::new(true),
        |_, _| {},
        |_| {},
    );
    assert!(matches!(cancelled, Err(EngineError::ExportCancelled)));
    assert!(names(&folder.exports_dir()).is_empty());
}

#[test]
fn exporter_thread_reports_progress_sections_and_done() {
    let dir = TestDir::new("thread");
    let (folder, mut s) = record(&dir, 4, SampleFormat::Pcm24, 200, 200);
    s.add_marker(1, 0, "One").unwrap();
    s.add_marker(2, 0, "Two").unwrap();
    let ex = Exporter::spawn(folder.clone(), &s, s.marker_sections()).unwrap();
    let mut sections = Vec::new();
    let mut last = (0, 0);
    loop {
        match ex.events().recv_timeout(Duration::from_secs(30)).unwrap() {
            ExportEvent::Progress { done, total } => last = (done, total),
            ExportEvent::Section(r) => sections.push(r.name),
            ExportEvent::Done(r) => {
                r.unwrap();
                break;
            }
        }
    }
    assert_eq!(sections, ["One", "Two"]);
    assert_eq!(last, (4 * 25_600, 4 * 25_600));
}
