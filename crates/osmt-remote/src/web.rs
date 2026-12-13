// SPDX-License-Identifier: GPL-3.0-or-later

//! Phone web remote (FR-17, SPEC "Remote control"): a small HTTP server on
//! its own thread serving the built-in page and a JSON API.
//!
//! | Request | Answer |
//! | --- | --- |
//! | `GET /` | the phone page (no PIN: it holds no show data) |
//! | `GET /api/status` | [`RemoteStatus`](crate::RemoteStatus) as JSON |
//! | `POST /api/command` | `{"command": "splice"}`, `{"command": "marker", "name": "Song 3"}`, `{"command": "stop_recording", "confirm": true}`, `{"command": "rename_marker", "id": 4, "name": "Intro"}` |
//!
//! With Share on (FR-43, [`share`](crate::share)) it also serves:
//!
//! | Request | Answer |
//! | --- | --- |
//! | `GET /files` | the Files page (no code: it holds no show data) |
//! | `GET /api/files` | the shared files as JSON; share code in `X-OSMT-SHARE` |
//! | `GET /files/<list>/<group>/<index or all>/<name>?code=…` | a download |
//!
//! The Big clock (FR-47, [`clock`](crate::clock)) is served with either:
//!
//! | Request | Answer |
//! | --- | --- |
//! | `GET /clock` | the read-only Clock page (no PIN: it holds no show data) |
//! | `GET /api/clock` | [`ClockStatus`](crate::ClockStatus) as JSON; the PIN in `X-OSMT-PIN` or the share code in `X-OSMT-SHARE` |
//!
//! The share code opens nothing else: the command and status API take the
//! PIN only. With the remote's commands off (no PIN), only the Files and
//! Clock pages answer and `/` leads to Files.
//!
//! The API needs the PIN in the `X-OSMT-PIN` header. Answers: 204 done,
//! 400 bad request (also a stop without `confirm`), 401 missing or wrong
//! PIN, 429 locked out after 5 wrong PINs (`Retry-After`), 413 body too
//! large, 404 / 405. A custom header also means a page from another site
//! cannot send commands: browsers only send it to sites that allow it, and
//! this server never does.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Cursor, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::clock::CLOCK_PAGE;
use crate::command::{RemoteCommand, RemoteRequest, RemoteSource};
use crate::error::{RemoteError, Result};
use crate::lockout::Lockout;
use crate::osc::WakeFn;
use crate::share::{
    clean_share_code, list_json, parse_target, valid_share_code, ShareBoard, FILES_PAGE,
    SHARE_HEADER,
};
use crate::status::StatusBoard;

/// Default web remote port (TCP).
pub const DEFAULT_WEB_PORT: u16 = 8010;
/// Header carrying the PIN.
pub const PIN_HEADER: &str = "X-OSMT-PIN";
/// The phone page.
pub const PAGE: &str = include_str!("page.html");

/// Largest accepted request body.
const MAX_BODY: usize = 4096;
/// How long the server thread waits for a request before checking for stop.
const POLL: Duration = Duration::from_millis(50);

/// Web remote settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebConfig {
    /// Address to listen on: all IPv4 interfaces by default.
    pub bind: IpAddr,
    /// TCP port; 0 picks a free one (tests).
    pub port: u16,
    /// The 4-digit PIN (see [`valid_pin`], [`generate_pin`]); `None`: the
    /// remote's commands are off and only the Files page answers.
    pub pin: Option<String>,
    /// The share code (FR-43); `None`: Share is off.
    pub share_code: Option<String>,
    /// How long an address is refused after 5 wrong PINs.
    pub lockout: Duration,
}

impl WebConfig {
    /// Default settings with this PIN, Share off.
    pub fn new(pin: impl Into<String>) -> Self {
        WebConfig {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: DEFAULT_WEB_PORT,
            pin: Some(pin.into()),
            share_code: None,
            lockout: Duration::from_secs(60),
        }
    }
}

/// Whether `pin` is a valid PIN: exactly 4 ASCII digits.
pub fn valid_pin(pin: &str) -> bool {
    pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit())
}

/// A random 4-digit PIN. Uses the standard library's randomly seeded
/// hasher, so it needs no random-number crate.
pub fn generate_pin() -> String {
    let mut h = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    h.write_u128(nanos);
    format!("{:04}", h.finish() % 10_000)
}

