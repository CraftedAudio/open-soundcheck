// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 7 acceptance tests on the fake device: SPEC use case 1 (show
//! capture) and use case 2 (virtual soundcheck) driven through the app
//! controller the GUI uses, crash recovery, and whole GUI frames rendered
//! headless with 64 tracks recording (NFR-10).

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use osmt_app::controller::{MeterSource, Mode};
use osmt_app::settings::Settings;
use osmt_app::{Controller, OsmtApp};
use osmt_core::RecordingFolder;
use osmt_engine::{counter_sample, Device, FakeConfig, FakeSignal, FakeSpeed, MIN_DB};

// Any allocation inside an audio callback aborts this test binary (debug
// builds; the crate compiles the checker out of release builds).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-gui-{name}-{}-{}",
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

fn fake(channels: u16, speed: FakeSpeed) -> Device {
    Device::fake(FakeConfig {
        channels,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed,
        ..FakeConfig::default()
    })
}

fn ids(ctl: &Controller) -> Vec<u32> {
    ctl.show().tracks().iter().map(|t| t.id).collect()
}

/// Ticks until `done` holds (engine threads deliver events asynchronously).
fn tick_until(ctl: &mut Controller, what: &str, mut done: impl FnMut(&Controller) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        ctl.tick(Instant::now());
        if done(ctl) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Use case 1: name the tracks, arm all, record with markers and a splice,
/// stop. Returns the recording folder.
fn show_capture(dir: &Path) -> PathBuf {
    let mut ctl = Controller::with_device(Settings::default(), fake(8, FakeSpeed::Manual)).unwrap();
    ctl.new_show(4).unwrap();
    ctl.edit_show(|s| s.rename_from_list("Kick In\nSnare Top\nBass DI\nVocal 1"));
    let id = ids(&ctl);
    // Vocal 1 on channel 9 of an 8-channel device: unavailable (FR-22).
    ctl.edit_show(|s| s.set_channel(id[3], 9)).unwrap();
    let vocal = ctl.show().track(id[3]).unwrap().clone();
    assert!(!ctl.is_available(&vocal));
    ctl.arm_all();
    assert!(
        ctl.set_armed(id[3], true).is_err(),
        "unavailable cannot be armed"
    );
    let armed: Vec<bool> = ctl.show().tracks().iter().map(|t| t.armed).collect();
    assert_eq!(armed, [true, true, true, false]);

    ctl.save_show(Some(&dir.join("show.osmt"))).unwrap();
    assert!(!ctl.show_dirty());
    assert!(ctl.record().is_err(), "needs a recording folder");
    let rec = dir.join("rec");
    ctl.new_folder(&rec).unwrap();
    tick_until(&mut ctl, "disk estimate", |c| c.disk().is_some());

    assert_eq!(ctl.record().unwrap(), 1);
    assert_eq!(ctl.mode(), Mode::Recording);
    assert_eq!(ctl.meter_source(), MeterSource::Input);
    assert!(ctl.set_armed(id[0], false).is_err(), "arming is locked");
    ctl.step_input(20).unwrap();
    ctl.add_marker().unwrap(); // Marker 1 at 20 blocks
    ctl.step_input(10).unwrap();
    ctl.splice().unwrap(); // take 2 at 30 blocks
    ctl.step_input(20).unwrap();
    assert_eq!(ctl.position(), 50 * B as u64);
    tick_until(&mut ctl, "live waveform of take 2", |c| {
        c.waves().get(2, id[0]).is_some_and(|p| !p.is_empty())
    });
    // Live meters read the inputs while recording.
    let kick = ctl.show().track(id[0]).unwrap().clone();
    assert!(ctl.track_meter(&kick).unwrap().level_db > MIN_DB);
    assert_eq!(ctl.track_meter(&vocal), None, "no input 9");

    ctl.stop_recording().unwrap();
    assert_eq!(ctl.mode(), Mode::Idle);
    assert_eq!(ctl.dropout_frames(), 0);
    let s = ctl.session().unwrap().clone();
    assert_eq!(s.takes.len(), 2);
    assert_eq!(s.takes[0].length_samples, 30 * B as u64);
    assert_eq!(s.takes[1].start_sample, 30 * B as u64);
    assert_eq!(s.markers.len(), 1);
    assert_eq!(
        s.marker_timeline_position(&s.markers[0]),
        Some(20 * B as u64)
    );
    for f in ["T001/Kick In_001.wav", "T002/Bass DI_002.wav"] {
        assert!(rec.join("Audio").join(f).is_file(), "{f}");
    }
    assert!(!rec.join("Audio/T002/Vocal 1_002.wav").exists());
    // The live waveforms match the take lengths (one peak per 1024 samples).
    tick_until(&mut ctl, "all peaks", |c| {
        c.waves()
            .get(2, id[0])
            .is_some_and(|p| p.len() == (20 * B).div_ceil(1024))
    });
    rec
}

#[test]
fn use_case_1_show_capture() {
    let dir = TestDir::new("capture");
    show_capture(&dir.0);
}

/// Pauses, steps the manual output until the refill is buffered, resumes.
fn settle(ctl: &mut Controller) {
    let playing = ctl.mode() == Mode::Playing;
    ctl.pause();
    let deadline = Instant::now() + Duration::from_secs(10);
    while ctl.player_buffered() == Some(false) {
        assert!(Instant::now() < deadline, "never buffered");
        ctl.step_output(1).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    if playing {
        ctl.play().unwrap();
    }
}

fn channel(out: &[f32], oc: usize, ch: usize) -> Vec<f32> {
    out.chunks_exact(oc).map(|f| f[ch - 1]).collect()
}

#[test]
fn use_case_2_virtual_soundcheck() {
    let dir = TestDir::new("soundcheck");
    let rec = show_capture(&dir.0);

    // Next day: open the recording folder.
    let mut ctl = Controller::with_device(Settings::default(), fake(8, FakeSpeed::Manual)).unwrap();
    ctl.open_folder(&rec).unwrap();
    assert_eq!(
        ctl.show().tracks()[0].name,
        "Kick In",
        "show snapshot loaded"
    );
    let id = ids(&ctl);
    tick_until(&mut ctl, "peak cache loaded", |c| c.waves().len() == 6);

    // The console's Kick now comes back on channel 6 (FR-21).
    ctl.edit_show(|s| s.set_channel(id[0], 6)).unwrap();
    ctl.play().unwrap();
    settle(&mut ctl);
    assert_eq!(ctl.mode(), Mode::Playing);
    assert_eq!(ctl.meter_source(), MeterSource::Playback);
    let out = ctl.step_output(4).unwrap();
    let kick: Vec<f32> = channel(&out, 8, 6);
    let want: Vec<f32> = (0..4 * B as u64).map(|p| counter_sample(1, p)).collect();
    assert_eq!(kick, want, "Kick plays on its new channel");
    assert!(
        channel(&out, 8, 1).iter().all(|&v| v == 0.0),
        "nothing on 1"
    );
    let snare: Vec<f32> = channel(&out, 8, 2);
    assert_eq!(snare[5], counter_sample(2, 5));
    ctl.tick(Instant::now());
    let kick_track = ctl.show().track(id[0]).unwrap().clone();
    assert!(ctl.track_meter(&kick_track).unwrap().level_db > MIN_DB);

    // Mute takes effect within one block.
    ctl.set_muted(id[0], true);
    ctl.step_output(1).unwrap();
    let out = ctl.step_output(2).unwrap();
    assert!(channel(&out, 8, 6).iter().all(|&v| v == 0.0));
    ctl.set_muted(id[0], false);

    // Next marker, then loop the section between markers (one song).
    ctl.next_marker();
    settle(&mut ctl);
    assert_eq!(ctl.position(), 20 * B as u64);
    ctl.toggle_loop_section();
    assert_eq!(ctl.loop_range(), Some((20 * B as u64, 50 * B as u64)));
    settle(&mut ctl);
    let out = ctl.step_output(31).unwrap(); // 30 blocks of loop, then wrap
    let snare = channel(&out, 8, 2);
    assert_eq!(snare[0], counter_sample(2, 20 * B as u64));
    assert_eq!(
        snare[30 * B],
        counter_sample(2, 20 * B as u64),
        "seamless wrap"
    );
    ctl.toggle_loop_section();
    assert_eq!(ctl.loop_range(), None);

    // Play only take 2 (FR-14); renaming it is saved.
    ctl.set_play_take(Some(2));
    assert_eq!(ctl.play_range(), (30 * B as u64, 50 * B as u64));
    assert_eq!(ctl.position(), 30 * B as u64);
    ctl.rename_take(2, "Song 2").unwrap();
    ctl.rename_marker(1, "Song 1").unwrap();
    ctl.add_marker().unwrap();
    let saved = RecordingFolder::open(&rec).unwrap().load_session().unwrap();
    assert_eq!(saved.take(2).unwrap().name.as_deref(), Some("Song 2"));
    assert_eq!(saved.markers[0].name, "Song 1");
    assert_eq!(saved.markers.len(), 2);
    ctl.delete_marker(2).unwrap();
    assert_eq!(ctl.session().unwrap().markers.len(), 1);
    assert_eq!(ctl.underrun_frames(), 0);
}

#[test]
fn crash_recovery_is_offered_and_fixes_the_session() {
    let dir = TestDir::new("recovery");
    let rec = show_capture(&dir.0);
    let folder = RecordingFolder::open(&rec).unwrap();
    let good = folder.load_session().unwrap();
    // As if the app died: an autosave with a stale length.
    let mut stale = good.clone();
    stale.takes[1].length_samples = 64;
    folder.save_autosave(&stale).unwrap();
    folder.save_session(&stale).unwrap();

    let settings = Settings {
        recent_folders: vec![rec.clone(), dir.0.join("gone")],
        ..Settings::default()
    };
    let mut ctl = Controller::new(settings, None);
    assert_eq!(ctl.pending_recovery(), std::slice::from_ref(&rec));
    ctl.open_folder(&rec).unwrap();
    assert!(ctl.pending_recovery().is_empty());
    assert_eq!(ctl.session().unwrap().takes, good.takes);
    assert!(ctl.messages().iter().any(|m| m.text.contains("Recovered")));
}

#[test]
fn lane_order_and_colors_do_not_touch_numbers_or_files() {
    let dir = TestDir::new("lanes");
    let mut ctl = Controller::with_device(Settings::default(), fake(8, FakeSpeed::Manual)).unwrap();
    ctl.new_show(4).unwrap();
    let id = ids(&ctl);
    ctl.edit_show(|s| s.move_lanes(&[id[3], id[2]], Some(id[0])))
        .unwrap();
    ctl.edit_show(|s| s.set_color(&[id[3], id[2]], Some("#e5484d")))
        .unwrap();
    // The group keeps its relative lane order (3 before 4).
    assert_eq!(ctl.show().lane_ids(), [id[2], id[3], id[0], id[1]]);
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.record().unwrap();
    ctl.step_input(4).unwrap();
    ctl.stop_recording().unwrap();
    let names: Vec<String> = ctl.session().unwrap().takes[0]
        .files
        .iter()
        .map(|f| f.file.clone())
        .collect();
    assert_eq!(
        names,
        [
            "Track-01_001.wav",
            "Track-02_001.wav",
            "Track-03_001.wav",
            "Track-04_001.wav"
        ]
    );
    ctl.save_show(Some(&dir.0.join("s.osmt"))).unwrap();
    let back = osmt_core::ShowConfig::load(dir.0.join("s.osmt")).unwrap();
    assert_eq!(back.lane_ids(), [id[2], id[3], id[0], id[1]]);
    assert_eq!(back.tracks()[3].color.as_deref(), Some("#E5484D"));
}

// ------------------------------------------------------------ headless UI

fn frame(ctx: &egui::Context, app: &mut OsmtApp) -> Duration {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600.0, 1000.0),
        )),
        ..Default::default()
    };
    let t = Instant::now();
    let mut out = ctx.run_ui(input, |ui| app.draw(ui));
    out.textures_delta.clear(); // no GPU here
    let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
    assert!(!prims.is_empty());
    t.elapsed()
}

