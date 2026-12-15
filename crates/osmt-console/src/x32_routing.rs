// SPDX-License-Identifier: GPL-3.0-or-later

//! Which X32/M32 channel strip feeds each card output (v0.9, FR-28,
//! FR-41).
//!
//! An X32 routes its card outputs (X-USB, X-LIVE, Dante…) separately from
//! its channel strips:
//!
//! - **Strips.** Strip S mixes its source `/ch/SS/config/source`: In 1–32,
//!   Aux 1–6, USB, FX or a bus. In 1–32 come in blocks of 8 from
//!   `/config/routing/IN/1-8`…`25-32` (local inputs, AES50 A/B, card
//!   inputs or User Ins), or from the `/config/routing/PLAY/…` blocks when
//!   `/config/routing/routswitch` is 1 (playback). User In K is the input
//!   `/config/userrout/in/KK` names.
//! - **Card outputs.** Card outputs 1–32 come in blocks of 8 from
//!   `/config/routing/CARD/1-8`…`25-32`: inputs, User Ins, Outputs 1–16,
//!   P16 1–16, Aux outputs 1–6 / Monitor, Aux In 1–6 / talkback, or User
//!   Outs. An output's source is `/outputs/main|p16|aux/NN/src`, which can
//!   be a strip's **direct out**; User Out K is `/config/userrout/out/KK`.
//!
//! So the strip a recorded track belongs to is: the strip whose direct out
//! the card output carries; else the strip whose source is the same
//! physical input; else none. Several strips on one input: the user picks.
//! A play track on channel N plays into card input N: its strip is the one
//! whose source is card input N.
//!
//! Only read queries from [`X32Query`] are sent. Addresses and value
//! tables are from Patrick-Gilles Maillot's *Unofficial X32/M32 OSC Remote
//! Protocol* v4.06 (console firmware 4.0 and later). Older firmware has no
//! User In/Out and is refused. Not handled: `/config/routing/IN/AUX` (a
//! strip on Aux k is taken to mix Aux In k, the default), aux strips
//! (`/auxin`) and the AES50 outputs. Experimental until confirmed on a
//! real X32 or M32.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::time::Duration;

use osmt_core::{ConsoleKind, ConsoleSettings, ShowConfig};
use rosc::OscType;

use crate::osc::{int_arg, OscLink, X32Query, X32_CHANNELS};
use crate::read::resolve_address;
use crate::routing::{RoutePlan, UsbMatch, UsbStrip};
use crate::ConsoleError;

/// Card outputs (and inputs) on an X32/M32.
pub const X32_CARD_OUTPUTS: u32 = 32;
/// User Ins on an X32/M32 (firmware 4.0+).
pub const X32_USER_INS: u32 = 32;
/// User Outs on an X32/M32 (firmware 4.0+).
pub const X32_USER_OUTS: u32 = 48;
/// Outputs 1–16 (`/outputs/main`) and P16 outputs 1–16 (`/outputs/p16`).
pub const X32_OUTPUTS: u32 = 16;
/// Aux outputs 1–6 (`/outputs/aux`).
pub const X32_AUX_OUTPUTS: u32 = 6;
/// Routing blocks of 8 for In 1–32 and card outputs 1–32.
pub const X32_ROUTING_BLOCKS: u32 = 4;

/// A physical input on an X32/M32.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum X32Input {
    /// Local input 1–32.
    Local(u32),
    /// AES50 A input 1–48.
    AesA(u32),
    /// AES50 B input 1–48.
    AesB(u32),
    /// Card input 1–32 (from the computer or the network).
    Card(u32),
    /// Aux input 1–6.
    AuxIn(u32),
    /// Talkback: 1 internal, 2 external.
    Talkback(u32),
}

impl X32Input {
    /// The input as the X32 shows it, e.g. `Local 5`, `AES50-A 12`.
    pub fn label(self) -> String {
        match self {
            X32Input::Local(n) => format!("Local {n}"),
            X32Input::AesA(n) => format!("AES50-A {n}"),
            X32Input::AesB(n) => format!("AES50-B {n}"),
            X32Input::Card(n) => format!("Card In {n}"),
            X32Input::AuxIn(n) => format!("Aux In {n}"),
            X32Input::Talkback(1) => "TB internal".to_owned(),
            X32Input::Talkback(_) => "TB external".to_owned(),
        }
    }
}

