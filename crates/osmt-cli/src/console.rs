// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli console-names`: read channel names from a console (FR-28).

use std::io::Write;
use std::time::Duration;

use anyhow::{anyhow, Result};
use osmt_console::{
    read_channels, scene_marker_name, ConsoleKind, SceneWatch, WatchEvent, WatchTiming,
};

fn parse_kind(kind: &str) -> Result<ConsoleKind> {
    ConsoleKind::from_key(kind)
        .ok_or_else(|| anyhow!("unknown console \"{kind}\" (use x32, wing or yamaha)"))
}

/// Prints scene recalls, losses and reconnects until Enter or `seconds`.
pub fn console_watch(kind: &str, address: &str, seconds: Option<Duration>) -> Result<()> {
    let kind = parse_kind(kind)?;
    eprintln!(
        "Watching {} at {address} for scene recalls (read-only). {}",
        kind.label(),
        if seconds.is_some() {
            ""
        } else {
            "Press Enter to stop."
        }
    );
    let start = std::time::Instant::now();
    let watch = SceneWatch::start(kind, address, WatchTiming::default(), move |e| {
        let t = start.elapsed().as_secs_f64();
        match e {
            WatchEvent::Connected { model } => {
                println!(
                    "{t:8.1} s  connected{}",
                    model.map(|m| format!(" ({m})")).unwrap_or_default()
                );
            }
            WatchEvent::SceneRecalled { scene, name } => {
                println!(
                    "{t:8.1} s  scene {scene} recalled -> marker \"{}\"",
                    scene_marker_name(&scene, &name)
                );
            }
            WatchEvent::Lost { reason } => println!("{t:8.1} s  lost: {reason} (retrying)"),
        }
    })?;
    match seconds {
        Some(d) => std::thread::sleep(d),
        None => {
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
        }
    }
    watch.stop();
    Ok(())
}

/// Reads and prints the console's input channel names and colors.
pub fn console_names(kind: &str, address: &str, csv: bool, timeout: Duration) -> Result<()> {
    let kind = parse_kind(kind)?;
    eprintln!("Reading channel names from {} at {address}…", kind.label());
    let mut last = 0;
    let read = read_channels(kind, address, timeout, &mut |done, total| {
        if done >= last + 8 || done == total {
            last = done;
            eprint!("\r  {done}/{total} channels");
            let _ = std::io::stderr().flush();
        }
        true
    })?;
    eprintln!();
    if let Some(m) = &read.model {
        eprintln!("Console model: {m}");
    }
    if csv {
        println!("channel,name,color");
        for c in &read.channels {
            println!(
                "{},{},{}",
                c.channel,
                csv_field(&c.name),
                c.color.as_deref().unwrap_or("")
            );
        }
    } else {
        for c in &read.channels {
            println!(
                "{:>4}  {:<20} {}",
                c.channel,
                if c.name.is_empty() {
                    "(no name)"
                } else {
                    &c.name
                },
                c.color.as_deref().unwrap_or("")
            );
        }
    }
    eprintln!("{} channels read.", read.channels.len());
    Ok(())
}

/// Quotes a CSV field when needed.
fn csv_field(s: &str) -> String {
    if s.contains([',', '"', ';', '\t']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_fields_round_trip_through_the_parser() {
        let names = ["Kick", "Vox, lead", "12\" Snare", "a;b"];
        let text: String = names
            .iter()
            .enumerate()
            .map(|(i, n)| format!("{},{}\n", i + 1, csv_field(n)))
            .collect();
        let parsed = osmt_console::parse_channel_list(&text);
        let got: Vec<&str> = parsed.channels.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(got, names);
    }
}