/// Waits until the disk writer of take 001 is within `lag` frames of the
/// `stepped` frames fed in. Progress is read from the live waveform peaks
/// the writer sends, one per `SAMPLES_PER_PEAK` frames written, so this
/// under-reports and never waits too little.
fn wait_for_writer(ctl: &mut Controller, track_id: u32, stepped: u64, lag: u64) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        ctl.tick(Instant::now());
        let peaks = ctl.waves().get(1, track_id).map_or(0, |p| p.len() as u64);
        let written = peaks * u64::from(osmt_wav::peaks::SAMPLES_PER_PEAK);
        if written + lag >= stepped {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "disk writer stuck at {written} of {stepped} frames"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// NFR-10: whole frames (layout, painting, tessellation) with 64 tracks
/// recording on the fake device, lanes and meter bridge. Release builds
/// must stay under 33 ms per frame (30 fps); debug builds only report.
#[test]
fn headless_frames_with_64_tracks_recording() {
    let dir = TestDir::new("frames");
    let mut ctl =
        Controller::with_device(Settings::default(), fake(64, FakeSpeed::Manual)).unwrap();
    ctl.new_show(64).unwrap();
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    let mut app = OsmtApp::new(ctl);
    let ctx = egui::Context::default();
    frame(&ctx, &mut app); // warm-up: fonts, device list
    let missing: String = osmt_app::app::UI_SYMBOLS
        .chars()
        .filter(|&c| !ctx.fonts_mut(|f| f.has_glyph(&egui::FontId::proportional(14.0), c)))
        .collect();
    assert_eq!(missing, "", "characters missing from the bundled fonts");
    app.ctl.record().unwrap();
    // 10 s of audio first so the lanes have waveforms to draw. Each step
    // waits until the disk writer is within 1 s, so a slow CI disk never
    // overflows the 3 s capture ring (a fixed sleep did on Windows runners).
    let first_track = ids(&app.ctl)[0];
    let mut stepped = 0;
    for _ in 0..30 {
        app.ctl.step_input(250).unwrap();
        stepped += 250 * 64;
        wait_for_writer(&mut app.ctl, first_track, stepped, 48_000);
    }
    app.view.fit(app.ctl.timeline_length(), 1200.0);

    let mut worst = Duration::ZERO;
    let mut total = Duration::ZERO;
    let frames = 40;
    for i in 0..frames {
        // ~33 ms of audio per frame (25 blocks of 64 at 48 kHz).
        app.ctl.step_input(25).unwrap();
        if i == frames / 2 {
            app.main_view = osmt_app::app::View::MeterBridge;
        }
        let d = frame(&ctx, &mut app);
        worst = worst.max(d);
        total += d;
    }
    let avg = total / frames;
    eprintln!("64 tracks recording: avg frame {avg:?}, worst {worst:?}");
    assert!(app.ctl.waves().len() >= 64, "live waveforms arrived");
    assert_eq!(app.ctl.dropout_frames(), 0);
    if cfg!(debug_assertions) {
        assert!(avg < Duration::from_millis(500), "avg {avg:?}");
    } else {
        assert!(avg < Duration::from_millis(33), "avg {avg:?} (NFR-10)");
    }
    app.ctl.stop_recording().unwrap();
}

/// The About window and the menu-bar mark draw, and the window stays open.
#[test]
fn about_window_draws() {
    let ctl = Controller::with_device(Settings::default(), fake(2, FakeSpeed::Manual)).unwrap();
    let mut app = OsmtApp::new(ctl);
    app.about = true;
    let ctx = egui::Context::default();
    frame(&ctx, &mut app);
    frame(&ctx, &mut app);
    assert!(app.about);
}

/// FR-02: picking a device that lacks the show's sample rate switches the
/// show to a rate the device supports, except when an open recording
/// folder's takes fix the rate; recording into such a folder at another
/// rate is refused.
#[test]
fn sample_rate_follows_the_device_unless_a_folder_fixes_it() {
    use osmt_app::controller::pick_rate;
    let mut info = fake(2, FakeSpeed::Manual).info;
    info.sample_rates = vec![44_100, 96_000];
    info.default_sample_rate = Some(96_000);
    assert_eq!(pick_rate(44_100, &info), None, "supported: keep it");
    assert_eq!(pick_rate(48_000, &info), Some(96_000), "the device default");
    info.default_sample_rate = Some(192_000);
    assert_eq!(pick_rate(48_000, &info), Some(44_100), "else the closest");
    info.sample_rates.clear();
    assert_eq!(pick_rate(48_000, &info), None, "rates unknown: keep it");

    // A 44.1 kHz-only device and a 48 kHz show.
    let mut dev = fake(4, FakeSpeed::Manual);
    dev.info.sample_rates = vec![44_100];
    dev.info.default_sample_rate = Some(44_100);
    let ctl = Controller::with_device(Settings::default(), dev).unwrap();
    assert_eq!(ctl.show().sample_rate, 44_100);
    assert_eq!(ctl.input_sample_rate(), Some(44_100));
    assert!(ctl.show_dirty());
    assert!(ctl.messages().iter().any(|m| m.text.contains("44100 Hz")));
    assert!(!ctl.device_supports_rate(48_000));

    // A folder with a 48 kHz take fixes the rate.
    let dir = TestDir::new("rate");
    let mut ctl = Controller::with_device(Settings::default(), fake(4, FakeSpeed::Manual)).unwrap();
    assert_eq!(ctl.show().sample_rate, 48_000);
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    assert_eq!(ctl.folder_rate(), None, "no takes yet");
    ctl.record().unwrap();
    ctl.step_input(10).unwrap();
    ctl.stop_recording().unwrap();
    assert_eq!(ctl.folder_rate(), Some(48_000));
    ctl.edit_show(|s| s.sample_rate = 44_100);
    assert_eq!(ctl.input_sample_rate(), Some(44_100));
    let err = ctl.record().unwrap_err().to_string();
    assert!(err.contains("48000 Hz"), "{err}");
    ctl.edit_show(|s| s.sample_rate = 48_000);
    assert_eq!(ctl.record().unwrap(), 2);
    ctl.step_input(10).unwrap();
    ctl.stop_recording().unwrap();
}

/// FR-01: a driver reset (e.g. after a change in the ASIO control panel)
/// ends the input stream; when not recording the app reopens it. While
/// recording it only warns, leaving the take alone.
#[test]
fn input_is_reopened_after_a_driver_reset() {
    let mut ctl = Controller::with_device(Settings::default(), fake(4, FakeSpeed::Manual)).unwrap();
    assert!(!ctl.is_asio());
    assert!(
        ctl.open_control_panel().is_err(),
        "the fake device is not ASIO"
    );
    ctl.simulate_input_error();
    ctl.tick(Instant::now());
    let reopened = |c: &Controller| {
        c.messages()
            .iter()
            .filter(|m| m.text.contains("device was reopened"))
            .count()
    };
    assert_eq!(reopened(&ctl), 1);
    ctl.tick(Instant::now());
    assert_eq!(reopened(&ctl), 1, "the new stream has no errors");
    ctl.step_input(4).unwrap();

    let dir = TestDir::new("reset");
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.record().unwrap();
    ctl.simulate_input_error();
    ctl.tick(Instant::now());
    ctl.tick(Instant::now());
    let warned = ctl
        .messages()
        .iter()
        .filter(|m| m.text.contains("while recording"))
        .count();
    assert_eq!(warned, 1, "warned once, input kept");
    assert_eq!(reopened(&ctl), 1);
    ctl.step_input(4).unwrap();
    ctl.stop_recording().unwrap();
}
