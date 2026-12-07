// SPDX-License-Identifier: GPL-3.0-or-later

//! Options → MIDI (FR-36): on/off, input port, MIDI channel and what a
//! program change does while recording; and the status-bar MIDI
//! indicator. MIDI is input only: nothing is ever sent.

use eframe::egui::{self, Color32, RichText, Ui};
use osmt_remote::MidiAction;

use super::OsmtApp;
use crate::controller::MidiLink;

const OK_GREEN: Color32 = Color32::from_rgb(90, 200, 110);
const WARN_AMBER: Color32 = Color32::from_rgb(240, 160, 40);
const ERROR_RED: Color32 = Color32::from_rgb(255, 90, 90);

/// State of the MIDI window.
#[derive(Debug, Default)]
pub struct MidiWindow {
    /// Whether the window is open.
    pub open: bool,
    /// Ports found the last time the list was read.
    ports: Option<Result<Vec<String>, String>>,
}

impl OsmtApp {
    pub(super) fn midi_window(&mut self, ctx: &egui::Context) {
        if !self.midi.open {
            self.midi.ports = None;
            return;
        }
        if self.midi.ports.is_none() {
            self.midi.ports = Some(self.ctl.midi_ports());
        }
        let mut open = true;
        egui::Window::new("MIDI")
            .open(&mut open)
            .default_width(400.0)
            .resizable(false)
            .show(ctx, |ui| self.midi_body(ui));
        self.midi.open = open;
    }

    fn midi_body(&mut self, ui: &mut Ui) {
        let mut m = self.ctl.midi_settings().clone();
        let before = m.clone();
        ui.label(
            "Program changes from a console or MIDI interface place markers while \
             recording. MIDI is only read: nothing is ever sent.",
        );
        ui.add_space(6.0);
        let mut on = m.enabled;
        ui.checkbox(&mut on, RichText::new("MIDI markers on").strong());

        ui.horizontal(|ui| {
            ui.label("Input port:");
            let current = m.port.clone().unwrap_or_else(|| "none".to_owned());
            egui::ComboBox::from_id_salt("midi-port")
                .selected_text(current)
                .width(220.0)
                .show_ui(ui, |ui| match &self.midi.ports {
                    Some(Ok(ports)) if !ports.is_empty() => {
                        for p in ports {
                            ui.selectable_value(&mut m.port, Some(p.clone()), p);
                        }
                    }
                    Some(Ok(_)) => {
                        ui.weak("No MIDI input found.");
                    }
                    Some(Err(e)) => {
                        ui.colored_label(ERROR_RED, e);
                    }
                    None => {}
                });
            if ui.button("Refresh").clicked() {
                self.midi.ports = Some(self.ctl.midi_ports());
            }
        });
        ui.horizontal(|ui| {
            ui.label("MIDI channel:");
            let text = m.channel.map_or("All".to_owned(), |c| c.to_string());
            egui::ComboBox::from_id_salt("midi-channel")
                .selected_text(text)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut m.channel, None, "All");
                    for c in 1..=16u8 {
                        ui.selectable_value(&mut m.channel, Some(c), c.to_string());
                    }
                });
        });
        ui.label("A program change does:");
        for a in MidiAction::ALL {
            let hint = match a {
                MidiAction::Marker => "a marker named Program N",
                MidiAction::SongStart => "a song start, named from the setlist",
                MidiAction::Go => "Go: the next setlist song starts now",
            };
            ui.radio_value(&mut m.action, a, format!("{} ({hint})", a.label()));
        }
        ui.weak("Bank select is ignored; only the program number is used.");

        m.enabled = on;
        if m != before {
            let r = self.ctl.set_midi(m);
            self.report(r);
        }
        ui.add_space(6.0);
        match self.ctl.midi_link() {
            MidiLink::Off => ui.weak("Off."),
            MidiLink::Connecting(p) => ui.colored_label(WARN_AMBER, format!("Opening \"{p}\"…")),
            MidiLink::Connected(p) => ui.colored_label(OK_GREEN, format!("Listening to \"{p}\".")),
            MidiLink::Lost { port, reason } => ui.colored_label(
                ERROR_RED,
                format!("\"{port}\": {reason}. Reconnects when it returns."),
            ),
        };
    }

    /// The status-bar MIDI indicator (when on); click opens the window.
    pub(super) fn midi_indicator(&mut self, ui: &mut Ui) {
        let (text, color, hover) = match self.ctl.midi_link() {
            MidiLink::Off => return,
            MidiLink::Connecting(p) => ("MIDI…", WARN_AMBER, format!("Opening \"{p}\".")),
            MidiLink::Connected(p) => (
                "MIDI",
                OK_GREEN,
                format!("Listening to \"{p}\": program changes place markers while recording."),
            ),
            MidiLink::Lost { port, reason } => (
                "MIDI: lost",
                ERROR_RED,
                format!("\"{port}\": {reason}. Reconnects when it returns."),
            ),
        };
        if ui
            .add(egui::Button::new(RichText::new(text).color(color)).small())
            .on_hover_text(hover)
            .clicked()
        {
            self.midi.open = true;
        }
        ui.separator();
    }
}
