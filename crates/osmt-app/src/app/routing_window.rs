// SPDX-License-Identifier: GPL-3.0-or-later

//! **Console channels from the console** (v0.7.1 Wing, v0.9 X32/M32):
//! reads which channel strip feeds each recorder output of the console set
//! in Options → Console on a background thread (read-only queries), shows
//! each track's console channel before and after, lets the user pick for
//! tracks whose source is on several strips, and applies it to the show.
//! Names, colors and the mix grab then follow each track's console channel.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui::{self, Color32, RichText, Ui};
use osmt_console::{
    read_console_routing, supports_routing_read, ConsoleKind, ConsoleRoute, ConsoleRouting,
    ConsoleSettings, RouteRow, UsbStrip, MIX_TIMEOUT,
};

use super::OsmtApp;

const CHANGED: Color32 = Color32::from_rgb(240, 200, 60);
const WARN: Color32 = Color32::from_rgb(230, 160, 60);

enum JobMsg {
    Progress(usize, usize),
    Done(Result<Box<ConsoleRouting>, String>),
}

struct RoutingJob {
    rx: Receiver<JobMsg>,
    cancel: Arc<AtomicBool>,
    progress: (usize, usize),
}

/// State of the Console channels window.
#[derive(Default)]
pub struct RoutingWindow {
    open: bool,
    job: Option<RoutingJob>,
    read: Option<ConsoleRouting>,
    error: Option<String>,
    /// Strips the user picked for ambiguous tracks, by track ID.
    picks: BTreeMap<u32, ConsoleRoute>,
}

