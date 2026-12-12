// SPDX-License-Identifier: GPL-3.0-or-later

//! Simulated consoles on loopback for the client tests (FR-28). Each one
//! answers the queries it knows and logs every message it receives, so the
//! tests can check that the clients send nothing but allowed queries.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use rosc::{OscMessage, OscPacket, OscType};

type Log<T> = Arc<Mutex<Vec<T>>>;

/// What a simulated OSC console knows and does; changed by the tests.
#[derive(Default)]
pub struct SimState {
    /// Receive but never answer or send (a console that dropped off).
    pub silent: bool,
    /// Where replies and change notifications go (the last sender).
    pub client: Option<SocketAddr>,
    /// Scene names by number.
    pub scenes: HashMap<u32, String>,
    /// The loaded scene.
    pub active: i32,
    /// Replies to mix queries by address (FR-41); a missing address is
    /// not answered.
    pub mix: HashMap<String, Vec<OscType>>,
}

type Reply = dyn Fn(&OscMessage, &SimState) -> Option<Vec<OscType>> + Send;

/// A console that answers OSC queries over UDP.
pub struct OscSim {
    pub addr: SocketAddr,
    log: Log<OscMessage>,
    state: Arc<Mutex<SimState>>,
    sock: UdpSocket,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl OscSim {
    fn start(reply: Box<Reply>) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let addr = sock.local_addr().unwrap();
        let log: Log<OscMessage> = Arc::default();
        let state: Arc<Mutex<SimState>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (log2, state2, stop2) = (log.clone(), state.clone(), stop.clone());
        let sock2 = sock.try_clone().unwrap();
        let thread = std::thread::spawn(move || {
            let mut buf = vec![0u8; 65_536];
            while !stop2.load(Ordering::Relaxed) {
                let Ok((n, from)) = sock2.recv_from(&mut buf) else {
                    continue;
                };
                let Ok((_, OscPacket::Message(m))) = rosc::decoder::decode_udp(&buf[..n]) else {
                    panic!("not an OSC message: {:?}", &buf[..n]);
                };
                log2.lock().unwrap().push(m.clone());
                let mut st = state2.lock().unwrap();
                if st.silent {
                    continue;
                }
                st.client = Some(from);
                // Some unrelated traffic first, as a live console sends.
                send(&sock2, from, "/-stat/selidx", vec![OscType::Int(4)]);
                if let Some(args) = st.mix.get(&m.addr) {
                    send(&sock2, from, &m.addr, args.clone());
                } else if let Some(args) = reply(&m, &st) {
                    send(&sock2, from, &m.addr, args);
                }
            }
        });
        OscSim {
            addr,
            log,
            state,
            sock,
            stop,
            thread: Some(thread),
        }
    }

