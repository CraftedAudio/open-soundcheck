// SPDX-License-Identifier: GPL-3.0-or-later

//! The click in the controller (FR-30): its settings in the show, on/off
//! (never saved: off when the app starts), and tempos set by hand.
//!
//! The click plays on its play track through the recorder's play output,
//! while recording and while stopped (practice), not in playback of a
//! recording. Song start markers with a BPM change its tempo in the engine.

use osmt_core::click::initial_tempo;
use osmt_core::setlist::{bpm_text, round_bpm, valid_bpm};
use osmt_core::{ClickSettings, Tempo};

use super::{msg, AppResult, Controller};

impl Controller {
    /// The show's click settings, if a click track is chosen.
    pub fn click_settings(&self) -> Option<&ClickSettings> {
        self.show.click.as_ref()
    }

    /// Sets (or with `None`, removes) the click settings. Applies at once.
    pub fn set_click_settings(&mut self, settings: Option<ClickSettings>) {
        let settings = settings.map(|mut c| {
            c.repair();
            c
        });
        if self.show.click == settings {
            return;
        }
        self.edit_show(|s| s.click = settings);
        if self.show.click.is_none() && self.click_on() {
            let _ = self.set_click_on(false);
        }
        self.sync_click();
    }

    /// Why the click cannot sound, if it cannot: no track chosen, or its
    /// track is not a play track or not on the device's outputs.
    pub fn click_problem(&self) -> Option<String> {
        if self.show.click.is_none() {
            return Some("Choose a play track for the click (Setlist → Click).".into());
        }
        if let Some(p) = self.show.click_problem() {
            return Some(p.into());
        }
        let c = self.show.click.as_ref()?;
        let outs = self
            .device
            .as_ref()
            .map_or(0, |d| u32::from(d.info.output_channels));
        let on_device = self
            .show
            .play_tracks(outs)
            .iter()
            .any(|t| t.id == c.track_id);
        (!on_device).then(|| "The click's track is above the device's outputs.".into())
    }

    /// Whether the click is on.
    pub fn click_on(&self) -> bool {
        self.recorder.as_ref().is_some_and(|r| r.click().0)
    }

    /// The click's tempo, once it has one.
    pub fn click_tempo(&self) -> Option<Tempo> {
        self.recorder.as_ref().and_then(|r| r.click().1)
    }

    /// Switches the click on or off. On: the current song's tempo goes on
    /// if it set one, else the next song's, else the last tempo, else 120
    /// BPM in 4/4, with beat 1 now. Not in playback.
    pub fn set_click_on(&mut self, on: bool) -> AppResult<()> {
        if on {
            if let Some(p) = self.click_problem() {
                return msg(p);
            }
            if self.mode() == super::Mode::Playing {
                return msg("The click plays while recording or stopped, not in playback.");
            }
            // The paused player holds the outputs: let the play output have them.
            if self.player.is_some() {
                self.close_player();
            }
        }
        let fallback = initial_tempo(
            self.setlist(),
            self.current_song().map(|s| s.id),
            self.next_song().map(|s| s.id),
            self.click_tempo(),
        );
        self.sync_click();
        let Some(r) = &self.recorder else {
            return msg("Open an audio device first.");
        };
        r.set_click_on(on, fallback);
        Ok(())
    }

    /// Click on/off (hotkey C, the transport button).
    pub fn toggle_click(&mut self) -> AppResult<()> {
        self.set_click_on(!self.click_on())
    }

    /// Sets the click tempo by hand (remote, tap): from the next beat on,
    /// keeping the bar. The beats per bar stay as they are.
    pub fn set_click_bpm(&mut self, bpm: f64) -> AppResult<()> {
        if !valid_bpm(bpm) {
            return msg(format!("{bpm} BPM is out of range."));
        }
        let beats = self
            .click_tempo()
            .map(|t| t.beats_per_bar)
            .or_else(|| self.tap_song().map(|s| u32::from(s.time_signature()[0])))
            .unwrap_or(4);
        let Some(t) = Tempo::new(bpm, beats) else {
            return msg(format!("{bpm} BPM is out of range."));
        };
        let Some(r) = &self.recorder else {
            return msg("Open an audio device first.");
        };
        r.set_click_tempo(t);
        Ok(())
    }

    /// Uses the tapped BPM for the click (FR-30). Returns it.
    pub fn use_tapped_for_click(&mut self) -> AppResult<f64> {
        let Some(bpm) = self.tapped_bpm() else {
            return msg("Tap at least 4 times first.");
        };
        let bpm = round_bpm(bpm);
        self.set_click_bpm(bpm)?;
        self.info(format!("Click: {} BPM from the next beat.", bpm_text(bpm)));
        Ok(bpm)
    }

    /// Hands the click settings to the recorder when they changed (or the
    /// recorder is new). A click whose track cannot play is silent.
    pub(super) fn sync_click(&mut self) {
        let want = self
            .click_problem()
            .is_none()
            .then(|| self.show.click.clone())
            .flatten();
        if self.play.click_sent.as_ref() == Some(&want) {
            return;
        }
        if let Some(r) = &self.recorder {
            r.set_click(want.clone());
            self.play.click_sent = Some(want);
        }
    }
}
