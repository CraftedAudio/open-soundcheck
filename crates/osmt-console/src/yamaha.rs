// SPDX-License-Identifier: GPL-3.0-or-later

//! Yamaha TF, QL, CL, DM3 and DM7 over Yamaha's text control protocol
//! (TCP, port 49280) (FR-28).
//!
//! One request per line, ending in `\n`; channels are counted from 0. Paths
//! checked against the Bitfocus Companion Yamaha module's parameter lists
//! (docs/decisions.md):
//!
//! - `devinfo productname` → `OK devinfo productname "TF5"`
//! - `get MIXER:Current/InCh/Label/Name 0 0` → `OK get MIXER:Current/InCh/Label/Name 0 0 "Vocals"`
//!   (some sources show the reply without `get`; both are accepted). If a
//!   model refuses `Label/Name`, `MIXER:Current/InCh/Fader/Name` is used.
//! - `get MIXER:Current/InCh/Label/Color 0 0` → `… "Blue"`
//! - Errors start with `ERROR`; `NOTIFY` lines are ignored.
//!
//! Mix grab (FR-41, v0.6), sent once per channel when the user grabs;
//! paths and ranges are the same on TF, CL/QL, DM3 and DM7 (Companion
//! parameter lists, docs/decisions.md):
//!
//! - `get MIXER:Current/InCh/Fader/Level <ch> 0` → 0.01 dB, −32768 (off)
//!   to 1000 (+10 dB)
//! - `get MIXER:Current/InCh/Fader/On <ch> 0` → 0 (muted) or 1
//! - `get MIXER:Current/InCh/ToSt/Pan <ch> 0` → −63 (L) to 63 (R)
//!
//! The input channel count differs by model (TF 40, QL up to 64, CL up to
//! 72, DM3 16, DM7 120): channels are read until the console answers
//! `ERROR`, up to a limit from the model name.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use crate::colors::yamaha_color;
use crate::mix::{yamaha_fader_db, yamaha_pan, ChannelMix, ConsoleFader, ConsoleMixRead};
use crate::read::ConsoleRead;
use crate::{ConsoleChannel, ConsoleError};

/// The most input channels read from an unknown Yamaha model.
pub const YAMAHA_MAX_CHANNELS: u32 = 256;

const LABEL_NAME: &str = "MIXER:Current/InCh/Label/Name";
const FADER_NAME: &str = "MIXER:Current/InCh/Fader/Name";
const LABEL_COLOR: &str = "MIXER:Current/InCh/Label/Color";
const FADER_LEVEL: &str = "MIXER:Current/InCh/Fader/Level";
const FADER_ON: &str = "MIXER:Current/InCh/Fader/On";
const TO_ST_PAN: &str = "MIXER:Current/InCh/ToSt/Pan";

/// The scene memory a scene number belongs to, as the console names it in
/// its scene notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneBook {
    /// `MIXER:Lib/Scene` (CL, QL, DM7, Rivage).
    Lib,
    /// `scene_a` (TF, DM3, DM7).
    A,
    /// `scene_b` (TF, DM3, DM7).
    B,
}

impl SceneBook {
    fn word(self) -> &'static str {
        match self {
            SceneBook::Lib => "MIXER:Lib/Scene",
            SceneBook::A => "scene_a",
            SceneBook::B => "scene_b",
        }
    }

    fn parse(word: &str) -> Option<Self> {
        [SceneBook::Lib, SceneBook::A, SceneBook::B]
            .into_iter()
            .find(|b| b.word() == word)
    }
}

/// A scene number as the console writes it: `5`, or `1.00` on consoles
/// with sub-scenes (DM7, Rivage).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneNumber {
    /// The number × 100.
    pub hundredths: u32,
    /// Written with two decimals.
    pub decimal: bool,
}

impl SceneNumber {
    /// Parses `5` or `1.00` (up to 99999).
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Ok(n) = text.parse::<u32>() {
            return (n < 100_000).then_some(SceneNumber {
                hundredths: n * 100,
                decimal: false,
            });
        }
        let (whole, frac) = text.split_once('.')?;
        let whole: u32 = whole.parse().ok()?;
        if whole >= 100_000 || frac.is_empty() || frac.len() > 2 {
            return None;
        }
        let frac: u32 = format!("{frac:0<2}").parse().ok()?;
        Some(SceneNumber {
            hundredths: whole * 100 + frac,
            decimal: true,
        })
    }
}

