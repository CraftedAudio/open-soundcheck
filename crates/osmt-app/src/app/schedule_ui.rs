// SPDX-License-Identifier: GPL-3.0-or-later

//! Scheduled recording in the app (FR-46): the Show editor's Schedule
//! section, the recordings folder (an app setting), and the transport's
//! schedule line with Skip today.

use chrono::{NaiveDate, NaiveTime};
use eframe::egui::{self, Button, Color32, RichText, TextEdit, Ui};
use osmt_core::schedule::{parse_hm, SILENCE_MIN_RANGE, START_LEVEL_RANGE_DB};
use osmt_core::{Schedule, ScheduleState, StartMode};

use super::OsmtApp;

const ARMED: Color32 = Color32::from_rgb(240, 160, 40);

/// A `HH:MM` field: typed text is kept while it has focus and applied when
/// it loses it (or on Enter). Returns the new time when one was entered.
fn time_field(ui: &mut Ui, id: &str, value: NaiveTime) -> Option<NaiveTime> {
    let id = ui.make_persistent_id(id);
    let mut text = ui
        .data_mut(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| value.format("%H:%M").to_string());
    let r = ui.add(
        TextEdit::singleline(&mut text)
            .desired_width(48.0)
            .hint_text("HH:MM"),
    );
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, text));
        return None;
    }
    ui.data_mut(|d| d.remove::<String>(id));
    if r.lost_focus() {
        return parse_hm(&text).filter(|&t| t != value);
    }
    None
}

/// A `yyyy-mm-dd` field, like [`time_field`].
fn date_field(ui: &mut Ui, id: &str, value: NaiveDate) -> Option<NaiveDate> {
    let id = ui.make_persistent_id(id);
    let mut text = ui
        .data_mut(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| value.format("%Y-%m-%d").to_string());
    let r = ui.add(
        TextEdit::singleline(&mut text)
            .desired_width(84.0)
            .hint_text("yyyy-mm-dd"),
    );
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, text));
        return None;
    }
    ui.data_mut(|d| d.remove::<String>(id));
    if r.lost_focus() {
        return NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
            .ok()
            .filter(|&d| d != value);
    }
    None
}

impl OsmtApp {
    /// The Show editor's Schedule section (FR-46). Edits apply at once,
    /// also while armed.
    pub(super) fn schedule_section(&mut self, ui: &mut Ui) {
        let current = self.ctl.show().schedule.clone();
        let header = match &current {
            Some(s) if s.enabled => "Schedule: on",
            _ => "Schedule: off",
        };
        egui::CollapsingHeader::new(header)
            .id_salt("schedule-section")
            .default_open(current.as_ref().is_some_and(|s| s.enabled))
            .show(ui, |ui| {
                let mut s = current.clone().unwrap_or_else(|| Schedule {
                    enabled: false,
                    ..Schedule::default()
                });
                self.schedule_fields(ui, &mut s);
                let new = Some(s);
                if new != current {
                    self.ctl.edit_show(|show| show.schedule = new);
                }
                ui.separator();
                self.recordings_folder_row(ui);
                if let Some(line) = self.ctl.schedule_line() {
                    ui.label(RichText::new(line).strong());
                }
            });
    }

