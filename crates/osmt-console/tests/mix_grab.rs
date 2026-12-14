// SPDX-License-Identifier: GPL-3.0-or-later

//! Mix grab (FR-41): simulated X32, Wing and Yamaha consoles on loopback
//! return fader, mute and pan values that convert correctly; the clients
//! send only queries from their fixed lists, once per channel; channels
//! that do not answer are listed; the preview maps console channels to
//! tracks like the name import and never touches send levels.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use common::{OscSim, YamahaOptions, YamahaSim};
use osmt_console::{
    read_console_mix, ChannelMix, ConsoleError, ConsoleFader, ConsoleKind, ConsoleMixRead,
    ConsoleSettings, Mapping, MixPlan, WingQuery, X32Query, YamahaQuery,
};
use osmt_core::{ShowConfig, TrackMix, TrackMode, MAX_MIX_DB, MIX_OFF_DB};
use rosc::OscType;

const TIMEOUT: Duration = Duration::from_millis(200);

fn grab(kind: ConsoleKind, addr: std::net::SocketAddr) -> Result<ConsoleMixRead, ConsoleError> {
    read_console_mix(
        &ConsoleSettings::new(kind, &addr.to_string()),
        TIMEOUT,
        &mut |_, _| true,
    )
}

fn fader(level_db: f64, pan: f64, mute: bool) -> Option<ConsoleFader> {
    Some(ConsoleFader {
        level_db,
        pan,
        mute,
    })
}

/// Every message was an allowed query (no arguments), and each address
/// was sent once.
fn assert_osc_queries_once(sim: &OscSim, allowed: &HashSet<String>) {
    let got = sim.received();
    assert!(!got.is_empty());
    let mut seen = HashSet::new();
    for m in got {
        assert!(m.args.is_empty(), "{} sent with arguments", m.addr);
        assert!(allowed.contains(&m.addr), "{} is not allowed", m.addr);
        assert!(seen.insert(m.addr.clone()), "{} sent twice", m.addr);
    }
}

#[test]
fn x32_values_on_its_fader_law() {
    let sim = OscSim::x32("X32", vec![]);
    sim.with_state(|s| {
        let mut set = |n: u32, f: f32, on: i32, pan: f32| {
            s.mix
                .insert(X32Query::Fader(n).address(), vec![OscType::Float(f)]);
            s.mix
                .insert(X32Query::On(n).address(), vec![OscType::Int(on)]);
            s.mix
                .insert(X32Query::Pan(n).address(), vec![OscType::Float(pan)]);
        };
        for n in 1..=32 {
            set(n, 0.75, 1, 0.5);
        }
        set(2, 0.0, 0, 0.0);
        set(3, 1.0, 1, 1.0);
        set(4, 0.5, 1, 0.25);
        set(6, 0.0001, 1, 0.5);
        s.mix.remove(&X32Query::Fader(5).address());
        s.mix.remove(&X32Query::Pan(7).address());
    });
    let r = grab(ConsoleKind::X32, sim.addr).unwrap();
    assert_eq!(r.model.as_deref(), Some("X32"));
    assert_eq!(r.channels.len(), 32);
    let c = &r.channels;
    assert_eq!(c[0].mix, fader(0.0, 0.0, false), "0.75 is 0 dB");
    assert_eq!(c[1].mix, fader(MIX_OFF_DB, -1.0, true), "off, muted, 100 L");
    assert_eq!(c[2].mix, fader(MAX_MIX_DB, 1.0, false), "+10 dB, 100 R");
    assert_eq!(c[3].mix, fader(-10.0, -0.5, false));
    assert_eq!(c[4].mix, None, "no fader answer");
    assert_eq!(
        c[5].mix,
        fader(MIX_OFF_DB, 0.0, false),
        "just above 0 is off"
    );
    assert_eq!(c[6].mix, None, "no pan answer");
    assert_eq!(c[31].channel, 32);

    let allowed: HashSet<String> = X32Query::all().into_iter().map(|q| q.address()).collect();
    assert_osc_queries_once(&sim, &allowed);
    let got: Vec<String> = sim.received().into_iter().map(|m| m.addr).collect();
    assert!(!got.iter().any(|a| a.contains("/config/")), "no names read");
    // Channel 5 stops after the fader query.
    assert!(!got.contains(&X32Query::On(5).address()));
}

