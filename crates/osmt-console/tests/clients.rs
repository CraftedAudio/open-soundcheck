// SPDX-License-Identifier: GPL-3.0-or-later

//! Console clients against simulated consoles on loopback (FR-28): names
//! and colors are read, and nothing but the allowed queries is sent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashSet;
use std::net::TcpListener;
use std::time::{Duration, Instant};

use common::{ah_messages, AhOptions, AhSim, OscSim, YamahaOptions, YamahaSim};
use osmt_console::{
    colors, read_channels, read_console, read_wing_raw, AhQuery, ConsoleError, ConsoleKind,
    ConsoleRead, ConsoleSettings, WingQuery, X32Query, YamahaQuery,
};
use osmt_core::preset_color;

const TIMEOUT: Duration = Duration::from_millis(500);

fn read(kind: ConsoleKind, addr: std::net::SocketAddr) -> Result<ConsoleRead, ConsoleError> {
    read_channels(kind, &addr.to_string(), TIMEOUT, &mut |_, _| true)
}

fn preset(name: &str) -> Option<String> {
    preset_color(name).map(str::to_owned)
}

/// Every OSC message was a query (no arguments) on the allowed list.
fn assert_only_osc_queries(sim: &OscSim, allowed: &HashSet<String>) {
    let got = sim.received();
    assert!(!got.is_empty());
    for m in got {
        assert!(m.args.is_empty(), "{} sent with arguments", m.addr);
        assert!(
            allowed.contains(&m.addr),
            "{} is not an allowed query",
            m.addr
        );
    }
}

#[test]
fn x32_names_and_colors() {
    let sim = OscSim::x32(
        "X32C",
        vec![("Kick In", 1), ("Snare  ", 12), ("", 0), ("Vox", 7)],
    );
    let r = read(ConsoleKind::X32, sim.addr).unwrap();
    assert_eq!(r.model.as_deref(), Some("X32C"));
    assert_eq!(r.channels.len(), 32);
    let c = &r.channels;
    assert_eq!((c[0].channel, c[0].name.as_str()), (1, "Kick In"));
    assert_eq!(c[0].color, preset("red"));
    assert_eq!(c[1].name, "Snare", "trimmed");
    assert_eq!(c[1].color, preset("blue"), "inverted blue");
    assert_eq!((c[2].name.as_str(), c[2].color.as_ref()), ("", None));
    assert_eq!(c[3].color, preset("light gray"));
    assert_eq!(c[31].channel, 32);

    let allowed: HashSet<String> = X32Query::all().into_iter().map(|q| q.address()).collect();
    assert_only_osc_queries(&sim, &allowed);
}

/// FR-45: Preflight's console check against a simulated X32 whose names
/// differ from the show's, sending only the name queries; a console that
/// does not answer is a warning; no console set: no check.
#[test]
fn preflight_lists_names_that_differ() {
    let sim = OscSim::x32(
        "X32",
        vec![("Kick In", 1), ("Snare", 12), ("", 0), ("Vox", 7)],
    );
    let mut show = osmt_core::ShowConfig::new("Show", 4).unwrap();
    show.rename_from_list("Kick\nSnare\nBass\nLead Vox");
    let none = std::sync::atomic::AtomicBool::new(false);
    assert_eq!(osmt_console::preflight_console(&show, TIMEOUT, &none), None);

    show.console = Some(ConsoleSettings::new(
        ConsoleKind::X32,
        &sim.addr.to_string(),
    ));
    let c = osmt_console::preflight_console(&show, TIMEOUT, &none).unwrap();
    assert_eq!(c.status, osmt_core::CheckStatus::Warning, "{c:?}");
    assert_eq!(
        c.details,
        [
            "Track 1 \"Kick\": the console's channel 1 is \"Kick In\"",
            "Track 4 \"Lead Vox\": the console's channel 4 is \"Vox\"",
        ]
    );
    let allowed: HashSet<String> = X32Query::all().into_iter().map(|q| q.address()).collect();
    assert_only_osc_queries(&sim, &allowed);

    let silent = OscSim::silent();
    show.console = Some(ConsoleSettings::new(
        ConsoleKind::X32,
        &silent.addr.to_string(),
    ));
    let c = osmt_console::preflight_console(&show, TIMEOUT, &none).unwrap();
    assert_eq!(c.status, osmt_core::CheckStatus::Warning);
    assert!(c.reason.contains("did not answer"), "{}", c.reason);
}

