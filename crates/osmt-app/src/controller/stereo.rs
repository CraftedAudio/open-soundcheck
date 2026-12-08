// SPDX-License-Identifier: GPL-3.0-or-later

//! The stereo mix in the controller (FR-39, NFR-12).
//!
//! - One [`MixBus`] lives as long as the controller; the recorder's input
//!   and play output and the player feed it while the stereo mix is on.
//! - The **Stereo mix** switch is off at each start. While it is on, a
//!   [`StereoOut`] plays on the device from Options → Stereo mix: another
//!   output device (its own clock, corrected by the engine) or a pair of
//!   the main device's outputs. For a main pair the main output callbacks
//!   write the pair while the player or the play output runs; otherwise
//!   the stereo mix opens a stream of its own on the main device, closed
//!   again before either of them opens.
//! - In playback the switch silences the device outputs (the playback goes
//!   to the stereo mix instead). While recording or idle it never touches
//!   them: the stereo mix carries the live inputs of the record tracks and
//!   the play tracks.
//! - Every tick the gains follow the mix in effect (the base mix or a
//!   section's, FR-40) and the lane M/S ([`osmt_core::listen_gains_in`])
//!   and the master level; in playback the player also gets the sections'
//!   gain schedule.
//! - A stereo device that fails or stops is dropped with a warning and
//!   opened again every [`RETRY`] until it returns; the main device,
//!   recording and device outputs never notice.

use std::time::{Duration, Instant};

use osmt_core::{listen_gains_in, mix_level_gain};
use osmt_engine::{Device, MeterReader, MeterValue, MixBus, StereoOut, StereoStatus, StereoTarget};

use super::Controller;
use crate::settings::StereoSettings;

/// Time between attempts to open a missing or failed stereo device.
pub const RETRY: Duration = Duration::from_secs(2);
/// How long the limiter indicator stays lit after the limiter acted.
const LIMIT_HOLD: Duration = Duration::from_millis(500);

/// Opens the stereo mix's own device from the settings (tests replace it).
pub type StereoOpener =
    Box<dyn FnMut(&StereoSettings) -> osmt_engine::Result<Device> + Send + 'static>;

/// The stereo mix output, for the transport, status bar and Options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StereoLink {
    /// The switch is off.
    Off,
    /// On, but there is no main stream to mix yet (no device).
    Waiting,
    /// Playing.
    Playing,
    /// On, but the stereo device failed or is missing; it is opened again
    /// when it returns.
    Lost(String),
}

/// What the stereo output was opened for: its settings, the main device's
/// name and the main stream's rate.
type OutKey = (StereoSettings, String, u32);

pub(super) struct StereoCtl {
    pub(super) bus: MixBus,
    on: bool,
    out: Option<StereoOut>,
    key: Option<OutKey>,
    retry_at: Option<Instant>,
    lost: Option<String>,
    meter: MeterReader,
    limited: (u64, Option<Instant>),
    opener: Option<StereoOpener>,
}

impl Default for StereoCtl {
    fn default() -> Self {
        StereoCtl {
            bus: MixBus::new(),
            on: false,
            out: None,
            key: None,
            retry_at: None,
            lost: None,
            meter: MeterReader::new(2),
            limited: (0, None),
            opener: None,
        }
    }
}

impl StereoCtl {
    pub(super) fn out_mut(&mut self) -> Option<&mut StereoOut> {
        self.out.as_mut()
    }

    pub(super) fn close(&mut self) {
        self.out = None;
        self.key = None;
    }
}

impl Controller {
    /// Whether the Stereo mix switch is on (FR-39).
    pub fn stereo_on(&self) -> bool {
        self.stereo.on
    }

    /// Switches the stereo mix on or off (FR-39). In playback it then plays
    /// instead of the device outputs; while recording it plays alongside
    /// them. Not saved: the switch is off at each start of the app.
    pub fn set_stereo_on(&mut self, on: bool) {
        if self.stereo.on == on {
            return;
        }
        self.stereo.on = on;
        self.stereo.lost = None;
        self.stereo.retry_at = None;
        if on {
            let overlap = self.stereo_pair_overlap();
            if !overlap.is_empty() {
                self.warn(format!(
                    "Stereo mix: outputs {} are also used by {}.",
                    self.stereo_pair_text(),
                    overlap.join(", ")
                ));
            }
        } else {
            self.stereo.close();
        }
        self.stereo_tick(Instant::now());
    }

