// SPDX-License-Identifier: GPL-3.0-or-later

//! The **Bounce mix** window (FR-42): what to bounce (the whole recording,
//! the selection, one file per song or per section), the format, the MP3
//! bit rate, normalizing and its target, and Include the click. The bounce
//! runs on the engine's background thread; its progress and Cancel are in
//! the status line, and when it is done a window lists the files with
//! their loudness and true peak, with **Open folder**.

use eframe::egui::{self, Button, Color32, RichText, Ui};
use osmt_core::bounce::{MAX_MP3_RATE, MAX_TRUE_PEAK_DBTP, MP3_BITRATES, TARGET_LUFS_RANGE};
use osmt_core::{BounceFormat, BounceRange};
use osmt_engine::BounceResult;

use super::OsmtApp;
use crate::timeline::format_position;

const WARN: Color32 = Color32::from_rgb(230, 160, 60);

/// State of the Bounce mix windows.
#[derive(Debug, Default)]
pub struct BounceWindow {
    open: bool,
    range: BounceRange,
    done: Option<BounceResult>,
    qr: super::remote_window::QrCache,
}

impl OsmtApp {
    /// Opens the Bounce mix window on `range` (FR-42).
    pub fn open_bounce(&mut self, range: BounceRange) {
        if self.ctl.can_bounce() {
            self.bounce.range = range;
            self.bounce.open = true;
        }
    }

    /// Opens the Bounce mix window on the time selection, or the whole
    /// recording when nothing is selected.
    pub fn open_bounce_selection(&mut self) {
        let range = match self.ctl.time_selection() {
            Some((start, end)) => BounceRange::Selection { start, end },
            None => BounceRange::Whole,
        };
        self.open_bounce(range);
    }

    /// Whether the Bounce finished window is open (screenshots, tests).
    pub fn bounce_done_open(&self) -> bool {
        self.bounce.done.is_some()
    }

    /// Closes the Bounce mix and Bounce finished windows.
    pub fn close_bounce(&mut self) {
        self.bounce.open = false;
        self.bounce.done = None;
    }

    /// Whether the Bounce mix window is open (tests).
    pub fn bounce_open(&self) -> bool {
        self.bounce.open
    }

    pub(super) fn bounce_windows(&mut self, ctx: &egui::Context) {
        if let Some(r) = self.ctl.take_finished_bounce() {
            self.bounce.done = Some(r);
        }
        if self.bounce.open {
            let mut open = true;
            egui::Window::new("Bounce mix")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(440.0)
                .show(ctx, |ui| self.bounce_body(ui));
            self.bounce.open &= open;
        }
        if self.bounce.done.is_some() {
            let mut open = true;
            egui::Window::new("Bounce finished")
                .open(&mut open)
                .collapsible(false)
                .default_width(520.0)
                .show(ctx, |ui| self.bounce_done_body(ui));
            if !open {
                self.bounce.done = None;
            }
        }
    }

