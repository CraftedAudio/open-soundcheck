// SPDX-License-Identifier: GPL-3.0-or-later
//! The channel strip's settings (FR-48, v0.9).
//!
//! A track's strip is **Light** (filters, four-band EQ, compressor and
//! expander/gate) or **S-Channel** (five modules in any order and a
//! limiter). It processes the track only in the stereo mix and in bounces;
//! it never changes the device outputs, a send level or any file.
//!
//! These are osmt's own settings, stored in the show as the track's
//! `mix.strip`. The DSP is in `osmt-engine`; this module has no audio
//! dependency. In JSON every field is omitted at its default, and a missing
//! field loads at its default.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Compressor ratios at or above this are ∞:1 (limiting).
pub const STRIP_RATIO_INF: f64 = 100.0;
/// S-Channel's gate threshold and its input and output gains at or below
/// this are −∞ dB.
pub const STRIP_MINUS_INF_DB: f64 = -90.0;

/// A track's channel strip (FR-48). A track without one has it Off.
#[derive(Debug, Clone, PartialEq)]
pub enum Strip {
    /// The light strip.
    Light(Box<LightStrip>),
    /// The S-Channel strip.
    SChannel(Box<SChannelStrip>),
}

/// The strip types a track can have (FR-48).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StripKind {
    /// [`LightStrip`].
    Light,
    /// [`SChannelStrip`].
    SChannel,
}

impl StripKind {
    /// The `type` in the show file.
    pub fn id(self) -> &'static str {
        match self {
            StripKind::Light => "light",
            StripKind::SChannel => "s_channel",
        }
    }

    /// A rough cost per mono sample in nanoseconds, on the high side
    /// (FR-48: Light about 80 ns, S-Channel 270 to 560 ns).
    pub fn cost_ns(self) -> u64 {
        match self {
            StripKind::Light => 100,
            StripKind::SChannel => 500,
        }
    }

    /// The name shown to people.
    pub fn label(self) -> &'static str {
        match self {
            StripKind::Light => "Light",
            StripKind::SChannel => "S-Channel",
        }
    }
}

// Values are kept finite by `repair`.
impl Eq for Strip {}

impl Strip {
    /// A strip of this type at its defaults: switched on, changing nothing.
    pub fn new(kind: StripKind) -> Self {
        match kind {
            StripKind::Light => Strip::Light(Box::default()),
            StripKind::SChannel => Strip::SChannel(Box::default()),
        }
    }

    /// Its type.
    pub fn kind(&self) -> StripKind {
        match self {
            Strip::Light(_) => StripKind::Light,
            Strip::SChannel(_) => StripKind::SChannel,
        }
    }

    /// Whether it processes the track. Switched off it keeps its settings
    /// and costs nothing.
    pub fn is_on(&self) -> bool {
        match self {
            Strip::Light(s) => s.on,
            Strip::SChannel(s) => s.on,
        }
    }

    /// Switches it on or off, keeping its settings.
    pub fn set_on(&mut self, on: bool) {
        match self {
            Strip::Light(s) => s.on = on,
            Strip::SChannel(s) => s.on = on,
        }
    }

    /// A rough cost per mono sample in nanoseconds, on the high side
    /// (FR-48: Light about 80 ns, S-Channel 270 to 560 ns): to share the
    /// work out over threads and for Preflight's Strips check (FR-45).
    pub fn cost_ns(&self) -> u64 {
        self.kind().cost_ns()
    }

    /// Clamps and rounds every value.
    pub fn repair(&mut self) {
        match self {
            Strip::Light(s) => s.repair(),
            Strip::SChannel(s) => s.repair(),
        }
    }

    /// The JSON form: `type` and the settings that are not at their
    /// defaults.
    fn to_value(&self) -> serde_json::Result<Value> {
        let mut v = match self {
            Strip::Light(s) => changed_fields(s.as_ref())?,
            Strip::SChannel(s) => changed_fields(s.as_ref())?,
        };
        if let Value::Object(m) = &mut v {
            m.insert("type".into(), self.kind().id().into());
        }
        Ok(v)
    }

