// SPDX-License-Identifier: GPL-3.0-or-later

//! The phone's Clock page over real HTTP on the loopback interface
//! (Milestone 40, FR-47): it opens with the PIN or the share code, it sends
//! nothing, and the share code still opens no command.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver};
use osmt_remote::clock::CLOCK_PAGE;
use osmt_remote::share::SHARE_HEADER;
use osmt_remote::web::PIN_HEADER;
use osmt_remote::{
    ClockStatus, RemoteRequest, RemoteStatus, ShareBoard, StatusBoard, TransportMode, WebConfig,
    WebServer,
};
use serde_json::Value;

const PIN: &str = "4821";
const CODE: &str = "K7M2QX";

struct Rig {
    server: WebServer,
    rx: Receiver<RemoteRequest>,
}

fn clock() -> ClockStatus {
    ClockStatus {
        mode: TransportMode::Recording,
        main: "0:12:34.5".into(),
        time_of_day: "21:05:09".into(),
        setlist: true,
        song: "Opener".into(),
        song_time: "4:12 / 4:00".into(),
        song_over: true,
        set: "1:20 behind".into(),
        behind: true,
        next: "Ballad (waits for Go)".into(),
        warning: Some("Dropouts: 12".into()),
        preflight: Some("Preflight failed: Main drive".into()),
        schedule: Some("Stops after 10 min of silence".into()),
    }
}

fn rig(pin: Option<&str>, code: Option<&str>) -> Rig {
    let (tx, rx) = unbounded();
    let status = StatusBoard::new();
    status.set(RemoteStatus {
        show: "Secret show".into(),
        clock: clock(),
        ..RemoteStatus::default()
    });
    let server = WebServer::start_shared(
        &WebConfig {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            pin: pin.map(str::to_owned),
            share_code: code.map(str::to_owned),
            ..WebConfig::new(PIN)
        },
        tx,
        status,
        ShareBoard::new(),
        Arc::new(|| {}),
    )
    .unwrap();
    Rig { server, rx }
}

struct Http {
    code: u16,
    body: Vec<u8>,
}

impl Http {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

impl Rig {
    fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Http {
        let mut s = TcpStream::connect(self.server.local_addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (k, v) in headers {
            head += &format!("{k}: {v}\r\n");
        }
        head += "\r\n";
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let code = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap();
        Http {
            code,
            body: raw[split + 4..].to_vec(),
        }
    }

    fn clock(&self, headers: &[(&str, &str)]) -> Http {
        self.request("GET", "/api/clock", headers, b"")
    }
}

#[test]
fn the_clock_page_loads_without_a_key_and_holds_no_show_data() {
    let r = rig(Some(PIN), Some(CODE));
    let page = r.request("GET", "/clock", &[], b"");
    assert_eq!(page.code, 200);
    assert_eq!(page.body, CLOCK_PAGE.as_bytes());
    assert!(!CLOCK_PAGE.contains("Secret show"));
    // v0.8: the preflight line (FR-45) is shown when it is set.
    assert!(CLOCK_PAGE.contains("c.preflight"));
    // And the schedule line (FR-46).
    assert!(CLOCK_PAGE.contains("c.schedule"));
    // Share alone: the Clock page answers too.
    let r = rig(None, Some(CODE));
    assert_eq!(r.request("GET", "/clock", &[], b"").code, 200);
}

#[test]
fn the_clock_opens_with_the_pin_or_the_share_code() {
    let r = rig(Some(PIN), Some(CODE));
    let want = serde_json::to_value(clock()).unwrap();
    assert_eq!(r.clock(&[]).code, 401);
    let by_pin = r.clock(&[(PIN_HEADER, PIN)]);
    assert_eq!(by_pin.code, 200);
    assert_eq!(by_pin.json(), want);
    let by_code = r.clock(&[(SHARE_HEADER, CODE)]);
    assert_eq!(by_code.code, 200);
    assert_eq!(by_code.json(), want);
    // Only the clock: no show name, markers or other status.
    assert!(by_code.json().get("show").is_none());
    assert_eq!(r.clock(&[(SHARE_HEADER, "k7m2qx")]).code, 200);
    assert_eq!(r.clock(&[(PIN_HEADER, "0000")]).code, 401);
    assert_eq!(r.clock(&[(SHARE_HEADER, "AAAAAA")]).code, 401);

    // The PIN alone (Share off): the code opens nothing.
    let r = rig(Some(PIN), None);
    assert_eq!(r.clock(&[(PIN_HEADER, PIN)]).code, 200);
    assert_eq!(r.clock(&[(SHARE_HEADER, CODE)]).code, 401);

    // Share alone (the remote off): the PIN opens nothing.
    let r = rig(None, Some(CODE));
    assert_eq!(r.clock(&[(SHARE_HEADER, CODE)]).code, 200);
    assert_eq!(r.clock(&[(PIN_HEADER, PIN)]).code, 401);
}

#[test]
fn wrong_keys_on_the_clock_share_the_lockout() {
    let r = rig(Some(PIN), Some(CODE));
    for _ in 0..4 {
        assert_eq!(r.clock(&[(SHARE_HEADER, "AAAAAA")]).code, 401);
    }
    assert_eq!(r.clock(&[(PIN_HEADER, "0000")]).code, 429);
    // Locked out: even the right keys wait, and so does the status API.
    assert_eq!(r.clock(&[(SHARE_HEADER, CODE)]).code, 429);
    assert_eq!(r.clock(&[(PIN_HEADER, PIN)]).code, 429);
    assert_eq!(
        r.request("GET", "/api/status", &[(PIN_HEADER, PIN)], b"")
            .code,
        429
    );
}

#[test]
fn the_clock_sends_nothing_and_the_code_still_opens_no_command() {
    let r = rig(Some(PIN), Some(CODE));
    // The page only reads the clock.
    assert!(CLOCK_PAGE.contains("/api/clock"));
    assert!(!CLOCK_PAGE.contains("/api/command"));
    assert!(!CLOCK_PAGE.contains("/api/status"));
    assert!(!CLOCK_PAGE.contains("POST"));
    for _ in 0..3 {
        assert_eq!(r.clock(&[(SHARE_HEADER, CODE)]).code, 200);
        assert_eq!(r.clock(&[(PIN_HEADER, PIN)]).code, 200);
    }
    // The clock takes no request body as a command.
    let body = br#"{"command": "record"}"#;
    assert_eq!(
        r.request("POST", "/api/clock", &[(PIN_HEADER, PIN)], body)
            .code,
        405
    );
    assert_eq!(
        r.request("POST", "/clock", &[(SHARE_HEADER, CODE)], body)
            .code,
        405
    );
    // The share code opens neither the command nor the status API.
    assert_eq!(
        r.request("POST", "/api/command", &[(SHARE_HEADER, CODE)], body)
            .code,
        401
    );
    assert_eq!(
        r.request("GET", "/api/status", &[(SHARE_HEADER, CODE)], b"")
            .code,
        401
    );
    // Share alone: no command or status API at all.
    let s = rig(None, Some(CODE));
    for (m, p) in [("POST", "/api/command"), ("GET", "/api/status")] {
        let h = s.request(m, p, &[(SHARE_HEADER, CODE), (PIN_HEADER, PIN)], body);
        assert_eq!(h.code, 404, "{m} {p}");
    }
    assert!(r.rx.try_recv().is_err());
    assert!(s.rx.try_recv().is_err());
}
