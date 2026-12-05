// SPDX-License-Identifier: GPL-3.0-or-later

//! Auto-markers in the controller (FR-27): the show's settings, switching
//! them live while recording, and the detector's state for the UI.

use osmt_core::{AutoMarkerSettings, AutoState};

use super::Controller;

impl Controller {
    /// The show's auto-marker settings (defaults, off, if none are saved).
    pub fn auto_markers(&self) -> AutoMarkerSettings {
        self.show.auto_marker_settings()
    }

    /// Whether auto-markers are on in the show.
    pub fn auto_markers_on(&self) -> bool {
        self.show.auto_marker_settings().enabled
    }

    /// The detector's state while recording with auto-markers on; `None`
    /// when off or not recording.
    pub fn auto_marker_state(&self) -> Option<AutoState> {
        self.auto_state
    }

    /// Switches auto-markers on or off (show setting, and live while
    /// recording).
    pub fn set_auto_markers_on(&mut self, on: bool) {
        let mut s = self.auto_markers();
        if s.enabled == on {
            return;
        }
        s.enabled = on;
        self.set_auto_markers(s);
    }

    /// Replaces the auto-marker settings. While recording, a change restarts
    /// the detector (it waits for silence again).
    pub fn set_auto_markers(&mut self, mut settings: AutoMarkerSettings) {
        settings.repair();
        if settings == self.auto_markers() && self.show.auto_markers.is_some() {
            return;
        }
        self.edit_show(|s| s.auto_markers = Some(settings.clone()));
        if self.rec.is_some() {
            if let Some(r) = &self.recorder {
                if let Err(e) = r.set_auto_markers(Some(settings)) {
                    self.error(format!("Auto-markers: {e}"));
                }
            }
        }
    }
}
