// SPDX-License-Identifier: GPL-3.0-or-later

//! Grabbing the mix from a console (FR-41, v0.6).
//!
//! [`read_console_mix`] reads every input channel's fader level, mute and
//! pan from an X32/M32, Wing or Yamaha console with read-only queries,
//! once per channel. Values are converted from each console's fader law
//! ([`x32_fader_db`], [`wing_fader_db`], [`yamaha_fader_db`]) and pan range;
//! levels below −90 dB become off and levels above +10 dB are clamped. A
//! channel that does not answer within the timeout ([`MIX_TIMEOUT`]) is
//! read as `None`: it is left unchanged and listed in the preview.
//!
//! [`MixPlan`] is the preview: which track each console channel goes to
//! (as in the name import, [`Mapping`]) and how its mix changes. It only
//! ever gives level, pan and mute: polarity is not read, so a track keeps
//! its own, and a play track's send level (FR-34) is a separate value that
//! a grab never touches.

use std::time::Duration;

use osmt_core::{
    clean_mix_level, clean_pan, ConsoleKind, ConsoleSettings, ShowConfig, Track, TrackMix,
    MIX_OFF_DB,
};

use crate::read::resolve_address;
use crate::{osc, yamaha, ConsoleError, Mapping};

/// How long to wait for each reply of a mix grab (FR-41).
pub const MIX_TIMEOUT: Duration = Duration::from_secs(1);

/// One console channel's mix as read: level, pan and mute, converted and
/// in range.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConsoleFader {
    /// Level in dB, [`MIX_OFF_DB`] (off) to [`osmt_core::MAX_MIX_DB`], 0.1 dB steps.
    pub level_db: f64,
    /// Pan, −1.0 (100 L) to 1.0 (100 R), 0.01 steps.
    pub pan: f64,
    /// Muted on the console.
    pub mute: bool,
}

impl ConsoleFader {
    /// A fader from converted values: a level below −90 dB (or −∞) is
    /// off, above +10 dB is clamped; `None` if a value is NaN.
    pub fn new(level_db: f64, pan: f64, mute: bool) -> Option<Self> {
        if level_db.is_nan() || pan.is_nan() {
            return None;
        }
        Some(ConsoleFader {
            level_db: clean_mix_level(level_db.max(MIX_OFF_DB)),
            pan: clean_pan(pan),
            mute,
        })
    }

    /// The track mix this gives, keeping `old`'s polarity (not read).
    pub fn mix(&self, old: TrackMix) -> TrackMix {
        TrackMix {
            level_db: self.level_db,
            pan: self.pan,
            mute: self.mute,
            invert: old.invert,
        }
    }
}

/// One console input channel in a mix grab.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelMix {
    /// 1-based console channel number.
    pub channel: u32,
    /// The channel's mix, or `None` if it did not answer in time.
    pub mix: Option<ConsoleFader>,
}

/// What a mix grab read from a console.
#[derive(Debug, Clone, PartialEq)]
pub struct ConsoleMixRead {
    /// Model as the console reports it, if it does.
    pub model: Option<String>,
    /// Input channels 1…n in order.
    pub channels: Vec<ChannelMix>,
}

/// An X32/M32 fader position (0.0–1.0) in dB, on the X32 fader law:
/// 0.0 is off, 0.0625 is −60 dB, 0.25 is −30 dB, 0.5 is −10 dB, 0.75 is
/// 0 dB and 1.0 is +10 dB, linear in between.
pub fn x32_fader_db(f: f64) -> f64 {
    let f = f.clamp(0.0, 1.0);
    if f <= 0.0 {
        f64::NEG_INFINITY
    } else if f >= 0.5 {
        f * 40.0 - 30.0
    } else if f >= 0.25 {
        f * 80.0 - 50.0
    } else if f >= 0.0625 {
        f * 160.0 - 70.0
    } else {
        f * 480.0 - 90.0
    }
}

/// An X32/M32 pan (0.0 = 100 L, 0.5 = centre, 1.0 = 100 R) as −1…1.
pub fn x32_pan(p: f64) -> f64 {
    p.clamp(0.0, 1.0) * 2.0 - 1.0
}

/// A Wing fader level in dB (−144 or less is off).
pub fn wing_fader_db(db: f64) -> f64 {
    if db <= -144.0 {
        f64::NEG_INFINITY
    } else {
        db
    }
}

/// A Wing pan (−100…100) as −1…1.
pub fn wing_pan(p: f64) -> f64 {
    p / 100.0
}

/// A Yamaha fader level (0.01 dB; −32768 is off) in dB.
pub fn yamaha_fader_db(v: i64) -> f64 {
    if v <= -32768 {
        f64::NEG_INFINITY
    } else {
        v as f64 / 100.0
    }
}

/// A Yamaha pan to stereo (−63…63) as −1…1.
pub fn yamaha_pan(v: i64) -> f64 {
    v as f64 / 63.0
}

