// SPDX-License-Identifier: GPL-3.0-or-later

//! OSC remote (FR-17, SPEC "Remote control"): a UDP server on its own
//! thread that turns OSC messages into [`RemoteRequest`]s and answers status
//! queries and subscriptions.
//!
//! | Address | Command |
//! | --- | --- |
//! | `/osmt/play`, `/osmt/pause`, `/osmt/toggle` | play, pause, toggle |
//! | `/osmt/start` | go to start |
//! | `/osmt/marker/prev`, `/osmt/marker/next` | previous / next marker |
//! | `/osmt/loop` | loop on/off |
//! | `/osmt/marker` (optional string) | add a marker |
//! | `/osmt/record`, `/osmt/splice` | record, splice |
//! | `/osmt/record/stop 1` | stop recording (needs the `1`) |
//! | `/osmt/automark/on`, `/osmt/automark/off` | auto-markers on / off (FR-27) |
//! | `/osmt/go` | Go: start the next song (FR-31) |
//! | `/osmt/song/next` (int, 1-based) | choose the next song (FR-29) |
//! | `/osmt/tap` | one tap of tap tempo, timed on arrival (FR-30) |
//! | `/osmt/click/on`, `/osmt/click/off` | click on / off (FR-30) |
//! | `/osmt/tempo` (float BPM) | the click tempo, from the next beat (FR-30) |
//! | `/osmt/schedule/skip 1` | skip today's schedule (needs the `1`; FR-46) |
//! | `/osmt/status`, `/osmt/subscribe` | one status reply / updates for a while |
//!
//! Many OSC buttons send `1` when pressed and `0` when released, so a
//! message whose only argument is `0` (or false) is a button release and is
//! ignored.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use rosc::{OscBundle, OscMessage, OscPacket, OscTime, OscType};

use crate::command::{RemoteCommand, RemoteRequest, RemoteSource};
use crate::error::{RemoteError, Result};
use crate::status::{RemoteStatus, StatusBoard};

/// Default OSC port (UDP).
pub const DEFAULT_OSC_PORT: u16 = 9010;

/// Reply to an unconfirmed `/osmt/record/stop`.
pub const STOP_NEEDS_CONFIRM: &str = "Send /osmt/record/stop 1 to stop recording";

/// Most markers sent in one status bundle (keeps it well under the UDP limit).
const MAX_STATUS_MARKERS: usize = 200;
/// Most subscribers at once.
const MAX_SUBSCRIBERS: usize = 16;
/// How long the server thread waits for a packet before doing other work.
const POLL: Duration = Duration::from_millis(20);

/// Called after a command was sent, e.g. to wake the app's window.
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// OSC server settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OscConfig {
    /// Address to listen on: all IPv4 interfaces by default.
    pub bind: IpAddr,
    /// UDP port; 0 picks a free one (tests).
    pub port: u16,
    /// How long a `/osmt/subscribe` lasts unless renewed.
    pub subscription: Duration,
    /// Time between status updates to subscribers.
    pub update_interval: Duration,
}

impl Default for OscConfig {
    fn default() -> Self {
        OscConfig {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: DEFAULT_OSC_PORT,
            subscription: Duration::from_secs(60),
            update_interval: Duration::from_millis(250),
        }
    }
}

/// What one OSC message asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum OscAction {
    /// A command for the app.
    Command(RemoteCommand),
    /// Send one status reply.
    Status,
    /// Send status updates for a while.
    Subscribe,
    /// `/osmt/record/stop` without the confirming `1`.
    UnconfirmedStop,
    /// Nothing: a button release, or an unknown address.
    Ignore,
}

