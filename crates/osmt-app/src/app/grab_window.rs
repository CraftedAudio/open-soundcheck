// SPDX-License-Identifier: GPL-3.0-or-later

//! The **Grab mix** window (FR-41): reads every input channel's fader,
//! mute and pan from the console on a background thread (read-only
//! queries), shows what changes and applies it to the base mix, the
//! current section or a setlist song.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui::{self, Color32, RichText, Ui};
use osmt_console::{
    read_console_mix, supports_mix_grab, ConsoleMixRead, ConsoleSettings, Mapping, MixPlan, MixRow,
    MIX_TIMEOUT,
};
use osmt_core::TrackMix;

use super::mixer::{level_text, pan_text};
use super::OsmtApp;
use crate::controller::GrabTarget;

const CHANGED: Color32 = Color32::from_rgb(240, 200, 60);
const WARN: Color32 = Color32::from_rgb(230, 160, 60);

enum JobMsg {
    Progress(usize, usize),
    Done(Result<ConsoleMixRead, String>),
}

struct GrabJob {
    rx: Receiver<JobMsg>,
    cancel: Arc<AtomicBool>,
    progress: (usize, usize),
}

/// State of the Grab mix window.
#[derive(Default)]
pub struct GrabWindow {
    open: bool,
    target: Option<GrabTarget>,
    job: Option<GrabJob>,
    read: Option<ConsoleMixRead>,
    error: Option<String>,
    mapping: Mapping,
}

impl GrabWindow {
    /// Whether a read is running.
    pub fn reading(&self) -> bool {
        self.job.is_some()
    }

    fn start(&mut self, ctx: &egui::Context, console: ConsoleSettings) {
        self.cancel();
        self.read = None;
        self.error = None;
        if !supports_mix_grab(console.kind) {
            self.error = Some(format!(
                "{} does not report fader levels: grab the mix from an X32/M32, Wing or Yamaha console.",
                console.kind.label()
            ));
            return;
        }
        if console.address.trim().is_empty() {
            self.error = Some("Set the console's address first (Options → Console).".into());
            return;
        }
        let (tx, rx) = crossbeam_channel::unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("osmt-console-mix".into())
            .spawn(move || {
                let r = read_console_mix(&console, MIX_TIMEOUT, &mut |d, t| {
                    let _ = tx.send(JobMsg::Progress(d, t));
                    ctx.request_repaint();
                    !stop.load(Ordering::Relaxed)
                });
                let _ = tx.send(JobMsg::Done(r.map_err(|e| e.to_string())));
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(GrabJob {
                    rx,
                    cancel,
                    progress: (0, 0),
                });
            }
            Err(e) => self.error = Some(format!("cannot start the read: {e}")),
        }
    }

    fn poll(&mut self) {
        let Some(job) = &mut self.job else {
            return;
        };
        loop {
            match job.rx.try_recv() {
                Ok(JobMsg::Progress(d, t)) => job.progress = (d, t),
                Ok(JobMsg::Done(r)) => {
                    self.job = None;
                    match r {
                        Ok(read) => self.read = Some(read),
                        Err(e) => self.error = Some(e),
                    }
                    return;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    self.error = Some("the read stopped".into());
                    return;
                }
            }
        }
    }

