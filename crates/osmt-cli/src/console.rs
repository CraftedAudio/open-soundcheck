// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli console-names` and `console-watch`: read channel names from a
//! console, and watch it for scene recalls (FR-28).

use std::io::Write;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use osmt_console::{
    read_console, scene_marker_name, ConsoleKind, ConsoleSettings, SceneWatch, WatchEvent,
    WatchTiming,
};

/// The console from the command line: kind, address and (Allen & Heath)
/// base MIDI channel.
pub fn target(kind: &str, address: &str, midi_channel: Option<u8>) -> Result<ConsoleSettings> {
    let kind = ConsoleKind::from_key(kind).ok_or_else(|| {
        anyhow!("unknown console \"{kind}\" (use x32, wing, yamaha, dlive or avantis)")
    })?;
    if midi_channel.is_some() && !kind.is_allen_heath() {
        bail!("--midi-channel is only used with dlive and avantis");
    }
    Ok(ConsoleSettings {
        midi_channel,
        ..ConsoleSettings::new(kind, address)
    })
}

/// The console in words, e.g. `Allen & Heath Avantis at 10.0.0.9 (MIDI
/// channel 12)`.
fn describe(c: &ConsoleSettings) -> String {
    let mut s = format!("{} at {}", c.kind.label(), c.address);
    if c.kind.is_allen_heath() {
        s.push_str(&format!(" (MIDI channel {})", c.midi_channel()));
    }
    s
}

/// Prints scene recalls, losses and reconnects until Enter or `seconds`.
pub fn console_watch(console: &ConsoleSettings, seconds: Option<Duration>) -> Result<()> {
    eprintln!(
        "Watching {} for scene recalls (read-only). {}",
        describe(console),
        if seconds.is_some() {
            ""
        } else {
            "Press Enter to stop."
        }
    );
    let start = std::time::Instant::now();
    let watch = SceneWatch::watch_console(console, WatchTiming::default(), move |e| {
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
pub fn console_names(console: &ConsoleSettings, csv: bool, timeout: Duration) -> Result<()> {
    eprintln!("Reading channel names from {}…", describe(console));
    let mut last = 0;
    let read = read_console(console, timeout, &mut |done, total| {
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
    fn targets_from_the_command_line() {
        let t = target("Avantis", "10.0.0.9", None).unwrap();
        assert_eq!((t.kind, t.midi_channel()), (ConsoleKind::Avantis, 12));
        assert_eq!(
            describe(&t),
            "Allen & Heath Avantis at 10.0.0.9 (MIDI channel 12)"
        );
        let t = target("dlive", "10.0.0.8", Some(5)).unwrap();
        assert_eq!(t.midi_channel(), 5);
        assert!(target("x32", "10.0.0.7", Some(5)).is_err());
        assert!(target("sq", "10.0.0.7", None).is_err());
        assert_eq!(
            describe(&target("wing", "w", None).unwrap()),
            "Behringer Wing at w"
        );
    }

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