impl std::fmt::Display for SceneNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.decimal {
            write!(f, "{}.{:02}", self.hundredths / 100, self.hundredths % 100)
        } else {
            write!(f, "{}", self.hundredths / 100)
        }
    }
}

/// Every request the Yamaha client can send: queries only (FR-28).
/// Channel numbers are 1-based here and sent 0-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YamahaQuery {
    /// `devinfo productname`: the model.
    ProductName,
    /// `devstatus runmode`: a keep-alive query.
    RunMode,
    /// `ssinfo_ex <book> <number>` (or `ssinfot_ex` when `timed`): a
    /// scene's name.
    SceneInfo {
        /// The console uses the `…t_ex` commands (DM7, Rivage).
        timed: bool,
        /// Scene memory.
        book: SceneBook,
        /// Scene number.
        number: SceneNumber,
    },
    /// `get MIXER:Current/InCh/Label/Name <ch-1> 0`.
    LabelName(u32),
    /// `get MIXER:Current/InCh/Fader/Name <ch-1> 0` (older paths).
    FaderName(u32),
    /// `get MIXER:Current/InCh/Label/Color <ch-1> 0`.
    LabelColor(u32),
    /// `get MIXER:Current/InCh/Fader/Level <ch-1> 0` (mix grab, FR-41).
    FaderLevel(u32),
    /// `get MIXER:Current/InCh/Fader/On <ch-1> 0` (mix grab, FR-41).
    FaderOn(u32),
    /// `get MIXER:Current/InCh/ToSt/Pan <ch-1> 0` (mix grab, FR-41).
    ToStPan(u32),
}

impl YamahaQuery {
    /// The request line, without the line ending.
    pub fn line(self) -> String {
        match self {
            YamahaQuery::ProductName => "devinfo productname".to_owned(),
            YamahaQuery::RunMode => "devstatus runmode".to_owned(),
            YamahaQuery::SceneInfo {
                timed,
                book,
                number,
            } => format!(
                "{} {} {number}",
                if timed { "ssinfot_ex" } else { "ssinfo_ex" },
                book.word()
            ),
            YamahaQuery::LabelName(n) => get_line(LABEL_NAME, n),
            YamahaQuery::FaderName(n) => get_line(FADER_NAME, n),
            YamahaQuery::LabelColor(n) => get_line(LABEL_COLOR, n),
            YamahaQuery::FaderLevel(n) => get_line(FADER_LEVEL, n),
            YamahaQuery::FaderOn(n) => get_line(FADER_ON, n),
            YamahaQuery::ToStPan(n) => get_line(TO_ST_PAN, n),
        }
    }

    /// The fixed requests (all but [`SceneInfo`](Self::SceneInfo), whose
    /// number comes from the console; use [`parse`](Self::parse) to check a
    /// line).
    pub fn all() -> Vec<YamahaQuery> {
        let mut v = vec![YamahaQuery::ProductName, YamahaQuery::RunMode];
        for n in 1..=YAMAHA_MAX_CHANNELS {
            v.extend([
                YamahaQuery::LabelName(n),
                YamahaQuery::FaderName(n),
                YamahaQuery::LabelColor(n),
                YamahaQuery::FaderLevel(n),
                YamahaQuery::FaderOn(n),
                YamahaQuery::ToStPan(n),
            ]);
        }
        v
    }

    /// The query a line was made from, if it is one ([`line`](Self::line)
    /// gives the same line back). Used to check that nothing else is sent.
    pub fn parse(line: &str) -> Option<YamahaQuery> {
        let w: Vec<&str> = line.split(' ').collect();
        let q = match w.as_slice() {
            ["devinfo", "productname"] => YamahaQuery::ProductName,
            ["devstatus", "runmode"] => YamahaQuery::RunMode,
            [cmd @ ("ssinfo_ex" | "ssinfot_ex"), book, number] => YamahaQuery::SceneInfo {
                timed: *cmd == "ssinfot_ex",
                book: SceneBook::parse(book)?,
                number: SceneNumber::parse(number)?,
            },
            ["get", path, x, "0"] => {
                let n = x.parse::<u32>().ok()?.checked_add(1)?;
                if n > YAMAHA_MAX_CHANNELS {
                    return None;
                }
                match *path {
                    LABEL_NAME => YamahaQuery::LabelName(n),
                    FADER_NAME => YamahaQuery::FaderName(n),
                    LABEL_COLOR => YamahaQuery::LabelColor(n),
                    FADER_LEVEL => YamahaQuery::FaderLevel(n),
                    FADER_ON => YamahaQuery::FaderOn(n),
                    TO_ST_PAN => YamahaQuery::ToStPan(n),
                    _ => return None,
                }
            }
            _ => return None,
        };
        (q.line() == line).then_some(q)
    }