fn wing_float(text: &str, raw: f32, value: f32) -> Vec<OscType> {
    vec![
        OscType::String(text.into()),
        OscType::Float(raw),
        OscType::Float(value),
    ]
}

fn wing_int(v: i32) -> Vec<OscType> {
    vec![
        OscType::String(v.to_string()),
        OscType::Float(v as f32),
        OscType::Int(v),
    ]
}

#[test]
fn wing_values() {
    let sim = OscSim::wing(vec![]);
    sim.with_state(|s| {
        let mut set = |n: u32, f: Vec<OscType>, mute: i32, pan: f32| {
            s.mix.insert(WingQuery::Fader(n).address(), f);
            s.mix.insert(WingQuery::Mute(n).address(), wing_int(mute));
            s.mix.insert(
                WingQuery::Pan(n).address(),
                wing_float(&pan.to_string(), 0.5, pan),
            );
        };
        for n in 1..=40 {
            set(n, wing_float("0.0", 0.75, 0.0), 0, 0.0);
        }
        set(1, wing_float("-oo", 0.0, -144.0), 1, -100.0);
        set(2, wing_float("10.0", 1.0, 10.0), 0, 100.0);
        set(3, wing_float("-12.3", 0.5, -12.34), 0, 50.0);
        set(4, vec![OscType::String("-oo".into())], 0, 0.0);
        s.mix.remove(&WingQuery::Mute(9).address());
    });
    let r = grab(ConsoleKind::Wing, sim.addr).unwrap();
    assert_eq!(r.channels.len(), 40);
    let c = &r.channels;
    assert_eq!(c[0].mix, fader(MIX_OFF_DB, -1.0, true), "-oo is off");
    assert_eq!(c[1].mix, fader(MAX_MIX_DB, 1.0, false));
    assert_eq!(c[2].mix, fader(-12.3, 0.5, false));
    assert_eq!(c[3].mix, fader(MIX_OFF_DB, 0.0, false), "text only");
    assert_eq!(c[4].mix, fader(0.0, 0.0, false));
    assert_eq!(c[8].mix, None, "no mute answer");

    let allowed: HashSet<String> = WingQuery::all().into_iter().map(|q| q.address()).collect();
    assert_osc_queries_once(&sim, &allowed);
}

#[test]
fn silent_wing_is_no_reply() {
    let sim = OscSim::silent();
    let e = read_console_mix(
        &ConsoleSettings::new(ConsoleKind::Wing, &sim.addr.to_string()),
        Duration::from_millis(10),
        &mut |_, _| true,
    );
    assert!(matches!(e, Err(ConsoleError::NoReply(_))), "{e:?}");
}

fn assert_only_yamaha_queries(sim: &YamahaSim) {
    let allowed: HashSet<String> = YamahaQuery::all().into_iter().map(|q| q.line()).collect();
    let got = sim.received();
    let mut seen = HashSet::new();
    for line in &got {
        assert!(allowed.contains(line), "{line} is not allowed");
        assert!(seen.insert(line.clone()), "{line} sent twice");
        assert!(!line.contains("Label/"), "no names read: {line}");
    }
}

#[test]
fn yamaha_tf_values() {
    let mut mix = vec![Some((0, 1, 0)); 48];
    mix[0] = Some((-32768, 1, 0));
    mix[1] = Some((0, 0, -63));
    mix[2] = Some((1000, 1, 63));
    mix[3] = None;
    mix[4] = Some((-1050, 1, 21));
    mix[5] = Some((-9500, 1, 0));
    let sim = YamahaSim::start(YamahaOptions {
        model: Some("TF5"),
        channels: vec![("ch", "Off"); 48],
        notify_noise: true,
        mix,
        ..Default::default()
    });
    let r = grab(ConsoleKind::Yamaha, sim.addr).unwrap();
    assert_eq!(r.model.as_deref(), Some("TF5"));
    assert_eq!(r.channels.len(), 40, "TF limit");
    let c = &r.channels;
    assert_eq!(c[0].mix, fader(MIX_OFF_DB, 0.0, false), "-32768 is off");
    assert_eq!(c[1].mix, fader(0.0, -1.0, true));
    assert_eq!(c[2].mix, fader(MAX_MIX_DB, 1.0, false));
    assert_eq!(c[3].mix, None, "no answer");
    assert_eq!(c[4].mix, fader(-10.5, 0.33, false));
    assert_eq!(c[5].mix, fader(MIX_OFF_DB, 0.0, false), "below −90 is off");
    assert_only_yamaha_queries(&sim);
}

