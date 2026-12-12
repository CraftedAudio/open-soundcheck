// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel per track (v0.7.1): a simulated Wing on loopback gives
//! its USB output and strip routing, the reader sends only allowed read
//! queries, and the name import and mix grab follow each track's console
//! channel.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use common::OscSim;
use osmt_console::{
    read_wing_routing, ChannelMix, ConsoleChannel, ConsoleError, ConsoleFader, ConsoleKind,
    ConsoleMixRead, ConsoleRoute, ConsoleSettings, ImportOptions, ImportPlan, Mapping, MixPlan,
    UsbStrip, WingQuery,
};
use osmt_core::{ShowConfig, TrackMix};
use rosc::OscType;

const TIMEOUT: Duration = Duration::from_millis(100);

fn text(s: &str) -> Vec<OscType> {
    vec![OscType::String(s.into())]
}

/// A Wing `,sfi` position (input number): the text is the number the
/// console shows, the int its 0-based place in the list.
fn pos(v: i32) -> Vec<OscType> {
    vec![
        OscType::String(v.to_string()),
        OscType::Float(v as f32),
        OscType::Int(v - 1),
    ]
}

fn int(v: i32) -> Vec<OscType> {
    vec![
        OscType::String(v.to_string()),
        OscType::Float(v as f32),
        OscType::Int(v),
    ]
}

/// A Wing whose USB outputs 1…48 carry `usb` (missing ones: off) and whose
/// strips 1…40 take `strips` (group, index, stereo; missing ones: off).
fn wing(usb: &[(&str, i32)], strips: &[(&str, i32, bool)], user: &[(u32, &str, i32)]) -> OscSim {
    let sim = OscSim::wing(vec![]);
    sim.with_state(|s| {
        let mut set = |q: WingQuery, v: Vec<OscType>| {
            s.mix.insert(q.address(), v);
        };
        for n in 1..=48u32 {
            let (g, i) = usb.get(n as usize - 1).copied().unwrap_or(("OFF", 1));
            set(WingQuery::UsbOutGroup(n), text(g));
            set(WingQuery::UsbOutIndex(n), pos(i));
        }
        for n in 1..=40u32 {
            let (g, i, st) = strips
                .get(n as usize - 1)
                .copied()
                .unwrap_or(("OFF", 1, false));
            set(WingQuery::InputGroup(n), text(g));
            set(WingQuery::InputIndex(n), pos(i));
            set(WingQuery::AltGroup(n), text("OFF"));
            set(WingQuery::AltIndex(n), pos(1));
            set(WingQuery::AltSwitch(n), int(0));
            set(WingQuery::InputMode(n), text(if st { "ST" } else { "M" }));
        }
        for &(k, g, i) in user {
            set(WingQuery::UserGroup(k), text(g));
            set(WingQuery::UserIndex(k), pos(i));
        }
    });
    sim
}

fn console(sim: &OscSim) -> ConsoleSettings {
    ConsoleSettings::new(ConsoleKind::Wing, &sim.addr.to_string())
}

#[test]
fn wing_routing_finds_each_usb_outputs_strip() {
    // USB 1-2: a stereo pair on strip 5; USB 3: LCL 1 on strip 1; USB 4:
    // an AES50 input on no strip; USB 5: a User Signal tapping strip 9;
    // USB 6: A 7, used by strips 2 and 3.
    let sim = wing(
        &[
            ("LCL", 3),
            ("LCL", 4),
            ("LCL", 1),
            ("A", 20),
            ("USR", 1),
            ("A", 7),
        ],
        &[
            ("LCL", 1, false),
            ("A", 7, false),
            ("A", 7, false),
            ("OFF", 1, false),
            ("LCL", 3, true),
        ],
        &[(1, "CH", 9)],
    );
    let mut last = (0, 0);
    let r = read_wing_routing(&console(&sim), TIMEOUT, &mut |d, t| {
        last = (d, t);
        true
    })
    .unwrap();
    assert_eq!(last.0, last.1, "progress ends complete");
    let m = r.matches();
    assert_eq!(m.len(), 48);
    let strips: Vec<&UsbStrip> = m.iter().take(7).map(|m| &m.strip).collect();
    assert_eq!(
        strips,
        vec![
            &UsbStrip::Strip(5),
            &UsbStrip::Strip(5),
            &UsbStrip::Strip(1),
            &UsbStrip::NoStrip,
            &UsbStrip::Strip(9),
            &UsbStrip::Ambiguous(vec![2, 3]),
            &UsbStrip::NoStrip,
        ]
    );
    assert_eq!(m[0].source, "LCL 3");
    assert_eq!(m[4].source, "USR 1 → CH 9");

    // Only read queries from the Wing's fixed list, without arguments.
    let allowed: HashSet<String> = WingQuery::all().into_iter().map(|q| q.address()).collect();
    let got = sim.received();
    assert!(!got.is_empty());
    for msg in &got {
        assert!(msg.args.is_empty(), "{} sent with arguments", msg.addr);
        assert!(allowed.contains(&msg.addr), "{} is not allowed", msg.addr);
    }
    // Only the User Signal that is used was asked for.
    let asked: HashSet<&str> = got.iter().map(|m| m.addr.as_str()).collect();
    assert!(asked.contains("/io/in/USR/1/user/grp"));
    assert!(!asked.contains("/io/in/USR/2/user/grp"));
    // No fader, name or mute query: the routing read reads routing only.
    assert!(!got.iter().any(|m| m.addr.ends_with("/fdr")));
}

