// SPDX-License-Identifier: GPL-3.0-or-later

//! Setlist, pacing and tap tempo (FR-29, FR-30; SPEC "Setlist and pacing").
//!
//! - [`Setlist`]: songs in order with targets, BPM and time signature, plus
//!   the changeover time, stored in the show config (`setlist`, v2).
//! - [`SetlistCursor`]: which song the next song start takes.
//! - [`pacing`]: the current song, its time against its target, and how far
//!   ahead or behind the set the show is.
//! - [`TapTempo`]: BPM from tapped beats.
//!
//! Plain state and arithmetic: no audio, threads or clocks of its own.

use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Lowest and highest BPM kept (others are dropped on load).
pub const BPM_RANGE: (f64, f64) = (20.0, 400.0);
/// Longest target or changeover, in seconds (10 hours).
pub const MAX_SECONDS: u32 = 36_000;
/// Fewest taps that give a BPM.
pub const MIN_TAPS: usize = 4;
/// Most taps averaged.
pub const MAX_TAPS: usize = 8;
/// Taps further apart than this start over.
pub const TAP_RESET: Duration = Duration::from_secs(2);

/// One song in the setlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Song {
    /// Stable ID; markers refer to it (`song`).
    pub id: u32,
    /// Song name; never empty.
    pub name: String,
    /// Planned length in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_s: Option<u32>,
    /// Tempo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    /// Time signature (beats, note value); `None` means 4/4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_sig: Option<[u8; 2]>,
    /// Whether an auto-marker may start this song's tied segments (FR-31).
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_start: bool,
    /// The song's section mix (FR-40, v0.6), copied to its song start
    /// marker when it is placed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mix: Option<crate::MixSnapshot>,
}

// BPM values are kept finite by `repair`.
impl Eq for Song {}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Song {
    /// The time signature, 4/4 if none is set.
    pub fn time_signature(&self) -> [u8; 2] {
        self.time_sig.unwrap_or([4, 4])
    }
}

/// The show's setlist (`setlist` in the show config).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Setlist {
    /// Planned time between songs, in seconds.
    #[serde(default)]
    pub changeover_s: u32,
    /// Songs in play order.
    #[serde(default)]
    pub songs: Vec<Song>,
}

impl Setlist {
    /// Song by ID.
    pub fn song(&self, id: u32) -> Option<&Song> {
        self.songs.iter().find(|s| s.id == id)
    }

    /// 0-based position of a song.
    pub fn position(&self, id: u32) -> Option<usize> {
        self.songs.iter().position(|s| s.id == id)
    }

    /// Adds a song at the end; returns its ID. An empty name becomes
    /// `Song N`.
    pub fn add(&mut self, name: &str) -> u32 {
        let id = self.songs.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        let name = clean_name(name, self.songs.len() + 1);
        self.songs.push(Song {
            id,
            name,
            target_s: None,
            bpm: None,
            time_sig: None,
            auto_start: false,
            mix: None,
        });
        id
    }

    /// Removes a song; returns whether it was there.
    pub fn remove(&mut self, id: u32) -> bool {
        let before = self.songs.len();
        self.songs.retain(|s| s.id != id);
        self.songs.len() != before
    }

    /// Moves a song to 0-based `index` (clamped). IDs do not change.
    pub fn move_to(&mut self, id: u32, index: usize) {
        if let Some(from) = self.position(id) {
            let song = self.songs.remove(from);
            let to = index.min(self.songs.len());
            self.songs.insert(to, song);
        }
    }

    /// Adds songs from pasted text: one per line, `name`, optionally
    /// followed by a tab (or `;`) and the target as `m:ss` (or seconds) and
    /// another with the BPM. Blank lines are skipped. Returns how many were
    /// added.
    pub fn paste(&mut self, text: &str) -> usize {
        let mut n = 0;
        for line in text.lines() {
            let sep = if line.contains('\t') { '\t' } else { ';' };
            let mut fields = line.split(sep).map(str::trim);
            let name = fields.next().unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let id = self.add(name);
            let target = fields.next().and_then(parse_duration);
            let bpm = fields.next().and_then(|b| b.parse::<f64>().ok());
            if let Some(s) = self.songs.iter_mut().find(|s| s.id == id) {
                s.target_s = target;
                s.bpm = bpm.filter(|b| valid_bpm(*b));
            }
            n += 1;
        }
        n
    }

