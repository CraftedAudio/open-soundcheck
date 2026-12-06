// SPDX-License-Identifier: GPL-3.0-or-later

//! Watching a console for scene recalls (FR-28, Milestone 16).
//!
//! [`SceneWatch`] keeps a read-only connection to the console on its own
//! thread, reports each scene recall with the scene's name, notices when
//! the console drops off and reconnects by itself. It sends only queries
//! and subscription renewals from the fixed lists:
//!
//! - X32/M32: `/xremote` every 9 s (it lasts 10 s); a recall arrives as
//!   `/-show/prepos/current ,i N`, the name from
//!   `/-show/showfile/scene/NNN/name`; `/info` is the heartbeat.
//! - Wing: `/*s` every 9 s; a change of `/$ctl/lib/$actidx` (the loaded
//!   scene's number, also polled as the heartbeat) is a recall, the name
//!   from `/$ctl/lib/$active` (`I:SHOW2/scene_1.snap` → `scene_1`).
//! - Yamaha: no subscription is needed; a recall arrives as `NOTIFY
//!   sscurrent_ex <book> <number>` (or `sscurrentt_ex`), the name from
//!   `ssinfo_ex` / `ssinfot_ex`; `devstatus runmode` is the heartbeat.
//! - Allen & Heath dLive / Avantis (v0.4): no subscription is needed; a
//!   recall arrives as a bank select and program change on the base MIDI
//!   channel (scene = bank × 128 + program + 1, no name, so markers are
//!   named *Scene N*); Get Channel Name for input 1 is the heartbeat, sent
//!   every 1.5 × [`WatchTiming::heartbeat`] (3 s by default).
//!
//! The scene loaded when the connection is made is not reported, and the
//! same scene reported again within [`WatchTiming::repeat`] counts once.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use osmt_core::{ConsoleKind, ConsoleSettings};
use rosc::OscMessage;

use crate::allen_heath::{parse_reply, AhLink, AhQuery, AhReply, Midi, SceneTracker};
use crate::osc::{int_arg, messages, query_bytes, string_arg, udp_to};
use crate::read::resolve_address;
use crate::yamaha::{match_reply, parse_scene_notify, Reply};
use crate::{ConsoleError, WingQuery, X32Query, YamahaQuery, X32_SCENES};

/// Timings of a [`SceneWatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchTiming {
    /// How often a heartbeat query is sent.
    pub heartbeat: Duration,
    /// The console counts as lost after this long without any message.
    pub lost_after: Duration,
    /// Wait between reconnect attempts.
    pub retry: Duration,
    /// How often the change subscription is renewed (X32, Wing).
    pub renew: Duration,
    /// How long to wait for a scene's name before reporting it without.
    pub name_wait: Duration,
    /// The same scene reported again within this time counts once.
    pub repeat: Duration,
}

impl Default for WatchTiming {
    fn default() -> Self {
        WatchTiming {
            heartbeat: Duration::from_secs(2),
            lost_after: Duration::from_secs(6),
            retry: Duration::from_secs(3),
            renew: Duration::from_secs(9),
            name_wait: Duration::from_secs(1),
            repeat: Duration::from_secs(1),
        }
    }
}

/// What a [`SceneWatch`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// Connected (again), with the model if the console reports it.
    Connected {
        /// Model, e.g. `X32C`, `TF5`.
        model: Option<String>,
    },
    /// A scene was recalled on the console.
    SceneRecalled {
        /// The scene's number as the console shows it, e.g. `5` or `1.00`.
        scene: String,
        /// The scene's name; empty if it has none or could not be read.
        name: String,
    },
    /// The connection failed or was lost; the watch keeps retrying.
    Lost {
        /// Why, in plain words.
        reason: String,
    },
}

/// The marker name for a recalled scene: its name, or `Scene N`.
pub fn scene_marker_name(scene: &str, name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        format!("Scene {scene}")
    } else {
        name.to_owned()
    }
}