    fn bounce_body(&mut self, ui: &mut Ui) {
        let rate = self.ctl.timeline_rate();
        ui.label("Renders the stereo mix from the recorded files into a new folder in Exports/. Lane mute and solo do not apply; sources are never changed.");
        ui.add_space(4.0);

        // What.
        ui.strong("Bounce");
        let sel = self
            .ctl
            .time_selection()
            .map(|(start, end)| BounceRange::Selection { start, end });
        let mut range = self.bounce.range;
        if matches!(range, BounceRange::Selection { .. }) && sel.is_none() {
            range = BounceRange::Whole;
        }
        let choices = [
            (Some(BounceRange::Whole), "The whole recording".to_owned()),
            (
                sel,
                match sel {
                    Some(BounceRange::Selection { start, end }) => format!(
                        "The selection, {} – {} ({})",
                        format_position(start, rate),
                        format_position(end, rate),
                        format_position(end - start, rate)
                    ),
                    _ => "The selection (nothing is selected)".to_owned(),
                },
            ),
            (Some(BounceRange::Songs), "One file per song".to_owned()),
            (
                Some(BounceRange::Sections),
                "One file per marker-to-marker section".to_owned(),
            ),
        ];
        for (value, label) in choices {
            let n = value.map_or(0, |v| self.ctl.bounce_count(v));
            ui.add_enabled_ui(n > 0, |ui| {
                let text = match value {
                    Some(BounceRange::Songs | BounceRange::Sections) if n > 0 => {
                        format!("{label} ({n})")
                    }
                    Some(BounceRange::Songs) => format!("{label} (no song start markers)"),
                    Some(BounceRange::Sections) => format!("{label} (no markers)"),
                    _ => label,
                };
                if let Some(v) = value {
                    if ui.radio(range == v, text).clicked() {
                        range = v;
                    }
                } else {
                    let _ = ui.radio(false, text);
                }
            });
        }
        self.bounce.range = range;
        ui.add_space(4.0);

        // How.
        let mut c = self.ctl.bounce_choices();
        egui::Grid::new("bounce-choices")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Format");
                egui::ComboBox::from_id_salt("bounce-format")
                    .selected_text(c.format.label())
                    .show_ui(ui, |ui| {
                        for f in BounceFormat::ALL {
                            ui.selectable_value(&mut c.format, f, f.label());
                        }
                    });
                ui.end_row();
                if c.format == BounceFormat::Mp3 {
                    ui.label("Bit rate");
                    egui::ComboBox::from_id_salt("bounce-kbps")
                        .selected_text(format!("{} kbps", c.mp3_kbps))
                        .show_ui(ui, |ui| {
                            for k in MP3_BITRATES {
                                ui.selectable_value(&mut c.mp3_kbps, k, format!("{k} kbps"));
                            }
                        });
                    ui.end_row();
                }
                ui.label("Loudness");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut c.normalize, "Normalize to");
                    ui.add_enabled(
                        c.normalize,
                        egui::DragValue::new(&mut c.target_lufs)
                            .range(TARGET_LUFS_RANGE.0..=TARGET_LUFS_RANGE.1)
                            .speed(0.1)
                            .fixed_decimals(1)
                            .suffix(" LUFS"),
                    );
                });
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut c.include_click, "Include the click")
                    .on_hover_text(
                        "The click's printed file where the take has one, else its segments",
                    );
                ui.end_row();
            });
        if c.normalize {
            ui.weak(format!(
                "Each file is normalized on its own, with a true-peak limit of {MAX_TRUE_PEAK_DBTP:.0} dBTP. Streaming services use −14 LUFS, podcasts −16."
            ));
        } else {
            ui.weak("Not normalized: the master level and the stereo mix's safety limiter, as you hear it.");
        }
        if c.format == BounceFormat::Mp3 && rate > MAX_MP3_RATE {
            ui.weak(format!(
                "MP3 is written at {} kHz (the recording is at {} kHz).",
                MAX_MP3_RATE / 1000,
                rate / 1000
            ));
        }
        self.ctl.set_bounce_choices(c);

        ui.add_space(6.0);
        let n = self.ctl.bounce_count(range);
        ui.horizontal(|ui| {
            let label = if n == 1 {
                "Bounce".to_owned()
            } else {
                format!("Bounce {n} files")
            };
            if ui
                .add_enabled(self.ctl.can_bounce() && n > 0, Button::new(label))
                .clicked()
            {
                let r = self.ctl.start_bounce(range);
                self.report(r);
                self.bounce.open = false;
            }
            if ui.button("Cancel").clicked() {
                self.bounce.open = false;
            }
        });
        if self.ctl.is_recording() {
            ui.colored_label(WARN, "Stop recording to bounce.");
        }
    }

    fn bounce_done_body(&mut self, ui: &mut Ui) {
        let Some(done) = &self.bounce.done else {
            return;
        };
        let rate = self.ctl.timeline_rate();
        ui.label(format!(
            "{} file(s) in {}",
            done.files.len(),
            done.dir.display()
        ));
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| {
                egui::Grid::new("bounce-done")
                    .striped(true)
                    .spacing([12.0, 4.0])
                    .show(ui, |ui| {
                        ui.strong("File");
                        ui.strong("Length");
                        ui.strong("Loudness");
                        ui.strong("True peak");
                        ui.end_row();
                        for f in &done.files {
                            let name = f
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            ui.label(name);
                            ui.monospace(format_position(f.frames, rate));
                            ui.monospace(db_text(f.lufs, "LUFS"));
                            ui.monospace(db_text(f.true_peak_db, "dBTP"));
                            ui.end_row();
                        }
                    });
            });
        for p in &done.problems {
            ui.colored_label(WARN, RichText::new(format!("⚠ {p}")));
        }
        let dir = done.dir.clone();
        // With Share on, the band can download it right away (FR-43).
        let ips = self.remote.addresses(std::time::Instant::now()).to_vec();
        if let Some(url) = self.ctl.share_link(&ips) {
            ui.separator();
            ui.horizontal(|ui| {
                if let Some(q) = self.bounce.qr.get(&url) {
                    super::remote_window::draw_qr(ui, q);
                }
                ui.vertical(|ui| {
                    ui.strong("Share is on");
                    ui.label("Scan with a phone's camera to download these files.");
                    ui.weak(&url);
                });
            });
        }
        ui.horizontal(|ui| {
            if ui.button("Open folder").clicked() {
                if let Err(e) = crate::manual::open_with_default_app(&dir) {
                    self.ctl
                        .error(format!("Could not open {}: {e}", dir.display()));
                }
            }
            if ui.button("Close").clicked() {
                self.bounce.done = None;
            }
        });
    }

    /// Bounce progress and Cancel in the status line.
    pub(super) fn bounce_status(&mut self, ui: &mut Ui) {
        let Some((done, file, files)) = self.ctl.bounce_progress() else {
            return;
        };
        let text = if files > 1 {
            format!("Bouncing {file}/{files} {:.0} %", done * 100.0)
        } else {
            format!("Bouncing {:.0} %", done * 100.0)
        };
        ui.add(
            egui::ProgressBar::new(done as f32)
                .desired_width(180.0)
                .text(text),
        );
        if ui.small_button("Cancel bounce").clicked() {
            self.ctl.cancel_bounce();
        }
        ui.separator();
    }
}

/// `-16.0 LUFS`; `–` for silence.
fn db_text(v: f64, unit: &str) -> String {
    if v.is_finite() {
        format!("{v:.1} {unit}")
    } else {
        format!("– {unit}")
    }
}