    /// Reads the JSON form; `None` for a type this version does not know or
    /// settings it cannot read.
    fn from_value(v: &Value) -> Option<Self> {
        let mut strip = match v.get("type")?.as_str()? {
            "light" => Strip::Light(Box::new(over_defaults(v)?)),
            "s_channel" => Strip::SChannel(Box::new(over_defaults(v)?)),
            _ => return None,
        };
        strip.repair();
        Some(strip)
    }
}

impl Serialize for Strip {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_value()
            .map_err(serde::ser::Error::custom)?
            .serialize(s)
    }
}

/// Reads an optional strip. An unreadable or unknown one is left out rather
/// than refusing the whole show, like an invalid color.
pub(crate) fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Strip>, D::Error> {
    Ok(Strip::from_value(&Value::deserialize(d)?))
}

/// `s` as JSON without the fields that equal the defaults.
fn changed_fields<T: Serialize + Default>(s: &T) -> serde_json::Result<Value> {
    let mut v = serde_json::to_value(s)?;
    prune(&mut v, &serde_json::to_value(T::default())?);
    Ok(v)
}

fn prune(v: &mut Value, default: &Value) {
    if let (Value::Object(v), Value::Object(d)) = (v, default) {
        v.retain(|key, value| match d.get(key) {
            Some(default) if value == default => false,
            Some(default) => {
                prune(value, default);
                true
            }
            None => true,
        });
    }
}

/// The defaults of `T` with the fields in `v` put over them.
fn over_defaults<T: Serialize + DeserializeOwned + Default>(v: &Value) -> Option<T> {
    let mut all = serde_json::to_value(T::default()).ok()?;
    merge(&mut all, v);
    serde_json::from_value(all).ok()
}

fn merge(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(into), Value::Object(from)) => {
            for (key, value) in from {
                // Fields this version does not know are ignored.
                if let Some(slot) = into.get_mut(key) {
                    merge(slot, value);
                }
            }
        }
        (into, from) => *into = from.clone(),
    }
}

/// Clamps `v` to `min..=max` and rounds it to 1/`per`; a non-finite value
/// becomes `default`.
fn clean(v: &mut f64, (min, max): (f64, f64), per: f64, default: f64) {
    if !v.is_finite() {
        *v = default;
        return;
    }
    let r = ((v.clamp(min, max) * per).round() / per).clamp(min, max);
    // No negative zero in files.
    *v = if r == 0.0 { 0.0 } else { r };
}

/// [`clean`] in steps of 0.1 (dB, Hz, ms, %).
fn tenth(v: &mut f64, range: (f64, f64), default: f64) {
    clean(v, range, 10.0, default);
}

/// [`clean`] in steps of 0.01 (Q, ratio, resonance, seconds).
fn hundredth(v: &mut f64, range: (f64, f64), default: f64) {
    clean(v, range, 100.0, default);
}

// ------------------------------------------------------------------ Light

/// Largest boost or cut of a Light EQ band, in dB.
pub const LIGHT_EQ_DB: f64 = 15.0;
/// Range of the Light high-pass filter, in Hz.
pub const LIGHT_HPF_HZ: (f64, f64) = (16.0, 350.0);
/// Range of the Light low-pass filter, in Hz.
pub const LIGHT_LPF_HZ: (f64, f64) = (3000.0, 22_000.0);

