// SPDX-License-Identifier: GPL-3.0-or-later

//! Each track's console channel from a console's routing (v0.7.1, v0.9;
//! FR-28, FR-41).
//!
//! Most digital consoles route their recording outputs separately from
//! their channel strips, so the recorder's channel N is not always strip N.
//! A routing read finds, for each recorder output, the strip that mixes
//! the same signal: [`read_console_routing`] reads a Behringer Wing
//! ([`crate::read_wing_routing`]) or a Behringer X32 / Midas M32
//! ([`crate::read_x32_routing`]); [`RoutePlan`] is the preview of what it
//! changes in a show, applied only when the user asks. Other consoles
//! cannot report their routing: their tracks' console channels are set by
//! hand.

use std::collections::BTreeMap;
use std::time::Duration;

use osmt_core::{ConsoleKind, ConsoleRoute, ConsoleSettings, ShowConfig, TrackMode};

use crate::wing_routing::WingRouting;
use crate::x32_routing::X32Routing;
use crate::ConsoleError;

/// Which strip a recorder output (or input) comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsbStrip {
    /// This channel strip.
    Strip(u32),
    /// Several strips use the source: the user picks.
    Ambiguous(Vec<u32>),
    /// No channel strip uses the source (or the output is off).
    NoStrip,
    /// The console did not answer for this output.
    Unknown,
}

/// One recorder channel's strip and the source that told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbMatch {
    /// 1-based recorder channel: the console's USB or card output (record
    /// tracks) or input (play tracks) with that number.
    pub usb: u32,
    /// The source it carries, as the console shows it (`USR 3 → CH 7`,
    /// `User Out 5 → Out 3 → Ch 12 direct out`…).
    pub source: String,
    /// Its strip.
    pub strip: UsbStrip,
}

/// What a routing read found, for the consoles that can report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleRouting {
    /// A Behringer Wing's routing.
    Wing(WingRouting),
    /// A Behringer X32 or Midas M32's routing.
    X32(X32Routing),
}

impl From<WingRouting> for ConsoleRouting {
    fn from(r: WingRouting) -> Self {
        ConsoleRouting::Wing(r)
    }
}

impl From<X32Routing> for ConsoleRouting {
    fn from(r: X32Routing) -> Self {
        ConsoleRouting::X32(r)
    }
}

impl ConsoleRouting {
    /// The console it was read from.
    pub fn kind(&self) -> ConsoleKind {
        match self {
            ConsoleRouting::Wing(_) => ConsoleKind::Wing,
            ConsoleRouting::X32(_) => ConsoleKind::X32,
        }
    }

    /// What the recorder's outputs are called on this console: `USB` on a
    /// Wing, `Card` on an X32/M32.
    pub fn output_name(&self) -> &'static str {
        match self {
            ConsoleRouting::Wing(_) => "USB",
            ConsoleRouting::X32(_) => "Card",
        }
    }

    /// How many recorder outputs the console has (48 on a Wing, 32 on an
    /// X32/M32 card).
    pub fn output_count(&self) -> u32 {
        match self {
            ConsoleRouting::Wing(_) => crate::wing_routing::WING_USB_OUTPUTS,
            ConsoleRouting::X32(_) => crate::x32_routing::X32_CARD_OUTPUTS,
        }
    }

    /// The strip each recorder output comes from.
    pub fn matches(&self) -> Vec<UsbMatch> {
        match self {
            ConsoleRouting::Wing(r) => r.matches(),
            ConsoleRouting::X32(r) => r.matches(),
        }
    }

    /// The strip each recorder input (from the computer) goes to.
    pub fn input_matches(&self) -> Vec<UsbMatch> {
        match self {
            ConsoleRouting::Wing(r) => r.input_matches(),
            ConsoleRouting::X32(r) => r.input_matches(),
        }
    }

    /// What this routing changes in `show` ([`RoutePlan::new`]).
    pub fn plan(&self, show: &ShowConfig) -> RoutePlan {
        RoutePlan::new(show, &self.matches(), &self.input_matches())
    }
}

/// Whether the app can read this console's routing (Wing, X32/M32).
pub fn supports_routing_read(kind: ConsoleKind) -> bool {
    matches!(kind, ConsoleKind::Wing | ConsoleKind::X32)
}

/// Reads the routing of the console in `console` with read-only queries
/// from its fixed list. Blocking: run it on a background thread. `timeout`
/// is the wait for each reply; `progress(done, total)` returning `false`
/// cancels. Consoles that cannot report their routing give
/// [`ConsoleError::NotSupported`].
pub fn read_console_routing(
    console: &ConsoleSettings,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleRouting, ConsoleError> {
    match console.kind {
        ConsoleKind::Wing => {
            crate::wing_routing::read_wing_routing(console, timeout, progress).map(Into::into)
        }
        ConsoleKind::X32 => {
            crate::x32_routing::read_x32_routing(console, timeout, progress).map(Into::into)
        }
        k => Err(ConsoleError::NotSupported(format!(
            "{} cannot report its routing: set each track's console channel by hand",
            k.label()
        ))),
    }
}

/// One track in the routing preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRow {
    /// Track ID.
    pub track_id: u32,
    /// 1-based track number.
    pub track_number: usize,
    /// Track name.
    pub track_name: String,
    /// The track's channel: its recorder output (a record track) or input
    /// (a play track).
    pub channel: u32,
    /// What the console said about that channel (`None`: the channel is
    /// above the console's recorder outputs).
    pub found: Option<UsbMatch>,
    /// The track's console route now.
    pub old: Option<ConsoleRoute>,
    /// The route it gets (`None`: unchanged: ambiguous, no answer, or no
    /// such output).
    pub new: Option<Option<ConsoleRoute>>,
}