#[test]
fn wing_names_and_colors() {
    let sim = OscSim::wing(vec![("Kick", 9), ("Bass DI", 2), ("Gtr", 1)]);
    let r = read(ConsoleKind::Wing, sim.addr).unwrap();
    assert_eq!(r.channels.len(), 40);
    assert_eq!(r.channels[0].name, "Kick");
    assert_eq!(r.channels[0].color, colors::wing_color(9));
    assert_eq!(r.channels[0].color, preset("red"));
    assert_eq!(r.channels[1].color, preset("blue"));
    assert_eq!(
        r.channels[2].color,
        preset("indigo"),
        "1, the default, is gray blue"
    );
    assert_eq!(r.channels[39].channel, 40);

    let allowed: HashSet<String> = WingQuery::all().into_iter().map(|q| q.address()).collect();
    assert_only_osc_queries(&sim, &allowed);
}

/// A Wing `,s` text value.
fn text(v: &str) -> Vec<rosc::OscType> {
    vec![rosc::OscType::String(v.into())]
}

/// A Wing `,sfi` position (color, input number): the text is the number
/// the console shows, the int its 0-based place in the list.
fn pos(v: i32) -> Vec<rosc::OscType> {
    vec![
        rosc::OscType::String(v.to_string()),
        rosc::OscType::Float(0.0),
        rosc::OscType::Int(v - 1),
    ]
}

/// A Wing `,sfi` value.
fn int(v: i32) -> Vec<rosc::OscType> {
    vec![
        rosc::OscType::String(v.to_string()),
        rosc::OscType::Float(0.0),
        rosc::OscType::Int(v),
    ]
}

#[test]
fn wing_linked_strips_take_their_source_name_and_color() {
    // As in a real Wing snapshot (firmware 3.1): strips 1 and 2 link to
    // AES50 A 1 and A 2 and keep stale names of their own; strip 2 uses its
    // alt input; strip 3 is not linked; strip 4 links to an input that is
    // off.
    let sim = OscSim::wing(vec![("CRD 1", 1), ("CRD 2", 1), ("Own", 6), ("", 1)]);
    sim.with_state(|s| {
        let mut set = |a: &str, v| {
            s.mix.insert(a.to_owned(), v);
        };
        for n in 1..=40 {
            set(&format!("/ch/{n}/clink"), int(i32::from(n != 3)));
            set(&format!("/ch/{n}/in/set/altsrc"), int(0));
            set(&format!("/ch/{n}/in/conn/grp"), text("OFF"));
            set(&format!("/ch/{n}/in/conn/in"), pos(1));
        }
        set("/ch/1/in/conn/grp", text("A"));
        set("/ch/2/in/set/altsrc", int(1));
        set("/ch/2/in/conn/altgrp", text("CRD"));
        set("/ch/2/in/conn/altin", pos(2));
        set("/io/in/A/1/name", text("HH1 Black"));
        set("/io/in/A/1/col", pos(8));
        set("/io/in/CRD/2/name", text("WMic 2"));
        set("/io/in/CRD/2/col", pos(2));
    });
    let r = read(ConsoleKind::Wing, sim.addr).unwrap();
    let c = &r.channels;
    assert_eq!(c[0].name, "HH1 Black");
    assert_eq!(c[0].color, colors::wing_color(8));
    assert_eq!(c[1].name, "WMic 2", "the alt input is the active one");
    assert_eq!(c[1].color, colors::wing_color(2));
    assert_eq!(c[2].name, "Own", "not linked: the strip's own name");
    assert_eq!(c[2].color, colors::wing_color(6));
    assert_eq!(c[3].name, "", "linked to nothing: the strip's own name");

    let allowed: HashSet<String> = WingQuery::all().into_iter().map(|q| q.address()).collect();
    assert_only_osc_queries(&sim, &allowed);
}

#[test]
fn wing_raw_replies_as_sent() {
    let sim = OscSim::wing(vec![("Kick", 11)]);
    let console = ConsoleSettings::new(ConsoleKind::Wing, &sim.addr.to_string());
    let q = [
        WingQuery::ChannelName(1),
        WingQuery::ChannelColor(1),
        WingQuery::UsbOutGroup(1),
    ];
    let r = read_wing_raw(&console, &q, TIMEOUT, &mut |_, _| true).unwrap();
    assert_eq!(r[0], ("/ch/1/name".into(), Some(",s \"Kick\"".into())));
    let col = r[1].1.as_deref().unwrap();
    assert!(
        col.starts_with(",sfi \"11\" ") && col.ends_with(" 10"),
        "{col}"
    );
    assert_eq!(r[2], ("/io/out/USB/1/grp".into(), None));

    let silent = OscSim::silent();
    let console = ConsoleSettings::new(ConsoleKind::Wing, &silent.addr.to_string());
    assert!(read_wing_raw(&console, &q, TIMEOUT, &mut |_, _| true).is_err());
}