    fn path(self) -> Option<(&'static str, u32)> {
        match self {
            YamahaQuery::LabelName(n) => Some((LABEL_NAME, n - 1)),
            YamahaQuery::FaderName(n) => Some((FADER_NAME, n - 1)),
            YamahaQuery::LabelColor(n) => Some((LABEL_COLOR, n - 1)),
            YamahaQuery::FaderLevel(n) => Some((FADER_LEVEL, n - 1)),
            YamahaQuery::FaderOn(n) => Some((FADER_ON, n - 1)),
            YamahaQuery::ToStPan(n) => Some((TO_ST_PAN, n - 1)),
            _ => None,
        }
    }
}

/// A scene recall the console announced: `NOTIFY sscurrent_ex <book>
/// <number>` (or `sscurrentt_ex`). Returns whether the `…t_ex` form was
/// used, the scene memory and the number.
pub(crate) fn parse_scene_notify(line: &str) -> Option<(bool, SceneBook, SceneNumber)> {
    let w = words(line);
    if !w.first()?.eq_ignore_ascii_case("NOTIFY") {
        return None;
    }
    let timed = match w.get(1)?.as_str() {
        "sscurrent_ex" => false,
        "sscurrentt_ex" => true,
        _ => return None,
    };
    Some((
        timed,
        SceneBook::parse(w.get(2)?)?,
        SceneNumber::parse(w.get(3)?)?,
    ))
}

fn get_line(path: &str, channel: u32) -> String {
    format!("get {path} {} 0", channel.saturating_sub(1))
}

/// The most input channels to read from a model (`TF5`, `QL1`, `CL5`,
/// `DM3`, `DM7`…), or [`YAMAHA_MAX_CHANNELS`] for an unknown one. Fewer are
/// read if the console answers `ERROR` sooner.
pub fn yamaha_channel_limit(model: Option<&str>) -> u32 {
    let m = model.unwrap_or("").trim().to_ascii_uppercase();
    if m.starts_with("TF") {
        40
    } else if m.starts_with("QL") {
        64
    } else if m.starts_with("CL") {
        72
    } else if m.starts_with("DM3") {
        16
    } else if m.starts_with("DM7") {
        120
    } else {
        YAMAHA_MAX_CHANNELS
    }
}

/// A console reply to one request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// `OK …` with the value (unquoted).
    Ok(String),
    /// `ERROR …`.
    Error(String),
}

/// Splits a line into words; `"…"` is one word (quotes removed, `\"` kept
/// as a quote).
pub(crate) fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut has_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '"' => {
                quoted = !quoted;
                has_word = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has_word {
                    out.push(std::mem::take(&mut cur));
                    has_word = false;
                }
            }
            c => {
                cur.push(c);
                has_word = true;
            }
        }
    }
    if has_word {
        out.push(cur);
    }
    out
}