/// A background connection to a console that reports scene recalls. It
/// stops when dropped, without waiting (a TCP connect in progress can take
/// a few seconds to give up; the thread then ends by itself and reports
/// nothing more). [`stop`](Self::stop) waits for the thread.
pub struct SceneWatch {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SceneWatch {
    /// Starts watching the console at `address` (an Allen & Heath console
    /// on its default MIDI channel; see [`watch_console`](Self::watch_console)).
    /// `on_event` is called on the watch's thread.
    pub fn start(
        kind: ConsoleKind,
        address: &str,
        timing: WatchTiming,
        on_event: impl FnMut(WatchEvent) + Send + 'static,
    ) -> Result<Self, ConsoleError> {
        Self::watch_console(&ConsoleSettings::new(kind, address), timing, on_event)
    }

    /// [`start`](Self::start) for the console in `console`: its kind,
    /// address and (Allen & Heath) base MIDI channel.
    pub fn watch_console(
        console: &ConsoleSettings,
        timing: WatchTiming,
        on_event: impl FnMut(WatchEvent) + Send + 'static,
    ) -> Result<Self, ConsoleError> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let console = console.clone();
        let thread = std::thread::Builder::new()
            .name("osmt-console-watch".into())
            .spawn(move || run(&console, timing, flag, Box::new(on_event)))?;
        Ok(SceneWatch {
            stop,
            thread: Some(thread),
        })
    }

    /// Stops the watch and waits for its thread.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for SceneWatch {
    fn drop(&mut self) {
        // Detach: the thread sees the flag at its next check.
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// How often the watch thread looks at the stop flag.
const POLL: Duration = Duration::from_millis(25);

/// Sleeps `d`, waking early when stopped.
fn nap(stop: &AtomicBool, d: Duration) {
    let end = Instant::now() + d;
    while !stop.load(Ordering::Relaxed) {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(POLL));
    }
}

/// Turns session results into events: one `Lost` per loss (not one per
/// retry), one report per recall.
struct Emitter {
    emit: Box<dyn FnMut(WatchEvent) + Send>,
    stop: Arc<AtomicBool>,
    connected: bool,
    lost_reported: bool,
    last: Option<(String, Instant)>,
    repeat: Duration,
}

impl Emitter {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn connected(&mut self, model: Option<String>) {
        if self.stopped() {
            return;
        }
        self.connected = true;
        self.lost_reported = false;
        self.last = None;
        (self.emit)(WatchEvent::Connected { model });
    }

    fn recalled(&mut self, scene: String, name: String) {
        if self.stopped() {
            return;
        }
        let now = Instant::now();
        if let Some((s, t)) = &self.last {
            if *s == scene && now.duration_since(*t) < self.repeat {
                return;
            }
        }
        self.last = Some((scene.clone(), now));
        (self.emit)(WatchEvent::SceneRecalled { scene, name });
    }

    fn lost(&mut self, reason: String) {
        if self.stopped() {
            return;
        }
        if self.connected || !self.lost_reported {
            (self.emit)(WatchEvent::Lost { reason });
        }
        self.connected = false;
        self.lost_reported = true;
    }
}

fn run(
    console: &ConsoleSettings,
    t: WatchTiming,
    flag: Arc<AtomicBool>,
    emit: Box<dyn FnMut(WatchEvent) + Send>,
) {
    let stop = &*flag.clone();
    let mut out = Emitter {
        emit,
        stop: flag,
        connected: false,
        lost_reported: false,
        last: None,
        repeat: t.repeat,
    };
    let (kind, address) = (console.kind, console.address.as_str());
    while !stop.load(Ordering::Relaxed) {
        let r = resolve_address(kind, address)
            .map_err(|e| e.to_string())
            .and_then(|addr| match kind {
                ConsoleKind::X32 => x32_session(addr, &t, stop, &mut out),
                ConsoleKind::Wing => wing_session(addr, &t, stop, &mut out),
                ConsoleKind::Yamaha => yamaha_session(addr, &t, stop, &mut out),
                ConsoleKind::DLive | ConsoleKind::Avantis => {
                    ah_session(addr, console.midi_channel(), &t, stop, &mut out)
                }
            });
        match r {
            Ok(()) => return, // stopped
            Err(reason) => {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                tracing::info!("console {address}: {reason}");
                out.lost(reason);
                nap(stop, t.retry);
            }
        }
    }
}

// ------------------------------------------------------------------ OSC

/// Timers and the receive loop shared by the X32 and Wing sessions.
struct OscSession<'a> {
    sock: UdpSocket,
    t: &'a WatchTiming,
    buf: Vec<u8>,
    last_heard: Instant,
    last_beat: Instant,
    last_renew: Instant,
}

