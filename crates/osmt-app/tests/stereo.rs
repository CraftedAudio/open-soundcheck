// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 31 acceptance tests through the app controller (FR-39,
//! NFR-12), on manually clocked fake devices: the switch carries the live
//! inputs while idle with the mix's pan, level and lane mutes; in playback
//! it silences the device outputs and plays the files instead; a failing
//! stereo device stops only the stereo mix and comes back; a main-device
//! pair opens its own stream only while nothing else plays there.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use osmt_app::controller::{Mode, StereoLink, STEREO_RETRY};
use osmt_app::settings::{Settings, StereoSettings};
use osmt_app::Controller;
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};

// Any allocation inside an audio callback aborts this test binary (debug
// builds; the crate compiles the checker out of release builds).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block
const AMP: f32 = 0.5; // the fake sines' peak
const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-stereo-{name}-{}-{}",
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

fn main_device() -> Device {
    Device::fake(FakeConfig {
        channels: 4,
        buffer_frames: B as u32,
        signal: FakeSignal::Sine { amplitude: AMP },
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

fn stereo_device() -> Device {
    Device::fake(FakeConfig {
        name: "Fake Headphones".into(),
        channels: 2,
        buffer_frames: B as u32,
        signal: FakeSignal::Silence,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// A controller on the fake device whose stereo mix plays on another fake
/// device; four tracks on channels 1–4.
fn controller() -> Controller {
    let mut ctl = Controller::with_device(Settings::default(), main_device()).unwrap();
    ctl.new_show(4).unwrap();
    ctl.set_stereo_opener(Box::new(|_| Ok(stereo_device())));
    ctl
}

fn rms(v: impl Iterator<Item = f32>) -> f32 {
    let (mut sum, mut n) = (0.0f64, 0usize);
    for x in v {
        sum += f64::from(x) * f64::from(x);
        n += 1;
    }
    (sum / n.max(1) as f64).sqrt() as f32
}

/// Runs the input `blocks` blocks with the stereo mix, returning the
/// stereo device's interleaved output.
fn run_input(ctl: &mut Controller, blocks: usize) -> Vec<f32> {
    let mut out = Vec::new();
    for _ in 0..blocks {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
        let o = ctl.stereo_out_mut().expect("stereo mix playing");
        o.pump();
        out.extend(o.step_device(B).unwrap());
    }
    out
}

#[test]
fn idle_the_stereo_mix_carries_the_live_inputs_with_the_mix() {
    let mut ctl = controller();
    assert!(!ctl.stereo_on(), "off at each start");
    assert_eq!(ctl.stereo_link(), StereoLink::Off);
    // Only track 1 sounds, hard left at −6 dB.
    ctl.set_mix_level(&[2, 3, 4], osmt_core::MIX_OFF_DB)
        .unwrap();
    ctl.set_pan(&[1], -1.0).unwrap();
    ctl.set_mix_level(&[1], -6.0).unwrap();
    ctl.set_stereo_on(true);
    assert_eq!(ctl.stereo_link(), StereoLink::Playing);

    let out = run_input(&mut ctl, 300);
    let tail = &out[out.len() - 2 * 100 * B..];
    let l = rms(tail.iter().step_by(2).copied());
    let r = rms(tail.iter().skip(1).step_by(2).copied());
    let want = AMP / std::f32::consts::SQRT_2 * osmt_core::mix_level_gain(-6.0);
    assert!((l - want).abs() < 0.01 * want, "left {l}, want {want}");
    assert!(r < 1e-4, "right {r}");
    let m = ctl.stereo_meters().expect("master meters");
    assert!(
        (m[0].level_db + 12.04).abs() < 0.1 && m[1].level_db < -60.0,
        "{m:?}"
    );

    // The lane mute silences it; the master follows too.
    ctl.set_muted(1, true);
    let out = run_input(&mut ctl, 100);
    assert!(rms(out[out.len() - 40 * B..].iter().copied()) < 1e-4);
    ctl.set_muted(1, false);
    ctl.set_master_db(osmt_core::MIX_OFF_DB);
    let out = run_input(&mut ctl, 100);
    assert!(rms(out[out.len() - 40 * B..].iter().copied()) < 1e-4);

    ctl.set_stereo_on(false);
    assert!(ctl.stereo_out_mut().is_none());
}

#[test]
fn in_playback_the_switch_moves_the_playback_to_the_stereo_mix() {
    let dir = TestDir::new("play");
    let mut ctl = controller();
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.record().unwrap();
    for _ in 0..2000 {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
    ctl.stop_recording().unwrap();
    // The stereo mix runs while recording without touching anything:
    // recording dropouts stay at 0 (checked in the engine tests in depth).

    ctl.set_stereo_on(true);
    ctl.play().unwrap();
    ctl.pause();
    let deadline = Instant::now() + WAIT;
    while ctl.player_buffered() == Some(false) {
        assert!(Instant::now() < deadline, "never buffered");
        ctl.step_output(1).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    ctl.play().unwrap();
    assert_eq!(ctl.mode(), Mode::Playing);
    let (mut dev, mut stereo) = (Vec::new(), Vec::new());
    for _ in 0..400 {
        dev.extend(ctl.step_output(1).unwrap());
        ctl.tick(Instant::now());
        let o = ctl.stereo_out_mut().expect("stereo mix playing");
        o.pump();
        stereo.extend(o.step_device(B).unwrap());
    }
    assert!(
        dev.iter().all(|&x| x == 0.0),
        "device outputs silent with the switch on"
    );
    let tail = &stereo[stereo.len() - 2 * 100 * B..];
    assert!(
        rms(tail.iter().copied()) > 0.1,
        "the playback plays in the stereo mix"
    );

    // Off: the device outputs play again.
    ctl.set_stereo_on(false);
    let mut dev = Vec::new();
    for _ in 0..20 {
        dev.extend(ctl.step_output(1).unwrap());
    }
    assert!(rms(dev[dev.len() - 4 * 4 * B..].iter().copied()) > 0.1);
}

#[test]
fn a_failing_stereo_device_stops_only_the_stereo_mix_and_comes_back() {
    let mut ctl = controller();
    ctl.set_stereo_on(true);
    run_input(&mut ctl, 50);
    ctl.stereo_out_mut().unwrap().simulate_error();
    let now = Instant::now();
    ctl.tick(now);
    assert!(matches!(ctl.stereo_link(), StereoLink::Lost(_)));
    assert!(ctl.stereo_out_mut().is_none());
    assert!(ctl
        .messages()
        .iter()
        .any(|m| m.text.starts_with("Stereo mix stopped")));
    // The input carries on.
    ctl.step_input(10).unwrap();
    // Not before the retry time; then it plays again.
    ctl.tick(now + STEREO_RETRY / 2);
    assert!(ctl.stereo_out_mut().is_none());
    ctl.tick(now + STEREO_RETRY + Duration::from_millis(10));
    assert_eq!(ctl.stereo_link(), StereoLink::Playing);
    run_input(&mut ctl, 10);

    // A device that cannot open warns once and keeps trying.
    ctl.set_stereo_opener(Box::new(|_| {
        Err(osmt_engine::EngineError::UnknownDevice(
            "Fake Headphones".into(),
            "Fake".into(),
        ))
    }));
    ctl.stereo_out_mut().unwrap().simulate_error();
    let now = Instant::now();
    for i in 0..5 {
        ctl.tick(now + STEREO_RETRY * (i + 1) + Duration::from_millis(10));
    }
    let warnings = ctl
        .messages()
        .iter()
        .filter(|m| m.text.starts_with("Stereo mix stopped"))
        .count();
    assert_eq!(warnings, 2, "one warning per failure");
    assert!(matches!(ctl.stereo_link(), StereoLink::Lost(_)));
}

#[test]
fn a_main_device_pair_has_its_own_stream_only_while_the_outputs_are_free() {
    let dir = TestDir::new("pair");
    let mut ctl = controller();
    ctl.set_stereo_settings(StereoSettings {
        main_pair: true,
        left: 3,
        ..StereoSettings::default()
    });
    // Tracks 3 and 4 are on outputs 3–4.
    assert_eq!(ctl.stereo_pair_overlap(), vec!["Track-03", "Track-04"]);
    ctl.set_stereo_on(true);
    assert!(ctl
        .messages()
        .iter()
        .any(|m| m.text.contains("also used by Track-03, Track-04")));
    assert!(ctl.stereo_out_mut().unwrap().has_stream());

    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.record().unwrap();
    ctl.step_input(200).unwrap();
    ctl.tick(Instant::now());
    ctl.stop_recording().unwrap();
    ctl.play().unwrap();
    assert!(
        !ctl.stereo_out_mut().unwrap().has_stream(),
        "the player writes the pair"
    );
    ctl.pause();
    ctl.set_play_take(Some(1)); // closes the player
    ctl.tick(Instant::now());
    assert!(ctl.stereo_out_mut().unwrap().has_stream());

    // Outputs past the device's are refused, with a reason.
    ctl.set_stereo_settings(StereoSettings {
        main_pair: true,
        left: 4,
        ..StereoSettings::default()
    });
    assert!(matches!(ctl.stereo_link(), StereoLink::Lost(_)));
}

fn frame(ctx: &eframe::egui::Context, app: &mut osmt_app::OsmtApp) {
    use eframe::egui;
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
fn the_stereo_window_switch_and_master_meters_draw() {
    let mut ctl = controller();
    // List the fake host's devices, not this computer's.
    ctl.set_stereo_settings(StereoSettings {
        host: Some("Fake".into()),
        ..StereoSettings::default()
    });
    ctl.set_stereo_on(true);
    run_input(&mut ctl, 50);
    let mut app = osmt_app::OsmtApp::new(ctl);
    app.stereo.open = true;
    app.main_view = osmt_app::app::View::Mixer;
    let ctx = eframe::egui::Context::default();
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    assert!(app.ctl.stereo_meters().is_some());
    app.ctl.stereo_out_mut().unwrap().simulate_error();
    frame(&ctx, &mut app);
    assert!(matches!(app.ctl.stereo_link(), StereoLink::Lost(_)));
    frame(&ctx, &mut app);
    assert!(app.stereo.open);
}