/// The Light strip: high- and low-pass filters, a four-band EQ, a
/// compressor/limiter and an expander/gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightStrip {
    /// Off: bypassed, the settings are kept.
    pub on: bool,
    /// High-pass filter, 18 dB/oct; `None`: out.
    pub hpf_hz: Option<f64>,
    /// Low-pass filter, 12 dB/oct; `None`: out.
    pub lpf_hz: Option<f64>,
    /// The EQ and the filters are in.
    pub eq_on: bool,
    /// High band, 1.5–16 kHz.
    pub hf: LightShelf,
    /// High-mid band, 600 Hz–7 kHz.
    pub hmf: LightBell,
    /// Low-mid band, 200 Hz–2.5 kHz.
    pub lmf: LightBell,
    /// Low band, 30–450 Hz.
    pub lf: LightShelf,
    /// Compressor/limiter.
    pub comp: LightComp,
    /// Expander/gate.
    pub gate: LightGate,
    /// The dynamics come before the EQ; off: after it.
    pub dyn_first: bool,
    /// The filters come ahead of the dynamics, whatever the place of the EQ.
    pub filters_to_dyn: bool,
    /// The EQ shapes what the dynamics listen to instead of the sound
    /// (de-essing).
    pub eq_to_sidechain: bool,
    /// Output gain in dB, ±24.
    pub output_db: f64,
}

/// A Light high or low band: a shelf, or a bell.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightShelf {
    /// Gain in dB, ±[`LIGHT_EQ_DB`].
    pub gain_db: f64,
    /// Frequency in Hz.
    pub freq_hz: f64,
    /// A bell instead of a shelf.
    pub bell: bool,
}

/// A Light mid band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightBell {
    /// Gain in dB, ±[`LIGHT_EQ_DB`].
    pub gain_db: f64,
    /// Frequency in Hz.
    pub freq_hz: f64,
    /// Q, 0.1 (wide) to 3.5 (narrow).
    pub q: f64,
}

/// The Light compressor/limiter, with automatic make-up gain.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightComp {
    /// In use. At the default ratio of 1 it changes nothing.
    pub on: bool,
    /// Threshold in dBFS, −38 to −8.
    pub threshold_db: f64,
    /// Ratio, 1 to [`STRIP_RATIO_INF`] (∞:1).
    pub ratio: f64,
    /// Release in seconds, 0.1 to 4.
    pub release_s: f64,
    /// Fast attack.
    pub fast: bool,
}

/// The Light expander/gate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightGate {
    /// In use. At the default range of 0 dB it changes nothing.
    pub on: bool,
    /// Threshold in dBFS, −48 to −8.
    pub threshold_db: f64,
    /// Most reduction in dB, 0 to 40.
    pub range_db: f64,
    /// Release in seconds, 0.1 to 4.
    pub release_s: f64,
    /// Fast attack.
    pub fast: bool,
    /// A gate; off: a gentler expander.
    pub gate: bool,
}

impl Default for LightStrip {
    fn default() -> Self {
        let shelf = |freq_hz| LightShelf {
            gain_db: 0.0,
            freq_hz,
            bell: false,
        };
        let bell = |freq_hz| LightBell {
            gain_db: 0.0,
            freq_hz,
            q: 1.0,
        };
        LightStrip {
            on: true,
            hpf_hz: None,
            lpf_hz: None,
            eq_on: true,
            hf: shelf(8000.0),
            hmf: bell(2500.0),
            lmf: bell(600.0),
            lf: shelf(100.0),
            comp: LightComp {
                on: true,
                threshold_db: -8.0,
                ratio: 1.0,
                release_s: 0.1,
                fast: false,
            },
            gate: LightGate {
                on: true,
                threshold_db: -48.0,
                range_db: 0.0,
                release_s: 0.1,
                fast: false,
                gate: false,
            },
            dyn_first: true,
            filters_to_dyn: false,
            eq_to_sidechain: false,
            output_db: 0.0,
        }
    }
}

