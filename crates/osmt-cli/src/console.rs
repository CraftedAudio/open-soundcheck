// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli console-names`, `console-watch`, `console-mix` and
//! `wing-routing`: read channel names from a console, watch it for scene
//! recalls (FR-28), grab its fader levels, mutes and pans (FR-41), and
//! find which Wing strip feeds each USB output (v0.7.1).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use osmt_console::{
    read_console, read_console_mix, read_console_routing, read_wing_raw, scene_marker_name,
    ConsoleKind, ConsoleMixRead, ConsoleRoute, ConsoleSettings, Mapping, MixPlan, SceneWatch,
    UsbStrip, WatchEvent, WatchTiming, WingQuery, WING_CHANNELS, WING_USB_OUTPUTS,
    WING_USER_SIGNALS,
};
use osmt_core::{MixEdit, ShowConfig, TrackMix, MIX_OFF_DB};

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

/// A level as text: `off` or a signed dB value.
fn level_text(db: f64) -> String {
    if db <= MIX_OFF_DB {
        "off".into()
    } else {
        format!("{db:+.1} dB")
    }
}

/// A pan as text: `C`, `L30` or `R100`.
fn pan_text(pan: f64) -> String {
    let p = (pan * 100.0).round() as i32;
    match p {
        0 => "C".into(),
        p if p < 0 => format!("L{}", -p),
        p => format!("R{p}"),
    }
}

fn mix_text(m: &TrackMix) -> String {
    format!(
        "{:>9} {:>5}{}",
        level_text(m.level_db),
        pan_text(m.pan),
        if m.mute { "  muted" } else { "" }
    )
}

/// What `console-mix` does with a show.
pub struct MixShow<'a> {
    /// The show config (.osmt).
    pub path: &'a Path,
    /// Nth console channel to track N, instead of by channel number.
    pub track_order: bool,
    /// Save the grabbed values as the show's base mix.
    pub save: bool,
}