    /// Fixes what a hand-edited file may get wrong: duplicate or zero IDs
    /// get new ones, empty names become `Song N`, out-of-range values are
    /// dropped or clamped.
    pub fn repair(&mut self) {
        let mut seen = HashSet::new();
        let mut next = self.songs.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        self.changeover_s = self.changeover_s.min(MAX_SECONDS);
        for (i, s) in self.songs.iter_mut().enumerate() {
            if s.id == 0 || !seen.insert(s.id) {
                s.id = next;
                seen.insert(next);
                next += 1;
            }
            s.name = clean_name(&s.name, i + 1);
            s.target_s = s.target_s.map(|t| t.min(MAX_SECONDS));
            s.bpm = s.bpm.filter(|b| valid_bpm(*b));
            s.time_sig = s.time_sig.filter(|&[n, d]| valid_time_sig(n, d));
            if let Some(m) = &mut s.mix {
                m.repair();
            }
        }
    }
}

fn clean_name(name: &str, position: usize) -> String {
    let name = name.trim();
    if name.is_empty() {
        format!("Song {position}")
    } else {
        name.to_owned()
    }
}

/// A BPM rounded to the nearest whole number. Tapped tempos are rounded
/// like this before they go to the click or a song, and every BPM is shown
/// this way.
pub fn round_bpm(bpm: f64) -> f64 {
    bpm.round()
}

/// A BPM as shown everywhere: the nearest whole number, e.g. `128`.
pub fn bpm_text(bpm: f64) -> String {
    format!("{:.0}", round_bpm(bpm))
}

/// Whether a BPM is finite and within [`BPM_RANGE`].
pub fn valid_bpm(bpm: f64) -> bool {
    bpm.is_finite() && (BPM_RANGE.0..=BPM_RANGE.1).contains(&bpm)
}

/// Whether `beats/note` is a usable time signature (1–32 beats; note 1, 2,
/// 4, 8, 16 or 32).
pub fn valid_time_sig(beats: u8, note: u8) -> bool {
    (1..=32).contains(&beats) && matches!(note, 1 | 2 | 4 | 8 | 16 | 32)
}

/// Parses a target: `m:ss`, `h:mm:ss` or plain seconds.
pub fn parse_duration(text: &str) -> Option<u32> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut total: u32 = 0;
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    for (i, p) in parts.iter().enumerate() {
        let v: u32 = p.trim().parse().ok()?;
        if i > 0 && v >= 60 {
            return None;
        }
        total = total.checked_mul(60)?.checked_add(v)?;
    }
    (total <= MAX_SECONDS).then_some(total)
}

/// `m:ss` (or `h:mm:ss` from an hour).
pub fn format_duration(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Which song the next song start takes (SPEC "Setlist and pacing"): the
/// one after the last started song, unless the user picked another. `None`
/// once the setlist is used up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetlistCursor {
    last: Option<u32>,
    picked: Option<u32>,
}

impl SetlistCursor {
    /// A cursor that continues after the songs already started (song IDs
    /// in start order).
    pub fn after(started: impl IntoIterator<Item = u32>) -> Self {
        SetlistCursor {
            last: started.into_iter().last(),
            picked: None,
        }
    }

    /// The song the next song start takes.
    pub fn next<'a>(&self, setlist: &'a Setlist) -> Option<&'a Song> {
        if let Some(s) = self.picked.and_then(|id| setlist.song(id)) {
            return Some(s);
        }
        match self.last {
            None => setlist.songs.first(),
            Some(last) => match setlist.position(last) {
                Some(i) => setlist.songs.get(i + 1),
                // The last song was removed from the setlist: start over.
                None => setlist.songs.first(),
            },
        }
    }

    /// A song starts: returns the song it takes and moves on.
    pub fn start(&mut self, setlist: &Setlist) -> Option<Song> {
        let song = self.next(setlist).cloned();
        if let Some(s) = &song {
            self.last = Some(s.id);
        }
        self.picked = None;
        song
    }

    /// A given song starts (Go names its song when pressed, FR-31): moves
    /// on from it. A pick of another song, made after Go was pressed, is
    /// kept for the song after.
    pub fn started(&mut self, id: u32) {
        self.last = Some(id);
        if self.picked == Some(id) {
            self.picked = None;
        }
    }

    /// Picks the next song (`None` goes back to setlist order).
    pub fn pick(&mut self, id: Option<u32>) {
        self.picked = id;
    }

    /// The picked next song, if any.
    pub fn picked(&self) -> Option<u32> {
        self.picked
    }

    /// The last song started.
    pub fn last(&self) -> Option<u32> {
        self.last
    }
}

