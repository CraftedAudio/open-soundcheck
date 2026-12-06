// SPDX-License-Identifier: GPL-3.0-or-later

//! Scene-recall watching against simulated consoles (FR-28, Milestone 16):
//! recalls are reported with their names, repeats once, a console that
//! drops off is reported and reconnects, and only allowed queries and
//! subscription renewals are sent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashSet;
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use common::{ah_messages, AhOptions, AhSim, OscSim, YamahaOptions, YamahaSim};
use osmt_console::{
    AhQuery, ConsoleKind, ConsoleSettings, SceneWatch, WatchEvent, WatchTiming, WingQuery,
    X32Query, YamahaQuery,
};

const FAST: WatchTiming = WatchTiming {
    heartbeat: Duration::from_millis(50),
    lost_after: Duration::from_millis(400),
    retry: Duration::from_millis(150),
    renew: Duration::from_millis(200),
    name_wait: Duration::from_millis(300),
    repeat: Duration::from_secs(1),
};

fn watch(kind: ConsoleKind, addr: &str) -> (SceneWatch, Receiver<WatchEvent>) {
    let (tx, rx) = channel();
    let w = SceneWatch::start(kind, addr, FAST, move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    (w, rx)
}

/// The next event, within 3 s.
fn next(rx: &Receiver<WatchEvent>) -> WatchEvent {
    rx.recv_timeout(Duration::from_secs(3))
        .expect("an event within 3 s")
}

fn recall(scene: &str, name: &str) -> WatchEvent {
    WatchEvent::SceneRecalled {
        scene: scene.into(),
        name: name.into(),
    }
}

fn assert_connected(e: WatchEvent) {
    assert!(matches!(e, WatchEvent::Connected { .. }), "{e:?}");
}

fn assert_lost(e: WatchEvent) {
    assert!(matches!(e, WatchEvent::Lost { .. }), "{e:?}");
}

#[test]
fn x32_scene_recalls() {
    let sim = OscSim::x32("X32", Vec::new());
    sim.with_state(|s| {
        s.scenes.insert(5, "Verse".into());
    });
    let (w, rx) = watch(ConsoleKind::X32, &sim.addr.to_string());
    assert_eq!(
        next(&rx),
        WatchEvent::Connected {
            model: Some("X32".into())
        }
    );
    sim.x32_recall(5);
    assert_eq!(next(&rx), recall("5", "Verse"));
    sim.x32_recall(5); // reported twice by the console: counts once
    sim.x32_recall(6); // no name
    assert_eq!(next(&rx), recall("6", ""));

    std::thread::sleep(Duration::from_millis(500));
    w.stop();
    let got = sim.received();
    let renewals = got.iter().filter(|m| m.addr == "/xremote").count();
    assert!(renewals >= 2, "/xremote renewed ({renewals})");
    let allowed: HashSet<String> = X32Query::all().into_iter().map(|q| q.address()).collect();
    for m in got {
        assert!(m.args.is_empty(), "{} sent with arguments", m.addr);
        assert!(allowed.contains(&m.addr), "{} is not allowed", m.addr);
    }
}

#[test]
fn wing_scene_recalls() {
    let sim = OscSim::wing(Vec::new());
    sim.with_state(|s| {
        s.active = 3; // loaded before connecting: not a recall
        s.scenes.insert(7, "Chorus".into());
    });
    let (w, rx) = watch(ConsoleKind::Wing, &sim.addr.to_string());
    assert_connected(next(&rx));
    sim.wing_recall(7);
    assert_eq!(next(&rx), recall("7", "Chorus"));
    // A change the notification missed is found by the heartbeat poll.
    sim.with_state(|s| s.active = 9);
    assert_eq!(next(&rx), recall("9", ""));
    sim.wing_recall(0); // no scene loaded: nothing
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());

    w.stop();
    let got = sim.received();
    assert!(
        got.iter().filter(|m| m.addr == "/*s").count() >= 2,
        "/*s renewed"
    );
    let allowed: HashSet<String> = WingQuery::all().into_iter().map(|q| q.address()).collect();
    for m in got {
        assert!(m.args.is_empty(), "{} sent with arguments", m.addr);
        assert!(allowed.contains(&m.addr), "{} is not allowed", m.addr);
    }
}

#[test]
fn yamaha_scene_recalls() {
    let sim = YamahaSim::start(YamahaOptions {
        scenes: vec![("12", "Bridge")],
        ..Default::default()
    });
    let (w, rx) = watch(ConsoleKind::Yamaha, &sim.addr.to_string());
    assert_eq!(
        next(&rx),
        WatchEvent::Connected {
            model: Some("TF5".into())
        }
    );
    sim.send_line("NOTIFY set MIXER:Current/InCh/Fader/Level 0 0 -1000");
    sim.send_line("NOTIFY sscurrent_ex MIXER:Lib/Scene 12");
    assert_eq!(next(&rx), recall("12", "Bridge"));
    sim.send_line("NOTIFY sscurrentt_ex scene_a 1.00");
    assert_eq!(next(&rx), recall("1.00", ""), "unknown scene: no name");

    std::thread::sleep(Duration::from_millis(200));
    w.stop();
    let got = sim.received();
    assert!(got.iter().any(|l| l == "devstatus runmode"), "heartbeat");
    assert!(got.iter().any(|l| l == "ssinfo_ex MIXER:Lib/Scene 12"));
    assert!(got.iter().any(|l| l == "ssinfot_ex scene_a 1.00"));
    for line in got {
        assert_eq!(
            YamahaQuery::parse(&line).map(|q| q.line()),
            Some(line.clone()),
            "{line:?} is not an allowed query"
        );
    }
}

