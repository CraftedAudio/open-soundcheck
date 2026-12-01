// SPDX-License-Identifier: GPL-3.0-or-later

//! Record-safe stop (FR-06): while recording, Stop needs a double-click or
//! holding the button for [`HOLD`], so a stray click cannot end a show.

use std::time::{Duration, Instant};

/// How long Stop must be held.
pub const HOLD: Duration = Duration::from_millis(1000);

/// Hold / double-click state of the Stop button.
#[derive(Debug, Clone, Default)]
pub struct StopGuard {
    held_since: Option<Instant>,
    fired: bool,
}

impl StopGuard {
    /// Feeds one frame of button state. Returns `true` once when the stop
    /// is confirmed: on a double-click, or when the button has been held
    /// for [`HOLD`]. After a confirmed hold, the button must be released
    /// before it can confirm again.
    pub fn update(&mut self, down: bool, double_clicked: bool, now: Instant) -> bool {
        if double_clicked && !self.fired {
            self.fired = true;
            self.held_since = None;
            return true;
        }
        if !down {
            self.held_since = None;
            self.fired = false;
            return false;
        }
        if self.fired {
            return false;
        }
        let since = *self.held_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= HOLD {
            self.fired = true;
            self.held_since = None;
            return true;
        }
        false
    }

    /// Hold progress 0..1, for drawing.
    pub fn progress(&self, now: Instant) -> f32 {
        self.held_since.map_or(0.0, |s| {
            (now.saturating_duration_since(s).as_secs_f32() / HOLD.as_secs_f32()).min(1.0)
        })
    }

    /// Forgets any hold in progress.
    pub fn reset(&mut self) {
        *self = StopGuard::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_click_never_stops() {
        let t = Instant::now();
        let mut g = StopGuard::default();
        assert!(!g.update(true, false, t));
        assert!(!g.update(true, false, t + Duration::from_millis(200)));
        assert!(!g.update(false, false, t + Duration::from_millis(250)));
        assert_eq!(g.progress(t), 0.0);
        // A new press starts the hold from zero.
        assert!(!g.update(true, false, t + Duration::from_millis(900)));
        assert!(!g.update(true, false, t + Duration::from_millis(1800)));
    }

    #[test]
    fn hold_confirms_once_until_released() {
        let t = Instant::now();
        let mut g = StopGuard::default();
        assert!(!g.update(true, false, t));
        assert!((g.progress(t + Duration::from_millis(500)) - 0.5).abs() < 0.01);
        assert!(g.update(true, false, t + HOLD));
        assert!(!g.update(true, false, t + HOLD * 3));
        assert!(!g.update(false, false, t + HOLD * 4));
        assert!(!g.update(true, false, t + HOLD * 5));
        assert!(g.update(true, false, t + HOLD * 6));
    }

    #[test]
    fn double_click_confirms() {
        let t = Instant::now();
        let mut g = StopGuard::default();
        assert!(g.update(false, true, t));
        assert!(!g.update(false, false, t));
        assert!(g.update(false, true, t));
    }
}
