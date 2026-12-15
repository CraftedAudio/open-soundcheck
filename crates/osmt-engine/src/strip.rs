// SPDX-License-Identifier: GPL-3.0-or-later
//! The channel strips' DSP (FR-48, NFR-15): osmt's strip settings on
//! `breakers_dsp`'s two strips.
//!
//! For the stereo mix's own thread and the bounce thread only: never call it
//! from an audio callback.

use breakers_dsp::{console, session};
use osmt_core::strip::{
    LightStrip, SBellType, SChannelStrip, SCompType, SDeEssBand, SDeEssShape, SEqBand, SFilter,
    SModule, SSaturation, SScBand, SShelfType, STRIP_RATIO_INF,
};
use osmt_core::{Strip, StripKind};

use crate::strip_run::StripReading;

/// The Light strip's thresholds are relative to 0 dBu, which is −18 dBFS.
const DBU_IN_DBFS: f64 = -18.0;

/// One track's running strip. It processes whatever the strip's `on` says:
/// a strip that is off is not run at all.
pub struct StripProcessor {
    dsp: Dsp,
    reading: StripReading,
}

enum Dsp {
    Light {
        strip: Box<console::ChannelStrip>,
        out_gain: f32,
    },
    SChannel {
        channel: Box<session::Channel>,
        /// The output one sample ago: see [`StripProcessor::process`].
        held: f32,
        meters: Box<session::ChannelMeters>,
    },
}

impl StripProcessor {
    /// A strip with these settings at `sample_rate`. Allocates.
    pub fn new(strip: &Strip, sample_rate: u32) -> Self {
        let rate = sample_rate as f32;
        let dsp = match strip.kind() {
            StripKind::Light => {
                let mut s = console::ChannelStrip::new(rate);
                // Clean only (docs/decisions.md, 2026-12-14).
                s.analog = false;
                Dsp::Light {
                    strip: Box::new(s),
                    out_gain: 1.0,
                }
            }
            StripKind::SChannel => Dsp::SChannel {
                channel: Box::new(session::Channel::new(rate)),
                held: 0.0,
                meters: Box::default(),
            },
        };
        let mut p = StripProcessor {
            dsp,
            reading: StripReading::default(),
        };
        p.set(strip);
        p
    }

    /// The running strip's type.
    pub fn kind(&self) -> StripKind {
        match self.dsp {
            Dsp::Light { .. } => StripKind::Light,
            Dsp::SChannel { .. } => StripKind::SChannel,
        }
    }

    /// Takes over new settings without a break in the sound. Returns false
    /// and changes nothing if `strip` is of the other type.
    pub fn set(&mut self, strip: &Strip) -> bool {
        match (&mut self.dsp, strip) {
            (Dsp::Light { strip, out_gain }, Strip::Light(s)) => {
                let (eq, dynamics, routing) = light_settings(s);
                strip.set_eq(&eq);
                strip.dynamics.settings = dynamics;
                strip.routing = routing;
                *out_gain = 10f64.powf(s.output_db / 20.0) as f32;
                true
            }
            (Dsp::SChannel { channel, .. }, Strip::SChannel(s)) => {
                channel.set(s_channel_settings(s));
                true
            }
            _ => false,
        }
    }

    /// How many samples late the output is: 0 for Light, constant for
    /// S-Channel whatever its settings.
    pub fn latency(&self) -> usize {
        match &self.dsp {
            Dsp::Light { .. } => 0,
            Dsp::SChannel { channel, .. } => channel.latency(),
        }
    }

    /// Forgets the sound so far (a jump in playback).
    pub fn reset(&mut self) {
        match &mut self.dsp {
            Dsp::Light { strip, .. } => strip.reset(),
            Dsp::SChannel { channel, held, .. } => {
                channel.reset();
                *held = 0.0;
            }
        }
    }

    /// The most gain reduction and the highest peaks since the last call.
    pub fn take_reading(&mut self) -> StripReading {
        if let Dsp::SChannel { meters, .. } = &mut self.dsp {
            let m = std::mem::take(&mut **meters);
            return StripReading {
                gate_db: m.gate[0],
                de_ess_db: [m.ds[0][0], m.ds[1][0]],
                comp_db: m.comp[0],
                limiter_db: m.limiter,
                input: m.input[0],
                output: m.output[0],
            };
        }
        std::mem::take(&mut self.reading)
    }

