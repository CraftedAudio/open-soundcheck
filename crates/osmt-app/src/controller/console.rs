// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel names and scene recalls in the controller (FR-28): the
//! show's console settings, applying an import, and the scene watch that
//! places a marker on each scene recall while recording (Milestone 16).
//!
//! The watch runs on its own thread; its events are handled in
//! [`Controller::tick`], and markers go through the same method as the
//! remote's ([`Controller::add_marker_from`] with source "console"), so a
//! console marker also starts a song for auto-markers (FR-27).

use crossbeam_channel::{unbounded, Receiver};
use std::collections::BTreeMap;

use osmt_console::{
    scene_marker_name, ConsoleRoute, ConsoleSettings, ImportPlan, RoutePlan, SceneWatch,
    WatchEvent, WatchTiming,
};
use osmt_core::MarkerSource;

use super::{msg, AppResult, Controller};

/// The scene-recall connection, for the status bar and the Console window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleLink {
    /// Markers on scene recall are off (or no address is set).
    Off,
    /// Connecting for the first time.
    Connecting,
    /// Connected.
    Connected {
        /// Model, if the console reports it.
        model: Option<String>,
    },
    /// Lost or not reachable; retrying.
    Lost {
        /// Why.
        reason: String,
    },
}

struct Watching {
    // Held only to keep the watch running; dropping it stops the thread
    // (first, before the channel goes away).
    _watch: SceneWatch,
    rx: Receiver<WatchEvent>,
    /// The console watched (kind, address, MIDI channel; the marker
    /// setting is always on here).
    key: ConsoleSettings,
}

/// The controller's console part.
pub(super) struct ConsoleCtl {
    watching: Option<Watching>,
    link: ConsoleLink,
    timing: WatchTiming,
}

impl Default for ConsoleCtl {
    fn default() -> Self {
        ConsoleCtl {
            watching: None,
            link: ConsoleLink::Off,
            timing: WatchTiming::default(),
        }
    }
}

impl Controller {
    /// The show's console settings (defaults if none are saved).
    pub fn console_settings(&self) -> ConsoleSettings {
        self.show.console.clone().unwrap_or_default()
    }

    /// Replaces the show's console settings. The scene watch follows at the
    /// next [`tick`](Self::tick).
    pub fn set_console_settings(&mut self, settings: ConsoleSettings) {
        if self.show.console.as_ref() != Some(&settings) {
            self.edit_show(|s| s.console = Some(settings));
        }
    }

    /// Switches markers on scene recall on or off.
    pub fn set_scene_markers(&mut self, on: bool) {
        let mut s = self.console_settings();
        s.markers_on_scene_recall = on;
        self.set_console_settings(s);
    }

    /// The scene-recall connection.
    pub fn console_link(&self) -> &ConsoleLink {
        &self.console.link
    }

    /// Timings of the scene watch (tests use short ones). Takes effect at
    /// the next connection.
    pub fn set_console_timing(&mut self, timing: WatchTiming) {
        self.console.timing = timing;
    }

    /// Applies an import made with [`ImportPlan::new`] from the current
    /// show. Refused while recording (names and channels are locked).
    /// Returns how many tracks changed or were added.
    pub fn import_names(&mut self, plan: &ImportPlan, source: &str) -> AppResult<usize> {
        if self.rec.is_some() {
            return msg("Track names cannot be imported while recording.");
        }
        let n = self.edit_show(|s| plan.apply(s))?;
        self.info(format!("Imported names from {source}: {n} tracks changed."));
        Ok(n)
    }

    /// Sets which console channel strip a track's name, color and mix come
    /// from (v0.7.1): `None` for the strip with its channel number,
    /// [`ConsoleRoute::None`] for no strip. Refused while recording, like
    /// names and channels.
    pub fn set_console_route(&mut self, id: u32, route: Option<ConsoleRoute>) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Console channels cannot be changed while recording.");
        }
        self.edit_show(|s| s.set_console_route(id, route))?;
        Ok(())
    }

    /// Applies console channels read from a console's routing ([`RoutePlan`]
    /// made from the current show), with `picks` for the ambiguous tracks
    /// the user resolved. Refused while recording. Returns how many tracks
    /// changed.
    pub fn apply_console_routes(
        &mut self,
        plan: &RoutePlan,
        picks: &BTreeMap<u32, ConsoleRoute>,
    ) -> AppResult<usize> {
        if self.rec.is_some() {
            return msg("Console channels cannot be changed while recording.");
        }
        let n = self.edit_show(|s| plan.apply(s, picks))?;
        self.info(format!(
            "Console channels read from the console's routing: {n} tracks changed."
        ));
        Ok(n)
    }

    /// Starts, restarts or stops the scene watch to match the show, and
    /// handles its events.
    pub(super) fn console_tick(&mut self) {
        let mut s = self.console_settings();
        s.address = s.address.trim().to_owned();
        s.midi_channel = s.kind.is_allen_heath().then(|| s.midi_channel());
        let want = (s.markers_on_scene_recall && !s.address.is_empty()).then_some(s);
        let have = self.console.watching.as_ref().map(|w| w.key.clone());
        if want != have {
            self.console.watching = None; // stops the old watch
            self.console.link = ConsoleLink::Off;
            if let Some(key) = want {
                self.start_console_watch(key);
            }
        }
        let events: Vec<WatchEvent> = match &self.console.watching {
            Some(w) => w.rx.try_iter().collect(),
            None => return,
        };
        for e in events {
            self.on_console_event(e);
        }
    }

    fn start_console_watch(&mut self, key: ConsoleSettings) {
        let (tx, rx) = unbounded();
        let wake = self.wake_cell();
        let started = SceneWatch::watch_console(&key, self.console.timing, move |e| {
            let _ = tx.send(e);
            if let Some(w) = wake.get() {
                w();
            }
        });
        match started {
            Ok(watch) => {
                self.console.link = ConsoleLink::Connecting;
                self.console.watching = Some(Watching {
                    _watch: watch,
                    rx,
                    key,
                });
            }
            Err(e) => {
                self.console.link = ConsoleLink::Lost {
                    reason: e.to_string(),
                };
                self.error(format!("Console: cannot start watching: {e}"));
            }
        }
    }

    fn on_console_event(&mut self, e: WatchEvent) {
        match e {
            WatchEvent::Connected { model } => {
                self.info(format!(
                    "Console connected{}: scene recalls place markers while recording.",
                    model
                        .as_deref()
                        .map(|m| format!(" ({m})"))
                        .unwrap_or_default()
                ));
                self.console.link = ConsoleLink::Connected { model };
            }
            WatchEvent::Lost { reason } => {
                self.warn(format!("Console not reachable: {reason}. Retrying."));
                self.console.link = ConsoleLink::Lost { reason };
            }
            WatchEvent::SceneRecalled { scene, name } => {
                let marker = scene_marker_name(&scene, &name);
                if self.rec.is_some() {
                    match self.add_marker_from(Some(&marker), MarkerSource::Console) {
                        Ok(()) => self.info(format!(
                            "Console: scene {scene} recalled: marker \"{marker}\"."
                        )),
                        Err(e) => self.error(format!("Console marker: {e}")),
                    }
                } else {
                    self.info(format!(
                        "Console: scene {scene} (\"{marker}\") recalled; not recording, so no marker."
                    ));
                }
            }
        }
    }
}
