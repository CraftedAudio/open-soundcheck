// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 40 acceptance tests on the fake device: the Big clock's lines
//! in each state (stopped, playing, recording with pre-roll, with and
//! without a setlist, ahead and behind, the warnings), the phone's Clock
//! page through the app's web server with the PIN or the share code, and
//! the window settings (FR-47).

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::NaiveTime;
use eframe::egui;
use osmt_app::controller::{Mode, ShareState, GO_GUARD};
use osmt_app::settings::{BackupSettings, RemoteSettings, Settings};
use osmt_app::timeline::format_position;
use osmt_app::{Controller, OsmtApp};
use osmt_engine::{BackupState, Device, FakeConfig, FakeSignal, FakeSpeed};
use osmt_remote::TransportMode;
use serde_json::Value;

// Any allocation inside an audio callback aborts this test binary (debug
// builds; the crate compiles the checker out of release builds).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: u64 = 64; // frames per fake block
const RATE: u64 = 48_000;
const PIN: &str = "2468";
const CODE: &str = "K7M2QX";
const WAIT: Duration = Duration::from_secs(10);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-clock-{name}-{}-{}",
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

fn fake(signal: FakeSignal) -> Device {
    Device::fake(FakeConfig {
        channels: 8,
        buffer_frames: B as u32,
        signal,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// A 4-track armed show with a recording folder in `dir`.
fn controller_with(dir: &Path, settings: Settings, signal: FakeSignal) -> Controller {
    let mut ctl = Controller::with_device(settings, fake(signal)).unwrap();
    ctl.new_show(4).unwrap();
    ctl.arm_all();
    ctl.new_folder(&dir.join("rec")).unwrap();
    // The new show's pre-roll channels reach the writer at a tick; tick
    // before any input, or the input read before it is dropped with the
    // old channels.
    ctl.tick(Instant::now());
    ctl
}

fn controller(dir: &Path) -> Controller {
    controller_with(dir, Settings::default(), FakeSignal::Counter)
}

/// Steps the fake input `blocks` blocks, ticking as it goes.
fn step(ctl: &mut Controller, blocks: usize) {
    for _ in 0..blocks.div_ceil(25) {
        ctl.step_input(25).unwrap();
        ctl.tick(Instant::now());
    }
}

/// Ticks (feeding the fake input while recording) until `done` holds.
fn tick_until(ctl: &mut Controller, what: &str, mut done: impl FnMut(&Controller) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        if ctl.is_recording() {
            ctl.step_input(1).unwrap();
        }
        ctl.tick(Instant::now());
        if done(ctl) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn nine_pm() -> NaiveTime {
    NaiveTime::from_hms_opt(21, 5, 9).unwrap()
}

#[test]
fn stopped_recording_with_pre_roll_and_playing() {
    let dir = TestDir::new("states");
    let mut ctl = controller(&dir.0);
    // The input runs (the pre-roll has a signal). The disk writer sees it
    // on its own thread: wait for that before reading the warnings.
    step(&mut ctl, 100);
    tick_until(&mut ctl, "the pre-roll signal", |c| {
        c.clock_status_at(nine_pm()).warning.is_none()
    });

    // Stopped, nothing recorded.
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.mode, TransportMode::Stopped);
    assert_eq!(c.main, "0:00:00.0");
    assert_eq!(c.time_of_day, "21:05:09");
    assert!(!c.setlist, "no setlist: no song, set or next");
    assert_eq!(
        (c.song.as_str(), c.set.as_str(), c.next.as_str()),
        ("", "", "")
    );
    assert_eq!(c.warning, None);
    // 12-hour, kept in the settings.
    ctl.set_clock_12h(true);
    assert!(ctl.settings().clock_12h);
    assert_eq!(ctl.clock_status_at(nine_pm()).time_of_day, "9:05:09 PM");
    ctl.set_clock_12h(false);

    // Recording with pre-roll: the main time counts from the take's start,
    // so it starts at the pre-roll, as in the transport.
    step(&mut ctl, 100);
    ctl.record().unwrap();
    assert_eq!(ctl.position(), 200 * B, "200 blocks pre-rolled");
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.mode, TransportMode::Recording);
    assert_eq!(c.main, format_position(200 * B, RATE as u32));
    assert_eq!(c.main, "0:00:00.2");
    step(&mut ctl, 1500);
    tick_until(&mut ctl, "the record position", |c| {
        c.position() >= 1700 * B
    });
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.main, format_position(ctl.position(), RATE as u32));
    assert!(c.main.starts_with("0:00:02."), "{}", c.main);
    assert_eq!(c.warning, None);
    // The phone sees the same lines.
    let phone = ctl.remote_status().clock;
    assert_eq!((phone.mode, phone.main.as_str()), (c.mode, c.main.as_str()));

    // Stopped: the last position.
    ctl.stop_recording().unwrap();
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.mode, TransportMode::Stopped);
    assert_eq!(c.main, format_position(ctl.position(), RATE as u32));

    // Playing: the playhead.
    ctl.return_to_start();
    ctl.toggle_play().unwrap();
    assert_eq!(ctl.mode(), Mode::Playing);
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.mode, TransportMode::Playing);
    assert_eq!(c.main, "0:00:00.0");
    ctl.pause();
    assert_eq!(ctl.dropout_frames(), 0);
}

