// SPDX-License-Identifier: GPL-3.0-or-later
//! Channel strip settings, their JSON and the factory presets (FR-48).

#![allow(clippy::unwrap_used)]

use osmt_core::strip::{SEqBand, SModule, STRIP_RATIO_INF};
use osmt_core::strip_presets::factory_presets;
use osmt_core::{
    LightStrip, MixEdit, MixSnapshot, SChannelStrip, ShowConfig, Strip, StripKind, TrackMix,
};
use serde_json::{json, Value};

const KINDS: [StripKind; 2] = [StripKind::Light, StripKind::SChannel];

fn light(edit: impl FnOnce(&mut LightStrip)) -> Strip {
    let mut s = LightStrip::default();
    edit(&mut s);
    Strip::Light(Box::new(s))
}

fn value(show: &ShowConfig) -> Value {
    serde_json::from_str(&show.to_json().unwrap()).unwrap()
}

/// A one-track show whose track has `mix` in its file.
fn load(mix: Value) -> ShowConfig {
    let mut v = value(&ShowConfig::new("T", 1).unwrap());
    v["tracks"][0]["mix"] = mix;
    ShowConfig::from_json(&v.to_string()).unwrap()
}

fn strip_of(show: &ShowConfig) -> Option<&Strip> {
    show.tracks()[0].mix.strip.as_ref()
}

#[test]
fn the_spec_example_loads_and_is_written_back_the_same() {
    let mix = json!({ "level_db": -3.0, "strip": {
        "type": "light",
        "hpf_hz": 100.0,
        "lmf": { "gain_db": -3.0, "freq_hz": 400.0, "q": 1.5 },
        "comp": { "threshold_db": -18.0, "ratio": 4.5 }
    } });
    // Whole numbers may come without a decimal point, as in SPEC.
    let show = load(json!({ "level_db": -3, "strip": {
        "type": "light",
        "hpf_hz": 100,
        "lmf": { "gain_db": -3, "freq_hz": 400, "q": 1.5 },
        "comp": { "threshold_db": -18, "ratio": 4.5 }
    } }));
    let want = light(|s| {
        s.hpf_hz = Some(100.0);
        s.lmf.gain_db = -3.0;
        s.lmf.freq_hz = 400.0;
        s.lmf.q = 1.5;
        s.comp.threshold_db = -18.0;
        s.comp.ratio = 4.5;
    });
    assert_eq!(strip_of(&show), Some(&want));
    assert_eq!(show.tracks()[0].mix.level_db, -3.0);
    assert_eq!(value(&show)["tracks"][0]["mix"], mix);
}

#[test]
fn a_strip_is_omitted_when_there_is_none_and_kept_while_off() {
    let mut show = ShowConfig::new("T", 2).unwrap();
    assert!(value(&show)["tracks"][0].get("mix").is_none());
    for kind in KINDS {
        let mut strip = Strip::new(kind);
        show.set_strip(&[1], Some(strip.clone())).unwrap();
        // At its defaults only the type is written.
        assert_eq!(
            value(&show)["tracks"][0]["mix"],
            json!({ "strip": { "type": kind.id() } })
        );
        strip.set_on(false);
        assert!(!strip.is_on());
        show.set_strip(&[1], Some(strip.clone())).unwrap();
        assert_eq!(
            value(&show)["tracks"][0]["mix"]["strip"],
            json!({ "type": kind.id(), "on": false })
        );
        let back = ShowConfig::from_json(&show.to_json().unwrap()).unwrap();
        assert_eq!(back, show);
        assert!(back.tracks()[1].mix.strip.is_none());
    }
    show.set_strip(&[1], None).unwrap();
    assert!(value(&show)["tracks"][0].get("mix").is_none());
    assert!(show.set_strip(&[1, 9], None).is_err(), "unknown track");
}

#[test]
fn every_factory_preset_is_in_range_and_round_trips() {
    for (kind, count) in [(StripKind::Light, 15), (StripKind::SChannel, 18)] {
        let presets = factory_presets(kind);
        assert_eq!(presets.len(), count);
        for (i, p) in presets.iter().enumerate() {
            assert!(!p.folder.is_empty() && !p.description.is_empty());
            assert!(presets[..i].iter().all(|q| q.name != p.name), "{}", p.name);
            assert_eq!(p.strip.kind(), kind);
            assert!(p.strip.is_on());
            let mut repaired = p.strip.clone();
            repaired.repair();
            assert_eq!(repaired, p.strip, "{} is in range", p.name);
            let mut show = ShowConfig::new("T", 1).unwrap();
            show.set_strip(&[1], Some(p.strip.clone())).unwrap();
            let back = ShowConfig::from_json(&show.to_json().unwrap()).unwrap();
            assert_eq!(strip_of(&back), Some(&p.strip), "{}", p.name);
        }
    }
}

