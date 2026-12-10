// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 17 acceptance tests on the fake device: the setlist names Go
//! markers in order, a second Go within 2 s is ignored, Go is refused when
//! not recording or at the end of the setlist, remotes choose the next song,
//! press Go and tap (the phone sends only the BPM), the status shows the
//! setlist, and the setlist window and bar draw (FR-29, FR-30, FR-31).

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use osmt_app::controller::{GoResult, Mode, RemoteState, GO_GUARD};
use osmt_app::settings::{RemoteSettings, Settings};
use osmt_app::{Controller, OsmtApp};
use osmt_core::{MarkerKind, MarkerSource, Setlist};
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
            "osmt-setlist-{name}-{}-{}",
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

/// A controller with a 4-track armed show, the setlist Opener (4:05,
/// 128 BPM), Ballad, Closer, a recording folder in `dir` and, if
/// `remote`, the remote listening on loopback.
fn controller(dir: &Path, remote: bool) -> Controller {
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(4).unwrap();
    ctl.arm_all();
    ctl.edit_setlist(|l| {
        l.paste("Opener\t4:05\t128\nBallad\nCloser");
    });
    ctl.new_folder(&dir.join("rec")).unwrap();
    if remote {
        ctl.set_remote_bind(IpAddr::V4(Ipv4Addr::LOCALHOST));
        ctl.edit_remote(|r| {
            *r = RemoteSettings {
                enabled: true,
                osc_port: 0,
                web_port: 0,
                pin: Some(PIN.into()),
                address: None,
                ..RemoteSettings::default()
            }
        })
        .unwrap();
    }
    ctl
}

fn setlist(ctl: &Controller) -> &Setlist {
    ctl.setlist().unwrap()
}

