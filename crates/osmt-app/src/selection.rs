// SPDX-License-Identifier: GPL-3.0-or-later

//! Lane selection: click, Shift-click for a range, Ctrl/Cmd-click to add
//! or remove (FR-25). Ranges follow the lane order (FR-26).

use std::collections::BTreeSet;

/// How a lane was clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// Plain click: select only this lane.
    Plain,
    /// Ctrl/Cmd-click: add or remove this lane.
    Toggle,
    /// Shift-click: select from the last clicked lane to this one.
    Range,
}

impl Click {
    /// The click kind for the given modifier keys.
    pub fn from_modifiers(m: &eframe::egui::Modifiers) -> Self {
        if m.shift {
            Click::Range
        } else if m.command {
            Click::Toggle
        } else {
            Click::Plain
        }
    }
}

/// Selected track IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    ids: BTreeSet<u32>,
    anchor: Option<u32>,
}

impl Selection {
    /// Applies a click on track `id`; `lanes` is the lane order.
    pub fn click(&mut self, id: u32, kind: Click, lanes: &[u32]) {
        match kind {
            Click::Plain => {
                self.ids.clear();
                self.ids.insert(id);
                self.anchor = Some(id);
            }
            Click::Toggle => {
                if !self.ids.remove(&id) {
                    self.ids.insert(id);
                }
                self.anchor = Some(id);
            }
            Click::Range => {
                let anchor = self.anchor.filter(|a| lanes.contains(a)).unwrap_or(id);
                let pos = |x: u32| lanes.iter().position(|&l| l == x);
                if let (Some(a), Some(b)) = (pos(anchor), pos(id)) {
                    self.ids = lanes[a.min(b)..=a.max(b)].iter().copied().collect();
                } else {
                    self.ids = [id].into();
                }
                self.anchor = Some(anchor);
            }
        }
    }

    /// Whether `id` is selected.
    pub fn contains(&self, id: u32) -> bool {
        self.ids.contains(&id)
    }

    /// Selected IDs in ascending order.
    pub fn ids(&self) -> Vec<u32> {
        self.ids.iter().copied().collect()
    }

    /// Selected IDs in lane order.
    pub fn in_lane_order(&self, lanes: &[u32]) -> Vec<u32> {
        lanes
            .iter()
            .copied()
            .filter(|id| self.ids.contains(id))
            .collect()
    }

    /// Number of selected lanes.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether nothing is selected.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Selects nothing.
    pub fn clear(&mut self) {
        self.ids.clear();
        self.anchor = None;
    }

    /// Selects all of `lanes`.
    pub fn select_all(&mut self, lanes: &[u32]) {
        self.ids = lanes.iter().copied().collect();
    }

    /// Forgets IDs that are no longer lanes (tracks removed).
    pub fn retain(&mut self, lanes: &[u32]) {
        self.ids.retain(|id| lanes.contains(id));
        if self.anchor.is_some_and(|a| !lanes.contains(&a)) {
            self.anchor = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_toggle_and_range_follow_lane_order() {
        // Lane order differs from track order (FR-26).
        let lanes = [4, 1, 3, 2, 5];
        let mut s = Selection::default();
        s.click(1, Click::Plain, &lanes);
        assert_eq!(s.ids(), [1]);
        s.click(2, Click::Range, &lanes);
        assert_eq!(s.in_lane_order(&lanes), [1, 3, 2]);
        s.click(5, Click::Toggle, &lanes);
        assert_eq!(s.ids(), [1, 2, 3, 5]);
        s.click(3, Click::Toggle, &lanes);
        assert_eq!(s.ids(), [1, 2, 5]);
        // Range from the last clicked lane (3) back to 4.
        s.click(4, Click::Range, &lanes);
        assert_eq!(s.in_lane_order(&lanes), [4, 1, 3]);
        s.click(2, Click::Plain, &lanes);
        assert_eq!(s.ids(), [2]);
        s.retain(&[1, 3]);
        assert!(s.is_empty());
        s.click(3, Click::Range, &[1, 3]);
        assert_eq!(s.ids(), [3]);
    }
}