/// Grabs the console's fader levels, mutes and pans (FR-41) and prints
/// them; with a show, prints the preview mapped to its tracks and, with
/// `save`, sets the show's base mix (send levels and polarity unchanged).
pub fn console_mix(
    console: &ConsoleSettings,
    show: Option<MixShow<'_>>,
    timeout: Duration,
) -> Result<()> {
    eprintln!("Grabbing the mix from {} (read-only)…", describe(console));
    let mut last = 0;
    let read = read_console_mix(console, timeout, &mut |done, total| {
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
    let Some(target) = show else {
        print_console_mix(&read);
        return Ok(());
    };
    let mut cfg = ShowConfig::load(target.path)
        .with_context(|| format!("loading show {}", target.path.display()))?;
    let mapping = if target.track_order {
        Mapping::TrackOrder
    } else {
        Mapping::ByChannel
    };
    let plan = MixPlan::new(&cfg, &read, mapping, &|t| *t.mix);
    for r in &plan.rows {
        let Some(n) = r.track_number else {
            println!("{:>4}  (no track)", r.channel);
            continue;
        };
        let play = if r.play { " (play)" } else { "" };
        let track = format!("{n} {}{play}", r.track_name);
        match (r.old, r.new) {
            (_, None) => println!("{:>4}  {track:<24} no answer: unchanged", r.channel),
            (Some(old), Some(new)) if old != new => println!(
                "{:>4}  {track:<24} {} -> {}",
                r.channel,
                mix_text(&old),
                mix_text(&new)
            ),
            (_, Some(new)) => println!("{:>4}  {track:<24} {}", r.channel, mix_text(&new)),
        }
    }
    let changes = plan.changes();
    if !target.save {
        eprintln!(
            "{} tracks would change. Add --save to set the show's base mix.",
            changes.len()
        );
        return Ok(());
    }
    for (id, m) in &changes {
        cfg.edit_mix(&[*id], MixEdit::Set(*m))?;
    }
    cfg.save(target.path)
        .with_context(|| format!("saving show {}", target.path.display()))?;
    eprintln!(
        "{} tracks changed; saved the show's base mix.",
        changes.len()
    );
    Ok(())
}

fn route_text(route: Option<ConsoleRoute>, channel: u32) -> String {
    match route {
        None => format!("ch {channel}"),
        Some(ConsoleRoute::Channel(n)) => format!("ch {n}"),
        Some(ConsoleRoute::None) => "none".to_owned(),
    }
}

fn strip_text(s: &UsbStrip) -> String {
    match s {
        UsbStrip::Strip(n) => format!("ch {n}"),
        UsbStrip::Ambiguous(v) => {
            let l: Vec<String> = v.iter().map(|n| format!("ch {n}")).collect();
            format!("several: {}", l.join(", "))
        }
        UsbStrip::NoStrip => "no channel strip".to_owned(),
        UsbStrip::Unknown => "no answer".to_owned(),
    }
}

/// Reads a Wing's or X32/M32's routing and prints which strip feeds each
/// recorder output (USB on a Wing, card on an X32); with a show, prints
/// each track's console channel before and after and, with `save`, saves
/// them in the show.
pub fn console_routing(
    console: &ConsoleSettings,
    show: Option<&Path>,
    save: bool,
    timeout: Duration,
) -> Result<()> {
    eprintln!("Reading the routing of {} (read-only)…", describe(console));
    if console.kind == ConsoleKind::X32 {
        eprintln!("  X32/M32 routing is experimental until confirmed on a real console (firmware 4.0 or later).");
    }
    let mut last = 0;
    let read = read_console_routing(console, timeout, &mut |done, total| {
        if done >= last + 8 || done == total {
            last = done;
            eprint!("\r  {done}/{total}");
            let _ = std::io::stderr().flush();
        }
        true
    })?;
    eprintln!();
    let matches = read.matches();
    let out = read.output_name();
    let Some(path) = show else {
        for m in &matches {
            if m.strip != UsbStrip::NoStrip || m.source != "off" {
                println!(
                    "{out} {:>2}  {:<36} {}",
                    m.usb,
                    m.source,
                    strip_text(&m.strip)
                );
            }
        }
        return Ok(());
    };
    let mut cfg =
        ShowConfig::load(path).with_context(|| format!("loading show {}", path.display()))?;
    let plan = read.plan(&cfg);
    for r in &plan.rows {
        let track = format!("{} {}", r.track_number, r.track_name);
        let old = route_text(r.old, r.channel);
        let Some(m) = &r.found else {
            println!(
                "{track:<24} ch {:>3}  above the {out} outputs: {old}",
                r.channel
            );
            continue;
        };
        let new = match r.new {
            Some(n) if r.changes() => format!("{old} -> {}", route_text(n, r.channel)),
            Some(_) => old,
            None => format!("{old} (unchanged: {})", strip_text(&m.strip)),
        };
        println!("{track:<24} {out} {:>2}  {:<36} {new}", m.usb, m.source);
    }
    let n = plan.change_count();
    if !save {
        eprintln!("{n} tracks would change. Add --save to save the console channels in the show.");
        return Ok(());
    }
    plan.apply(&mut cfg, &BTreeMap::new())?;
    cfg.save(path)
        .with_context(|| format!("saving show {}", path.display()))?;
    eprintln!("{n} tracks changed; saved the show.");
    Ok(())
}

/// The queries `wing-raw` sends: names, colors and channel links, and with `routing` the
/// USB outputs, channel inputs and User Signals (all on the Wing's list).
fn wing_raw_queries(routing: bool) -> Vec<WingQuery> {
    let mut q: Vec<WingQuery> = (1..=WING_CHANNELS)
        .flat_map(|n| {
            [
                WingQuery::ChannelName(n),
                WingQuery::ChannelColor(n),
                WingQuery::ChannelLink(n),
            ]
        })
        .collect();
    if routing {
        for n in 1..=WING_USB_OUTPUTS {
            q.extend([WingQuery::UsbOutGroup(n), WingQuery::UsbOutIndex(n)]);
        }
        for n in 1..=WING_CHANNELS {
            q.extend([
                WingQuery::InputGroup(n),
                WingQuery::InputIndex(n),
                WingQuery::AltGroup(n),
                WingQuery::AltIndex(n),
                WingQuery::AltSwitch(n),
                WingQuery::InputMode(n),
            ]);
        }
        for k in 1..=WING_USER_SIGNALS {
            q.extend([WingQuery::UserGroup(k), WingQuery::UserIndex(k)]);
        }
    }
    q
}

/// Prints a Wing's raw replies (address, type tags, values) to check its
/// reply formats.
pub fn wing_raw(address: &str, routing: bool, timeout: Duration) -> Result<()> {
    let console = ConsoleSettings::new(ConsoleKind::Wing, address);
    eprintln!(
        "Reading raw replies from {} (read-only)…",
        describe(&console)
    );
    let queries = wing_raw_queries(routing);
    let mut last = 0;
    let replies = read_wing_raw(&console, &queries, timeout, &mut |done, total| {
        if done >= last + 16 || done == total {
            last = done;
            eprint!("\r  {done}/{total}");
            let _ = std::io::stderr().flush();
        }
        true
    })?;
    eprintln!();
    for (address, reply) in &replies {
        println!("{address:<28} {}", reply.as_deref().unwrap_or("(no reply)"));
    }
    Ok(())
}

fn print_console_mix(read: &ConsoleMixRead) {
    for c in &read.channels {
        match &c.mix {
            Some(f) => println!(
                "{:>4}  {}",
                c.channel,
                mix_text(&TrackMix {
                    level_db: f.level_db,
                    pan: f.pan,
                    mute: f.mute,
                    invert: false,
                })
            ),
            None => println!("{:>4}  no answer", c.channel),
        }
    }
    let missing = read.channels.iter().filter(|c| c.mix.is_none()).count();
    eprintln!(
        "{} channels read{}.",
        read.channels.len(),
        if missing > 0 {
            format!(", {missing} did not answer")
        } else {
            String::new()
        }
    );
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
    fn wing_raw_sends_only_listed_queries() {
        let all = WingQuery::all();
        assert_eq!(wing_raw_queries(false).len(), 120);
        let q = wing_raw_queries(true);
        assert_eq!(q.len(), 120 + 96 + 240 + 96);
        assert!(q.iter().all(|q| all.contains(q)));
    }

    #[test]
    fn mix_texts() {
        assert_eq!(level_text(-90.0), "off");
        assert_eq!(level_text(-3.5), "-3.5 dB");
        assert_eq!(pan_text(-0.3), "L30");
        assert_eq!(pan_text(1.0), "R100");
        let m = TrackMix {
            level_db: 0.0,
            pan: 0.0,
            mute: true,
            invert: false,
        };
        assert_eq!(mix_text(&m), "  +0.0 dB     C  muted");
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