#[test]
fn song_set_and_next_with_a_setlist_ahead_and_behind() {
    let dir = TestDir::new("setlist");
    let mut ctl = controller(&dir.0);
    ctl.edit_setlist(|l| {
        l.paste("Opener\t0:01\nBallad\t5:00\nCloser");
    });
    let c = ctl.clock_status_at(nine_pm());
    assert!(c.setlist);
    assert_eq!(c.song, "");
    assert_eq!(c.song_time, "");
    assert_eq!(c.set, "", "pacing only while recording");
    assert_eq!(c.next, "Opener");

    ctl.record().unwrap();
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.next, "Opener (waits for Go)");
    let t0 = Instant::now();
    ctl.go_at(t0).unwrap();
    tick_until(&mut ctl, "Opener", |c| {
        c.current_song().is_some_and(|s| s.name == "Opener")
    });
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.song, "Opener");
    assert_eq!(c.song_time, "0:00 / 0:01");
    assert!(!c.song_over);
    assert_eq!(c.set, "on time");
    assert!(!c.behind);
    assert_eq!(c.next, "Ballad (waits for Go)");

    // Three seconds into a one-second song: amber.
    step(&mut ctl, (3 * RATE / B) as usize);
    let c = ctl.clock_status_at(nine_pm());
    assert!(c.song_time.starts_with("0:03 / 0:01"), "{}", c.song_time);
    assert!(c.song_over);

    // Ballad starts about 2 s late: behind.
    ctl.go_at(t0 + GO_GUARD + Duration::from_millis(1)).unwrap();
    tick_until(&mut ctl, "Ballad", |c| {
        c.current_song().is_some_and(|s| s.name == "Ballad")
    });
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.song, "Ballad");
    assert!(c.song_time.ends_with(" / 5:00"), "{}", c.song_time);
    assert!(!c.song_over);
    assert!(c.set.ends_with("behind"), "{}", c.set);
    assert!(c.behind);
    assert_eq!(c.next, "Closer (waits for Go)");

    // Closer starts almost five minutes early: ahead.
    ctl.go_at(t0 + GO_GUARD * 3).unwrap();
    tick_until(&mut ctl, "Closer", |c| {
        c.current_song().is_some_and(|s| s.name == "Closer")
    });
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.song, "Closer");
    assert!(c.set.ends_with("ahead"), "{}", c.set);
    assert!(!c.behind);
    assert_eq!(c.next, "", "the end of the setlist");
    assert_eq!(c.song_time.split(" / ").count(), 1, "no planned length");
    ctl.stop_recording().unwrap();
}

#[test]
fn warnings_for_pre_roll_without_a_signal_and_a_stopped_backup() {
    // Pre-roll on but no signal on any input.
    let dir = TestDir::new("waiting");
    let mut ctl = controller_with(&dir.0, Settings::default(), FakeSignal::Silence);
    step(&mut ctl, 200);
    assert!(ctl.pre_roll_waiting());
    assert_eq!(
        ctl.clock_status_at(nine_pm()).warning.as_deref(),
        Some("Pre-roll: waiting for a signal")
    );

    // The backup "folder" is a file: the backup stops at Record.
    let dir = TestDir::new("backup");
    let root = dir.0.join("not-a-folder");
    std::fs::write(&root, b"x").unwrap();
    let settings = Settings {
        backup: BackupSettings {
            enabled: true,
            folder: Some(root),
        },
        ..Settings::default()
    };
    let mut ctl = controller_with(&dir.0, settings, FakeSignal::Counter);
    ctl.record().unwrap();
    assert_eq!(ctl.backup_state(), BackupState::Stopped);
    let c = ctl.clock_status_at(nine_pm());
    assert_eq!(c.warning.as_deref(), Some("Backup stopped"));
    // The lines are switched off in the window only; the status keeps it.
    let mut b = ctl.big_clock();
    b.lines.warnings = false;
    ctl.set_big_clock(b);
    assert_eq!(
        ctl.clock_status().warning.as_deref(),
        Some("Backup stopped")
    );
    step(&mut ctl, 30);
    ctl.stop_recording().unwrap();
    assert_eq!(ctl.dropout_frames(), 0);
}