fn assert_only_yamaha_queries(sim: &YamahaSim) {
    let allowed: HashSet<String> = YamahaQuery::all().into_iter().map(|q| q.line()).collect();
    let got = sim.received();
    assert!(!got.is_empty());
    for line in got {
        assert!(allowed.contains(&line), "{line:?} is not an allowed query");
        assert!(!line.starts_with("set"), "{line}");
    }
}

#[test]
fn yamaha_tf_reads_40_channels() {
    let names: Vec<(&str, &str)> = (0..48)
        .map(|i| {
            if i == 0 {
                ("Lead Vox", "SkyBlue")
            } else {
                ("ch", "Off")
            }
        })
        .collect();
    let sim = YamahaSim::start(YamahaOptions {
        model: Some("TF5"),
        channels: names,
        notify_noise: true,
        ..Default::default()
    });
    let r = read(ConsoleKind::Yamaha, sim.addr).unwrap();
    assert_eq!(r.model.as_deref(), Some("TF5"));
    assert_eq!(r.channels.len(), 40, "TF limit, though the sim has more");
    assert_eq!(r.channels[0].name, "Lead Vox");
    assert_eq!(r.channels[0].color, preset("cyan"));
    assert_eq!(r.channels[1].color, None, "Off");
    assert_only_yamaha_queries(&sim);
}

#[test]
fn yamaha_unknown_model_stops_at_error() {
    let sim = YamahaSim::start(YamahaOptions {
        model: None,
        channels: vec![("Kick", "Red"), ("Snare", "MAGENTA"), ("Hat", "Green")],
        reply_with_get: false,
        ..Default::default()
    });
    let r = read(ConsoleKind::Yamaha, sim.addr).unwrap();
    assert_eq!(r.model, None);
    let names: Vec<&str> = r.channels.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Kick", "Snare", "Hat"]);
    assert_eq!(r.channels[1].color, preset("pink"));
    assert_only_yamaha_queries(&sim);
}

#[test]
fn yamaha_dm3_and_fader_name_fallback() {
    let chans: Vec<(&str, &str)> = (0..20).map(|_| ("Gtr", "Yellow")).collect();
    let sim = YamahaSim::start(YamahaOptions {
        model: Some("DM3"),
        channels: chans,
        fader_name_only: true,
        ..Default::default()
    });
    let r = read(ConsoleKind::Yamaha, sim.addr).unwrap();
    assert_eq!(r.channels.len(), 16);
    assert!(r.channels.iter().all(|c| c.name == "Gtr"));
    let got = sim.received();
    let label_tries = got.iter().filter(|l| l.contains("Label/Name")).count();
    assert_eq!(label_tries, 1, "Label/Name tried once, then Fader/Name");
    assert_only_yamaha_queries(&sim);
}

#[test]
fn silent_consoles_time_out() {
    let sim = OscSim::silent();
    let t = Instant::now();
    let e = read_channels(
        ConsoleKind::X32,
        &sim.addr.to_string(),
        Duration::from_millis(100),
        &mut |_, _| true,
    );
    assert!(matches!(e, Err(ConsoleError::NoReply(_))), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(2));
    assert!(sim.received().iter().all(|m| m.addr == "/info"));

    let sim = YamahaSim::start(YamahaOptions {
        silent: true,
        ..Default::default()
    });
    let e = read_channels(
        ConsoleKind::Yamaha,
        &sim.addr.to_string(),
        Duration::from_millis(100),
        &mut |_, _| true,
    );
    assert!(matches!(e, Err(ConsoleError::NoReply(_))), "{e:?}");
}

#[test]
fn nothing_listening_is_an_error() {
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let e = read_channels(
        ConsoleKind::Yamaha,
        &format!("127.0.0.1:{port}"),
        Duration::from_millis(200),
        &mut |_, _| true,
    );
    assert!(e.is_err());
    let e = read_channels(
        ConsoleKind::Wing,
        &format!("127.0.0.1:{port}"),
        Duration::from_millis(100),
        &mut |_, _| true,
    );
    assert!(matches!(e, Err(ConsoleError::NoReply(_))), "{e:?}");
}

#[test]
fn progress_can_cancel() {
    let sim = OscSim::wing(Vec::new());
    let mut calls = Vec::new();
    let e = read_channels(
        ConsoleKind::Wing,
        &sim.addr.to_string(),
        TIMEOUT,
        &mut |d, t| {
            calls.push((d, t));
            d < 3
        },
    );
    assert!(matches!(e, Err(ConsoleError::Cancelled)));
    assert_eq!(calls, [(0, 40), (1, 40), (2, 40), (3, 40)]);
    // Name and color for channels 1–3 only, and strip 1's channel link
    // twice (no answer: older firmware, not asked again).
    assert_eq!(sim.received().len(), 8);
}

