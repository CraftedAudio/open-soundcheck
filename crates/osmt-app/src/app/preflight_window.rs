// SPDX-License-Identifier: GPL-3.0-or-later

//! The Preflight window (FR-45): Run (asking for a recording folder when
//! none is open), progress and Cancel, each check's result with its
//! reasons, the listening time (a show setting) and Open report; and the
//! transport's Preflight button, colored by the latest result until the
//! next Preflight or Record.

use eframe::egui::{self, Button, Color32, RichText, Ui};
use osmt_core::{CheckStatus, MAX_PREFLIGHT_LISTEN_S, MIN_PREFLIGHT_LISTEN_S};

use super::OsmtApp;

const OK_GREEN: Color32 = Color32::from_rgb(90, 200, 110);
const WARN_AMBER: Color32 = Color32::from_rgb(240, 160, 40);
const ERROR_RED: Color32 = Color32::from_rgb(255, 90, 90);

/// State of the Preflight window.
#[derive(Debug, Default)]
pub struct PreflightWindow {
    /// Whether the window is open.
    pub open: bool,
}

/// The color and word for a check's result.
pub fn status_look(s: CheckStatus) -> (Color32, &'static str) {
    match s {
        CheckStatus::Passed => (OK_GREEN, "✔ passed"),
        CheckStatus::Warning => (WARN_AMBER, "⚠ warning"),
        CheckStatus::Failed => (ERROR_RED, "✖ failed"),
    }
}

impl OsmtApp {
    /// Opens the Preflight window and runs it (asks for a recording folder
    /// first when none is open).
    pub(super) fn run_preflight(&mut self) {
        self.preflight_win.open = true;
        if self.ctl.folder().is_none() {
            let Some(p) = rfd::FileDialog::new()
                .set_title("Recording folder for the show (the preflight report goes into it)")
                .pick_folder()
            else {
                return;
            };
            let r = if p.join(osmt_core::SESSION_FILE).exists() {
                self.ctl.open_folder(&p)
            } else {
                self.ctl.new_folder(&p)
            };
            if r.is_err() {
                self.report(r);
                return;
            }
        }
        let r = self.ctl.preflight();
        self.report(r);
    }

    /// The transport's Preflight button: grey before a run, then green,
    /// amber or red by the result; it opens the window.
    pub(super) fn preflight_button(&mut self, ui: &mut Ui) {
        let recording = self.ctl.is_recording();
        let (text, color, tip) = match (self.ctl.preflight_progress(), self.ctl.preflight_result())
        {
            (Some((p, _)), _) => (
                format!("Preflight {:.0} %", p * 100.0),
                None,
                "Preflight is running".to_owned(),
            ),
            (None, Some((r, _))) => {
                let (c, _) = status_look(r.status());
                ("Preflight".to_owned(), Some(c), r.summary())
            }
            (None, None) => (
                "Preflight".to_owned(),
                None,
                "Check the device, tracks, signal, drives, memory, power and console before the show"
                    .to_owned(),
            ),
        };
        let mut label = RichText::new(text);
        if let Some(c) = color {
            label = label.color(c).strong();
        }
        let b = ui
            .add_enabled(!recording, Button::new(label))
            .on_hover_text(tip)
            .on_disabled_hover_text("Preflight does not run while recording.");
        if b.clicked() {
            self.preflight_win.open = true;
        }
    }

    pub(super) fn preflight_window(&mut self, ctx: &egui::Context) {
        if !self.preflight_win.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Preflight")
            .open(&mut open)
            .default_width(560.0)
            .default_height(420.0)
            .resizable(true)
            .show(ctx, |ui| self.preflight_body(ui));
        self.preflight_win.open = open;
    }

    fn preflight_body(&mut self, ui: &mut Ui) {
        let recording = self.ctl.is_recording();
        let running = self
            .ctl
            .preflight_progress()
            .map(|(p, step)| (p, step.to_owned()));
        ui.label(
            "Checks the device, the armed tracks and their signal, both drives (time, \
             write speed, file system), memory, power, and where set the console's names, \
             play-track media, the stereo-mix device, MIDI and the remote ports. It never \
             blocks Record.",
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            match &running {
                Some((p, step)) => {
                    ui.add(
                        egui::ProgressBar::new(*p as f32)
                            .desired_width(220.0)
                            .text(format!("{step}… {:.0} %", p * 100.0)),
                    );
                    if ui.button("Cancel").clicked() {
                        self.ctl.cancel_preflight();
                    }
                }
                None => {
                    let label = if self.ctl.folder().is_some() {
                        "Run Preflight"
                    } else {
                        "Run Preflight…"
                    };
                    if ui
                        .add_enabled(!recording, Button::new(RichText::new(label).strong()))
                        .on_disabled_hover_text("Preflight does not run while recording.")
                        .clicked()
                    {
                        self.run_preflight();
                    }
                }
            }
            ui.separator();
            ui.label("Listen for");
            let mut secs = self.ctl.show().preflight_listen_s();
            let r = ui
                .add_enabled(
                    running.is_none() && !recording,
                    egui::DragValue::new(&mut secs)
                        .range(MIN_PREFLIGHT_LISTEN_S..=MAX_PREFLIGHT_LISTEN_S)
                        .suffix(" s"),
                )
                .on_hover_text(
                    "How long the signal check listens to the armed tracks (a show setting)",
                );
            if r.changed() {
                self.ctl.edit_show(|s| s.set_preflight_listen_s(secs));
            }
            ui.separator();
            if ui
                .add_enabled(self.ctl.folder().is_some(), Button::new("Open report"))
                .on_hover_text("Open the newest preflight report in the browser")
                .clicked()
            {
                match self.ctl.latest_preflight() {
                    Some(p) => {
                        if let Err(e) = crate::manual::open_with_default_app(&p) {
                            self.ctl
                                .error(format!("Could not open {}: {e}", p.display()));
                        }
                    }
                    None => self
                        .ctl
                        .info("No preflight report yet: Run Preflight writes one."),
                }
            }
        });
        ui.separator();
        let Some((r, report)) = self.ctl.preflight_result().cloned() else {
            if running.is_none() {
                ui.weak(if recording {
                    "Not run since recording started."
                } else {
                    "Not run yet."
                });
            }
            return;
        };
        let (c, _) = status_look(r.status());
        ui.label(
            RichText::new(format!(
                "{}  ·  {}",
                r.summary(),
                r.made_at.format("%H:%M:%S")
            ))
            .color(c)
            .strong(),
        );
        if let Some(p) = &report {
            ui.weak(format!("Report: {}", p.display()));
        }
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .id_salt("preflight-checks")
            .show(ui, |ui| {
                egui::Grid::new("preflight-grid")
                    .num_columns(3)
                    .spacing([12.0, 6.0])
                    .striped(true)
                    .show(ui, |ui| {
                        for check in &r.checks {
                            let (c, word) = status_look(check.status);
                            ui.label(RichText::new(check.kind.title()).strong());
                            ui.label(RichText::new(word).color(c));
                            ui.vertical(|ui| {
                                ui.label(&check.reason);
                                for d in &check.details {
                                    ui.weak(format!("• {d}"));
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks() {
        assert_eq!(status_look(CheckStatus::Failed).0, ERROR_RED);
        assert_eq!(status_look(CheckStatus::Warning).1, "⚠ warning");
    }
}