/// Whether `line` answers `query`, and how.
pub(crate) fn match_reply(line: &str, query: YamahaQuery) -> Option<Reply> {
    let w = words(line);
    let status = w.first()?.to_ascii_uppercase();
    if status == "ERROR" {
        return Some(Reply::Error(line.trim().to_owned()));
    }
    if status != "OK" && status != "OKM" {
        return None; // NOTIFY and anything else
    }
    let mut rest = &w[1..];
    let skip = |rest: &mut &[String], word: &str| {
        if rest.first().map(String::as_str) == Some(word) {
            *rest = &rest[1..];
        }
    };
    match query.path() {
        None => match query {
            YamahaQuery::ProductName | YamahaQuery::RunMode => {
                // `OK devinfo productname <value>`, `OK devstatus runmode <value>`
                let (cmd, what) = if query == YamahaQuery::RunMode {
                    ("devstatus", "runmode")
                } else {
                    ("devinfo", "productname")
                };
                skip(&mut rest, cmd);
                (rest.first()?.as_str() == what).then(|| Reply::Ok(rest[1..].join(" ")))
            }
            YamahaQuery::SceneInfo {
                timed,
                book,
                number,
                ..
            } => {
                // `OK ssinfo_ex <book> <number> "<name>" …`
                skip(&mut rest, if timed { "ssinfot_ex" } else { "ssinfo_ex" });
                let [b, n, value @ ..] = rest else {
                    return None;
                };
                (b == book.word() && SceneNumber::parse(n) == Some(number))
                    .then(|| Reply::Ok(value.first().cloned().unwrap_or_default()))
            }
            _ => None,
        },
        Some((path, index)) => {
            if rest.first().map(String::as_str) == Some("get") {
                rest = &rest[1..];
            }
            let [p, x, _y, value @ ..] = rest else {
                return None;
            };
            (p == path && x.parse() == Ok(index)).then(|| Reply::Ok(value.join(" ")))
        }
    }
}

/// A TCP link to one console. Only [`YamahaLink::ask`] sends, and only
/// [`YamahaQuery`] lines.
struct YamahaLink {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
    peer: SocketAddr,
    timeout: Duration,
    line: String,
}

