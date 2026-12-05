// SPDX-License-Identifier: GPL-3.0-or-later

//! Simulated consoles on loopback for the client tests (FR-28). Each one
//! answers the queries it knows and logs every message it receives, so the
//! tests can check that the clients send nothing but allowed queries.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use rosc::{OscMessage, OscPacket, OscType};

type Log<T> = Arc<Mutex<Vec<T>>>;

/// A console that answers OSC queries over UDP.
pub struct OscSim {
    pub addr: SocketAddr,
    log: Log<OscMessage>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl OscSim {
    fn start(reply: impl Fn(&OscMessage) -> Option<Vec<OscType>> + Send + 'static) -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let addr = sock.local_addr().unwrap();
        let log: Log<OscMessage> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (log2, stop2) = (log.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut buf = vec![0u8; 65_536];
            while !stop2.load(Ordering::Relaxed) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else {
                    continue;
                };
                let Ok((_, OscPacket::Message(m))) = rosc::decoder::decode_udp(&buf[..n]) else {
                    panic!("not an OSC message: {:?}", &buf[..n]);
                };
                log2.lock().unwrap().push(m.clone());
                // Some unrelated traffic first, as a live console sends.
                let noise = OscPacket::Message(OscMessage {
                    addr: "/ch/05/mix/fader".into(),
                    args: vec![OscType::Float(0.75)],
                });
                let _ = sock.send_to(&rosc::encoder::encode(&noise).unwrap(), from);
                if let Some(args) = reply(&m) {
                    let p = OscPacket::Message(OscMessage {
                        addr: m.addr.clone(),
                        args,
                    });
                    let _ = sock.send_to(&rosc::encoder::encode(&p).unwrap(), from);
                }
            }
        });
        OscSim {
            addr,
            log,
            stop,
            thread: Some(thread),
        }
    }

    /// An X32 with these channel names and color values (channels 1…32;
    /// missing ones are empty and off).
    pub fn x32(model: &'static str, channels: Vec<(&'static str, i32)>) -> Self {
        OscSim::start(move |m| {
            let a = &m.addr;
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
        })
    }

    /// A Wing with these channel names and color values (channels 1…40).
    pub fn wing(channels: Vec<(&'static str, i32)>) -> Self {
        OscSim::start(move |m| {
            let rest = m.addr.strip_prefix("/ch/")?;
            let (n, param) = rest.split_once('/')?;
            let n: usize = n.parse().ok()?;
            if !(1..=40).contains(&n) {
                return None;
            }
            let (name, color) = channels.get(n - 1).copied().unwrap_or(("", 1));
            match param {
                "name" => Some(vec![OscType::String(name.into())]),
                "col" => Some(vec![
                    OscType::String(color.to_string()),
                    OscType::Float(color as f32 / 12.0),
                    OscType::Int(color),
                ]),
                _ => None,
            }
        })
    }

    /// A UDP port that never answers.
    pub fn silent() -> Self {
        OscSim::start(|_| None)
    }

    /// Every message received so far.
    pub fn received(&self) -> Vec<OscMessage> {
        self.log.lock().unwrap().clone()
    }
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
        }
    }
}

/// A Yamaha console on loopback TCP.
pub struct YamahaSim {
    pub addr: SocketAddr,
    log: Log<String>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl YamahaSim {
    pub fn start(opts: YamahaOptions) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let log: Log<String> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (log2, stop2) = (log.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => serve(s, &opts, &log2, &stop2),
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        YamahaSim {
            addr,
            log,
            stop,
            thread: Some(thread),
        }
    }

    /// Every line received so far (without line endings).
    pub fn received(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, o: &YamahaOptions, log: &Log<String>, stop: &AtomicBool) {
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
            _ => continue, // timeout: keep any partial line
        }
        let req = std::mem::take(&mut line)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        log.lock().unwrap().push(req.clone());
        if o.silent {
            continue;
        }
        if o.notify_noise {
            let _ = w.write_all(b"NOTIFY set MIXER:Current/InCh/Fader/Level 2 0 -1000\n");
        }
        let reply = answer(&req, o);
        let _ = w.write_all(format!("{reply}\n").as_bytes());
    }
}

fn answer(req: &str, o: &YamahaOptions) -> String {
    if req == "devinfo productname" {
        return match o.model {
            Some(m) => format!("OK devinfo productname \"{m}\""),
            None => "ERROR devinfo productname UnknownCommand".into(),
        };
    }
    let words: Vec<&str> = req.split(' ').collect();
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
