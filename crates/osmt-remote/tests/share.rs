// SPDX-License-Identifier: GPL-3.0-or-later

//! Sharing to phones over real HTTP on the loopback interface (Milestone
//! 39, FR-43, NFR-13): the share code and its lockout, no command with the
//! code, only listed files by number, no `.part`, refused while recording
//! and cut off when recording starts, and the zip of a bounce folder.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver};
use osmt_remote::share::{FILES_PAGE, SHARE_HEADER};
use osmt_remote::web::PIN_HEADER;
use osmt_remote::{
    RemoteRequest, ShareBoard, ShareGroup, ShareKind, ShareList, SharedFile, StatusBoard,
    WebConfig, WebServer,
};
use serde_json::{json, Value};

const PIN: &str = "4821";
const CODE: &str = "K7M2QX";

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-share-{name}-{}-{}",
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

struct Rig {
    server: WebServer,
    rx: Receiver<RemoteRequest>,
    board: ShareBoard,
}

fn rig(pin: Option<&str>) -> Rig {
    let (tx, rx) = unbounded();
    let board = ShareBoard::new();
    let server = WebServer::start_shared(
        &WebConfig {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            pin: pin.map(str::to_owned),
            share_code: Some(CODE.to_lowercase()),
            ..WebConfig::new(PIN)
        },
        tx,
        StatusBoard::new(),
        board.clone(),
        Arc::new(|| {}),
    )
    .unwrap();
    Rig { server, rx, board }
}

