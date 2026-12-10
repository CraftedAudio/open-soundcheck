// SPDX-License-Identifier: GPL-3.0-or-later

//! Sharing bounces and show reports to phones (FR-43, NFR-13).
//!
//! - **Share code.** 6 characters from letters and digits without
//!   look-alikes ([`SHARE_ALPHABET`]), separate from the remote's PIN. It
//!   opens only the Files page, its list and its downloads: never a
//!   command (the command API checks the PIN only).
//! - **Only listed files.** The app publishes a [`ShareList`] on the
//!   [`ShareBoard`]; a download names a list version, a group and an index,
//!   all numbers. A path in a request is never opened: anything else in
//!   the URL is ignored or refused. `.part` files are never served.
//! - **Never while recording.** The list is empty and downloads are refused
//!   while recording; a download running when Record is pressed is cut off
//!   at its next block.
//! - **Downloads** run on their own threads (at most [`MAX_DOWNLOADS`] at
//!   once), so the remote's page and commands keep answering. Each is
//!   logged with the address, for the app's messages.
//! - **All** of a bounce folder is one zip, stored (not compressed): the
//!   files' CRCs are computed first, so the zip has its exact length and
//!   needs no data descriptors.

use std::collections::hash_map::RandomState;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufReader, Read};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::SystemTime;

use serde::Serialize;
use tiny_http::{Header, Request, Response, StatusCode};

/// Header carrying the share code for the list API.
pub const SHARE_HEADER: &str = "X-OSMT-SHARE";
/// Length of a share code.
pub const SHARE_CODE_LEN: usize = 6;
/// Characters of a share code: no I, L, O, 0 or 1.
pub const SHARE_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";
/// Downloads running at once; more are refused (503) until one ends.
pub const MAX_DOWNLOADS: usize = 4;
/// The Files page.
pub const FILES_PAGE: &str = include_str!("files.html");

/// Largest zip offered for "All" (no Zip64): just under 4 GiB.
const MAX_ZIP: u64 = u32::MAX as u64 - (1 << 20);
/// Bytes read per step of a download.
const CHUNK: usize = 64 * 1024;

/// A random share code.
pub fn generate_share_code() -> String {
    let alphabet = SHARE_ALPHABET.as_bytes();
    let mut h = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    h.write_u128(nanos);
    let mut v = h.finish();
    let mut out = String::with_capacity(SHARE_CODE_LEN);
    for _ in 0..SHARE_CODE_LEN {
        out.push(char::from(alphabet[(v % alphabet.len() as u64) as usize]));
        v /= alphabet.len() as u64;
    }
    out
}

/// A typed code in its stored form: trimmed, upper case.
pub fn clean_share_code(code: &str) -> String {
    code.trim().to_ascii_uppercase()
}

/// Whether `code` (any case) is a valid share code.
pub fn valid_share_code(code: &str) -> bool {
    let c = clean_share_code(code);
    c.len() == SHARE_CODE_LEN && c.bytes().all(|b| SHARE_ALPHABET.as_bytes().contains(&b))
}

/// The Files page link with the code after `#`, for the QR code (the part
/// after `#` never reaches the network).
pub fn files_url(ip: IpAddr, port: u16, code: &str) -> String {
    format!(
        "{}/files#code={}",
        crate::phone_address(ip, port),
        clean_share_code(code)
    )
}

/// What a group of shared files is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareKind {
    /// A bounce folder (`Exports/Mix …`).
    Bounce,
    /// Show reports (`Reports/`).
    Report,
}

/// One file offered for download.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedFile {
    /// Name shown and used for the download.
    pub name: String,
    /// Where it is; never sent to the phone.
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// Length in seconds, for audio.
    pub length_s: Option<f64>,
}

/// A bounce folder or the reports.
#[derive(Debug, Clone, PartialEq)]
pub struct ShareGroup {
    /// Bounce or report.
    pub kind: ShareKind,
    /// The folder's name (`Mix 2026-12-05 23-12`) or `Show reports`.
    pub name: String,
    /// Its files, in the order shown.
    pub files: Vec<SharedFile>,
}