impl RoutingWindow {
    fn start(&mut self, ctx: &egui::Context, console: ConsoleSettings) {
        self.cancel();
        self.read = None;
        self.error = None;
        self.picks.clear();
        if !supports_routing_read(console.kind) {
            self.error = Some(format!(
                "{} cannot report its routing. Set each track's console channel in the Show \
                 editor's Console column, from the console's routing or patch screens.",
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
            .name("osmt-console-routing".into())
            .spawn(move || {
                let r = read_console_routing(&console, MIX_TIMEOUT, &mut |d, t| {
                    let _ = tx.send(JobMsg::Progress(d, t));
                    ctx.request_repaint();
                    !stop.load(Ordering::Relaxed)
                });
                let _ = tx.send(JobMsg::Done(r.map(Box::new).map_err(|e| e.to_string())));
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(RoutingJob {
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
                        Ok(read) => self.read = Some(*read),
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

/// A console route in words.
pub(super) fn route_text(route: Option<ConsoleRoute>, channel: u32) -> String {
    match route {
        None => format!("ch {channel}"),
        Some(ConsoleRoute::Channel(n)) => format!("ch {n}"),
        Some(ConsoleRoute::None) => "none".to_owned(),
    }
}

impl OsmtApp {
    /// Opens the Console channels window and starts reading the console.
    pub(super) fn start_routing(&mut self, ctx: &egui::Context) {
        self.routing.open = true;
        let console = self.ctl.console_settings();
        self.routing.start(ctx, console);
    }

    /// Opens the Console channels window with a read already made, at its
    /// preview (headless tests).
    pub fn open_routing_preview(&mut self, read: impl Into<ConsoleRouting>) {
        self.close_routing();
        self.routing.open = true;
        self.routing.read = Some(read.into());
    }

    /// Whether the Console channels window is open.
    pub fn routing_open(&self) -> bool {
        self.routing.open
    }

    /// Closes the Console channels window, stopping a running read.
    pub fn close_routing(&mut self) {
        self.routing.cancel();
        self.routing = RoutingWindow::default();
    }

    pub(super) fn routing_window(&mut self, ctx: &egui::Context) {
        self.routing.poll();
        if !self.routing.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Console channels from the console")
            .open(&mut open)
            .default_width(680.0)
            .default_height(540.0)
            .show(ctx, |ui| self.routing_body(ui));
        if !open {
            self.close_routing();
        }
    }

    fn routing_body(&mut self, ui: &mut Ui) {
        let console = self.ctl.console_settings();
        ui.label(
            RichText::new(
                "Which channel strip each track's name, color and fader come from, \
                 found from the console's routing.",
            )
            .strong(),
        );
        // What the read is about: the read's console once there is one.
        let kind = self
            .routing
            .read
            .as_ref()
            .map_or(console.kind, ConsoleRouting::kind);
        let how = match kind {
            ConsoleKind::X32 => {
                "The track on channel N is recorded from card output N (1–32). Its strip is \
                 the one whose direct out the output carries, or the one whose source is the \
                 same input (through the input blocks and User In/Out). A play track plays \
                 into card input N. Experimental until confirmed on a real X32 or M32 \
                 (firmware 4.0 or later). Read-only: nothing on the console changes."
            }
            ConsoleKind::Wing => {
                "The track on channel N is recorded from USB output N (1–48). Its strip is \
                 the one that mixes the same source, or the strip a User Signal taps. A play \
                 track plays into USB input N. Read-only: nothing on the Wing changes."
            }
            _ => "Only the Wing's and the X32/M32's routing can be read.",
        };
        ui.label(how);
        ui.horizontal(|ui| {
            ui.label(format!("{} at {}", console.kind.label(), console.address));
            let busy = self.routing.job.is_some();
            let label = if self.routing.read.is_some() {
                "Read again"
            } else {
                "Read routing"
            };
            if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                let ctx = ui.ctx().clone();
                self.routing.start(&ctx, console.clone());
            }
            if ui.button("Console settings…").clicked() {
                self.console.settings_open = true;
            }
        });
        if let Some(job) = &self.routing.job {
            let (d, t) = job.progress;
            let mut cancel = false;
            ui.horizontal(|ui| {
                let frac = if t == 0 { 0.0 } else { d as f32 / t as f32 };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("{d}/{t}"))
                        .desired_width(260.0),
                );
                cancel = ui.button("Cancel").clicked();
            });
            if cancel {
                self.routing.cancel();
            }
        }
        if let Some(e) = &self.routing.error {
            ui.colored_label(WARN, e);
        }
        ui.separator();
        let Some(read) = self.routing.read.clone() else {
            return;
        };
        let plan = read.plan(self.ctl.show());
        // What Apply would change, with the picks.
        let mut probe = self.ctl.show().clone();
        let changes = plan.apply(&mut probe, &self.routing.picks).unwrap_or(0);
        let open_choices = plan
            .rows
            .iter()
            .filter(|r| {
                matches!(
                    r.found.as_ref().map(|m| &m.strip),
                    Some(UsbStrip::Ambiguous(_))
                ) && !self.routing.picks.contains_key(&r.track_id)
            })
            .count();
        let recording = self.ctl.is_recording();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    changes > 0 && !recording,
                    egui::Button::new(format!("Apply ({changes} tracks)")),
                )
                .clicked()
            {
                let picks = self.routing.picks.clone();
                let r = self.ctl.apply_console_routes(&plan, &picks);
                let ok = r.is_ok();
                self.report(r.map(|_| ()));
                if ok {
                    self.close_routing();
                }
            }
            if ui.button("Cancel").clicked() {
                self.close_routing();
            }
            let note = if recording {
                "Console channels are locked while recording.".to_owned()
            } else if changes == 0 {
                "Nothing to change.".to_owned()
            } else {
                "Nothing changes until you apply.".to_owned()
            };
            ui.label(RichText::new(note).weak());
        });
        if open_choices > 0 {
            ui.colored_label(
                WARN,
                format!(
                    "{open_choices} tracks' sources are on several strips: pick one for each, \
                     or they keep their console channel."
                ),
            );
        }
        ui.separator();
        let rows = plan.rows.clone();
        let out = read.output_name();
        let header_out = format!("{out} out");
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("routing-preview")
                    .num_columns(5)
                    .striped(true)
                    .spacing([14.0, 4.0])
                    .show(ui, |ui| {
                        for h in [
                            "Track",
                            header_out.as_str(),
                            "Source on the console",
                            "Console channel",
                            "",
                        ] {
                            ui.label(RichText::new(h).strong());
                        }
                        ui.end_row();
                        for row in &rows {
                            self.routing_row(ui, row, out);
                        }
                    });
            });
    }

    fn routing_row(&mut self, ui: &mut Ui, row: &RouteRow, out: &str) {
        ui.label(format!("{} {}", row.track_number, row.track_name));
        let old = route_text(row.old, row.channel);
        let Some(found) = &row.found else {
            ui.label(format!("{}", row.channel));
            ui.label(RichText::new(format!("above the console's {out} outputs")).weak());
            ui.label(RichText::new(old).weak());
            ui.label("");
            ui.end_row();
            return;
        };
        ui.label(format!("{}", found.usb));
        ui.label(&found.source);
        match &found.strip {
            UsbStrip::Ambiguous(strips) => {
                let pick = self.routing.picks.get(&row.track_id).copied();
                let text = match pick {
                    Some(p) => format!("{old} → {}", route_text(Some(p), row.channel)),
                    None => format!("{old} (pick a strip)"),
                };
                egui::ComboBox::from_id_salt(("route-pick", row.track_id))
                    .selected_text(RichText::new(text).color(if pick.is_some() {
                        CHANGED
                    } else {
                        WARN
                    }))
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(pick.is_none(), "keep").clicked() {
                            self.routing.picks.remove(&row.track_id);
                        }
                        for &s in strips {
                            let r = ConsoleRoute::Channel(s);
                            if ui
                                .selectable_label(pick == Some(r), format!("ch {s}"))
                                .clicked()
                            {
                                self.routing.picks.insert(row.track_id, r);
                            }
                        }
                    });
                let list: Vec<String> = strips.iter().map(|s| format!("ch {s}")).collect();
                ui.label(RichText::new(format!("on {}", list.join(", "))).weak());
            }
            UsbStrip::Unknown => {
                ui.label(RichText::new(old).weak());
                ui.label(RichText::new("no answer: unchanged").color(WARN));
            }
            _ => {
                let new = row.new.flatten();
                let new_text = route_text(new, row.channel);
                if row.changes() {
                    ui.label(RichText::new(format!("{old} → {new_text}")).color(CHANGED));
                } else {
                    ui.label(RichText::new(old).weak());
                }
                if new == Some(ConsoleRoute::None) {
                    ui.label(RichText::new("not on a channel strip").weak());
                } else {
                    ui.label("");
                }
            }
        }
        ui.end_row();
    }
}
