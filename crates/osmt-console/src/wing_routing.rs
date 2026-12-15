// SPDX-License-Identifier: GPL-3.0-or-later

//! Which Wing channel strip feeds each USB output (v0.7.1, FR-28, FR-41).
//!
//! A Wing routes its USB outputs separately from its channel strips: USB
//! output N carries a *source* (a local input, an AES50 input, a User
//! Signal…), and a strip mixes whatever source it is patched to. So the
//! strip a recorded track belongs to is found by its source:
//!
//! 1. USB N carries a **User Signal** (1–24) set to channel strip S: strip S.
//! 2. USB N carries a source that a strip uses as its active input (main or
//!    alt, as the strip's switch is set; a stereo or M/S strip on source
//!    `n` also uses `n + 1`): that strip. A **User Patch** (25–48) counts
//!    as the physical source it is patched to.
//! 3. No strip uses it: the track is on no fader.
//!
//! Several strips on one source are ambiguous: the user picks. Aux strips
//! are not read (the mix grab reads channel strips 1–40).
//!
//! Only read queries are sent ([`WingQuery`]), with addresses from
//! Patrick-Gilles Maillot's *WING Remote Protocols* (firmware 3.0.5):
//! `/io/out/USB/N/grp` and `/in` (`,s` group, `,sfi` index);
//! `/ch/N/in/conn/grp`, `/in`, `/altgrp`, `/altin`; `/ch/N/in/set/altsrc`
//! (1: alt); `/ch/N/in/set/$mode` (`M`, `ST`, `M/S`); `/io/in/USR/K/user/grp`
//! and `/in` (User Signals: `CH`, `AUX`, `BUS`, `MAIN`, `MTX`; User Patches:
//! the physical groups).

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::time::Duration;

use osmt_core::{ConsoleKind, ConsoleSettings, ShowConfig};

use crate::osc::{bool_arg, string_arg, wing_number_arg, OscLink, WingQuery};
use crate::read::resolve_address;
use crate::routing::{RoutePlan, UsbMatch, UsbStrip};
use crate::ConsoleError;

/// USB outputs on a Wing.
pub const WING_USB_OUTPUTS: u32 = 48;
/// User Signals (1–24) and User Patches (25–48) on a Wing.
pub const WING_USER_SIGNALS: u32 = 48;
/// The first User Patch; below it are User Signals.
const FIRST_USER_PATCH: u32 = 25;

/// A Wing source: a group (`LCL`, `A`, `USB`, `USR`, `CH`…) and a 1-based
/// index in it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WingSource {
    /// Group as the Wing names it (`OFF` for nothing).
    pub group: String,
    /// 1-based index in the group.
    pub index: u32,
}

impl WingSource {
    /// A source in `group` at `index`.
    pub fn new(group: &str, index: u32) -> Self {
        WingSource {
            group: group.trim().to_ascii_uppercase(),
            index,
        }
    }

    fn is_off(&self) -> bool {
        self.group.is_empty() || self.group == "OFF"
    }

    /// The source as the Wing shows it, e.g. `LCL 5`, `A 12`, `USR 3`.
    pub fn label(&self) -> String {
        if self.is_off() {
            "off".to_owned()
        } else {
            format!("{} {}", self.group, self.index)
        }
    }
}

/// One channel strip's input as read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StripInput {
    /// Main input source.
    pub main: Option<WingSource>,
    /// Alt input source.
    pub alt: Option<WingSource>,
    /// The alt input is selected.
    pub alt_on: bool,
    /// Stereo or mid/side: the strip also takes the next source.
    pub stereo: bool,
}

impl StripInput {
    /// The source the strip mixes now.
    pub fn active(&self) -> Option<&WingSource> {
        if self.alt_on {
            self.alt.as_ref()
        } else {
            self.main.as_ref()
        }
    }
}

/// What was read from a Wing's routing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WingRouting {
    /// USB outputs 1…48: the source each carries (`None`: no answer).
    pub usb: Vec<Option<WingSource>>,
    /// Channel strips 1…40 (`None`: no answer).
    pub strips: Vec<Option<StripInput>>,
    /// The User Signals and Patches that were needed, by number: what each
    /// is set to.
    pub user: BTreeMap<u32, WingSource>,
}