impl LightStrip {
    /// Clamps and rounds every value.
    pub fn repair(&mut self) {
        const EQ_DB: (f64, f64) = (-LIGHT_EQ_DB, LIGHT_EQ_DB);
        const RELEASE_S: (f64, f64) = (0.1, 4.0);
        let d = LightStrip::default();
        for (f, range) in [
            (&mut self.hpf_hz, LIGHT_HPF_HZ),
            (&mut self.lpf_hz, LIGHT_LPF_HZ),
        ] {
            // A filter that is not a number is out.
            *f = f.filter(|v| v.is_finite());
            if let Some(v) = f {
                tenth(v, range, range.0);
            }
        }
        for (b, range, freq) in [
            (&mut self.hf, (1500.0, 16_000.0), d.hf.freq_hz),
            (&mut self.lf, (30.0, 450.0), d.lf.freq_hz),
        ] {
            tenth(&mut b.gain_db, EQ_DB, 0.0);
            tenth(&mut b.freq_hz, range, freq);
        }
        for (b, range, freq) in [
            (&mut self.hmf, (600.0, 7000.0), d.hmf.freq_hz),
            (&mut self.lmf, (200.0, 2500.0), d.lmf.freq_hz),
        ] {
            tenth(&mut b.gain_db, EQ_DB, 0.0);
            tenth(&mut b.freq_hz, range, freq);
            hundredth(&mut b.q, (0.1, 3.5), 1.0);
        }
        let c = &mut self.comp;
        tenth(&mut c.threshold_db, (-38.0, -8.0), d.comp.threshold_db);
        hundredth(&mut c.ratio, (1.0, STRIP_RATIO_INF), d.comp.ratio);
        hundredth(&mut c.release_s, RELEASE_S, d.comp.release_s);
        let g = &mut self.gate;
        tenth(&mut g.threshold_db, (-48.0, -8.0), d.gate.threshold_db);
        tenth(&mut g.range_db, (0.0, 40.0), d.gate.range_db);
        hundredth(&mut g.release_s, RELEASE_S, d.gate.release_s);
        tenth(&mut self.output_db, (-24.0, 24.0), 0.0);
    }
}

// -------------------------------------------------------------- S-Channel

/// An S-Channel module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SModule {
    /// Filters, Thump and saturation.
    Pre,
    /// Gate or expander.
    Gate,
    /// De-esser: two dynamic bands.
    Ds,
    /// Four-band EQ.
    Eq,
    /// Compressor.
    Comp,
}

impl SModule {
    /// The modules in their default order.
    pub const ALL: [SModule; 5] = [
        SModule::Pre,
        SModule::Gate,
        SModule::Ds,
        SModule::Eq,
        SModule::Comp,
    ];
}

/// The S-Channel strip: five modules in any order, input and output gain
/// and a limiter. Every module starts switched off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SChannelStrip {
    /// Off: bypassed, the settings are kept.
    pub on: bool,
    /// The order of the modules, each exactly once.
    pub order: [SModule; 5],
    /// Filters, Thump and saturation.
    pub pre: SPre,
    /// Gate or expander.
    pub gate: SGate,
    /// De-esser.
    pub ds: SDeEss,
    /// Four-band EQ.
    pub eq: SEq,
    /// Compressor.
    pub comp: SComp,
    /// Input gain in dB, [`STRIP_MINUS_INF_DB`] to 12.
    pub input_db: f64,
    /// Output gain in dB, [`STRIP_MINUS_INF_DB`] to 12.
    pub output_db: f64,
    /// The limiter is in.
    pub limit_on: bool,
    /// The limiter's threshold and ceiling in dBFS, −30 to 0.
    pub limit_db: f64,
}

/// The kind of saturation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SSaturation {
    /// Odd harmonics.
    Odd,
    /// Even harmonics.
    Even,
    /// Heavy clipping.
    Heavy,
    /// Crushed.
    Crush,
}

/// The Pre module.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SPre {
    /// The module is in.
    pub on: bool,
    /// High-pass filter.
    pub hp: SFilter,
    /// Low-pass filter.
    pub lp: SFilter,
    /// Thump, a wide low boost.
    pub thump_on: bool,
    /// Thump's amount: 2 or 4 dB.
    pub thump_db: f64,
    /// The saturation is in.
    pub sat_on: bool,
    /// The kind of saturation.
    pub sat_type: SSaturation,
    /// The amount of saturation, 0 to 100 %.
    pub sat_percent: f64,
}