    /// Processes one sample.
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        match &mut self.dsp {
            Dsp::Light { strip, out_gain } => {
                let f = strip.process([x, 0.0], 1);
                let y = f.out[0] * *out_gain;
                let r = &mut self.reading;
                r.comp_db = r.comp_db.max(f.comp_gr);
                r.gate_db = r.gate_db.max(f.exp_gr);
                r.input = r.input.max(x.abs());
                r.output = r.output.max(y.abs());
                y
            }
            Dsp::SChannel {
                channel,
                held,
                meters,
            } => {
                let y = channel.process([x, x], [0.0; 2], meters)[0];
                // With its limiter off, `breakers_dsp` v0.2.0 is one sample
                // earlier than the latency it reports (its stand-in delay is
                // one short). Hold that sample here, so a track stays
                // aligned and does not move when the limiter is switched.
                let before = std::mem::replace(held, y);
                if channel.settings.master.limit_on {
                    y
                } else {
                    before
                }
            }
        }
    }
}

/// A strip's filter and EQ curve (FR-48) in dB at each of `freqs` (Hz),
/// at `sample_rate`: what the strip editor draws. Light: its filters and
/// EQ (flat while the EQ is out); S-Channel: Pre's filters and Thump and
/// the EQ module, each while it is on. The strip's `on` is not looked at.
/// Allocates: for the app, never an audio callback.
pub fn strip_curve(strip: &Strip, sample_rate: u32, freqs: &[f64]) -> Vec<f32> {
    let rate = f64::from(sample_rate);
    match strip {
        Strip::Light(s) if !s.eq_on => vec![0.0; freqs.len()],
        Strip::Light(s) => {
            let mut c = console::ChannelStrip::new(sample_rate as f32);
            c.analog = false;
            c.set_eq(&light_settings(s).0);
            freqs.iter().map(|&f| c.response_db(f as f32)).collect()
        }
        Strip::SChannel(s) => {
            let set = s_channel_settings(s);
            freqs
                .iter()
                .map(|&f| {
                    let mut m = 1.0;
                    if s.pre.on {
                        m *= session::pre_magnitude(&set.pre[0], f, rate);
                    }
                    if s.eq.on {
                        m *= session::eq_magnitude(&set.eq[0], f, rate);
                    }
                    (20.0 * m.max(1e-6).log10()) as f32
                })
                .collect()
        }
    }
}

fn light_settings(s: &LightStrip) -> (console::EqSettings, console::DynSettings, console::Routing) {
    let eq = console::EqSettings {
        hpf: s.hpf_hz.map(|f| f as f32),
        lpf: s.lpf_hz.map(|f| f as f32),
        hf: (s.hf.gain_db as f32, s.hf.freq_hz as f32, s.hf.bell),
        hmf: (s.hmf.gain_db as f32, s.hmf.freq_hz as f32, s.hmf.q as f32),
        lmf: (s.lmf.gain_db as f32, s.lmf.freq_hz as f32, s.lmf.q as f32),
        lf: (s.lf.gain_db as f32, s.lf.freq_hz as f32, s.lf.bell),
    };
    let (c, g) = (&s.comp, &s.gate);
    let dynamics = console::DynSettings {
        // A ratio of 1 and a range of 0 dB are no reduction and no make-up.
        ratio: match c.on {
            true if c.ratio >= STRIP_RATIO_INF => f32::INFINITY,
            true => c.ratio as f32,
            false => 1.0,
        },
        comp_threshold: (c.threshold_db - DBU_IN_DBFS) as f32,
        comp_release_s: c.release_s as f32,
        comp_fast: c.fast,
        exp_threshold: (g.threshold_db - DBU_IN_DBFS) as f32,
        exp_range: if g.on { g.range_db as f32 } else { 0.0 },
        exp_release_s: g.release_s as f32,
        exp_fast: g.fast,
        gate: g.gate,
    };
    let routing = console::Routing {
        split: s.filters_to_dyn,
        dyn_bypass: !c.on && !g.on,
        ch_out: !s.dyn_first,
        eq_bypass: !s.eq_on,
        dyn_sc: s.eq_to_sidechain,
    };
    (eq, dynamics, routing)
}

