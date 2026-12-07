// SPDX-License-Identifier: GPL-3.0-or-later

//! Auto-markers in the app (FR-27): the transport toggle and the settings
//! window (Options → Auto-markers…).

use eframe::egui::{self, Color32, DragValue, RichText, ScrollArea, Slider, Ui};
use osmt_core::automark::{MIN_SOUND_RANGE_S, SILENCE_RANGE_S, THRESHOLD_RANGE_DB};
use osmt_core::{AutoMarkerSettings, AutoState, Marker, MarkerKind, MarkerSource};

use super::OsmtApp;

/// Flag color of auto-markers on the ruler.
pub const AUTO_MARKER_COLOR: Color32 = Color32::from_rgb(90, 200, 220);
/// Flag color of console scene-recall markers (FR-28).
pub const CONSOLE_MARKER_COLOR: Color32 = Color32::from_rgb(190, 140, 255);
/// Flag color of other markers.
pub const MARKER_COLOR: Color32 = Color32::from_rgb(240, 200, 60);

/// A marker's ruler color.
pub fn marker_color(m: &Marker) -> Color32 {
    match m.source {
        MarkerSource::Auto => AUTO_MARKER_COLOR,
        MarkerSource::Console => CONSOLE_MARKER_COLOR,
        _ => MARKER_COLOR,
    }
}

/// A short tag for the markers list: "auto", "end", "remote", "MIDI"…;
/// empty for a plain manual marker. A MIDI marker (FR-36) shows as "MIDI"
/// rather than "remote", and as "go · MIDI" for a Go.
pub fn marker_tag(m: &Marker) -> String {
    let mut tags = Vec::new();
    let midi = m.via == Some(osmt_core::MarkerVia::Midi);
    if m.source != MarkerSource::Manual && !(midi && m.source == MarkerSource::Remote) {
        tags.push(m.source.label());
    }
    if midi {
        tags.push("MIDI");
    }
    if m.kind == Some(MarkerKind::SongEnd) {
        tags.push("end");
    }
    tags.join(" · ")
}

/// What the detector is doing, for the toggle's hover text.
fn state_text(state: Option<AutoState>) -> &'static str {
    match state {
        Some(AutoState::WaitingForSilence) => "Waiting for the first silence.",
        Some(AutoState::Silent) => "Silence: the next sound starts a song.",
        Some(AutoState::InSong) => "In a song: a long silence ends it.",
        None => "Starts with the next recording.",
    }
}

impl OsmtApp {
    /// The Auto-markers toggle in the transport bar (Shift+M).
    pub(super) fn auto_markers_toggle(&mut self, ui: &mut Ui) {
        let on = self.ctl.auto_markers_on();
        let state = self.ctl.auto_marker_state();
        let label = match (on, state) {
            (true, Some(AutoState::InSong)) => "⚑ Auto: song",
            (true, Some(_)) => "⚑ Auto: listening",
            (true, None) => "⚑ Auto on",
            (false, _) => "⚑ Auto off",
        };
        let hover = if on {
            format!(
                "Auto-markers on (Shift+M): song starts and ends are marked by level.\n{}\nRight-click for settings.",
                state_text(state)
            )
        } else {
            "Auto-markers off (Shift+M). Right-click for settings.".to_owned()
        };
        let r = ui.selectable_label(on, label).on_hover_text(hover);
        if r.clicked() {
            self.ctl.set_auto_markers_on(!on);
        }
        if r.secondary_clicked() {
            self.auto_markers_open = true;
        }
    }

    /// The Auto-markers settings window.
    pub(super) fn auto_markers_window(&mut self, ctx: &egui::Context) {
        if !self.auto_markers_open {
            return;
        }
        let mut open = true;
        egui::Window::new("Auto-markers")
            .open(&mut open)
            .default_width(380.0)
            .resizable(false)
            .show(ctx, |ui| self.auto_markers_body(ui));
        self.auto_markers_open = open;
    }

    fn auto_markers_body(&mut self, ui: &mut Ui) {
        let before = self.ctl.auto_markers();
        let mut s = before.clone();
        ui.checkbox(&mut s.enabled, RichText::new("Auto-markers on").strong());
        ui.label(
            "While recording, a song start is marked when the level rises after a silence, \
             and its end where the silence began.",
        );
        if s.enabled && self.ctl.is_recording() {
            ui.label(RichText::new(state_text(self.ctl.auto_marker_state())).weak());
        }
        ui.separator();
        egui::Grid::new("automark-grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Threshold");
                ui.add(
                    Slider::new(
                        &mut s.threshold_db,
                        THRESHOLD_RANGE_DB.0..=THRESHOLD_RANGE_DB.1,
                    )
                    .suffix(" dBFS")
                    .step_by(1.0),
                )
                .on_hover_text("Below this level (RMS) counts as silence.");
                ui.end_row();
                ui.label("Silence");
                ui.add(
                    DragValue::new(&mut s.silence_s)
                        .range(SILENCE_RANGE_S.0..=SILENCE_RANGE_S.1)
                        .speed(0.5)
                        .suffix(" s"),
                )
                .on_hover_text("How long it must stay quiet between songs (default 10 s).");
                ui.end_row();
                ui.label("Minimum sound");
                ui.add(
                    DragValue::new(&mut s.min_sound_s)
                        .range(MIN_SOUND_RANGE_S.0..=MIN_SOUND_RANGE_S.1)
                        .speed(0.05)
                        .suffix(" s"),
                )
                .on_hover_text("A sound shorter than this (a drum hit) does not start a song.");
                ui.end_row();
                ui.label("Song ends");
                ui.checkbox(&mut s.mark_ends, "Mark where the silence began");
                ui.end_row();
            });
        ui.separator();
        self.auto_markers_tracks(ui, &mut s);
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Defaults").clicked() {
                s = AutoMarkerSettings {
                    enabled: s.enabled,
                    ..AutoMarkerSettings::default()
                };
            }
            if self.ctl.is_recording() {
                ui.label(RichText::new("Changes restart the detector.").weak());
            }
        });
        if s != before {
            self.ctl.set_auto_markers(s);
        }
    }

    fn auto_markers_tracks(&mut self, ui: &mut Ui, s: &mut AutoMarkerSettings) {
        ui.label("Listen to");
        let mut all = s.track_ids.is_none();
        ui.horizontal(|ui| {
            if ui.radio_value(&mut all, true, "All armed tracks").clicked() {
                s.track_ids = None;
            }
            if ui.radio_value(&mut all, false, "These tracks:").clicked() && s.track_ids.is_none() {
                s.track_ids = Some(Vec::new());
            }
        });
        let Some(ids) = &mut s.track_ids else {
            return;
        };
        ui.horizontal(|ui| {
            let selected = self.selection.ids();
            if ui
                .add_enabled(
                    !selected.is_empty(),
                    egui::Button::new("Use selected lanes"),
                )
                .clicked()
            {
                *ids = selected;
            }
            if ui.button("None").clicked() {
                ids.clear();
            }
        });
        if ids.is_empty() {
            ui.label(
                RichText::new("No track chosen: nothing is marked.")
                    .color(Color32::from_rgb(230, 160, 60)),
            );
        }
        ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
            for t in self.ctl.show().tracks() {
                let mut on = ids.contains(&t.id);
                let text = format!("{}  (ch {})", t.name, t.channel);
                if ui.checkbox(&mut on, text).changed() {
                    if on {
                        ids.push(t.id);
                    } else {
                        ids.retain(|&i| i != t.id);
                    }
                }
            }
        });
    }
}
