// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 12 acceptance tests: the remote (FR-17) driving the app's
//! controller on the fake device, over real OSC (UDP) and HTTP on loopback.
//! Record, splice, markers, the refused unconfirmed stop, playback, status,
//! refused commands, start failures and the Remote window.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use osmt_app::controller::{Mode, RemoteState};
use osmt_app::settings::{RemoteSettings, Settings};
use osmt_app::{Controller, OsmtApp};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};
use rosc::{OscMessage, OscPacket, OscType};
use serde_json::{json, Value};

// Any allocation inside an audio callback aborts this test binary (debug
// builds; the crate compiles the checker out of release builds).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: u64 = 64; // frames per fake block
const PIN: &str = "2468";
const WAIT: Duration = Duration::from_secs(10);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-remote-{name}-{}-{}",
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

/// Remote settings for tests: on, any free ports, a known PIN.
fn remote_on() -> RemoteSettings {
    RemoteSettings {
        enabled: true,
        osc_port: 0,
        web_port: 0,
        pin: Some(PIN.into()),
        address: None,
        ..RemoteSettings::default()
    }
}

/// A controller with a 4-track armed show, a recording folder in `dir`
/// and, if `remote`, the remote listening on loopback.
fn controller(dir: &Path, remote: bool) -> Controller {
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(4).unwrap();
    ctl.edit_show(|s| s.rename_from_list("Kick\nSnare\nBass\nVocal"));
    ctl.arm_all();
    ctl.new_folder(&dir.join("rec")).unwrap();
    ctl.set_remote_bind(IpAddr::V4(Ipv4Addr::LOCALHOST));
    if remote {
        ctl.edit_remote(|r| *r = remote_on()).unwrap();
        assert!(matches!(ctl.remote_state(), RemoteState::On { .. }));
    }
    ctl
}

fn addrs(ctl: &Controller) -> (SocketAddr, SocketAddr) {
    match ctl.remote_state() {
        RemoteState::On { osc, web } => (osc, web),
        s => panic!("remote not on: {s:?}"),
    }
}

