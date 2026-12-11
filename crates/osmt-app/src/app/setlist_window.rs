// SPDX-License-Identifier: GPL-3.0-or-later

//! Setlist in the app (FR-29, FR-30, FR-31): the setlist bar under the
//! transport (Go, current and next song, pacing, tap tempo, the click) and
//! the Setlist window (View → Setlist) with the click settings.

use std::collections::HashMap;
use std::time::Instant;

use eframe::egui::{self, Button, Color32, RichText, ScrollArea, Ui};
use osmt_core::click::LEVEL_DB_RANGE;
use osmt_core::setlist::{
    ahead_text, bpm_text, format_duration, parse_duration, round_bpm, BPM_RANGE, MAX_SECONDS,
    MIN_TAPS,
};
use osmt_core::{ClickSettings, ClickSound, Song};

use super::OsmtApp;
use crate::controller::{GoResult, GrabTarget};

/// Go button fill.
const GO_FILL: Color32 = Color32::from_rgb(40, 110, 60);
/// Ahead of the set.
const AHEAD: Color32 = Color32::from_rgb(110, 200, 120);
/// Behind the set, or over a song's target.
const BEHIND: Color32 = Color32::from_rgb(255, 110, 90);

/// Setlist window state.
#[derive(Debug, Default)]
pub struct SetlistWindow {
    /// Whether the window is open.
    pub open: bool,
    /// Song names being typed (song ID → text), committed on Enter or
    /// when the field loses focus.
    names: HashMap<u32, String>,
    /// The paste box, while open.
    paste: Option<String>,
}

/// `m:ss` for a time in seconds.
fn mmss(s: f64) -> String {
    format_duration(s.max(0.0).floor().min(f64::from(MAX_SECONDS)) as u32)
}

/// The tapped BPM against a reference, e.g. `124 BPM (section 128, −4)`
/// or `124 BPM (song 128, −4)`, all whole numbers.
pub fn tap_text(tapped: f64, against: Option<(&str, f64)>) -> String {
    match against {
        Some((what, b)) => {
            let d = round_bpm(tapped) - round_bpm(b);
            let sign = if d < 0.0 { '−' } else { '+' };
            format!(
                "{} BPM ({what} {}, {sign}{})",
                bpm_text(tapped),
                bpm_text(b),
                bpm_text(d.abs())
            )
        }
        None => format!("{} BPM", bpm_text(tapped)),
    }
}

impl OsmtApp {
    /// Go (button, hotkey G).
    pub(super) fn press_go(&mut self) {
        match self.ctl.go() {
            Ok(GoResult::Started(_) | GoResult::Ignored) => {}
            Err(e) => self.ctl.warn(format!("Go refused: {e}")),
        }
    }

