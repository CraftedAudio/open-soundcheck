// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel names in the app (FR-28): Options → Console… (which
//! console, where, test the connection) and Tracks → Import names… (from a
//! CSV file, a pasted table or the console, with a preview).
//!
//! Reading a console runs on a background thread; the clients only send
//! read queries.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui::{self, Color32, RichText, Ui};
use osmt_console::{
    parse_channel_list, read_console, ConsoleChannel, ConsoleKind, ConsoleRead, ConsoleSettings,
    CsvProblem, ImportOptions, ImportPlan, Mapping, DEFAULT_TIMEOUT, MIDI_CHANNELS,
};

use super::{parse_color, OsmtApp};
use crate::controller::ConsoleLink;

const CHANGED: Color32 = Color32::from_rgb(240, 200, 60);
const WARN: Color32 = Color32::from_rgb(230, 160, 60);
const OK_GREEN: Color32 = Color32::from_rgb(90, 200, 110);

/// Where the names come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    /// A CSV file.
    #[default]
    File,
    /// A pasted table.
    Paste,
    /// The console set in Options → Console.
    Console,
}

/// What a console read is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Test,
    Import,
}

enum JobMsg {
    Progress(usize, usize),
    Done(Result<ConsoleRead, String>),
}

/// A console read on a background thread.
struct ReadJob {
    rx: Receiver<JobMsg>,
    cancel: Arc<AtomicBool>,
    purpose: Purpose,
    progress: (usize, usize),
}

/// Channel names ready for the preview.
#[derive(Debug, Clone, Default)]
struct Loaded {
    /// "console X32C", "Channels.csv", "pasted list"…
    source: String,
    channels: Vec<ConsoleChannel>,
    problems: Vec<CsvProblem>,
}

/// State of the console windows.
#[derive(Default)]
pub struct ConsoleWindows {
    /// Options → Console… is open.
    pub settings_open: bool,
    /// Tracks → Import names… is open.
    pub import_open: bool,
    /// Where the import takes names from.
    pub source: Source,
    /// The pasted table.
    pub paste: String,
    /// Import choices.
    pub options: ImportOptions,
    loaded: Option<Loaded>,
    job: Option<ReadJob>,
    /// Result of the last connection test.
    test_result: Option<Result<String, String>>,
    /// Error of the last console read or file load, for the import window.
    import_error: Option<String>,
    /// The address being typed; saved when the field loses focus, so the
    /// scene watch does not reconnect on every keystroke.
    address_edit: Option<String>,
}

impl ConsoleWindows {
    /// Loads names from a CSV text (a file or a paste) for the preview.
    pub fn load_csv(&mut self, source: impl Into<String>, text: &str) {
        let r = parse_channel_list(text);
        self.loaded = Some(Loaded {
            source: source.into(),
            channels: r.channels,
            problems: r.problems,
        });
        self.import_error = None;
    }

    /// Whether a console read is running.
    pub fn reading(&self) -> bool {
        self.job.is_some()
    }