/// A running web remote. Dropping it stops the thread and frees the port.
pub struct WebServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for WebServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebServer")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl WebServer {
    /// Opens the TCP port and starts the server thread. Commands go to
    /// `requests`, then `wake` is called. The status API reads `status`.
    pub fn start(
        config: &WebConfig,
        requests: Sender<RemoteRequest>,
        status: StatusBoard,
        wake: WakeFn,
    ) -> Result<Self> {
        Self::start_shared(config, requests, status, ShareBoard::new(), wake)
    }

    /// [`start`](Self::start) with the board the Files page reads (FR-43);
    /// it is used when `config.share_code` is set.
    pub fn start_shared(
        config: &WebConfig,
        requests: Sender<RemoteRequest>,
        status: StatusBoard,
        share: ShareBoard,
        wake: WakeFn,
    ) -> Result<Self> {
        if config.pin.as_deref().is_some_and(|p| !valid_pin(p)) {
            return Err(RemoteError::InvalidPin);
        }
        if config
            .share_code
            .as_deref()
            .is_some_and(|c| !valid_share_code(c))
        {
            return Err(RemoteError::InvalidShareCode);
        }
        if config.pin.is_none() && config.share_code.is_none() {
            return Err(RemoteError::InvalidPin);
        }
        let want = SocketAddr::new(config.bind, config.port);
        let listener =
            TcpListener::bind(want).map_err(|source| RemoteError::Bind { addr: want, source })?;
        let addr = listener.local_addr()?;
        let server = Server::from_listener(listener, None)
            .map_err(|e| RemoteError::Io(std::io::Error::other(e.to_string())))?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut worker = Worker {
            requests,
            status,
            wake,
            pin: config.pin.clone(),
            share: config
                .share_code
                .as_deref()
                .map(|c| (clean_share_code(c), share)),
            lockout: Lockout::new(config.lockout),
        };
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("osmt-remote-web".into())
            .spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    match server.recv_timeout(POLL) {
                        Ok(Some(req)) => worker.handle(req),
                        Ok(None) => {}
                        Err(e) => tracing::debug!("web remote: {e}"),
                    }
                }
            })?;
        tracing::info!("web remote listening on {addr}");
        Ok(WebServer {
            addr,
            stop,
            thread: Some(thread),
        })
    }

    /// The address the server listens on (with the real port if 0 was asked).
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for WebServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // tiny_http closes the listening socket on its own accept thread,
        // which it does not wait for. It wakes that thread by connecting
        // to the listening address, which fails for 0.0.0.0 on Windows and
        // macOS. Wake it through loopback and wait until the port is closed,
        // so the remote can be switched on again at once.
        let wake = wake_addr(self.addr);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(2) {
            match TcpStream::connect_timeout(&wake, Duration::from_millis(200)) {
                Ok(s) => {
                    let _ = s.shutdown(Shutdown::Both);
                    std::thread::sleep(Duration::from_millis(5));
                }
                // Refused: nothing listens there any more.
                Err(_) => break,
            }
        }
        tracing::info!("web remote stopped");
    }
}

/// Where to connect to reach a server listening on `addr`: loopback for
/// the "all interfaces" address, else `addr` itself.
fn wake_addr(addr: SocketAddr) -> SocketAddr {
    let ip = match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, addr.port())
}

/// JSON body of `POST /api/command`.
#[derive(Debug, Deserialize)]
struct CommandBody {
    command: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    confirm: bool,
    /// `next_song`: setlist number (1-based), or null for the song after
    /// the last one started.
    #[serde(default)]
    song: Option<u32>,
    /// `tap`: the BPM tapped on the phone; `tempo`: the click tempo;
    /// `section_tempo`: the current section's tempo.
    #[serde(default)]
    bpm: Option<f64>,
    /// `rename_marker`, `delete_marker`: the marker's ID.
    #[serde(default)]
    id: Option<u32>,
}

/// JSON body of an error answer.
#[derive(Debug, Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after: Option<u64>,
}

/// Command names of the API, for [`command_from`].
pub const COMMAND_NAMES: [&str; 25] = [
    "play",
    "pause",
    "toggle",
    "start",
    "prev_marker",
    "next_marker",
    "loop",
    "marker",
    "record",
    "splice",
    "stop_recording",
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
];

