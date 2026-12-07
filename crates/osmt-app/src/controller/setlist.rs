// SPDX-License-Identifier: GPL-3.0-or-later

//! Setlist, pacing, Go and tap tempo in the controller (FR-29, FR-30,
//! FR-31): the show's setlist, the next song (the writer's while
//! recording), Go with its double-press guard, and tap tempo.

use std::time::{Duration, Instant};

use osmt_core::setlist::{bpm_text, round_bpm, valid_bpm, SetlistCursor, TAP_RESET};
use osmt_core::{pacing, Marker, MarkerKind, MarkerTempo, Pacing, Setlist, Song, TapTempo};

use super::{msg, AppResult, Controller};

/// A second Go within this time is ignored, so a double press cannot skip
/// a song (SPEC "Remote control").
pub const GO_GUARD: Duration = Duration::from_secs(2);

/// Setlist state that is not in the show config.
#[derive(Debug)]
pub(super) struct SetlistCtl {
    /// The song picked as next (setlist ID), until a song starts.
    pick: Option<u32>,
    /// The next song as the writer reports it, while recording.
    pub(super) writer_next: Option<u32>,
    /// When Go last placed a marker.
    last_go: Option<Instant>,
    /// Tap tempo, timed from `epoch`.
    tap: TapTempo,
    epoch: Instant,
    /// The last tapped BPM (here or on the phone).
    tapped: Option<f64>,
    /// When the current tap run last had a tap (or a BPM from the phone);
    /// `None` once the run has ended.
    run_at: Option<Instant>,
    /// The current run's result, until the run ends (FR-30 section tempo).
    run_bpm: Option<f64>,
}

impl Default for SetlistCtl {
    fn default() -> Self {
        SetlistCtl {
            pick: None,
            writer_next: None,
            last_go: None,
            tap: TapTempo::default(),
            epoch: Instant::now(),
            tapped: None,
            run_at: None,
            run_bpm: None,
        }
    }
}

/// What a Go press did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoResult {
    /// The song's start marker is placed.
    Started(String),
    /// Ignored: a second Go within [`GO_GUARD`].
    Ignored,
}

impl Controller {
    /// The show's setlist, if it has one.
    pub fn setlist(&self) -> Option<&Setlist> {
        self.show.setlist.as_ref()
    }

    /// Edits the setlist (creating an empty one first). Applies to the
    /// current recording at once; songs already started keep their markers.
    pub fn edit_setlist<R>(&mut self, f: impl FnOnce(&mut Setlist) -> R) -> R {
        let r = self.edit_show(|s| {
            let r = f(s.setlist.get_or_insert_with(Setlist::default));
            if let Some(l) = &mut s.setlist {
                l.repair();
            }
            r
        });
        if let Some(p) = self.set.pick {
            if self.setlist().and_then(|l| l.song(p)).is_none() {
                self.set.pick = None;
            }
        }
        self.send_setlist();
        r
    }

    /// Removes the setlist from the show.
    pub fn clear_setlist(&mut self) {
        self.edit_show(|s| s.setlist = None);
        self.set.pick = None;
        self.send_setlist();
    }

    fn send_setlist(&mut self) {
        if self.rec.is_none() {
            return;
        }
        let setlist = self.show.setlist.clone();
        if let Some(r) = &self.recorder {
            if let Err(e) = r.set_setlist(setlist) {
                self.error(format!("Setlist: {e}"));
            }
        }
    }

    /// Song starts in the session, `(song id, timeline sample)` in order.
    fn song_starts(&self) -> Vec<(u32, u64)> {
        self.session
            .as_ref()
            .map(osmt_core::Session::song_starts)
            .unwrap_or_default()
    }

    /// The song under way: the last setlist song started in the session.
    pub fn current_song(&self) -> Option<&Song> {
        let (id, _) = *self.song_starts().last()?;
        self.setlist()?.song(id)
    }

    /// The song the next song start takes: the writer's while recording,
    /// else the one after the last song started (or the picked one).
    pub fn next_song(&self) -> Option<&Song> {
        let setlist = self.setlist()?;
        if self.rec.is_some() {
            return setlist.song(self.set.writer_next?);
        }
        let mut cursor = SetlistCursor::after(self.song_starts().into_iter().map(|(id, _)| id));
        cursor.pick(self.set.pick);
        cursor.next(setlist)
    }

    /// The picked next song, if one was picked.
    pub fn picked_song(&self) -> Option<u32> {
        self.set.pick
    }

    /// Picks the next song (setlist ID), or `None` to follow the setlist.
    pub fn pick_next_song(&mut self, id: Option<u32>) -> AppResult<()> {
        if let Some(id) = id {
            if self.setlist().and_then(|l| l.song(id)).is_none() {
                return msg("That song is not in the setlist.");
            }
        }
        self.set.pick = id;
        if self.rec.is_some() {
            if let Some(r) = &self.recorder {
                r.set_next_song(id)?;
            }
            // Shown at once; the writer confirms with its next event.
            if id.is_some() {
                self.set.writer_next = id;
            }
        }
        Ok(())
    }