impl ShareGroup {
    /// Whether "All" can be offered: a bounce of more than one file whose
    /// zip stays under 4 GiB.
    pub fn zip_ok(&self) -> bool {
        self.kind == ShareKind::Bounce
            && self.files.len() > 1
            && self.files.len() < usize::from(u16::MAX)
            && zip_size(self) <= MAX_ZIP
    }
}

/// Everything offered, newest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShareList {
    /// Groups, newest first.
    pub groups: Vec<ShareGroup>,
}

/// A download, for the app's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareDownload {
    /// Who downloaded.
    pub from: SocketAddr,
    /// What: a file name, or `<folder>.zip`.
    pub what: String,
    /// Whether it was sent completely (false: cut off or failed).
    pub complete: bool,
}

#[derive(Debug, Default)]
struct Inner {
    list: RwLock<(u64, ShareList)>,
    recording: AtomicBool,
    active: AtomicUsize,
    log: Mutex<Vec<ShareDownload>>,
}

/// What the app shares, read by the server (cheap to clone).
#[derive(Debug, Clone, Default)]
pub struct ShareBoard(Arc<Inner>);

impl ShareBoard {
    /// An empty board.
    pub fn new() -> Self {
        Self::default()
    }

    /// Publishes the list. Its version changes when the list does, so a
    /// download link from an older list gets nothing rather than another
    /// file.
    pub fn set_list(&self, list: ShareList) {
        let mut l = self.0.list.write().unwrap_or_else(PoisonError::into_inner);
        if l.1 != list {
            *l = (l.0 + 1, list);
        }
    }

    /// The list and its version.
    pub fn list(&self) -> (u64, ShareList) {
        self.0
            .list
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Recording: refuses downloads and cuts running ones off (NFR-13).
    pub fn set_recording(&self, on: bool) {
        self.0.recording.store(on, Ordering::SeqCst);
    }

    /// Whether downloads are refused.
    pub fn recording(&self) -> bool {
        self.0.recording.load(Ordering::SeqCst)
    }

    /// Downloads running now.
    pub fn active(&self) -> usize {
        self.0.active.load(Ordering::SeqCst)
    }

    /// Downloads that ended since the last call.
    pub fn take_log(&self) -> Vec<ShareDownload> {
        std::mem::take(&mut *self.0.log.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn log(&self, d: ShareDownload) {
        self.0
            .log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(d);
    }
}

// ------------------------------------------------------------------ JSON

#[derive(Serialize)]
struct FileJson<'a> {
    name: &'a str,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    length_s: Option<f64>,
    url: String,
}

#[derive(Serialize)]
struct GroupJson<'a> {
    kind: ShareKind,
    name: &'a str,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    zip: Option<String>,
    files: Vec<FileJson<'a>>,
}

#[derive(Serialize)]
struct ListJson<'a> {
    recording: bool,
    groups: Vec<GroupJson<'a>>,
}

/// The list as the Files page reads it (`GET /api/files`): empty while
/// recording. Download URLs need `?code=` added.
pub(crate) fn list_json(board: &ShareBoard) -> Vec<u8> {
    let recording = board.recording();
    let (version, list) = board.list();
    let groups = if recording {
        Vec::new()
    } else {
        list.groups
            .iter()
            .enumerate()
            .map(|(g, group)| GroupJson {
                kind: group.kind,
                name: &group.name,
                size: group.files.iter().map(|f| f.size).sum(),
                zip: group
                    .zip_ok()
                    .then(|| format!("/files/{version}/{g}/all/{}.zip", url_name(&group.name))),
                files: group
                    .files
                    .iter()
                    .enumerate()
                    .map(|(i, f)| FileJson {
                        name: &f.name,
                        size: f.size,
                        length_s: f.length_s,
                        url: format!("/files/{version}/{g}/{i}/{}", url_name(&f.name)),
                    })
                    .collect(),
            })
            .collect()
    };
    serde_json::to_vec(&ListJson { recording, groups }).unwrap_or_default()
}

/// Percent-encodes a name for the cosmetic last part of a download URL
/// (the server ignores it; browsers use it as the file name).
fn url_name(name: &str) -> String {
    let mut o = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(char::from(b));
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

// -------------------------------------------------------------- download

/// What a download URL asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    File {
        version: u64,
        group: usize,
        index: usize,
    },
    Zip {
        version: u64,
        group: usize,
    },
}