/// Where the show stands against the setlist.
#[derive(Debug, Clone, PartialEq)]
pub struct Pacing {
    /// The song under way (the last started one).
    pub current: Option<u32>,
    /// Seconds since it started.
    pub elapsed_s: f64,
    /// Its target.
    pub target_s: Option<u32>,
    /// Seconds ahead of the plan (negative: behind); `None` before the
    /// first setlist song starts.
    pub ahead_s: Option<f64>,
}

/// Pacing at timeline sample `now` from the song starts so far (`(song id,
/// timeline sample)` in time order; starts of songs not in the setlist are
/// ignored).
///
/// The planned start of song *k* is the actual start of the first song
/// that started + the target and changeover of every setlist song from
/// that one up to *k* (songs without a target count as 0; skipped songs
/// count too). At each start, ahead = planned − actual; while a song with a
/// target runs past it, the difference shrinks (behind grows) live.
pub fn pacing(setlist: &Setlist, starts: &[(u32, u64)], now: u64, sample_rate: u32) -> Pacing {
    let rate = f64::from(sample_rate.max(1));
    let starts: Vec<(usize, u64)> = starts
        .iter()
        .filter_map(|&(id, at)| setlist.position(id).map(|p| (p, at)))
        .collect();
    let Some(&(first_pos, first_at)) = starts.first() else {
        return Pacing {
            current: None,
            elapsed_s: 0.0,
            target_s: None,
            ahead_s: None,
        };
    };
    let (pos, at) = *starts.last().unwrap_or(&(first_pos, first_at));
    let song = &setlist.songs[pos];
    let planned_offset: f64 = if pos >= first_pos {
        setlist.songs[first_pos..pos]
            .iter()
            .map(|s| f64::from(s.target_s.unwrap_or(0) + setlist.changeover_s))
            .sum()
    } else {
        // Went back to an earlier song: compare with its own place.
        -setlist.songs[pos..first_pos]
            .iter()
            .map(|s| f64::from(s.target_s.unwrap_or(0) + setlist.changeover_s))
            .sum::<f64>()
    };
    let actual = (at as f64 - first_at as f64) / rate;
    let elapsed = now.saturating_sub(at) as f64 / rate;
    let over = song
        .target_s
        .map_or(0.0, |t| (elapsed - f64::from(t)).max(0.0));
    Pacing {
        current: Some(song.id),
        elapsed_s: elapsed,
        target_s: song.target_s,
        ahead_s: Some(planned_offset - actual - over),
    }
}

/// "1:20 behind", "0:45 ahead" or "on time" (within a second).
pub fn ahead_text(ahead_s: f64) -> String {
    let secs = ahead_s.abs().round() as u32;
    if secs == 0 {
        "on time".to_owned()
    } else if ahead_s > 0.0 {
        format!("{} ahead", format_duration(secs))
    } else {
        format!("{} behind", format_duration(secs))
    }
}

/// Tap tempo (FR-30): the BPM from the average interval of the last taps,
/// once there are [`MIN_TAPS`] (up to [`MAX_TAPS`]); a pause of
/// [`TAP_RESET`] starts over.
#[derive(Debug, Clone, Default)]
pub struct TapTempo {
    taps: Vec<Duration>,
}

impl TapTempo {
    /// A tap at time `at` (any steady clock). Returns the BPM once there
    /// are enough taps.
    pub fn tap(&mut self, at: Duration) -> Option<f64> {
        if self
            .taps
            .last()
            .is_some_and(|&last| at < last || at - last > TAP_RESET)
        {
            self.taps.clear();
        }
        self.taps.push(at);
        if self.taps.len() > MAX_TAPS {
            self.taps.remove(0);
        }
        self.bpm()
    }

