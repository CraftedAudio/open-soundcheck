// SPDX-License-Identifier: GPL-3.0-or-later

//! Sends one OSC message and prints the replies: a stand-in for an OSC
//! controller (TouchOSC, Companion) when checking the remote (FR-17).
//!
//! ```sh
//! cargo run -p osmt-remote --example osc_send -- [--to HOST:PORT] [--wait SECONDS] ADDRESS [ARGS...]
//!
//! cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/status
//! cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/marker "Chorus"
//! cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/record/stop 1
//! cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 --wait 3 /osmt/subscribe
//! ```
//!
//! `--to` defaults to 127.0.0.1:9010 and `--wait` (how long to print
//! replies) to 1 second. Arguments that look like whole numbers are sent as
//! int, other numbers as float, `true`/`false` as bool, anything else as a
//! string; put `s:` in front to force a string (`s:42`).

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use rosc::{OscMessage, OscPacket, OscType};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut to = "127.0.0.1:9010".to_string();
    let mut wait = 1.0_f64;
    let mut rest = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--to" => to = args.next().ok_or("--to needs HOST:PORT")?,
            "--wait" => wait = args.next().ok_or("--wait needs seconds")?.parse()?,
            _ => rest.push(a),
        }
    }
    let Some((addr, values)) = rest.split_first() else {
        eprintln!("usage: osc_send [--to HOST:PORT] [--wait SECONDS] ADDRESS [ARGS...]");
        std::process::exit(2);
    };
    if !addr.starts_with('/') {
        // Git Bash turns /osmt/... into C:/Program Files/Git/osmt/...
        eprintln!(
            "OSC addresses start with / (got {addr:?}). In Git Bash, run with MSYS_NO_PATHCONV=1, or use PowerShell."
        );
        std::process::exit(2);
    }
    let target: SocketAddr = to
        .to_socket_addrs()?
        .find(SocketAddr::is_ipv4)
        .ok_or("no IPv4 address for --to")?;

    let msg = OscMessage {
        addr: addr.clone(),
        args: values.iter().map(|v| parse_arg(v)).collect(),
    };
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.send_to(
        &rosc::encoder::encode(&OscPacket::Message(msg.clone()))?,
        target,
    )?;
    println!("sent    {} {}", msg.addr, show_args(&msg.args));

    // Print replies until the wait is over.
    let end = Instant::now() + Duration::from_secs_f64(wait.max(0.0));
    let mut buf = vec![0u8; 65_536];
    let mut replies = 0;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        sock.set_read_timeout(Some(left))?;
        let Ok((n, from)) = sock.recv_from(&mut buf) else {
            break;
        };
        replies += 1;
        match rosc::decoder::decode_udp(&buf[..n]) {
            Ok((_, packet)) => {
                println!("reply from {from}:");
                let mut msgs = Vec::new();
                osmt_remote::osc::flatten(packet, &mut msgs);
                for m in msgs {
                    println!("        {} {}", m.addr, show_args(&m.args));
                }
            }
            Err(e) => println!("reply from {from}: not OSC ({e:?})"),
        }
    }
    if replies == 0 {
        println!("(no reply; commands get none, /osmt/status and /osmt/subscribe do)");
    }
    Ok(())
}

fn parse_arg(v: &str) -> OscType {
    if let Some(s) = v.strip_prefix("s:") {
        return OscType::String(s.into());
    }
    if let Ok(i) = v.parse::<i32>() {
        return OscType::Int(i);
    }
    if let Ok(f) = v.parse::<f32>() {
        return OscType::Float(f);
    }
    match v {
        "true" => OscType::Bool(true),
        "false" => OscType::Bool(false),
        _ => OscType::String(v.into()),
    }
}

fn show_args(args: &[OscType]) -> String {
    args.iter()
        .map(|a| match a {
            OscType::Int(i) => i.to_string(),
            OscType::Float(f) => format!("{f}"),
            OscType::Bool(b) => b.to_string(),
            OscType::String(s) => format!("\"{s}\""),
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}