fn s_channel_settings(s: &SChannelStrip) -> session::ChannelSettings {
    let (p, g, d, e, c) = (&s.pre, &s.gate, &s.ds, &s.eq, &s.comp);
    let slope = |f: &SFilter| match f.slope_db {
        0..=6 => session::Slope::S6,
        7..=12 => session::Slope::S12,
        13..=18 => session::Slope::S18,
        _ => session::Slope::S24,
    };
    let pre = session::PreSide {
        sat_on: p.sat_on,
        sat_type: match p.sat_type {
            SSaturation::Odd => session::SatType::Odd,
            SSaturation::Even => session::SatType::Even,
            SSaturation::Heavy => session::SatType::Heavy,
            SSaturation::Crush => session::SatType::Crush,
        },
        sat: (p.sat_percent / 100.0) as f32,
        hp_on: p.hp.on,
        hp_freq: p.hp.freq_hz as f32,
        hp_slope: slope(&p.hp),
        hp_res: p.hp.resonance as f32,
        lp_on: p.lp.on,
        lp_freq: p.lp.freq_hz as f32,
        lp_slope: slope(&p.lp),
        lp_res: p.lp.resonance as f32,
        thump_on: p.thump_on,
        thump_db: p.thump_db as f32,
    };
    let gate = session::GateSide {
        expander: g.expander,
        threshold: g.threshold_db as f32,
        floor: g.floor_db as f32,
        close: g.close_db as f32,
        attack_ms: g.attack_ms as f32,
        release_ms: g.release_ms as f32,
        sc_hp: g.sc_hp_hz as f32,
        sc_lp: g.sc_lp_hz as f32,
    };
    let ds_band = |b: &SDeEssBand| session::DsBand {
        on: b.on,
        shape: match b.shape {
            SDeEssShape::LowShelf => session::DsShape::LowShelf,
            SDeEssShape::Bell => session::DsShape::Bell,
            SDeEssShape::Narrow => session::DsShape::Notch,
            SDeEssShape::HighShelf => session::DsShape::HighShelf,
        },
        freq: b.freq_hz as f32,
        threshold: b.threshold_db as f32,
        listen: false,
    };
    let eq = session::EqSide {
        high: eq_band(&e.high, shelf_kind(e.high.kind)),
        mid: eq_band(&e.mid, bell_kind(e.mid.kind)),
        tone: eq_band(&e.tone, bell_kind(e.tone.kind)),
        low: eq_band(&e.low, shelf_kind(e.low.kind)),
    };
    let sc = |b: &SScBand| (b.on, b.gain_db as f32, b.freq_hz as f32);
    let (ls_on, ls_gain, ls_freq) = sc(&c.sc_low);
    let (bell_on, bell_gain, bell_freq) = sc(&c.sc_bell);
    let comp = session::CompSide {
        kind: match c.kind {
            SCompType::Vca => session::CompKind::Vca,
            SCompType::Fet => session::CompKind::Fet,
            SCompType::Opt => session::CompKind::Opt,
            SCompType::Soft => session::CompKind::Soft,
        },
        threshold: c.threshold_db as f32,
        ratio: if c.ratio >= STRIP_RATIO_INF {
            session::RATIO_INF
        } else {
            c.ratio as f32
        },
        attack_ms: c.attack_ms as f32,
        release_ms: c.release_ms as f32,
        mix: (c.mix_percent / 100.0) as f32,
        output_db: c.output_db as f32,
        ls_on,
        ls_gain,
        ls_freq,
        bell_on,
        bell_gain,
        bell_freq,
        hp_on: c.sc_hp.on,
        hp_freq: c.sc_hp.freq_hz as f32,
        listen: false,
    };
    let bands = [ds_band(&d.band1), ds_band(&d.band2)];
    session::ChannelSettings {
        pre: [pre; 2],
        gate: [gate; 2],
        ds: [session::DsSide { bands }; 2],
        eq: [eq; 2],
        comp: [comp; 2],
        // In `session::MODULES` order.
        on: [p.on, g.on, d.on, e.on, c.on],
        order: s.order.map(module_index),
        gate_filters: g.sc_on,
        ds_output_db: d.output_db as f32,
        comp_filters: c.sc_on,
        master: session::MasterSettings {
            input_db: [s.input_db as f32; 2],
            output_db: [s.output_db as f32; 2],
            limit_on: s.limit_on,
            limit_db: s.limit_db as f32,
            ..session::MasterSettings::default()
        },
        // Mono tracks: plain stereo mode, no external side chains.
        ..session::ChannelSettings::default()
    }
}

