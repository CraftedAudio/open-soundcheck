// SPDX-License-Identifier: GPL-3.0-or-later

//! Timeline view math (FR-12): sample ↔ pixel, zoom, scroll, ruler ticks.
//! Positions are samples on the session timeline (takes end to end).

/// Closest zoom: samples per pixel.
pub const MIN_SAMPLES_PER_PX: f64 = 1.0;
/// Farthest zoom: samples per pixel (about 6 h across 1,000 px at 48 kHz).
pub const MAX_SAMPLES_PER_PX: f64 = 1_048_576.0;

/// The visible part of the timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineView {
    /// Sample at the left edge.
    pub start: f64,
    /// Samples per pixel.
    pub samples_per_px: f64,
}

impl Default for TimelineView {
    fn default() -> Self {
        TimelineView {
            start: 0.0,
            samples_per_px: 2048.0,
        }
    }
}

impl TimelineView {
    /// X offset (from the left edge of the lane area) of a sample.
    pub fn x_of(&self, sample: f64) -> f32 {
        ((sample - self.start) / self.samples_per_px) as f32
    }

    /// Sample at an x offset (clamped at 0).
    pub fn sample_at(&self, x: f32) -> u64 {
        (self.start + f64::from(x) * self.samples_per_px)
            .max(0.0)
            .round() as u64
    }

    /// Visible sample range for a lane area `width` pixels wide.
    pub fn visible(&self, width: f32) -> (f64, f64) {
        (
            self.start,
            self.start + f64::from(width) * self.samples_per_px,
        )
    }

    /// Zooms by `factor` (> 1 zooms in) keeping the sample under `anchor_x` fixed.
    pub fn zoom_at(&mut self, factor: f64, anchor_x: f32) {
        if !(factor.is_finite() && factor > 0.0) {
            return;
        }
        let anchor = self.start + f64::from(anchor_x) * self.samples_per_px;
        self.samples_per_px =
            (self.samples_per_px / factor).clamp(MIN_SAMPLES_PER_PX, MAX_SAMPLES_PER_PX);
        self.start = (anchor - f64::from(anchor_x) * self.samples_per_px).max(0.0);
    }

    /// Scrolls by `dx` pixels (positive moves later in time).
    pub fn scroll_px(&mut self, dx: f32) {
        self.start = (self.start + f64::from(dx) * self.samples_per_px).max(0.0);
    }

    /// Keeps the view within `[0, length]` with at least a little of the
    /// timeline visible.
    pub fn clamp(&mut self, length: u64, width: f32) {
        let span = f64::from(width.max(1.0)) * self.samples_per_px;
        let max_start = (length as f64 - span * 0.5).max(0.0);
        self.start = self.start.clamp(0.0, max_start);
    }

    /// Shows the whole timeline in `width` pixels.
    pub fn fit(&mut self, length: u64, width: f32) {
        self.start = 0.0;
        self.samples_per_px = (length.max(1) as f64 / f64::from(width.max(1.0)) * 1.05)
            .clamp(MIN_SAMPLES_PER_PX, MAX_SAMPLES_PER_PX);
    }

    /// Scrolls so `pos` stays visible: when it passes 90 % of the width,
    /// the view pages forward so `pos` sits at 10 % (recording / playback
    /// follow). Returns whether the view moved.
    pub fn follow(&mut self, pos: u64, width: f32) -> bool {
        let x = self.x_of(pos as f64);
        if x < 0.0 || x > width * 0.9 {
            self.start = (pos as f64 - f64::from(width) * 0.1 * self.samples_per_px).max(0.0);
            true
        } else {
            false
        }
    }
}

/// Snaps `pos` to the nearest of `targets` within `tolerance` samples
/// (selection edges to markers, FR-24).
pub fn snap(pos: u64, targets: &[u64], tolerance: u64) -> u64 {
    targets
        .iter()
        .copied()
        .filter(|&t| t.abs_diff(pos) <= tolerance)
        .min_by_key(|&t| t.abs_diff(pos))
        .unwrap_or(pos)
}

/// A ruler tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    /// Timeline position.
    pub sample: u64,
    /// Label, e.g. "1:30".
    pub label: String,
}

/// Label steps in seconds.
const STEPS: [f64; 16] = [
    0.01, 0.05, 0.1, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0,
    3600.0,
];