    /// Changes the console's state.
    pub fn with_state<R>(&self, f: impl FnOnce(&mut SimState) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    /// Sends a change notification to the client, unless silent.
    pub fn push(&self, addr: &str, args: Vec<OscType>) {
        let st = self.state.lock().unwrap();
        if let (false, Some(c)) = (st.silent, st.client) {
            send(&self.sock, c, addr, args);
        }
    }

    /// X32: scene `n` is recalled.
    pub fn x32_recall(&self, n: i32) {
        self.with_state(|s| s.active = n);
        self.push("/-show/prepos/current", vec![OscType::Int(n)]);
    }

    /// Wing: scene `n` is recalled.
    pub fn wing_recall(&self, n: i32) {
        self.with_state(|s| s.active = n);
        self.push("/$ctl/lib/$actidx", wing_int(n));
    }

    /// Stops or resumes answering (the console drops off and comes back).
    pub fn set_silent(&self, silent: bool) {
        self.with_state(|s| s.silent = silent);
    }

    /// An X32 with these channel names and color values (channels 1…32;
    /// missing ones are empty and off).
    pub fn x32(model: &'static str, channels: Vec<(&'static str, i32)>) -> Self {
        OscSim::start(Box::new(move |m, st| {
            let a = &m.addr;
            if let Some(n) = a
                .strip_prefix("/-show/showfile/scene/")
                .and_then(|r| r.strip_suffix("/name"))
            {
                let n: u32 = n.parse().ok()?;
                let name = st.scenes.get(&n).cloned().unwrap_or_default();
                return Some(vec![OscType::String(name)]);
            }
            if a == "/-show/prepos/current" {
                return Some(vec![OscType::Int(st.active)]);
            }
            if a == "/info" {
                return Some(vec![
                    OscType::String("V2.05".into()),
                    OscType::String("osc-server".into()),
                    OscType::String(model.into()),
                    OscType::String("4.06".into()),
                ]);
            }
            let rest = a.strip_prefix("/ch/")?;
            let (n, param) = rest.split_once("/config/")?;
            let n: usize = n.parse().ok()?;
            if !(1..=32).contains(&n) {
                return None;
            }
            let (name, color) = channels.get(n - 1).copied().unwrap_or(("", 0));
            match param {
                "name" => Some(vec![OscType::String(name.into())]),
                "color" => Some(vec![OscType::Int(color)]),
                _ => None,
            }
        }))
    }