/// Parses `/files/<version>/<group>/<index|all>/<name>`: numbers only; the
/// name is ignored. `None` for anything else.
pub(crate) fn parse_target(path: &str) -> Option<Target> {
    let rest = path.strip_prefix("/files/")?;
    let mut parts = rest.splitn(4, '/');
    let num = |s: Option<&str>| -> Option<u64> {
        let s = s?;
        (!s.is_empty() && s.len() <= 19 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let version = num(parts.next())?;
    let group = usize::try_from(num(parts.next())?).ok()?;
    let which = parts.next()?;
    // The cosmetic name must be there (browsers save under it).
    parts.next().filter(|n| !n.is_empty())?;
    if which == "all" {
        Some(Target::Zip { version, group })
    } else {
        let index = usize::try_from(num(Some(which))?).ok()?;
        Some(Target::File {
            version,
            group,
            index,
        })
    }
}

type Answer = Response<io::Cursor<Vec<u8>>>;

/// Serves a download on its own thread, or answers at once with an error.
/// `error` builds the JSON error answers of the web server.
pub(crate) fn download(
    req: Request,
    target: Target,
    board: &ShareBoard,
    from: SocketAddr,
    error: fn(u16, &str, &str) -> Answer,
) {
    let refuse = |req: Request, a: Answer| {
        let _ = req.respond(a);
    };
    if board.recording() {
        return refuse(
            req,
            error(
                409,
                "recording",
                "Recording: downloads are paused until it stops",
            ),
        );
    }
    let (version, list) = board.list();
    let (v, g) = match target {
        Target::File { version, group, .. } | Target::Zip { version, group } => (version, group),
    };
    if v != version {
        return refuse(req, error(410, "list", "The list changed: reload the page"));
    }
    let Some(group) = list.groups.get(g).cloned() else {
        return refuse(req, error(404, "path", "Not found"));
    };
    let job = match target {
        Target::File { index, .. } => match group.files.get(index) {
            Some(f) if !is_part(f) => Job::File(f.clone()),
            _ => return refuse(req, error(404, "path", "Not found")),
        },
        Target::Zip { .. } => {
            if !group.zip_ok() || group.files.iter().any(is_part) {
                return refuse(req, error(404, "path", "Not found"));
            }
            Job::Zip(group)
        }
    };
    // Count the download before the thread starts, so a burst of requests
    // cannot pass the limit.
    let inner = &board.0;
    if inner
        .active
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < MAX_DOWNLOADS).then_some(n + 1)
        })
        .is_err()
    {
        return refuse(
            req,
            error(503, "busy", "Too many downloads at once: try again"),
        );
    }
    let job_board = board.clone();
    let spawned = std::thread::Builder::new()
        .name("osmt-share-download".into())
        .spawn(move || {
            let board = job_board;
            let what = job.name();
            let complete = job.serve(req, &board, error);
            board.0.active.fetch_sub(1, Ordering::SeqCst);
            if complete {
                tracing::info!("share: {what} downloaded by {from}");
            } else {
                tracing::info!("share: download of {what} by {from} did not finish");
            }
            board.log(ShareDownload {
                from,
                what,
                complete,
            });
        });
    if let Err(e) = spawned {
        board.0.active.fetch_sub(1, Ordering::SeqCst);
        tracing::warn!("share: download thread: {e}");
    }
}

fn is_part(f: &SharedFile) -> bool {
    f.path.extension().is_some_and(|e| e == "part") || f.name.ends_with(".part")
}

enum Job {
    File(SharedFile),
    Zip(ShareGroup),
}

impl Job {
    fn name(&self) -> String {
        match self {
            Job::File(f) => f.name.clone(),
            Job::Zip(g) => format!("{}.zip", g.name),
        }
    }

