// SPDX-License-Identifier: GPL-3.0-or-later AND MIT
//! The strips' factory presets (FR-48).
//!
//! osmt's own copy of the factory presets of the C-Strip 4000E and
//! S-Channel plugins in VST_Craft v0.2.0, converted once into osmt's strip
//! settings; later changes there do not change these. Left out: the three
//! mid/side presets (osmt's tracks are mono) and Console Color (the analog
//! stage only, which osmt never switches on).
//!
//! The presets are from VST_Craft, under the MIT license:
//!
//! Copyright (c) 2026 The VST Craft contributors
//!
//! Permission is hereby granted, free of charge, to any
//! person obtaining a copy of this software and associated
//! documentation files (the "Software"), to deal in the
//! Software without restriction, including without
//! limitation the rights to use, copy, modify, merge,
//! publish, distribute, sublicense, and/or sell copies of
//! the Software, and to permit persons to whom the Software
//! is furnished to do so, subject to the following
//! conditions:
//!
//! The above copyright notice and this permission notice
//! shall be included in all copies or substantial portions
//! of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
//! ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
//! TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
//! PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
//! SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
//! CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
//! OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
//! IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
//! DEALINGS IN THE SOFTWARE.

use crate::strip::{
    LightStrip, SBellType, SChannelStrip, SCompType, SDeEssShape, SModule, SSaturation, SShelfType,
    Strip, StripKind, STRIP_RATIO_INF,
};
use SModule::{Comp, Ds, Eq, Gate, Pre};

/// A factory preset of `S`: a strip at its defaults with some settings
/// changed.
struct Entry<S> {
    folder: &'static str,
    name: &'static str,
    description: &'static str,
    apply: fn(&mut S),
}

/// A factory preset, ready to put on a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryPreset {
    /// The group it is listed under, e.g. "Drums".
    pub folder: &'static str,
    /// Its name, unique within the strip type.
    pub name: &'static str,
    /// What it is for, in a few words.
    pub description: &'static str,
    /// The strip it sets.
    pub strip: Strip,
}

/// The factory presets of a strip type, in their listed order.
pub fn factory_presets(kind: StripKind) -> Vec<FactoryPreset> {
    fn build<S: Default>(list: &[Entry<S>], wrap: fn(Box<S>) -> Strip) -> Vec<FactoryPreset> {
        list.iter()
            .map(|e| {
                let mut s = Box::<S>::default();
                (e.apply)(&mut s);
                FactoryPreset {
                    folder: e.folder,
                    name: e.name,
                    description: e.description,
                    strip: wrap(s),
                }
            })
            .collect()
    }
    match kind {
        StripKind::Light => build(LIGHT, Strip::Light),
        StripKind::SChannel => build(S_CHANNEL, Strip::SChannel),
    }
}