    /// Where the stereo mix plays (app settings).
    pub fn stereo_settings(&self) -> &StereoSettings {
        &self.settings.stereo
    }

    /// Changes where the stereo mix plays and saves it; a running stereo
    /// mix moves there at once.
    pub fn set_stereo_settings(&mut self, mut s: StereoSettings) {
        s.left = s.left.max(1);
        if s == self.settings.stereo {
            return;
        }
        self.settings.stereo = s;
        self.save_settings();
        self.stereo.lost = None;
        self.stereo.retry_at = None;
        self.stereo_tick(Instant::now());
    }

    /// The stereo output's state.
    pub fn stereo_link(&self) -> StereoLink {
        match (&self.stereo.out, &self.stereo.lost) {
            _ if !self.stereo.on => StereoLink::Off,
            (Some(_), _) => StereoLink::Playing,
            (None, Some(why)) => StereoLink::Lost(why.clone()),
            (None, None) => StereoLink::Waiting,
        }
    }

    /// Latency, rate and counters of the playing stereo mix.
    pub fn stereo_status(&self) -> Option<StereoStatus> {
        self.stereo.out.as_ref().map(StereoOut::status)
    }

    /// Stereo frames the main callbacks dropped because the stereo mix fell
    /// behind (never a recording dropout, NFR-12).
    pub fn stereo_dropped_frames(&self) -> u64 {
        self.stereo.bus.dropped_frames()
    }

    /// The master L/R meters (after the master level and limiter), while
    /// the stereo mix plays.
    pub fn stereo_meters(&self) -> Option<[MeterValue; 2]> {
        self.stereo.out.as_ref()?;
        match self.stereo.meter.values() {
            [l, r] => Some([*l, *r]),
            _ => None,
        }
    }

    /// Whether the safety limiter acted in the last moment.
    pub fn stereo_limiting(&self) -> bool {
        self.stereo.out.is_some()
            && self
                .stereo
                .limited
                .1
                .is_some_and(|t| t.elapsed() < LIMIT_HOLD)
    }

    /// The pair's outputs as text, e.g. "1–2".
    pub fn stereo_pair_text(&self) -> String {
        let l = self.settings.stereo.left.max(1);
        format!("{}–{}", l, l + 1)
    }

    /// Names of the tracks on the main device's outputs the stereo mix
    /// uses (a main pair only), for a warning.
    pub fn stereo_pair_overlap(&self) -> Vec<String> {
        let s = &self.settings.stereo;
        if !s.main_pair {
            return Vec::new();
        }
        let l = u32::from(s.left.max(1));
        self.show
            .tracks()
            .iter()
            .filter(|t| t.channel == l || t.channel == l + 1)
            .map(|t| t.name.clone())
            .collect()
    }

    /// Replaces how the stereo device is opened (tests).
    #[doc(hidden)]
    pub fn set_stereo_opener(&mut self, opener: StereoOpener) {
        self.stereo.opener = Some(opener);
    }

    /// The running stereo output (tests: pump and step a manual fake).
    #[doc(hidden)]
    pub fn stereo_out_mut(&mut self) -> Option<&mut StereoOut> {
        self.stereo.out.as_mut()
    }

    /// The main stream the stereo mix follows: the player's rate while it
    /// is open, else the input's.
    fn stereo_main_rate(&self) -> Option<u32> {
        self.player
            .as_ref()
            .map(osmt_engine::Player::sample_rate)
            .or_else(|| self.recorder.as_ref().map(|r| r.input().sample_rate()))
    }

    /// Whether the main device has no other output stream, so a main pair
    /// needs a stream of its own.
    fn main_outputs_free(&self) -> bool {
        self.player.is_none()
            && !self
                .recorder
                .as_ref()
                .is_some_and(osmt_engine::Recorder::has_play_output)
    }

    /// Frees the main device's outputs for the player or the play output:
    /// a main pair's own stream closes (their callbacks write the pair).
    pub(super) fn stereo_free_main_outputs(&mut self) {
        if let Some(o) = &mut self.stereo.out {
            if matches!(o.target(), StereoTarget::MainPair { .. }) {
                o.close_stream();
            }
        }
    }

