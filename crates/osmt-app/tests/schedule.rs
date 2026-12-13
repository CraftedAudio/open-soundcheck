// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 43 acceptance tests on the fake device with a simulated clock
//! (FR-46, NFR-14): a whole scheduled show (arm with Preflight into a dated
//! folder, start on signal with the pre-roll in the take, stop after
//! silence past the stop time, the report listing it, 0 dropouts, the next
//! day), a hand start taking over, Skip today from the phone's command.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use osmt_app::settings::Settings;
use osmt_app::Controller;
use osmt_core::{Schedule, ScheduleState, StartMode};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-schedule-app-{name}-{}-{}",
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

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 12).unwrap()
}

fn at(d: NaiveDate, h: u32, m: u32, s: u32) -> NaiveDateTime {
    d.and_hms_opt(h, m, s).unwrap()
}

/// The simulated clock: wall time and monotonic time.
#[derive(Clone)]
struct Clock(Arc<Mutex<(NaiveDateTime, Duration)>>);

impl Clock {
    fn new(now: NaiveDateTime) -> Self {
        Clock(Arc::new(Mutex::new((now, Duration::from_secs(100)))))
    }

    fn advance(&self, by: Duration) {
        let mut g = self.0.lock().unwrap();
        g.0 += chrono::Duration::from_std(by).unwrap();
        g.1 += by;
    }

    fn now(&self) -> NaiveDateTime {
        self.0.lock().unwrap().0
    }
}

/// Channel 1 at -26 dBFS, the rest silent; faster than real time.
fn controller(dir: &Path, clock: &Clock, schedule: Schedule) -> Controller {
    let dev = Device::fake(FakeConfig {
        channels: 8,
        signal: FakeSignal::Levels(vec![0.05]),
        speed: FakeSpeed::Factor(4.0),
        ..FakeConfig::default()
    });
    let settings = Settings {
        recordings_folder: Some(dir.to_path_buf()),
        ..Settings::default()
    };
    let mut ctl = Controller::with_device(settings, dev).unwrap();
    ctl.new_show(4).unwrap();
    ctl.edit_show(|s| {
        s.name = "Club Night".into();
        s.schedule = Some(schedule);
    });
    ctl.arm_all();
    ctl.set_preflight_test_timing(Duration::from_millis(200), 0.1);
    let c = clock.clone();
    ctl.set_schedule_clock(Box::new(move || *c.0.lock().unwrap()));
    ctl
}

/// Ticks `n` times, `step` of simulated time each, letting the fake device
/// run a little between ticks.
fn run(ctl: &mut Controller, clock: &Clock, n: usize, step: Duration) {
    for _ in 0..n {
        clock.advance(step);
        std::thread::sleep(Duration::from_millis(3));
        ctl.tick(Instant::now());
    }
}

/// Ticks until `until` in steps of `step`.
fn run_to(ctl: &mut Controller, clock: &Clock, until: NaiveDateTime, step: Duration) {
    while clock.now() < until {
        run(ctl, clock, 1, step);
    }
}

fn logged(ctl: &Controller, text: &str) -> bool {
    ctl.messages().iter().any(|m| m.text.contains(text))
}

fn show_schedule() -> Schedule {
    Schedule {
        enabled: true,
        date: None,
        arm_at: hm(19, 30),
        start: StartMode::Signal,
        start_at: Some(hm(21, 0)),
        stop_after_silence_min: Some(1),
        stop_not_before: Some(hm(22, 0)),
        // Channel 1 (-26 dBFS) is below this: no start yet.
        start_level_db: Some(-20.0),
    }
}

