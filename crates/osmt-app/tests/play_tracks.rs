// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 18 acceptance tests on the fake device, through the app
//! controller (FR-31, NFR-11): adding media needs a saved show and an
//! unlocked play track; the play output plays fixed segments on their
//! exact samples while recording; edits are refused while recording and on
//! a locked track; playback places segments from their current positions
//! and a move while playing is heard at once; missing media is reported
//! and can be located; the lanes and the Add audio file dialog draw.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use osmt_app::controller::{AddMedia, Mode};
use osmt_app::settings::Settings;
use osmt_app::{Controller, OsmtApp};
use osmt_core::{Anchor, TrackMode};
use osmt_engine::{ChannelChoice, Device, FakeConfig, FakeSignal, FakeSpeed};
use osmt_wav::WavReader;

// Any allocation inside an audio callback aborts this test binary (debug
// builds; the crate compiles the checker out of release builds).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block
const OUTS: usize = 4;
const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-play-{name}-{}-{}",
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
        channels: OUTS as u16,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// A 48 kHz mono float WAV from the engine's fixtures (copied sample-exact).
fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../osmt-engine/tests/fixtures/tone48-mono.wav")
}

fn read_wav(path: &Path) -> Vec<f32> {
    let mut r = WavReader::open(path).unwrap();
    let mut v = vec![0.0; r.info().num_samples as usize];
    let n = r.read_f32(&mut v).unwrap();
    v.truncate(n);
    v
}

fn channel(out: &[f32], ch: usize) -> Vec<f32> {
    out.as_chunks::<OUTS>()
        .0
        .iter()
        .map(|f| f[ch - 1])
        .collect()
}

fn add(track_id: u32, time_s: f64) -> AddMedia {
    AddMedia {
        track_id,
        anchor: Anchor::Fixed { time_s },
        channels: ChannelChoice::MonoMix,
    }
}

/// Steps the play output, then the input (in step, like one duplex
/// device), `blocks` times; returns the play output.
fn step(ctl: &mut Controller, blocks: usize) -> Vec<f32> {
    let mut out = Vec::new();
    for _ in 0..blocks {
        out.extend(ctl.step_play_output(1).unwrap());
        ctl.step_input(1).unwrap();
    }
    out
}

/// A saved 4-track show `Tour.osmt` in `dir`, track 3 a play track with
/// the fixture at 10 ms; a recording folder.
fn setup(dir: &Path) -> (Controller, u32) {
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(4).unwrap();
    // Positions here count from Record: no pre-roll (FR-35).
    ctl.set_pre_roll(None);
    ctl.arm_all();
    let p = ctl.show().tracks()[2].id;
    ctl.set_track_mode(p, TrackMode::Play).unwrap();
    assert!(
        !ctl.show().track(p).unwrap().armed,
        "play tracks are disarmed"
    );

    // Media needs a saved show (its folder holds the media).
    let e = ctl.add_media(&source(), add(p, 0.01)).unwrap_err();
    assert!(e.to_string().contains("Save the show"), "{e}");
    ctl.save_show(Some(&dir.join("Tour.osmt"))).unwrap();
    // Not on a record track, nor on a locked play track.
    let rec_track = ctl.show().tracks()[0].id;
    assert!(ctl.add_media(&source(), add(rec_track, 0.0)).is_err());
    ctl.set_track_locked(p, true).unwrap();
    assert!(ctl.add_media(&source(), add(p, 0.01)).is_err());
    ctl.set_track_locked(p, false).unwrap();

    ctl.add_media(&source(), add(p, 0.01)).unwrap();
    assert!(ctl.media_progress().is_some());
    assert!(ctl.wait_media(WAIT), "conversion finished");
    let segs = ctl.show().segments().to_vec();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].file, "Tour Media/tone48-mono.wav");
    assert!(dir.join("Tour Media").join("tone48-mono.wav").is_file());
    assert!(ctl.show_dirty(), "adding a segment is an unsaved show edit");
    ctl.save_show(None).unwrap();
    ctl.new_folder(&dir.join("rec")).unwrap();
    (ctl, p)
}