/// What one routing slot carries, one step back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X32Tap {
    /// Nothing.
    Off,
    /// A physical input.
    Input(X32Input),
    /// User In 1–32.
    UserIn(u32),
    /// User Out 1–48.
    UserOut(u32),
    /// Output 1–16 (`/outputs/main`).
    Output(u32),
    /// P16 output 1–16 (`/outputs/p16`).
    P16(u32),
    /// Aux output 1–6 (`/outputs/aux`).
    AuxOut(u32),
    /// Monitor L or R.
    Monitor,
}

/// An output's source (`/outputs/…/NN/src`, 0–76).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum X32OutputSource {
    /// Nothing.
    Off,
    /// The direct out of channel strip 1–32.
    DirectOut(u32),
    /// A mix, a bus, an aux or FX direct out, the monitor or talkback.
    Other(String),
}

/// A channel strip's source (`/ch/NN/config/source`, 0–64).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum X32StripSource {
    /// Nothing.
    Off,
    /// In 1–32 (routed by the input blocks).
    In(u32),
    /// Aux 1–6.
    Aux(u32),
    /// USB player, FX return or bus: no recorder input.
    Other(String),
}

/// Input slot in a block of 8: `base + slot + 1`.
fn nth(base: i32, slot: u32) -> u32 {
    (base as u32) * 8 + slot + 1
}

/// Decodes an input block (`/config/routing/IN/…` or `PLAY/…`, 0–23:
/// AN1-8…AN25-32, A1-8…A41-48, B1-8…B41-48, CARD1-8…CARD25-32,
/// UIN1-8…UIN25-32) for slot 0–7 in the block.
pub fn input_block_tap(v: i32, slot: u32) -> Option<X32Tap> {
    Some(match v {
        0..=3 => X32Tap::Input(X32Input::Local(nth(v, slot))),
        4..=9 => X32Tap::Input(X32Input::AesA(nth(v - 4, slot))),
        10..=15 => X32Tap::Input(X32Input::AesB(nth(v - 10, slot))),
        16..=19 => X32Tap::Input(X32Input::Card(nth(v - 16, slot))),
        20..=23 => X32Tap::UserIn(nth(v - 20, slot)),
        _ => return None,
    })
}

/// Decodes a card output block (`/config/routing/CARD/…`, 0–35: AN, A, B
/// and CARD blocks as for inputs, OUT1-8, OUT9-16, P16 1-8, P16 9-16,
/// AUX1-6/Mon, AuxIN1-6/TB, UOUT1-8…UOUT41-48, UIN1-8…UIN25-32) for slot
/// 0–7 in the block.
pub fn card_block_tap(v: i32, slot: u32) -> Option<X32Tap> {
    Some(match v {
        0..=19 => return input_block_tap(v, slot),
        20 | 21 => X32Tap::Output(nth(v - 20, slot)),
        22 | 23 => X32Tap::P16(nth(v - 22, slot)),
        24 if slot < 6 => X32Tap::AuxOut(slot + 1),
        24 => X32Tap::Monitor,
        25 if slot < 6 => X32Tap::Input(X32Input::AuxIn(slot + 1)),
        25 => X32Tap::Input(X32Input::Talkback(slot - 5)),
        26..=31 => X32Tap::UserOut(nth(v - 26, slot)),
        32..=35 => X32Tap::UserIn(nth(v - 32, slot)),
        _ => return None,
    })
}

/// Decodes `/config/userrout/in/KK` (0–168) and the first 169 values of
/// `/config/userrout/out/KK`: off, Local 1–32, AES50 A 1–48, AES50 B 1–48,
/// Card 1–32, Aux In 1–6, talkback internal and external.
fn input_value(v: i32) -> Option<X32Tap> {
    let n = |base: i32| (v - base) as u32 + 1;
    Some(match v {
        0 => X32Tap::Off,
        1..=32 => X32Tap::Input(X32Input::Local(n(1))),
        33..=80 => X32Tap::Input(X32Input::AesA(n(33))),
        81..=128 => X32Tap::Input(X32Input::AesB(n(81))),
        129..=160 => X32Tap::Input(X32Input::Card(n(129))),
        161..=166 => X32Tap::Input(X32Input::AuxIn(n(161))),
        167 | 168 => X32Tap::Input(X32Input::Talkback(n(167))),
        _ => return None,
    })
}