#[test]
fn a_whole_scheduled_show() {
    let dir = TestDir::new("show");
    let clock = Clock::new(at(day(), 19, 29, 0));
    let mut ctl = controller(&dir.0, &clock, show_schedule());
    let ms100 = Duration::from_millis(100);
    run(&mut ctl, &clock, 3, ms100);
    assert_eq!(ctl.schedule_state(), ScheduleState::Waiting);
    assert_eq!(ctl.schedule_line().unwrap(), "Schedule: arms 19:30");
    assert!(ctl.folder().is_none());

    // 19:30: armed, the dated folder made, Preflight running, the pre-roll
    // on at 10 s (the show has 30 s).
    run_to(
        &mut ctl,
        &clock,
        at(day(), 19, 30, 1),
        Duration::from_secs(1),
    );
    assert_eq!(ctl.schedule_state(), ScheduleState::Armed);
    let folder = dir.0.join("2026-12-12 Club Night");
    assert_eq!(ctl.folder().unwrap().root(), folder);
    assert!(ctl.preflight_progress().is_some() || ctl.preflight_result().is_some());
    assert!(ctl.wait_preflight(WAIT));
    assert!(ctl.latest_preflight().is_some(), "preflight report");
    assert!(ctl.pre_roll().is_some());
    assert_eq!(
        ctl.schedule_line().unwrap(),
        "Armed: waiting for signal, latest 21:00"
    );
    assert_eq!(ctl.remote_status().schedule.state, "armed");
    assert!(ctl.clock_status().schedule.is_some());
    // Let the pre-roll fill with the fake device's signal.
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(10));
        run(&mut ctl, &clock, 1, ms100);
    }
    assert!(!ctl.is_recording(), "below the start level");

    // An edit while armed applies at once: a lower start level starts it.
    ctl.edit_show(|s| s.schedule.as_mut().unwrap().set_start_level_db(-40.0));
    run(&mut ctl, &clock, 8, ms100);
    assert!(ctl.is_recording(), "started on signal");
    assert!(ctl.schedule_owns_recording());
    assert!(logged(&ctl, "started on signal: track-01") || logged(&ctl, "started on signal"));
    let pre_roll = ctl.session().unwrap().takes[0].pre_roll_samples;
    assert!(pre_roll > 0, "the pre-roll is in the take");

    // Recording until the stop time; sound goes on, so no stop.
    run_to(
        &mut ctl,
        &clock,
        at(day(), 22, 0, 30),
        Duration::from_secs(20),
    );
    assert!(ctl.is_recording());
    assert_eq!(ctl.schedule_line().unwrap(), "Stops after 1 min of silence");
    // Silence: the auto-marker threshold above the signal.
    ctl.edit_show(|s| {
        let mut a = s.auto_marker_settings();
        a.threshold_db = -6.0;
        s.auto_markers = Some(a);
    });
    run(&mut ctl, &clock, 5, Duration::from_secs(10));
    assert!(ctl.is_recording(), "not before the full minute");
    run(&mut ctl, &clock, 3, Duration::from_secs(10));
    assert!(!ctl.is_recording(), "stopped after a minute of silence");
    assert_eq!(ctl.schedule_state(), ScheduleState::Done);
    assert_eq!(ctl.dropout_frames(), 0);

    // The report lists what the schedule did.
    assert!(ctl.wait_report(WAIT));
    let report = std::fs::read_to_string(ctl.latest_report().unwrap()).unwrap();
    for want in [
        "Armed",
        "Started on signal",
        "Stopped after 1 min of silence",
    ] {
        assert!(report.contains(want), "report lacks {want}");
    }

    // The next day arms again into its own folder.
    let next = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
    run_to(
        &mut ctl,
        &clock,
        at(next, 19, 30, 1),
        Duration::from_secs(600),
    );
    assert_eq!(ctl.schedule_state(), ScheduleState::Armed);
    assert_eq!(
        ctl.folder().unwrap().root(),
        dir.0.join("2026-12-13 Club Night")
    );
    assert!(ctl.wait_preflight(WAIT));
}

