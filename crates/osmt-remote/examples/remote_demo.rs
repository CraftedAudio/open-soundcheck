// SPDX-License-Identifier: GPL-3.0-or-later

//! Try the remote without the app: runs the OSC and web servers with a
//! pretend show and prints every command they receive.
//!
//! ```sh
//! cargo run -p osmt-remote --example remote_demo            # random PIN
//! cargo run -p osmt-remote --example remote_demo -- 1234    # this PIN
//! cargo run -p osmt-remote --example remote_demo -- --local # this computer only
//! ```
//!
//! Then open the printed address on a phone on the same network, or send
//! OSC to port 9010. Stop with Ctrl+C. The pretend transport follows the
//! commands (play, record, markers), roughly like the app.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::unbounded;
use osmt_remote::{
    generate_pin, valid_pin, MarkerStatus, OscConfig, OscServer, RemoteCommand, RemoteStatus,
    StatusBoard, TransportMode, WebConfig, WebServer,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pin = args
        .iter()
        .find(|p| valid_pin(p))
        .cloned()
        .unwrap_or_else(generate_pin);
    // --local: listen on this computer only (no firewall prompt, no phone).
    let local = args.iter().any(|a| a == "--local");
    let bind = if local {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    };
    let (tx, rx) = unbounded();
    let board = StatusBoard::new();
    let wake: osmt_remote::WakeFn = Arc::new(|| {});
    let osc = OscServer::start(
        &OscConfig {
            bind,
            ..OscConfig::default()
        },
        tx.clone(),
        board.clone(),
        wake.clone(),
    )?;
    let web = WebServer::start(
        &WebConfig {
            bind,
            ..WebConfig::new(&pin)
        },
        tx,
        board.clone(),
        wake,
    )?;

    let ip = if local {
        "127.0.0.1".into()
    } else {
        lan_ip().map_or("<this computer's IP>".into(), |ip| ip.to_string())
    };
    println!("Phone:  http://{ip}:{}/#pin={pin}", web.local_addr().port());
    println!("PIN:    {pin}");
    println!("OSC:    UDP {ip}:{}", osc.local_addr().port());
    println!("Waiting for commands (Ctrl+C to stop)...");

    let mut s = RemoteStatus {
        show: "Riverside Hall - The Lanterns".into(),
        disk_time_left: Some(5.0 * 3600.0),
        markers: vec![
            MarkerStatus {
                name: "Opener".into(),
                time: 18.0,
            },
            MarkerStatus {
                name: "Ballad".into(),
                time: 106.0,
            },
        ],
        ..RemoteStatus::default()
    };
    let mut take = 2;
    let mut rec_started = Instant::now();
    let mut last = Instant::now();
    loop {
        // Move the pretend transport.
        let dt = last.elapsed().as_secs_f64();
        last = Instant::now();
        if s.mode != TransportMode::Stopped {
            s.position += dt;
        }
        if s.mode == TransportMode::Recording {
            s.recording_time = Some(rec_started.elapsed().as_secs_f64());
        }
        board.set(s.clone());

        let Ok(req) = rx.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        println!("{:<22} {:?}", req.from.to_string(), req.command);
        use RemoteCommand as C;
        let recording = s.mode == TransportMode::Recording;
        match req.command {
            C::Play if !recording => s.mode = TransportMode::Playing,
            C::Pause if !recording => s.mode = TransportMode::Stopped,
            C::TogglePlay if !recording => {
                s.mode = match s.mode {
                    TransportMode::Playing => TransportMode::Stopped,
                    _ => TransportMode::Playing,
                }
            }
            C::GoToStart if !recording => s.position = 0.0,
            C::NextMarker if !recording => {
                if let Some(m) = s.markers.iter().find(|m| m.time > s.position + 0.01) {
                    s.position = m.time;
                }
            }
            C::PrevMarker if !recording => {
                if let Some(m) = s.markers.iter().rev().find(|m| m.time < s.position - 0.5) {
                    s.position = m.time;
                } else {
                    s.position = 0.0;
                }
            }
            C::ToggleLoop => s.looping = !s.looping,
            C::AddMarker(name) => {
                let n = s.markers.len() + 1;
                s.markers.push(MarkerStatus {
                    name: name.unwrap_or_else(|| format!("Marker {n}")),
                    time: s.position,
                });
                s.markers.sort_by(|a, b| a.time.total_cmp(&b.time));
            }
            C::Record if !recording => {
                take += 1;
                s.mode = TransportMode::Recording;
                s.take = Some(take);
                rec_started = Instant::now();
            }
            C::Splice if recording => {
                take += 1;
                s.take = Some(take);
            }
            C::StopRecording if recording => {
                s.mode = TransportMode::Stopped;
                s.recording_time = None;
            }
            _ => println!("{:<22} (ignored in this state)", ""),
        }
    }
}

/// This computer's address on the local network, if it has one: the
/// interface a packet to a public address would leave from (nothing is sent).
fn lan_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?; // TEST-NET-1, never routed
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}
