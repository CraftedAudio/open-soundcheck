// SPDX-License-Identifier: GPL-3.0-or-later

//! Phone web remote over real HTTP on the loopback interface
//! (Milestone 11, FR-17).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver};
use osmt_remote::web::{COMMAND_NAMES, PAGE, PIN_HEADER};
use osmt_remote::{
    BackupStatus, MarkerStatus, RemoteCommand, RemoteError, RemoteMessage, RemoteRequest,
    RemoteSource, RemoteStatus, SetlistStatus, StatusBoard, TransportMode, WebConfig, WebServer,
};
use serde_json::{json, Value};

const PIN: &str = "4821";

struct Rig {
    server: WebServer,
    rx: Receiver<RemoteRequest>,
    board: StatusBoard,
    wakes: Arc<AtomicUsize>,
}

fn config() -> WebConfig {
    WebConfig {
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        ..WebConfig::new(PIN)
    }
}

fn rig_with(config: WebConfig) -> Rig {
    let (tx, rx) = unbounded();
    let board = StatusBoard::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let server = WebServer::start(
        &config,
        tx,
        board.clone(),
        Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .unwrap();
    Rig {
        server,
        rx,
        board,
        wakes,
    }
}

fn rig() -> Rig {
    rig_with(config())
}

/// A parsed HTTP answer.
#[derive(Debug)]
struct Http {
    code: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// The client's own address, as the server saw it.
    me: SocketAddr,
}

impl Http {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {:?}", String::from_utf8_lossy(&self.body)))
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Rig {
    /// Sends one request on a new connection and reads the whole answer.
    fn request(&self, method: &str, path: &str, pin: Option<&str>, body: &[u8]) -> Http {
        let mut s = TcpStream::connect(self.server.local_addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let me = s.local_addr().unwrap();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(p) = pin {
            head += &format!("{PIN_HEADER}: {p}\r\n");
        }
        if !body.is_empty() {
            head += "Content-Type: application/json\r\n";
        }
        head += "\r\n";
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("no end of headers");
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let mut lines = head.split("\r\n");
        let code = lines
            .next()
            .and_then(|l| l.split(' ').nth(1))
            .and_then(|c| c.parse().ok())
            .expect("no status line");
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
            .collect();
        Http {
            code,
            headers,
            body: raw[split + 4..].to_vec(),
            me,
        }
    }

    fn get(&self, path: &str, pin: Option<&str>) -> Http {
        self.request("GET", path, pin, b"")
    }

    fn command(&self, body: Value, pin: Option<&str>) -> Http {
        self.request("POST", "/api/command", pin, body.to_string().as_bytes())
    }

    /// No command was sent (the server sends before it answers, so after
    /// the answer anything sent is already in the channel).
    fn assert_no_command(&self) {
        assert!(self.rx.try_recv().is_err(), "unexpected command");
    }
}

#[test]
fn the_page_loads_without_a_pin() {
    let r = rig();
    let a = r.get("/", None);
    assert_eq!(a.code, 200);
    assert!(a.header("Content-Type").unwrap().starts_with("text/html"));
    assert!(a
        .header("Content-Security-Policy")
        .unwrap()
        .contains("default-src 'none'"));
    assert_eq!(a.header("Cache-Control"), Some("no-store"));
    assert!(a
        .text()
        .contains("<title>Open Soundcheck MT Remote</title>"));
    assert_eq!(r.get("/index.html?x=1", None).code, 200);
}

#[test]
fn status_json_matches_the_board() {
    let r = rig();
    r.board.set(RemoteStatus {
        mode: TransportMode::Playing,
        position: 106.25,
        take: Some(2),
        recording_time: None,
        disk_time_left: Some(7200.0),
        backup: BackupStatus::Stopped,
        backup_disk_time_left: None,
        dropouts: 0,
        looping: true,
        auto_markers: true,
        show: "Riverside Hall".into(),
        setlist: SetlistStatus {
            songs: vec!["Opener".into(), "Ballad".into()],
            current: Some("Ballad".into()),
            next: None,
            next_number: None,
            next_picked: false,
            waiting_for_go: false,
            song_time: Some(12.5),
            song_target: None,
            ahead: Some(45.0),
            pacing: "0:45 ahead".into(),
            bpm: None,
            tapped_bpm: Some(120.0),
            click: false,
            click_bpm: Some(120.0),
            click_available: true,
        },
        markers: vec![MarkerStatus {
            id: 4,
            name: "Ballad".into(),
            time: 106.0,
            bpm: Some(72.0),
            time_sig: Some([6, 8]),
        }],
        section: Some(MarkerStatus {
            id: 4,
            name: "Ballad".into(),
            time: 106.0,
            bpm: Some(72.0),
            time_sig: Some([6, 8]),
        }),
        last_marker: None,
        message: Some(RemoteMessage {
            id: 3,
            text: "Splice refused: not recording.".into(),
        }),
        clock: osmt_remote::ClockStatus::default(),
        preflight: osmt_remote::PreflightStatus {
            state: osmt_remote::PreflightState::Failed,
            summary: "Failed: Main drive (and 1 warning)".into(),
            at: "19:30".into(),
            failed: vec!["Main drive".into()],
            warnings: vec!["Signal".into()],
        },
        schedule: osmt_remote::ScheduleStatus {
            state: "armed".into(),
            line: "Armed: starts in 12:40".into(),
            next: "starts".into(),
            next_at: "2026-12-12 20:00".into(),
            can_skip: true,
        },
    });
    let a = r.get("/api/status", Some(PIN));
    assert_eq!(a.code, 200);
    assert!(a
        .header("Content-Type")
        .unwrap()
        .starts_with("application/json"));
    assert_eq!(a.header("Cache-Control"), Some("no-store"));
    assert_eq!(
        a.json(),
        json!({
            "mode": "playing",
            "position": 106.25,
            "take": 2,
            "recording_time": null,
            "disk_time_left": 7200.0,
            "backup": "stopped",
            "backup_disk_time_left": null,
            "dropouts": 0,
            "looping": true,
            "auto_markers": true,
            "show": "Riverside Hall",
            "setlist": {
                "songs": ["Opener", "Ballad"],
                "current": "Ballad",
                "next": null,
                "next_number": null,
                "next_picked": false,
                "waiting_for_go": false,
                "song_time": 12.5,
                "song_target": null,
                "ahead": 45.0,
                "pacing": "0:45 ahead",
                "bpm": null,
                "tapped_bpm": 120.0,
                "click": false,
                "click_bpm": 120.0,
                "click_available": true,
            },
            "markers": [{"id": 4, "name": "Ballad", "time": 106.0, "bpm": 72.0, "time_sig": [6, 8]}],
            "section": {"id": 4, "name": "Ballad", "time": 106.0, "bpm": 72.0, "time_sig": [6, 8]},
            "last_marker": null,
            "message": {"id": 3, "text": "Splice refused: not recording."},
            "clock": {"mode": "stopped", "main": "", "time_of_day": "", "setlist": false, "song": "", "song_time": "", "song_over": false, "set": "", "behind": false, "next": "", "warning": null, "preflight": null, "schedule": null},
            "preflight": {"state": "failed", "summary": "Failed: Main drive (and 1 warning)", "at": "19:30", "failed": ["Main drive"], "warnings": ["Signal"]},
            "schedule": {"state": "armed", "line": "Armed: starts in 12:40", "next": "starts", "next_at": "2026-12-12 20:00", "can_skip": true},
        })
    );
}

#[test]
fn missing_and_wrong_pins_are_refused_and_wrong_ones_lock_out() {
    let r = rig_with(WebConfig {
        lockout: Duration::from_millis(1500),
        ..config()
    });
    // A missing PIN is refused but does not count toward the lockout.
    for _ in 0..8 {
        let a = r.get("/api/status", None);
        assert_eq!(a.code, 401);
        assert_eq!(a.json()["error"], "pin");
    }
    assert_eq!(r.get("/api/status", Some(PIN)).code, 200);
    // Four wrong PINs: refused.
    for _ in 0..4 {
        assert_eq!(r.get("/api/status", Some("0000")).code, 401);
    }
    // The fifth starts the lockout.
    let a = r.get("/api/status", Some("1111"));
    assert_eq!(a.code, 429);
    let retry: u64 = a.header("Retry-After").unwrap().parse().unwrap();
    assert!((1..=2).contains(&retry), "{retry}");
    assert_eq!(a.json()["retry_after"], retry);
    // Locked out: even the right PIN, and commands too.
    assert_eq!(r.get("/api/status", Some(PIN)).code, 429);
    assert_eq!(r.command(json!({"command": "splice"}), Some(PIN)).code, 429);
    r.assert_no_command();
    // After the lockout the right PIN works again.
    std::thread::sleep(Duration::from_millis(1700));
    assert_eq!(r.get("/api/status", Some(PIN)).code, 200);
}

#[test]
fn every_command_arrives_from_the_phone() {
    let r = rig();
    let cases = [
        (json!({"command": "play"}), RemoteCommand::Play),
        (json!({"command": "pause"}), RemoteCommand::Pause),
        (json!({"command": "toggle"}), RemoteCommand::TogglePlay),
        (json!({"command": "start"}), RemoteCommand::GoToStart),
        (json!({"command": "prev_marker"}), RemoteCommand::PrevMarker),
        (json!({"command": "next_marker"}), RemoteCommand::NextMarker),
        (json!({"command": "loop"}), RemoteCommand::ToggleLoop),
        (json!({"command": "marker"}), RemoteCommand::AddMarker(None)),
        (
            json!({"command": "marker", "name": "  Song 3 "}),
            RemoteCommand::AddMarker(Some("Song 3".into())),
        ),
        (
            json!({"command": "marker", "name": "   "}),
            RemoteCommand::AddMarker(None),
        ),
        (json!({"command": "record"}), RemoteCommand::Record),
        (json!({"command": "splice"}), RemoteCommand::Splice),
        (
            json!({"command": "stop_recording", "confirm": true}),
            RemoteCommand::StopRecording,
        ),
        (
            json!({"command": "automark_on"}),
            RemoteCommand::AutoMarkers(true),
        ),
        (
            json!({"command": "automark_off"}),
            RemoteCommand::AutoMarkers(false),
        ),
        (json!({"command": "go"}), RemoteCommand::Go),
        (
            json!({"command": "next_song", "song": 3}),
            RemoteCommand::NextSong(Some(3)),
        ),
        (
            json!({"command": "next_song", "song": null}),
            RemoteCommand::NextSong(None),
        ),
        (
            json!({"command": "next_song"}),
            RemoteCommand::NextSong(None),
        ),
        // The phone times the taps itself and sends only the BPM (FR-30).
        (
            json!({"command": "tap", "bpm": 126.5}),
            RemoteCommand::TappedBpm(126.5),
        ),
        (json!({"command": "click_on"}), RemoteCommand::Click(true)),
        (json!({"command": "click_off"}), RemoteCommand::Click(false)),
        (
            json!({"command": "tempo", "bpm": 126.5}),
            RemoteCommand::ClickTempo(126.5),
        ),
        // v0.5: section tempo and marker edits (FR-30, FR-10).
        (
            json!({"command": "section_tempo", "bpm": 124}),
            RemoteCommand::SectionTempo(124.0),
        ),
        (
            json!({"command": "rename_marker", "id": 4, "name": " Intro "}),
            RemoteCommand::RenameMarker {
                id: 4,
                name: "Intro".into(),
            },
        ),
        (
            json!({"command": "delete_marker", "id": 4}),
            RemoteCommand::DeleteMarker(4),
        ),
        (
            json!({"command": "goto_marker", "id": 4}),
            RemoteCommand::GoToMarker(4),
        ),
        (json!({"command": "preflight"}), RemoteCommand::Preflight),
        (
            json!({"command": "schedule_skip"}),
            RemoteCommand::ScheduleSkip,
        ),
    ];
    let n = cases.len();
    for (body, want) in cases {
        let a = r.command(body.clone(), Some(PIN));
        assert_eq!(a.code, 204, "{body}: {}", a.text());
        let got = r.rx.try_recv().expect("no command");
        assert_eq!(got.command, want, "{body}");
        assert_eq!(got.from, RemoteSource::Web(a.me));
    }
    assert_eq!(r.wakes.load(Ordering::SeqCst), n);
    assert_eq!(COMMAND_NAMES.len(), 25);
}

#[test]
fn every_command_the_page_sends_is_accepted() {
    // The page calls cmd("name", ...) for each button.
    let used: Vec<&str> = PAGE
        .match_indices("cmd(\"")
        .map(|(i, m)| {
            let rest = &PAGE[i + m.len()..];
            &rest[..rest.find('"').unwrap()]
        })
        .collect();
    for want in [
        "toggle",
        "pause",
        "record",
        "splice",
        "stop_recording",
        "marker",
        "automark_on",
        "automark_off",
        "go",
        "next_song",
        "tap",
        "click_on",
        "click_off",
        "tempo",
        "section_tempo",
        "rename_marker",
        "delete_marker",
        "goto_marker",
        "preflight",
        "schedule_skip",
    ] {
        assert!(used.contains(&want), "the page never sends {want}");
    }
    let r = rig();
    for name in used {
        assert!(
            COMMAND_NAMES.contains(&name),
            "the API does not know {name}"
        );
        let body = json!({"command": name, "confirm": true, "bpm": 120.0, "id": 1, "name": "X"});
        let a = r.command(body, Some(PIN));
        assert_eq!(a.code, 204, "{name}");
    }
}

#[test]
fn stop_recording_needs_confirm() {
    let r = rig();
    for body in [
        json!({"command": "stop_recording"}),
        json!({"command": "stop_recording", "confirm": false}),
    ] {
        let a = r.command(body, Some(PIN));
        assert_eq!(a.code, 400);
        assert_eq!(a.json()["error"], "confirm");
        assert!(a.json()["message"].as_str().unwrap().contains("Hold Stop"));
        r.assert_no_command();
    }
}

#[test]
fn bad_requests_send_no_command() {
    let r = rig();
    let bad_json = r.request("POST", "/api/command", Some(PIN), b"{not json");
    assert_eq!(bad_json.code, 400);
    assert_eq!(bad_json.json()["error"], "json");
    let unknown = r.command(json!({"command": "selfdestruct"}), Some(PIN));
    assert_eq!(unknown.code, 400);
    assert_eq!(unknown.json()["error"], "command");
    let no_command = r.command(json!({"name": "x"}), Some(PIN));
    assert_eq!(no_command.code, 400);
    for body in [
        json!({"command": "tap"}),
        json!({"command": "tap", "bpm": 0}),
        json!({"command": "tap", "bpm": -90}),
        json!({"command": "tap", "bpm": "fast"}),
        json!({"command": "tempo"}),
        json!({"command": "tempo", "bpm": -1}),
        json!({"command": "section_tempo"}),
        json!({"command": "rename_marker", "id": 4}),
        json!({"command": "rename_marker", "id": 4, "name": "  "}),
        json!({"command": "rename_marker", "name": "Intro"}),
        json!({"command": "delete_marker"}),
        json!({"command": "goto_marker"}),
    ] {
        let a = r.command(body.clone(), Some(PIN));
        assert_eq!(a.code, 400, "{body}");
    }
    let big = format!(
        "{{\"command\": \"marker\", \"name\": \"{}\"}}",
        "x".repeat(5000)
    );
    assert_eq!(
        r.request("POST", "/api/command", Some(PIN), big.as_bytes())
            .code,
        413
    );
    r.assert_no_command();
}

#[test]
fn unknown_paths_and_wrong_methods() {
    let r = rig();
    assert_eq!(r.get("/nope", Some(PIN)).code, 404);
    assert_eq!(r.get("/api/command", Some(PIN)).code, 405);
    assert_eq!(r.request("POST", "/api/status", Some(PIN), b"{}").code, 405);
    assert_eq!(r.request("PUT", "/", None, b"").code, 405);
    assert_eq!(r.request("OPTIONS", "/api/command", None, b"").code, 405);
    r.assert_no_command();
}

#[test]
fn dropping_the_server_frees_the_port() {
    let r = rig();
    assert_eq!(r.get("/", None).code, 200);
    let addr = r.server.local_addr();
    drop(r);
    TcpListener::bind(addr).expect("port still in use after drop");
}

#[test]
fn bad_pin_and_port_in_use_are_reported() {
    let (tx, _rx) = unbounded();
    let start = |config: &WebConfig| {
        WebServer::start(config, tx.clone(), StatusBoard::new(), Arc::new(|| {}))
    };
    assert!(matches!(
        start(&WebConfig {
            pin: Some("12".into()),
            ..config()
        }),
        Err(RemoteError::InvalidPin)
    ));
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let err = start(&WebConfig {
        port: taken.local_addr().unwrap().port(),
        ..config()
    })
    .unwrap_err();
    assert!(err.to_string().contains("cannot listen on"), "{err}");
}

#[test]
fn a_server_on_all_interfaces_frees_its_port_when_dropped() {
    // The app's default: listening on 0.0.0.0. tiny_http alone cannot wake
    // its accept thread for that address on Windows and macOS.
    let r = rig_with(WebConfig {
        bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        ..config()
    });
    let port = r.server.local_addr().port();
    drop(r);
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).expect("port still in use after drop");
}
