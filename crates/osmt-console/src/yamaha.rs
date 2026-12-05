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
//! The input channel count differs by model (TF 40, QL up to 64, CL up to
//! 72, DM3 16, DM7 120): channels are read until the console answers
//! `ERROR`, up to a limit from the model name.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use crate::colors::yamaha_color;
use crate::read::ConsoleRead;
use crate::{ConsoleChannel, ConsoleError};

/// The most input channels read from an unknown Yamaha model.
pub const YAMAHA_MAX_CHANNELS: u32 = 256;

const LABEL_NAME: &str = "MIXER:Current/InCh/Label/Name";
const FADER_NAME: &str = "MIXER:Current/InCh/Fader/Name";
const LABEL_COLOR: &str = "MIXER:Current/InCh/Label/Color";

/// Every request the Yamaha client can send: queries only (FR-28).
/// Channel numbers are 1-based here and sent 0-based.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YamahaQuery {
    /// `devinfo productname`: the model.
    ProductName,
    /// `get MIXER:Current/InCh/Label/Name <ch-1> 0`.
    LabelName(u32),
    /// `get MIXER:Current/InCh/Fader/Name <ch-1> 0` (older paths).
    FaderName(u32),
    /// `get MIXER:Current/InCh/Label/Color <ch-1> 0`.
    LabelColor(u32),
}

impl YamahaQuery {
    /// The request line, without the line ending.
    pub fn line(self) -> String {
        match self {
            YamahaQuery::ProductName => "devinfo productname".to_owned(),
            YamahaQuery::LabelName(n) => get_line(LABEL_NAME, n),
            YamahaQuery::FaderName(n) => get_line(FADER_NAME, n),
            YamahaQuery::LabelColor(n) => get_line(LABEL_COLOR, n),
        }
    }

    /// Every request on the list (for checks that nothing else is sent).
    pub fn all() -> Vec<YamahaQuery> {
        let mut v = vec![YamahaQuery::ProductName];
        for n in 1..=YAMAHA_MAX_CHANNELS {
            v.extend([
                YamahaQuery::LabelName(n),
                YamahaQuery::FaderName(n),
                YamahaQuery::LabelColor(n),
            ]);
        }
        v
    }

    fn path(self) -> Option<(&'static str, u32)> {
        match self {
            YamahaQuery::ProductName => None,
            YamahaQuery::LabelName(n) => Some((LABEL_NAME, n - 1)),
            YamahaQuery::FaderName(n) => Some((FADER_NAME, n - 1)),
            YamahaQuery::LabelColor(n) => Some((LABEL_COLOR, n - 1)),
        }
    }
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
enum Reply {
    /// `OK …` with the value (unquoted).
    Ok(String),
    /// `ERROR …`.
    Error(String),
}

/// Splits a line into words; `"…"` is one word (quotes removed, `\"` kept
/// as a quote).
fn words(line: &str) -> Vec<String> {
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
fn match_reply(line: &str, query: YamahaQuery) -> Option<Reply> {
    let w = words(line);
    let status = w.first()?.to_ascii_uppercase();
    if status == "ERROR" {
        return Some(Reply::Error(line.trim().to_owned()));
    }
    if status != "OK" && status != "OKM" {
        return None; // NOTIFY and anything else
    }
    let mut rest = &w[1..];
    match query.path() {
        None => {
            // `OK devinfo productname <value>`
            if rest.first().map(String::as_str) == Some("devinfo") {
                rest = &rest[1..];
            }
            (rest.first()?.as_str() == "productname").then(|| Reply::Ok(rest[1..].join(" ")))
        }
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