    fn schedule_fields(&mut self, ui: &mut Ui, s: &mut Schedule) {
        ui.checkbox(&mut s.enabled, "Record on a schedule")
            .on_hover_text(
                "Arms at the arm time (Preflight, device, pre-roll), starts on time or on the first signal, and can stop after silence. Record and Stop by hand always work.",
            );
        ui.add_enabled_ui(s.enabled, |ui| {
            egui::Grid::new("schedule-grid")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Days");
                    ui.horizontal(|ui| {
                        if ui.radio(s.date.is_none(), "Every day the show is open").clicked() {
                            s.date = None;
                        }
                        let today = chrono::Local::now().date_naive();
                        if ui.radio(s.date.is_some(), "One date").clicked() && s.date.is_none() {
                            s.date = Some(today);
                        }
                        if let Some(d) = s.date {
                            if let Some(d) = date_field(ui, "schedule-date", d) {
                                s.date = Some(d);
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("Arm at");
                    ui.horizontal(|ui| {
                        if let Some(t) = time_field(ui, "schedule-arm", s.arm_at) {
                            s.arm_at = t;
                        }
                        ui.weak("Preflight runs, the device opens and the pre-roll starts");
                    });
                    ui.end_row();

                    ui.label("Start");
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            if ui.radio(s.start == StartMode::Signal, "On the first signal").clicked() {
                                s.start = StartMode::Signal;
                            }
                            if ui.radio(s.start == StartMode::Time, "At a time").clicked() {
                                s.start = StartMode::Time;
                                if s.start_at.is_none() {
                                    s.start_at = Some(s.arm_at);
                                }
                            }
                        });
                        ui.horizontal(|ui| match s.start {
                            StartMode::Time => {
                                ui.label("Start at");
                                let t = s.start_at.unwrap_or(s.arm_at);
                                if let Some(t) = time_field(ui, "schedule-start", t) {
                                    s.start_at = Some(t);
                                }
                            }
                            StartMode::Signal => {
                                let mut latest = s.start_at.is_some();
                                if ui.checkbox(&mut latest, "Latest start").changed() {
                                    s.start_at = latest.then_some(s.start_at.unwrap_or(s.arm_at));
                                }
                                if let Some(t) = s.start_at {
                                    if let Some(t) = time_field(ui, "schedule-latest", t) {
                                        s.start_at = Some(t);
                                    }
                                }
                                ui.separator();
                                ui.label("Level");
                                let mut db = s.start_level_db();
                                let (lo, hi) = START_LEVEL_RANGE_DB;
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut db)
                                            .range(lo..=hi)
                                            .speed(0.5)
                                            .suffix(" dBFS"),
                                    )
                                    .on_hover_text(
                                        "Recording starts when an armed track stays at or above this level for 0.5 s; the pre-roll keeps the first notes",
                                    )
                                    .changed()
                                {
                                    s.set_start_level_db(db);
                                }
                            }
                        });
                    });
                    ui.end_row();

                    ui.label("Stop");
                    ui.horizontal(|ui| {
                        let mut auto = s.stop_after_silence_min.is_some();
                        if ui.radio(!auto, "By hand").clicked() {
                            auto = false;
                        }
                        if ui.radio(auto, "After").clicked() {
                            auto = true;
                        }
                        let mut m = s.stop_after_silence_min.unwrap_or(10);
                        let (lo, hi) = SILENCE_MIN_RANGE;
                        ui.add_enabled(
                            auto,
                            egui::DragValue::new(&mut m).range(lo..=hi).suffix(" min"),
                        );
                        ui.label("of silence");
                        s.stop_after_silence_min = auto.then_some(m);
                        let mut not_before = s.stop_not_before.is_some();
                        ui.add_enabled_ui(auto, |ui| {
                            if ui.checkbox(&mut not_before, "not before").changed() {
                                s.stop_not_before =
                                    not_before.then_some(s.stop_not_before.unwrap_or(s.arm_at));
                            }
                            if let Some(t) = s.stop_not_before {
                                if let Some(t) = time_field(ui, "schedule-stop", t) {
                                    s.stop_not_before = Some(t);
                                }
                            }
                        });
                    });
                    ui.end_row();
                });
            ui.weak(
                "Silence: every armed track below the auto-marker threshold. The schedule only stops a recording it started.",
            );
        });
        if let Some(p) = s.problem() {
            ui.colored_label(ARMED, format!("Not running: {p}."));
        }
    }

    /// The recordings folder (an app setting, FR-46).
    pub(super) fn recordings_folder_row(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label("Dated folders go into");
            let shown = self
                .ctl
                .settings()
                .recordings_folder()
                .map_or_else(|| "(none)".to_owned(), |p| p.display().to_string());
            ui.monospace(shown);
            if ui
                .button("Choose…")
                .on_hover_text("A setting of this computer, not of the show")
                .clicked()
            {
                self.choose_recordings_folder();
            }
        });
    }

    /// Asks for the recordings folder.
    pub(super) fn choose_recordings_folder(&mut self) {
        let mut d = rfd::FileDialog::new()
            .set_title("Recordings folder (scheduled recordings make dated folders in it)");
        if let Some(p) = self.ctl.settings().recordings_folder() {
            d = d.set_directory(p);
        }
        if let Some(p) = d.pick_folder() {
            self.ctl.edit_settings(|s| s.recordings_folder = Some(p));
        }
    }

    /// The transport's schedule line, colored while armed, with Skip today.
    pub(super) fn schedule_transport(&mut self, ui: &mut Ui) {
        let Some(line) = self.ctl.schedule_line() else {
            return;
        };
        let state = self.ctl.schedule_state();
        let mut text = RichText::new(line);
        if state == ScheduleState::Armed {
            text = text.color(ARMED).strong();
        }
        if ui
            .label(text)
            .on_hover_text("Scheduled recording (Show editor → Schedule)")
            .clicked()
        {
            self.show_editor = true;
        }
        if self.ctl.can_skip_schedule()
            && ui
                .add(Button::new("Skip today").small())
                .on_hover_text(
                    "Skips the rest of today's schedule. A recording that is running goes on.",
                )
                .clicked()
        {
            self.skip_confirm = true;
        }
        if self.skip_confirm {
            let mut open = true;
            let mut close = false;
            egui::Window::new("Skip today's schedule?")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label(
                        "Disarms the schedule until tomorrow. A recording that is running goes on; only the schedule's stop is cancelled.",
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Skip today").clicked() {
                            let r = self.ctl.skip_schedule();
                            self.report(r);
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            self.skip_confirm = open && !close;
        }
    }
}