const LIGHT: &[Entry<LightStrip>] = &[
    Entry {
        folder: "Drums",
        name: "Kick",
        description: "Gate the bleed, weight at 60, click at 4k, scoop the box",
        apply: |s| {
            s.hpf_hz = Some(30.0);
            s.lf.gain_db = 5.0;
            s.lf.freq_hz = 60.0;
            s.lmf.gain_db = -5.0;
            s.lmf.freq_hz = 350.0;
            s.lmf.q = 1.5;
            s.hmf.gain_db = 4.0;
            s.hmf.freq_hz = 4000.0;
            s.hmf.q = 1.2;
            s.gate.threshold_db = -30.0;
            s.gate.range_db = 25.0;
            s.gate.gate = true;
            s.gate.fast = true;
            s.gate.release_s = 0.2;
            s.comp.ratio = 4.0;
            s.comp.threshold_db = -24.0;
            s.comp.release_s = 0.2;
        },
    },
    Entry {
        folder: "Drums",
        name: "Snare",
        description: "Body and crack, gated, firm compression",
        apply: |s| {
            s.hpf_hz = Some(80.0);
            s.lmf.gain_db = 3.0;
            s.lmf.freq_hz = 220.0;
            s.lmf.q = 1.0;
            s.hmf.gain_db = 4.0;
            s.hmf.freq_hz = 5000.0;
            s.hmf.q = 1.0;
            s.hf.gain_db = 3.0;
            s.hf.freq_hz = 10_000.0;
            s.gate.threshold_db = -28.0;
            s.gate.range_db = 18.0;
            s.gate.gate = true;
            s.gate.fast = true;
            s.gate.release_s = 0.15;
            s.comp.ratio = 5.0;
            s.comp.threshold_db = -26.0;
            s.comp.release_s = 0.15;
        },
    },
    Entry {
        folder: "Drums",
        name: "Toms",
        description: "Gated toms with attack and body",
        apply: |s| {
            s.hpf_hz = Some(60.0);
            s.lf.gain_db = 3.0;
            s.lf.freq_hz = 100.0;
            s.lmf.gain_db = -4.0;
            s.lmf.freq_hz = 500.0;
            s.hmf.gain_db = 3.0;
            s.hmf.freq_hz = 3500.0;
            s.gate.threshold_db = -32.0;
            s.gate.range_db = 30.0;
            s.gate.gate = true;
            s.gate.release_s = 0.4;
        },
    },
    Entry {
        folder: "Drums",
        name: "Overheads",
        description: "Cleared low end, air, light peak control",
        apply: |s| {
            s.hpf_hz = Some(150.0);
            s.lmf.gain_db = -2.5;
            s.lmf.freq_hz = 400.0;
            s.hf.gain_db = 3.0;
            s.hf.freq_hz = 12_000.0;
            s.comp.ratio = 2.0;
            s.comp.threshold_db = -22.0;
            s.comp.release_s = 0.3;
        },
    },
    Entry {
        folder: "Drums",
        name: "Room Crush",
        description: "Limiter and fast attack: squashed, exciting rooms",
        apply: |s| {
            s.hpf_hz = Some(60.0);
            s.hf.gain_db = 4.0;
            s.hf.freq_hz = 8000.0;
            s.comp.ratio = STRIP_RATIO_INF;
            s.comp.threshold_db = -36.0;
            s.comp.fast = true;
            s.comp.release_s = 0.1;
            s.output_db = -4.0;
        },
    },
    Entry {
        folder: "Vocals",
        name: "Lead Vocal",
        description: "Cleared lows, presence, air, steady compression",
        apply: |s| {
            s.hpf_hz = Some(90.0);
            s.lmf.gain_db = -2.5;
            s.lmf.freq_hz = 300.0;
            s.lmf.q = 1.0;
            s.hmf.gain_db = 2.5;
            s.hmf.freq_hz = 3000.0;
            s.hmf.q = 0.8;
            s.hf.gain_db = 3.0;
            s.hf.freq_hz = 12_000.0;
            s.comp.ratio = 4.0;
            s.comp.threshold_db = -26.0;
            s.comp.release_s = 0.3;
        },
    },
    Entry {
        folder: "Vocals",
        name: "De-Ess (EQ in Side Chain)",
        description: "Compressor keyed by a 6.5 kHz boost: it reacts to esses",
        apply: |s| {
            s.hpf_hz = Some(80.0);
            s.hmf.gain_db = 15.0;
            s.hmf.freq_hz = 6500.0;
            s.hmf.q = 2.0;
            s.eq_to_sidechain = true;
            s.comp.ratio = 8.0;
            s.comp.threshold_db = -24.0;
            s.comp.fast = true;
            s.comp.release_s = 0.1;
        },
    },
    Entry {
        folder: "Vocals",
        name: "Backing Vocals",
        description: "Thinner and brighter to sit behind the lead",
        apply: |s| {
            s.hpf_hz = Some(150.0);
            s.lmf.gain_db = -3.0;
            s.lmf.freq_hz = 400.0;
            s.hf.gain_db = 4.0;
            s.hf.freq_hz = 10_000.0;
            s.comp.ratio = 6.0;
            s.comp.threshold_db = -28.0;
            s.comp.release_s = 0.2;
        },
    },
    Entry {
        folder: "Vocals",
        name: "Voice-Over",
        description: "Close, even, intelligible",
        apply: |s| {
            s.hpf_hz = Some(70.0);
            s.lf.gain_db = 2.0;
            s.lf.freq_hz = 120.0;
            s.lmf.gain_db = -2.0;
            s.lmf.freq_hz = 250.0;
            s.hmf.gain_db = 2.0;
            s.hmf.freq_hz = 2500.0;
            s.comp.ratio = 3.0;
            s.comp.threshold_db = -28.0;
            s.comp.release_s = 0.4;
            s.gate.threshold_db = -44.0;
            s.gate.range_db = 10.0;
        },
    },
    Entry {
        folder: "Bass",
        name: "Bass Guitar",
        description: "Weight, growl, steady level",
        apply: |s| {
            s.hpf_hz = Some(35.0);
            s.lf.gain_db = 3.0;
            s.lf.freq_hz = 80.0;
            s.lmf.gain_db = -3.0;
            s.lmf.freq_hz = 250.0;
            s.hmf.gain_db = 3.0;
            s.hmf.freq_hz = 1200.0;
            s.comp.ratio = 4.0;
            s.comp.threshold_db = -26.0;
            s.comp.release_s = 0.3;
        },
    },
    Entry {
        folder: "Guitars",
        name: "Electric Guitar",
        description: "Tight lows, bite, tamed fizz",
        apply: |s| {
            s.hpf_hz = Some(90.0);
            s.lpf_hz = Some(12_000.0);
            s.lmf.gain_db = -3.0;
            s.lmf.freq_hz = 350.0;
            s.hmf.gain_db = 3.0;
            s.hmf.freq_hz = 2500.0;
            s.hmf.q = 1.4;
        },
    },
    Entry {
        folder: "Guitars",
        name: "Acoustic Guitar",
        description: "Less boom, more sparkle",
        apply: |s| {
            s.hpf_hz = Some(100.0);
            s.lmf.gain_db = -3.0;
            s.lmf.freq_hz = 220.0;
            s.hf.gain_db = 4.0;
            s.hf.freq_hz = 10_000.0;
            s.comp.ratio = 3.0;
            s.comp.threshold_db = -24.0;
            s.comp.release_s = 0.3;
        },
    },
    Entry {
        folder: "Keys",
        name: "Piano",
        description: "Clarity without losing body",
        apply: |s| {
            s.hpf_hz = Some(40.0);
            s.lmf.gain_db = -2.0;
            s.lmf.freq_hz = 300.0;
            s.hmf.gain_db = 2.0;
            s.hmf.freq_hz = 3500.0;
            s.hf.gain_db = 2.0;
            s.hf.freq_hz = 10_000.0;
            s.comp.ratio = 2.0;
            s.comp.threshold_db = -22.0;
        },
    },
    Entry {
        folder: "Keys",
        name: "Synth Pad",
        description: "Out of the way of vocals and bass",
        apply: |s| {
            s.hpf_hz = Some(200.0);
            s.lmf.gain_db = -2.0;
            s.lmf.freq_hz = 500.0;
            s.hmf.gain_db = -3.0;
            s.hmf.freq_hz = 3000.0;
            s.hmf.q = 0.8;
        },
    },
    Entry {
        folder: "Special",
        name: "Filters Before Dynamics",
        description: "Split: the high-pass keeps lows from driving the compressor",
        apply: |s| {
            s.hpf_hz = Some(120.0);
            s.filters_to_dyn = true;
            s.comp.ratio = 4.0;
            s.comp.threshold_db = -26.0;
            s.comp.release_s = 0.3;
        },
    },
];