fn http(server: SocketAddr, path: &str, header: (&str, &str)) -> (u16, Vec<u8>) {
    let mut s = TcpStream::connect(server).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{}: {}\r\n\r\n",
        header.0, header.1
    );
    s.write_all(head.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let code = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap();
    (code, raw[split + 4..].to_vec())
}

#[test]
fn the_clock_page_opens_with_the_pin_or_the_share_code_and_changes_nothing() {
    let dir = TestDir::new("phone");
    let mut ctl = controller(&dir.0);
    ctl.set_remote_bind(IpAddr::V4(Ipv4Addr::LOCALHOST));
    ctl.edit_remote(|r| {
        *r = RemoteSettings {
            enabled: true,
            osc_port: 0,
            web_port: 0,
            pin: Some(PIN.into()),
            share: true,
            share_code: Some(CODE.into()),
            ..RemoteSettings::default()
        }
    })
    .unwrap();
    let ShareState::On { web, .. } = ctl.share_state() else {
        panic!("share is not on: {:?}", ctl.share_state());
    };
    ctl.record().unwrap();
    tick_until(&mut ctl, "the status", |c| {
        c.position() > 0 && c.remote_status().clock.mode == TransportMode::Recording
    });
    // Publish what the board shows now.
    std::thread::sleep(Duration::from_millis(120));
    ctl.tick(Instant::now());

    let markers = ctl.session().unwrap().markers.len();
    let takes = ctl.session().unwrap().takes.len();
    for header in [("X-OSMT-PIN", PIN), ("X-OSMT-SHARE", CODE)] {
        let (code, page) = http(web, "/clock", header);
        assert_eq!(code, 200);
        assert!(String::from_utf8(page).unwrap().contains("Clock"));
        let (code, body) = http(web, "/api/clock", header);
        assert_eq!(code, 200, "{header:?}");
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["mode"], "recording");
        assert!(v["main"].as_str().unwrap().starts_with("0:00:0"));
        assert!(v.get("show").is_none(), "only the clock");
    }
    // The share code opens no command and no status.
    let (code, _) = http(web, "/api/status", ("X-OSMT-SHARE", CODE));
    assert_eq!(code, 401);
    for _ in 0..5 {
        ctl.tick(Instant::now());
    }
    assert!(ctl.is_recording(), "nothing stopped the recording");
    assert_eq!(ctl.session().unwrap().markers.len(), markers);
    assert_eq!(ctl.session().unwrap().takes.len(), takes);
    step(&mut ctl, 10);
    ctl.stop_recording().unwrap();
    assert_eq!(ctl.dropout_frames(), 0);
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
fn the_window_opens_from_its_setting_and_remembers_its_lines() {
    let dir = TestDir::new("window");
    let ctl = controller(&dir.0);
    let mut app = OsmtApp::new(ctl);
    let ctx = egui::Context::default();
    frame(&ctx, &mut app);
    assert!(!app.big_clock_open());
    app.set_big_clock_open(true);
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    assert!(app.big_clock_open());
    assert!(app.ctl.settings().big_clock.open, "kept in the settings");
    let mut b = app.ctl.big_clock();
    b.lines.time_of_day = false;
    app.ctl.set_big_clock(b);
    frame(&ctx, &mut app);
    assert!(!app.ctl.settings().big_clock.lines.time_of_day);
    assert_eq!(app.ctl.mode(), Mode::Idle, "the clock changes nothing else");
    app.set_big_clock_open(false);
    frame(&ctx, &mut app);
    assert!(!app.ctl.settings().big_clock.open);
}