    /// The BPM of the taps so far, if there are enough.
    pub fn bpm(&self) -> Option<f64> {
        let (first, last) = (self.taps.first()?, self.taps.last()?);
        if self.taps.len() < MIN_TAPS {
            return None;
        }
        let span = (*last - *first).as_secs_f64();
        (span > 0.0).then(|| 60.0 * (self.taps.len() - 1) as f64 / span)
    }

    /// Taps so far (since the last reset).
    pub fn count(&self) -> usize {
        self.taps.len()
    }

    /// Starts over.
    pub fn reset(&mut self) {
        self.taps.clear();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const R: u32 = 1000; // samples per second, to keep numbers readable

    fn set(targets: &[Option<u32>], changeover: u32) -> Setlist {
        let mut s = Setlist {
            changeover_s: changeover,
            songs: Vec::new(),
        };
        for (i, t) in targets.iter().enumerate() {
            let id = s.add(&format!("S{}", i + 1));
            s.songs.last_mut().unwrap().target_s = *t;
            assert_eq!(id as usize, i + 1);
        }
        s
    }

    fn sec(s: f64) -> u64 {
        (s * f64::from(R)) as u64
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("4:05"), Some(245));
        assert_eq!(parse_duration("245"), Some(245));
        assert_eq!(parse_duration("1:02:03"), Some(3723));
        assert_eq!(parse_duration("4:60"), None);
        assert_eq!(parse_duration("x"), None);
        assert_eq!(parse_duration(""), None);
        assert_eq!(format_duration(245), "4:05");
        assert_eq!(format_duration(3723), "1:02:03");
        assert_eq!(ahead_text(-80.4), "1:20 behind");
        assert_eq!(ahead_text(45.0), "0:45 ahead");
        assert_eq!(ahead_text(0.3), "on time");
    }

