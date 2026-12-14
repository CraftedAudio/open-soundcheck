// SPDX-License-Identifier: GPL-3.0-or-later

//! Try the remote without the app: runs the OSC and web servers with a
//! pretend show and prints every command they receive.
//!
//! ```sh
//! cargo run -p osmt-remote --example remote_demo            # random PIN
//! cargo run -p osmt-remote --example remote_demo -- 1234    # this PIN
//! cargo run -p osmt-remote --example remote_demo -- --local # this computer only
//! cargo run -p osmt-remote --example remote_demo -- --time 21:14 # clock's time of day
//! ```
//!
//! Then open the printed address on a phone on the same network, or send
//! OSC to port 9010. Stop with Ctrl+C. The pretend transport follows the
//! commands (play, record, markers), roughly like the app.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::unbounded;
use osmt_remote::{
    generate_pin, lan_addresses, phone_url, valid_pin, ClockStatus, MarkerStatus, OscConfig,
    OscServer, PreflightState, PreflightStatus, RemoteCommand, RemoteStatus, ScheduleStatus,
    SetlistStatus, StatusBoard, TransportMode, WebConfig, WebServer,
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
    // --time HH:MM: the Clock page's time of day starts there (else UTC).
    let day_start: Option<u64> = args
        .iter()
        .position(|a| a == "--time")
        .and_then(|i| args.get(i + 1))
        .and_then(|t| t.split_once(':'))
        .and_then(|(h, m)| Some(h.parse::<u64>().ok()? * 3600 + m.parse::<u64>().ok()? * 60));
    let started = Instant::now();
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
        preflight: PreflightStatus {
            state: PreflightState::Warnings,
            summary: "Passed with 1 warning: Backup drive".into(),
            at: "19:30".into(),
            failed: Vec::new(),
            warnings: vec!["Backup drive".into()],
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
        // Record clears the Preflight result, as in the app (FR-45).
        if s.mode == TransportMode::Recording {
            s.preflight = PreflightStatus::default();
        }
        // A schedule (FR-46): armed while stopped, its recording after.
        s.schedule = if s.mode == TransportMode::Recording {
            ScheduleStatus {
                state: "recording".into(),
                line: "Stops after 10 min of silence from 22:30".into(),
                next: "silence counts".into(),
                next_at: String::new(),
                can_skip: true,
            }
        } else {
            ScheduleStatus {
                state: "armed".into(),
                line: "Armed: waiting for signal, latest 20:00".into(),
                next: "starts at the latest".into(),
                next_at: String::new(),
                can_skip: true,
            }
        };
        s.clock = clock(&s, day_start.map(|d| d + started.elapsed().as_secs()));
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

/// `m:ss`, or `h:mm:ss` from an hour.
fn mmss(secs: f64) -> String {
    let t = secs.max(0.0) as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The Big clock's lines (FR-47) for the pretend show; the time of day is
/// `day_s` seconds after midnight, else UTC (the demo has no time zone).
fn clock(s: &RemoteStatus, day_s: Option<u64>) -> ClockStatus {
    let t = s.position.max(0.0);
    let main = format!(
        "{}:{:02}:{:02}.{}",
        (t as u64) / 3600,
        (t as u64 / 60) % 60,
        t as u64 % 60,
        ((t.fract()) * 10.0) as u64
    );
    let day = day_s.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }) % 86_400;
    let l = &s.setlist;
    let song_time = match (l.song_time, l.song_target) {
        (Some(e), Some(g)) => format!("{} / {}", mmss(e), mmss(g)),
        (Some(e), None) => mmss(e),
        _ => String::new(),
    };
    ClockStatus {
        mode: s.mode,
        main,
        time_of_day: format!("{:02}:{:02}:{:02}", day / 3600, day / 60 % 60, day % 60),
        setlist: !l.songs.is_empty(),
        song: l.current.clone().unwrap_or_default(),
        song_time,
        song_over: matches!((l.song_time, l.song_target), (Some(e), Some(g)) if e > g),
        set: l.pacing.clone(),
        behind: l.ahead.is_some_and(|a| a < 0.0),
        next: match &l.next {
            Some(n) if l.waiting_for_go => format!("{n} (waits for Go)"),
            Some(n) => n.clone(),
            None => String::new(),
        },
        warning: (s.dropouts > 0).then(|| format!("Dropouts: {}", s.dropouts)),
        preflight: None,
        schedule: Some(s.schedule.line.clone()),
    }
}