    /// The setlist bar under the transport.
    pub(super) fn setlist_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding = egui::vec2(10.0, 4.0);
            if ui
                .selectable_label(self.setlist.open, "☰ Setlist")
                .on_hover_text("Songs, targets, BPM and the next song")
                .clicked()
            {
                self.setlist.open = !self.setlist.open;
            }
            let recording = self.ctl.is_recording();
            let next = self.ctl.next_song().map(|s| s.name.clone());
            let go_hover = match (&next, recording) {
                (Some(n), true) => format!("Start the next song now: \"{n}\" (G)"),
                (Some(_), false) => "Go works while recording (G)".to_owned(),
                (None, _) => "No next song in the setlist (G)".to_owned(),
            };
            let go = ui
                .add_enabled(
                    recording && next.is_some(),
                    Button::new(RichText::new("▶ Go").strong().color(Color32::WHITE)).fill(GO_FILL),
                )
                .on_hover_text(go_hover)
                .on_disabled_hover_text(if recording {
                    "No next song in the setlist"
                } else {
                    "Go works while recording"
                });
            if go.clicked() {
                self.press_go();
            }
            if self.ctl.setlist().is_some() {
                self.song_info(ui, next.as_deref());
            }
            ui.separator();
            self.tap_controls(ui);
            ui.separator();
            self.click_toggle(ui);
        });
    }

    /// Click on/off (button, hotkey C).
    pub(super) fn toggle_click(&mut self) {
        if let Err(e) = self.ctl.toggle_click() {
            self.ctl.warn(format!("Click: {e}"));
        }
    }

    /// The click button: on/off and its tempo.
    fn click_toggle(&mut self, ui: &mut Ui) {
        let on = self.ctl.click_on();
        let problem = self.ctl.click_problem();
        let label = match self.ctl.click_tempo().filter(|_| on) {
            Some(t) => format!("🔔 Click {} BPM", bpm_text(t.bpm)),
            None => "🔔 Click".to_owned(),
        };
        let r = ui
            .add_enabled(problem.is_none() || on, Button::new(label).selected(on))
            .on_hover_text(
                "The click on its play track (C): follows the BPM of each song started; plays while recording and while stopped",
            )
            .on_disabled_hover_text(problem.unwrap_or_default());
        if r.clicked() {
            self.toggle_click();
        }
    }

    fn song_info(&self, ui: &mut Ui, next: Option<&str>) {
        let pace = self.ctl.pacing();
        if let Some(cur) = self.ctl.current_song() {
            ui.label(RichText::new(&cur.name).strong());
            if let Some(p) = pace.as_ref().filter(|p| p.current.is_some()) {
                let over = cur.target_s.is_some_and(|t| p.elapsed_s > f64::from(t));
                let text = match cur.target_s {
                    Some(t) => format!("{} / {}", mmss(p.elapsed_s), format_duration(t)),
                    None => mmss(p.elapsed_s),
                };
                let text = RichText::new(text).monospace();
                ui.label(if over { text.color(BEHIND) } else { text });
            }
            if let Some(bpm) = cur.bpm {
                ui.label(format!("{} BPM", bpm_text(bpm)));
            }
        }
        if let Some(ahead) = pace.as_ref().and_then(|p| p.ahead_s) {
            let color = if ahead.round() < 0.0 {
                BEHIND
            } else if ahead.round() > 0.0 {
                AHEAD
            } else {
                ui.visuals().text_color()
            };
            ui.label(RichText::new(ahead_text(ahead)).color(color).strong())
                .on_hover_text("Ahead or behind the set: this song's start against its planned start (targets and changeovers)");
        }
        ui.label(RichText::new("Next:").weak());
        match next {
            Some(n) => {
                let mut t = RichText::new(n);
                if self.ctl.picked_song().is_some() {
                    t = t.italics();
                }
                ui.label(t);
                if self.ctl.waiting_for_go() {
                    ui.label(RichText::new("waiting for Go").weak());
                }
            }
            None => {
                ui.label(RichText::new("end of setlist").weak());
            }
        }
    }

    fn tap_controls(&mut self, ui: &mut Ui) {
        let tap = ui
            .button("♩ Tap")
            .on_hover_text("Tap tempo (T): tap at least 4 times; starts over after 2 s");
        // Timed on press, not release.
        if tap.is_pointer_button_down_on() && ui.input(|i| i.pointer.any_pressed()) {
            self.ctl.tap();
        }
        let song_bpm = self.ctl.tap_song().and_then(|s| s.bpm);
        let section = self.ctl.section_marker().map(|m| (m.name.clone(), m.bpm));
        // The section's tempo when it has one (FR-30), else the song's.
        let against = match &section {
            Some((_, Some(b))) => Some(("section", *b)),
            _ => song_bpm.map(|b| ("song", b)),
        };
        let running = self.ctl.tap_running(Instant::now());
        match self.ctl.tapped_bpm() {
            Some(b) => {
                ui.label(RichText::new(tap_text(b, against)).monospace());
                let (enabled, hover) = match &section {
                    _ if running => (false, "Wait until tapping ends (2 s)".to_owned()),
                    Some((name, _)) => (true, format!("Set \"{name}\" to {} BPM", bpm_text(b))),
                    None => (false, "Add a marker first".to_owned()),
                };
                if ui
                    .add_enabled(enabled, Button::new("Set section").small())
                    .on_hover_text(&hover)
                    .on_disabled_hover_text(&hover)
                    .clicked()
                {
                    let r = self.ctl.set_section_from_tap().map(|_| ());
                    self.report(r);
                }
                if self.ctl.click_problem().is_none()
                    && ui
                        .small_button("Use for click")
                        .on_hover_text("The click takes this tempo from its next beat")
                        .clicked()
                {
                    let r = self.ctl.use_tapped_for_click().map(|_| ());
                    self.report(r);
                }
                if let Some(song) = self.ctl.tap_song().map(|s| s.name.clone()) {
                    if ui
                        .small_button("Save")
                        .on_hover_text(format!("Save as the BPM of \"{song}\""))
                        .clicked()
                    {
                        let r = self.ctl.save_tapped_bpm().map(|_| ());
                        self.report(r);
                    }
                }
            }
            None => {
                let n = self.ctl.tap_count();
                if n > 0 {
                    ui.label(RichText::new(format!("{} more", MIN_TAPS - n.min(MIN_TAPS))).weak());
                }
            }
        }
    }

    /// The Setlist window.
    pub(super) fn setlist_window(&mut self, ctx: &egui::Context) {
        if !self.setlist.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Setlist")
            .open(&mut open)
            .default_width(640.0)
            .default_height(420.0)
            .show(ctx, |ui| self.setlist_body(ui));
        self.setlist.open = open;
        if let Some(text) = self.setlist.paste.as_mut() {
            let mut paste_open = true;
            let mut add = false;
            egui::Window::new("Paste songs")
                .open(&mut paste_open)
                .default_width(380.0)
                .show(ctx, |ui| {
                    ui.label("One song per line: name, or name<TAB>m:ss<TAB>BPM (a spreadsheet copy works; ; also separates).");
                    ui.add(
                        egui::TextEdit::multiline(text)
                            .desired_rows(10)
                            .desired_width(f32::INFINITY),
                    );
                    add = ui.button("Add songs").clicked();
                });
            if add {
                let text = self.setlist.paste.take().unwrap_or_default();
                let n = self.ctl.edit_setlist(|l| l.paste(&text));
                self.ctl.info(format!("{n} songs added to the setlist."));
            } else if !paste_open {
                self.setlist.paste = None;
            }
        }
    }

    fn setlist_body(&mut self, ui: &mut Ui) {
        egui::CollapsingHeader::new("Click")
            .default_open(self.ctl.click_settings().is_none())
            .show(ui, |ui| self.click_settings_ui(ui));
        ui.separator();
        let Some(setlist) = self.ctl.setlist().cloned() else {
            ui.label("This show has no setlist. Songs in a setlist name the song markers, and the app shows how far ahead or behind the set the show is.");
            ui.horizontal(|ui| {
                if ui.button("Add song").clicked() {
                    self.ctl.edit_setlist(|l| l.add(""));
                }
                if ui.button("Paste list…").clicked() {
                    self.setlist.paste = Some(String::new());
                }
            });
            return;
        };
        ui.horizontal(|ui| {
            ui.label("Changeover");
            let mut c = f64::from(setlist.changeover_s);
            let r = ui
                .add(
                    super::number_field(&mut c)
                        .range(0.0..=600.0)
                        .speed(1.0)
                        .custom_formatter(|v, _| format_duration(v as u32))
                        .custom_parser(|s| parse_duration(s).map(f64::from)),
                )
                .on_hover_text("Planned time between songs (m:ss)");
            if r.changed() {
                self.ctl.edit_setlist(|l| l.changeover_s = c as u32);
            }
            ui.separator();
            if ui.button("Add song").clicked() {
                self.ctl.edit_setlist(|l| l.add(""));
            }
            if ui.button("Paste list…").clicked() {
                self.setlist.paste = Some(String::new());
            }
            if self.ctl.picked_song().is_some() && ui.button("Follow the setlist").clicked() {
                let r = self.ctl.pick_next_song(None);
                self.report(r);
            }
            if ui
                .button("Remove setlist")
                .on_hover_text("Markers already placed keep their names")
                .clicked()
            {
                self.ctl.clear_setlist();
                self.setlist.names.clear();
            }
        });
        ui.separator();
        let current = self.ctl.current_song().map(|s| s.id);
        let next = self.ctl.next_song().map(|s| s.id);
        let count = setlist.songs.len();
        ScrollArea::vertical().show(ui, |ui| {
            egui::Grid::new("setlist-grid")
                .num_columns(10)
                .striped(true)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    for h in [
                        "#", "Song", "Target", "BPM", "Time", "Auto", "Next", "Mix", "", "",
                    ] {
                        ui.label(RichText::new(h).strong());
                    }
                    ui.end_row();
                    for (i, song) in setlist.songs.iter().enumerate() {
                        self.song_row(ui, i, count, song, current, next);
                        ui.end_row();
                    }
                });
        });
    }

    /// The click's track, sound, accent and level (FR-30).
    fn click_settings_ui(&mut self, ui: &mut Ui) {
        let current = self.ctl.click_settings().cloned();
        let play_tracks: Vec<(u32, String)> = self
            .ctl
            .show()
            .tracks()
            .iter()
            .filter(|t| t.is_play())
            .map(|t| (t.id, format!("{} (ch {})", t.name, t.channel)))
            .collect();
        let mut next = current.clone();
        ui.horizontal(|ui| {
            ui.label("Track");
            let selected = current.as_ref().map_or_else(
                || "None".to_owned(),
                |c| {
                    play_tracks
                        .iter()
                        .find(|(id, _)| *id == c.track_id)
                        .map_or_else(
                            || format!("track {} (not a play track)", c.track_id),
                            |(_, n)| n.clone(),
                        )
                },
            );
            egui::ComboBox::from_id_salt("click-track")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(current.is_none(), "None").clicked() {
                        next = None;
                    }
                    for (id, name) in &play_tracks {
                        let sel = current.as_ref().is_some_and(|c| c.track_id == *id);
                        if ui.selectable_label(sel, name).clicked() {
                            next = Some(match &current {
                                Some(c) => ClickSettings {
                                    track_id: *id,
                                    ..c.clone()
                                },
                                None => ClickSettings::new(*id),
                            });
                        }
                    }
                });
            if play_tracks.is_empty() {
                ui.label(RichText::new("Make a track a play track first (Mode column)").weak());
            }
        });
        if let Some(c) = next.as_mut() {
            ui.horizontal(|ui| {
                ui.label("Sound");
                egui::ComboBox::from_id_salt("click-sound")
                    .selected_text(c.sound.label())
                    .show_ui(ui, |ui| {
                        for s in ClickSound::ALL {
                            ui.selectable_value(&mut c.sound, s, s.label());
                        }
                    });
                ui.checkbox(&mut c.accent, "Accent beat 1");
                ui.label("Level");
                ui.add(
                    super::number_field(&mut c.level_db)
                        .range(LEVEL_DB_RANGE.0..=LEVEL_DB_RANGE.1)
                        .speed(0.5)
                        .max_decimals(1)
                        .suffix(" dB"),
                );
                ui.separator();
                self.click_toggle(ui);
            });
        }
        if next != current {
            self.ctl.set_click_settings(next);
        }
        if let (Some(p), Some(_)) = (self.ctl.click_problem(), self.ctl.click_settings()) {
            ui.label(RichText::new(p).color(BEHIND));
        }
    }

    fn song_row(
        &mut self,
        ui: &mut Ui,
        i: usize,
        count: usize,
        song: &Song,
        current: Option<u32>,
        next: Option<u32>,
    ) {
        let id = song.id;
        let mut num = RichText::new(format!("{}", i + 1)).monospace();
        if current == Some(id) {
            num = num.strong().color(AHEAD);
        }
        ui.label(num).on_hover_text(if current == Some(id) {
            "Playing now"
        } else {
            ""
        });

        // Name: committed on Enter or focus loss.
        let text = self
            .setlist
            .names
            .entry(id)
            .or_insert_with(|| song.name.clone());
        // Sized explicitly: in a grid, `desired_width` is capped by the
        // column's width from the last frame, so the column never grows.
        let h = ui.spacing().interact_size.y;
        let r = ui.add_sized([200.0, h], egui::TextEdit::singleline(text));
        if r.lost_focus() {
            let name = self.setlist.names.remove(&id).unwrap_or_default();
            if name != song.name {
                self.ctl.edit_setlist(|l| {
                    if let Some(s) = l.songs.iter_mut().find(|s| s.id == id) {
                        s.name = name.trim().to_owned();
                    }
                });
            }
        } else if !r.has_focus() {
            // Not being edited: follow the setlist.
            self.setlist.names.insert(id, song.name.clone());
        }

        // Target, m:ss; 0 = none.
        let mut t = f64::from(song.target_s.unwrap_or(0));
        let r = ui
            .add(
                super::number_field(&mut t)
                    .range(0.0..=f64::from(MAX_SECONDS))
                    .speed(1.0)
                    .custom_formatter(|v, _| {
                        if v < 1.0 {
                            "–".to_owned()
                        } else {
                            format_duration(v as u32)
                        }
                    })
                    .custom_parser(|s| match s.trim() {
                        "" | "-" | "–" => Some(0.0),
                        s => parse_duration(s).map(f64::from),
                    }),
            )
            .on_hover_text("Target duration (m:ss); – for none");
        if r.changed() {
            self.ctl.edit_setlist(|l| {
                if let Some(s) = l.songs.iter_mut().find(|s| s.id == id) {
                    s.target_s = (t >= 1.0).then_some(t as u32);
                }
            });
        }

        // BPM; below the range = none.
        let mut b = song.bpm.unwrap_or(0.0);
        let r = ui
            .add(
                super::number_field(&mut b)
                    .range(0.0..=BPM_RANGE.1)
                    .speed(0.5)
                    .max_decimals(0)
                    .custom_formatter(|v, _| {
                        if v < BPM_RANGE.0 {
                            "–".to_owned()
                        } else {
                            bpm_text(v)
                        }
                    })
                    .custom_parser(|s| match s.trim() {
                        "" | "-" | "–" => Some(0.0),
                        s => s.trim_end_matches("BPM").trim().parse().ok(),
                    }),
            )
            .on_hover_text(format!(
                "Tempo, {}–{} BPM; – for none",
                BPM_RANGE.0, BPM_RANGE.1
            ));
        if r.changed() {
            self.ctl.edit_setlist(|l| {
                if let Some(s) = l.songs.iter_mut().find(|s| s.id == id) {
                    s.bpm = (b >= BPM_RANGE.0).then_some(round_bpm(b));
                }
            });
        }

        // Time signature.
        let [mut beats, mut note] = song.time_signature();
        let mut changed = false;
        ui.horizontal(|ui| {
            changed |= ui
                .add(super::number_field(&mut beats).range(1..=32))
                .changed();
            ui.label("/");
            egui::ComboBox::from_id_salt(("timesig", id))
                .width(44.0)
                .selected_text(note.to_string())
                .show_ui(ui, |ui| {
                    for n in [2u8, 4, 8, 16] {
                        changed |= ui.selectable_value(&mut note, n, n.to_string()).changed();
                    }
                });
        });
        if changed {
            self.ctl.edit_setlist(|l| {
                if let Some(s) = l.songs.iter_mut().find(|s| s.id == id) {
                    s.time_sig = ([beats, note] != [4, 4]).then_some([beats, note]);
                }
            });
        }

        let mut auto = song.auto_start;
        if ui
            .checkbox(&mut auto, "")
            .on_hover_text(
                "Auto-start: an auto-marker may start this song (and its tied segments); \
                 otherwise it waits for Go",
            )
            .changed()
        {
            self.ctl.edit_setlist(|l| {
                if let Some(s) = l.songs.iter_mut().find(|s| s.id == id) {
                    s.auto_start = auto;
                }
            });
        }

        let is_next = next == Some(id);
        if ui
            .radio(is_next, "")
            .on_hover_text("Make this the next song")
            .clicked()
            && !is_next
        {
            let r = self.ctl.pick_next_song(Some(id));
            self.report(r);
        }

        // The song's section mix (FR-40), and Grab (FR-41).
        ui.horizontal(|ui| {
            if ui
                .small_button("Grab")
                .on_hover_text(
                    "Grab mix: recall this song's scene on the console first, then read its faders, mutes and pans into the song's mix (with a preview)",
                )
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.start_grab(&ctx, GrabTarget::Song(id));
            }
            match &song.mix {
            Some(m) => {
                ui.label(RichText::new("● Mix").color(AHEAD)).on_hover_text(format!(
                    "This song has a mix of {} tracks; its start marker gets a copy, and with Section mixes on the stereo mix switches to it",
                    m.0.len()
                ));
                if ui
                    .small_button("Clear")
                    .on_hover_text("Clear mix: the song uses the mix before it")
                    .clicked()
                {
                    let r = self.ctl.set_song_mix(id, None).map(|_| ());
                    self.report(r);
                }
            }
            None => {
                ui.weak("–").on_hover_text(
                    "No mix: save one from the mixer with Save to song, in the song's section",
                );
            }
            }
        });

        ui.horizontal(|ui| {
            if ui.add_enabled(i > 0, Button::new("⏶").small()).clicked() {
                self.ctl.edit_setlist(|l| l.move_to(id, i - 1));
            }
            if ui
                .add_enabled(i + 1 < count, Button::new("⏷").small())
                .clicked()
            {
                self.ctl.edit_setlist(|l| l.move_to(id, i + 1));
            }
        });
        if ui
            .small_button("✖")
            .on_hover_text("Remove from the setlist")
            .clicked()
        {
            self.ctl.edit_setlist(|l| l.remove(id));
            self.setlist.names.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_text_shows_the_difference() {
        assert_eq!(
            tap_text(124.0, Some(("section", 128.0))),
            "124 BPM (section 128, −4)"
        );
        assert_eq!(
            tap_text(130.25, Some(("song", 128.0))),
            "130 BPM (song 128, +2)"
        );
        assert_eq!(
            tap_text(129.6, Some(("song", 128.4))),
            "130 BPM (song 128, +2)"
        );
        assert_eq!(
            tap_text(127.8, Some(("song", 128.0))),
            "128 BPM (song 128, +0)"
        );
        assert_eq!(tap_text(90.0, None), "90 BPM");
        assert_eq!(mmss(245.9), "4:05");
    }
}