/// Maps an API command to a [`RemoteCommand`]. `Err` has the error code and
/// a message for the page.
fn command_from(
    body: CommandBody,
) -> std::result::Result<RemoteCommand, (&'static str, &'static str)> {
    use RemoteCommand as C;
    Ok(match body.command.as_str() {
        "play" => C::Play,
        "pause" => C::Pause,
        "toggle" => C::TogglePlay,
        "start" => C::GoToStart,
        "prev_marker" => C::PrevMarker,
        "next_marker" => C::NextMarker,
        "loop" => C::ToggleLoop,
        "marker" => C::AddMarker(
            body.name
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_empty()),
        ),
        "record" => C::Record,
        "splice" => C::Splice,
        "automark_on" => C::AutoMarkers(true),
        "automark_off" => C::AutoMarkers(false),
        "go" => C::Go,
        "next_song" => C::NextSong(body.song.filter(|&n| n >= 1)),
        "tap" => match body.bpm {
            Some(bpm) if bpm.is_finite() && bpm > 0.0 => C::TappedBpm(bpm),
            _ => return Err(("bpm", "Tap needs a BPM")),
        },
        "click_on" => C::Click(true),
        "click_off" => C::Click(false),
        "tempo" => match body.bpm {
            Some(bpm) if bpm.is_finite() && bpm > 0.0 => C::ClickTempo(bpm),
            _ => return Err(("bpm", "Tempo needs a BPM")),
        },
        "section_tempo" => match body.bpm {
            Some(bpm) if bpm.is_finite() && bpm > 0.0 => C::SectionTempo(bpm),
            _ => return Err(("bpm", "Section tempo needs a BPM")),
        },
        "rename_marker" => match (body.id, body.name.as_deref().map(str::trim)) {
            (Some(id), Some(name)) if !name.is_empty() => C::RenameMarker {
                id,
                name: name.to_owned(),
            },
            _ => return Err(("name", "A marker needs a name")),
        },
        "delete_marker" => match body.id {
            Some(id) => C::DeleteMarker(id),
            None => return Err(("id", "Which marker?")),
        },
        "goto_marker" => match body.id {
            Some(id) => C::GoToMarker(id),
            None => return Err(("id", "Which marker?")),
        },
        "preflight" => C::Preflight,
        "schedule_skip" => C::ScheduleSkip,
        "stop_recording" if body.confirm => C::StopRecording,
        "stop_recording" => return Err(("confirm", "Hold Stop for 1 second to stop recording")),
        _ => return Err(("command", "Unknown command")),
    })
}

type Answer = Response<Cursor<Vec<u8>>>;

fn with_header(r: Answer, name: &str, value: &str) -> Answer {
    match Header::from_bytes(name.as_bytes(), value.as_bytes()) {
        Ok(h) => r.with_header(h),
        Err(()) => r,
    }
}

fn answer(code: u16, content_type: &str, body: Vec<u8>) -> Answer {
    let r = Response::from_data(body).with_status_code(code);
    let r = with_header(r, "Content-Type", content_type);
    let r = with_header(r, "Cache-Control", "no-store");
    with_header(r, "X-Content-Type-Options", "nosniff")
}

fn json(code: u16, value: &impl Serialize) -> Answer {
    let body = serde_json::to_vec(value).unwrap_or_default();
    answer(code, "application/json; charset=utf-8", body)
}

fn error(code: u16, error: &str, message: &str) -> Answer {
    json(
        code,
        &ErrorBody {
            error,
            message,
            retry_after: None,
        },
    )
}

fn files_page() -> Answer {
    page_answer(FILES_PAGE)
}

fn clock_page() -> Answer {
    page_answer(CLOCK_PAGE)
}

fn page() -> Answer {
    page_answer(PAGE)
}

fn page_answer(html: &str) -> Answer {
    let r = answer(200, "text/html; charset=utf-8", html.as_bytes().to_vec());
    let r = with_header(
        r,
        "Content-Security-Policy",
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
         connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'",
    );
    with_header(r, "Referrer-Policy", "no-referrer")
}

struct Worker {
    requests: Sender<RemoteRequest>,
    status: StatusBoard,
    wake: WakeFn,
    pin: Option<String>,
    /// The share code and what it shares (FR-43).
    share: Option<(String, ShareBoard)>,
    lockout: Lockout,
}