/// A high- or low-pass filter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SFilter {
    /// The filter is in.
    pub on: bool,
    /// Corner frequency in Hz, 20 to 20,000.
    pub freq_hz: f64,
    /// Slope in dB per octave: 6, 12, 18 or 24.
    pub slope_db: u32,
    /// Resonance, 0.1 to 4; 1 is flat.
    pub resonance: f64,
}

/// The Gate module.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SGate {
    /// The module is in.
    pub on: bool,
    /// An expander instead of a gate.
    pub expander: bool,
    /// Threshold in dBFS, [`STRIP_MINUS_INF_DB`] (always open) to 0.
    pub threshold_db: f64,
    /// Most reduction in dB, −60 to 0.
    pub floor_db: f64,
    /// Separate closing threshold in dBFS, −48 to 0; used only below the
    /// threshold (0: none).
    pub close_db: f64,
    /// Attack in ms, 0.1 to 1000.
    pub attack_ms: f64,
    /// Release in ms, 1 to 10,000.
    pub release_ms: f64,
    /// The side-chain filters are in.
    pub sc_on: bool,
    /// Side-chain high-pass in Hz, 20 to 15,000.
    pub sc_hp_hz: f64,
    /// Side-chain low-pass in Hz, 20 to 15,000.
    pub sc_lp_hz: f64,
}

/// The DS (de-esser) module.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SDeEss {
    /// The module is in.
    pub on: bool,
    /// First band, for sibilance.
    pub band1: SDeEssBand,
    /// Second band, for harshness.
    pub band2: SDeEssBand,
    /// Output gain in dB, ±12.
    pub output_db: f64,
}

/// The shape of a DS band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SDeEssShape {
    /// Everything below the frequency.
    LowShelf,
    /// Around the frequency.
    Bell,
    /// Closely around the frequency.
    Narrow,
    /// Everything above the frequency.
    HighShelf,
}

/// A DS band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SDeEssBand {
    /// The band is in.
    pub on: bool,
    /// What it turns down.
    pub shape: SDeEssShape,
    /// Frequency in Hz, 20 to 20,000.
    pub freq_hz: f64,
    /// Threshold in dB, −48 to 0.
    pub threshold_db: f64,
}

/// The EQ module.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SEq {
    /// The module is in.
    pub on: bool,
    /// High band.
    pub high: SEqBand<SShelfType>,
    /// Mid band.
    pub mid: SEqBand<SBellType>,
    /// Tone band.
    pub tone: SEqBand<SBellType>,
    /// Low band.
    pub low: SEqBand<SShelfType>,
}

/// An EQ band; `T` is the kinds of curve it offers.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SEqBand<T> {
    /// The band is in.
    pub on: bool,
    /// The curve.
    #[serde(rename = "type")]
    pub kind: T,
    /// Gain in dB, ±18.
    pub gain_db: f64,
    /// Frequency in Hz, 20 to 20,000.
    pub freq_hz: f64,
    /// Q, 0.2 to 10; used by the parametric curve only.
    pub q: f64,
}

/// The curves of the high and low EQ bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SShelfType {
    /// A shelf with a resonant corner.
    Resonant,
    /// A smooth shelf.
    Shelf,
    /// A bell with its own Q.
    Parametric,
}

/// The curves of the mid and tone EQ bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SBellType {
    /// A wide bell.
    Wide,
    /// A narrow bell.
    Narrow,
    /// A bell with its own Q.
    Parametric,
}

/// The kind of compressor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SCompType {
    /// Clean and precise.
    Vca,
    /// Fast, with some grit.
    Fet,
    /// Slow and smooth.
    Opt,
    /// A soft knee.
    Soft,
}