#[test]
fn a_hand_start_takes_over_and_skip_never_stops() {
    let dir = TestDir::new("hand");
    let clock = Clock::new(at(day(), 19, 40, 0));
    let mut ctl = controller(&dir.0, &clock, show_schedule());
    run(&mut ctl, &clock, 2, Duration::from_millis(100));
    assert_eq!(ctl.schedule_state(), ScheduleState::Armed);
    assert!(ctl.wait_preflight(WAIT));
    // Record by hand: the schedule leaves it alone.
    ctl.record().unwrap();
    run(&mut ctl, &clock, 2, Duration::from_millis(100));
    assert!(logged(&ctl, "recording started by hand"));
    assert!(!ctl.schedule_owns_recording());
    assert_eq!(ctl.schedule_state(), ScheduleState::Recording);
    // Silence after the stop time does not stop it.
    ctl.edit_show(|s| {
        let mut a = s.auto_marker_settings();
        a.threshold_db = -6.0;
        s.auto_markers = Some(a);
    });
    run_to(
        &mut ctl,
        &clock,
        at(day(), 22, 10, 0),
        Duration::from_secs(30),
    );
    assert!(ctl.is_recording());
    ctl.stop_recording().unwrap();
    run(&mut ctl, &clock, 1, Duration::from_millis(100));
    assert_eq!(ctl.schedule_state(), ScheduleState::Done);
    assert!(ctl.skip_schedule().is_err(), "nothing left today");
}

#[test]
fn skip_today_disarms_from_the_phone_command() {
    let dir = TestDir::new("skip");
    let clock = Clock::new(at(day(), 19, 45, 0));
    let mut ctl = controller(&dir.0, &clock, show_schedule());
    run(&mut ctl, &clock, 1, Duration::from_millis(100));
    assert!(ctl.schedule_armed());
    assert!(ctl.remote_status().schedule.can_skip);
    ctl.skip_schedule().unwrap();
    assert!(!ctl.schedule_armed());
    assert_eq!(ctl.schedule_state(), ScheduleState::Skipped);
    // A signal later today does nothing.
    ctl.edit_show(|s| s.schedule.as_mut().unwrap().set_start_level_db(-40.0));
    run(&mut ctl, &clock, 20, Duration::from_secs(60));
    assert!(!ctl.is_recording());
    assert!(ctl
        .schedule_line()
        .unwrap()
        .starts_with("Schedule skipped: arms tomorrow 19:30"));
    let _ = ctl.wait_preflight(WAIT);
}

#[test]
fn opened_after_the_start_only_arms() {
    let dir = TestDir::new("late");
    let mut s = show_schedule();
    s.start = StartMode::Time;
    s.start_at = Some(hm(20, 0));
    let clock = Clock::new(at(day(), 20, 40, 0));
    let mut ctl = controller(&dir.0, &clock, s);
    run(&mut ctl, &clock, 10, Duration::from_millis(100));
    assert!(ctl.schedule_armed());
    assert!(!ctl.is_recording());
    assert!(logged(&ctl, "Press Record to record"));
    assert_eq!(
        ctl.schedule_line().unwrap(),
        "Armed: missed the start at 20:00, press Record"
    );
    let _ = ctl.wait_preflight(WAIT);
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
fn the_schedule_editor_and_transport_line_draw() {
    let dir = TestDir::new("draw");
    let clock = Clock::new(at(day(), 19, 29, 58));
    let mut app = osmt_app::OsmtApp::new(controller(&dir.0, &clock, show_schedule()));
    app.show_editor = true;
    let ctx = eframe::egui::Context::default();
    // Waiting, then armed (each frame ticks the controller).
    frame(&ctx, &mut app);
    clock.advance(Duration::from_secs(3));
    frame(&ctx, &mut app);
    assert!(app.ctl.schedule_armed());
    frame(&ctx, &mut app);
    // A schedule with a problem, and none at all.
    app.ctl.edit_show(|s| {
        let sc = s.schedule.as_mut().unwrap();
        sc.start = StartMode::Time;
        sc.start_at = None;
    });
    frame(&ctx, &mut app);
    app.ctl.edit_show(|s| s.schedule = None);
    frame(&ctx, &mut app);
    let _ = app.ctl.wait_preflight(WAIT);
}