    /// Sends the download; whether it was sent completely.
    fn serve(self, req: Request, board: &ShareBoard, error: fn(u16, &str, &str) -> Answer) -> bool {
        let name = self.name();
        let (reader, len, mime): (Box<dyn Read + Send>, u64, &str) = match self {
            Job::File(f) => match File::open(&f.path).and_then(|file| {
                let len = file.metadata()?.len();
                Ok((file, len))
            }) {
                Ok((file, len)) => (Box::new(BufReader::new(file)), len, mime_of(&f.name)),
                Err(_) => {
                    let _ = req.respond(error(404, "gone", "The file is no longer there"));
                    return false;
                }
            },
            Job::Zip(g) => match ZipStream::new(&g, board) {
                Ok(z) => {
                    let len = z.len;
                    (Box::new(z), len, "application/zip")
                }
                Err(_) => {
                    let _ = req.respond(error(404, "gone", "A file is no longer there"));
                    return false;
                }
            },
        };
        let body = Guarded {
            inner: reader,
            board: board.clone(),
            left: len,
        };
        let mut headers = vec![
            header("Content-Type", mime),
            header("Content-Disposition", &disposition(&name)),
            header("Cache-Control", "no-store"),
            header("X-Content-Type-Options", "nosniff"),
        ];
        headers.retain(Option::is_some);
        let resp = Response::new(
            StatusCode(200),
            headers.into_iter().flatten().collect(),
            body,
            usize::try_from(len).ok(),
            None,
        )
        // Always send Content-Length (tiny_http would switch large bodies
        // to chunked encoding), so phones show the download's progress.
        .with_chunked_threshold(usize::MAX);
        req.respond(resp).is_ok() && !board.recording()
    }
}

fn header(name: &str, value: &str) -> Option<Header> {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()
}

fn mime_of(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    match lower.rsplit_once('.').map(|(_, e)| e) {
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("wav") => "audio/wav",
        Some("html") => "text/html; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// `attachment; filename="…"; filename*=UTF-8''…`.
fn disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "attachment; filename=\"{ascii}\"; filename*=UTF-8''{}",
        url_name(name)
    )
}

/// A download body that stops when recording starts (NFR-13) and never
/// sends more than its length.
struct Guarded {
    inner: Box<dyn Read + Send>,
    board: ShareBoard,
    left: u64,
}

impl Read for Guarded {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.board.recording() {
            return Err(io::Error::other("recording started: download cut off"));
        }
        if self.left == 0 {
            return Ok(0);
        }
        let want = buf
            .len()
            .min(CHUNK)
            .min(usize::try_from(self.left).unwrap_or(CHUNK));
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            // Shorter than announced (the file shrank): end the connection
            // rather than send a wrong length.
            return Err(io::Error::other("file ended early"));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

// ------------------------------------------------------------------- zip

/// Size of the stored zip of `g`.
fn zip_size(g: &ShareGroup) -> u64 {
    let names: u64 = g.files.iter().map(|f| f.name.len() as u64).sum();
    let data: u64 = g.files.iter().map(|f| f.size).sum();
    let n = g.files.len() as u64;
    n * 30 + names + data + n * 46 + names + 22
}

/// A stored zip of a group, read as a stream: local header and data for
/// each file, then the central directory.
struct ZipStream {
    entries: Vec<Entry>,
    /// Bytes waiting to be sent (headers, directory).
    pending: io::Cursor<Vec<u8>>,
    /// The entry whose data is being sent.
    next: usize,
    file: Option<(Box<dyn Read + Send>, u64)>,
    /// Whether the directory has been queued.
    finished: bool,
    len: u64,
}

struct Entry {
    path: PathBuf,
    name: String,
    size: u32,
    crc: u32,
    offset: u32,
    time: u16,
    date: u16,
}

impl ZipStream {
    /// Reads every file once for its CRC (cut off if recording starts).
    fn new(g: &ShareGroup, board: &ShareBoard) -> io::Result<Self> {
        let mut entries = Vec::with_capacity(g.files.len());
        let mut offset = 0u64;
        for f in &g.files {
            let file = File::open(&f.path)?;
            let meta = file.metadata()?;
            let size = u32::try_from(meta.len()).map_err(|_| io::Error::other("file too large"))?;
            let mut r = BufReader::with_capacity(CHUNK, file);
            let mut crc = Crc32::new();
            let mut buf = vec![0u8; CHUNK];
            let mut read = 0u64;
            loop {
                if board.recording() {
                    return Err(io::Error::other("recording started"));
                }
                let n = r.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                crc.update(&buf[..n]);
                read += n as u64;
            }
            if read != u64::from(size) {
                return Err(io::Error::other("file changed while reading"));
            }
            let (time, date) = dos_time(meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            entries.push(Entry {
                path: f.path.clone(),
                name: f.name.clone(),
                size,
                crc: crc.finish(),
                offset: u32::try_from(offset).map_err(|_| io::Error::other("zip too large"))?,
                time,
                date,
            });
            offset += 30 + f.name.len() as u64 + u64::from(size);
        }
        let dir: u64 = entries.iter().map(|e| 46 + e.name.len() as u64).sum();
        let len = offset + dir + 22;
        if len > MAX_ZIP {
            return Err(io::Error::other("zip too large"));
        }
        Ok(ZipStream {
            entries,
            pending: io::Cursor::new(Vec::new()),
            next: 0,
            file: None,
            finished: false,
            len,
        })
    }

    /// Queues the next header or the directory; false when all is sent.
    fn advance(&mut self) -> io::Result<bool> {
        if let Some(e) = self.entries.get(self.next) {
            self.pending = io::Cursor::new(local_header(e));
            let f = File::open(&e.path)?;
            self.file = Some((
                Box::new(BufReader::with_capacity(CHUNK, f)),
                u64::from(e.size),
            ));
            self.next += 1;
            return Ok(true);
        }
        if !self.finished {
            self.finished = true;
            self.pending = io::Cursor::new(directory(&self.entries));
            return Ok(true);
        }
        Ok(false)
    }
}

impl Read for ZipStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.pending.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            if let Some((f, left)) = &mut self.file {
                if *left > 0 {
                    let want = buf.len().min(usize::try_from(*left).unwrap_or(buf.len()));
                    let n = f.read(&mut buf[..want])?;
                    if n == 0 {
                        return Err(io::Error::other("file ended early"));
                    }
                    *left -= n as u64;
                    return Ok(n);
                }
                self.file = None;
            }
            if !self.advance()? {
                return Ok(0);
            }
        }
    }
}

