// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel per track (v0.7.1, v0.9): a simulated Wing or X32 on
//! loopback gives its recorder output and strip routing, the reader sends only allowed read
//! queries, and the name import and mix grab follow each track's console
//! channel.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use common::OscSim;
use osmt_console::{
    read_console_routing, read_wing_routing, read_x32_routing, ChannelMix, ConsoleChannel,
    ConsoleError, ConsoleFader, ConsoleKind, ConsoleMixRead, ConsoleRoute, ConsoleRouting,
    ConsoleSettings, ImportOptions, ImportPlan, Mapping, MixPlan, UsbStrip, WingQuery, X32Query,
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

/// An X32 (firmware `fw`) with these routing values by query; anything
/// not set is not answered.
fn x32(fw: &str, values: &[(X32Query, i32)]) -> OscSim {
    let sim = OscSim::x32("X32", vec![]);
    sim.with_state(|s| {
        s.mix.insert(
            "/info".into(),
            vec![
                OscType::String("V2.05".into()),
                OscType::String("osc-server".into()),
                OscType::String("X32".into()),
                OscType::String(fw.into()),
            ],
        );
        for (q, v) in values {
            s.mix.insert(q.address(), vec![OscType::Int(*v)]);
        }
    });
    sim
}

/// The X32's default routing (In 1–32 from Local 1–32, strip N on In N),
/// card outputs from `card` blocks, plus `extra`.
fn x32_values(card: [i32; 4], extra: &[(X32Query, i32)]) -> Vec<(X32Query, i32)> {
    let mut v = vec![(X32Query::RoutingSwitch, 0)];
    for b in 0..4u32 {
        v.push((X32Query::InputBlock(b), b as i32));
        v.push((X32Query::PlayBlock(b), 16 + b as i32));
        v.push((X32Query::CardBlock(b), card[b as usize]));
    }
    for n in 1..=32u32 {
        v.push((X32Query::ChannelSource(n), n as i32));
    }
    v.extend_from_slice(extra);
    v
}

#[test]
fn x32_routing_finds_each_card_outputs_strip() {
    // Card 1-8: Local 1-8 (strips 1-8). Card 9-16: Out 1-8, Out 1 is strip
    // 20's direct out, Out 2 a bus. Card 17-24: User Out 1-8, User Out 1
    // is AES50-A 1 (on no strip), User Out 2 is Out 3 = strip 4's direct
    // out. Card 25-32: User In 1-8, User In 1 is Local 30 (strip 30).
    let sim = x32(
        "4.06",
        &x32_values(
            [0, 20, 26, 32],
            &[
                (X32Query::OutputSource(1), 26 + 19),
                (X32Query::OutputSource(2), 5),
                (X32Query::OutputSource(3), 26 + 3),
                (X32Query::UserOut(1), 33),
                (X32Query::UserOut(2), 169 + 2),
                (X32Query::UserIn(1), 30),
            ],
        ),
    );
    let c = ConsoleSettings::new(ConsoleKind::X32, &sim.addr.to_string());
    let mut last = (0, 0);
    let r = read_console_routing(&c, TIMEOUT, &mut |d, t| {
        last = (d, t);
        true
    })
    .unwrap();
    assert_eq!(last.0, last.1, "progress ends complete");
    let ConsoleRouting::X32(x) = &r else {
        panic!("not an X32 read");
    };
    assert_eq!(x.firmware.as_deref(), Some("4.06"));
    assert_eq!(r.output_name(), "Card");
    let m = r.matches();
    assert_eq!(m.len(), 32);
    use UsbStrip::*;
    assert_eq!(m[0].strip, Strip(1));
    assert_eq!(m[7].strip, Strip(8));
    assert_eq!(m[8].strip, Strip(20));
    assert_eq!(m[8].source, "Out 1 → Ch 20 direct out");
    assert_eq!(m[9].strip, NoStrip);
    assert_eq!(m[16].strip, NoStrip, "AES50-A 1 is on no strip");
    assert_eq!(m[17].strip, Strip(4));
    assert_eq!(m[17].source, "User Out 2 → Out 3 → Ch 4 direct out");
    assert_eq!(m[18].strip, Unknown, "User Out 3 did not answer");
    assert_eq!(m[24].strip, Strip(30));

    // Only read queries from the X32's fixed list, without arguments.
    let allowed: HashSet<String> = X32Query::all().into_iter().map(|q| q.address()).collect();
    let got = sim.received();
    assert!(!got.is_empty());
    for msg in &got {
        assert!(msg.args.is_empty(), "{} sent with arguments", msg.addr);
        assert!(allowed.contains(&msg.addr), "{} is not allowed", msg.addr);
    }
    let asked: HashSet<&str> = got.iter().map(|m| m.addr.as_str()).collect();
    // Only what the routing leads to: User Out 1-8, User In 1-8, Out 1-8.
    assert!(asked.contains("/config/userrout/out/02"));
    assert!(!asked.contains("/config/userrout/out/09"));
    assert!(asked.contains("/outputs/main/03/src"));
    assert!(!asked.contains("/outputs/main/09/src"));
    assert!(!asked.contains("/outputs/p16/01/src"));
    // Record routing: the PLAY blocks are not asked; no fader or name.
    assert!(!asked.contains("/config/routing/PLAY/1-8"));
    assert!(!got.iter().any(|m| m.addr.contains("/mix/")));
    assert!(!got.iter().any(|m| m.addr.ends_with("/config/name")));
}

#[test]
fn x32_playback_routing_uses_the_play_blocks() {
    // routswitch on playback: In 1–32 come from Card 1–32, so card output
    // 1 (Local 1) is on no strip, and play tracks reach strip N.
    let mut v = x32_values([0, 1, 2, 3], &[]);
    v[0] = (X32Query::RoutingSwitch, 1);
    let sim = x32("4.06", &v);
    let c = ConsoleSettings::new(ConsoleKind::X32, &sim.addr.to_string());
    let r = read_x32_routing(&c, TIMEOUT, &mut |_, _| true).unwrap();
    assert!(r.playback);
    assert_eq!(r.matches()[0].strip, UsbStrip::NoStrip);
    assert_eq!(r.input_matches()[2].strip, UsbStrip::Strip(3));
    let mut show = ShowConfig::new("X32", 2).unwrap();
    let ids: Vec<u32> = show.tracks().iter().map(|t| t.id).collect();
    show.set_mode(ids[1], osmt_core::TrackMode::Play).unwrap();
    let plan = r.plan(&show);
    assert_eq!(plan.rows[0].new, Some(Some(ConsoleRoute::None)));
    assert_eq!(plan.rows[1].new, Some(None), "play track 2 on strip 2");
    let asked: HashSet<String> = sim.received().into_iter().map(|m| m.addr).collect();
    assert!(asked.contains("/config/routing/PLAY/1-8"));
    assert!(!asked.contains("/config/routing/IN/1-8"));
}

#[test]
fn x32_routing_needs_firmware_4_and_an_answer() {
    let sim = x32("3.11", &x32_values([0, 1, 2, 3], &[]));
    let c = ConsoleSettings::new(ConsoleKind::X32, &sim.addr.to_string());
    let e = read_x32_routing(&c, TIMEOUT, &mut |_, _| true);
    match e {
        Err(ConsoleError::NotSupported(m)) => assert!(m.contains("4.0"), "{m}"),
        other => panic!("{other:?}"),
    }
    let only_info: Vec<String> = sim.received().into_iter().map(|m| m.addr).collect();
    assert_eq!(
        only_info,
        vec!["/info".to_owned()],
        "nothing read past /info"
    );
    let wing = ConsoleSettings::new(ConsoleKind::Wing, "127.0.0.1");
    let e = read_x32_routing(&wing, TIMEOUT, &mut |_, _| true);
    assert!(matches!(e, Err(ConsoleError::NotSupported(_))));
    let sim = OscSim::silent();
    let c = ConsoleSettings::new(ConsoleKind::X32, &sim.addr.to_string());
    let e = read_x32_routing(&c, Duration::from_millis(10), &mut |_, _| true);
    assert!(matches!(e, Err(ConsoleError::NoReply(_))), "{e:?}");
    let sim = x32("4.06", &x32_values([0, 1, 2, 3], &[]));
    let c = ConsoleSettings::new(ConsoleKind::X32, &sim.addr.to_string());
    let e = read_x32_routing(&c, TIMEOUT, &mut |_, _| false);
    assert!(matches!(e, Err(ConsoleError::Cancelled)));
}