/// Ticks and steps until the play tracks are cued for an instant start.
fn wait_cued(ctl: &mut Controller) {
    let deadline = Instant::now() + WAIT;
    loop {
        ctl.tick(Instant::now());
        if ctl.step_play_output(1).is_ok() {
            ctl.step_input(1).unwrap();
            if ctl.play_ready() {
                return;
            }
        }
        assert!(Instant::now() < deadline, "play tracks never cued");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn settle(ctl: &mut Controller) {
    let playing = ctl.mode() == Mode::Playing;
    ctl.pause();
    let deadline = Instant::now() + WAIT;
    while ctl.player_buffered() == Some(false) {
        assert!(Instant::now() < deadline, "never buffered");
        ctl.step_output(1).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    if playing {
        ctl.play().unwrap();
    }
}

#[test]
fn play_tracks_record_and_play_back_through_the_controller() {
    let dir = TestDir::new("flow");
    let (mut ctl, p) = setup(&dir.0);
    let media = read_wav(&source());
    let seg = ctl.show().segments()[0].id;

    // Recording: the segment plays on channel 3 from 10 ms (480 frames).
    wait_cued(&mut ctl);
    ctl.record().unwrap();
    let out = step(&mut ctl, 30); // 1920 frames
    let ch3 = channel(&out, 3);
    assert!(ch3[..480].iter().all(|&v| v == 0.0));
    assert_eq!(&ch3[480..], &media[..1440], "on its exact samples");
    assert!(channel(&out, 1).iter().all(|&v| v == 0.0));
    assert_eq!(ctl.play_counters(), Some((0, 0)));

    // Locked for hand edits while recording.
    let e = ctl
        .set_segment_anchor(seg, Anchor::Fixed { time_s: 0.02 })
        .unwrap_err();
    assert!(e.to_string().contains("locked while recording"), "{e}");
    assert!(ctl.set_track_mode(p, TrackMode::Record).is_err());
    assert!(ctl.remove_segment(seg).is_err());
    ctl.stop_recording().unwrap();
    let take = &ctl.session().unwrap().takes[0];
    assert!(
        take.files.iter().all(|f| f.track_id != p),
        "play tracks are not recorded"
    );
    assert!(ctl.session().unwrap().show_folder.is_some());

    // A locked play track refuses moves.
    ctl.set_track_locked(p, true).unwrap();
    assert!(ctl
        .set_segment_anchor(seg, Anchor::Fixed { time_s: 0.02 })
        .is_err());
    ctl.set_track_locked(p, false).unwrap();

    // Playback from the segment's current position.
    ctl.play().unwrap();
    settle(&mut ctl);
    let out = ctl.step_output(30).unwrap();
    let ch3 = channel(&out, 3);
    assert_eq!(&ch3[480..1920], &media[..1440]);
    assert_eq!(ctl.play_counters(), Some((0, 0)));

    // Unlocked: move it to 5 ms while playing; heard at once.
    ctl.seek(0);
    settle(&mut ctl);
    ctl.set_segment_anchor(seg, Anchor::Fixed { time_s: 0.005 })
        .unwrap();
    assert!(ctl.show_dirty());
    settle(&mut ctl);
    let out = ctl.step_output(10).unwrap();
    let ch3 = channel(&out, 3);
    assert!(ch3[..240].iter().all(|&v| v == 0.0));
    assert_eq!(&ch3[240..640], &media[..400], "moved to 5 ms");
}

#[test]
fn missing_media_is_found_again() {
    let dir = TestDir::new("missing");
    let (mut ctl, _) = setup(&dir.0);
    ctl.tick(Instant::now());
    assert!(ctl.missing_media().is_empty());
    // The show moves elsewhere without its media folder.
    let moved = dir.0.join("elsewhere");
    std::fs::create_dir_all(&moved).unwrap();
    ctl.save_show(Some(&moved.join("Tour.osmt"))).unwrap();
    ctl.tick(Instant::now());
    assert_eq!(ctl.missing_media().len(), 1);
    ctl.locate_media(&dir.0);
    ctl.tick(Instant::now());
    assert!(ctl.missing_media().is_empty());
}

#[test]
fn play_lanes_and_the_add_dialog_draw() {
    let dir = TestDir::new("draw");
    let (ctl, p) = setup(&dir.0);
    let mut app = OsmtApp::new(ctl);
    app.open_add_media(source(), p, 0);
    let ctx = egui::Context::default();
    for _ in 0..5 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 1000.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        assert!(!ctx.tessellate(out.shapes, out.pixels_per_point).is_empty());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.play_lanes.add.is_some(), "the dialog stays open");
    let segs = app.ctl.lane_segments(p);
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].at, 480);
}

#[test]
fn a_printed_play_track_gets_a_file_but_playback_plays_its_segments() {
    let dir = TestDir::new("print");
    let (mut ctl, p) = setup(&dir.0);
    let media = read_wav(&source());
    let seg = ctl.show().segments()[0].id;
    // Only play tracks print.
    let rec_track = ctl.show().tracks()[0].id;
    assert!(ctl.set_track_print(rec_track, true).is_err());
    ctl.set_track_print(p, true).unwrap();
    assert!(ctl.show_dirty(), "print is saved in the show");
    ctl.save_show(None).unwrap();

    wait_cued(&mut ctl);
    ctl.record().unwrap();
    assert!(
        ctl.set_track_print(p, false).is_err(),
        "not while recording"
    );
    let out = step(&mut ctl, 30);
    ctl.stop_recording().unwrap();
    let session = ctl.session().unwrap().clone();
    let take = &session.takes[0];
    let file = take
        .files
        .iter()
        .find(|f| f.track_id == p)
        .expect("printed file");
    let path = dir.0.join("rec").join(&take.folder).join(&file.file);
    let printed = read_wav(&path);
    let sent = channel(&out, 3);
    assert_eq!(printed.len(), sent.len());
    // 24-bit file: equal within one step of 24-bit PCM.
    for (i, (a, b)) in printed.iter().zip(&sent).enumerate() {
        assert!((a - b).abs() <= 1.0 / 8_388_608.0, "sample {i}: {a} vs {b}");
    }
    assert!(printed[480..].iter().any(|&v| v != 0.0));

    // Playback plays the segment from where it is now (5 ms), not the
    // printed file (10 ms).
    ctl.set_segment_anchor(seg, Anchor::Fixed { time_s: 0.005 })
        .unwrap();
    ctl.play().unwrap();
    settle(&mut ctl);
    let out = ctl.step_output(10).unwrap();
    let ch3 = channel(&out, 3);
    assert!(ch3[..240].iter().all(|&v| v == 0.0));
    assert_eq!(&ch3[240..640], &media[..400], "segments, not the print");
}