    fn start_read(&mut self, ctx: &egui::Context, console: ConsoleSettings, purpose: Purpose) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("osmt-console-read".into())
            .spawn(move || {
                let r = read_console(&console, DEFAULT_TIMEOUT, &mut |d, t| {
                    let _ = tx.send(JobMsg::Progress(d, t));
                    ctx.request_repaint();
                    !stop.load(Ordering::Relaxed)
                });
                let _ = tx.send(JobMsg::Done(r.map_err(|e| e.to_string())));
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.job = Some(ReadJob {
                    rx,
                    cancel,
                    purpose,
                    progress: (0, 0),
                });
            }
            Err(e) => self.finish(purpose, Err(format!("cannot start the read: {e}"))),
        }
    }

    /// Takes messages from a running read.
    fn poll(&mut self) {
        let Some(job) = &mut self.job else {
            return;
        };
        loop {
            match job.rx.try_recv() {
                Ok(JobMsg::Progress(d, t)) => job.progress = (d, t),
                Ok(JobMsg::Done(r)) => {
                    let purpose = job.purpose;
                    self.job = None;
                    self.finish(purpose, r);
                    return;
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    let purpose = job.purpose;
                    self.job = None;
                    self.finish(purpose, Err("the read stopped".into()));
                    return;
                }
            }
        }
    }

    fn finish(&mut self, purpose: Purpose, r: Result<ConsoleRead, String>) {
        match purpose {
            Purpose::Test => {
                self.test_result = Some(r.map(|read| {
                    let named = read.channels.iter().filter(|c| !c.name.is_empty()).count();
                    format!(
                        "Connected{}: {} channels, {named} with a name.",
                        read.model.map(|m| format!(" to {m}")).unwrap_or_default(),
                        read.channels.len()
                    )
                }));
            }
            Purpose::Import => match r {
                Ok(read) => {
                    let source = match read.model {
                        Some(m) => format!("the console ({m})"),
                        None => "the console".to_owned(),
                    };
                    self.loaded = Some(Loaded {
                        source,
                        channels: read.channels,
                        problems: Vec::new(),
                    });
                    self.import_error = None;
                }
                Err(e) => self.import_error = Some(e),
            },
        }
    }

    fn cancel(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl OsmtApp {
    /// Draws the console windows and collects background reads.
    pub(super) fn console_windows(&mut self, ctx: &egui::Context) {
        self.console.poll();
        if self.console.settings_open {
            let mut open = true;
            egui::Window::new("Console")
                .open(&mut open)
                .default_width(420.0)
                .resizable(false)
                .show(ctx, |ui| self.console_settings_body(ui));
            self.console.settings_open = open;
        }
        if self.console.import_open {
            let mut open = true;
            egui::Window::new("Import track names")
                .open(&mut open)
                .default_size([760.0, 560.0])
                .show(ctx, |ui| self.import_body(ui));
            self.console.import_open = open;
        }
        if !self.console.settings_open && !self.console.import_open {
            self.console.cancel();
        }
    }

    fn console_settings_body(&mut self, ui: &mut Ui) {
        let before = self.ctl.console_settings();
        let mut s = before.clone();
        ui.label(
            "Channel names and colors can be read from the console over the network. \
             Only read queries are sent: nothing on the console changes.",
        );
        ui.add_space(4.0);
        egui::Grid::new("console-grid")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label("Console");
                egui::ComboBox::from_id_salt("console-kind")
                    .selected_text(s.kind.label())
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for k in ConsoleKind::ALL {
                            ui.selectable_value(&mut s.kind, k, k.label());
                        }
                    });
                ui.end_row();
                ui.label("Address");
                let edit = self
                    .console
                    .address_edit
                    .get_or_insert_with(|| s.address.clone());
                let r = ui
                    .add(
                        egui::TextEdit::singleline(edit)
                            .hint_text("192.168.1.50")
                            .desired_width(200.0),
                    )
                    .on_hover_text(format!(
                        "The console's IP address; port {} unless given as address:port.",
                        s.kind.default_port()
                    ));
                if r.lost_focus() || !r.has_focus() {
                    s.address = edit.trim().to_owned();
                    if !r.has_focus() {
                        self.console.address_edit = None;
                    }
                }
                ui.end_row();
                if s.kind.is_allen_heath() {
                    ui.label("MIDI channel");
                    let mut ch = s.midi_channel();
                    let r = ui
                        .add(egui::DragValue::new(&mut ch).range(MIDI_CHANNELS))
                        .on_hover_text(
                            "The console's base MIDI channel, set on the console under Utility / Control / MIDI.",
                        );
                    if r.changed() {
                        s.midi_channel = Some(ch);
                    }
                    ui.end_row();
                }
            });
        if before.kind != s.kind {
            // Each A&H console starts on its own default channel.
            s.midi_channel = None;
        }
        let status = match s.kind {
            // Confirmed by the maintainer on a TF5, 2026-12-05.
            ConsoleKind::Yamaha => "Yamaha: names and colors confirmed on a TF. QL, CL, DM3, DM7 and scene recalls are experimental until confirmed on a real console."
                .to_owned(),
            k => format!(
                "{}: experimental until confirmed on a real console.",
                k.label()
            ),
        };
        ui.label(RichText::new(status).color(WARN));
        if s.kind == ConsoleKind::Yamaha {
            ui.label(
                RichText::new("Yamaha: allow external control on the console (port 49280).").weak(),
            );
        }
        if s.kind.is_allen_heath() {
            let what = if s.kind == ConsoleKind::DLive {
                "dLive: use the MixRack's address (firmware 2.0 or later)."
            } else {
                "Avantis: firmware 1.10 or later."
            };
            ui.label(
                RichText::new(format!(
                    "{what} Port 51325 (unencrypted MIDI over TCP). Scene markers are named \"Scene N\": the console does not send scene names."
                ))
                .weak(),
            );
        }
        ui.separator();
        ui.checkbox(
            &mut s.markers_on_scene_recall,
            RichText::new("Markers on scene recall").strong(),
        )
        .on_hover_text(
            "While recording, each scene recalled on the console places a marker named after the scene.",
        );
        if s.markers_on_scene_recall {
            self.console_link_line(ui);
        }
        if s != before {
            self.console.test_result = None;
            self.ctl.set_console_settings(s.clone());
        }
        ui.separator();
        ui.horizontal(|ui| {
            let busy = self.console.reading();
            if ui
                .add_enabled(
                    !busy && !s.address.trim().is_empty(),
                    egui::Button::new("Test connection"),
                )
                .clicked()
            {
                self.console.test_result = None;
                let ctx = ui.ctx().clone();
                self.console.start_read(&ctx, s.clone(), Purpose::Test);
            }
            if ui.button("Import names…").clicked() {
                self.console.import_open = true;
                self.console.source = Source::Console;
            }
        });
        self.read_progress(ui, Purpose::Test);
        match &self.console.test_result {
            Some(Ok(t)) => {
                ui.label(RichText::new(t).color(OK_GREEN));
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(WARN));
            }
            None => {}
        }
    }

    /// The scene-recall connection's state, in words.
    fn console_link_line(&self, ui: &mut Ui) {
        let (text, color) = match self.ctl.console_link() {
            ConsoleLink::Off => ("Set the console's address to connect.".to_owned(), WARN),
            ConsoleLink::Connecting => ("Connecting…".to_owned(), WARN),
            ConsoleLink::Connected { model } => (
                format!(
                    "Connected{}: listening for scene recalls.",
                    model
                        .as_deref()
                        .map(|m| format!(" to {m}"))
                        .unwrap_or_default()
                ),
                OK_GREEN,
            ),
            ConsoleLink::Lost { reason } => (format!("Not reachable ({reason}); retrying."), WARN),
        };
        ui.label(RichText::new(text).color(color));
    }

    /// The console item in the status bar while markers on scene recall are
    /// on. A click opens Options → Console.
    pub(super) fn console_indicator(&mut self, ui: &mut Ui) {
        let (text, color, hover) = match self.ctl.console_link() {
            ConsoleLink::Off => return,
            ConsoleLink::Connecting => ("Console…", WARN, "Connecting to the console.".to_owned()),
            ConsoleLink::Connected { model } => (
                "Console",
                OK_GREEN,
                format!(
                    "Connected{}: scene recalls place markers while recording.",
                    model
                        .as_deref()
                        .map(|m| format!(" to {m}"))
                        .unwrap_or_default()
                ),
            ),
            ConsoleLink::Lost { reason } => (
                "Console: lost",
                Color32::from_rgb(255, 90, 90),
                format!("Not reachable ({reason}); retrying."),
            ),
        };
        if ui
            .add(egui::Button::new(RichText::new(text).color(color)).small())
            .on_hover_text(hover)
            .clicked()
        {
            self.console.settings_open = true;
        }
        ui.separator();
    }

    /// Progress and Cancel while a read for `purpose` runs.
    fn read_progress(&mut self, ui: &mut Ui, purpose: Purpose) {
        let Some(job) = &self.console.job else {
            return;
        };
        if job.purpose != purpose {
            return;
        }
        let (d, t) = job.progress;
        let mut cancel = false;
        ui.horizontal(|ui| {
            let f = if t == 0 { 0.0 } else { d as f32 / t as f32 };
            ui.add(
                egui::ProgressBar::new(f)
                    .desired_width(240.0)
                    .text(format!("{d}/{t} channels")),
            );
            cancel = ui.button("Cancel").clicked();
        });
        if cancel {
            self.console.cancel();
        }
    }

    fn import_body(&mut self, ui: &mut Ui) {
        let console = self.ctl.console_settings();
        ui.horizontal(|ui| {
            ui.label("From");
            ui.radio_value(&mut self.console.source, Source::File, "CSV file");
            ui.radio_value(&mut self.console.source, Source::Paste, "Pasted table");
            ui.radio_value(&mut self.console.source, Source::Console, "Console");
        });
        match self.console.source {
            Source::File => {
                ui.horizontal(|ui| {
                    if ui.button("Choose file…").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("Channel list", &["csv", "txt", "tsv"])
                            .pick_file()
                        {
                            self.load_csv_file(p);
                        }
                    }
                    ui.label(
                        RichText::new("channel,name[,color] per row; comma, semicolon or tab")
                            .weak(),
                    );
                });
            }
            Source::Paste => {
                ui.label("Paste rows of channel, name and optional color (from a spreadsheet or the console's channel list):");
                let r = ui.add(
                    egui::TextEdit::multiline(&mut self.console.paste)
                        .hint_text("1,Kick In,red\n2,Snare Top\n3\tHi-Hat")
                        .desired_rows(6)
                        .desired_width(f32::INFINITY),
                );
                if r.changed() {
                    let text = self.console.paste.clone();
                    self.console.load_csv("the pasted table", &text);
                }
            }
            Source::Console => {
                ui.horizontal(|ui| {
                    let ready = !console.address.trim().is_empty();
                    if ui
                        .add_enabled(
                            ready && !self.console.reading(),
                            egui::Button::new("Read from console"),
                        )
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.console
                            .start_read(&ctx, console.clone(), Purpose::Import);
                    }
                    if ready {
                        ui.label(format!("{} at {}", console.kind.label(), console.address));
                    } else {
                        ui.label(RichText::new("Set the console's address first.").color(WARN));
                    }
                    if ui.button("Console settings…").clicked() {
                        self.console.settings_open = true;
                    }
                });
                self.read_progress(ui, Purpose::Import);
            }
        }
        if let Some(e) = &self.console.import_error {
            ui.label(RichText::new(e).color(WARN));
        }
        ui.separator();
        let Some(loaded) = self.console.loaded.clone() else {
            ui.label(RichText::new("No names loaded yet.").weak());
            return;
        };
        self.import_options(ui, &loaded);
        let plan = ImportPlan::new(self.ctl.show(), &loaded.channels, self.console.options);
        ui.separator();
        for p in &loaded.problems {
            ui.label(RichText::new(format!("Line {}: {}", p.line, p.message)).color(WARN));
        }
        let changes = plan.change_count();
        ui.horizontal(|ui| {
            let recording = self.ctl.is_recording();
            if ui
                .add_enabled(
                    changes > 0 && !recording,
                    egui::Button::new(format!("Apply ({changes} tracks)")),
                )
                .clicked()
            {
                let r = self.ctl.import_names(&plan, &loaded.source);
                if r.is_ok() {
                    self.after_import();
                }
                self.report(r.map(|_| ()));
            }
            if ui.button("Cancel").clicked() {
                self.console.import_open = false;
            }
            if recording {
                ui.label("Names are locked while recording.");
            } else if changes == 0 {
                ui.label(RichText::new("Nothing to change.").weak());
            } else {
                ui.label(
                    RichText::new(format!(
                        "From {}. Nothing changes until you apply.",
                        loaded.source
                    ))
                    .weak(),
                );
            }
        });
        ui.separator();
        self.preview_table(ui, &plan);
    }

    fn import_options(&mut self, ui: &mut Ui, loaded: &Loaded) {
        let o = &mut self.console.options;
        ui.horizontal(|ui| {
            ui.label("Console channel goes to");
            ui.radio_value(&mut o.mapping, Mapping::ByChannel, "each track's console channel")
                .on_hover_text("Normally the track on that channel; set a different console channel in the Show editor's Console column. Channel numbers stay as they are.");
            ui.radio_value(&mut o.mapping, Mapping::TrackOrder, "tracks in order")
                .on_hover_text("Row 1 → track 1, row 2 → track 2…; each track also takes the row's channel number.");
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut o.names, "Names");
            ui.checkbox(&mut o.colors, "Colors");
            ui.add_enabled(
                o.names,
                egui::Checkbox::new(
                    &mut o.skip_empty_names,
                    "Keep names where the console has none",
                ),
            );
            let tracks = self.ctl.show().track_count();
            let raised = ImportOptions {
                raise_track_count: true,
                ..*o
            };
            let want = ImportPlan::new(self.ctl.show(), &loaded.channels, raised).new_track_count;
            if want > tracks {
                ui.checkbox(
                    &mut o.raise_track_count,
                    format!("Add tracks ({tracks} → {want})"),
                );
            }
        });
    }

    fn preview_table(&mut self, ui: &mut Ui, plan: &ImportPlan) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("import-preview")
                    .num_columns(5)
                    .striped(true)
                    .spacing([14.0, 4.0])
                    .show(ui, |ui| {
                        for h in ["Console", "Name on console", "Track", "Name", "Channel"] {
                            ui.label(RichText::new(h).strong());
                        }
                        ui.end_row();
                        for row in &plan.rows {
                            ui.horizontal(|ui| {
                                swatch(ui, row.console.color.as_deref());
                                ui.label(format!("ch {}", row.console.channel));
                            });
                            ui.label(if row.console.name.is_empty() {
                                RichText::new("(no name)").weak()
                            } else {
                                RichText::new(&row.console.name)
                            });
                            let Some(n) = row.track_number else {
                                ui.label(RichText::new("no track").weak());
                                ui.label("");
                                ui.label("");
                                ui.end_row();
                                continue;
                            };
                            ui.horizontal(|ui| {
                                swatch(ui, row.new_color.as_deref().or(row.old_color.as_deref()));
                                if row.new_track {
                                    ui.label(RichText::new(format!("{n} (new)")).color(CHANGED));
                                } else {
                                    ui.label(n.to_string());
                                }
                            });
                            match &row.new_name {
                                Some(new) => {
                                    ui.label(
                                        RichText::new(format!("{} → {new}", row.old_name))
                                            .color(CHANGED),
                                    );
                                }
                                None => {
                                    ui.label(RichText::new(&row.old_name).weak());
                                }
                            }
                            match (row.old_channel, row.new_channel) {
                                (Some(old), Some(new)) => {
                                    ui.label(
                                        RichText::new(format!("{old} → {new}")).color(CHANGED),
                                    );
                                }
                                (Some(old), None) => {
                                    ui.label(RichText::new(old.to_string()).weak());
                                }
                                _ => {
                                    ui.label("");
                                }
                            }
                            ui.end_row();
                        }
                    });
            });
    }

    fn load_csv_file(&mut self, path: PathBuf) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        match std::fs::read(&path) {
            Ok(bytes) => {
                // Spreadsheet exports are UTF-8 or Latin-1/Windows-1252.
                let text = match String::from_utf8(bytes) {
                    Ok(t) => t,
                    Err(e) => e.into_bytes().iter().map(|&b| b as char).collect(),
                };
                self.console.load_csv(name, &text);
            }
            Err(e) => {
                self.console.import_error = Some(format!("{}: {e}", path.display()));
            }
        }
    }

    fn after_import(&mut self) {
        self.track_count = self.ctl.show().track_count();
        self.name_edits.clear();
        self.console.import_open = false;
    }
}

/// A small color square, or space for one.
fn swatch(ui: &mut Ui, color: Option<&str>) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    if let Some(c) = color.and_then(parse_color) {
        ui.painter().rect_filled(rect, 2.0, c);
    }
}
