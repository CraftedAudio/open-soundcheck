// SPDX-License-Identifier: GPL-3.0-or-later

//! Options → Backup (FR-32): on/off and the backup folder, the backup
//! drive's time left, and the status-bar backup indicator.

use eframe::egui::{self, Color32, RichText, Ui};
use osmt_engine::BackupState;

use super::OsmtApp;
use crate::timeline;

const OK_GREEN: Color32 = Color32::from_rgb(90, 200, 110);
const WARN_AMBER: Color32 = Color32::from_rgb(240, 160, 40);
const ERROR_RED: Color32 = Color32::from_rgb(255, 90, 90);

/// State of the Backup window.
#[derive(Debug, Default)]
pub struct BackupWindow {
    /// Whether the window is open.
    pub open: bool,
}

/// Status-bar text and color for a backup state, `None` when off.
pub fn state_label(state: BackupState) -> Option<(&'static str, Color32)> {
    match state {
        BackupState::Off => None,
        BackupState::Ok => Some(("Backup: OK", OK_GREEN)),
        BackupState::Behind => Some(("Backup: behind", WARN_AMBER)),
        BackupState::Stopped => Some(("Backup: stopped", ERROR_RED)),
    }
}

impl OsmtApp {
    pub(super) fn backup_window(&mut self, ctx: &egui::Context) {
        if !self.backup.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Backup")
            .open(&mut open)
            .default_width(420.0)
            .resizable(false)
            .show(ctx, |ui| self.backup_body(ui));
        self.backup.open = open;
    }

    fn backup_body(&mut self, ui: &mut Ui) {
        let settings = self.ctl.settings().backup.clone();
        let recording = self.ctl.is_recording();
        ui.label(
            "A second, complete copy of every recording, written while it is made \
             (e.g. to a second drive). A slow, full or missing backup drive stops only \
             the backup, never the main recording.",
        );
        ui.add_space(6.0);

        ui.add_enabled_ui(!recording, |ui| {
            let mut on = settings.enabled;
            if ui
                .checkbox(&mut on, RichText::new("Backup copy on").strong())
                .changed()
            {
                let folder = match (&settings.folder, on) {
                    (None, true) => rfd::FileDialog::new()
                        .set_title("Backup folder")
                        .pick_folder(),
                    (f, _) => f.clone(),
                };
                if !on || folder.is_some() {
                    let r = self.ctl.set_backup(on, folder);
                    self.report(r);
                }
            }
            ui.horizontal(|ui| {
                ui.label("Backup folder:");
                match &settings.folder {
                    Some(f) => ui.monospace(f.display().to_string()),
                    None => ui.weak("none"),
                };
            });
            if ui.button("Choose folder…").clicked() {
                if let Some(f) = rfd::FileDialog::new()
                    .set_title("Backup folder")
                    .pick_folder()
                {
                    let r = self.ctl.set_backup(settings.enabled, Some(f));
                    self.report(r);
                }
            }
        });
        if recording {
            ui.weak("The backup can be changed when not recording.");
        }

        if settings.enabled {
            ui.add_space(6.0);
            if let Some(main) = self.ctl.folder() {
                if let (Some(root), Some(name)) = (&settings.folder, main.root().file_name()) {
                    ui.label(format!(
                        "This recording's copy: {}",
                        root.join(name).display()
                    ));
                }
            }
            match self.ctl.backup_disk() {
                Some(d) => {
                    let text = format!(
                        "Backup disk: {} left ({:.1} GB)",
                        timeline::format_secs(d.seconds_left, false),
                        d.free_bytes as f64 / 1e9
                    );
                    if d.low {
                        ui.colored_label(WARN_AMBER, text);
                    } else {
                        ui.label(text);
                    }
                }
                None => {
                    ui.colored_label(WARN_AMBER, "The backup folder cannot be read.");
                }
            }
            if let Some((text, color)) = state_label(self.ctl.backup_state()) {
                ui.colored_label(color, text);
            }
        }
    }

    /// Status-bar part: the backup state and the backup drive's time left.
    pub(super) fn backup_status(&mut self, ui: &mut Ui) {
        if self.ctl.settings().backup.active_folder().is_none() {
            return;
        }
        if let Some((text, color)) = state_label(self.ctl.backup_state()) {
            ui.label(RichText::new(text).color(color).strong());
        } else if self.ctl.backup_finishing() {
            ui.colored_label(WARN_AMBER, "Backup: finishing");
        }
        let response = match self.ctl.backup_disk() {
            Some(d) => {
                let text = format!(
                    "Backup disk: {} left",
                    timeline::format_secs(d.seconds_left, false)
                );
                if d.low {
                    ui.colored_label(WARN_AMBER, text)
                } else {
                    ui.label(text)
                }
            }
            None => ui.colored_label(WARN_AMBER, "Backup disk: not found"),
        };
        response.on_hover_text("Backup copy (FR-32): Options → Backup");
    }
}