/// The Comp module.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SComp {
    /// The module is in.
    pub on: bool,
    /// The kind of compressor.
    #[serde(rename = "type")]
    pub kind: SCompType,
    /// Threshold in dBFS, −50 to 0.
    pub threshold_db: f64,
    /// Ratio, 1 to [`STRIP_RATIO_INF`] (∞:1).
    pub ratio: f64,
    /// Attack in ms, 0.4 to 150.
    pub attack_ms: f64,
    /// Release in ms, 50 to 5000.
    pub release_ms: f64,
    /// How much of the compressed sound, 0 to 100 %.
    pub mix_percent: f64,
    /// Output gain in dB, ±12.
    pub output_db: f64,
    /// The side-chain filters are in.
    pub sc_on: bool,
    /// Side-chain high-pass filter.
    pub sc_hp: SScHighPass,
    /// Side-chain low shelf.
    pub sc_low: SScBand,
    /// Side-chain bell.
    pub sc_bell: SScBand,
}

/// The compressor's side-chain high-pass filter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SScHighPass {
    /// The filter is in.
    pub on: bool,
    /// Frequency in Hz, 20 to 20,000.
    pub freq_hz: f64,
}

/// A side-chain EQ band of the compressor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SScBand {
    /// The band is in.
    pub on: bool,
    /// Gain in dB, ±18.
    pub gain_db: f64,
    /// Frequency in Hz, 20 to 20,000.
    pub freq_hz: f64,
}

impl Default for SChannelStrip {
    fn default() -> Self {
        let filter = |freq_hz| SFilter {
            on: false,
            freq_hz,
            slope_db: 12,
            resonance: 1.0,
        };
        let ds = |shape, freq_hz| SDeEssBand {
            on: true,
            shape,
            freq_hz,
            threshold_db: 0.0,
        };
        let sc = |freq_hz| SScBand {
            on: false,
            gain_db: 0.0,
            freq_hz,
        };
        SChannelStrip {
            on: true,
            order: SModule::ALL,
            pre: SPre {
                on: false,
                hp: filter(20.0),
                lp: filter(20_000.0),
                thump_on: false,
                thump_db: 2.0,
                sat_on: false,
                sat_type: SSaturation::Odd,
                sat_percent: 0.0,
            },
            gate: SGate {
                on: false,
                expander: false,
                threshold_db: STRIP_MINUS_INF_DB,
                floor_db: -60.0,
                close_db: 0.0,
                attack_ms: 1.0,
                release_ms: 150.0,
                sc_on: false,
                sc_hp_hz: 20.0,
                sc_lp_hz: 15_000.0,
            },
            ds: SDeEss {
                on: false,
                band1: ds(SDeEssShape::HighShelf, 6000.0),
                band2: ds(SDeEssShape::Bell, 3000.0),
                output_db: 0.0,
            },
            eq: SEq {
                on: false,
                high: SEqBand::flat(SShelfType::Shelf, 8000.0),
                mid: SEqBand::flat(SBellType::Wide, 2000.0),
                tone: SEqBand::flat(SBellType::Wide, 500.0),
                low: SEqBand::flat(SShelfType::Shelf, 100.0),
            },
            comp: SComp {
                on: false,
                kind: SCompType::Vca,
                threshold_db: 0.0,
                ratio: 4.0,
                attack_ms: 10.0,
                release_ms: 200.0,
                mix_percent: 100.0,
                output_db: 0.0,
                sc_on: false,
                sc_hp: SScHighPass {
                    on: false,
                    freq_hz: 80.0,
                },
                sc_low: sc(100.0),
                sc_bell: sc(1000.0),
            },
            input_db: 0.0,
            output_db: 0.0,
            limit_on: false,
            limit_db: 0.0,
        }
    }
}