/// Decodes `/config/userrout/in/KK` (0–168).
pub fn user_in_tap(v: i32) -> Option<X32Tap> {
    input_value(v)
}

/// Decodes `/config/userrout/out/KK` (0–208): the inputs as for User Ins,
/// then Outputs 1–16, P16 1–16, Aux 1–6, Monitor L and R.
pub fn user_out_tap(v: i32) -> Option<X32Tap> {
    let n = |base: i32| (v - base) as u32 + 1;
    Some(match v {
        0..=168 => return input_value(v),
        169..=184 => X32Tap::Output(n(169)),
        185..=200 => X32Tap::P16(n(185)),
        201..=206 => X32Tap::AuxOut(n(201)),
        207 | 208 => X32Tap::Monitor,
        _ => return None,
    })
}

/// Decodes `/outputs/…/NN/src` (0–76): off, Main L, Main R, M/C, MixBus
/// 1–16, Matrix 1–6, DirectOut Ch 1–32, DirectOut Aux 1–8, DirectOut FX
/// 1L–4R, Monitor L, Monitor R, Talkback.
pub fn output_source(v: i32) -> Option<X32OutputSource> {
    let n = |base: i32| v - base + 1;
    let other = |s: String| X32OutputSource::Other(s);
    Some(match v {
        0 => X32OutputSource::Off,
        1 => other("Main L".into()),
        2 => other("Main R".into()),
        3 => other("M/C".into()),
        4..=19 => other(format!("MixBus {}", n(4))),
        20..=25 => other(format!("Matrix {}", n(20))),
        26..=57 => X32OutputSource::DirectOut(n(26) as u32),
        58..=65 => other(format!("Aux {} direct out", n(58))),
        66..=73 => {
            let i = v - 66;
            let side = if i % 2 == 0 { 'L' } else { 'R' };
            other(format!("FX {}{side} direct out", i / 2 + 1))
        }
        74 => other("Monitor L".into()),
        75 => other("Monitor R".into()),
        76 => other("Talkback".into()),
        _ => return None,
    })
}

/// Decodes `/ch/NN/config/source` (0–64): off, In 1–32, Aux 1–6, USB L,
/// USB R, FX 1L–4R, Bus 1–16.
pub fn strip_source(v: i32) -> Option<X32StripSource> {
    let n = |base: i32| (v - base) as u32 + 1;
    Some(match v {
        0 => X32StripSource::Off,
        1..=32 => X32StripSource::In(n(1)),
        33..=38 => X32StripSource::Aux(n(33)),
        39 => X32StripSource::Other("USB L".into()),
        40 => X32StripSource::Other("USB R".into()),
        41..=48 => {
            let i = v - 41;
            let side = if i % 2 == 0 { 'L' } else { 'R' };
            X32StripSource::Other(format!("FX {}{side}", i / 2 + 1))
        }
        49..=64 => X32StripSource::Other(format!("Bus {}", n(49))),
        _ => return None,
    })
}

/// What was read from an X32/M32's routing: the raw values, by query.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct X32Routing {
    /// Model from `/info` (e.g. `X32`, `M32`).
    pub model: Option<String>,
    /// Firmware from `/info` (e.g. `4.06`).
    pub firmware: Option<String>,
    /// `/config/routing/routswitch` is on playback: In 1–32 come from the
    /// PLAY blocks.
    pub playback: bool,
    /// The input blocks In 1-8…25-32 in use (IN, or PLAY on playback);
    /// `None`: no answer.
    pub inputs: Vec<Option<i32>>,
    /// Card output blocks 1-8…25-32 (`None`: no answer).
    pub card: Vec<Option<i32>>,
    /// Channel strips 1–32: their source value (`None`: no answer).
    pub strips: Vec<Option<i32>>,
    /// The User Ins that were needed: their value.
    pub user_in: BTreeMap<u32, i32>,
    /// The User Outs that were needed: their value.
    pub user_out: BTreeMap<u32, i32>,
    /// The Outputs 1–16 that were needed: their source value.
    pub outputs: BTreeMap<u32, i32>,
    /// The P16 outputs that were needed: their source value.
    pub p16: BTreeMap<u32, i32>,
    /// The Aux outputs that were needed: their source value.
    pub aux_out: BTreeMap<u32, i32>,
}