    #[test]
    fn paste_and_repair() {
        let mut s = Setlist::default();
        let n = s.paste("Opener\t4:05\t128\n\nBallad;5:00\n  Encore \t\t90\nBad\tx\t999\n");
        assert_eq!(n, 4);
        let names: Vec<&str> = s.songs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Opener", "Ballad", "Encore", "Bad"]);
        assert_eq!(
            (s.songs[0].target_s, s.songs[0].bpm),
            (Some(245), Some(128.0))
        );
        assert_eq!((s.songs[1].target_s, s.songs[1].bpm), (Some(300), None));
        assert_eq!((s.songs[2].target_s, s.songs[2].bpm), (None, Some(90.0)));
        assert_eq!((s.songs[3].target_s, s.songs[3].bpm), (None, None));

        s.songs[1].id = 1; // duplicate
        s.songs[2].name = " ".into();
        s.songs[3].time_sig = Some([7, 3]);
        s.songs[0].bpm = Some(f64::NAN);
        s.repair();
        let ids: HashSet<u32> = s.songs.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), 4);
        assert_eq!(s.songs[2].name, "Song 3");
        assert_eq!(s.songs[3].time_sig, None);
        assert_eq!(s.songs[0].bpm, None);
        assert_eq!(s.songs[3].time_signature(), [4, 4]);
    }

    #[test]
    fn move_keeps_ids() {
        let mut s = set(&[None, None, None], 0);
        s.move_to(3, 0);
        let ids: Vec<u32> = s.songs.iter().map(|s| s.id).collect();
        assert_eq!(ids, [3, 1, 2]);
        assert!(s.remove(1));
        assert!(!s.remove(1));
        assert_eq!(s.add("New"), 4);
    }

    #[test]
    fn cursor_follows_the_setlist_and_picks() {
        let s = set(&[None, None, None, None], 0);
        let mut c = SetlistCursor::default();
        assert_eq!(c.next(&s).map(|s| s.id), Some(1));
        assert_eq!(c.start(&s).map(|s| s.id), Some(1));
        c.pick(Some(3)); // skip song 2
        assert_eq!(c.start(&s).map(|s| s.id), Some(3));
        assert_eq!(c.picked(), None, "a pick is used once");
        assert_eq!(c.start(&s).map(|s| s.id), Some(4));
        assert_eq!(c.start(&s), None, "used up");
        c.pick(Some(2)); // go back for an encore
        assert_eq!(c.start(&s).map(|s| s.id), Some(2));
        // Go for song 2 pressed, then song 4 picked before its marker is
        // placed: the pick waits for the song after.
        c.pick(Some(4));
        c.started(2);
        assert_eq!(c.picked(), Some(4));
        assert_eq!(c.start(&s).map(|s| s.id), Some(4));
        c.pick(Some(1));
        c.started(1);
        assert_eq!(c.picked(), None, "the picked song started");
        assert_eq!(c.next(&s).map(|s| s.id), Some(2));
        let c = SetlistCursor::after([1, 2]);
        assert_eq!(c.next(&s).map(|s| s.id), Some(3));
        assert_eq!(SetlistCursor::after([99]).next(&s).map(|s| s.id), Some(1));
    }

    #[test]
    fn pacing_with_targets_and_changeovers() {
        // Targets 4:00, 3:00, 5:00; 30 s changeover.
        let s = set(&[Some(240), Some(180), Some(300)], 30);
        let p = pacing(&s, &[], 0, R);
        assert_eq!((p.current, p.ahead_s), (None, None));

        // Song 1 at 10 s: on time by definition.
        let p = pacing(&s, &[(1, sec(10.0))], sec(70.0), R);
        assert_eq!(p.current, Some(1));
        assert_eq!(p.elapsed_s, 60.0);
        assert_eq!(p.ahead_s, Some(0.0));

        // Song 2 planned at 10 + 270 = 280 s; started at 300 s: 20 s behind.
        let starts = [(1, sec(10.0)), (2, sec(300.0))];
        let p = pacing(&s, &starts, sec(301.0), R);
        assert_eq!(p.ahead_s, Some(-20.0));

        // Running 15 s past its 3:00 target: 35 s behind, growing.
        let p = pacing(&s, &starts, sec(300.0 + 195.0), R);
        assert_eq!(p.ahead_s, Some(-35.0));
        assert_eq!(p.target_s, Some(180));

        // Song 3 planned at 10 + 270 + 210 = 490 s; started at 470: ahead.
        let starts = [(1, sec(10.0)), (2, sec(300.0)), (3, sec(470.0))];
        assert_eq!(pacing(&s, &starts, sec(471.0), R).ahead_s, Some(20.0));
    }

    #[test]
    fn pacing_with_skipped_songs_and_no_targets() {
        let s = set(&[Some(240), None, Some(180), Some(200)], 30);
        // Song 2 (no target) counts 0 + changeover; song 3 is skipped but
        // its target still counts for song 4.
        // Planned song 4 = 0 + (240+30) + (0+30) + (180+30) = 510.
        let starts = [(1, 0), (2, sec(270.0)), (4, sec(500.0))];
        let p = pacing(&s, &starts, sec(500.0), R);
        assert_eq!(p.current, Some(4));
        assert_eq!(p.ahead_s, Some(10.0));
        // A song without a target never falls behind while it runs.
        let p = pacing(&s, &starts[..2], sec(2000.0), R);
        assert_eq!(p.ahead_s, Some(0.0));
        // Starting the show with song 2 (opener skipped): it is the base.
        let p = pacing(&s, &[(2, sec(5.0)), (3, sec(35.0))], sec(35.0), R);
        assert_eq!(p.ahead_s, Some(0.0));
        // Starts of songs not in the setlist are ignored.
        let p = pacing(&s, &[(99, 0)], sec(10.0), R);
        assert_eq!(p.current, None);
    }

    #[test]
    fn tap_tempo() {
        let ms = Duration::from_millis;
        let mut t = TapTempo::default();
        assert_eq!(t.tap(ms(0)), None);
        assert_eq!(t.tap(ms(500)), None);
        assert_eq!(t.tap(ms(1000)), None);
        assert_eq!(t.tap(ms(1500)), Some(120.0), "4 taps");
        // Up to 8 taps are averaged; older ones drop out.
        for i in 4..12 {
            t.tap(ms(1500 + (i - 3) * 400));
        }
        assert_eq!(t.count(), MAX_TAPS);
        assert_eq!(t.bpm(), Some(150.0));
        // A pause longer than 2 s starts over.
        assert_eq!(t.tap(ms(1500 + 8 * 400 + 2100)), None);
        assert_eq!(t.count(), 1);
        // Uneven taps average out.
        let mut t = TapTempo::default();
        for at in [0, 480, 1020, 1500] {
            t.tap(ms(at));
        }
        assert_eq!(t.bpm(), Some(120.0));
    }
}