impl YamahaLink {
    fn open(peer: SocketAddr, timeout: Duration) -> Result<Self, ConsoleError> {
        let stream = match TcpStream::connect_timeout(&peer, timeout) {
            Ok(s) => s,
            Err(e) if e.kind() == ErrorKind::TimedOut => {
                return Err(ConsoleError::NoReply(peer.to_string()))
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_nodelay(true)?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok(YamahaLink {
            writer: stream,
            reader,
            peer,
            timeout,
            line: String::new(),
        })
    }

    /// Sends `query` and waits for its reply; `None` if none came in time.
    fn ask(&mut self, query: YamahaQuery) -> Result<Option<Reply>, ConsoleError> {
        let mut bytes = query.line().into_bytes();
        bytes.push(b'\n');
        self.writer.write_all(&bytes)?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.reader.get_ref().set_read_timeout(Some(left))?;
            self.line.clear();
            match self.reader.read_line(&mut self.line) {
                Ok(0) => {
                    return Err(ConsoleError::Protocol(
                        "the console closed the connection".into(),
                    ))
                }
                Ok(_) => {
                    if let Some(r) = match_reply(&self.line, query) {
                        return Ok(Some(r));
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Ok(None)
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn no_reply(&self) -> ConsoleError {
        ConsoleError::NoReply(self.peer.to_string())
    }
}

/// Reads a Yamaha console (see the module docs).
pub(crate) fn read_yamaha(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleRead, ConsoleError> {
    let mut link = YamahaLink::open(addr, timeout)?;
    let model = match link.ask(YamahaQuery::ProductName)? {
        Some(Reply::Ok(m)) if !m.trim().is_empty() => Some(m.trim().to_owned()),
        Some(_) => None,
        None => return Err(link.no_reply()),
    };
    let limit = yamaha_channel_limit(model.as_deref());
    let total = limit as usize;
    let mut use_fader_name = false;
    let mut channels = Vec::new();
    for n in 1..=limit {
        if !progress(channels.len(), total) {
            return Err(ConsoleError::Cancelled);
        }
        let q = if use_fader_name {
            YamahaQuery::FaderName(n)
        } else {
            YamahaQuery::LabelName(n)
        };
        let name = match link.ask(q)?.ok_or_else(|| link.no_reply())? {
            Reply::Ok(name) => name,
            Reply::Error(_) if n == 1 && !use_fader_name => {
                use_fader_name = true;
                match link
                    .ask(YamahaQuery::FaderName(1))?
                    .ok_or_else(|| link.no_reply())?
                {
                    Reply::Ok(name) => name,
                    Reply::Error(e) => {
                        return Err(ConsoleError::Protocol(format!(
                            "the console does not report channel names ({e})"
                        )))
                    }
                }
            }
            // Past the last input channel.
            Reply::Error(_) => break,
        };
        let color = match link.ask(YamahaQuery::LabelColor(n))? {
            Some(Reply::Ok(c)) => yamaha_color(&c),
            _ => None,
        };
        channels.push(ConsoleChannel {
            channel: n,
            name: name.trim().to_owned(),
            color,
        });
    }
    progress(channels.len(), channels.len());
    Ok(ConsoleRead { model, channels })
}

/// Reads every input channel's fader, on and pan from a Yamaha console
/// (FR-41), until the console answers `ERROR` past its last channel. A
/// channel that does not answer within `timeout` is `None`.
pub(crate) fn read_yamaha_mix(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleMixRead, ConsoleError> {
    let mut link = YamahaLink::open(addr, timeout)?;
    let model = match link.ask(YamahaQuery::ProductName)? {
        Some(Reply::Ok(m)) if !m.trim().is_empty() => Some(m.trim().to_owned()),
        Some(_) => None,
        None => return Err(link.no_reply()),
    };
    let limit = yamaha_channel_limit(model.as_deref());
    let total = limit as usize;
    let mut channels = Vec::new();
    for n in 1..=limit {
        if !progress(channels.len(), total) {
            return Err(ConsoleError::Cancelled);
        }
        let level = match link.ask(YamahaQuery::FaderLevel(n))? {
            Some(Reply::Ok(v)) => v,
            Some(Reply::Error(e)) if n == 1 => {
                return Err(ConsoleError::Protocol(format!(
                    "the console does not report fader levels ({e})"
                )))
            }
            // Past the last input channel.
            Some(Reply::Error(_)) => break,
            None => {
                channels.push(ChannelMix {
                    channel: n,
                    mix: None,
                });
                continue;
            }
        };
        let mut value = |q| -> Result<Option<i64>, ConsoleError> {
            Ok(match link.ask(q)? {
                Some(Reply::Ok(v)) => v.trim().parse().ok(),
                _ => None,
            })
        };
        let on = value(YamahaQuery::FaderOn(n))?;
        let pan = if on.is_some() {
            value(YamahaQuery::ToStPan(n))?
        } else {
            None
        };
        let mix = level
            .trim()
            .parse::<i64>()
            .ok()
            .zip(on.zip(pan))
            .and_then(|(l, (on, pan))| {
                ConsoleFader::new(yamaha_fader_db(l), yamaha_pan(pan), on == 0)
            });
        channels.push(ChannelMix { channel: n, mix });
    }
    progress(channels.len(), channels.len());
    Ok(ConsoleMixRead { model, channels })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_lines_count_channels_from_zero() {
        assert_eq!(
            YamahaQuery::LabelName(1).line(),
            "get MIXER:Current/InCh/Label/Name 0 0"
        );
        assert_eq!(
            YamahaQuery::LabelColor(16).line(),
            "get MIXER:Current/InCh/Label/Color 15 0"
        );
        assert_eq!(
            YamahaQuery::FaderName(3).line(),
            "get MIXER:Current/InCh/Fader/Name 2 0"
        );
        assert_eq!(YamahaQuery::ProductName.line(), "devinfo productname");
        assert_eq!(
            YamahaQuery::FaderLevel(1).line(),
            "get MIXER:Current/InCh/Fader/Level 0 0"
        );
        assert_eq!(
            YamahaQuery::FaderOn(40).line(),
            "get MIXER:Current/InCh/Fader/On 39 0"
        );
        assert_eq!(
            YamahaQuery::ToStPan(2).line(),
            "get MIXER:Current/InCh/ToSt/Pan 1 0"
        );
        let q = YamahaQuery::SceneInfo {
            timed: true,
            book: SceneBook::A,
            number: SceneNumber::parse("1.5").unwrap(),
        };
        assert_eq!(q.line(), "ssinfot_ex scene_a 1.50");
    }

    #[test]
    fn queries_parse_back_and_nothing_else_does() {
        for q in YamahaQuery::all() {
            assert_eq!(YamahaQuery::parse(&q.line()), Some(q), "{}", q.line());
        }
        for bad in [
            "set MIXER:Current/InCh/Label/Name 0 0 \"x\"",
            "ssrecall_ex MIXER:Lib/Scene 5",
            "scpmode keepalive 10000",
            "set MIXER:Current/InCh/Fader/Level 0 0 0",
            "get MIXER:Current/InCh/Fader/Level 0 1",
            "get MIXER:Current/StInCh/Fader/Level 0 0",
            "get MIXER:Current/InCh/Label/Name 256 0",
            "ssinfo_ex MIXER:Lib/Scene 5 extra",
            "devinfo productname ",
        ] {
            assert_eq!(YamahaQuery::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn scene_notifications() {
        let n5 = SceneNumber::parse("5").unwrap();
        assert_eq!(
            parse_scene_notify("NOTIFY sscurrent_ex MIXER:Lib/Scene 5"),
            Some((false, SceneBook::Lib, n5))
        );
        assert_eq!(
            parse_scene_notify("NOTIFY sscurrentt_ex scene_b 2.00 modified\r\n")
                .map(|t| t.2.to_string()),
            Some("2.00".into())
        );
        assert_eq!(
            parse_scene_notify("NOTIFY set MIXER:Current/InCh/Fader/Level 0 0 1"),
            None
        );
        assert_eq!(
            parse_scene_notify("OK sscurrent_ex MIXER:Lib/Scene 5"),
            None
        );
        let q = YamahaQuery::SceneInfo {
            timed: false,
            book: SceneBook::Lib,
            number: n5,
        };
        assert_eq!(
            match_reply("OK ssinfo_ex MIXER:Lib/Scene 5 \"Verse\" \"comment\"", q),
            Some(Reply::Ok("Verse".into()))
        );
        assert_eq!(match_reply("OK ssinfo_ex MIXER:Lib/Scene 6 \"x\"", q), None);
        assert_eq!(
            match_reply("OK devstatus runmode \"normal\"", YamahaQuery::RunMode),
            Some(Reply::Ok("normal".into()))
        );
    }

    #[test]
    fn replies_with_and_without_get() {
        let q = YamahaQuery::LabelName(1);
        for line in [
            "OK get MIXER:Current/InCh/Label/Name 0 0 \"Lead Vox\"\n",
            "OK MIXER:Current/InCh/Label/Name 0 0 \"Lead Vox\"\r\n",
            "OKm get MIXER:Current/InCh/Label/Name 0 0 \"Lead Vox\"",
        ] {
            assert_eq!(
                match_reply(line, q),
                Some(Reply::Ok("Lead Vox".into())),
                "{line}"
            );
        }
        assert_eq!(
            match_reply("OK get MIXER:Current/InCh/Label/Name 1 0 \"x\"", q),
            None,
            "other channel"
        );
        assert_eq!(
            match_reply("NOTIFY set MIXER:Current/InCh/Label/Name 0 0 \"x\"", q),
            None
        );
        assert!(matches!(
            match_reply(
                "ERROR get MIXER:Current/InCh/Label/Name 0 0 UnknownAddress",
                q
            ),
            Some(Reply::Error(_))
        ));
        assert_eq!(
            match_reply("OK get MIXER:Current/InCh/Label/Name 0 0 \"\"", q),
            Some(Reply::Ok(String::new()))
        );
        assert_eq!(
            match_reply("OK devinfo productname \"TF5\"", YamahaQuery::ProductName),
            Some(Reply::Ok("TF5".into()))
        );
        assert_eq!(
            match_reply("OK productname DM7", YamahaQuery::ProductName),
            Some(Reply::Ok("DM7".into()))
        );
    }

    #[test]
    fn quoted_words() {
        assert_eq!(
            words(r#"OK get A 0 0 "Kick \"In\"" "#),
            ["OK", "get", "A", "0", "0", "Kick \"In\""]
        );
        assert_eq!(words("a  \"\" b"), ["a", "", "b"]);
    }

    #[test]
    fn channel_limits_by_model() {
        assert_eq!(yamaha_channel_limit(Some("TF5")), 40);
        assert_eq!(yamaha_channel_limit(Some("ql1")), 64);
        assert_eq!(yamaha_channel_limit(Some("CL5")), 72);
        assert_eq!(yamaha_channel_limit(Some("DM3 Standard")), 16);
        assert_eq!(yamaha_channel_limit(Some("DM7")), 120);
        assert_eq!(yamaha_channel_limit(None), YAMAHA_MAX_CHANNELS);
    }
}