/// Ruler ticks for a lane area `width` pixels wide, at least `min_px`
/// apart.
pub fn ticks(view: &TimelineView, width: f32, sample_rate: u32, min_px: f32) -> Vec<Tick> {
    let rate = f64::from(sample_rate.max(1));
    let px_per_sec = rate / view.samples_per_px;
    let step = STEPS
        .iter()
        .copied()
        .find(|s| s * px_per_sec >= f64::from(min_px))
        .unwrap_or(7200.0);
    let (a, b) = view.visible(width);
    let first = (a / rate / step).ceil() as u64;
    let last = (b / rate / step).floor() as u64;
    (first..=last)
        .take(1000)
        .map(|i| {
            let secs = i as f64 * step;
            Tick {
                sample: (secs * rate).round() as u64,
                label: format_secs(secs, step < 1.0),
            }
        })
        .collect()
}

/// `H:MM:SS` / `M:SS`, with tenths or hundredths when `fine`.
pub fn format_secs(secs: f64, fine: bool) -> String {
    let secs = secs.max(0.0);
    let whole = secs.floor() as u64;
    let (h, m, s) = (whole / 3600, (whole / 60) % 60, whole % 60);
    let base = if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    };
    if fine {
        format!(
            "{base}.{:02}",
            ((secs - whole as f64) * 100.0).floor() as u64
        )
    } else {
        base
    }
}

/// Timeline position as `H:MM:SS.t` (transport display).
pub fn format_position(samples: u64, sample_rate: u32) -> String {
    let secs = samples as f64 / f64::from(sample_rate.max(1));
    let whole = secs.floor() as u64;
    let tenths = ((secs - whole as f64) * 10.0).floor() as u64;
    format!(
        "{}:{:02}:{:02}.{tenths}",
        whole / 3600,
        (whole / 60) % 60,
        whole % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_and_samples_round_trip() {
        let v = TimelineView {
            start: 48_000.0,
            samples_per_px: 100.0,
        };
        assert_eq!(v.x_of(48_000.0), 0.0);
        assert_eq!(v.x_of(58_000.0), 100.0);
        assert_eq!(v.sample_at(100.0), 58_000);
        assert_eq!(v.sample_at(-1000.0), 0);
    }

    #[test]
    fn zoom_keeps_the_anchor_and_clamps() {
        let mut v = TimelineView {
            start: 10_000.0,
            samples_per_px: 100.0,
        };
        let before = v.sample_at(250.0);
        v.zoom_at(2.0, 250.0);
        assert_eq!(v.samples_per_px, 50.0);
        assert_eq!(v.sample_at(250.0), before);
        v.zoom_at(1e9, 0.0);
        assert_eq!(v.samples_per_px, MIN_SAMPLES_PER_PX);
        v.zoom_at(1e-12, 0.0);
        assert_eq!(v.samples_per_px, MAX_SAMPLES_PER_PX);
        v.zoom_at(f64::NAN, 0.0);
        assert_eq!(v.samples_per_px, MAX_SAMPLES_PER_PX);
    }

    #[test]
    fn scroll_clamp_fit_follow() {
        let mut v = TimelineView::default();
        v.scroll_px(-50.0);
        assert_eq!(v.start, 0.0);
        v.fit(1_000_000, 1000.0);
        assert!(v.x_of(1_000_000.0) <= 1000.0);
        v.start = 5e9;
        v.clamp(1_000_000, 1000.0);
        assert!(v.start < 1_000_000.0);
        let mut v = TimelineView {
            start: 0.0,
            samples_per_px: 10.0,
        };
        assert!(!v.follow(5_000, 1000.0));
        assert!(v.follow(9_500, 1000.0));
        assert_eq!(v.x_of(9_500.0), 100.0);
    }

    #[test]
    fn snaps_to_the_nearest_marker_in_range() {
        let m = [1000, 2000, 2100];
        assert_eq!(snap(1050, &m, 100), 1000);
        assert_eq!(snap(2060, &m, 100), 2100);
        assert_eq!(snap(1500, &m, 100), 1500);
        assert_eq!(snap(5, &[], 100), 5);
    }

    #[test]
    fn ticks_are_spaced_and_labelled() {
        let v = TimelineView {
            start: 0.0,
            samples_per_px: 480.0, // 100 px per second at 48 kHz
        };
        let t = ticks(&v, 1000.0, 48_000, 80.0);
        assert_eq!(t[0].sample, 0);
        assert_eq!(t[1].sample, 48_000);
        assert_eq!(t[1].label, "0:01");
        assert_eq!(t.len(), 11);
        assert_eq!(format_secs(3725.0, false), "1:02:05");
        assert_eq!(format_secs(1.25, true), "0:01.25");
        assert_eq!(format_position(48_000 * 61 + 24_000, 48_000), "0:01:01.5");
    }
}