/// Reads every input channel's fader level, mute and pan from the console
/// in `console` (FR-41). Blocking: run it on a background thread.
/// `timeout` is the wait for each reply ([`MIX_TIMEOUT`] in the app).
/// `progress(done, total)` is called as channels arrive; returning `false`
/// cancels. Only the queries on the console's fixed list are sent, once
/// each. Allen & Heath consoles are not supported.
pub fn read_console_mix(
    console: &ConsoleSettings,
    timeout: Duration,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<ConsoleMixRead, ConsoleError> {
    let kind = console.kind;
    if !supports_mix_grab(kind) {
        return Err(ConsoleError::NotSupported(format!(
            "{} does not report fader levels; grab the mix from an X32/M32, Wing or Yamaha console",
            kind.label()
        )));
    }
    let addr = resolve_address(kind, &console.address)?;
    tracing::info!("grabbing the mix from {} at {addr}", kind.label());
    match kind {
        ConsoleKind::X32 => osc::read_x32_mix(addr, timeout, progress),
        ConsoleKind::Wing => osc::read_wing_mix(addr, timeout, progress),
        ConsoleKind::Yamaha => yamaha::read_yamaha_mix(addr, timeout, progress),
        ConsoleKind::DLive | ConsoleKind::Avantis => {
            Err(ConsoleError::NotSupported(kind.label().to_owned()))
        }
    }
}

/// Whether the mix can be grabbed from this kind of console (FR-41).
pub fn supports_mix_grab(kind: ConsoleKind) -> bool {
    matches!(
        kind,
        ConsoleKind::X32 | ConsoleKind::Wing | ConsoleKind::Yamaha
    )
}

/// One console channel in the mix grab preview.
#[derive(Debug, Clone, PartialEq)]
pub struct MixRow {
    /// Console channel number.
    pub channel: u32,
    /// What the console gave; `None`: no answer (left unchanged).
    pub console: Option<ConsoleFader>,
    /// Target track ID, if any track takes this channel.
    pub track_id: Option<u32>,
    /// 1-based track number of the target.
    pub track_number: Option<usize>,
    /// Target track's name.
    pub track_name: String,
    /// The target is a play track (its send level is never grabbed).
    pub play: bool,
    /// The target's mix before the grab.
    pub old: Option<TrackMix>,
    /// The target's mix after the grab (`None`: unchanged).
    pub new: Option<TrackMix>,
    /// The console channel goes to several tracks, so each keeps its own
    /// pan.
    pub pan_kept: bool,
}

impl MixRow {
    /// Whether this row changes a track's mix.
    pub fn changes(&self) -> bool {
        self.new.is_some() && self.new != self.old
    }
}

/// What a mix grab will change (FR-41).
#[derive(Debug, Clone, PartialEq)]
pub struct MixPlan {
    /// One row per console channel and track it goes to (one without a
    /// track if none takes it), in the order read.
    pub rows: Vec<MixRow>,
    mapping: Mapping,
}

impl MixPlan {
    /// Works out the grab of `read` into the tracks of `show`. `current`
    /// gives each track's mix in the target now (the base mix, the
    /// section's or the song's). Console channels map to tracks as in the
    /// name import: [`Mapping::ByChannel`] (console channel N to the tracks
    /// that take it, see [`osmt_core::Track::console_channel`]) or [`Mapping::TrackOrder`] (the Nth channel read
    /// to track N; no channel number changes).
    pub fn new(
        show: &ShowConfig,
        read: &ConsoleMixRead,
        mapping: Mapping,
        current: &dyn Fn(&Track) -> TrackMix,
    ) -> Self {
        let tracks = show.tracks();
        let mut rows = Vec::new();
        for (i, c) in read.channels.iter().enumerate() {
            let targets: Vec<usize> = match mapping {
                Mapping::ByChannel => crate::import::tracks_on(show, c.channel),
                Mapping::TrackOrder => (i < tracks.len()).then_some(i).into_iter().collect(),
            };
            if targets.is_empty() {
                rows.push(MixRow {
                    channel: c.channel,
                    console: c.mix,
                    track_id: None,
                    track_number: None,
                    track_name: String::new(),
                    play: false,
                    old: None,
                    new: None,
                    pan_kept: false,
                });
                continue;
            }
            // A strip that feeds several tracks (a stereo strip, or one
            // input recorded twice): each keeps its own pan.
            let pan_kept = targets.len() > 1;
            for pos in targets {
                let t = &tracks[pos];
                let old = current(t);
                let new = c.mix.map(|f| {
                    let mut m = f.mix(old);
                    if pan_kept {
                        m.pan = old.pan;
                    }
                    m
                });
                rows.push(MixRow {
                    channel: c.channel,
                    console: c.mix,
                    track_id: Some(t.id),
                    track_number: Some(pos + 1),
                    track_name: t.name.clone(),
                    play: t.is_play(),
                    old: Some(old),
                    new,
                    pan_kept,
                });
            }
        }
        MixPlan { rows, mapping }
    }

    /// The mapping the plan was made with.
    pub fn mapping(&self) -> Mapping {
        self.mapping
    }

    /// The tracks whose mix changes, with their new mix.
    pub fn changes(&self) -> Vec<(u32, TrackMix)> {
        self.rows
            .iter()
            .filter(|r| r.changes())
            .filter_map(|r| Some((r.track_id?, r.new?)))
            .collect()
    }

    /// Console channels with a track that did not answer (left unchanged).
    pub fn unanswered(&self) -> impl Iterator<Item = &MixRow> {
        self.rows
            .iter()
            .filter(|r| r.console.is_none() && r.track_id.is_some())
    }

    /// Console channels that no track takes.
    pub fn unmatched(&self) -> impl Iterator<Item = &MixRow> {
        self.rows.iter().filter(|r| r.track_id.is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osmt_core::MAX_MIX_DB;

    fn level(db: f64) -> f64 {
        ConsoleFader::new(db, 0.0, false).map_or(f64::NAN, |f| f.level_db)
    }

    #[test]
    fn x32_fader_law() {
        assert_eq!(level(x32_fader_db(0.0)), MIX_OFF_DB, "0.0 is off");
        assert!((x32_fader_db(0.0625) + 60.0).abs() < 1e-9);
        assert!((x32_fader_db(0.25) + 30.0).abs() < 1e-9);
        assert!((x32_fader_db(0.5) + 10.0).abs() < 1e-9);
        assert_eq!(level(x32_fader_db(0.75)), 0.0, "0.75 is 0 dB");
        assert_eq!(level(x32_fader_db(1.0)), MAX_MIX_DB, "1.0 is +10 dB");
        // Just above 0: about −90 dB, off.
        assert_eq!(level(x32_fader_db(0.0001)), MIX_OFF_DB);
        assert_eq!(level(x32_fader_db(0.0625 / 2.0)), -75.0);
        // Monotonic.
        let mut last = f64::NEG_INFINITY;
        for i in 1..=1000 {
            let db = x32_fader_db(f64::from(i) / 1000.0);
            assert!(db > last, "{i}");
            last = db;
        }
        assert_eq!(x32_pan(0.0), -1.0);
        assert_eq!(x32_pan(0.5), 0.0);
        assert_eq!(x32_pan(1.0), 1.0);
        assert_eq!(x32_pan(0.75), 0.5);
    }

    #[test]
    fn wing_values() {
        assert_eq!(level(wing_fader_db(-144.0)), MIX_OFF_DB);
        assert_eq!(level(wing_fader_db(-95.0)), MIX_OFF_DB, "below −90 is off");
        assert_eq!(level(wing_fader_db(0.0)), 0.0);
        assert_eq!(level(wing_fader_db(10.0)), MAX_MIX_DB);
        assert_eq!(level(wing_fader_db(12.0)), MAX_MIX_DB, "clamped");
        assert_eq!(level(wing_fader_db(-12.34)), -12.3);
        assert_eq!(wing_pan(-100.0), -1.0);
        assert_eq!(wing_pan(25.0), 0.25);
    }

    #[test]
    fn yamaha_values() {
        assert_eq!(level(yamaha_fader_db(-32768)), MIX_OFF_DB);
        assert_eq!(level(yamaha_fader_db(-9500)), MIX_OFF_DB);
        assert_eq!(level(yamaha_fader_db(0)), 0.0);
        assert_eq!(level(yamaha_fader_db(1000)), MAX_MIX_DB);
        assert_eq!(level(yamaha_fader_db(-1050)), -10.5);
        assert_eq!(clean_pan(yamaha_pan(-63)), -1.0);
        assert_eq!(clean_pan(yamaha_pan(63)), 1.0);
        assert_eq!(clean_pan(yamaha_pan(0)), 0.0);
        assert_eq!(clean_pan(yamaha_pan(21)), 0.33);
    }

    #[test]
    fn nan_is_no_value() {
        assert!(ConsoleFader::new(f64::NAN, 0.0, false).is_none());
        assert!(ConsoleFader::new(0.0, f64::NAN, false).is_none());
        let f = ConsoleFader::new(3.0, 2.0, true).unwrap();
        assert_eq!((f.level_db, f.pan, f.mute), (3.0, 1.0, true));
        let old = TrackMix {
            invert: true,
            ..TrackMix::default()
        };
        assert!(f.mix(old).invert, "polarity is kept");
    }

    #[test]
    fn allen_heath_is_not_supported() {
        let c = ConsoleSettings::new(ConsoleKind::DLive, "127.0.0.1");
        let r = read_console_mix(&c, MIX_TIMEOUT, &mut |_, _| true);
        assert!(matches!(r, Err(ConsoleError::NotSupported(_))));
        assert!(!supports_mix_grab(ConsoleKind::Avantis));
        assert!(supports_mix_grab(ConsoleKind::Yamaha));
    }
}