const S_CHANNEL: &[Entry<SChannelStrip>] = &[
    Entry {
        folder: "Vocals",
        name: "Lead Vocal",
        description: "Expander first for headphone bleed, a 4:1 compressor with a slow attack, two de-essing bands and an open top",
        apply: |s| {
            s.gate.on = true;
            s.gate.expander = true;
            s.gate.threshold_db = -50.0;
            s.gate.floor_db = -12.0;
            s.gate.release_ms = 250.0;
            s.order = [Gate, Pre, Ds, Eq, Comp];
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 80.0;
            s.pre.hp.slope_db = 18;
            s.pre.sat_on = true;
            s.pre.sat_type = SSaturation::Even;
            s.pre.sat_percent = 20.0;
            s.pre.thump_on = true;
            s.ds.on = true;
            s.ds.band1.threshold_db = -22.0;
            s.ds.band1.freq_hz = 6500.0;
            s.ds.band2.freq_hz = 3000.0;
            s.ds.band2.threshold_db = -8.0;
            s.eq.on = true;
            s.eq.high.kind = SShelfType::Resonant;
            s.eq.high.gain_db = 3.0;
            s.eq.high.freq_hz = 10_000.0;
            s.eq.mid.gain_db = 1.5;
            s.eq.mid.freq_hz = 2500.0;
            s.comp.on = true;
            s.comp.threshold_db = -22.0;
            s.comp.ratio = 4.0;
            s.comp.attack_ms = 25.0;
            s.comp.release_ms = 80.0;
        },
    },
    Entry {
        folder: "Vocals",
        name: "Backing Vocals",
        description: "Thinner, darker and flatter, so a stack sits behind the lead",
        apply: |s| {
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 160.0;
            s.pre.hp.slope_db = 12;
            s.ds.on = true;
            s.ds.band1.threshold_db = -28.0;
            s.ds.band1.freq_hz = 6000.0;
            s.ds.band2.on = false;
            s.eq.on = true;
            s.eq.high.gain_db = -2.0;
            s.eq.high.freq_hz = 9000.0;
            s.eq.tone.gain_db = -2.5;
            s.eq.tone.freq_hz = 350.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Opt;
            s.comp.threshold_db = -28.0;
            s.comp.ratio = 6.0;
            s.comp.attack_ms = 10.0;
            s.comp.release_ms = 300.0;
        },
    },
    Entry {
        folder: "Vocals",
        name: "Rap Vocal",
        description: "Upfront and consistent: FET compression, a little grit and a tight gate",
        apply: |s| {
            s.gate.on = true;
            s.gate.threshold_db = -45.0;
            s.gate.floor_db = -20.0;
            s.gate.release_ms = 120.0;
            s.order = [Gate, Pre, Ds, Eq, Comp];
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 100.0;
            s.pre.hp.slope_db = 18;
            s.pre.sat_on = true;
            s.pre.sat_type = SSaturation::Odd;
            s.pre.sat_percent = 30.0;
            s.ds.on = true;
            s.ds.band1.threshold_db = -20.0;
            s.ds.band1.freq_hz = 7000.0;
            s.ds.band2.on = false;
            s.eq.on = true;
            s.eq.mid.gain_db = 2.5;
            s.eq.mid.freq_hz = 3500.0;
            s.eq.high.kind = SShelfType::Resonant;
            s.eq.high.gain_db = 2.0;
            s.eq.high.freq_hz = 12_000.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Fet;
            s.comp.threshold_db = -24.0;
            s.comp.ratio = 6.0;
            s.comp.attack_ms = 4.0;
            s.comp.release_ms = 90.0;
        },
    },
    Entry {
        folder: "Vocals",
        name: "Podcast Voice",
        description: "Even spoken level, room noise lowered, gentle de-essing",
        apply: |s| {
            s.gate.on = true;
            s.gate.expander = true;
            s.gate.threshold_db = -48.0;
            s.gate.floor_db = -15.0;
            s.order = [Gate, Pre, Ds, Eq, Comp];
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 90.0;
            s.pre.hp.slope_db = 18;
            s.ds.on = true;
            s.ds.band1.threshold_db = -24.0;
            s.ds.band1.freq_hz = 6000.0;
            s.ds.band2.on = false;
            s.eq.on = true;
            s.eq.low.gain_db = -1.5;
            s.eq.low.freq_hz = 200.0;
            s.eq.mid.gain_db = 1.5;
            s.eq.mid.freq_hz = 3000.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Soft;
            s.comp.threshold_db = -26.0;
            s.comp.ratio = 4.0;
            s.comp.attack_ms = 8.0;
            s.comp.release_ms = 250.0;
            s.limit_on = true;
            s.limit_db = -1.0;
        },
    },
    Entry {
        folder: "Drums",
        name: "Kick Punch",
        description: "Low shelf, air and a beater tone; sub cleaned up at 30 Hz, Thump for body, slow-attack VCA in parallel",
        apply: |s| {
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 30.0;
            s.pre.hp.slope_db = 18;
            s.pre.thump_on = true;
            s.eq.on = true;
            s.eq.low.gain_db = 3.0;
            s.eq.low.freq_hz = 60.0;
            s.eq.high.gain_db = 3.0;
            s.eq.high.freq_hz = 12_000.0;
            s.eq.tone.gain_db = 3.0;
            s.eq.tone.freq_hz = 6000.0;
            s.comp.on = true;
            s.comp.threshold_db = -20.0;
            s.comp.ratio = 4.0;
            s.comp.attack_ms = 30.0;
            s.comp.release_ms = 120.0;
            s.comp.mix_percent = 70.0;
        },
    },
    Entry {
        folder: "Drums",
        name: "Snare Crack",
        description: "Gate with its side chain high-passed against kick bleed, crack and body from the EQ, FET snap",
        apply: |s| {
            s.gate.on = true;
            s.gate.threshold_db = -30.0;
            s.gate.floor_db = -30.0;
            s.gate.release_ms = 180.0;
            s.gate.sc_on = true;
            s.gate.sc_hp_hz = 150.0;
            s.order = [Gate, Pre, Ds, Eq, Comp];
            s.eq.on = true;
            s.eq.tone.gain_db = 2.5;
            s.eq.tone.freq_hz = 220.0;
            s.eq.mid.kind = SBellType::Narrow;
            s.eq.mid.gain_db = 3.0;
            s.eq.mid.freq_hz = 4500.0;
            s.eq.high.kind = SShelfType::Resonant;
            s.eq.high.gain_db = 2.0;
            s.eq.high.freq_hz = 10_000.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Fet;
            s.comp.threshold_db = -22.0;
            s.comp.ratio = 5.0;
            s.comp.attack_ms = 8.0;
            s.comp.release_ms = 100.0;
        },
    },
    Entry {
        folder: "Drums",
        name: "Drum Bus Smash",
        description: "FET at 20:1, slow attack, fast release, blended in at 40 % for parallel punch",
        apply: |s| {
            s.eq.on = true;
            s.eq.low.gain_db = 1.5;
            s.eq.low.freq_hz = 70.0;
            s.eq.high.gain_db = 1.5;
            s.eq.high.freq_hz = 10_000.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Fet;
            s.comp.threshold_db = -30.0;
            s.comp.ratio = 20.0;
            s.comp.attack_ms = 30.0;
            s.comp.release_ms = 60.0;
            s.comp.mix_percent = 40.0;
            s.comp.output_db = 2.0;
        },
    },
    Entry {
        folder: "Drums",
        name: "Room Crush",
        description: "Distorted and squashed room mics, clipped hard",
        apply: |s| {
            s.pre.on = true;
            s.pre.sat_on = true;
            s.pre.sat_type = SSaturation::Heavy;
            s.pre.sat_percent = 60.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Fet;
            s.comp.threshold_db = -36.0;
            s.comp.ratio = STRIP_RATIO_INF;
            s.comp.attack_ms = 2.0;
            s.comp.release_ms = 150.0;
        },
    },
    Entry {
        folder: "Bass",
        name: "Bass DI",
        description: "Opto leveling, a touch of even harmonics, mud trimmed and the lows firmed up",
        apply: |s| {
            s.pre.on = true;
            s.pre.sat_on = true;
            s.pre.sat_type = SSaturation::Even;
            s.pre.sat_percent = 30.0;
            s.pre.lp.on = true;
            s.pre.lp.freq_hz = 7000.0;
            s.eq.on = true;
            s.eq.low.gain_db = 2.0;
            s.eq.low.freq_hz = 80.0;
            s.eq.tone.gain_db = -2.5;
            s.eq.tone.freq_hz = 250.0;
            s.eq.mid.gain_db = 1.5;
            s.eq.mid.freq_hz = 1200.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Opt;
            s.comp.threshold_db = -24.0;
            s.comp.ratio = 4.0;
            s.comp.attack_ms = 15.0;
            s.comp.release_ms = 400.0;
        },
    },
    Entry {
        folder: "Bass",
        name: "Bass Grit",
        description: "Heavy clipping for an edge that cuts through, with the low end kept clean by the compressor",
        apply: |s| {
            s.pre.on = true;
            s.pre.sat_on = true;
            s.pre.sat_type = SSaturation::Heavy;
            s.pre.sat_percent = 55.0;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 35.0;
            s.eq.on = true;
            s.eq.mid.gain_db = 3.0;
            s.eq.mid.freq_hz = 900.0;
            s.eq.high.gain_db = -3.0;
            s.eq.high.freq_hz = 6000.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Vca;
            s.comp.threshold_db = -20.0;
            s.comp.ratio = 4.0;
            s.comp.attack_ms = 20.0;
            s.comp.release_ms = 200.0;
        },
    },
    Entry {
        folder: "Instruments",
        name: "Acoustic Guitar",
        description: "Boom off, sparkle on, soft-knee leveling",
        apply: |s| {
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 90.0;
            s.eq.on = true;
            s.eq.tone.gain_db = -2.0;
            s.eq.tone.freq_hz = 220.0;
            s.eq.high.kind = SShelfType::Resonant;
            s.eq.high.gain_db = 2.5;
            s.eq.high.freq_hz = 9000.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Soft;
            s.comp.threshold_db = -20.0;
            s.comp.ratio = 3.0;
            s.comp.attack_ms = 15.0;
            s.comp.release_ms = 250.0;
        },
    },
    Entry {
        folder: "Instruments",
        name: "Electric Rhythm",
        description: "Tightened lows, presence, and a harsh band tamed only when it gets loud",
        apply: |s| {
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 100.0;
            s.pre.hp.slope_db = 18;
            s.pre.lp.on = true;
            s.pre.lp.freq_hz = 9000.0;
            s.ds.on = true;
            s.ds.band1.shape = SDeEssShape::Bell;
            s.ds.band1.freq_hz = 3000.0;
            s.ds.band1.threshold_db = -14.0;
            s.ds.band2.on = false;
            s.eq.on = true;
            s.eq.mid.gain_db = 2.0;
            s.eq.mid.freq_hz = 1800.0;
            s.eq.tone.gain_db = -2.0;
            s.eq.tone.freq_hz = 400.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Fet;
            s.comp.threshold_db = -16.0;
            s.comp.ratio = 3.0;
            s.comp.attack_ms = 20.0;
            s.comp.release_ms = 120.0;
        },
    },
    Entry {
        folder: "Bus",
        name: "Mix Bus Glue",
        description: "Soft-knee 2:1 with a slow attack, a whisper of air, the limiter as a safety at -0.3 dB",
        apply: |s| {
            s.eq.on = true;
            s.eq.high.gain_db = 1.5;
            s.eq.high.freq_hz = 12_000.0;
            s.eq.low.gain_db = 1.0;
            s.eq.low.freq_hz = 50.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Soft;
            s.comp.threshold_db = -14.0;
            s.comp.ratio = 2.0;
            s.comp.attack_ms = 30.0;
            s.comp.release_ms = 300.0;
            s.order = [Pre, Gate, Ds, Comp, Eq];
            s.limit_on = true;
            s.limit_db = -0.3;
        },
    },
    Entry {
        folder: "Utility",
        name: "Clean Start",
        description: "Every module off and flat",
        apply: |_| {},
    },
    Entry {
        folder: "Utility",
        name: "De-Esser",
        description: "Band 1 for sibilance, band 2 just cracking the nasal range when the voice gets loud",
        apply: |s| {
            s.ds.on = true;
            s.ds.band1.freq_hz = 6500.0;
            s.ds.band1.threshold_db = -24.0;
            s.ds.band2.freq_hz = 3000.0;
            s.ds.band2.threshold_db = -6.0;
        },
    },
    Entry {
        folder: "Utility",
        name: "Noise Gate",
        description: "A gate with a separate close threshold and a floor, for noisy tracks",
        apply: |s| {
            s.gate.on = true;
            s.gate.threshold_db = -40.0;
            s.gate.close_db = -46.0;
            s.gate.floor_db = -40.0;
            s.gate.attack_ms = 0.5;
            s.gate.release_ms = 200.0;
        },
    },
    Entry {
        folder: "Effects",
        name: "Telephone",
        description: "Steep resonant band-pass and heavy clipping",
        apply: |s| {
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 450.0;
            s.pre.hp.slope_db = 24;
            s.pre.hp.resonance = 2.0;
            s.pre.lp.on = true;
            s.pre.lp.freq_hz = 3000.0;
            s.pre.lp.slope_db = 24;
            s.pre.lp.resonance = 2.0;
            s.pre.sat_on = true;
            s.pre.sat_type = SSaturation::Heavy;
            s.pre.sat_percent = 60.0;
        },
    },
    Entry {
        folder: "Effects",
        name: "Fuzz Box",
        description: "Crush saturation into a darkened top and a squeezed level",
        apply: |s| {
            s.pre.on = true;
            s.pre.sat_on = true;
            s.pre.sat_type = SSaturation::Crush;
            s.pre.sat_percent = 50.0;
            s.pre.lp.on = true;
            s.pre.lp.freq_hz = 6000.0;
            s.comp.on = true;
            s.comp.kind = SCompType::Fet;
            s.comp.threshold_db = -20.0;
            s.comp.ratio = 4.0;
            s.comp.attack_ms = 5.0;
            s.comp.release_ms = 100.0;
        },
    },
];