fn read_ah(
    kind: ConsoleKind,
    addr: std::net::SocketAddr,
    midi_channel: Option<u8>,
) -> Result<ConsoleRead, ConsoleError> {
    let console = ConsoleSettings {
        midi_channel,
        ..ConsoleSettings::new(kind, &addr.to_string())
    };
    read_console(&console, TIMEOUT, &mut |_, _| true)
}

/// Every byte the client sent was part of a Get Channel Name or Get
/// Channel Colour on `midi_channel`; returns the queries.
fn assert_only_ah_queries(sim: &AhSim, midi_channel: u8) -> Vec<AhQuery> {
    let got = ah_messages(&sim.received());
    assert!(!got.is_empty());
    got.iter()
        .map(|m| match AhQuery::parse(m) {
            Some((c, q)) if c == midi_channel => q,
            _ => panic!("{m:02X?} is not an allowed query on MIDI channel {midi_channel}"),
        })
        .collect()
}

#[test]
fn dlive_names_and_colours() {
    let sim = AhSim::start(AhOptions {
        channels: vec![
            ("Kick In ", 1),
            ("Snare", 4),
            ("", 0),
            ("Vox", 6),
            ("Keys", 7),
        ],
        noise: true,
        ..Default::default()
    });
    let r = read_ah(ConsoleKind::DLive, sim.addr, None).unwrap();
    assert_eq!(r.model, None, "the protocol does not report a model");
    assert_eq!(r.channels.len(), 128);
    let c = &r.channels;
    assert_eq!((c[0].channel, c[0].name.as_str()), (1, "Kick In"));
    assert_eq!(c[0].color, preset("red"));
    assert_eq!(c[1].color, preset("blue"));
    assert_eq!((c[2].name.as_str(), c[2].color.as_ref()), ("", None));
    assert_eq!(c[3].color, preset("cyan"), "light blue");
    assert_eq!(c[4].color, preset("light gray"), "white");
    assert_eq!(c[127].channel, 128);
    let qs = assert_only_ah_queries(&sim, 1);
    assert_eq!(qs.len(), 256, "one name and one colour query per input");
    assert_eq!(qs[0], AhQuery::ChannelName(1));
    assert_eq!(qs[255], AhQuery::ChannelColour(128));
}

#[test]
fn avantis_uses_its_midi_channel() {
    let sim = AhSim::start(AhOptions {
        midi_channel: 12,
        channels: vec![("Gtr", 3)],
        ..Default::default()
    });
    // Avantis defaults to MIDI channel 12.
    let r = read_ah(ConsoleKind::Avantis, sim.addr, None).unwrap();
    assert_eq!(r.channels.len(), 64);
    assert_eq!(r.channels[0].name, "Gtr");
    assert_eq!(r.channels[0].color, preset("yellow"));
    assert_only_ah_queries(&sim, 12);

    // On the wrong channel the console stays quiet: the error says which
    // channel was used.
    let e = read_ah(ConsoleKind::Avantis, sim.addr, Some(3)).unwrap_err();
    assert!(matches!(e, ConsoleError::NoReply(_)), "{e:?}");
    assert!(e.to_string().contains("MIDI channel 3"), "{e}");
}

#[test]
fn ah_console_without_colour_answers_is_asked_once() {
    let sim = AhSim::start(AhOptions {
        channels: vec![("A", 1), ("B", 2)],
        colours: false,
        ..Default::default()
    });
    let r = read_ah(ConsoleKind::Avantis, sim.addr, Some(1)).unwrap();
    assert_eq!(r.channels.len(), 64);
    assert_eq!(r.channels[1].name, "B");
    assert!(r.channels.iter().all(|c| c.color.is_none()));
    let qs = assert_only_ah_queries(&sim, 1);
    let colours = qs
        .iter()
        .filter(|q| matches!(q, AhQuery::ChannelColour(_)))
        .count();
    assert_eq!(colours, 1);
}

#[test]
fn silent_ah_console_times_out() {
    let sim = AhSim::start(AhOptions {
        silent: true,
        ..Default::default()
    });
    let console = ConsoleSettings::new(ConsoleKind::DLive, &sim.addr.to_string());
    let t = Instant::now();
    let e = read_console(&console, Duration::from_millis(100), &mut |_, _| true);
    assert!(matches!(e, Err(ConsoleError::NoReply(_))), "{e:?}");
    assert!(t.elapsed() < Duration::from_secs(2));
    assert_eq!(assert_only_ah_queries(&sim, 1), [AhQuery::ChannelName(1)]);
}