#[derive(Debug)]
struct Http {
    code: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Http {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

fn parse(raw: &[u8]) -> Http {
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
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    Http {
        code,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}

impl Rig {
    fn connect(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> TcpStream {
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
        s
    }

    fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Http {
        let mut s = self.connect(method, path, headers, body);
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).unwrap();
        parse(&raw)
    }

    fn get(&self, path: &str) -> Http {
        self.request("GET", path, &[], b"")
    }

    fn list(&self, code: Option<&str>) -> Http {
        match code {
            Some(c) => self.request("GET", "/api/files", &[(SHARE_HEADER, c)], b""),
            None => self.get("/api/files"),
        }
    }

    fn download(&self, url: &str) -> Http {
        self.get(&format!("{url}?code={CODE}"))
    }
}

fn write(path: &Path, bytes: &[u8]) -> SharedFile {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    SharedFile {
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        path: path.to_path_buf(),
        size: bytes.len() as u64,
        length_s: Some(1.5),
    }
}

/// A bounce folder of two songs and a report; a secret file beside them.
fn files(dir: &TestDir) -> ShareList {
    let mix = dir.0.join("Exports").join("Mix 2026-12-05 23-12");
    let a = write(&mix.join("01 Opener.mp3"), &[1u8; 5000]);
    let b = write(
        &mix.join("02 Ballad é.mp3"),
        &(0..9000u32).map(|i| (i % 251) as u8).collect::<Vec<_>>(),
    );
    let r = write(
        &dir.0
            .join("Reports")
            .join("Show report 2026-12-05 23-12.html"),
        b"<!DOCTYPE html><p>report</p>",
    );
    std::fs::write(dir.0.join("session.json"), b"{\"secret\": true}").unwrap();
    ShareList {
        groups: vec![
            ShareGroup {
                kind: ShareKind::Bounce,
                name: "Mix 2026-12-05 23-12".into(),
                files: vec![a, b],
            },
            ShareGroup {
                kind: ShareKind::Report,
                name: "Show reports".into(),
                files: vec![r],
            },
        ],
    }
}

#[test]
fn the_files_page_loads_and_the_code_is_checked_with_a_lockout() {
    let r = rig(Some(PIN));
    let page = r.get("/files");
    assert_eq!(page.code, 200);
    assert_eq!(page.body, FILES_PAGE.as_bytes());
    assert!(page
        .header("Content-Security-Policy")
        .unwrap()
        .contains("default-src 'none'"));
    // Missing or wrong code: refused; the code is not case-sensitive.
    assert_eq!(r.list(None).code, 401);
    assert_eq!(r.list(Some("k7m2qx")).code, 200);
    for _ in 0..4 {
        assert_eq!(r.list(Some("AAAAAA")).code, 401);
    }
    let locked = r.list(Some("AAAAAA"));
    assert_eq!(locked.code, 429);
    assert!(locked.header("Retry-After").is_some());
    // Locked out even with the right code, and for downloads too.
    assert_eq!(r.list(Some(CODE)).code, 429);
    assert_eq!(r.download("/files/1/0/0/x").code, 429);
}

#[test]
fn the_share_code_opens_no_command_and_no_status() {
    let r = rig(Some(PIN));
    let cmd = json!({"command": "splice"}).to_string();
    for (h, v) in [(PIN_HEADER, CODE), (SHARE_HEADER, CODE)] {
        let a = r.request("POST", "/api/command", &[(h, v)], cmd.as_bytes());
        assert_eq!(a.code, 401, "{h}");
        assert_eq!(r.request("GET", "/api/status", &[(h, v)], b"").code, 401);
    }
    assert!(r.rx.try_recv().is_err(), "no command arrived");
    // The PIN does not open the Files list.
    assert_eq!(r.list(Some(PIN)).code, 401);

    // Share on, the remote's commands off: only the Files page answers.
    let r = rig(None);
    let home = r.get("/");
    assert_eq!(home.code, 303);
    assert_eq!(home.header("Location"), Some("/files"));
    let a = r.request("POST", "/api/command", &[(PIN_HEADER, PIN)], cmd.as_bytes());
    assert_eq!(a.code, 404);
    assert_eq!(
        r.request("GET", "/api/status", &[(PIN_HEADER, PIN)], b"")
            .code,
        404
    );
    assert!(r.rx.try_recv().is_err());
    assert_eq!(r.get("/files").code, 200);
}

#[test]
fn only_listed_files_are_served_by_number() {
    let dir = TestDir::new("listed");
    let r = rig(Some(PIN));
    r.board.set_list(files(&dir));
    let list = r.list(Some(CODE)).json();
    assert_eq!(list["recording"], false);
    let groups = list["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["kind"], "bounce");
    assert_eq!(groups[0]["name"], "Mix 2026-12-05 23-12");
    assert_eq!(groups[0]["size"], 14000);
    assert_eq!(groups[0]["files"][1]["name"], "02 Ballad é.mp3");
    assert_eq!(groups[0]["files"][1]["length_s"], 1.5);
    assert!(groups[1]["zip"].is_null(), "no zip for reports");
    // No path is sent to the phone.
    let text = String::from_utf8_lossy(&r.list(Some(CODE)).body).into_owned();
    assert!(!text.contains(&*dir.0.to_string_lossy()));
    assert!(!text.contains("Exports"));

    // Each listed file, by its URL.
    for (g, i, path) in [
        (
            0,
            0,
            dir.0.join("Exports/Mix 2026-12-05 23-12/01 Opener.mp3"),
        ),
        (
            0,
            1,
            dir.0.join("Exports/Mix 2026-12-05 23-12/02 Ballad é.mp3"),
        ),
        (
            1,
            0,
            dir.0.join("Reports/Show report 2026-12-05 23-12.html"),
        ),
    ] {
        let url = groups[g]["files"][i]["url"].as_str().unwrap();
        let a = r.download(url);
        assert_eq!(a.code, 200, "{url}");
        assert_eq!(a.body, std::fs::read(&path).unwrap());
        assert!(a
            .header("Content-Disposition")
            .unwrap()
            .starts_with("attachment"));
    }
    let a = r.download(groups[0]["files"][0]["url"].as_str().unwrap());
    assert_eq!(a.header("Content-Type"), Some("audio/mpeg"));

    // Without the code; then path tricks, other numbers, an old list.
    let url = groups[0]["files"][0]["url"].as_str().unwrap();
    assert_eq!(r.get(url).code, 401);
    let v = url.split('/').nth(2).unwrap();
    for bad in [
        "/files/../session.json".to_owned(),
        "/files/..%2Fsession.json".to_owned(),
        format!("/files/{v}/0/..%2F..%2F..%2Fsession.json/x"),
        format!("/files/{v}/..%2F/0/x"),
        format!("/files/{v}/0/%2e%2e/x"),
        format!("/files/{v}/0/2/x"),
        format!("/files/{v}/2/0/x"),
        format!("/files/{v}/0/-1/x"),
        format!("/files/{v}/0/0"),
        format!("/files/{v}/0/C:%5CWindows%5Cwin.ini/x"),
        format!("/files/{v}/0//etc/passwd"),
        "/files//etc/passwd".to_owned(),
        "/session.json".to_owned(),
        "/Exports/Mix%202026-12-05%2023-12/01%20Opener.mp3".to_owned(),
    ] {
        let a = r.download(&bad);
        assert!(a.code == 404 || a.code == 400, "{bad}: {}", a.code);
        assert!(!a.body.windows(6).any(|w| w == b"secret"), "{bad}");
    }
    // The cosmetic name is ignored: index 0 is still the first file.
    let a = r.download(&format!("/files/{v}/0/0/session.json"));
    assert_eq!(
        a.body,
        std::fs::read(dir.0.join("Exports/Mix 2026-12-05 23-12/01 Opener.mp3")).unwrap()
    );
    // A new list: the old links get nothing (not another file).
    let mut l = files(&dir);
    l.groups.remove(1);
    r.board.set_list(l);
    assert_eq!(r.download(url).code, 410);
}

#[test]
fn part_files_are_never_served() {
    let dir = TestDir::new("part");
    let r = rig(Some(PIN));
    let mut l = files(&dir);
    let part = write(
        &dir.0.join("Exports/Mix x/03 Encore.mp3.part"),
        b"unfinished",
    );
    l.groups[0].files.push(part);
    r.board.set_list(l);
    let list = r.list(Some(CODE)).json();
    let url = list["groups"][0]["files"][2]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(r.download(&url).code, 404);
    let zip = list["groups"][0]["zip"].as_str().unwrap().to_owned();
    assert_eq!(r.download(&zip).code, 404, "no zip with a .part in it");
}

#[test]
fn the_zip_holds_exactly_the_files() {
    let dir = TestDir::new("zip");
    let r = rig(Some(PIN));
    let l = files(&dir);
    r.board.set_list(l.clone());
    let list = r.list(Some(CODE)).json();
    let zip = list["groups"][0]["zip"].as_str().unwrap();
    assert!(zip.ends_with("/all/Mix%202026-12-05%2023-12.zip"), "{zip}");
    let a = r.download(zip);
    assert_eq!(a.code, 200);
    assert_eq!(a.header("Content-Type"), Some("application/zip"));
    assert_eq!(
        a.header("Content-Length")
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        a.body.len()
    );
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(a.body)).unwrap();
    assert_eq!(z.len(), 2);
    for (k, f) in l.groups[0].files.iter().enumerate() {
        let mut e = z.by_index(k).unwrap();
        assert_eq!(e.name().unwrap(), f.name);
        assert_eq!(e.compression(), zip::CompressionMethod::Stored);
        let mut got = Vec::new();
        e.read_to_end(&mut got).unwrap(); // checks the CRC
        assert_eq!(got, std::fs::read(&f.path).unwrap());
    }
    let log = wait_log(&r.board, 1);
    assert!(log
        .iter()
        .any(|d| d.what == "Mix 2026-12-05 23-12.zip" && d.complete));
}

fn wait_log(board: &ShareBoard, n: usize) -> Vec<osmt_remote::ShareDownload> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut all = Vec::new();
    while all.len() < n {
        all.extend(board.take_log());
        assert!(Instant::now() < deadline, "no download logged");
        std::thread::sleep(Duration::from_millis(5));
    }
    all
}

#[test]
fn refused_while_recording_and_cut_off_when_recording_starts() {
    let dir = TestDir::new("rec");
    let r = rig(Some(PIN));
    let mut l = files(&dir);
    // Large enough that the socket buffers cannot hold it all.
    let big: Vec<u8> = (0..64 * 1024 * 1024u32).map(|i| (i % 253) as u8).collect();
    l.groups[0].files.push(write(
        &dir.0.join("Exports/Mix 2026-12-05 23-12/03 Long.wav"),
        &big,
    ));
    r.board.set_list(l);
    let list = r.list(Some(CODE)).json();
    let url = list["groups"][0]["files"][2]["url"]
        .as_str()
        .unwrap()
        .to_owned();

    // Cut off: start, read a little, press Record.
    let mut s = r.connect("GET", &format!("{url}?code={CODE}"), &[], b"");
    let mut first = vec![0u8; 256 * 1024];
    s.read_exact(&mut first).unwrap();
    r.board.set_recording(true);
    let mut rest = Vec::new();
    let _ = s.read_to_end(&mut rest);
    let got = first.len() + rest.len();
    assert!(
        got < big.len(),
        "the download was not cut off ({got} bytes)"
    );
    let log = wait_log(&r.board, 1);
    assert!(log.iter().any(|d| d.what == "03 Long.wav" && !d.complete));

    // While recording: an empty list and refused downloads.
    let list = r.list(Some(CODE)).json();
    assert_eq!(list["recording"], true);
    assert_eq!(list["groups"].as_array().unwrap().len(), 0);
    let a = r.download(&url);
    assert_eq!(a.code, 409);
    assert_eq!(a.json()["error"], "recording");
    // After the stop, downloads work again.
    r.board.set_recording(false);
    let a = r.download(&url);
    assert_eq!(a.code, 200);
    assert_eq!(a.header("Content-Length"), Some(&*big.len().to_string()));
    assert!(a.header("Transfer-Encoding").is_none());
    assert_eq!(a.body, big);
}
