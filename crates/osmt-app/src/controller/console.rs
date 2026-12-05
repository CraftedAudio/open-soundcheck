// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel names in the controller (FR-28): the show's console
//! settings and applying an import.

use osmt_console::{ConsoleSettings, ImportPlan};

use super::{msg, AppResult, Controller};

impl Controller {
    /// The show's console settings (defaults if none are saved).
    pub fn console_settings(&self) -> ConsoleSettings {
        self.show.console.clone().unwrap_or_default()
    }

    /// Replaces the show's console settings.
    pub fn set_console_settings(&mut self, settings: ConsoleSettings) {
        if self.show.console.as_ref() != Some(&settings) {
            self.edit_show(|s| s.console = Some(settings));
        }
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
}