/// UTF-8 file names.
const ZIP_FLAGS: u16 = 0x0800;

fn local_header(e: &Entry) -> Vec<u8> {
    let mut b = Vec::with_capacity(30 + e.name.len());
    put32(&mut b, 0x0403_4b50);
    put16(&mut b, 20); // version needed
    put16(&mut b, ZIP_FLAGS);
    put16(&mut b, 0); // stored
    put16(&mut b, e.time);
    put16(&mut b, e.date);
    put32(&mut b, e.crc);
    put32(&mut b, e.size);
    put32(&mut b, e.size);
    put16(&mut b, e.name.len() as u16);
    put16(&mut b, 0); // extra
    b.extend_from_slice(e.name.as_bytes());
    b
}

fn directory(entries: &[Entry]) -> Vec<u8> {
    let mut b = Vec::new();
    let start = entries
        .last()
        .map_or(0, |e| e.offset + 30 + e.name.len() as u32 + e.size);
    for e in entries {
        put32(&mut b, 0x0201_4b50);
        put16(&mut b, 20); // made by
        put16(&mut b, 20); // needed
        put16(&mut b, ZIP_FLAGS);
        put16(&mut b, 0);
        put16(&mut b, e.time);
        put16(&mut b, e.date);
        put32(&mut b, e.crc);
        put32(&mut b, e.size);
        put32(&mut b, e.size);
        put16(&mut b, e.name.len() as u16);
        put16(&mut b, 0); // extra
        put16(&mut b, 0); // comment
        put16(&mut b, 0); // disk
        put16(&mut b, 0); // internal attributes
        put32(&mut b, 0); // external attributes
        put32(&mut b, e.offset);
        b.extend_from_slice(e.name.as_bytes());
    }
    let size = b.len() as u32;
    put32(&mut b, 0x0605_4b50);
    put16(&mut b, 0);
    put16(&mut b, 0);
    put16(&mut b, entries.len() as u16);
    put16(&mut b, entries.len() as u16);
    put32(&mut b, size);
    put32(&mut b, start);
    put16(&mut b, 0); // comment
    b
}