    fn open_stereo(&mut self, rate: u32) -> Result<StereoOut, String> {
        let s = self.settings.stereo.clone();
        let left = s.left.max(1) - 1;
        let own = self.main_outputs_free();
        if s.main_pair {
            let Some(dev) = &self.device else {
                return Err("no audio device".into());
            };
            return StereoOut::open(
                &self.stereo.bus,
                rate,
                dev,
                StereoTarget::MainPair { left },
                own,
            )
            .map_err(|e| e.to_string());
        }
        let dev = match &mut self.stereo.opener {
            Some(open) => open(&s),
            None => osmt_engine::open_output_device(s.host.as_deref(), s.device.as_deref()),
        }
        .map_err(|e| e.to_string())?;
        StereoOut::open(
            &self.stereo.bus,
            rate,
            &dev,
            StereoTarget::Device { left },
            true,
        )
        .map_err(|e| e.to_string())
    }

    fn stereo_lost(&mut self, why: String, now: Instant) {
        self.stereo.close();
        if self.stereo.lost.is_none() {
            self.warn(format!(
                "Stereo mix stopped: {why}. Recording and the device outputs carry on; it starts again when the device returns."
            ));
        }
        self.stereo.lost = Some(why);
        self.stereo.retry_at = Some(now + RETRY);
    }

    /// Opens, moves, watches and feeds the stereo mix (every tick).
    pub(super) fn stereo_tick(&mut self, now: Instant) {
        let on = self.stereo.on;
        if let Some(p) = &self.player {
            p.set_device_outputs(!on);
        }
        if !on {
            self.stereo.close();
            return;
        }
        let (Some(rate), Some(dev)) = (self.stereo_main_rate(), &self.device) else {
            self.stereo.close();
            return;
        };
        let key: OutKey = (self.settings.stereo.clone(), dev.info.name.clone(), rate);
        if self.stereo.out.is_some() && self.stereo.key.as_ref() != Some(&key) {
            self.stereo.close();
        }
        if let Some(why) = self.stereo.out.as_mut().and_then(StereoOut::failure) {
            self.stereo_lost(why, now);
        }
        if self.stereo.out.is_none() && self.stereo.retry_at.is_none_or(|t| now >= t) {
            match self.open_stereo(rate) {
                Ok(o) => {
                    if self.stereo.lost.take().is_some() {
                        self.info("Stereo mix playing again.");
                    }
                    self.stereo.retry_at = None;
                    self.stereo.limited = (0, None);
                    self.stereo.out = Some(o);
                    self.stereo.key = Some(key);
                }
                Err(why) => self.stereo_lost(why, now),
            }
        }
        // A main pair: a stream of its own only while nothing else plays
        // on the main device.
        let free = self.main_outputs_free();
        if let (Some(o), Some(dev)) = (&mut self.stereo.out, &self.device) {
            if matches!(o.target(), StereoTarget::MainPair { .. }) {
                if free && !o.has_stream() {
                    if let Err(e) = o.open_stream(dev) {
                        let why = e.to_string();
                        self.stereo_lost(why, now);
                    }
                } else if !free && o.has_stream() {
                    o.close_stream();
                }
            }
        }
        self.stereo_sync_gains();
        if let Some(o) = &self.stereo.out {
            o.set_master_gain(mix_level_gain(self.show.stereo_mix().master_db));
            self.stereo.meter.update(o.meters(), now);
            let limited = o.status().limited_frames;
            if limited > self.stereo.limited.0 {
                self.stereo.limited = (limited, Some(now));
            }
        }
    }

    /// Sends each track's stereo-mix gains to whatever feeds the bus: the
    /// player's routes in playback, else the live inputs (summed per input
    /// channel over the available record tracks) and the play tracks'
    /// lanes.
    pub(super) fn stereo_sync_gains(&mut self) {
        if !self.stereo.on {
            return;
        }
        // In playback the sections switch at their exact samples (FR-40).
        self.section_sync_player();
        let gains = listen_gains_in(&self.show, self.mix_in_effect());
        if let Some(p) = &self.player {
            for &(id, l, r) in &gains {
                let _ = p.set_mix_gain(id, l, r);
            }
        }
        let Some(rec) = &self.recorder else { return };
        let n = rec.input().channels();
        let mut inputs = vec![(0.0f32, 0.0f32); usize::from(n)];
        for (t, &(id, l, r)) in self.show.tracks().iter().zip(&gains) {
            if t.is_play() {
                rec.set_mix_play_gain(id, l, r);
            } else if self.player.is_none() && t.is_available(u32::from(n)) {
                let i = usize::try_from(t.channel)
                    .ok()
                    .and_then(|c| c.checked_sub(1));
                if let Some(g) = i.and_then(|i| inputs.get_mut(i)) {
                    g.0 += l;
                    g.1 += r;
                }
            }
        }
        rec.set_mix_input_gains(&inputs);
    }
}