impl Worker {
    fn handle(&mut self, mut req: Request) {
        let Some(from) = req.remote_addr().copied() else {
            let _ = req.respond(error(400, "request", "No sender address"));
            return;
        };
        let url = req.url().to_owned();
        let path = url.split(['?', '#']).next().unwrap_or("").to_owned();
        let method = req.method().clone();
        let commands = self.pin.is_some();
        let sharing = self.share.is_some();
        if sharing && path.starts_with("/files/") && method == Method::Get {
            self.download(req, &url, &path, from);
            return;
        }
        let resp = match (path.as_str(), &method) {
            ("/" | "/index.html", Method::Get | Method::Head) if commands => page(),
            ("/" | "/index.html", Method::Get | Method::Head) => {
                with_header(answer(303, "text/plain", Vec::new()), "Location", "/files")
            }
            ("/files", Method::Get | Method::Head) if sharing => files_page(),
            ("/clock", Method::Get | Method::Head) => clock_page(),
            ("/api/clock", Method::Get) => match self.auth_clock(&req, from.ip()) {
                Ok(()) => json(200, &self.status.get().clock),
                Err(r) => r,
            },
            ("/clock" | "/api/clock", _) => error(405, "method", "Method not allowed"),
            ("/api/files", Method::Get) if sharing => {
                match self.auth_share(&req, from.ip(), None) {
                    Ok(board) => answer(200, "application/json; charset=utf-8", list_json(&board)),
                    Err(r) => r,
                }
            }
            ("/api/status" | "/api/command", _) if !commands => error(404, "path", "Not found"),
            ("/api/status", Method::Get) => match self.auth(&req, from.ip()) {
                Ok(()) => json(200, &self.status.get()),
                Err(r) => r,
            },
            ("/api/command", Method::Post) => match self.auth(&req, from.ip()) {
                Ok(()) => self.command(&mut req, from),
                Err(r) => r,
            },
            ("/" | "/index.html" | "/api/status" | "/api/command", _) => {
                error(405, "method", "Method not allowed")
            }
            _ => error(404, "path", "Not found"),
        };
        if let Err(e) = req.respond(resp) {
            tracing::debug!("web remote: answer to {from}: {e}");
        }
    }