impl RouteRow {
    /// Whether this row changes the track.
    pub fn changes(&self) -> bool {
        self.new.is_some_and(|n| n != self.old)
    }
}

/// What a routing read changes in a show: each track's console channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutePlan {
    /// One row per track, in track order.
    pub rows: Vec<RouteRow>,
}

impl RoutePlan {
    /// Works out each track's console channel (the show is not changed): a
    /// record track on channel N takes the strip of output N in `outputs`,
    /// a play track the strip that input N in `inputs` goes to. A strip
    /// equal to the track's channel is stored as the default.
    pub fn new(show: &ShowConfig, outputs: &[UsbMatch], inputs: &[UsbMatch]) -> Self {
        let rows = show
            .tracks()
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let side = match t.mode {
                    TrackMode::Record => outputs,
                    TrackMode::Play => inputs,
                };
                let found = side.iter().find(|m| m.usb == t.channel).cloned();
                let new = found.as_ref().and_then(|m| match &m.strip {
                    UsbStrip::Strip(s) if *s == t.channel => Some(None),
                    UsbStrip::Strip(s) => Some(Some(ConsoleRoute::Channel(*s))),
                    UsbStrip::NoStrip => Some(Some(ConsoleRoute::None)),
                    UsbStrip::Ambiguous(_) | UsbStrip::Unknown => None,
                });
                RouteRow {
                    track_id: t.id,
                    track_number: i + 1,
                    track_name: t.name.clone(),
                    channel: t.channel,
                    found,
                    old: t.console,
                    new,
                }
            })
            .collect();
        RoutePlan { rows }
    }

    /// How many tracks change.
    pub fn change_count(&self) -> usize {
        self.rows.iter().filter(|r| r.changes()).count()
    }

    /// Applies the plan to `show` (the show it was made from), with
    /// `picks` (track ID → strip) for ambiguous rows the user resolved.
    /// Returns how many tracks changed. Tracks that no longer exist are
    /// skipped.
    pub fn apply(
        &self,
        show: &mut ShowConfig,
        picks: &BTreeMap<u32, ConsoleRoute>,
    ) -> Result<usize, osmt_core::CoreError> {
        let mut n = 0;
        for row in &self.rows {
            let Some(t) = show.track(row.track_id) else {
                continue;
            };
            let new = match picks.get(&row.track_id) {
                Some(ConsoleRoute::Channel(s)) if *s == t.channel => None,
                Some(p) => Some(*p),
                None => match row.new {
                    Some(r) => r,
                    None => continue,
                },
            };
            if t.console != new {
                show.set_console_route(row.track_id, new)?;
                n += 1;
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_sets_routes_and_keeps_unknowns() {
        let mut show = ShowConfig::new("t", 5).unwrap();
        let ids: Vec<u32> = show.tracks().iter().map(|t| t.id).collect();
        show.set_console_route(ids[4], Some(ConsoleRoute::Channel(20)))
            .unwrap();
        let m = |usb, strip| UsbMatch {
            usb,
            source: String::new(),
            strip,
        };
        let matches = vec![
            m(1, UsbStrip::Strip(1)),
            m(2, UsbStrip::Strip(12)),
            m(3, UsbStrip::NoStrip),
            m(4, UsbStrip::Ambiguous(vec![4, 9])),
            m(5, UsbStrip::Unknown),
        ];
        let plan = RoutePlan::new(&show, &matches, &[]);
        assert_eq!(plan.change_count(), 2);
        assert_eq!(plan.rows[0].new, Some(None));
        assert_eq!(plan.rows[3].new, None);
        assert_eq!(plan.rows[4].new, None, "no answer keeps the route");
        let mut picks = BTreeMap::new();
        picks.insert(ids[3], ConsoleRoute::Channel(9));
        let n = plan.apply(&mut show, &picks).unwrap();
        assert_eq!(n, 3);
        let ch: Vec<Option<u32>> = show.tracks().iter().map(|t| t.console_channel()).collect();
        assert_eq!(ch, vec![Some(1), Some(12), None, Some(9), Some(20)]);
    }

    #[test]
    fn only_wing_and_x32_report_their_routing() {
        assert!(supports_routing_read(ConsoleKind::Wing));
        assert!(supports_routing_read(ConsoleKind::X32));
        for k in [
            ConsoleKind::Yamaha,
            ConsoleKind::DLive,
            ConsoleKind::Avantis,
        ] {
            assert!(!supports_routing_read(k));
            let c = ConsoleSettings::new(k, "127.0.0.1");
            let e = read_console_routing(&c, Duration::from_millis(1), &mut |_, _| true);
            assert!(matches!(e, Err(ConsoleError::NotSupported(_))), "{k:?}");
        }
    }
}