/// Maps one OSC message to what it asks for.
pub fn parse_message(msg: &OscMessage) -> OscAction {
    use RemoteCommand as C;
    let args = &msg.args;
    if msg.addr == "/osmt/record/stop" {
        return match args.first().and_then(number) {
            Some(1.0) => OscAction::Command(C::StopRecording),
            _ if is_release(args) => OscAction::Ignore,
            _ => OscAction::UnconfirmedStop,
        };
    }
    if msg.addr == "/osmt/schedule/skip" {
        return match args.first().and_then(number) {
            Some(1.0) => OscAction::Command(C::ScheduleSkip),
            _ => OscAction::Ignore,
        };
    }
    if is_release(args) {
        return OscAction::Ignore;
    }
    let command = match msg.addr.as_str() {
        "/osmt/status" => return OscAction::Status,
        "/osmt/subscribe" => return OscAction::Subscribe,
        "/osmt/play" => C::Play,
        "/osmt/pause" => C::Pause,
        "/osmt/toggle" => C::TogglePlay,
        "/osmt/start" => C::GoToStart,
        "/osmt/marker/prev" => C::PrevMarker,
        "/osmt/marker/next" => C::NextMarker,
        "/osmt/loop" => C::ToggleLoop,
        "/osmt/record" => C::Record,
        "/osmt/splice" => C::Splice,
        "/osmt/automark/on" => C::AutoMarkers(true),
        "/osmt/automark/off" => C::AutoMarkers(false),
        "/osmt/go" => C::Go,
        "/osmt/tap" => C::Tap,
        "/osmt/click/on" => C::Click(true),
        "/osmt/click/off" => C::Click(false),
        "/osmt/tempo" => match args.first().and_then(number) {
            Some(bpm) if bpm.is_finite() && bpm > 0.0 => C::ClickTempo(bpm),
            _ => return OscAction::Ignore,
        },
        "/osmt/tempo/section" => match args.first().and_then(number) {
            Some(bpm) if bpm.is_finite() && bpm > 0.0 => C::SectionTempo(bpm),
            _ => return OscAction::Ignore,
        },
        "/osmt/song/next" => match args.first().and_then(number) {
            Some(n) if n >= 1.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX) => {
                C::NextSong(Some(n as u32))
            }
            _ => return OscAction::Ignore,
        },
        "/osmt/marker" => C::AddMarker(args.iter().find_map(|a| match a {
            OscType::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            _ => None,
        })),
        _ => return OscAction::Ignore,
    };
    OscAction::Command(command)
}

/// Every message in a packet, bundles unpacked, in order.
pub fn flatten(packet: OscPacket, out: &mut Vec<OscMessage>) {
    match packet {
        OscPacket::Message(m) => out.push(m),
        OscPacket::Bundle(b) => b.content.into_iter().for_each(|p| flatten(p, out)),
    }
}

/// The status as an OSC bundle of `/osmt/status/...` messages.
pub fn status_packet(s: &RemoteStatus) -> OscPacket {
    let msg = |addr: &str, args: Vec<OscType>| {
        OscPacket::Message(OscMessage {
            addr: format!("/osmt/status/{addr}"),
            args,
        })
    };
    let markers = &s.markers[..s.markers.len().min(MAX_STATUS_MARKERS)];
    let sl = &s.setlist;
    let mut content = vec![
        msg("mode", vec![OscType::String(s.mode.as_str().into())]),
        msg("position", vec![OscType::Float(s.position as f32)]),
        msg("take", vec![OscType::Int(int(s.take.unwrap_or(0).into()))]),
        msg(
            "recording",
            vec![OscType::Float(s.recording_time.unwrap_or(0.0) as f32)],
        ),
        msg(
            "disk",
            vec![OscType::Float(s.disk_time_left.unwrap_or(-1.0) as f32)],
        ),
        msg("backup", vec![OscType::String(s.backup.as_str().into())]),
        msg(
            "backupdisk",
            vec![OscType::Float(
                s.backup_disk_time_left.unwrap_or(-1.0) as f32
            )],
        ),
        msg("dropouts", vec![OscType::Int(int(s.dropouts))]),
        msg("loop", vec![OscType::Int(i32::from(s.looping))]),
        msg("automark", vec![OscType::Int(i32::from(s.auto_markers))]),
        msg("show", vec![OscType::String(s.show.clone())]),
        msg("song", vec![OscType::String(opt_text(&sl.current))]),
        msg("next", vec![OscType::String(opt_text(&sl.next))]),
        msg("songtime", vec![opt_float(sl.song_time)]),
        msg("target", vec![opt_float(sl.song_target)]),
        msg(
            "ahead",
            vec![OscType::Float(sl.ahead.unwrap_or(0.0) as f32)],
        ),
        msg("pacing", vec![OscType::String(sl.pacing.clone())]),
        msg("bpm", vec![opt_float(sl.bpm)]),
        msg("tap", vec![opt_float(sl.tapped_bpm)]),
        msg("click", vec![OscType::Int(i32::from(sl.click))]),
        msg("clicktempo", vec![opt_float(sl.click_bpm)]),
        msg("waitgo", vec![OscType::Int(i32::from(sl.waiting_for_go))]),
        msg(
            "section",
            vec![
                OscType::String(s.section.as_ref().map_or(String::new(), |m| m.name.clone())),
                opt_float(s.section.as_ref().and_then(|m| m.bpm)),
                OscType::String(
                    s.section
                        .as_ref()
                        .and_then(|m| m.time_sig)
                        .map_or(String::new(), |[n, d]| format!("{n}/{d}")),
                ),
            ],
        ),
        msg(
            "message",
            vec![OscType::String(
                s.message.as_ref().map_or(String::new(), |m| m.text.clone()),
            )],
        ),
        msg("markers", vec![OscType::Int(int(markers.len() as u64))]),
    ];
    content.extend(markers.iter().enumerate().map(|(i, m)| {
        msg(
            "marker",
            vec![
                OscType::Int(int(i as u64 + 1)),
                OscType::String(m.name.clone()),
                OscType::Float(m.time as f32),
            ],
        )
    }));
    OscPacket::Bundle(OscBundle {
        timetag: OscTime::from((0, 1)), // "immediately"
        content,
    })
}