impl<'a> OscSession<'a> {
    fn open(addr: SocketAddr, t: &'a WatchTiming) -> Result<Self, String> {
        let sock = udp_to(addr).map_err(|e| e.to_string())?;
        sock.set_read_timeout(Some(POLL))
            .map_err(|e| e.to_string())?;
        let now = Instant::now();
        Ok(OscSession {
            sock,
            t,
            buf: vec![0; 65_536],
            last_heard: now,
            last_beat: now,
            last_renew: now,
        })
    }

    fn send(&self, address: &str) -> Result<(), String> {
        let bytes = query_bytes(address).map_err(|e| e.to_string())?;
        match self.sock.send(&bytes) {
            Ok(_) => Ok(()),
            // Nothing listening yet: the lost timer decides.
            Err(e) if e.kind() == ErrorKind::ConnectionReset => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Messages received within one poll interval (empty on a timeout).
    fn receive(&mut self) -> Result<Vec<OscMessage>, String> {
        let mut out = Vec::new();
        match self.sock.recv(&mut self.buf) {
            Ok(n) => {
                self.last_heard = Instant::now();
                if let Ok((_, packet)) = rosc::decoder::decode_udp(&self.buf[..n]) {
                    messages(packet, &mut out);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset
                ) =>
            {
                if e.kind() == ErrorKind::ConnectionReset {
                    std::thread::sleep(POLL);
                }
            }
            Err(e) => return Err(e.to_string()),
        }
        Ok(out)
    }

    /// Sends heartbeat and renewal when due; fails when the console has
    /// been silent too long.
    fn tick(&mut self, heartbeat: &str, renew: Option<&str>) -> Result<(), String> {
        let now = Instant::now();
        if now.duration_since(self.last_heard) >= self.t.lost_after {
            return Err(format!(
                "no reply for {} s",
                self.t.lost_after.as_secs_f32().round()
            ));
        }
        if now.duration_since(self.last_beat) >= self.t.heartbeat {
            self.last_beat = now;
            self.send(heartbeat)?;
        }
        if let Some(r) = renew {
            if now.duration_since(self.last_renew) >= self.t.renew {
                self.last_renew = now;
                self.send(r)?;
            }
        }
        Ok(())
    }

    /// Sends `query` until a message with that address arrives (first
    /// contact); its arguments.
    fn first_contact(
        &mut self,
        query: &str,
        stop: &AtomicBool,
    ) -> Result<Option<Vec<rosc::OscType>>, String> {
        let start = Instant::now();
        let mut last_sent: Option<Instant> = None;
        while !stop.load(Ordering::Relaxed) {
            if start.elapsed() >= self.t.lost_after {
                return Err("the console does not answer".into());
            }
            if last_sent.is_none_or(|s| s.elapsed() >= self.t.heartbeat) {
                self.send(query)?;
                last_sent = Some(Instant::now());
            }
            for m in self.receive()? {
                if m.addr == query {
                    let now = Instant::now();
                    self.last_heard = now;
                    self.last_beat = now;
                    return Ok(Some(m.args));
                }
            }
        }
        Ok(None)
    }
}

/// A recall waiting for its scene name.
struct Pending {
    scene: String,
    /// What the name reply looks like (OSC address).
    reply: String,
    until: Instant,
}

impl Pending {
    fn flush(slot: &mut Option<Pending>, out: &mut Emitter) {
        if let Some(p) = slot.take() {
            out.recalled(p.scene, String::new());
        }
    }

    fn flush_if_due(slot: &mut Option<Pending>, out: &mut Emitter) {
        if slot.as_ref().is_some_and(|p| Instant::now() >= p.until) {
            Pending::flush(slot, out);
        }
    }
}

fn x32_session(
    addr: SocketAddr,
    t: &WatchTiming,
    stop: &AtomicBool,
    out: &mut Emitter,
) -> Result<(), String> {
    let mut s = OscSession::open(addr, t)?;
    let info = X32Query::Info.address();
    let Some(args) = s.first_contact(&info, stop)? else {
        return Ok(());
    };
    let model = match args.as_slice() {
        [_, _, rosc::OscType::String(m), ..] => Some(m.trim().to_owned()),
        _ => None,
    };
    out.connected(model);
    let xremote = X32Query::XRemote.address();
    s.send(&xremote)?;
    let mut pending: Option<Pending> = None;
    while !stop.load(Ordering::Relaxed) {
        s.tick(&info, Some(&xremote))?;
        Pending::flush_if_due(&mut pending, out);
        for m in s.receive()? {
            if m.addr == "/-show/prepos/current" {
                let Some(n) = int_arg(&m.args).and_then(|n| u32::try_from(n).ok()) else {
                    continue;
                };
                if n >= X32_SCENES {
                    continue;
                }
                Pending::flush(&mut pending, out);
                let q = X32Query::SceneName(n).address();
                s.send(&q)?;
                pending = Some(Pending {
                    scene: n.to_string(),
                    reply: q,
                    until: Instant::now() + t.name_wait,
                });
            } else if pending.as_ref().is_some_and(|p| p.reply == m.addr) {
                if let Some(p) = pending.take() {
                    out.recalled(p.scene, string_arg(&m.args).unwrap_or_default());
                }
            }
        }
    }
    Ok(())
}

/// `I:SHOW2/scene_1.snap` → `scene_1`.
fn wing_scene_name(path: &str) -> String {
    let file = path.rsplit(['/', '\\', ':']).next().unwrap_or(path);
    file.strip_suffix(".snap").unwrap_or(file).trim().to_owned()
}

fn wing_session(
    addr: SocketAddr,
    t: &WatchTiming,
    stop: &AtomicBool,
    out: &mut Emitter,
) -> Result<(), String> {
    let mut s = OscSession::open(addr, t)?;
    let active = WingQuery::ActiveScene.address();
    let Some(args) = s.first_contact(&active, stop)? else {
        return Ok(());
    };
    // The scene loaded now is the baseline, not a recall.
    let mut current = int_arg(&args);
    out.connected(Some("Wing".to_owned()));
    let subscribe = WingQuery::Subscribe.address();
    s.send(&subscribe)?;
    let name_q = WingQuery::ActiveSceneName.address();
    let mut pending: Option<Pending> = None;
    while !stop.load(Ordering::Relaxed) {
        s.tick(&active, Some(&subscribe))?;
        Pending::flush_if_due(&mut pending, out);
        for m in s.receive()? {
            if m.addr == active {
                let v = int_arg(&m.args);
                if v.is_none() || v == current {
                    continue;
                }
                current = v;
                let Some(n) = v.filter(|&n| n > 0) else {
                    continue; // 0: no scene loaded
                };
                Pending::flush(&mut pending, out);
                s.send(&name_q)?;
                pending = Some(Pending {
                    scene: n.to_string(),
                    reply: name_q.clone(),
                    until: Instant::now() + t.name_wait,
                });
            } else if m.addr == name_q {
                if let Some(p) = pending.take() {
                    let name = string_arg(&m.args)
                        .map(|p| wing_scene_name(&p))
                        .unwrap_or_default();
                    out.recalled(p.scene, name);
                }
            }
        }
    }
    Ok(())
}

// --------------------------------------------------------------- Yamaha

struct YamahaSession<'a> {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
    t: &'a WatchTiming,
    line: String,
    last_heard: Instant,
    last_beat: Instant,
}

impl<'a> YamahaSession<'a> {
    fn open(addr: SocketAddr, t: &'a WatchTiming) -> Result<Self, String> {
        let stream = TcpStream::connect_timeout(&addr, t.lost_after).map_err(|e| {
            if e.kind() == ErrorKind::TimedOut {
                "the console does not answer".to_owned()
            } else {
                e.to_string()
            }
        })?;
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(POLL))
            .map_err(|e| e.to_string())?;
        let reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let now = Instant::now();
        Ok(YamahaSession {
            writer: stream,
            reader,
            t,
            line: String::new(),
            last_heard: now,
            last_beat: now,
        })
    }

    fn send(&mut self, q: YamahaQuery) -> Result<(), String> {
        let mut bytes = q.line().into_bytes();
        bytes.push(b'\n');
        self.writer.write_all(&bytes).map_err(|e| e.to_string())
    }

    /// One complete line, or `None` after a poll interval without one.
    fn receive(&mut self) -> Result<Option<String>, String> {
        match self.reader.read_line(&mut self.line) {
            Ok(0) => Err("the console closed the connection".into()),
            Ok(_) if self.line.ends_with('\n') => {
                self.last_heard = Instant::now();
                Ok(Some(std::mem::take(&mut self.line)))
            }
            Ok(_) => Ok(None),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn tick(&mut self) -> Result<(), String> {
        let now = Instant::now();
        if now.duration_since(self.last_heard) >= self.t.lost_after {
            return Err(format!(
                "no reply for {} s",
                self.t.lost_after.as_secs_f32().round()
            ));
        }
        if now.duration_since(self.last_beat) >= self.t.heartbeat {
            self.last_beat = now;
            self.send(YamahaQuery::RunMode)?;
        }
        Ok(())
    }
}

fn yamaha_session(
    addr: SocketAddr,
    t: &WatchTiming,
    stop: &AtomicBool,
    out: &mut Emitter,
) -> Result<(), String> {
    let mut s = YamahaSession::open(addr, t)?;
    s.send(YamahaQuery::ProductName)?;
    let model = loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if s.last_heard.elapsed() >= t.lost_after {
            return Err("the console does not answer".into());
        }
        if let Some(line) = s.receive()? {
            match match_reply(&line, YamahaQuery::ProductName) {
                Some(Reply::Ok(m)) if !m.trim().is_empty() => break Some(m.trim().to_owned()),
                Some(_) => break None,
                None => {}
            }
        }
    };
    s.last_beat = Instant::now();
    out.connected(model);
    let mut pending: Option<(String, YamahaQuery, Instant)> = None;
    while !stop.load(Ordering::Relaxed) {
        s.tick()?;
        if pending.as_ref().is_some_and(|p| Instant::now() >= p.2) {
            if let Some((scene, _, _)) = pending.take() {
                out.recalled(scene, String::new());
            }
        }
        let Some(line) = s.receive()? else {
            continue;
        };
        if let Some((timed, book, number)) = parse_scene_notify(&line) {
            if let Some((scene, _, _)) = pending.take() {
                out.recalled(scene, String::new());
            }
            let q = YamahaQuery::SceneInfo {
                timed,
                book,
                number,
            };
            s.send(q)?;
            pending = Some((number.to_string(), q, Instant::now() + t.name_wait));
        } else if let Some((_, q, _)) = &pending {
            if let Some(reply) = match_reply(&line, *q) {
                if let Some((scene, _, _)) = pending.take() {
                    let name = match reply {
                        Reply::Ok(n) => n,
                        Reply::Error(_) => String::new(),
                    };
                    out.recalled(scene, name);
                }
            }
        }
    }
    Ok(())
}

// --------------------------------------------------------- Allen & Heath

fn ah_session(
    addr: SocketAddr,
    midi_channel: u8,
    t: &WatchTiming,
    stop: &AtomicBool,
    out: &mut Emitter,
) -> Result<(), String> {
    let mut link = AhLink::open(addr, midi_channel, t.lost_after).map_err(|e| match e {
        ConsoleError::NoReply(_) => "the console does not answer".to_owned(),
        e => e.to_string(),
    })?;
    let heartbeat = t.heartbeat * 3 / 2;
    let beat = AhQuery::ChannelName(1);
    let answers_beat = |m: &Midi, ch: u8| match m {
        Midi::SysEx(s) => matches!(parse_reply(s, ch), Some(AhReply::Name(1, _))),
        Midi::Channel(..) => false,
    };
    // First contact: the console answers the heartbeat query.
    let start = Instant::now();
    let mut last_beat = start;
    link.send(beat).map_err(|e| e.to_string())?;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if start.elapsed() >= t.lost_after {
            return Err(format!(
                "the console does not answer on MIDI channel {midi_channel}"
            ));
        }
        if last_beat.elapsed() >= heartbeat {
            last_beat = Instant::now();
            link.send(beat).map_err(|e| e.to_string())?;
        }
        if let Some(m) = link.next(POLL).map_err(|e| e.to_string())? {
            if answers_beat(&m, link.midi_channel()) {
                break;
            }
        }
    }
    out.connected(None);
    let mut scenes = SceneTracker::new(midi_channel);
    let mut last_heard = Instant::now();
    last_beat = last_heard;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now.duration_since(last_heard) >= t.lost_after {
            return Err(format!(
                "no reply for {} s",
                t.lost_after.as_secs_f32().round()
            ));
        }
        if now.duration_since(last_beat) >= heartbeat {
            last_beat = now;
            link.send(beat).map_err(|e| e.to_string())?;
        }
        let Some(m) = link.next(POLL).map_err(|e| e.to_string())? else {
            continue;
        };
        last_heard = Instant::now();
        if let Some(scene) = scenes.feed(&m) {
            out.recalled(scene.to_string(), String::new());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_names() {
        assert_eq!(scene_marker_name("5", " Verse "), "Verse");
        assert_eq!(scene_marker_name("5", ""), "Scene 5");
        assert_eq!(scene_marker_name("1.00", "  "), "Scene 1.00");
    }

    #[test]
    fn wing_names_from_paths() {
        assert_eq!(wing_scene_name("I:SHOW2/scene_1.snap"), "scene_1");
        assert_eq!(wing_scene_name("Intro"), "Intro");
        assert_eq!(wing_scene_name("U:A\\B\\Verse 2.snap"), "Verse 2");
    }

    #[test]
    fn repeats_and_losses_are_reported_once() {
        let got = Arc::new(std::sync::Mutex::new(Vec::new()));
        let g = got.clone();
        let mut out = Emitter {
            emit: Box::new(move |e| g.lock().map(|mut v| v.push(e)).unwrap_or(())),
            stop: Arc::new(AtomicBool::new(false)),
            connected: false,
            lost_reported: false,
            last: None,
            repeat: Duration::from_secs(60),
        };
        out.lost("a".into());
        out.lost("b".into()); // retry: not reported again
        out.connected(None);
        out.recalled("1".into(), "A".into());
        out.recalled("1".into(), "A".into()); // repeat
        out.recalled("2".into(), "B".into());
        out.recalled("1".into(), "A".into());
        out.lost("c".into());
        let got = got.lock().map(|v| v.clone()).unwrap_or_default();
        let kinds: Vec<&str> = got
            .iter()
            .map(|e| match e {
                WatchEvent::Connected { .. } => "connected",
                WatchEvent::SceneRecalled { .. } => "recall",
                WatchEvent::Lost { .. } => "lost",
            })
            .collect();
        assert_eq!(
            kinds,
            ["lost", "connected", "recall", "recall", "recall", "lost"]
        );
    }
}
