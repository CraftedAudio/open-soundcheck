// SPDX-License-Identifier: GPL-3.0-or-later

//! Auto-marker levels on the disk writer (FR-27, NFR-01).
//!
//! The writer already copies each recording track's samples out of the
//! interleaved block; [`AutoLevels`] adds them up into 10 ms RMS windows and
//! feeds the loudest watched track's level to the [`AutoMarker`] detector.
//! Nothing here runs in the audio callback.

use std::collections::VecDeque;

use osmt_core::{AutoEvent, AutoMarker, AutoMarkerSettings, AutoState};

/// Level window length in seconds.
pub const WINDOW_SECONDS: f64 = 0.010;

/// Level measurement plus detector for one recording.
#[derive(Debug)]
pub(crate) struct AutoLevels {
    det: AutoMarker,
    /// Per recording track: its index among the watched tracks, if watched.
    watch: Vec<Option<usize>>,
    win: usize,
    /// Frames already in the current window.
    pos: usize,
    /// Device frame where the current window started; set by the first block.
    first: Option<u64>,
    /// Sum of squares of the current window, per watched track.
    sums: Vec<f64>,
    /// Sums of the windows completed in the current block, per watched track.
    done: Vec<Vec<f64>>,
    /// Frames of markers (manual, remote, Go) not yet applied to the
    /// detector, in order.
    marker_starts: VecDeque<u64>,
    /// Frames of markers that started a song, until the writer places them.
    started_by: Vec<u64>,
}

impl AutoLevels {
    /// Watches the recording tracks whose IDs are in `settings.track_ids`
    /// (all of them if `None`). `None` if no recording track is watched.
    pub(crate) fn new(
        settings: &AutoMarkerSettings,
        sample_rate: u32,
        track_ids: &[u32],
    ) -> Option<Self> {
        let mut n = 0;
        let watch: Vec<Option<usize>> = track_ids
            .iter()
            .map(|id| {
                let watched = settings
                    .track_ids
                    .as_ref()
                    .is_none_or(|ids| ids.contains(id));
                watched.then(|| {
                    n += 1;
                    n - 1
                })
            })
            .collect();
        if n == 0 {
            return None;
        }
        let win = ((f64::from(sample_rate) * WINDOW_SECONDS).round() as usize).max(1);
        Some(AutoLevels {
            det: AutoMarker::new(settings, sample_rate),
            watch,
            win,
            pos: 0,
            first: None,
            sums: vec![0.0; n],
            done: vec![Vec::new(); n],
            marker_starts: VecDeque::new(),
            started_by: Vec::new(),
        })
    }

    /// The detector's state.
    pub(crate) fn state(&self) -> AutoState {
        self.det.state()
    }

    /// Notes the device frame where the next block starts (once).
    pub(crate) fn begin_block(&mut self, frame: u64) {
        self.first.get_or_insert(frame);
    }

    /// Adds one recording track's samples for the current block. Every
    /// watched track must get the same number of samples per block.
    pub(crate) fn add(&mut self, track: usize, samples: &[f32]) {
        let Some(Some(k)) = self.watch.get(track).copied() else {
            return;
        };
        let mut pos = self.pos;
        let mut sum = self.sums[k];
        for &s in samples {
            sum += f64::from(s) * f64::from(s);
            pos += 1;
            if pos == self.win {
                self.done[k].push(sum);
                sum = 0.0;
                pos = 0;
            }
        }
        self.sums[k] = sum;
    }

    /// Ends a block of `frames` frames: feeds every completed window to the
    /// detector and appends what it found to `out`.
    pub(crate) fn end_block(&mut self, frames: usize, out: &mut Vec<AutoEvent>) {
        let Some(mut first) = self.first else {
            return;
        };
        let windows = self.done[0].len();
        let win = self.win as u64;
        for j in 0..windows {
            self.apply_marker_starts(first);
            let loudest = self.done.iter().map(|d| d[j]).fold(0.0, f64::max);
            let level = (loudest / self.win as f64).sqrt();
            out.extend(self.det.push_window(first, win, level));
            first += win;
        }
        for d in &mut self.done {
            d.clear();
        }
        self.first = Some(first);
        self.pos = (self.pos + frames) % self.win;
    }

    /// A marker (manual, remote, Go) at device frame `at` starts a song for
    /// the detector (see [`AutoMarker::song_started_elsewhere`]), applied
    /// before the first window from `at` on, so the detector does not also
    /// mark the song itself.
    pub(crate) fn song_started_at(&mut self, at: u64) {
        let i = self.marker_starts.partition_point(|&f| f <= at);
        self.marker_starts.insert(i, at);
    }

    /// Whether the marker at `at` started a song (it was applied to the
    /// detector outside a song). Each answer is given once.
    pub(crate) fn marker_started_song(&mut self, at: u64) -> bool {
        // A marker the writer reaches before any window covers it: apply now.
        self.apply_marker_starts(at);
        match self.started_by.iter().position(|&f| f == at) {
            Some(i) => {
                self.started_by.swap_remove(i);
                true
            }
            None => false,
        }
    }

    /// Applies the marker starts at or before `frame`.
    fn apply_marker_starts(&mut self, frame: u64) {
        while self.marker_starts.front().is_some_and(|&f| f <= frame) {
            if let Some(f) = self.marker_starts.pop_front() {
                if self.det.song_started_elsewhere() {
                    self.started_by.push(f);
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn settings() -> AutoMarkerSettings {
        AutoMarkerSettings {
            enabled: true,
            silence_s: 1.0,
            min_sound_s: 0.1,
            ..Default::default()
        }
    }

    /// Feeds `frames` frames of `level` on track 0 (track 1 silent) in odd
    /// block sizes, starting at device frame `*at`.
    fn feed(l: &mut AutoLevels, at: &mut u64, frames: usize, level: f32) -> Vec<AutoEvent> {
        let mut out = Vec::new();
        let mut left = frames;
        while left > 0 {
            let n = left.min(333);
            l.begin_block(*at);
            l.add(0, &vec![level; n]);
            l.add(1, &vec![0.0; n]);
            l.end_block(n, &mut out);
            *at += n as u64;
            left -= n;
        }
        out
    }

    #[test]
    fn windows_line_up_across_odd_block_sizes() {
        let rate = 1000; // windows of 10 frames
        let mut l = AutoLevels::new(&settings(), rate, &[1, 2]).unwrap();
        let mut at = 5_000; // recording started at device frame 5000
        assert!(feed(&mut l, &mut at, 1_200, 0.0).is_empty());
        assert_eq!(l.state(), AutoState::Silent);
        let ev = feed(&mut l, &mut at, 500, 0.5);
        assert_eq!(ev, [AutoEvent::SongStart { at: 6_200 }]);
        let ev = feed(&mut l, &mut at, 1_000, 0.0);
        assert_eq!(ev, [AutoEvent::SongEnd { at: 6_700 }]);
    }

    #[test]
    fn only_watched_tracks_count() {
        let s = AutoMarkerSettings {
            track_ids: Some(vec![2]),
            ..settings()
        };
        let mut l = AutoLevels::new(&s, 1000, &[1, 2]).unwrap();
        let mut at = 0;
        feed(&mut l, &mut at, 1_200, 0.0);
        // Track 1 (index 0) is loud but not watched.
        assert!(feed(&mut l, &mut at, 2_000, 0.5).is_empty());
        assert!(
            AutoLevels::new(&s, 1000, &[1, 3]).is_none(),
            "nothing watched"
        );
    }
}