/// Spot checks of the conversion from VST_Craft's parameter values.
#[test]
fn presets_are_converted_to_osmt_units() {
    let find = |kind, name: &str| {
        let p = factory_presets(kind).into_iter().find(|p| p.name == name);
        p.unwrap().strip
    };
    let Strip::Light(room) = find(StripKind::Light, "Room Crush") else {
        panic!("a Light preset");
    };
    assert_eq!(room.comp.threshold_db, -36.0, "−18 dBu is −36 dBFS");
    assert_eq!(room.comp.ratio, STRIP_RATIO_INF);
    let Strip::Light(deess) = find(StripKind::Light, "De-Ess (EQ in Side Chain)") else {
        panic!("a Light preset");
    };
    assert!(deess.eq_to_sidechain);
    let Strip::SChannel(vocal) = find(StripKind::SChannel, "Lead Vocal") else {
        panic!("an S-Channel preset");
    };
    use SModule::{Comp, Ds, Eq, Gate, Pre};
    assert_eq!(vocal.order, [Gate, Pre, Ds, Eq, Comp]);
    assert_eq!(vocal.pre.hp.slope_db, 18);
    assert_eq!(vocal.pre.sat_percent, 20.0);
    assert_eq!(
        find(StripKind::SChannel, "Clean Start"),
        Strip::new(StripKind::SChannel)
    );
}

#[test]
fn out_of_range_values_are_clamped_on_load() {
    let show = load(json!({ "strip": {
        "type": "light", "hpf_hz": 5, "lpf_hz": 90000, "output_db": 99,
        "hf": { "gain_db": -40, "freq_hz": 1 },
        "comp": { "ratio": 0.2, "threshold_db": -100, "release_s": 60 },
        "gate": { "range_db": -5 }
    } }));
    let want = light(|s| {
        s.hpf_hz = Some(16.0);
        s.lpf_hz = Some(22_000.0);
        s.output_db = 24.0;
        s.hf.gain_db = -15.0;
        s.hf.freq_hz = 1500.0;
        s.comp.threshold_db = -38.0;
        s.comp.release_s = 4.0;
    });
    assert_eq!(strip_of(&show), Some(&want));

    let show = load(json!({ "strip": {
        "type": "s_channel", "order": ["eq", "eq", "ds", "gate", "pre"],
        "pre": { "hp": { "slope_db": 13, "resonance": 9 }, "thump_db": 3.5, "sat_percent": 120 },
        "eq": { "low": { "gain_db": 30, "freq_hz": 5, "q": 0 } },
        "comp": { "ratio": 1e9, "attack_ms": 0 },
        "limit_db": 6
    } }));
    let mut want = SChannelStrip::default();
    want.pre.hp.slope_db = 12;
    want.pre.hp.resonance = 4.0;
    want.pre.thump_db = 4.0;
    want.pre.sat_percent = 100.0;
    want.eq.low = SEqBand {
        gain_db: 18.0,
        freq_hz: 20.0,
        q: 0.2,
        ..want.eq.low
    };
    want.comp.ratio = STRIP_RATIO_INF;
    want.comp.attack_ms = 0.4;
    assert_eq!(strip_of(&show), Some(&Strip::SChannel(Box::new(want))));

    let mut odd = light(|s| {
        s.hpf_hz = Some(f64::NAN);
        s.hf.gain_db = f64::INFINITY;
        s.lmf.q = f64::NAN;
    });
    odd.repair();
    assert_eq!(odd, Strip::new(StripKind::Light));
}

#[test]
fn unknown_fields_are_ignored_and_an_unknown_strip_is_left_out() {
    let show = load(json!({ "pan": 0.5, "strip": {
        "type": "light", "sparkle": 11, "hf": { "gain_db": 2, "shimmer": true }
    } }));
    assert_eq!(strip_of(&show), Some(&light(|s| s.hf.gain_db = 2.0)));
    // The show still loads, with the rest of its mix.
    for strip in [
        json!({ "type": "tube" }),
        json!({ "hpf_hz": 100 }),
        json!({ "type": "light", "hf": "loud" }),
        json!({ "type": "s_channel", "order": ["pre"] }),
        json!(null),
        json!(7),
    ] {
        let show = load(json!({ "pan": 0.5, "strip": strip }));
        assert_eq!(strip_of(&show), None, "{strip}");
        assert_eq!(show.tracks()[0].mix.pan, 0.5);
    }
}

/// FR-48: the strip belongs to the base mix; section mixes and a console
/// grab never carry or change it.
#[test]
fn section_mixes_and_grabs_leave_the_strip_alone() {
    let mut show = ShowConfig::new("T", 1).unwrap();
    let strip = light(|s| s.hpf_hz = Some(80.0));
    show.set_strip(&[1], Some(strip.clone())).unwrap();
    let snapshot = MixSnapshot::of_show(&show).edited(&show, &[1], MixEdit::Level(-6.0));
    assert_eq!(
        serde_json::to_value(&snapshot).unwrap(),
        json!([{ "track_id": 1, "level_db": -6.0 }])
    );
    let grabbed = TrackMix {
        level_db: -12.0,
        ..TrackMix::default()
    };
    show.edit_mix(&[1], MixEdit::Set(grabbed)).unwrap();
    assert_eq!(show.tracks()[0].mix.level_db, -12.0);
    assert_eq!(strip_of(&show), Some(&strip));
}