/// Where a card output's signal ends up: a physical input, a strip's
/// direct out, something on no strip, or unknown.
enum Traced {
    Input(X32Input),
    DirectOut(u32),
    NoStrip,
    Unknown,
}

impl X32Routing {
    /// The physical input a User In takes; `Err` when it did not answer.
    fn user_in(&self, k: u32) -> Result<Option<X32Input>, ()> {
        match self.user_in.get(&k).and_then(|v| user_in_tap(*v)) {
            Some(X32Tap::Input(i)) => Ok(Some(i)),
            Some(_) => Ok(None),
            None => Err(()),
        }
    }

    /// The physical input that feeds In `k` (1–32); `Err` when unknown.
    fn in_input(&self, k: u32) -> Result<Option<X32Input>, ()> {
        let b = ((k - 1) / 8) as usize;
        let v = self.inputs.get(b).copied().flatten().ok_or(())?;
        match input_block_tap(v, (k - 1) % 8).ok_or(())? {
            X32Tap::Input(i) => Ok(Some(i)),
            X32Tap::UserIn(u) => self.user_in(u),
            _ => Ok(None),
        }
    }

    /// The physical input strip `s` (1–32) mixes, if any is known.
    fn strip_input(&self, s: u32) -> Option<X32Input> {
        let v = self.strips.get(s as usize - 1).copied().flatten()?;
        match strip_source(v)? {
            X32StripSource::In(k) => self.in_input(k).ok().flatten(),
            X32StripSource::Aux(k) => Some(X32Input::AuxIn(k)),
            _ => None,
        }
    }

    /// The strips that mix `input`: none, one, or several.
    fn strips_using(&self, input: X32Input) -> UsbStrip {
        if self.strips.iter().all(Option::is_none) {
            return UsbStrip::Unknown;
        }
        let users: Vec<u32> = (1..=self.strips.len() as u32)
            .filter(|&s| self.strip_input(s) == Some(input))
            .collect();
        match users.as_slice() {
            [] => UsbStrip::NoStrip,
            [one] => UsbStrip::Strip(*one),
            _ => UsbStrip::Ambiguous(users),
        }
    }

    /// Follows an output's source value one more step.
    fn output(&self, map: &BTreeMap<u32, i32>, k: u32, label: &mut String) -> Traced {
        let Some(src) = map.get(&k).and_then(|v| output_source(*v)) else {
            return Traced::Unknown;
        };
        match src {
            X32OutputSource::Off => {
                label.push_str(" → off");
                Traced::NoStrip
            }
            X32OutputSource::DirectOut(c) => {
                label.push_str(&format!(" → Ch {c} direct out"));
                Traced::DirectOut(c)
            }
            X32OutputSource::Other(s) => {
                label.push_str(&format!(" → {s}"));
                Traced::NoStrip
            }
        }
    }

    /// Follows a tap back to an input or a direct out, adding each step to
    /// `label`.
    fn trace(&self, tap: X32Tap, label: &mut String, depth: u32) -> Traced {
        let mut step = |s: String| {
            if !label.is_empty() {
                label.push_str(" → ");
            }
            label.push_str(&s);
        };
        match tap {
            X32Tap::Off => {
                step("off".into());
                Traced::NoStrip
            }
            X32Tap::Input(i) => {
                step(i.label());
                Traced::Input(i)
            }
            X32Tap::Monitor => {
                step("Monitor".into());
                Traced::NoStrip
            }
            X32Tap::UserIn(u) => {
                step(format!("User In {u}"));
                match self.user_in.get(&u).and_then(|v| user_in_tap(*v)) {
                    Some(t) if depth == 0 => self.trace(t, label, 1),
                    _ => Traced::Unknown,
                }
            }
            X32Tap::UserOut(u) => {
                step(format!("User Out {u}"));
                match self.user_out.get(&u).and_then(|v| user_out_tap(*v)) {
                    Some(t) if depth == 0 => self.trace(t, label, 1),
                    _ => Traced::Unknown,
                }
            }
            X32Tap::Output(k) => {
                step(format!("Out {k}"));
                self.output(&self.outputs, k, label)
            }
            X32Tap::P16(k) => {
                step(format!("P16 {k}"));
                self.output(&self.p16, k, label)
            }
            X32Tap::AuxOut(k) => {
                step(format!("Aux Out {k}"));
                self.output(&self.aux_out, k, label)
            }
        }
    }