fn song_id(ctl: &Controller, name: &str) -> u32 {
    setlist(ctl)
        .songs
        .iter()
        .find(|s| s.name == name)
        .unwrap()
        .id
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

fn marker_count(ctl: &Controller) -> usize {
    ctl.session().map_or(0, |s| s.markers.len())
}

fn logged(ctl: &Controller, text: &str) -> bool {
    ctl.messages().iter().any(|m| m.text.contains(text))
}

fn osc_send(server: SocketAddr, addr: &str, args: Vec<OscType>) {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let p = OscPacket::Message(OscMessage {
        addr: addr.into(),
        args,
    });
    sock.send_to(&rosc::encoder::encode(&p).unwrap(), server)
        .unwrap();
}

fn http(server: SocketAddr, method: &str, path: &str, body: &str) -> (u16, Vec<u8>) {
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
    (code, raw[split + 4..].to_vec())
}

fn phone(web: SocketAddr, body: Value) {
    let (code, b) = http(web, "POST", "/api/command", &body.to_string());
    assert_eq!(code, 204, "{body}: {}", String::from_utf8_lossy(&b));
}

fn phone_setlist(web: SocketAddr) -> Value {
    let (code, b) = http(web, "GET", "/api/status", "");
    assert_eq!(code, 200);
    serde_json::from_slice::<Value>(&b).unwrap()["setlist"].clone()
}

/// The phone's setlist status once `done` holds (the board is republished
/// a few times a second).
fn phone_setlist_when(
    ctl: &mut Controller,
    web: SocketAddr,
    mut done: impl FnMut(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        if ctl.is_recording() {
            ctl.step_input(1).unwrap();
        }
        ctl.tick(Instant::now());
        let sl = phone_setlist(web);
        if done(&sl) {
            return sl;
        }
        assert!(Instant::now() < deadline, "status: {sl}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn go_names_songs_in_order_and_a_double_press_is_ignored() {
    let dir = TestDir::new("go");
    let mut ctl = controller(&dir.0, false);
    assert_eq!(ctl.next_song().unwrap().name, "Opener");
    assert!(ctl.go().is_err(), "Go needs a recording");
    assert!(!ctl.waiting_for_go());

    ctl.record().unwrap();
    assert_eq!(ctl.next_song().unwrap().name, "Opener");
    assert!(ctl.waiting_for_go(), "auto-markers off: songs wait for Go");
    let t0 = Instant::now();
    assert_eq!(ctl.go_at(t0).unwrap(), GoResult::Started("Opener".into()));
    // A double press: ignored, no second marker.
    assert_eq!(ctl.go_at(t0 + GO_GUARD / 2).unwrap(), GoResult::Ignored);
    tick_until(&mut ctl, "Opener", |c| marker_count(c) == 1);
    assert_eq!(ctl.current_song().unwrap().name, "Opener");
    assert_eq!(ctl.next_song().unwrap().name, "Ballad");
    let pace = ctl.pacing().unwrap();
    assert_eq!(pace.current, Some(song_id(&ctl, "Opener")));
    assert_eq!(pace.target_s, Some(245));
    assert_eq!(pace.ahead_s, Some(0.0), "the first song sets the plan");

    assert_eq!(
        ctl.go_at(t0 + GO_GUARD + Duration::from_millis(1)).unwrap(),
        GoResult::Started("Ballad".into())
    );
    // Picking a song out of order; the pick ends when it starts.
    let closer = song_id(&ctl, "Closer");
    ctl.pick_next_song(Some(closer)).unwrap();
    assert_eq!(ctl.next_song().unwrap().name, "Closer");
    assert_eq!(
        ctl.go_at(t0 + GO_GUARD * 3).unwrap(),
        GoResult::Started("Closer".into())
    );
    tick_until(&mut ctl, "three songs", |c| {
        marker_count(c) == 3 && c.next_song().is_none()
    });
    assert!(ctl.picked_song().is_none());
    // The end of the setlist: refused.
    let e = ctl.go_at(t0 + GO_GUARD * 5).unwrap_err();
    assert!(e.to_string().contains("used up"), "{e}");
    assert!(!ctl.waiting_for_go());
    ctl.stop_recording().unwrap();

    let s = ctl.session().unwrap();
    let got: Vec<_> = s
        .markers
        .iter()
        .map(|m| (m.name.as_str(), m.source, m.kind, m.song))
        .collect();
    let start = Some(MarkerKind::SongStart);
    let go = MarkerSource::Go;
    assert_eq!(
        got,
        [
            ("Opener", go, start, Some(song_id(&ctl, "Opener"))),
            ("Ballad", go, start, Some(song_id(&ctl, "Ballad"))),
            ("Closer", go, start, Some(closer)),
        ]
    );
    let json = std::fs::read_to_string(dir.0.join("rec/session.json")).unwrap();
    assert!(json.contains("\"source\": \"go\""), "{json}");
    assert!(json.contains("\"kind\": \"song_start\""), "{json}");
}

#[test]
fn a_pick_before_recording_carries_over_and_tapped_bpm_is_saved() {
    let dir = TestDir::new("pick");
    let mut ctl = controller(&dir.0, false);
    let ballad = song_id(&ctl, "Ballad");
    ctl.pick_next_song(Some(ballad)).unwrap();
    assert_eq!(ctl.next_song().unwrap().name, "Ballad");
    ctl.record().unwrap();
    assert_eq!(ctl.next_song().unwrap().name, "Ballad");
    // The writer confirms the pick.
    tick_until(&mut ctl, "writer's next", |c| {
        c.next_song().is_some_and(|s| s.name == "Ballad")
    });
    ctl.go().unwrap();
    tick_until(&mut ctl, "Ballad", |c| marker_count(c) == 1);
    assert_eq!(ctl.session().unwrap().markers[0].name, "Ballad");
    assert_eq!(ctl.next_song().unwrap().name, "Closer");

    // Tap tempo: 4 taps 0.5 s apart = 120 BPM; saved to the current song.
    let t = Instant::now();
    for i in 0..3 {
        assert_eq!(ctl.tap_at(t + Duration::from_millis(500 * i)), None);
    }
    let bpm = ctl.tap_at(t + Duration::from_millis(1500)).unwrap();
    assert!((bpm - 120.0).abs() < 1e-9);
    assert_eq!(ctl.tap_song().unwrap().name, "Ballad");
    ctl.save_tapped_bpm().unwrap();
    assert_eq!(setlist(&ctl).song(ballad).unwrap().bpm, Some(120.0));
    // A pause over 2 s starts over.
    assert_eq!(ctl.tap_at(t + Duration::from_millis(4000)), None);
    assert_eq!(ctl.tap_count(), 1);
    // The phone's BPM is checked against the range.
    assert!(ctl.set_tapped_bpm(1000.0).is_err());
    ctl.set_tapped_bpm(126.54).unwrap();
    ctl.save_tapped_bpm().unwrap();
    assert_eq!(
        setlist(&ctl).song(ballad).unwrap().bpm,
        Some(127.0),
        "whole BPM"
    );
    ctl.stop_recording().unwrap();
}

#[test]
fn remotes_pick_the_next_song_press_go_and_tap() {
    let dir = TestDir::new("remote");
    let mut ctl = controller(&dir.0, true);
    let (osc, web) = match ctl.remote_state() {
        RemoteState::On { osc, web } => (osc, web),
        s => panic!("remote not on: {s:?}"),
    };
    // Go refused while not recording, and shown on the remotes.
    osc_send(osc, "/osmt/go", vec![]);
    tick_until(&mut ctl, "refusal", |c| logged(c, "Go refused"));
    assert_eq!(marker_count(&ctl), 0);

    phone(web, json!({"command": "record"}));
    tick_until(&mut ctl, "recording", |c| c.mode() == Mode::Recording);
    let sl = phone_setlist_when(&mut ctl, web, |s| s["waiting_for_go"] == json!(true));
    assert_eq!(sl["songs"], json!(["Opener", "Ballad", "Closer"]));
    assert_eq!(sl["next"], json!("Opener"));
    assert_eq!(sl["next_number"], json!(1));

    // The phone picks song 3; OSC presses Go: Closer.
    phone(web, json!({"command": "next_song", "song": 3}));
    tick_until(&mut ctl, "pick", |c| {
        c.next_song().is_some_and(|s| s.name == "Closer")
    });
    phone_setlist_when(&mut ctl, web, |s| s["next_picked"] == json!(true));
    osc_send(osc, "/osmt/go", vec![]);
    tick_until(&mut ctl, "Closer", |c| marker_count(c) == 1);
    // A second Go from the phone at once: ignored.
    phone(web, json!({"command": "go"}));
    tick_until(&mut ctl, "ignored", |c| logged(c, "Go ignored"));
    // OSC picks song 1 back; after the guard the phone's Go starts it.
    osc_send(osc, "/osmt/song/next", vec![OscType::Int(1)]);
    tick_until(&mut ctl, "pick 1", |c| {
        c.next_song().is_some_and(|s| s.name == "Opener")
    });
    std::thread::sleep(GO_GUARD + Duration::from_millis(100));
    phone(web, json!({"command": "go"}));
    tick_until(&mut ctl, "Opener", |c| marker_count(c) == 2);
    let sl = phone_setlist_when(&mut ctl, web, |s| {
        s["current"] == json!("Opener") && s["next"] == json!("Ballad")
    });
    assert_eq!(sl["current"], json!("Opener"));
    assert_eq!(sl["next"], json!("Ballad"));
    assert_eq!(sl["song_target"], json!(245.0));
    assert_eq!(sl["bpm"], json!(128.0));
    assert!(sl["song_time"].as_f64().unwrap() >= 0.0);
    assert!(!sl["pacing"].as_str().unwrap().is_empty());

    // The phone sends a tapped BPM; OSC taps are timed on arrival.
    phone(web, json!({"command": "tap", "bpm": 126.5}));
    tick_until(&mut ctl, "tapped", |c| c.tapped_bpm() == Some(126.5));
    phone_setlist_when(&mut ctl, web, |s| s["tapped_bpm"] == json!(126.5));
    for _ in 0..4 {
        osc_send(osc, "/osmt/tap", vec![]);
        tick_until(&mut ctl, "tap", |_| true);
        std::thread::sleep(Duration::from_millis(250));
    }
    tick_until(&mut ctl, "osc taps", |c| {
        c.tapped_bpm().is_some_and(|b| b != 126.5)
    });
    assert!(!logged(&ctl, "): Tap"), "taps are not logged one by one");

    phone(web, json!({"command": "stop_recording", "confirm": true}));
    tick_until(&mut ctl, "stopped", |c| c.mode() == Mode::Idle);
    let names: Vec<_> = ctl
        .session()
        .unwrap()
        .markers
        .iter()
        .map(|m| (m.name.clone(), m.source))
        .collect();
    assert_eq!(
        names,
        [
            ("Closer".to_owned(), MarkerSource::Go),
            ("Opener".to_owned(), MarkerSource::Go),
        ]
    );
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
fn the_setlist_window_and_bar_draw() {
    let dir = TestDir::new("window");
    let ctl = controller(&dir.0, false);
    let mut app = OsmtApp::new(ctl);
    app.setlist.open = true;
    let ctx = egui::Context::default();
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    app.ctl.record().unwrap();
    app.ctl.go().unwrap();
    app.ctl.set_tapped_bpm(124.0).unwrap();
    for _ in 0..3 {
        app.ctl.step_input(4).unwrap();
        frame(&ctx, &mut app);
    }
    app.ctl.stop_recording().unwrap();
    // Without a setlist.
    app.ctl.clear_setlist();
    frame(&ctx, &mut app);
    assert!(app.setlist.open);
}

fn marker<'a>(ctl: &'a Controller, name: &str) -> Option<&'a osmt_core::Marker> {
    ctl.session()?.markers.iter().find(|m| m.name == name)
}

#[test]
fn section_tempos_come_from_songs_and_taps_and_tapping_never_adds_markers() {
    // FR-30 section tempo, FR-10 marker edits while recording.
    let dir = TestDir::new("section");
    let mut ctl = controller(&dir.0, false);
    ctl.record().unwrap();
    let e = ctl.set_section_bpm(120.0).unwrap_err();
    assert!(e.to_string().contains("Add a marker first"), "{e}");

    // A song start copies its song's tempo.
    ctl.go().unwrap();
    tick_until(&mut ctl, "Opener", |c| marker_count(c) == 1);
    let opener = marker(&ctl, "Opener").unwrap();
    assert_eq!(opener.tempo(), osmt_core::MarkerTempo::new(128.0, [4, 4]));
    let opener = opener.id;
    ctl.add_marker_named(Some("Bridge")).unwrap();
    tick_until(&mut ctl, "Bridge", |c| marker(c, "Bridge").is_some());
    assert_eq!(ctl.section_marker().unwrap().name, "Bridge");

    // A tap run (120 BPM) fills the empty section when it ends, not before.
    let t = Instant::now();
    for i in 0..4 {
        ctl.tap_at(t + Duration::from_millis(500 * i));
    }
    assert!(ctl.tap_running(t + Duration::from_millis(1600)));
    ctl.tick(t + Duration::from_millis(1600));
    assert_eq!(marker(&ctl, "Bridge").unwrap().bpm, None, "still tapping");
    ctl.tick(t + Duration::from_millis(3600));
    tick_until(&mut ctl, "section filled", |c| {
        marker(c, "Bridge").is_some_and(|m| m.bpm == Some(120.0))
    });
    assert!(logged(&ctl, "Section \"Bridge\" set to 120 BPM (tapped)"));

    // Tapping again (100 BPM) never overwrites it or adds a marker...
    let t2 = t + Duration::from_secs(10);
    for i in 0..4 {
        ctl.tap_at(t2 + Duration::from_millis(600 * i));
    }
    ctl.tick(t2 + Duration::from_secs(5));
    for _ in 0..20 {
        ctl.step_input(1).unwrap();
        ctl.tick(t2 + Duration::from_secs(5));
    }
    assert_eq!(marker(&ctl, "Bridge").unwrap().bpm, Some(120.0));
    assert_eq!(marker_count(&ctl), 2);
    // ...until Set section.
    assert_eq!(ctl.set_section_from_tap().unwrap(), "Bridge");
    tick_until(&mut ctl, "section set", |c| {
        marker(c, "Bridge").is_some_and(|m| m.bpm == Some(100.0))
    });

    // Rename and delete while recording; bad edits are refused.
    ctl.rename_marker(marker(&ctl, "Bridge").unwrap().id, " Guitar solo ")
        .unwrap();
    tick_until(&mut ctl, "rename", |c| marker(c, "Guitar solo").is_some());
    ctl.delete_marker(opener).unwrap();
    tick_until(&mut ctl, "delete", |c| marker_count(c) == 1);
    assert!(ctl.rename_marker(opener, "Gone").is_err());
    assert!(ctl
        .rename_marker(marker(&ctl, "Guitar solo").unwrap().id, "  ")
        .is_err());
    ctl.stop_recording().unwrap();

    let saved = osmt_core::Session::load(dir.0.join("rec/session.json")).unwrap();
    let m: Vec<_> = saved
        .markers
        .iter()
        .map(|m| (m.name.as_str(), m.bpm))
        .collect();
    assert_eq!(m, [("Guitar solo", Some(100.0))]);
    // Stopped: tempos edit session.json directly.
    let id = saved.markers[0].id;
    ctl.set_marker_tempo(id, osmt_core::MarkerTempo::new(90.0, [6, 8]))
        .unwrap();
    let saved = osmt_core::Session::load(dir.0.join("rec/session.json")).unwrap();
    assert_eq!(saved.markers[0].time_sig, Some([6, 8]));
    ctl.set_marker_tempo(id, None).unwrap();
    assert!(ctl.set_marker_tempo(99, None).is_err());
}

#[test]
fn the_phone_sets_the_section_and_renames_and_deletes_markers() {
    let dir = TestDir::new("phone-markers");
    let mut ctl = controller(&dir.0, true);
    let web = match ctl.remote_state() {
        RemoteState::On { web, .. } => web,
        s => panic!("remote not on: {s:?}"),
    };
    phone(web, json!({"command": "record"}));
    tick_until(&mut ctl, "recording", |c| c.mode() == Mode::Recording);
    phone(web, json!({"command": "marker"}));
    tick_until(&mut ctl, "marker", |c| marker_count(c) == 1);
    phone(web, json!({"command": "marker"}));
    tick_until(&mut ctl, "markers", |c| marker_count(c) == 2);
    let ids: Vec<u32> = ctl
        .session()
        .unwrap()
        .markers
        .iter()
        .map(|m| m.id)
        .collect();

    // The status names the section and the last marker.
    let status = |ctl: &mut Controller, done: &dyn Fn(&Value) -> bool| -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            ctl.step_input(1).unwrap();
            ctl.tick(Instant::now());
            let (_, b) = http(web, "GET", "/api/status", "");
            let v: Value = serde_json::from_slice(&b).unwrap();
            if done(&v) {
                return v;
            }
            assert!(Instant::now() < deadline, "status: {v}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let v = status(&mut ctl, &|v| v["last_marker"]["id"] == json!(ids[1]));
    assert_eq!(v["section"]["id"], json!(ids[1]));

    // Rename the last marker from the Show page; set the section's tempo.
    phone(
        web,
        json!({"command": "rename_marker", "id": ids[1], "name": "Encore"}),
    );
    phone(web, json!({"command": "section_tempo", "bpm": 92.4}));
    let v = status(&mut ctl, &|v| {
        v["last_marker"]["name"] == json!("Encore") && v["section"]["bpm"] == json!(92.0)
    });
    assert_eq!(v["section"]["time_sig"], json!([4, 4]));
    // Delete from the Playback page's list; going to a marker waits for stop.
    phone(web, json!({"command": "delete_marker", "id": ids[0]}));
    tick_until(&mut ctl, "deleted", |c| marker_count(c) == 1);
    phone(web, json!({"command": "goto_marker", "id": ids[1]}));
    tick_until(&mut ctl, "refused", |c| logged(c, "Go to marker refused"));
    phone(web, json!({"command": "stop_recording", "confirm": true}));
    tick_until(&mut ctl, "stopped", |c| c.mode() != Mode::Recording);
    let pos = {
        let s = ctl.session().unwrap();
        s.marker_timeline_position(&s.markers[0]).unwrap()
    };
    phone(web, json!({"command": "goto_marker", "id": ids[1]}));
    tick_until(&mut ctl, "moved", |c| c.position() == pos);
}