#[test]
fn osc_console_drops_off_and_comes_back() {
    let sim = OscSim::x32("X32", Vec::new());
    let (w, rx) = watch(ConsoleKind::X32, &sim.addr.to_string());
    assert_connected(next(&rx));
    let t = Instant::now();
    sim.set_silent(true);
    assert_lost(next(&rx));
    assert!(t.elapsed() < Duration::from_secs(2));
    // Retries are not reported again.
    assert!(rx.recv_timeout(Duration::from_millis(600)).is_err());
    sim.set_silent(false);
    assert_connected(next(&rx));
    sim.with_state(|s| {
        s.scenes.insert(2, "After".into());
    });
    sim.x32_recall(2);
    assert_eq!(next(&rx), recall("2", "After"));
    drop(w);
}

#[test]
fn yamaha_connection_dropped_and_silent() {
    let sim = YamahaSim::start(YamahaOptions::default());
    let (_w, rx) = watch(ConsoleKind::Yamaha, &sim.addr.to_string());
    assert_connected(next(&rx));
    sim.drop_connection();
    assert_lost(next(&rx));
    assert_connected(next(&rx));
    sim.set_silent(true);
    assert_lost(next(&rx));
    sim.set_silent(false);
    assert_connected(next(&rx));
}

#[test]
fn unreachable_console_is_reported_once_and_stops_promptly() {
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    for kind in [ConsoleKind::Yamaha, ConsoleKind::Wing] {
        let (w, rx) = watch(kind, &format!("127.0.0.1:{port}"));
        assert_lost(next(&rx));
        assert!(
            rx.recv_timeout(Duration::from_millis(1200)).is_err(),
            "{kind:?}: one report for several retries"
        );
        let t = Instant::now();
        w.stop();
        assert!(t.elapsed() < Duration::from_millis(500), "{kind:?} stop");
    }
    let (_w, rx) = watch(ConsoleKind::X32, "");
    assert_lost(next(&rx));
}

fn watch_ah(kind: ConsoleKind, addr: &str, midi_channel: u8) -> (SceneWatch, Receiver<WatchEvent>) {
    let (tx, rx) = channel();
    let console = ConsoleSettings {
        midi_channel: Some(midi_channel),
        ..ConsoleSettings::new(kind, addr)
    };
    let w = SceneWatch::watch_console(&console, FAST, move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    (w, rx)
}

#[test]
fn ah_scene_recalls_from_all_four_banks() {
    let sim = AhSim::start(AhOptions {
        midi_channel: 12,
        noise: true,
        ..Default::default()
    });
    let (w, rx) = watch_ah(ConsoleKind::Avantis, &sim.addr.to_string(), 12);
    assert_eq!(next(&rx), WatchEvent::Connected { model: None });
    for scene in [1, 129, 300, 500] {
        sim.recall(scene);
        assert_eq!(next(&rx), recall(&scene.to_string(), ""), "scene {scene}");
    }
    // Running status: a second program change without its status byte.
    sim.send(&[0xBB, 0x00, 0x00, 0xCB, 0x09, 0x0A]);
    assert_eq!(next(&rx), recall("10", ""));
    assert_eq!(next(&rx), recall("11", ""));
    // Another MIDI channel, and other messages on ours, are not recalls.
    sim.send(&[
        0xB0, 0x00, 0x00, 0xC0, 0x01, 0x9B, 0x10, 0x7F, 0xBB, 0x07, 0x40,
    ]);
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());

    std::thread::sleep(Duration::from_millis(200));
    w.stop();
    let msgs = ah_messages(&sim.received());
    assert!(msgs.len() >= 3, "heartbeats: {}", msgs.len());
    for m in msgs {
        assert_eq!(
            AhQuery::parse(&m),
            Some((12, AhQuery::ChannelName(1))),
            "{m:02X?}: the watch sends only the heartbeat query"
        );
    }
}

#[test]
fn ah_console_dropped_silent_and_back() {
    let sim = AhSim::start(AhOptions::default());
    let (_w, rx) = watch_ah(ConsoleKind::DLive, &sim.addr.to_string(), 1);
    assert_connected(next(&rx));
    sim.drop_connection();
    assert_lost(next(&rx));
    assert_connected(next(&rx));
    sim.set_silent(true);
    assert_lost(next(&rx));
    sim.set_silent(false);
    assert_connected(next(&rx));
    sim.recall(7);
    assert_eq!(next(&rx), recall("7", ""));
}

#[test]
fn ah_console_on_another_midi_channel_is_reported() {
    let sim = AhSim::start(AhOptions {
        midi_channel: 2,
        ..Default::default()
    });
    let (_w, rx) = watch_ah(ConsoleKind::DLive, &sim.addr.to_string(), 1);
    match next(&rx) {
        WatchEvent::Lost { reason } => assert!(reason.contains("MIDI channel 1"), "{reason}"),
        e => panic!("{e:?}"),
    }
}