    /// The tap card output `n` (1–32) carries, if its block answered.
    fn card_tap(&self, n: u32) -> Option<X32Tap> {
        let v = self.card.get(((n - 1) / 8) as usize).copied().flatten()?;
        card_block_tap(v, (n - 1) % 8)
    }

    /// The strip each card output comes from (see the module docs).
    pub fn matches(&self) -> Vec<UsbMatch> {
        (1..=X32_CARD_OUTPUTS)
            .map(|usb| {
                let Some(tap) = self.card_tap(usb) else {
                    return UsbMatch {
                        usb,
                        source: "no answer".to_owned(),
                        strip: UsbStrip::Unknown,
                    };
                };
                let mut source = String::new();
                let strip = match self.trace(tap, &mut source, 0) {
                    Traced::Input(i) => self.strips_using(i),
                    Traced::DirectOut(c) => UsbStrip::Strip(c),
                    Traced::NoStrip => UsbStrip::NoStrip,
                    Traced::Unknown => UsbStrip::Unknown,
                };
                UsbMatch { usb, source, strip }
            })
            .collect()
    }

    /// The strip each card *input* (from the computer) goes to: the strip a
    /// play track plays into.
    pub fn input_matches(&self) -> Vec<UsbMatch> {
        (1..=X32_CARD_OUTPUTS)
            .map(|usb| {
                let input = X32Input::Card(usb);
                UsbMatch {
                    usb,
                    source: input.label(),
                    strip: self.strips_using(input),
                }
            })
            .collect()
    }

    /// What this routing changes in `show` ([`RoutePlan::new`]).
    pub fn plan(&self, show: &ShowConfig) -> RoutePlan {
        RoutePlan::new(show, &self.matches(), &self.input_matches())
    }
}

/// The firmware's major version from `/info`'s `4.06` or `V4.06`.
fn firmware_major(fw: &str) -> Option<u32> {
    let fw = fw.trim().trim_start_matches(['V', 'v']);
    fw.split('.').next()?.trim().parse().ok()
}

/// Reads the routing of the X32/M32 in `console`: the card output blocks,
/// every channel strip's source, the input blocks, and the User Ins, User
/// Outs and outputs they use. Blocking: run it on a background thread.
/// `timeout` is the wait for each reply; `progress(done, total)` returning
/// `false` cancels. Only read queries from [`X32Query`] are sent. Firmware
/// before 4.0 is refused.
pub fn read_x32_routing(
    console: &ConsoleSettings,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<X32Routing, ConsoleError> {
    if console.kind != ConsoleKind::X32 {
        return Err(ConsoleError::NotSupported(format!(
            "this reads a Behringer X32 or Midas M32, not {}",
            console.kind.label()
        )));
    }
    let addr = resolve_address(console.kind, &console.address)?;
    tracing::info!("reading the X32 routing at {addr}");
    read_routing(addr, timeout, progress)
}

/// Asks each value once (twice for the first of a kind); a kind whose
/// first value never answers is not asked again.
struct Asker<'a> {
    link: OscLink,
    dead: BTreeSet<&'static str>,
    seen: BTreeSet<&'static str>,
    done: usize,
    total: usize,
    progress: &'a mut dyn FnMut(usize, usize) -> bool,
}

impl Asker<'_> {
    fn tick(&mut self) -> Result<(), ConsoleError> {
        self.done += 1;
        if (self.progress)(self.done.min(self.total), self.total) {
            Ok(())
        } else {
            Err(ConsoleError::Cancelled)
        }
    }

    fn raw(
        &mut self,
        kind: &'static str,
        q: X32Query,
    ) -> Result<Option<Vec<OscType>>, ConsoleError> {
        if self.dead.contains(kind) {
            return Ok(None);
        }
        let first = self.seen.insert(kind);
        let r = self
            .link
            .ask_tries(&q.address(), if first { 2 } else { 1 })?;
        if r.is_none() && first {
            self.dead.insert(kind);
        }
        Ok(r)
    }

    fn int(&mut self, kind: &'static str, q: X32Query) -> Result<Option<i32>, ConsoleError> {
        Ok(self.raw(kind, q)?.and_then(|a| int_arg(&a)))
    }

    /// Asks `query(k)` for each of `wanted`, into `map`.
    fn each(
        &mut self,
        kind: &'static str,
        wanted: &BTreeSet<u32>,
        query: fn(u32) -> X32Query,
        map: &mut BTreeMap<u32, i32>,
    ) -> Result<(), ConsoleError> {
        for &k in wanted {
            if let Some(v) = self.int(kind, query(k))? {
                map.insert(k, v);
            }
            self.tick()?;
        }
        Ok(())
    }
}