    fn cancel(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl OsmtApp {
    /// Opens the Grab mix window for `target` and starts reading the
    /// console.
    pub(super) fn start_grab(&mut self, ctx: &egui::Context, target: GrabTarget) {
        self.grab.open = true;
        self.grab.target = Some(target);
        let console = self.ctl.console_settings();
        self.grab.start(ctx, console);
    }

    /// Opens the Grab mix window with a read already made, at its preview
    /// (headless tests).
    pub fn open_grab_preview(&mut self, target: GrabTarget, read: ConsoleMixRead) {
        self.close_grab();
        self.grab.open = true;
        self.grab.target = Some(target);
        self.grab.read = Some(read);
    }

    /// Whether the Grab mix window is open.
    pub fn grab_open(&self) -> bool {
        self.grab.open
    }

    pub(super) fn grab_window(&mut self, ctx: &egui::Context) {
        self.grab.poll();
        if !self.grab.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Grab mix from the console")
            .open(&mut open)
            .default_width(620.0)
            .default_height(520.0)
            .show(ctx, |ui| self.grab_body(ui));
        if !open {
            self.close_grab();
        }
    }

    /// Closes the Grab mix window, stopping a running read.
    pub fn close_grab(&mut self) {
        self.grab.cancel();
        self.grab = GrabWindow::default();
    }

    fn grab_body(&mut self, ui: &mut Ui) {
        let Some(target) = self.grab.target else {
            return;
        };
        let console = self.ctl.console_settings();
        ui.label(
            RichText::new(format!(
                "Into {}: fader level, pan and mute of every input channel.",
                self.ctl.grab_target_text(target)
            ))
            .strong(),
        );
        ui.label(
            "Read-only: nothing on the console changes. Polarity, DCAs and main-LR assignment \
             are not read; play tracks keep their send level.",
        );
        if matches!(target, GrabTarget::Song(_)) {
            ui.colored_label(
                WARN,
                "Recall this song's scene on the console first: the app never recalls a scene.",
            );
        }
        ui.horizontal(|ui| {
            ui.label(format!("{} at {}", console.kind.label(), console.address));
            if ui
                .add_enabled(!self.grab.reading(), egui::Button::new("Read again"))
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.grab.start(&ctx, console.clone());
            }
            if ui.button("Console settings…").clicked() {
                self.console.settings_open = true;
            }
        });
        if let Some(job) = &self.grab.job {
            let (d, t) = job.progress;
            let mut cancel = false;
            ui.horizontal(|ui| {
                let frac = if t == 0 { 0.0 } else { d as f32 / t as f32 };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("{d}/{t} channels"))
                        .desired_width(260.0),
                );
                cancel = ui.button("Cancel").clicked();
            });
            if cancel {
                self.grab.cancel();
            }
        }
        if let Some(e) = &self.grab.error {
            ui.colored_label(WARN, e);
        }
        ui.separator();
        let Some(read) = self.grab.read.clone() else {
            return;
        };
        ui.horizontal(|ui| {
            ui.label("Console channel goes to");
            ui.radio_value(
                &mut self.grab.mapping,
                Mapping::ByChannel,
                "each track's console channel",
            )
            .on_hover_text(
                "Normally the track on that channel; set a different console channel in the Show editor's Console column.",
            );
            ui.radio_value(
                &mut self.grab.mapping,
                Mapping::TrackOrder,
                "tracks in order",
            )
            .on_hover_text(
                "Channel 1 → track 1, channel 2 → track 2…; channel numbers do not change.",
            );
        });
        let current = self.ctl.grab_current(target);
        let plan = MixPlan::new(self.ctl.show(), &read, self.grab.mapping, &current);
        let changes = plan.changes().len();
        let unanswered: Vec<String> = plan.unanswered().map(|r| r.channel.to_string()).collect();
        if !unanswered.is_empty() {
            ui.colored_label(
                WARN,
                format!(
                    "No answer from channel {}: left unchanged.",
                    unanswered.join(", ")
                ),
            );
        }
        let unmatched = plan.unmatched().count();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    changes > 0,
                    egui::Button::new(format!("Apply ({changes} tracks)")),
                )
                .clicked()
            {
                let r = self.ctl.apply_grab(target, &plan);
                let ok = r.is_ok();
                self.report(r.map(|_| ()));
                if ok {
                    self.close_grab();
                }
            }
            if ui.button("Cancel").clicked() {
                self.close_grab();
            }
            let mut note = if changes == 0 {
                "Nothing to change.".to_owned()
            } else {
                "Nothing changes until you apply.".to_owned()
            };
            if unmatched > 0 {
                note.push_str(&format!(" {unmatched} console channels have no track."));
            }
            ui.label(RichText::new(note).weak());
        });
        ui.separator();
        grab_table(ui, &plan);
    }
}

fn mix_cell(ui: &mut Ui, row: &MixRow, f: impl Fn(&TrackMix) -> String) {
    match (row.old, row.new) {
        (Some(old), Some(new)) if f(&old) != f(&new) => {
            ui.label(RichText::new(format!("{} → {}", f(&old), f(&new))).color(CHANGED));
        }
        (Some(old), _) => {
            ui.label(RichText::new(f(&old)).weak());
        }
        _ => {
            ui.label("");
        }
    }
}

fn grab_table(ui: &mut Ui, plan: &MixPlan) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Grid::new("grab-preview")
                .num_columns(5)
                .striped(true)
                .spacing([14.0, 4.0])
                .show(ui, |ui| {
                    for h in ["Console", "Track", "Level", "Pan", "Mute"] {
                        ui.label(RichText::new(h).strong());
                    }
                    ui.end_row();
                    for row in &plan.rows {
                        ui.label(format!("ch {}", row.channel));
                        let Some(n) = row.track_number else {
                            ui.label(RichText::new("no track").weak());
                            ui.label("");
                            ui.label("");
                            ui.label("");
                            ui.end_row();
                            continue;
                        };
                        let play = if row.play { " (play)" } else { "" };
                        let r = ui.label(format!("{n} {}{play}", row.track_name));
                        if row.play {
                            r.on_hover_text(
                                "A play track: only its mix changes, never its send level.",
                            );
                        }
                        if row.console.is_none() {
                            ui.label(RichText::new("no answer").color(WARN));
                            ui.label("");
                            ui.label("");
                            ui.end_row();
                            continue;
                        }
                        mix_cell(ui, row, |m| level_text(m.level_db));
                        if row.pan_kept {
                            ui.label(RichText::new("kept").weak()).on_hover_text(
                                "This console channel feeds several tracks (a stereo strip): each keeps its own pan.",
                            );
                        } else {
                            mix_cell(ui, row, |m| pan_text(m.pan));
                        }
                        mix_cell(ui, row, |m| if m.mute { "muted" } else { "–" }.to_owned());
                        ui.end_row();
                    }
                });
        });
}