fn put16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

/// MS-DOS time and date (UTC) of `t`, as zip stores them; 1980-01-01 for
/// earlier times.
fn dos_time(t: SystemTime) -> (u16, u16) {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    if !(1980..=2107).contains(&year) {
        return (0, (1 << 5) | 1);
    }
    let time = ((rem / 3600) << 11) | (((rem / 60) % 60) << 5) | ((rem % 60) / 2);
    let date = (((year - 1980) as u64) << 9) | ((month as u64) << 5) | day as u64;
    (time as u16, date as u16)
}

/// CRC-32 (IEEE), as zip uses it.
struct Crc32 {
    table: [u32; 256],
    value: u32,
}

impl Crc32 {
    fn new() -> Self {
        let mut table = [0u32; 256];
        for (i, t) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *t = c;
        }
        Crc32 {
            table,
            value: 0xFFFF_FFFF,
        }
    }

    fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.value =
                self.table[((self.value ^ u32::from(b)) & 0xFF) as usize] ^ (self.value >> 8);
        }
    }

    fn finish(&self) -> u32 {
        self.value ^ 0xFFFF_FFFF
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        for _ in 0..50 {
            let c = generate_share_code();
            assert!(valid_share_code(&c), "{c}");
            assert!(!c.contains(['I', 'L', 'O', '0', '1']));
        }
        assert!(valid_share_code(" abc234 "));
        for bad in ["", "ABC23", "ABC2345", "ABCD1E", "ABCDOE", "ÄBC234"] {
            assert!(!valid_share_code(bad), "{bad:?}");
        }
        assert_eq!(clean_share_code(" k7m2qx "), "K7M2QX");
        assert_eq!(
            files_url("192.168.1.20".parse().unwrap(), 8010, "k7m2qx"),
            "http://192.168.1.20:8010/files#code=K7M2QX"
        );
    }

    #[test]
    fn targets_are_numbers_only() {
        assert_eq!(
            parse_target("/files/3/0/2/01%20Opener.mp3"),
            Some(Target::File {
                version: 3,
                group: 0,
                index: 2
            })
        );
        assert_eq!(
            parse_target("/files/3/1/all/Mix.zip"),
            Some(Target::Zip {
                version: 3,
                group: 1
            })
        );
        for bad in [
            "/files",
            "/files/",
            "/files/3/0/2",
            "/files/3/0/2/",
            "/files/../0/2/x",
            "/files/3/../2/x",
            "/files/3/0/..%2F..%2Fsession.json/x",
            "/files/3/0/%2e%2e/x",
            "/files/3/0/-1/x",
            "/files/3/0/+1/x",
            "/files/3/0/C:%5Cx/x",
            "/files/a/0/1/x",
            "/files/99999999999999999999/0/1/x",
            "/files//0/1/x",
        ] {
            assert_eq!(parse_target(bad), None, "{bad}");
        }
    }

    #[test]
    fn crc_and_dos_time() {
        let mut c = Crc32::new();
        c.update(b"123456789");
        assert_eq!(c.finish(), 0xCBF4_3926);
        // 2026-12-05 23:12:40 UTC.
        let t = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_796_512_360);
        let (time, date) = dos_time(t);
        assert_eq!(date >> 9, 2026 - 1980);
        assert_eq!((date >> 5) & 0xF, 12);
        assert_eq!(date & 0x1F, 5);
        assert_eq!(time >> 11, 23);
        assert_eq!((time >> 5) & 0x3F, 12);
        assert_eq!((time & 0x1F) * 2, 40);
        assert_eq!(dos_time(SystemTime::UNIX_EPOCH), (0, 0x21));
    }

    #[test]
    fn names_and_disposition() {
        assert_eq!(url_name("01 Opener/é.mp3"), "01%20Opener%2F%C3%A9.mp3");
        assert_eq!(
            disposition("01 \"Hé\".mp3"),
            "attachment; filename=\"01 _H__.mp3\"; filename*=UTF-8''01%20%22H%C3%A9%22.mp3"
        );
        assert_eq!(mime_of("A.MP3"), "audio/mpeg");
        assert_eq!(mime_of("x.html"), "text/html; charset=utf-8");
    }
}