impl WingRouting {
    /// What a User Patch is patched to, or the source itself.
    fn physical(&self, s: &WingSource) -> WingSource {
        if s.group == "USR" && s.index >= FIRST_USER_PATCH {
            if let Some(p) = self.user.get(&s.index) {
                return p.clone();
            }
        }
        s.clone()
    }

    /// Whether `strip` mixes the signal `s`.
    fn strip_uses(&self, strip: &StripInput, s: &WingSource) -> bool {
        let Some(active) = strip.active().filter(|a| !a.is_off()) else {
            return false;
        };
        let covers = |a: &WingSource, s: &WingSource| {
            a.group == s.group && (a.index == s.index || (strip.stereo && a.index + 1 == s.index))
        };
        covers(active, s) || covers(&self.physical(active), &self.physical(s))
    }

    /// The strips that mix `src`: none, one, or several (the user picks).
    fn strips_using(&self, src: &WingSource) -> UsbStrip {
        let users: Vec<u32> = self
            .strips
            .iter()
            .enumerate()
            .filter(|(_, s)| s.as_ref().is_some_and(|s| self.strip_uses(s, src)))
            .map(|(n, _)| n as u32 + 1)
            .collect();
        match users.as_slice() {
            [] => UsbStrip::NoStrip,
            [one] => UsbStrip::Strip(*one),
            _ => UsbStrip::Ambiguous(users),
        }
    }

    /// The strip each USB *input* (from the computer) goes to: the strip
    /// a play track plays into (v0.7.2). `usb` is the input's number.
    pub fn input_matches(&self) -> Vec<UsbMatch> {
        (1..=WING_USB_OUTPUTS)
            .map(|usb| {
                let src = WingSource::new("USB", usb);
                let strip = if self.strips.iter().all(Option::is_none) {
                    UsbStrip::Unknown
                } else {
                    self.strips_using(&src)
                };
                UsbMatch {
                    usb,
                    source: format!("{} (USB input)", src.label()),
                    strip,
                }
            })
            .collect()
    }

    /// What this routing changes in `show`: [`RoutePlan::new`] with the
    /// USB outputs for record tracks and the USB inputs for play tracks.
    pub fn plan(&self, show: &ShowConfig) -> RoutePlan {
        RoutePlan::new(show, &self.matches(), &self.input_matches())
    }

    /// The strip each USB output comes from (see the module docs).
    pub fn matches(&self) -> Vec<UsbMatch> {
        self.usb
            .iter()
            .enumerate()
            .map(|(i, src)| {
                let usb = i as u32 + 1;
                let Some(src) = src else {
                    return UsbMatch {
                        usb,
                        source: "no answer".to_owned(),
                        strip: UsbStrip::Unknown,
                    };
                };
                let mut source = src.label();
                if src.is_off() {
                    return UsbMatch {
                        usb,
                        source,
                        strip: UsbStrip::NoStrip,
                    };
                }
                if src.group == "USR" {
                    let Some(u) = self.user.get(&src.index) else {
                        return UsbMatch {
                            usb,
                            source,
                            strip: UsbStrip::Unknown,
                        };
                    };
                    source = format!("{source} → {}", u.label());
                    if src.index < FIRST_USER_PATCH {
                        // A User Signal taps a strip or a mix directly.
                        let strip = if u.group == "CH" && u.index >= 1 {
                            UsbStrip::Strip(u.index)
                        } else {
                            UsbStrip::NoStrip
                        };
                        return UsbMatch { usb, source, strip };
                    }
                }
                let strip = self.strips_using(src);
                UsbMatch { usb, source, strip }
            })
            .collect()
    }
}