#[test]
fn wing_routing_plan_applies_to_the_show() {
    let sim = wing(
        &[("LCL", 3), ("LCL", 4), ("A", 20), ("A", 7)],
        &[
            ("OFF", 1, false),
            ("A", 7, false),
            ("A", 7, false),
            ("OFF", 1, false),
            ("LCL", 3, true),
        ],
        &[],
    );
    let r = read_wing_routing(&console(&sim), TIMEOUT, &mut |_, _| true).unwrap();
    let mut show = ShowConfig::new("Wing", 4).unwrap();
    let ids: Vec<u32> = show.tracks().iter().map(|t| t.id).collect();
    let plan = r.plan(&show);
    assert_eq!(plan.change_count(), 3, "track 4 is ambiguous");
    let mut picks = BTreeMap::new();
    picks.insert(ids[3], ConsoleRoute::Channel(3));
    assert_eq!(plan.apply(&mut show, &picks).unwrap(), 4);
    let routes: Vec<Option<u32>> = show.tracks().iter().map(|t| t.console_channel()).collect();
    assert_eq!(routes, vec![Some(5), Some(5), None, Some(3)]);
}

#[test]
fn routing_needs_a_wing_and_an_answer() {
    let x32 = ConsoleSettings::new(ConsoleKind::X32, "127.0.0.1");
    let e = read_wing_routing(&x32, TIMEOUT, &mut |_, _| true);
    assert!(matches!(e, Err(ConsoleError::NotSupported(_))));
    let sim = OscSim::silent();
    let e = read_wing_routing(&console(&sim), Duration::from_millis(10), &mut |_, _| true);
    assert!(matches!(e, Err(ConsoleError::NoReply(_))), "{e:?}");
    let sim = wing(&[], &[], &[]);
    let e = read_wing_routing(&console(&sim), TIMEOUT, &mut |_, _| false);
    assert!(matches!(e, Err(ConsoleError::Cancelled)));
}

/// Tracks 1–4: track 1 on strip 5, tracks 2 and 3 both on strip 7 (a
/// stereo strip), track 4 on no strip.
fn routed_show() -> (ShowConfig, Vec<u32>) {
    let mut show = ShowConfig::new("Routed", 4).unwrap();
    let ids: Vec<u32> = show.tracks().iter().map(|t| t.id).collect();
    show.set_console_route(ids[0], Some(ConsoleRoute::Channel(5)))
        .unwrap();
    show.set_console_route(ids[1], Some(ConsoleRoute::Channel(7)))
        .unwrap();
    show.set_console_route(ids[2], Some(ConsoleRoute::Channel(7)))
        .unwrap();
    show.set_console_route(ids[3], Some(ConsoleRoute::None))
        .unwrap();
    (show, ids)
}

#[test]
fn mix_grab_follows_console_channels() {
    let (show, ids) = routed_show();
    let fader = |db: f64, pan: f64| ConsoleFader::new(db, pan, false);
    let read = ConsoleMixRead {
        model: None,
        channels: (1..=8)
            .map(|n| ChannelMix {
                channel: n,
                mix: fader(-f64::from(n), 0.5),
            })
            .collect(),
    };
    let own_pan = |t: &osmt_core::Track| TrackMix {
        pan: if t.id == ids[1] { -1.0 } else { 0.0 },
        ..TrackMix::default()
    };
    let plan = MixPlan::new(&show, &read, Mapping::ByChannel, &own_pan);
    let changes: BTreeMap<u32, TrackMix> = plan.changes().into_iter().collect();
    assert_eq!(changes.len(), 3, "track 4 is on no strip");
    assert_eq!(changes[&ids[0]].level_db, -5.0);
    assert_eq!(changes[&ids[0]].pan, 0.5, "one track: the strip's pan");
    assert_eq!(changes[&ids[1]].level_db, -7.0);
    assert_eq!(changes[&ids[1]].pan, -1.0, "shared strip: own pan kept");
    assert_eq!(changes[&ids[2]].level_db, -7.0);
    assert_eq!(changes[&ids[2]].pan, 0.0);
    assert!(!changes.contains_key(&ids[3]));
    let rows7: Vec<_> = plan.rows.iter().filter(|r| r.channel == 7).collect();
    assert_eq!(rows7.len(), 2);
    assert!(rows7.iter().all(|r| r.pan_kept));
    // Strips 1–4, 6 and 8 have no track.
    assert_eq!(plan.unmatched().count(), 6);
}

#[test]
fn name_import_follows_console_channels() {
    let (show, _) = routed_show();
    let channels: Vec<ConsoleChannel> = (1..=8)
        .map(|n| ConsoleChannel {
            channel: n,
            name: format!("Strip {n}"),
            color: None,
        })
        .collect();
    let plan = ImportPlan::new(&show, &channels, ImportOptions::default());
    let mut after = show.clone();
    plan.apply(&mut after).unwrap();
    let names: Vec<&str> = after.tracks().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["Strip 5", "Strip 7", "Strip 7", "Track-04"]);
    // Channel numbers never change.
    let ch: Vec<u32> = after.tracks().iter().map(|t| t.channel).collect();
    assert_eq!(ch, vec![1, 2, 3, 4]);
}