fn read_routing(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<X32Routing, ConsoleError> {
    let blocks = X32_ROUTING_BLOCKS as usize;
    let mut a = Asker {
        link: OscLink::open(addr, timeout)?,
        dead: BTreeSet::new(),
        seen: BTreeSet::new(),
        done: 0,
        total: 2 + 2 * blocks + X32_CHANNELS as usize,
        progress,
    };
    let mut r = X32Routing::default();
    let info = a
        .raw("info", X32Query::Info)?
        .ok_or_else(|| a.link.no_reply())?;
    let text = |i: usize| match info.get(i) {
        Some(OscType::String(s)) => Some(s.trim().to_owned()),
        _ => None,
    };
    r.model = text(2);
    r.firmware = text(3);
    if let Some(major) = r.firmware.as_deref().and_then(firmware_major) {
        if major < 4 {
            return Err(ConsoleError::NotSupported(format!(
                "reading the X32 routing needs console firmware 4.0 or later (this console has {})",
                r.firmware.as_deref().unwrap_or("?")
            )));
        }
    }
    a.tick()?;
    r.playback = a.int("switch", X32Query::RoutingSwitch)? == Some(1);
    a.tick()?;
    for b in 0..X32_ROUTING_BLOCKS {
        let v = if r.playback {
            a.int("play", X32Query::PlayBlock(b))?
        } else {
            a.int("in", X32Query::InputBlock(b))?
        };
        r.inputs.push(v);
        a.tick()?;
    }
    for b in 0..X32_ROUTING_BLOCKS {
        r.card.push(a.int("card", X32Query::CardBlock(b))?);
        a.tick()?;
    }
    if r.card.iter().all(Option::is_none) {
        return Err(a.link.no_reply());
    }
    for s in 1..=X32_CHANNELS {
        r.strips.push(a.int("source", X32Query::ChannelSource(s))?);
        a.tick()?;
    }

    // What the card outputs and input blocks lead to, read only as needed.
    let mut user_in = BTreeSet::new();
    let mut user_out = BTreeSet::new();
    let mut outs: [BTreeSet<u32>; 3] = Default::default();
    let mut want = |t: X32Tap, user_in: &mut BTreeSet<u32>, user_out: &mut BTreeSet<u32>| match t {
        X32Tap::UserIn(k) => {
            user_in.insert(k);
        }
        X32Tap::UserOut(k) => {
            user_out.insert(k);
        }
        X32Tap::Output(k) => {
            outs[0].insert(k);
        }
        X32Tap::P16(k) => {
            outs[1].insert(k);
        }
        X32Tap::AuxOut(k) => {
            outs[2].insert(k);
        }
        X32Tap::Off | X32Tap::Input(_) | X32Tap::Monitor => {}
    };
    for n in 1..=X32_CARD_OUTPUTS {
        if let Some(t) = r.card_tap(n) {
            want(t, &mut user_in, &mut user_out);
        }
    }
    for k in 1..=X32_CHANNELS {
        let b = ((k - 1) / 8) as usize;
        if let Some(t) = r
            .inputs
            .get(b)
            .copied()
            .flatten()
            .and_then(|v| input_block_tap(v, (k - 1) % 8))
        {
            want(t, &mut user_in, &mut user_out);
        }
    }
    a.total += user_out.len();
    let mut map = BTreeMap::new();
    a.each("userout", &user_out, X32Query::UserOut, &mut map)?;
    for v in map.values() {
        if let Some(t) = user_out_tap(*v) {
            want(t, &mut user_in, &mut user_out);
        }
    }
    r.user_out = map;
    a.total += user_in.len() + outs.iter().map(BTreeSet::len).sum::<usize>();
    a.each("userin", &user_in, X32Query::UserIn, &mut r.user_in)?;
    a.each("out", &outs[0], X32Query::OutputSource, &mut r.outputs)?;
    a.each("p16", &outs[1], X32Query::P16Source, &mut r.p16)?;
    a.each("aux", &outs[2], X32Query::AuxOutSource, &mut r.aux_out)?;
    (a.progress)(a.total, a.total);
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_tables_decode() {
        use X32Input::*;
        use X32Tap::*;
        assert_eq!(input_block_tap(0, 0), Some(Input(Local(1))));
        assert_eq!(input_block_tap(3, 7), Some(Input(Local(32))));
        assert_eq!(input_block_tap(4, 0), Some(Input(AesA(1))));
        assert_eq!(input_block_tap(9, 7), Some(Input(AesA(48))));
        assert_eq!(input_block_tap(10, 2), Some(Input(AesB(3))));
        assert_eq!(input_block_tap(19, 7), Some(Input(Card(32))));
        assert_eq!(input_block_tap(20, 0), Some(UserIn(1)));
        assert_eq!(input_block_tap(23, 7), Some(UserIn(32)));
        assert_eq!(input_block_tap(24, 0), None);

        assert_eq!(card_block_tap(16, 0), Some(Input(Card(1))));
        assert_eq!(card_block_tap(21, 0), Some(Output(9)));
        assert_eq!(card_block_tap(23, 7), Some(P16(16)));
        assert_eq!(card_block_tap(24, 5), Some(AuxOut(6)));
        assert_eq!(card_block_tap(24, 6), Some(Monitor));
        assert_eq!(card_block_tap(25, 0), Some(Input(AuxIn(1))));
        assert_eq!(card_block_tap(25, 7), Some(Input(Talkback(2))));
        assert_eq!(card_block_tap(26, 0), Some(UserOut(1)));
        assert_eq!(card_block_tap(31, 7), Some(UserOut(48)));
        assert_eq!(card_block_tap(35, 7), Some(UserIn(32)));
        assert_eq!(card_block_tap(36, 0), None);

        assert_eq!(user_in_tap(0), Some(Off));
        assert_eq!(user_in_tap(32), Some(Input(Local(32))));
        assert_eq!(user_in_tap(80), Some(Input(AesA(48))));
        assert_eq!(user_in_tap(81), Some(Input(AesB(1))));
        assert_eq!(user_in_tap(160), Some(Input(Card(32))));
        assert_eq!(user_in_tap(166), Some(Input(AuxIn(6))));
        assert_eq!(user_in_tap(168), Some(Input(Talkback(2))));
        assert_eq!(user_in_tap(169), None);
        assert_eq!(user_out_tap(169), Some(Output(1)));
        assert_eq!(user_out_tap(200), Some(P16(16)));
        assert_eq!(user_out_tap(206), Some(AuxOut(6)));
        assert_eq!(user_out_tap(208), Some(Monitor));
        assert_eq!(user_out_tap(209), None);

        assert_eq!(output_source(0), Some(X32OutputSource::Off));
        assert_eq!(output_source(26), Some(X32OutputSource::DirectOut(1)));
        assert_eq!(output_source(57), Some(X32OutputSource::DirectOut(32)));
        assert_eq!(
            output_source(4),
            Some(X32OutputSource::Other("MixBus 1".into()))
        );
        assert_eq!(
            output_source(73),
            Some(X32OutputSource::Other("FX 4R direct out".into()))
        );
        assert_eq!(
            output_source(76),
            Some(X32OutputSource::Other("Talkback".into()))
        );
        assert_eq!(output_source(77), None);

        assert_eq!(strip_source(0), Some(X32StripSource::Off));
        assert_eq!(strip_source(32), Some(X32StripSource::In(32)));
        assert_eq!(strip_source(38), Some(X32StripSource::Aux(6)));
        assert_eq!(
            strip_source(41),
            Some(X32StripSource::Other("FX 1L".into()))
        );
        assert_eq!(
            strip_source(64),
            Some(X32StripSource::Other("Bus 16".into()))
        );
        assert_eq!(strip_source(65), None);
    }

    #[test]
    fn firmware_versions() {
        assert_eq!(firmware_major("4.06"), Some(4));
        assert_eq!(firmware_major("V3.11"), Some(3));
        assert_eq!(firmware_major(" 4.13 "), Some(4));
        assert_eq!(firmware_major("?"), None);
    }

    /// The default X32: In 1–32 from Local 1–32, card outputs from Local
    /// 1–32, strip N on In N.
    fn default_routing() -> X32Routing {
        X32Routing {
            inputs: vec![Some(0), Some(1), Some(2), Some(3)],
            card: vec![Some(0), Some(1), Some(2), Some(3)],
            strips: (1..=32).map(Some).collect(),
            ..X32Routing::default()
        }
    }

    #[test]
    fn default_routing_maps_n_to_n() {
        let r = default_routing();
        let m = r.matches();
        assert_eq!(m.len(), 32);
        for (i, m) in m.iter().enumerate() {
            assert_eq!(m.strip, UsbStrip::Strip(i as u32 + 1));
        }
        assert_eq!(m[4].source, "Local 5");
    }

    #[test]
    fn matches_cover_every_case() {
        let mut r = default_routing();
        // Card 1-8: AES50-A 1-8; strips 1-8 on In 1-8, whose block is
        // AES50-A 1-8 too, so card N = strip N.
        r.card[0] = Some(4);
        r.inputs[0] = Some(4);
        // Card 9-16: Out 1-8, whose sources are direct outs, a bus and off.
        r.card[1] = Some(20);
        r.outputs.insert(1, 26 + 11); // Ch 12 direct out
        r.outputs.insert(2, 4); // MixBus 1
        r.outputs.insert(3, 0); // off
                                // Out 4-8 not answered.
                                // Card 17-24: User Out 1-8.
        r.card[2] = Some(26);
        r.user_out.insert(1, 3); // Local 3: strip 19's In 19 is Local 19, not 3: no strip
        r.user_out.insert(2, 169 + 4); // Out 5
        r.outputs.insert(5, 26 + 6); // Ch 7 direct out
        r.user_out.insert(3, 207); // Monitor
        r.user_out.insert(4, 33); // AES50-A 1: strip 1
                                  // Card 25-32: User In 1-8.
        r.card[3] = Some(32);
        r.user_in.insert(1, 20); // Local 20: strip 20
        r.user_in.insert(2, 33 + 4); // AES50-A 5: strip 5 and strip 30 (below)
        r.strips[29] = Some(5); // strip 30 on In 5 = AES50-A 5
        r.strips[30] = Some(0); // strip 31 off
        r.strips[31] = Some(64); // strip 32 on Bus 16
        let m = r.matches();
        use UsbStrip::*;
        assert_eq!(m[0].strip, Strip(1));
        assert_eq!(m[4].strip, Ambiguous(vec![5, 30]));
        assert_eq!(m[8].strip, Strip(12));
        assert_eq!(m[8].source, "Out 1 → Ch 12 direct out");
        assert_eq!(m[9].strip, NoStrip);
        assert_eq!(m[9].source, "Out 2 → MixBus 1");
        assert_eq!(m[10].strip, NoStrip);
        assert_eq!(m[11].strip, Unknown, "Out 4 did not answer");
        assert_eq!(m[16].strip, NoStrip, "Local 3 is on no strip");
        assert_eq!(m[17].strip, Strip(7));
        assert_eq!(m[17].source, "User Out 2 → Out 5 → Ch 7 direct out");
        assert_eq!(m[18].strip, NoStrip);
        assert_eq!(m[19].strip, Strip(1));
        assert_eq!(m[20].strip, Unknown, "User Out 5 not read");
        assert_eq!(m[24].strip, Strip(20));
        assert_eq!(m[24].source, "User In 1 → Local 20");
        assert_eq!(m[25].strip, Ambiguous(vec![5, 30]));
    }

    #[test]
    fn strips_on_user_ins_and_card_inputs() {
        let mut r = default_routing();
        // In 9-16 from User In 1-8; User In 1 is Local 3. Card output 3
        // carries Local 3, so it is strip 9 (and strip 3 is now not on
        // Local 3: In 1-8 come from Card 1-8).
        r.inputs[0] = Some(16);
        r.inputs[1] = Some(20);
        r.user_in.insert(1, 3);
        let m = r.matches();
        assert_eq!(m[2].strip, UsbStrip::Strip(9));
        // Play tracks: card input 2 goes to strip 2 (In 2 = Card 2).
        let inp = r.input_matches();
        assert_eq!(inp[1].strip, UsbStrip::Strip(2));
        assert_eq!(inp[20].strip, UsbStrip::NoStrip);
        // Nothing read: unknown.
        assert_eq!(
            X32Routing::default().input_matches()[0].strip,
            UsbStrip::Unknown
        );
    }
}