/// Reads the routing of the Wing in `console`: every USB output's source,
/// every channel strip's inputs, and the User Signals and Patches they use.
/// Blocking: run it on a background thread. `timeout` is the wait for each
/// reply; `progress(done, total)` is called as values arrive, returning
/// `false` cancels. Only read queries from [`WingQuery`] are sent.
pub fn read_wing_routing(
    console: &ConsoleSettings,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<WingRouting, ConsoleError> {
    if console.kind != ConsoleKind::Wing {
        return Err(ConsoleError::NotSupported(format!(
            "reading the routing works with a Behringer Wing, not {}",
            console.kind.label()
        )));
    }
    let addr = resolve_address(console.kind, &console.address)?;
    tracing::info!("reading the Wing routing at {addr}");
    read_routing(addr, timeout, progress)
}

/// Asks once per value; a parameter that never answers on its first item
/// is not asked again (older firmware), so a missing one costs one wait.
struct Asker<'a> {
    link: OscLink,
    dead: BTreeSet<&'static str>,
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

    fn ask(
        &mut self,
        kind: &'static str,
        q: WingQuery,
        first: bool,
    ) -> Result<Option<Vec<rosc::OscType>>, ConsoleError> {
        if self.dead.contains(kind) {
            return Ok(None);
        }
        let r = self
            .link
            .ask_tries(&q.address(), if first { 2 } else { 1 })?;
        if r.is_none() && first {
            self.dead.insert(kind);
        }
        Ok(r)
    }

    fn source(
        &mut self,
        kind: &'static str,
        group: WingQuery,
        index: WingQuery,
        first: bool,
    ) -> Result<Option<WingSource>, ConsoleError> {
        let Some(g) = self.ask(kind, group, first)?.and_then(|a| string_arg(&a)) else {
            return Ok(None);
        };
        let g = WingSource::new(&g, 0);
        if g.is_off() {
            return Ok(Some(g));
        }
        let i = self
            .ask(kind, index, first)?
            .and_then(|a| wing_number_arg(&a))
            .and_then(|i| u32::try_from(i).ok());
        Ok(i.map(|i| WingSource { index: i, ..g }))
    }
}