/// Ticks (and feeds the fake input if `step`) until `done` holds.
fn tick_until(
    ctl: &mut Controller,
    what: &str,
    step: bool,
    mut done: impl FnMut(&Controller) -> bool,
) {
    let deadline = Instant::now() + WAIT;
    loop {
        if step && ctl.is_recording() {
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

fn logged(ctl: &Controller, text: &str) -> bool {
    ctl.messages().iter().any(|m| m.text.contains(text))
}

// ------------------------------------------------------------------ OSC

struct Osc {
    sock: UdpSocket,
    server: SocketAddr,
}

impl Osc {
    fn new(server: SocketAddr) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        Osc { sock, server }
    }

    fn me(&self) -> SocketAddr {
        self.sock.local_addr().unwrap()
    }

    fn send(&self, addr: &str, args: Vec<OscType>) {
        let p = OscPacket::Message(OscMessage {
            addr: addr.into(),
            args,
        });
        self.sock
            .send_to(&rosc::encoder::encode(&p).unwrap(), self.server)
            .unwrap();
    }

    /// Every message of the next reply, bundles unpacked.
    fn reply(&self) -> Option<Vec<OscMessage>> {
        let mut buf = [0u8; 65_536];
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if let Ok(n) = self.sock.recv(&mut buf) {
                let (_, p) = rosc::decoder::decode_udp(&buf[..n]).unwrap();
                let mut out = Vec::new();
                osmt_remote::osc::flatten(p, &mut out);
                return Some(out);
            }
        }
        None
    }

    /// Asks for the status and returns the args at `addr`.
    fn status(&self, addr: &str) -> Vec<OscType> {
        // Drain stale replies first.
        let _ = self.sock.set_read_timeout(Some(Duration::from_millis(10)));
        let mut buf = [0u8; 65_536];
        while self.sock.recv(&mut buf).is_ok() {}
        let _ = self.sock.set_read_timeout(Some(Duration::from_millis(200)));
        self.send("/osmt/status", vec![]);
        let r = self.reply().expect("no status reply");
        r.into_iter()
            .find(|m| m.addr == addr)
            .unwrap_or_else(|| panic!("no {addr}"))
            .args
    }
}

// ------------------------------------------------------------------ web

struct Http {
    code: u16,
    body: Vec<u8>,
}

fn http(server: SocketAddr, method: &str, path: &str, body: &str) -> Http {
    let mut s = TcpStream::connect(server).unwrap();
    s.set_read_timeout(Some(WAIT)).unwrap();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\nX-OSMT-PIN: {PIN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).unwrap();
    s.write_all(body.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let code = String::from_utf8_lossy(&raw[..split])
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap();
    Http {
        code,
        body: raw[split + 4..].to_vec(),
    }
}

/// Posts a phone command; the server answers 204 once it is queued.
fn phone(web: SocketAddr, body: Value) {
    let a = http(web, "POST", "/api/command", &body.to_string());
    assert_eq!(a.code, 204, "{body}: {}", String::from_utf8_lossy(&a.body));
}

fn phone_status(web: SocketAddr) -> Value {
    let a = http(web, "GET", "/api/status", "");
    assert_eq!(a.code, 200);
    serde_json::from_slice(&a.body).unwrap()
}

// ---------------------------------------------------------------- tests

#[test]
fn remote_is_off_by_default_and_opens_no_port() {
    let dir = TestDir::new("off");
    let mut ctl = controller(&dir.0, false);
    assert_eq!(ctl.remote_state(), RemoteState::Off);
    assert!(!ctl.settings().remote.enabled);
    ctl.tick(Instant::now()); // nothing to run, nothing to publish
                              // Off again after being on: the ports are closed.
    ctl.edit_remote(|r| *r = remote_on()).unwrap();
    let (osc, web) = addrs(&ctl);
    ctl.set_remote_enabled(false);
    assert_eq!(ctl.remote_state(), RemoteState::Off);
    TcpListener::bind(web).expect("web port still in use");
    UdpSocket::bind(osc).expect("OSC port still in use");
}

#[test]
fn osc_records_splices_marks_and_stops_only_when_confirmed() {
    let dir = TestDir::new("osc");
    let mut ctl = controller(&dir.0, true);
    let (osc_addr, _) = addrs(&ctl);
    let osc = Osc::new(osc_addr);
    let from = format!("Remote (OSC {})", osc.me());

    // Splice before recording: refused, logged and shown on remotes.
    osc.send("/osmt/splice", vec![OscType::Int(1)]);
    tick_until(&mut ctl, "refused splice", false, |c| {
        logged(c, "Splice refused")
    });
    assert!(logged(
        &ctl,
        &format!("{from}: Splice refused: splice works while recording.")
    ));
    let note = ctl.remote_status().message.unwrap();
    assert_eq!(note.text, "Splice refused: splice works while recording.");
    assert_eq!(
        osc.status("/osmt/status/message"),
        [OscType::String(note.text.clone())]
    );

    // Record.
    osc.send("/osmt/record", vec![]);
    tick_until(&mut ctl, "recording", false, |c| {
        c.mode() == Mode::Recording
    });
    assert!(logged(&ctl, &format!("{from}: Record.")));
    ctl.step_input(20).unwrap();

    // A named marker at the exact frame.
    osc.send("/osmt/marker", vec![OscType::String("Chorus".into())]);
    // The command runs at 20 blocks; the writer reports the marker once
    // the input moves on.
    tick_until(&mut ctl, "marker command", false, |c| {
        logged(c, "Add marker \"Chorus\".")
    });
    tick_until(&mut ctl, "marker", true, |c| {
        c.session().is_some_and(|s| s.markers.len() == 1)
    });
    let s = ctl.session().unwrap();
    assert_eq!(s.markers[0].name, "Chorus");
    assert_eq!(s.marker_timeline_position(&s.markers[0]), Some(20 * B));

    // Splice: a new take, gapless.
    let at = ctl.position() / B;
    ctl.step_input(30 - at as usize).unwrap();
    osc.send("/osmt/splice", vec![]);
    tick_until(&mut ctl, "take 2", false, |c| {
        c.session().is_some_and(|s| s.takes.len() == 2)
    });
    assert_eq!(ctl.session().unwrap().takes[1].start_sample, 30 * B);
    assert!(logged(&ctl, &format!("{from}: Splice.")));

    // Transport commands are refused while recording, like the greyed
    // buttons.
    osc.send("/osmt/play", vec![]);
    tick_until(&mut ctl, "refused play", false, |c| {
        logged(c, "Play refused: not while recording.")
    });
    assert_eq!(ctl.mode(), Mode::Recording);

    // Status while recording.
    assert_eq!(
        osc.status("/osmt/status/mode"),
        [OscType::String("recording".into())]
    );
    assert_eq!(osc.status("/osmt/status/take"), [OscType::Int(2)]);

    // An unconfirmed stop is answered and ignored; a release (0) is silent.
    osc.send("/osmt/record/stop", vec![]);
    let reply = osc.reply().expect("no reply to an unconfirmed stop");
    assert_eq!(reply[0].addr, "/osmt/status/message");
    osc.send("/osmt/record/stop", vec![OscType::Int(0)]);
    ctl.step_input(10).unwrap();
    for _ in 0..20 {
        ctl.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(ctl.mode(), Mode::Recording, "an unconfirmed stop stopped");

    // The confirmed stop.
    osc.send("/osmt/record/stop", vec![OscType::Int(1)]);
    tick_until(&mut ctl, "stopped", false, |c| c.mode() == Mode::Idle);
    assert!(logged(&ctl, &format!("{from}: Stop recording.")));
    assert_eq!(ctl.dropout_frames(), 0);
    let s = ctl.session().unwrap().clone();
    assert_eq!(s.takes.len(), 2);
    assert_eq!(s.takes[1].length_samples, 10 * B);
    let audio = dir.0.join("rec/Audio");
    for f in ["T001/Kick_001.wav", "T002/Vocal_002.wav"] {
        assert!(audio.join(f).is_file(), "{f}");
    }
    // The marker is in session.json and in take 1's WAV cue list.
    let json = std::fs::read_to_string(dir.0.join("rec/session.json")).unwrap();
    assert!(json.contains("\"Chorus\""));
    let wav = std::fs::read(audio.join("T001/Kick_001.wav")).unwrap();
    assert!(wav.windows(6).any(|w| w == b"Chorus"), "no cue label");
    let r = hound::WavReader::open(audio.join("T001/Kick_001.wav")).unwrap();
    assert_eq!(u64::from(r.duration()), 30 * B);
}

/// Records two takes with markers through the controller, then stops.
fn recorded(dir: &Path) -> Controller {
    let mut ctl = controller(dir, false);
    ctl.record().unwrap();
    ctl.step_input(20).unwrap();
    ctl.add_marker_named(Some("Verse")).unwrap();
    ctl.step_input(20).unwrap();
    ctl.add_marker_named(Some("  Chorus  ")).unwrap();
    ctl.step_input(20).unwrap();
    ctl.stop_recording().unwrap();
    assert_eq!(ctl.session().unwrap().markers.len(), 2);
    ctl
}

#[test]
fn the_phone_drives_playback_and_reads_the_status() {
    let dir = TestDir::new("phone");
    let mut ctl = recorded(&dir.0);
    ctl.edit_remote(|r| *r = remote_on()).unwrap();
    let (_, web) = addrs(&ctl);
    let rate = f64::from(ctl.timeline_rate());
    ctl.tick(Instant::now());

    let s = phone_status(web);
    assert_eq!(s["mode"], "stopped");
    assert_eq!(s["show"], ctl.show().name.as_str());
    assert_eq!(s["take"], 1);
    assert_eq!(s["message"], Value::Null);
    assert_eq!(
        s["markers"],
        json!([
            {"id": 1, "name": "Verse", "time": (20 * B) as f64 / rate, "bpm": null, "time_sig": null},
            {"id": 2, "name": "Chorus", "time": (40 * B) as f64 / rate, "bpm": null, "time_sig": null},
        ])
    );

    // Next marker twice, back to the start.
    phone(web, json!({"command": "next_marker"}));
    tick_until(&mut ctl, "first marker", false, |c| c.position() == 20 * B);
    phone(web, json!({"command": "next_marker"}));
    tick_until(&mut ctl, "second marker", false, |c| c.position() == 40 * B);
    // Status follows (it is published at least every 100 ms).
    let deadline = Instant::now() + WAIT;
    while phone_status(web)["position"] != json!((40 * B) as f64 / rate) {
        assert!(
            Instant::now() < deadline,
            "status never showed the playhead"
        );
        ctl.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    phone(web, json!({"command": "start"}));
    tick_until(&mut ctl, "start", false, |c| c.position() == 0);
    phone(web, json!({"command": "prev_marker"}));
    phone(web, json!({"command": "next_marker"}));
    tick_until(&mut ctl, "prev then next", false, |c| {
        c.position() == 20 * B
    });

    // Loop on and off.
    phone(web, json!({"command": "loop"}));
    tick_until(&mut ctl, "loop on", false, |c| c.loop_range().is_some());
    phone(web, json!({"command": "loop"}));
    tick_until(&mut ctl, "loop off", false, |c| c.loop_range().is_none());

    // Play and pause.
    phone(web, json!({"command": "toggle"}));
    tick_until(&mut ctl, "playing", false, |c| c.mode() == Mode::Playing);
    let deadline = Instant::now() + WAIT;
    while phone_status(web)["mode"] != "playing" {
        assert!(Instant::now() < deadline, "status never said playing");
        ctl.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    phone(web, json!({"command": "pause"}));
    tick_until(&mut ctl, "paused", false, |c| c.mode() == Mode::Idle);

    // A named marker after recording goes into session.json.
    ctl.seek(50 * B);
    phone(web, json!({"command": "marker", "name": "Encore"}));
    tick_until(&mut ctl, "third marker", false, |c| {
        c.session().is_some_and(|s| s.markers.len() == 3)
    });
    let json = std::fs::read_to_string(dir.0.join("rec/session.json")).unwrap();
    assert!(json.contains("\"Encore\""));
    assert!(logged(&ctl, "): Add marker \"Encore\"."));

    // A confirmed stop when not recording: refused, and the phone sees why.
    phone(web, json!({"command": "stop_recording", "confirm": true}));
    tick_until(&mut ctl, "refused stop", false, |c| {
        logged(c, "Stop recording refused: not recording.")
    });
    let deadline = Instant::now() + WAIT;
    loop {
        let s = phone_status(web);
        if s["message"]["text"] == "Stop recording refused: not recording." {
            assert!(s["message"]["id"].as_u64().unwrap() > 0);
            break;
        }
        assert!(Instant::now() < deadline, "the phone never saw the note");
        ctl.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(20));
    }
    // Phone actions are logged with the phone's address.
    assert!(logged(&ctl, "Remote (phone 127.0.0.1): Next marker."));
}

#[test]
fn phone_records_and_stops_with_the_hold() {
    let dir = TestDir::new("phone-rec");
    let mut ctl = controller(&dir.0, true);
    let (_, web) = addrs(&ctl);
    phone(web, json!({"command": "record"}));
    tick_until(&mut ctl, "recording", false, |c| c.is_recording());
    ctl.step_input(10).unwrap();
    phone(web, json!({"command": "splice"}));
    tick_until(&mut ctl, "take 2", true, |c| {
        c.session().is_some_and(|s| s.takes.len() == 2)
    });
    // Without the hold's confirmation the server refuses the stop.
    let a = http(
        web,
        "POST",
        "/api/command",
        r#"{"command": "stop_recording"}"#,
    );
    assert_eq!(a.code, 400);
    ctl.tick(Instant::now());
    assert!(ctl.is_recording());
    phone(web, json!({"command": "stop_recording", "confirm": true}));
    tick_until(&mut ctl, "stopped", false, |c| !c.is_recording());
    assert_eq!(ctl.session().unwrap().takes.len(), 2);
}

/// FR-45: the phone's Preflight button runs it; the status shows it
/// running, then its result, with the remote's ports among the checks.
#[test]
fn the_phone_runs_preflight() {
    let dir = TestDir::new("phone-preflight");
    let mut ctl = controller(&dir.0, true);
    ctl.set_preflight_test_timing(Duration::from_millis(200), 0.1);
    let (_, web) = addrs(&ctl);
    phone(web, json!({"command": "preflight"}));
    tick_until(&mut ctl, "preflight starts", false, |c| {
        c.preflight_progress().is_some()
    });
    // Status follows (it is published at least every 100 ms).
    let deadline = Instant::now() + WAIT;
    while phone_status(web)["preflight"]["state"] != "running" {
        assert!(Instant::now() < deadline, "status never showed running");
        ctl.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    tick_until(&mut ctl, "preflight result", false, |c| {
        c.preflight_result().is_some()
    });
    let (r, _) = ctl.preflight_result().cloned().unwrap();
    let ports = r
        .checks
        .iter()
        .find(|c| c.kind == osmt_core::CheckKind::Ports)
        .unwrap();
    assert_eq!(ports.status, osmt_core::CheckStatus::Passed, "{ports:?}");
    let deadline = Instant::now() + WAIT;
    loop {
        ctl.tick(Instant::now());
        let st = phone_status(web);
        let state = st["preflight"]["state"].as_str().unwrap_or("").to_owned();
        if state != "running" && state != "none" {
            assert_eq!(st["preflight"]["summary"], json!(r.summary()));
            break;
        }
        assert!(Instant::now() < deadline, "status never showed the result");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(logged(&ctl, "Remote (phone 127.0.0.1): Preflight."));
}

#[test]
fn record_with_nothing_armed_is_refused_and_shown() {
    let dir = TestDir::new("unarmed");
    let mut ctl = controller(&dir.0, true);
    ctl.disarm_all();
    let (osc_addr, _) = addrs(&ctl);
    let osc = Osc::new(osc_addr);
    osc.send("/osmt/record", vec![OscType::Int(1)]);
    tick_until(&mut ctl, "refusal", false, |c| logged(c, "Record refused"));
    assert!(!ctl.is_recording());
    assert_eq!(
        osc.status("/osmt/status/message"),
        [OscType::String(
            "Record refused: arm at least one available track.".into()
        )]
    );
}

#[test]
fn a_port_in_use_is_an_error_not_a_crash() {
    let dir = TestDir::new("busy");
    let mut ctl = controller(&dir.0, false);
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    ctl.edit_remote(|r| {
        *r = RemoteSettings {
            web_port: port,
            ..remote_on()
        }
    })
    .unwrap();
    let RemoteState::Failed(e) = ctl.remote_state() else {
        panic!("started on a busy port");
    };
    assert!(e.starts_with("Remote could not start"), "{e}");
    assert!(logged(&ctl, "Remote could not start"));
    // Still switched on in the settings, so it is tried again later.
    assert!(ctl.settings().remote.enabled);
    ctl.tick(Instant::now());
    // Another port works.
    ctl.edit_remote(|r| r.web_port = 0).unwrap();
    assert!(matches!(ctl.remote_state(), RemoteState::On { .. }));
    // A bad PIN is refused before anything changes.
    assert!(ctl.edit_remote(|r| r.pin = Some("12a4".into())).is_err());
    assert_eq!(ctl.settings().remote.pin.as_deref(), Some(PIN));
}

#[test]
fn switching_on_without_a_pin_makes_one() {
    let dir = TestDir::new("pin");
    let mut ctl = controller(&dir.0, false);
    ctl.edit_remote(|r| {
        r.osc_port = 0;
        r.web_port = 0;
    })
    .unwrap();
    assert_eq!(ctl.settings().remote.pin, None);
    ctl.set_remote_enabled(true);
    let pin = ctl.settings().remote.pin.clone().unwrap();
    assert!(osmt_remote::valid_pin(&pin), "{pin}");
    // Switching off and on keeps it.
    ctl.set_remote_enabled(false);
    ctl.set_remote_enabled(true);
    assert_eq!(ctl.settings().remote.pin.as_deref(), Some(pin.as_str()));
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
fn the_remote_window_draws_on_off_and_failed() {
    let dir = TestDir::new("window");
    let ctl = controller(&dir.0, true);
    let mut app = OsmtApp::new(ctl);
    app.remote.open = true;
    let ctx = egui::Context::default();
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    app.ctl.set_remote_enabled(false);
    frame(&ctx, &mut app);
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    app.ctl
        .edit_remote(|r| {
            *r = RemoteSettings {
                web_port: port,
                ..remote_on()
            }
        })
        .unwrap();
    assert!(matches!(app.ctl.remote_state(), RemoteState::Failed(_)));
    frame(&ctx, &mut app);
    assert!(app.remote.open);
}

// ------------------------------------------------- auto-markers (FR-27, M14)

#[test]
fn remotes_switch_auto_markers_and_remote_markers_say_so() {
    use osmt_core::{AutoState, MarkerSource};
    let dir = TestDir::new("automark");
    let mut ctl = controller(&dir.0, true);
    let (osc_addr, web) = addrs(&ctl);
    let osc = Osc::new(osc_addr);
    assert!(!ctl.auto_markers_on());
    assert_eq!(osc.status("/osmt/status/automark"), [OscType::Int(0)]);

    // On over OSC: a show setting (unsaved change), shown on remotes.
    osc.send("/osmt/automark/on", vec![]);
    tick_until(&mut ctl, "auto-markers on", false, |c| c.auto_markers_on());
    assert!(logged(&ctl, "Auto-markers on."));
    assert!(ctl.show_dirty());
    tick_until(&mut ctl, "status", false, |_| true);
    assert_eq!(osc.status("/osmt/status/automark"), [OscType::Int(1)]);
    assert_eq!(phone_status(web)["auto_markers"], json!(true));

    // Recording: the detector runs (the counter signal is never silent).
    osc.send("/osmt/record", vec![]);
    tick_until(&mut ctl, "recording", true, |c| {
        c.auto_marker_state() == Some(AutoState::WaitingForSilence)
    });
    // A remote marker is saved as such and starts a song for the detector.
    osc.send("/osmt/marker", vec![OscType::String("Opener".into())]);
    tick_until(&mut ctl, "marker", true, |c| {
        c.session().is_some_and(|s| s.markers.len() == 1)
    });
    let m = ctl.session().unwrap().markers[0].clone();
    assert_eq!(
        (m.name.as_str(), m.source),
        ("Opener", MarkerSource::Remote)
    );
    tick_until(&mut ctl, "in song", true, |c| {
        c.auto_marker_state() == Some(AutoState::InSong)
    });

    // Off from the phone, live.
    phone(web, json!({"command": "automark_off"}));
    tick_until(&mut ctl, "auto-markers off", true, |c| {
        !c.auto_markers_on() && c.auto_marker_state().is_none()
    });
    assert!(logged(&ctl, "Auto-markers off."));

    osc.send("/osmt/record/stop", vec![OscType::Int(1)]);
    tick_until(&mut ctl, "stopped", false, |c| c.mode() == Mode::Idle);
    let json = std::fs::read_to_string(dir.0.join("rec/session.json")).unwrap();
    assert!(json.contains("\"source\": \"remote\""), "{json}");
    assert!(json.contains("\"version\": 2"));
}

#[test]
fn the_auto_markers_window_and_toggle_draw() {
    let dir = TestDir::new("automark-window");
    let mut ctl = controller(&dir.0, false);
    ctl.set_auto_markers_on(true);
    let mut app = OsmtApp::new(ctl);
    app.auto_markers_open = true;
    let ctx = egui::Context::default();
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    assert!(app.auto_markers_open);
    app.ctl.set_auto_markers_on(false);
    frame(&ctx, &mut app);
}

// ---------------------------------------------------------------- share

const CODE: &str = "K7M2QX";

/// A GET with the share code in the header (list) or the query (download).
fn share_get(web: SocketAddr, path: &str) -> Http {
    let mut s = TcpStream::connect(web).unwrap();
    s.set_read_timeout(Some(WAIT)).unwrap();
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\nX-OSMT-SHARE: {CODE}\r\n\r\n"
    );
    s.write_all(head.as_bytes()).unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let code = String::from_utf8_lossy(&raw[..split])
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap();
    Http {
        code,
        body: raw[split + 4..].to_vec(),
    }
}

fn share_web(ctl: &Controller) -> SocketAddr {
    match ctl.share_state() {
        osmt_app::controller::ShareState::On { web, .. } => web,
        s => panic!("share not on: {s:?}"),
    }
}

#[test]
fn share_serves_bounces_and_reports_without_the_remote_and_never_while_recording() {
    let dir = TestDir::new("share");
    let mut ctl = controller(&dir.0, false);
    ctl.record().unwrap();
    ctl.step_input(30).unwrap();
    ctl.stop_recording().unwrap();
    assert!(ctl.wait_report(WAIT));
    let mut c = ctl.bounce_choices();
    c.format = osmt_core::BounceFormat::Wav;
    c.normalize = false;
    ctl.set_bounce_choices(c);
    ctl.start_bounce(osmt_core::BounceRange::Whole).unwrap();
    assert!(ctl.wait_bounce(WAIT));
    let bounced = ctl.take_finished_bounce().unwrap();
    // An unfinished file in the bounce folder is never listed.
    std::fs::write(bounced.dir.join("02 Next.mp3.part"), b"x").unwrap();

    // FR-43: Share on with the remote's commands off.
    ctl.edit_remote(|r| {
        r.share = true;
        r.share_code = Some(CODE.to_lowercase());
        r.web_port = 0;
    })
    .unwrap();
    assert_eq!(ctl.settings().remote.share_code.as_deref(), Some(CODE));
    assert_eq!(ctl.remote_state(), RemoteState::Off);
    let web = share_web(&ctl);
    assert!(ctl
        .messages()
        .iter()
        .any(|m| m.text.starts_with("Share on")));
    // The PIN API is closed: Share opens no command.
    assert_eq!(
        http(
            web,
            "POST",
            "/api/command",
            &json!({"command": "record"}).to_string()
        )
        .code,
        404
    );

    let list: Value = serde_json::from_slice(&share_get(web, "/api/files").body).unwrap();
    assert_eq!(list["recording"], false);
    let groups = list["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{list}");
    assert_eq!(groups[0]["kind"], "bounce");
    let files = groups[0]["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "no .part: {list}");
    let name = bounced.files[0]
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(files[0]["name"], name.as_str());
    let len = files[0]["length_s"].as_f64().unwrap();
    assert!((len - 30.0 * B as f64 / 48_000.0).abs() < 1e-3, "{len}");
    assert_eq!(groups[1]["kind"], "report");
    let url = format!("{}?code={CODE}", files[0]["url"].as_str().unwrap());
    let a = share_get(web, &url);
    assert_eq!(a.code, 200);
    assert_eq!(a.body, std::fs::read(&bounced.files[0].path).unwrap());
    tick_until(&mut ctl, "download logged", false, |c| {
        c.messages()
            .iter()
            .any(|m| m.text == format!("Share: {name} downloaded by 127.0.0.1."))
    });

    // NFR-13: nothing while recording; back after the stop.
    ctl.record().unwrap();
    ctl.tick(Instant::now());
    let list: Value = serde_json::from_slice(&share_get(web, "/api/files").body).unwrap();
    assert_eq!(list["recording"], true);
    assert_eq!(share_get(web, &url).code, 409);
    ctl.step_input(5).unwrap();
    ctl.stop_recording().unwrap();
    ctl.tick(Instant::now());
    assert!(ctl.wait_report(WAIT));
    // The new report changed the list: the old link is refused, the new
    // list serves the file.
    let list: Value = serde_json::from_slice(&share_get(web, "/api/files").body).unwrap();
    assert_eq!(list["recording"], false);
    let url2 = format!(
        "{}?code={CODE}",
        list["groups"][0]["files"][0]["url"].as_str().unwrap()
    );
    assert_eq!(share_get(web, &url2).code, 200);
    assert_eq!(
        list["groups"][1]["files"].as_array().unwrap().len(),
        2,
        "two reports"
    );

    // A new code; the old one is refused.
    ctl.new_share_code().unwrap();
    let web = share_web(&ctl);
    assert_eq!(share_get(web, "/api/files").code, 401);

    // The Remote window with Share and the bounce window with its QR code.
    let mut app = OsmtApp::new(ctl);
    app.remote.fixed_addresses = Some(vec![Ipv4Addr::new(192, 168, 1, 20)]);
    app.remote.open = true;
    let ctx = egui::Context::default();
    frame(&ctx, &mut app);
    app.ctl.start_bounce(osmt_core::BounceRange::Whole).unwrap();
    assert!(app.ctl.wait_bounce(WAIT));
    frame(&ctx, &mut app);
    frame(&ctx, &mut app);
    app.ctl.set_share_enabled(false);
    assert_eq!(app.ctl.share_state(), osmt_app::controller::ShareState::Off);
    TcpListener::bind(web).expect("web port still in use");
    frame(&ctx, &mut app);
}