#[test]
fn yamaha_unknown_model_stops_at_error() {
    let sim = YamahaSim::start(YamahaOptions {
        model: Some("Mystery"),
        channels: vec![("a", "Off"); 3],
        reply_with_get: false,
        mix: vec![Some((-600, 1, 0)); 3],
        ..Default::default()
    });
    let r = grab(ConsoleKind::Yamaha, sim.addr).unwrap();
    assert_eq!(r.channels.len(), 3);
    assert!(r.channels.iter().all(|c| c.mix == fader(-6.0, 0.0, false)));
    assert_only_yamaha_queries(&sim);
}

#[test]
fn progress_can_cancel() {
    let sim = OscSim::x32("X32", vec![]);
    let e = read_console_mix(
        &ConsoleSettings::new(ConsoleKind::X32, &sim.addr.to_string()),
        TIMEOUT,
        &mut |done, _| done < 2,
    );
    assert!(matches!(e, Err(ConsoleError::Cancelled)));
}

fn read_of(values: &[(u32, Option<ConsoleFader>)]) -> ConsoleMixRead {
    ConsoleMixRead {
        model: None,
        channels: values
            .iter()
            .map(|&(channel, mix)| ChannelMix { channel, mix })
            .collect(),
    }
}

#[test]
fn preview_maps_like_the_name_import() {
    let mut show = ShowConfig::new("x", 4).unwrap();
    show.set_channel(3, 17).unwrap(); // track 3 on channel 17
    show.set_mode(4, TrackMode::Play).unwrap(); // track 4: play, channel 4
    show.set_send(&[4], -6.0).unwrap();
    show.set_mix_invert(&[1, 4], true).unwrap();
    show.set_mix_level(&[2], -3.0).unwrap();
    let read = read_of(&[
        (1, fader(-5.0, 0.2, false)),
        (2, fader(-3.0, 0.0, false)), // same as now
        (3, fader(0.0, 0.0, true)),   // no track on channel 3
        (4, fader(-20.0, -1.0, true)),
        (17, None), // track 3 did not answer
    ]);
    let current = |t: &osmt_core::Track| *t.mix;
    let plan = MixPlan::new(&show, &read, Mapping::ByChannel, &current);
    let rows: HashMap<u32, _> = plan.rows.iter().map(|r| (r.channel, r)).collect();
    assert_eq!(rows[&1].track_id, Some(1));
    assert_eq!(
        rows[&1].new,
        Some(TrackMix {
            level_db: -5.0,
            pan: 0.2,
            mute: false,
            invert: true,
        }),
        "polarity kept"
    );
    assert!(!rows[&2].changes(), "unchanged");
    assert_eq!(rows[&3].track_id, None);
    assert!(rows[&4].play);
    assert_eq!(rows[&17].track_id, Some(3));
    assert_eq!(rows[&17].new, None);
    assert_eq!(plan.unanswered().count(), 1);
    assert_eq!(plan.unmatched().count(), 1);
    let changes = plan.changes();
    assert_eq!(
        changes.iter().map(|c| c.0).collect::<Vec<_>>(),
        vec![1, 4],
        "only changed tracks"
    );

    // Applied to the base mix: play track's send level is untouched.
    for (id, m) in &changes {
        show.edit_mix(&[*id], osmt_core::MixEdit::Level(m.level_db))
            .unwrap();
    }
    assert_eq!(show.track(4).unwrap().send_db, -6.0);

    // Track order: the Nth channel read to track N, channels unchanged.
    let plan = MixPlan::new(&show, &read, Mapping::TrackOrder, &current);
    let targets: Vec<_> = plan.rows.iter().map(|r| r.track_id).collect();
    assert_eq!(targets, vec![Some(1), Some(2), Some(3), Some(4), None]);
    assert_eq!(show.track(3).unwrap().channel, 17);
}