fn read_routing(
    addr: SocketAddr,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<WingRouting, ConsoleError> {
    let strips = crate::osc::WING_CHANNELS;
    let total = (WING_USB_OUTPUTS + strips) as usize;
    let mut a = Asker {
        link: OscLink::open(addr, timeout)?,
        dead: BTreeSet::new(),
        done: 0,
        total,
        progress,
    };
    let mut r = WingRouting::default();
    for n in 1..=WING_USB_OUTPUTS {
        let s = a.source(
            "usb",
            WingQuery::UsbOutGroup(n),
            WingQuery::UsbOutIndex(n),
            n == 1,
        )?;
        r.usb.push(s);
        a.tick()?;
    }
    if r.usb.iter().all(Option::is_none) {
        return Err(a.link.no_reply());
    }
    for n in 1..=strips {
        let first = n == 1;
        let main = a.source(
            "main",
            WingQuery::InputGroup(n),
            WingQuery::InputIndex(n),
            first,
        )?;
        let alt = a.source("alt", WingQuery::AltGroup(n), WingQuery::AltIndex(n), first)?;
        let alt_on = a
            .ask("altsrc", WingQuery::AltSwitch(n), first)?
            .and_then(|v| bool_arg(&v))
            .unwrap_or(false);
        let stereo = a
            .ask("mode", WingQuery::InputMode(n), first)?
            .and_then(|v| string_arg(&v))
            .is_some_and(|m| matches!(m.to_ascii_uppercase().as_str(), "ST" | "M/S"));
        r.strips.push(main.map(|main| StripInput {
            main: Some(main),
            alt,
            alt_on,
            stereo,
        }));
        a.tick()?;
    }
    // The User Signals and Patches that the outputs and strips use.
    let mut wanted = BTreeSet::new();
    let strip_sources = r
        .strips
        .iter()
        .flatten()
        .flat_map(|s| [s.main.as_ref(), s.alt.as_ref()]);
    for s in r
        .usb
        .iter()
        .map(Option::as_ref)
        .chain(strip_sources)
        .flatten()
    {
        if s.group == "USR" && (1..=WING_USER_SIGNALS).contains(&s.index) {
            wanted.insert(s.index);
        }
    }
    a.total += wanted.len();
    let mut first = true;
    for k in wanted {
        if let Some(u) = a.source(
            "user",
            WingQuery::UserGroup(k),
            WingQuery::UserIndex(k),
            first,
        )? {
            r.user.insert(k, u);
        }
        first = false;
        a.tick()?;
    }
    (a.progress)(a.total, a.total);
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmt_core::{ConsoleRoute, TrackMode};

    fn src(g: &str, i: u32) -> Option<WingSource> {
        Some(WingSource::new(g, i))
    }

    fn strip(g: &str, i: u32) -> Option<StripInput> {
        Some(StripInput {
            main: src(g, i),
            ..StripInput::default()
        })
    }

    #[test]
    fn matches_cover_every_case() {
        let mut r = WingRouting {
            usb: vec![
                src("LCL", 1),  // strip 3
                src("A", 5),    // strips 4 and 5: ambiguous
                src("A", 9),    // no strip
                src("USR", 2),  // User Signal → CH 7
                src("USR", 3),  // User Signal → BUS 1
                src("B", 2),    // stereo strip 6 on B 1/2
                src("USR", 25), // User Patch on C 4, strip 8 on C 4
                src("C", 10),   // strip 9 via a User Patch on C 10
                src("OFF", 0),  // off
                None,           // no answer
                src("AUX", 3),  // strip 10 on its alt input (selected)
                src("AUX", 4),  // strip 11's alt input, not selected
            ],
            strips: vec![None; 11],
            user: BTreeMap::new(),
        };
        r.strips[2] = strip("LCL", 1);
        r.strips[3] = strip("A", 5);
        r.strips[4] = strip("A", 5);
        r.strips[5] = Some(StripInput {
            main: src("B", 1),
            stereo: true,
            ..StripInput::default()
        });
        r.strips[7] = strip("C", 4);
        r.strips[8] = strip("USR", 30);
        r.strips[9] = Some(StripInput {
            main: src("LCL", 8),
            alt: src("AUX", 3),
            alt_on: true,
            stereo: false,
        });
        r.strips[10] = Some(StripInput {
            main: src("LCL", 7),
            alt: src("AUX", 4),
            alt_on: false,
            stereo: false,
        });
        r.user.insert(2, WingSource::new("CH", 7));
        r.user.insert(3, WingSource::new("BUS", 1));
        r.user.insert(25, WingSource::new("C", 4));
        r.user.insert(30, WingSource::new("C", 10));
        let m: Vec<UsbStrip> = r.matches().into_iter().map(|m| m.strip).collect();
        use UsbStrip::*;
        assert_eq!(
            m,
            vec![
                Strip(3),
                Ambiguous(vec![4, 5]),
                NoStrip,
                Strip(7),
                NoStrip,
                Strip(6),
                Strip(8),
                Strip(9),
                NoStrip,
                Unknown,
                Strip(10),
                NoStrip,
            ]
        );
        assert_eq!(r.matches()[3].source, "USR 2 → CH 7");
    }

    #[test]
    fn play_tracks_follow_the_usb_inputs() {
        // As in the maintainer's Wing: USB out 1 carries A 1 (strip 1);
        // the computer's USB inputs 1/2 go to stereo strip 39.
        let mut r = WingRouting {
            usb: vec![src("A", 1), src("A", 2)],
            strips: vec![None; 40],
            user: BTreeMap::new(),
        };
        r.strips[0] = strip("A", 1);
        r.strips[1] = strip("A", 2);
        r.strips[38] = Some(StripInput {
            main: src("USB", 1),
            stereo: true,
            ..StripInput::default()
        });
        let inputs = r.input_matches();
        assert_eq!(inputs[0].strip, UsbStrip::Strip(39));
        assert_eq!(inputs[1].strip, UsbStrip::Strip(39), "stereo pair");
        assert_eq!(inputs[2].strip, UsbStrip::NoStrip);

        let mut show = ShowConfig::new("t", 2).unwrap();
        let ids: Vec<u32> = show.tracks().iter().map(|t| t.id).collect();
        show.set_mode(ids[1], TrackMode::Play).unwrap();
        let plan = r.plan(&show);
        assert_eq!(plan.rows[0].new, Some(None), "record: USB out 1 is strip 1");
        assert_eq!(
            plan.rows[1].new,
            Some(Some(ConsoleRoute::Channel(39))),
            "play: USB in 2 goes to strip 39, not USB out 2's strip 2"
        );
    }
}