    /// A Wing with these channel names and color values (channels 1…40).
    pub fn wing(channels: Vec<(&'static str, i32)>) -> Self {
        OscSim::start(Box::new(move |m, st| {
            match m.addr.as_str() {
                "/$ctl/lib/$actidx" => return Some(wing_int(st.active)),
                "/$ctl/lib/$active" => {
                    let n = u32::try_from(st.active).ok()?;
                    let name = st.scenes.get(&n).cloned().unwrap_or_default();
                    return Some(vec![OscType::String(format!("I:SHOW1/{name}.snap"))]);
                }
                _ => {}
            }
            let rest = m.addr.strip_prefix("/ch/")?;
            let (n, param) = rest.split_once('/')?;
            let n: usize = n.parse().ok()?;
            if !(1..=40).contains(&n) {
                return None;
            }
            let (name, color) = channels.get(n - 1).copied().unwrap_or(("", 1));
            match param {
                "name" => Some(vec![OscType::String(name.into())]),
                "col" => Some(wing_pos(color)),
                _ => None,
            }
        }))
    }

    /// A UDP port that never answers.
    pub fn silent() -> Self {
        OscSim::start(Box::new(|_, _| None))
    }

    /// Every message received so far.
    pub fn received(&self) -> Vec<OscMessage> {
        self.log.lock().unwrap().clone()
    }
}

/// A Wing `,sfi` value (text, raw, value).
fn wing_int(v: i32) -> Vec<OscType> {
    vec![
        OscType::String(v.to_string()),
        OscType::Float(v as f32 / 15.0),
        OscType::Int(v),
    ]
}

/// A Wing `,sfi` position (color, input number): the text is the number
/// the console shows, the int its 0-based place in the list.
fn wing_pos(v: i32) -> Vec<OscType> {
    vec![
        OscType::String(v.to_string()),
        OscType::Float(0.0),
        OscType::Int(v - 1),
    ]
}

fn send(sock: &UdpSocket, to: SocketAddr, addr: &str, args: Vec<OscType>) {
    let p = OscPacket::Message(OscMessage {
        addr: addr.to_owned(),
        args,
    });
    let _ = sock.send_to(&rosc::encoder::encode(&p).unwrap(), to);
}

impl Drop for OscSim {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// How a simulated Yamaha console behaves.
#[derive(Clone)]
pub struct YamahaOptions {
    /// `devinfo productname` answer; `None` answers `ERROR`.
    pub model: Option<&'static str>,
    /// Input channels (name, color name).
    pub channels: Vec<(&'static str, &'static str)>,
    /// `InCh/Label/Name` is refused; only `InCh/Fader/Name` works.
    pub fader_name_only: bool,
    /// Replies start with `OK get …` (else `OK …`).
    pub reply_with_get: bool,
    /// Send `NOTIFY` lines before each reply.
    pub notify_noise: bool,
    /// Never answer anything.
    pub silent: bool,
    /// Scene names by number as written (`"5"`, `"1.00"`).
    pub scenes: Vec<(&'static str, &'static str)>,
    /// Mix values by input channel index from 0 (FR-41): fader level
    /// (0.01 dB), on, pan; `None` never answers.
    pub mix: Vec<Option<(i32, i32, i32)>>,
}

impl Default for YamahaOptions {
    fn default() -> Self {
        YamahaOptions {
            model: Some("TF5"),
            channels: Vec::new(),
            fader_name_only: false,
            reply_with_get: true,
            notify_noise: false,
            silent: false,
            scenes: Vec::new(),
            mix: Vec::new(),
        }
    }
}

/// A Yamaha console on loopback TCP.
pub struct YamahaSim {
    pub addr: SocketAddr,
    log: Log<String>,
    opts: Arc<Mutex<YamahaOptions>>,
    conn: Arc<Mutex<Option<TcpStream>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl YamahaSim {
    pub fn start(opts: YamahaOptions) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let log: Log<String> = Arc::default();
        let opts = Arc::new(Mutex::new(opts));
        let conn: Arc<Mutex<Option<TcpStream>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (log2, opts2, conn2, stop2) = (log.clone(), opts.clone(), conn.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => {
                        *conn2.lock().unwrap() = s.try_clone().ok();
                        serve(s, &opts2, &log2, &stop2);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        YamahaSim {
            addr,
            log,
            opts,
            conn,
            stop,
            thread: Some(thread),
        }
    }

    /// Every line received so far (without line endings).
    pub fn received(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// Sends a line to the connected client (e.g. a `NOTIFY`).
    pub fn send_line(&self, line: &str) {
        if let Some(c) = self.conn.lock().unwrap().as_mut() {
            let _ = c.write_all(format!("{line}\n").as_bytes());
        }
    }

    /// Closes the client's connection (the console dropped it).
    pub fn drop_connection(&self) {
        if let Some(c) = self.conn.lock().unwrap().take() {
            let _ = c.shutdown(Shutdown::Both);
        }
    }

    /// Stops or resumes answering.
    pub fn set_silent(&self, silent: bool) {
        self.opts.lock().unwrap().silent = silent;
    }
}

fn serve(stream: TcpStream, o: &Mutex<YamahaOptions>, log: &Log<String>, stop: &AtomicBool) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let mut w = stream.try_clone().unwrap();
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    while !stop.load(Ordering::Relaxed) {
        match r.read_line(&mut line) {
            Ok(0) => return,
            Ok(_) if line.ends_with('\n') => {}
            Err(e)
                if !matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return
            }
            _ => continue, // timeout: keep any partial line
        }
        let req = std::mem::take(&mut line)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        log.lock().unwrap().push(req.clone());
        let o = o.lock().unwrap().clone();
        if o.silent {
            continue;
        }
        if o.notify_noise {
            let _ = w.write_all(b"NOTIFY set MIXER:Current/InCh/Fader/Level 2 0 -1000\n");
        }
        let Some(reply) = answer(&req, &o) else {
            continue;
        };
        if w.write_all(format!("{reply}\n").as_bytes()).is_err() {
            return;
        }
    }
}

fn answer(req: &str, o: &YamahaOptions) -> Option<String> {
    if let ["get", path, x, "0"] = req.split(' ').collect::<Vec<_>>().as_slice() {
        let i: usize = x.parse().ok()?;
        let pick = match *path {
            "MIXER:Current/InCh/Fader/Level" => Some(0),
            "MIXER:Current/InCh/Fader/On" => Some(1),
            "MIXER:Current/InCh/ToSt/Pan" => Some(2),
            _ => None,
        };
        if let Some(k) = pick {
            if i >= o.channels.len() {
                return Some(format!("ERROR {req} InvalidArgument"));
            }
            let (l, on, pan) = o.mix.get(i).copied().flatten()?;
            let v = [l, on, pan][k];
            let get = if o.reply_with_get { "get " } else { "" };
            return Some(format!("OK {get}{path} {x} 0 {v}"));
        }
    }
    Some(answer_names(req, o))
}

fn answer_names(req: &str, o: &YamahaOptions) -> String {
    if req == "devinfo productname" {
        return match o.model {
            Some(m) => format!("OK devinfo productname \"{m}\""),
            None => "ERROR devinfo productname UnknownCommand".into(),
        };
    }
    if req == "devstatus runmode" {
        return "OK devstatus runmode \"normal\"".into();
    }
    let words: Vec<&str> = req.split(' ').collect();
    if let [cmd @ ("ssinfo_ex" | "ssinfot_ex"), book, number] = words.as_slice() {
        return match o.scenes.iter().find(|(n, _)| n == number) {
            Some((_, name)) => format!("OK {cmd} {book} {number} \"{name}\" \"\""),
            None => format!("ERROR {req} InvalidArgument"),
        };
    }
    let ["get", path, x, "0"] = words.as_slice() else {
        return format!("ERROR {req} InvalidArgument");
    };
    let Ok(i) = x.parse::<usize>() else {
        return format!("ERROR {req} InvalidArgument");
    };
    let value = match (*path, o.channels.get(i)) {
        (_, None) => return format!("ERROR {req} InvalidArgument"),
        ("MIXER:Current/InCh/Label/Name", Some(_)) if o.fader_name_only => {
            return format!("ERROR {req} UnknownAddress")
        }
        ("MIXER:Current/InCh/Label/Name" | "MIXER:Current/InCh/Fader/Name", Some((n, _))) => n,
        ("MIXER:Current/InCh/Label/Color", Some((_, c))) => c,
        _ => return format!("ERROR {req} UnknownAddress"),
    };
    let get = if o.reply_with_get { "get " } else { "" };
    format!("OK {get}{path} {x} 0 \"{value}\"")
}

impl Drop for YamahaSim {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ------------------------------------------------------- Allen & Heath

const AH_HEADER: [u8; 8] = [0xF0, 0x00, 0x00, 0x1A, 0x50, 0x10, 0x01, 0x00];

/// What a simulated Allen & Heath console knows and does.
#[derive(Clone)]
pub struct AhOptions {
    /// Base MIDI channel (1–12); queries on other channels get no answer.
    pub midi_channel: u8,
    /// Input channel names and colour values (0–7), from input 1.
    pub channels: Vec<(&'static str, u8)>,
    /// Answer Get Channel Colour.
    pub colours: bool,
    /// Send unrelated MIDI (fader NRPNs with running status, a clock byte)
    /// before each reply.
    pub noise: bool,
    /// Receive but never answer.
    pub silent: bool,
}

impl Default for AhOptions {
    fn default() -> Self {
        AhOptions {
            midi_channel: 1,
            channels: Vec::new(),
            colours: true,
            noise: false,
            silent: false,
        }
    }
}

/// A console that answers A&H MIDI over TCP queries.
pub struct AhSim {
    pub addr: SocketAddr,
    log: Log<u8>,
    opts: Arc<Mutex<AhOptions>>,
    conn: Arc<Mutex<Option<TcpStream>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AhSim {
    pub fn start(opts: AhOptions) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let log: Log<u8> = Arc::default();
        let opts = Arc::new(Mutex::new(opts));
        let conn: Arc<Mutex<Option<TcpStream>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (log2, opts2, conn2, stop2) = (log.clone(), opts.clone(), conn.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => {
                        *conn2.lock().unwrap() = s.try_clone().ok();
                        serve_ah(s, &opts2, &log2, &stop2);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        AhSim {
            addr,
            log,
            opts,
            conn,
            stop,
            thread: Some(thread),
        }
    }

    /// Every byte received so far.
    pub fn received(&self) -> Vec<u8> {
        self.log.lock().unwrap().clone()
    }

    /// Sends raw MIDI to the connected client.
    pub fn send(&self, bytes: &[u8]) {
        if let Some(c) = self.conn.lock().unwrap().as_mut() {
            let _ = c.write_all(bytes);
        }
    }

    /// Recalls scene `scene` (1-based) the way the console announces it:
    /// bank select, then program change, on the base MIDI channel.
    pub fn recall(&self, scene: u32) {
        let n = self.opts.lock().unwrap().midi_channel - 1;
        let (bank, prog) = ((scene - 1) / 128, (scene - 1) % 128);
        self.send(&[0xB0 | n, 0x00, bank as u8, 0xC0 | n, prog as u8]);
    }

    /// Closes the client's connection.
    pub fn drop_connection(&self) {
        if let Some(c) = self.conn.lock().unwrap().take() {
            let _ = c.shutdown(Shutdown::Both);
        }
    }

    /// Stops or resumes answering.
    pub fn set_silent(&self, silent: bool) {
        self.opts.lock().unwrap().silent = silent;
    }
}

/// Splits received bytes into SysEx messages (`F0 … F7`); anything outside
/// one is returned as its own one-byte "message", so it fails any check.
pub fn ah_messages(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut cur: Option<Vec<u8>> = None;
    for &b in bytes {
        match (&mut cur, b) {
            (None, 0xF0) => cur = Some(vec![b]),
            (None, _) => out.push(vec![b]),
            (Some(m), 0xF7) => {
                m.push(b);
                out.extend(cur.take());
            }
            (Some(m), _) => m.push(b),
        }
    }
    out.extend(cur);
    out
}

fn serve_ah(stream: TcpStream, o: &Mutex<AhOptions>, log: &Log<u8>, stop: &AtomicBool) {
    use std::io::Read;
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let mut w = stream.try_clone().unwrap();
    let mut r = stream;
    let mut buf = [0u8; 1024];
    let mut pending: Vec<u8> = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        let n = match r.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => return,
        };
        log.lock().unwrap().extend_from_slice(&buf[..n]);
        pending.extend_from_slice(&buf[..n]);
        // Answer each complete query.
        while let Some(end) = pending.iter().position(|&b| b == 0xF7) {
            let msg: Vec<u8> = pending.drain(..=end).collect();
            let o = o.lock().unwrap().clone();
            if o.silent {
                continue;
            }
            let Some(reply) = ah_answer(&msg, &o) else {
                continue;
            };
            let mut out = Vec::new();
            if o.noise {
                let n = o.midi_channel - 1;
                // NRPN fader move with running status, a clock in between.
                out.extend([0xB0 | n, 0x63, 0x20, 0xF8, 0x62, 0x17, 0x06, 0x40]);
            }
            out.extend(reply);
            if w.write_all(&out).is_err() {
                return;
            }
        }
    }
}

fn ah_answer(msg: &[u8], o: &AhOptions) -> Option<Vec<u8>> {
    let rest = msg.strip_prefix(&AH_HEADER)?;
    let [n, code, ch, 0xF7] = *rest else {
        return None;
    };
    if n != o.midi_channel - 1 {
        return None;
    }
    let (name, col) = o.channels.get(usize::from(ch)).copied().unwrap_or(("", 0));
    let mut v = AH_HEADER.to_vec();
    match code {
        0x01 => {
            v.extend([n, 0x02, ch]);
            v.extend(name.bytes());
        }
        0x04 if o.colours => v.extend([n, 0x05, ch, col]),
        _ => return None,
    }
    v.push(0xF7);
    Some(v)
}
