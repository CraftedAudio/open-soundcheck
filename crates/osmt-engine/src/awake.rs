// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeping the computer awake (FR-46): while a schedule is armed and while
//! recording, the app asks the system not to sleep; the display may sleep.
//! Goes through the `keepawake` crate (Windows `SetThreadExecutionState`,
//! macOS an IOKit power assertion, Linux the logind inhibitor).

/// Keeps the computer awake until dropped.
pub struct StayAwake {
    _held: keepawake::KeepAwake,
}

impl std::fmt::Debug for StayAwake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StayAwake")
    }
}

impl StayAwake {
    /// Asks the system not to sleep (idle or system sleep; the display may
    /// still sleep), giving `reason` where the system shows one. `Err` with
    /// the system's reason when it refuses.
    pub fn new(reason: &str) -> std::result::Result<Self, String> {
        keepawake::Builder::default()
            .idle(true)
            .sleep(true)
            .reason(reason)
            .app_name("Open Soundcheck MT")
            .app_reverse_domain("io.github.craftedaudio.open-soundcheck")
            .create()
            .map(|k| StayAwake { _held: k })
            .map_err(|e| e.to_string())
    }
}
