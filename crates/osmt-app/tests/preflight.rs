// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 42 acceptance tests on the fake device (FR-45, NFR-14):
//! Preflight from the controller and from the phone, its report in
//! `Reports/`, the result in the remote status and the Big clock until the
//! next Preflight or Record, refused while recording, cancelled by Record
//! (no report, no test file), never blocking Record. The phone's Preflight
//! button is tested in `remote.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use eframe::egui;
use osmt_app::settings::Settings;
use osmt_app::Controller;
use osmt_core::{CheckKind, CheckStatus};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};
use osmt_remote::PreflightState;

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-preflight-app-{name}-{}-{}",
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

/// Channel 1 fine, 2 silent, 3 clipping, 4 fine; real time, so the meters
/// fill while Preflight listens.
fn controller() -> Controller {
    let dev = Device::fake(FakeConfig {
        channels: 8,
        signal: FakeSignal::Levels(vec![0.5, 0.0, 1.0, 0.25]),
        speed: FakeSpeed::RealTime,
        ..FakeConfig::default()
    });
    let mut ctl = Controller::with_device(Settings::default(), dev).unwrap();
    ctl.new_show(4).unwrap();
    ctl.arm_all();
    ctl.set_preflight_test_timing(Duration::from_millis(300), 0.2);
    ctl
}

fn files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn preflight_needs_a_folder_then_reports_until_record() {
    let dir = TestDir::new("run");
    let mut ctl = controller();
    assert!(!ctl.can_preflight());
    let e = ctl.preflight().unwrap_err();
    assert!(e.to_string().contains("recording folder"), "{e}");

    ctl.new_folder(&dir.0.join("rec")).unwrap();
    assert!(ctl.can_preflight());
    ctl.preflight().unwrap();
    assert_eq!(ctl.preflight_status().state, PreflightState::Running);
    assert!(ctl.preflight().is_err(), "a second one while running");
    assert!(ctl.wait_preflight(WAIT));

    let (r, report) = ctl.preflight_result().cloned().unwrap();
    let signal = r
        .checks
        .iter()
        .find(|c| c.kind == CheckKind::Signal)
        .unwrap();
    assert_eq!(signal.status, CheckStatus::Warning, "{signal:?}");
    assert_eq!(signal.details.len(), 2, "{signal:?}");
    let report = report.unwrap();
    let folder = dir.0.join("rec");
    assert_eq!(report.parent().unwrap(), folder.join("Reports"));
    assert_eq!(ctl.latest_preflight(), Some(report));
    assert!(files(&folder.join("Recovery")).is_empty(), "test file left");
    assert!(files(&folder.join("Audio")).is_empty(), "Audio/ touched");

    // On the phone's status, and no clock line without a failure.
    let st = ctl.remote_status();
    assert_eq!(st.preflight.summary, r.summary());
    assert!(st.preflight.warnings.contains(&"Signal".to_owned()));
    if r.status() == CheckStatus::Failed {
        assert!(ctl.clock_status().preflight.is_some());
    } else {
        assert_eq!(ctl.clock_status().preflight, None);
    }

    // Record clears it and is never blocked by it; Preflight is refused
    // while recording.
    ctl.record().unwrap();
    assert!(ctl.preflight_result().is_none());
    assert_eq!(ctl.remote_status().preflight.state, PreflightState::None);
    assert!(!ctl.can_preflight());
    let e = ctl.preflight().unwrap_err();
    assert!(e.to_string().contains("while recording"), "{e}");
    ctl.stop_recording().unwrap();
}

#[test]
fn a_failure_shows_on_the_big_clock() {
    let dir = TestDir::new("fail");
    let mut ctl = controller();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    // Track 4 on channel 20: above the device's 8 inputs, armed.
    let id = ctl.show().tracks()[3].id;
    ctl.edit_show(|s| {
        s.set_channel(id, 20).unwrap();
        s.set_armed(id, true, None).unwrap();
    });
    ctl.preflight().unwrap();
    assert!(ctl.wait_preflight(WAIT));
    let (r, _) = ctl.preflight_result().unwrap();
    assert_eq!(r.status(), CheckStatus::Failed);
    let line = ctl.clock_status().preflight.unwrap();
    assert!(line.starts_with("Preflight failed: Tracks"), "{line}");
    let st = ctl.remote_status();
    assert_eq!(st.preflight.state, PreflightState::Failed);
    assert_eq!(st.preflight.failed, ["Tracks"]);
}

#[test]
fn record_cancels_a_running_preflight() {
    let dir = TestDir::new("cancel");
    let mut ctl = controller();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.set_preflight_test_timing(Duration::from_secs(30), 0.2);
    ctl.preflight().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    // Record is not held up by the listening Preflight.
    let started = std::time::Instant::now();
    ctl.record().unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(ctl.preflight_progress().is_none());
    assert_eq!(ctl.remote_status().preflight.state, PreflightState::None);
    ctl.stop_recording().unwrap();
    // The cancelled Preflight wrote no report.
    std::thread::sleep(Duration::from_millis(300));
    let reports = files(&dir.0.join("rec").join("Reports"));
    assert!(
        !reports.iter().any(|n| n.starts_with("Preflight ")),
        "{reports:?}"
    );
}

fn frame(ctx: &egui::Context, app: &mut osmt_app::OsmtApp) {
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
fn the_preflight_window_draws_idle_running_and_done() {
    let dir = TestDir::new("window");
    let mut app = osmt_app::OsmtApp::new(controller());
    app.preflight_win.open = true;
    let ctx = egui::Context::default();
    // No folder yet.
    frame(&ctx, &mut app);
    app.ctl.new_folder(&dir.0.join("rec")).unwrap();
    frame(&ctx, &mut app);
    app.ctl.preflight().unwrap();
    frame(&ctx, &mut app);
    assert!(app.ctl.wait_preflight(WAIT));
    frame(&ctx, &mut app);
    frame(&ctx, &mut app);
    assert!(app.preflight_win.open);
    assert!(app.ctl.preflight_result().is_some());
}

/// FR-45, FR-48: the Strips check is there only while a strip is on, and
/// passes for a few strips (the warning case is in `osmt-core`, with the
/// core count given).
#[test]
fn the_strips_check_follows_the_strips() {
    use osmt_core::StripKind;
    let dir = TestDir::new("strips");
    let mut ctl = controller();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    let strips = |ctl: &mut Controller| {
        ctl.preflight().unwrap();
        assert!(ctl.wait_preflight(WAIT));
        let (r, report) = ctl.preflight_result().cloned().unwrap();
        let html = std::fs::read_to_string(report.unwrap()).unwrap();
        let c = r.checks.into_iter().find(|c| c.kind == CheckKind::Strips);
        assert_eq!(c.is_some(), html.contains("Strips"));
        c
    };
    assert_eq!(strips(&mut ctl), None);
    ctl.set_strip_kind(&[1, 2], Some(StripKind::Light)).unwrap();
    ctl.set_strip_kind(&[3], Some(StripKind::SChannel)).unwrap();
    ctl.set_strip_kind(&[4], Some(StripKind::SChannel)).unwrap();
    ctl.set_strip_kind(&[4], None).unwrap();
    let c = strips(&mut ctl).expect("a Strips check");
    assert_eq!(c.status, CheckStatus::Passed, "{c:?}");
    assert!(
        c.reason.contains("3 strips (2 Light, 1 S-Channel)"),
        "{c:?}"
    );
}
