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

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::unbounded;
use osmt_remote::{
    generate_pin, lan_addresses, phone_url, valid_pin, MarkerStatus, OscConfig, OscServer,
    RemoteCommand, RemoteStatus, SetlistStatus, StatusBoard, TransportMode, WebConfig, WebServer,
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

    let ips: Vec<IpAddr> = if local {
        vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
    } else {
        lan_addresses().into_iter().map(IpAddr::V4).collect()
    };
    if ips.is_empty() {
        println!("No network address found: is this computer on a network?");
    }
    for ip in &ips {
        println!("Phone:  {}", phone_url(*ip, web.local_addr().port(), &pin));
    }
    println!("PIN:    {pin}");
    for ip in &ips {
        println!("OSC:    UDP {ip}:{}", osc.local_addr().port());
    }
    println!("Waiting for commands (Ctrl+C to stop)...");

    let mut s = RemoteStatus {
        show: "Riverside Hall - The Lanterns".into(),
        disk_time_left: Some(5.0 * 3600.0),
        markers: vec![
            MarkerStatus {
                id: 1,
                name: "Opener".into(),
                time: 18.0,
                bpm: Some(128.0),
                time_sig: Some([4, 4]),
            },
            MarkerStatus {
                id: 2,
                name: "Ballad".into(),
                time: 106.0,
                bpm: Some(72.0),
                time_sig: Some([6, 8]),
            },
        ],
        setlist: SetlistStatus {
            songs: vec!["Opener".into(), "Ballad".into(), "Closer".into()],
            current: Some("Ballad".into()),
            next: Some("Closer".into()),
            next_number: Some(3),
            song_time: Some(95.0),
            song_target: Some(300.0),
            ahead: Some(45.0),
            pacing: "0:45 ahead".into(),
            bpm: Some(72.0),
            click_bpm: Some(72.0),
            click_available: true,
            ..SetlistStatus::default()
        },
        ..RemoteStatus::default()
    };
    let mut next_id = 3;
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
        // The section: the latest marker at or before the position.
        s.section = s
            .markers
            .iter()
            .filter(|m| m.time <= s.position)
            .max_by(|a, b| a.time.total_cmp(&b.time))
            .cloned();
        s.last_marker = s.markers.iter().max_by_key(|m| m.id).cloned();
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
            C::AutoMarkers(on) => s.auto_markers = on,
            C::AddMarker(name) => {
                let n = s.markers.len() + 1;
                s.markers.push(MarkerStatus {
                    id: next_id,
                    name: name.unwrap_or_else(|| format!("Marker {n}")),
                    time: s.position,
                    ..MarkerStatus::default()
                });
                next_id += 1;
                s.markers.sort_by(|a, b| a.time.total_cmp(&b.time));
            }
            C::RenameMarker { id, name } => {
                if let Some(m) = s.markers.iter_mut().find(|m| m.id == id) {
                    m.name = name;
                }
            }
            C::DeleteMarker(id) => s.markers.retain(|m| m.id != id),
            C::GoToMarker(id) if !recording => {
                if let Some(m) = s.markers.iter().find(|m| m.id == id) {
                    s.position = m.time;
                }
            }
            C::SectionTempo(bpm) => {
                let id = s.section.as_ref().map(|m| m.id);
                if let Some(m) = s.markers.iter_mut().find(|m| Some(m.id) == id) {
                    m.bpm = Some(bpm.round());
                    m.time_sig.get_or_insert([4, 4]);
                }
            }
            C::TappedBpm(bpm) => s.setlist.tapped_bpm = Some(bpm),
            C::Click(on) => s.setlist.click = on,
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