/// A `/osmt/status/message` with a text for the sender.
pub fn message_packet(text: &str) -> OscPacket {
    OscPacket::Message(OscMessage {
        addr: "/osmt/status/message".into(),
        args: vec![OscType::String(text.into())],
    })
}

/// A text, or "" for none.
fn opt_text(v: &Option<String>) -> String {
    v.clone().unwrap_or_default()
}

/// A float, or -1 for none (times and BPMs are never negative).
fn opt_float(v: Option<f64>) -> OscType {
    OscType::Float(v.unwrap_or(-1.0) as f32)
}

fn int(v: u64) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}

fn number(a: &OscType) -> Option<f64> {
    match *a {
        OscType::Int(v) => Some(v.into()),
        OscType::Long(v) => Some(v as f64),
        OscType::Float(v) => Some(v.into()),
        OscType::Double(v) => Some(v),
        OscType::Bool(v) => Some(if v { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// A button release: exactly one argument, and it is zero or false.
fn is_release(args: &[OscType]) -> bool {
    matches!(args, [a] if number(a) == Some(0.0))
}

/// A running OSC server. Dropping it stops the thread and frees the port.
pub struct OscServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for OscServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OscServer")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl OscServer {
    /// Opens the UDP port and starts the server thread. Commands go to
    /// `requests`, then `wake` is called. Status replies read `status`.
    pub fn start(
        config: &OscConfig,
        requests: Sender<RemoteRequest>,
        status: StatusBoard,
        wake: WakeFn,
    ) -> Result<Self> {
        let want = SocketAddr::new(config.bind, config.port);
        let socket =
            UdpSocket::bind(want).map_err(|source| RemoteError::Bind { addr: want, source })?;
        socket.set_read_timeout(Some(POLL))?;
        let addr = socket.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            socket,
            requests,
            status,
            wake,
            subscription: config.subscription,
            interval: config.update_interval,
            subscribers: HashMap::new(),
        };
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("osmt-remote-osc".into())
            .spawn(move || worker.run(&flag))?;
        tracing::info!("OSC remote listening on {addr}");
        Ok(OscServer {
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

impl Drop for OscServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        tracing::info!("OSC remote stopped");
    }
}

struct Worker {
    socket: UdpSocket,
    requests: Sender<RemoteRequest>,
    status: StatusBoard,
    wake: WakeFn,
    subscription: Duration,
    interval: Duration,
    /// Subscriber address -> when its subscription ends.
    subscribers: HashMap<SocketAddr, Instant>,
}

impl Worker {
    fn run(mut self, stop: &AtomicBool) {
        let mut buf = vec![0u8; 65_536];
        let mut next_update = Instant::now();
        let mut messages = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            match self.socket.recv_from(&mut buf) {
                Ok((n, from)) => match rosc::decoder::decode_udp(&buf[..n]) {
                    Ok((_, packet)) => {
                        messages.clear();
                        flatten(packet, &mut messages);
                        for m in messages.drain(..) {
                            self.handle(&m, from);
                        }
                    }
                    Err(e) => tracing::debug!("OSC: bad packet from {from}: {e:?}"),
                },
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                // E.g. Windows reports an earlier reply to a closed port here.
                Err(e) => tracing::debug!("OSC: receive: {e}"),
            }
            let now = Instant::now();
            if now >= next_update {
                next_update = now + self.interval;
                self.update_subscribers(now);
            }
        }
    }

    fn handle(&mut self, m: &OscMessage, from: SocketAddr) {
        match parse_message(m) {
            OscAction::Command(command) => {
                tracing::debug!("OSC {from}: {command:?}");
                let request = RemoteRequest {
                    command,
                    from: RemoteSource::Osc(from),
                };
                if self.requests.send(request).is_ok() {
                    (self.wake)();
                }
            }
            OscAction::Status => self.send(&status_packet(&self.status.get()), from),
            OscAction::Subscribe => {
                if self.subscribers.contains_key(&from) || self.subscribers.len() < MAX_SUBSCRIBERS
                {
                    self.subscribers
                        .insert(from, Instant::now() + self.subscription);
                    self.send(&status_packet(&self.status.get()), from);
                }
            }
            OscAction::UnconfirmedStop => self.send(&message_packet(STOP_NEEDS_CONFIRM), from),
            OscAction::Ignore => {
                tracing::debug!("OSC {from}: ignored {} {:?}", m.addr, m.args);
            }
        }
    }

    fn update_subscribers(&mut self, now: Instant) {
        self.subscribers.retain(|_, until| *until > now);
        if self.subscribers.is_empty() {
            return;
        }
        let packet = status_packet(&self.status.get());
        let to: Vec<SocketAddr> = self.subscribers.keys().copied().collect();
        for addr in to {
            self.send(&packet, addr);
        }
    }

    fn send(&self, packet: &OscPacket, to: SocketAddr) {
        match rosc::encoder::encode(packet) {
            Ok(bytes) => {
                if let Err(e) = self.socket.send_to(&bytes, to) {
                    tracing::debug!("OSC: send to {to}: {e}");
                }
            }
            Err(e) => tracing::warn!("OSC: encode: {e:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(addr: &str, args: Vec<OscType>) -> OscMessage {
        OscMessage {
            addr: addr.into(),
            args,
        }
    }

    #[test]
    fn releases_and_confirmations() {
        use OscType::*;
        let cmd = |c| OscAction::Command(c);
        assert_eq!(
            parse_message(&m("/osmt/splice", vec![])),
            cmd(RemoteCommand::Splice)
        );
        assert_eq!(
            parse_message(&m("/osmt/splice", vec![Float(1.0)])),
            cmd(RemoteCommand::Splice)
        );
        assert_eq!(
            parse_message(&m("/osmt/splice", vec![Float(0.0)])),
            OscAction::Ignore
        );
        assert_eq!(
            parse_message(&m("/osmt/splice", vec![Bool(false)])),
            OscAction::Ignore
        );
        for yes in [Int(1), Float(1.0), Double(1.0), Long(1), Bool(true)] {
            assert_eq!(
                parse_message(&m("/osmt/record/stop", vec![yes])),
                cmd(RemoteCommand::StopRecording)
            );
        }
        assert_eq!(
            parse_message(&m("/osmt/record/stop", vec![Int(0)])),
            OscAction::Ignore
        );
        for no in [vec![], vec![Int(2)], vec![String("1".into())]] {
            assert_eq!(
                parse_message(&m("/osmt/record/stop", no)),
                OscAction::UnconfirmedStop
            );
        }
        assert_eq!(
            parse_message(&m("/osmt/marker", vec![String("  Song 2 ".into())])),
            cmd(RemoteCommand::AddMarker(Some("Song 2".into())))
        );
        assert_eq!(
            parse_message(&m("/osmt/marker", vec![String("  ".into())])),
            cmd(RemoteCommand::AddMarker(None))
        );
        assert_eq!(parse_message(&m("/osmt/Play", vec![])), OscAction::Ignore);
    }
}