    /// A download (FR-43): the code from the query, then the list's file
    /// by its numbers; never a path from the request.
    fn download(&mut self, req: Request, url: &str, path: &str, from: SocketAddr) {
        let code = url
            .split_once('?')
            .map(|(_, q)| q.split('#').next().unwrap_or(""))
            .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("code=")))
            .map(str::to_owned);
        let board = match self.auth_share(&req, from.ip(), Some(code.as_deref().unwrap_or(""))) {
            Ok(b) => b,
            Err(r) => {
                let _ = req.respond(r);
                return;
            }
        };
        match parse_target(path) {
            Some(t) => crate::share::download(req, t, &board, from, error),
            None => {
                let _ = req.respond(error(404, "path", "Not found"));
            }
        }
    }

    /// Checks the lockout and the share code (from `given`, else the
    /// header); the same lockout as the PIN.
    fn auth_share(
        &mut self,
        req: &Request,
        ip: IpAddr,
        given: Option<&str>,
    ) -> std::result::Result<ShareBoard, Answer> {
        let Some((code, board)) = &self.share else {
            return Err(error(404, "path", "Not found"));
        };
        let (code, board) = (code.clone(), board.clone());
        let now = Instant::now();
        if let Some(left) = self.lockout.locked(ip, now) {
            return Err(locked(left));
        }
        let given = given.map(str::to_owned).or_else(|| {
            req.headers()
                .iter()
                .find(|h| h.field.equiv(SHARE_HEADER))
                .map(|h| h.value.as_str().to_owned())
        });
        match given.as_deref().map(clean_share_code) {
            None => Err(error(401, "code", "Share code needed")),
            Some(c) if c.is_empty() => Err(error(401, "code", "Share code needed")),
            Some(c) if c == code => {
                self.lockout.right(ip);
                Ok(board)
            }
            Some(_) => {
                tracing::info!("share: wrong code from {ip}");
                match self.lockout.wrong(ip, now) {
                    Some(left) => {
                        tracing::warn!("share: {ip} locked out after wrong codes");
                        Err(locked(left))
                    }
                    None => Err(error(401, "code", "Wrong share code")),
                }
            }
        }
    }

    /// The Clock page's check (FR-47): the PIN when one is sent (and the
    /// remote's commands are on), else the share code. Either reads the
    /// clock; neither changes anything here.
    fn auth_clock(&mut self, req: &Request, ip: IpAddr) -> std::result::Result<(), Answer> {
        let sent_pin = req.headers().iter().any(|h| h.field.equiv(PIN_HEADER));
        if self.pin.is_some() && (sent_pin || self.share.is_none()) {
            self.auth(req, ip)
        } else {
            self.auth_share(req, ip, None).map(|_| ())
        }
    }

    /// Checks the lockout and the PIN.
    fn auth(&mut self, req: &Request, ip: IpAddr) -> std::result::Result<(), Answer> {
        let now = Instant::now();
        if let Some(left) = self.lockout.locked(ip, now) {
            return Err(locked(left));
        }
        let Some(pin) = self.pin.clone() else {
            return Err(error(404, "path", "Not found"));
        };
        let given = req
            .headers()
            .iter()
            .find(|h| h.field.equiv(PIN_HEADER))
            .map(|h| h.value.as_str().trim());
        match given {
            None => Err(error(401, "pin", "PIN needed")),
            Some(p) if p == pin => {
                self.lockout.right(ip);
                Ok(())
            }
            Some(_) => {
                tracing::info!("web remote: wrong PIN from {ip}");
                match self.lockout.wrong(ip, now) {
                    Some(left) => {
                        tracing::warn!("web remote: {ip} locked out after wrong PINs");
                        Err(locked(left))
                    }
                    None => Err(error(401, "pin", "Wrong PIN")),
                }
            }
        }
    }

    fn command(&mut self, req: &mut Request, from: SocketAddr) -> Answer {
        if req.body_length().is_some_and(|n| n > MAX_BODY) {
            return error(413, "size", "Request too large");
        }
        let mut body = Vec::new();
        if req
            .as_reader()
            .take(MAX_BODY as u64 + 1)
            .read_to_end(&mut body)
            .is_err()
        {
            return error(400, "request", "Could not read the request");
        }
        if body.len() > MAX_BODY {
            return error(413, "size", "Request too large");
        }
        let parsed: CommandBody = match serde_json::from_slice(&body) {
            Ok(b) => b,
            Err(_) => return error(400, "json", "Not a valid command"),
        };
        match command_from(parsed) {
            Ok(command) => {
                tracing::debug!("web remote {from}: {command:?}");
                let request = RemoteRequest {
                    command,
                    from: RemoteSource::Web(from),
                };
                if self.requests.send(request).is_ok() {
                    (self.wake)();
                }
                answer(204, "text/plain", Vec::new())
            }
            Err((code, message)) => error(400, code, message),
        }
    }
}

fn locked(left: Duration) -> Answer {
    // Round up, so the page never says "0 s".
    let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    let r = json(
        429,
        &ErrorBody {
            error: "locked",
            message: "Too many wrong PINs",
            retry_after: Some(secs),
        },
    );
    with_header(r, "Retry-After", &secs.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins() {
        assert!(valid_pin("0042"));
        for bad in ["", "123", "12345", "12a4", " 123", "١٢٣٤"] {
            assert!(!valid_pin(bad), "{bad:?}");
        }
        for _ in 0..50 {
            assert!(valid_pin(&generate_pin()));
        }
    }

    #[test]
    fn shutdown_wakes_through_loopback() {
        let a = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert_eq!(wake_addr(a("0.0.0.0:8010")), a("127.0.0.1:8010"));
        assert_eq!(wake_addr(a("[::]:8010")), a("[::1]:8010"));
        assert_eq!(wake_addr(a("192.168.1.20:8010")), a("192.168.1.20:8010"));
    }

    #[test]
    fn every_command_name_maps() {
        for name in COMMAND_NAMES {
            let body = CommandBody {
                command: name.into(),
                name: Some("Intro".into()),
                confirm: true,
                song: None,
                bpm: Some(120.0),
                id: Some(1),
            };
            assert!(command_from(body).is_ok(), "{name}");
        }
    }
}