    /// Picks the next song by its setlist number (1-based, as remotes send).
    pub fn pick_next_song_number(&mut self, number: Option<u32>) -> AppResult<()> {
        let id = match number {
            None => None,
            Some(n) => {
                let song = usize::try_from(n)
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|i| self.setlist()?.songs.get(i));
                match song {
                    Some(s) => Some(s.id),
                    None => return msg(format!("there is no song {n} in the setlist.")),
                }
            }
        };
        self.pick_next_song(id)
    }

    /// Go (FR-31): places the next song's start marker now. Refused when
    /// not recording or when there is no next song; a second Go within
    /// [`GO_GUARD`] is ignored.
    pub fn go(&mut self) -> AppResult<GoResult> {
        self.go_at(Instant::now())
    }

    /// [`go`](Self::go) at a given time (tests).
    pub fn go_at(&mut self, now: Instant) -> AppResult<GoResult> {
        self.go_via(now, None)
    }

    /// Go at `now`, noting how it arrived (`via`, e.g. MIDI, FR-36).
    pub(super) fn go_via(
        &mut self,
        now: Instant,
        via: Option<osmt_core::MarkerVia>,
    ) -> AppResult<GoResult> {
        if self.rec.is_none() {
            return msg("Go works while recording.");
        }
        if self
            .set
            .last_go
            .is_some_and(|t| now.saturating_duration_since(t) < GO_GUARD)
        {
            self.info("Go ignored: pressed again within 2 s.");
            return Ok(GoResult::Ignored);
        }
        let Some(song) = self.next_song().cloned() else {
            return msg(if self.setlist().is_some_and(|l| !l.songs.is_empty()) {
                "the setlist is used up."
            } else {
                "there is no setlist."
            });
        };
        let Some(r) = &self.recorder else {
            return msg("Go works while recording.");
        };
        r.start_song_via(song.name.clone(), song.id, via)?;
        self.set.last_go = Some(now);
        self.set.pick = None;
        // The writer moves on when it places the marker; until then the
        // song after this one is shown.
        let after = self.setlist().and_then(|l| {
            let c = SetlistCursor::after([song.id]);
            c.next(l).map(|s| s.id)
        });
        self.set.writer_next = after;
        self.info(format!("Go: \"{}\".", song.name));
        Ok(GoResult::Started(song.name))
    }

    /// Whether the next song waits for Go: recording, there is a next
    /// song, and it does not start by itself from an auto-marker.
    pub fn waiting_for_go(&self) -> bool {
        self.rec.is_some()
            && self
                .next_song()
                .is_some_and(|s| !(s.auto_start && self.auto_markers_on()))
    }

    /// Pacing while recording (FR-29): the current song, time in it and
    /// ahead/behind the set. `None` when not recording or without a setlist.
    pub fn pacing(&self) -> Option<Pacing> {
        self.rec?;
        let setlist = self.setlist()?;
        Some(pacing(
            setlist,
            &self.song_starts(),
            self.position(),
            self.timeline_rate(),
        ))
    }

    /// One tap (app button, hotkey T, OSC). Returns the BPM once there
    /// are enough taps.
    pub fn tap(&mut self) -> Option<f64> {
        self.tap_at(Instant::now())
    }

    /// [`tap`](Self::tap) at a given time (tests).
    pub fn tap_at(&mut self, now: Instant) -> Option<f64> {
        self.settle_tap(now);
        let at = now.saturating_duration_since(self.set.epoch);
        let bpm = self.set.tap.tap(at);
        self.set.run_at = Some(now);
        if bpm.is_some() {
            self.set.tapped = bpm;
            self.set.run_bpm = bpm;
        }
        bpm
    }

    /// Whether a tap run is in progress: a tap (or a BPM from the phone)
    /// less than 2 s ago. Set section waits until it ends (FR-30).
    pub fn tap_running(&self, now: Instant) -> bool {
        self.set
            .run_at
            .is_some_and(|t| now.saturating_duration_since(t) < TAP_RESET)
    }

    /// Ends a tap run 2 s after its last tap: if it gave a BPM and the
    /// current section's marker has no tempo, the BPM (rounded) is written
    /// to it (FR-30). Called every frame by `tick`.
    pub(super) fn settle_tap(&mut self, now: Instant) {
        if self.set.run_at.is_none() || self.tap_running(now) {
            return;
        }
        self.set.run_at = None;
        let Some(bpm) = self.set.run_bpm.take() else {
            return;
        };
        let Some(m) = self.section_marker().filter(|m| m.bpm.is_none()) else {
            return;
        };
        let (id, name) = (m.id, m.name.clone());
        let Some(tempo) = MarkerTempo::new(round_bpm(bpm), self.section_time_sig(m)) else {
            return;
        };
        match self.set_marker_tempo(id, Some(tempo)) {
            Ok(()) => self.info(format!(
                "Section \"{name}\" set to {} BPM (tapped).",
                bpm_text(tempo.bpm)
            )),
            Err(e) => self.error(format!("Setting the section tempo: {e}")),
        }
    }

    /// The marker that starts the current section: the latest marker at or
    /// before the record position (recording) or the playhead (FR-30).
    pub fn section_marker(&self) -> Option<&Marker> {
        self.session.as_ref()?.section_at(self.position())
    }

    /// The time signature for a tempo set on `m`: its own, else its
    /// song's, else the click's (beats per bar over 4), else 4/4.
    fn section_time_sig(&self, m: &Marker) -> [u8; 2] {
        if let Some(t) = m.tempo() {
            return t.time_sig;
        }
        if let Some(s) = m.song.and_then(|id| self.setlist()?.song(id)) {
            return s.time_signature();
        }
        self.click_tempo()
            .and_then(|t| u8::try_from(t.beats_per_bar).ok())
            .filter(|&b| osmt_core::setlist::valid_time_sig(b, 4))
            .map_or([4, 4], |b| [b, 4])
    }

    /// Set section (FR-30): writes the tapped BPM (rounded) to the current
    /// section's marker, replacing its tempo. Returns the marker's name.
    pub fn set_section_from_tap(&mut self) -> AppResult<String> {
        let Some(bpm) = self.set.tapped else {
            return msg("Tap at least 4 times first.");
        };
        self.set_section_bpm(bpm)
    }

    /// Sets the current section's tempo to `bpm` (rounded; OSC
    /// `/osmt/tempo/section`, FR-30). Returns the marker's name.
    pub fn set_section_bpm(&mut self, bpm: f64) -> AppResult<String> {
        let bpm = round_bpm(bpm);
        let Some(m) = self.section_marker() else {
            return msg("Add a marker first: the section starts at a marker.");
        };
        let (id, name) = (m.id, m.name.clone());
        let Some(tempo) = MarkerTempo::new(bpm, self.section_time_sig(m)) else {
            return msg(format!("{} BPM is out of range.", bpm_text(bpm)));
        };
        self.set_marker_tempo(id, Some(tempo))?;
        self.info(format!("Section \"{name}\" set to {} BPM.", bpm_text(bpm)));
        Ok(name)
    }

    /// Taps so far in the current run (0 after a reset).
    pub fn tap_count(&self) -> usize {
        self.set.tap.count()
    }

    /// A BPM tapped and timed on the phone (FR-30).
    pub fn set_tapped_bpm(&mut self, bpm: f64) -> AppResult<()> {
        self.set_tapped_bpm_at(bpm, Instant::now())
    }

    /// [`set_tapped_bpm`](Self::set_tapped_bpm) at a given time (tests).
    /// Each BPM from the phone continues the run; it ends 2 s after the
    /// last one.
    pub fn set_tapped_bpm_at(&mut self, bpm: f64, now: Instant) -> AppResult<()> {
        if !valid_bpm(bpm) {
            return msg(format!("{bpm} BPM is out of range."));
        }
        self.settle_tap(now);
        self.set.tap.reset();
        self.set.tapped = Some(bpm);
        self.set.run_at = Some(now);
        self.set.run_bpm = Some(bpm);
        Ok(())
    }

    /// The last tapped BPM.
    pub fn tapped_bpm(&self) -> Option<f64> {
        self.set.tapped
    }

    /// The song tap tempo compares with: the current song, else the next.
    pub fn tap_song(&self) -> Option<&Song> {
        self.current_song().or_else(|| self.next_song())
    }

    /// Saves the tapped BPM (rounded to a whole number) as the BPM of [`tap_song`](Self::tap_song).
    pub fn save_tapped_bpm(&mut self) -> AppResult<String> {
        let Some(bpm) = self.set.tapped else {
            return msg("Tap at least 4 times first.");
        };
        let Some(id) = self.tap_song().map(|s| s.id) else {
            return msg("There is no song to save it to.");
        };
        let bpm = round_bpm(bpm);
        let name = self.edit_setlist(|l| {
            l.songs.iter_mut().find(|s| s.id == id).map(|s| {
                s.bpm = Some(bpm);
                s.name.clone()
            })
        });
        let name = name.unwrap_or_default();
        self.info(format!("{} BPM saved for \"{name}\".", bpm_text(bpm)));
        Ok(name)
    }

    /// Called for each marker the writer placed: a song start ends the
    /// pick (the writer has taken it).
    pub(super) fn on_marker_added(&mut self, kind: Option<MarkerKind>) {
        if kind == Some(MarkerKind::SongStart) {
            self.set.pick = None;
        }
    }

    /// Recording started: the writer follows the pick made before.
    pub(super) fn on_record_started(&mut self) {
        // Until the writer's first event: the same rule it starts from.
        self.set.writer_next = self.setlist().and_then(|l| {
            let mut c = SetlistCursor::after(self.song_starts().into_iter().map(|(id, _)| id));
            c.pick(self.set.pick);
            c.next(l).map(|s| s.id)
        });
        self.set.last_go = None;
        if let (Some(p), Some(r)) = (self.set.pick, &self.recorder) {
            if let Err(e) = r.set_next_song(Some(p)) {
                self.error(format!("Setlist: {e}"));
            }
        }
    }
}