/// Its place in `session::MODULES`.
fn module_index(m: SModule) -> usize {
    match m {
        SModule::Pre => 0,
        SModule::Gate => 1,
        SModule::Ds => 2,
        SModule::Eq => 3,
        SModule::Comp => 4,
    }
}

fn eq_band<T>(b: &SEqBand<T>, kind: u8) -> session::EqBand {
    session::EqBand {
        on: b.on,
        kind,
        gain: b.gain_db as f32,
        freq: b.freq_hz as f32,
        q: b.q as f32,
    }
}

fn shelf_kind(k: SShelfType) -> u8 {
    match k {
        SShelfType::Resonant => 0,
        SShelfType::Shelf => 1,
        SShelfType::Parametric => 2,
    }
}

fn bell_kind(k: SBellType) -> u8 {
    match k {
        SBellType::Wide => 0,
        SBellType::Narrow => 1,
        SBellType::Parametric => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmt_core::strip_presets::factory_presets;

    const RATE: u32 = 48_000;

    /// Half a second of a tone, then with loud hiss (a long "s").
    fn signal() -> Vec<f32> {
        let mut seed = 1u32;
        (0..RATE / 2)
            .map(|n| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = seed as f32 / u32::MAX as f32 - 0.5;
                let t = n as f32 / RATE as f32;
                let hiss = if t > 0.2 { 0.8 * noise } else { 0.0 };
                0.3 * (std::f32::consts::TAU * 220.0 * t).sin() + hiss
            })
            .collect()
    }

    fn run(strip: &Strip, x: &[f32]) -> Vec<f32> {
        let mut p = StripProcessor::new(strip, RATE);
        x.iter().map(|&v| p.process(v)).collect()
    }

    fn peak(x: &[f32]) -> f32 {
        x.iter().fold(0.0, |m, v| m.max(v.abs()))
    }

    fn db(a: f32) -> f32 {
        20.0 * a.log10()
    }

    /// The steady level (dB) of a sine through `strip`, relative to its input.
    fn gain_at(strip: &Strip, hz: f32, amp: f32) -> f32 {
        let x: Vec<f32> = (0..RATE)
            .map(|n| amp * (std::f32::consts::TAU * hz * n as f32 / RATE as f32).sin())
            .collect();
        let y = run(strip, &x);
        db(peak(&y[RATE as usize / 2..])) - db(amp)
    }

    fn light(edit: impl FnOnce(&mut LightStrip)) -> Strip {
        let mut s = LightStrip::default();
        edit(&mut s);
        Strip::Light(Box::new(s))
    }

    fn s_channel(edit: impl FnOnce(&mut SChannelStrip)) -> Strip {
        let mut s = SChannelStrip::default();
        edit(&mut s);
        Strip::SChannel(Box::new(s))
    }

    #[test]
    fn curves_follow_the_settings_and_the_sound() {
        let freqs = [50.0, 100.0, 1000.0, 2500.0, 10_000.0];
        for kind in [StripKind::Light, StripKind::SChannel] {
            let flat = strip_curve(&Strip::new(kind), 48_000, &freqs);
            assert!(flat.iter().all(|d| d.abs() < 0.01), "{kind:?} {flat:?}");
        }
        // A Light mid band at 2.5 kHz, +6 dB: a boost there, as the strip
        // plays it.
        let mut boost = light(|l| l.hmf.gain_db = 6.0);
        let c = strip_curve(&boost, 48_000, &freqs);
        assert!(c[3] > 4.5, "{c:?}");
        assert!(c[0].abs() < 0.3, "{c:?}");
        assert!((c[3] - gain_at(&boost, 2500.0, 0.01)).abs() < 0.5);
        // The EQ out: flat.
        if let Strip::Light(l) = &mut boost {
            l.eq_on = false;
        }
        assert!(strip_curve(&boost, 48_000, &freqs)
            .iter()
            .all(|d| *d == 0.0));
        // A high-pass at 100 Hz cuts 50 Hz.
        let hp = light(|l| l.hpf_hz = Some(100.0));
        assert!(strip_curve(&hp, 48_000, &freqs)[0] < -10.0);

        // S-Channel: the EQ module and Pre count only while on.
        let mut s = s_channel(|s| {
            s.eq.mid.on = true;
            s.eq.mid.gain_db = -6.0;
            s.eq.mid.freq_hz = 1000.0;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 100.0;
        });
        let c = strip_curve(&s, 48_000, &freqs);
        assert!(c.iter().all(|d| d.abs() < 0.01), "{c:?}");
        if let Strip::SChannel(x) = &mut s {
            x.eq.on = true;
        }
        let c = strip_curve(&s, 48_000, &freqs);
        assert!((c[2] + 6.0).abs() < 0.5, "{c:?}");
        assert!(c[0].abs() < 0.3, "{c:?}");
        if let Strip::SChannel(x) = &mut s {
            x.pre.on = true;
        }
        assert!(strip_curve(&s, 48_000, &freqs)[0] < -3.0);
    }

    #[test]
    fn a_default_light_strip_changes_nothing() {
        let x = signal();
        assert_eq!(run(&Strip::new(StripKind::Light), &x), x);
    }

    /// Sample-exact alignment needs the true delay (FR-48): the same
    /// whatever the settings, and what `latency` says.
    #[test]
    fn s_channel_is_late_by_exactly_its_latency() {
        for (rate, want) in [(44_100, 105), (48_000, 111), (96_000, 183)] {
            for limit_on in [false, true] {
                let mut p = StripProcessor::new(&s_channel(|s| s.limit_on = limit_on), rate);
                assert_eq!(p.latency(), want);
                let y: Vec<f32> = (0..1000)
                    .map(|n| p.process(if n == 500 { 0.25 } else { 0.0 }))
                    .collect();
                let top = (0..y.len()).max_by(|&a, &b| y[a].abs().total_cmp(&y[b].abs()));
                assert_eq!(top, Some(500 + want), "{rate} Hz, limiter {limit_on}");
            }
        }
    }

    #[test]
    fn a_default_s_channel_only_delays() {
        let x: Vec<f32> = (0..RATE / 4)
            .map(|n| 0.5 * (std::f32::consts::TAU * 1000.0 * n as f32 / RATE as f32).sin())
            .collect();
        let strip = Strip::new(StripKind::SChannel);
        let late = StripProcessor::new(&strip, RATE).latency();
        let y = run(&strip, &x);
        for n in 1000..x.len() - late {
            assert!((y[n + late] - x[n]).abs() < 1e-3, "sample {n}");
        }
    }

    #[test]
    fn every_factory_preset_runs_in_its_strip() {
        let x = signal();
        for kind in [StripKind::Light, StripKind::SChannel] {
            let flat = run(&Strip::new(kind), &x);
            for p in factory_presets(kind) {
                assert_eq!(StripProcessor::new(&p.strip, RATE).kind(), kind);
                let y = run(&p.strip, &x);
                assert!(y.iter().all(|v| v.is_finite()), "{}", p.name);
                assert!(peak(&y) < 4.0, "{}: {}", p.name, peak(&y));
                if p.name == "Clean Start" {
                    assert_eq!(y, flat);
                } else {
                    assert!(y != flat, "{} changes the sound", p.name);
                }
            }
        }
    }

    #[test]
    fn light_settings_reach_the_dsp() {
        let hpf = light(|s| s.hpf_hz = Some(300.0));
        assert!(gain_at(&hpf, 50.0, 0.1) < -30.0);
        assert!(gain_at(&hpf, 3000.0, 0.1).abs() < 0.2);
        let out = light(|s| {
            s.hpf_hz = Some(300.0);
            s.eq_on = false;
            s.output_db = -6.0;
        });
        assert!((gain_at(&out, 50.0, 0.1) + 6.0).abs() < 0.05);
        let boost = light(|s| s.hmf.gain_db = 6.0);
        assert!(gain_at(&boost, 2500.0, 0.05) > 4.5);
        // The gate's threshold is in dBFS: −30 closes on −40, not on −20.
        let gate = light(|s| {
            s.gate.gate = true;
            s.gate.threshold_db = -30.0;
            s.gate.range_db = 30.0;
        });
        assert!(gain_at(&gate, 1000.0, 0.01) < -20.0);
        assert!(gain_at(&gate, 1000.0, 0.1).abs() < 0.5);
        // The limiter (∞:1) levels: 20 dB more in, hardly more out.
        let limit = light(|s| {
            s.comp.ratio = STRIP_RATIO_INF;
            s.comp.threshold_db = -38.0;
        });
        let quiet = gain_at(&limit, 1000.0, 0.05) + db(0.05);
        let loud = gain_at(&limit, 1000.0, 0.5) + db(0.5);
        assert!((loud - quiet).abs() < 1.5, "{quiet} {loud}");
    }

    #[test]
    fn s_channel_settings_reach_the_dsp() {
        let hp = s_channel(|s| {
            s.pre.on = true;
            s.pre.hp.on = true;
            s.pre.hp.freq_hz = 400.0;
            s.pre.hp.slope_db = 24;
        });
        assert!(gain_at(&hp, 100.0, 0.1) < -40.0);
        let eq = s_channel(|s| {
            s.eq.on = true;
            s.eq.mid.kind = SBellType::Parametric;
            s.eq.mid.gain_db = 6.0;
        });
        assert!((gain_at(&eq, 2000.0, 0.05) - 6.0).abs() < 0.5);
        let comp = s_channel(|s| {
            s.comp.on = true;
            s.comp.ratio = STRIP_RATIO_INF;
            s.comp.threshold_db = -30.0;
        });
        assert!(gain_at(&comp, 1000.0, 0.5) < -15.0);
        let limit = s_channel(|s| {
            s.limit_on = true;
            s.limit_db = -12.0;
        });
        assert!(gain_at(&limit, 1000.0, 1.0) < -11.5);
        // The order matters: the EQ's boost before or after the compressor.
        let order = |order| {
            s_channel(|s| {
                s.order = order;
                s.eq.on = true;
                s.eq.mid.gain_db = 12.0;
                s.comp.on = true;
                s.comp.ratio = STRIP_RATIO_INF;
                s.comp.threshold_db = -20.0;
            })
        };
        use SModule::{Comp, Ds, Eq, Gate, Pre};
        let before = gain_at(&order([Pre, Gate, Ds, Eq, Comp]), 2000.0, 0.2);
        let after = gain_at(&order([Pre, Gate, Ds, Comp, Eq]), 2000.0, 0.2);
        assert!(after > before + 6.0, "{before} {after}");
    }

    #[test]
    fn readings_show_the_reduction_of_each_part() {
        let mut p = StripProcessor::new(
            &light(|s| {
                s.comp.ratio = STRIP_RATIO_INF;
                s.comp.threshold_db = -30.0;
            }),
            RATE,
        );
        for &x in &signal() {
            p.process(x);
        }
        let r = p.take_reading();
        assert!(r.comp_db > 10.0 && r.gate_db == 0.0 && r.limiter_db == 0.0);
        assert!((r.input - peak(&signal())).abs() < 1e-6 && r.output > 0.0);
        assert_eq!(p.take_reading(), StripReading::default());
        let mut p = StripProcessor::new(
            &s_channel(|s| {
                s.limit_on = true;
                s.limit_db = -20.0;
            }),
            RATE,
        );
        for &x in &signal() {
            p.process(x);
        }
        let r = p.take_reading();
        assert!(r.limiter_db > 6.0 && r.comp_db == 0.0, "{r:?}");
        assert!(r.output > 0.0 && r.output <= 0.11, "{r:?}");
    }

    #[test]
    fn settings_change_in_place_and_only_for_the_same_type() {
        let mut p = StripProcessor::new(&Strip::new(StripKind::Light), RATE);
        assert!(p.set(&light(|s| s.output_db = -6.0)));
        assert!((p.process(0.5) - 0.2506).abs() < 1e-3);
        assert!(!p.set(&Strip::new(StripKind::SChannel)));
        assert!((p.process(0.5) - 0.2506).abs() < 1e-3);
        p.reset();
        assert_eq!(p.process(0.0), 0.0);
    }
}