impl SChannelStrip {
    /// Clamps and rounds every value; an order that does not list each
    /// module once becomes the default order.
    pub fn repair(&mut self) {
        const HZ: (f64, f64) = (20.0, 20_000.0);
        const SC_HZ: (f64, f64) = (20.0, 15_000.0);
        const TRIM_DB: (f64, f64) = (-12.0, 12.0);
        const FADER_DB: (f64, f64) = (STRIP_MINUS_INF_DB, 12.0);
        let d = SChannelStrip::default();
        if !SModule::ALL.iter().all(|m| self.order.contains(m)) {
            self.order = d.order;
        }

        let p = &mut self.pre;
        for (f, d) in [(&mut p.hp, &d.pre.hp), (&mut p.lp, &d.pre.lp)] {
            tenth(&mut f.freq_hz, HZ, d.freq_hz);
            // The nearest of 6, 12, 18 and 24.
            f.slope_db = (f.slope_db.clamp(6, 24) + 3) / 6 * 6;
            hundredth(&mut f.resonance, (0.1, 4.0), d.resonance);
        }
        p.thump_db = if p.thump_db > 3.0 { 4.0 } else { 2.0 };
        tenth(&mut p.sat_percent, (0.0, 100.0), d.pre.sat_percent);

        let g = &mut self.gate;
        let open = (STRIP_MINUS_INF_DB, 0.0);
        tenth(&mut g.threshold_db, open, d.gate.threshold_db);
        tenth(&mut g.floor_db, (-60.0, 0.0), d.gate.floor_db);
        tenth(&mut g.close_db, (-48.0, 0.0), d.gate.close_db);
        tenth(&mut g.attack_ms, (0.1, 1000.0), d.gate.attack_ms);
        tenth(&mut g.release_ms, (1.0, 10_000.0), d.gate.release_ms);
        tenth(&mut g.sc_hp_hz, SC_HZ, d.gate.sc_hp_hz);
        tenth(&mut g.sc_lp_hz, SC_HZ, d.gate.sc_lp_hz);

        let ds = &mut self.ds;
        for (b, d) in [(&mut ds.band1, &d.ds.band1), (&mut ds.band2, &d.ds.band2)] {
            tenth(&mut b.freq_hz, HZ, d.freq_hz);
            tenth(&mut b.threshold_db, (-48.0, 0.0), d.threshold_db);
        }
        tenth(&mut ds.output_db, TRIM_DB, 0.0);

        self.eq.high.repair(d.eq.high.freq_hz);
        self.eq.mid.repair(d.eq.mid.freq_hz);
        self.eq.tone.repair(d.eq.tone.freq_hz);
        self.eq.low.repair(d.eq.low.freq_hz);

        let c = &mut self.comp;
        tenth(&mut c.threshold_db, (-50.0, 0.0), d.comp.threshold_db);
        hundredth(&mut c.ratio, (1.0, STRIP_RATIO_INF), d.comp.ratio);
        tenth(&mut c.attack_ms, (0.4, 150.0), d.comp.attack_ms);
        tenth(&mut c.release_ms, (50.0, 5000.0), d.comp.release_ms);
        tenth(&mut c.mix_percent, (0.0, 100.0), d.comp.mix_percent);
        tenth(&mut c.output_db, TRIM_DB, 0.0);
        tenth(&mut c.sc_hp.freq_hz, HZ, d.comp.sc_hp.freq_hz);
        for (b, d) in [
            (&mut c.sc_low, &d.comp.sc_low),
            (&mut c.sc_bell, &d.comp.sc_bell),
        ] {
            tenth(&mut b.gain_db, (-18.0, 18.0), 0.0);
            tenth(&mut b.freq_hz, HZ, d.freq_hz);
        }

        tenth(&mut self.input_db, FADER_DB, 0.0);
        tenth(&mut self.output_db, FADER_DB, 0.0);
        tenth(&mut self.limit_db, (-30.0, 0.0), 0.0);
    }
}

impl<T> SEqBand<T> {
    fn flat(kind: T, freq_hz: f64) -> Self {
        SEqBand {
            on: true,
            kind,
            gain_db: 0.0,
            freq_hz,
            q: 1.0,
        }
    }

    fn repair(&mut self, freq_hz: f64) {
        tenth(&mut self.gain_db, (-18.0, 18.0), 0.0);
        tenth(&mut self.freq_hz, (20.0, 20_000.0), freq_hz);
        hundredth(&mut self.q, (0.2, 10.0), 1.0);
    }
}
