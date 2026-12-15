// SPDX-License-Identifier: GPL-3.0-or-later

//! The egui front end (Milestone 7).
//!
//! Layout, top to bottom: menu, device bar, transport, then either the
//! track lanes (FR-12) or the meter bridge (FR-11), with an optional takes
//! and markers panel on the right and a status line at the bottom. The
//! show editor and dialogs are windows.
//!
//! Hotkeys (when no text field has focus): Space play/pause, S splice,
//! M marker, Home start, PageUp/PageDown previous/next marker, L loop,
//! I/O selection in/out at the playhead, Esc clear the selection.
//!
//! Time selection (FR-24): drag on the ruler, drag its edges, double-click
//! between two markers. Export (FR-16) works on the selection or on every
//! marker section; Bounce mix (FR-42) in [`bounce_window`].
//!
//! Options → Remote control (FR-17) is in [`remote_window`], Options →
//! Backup (FR-32) in [`backup_window`], Options → MIDI (FR-36) in
//! [`midi_window`], Options → Stereo mix (FR-39) in [`stereo_window`]. Play-track
//! lanes and the Add audio file dialog (FR-31) are in [`play_lanes`].

pub mod automark_window;
pub mod backup_window;
mod bounce_window;
mod clock_window;
pub mod console_window;
mod grab_window;
pub mod midi_window;
mod mixer;
pub mod play_lanes;
pub mod preflight_window;
pub mod remote_window;
mod routing_window;
mod schedule_ui;
pub mod setlist_window;
pub mod stereo_window;
mod strip_editor;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Button, Color32, CornerRadius, FontId, Id, Key, Layout, Mesh,
    Popup, PopupCloseBehavior, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui,
    UiBuilder,
};
use osmt_core::{
    naming,
    setlist::{bpm_text, BPM_RANGE},
    MarkerTempo, SampleFormat, Track, TrackMode, MAX_PLAY_OFFSET_MS, MAX_TRACKS, MIN_TRACKS,
    PRESET_COLORS,
};
use osmt_engine::{DeviceInfo, HostInfo, MeterValue, MIN_DB};

use crate::controller::{Controller, Level, MeterSource, Mode};
use crate::record_safe::StopGuard;
use crate::selection::{Click, Selection};
use crate::timeline::{self, format_position, TimelineView};
use crate::waveforms::{wave_height, SAMPLES_PER_PEAK};
use crate::DISPLAY_NAME;

/// Lane height in points.
pub const LANE_H: f32 = 58.0;
/// Width of the lane headers.
pub const HEADER_W: f32 = 330.0;
const RULER_H: f32 = 24.0;
const METER_FLOOR_DB: f32 = -60.0;
const FRAME_INTERVAL: Duration = Duration::from_millis(30);
const BUFFER_SIZES: [u32; 8] = [32, 64, 128, 256, 512, 1024, 2048, 4096];
const RATES: [u32; 3] = [44_100, 48_000, 96_000];

/// Which main view is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// Track lanes with waveforms (FR-12).
    Lanes,
    /// Meter bridge for line checks (FR-11, use case 4).
    MeterBridge,
    /// Mixer for the stereo mix (FR-38, v0.6).
    Mixer,
}

/// Something to do once unsaved show changes are dealt with.
#[derive(Debug, Clone, PartialEq)]
enum Next {
    NewShow,
    OpenShow(PathBuf),
    OpenFolder(PathBuf),
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
enum Dialog {
    Unsaved(Next),
    QuitWhileRecording,
    ReduceTracks(usize),
    RemoveSelected,
    Recovery,
    ExportSelection,
    ExportSections,
    ExportDaw,
}

#[derive(Debug, Default)]
struct DeviceCache {
    hosts: Vec<HostInfo>,
    host: String,
    devices: Vec<DeviceInfo>,
    loaded: bool,
}

/// The app.
pub struct OsmtApp {
    /// State and engine link.
    pub ctl: Controller,
    /// Selected lanes.
    pub selection: Selection,
    /// Visible part of the timeline.
    pub view: TimelineView,
    /// Lanes or meter bridge.
    pub main_view: View,
    /// Whether the About window is open.
    pub about: bool,
    /// Follow the playhead while recording or playing.
    pub follow: bool,
    stop_guard: StopGuard,
    /// Whether the show editor window is open.
    pub show_editor: bool,
    side_panel: bool,
    paste: Option<String>,
    name_edits: HashMap<u32, String>,
    take_edits: HashMap<u32, String>,
    marker_edits: HashMap<u32, String>,
    /// Marker tempo being edited in its popup: (marker, BPM, time signature).
    tempo_edit: Option<(u32, f64, [u8; 2])>,
    custom_color: [u8; 3],
    devices: DeviceCache,
    dialog: Option<Dialog>,
    track_count: usize,
    title: String,
    allow_close: bool,
    lanes_width: f32,
    /// Snap selection edges to markers (FR-24).
    pub snap: bool,
    /// While dragging on the ruler: the fixed end of the selection.
    ruler_anchor: Option<u64>,
    export_name: String,
    /// Options → Remote control.
    pub remote: remote_window::RemoteWindow,
    /// Hack added as a fallback font (arrows such as → and ←).
    fonts_set: bool,
    remote_wake_set: bool,
    /// The controller is ticked by `App::logic`, which runs also while
    /// the window is minimized or hidden (FR-46: the schedule).
    logic_ticks: bool,
    /// Skip today's schedule is being confirmed.
    skip_confirm: bool,
    /// Options → Backup (FR-32).
    pub backup: backup_window::BackupWindow,
    /// The Preflight window (FR-45).
    pub preflight_win: preflight_window::PreflightWindow,
    /// Options → MIDI (FR-36).
    pub midi: midi_window::MidiWindow,
    /// Whether the Auto-markers window is open (FR-27).
    pub auto_markers_open: bool,
    /// Options → Console and Tracks → Import names (FR-28).
    pub console: console_window::ConsoleWindows,
    /// View → Setlist (FR-29).
    pub setlist: setlist_window::SetlistWindow,
    /// Play-track lanes (FR-31).
    pub play_lanes: play_lanes::PlayLanes,
    /// Options → Stereo mix (FR-39).
    pub stereo: stereo_window::StereoWindow,
    /// The Grab mix window (FR-41).
    grab: grab_window::GrabWindow,
    routing: routing_window::RoutingWindow,
    /// Bounce mix (FR-42).
    bounce: bounce_window::BounceWindow,
    /// The Big clock window (FR-47).
    clock: clock_window::ClockWindow,
    /// The channel strip editor (FR-48).
    strip_editor: strip_editor::StripEditor,
}

impl OsmtApp {
    /// Wraps a controller.
    pub fn new(ctl: Controller) -> Self {
        let dialog = (!ctl.pending_recovery().is_empty()).then_some(Dialog::Recovery);
        let track_count = ctl.show().track_count();
        OsmtApp {
            ctl,
            selection: Selection::default(),
            view: TimelineView::default(),
            main_view: View::Lanes,
            about: false,
            follow: true,
            stop_guard: StopGuard::default(),
            show_editor: false,
            side_panel: true,
            paste: None,
            name_edits: HashMap::new(),
            take_edits: HashMap::new(),
            marker_edits: HashMap::new(),
            tempo_edit: None,
            custom_color: [0x3E, 0x63, 0xDD],
            devices: DeviceCache::default(),
            dialog,
            track_count,
            title: String::new(),
            allow_close: false,
            lanes_width: 800.0,
            snap: true,
            ruler_anchor: None,
            export_name: String::new(),
            remote: remote_window::RemoteWindow::default(),
            remote_wake_set: false,
            logic_ticks: false,
            skip_confirm: false,
            fonts_set: false,
            backup: backup_window::BackupWindow::default(),
            preflight_win: preflight_window::PreflightWindow::default(),
            midi: midi_window::MidiWindow::default(),
            auto_markers_open: false,
            console: console_window::ConsoleWindows::default(),
            setlist: setlist_window::SetlistWindow::default(),
            play_lanes: play_lanes::PlayLanes::default(),
            stereo: stereo_window::StereoWindow::default(),
            grab: grab_window::GrabWindow::default(),
            routing: routing_window::RoutingWindow::default(),
            bounce: bounce_window::BounceWindow::default(),
            clock: clock_window::ClockWindow::default(),
            strip_editor: strip_editor::StripEditor::default(),
        }
    }

    /// Draws one frame (also used by headless tests).
    pub fn draw(&mut self, ui: &mut Ui) {
        let now = Instant::now();
        if !self.logic_ticks {
            // Headless tests draw without `logic`.
            self.ctl.tick(now);
        }
        let ctx = ui.ctx().clone();
        if !self.remote_wake_set {
            // A remote command redraws the window at once.
            let c = ctx.clone();
            self.ctl.set_remote_wake(move || c.request_repaint());
            self.remote_wake_set = true;
        }
        if !self.fonts_set {
            fallback_fonts(&ctx);
            self.fonts_set = true;
        }
        self.handle_close(&ctx);
        self.hotkeys(&ctx);

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::top("device").show(ui, |ui| self.device_bar(ui));
        egui::Panel::top("transport").show(ui, |ui| {
            self.transport(ui, now);
            self.setlist_bar(ui);
        });
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.side_panel {
            egui::Panel::right("takes")
                .resizable(true)
                .default_size(300.0)
                .show(ui, |ui| self.takes_panel(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| match self.main_view {
            View::Lanes => self.lanes(ui),
            View::MeterBridge => self.meter_bridge(ui),
            View::Mixer => self.mixer(ui),
        });

        self.show_editor_window(&ctx);
        self.paste_window(&ctx);
        self.remote_window(&ctx, now);
        self.backup_window(&ctx);
        self.preflight_window(&ctx);
        self.midi_window(&ctx);
        self.stereo_window(&ctx);
        self.auto_markers_window(&ctx);
        self.console_windows(&ctx);
        self.grab_window(&ctx);
        self.strip_editor_window(&ctx);
        self.routing_window(&ctx);
        self.bounce_windows(&ctx);
        self.setlist_window(&ctx);
        self.big_clock_window(&ctx, now);
        self.add_media_window(&ctx);
        crate::brand::about_window(&ctx, &mut self.about);
        self.dialogs(&ctx, now);
        self.update_title(&ctx);
        ctx.request_repaint_after(FRAME_INTERVAL);
    }

    fn report(&mut self, r: Result<(), crate::controller::AppError>) {
        if let Err(e) = r {
            self.ctl.error(e.to_string());
        }
    }

    // ------------------------------------------------------------- general

    fn update_title(&mut self, ctx: &egui::Context) {
        let show = self.ctl.show();
        let mut t = format!(
            "{} - {}{}",
            show.name,
            DISPLAY_NAME,
            if self.ctl.show_dirty() { " *" } else { "" }
        );
        if self.ctl.is_recording() {
            t = format!("● REC  {t}");
        }
        if t != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(t.clone()));
            self.title = t;
        }
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || self.allow_close {
            if self.allow_close {
                self.ctl.shutdown();
            }
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        if self.ctl.is_recording() {
            self.dialog = Some(Dialog::QuitWhileRecording);
        } else if self.ctl.show_dirty() {
            self.dialog = Some(Dialog::Unsaved(Next::Quit));
        } else {
            self.quit(ctx);
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.ctl.shutdown();
        self.allow_close = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn hotkeys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.dialog.is_some() {
            return;
        }
        self.play_hotkeys(ctx);
        let pressed = |k: Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        if pressed(Key::Space) && !self.ctl.is_recording() {
            let r = self.ctl.toggle_play();
            self.report(r);
        }
        if pressed(Key::S) && self.ctl.is_recording() {
            let r = self.ctl.splice();
            self.report(r);
        }
        // Shift+M first: consume_key(NONE, M) would also match Shift+M.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, Key::M)) {
            let on = self.ctl.auto_markers_on();
            self.ctl.set_auto_markers_on(!on);
        }
        if pressed(Key::M) {
            let r = self.ctl.add_marker();
            self.report(r);
        }
        if pressed(Key::Home) {
            self.ctl.return_to_start();
        }
        if pressed(Key::PageUp) {
            self.ctl.prev_marker();
        }
        if pressed(Key::PageDown) {
            self.ctl.next_marker();
        }
        if pressed(Key::L) {
            self.ctl.toggle_loop();
        }
        if pressed(Key::I) {
            self.ctl.set_selection_in();
        }
        if pressed(Key::O) {
            self.ctl.set_selection_out();
        }
        if pressed(Key::Escape) {
            self.ctl.set_time_selection(None);
        }
        if pressed(Key::G) {
            self.press_go();
        }
        if pressed(Key::T) {
            self.ctl.tap();
        }
        if pressed(Key::C) {
            self.toggle_click();
        }
    }

    /// Opens the strip editor on a track (FR-48).
    pub fn open_strip_editor(&mut self, track_id: u32) {
        self.strip_editor.open(track_id);
    }

    /// Closes the strip editor.
    pub fn close_strip_editor(&mut self) {
        self.strip_editor = strip_editor::StripEditor::default();
    }

    /// The track the strip editor is open on.
    pub fn strip_editor_track(&self) -> Option<u32> {
        self.strip_editor.track()
    }

    /// Opens the export dialog for the time selection (FR-16).
    pub fn open_export_selection(&mut self) {
        if self.ctl.time_selection().is_some() {
            self.export_name = self.ctl.default_export_name();
            self.dialog = Some(Dialog::ExportSelection);
        }
    }

    /// Opens the dialog that exports every marker section (FR-16).
    pub fn open_export_sections(&mut self) {
        if !self.ctl.export_sections().is_empty() {
            self.dialog = Some(Dialog::ExportSections);
        }
    }

    /// Width of the waveform area in the last frame, in points.
    pub fn lanes_width(&self) -> f32 {
        self.lanes_width
    }

    fn can_export(&self) -> bool {
        !self.ctl.is_recording() && self.ctl.export_progress().is_none()
    }

    /// Closes the open dialog (export, recovery, …) without acting on it.
    pub fn close_dialog(&mut self) {
        self.dialog = None;
    }

    /// Opens the Export for DAW dialog (FR-37).
    pub fn open_export_daw(&mut self) {
        if self.ctl.can_export_daw() {
            self.dialog = Some(Dialog::ExportDaw);
        }
    }

    /// "Also write a DAW project" for selection and section exports (FR-37).
    fn daw_with_stems(&mut self, ui: &mut egui::Ui) {
        let mut d = self.ctl.daw_settings();
        ui.horizontal(|ui| {
            ui.checkbox(&mut d.with_stems, "Also write a DAW project:");
            ui.add_enabled_ui(d.with_stems, |ui| {
                egui::ComboBox::from_id_salt("daw-format-stems")
                    .selected_text(d.format.label())
                    .show_ui(ui, |ui| {
                        for f in osmt_core::DawFormat::ALL {
                            ui.selectable_value(&mut d.format, f, f.label());
                        }
                    });
                include_mix(ui, &mut d.include_mix);
            });
        });
        self.ctl.set_daw_settings(d);
    }

    /// Make report and Open report (FR-44).
    fn report_buttons(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.ctl.can_make_report(), Button::new("Make report"))
                .on_hover_text("Write a show report into Reports/: levels, clipping and signal per track, timing, takes and markers")
                .clicked()
            {
                let r = self.ctl.make_report();
                self.report(r);
            }
            if ui
                .add_enabled(self.ctl.folder().is_some(), Button::new("Open report"))
                .on_hover_text("Open the newest show report in the browser")
                .clicked()
            {
                match self.ctl.latest_report() {
                    Some(p) => {
                        if let Err(e) = crate::manual::open_with_default_app(&p) {
                            self.ctl.error(format!("Could not open {}: {e}", p.display()));
                        }
                    }
                    None => self.ctl.info("No show report yet: Make report writes one."),
                }
            }
        });
    }

    /// Preflight in the Takes panel (FR-45): runs it and opens its window.
    fn preflight_takes_button(&mut self, ui: &mut Ui) {
        let can = !self.ctl.is_recording() && self.ctl.preflight_progress().is_none();
        if ui
            .add_enabled(can, Button::new("Preflight"))
            .on_hover_text("Check the device, tracks, signal, drives, memory, power and console before the show; writes a report into Reports/")
            .on_disabled_hover_text("Not while recording or while Preflight runs.")
            .clicked()
        {
            self.run_preflight();
        }
    }

    /// Report progress and Cancel in the status line.
    fn report_status(&mut self, ui: &mut Ui) {
        let Some(done) = self.ctl.report_progress() else {
            return;
        };
        ui.add(
            egui::ProgressBar::new(done as f32)
                .desired_width(140.0)
                .text(format!("Report {:.0} %", done * 100.0)),
        );
        if ui.small_button("Cancel report").clicked() {
            self.ctl.cancel_report();
        }
        ui.separator();
    }

    // ---------------------------------------------------------------- menu

    fn menu_bar(&mut self, ui: &mut Ui) {
        let recording = self.ctl.is_recording();
        ui.horizontal(|ui| {
            ui.menu_button("File", |ui| {
                ui.add_enabled_ui(!recording, |ui| {
                    if ui.button("New show").clicked() {
                        self.then(Next::NewShow);
                    }
                    if ui.button("Open show…").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("Show config", &[osmt_core::SHOW_CONFIG_EXTENSION])
                            .pick_file()
                        {
                            self.then(Next::OpenShow(p));
                        }
                    }
                    ui.menu_button("Recent shows", |ui| {
                        for p in self.ctl.settings().recent_shows.clone() {
                            if ui.button(p.display().to_string()).clicked() {
                                self.then(Next::OpenShow(p));
                            }
                        }
                    });
                });
                if ui.button("Save show").clicked() {
                    self.save_show(false);
                }
                if ui.button("Save show as…").clicked() {
                    self.save_show(true);
                }
                ui.separator();
                ui.add_enabled_ui(!recording, |ui| {
                    if ui.button("New recording folder…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().pick_folder() {
                            let r = self.ctl.new_folder(&p);
                            self.report(r);
                        }
                    }
                    if ui.button("Open recording folder…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().pick_folder() {
                            self.then(Next::OpenFolder(p));
                        }
                    }
                    ui.menu_button("Recent recording folders", |ui| {
                        for p in self.ctl.settings().recent_folders.clone() {
                            if ui.button(p.display().to_string()).clicked() {
                                self.then(Next::OpenFolder(p));
                            }
                        }
                    });
                });
                ui.separator();
                let can = self.can_export();
                if ui
                    .add_enabled(
                        can && self.ctl.time_selection().is_some(),
                        Button::new("Export selection…"),
                    )
                    .clicked()
                {
                    self.open_export_selection();
                }
                if ui
                    .add_enabled(
                        can && !self.ctl.export_sections().is_empty(),
                        Button::new("Export all sections…"),
                    )
                    .clicked()
                {
                    self.open_export_sections();
                }
                if ui
                    .add_enabled(
                        can && self.ctl.can_export_daw(),
                        Button::new("Export for DAW…"),
                    )
                    .on_hover_text("A Reaper or DAWproject session with every take in place")
                    .clicked()
                {
                    self.open_export_daw();
                }
                if ui
                    .add_enabled(self.ctl.can_bounce(), Button::new("Bounce mix…"))
                    .on_hover_text("Render the stereo mix to MP3, FLAC or WAV")
                    .clicked()
                {
                    self.open_bounce_selection();
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("View", |ui| {
                ui.radio_value(&mut self.main_view, View::Lanes, "Track lanes");
                ui.radio_value(&mut self.main_view, View::MeterBridge, "Meter bridge");
                ui.radio_value(&mut self.main_view, View::Mixer, "Mixer");
                ui.separator();
                ui.checkbox(&mut self.show_editor, "Show editor");
                ui.checkbox(&mut self.side_panel, "Takes and markers");
                ui.checkbox(&mut self.setlist.open, "Setlist");
                ui.checkbox(&mut self.follow, "Follow playhead");
                ui.separator();
                self.big_clock_menu(ui);
            });
            ui.menu_button("Tracks", |ui| self.tracks_menu(ui));
            ui.menu_button("Options", |ui| self.options_menu(ui));
            ui.menu_button("Help", |ui| {
                if ui
                    .button("User manual (PDF)")
                    .on_hover_text("Opens the manual in your PDF viewer")
                    .clicked()
                {
                    match crate::manual::open() {
                        Ok(p) => self.ctl.info(format!("Opened {}", p.display())),
                        Err(e) => self.ctl.error(e),
                    }
                }
                ui.separator();
                if ui.button(format!("About {DISPLAY_NAME}")).clicked() {
                    self.about = true;
                }
            });
            ui.separator();
            ui.selectable_value(&mut self.main_view, View::Lanes, "Lanes");
            ui.selectable_value(&mut self.main_view, View::MeterBridge, "Meter bridge");
            ui.selectable_value(&mut self.main_view, View::Mixer, "Mixer");
            ui.toggle_value(&mut self.show_editor, "Show editor");
            if crate::brand::menu_mark(ui) {
                self.about = true;
            }
        });
    }

    fn tracks_menu(&mut self, ui: &mut Ui) {
        let recording = self.ctl.is_recording();
        if ui
            .add_enabled(!recording, Button::new("Import names…"))
            .on_hover_text(
                "Names and colors from a CSV file, a pasted table or the console (FR-28)",
            )
            .clicked()
        {
            self.console.import_open = true;
            ui.close();
        }
        if ui
            .add_enabled(!recording, Button::new("Paste names…"))
            .on_hover_text("One name per line, in track order (FR-04)")
            .clicked()
        {
            self.paste = Some(String::new());
            ui.close();
        }
        ui.separator();
        if ui.button("Show editor").clicked() {
            self.show_editor = true;
            ui.close();
        }
    }

    fn options_menu(&mut self, ui: &mut Ui) {
        ui.label("Auto-splice (FR-23), applied when not recording:");
        let mut minutes = self.ctl.settings().auto_splice_minutes;
        let mut gb = self.ctl.settings().auto_splice_gb;
        let mut changed = false;
        ui.horizontal(|ui| {
            let mut on = minutes.is_some();
            changed |= ui.checkbox(&mut on, "Every").changed();
            let mut v = minutes.unwrap_or(30.0);
            changed |= ui
                .add_enabled(on, number_field(&mut v).range(1.0..=600.0))
                .changed();
            ui.label("minutes");
            minutes = on.then_some(v);
        });
        ui.horizontal(|ui| {
            let mut on = gb.is_some();
            changed |= ui.checkbox(&mut on, "When files reach").changed();
            let mut v = gb.unwrap_or(2.0);
            changed |= ui
                .add_enabled(on, number_field(&mut v).range(0.1..=1000.0))
                .changed();
            ui.label("GB");
            gb = on.then_some(v);
        });
        if changed && !self.ctl.is_recording() {
            self.ctl.edit_settings(|s| {
                s.auto_splice_minutes = minutes;
                s.auto_splice_gb = gb;
            });
            let r = self.ctl.reopen_input();
            self.report(r);
        }
        ui.separator();
        if ui
            .button("Recordings folder for schedules…")
            .on_hover_text("Where scheduled recordings make their dated folders (FR-46)")
            .clicked()
        {
            ui.close();
            self.choose_recordings_folder();
        }
        if ui
            .button("Auto-markers…")
            .on_hover_text("Mark song starts and ends by level (FR-27)")
            .clicked()
        {
            self.auto_markers_open = true;
            ui.close();
        }
        if ui
            .button("Console…")
            .on_hover_text("Read channel names from an X32/M32, Wing or Yamaha console (FR-28)")
            .clicked()
        {
            self.console.settings_open = true;
            ui.close();
        }
        if ui
            .button("Remote control…")
            .on_hover_text("Phone and OSC remote (FR-17)")
            .clicked()
        {
            self.remote.open = true;
            ui.close();
        }
        if ui
            .button("Backup…")
            .on_hover_text("A second copy of every recording on another drive (FR-32)")
            .clicked()
        {
            self.backup.open = true;
            ui.close();
        }
        if ui
            .button("MIDI…")
            .on_hover_text("Markers, song starts or Go from MIDI program changes (FR-36)")
            .clicked()
        {
            self.midi.open = true;
            ui.close();
        }
        if ui
            .button("Stereo mix…")
            .on_hover_text(
                "Where the mixer's stereo mix plays: headphones or a second output (FR-39)",
            )
            .clicked()
        {
            self.stereo.open = true;
            ui.close();
        }
    }

    fn then(&mut self, next: Next) {
        let needs_save = self.ctl.show_dirty()
            && matches!(
                next,
                Next::NewShow | Next::OpenShow(_) | Next::OpenFolder(_)
            );
        if needs_save {
            self.dialog = Some(Dialog::Unsaved(next));
        } else {
            self.run(next);
        }
    }

    fn run(&mut self, next: Next) {
        let r = match next {
            Next::NewShow => self.ctl.new_show(8),
            Next::OpenShow(p) => self.ctl.open_show(&p),
            Next::OpenFolder(p) => self.ctl.open_folder(&p),
            Next::Quit => return,
        };
        self.after_show_change();
        self.report(r);
    }

    fn after_show_change(&mut self) {
        self.track_count = self.ctl.show().track_count();
        self.name_edits.clear();
        self.take_edits.clear();
        self.marker_edits.clear();
        let lanes = self.ctl.show().lane_ids();
        self.selection.retain(&lanes);
        let len = self.ctl.timeline_length();
        if len > 0 {
            self.view.fit(len, self.lanes_width);
        }
    }

    fn save_show(&mut self, ask: bool) -> bool {
        let path = if ask || self.ctl.show_path().is_none() {
            rfd::FileDialog::new()
                .add_filter("Show config", &[osmt_core::SHOW_CONFIG_EXTENSION])
                .set_file_name(format!(
                    "{}.{}",
                    naming::sanitize(&self.ctl.show().name),
                    osmt_core::SHOW_CONFIG_EXTENSION
                ))
                .save_file()
        } else {
            None
        };
        if (ask || self.ctl.show_path().is_none()) && path.is_none() {
            return false;
        }
        let r = self.ctl.save_show(path.as_deref());
        let ok = r.is_ok();
        self.report(r);
        ok
    }

    // -------------------------------------------------------------- device

    fn device_bar(&mut self, ui: &mut Ui) {
        let recording = self.ctl.is_recording();
        if !self.devices.loaded {
            self.refresh_devices(None);
        }
        ui.add_enabled_ui(!recording, |ui| {
            ui.horizontal(|ui| {
                ui.label("Host");
                let mut host = self.devices.host.clone();
                egui::ComboBox::from_id_salt("host")
                    .selected_text(host.clone())
                    .show_ui(ui, |ui| {
                        for h in &self.devices.hosts {
                            let label = if h.is_default {
                                format!("{} (default)", h.name)
                            } else {
                                h.name.clone()
                            };
                            ui.selectable_value(&mut host, h.name.clone(), label);
                        }
                    });
                if host != self.devices.host {
                    self.refresh_devices(Some(host));
                }

                ui.label("Device");
                let current = self.ctl.device_info().map(|d| d.name.clone());
                let mut pick: Option<String> = None;
                egui::ComboBox::from_id_salt("device")
                    .width(260.0)
                    .selected_text(current.clone().unwrap_or_else(|| "(none)".into()))
                    .show_ui(ui, |ui| {
                        for d in &self.devices.devices {
                            let label = format!(
                                "{}  ({} in / {} out)",
                                d.name, d.input_channels, d.output_channels
                            );
                            if ui
                                .selectable_label(current.as_deref() == Some(&d.name), label)
                                .clicked()
                            {
                                pick = Some(d.name.clone());
                            }
                        }
                    });
                if let Some(name) = pick {
                    let host = self.devices.host.clone();
                    let r = self.ctl.select_device(Some(&host), Some(&name));
                    self.report(r);
                }
                if ui
                    .button("Rescan")
                    .on_hover_text("Rescan devices")
                    .clicked()
                {
                    let host = self.devices.host.clone();
                    self.refresh_devices(Some(host));
                }
                if self.ctl.is_asio()
                    && ui
                        .button("Control panel")
                        .on_hover_text(
                            "Open the ASIO driver's settings. If a change there resets \
                             the driver, the device is reopened automatically.",
                        )
                        .clicked()
                {
                    let r = self.ctl.open_control_panel();
                    self.report(r);
                }

                ui.label("Rate");
                let mut rate = self.ctl.show().sample_rate;
                let fixed = self.ctl.folder_rate();
                egui::ComboBox::from_id_salt("rate")
                    .selected_text(format!("{rate} Hz"))
                    .show_ui(ui, |ui| {
                        for r in RATES {
                            let why_not = if fixed.is_some_and(|f| f != r) {
                                Some("The open recording folder's takes use another rate")
                            } else if !self.ctl.device_supports_rate(r) {
                                Some("Not supported by this device")
                            } else {
                                None
                            };
                            let resp = ui.add_enabled_ui(why_not.is_none(), |ui| {
                                ui.selectable_value(&mut rate, r, format!("{r} Hz"))
                            });
                            if let Some(why) = why_not {
                                resp.response.on_disabled_hover_text(why);
                            }
                        }
                    });
                if rate != self.ctl.show().sample_rate {
                    self.ctl.edit_show(|s| s.sample_rate = rate);
                    self.ctl.edit_settings(|s| s.sample_rate = Some(rate));
                }

                ui.label("Buffer");
                let mut buf = self.ctl.settings().buffer_frames;
                egui::ComboBox::from_id_salt("buffer")
                    .selected_text(buf.map_or("Driver".into(), |b| b.to_string()))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut buf, None, "Driver");
                        for b in BUFFER_SIZES {
                            ui.selectable_value(&mut buf, Some(b), b.to_string());
                        }
                    });
                if buf != self.ctl.settings().buffer_frames {
                    let r = self.ctl.set_buffer_frames(buf);
                    self.report(r);
                }

                ui.separator();
                match (self.ctl.device_info(), self.ctl.input_channels()) {
                    (Some(d), Some(inputs)) => {
                        let rate = self.ctl.input_sample_rate().unwrap_or_default();
                        let show = self.ctl.show();
                        let avail = show.available_count(inputs);
                        let text = format!(
                            "{} in / {} out at {rate} Hz. {avail} of {} tracks available",
                            inputs,
                            d.output_channels,
                            show.track_count()
                        );
                        if avail < show.track_count() {
                            ui.colored_label(Color32::from_rgb(230, 160, 40), text);
                        } else {
                            ui.label(text);
                        }
                    }
                    _ => {
                        ui.colored_label(Color32::from_rgb(230, 160, 40), "No input open");
                    }
                }
            });
        });
    }

    fn refresh_devices(&mut self, host: Option<String>) {
        self.devices.hosts = osmt_engine::list_hosts();
        let host = host
            .or_else(|| self.ctl.device_info().map(|d| d.host.clone()))
            .unwrap_or_else(osmt_engine::default_host_name);
        self.devices.devices = match osmt_engine::list_devices(&host) {
            Ok(d) => d,
            Err(e) => {
                self.ctl.warn(format!("Listing {host} devices: {e}"));
                Vec::new()
            }
        };
        self.devices.host = host;
        self.devices.loaded = true;
    }

    // ----------------------------------------------------------- transport

    /// Pre-roll on/off next to Record (FR-35); right-click for its length
    /// and the memory it uses.
    fn pre_roll_toggle(&mut self, ui: &mut Ui, recording: bool) {
        let setting = self.ctl.show().pre_roll_s;
        let info = self.ctl.pre_roll();
        let waiting = self.ctl.pre_roll_waiting();
        let label = match (setting, info) {
            (Some(_), Some(i)) if waiting => {
                format!("Pre-roll {} · no signal", seconds_text(i.seconds))
            }
            (Some(_), Some(i)) => format!("Pre-roll {}", seconds_text(i.seconds)),
            (Some(s), None) => format!("Pre-roll {}", seconds_text(s)),
            (None, _) => "Pre-roll off".to_owned(),
        };
        let mut hover = String::from(
            "Pre-roll (FR-35): Record keeps the audio from before the press, e.g. when it is pressed after the downbeat.",
        );
        match (setting, info) {
            (Some(_), Some(i)) => {
                hover.push_str(&format!(
                    "
Uses {:.0} MB of memory{}.",
                    i.bytes as f64 / 1e6,
                    if i.shortened {
                        ", shortened to stay under 1 GiB"
                    } else {
                        ""
                    }
                ));
                if waiting {
                    hover.push_str(
                        "
Waiting for a signal: no input has any yet (cable not plugged in, or the wrong device?). Nothing is kept and no memory is used until one does.",
                    );
                }
            }
            (Some(_), None) => hover.push_str(
                "
No available record track: nothing is kept.",
            ),
            (None, _) => {}
        }
        hover.push_str(
            "
Click to switch on or off; right-click for the length.",
        );
        let r = ui
            .add_enabled(
                !recording,
                egui::Button::selectable(setting.is_some(), label),
            )
            .on_hover_text(hover)
            .on_disabled_hover_text("Pre-roll is set before recording.");
        if r.clicked() {
            let next = match setting {
                Some(_) => None,
                None => Some(osmt_core::DEFAULT_PRE_ROLL_S),
            };
            self.ctl.set_pre_roll(next);
        }
        r.context_menu(|ui| {
            let mut on = setting.is_some();
            let mut secs = setting.unwrap_or(osmt_core::DEFAULT_PRE_ROLL_S);
            let mut changed = ui.checkbox(&mut on, "Pre-roll").changed();
            ui.horizontal(|ui| {
                changed |= ui
                    .add_enabled(
                        on,
                        number_field(&mut secs)
                            .range(osmt_core::MIN_PRE_ROLL_S..=osmt_core::MAX_PRE_ROLL_S)
                            .speed(0.2)
                            .fixed_decimals(1)
                            .suffix(" s"),
                    )
                    .changed();
            });
            if let Some(i) = info {
                ui.label(format!("Memory: {:.0} MB", i.bytes as f64 / 1e6));
            }
            if changed {
                self.ctl.set_pre_roll(on.then_some(secs));
            }
        });
    }

    fn transport(&mut self, ui: &mut Ui, now: Instant) {
        let mode = self.ctl.mode();
        let recording = mode == Mode::Recording;
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding = vec2(10.0, 6.0);
            let rec_fill = if recording {
                Color32::from_rgb(200, 30, 30)
            } else {
                Color32::from_rgb(90, 20, 20)
            };
            let rec = ui.add_enabled(
                !recording,
                Button::new(RichText::new("⏺ Record").strong()).fill(rec_fill),
            );
            if rec.clicked() {
                let r = self.ctl.record().map(|_| ());
                self.report(r);
                self.stop_guard.reset();
            }
            self.pre_roll_toggle(ui, recording);

            if recording {
                // Record-safe stop (FR-06).
                let stop = ui
                    .add(Button::new("⏹ Stop").sense(Sense::click_and_drag()))
                    .on_hover_text("Hold for 1 second or double-click to stop recording");
                let p = self.stop_guard.progress(now);
                if p > 0.0 {
                    let mut r = stop.rect;
                    r.set_width(r.width() * p);
                    ui.painter().rect_filled(
                        r,
                        CornerRadius::same(3),
                        Color32::from_rgba_unmultiplied(255, 80, 80, 90),
                    );
                }
                if self.stop_guard.update(
                    stop.is_pointer_button_down_on(),
                    stop.double_clicked(),
                    now,
                ) {
                    let r = self.ctl.stop_recording();
                    self.report(r);
                    self.stop_guard.reset();
                }
                if ui
                    .add(Button::new("✂ Splice"))
                    .on_hover_text("New take on every track, gapless (S)")
                    .clicked()
                {
                    let r = self.ctl.splice();
                    self.report(r);
                }
            } else if ui
                .add_enabled(mode == Mode::Playing, Button::new("⏹ Stop"))
                .clicked()
            {
                self.ctl.pause();
            }
            if ui
                .button("⚑ Marker")
                .on_hover_text("Add a marker at the playhead (M)")
                .clicked()
            {
                let r = self.ctl.add_marker();
                self.report(r);
            }
            self.auto_markers_toggle(ui);

            ui.separator();
            ui.add_enabled_ui(!recording, |ui| {
                if ui
                    .button("⏮")
                    .on_hover_text("Return to start (Home)")
                    .clicked()
                {
                    self.ctl.return_to_start();
                }
                if ui
                    .button("⏪")
                    .on_hover_text("Previous marker (PageUp)")
                    .clicked()
                {
                    self.ctl.prev_marker();
                }
                let play_label = if mode == Mode::Playing {
                    "⏸ Pause"
                } else {
                    "⏵ Play"
                };
                if ui
                    .add(Button::new(RichText::new(play_label).strong()))
                    .on_hover_text("Play / pause (Space)")
                    .clicked()
                {
                    let r = self.ctl.toggle_play();
                    self.report(r);
                }
                if ui
                    .button("⏩")
                    .on_hover_text("Next marker (PageDown)")
                    .clicked()
                {
                    self.ctl.next_marker();
                }
                let looping = self.ctl.loop_range().is_some();
                if ui
                    .selectable_label(looping, "🔁 Loop")
                    .on_hover_text(
                        "Loop the selection, or the section between the markers around the playhead (L)",
                    )
                    .clicked()
                {
                    self.ctl.toggle_loop();
                }
            });
            self.stereo_switch(ui);

            ui.separator();
            let rate = self.ctl.timeline_rate();
            let pos = self.ctl.position();
            let time = format_position(pos, rate);
            let color = if recording {
                Color32::from_rgb(255, 90, 90)
            } else {
                ui.visuals().strong_text_color()
            };
            ui.label(RichText::new(time).monospace().size(22.0).color(color));
            if let Some(take) = self.ctl.session().and_then(|s| {
                if recording {
                    s.takes.last()
                } else {
                    s.take_at(pos.min(s.timeline_length().saturating_sub(1)))
                }
            }) {
                ui.label(
                    RichText::new(format!("take {}", naming::take_label(take.id))).monospace(),
                );
            }
            self.preflight_button(ui);
            self.schedule_transport(ui);
            let clock = self.big_clock_open();
            if ui
                .selectable_label(clock, "Big clock")
                .on_hover_text("A large clock in its own window, for a second monitor")
                .clicked()
            {
                self.set_big_clock_open(!clock);
            }
            if let Some(e) = self.ctl.record_elapsed() {
                ui.label(
                    RichText::new(format!(
                        "REC {}",
                        timeline::format_secs(e.as_secs_f64(), false)
                    ))
                    .color(Color32::from_rgb(255, 90, 90))
                    .strong(),
                );
            }

            ui.separator();
            if let Some(d) = self.ctl.disk() {
                let text = format!(
                    "Disk: {} left ({:.1} GB)",
                    timeline::format_secs(d.seconds_left, false),
                    d.free_bytes as f64 / 1e9
                );
                if d.low {
                    ui.colored_label(Color32::from_rgb(240, 140, 40), text);
                } else {
                    ui.label(text);
                }
            }
            self.backup_status(ui);
            let drops = self.ctl.dropout_frames();
            let drop_text = format!("Dropouts: {drops}");
            if drops > 0 {
                ui.label(
                    RichText::new(drop_text)
                        .color(Color32::WHITE)
                        .background_color(Color32::from_rgb(200, 30, 30))
                        .strong(),
                );
            } else {
                ui.label(drop_text);
            }
            let under = self.ctl.underrun_frames();
            if under > 0 {
                ui.colored_label(
                    Color32::from_rgb(240, 140, 40),
                    format!("Underruns: {under}"),
                );
            }
            self.play_counters(ui);
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            self.media_progress(ui);
            self.bounce_status(ui);
            self.report_status(ui);
            if let Some((done, total)) = self.ctl.export_progress() {
                let f = if total > 0 {
                    done as f32 / total as f32
                } else {
                    0.0
                };
                ui.add(
                    egui::ProgressBar::new(f)
                        .desired_width(180.0)
                        .text(format!("Exporting {:.0} %", f * 100.0)),
                );
                if ui.small_button("Cancel export").clicked() {
                    self.ctl.cancel_export();
                }
                ui.separator();
            }
            self.remote_indicator(ui);
            self.share_indicator(ui);
            self.console_indicator(ui);
            self.midi_indicator(ui);
            self.stereo_indicator(ui);
            match self.ctl.folder() {
                Some(f) => ui.label(format!("Recording folder: {}", f.root().display())),
                None => ui.colored_label(
                    Color32::from_rgb(230, 160, 40),
                    "No recording folder: File > New recording folder…",
                ),
            };
            ui.separator();
            if let Some(m) = self.ctl.messages().last() {
                let color = match m.level {
                    Level::Info => ui.visuals().text_color(),
                    Level::Warn => Color32::from_rgb(240, 160, 40),
                    Level::Error => Color32::from_rgb(255, 90, 90),
                };
                ui.colored_label(color, &m.text);
            }
        });
    }

    // ----------------------------------------------------------- the lanes

    fn lanes(&mut self, ui: &mut Ui) {
        let recording = self.ctl.is_recording();
        let tracks: Vec<Track> = self.ctl.show().lanes().into_iter().cloned().collect();
        let lane_ids: Vec<u32> = tracks.iter().map(|t| t.id).collect();
        self.selection.retain(&lane_ids);

        // Toolbar.
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!recording, |ui| {
                if ui.button("Arm all").clicked() {
                    self.ctl.arm_all();
                }
                if ui.button("Disarm all").clicked() {
                    self.ctl.disarm_all();
                }
            });
            ui.separator();
            let n = self.selection.len();
            ui.label(format!("{n} selected"));
            let ids = self.selection.ids();
            ui.add_enabled_ui(n > 0, |ui| {
                let r = ui.button("Color…");
                self.color_popup(&r, &ids);
            });
            if ui.button("Select all").clicked() {
                self.selection.select_all(&lane_ids);
            }
            if ui
                .add_enabled(
                    !self.ctl.show().has_default_lane_order(),
                    Button::new("Reset lane order"),
                )
                .on_hover_text("Lanes back in track-number order (FR-26)")
                .clicked()
            {
                self.ctl.edit_show(|s| s.reset_lane_order());
            }
            ui.separator();
            if ui
                .button("−")
                .on_hover_text("Zoom out (Ctrl+wheel)")
                .clicked()
            {
                self.view.zoom_at(0.5, self.lanes_width / 2.0);
            }
            if ui
                .button("+")
                .on_hover_text("Zoom in (Ctrl+wheel)")
                .clicked()
            {
                self.view.zoom_at(2.0, self.lanes_width / 2.0);
            }
            if ui.button("Fit").clicked() {
                self.view
                    .fit(self.ctl.timeline_length().max(1), self.lanes_width);
            }
            ui.checkbox(&mut self.follow, "Follow");
            ui.checkbox(&mut self.snap, "Snap")
                .on_hover_text("Selection edges snap to markers");
            ui.separator();
            if let Some((a, b)) = self.ctl.time_selection() {
                let rate = self.ctl.timeline_rate();
                ui.label(format!(
                    "Selection {} – {} ({})",
                    format_position(a, rate),
                    format_position(b, rate),
                    format_position(b - a, rate)
                ))
                .on_hover_text("I / O: set in / out at the playhead. Esc: clear.");
            } else {
                ui.weak("Drag on the ruler to select")
                    .on_hover_text("Double-click between two markers selects that section; I / O set in / out at the playhead");
            }
            let can = self.can_export();
            if ui
                .add_enabled(
                    can && self.ctl.time_selection().is_some(),
                    Button::new("Export…"),
                )
                .on_hover_text("Export the selection as stems")
                .clicked()
            {
                self.open_export_selection();
            }
            if ui
                .add_enabled(
                    can && !self.ctl.export_sections().is_empty(),
                    Button::new("Export sections…"),
                )
                .on_hover_text("Export every marker-to-marker section, one folder each")
                .clicked()
            {
                self.open_export_sections();
            }
            if ui
                .add_enabled(
                    self.ctl.can_bounce() && self.ctl.time_selection().is_some(),
                    Button::new("Bounce…"),
                )
                .on_hover_text("Bounce the stereo mix of the selection")
                .clicked()
            {
                self.open_bounce_selection();
            }
            ui.separator();
            let dups = self.ctl.show().duplicate_channels();
            if !dups.is_empty() {
                let chans: Vec<String> = dups.keys().map(u32::to_string).collect();
                ui.colored_label(
                    Color32::from_rgb(240, 160, 40),
                    format!("⚠ Shared channels: {}", chans.join(", ")),
                );
            }
            let src = match self.ctl.meter_source() {
                MeterSource::Input => "Meters: input",
                MeterSource::Playback => "Meters: playback",
            };
            ui.label(src);
            if ui.button("Reset clips").clicked() {
                self.ctl.reset_clips();
            }
        });

        self.missing_media_banner(ui);

        let full = ui.available_rect_before_wrap();
        self.lanes_width = (full.width() - HEADER_W - 14.0).max(50.0);
        let width = self.lanes_width;
        let rate = self.ctl.timeline_rate();
        let length = self.ctl.timeline_length();

        // Follow the playhead while recording / playing.
        if self.follow && matches!(self.ctl.mode(), Mode::Recording | Mode::Playing) {
            self.view.follow(self.ctl.position(), width);
        }

        let markers = self
            .ctl
            .session()
            .map(|s| s.marker_positions())
            .unwrap_or_default();

        // Ruler: click seeks, drag selects (FR-24).
        let (ruler, ruler_resp) =
            ui.allocate_exact_size(vec2(full.width(), RULER_H), Sense::click_and_drag());
        let wave_left = ruler.min.x + HEADER_W;
        self.draw_ruler(ui, ruler, wave_left, width, rate);
        if !recording {
            self.ruler_input(ui, &ruler_resp, wave_left, &markers);
        }

        // Wheel: Ctrl = zoom, horizontal / Shift = scroll.
        let lanes_rect = Rect::from_min_max(pos2(wave_left, ruler.min.y), full.max);
        let (zoom, scroll, hovered) = ui.input(|i| {
            (
                i.zoom_delta(),
                i.smooth_scroll_delta,
                i.pointer
                    .hover_pos()
                    .is_some_and(|p| lanes_rect.contains(p)),
            )
        });
        if hovered {
            if zoom != 1.0 {
                let ax = ui
                    .input(|i| i.pointer.hover_pos())
                    .map_or(width / 2.0, |p| p.x - wave_left);
                self.view.zoom_at(f64::from(zoom), ax);
            }
            if scroll.x != 0.0 {
                self.view.scroll_px(-scroll.x);
            }
        }
        self.view.clamp(length, width);

        // Lanes, only the visible rows are built.
        let takes = self.take_spans();
        let time_selection = self.ctl.time_selection();
        let pos = self.ctl.position();
        let loop_range = self.ctl.loop_range();
        let scroll_h = (ui.available_height() - 14.0).max(LANE_H);
        ScrollArea::vertical()
            .id_salt("lanes")
            .max_height(scroll_h)
            .auto_shrink(false)
            .show_rows(ui, LANE_H, tracks.len(), |ui, range| {
                for i in range {
                    let ctx = LaneCtx {
                        lane_ids: &lane_ids,
                        next: lane_ids.get(i + 1).copied(),
                        takes: &takes,
                        markers: &markers,
                        pos,
                        loop_range,
                        time_selection,
                        recording,
                    };
                    self.lane_row(ui, &tracks[i], &ctx);
                }
            });

        // Horizontal scroll bar.
        let (bar, bar_resp) = ui.allocate_exact_size(vec2(full.width(), 12.0), Sense::drag());
        let bar = Rect::from_min_max(pos2(wave_left, bar.min.y + 2.0), bar.max);
        let total = (length as f64).max(self.view.samples_per_px * f64::from(width));
        let (a, b) = self.view.visible(width);
        let x0 = bar.min.x + (a / total) as f32 * bar.width();
        let x1 = bar.min.x + ((b / total) as f32 * bar.width()).min(bar.width());
        ui.painter()
            .rect_filled(bar, CornerRadius::same(3), ui.visuals().extreme_bg_color);
        ui.painter().rect_filled(
            Rect::from_min_max(pos2(x0, bar.min.y), pos2(x1.max(x0 + 8.0), bar.max.y)),
            CornerRadius::same(3),
            ui.visuals().widgets.inactive.bg_fill,
        );
        if bar_resp.dragged() {
            let dx = bar_resp.drag_delta().x;
            self.view.start =
                (self.view.start + f64::from(dx) / f64::from(bar.width()) * total).max(0.0);
        }
    }

    /// Ruler mouse handling: click seeks; drag selects, or moves the
    /// nearer selection edge when it starts on one; double-click selects
    /// the section between the markers around the click.
    fn ruler_input(&mut self, ui: &Ui, resp: &egui::Response, wave_left: f32, markers: &[u64]) {
        const EDGE_PX: f32 = 6.0;
        const SNAP_PX: f64 = 8.0;
        let view = self.view;
        let snap = self.snap;
        let at = |x: f32| {
            let pos = view.sample_at(x - wave_left);
            if snap {
                timeline::snap(pos, markers, (SNAP_PX * view.samples_per_px) as u64)
            } else {
                pos
            }
        };
        let near_edge = |x: f32, sel: Option<(u64, u64)>| {
            sel.and_then(|(a, b)| {
                let xa = wave_left + view.x_of(a as f64);
                let xb = wave_left + view.x_of(b as f64);
                if (x - xa).abs() <= EDGE_PX {
                    Some(b)
                } else if (x - xb).abs() <= EDGE_PX {
                    Some(a)
                } else {
                    None
                }
            })
        };
        let sel = self.ctl.time_selection();
        if let Some(h) = resp.hover_pos() {
            if self.ruler_anchor.is_some() || near_edge(h.x, sel).is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
        }
        if resp.drag_started() {
            let origin = ui
                .input(|i| i.pointer.press_origin())
                .or(resp.interact_pointer_pos());
            if let Some(o) = origin.filter(|o| o.x >= wave_left) {
                self.ruler_anchor = Some(near_edge(o.x, sel).unwrap_or_else(|| at(o.x)));
            }
        }
        if let (Some(anchor), Some(p)) = (self.ruler_anchor, resp.interact_pointer_pos()) {
            if resp.dragged() {
                self.ctl
                    .set_time_selection(Some((anchor, at(p.x.max(wave_left)))));
            }
        }
        if resp.drag_stopped() {
            self.ruler_anchor = None;
        }
        if let Some(p) = resp.interact_pointer_pos().filter(|p| p.x >= wave_left) {
            if resp.double_clicked() {
                self.ctl.select_section_at(view.sample_at(p.x - wave_left));
            } else if resp.clicked() {
                self.ctl.seek(view.sample_at(p.x - wave_left));
            }
        }
    }

    /// (take id, timeline start, current length) of every take.
    fn take_spans(&self) -> Vec<(u32, u64, u64)> {
        self.ctl
            .session()
            .map(|s| {
                s.takes
                    .iter()
                    .map(|t| (t.id, t.start_sample, self.ctl.take_length(t)))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn draw_ruler(&self, ui: &Ui, ruler: Rect, wave_left: f32, width: f32, rate: u32) {
        let p = ui.painter_at(ruler);
        let v = ui.visuals();
        p.rect_filled(ruler, CornerRadius::ZERO, v.faint_bg_color);
        if let Some((a, b)) = self.ctl.time_selection() {
            let xa = (wave_left + self.view.x_of(a as f64)).max(wave_left);
            let xb = (wave_left + self.view.x_of(b as f64)).min(ruler.max.x);
            if xb >= xa {
                p.rect_filled(
                    Rect::from_min_max(pos2(xa, ruler.min.y), pos2(xb, ruler.max.y)),
                    CornerRadius::ZERO,
                    SELECTION_RULER,
                );
                for x in [xa, xb] {
                    p.vline(x, ruler.y_range(), Stroke::new(1.5, SELECTION_EDGE));
                }
            }
        }
        let font = FontId::proportional(11.0);
        for t in timeline::ticks(&self.view, width, rate, 70.0) {
            let x = wave_left + self.view.x_of(t.sample as f64);
            p.vline(
                x,
                ruler.max.y - 8.0..=ruler.max.y,
                Stroke::new(1.0, v.weak_text_color()),
            );
            p.text(
                pos2(x + 3.0, ruler.min.y + 2.0),
                Align2::LEFT_TOP,
                t.label,
                font.clone(),
                v.text_color(),
            );
        }
        if let Some(s) = self.ctl.session() {
            for m in &s.markers {
                if let Some(mp) = s.marker_timeline_position(m) {
                    let x = wave_left + self.view.x_of(mp as f64);
                    if x >= wave_left && x <= ruler.max.x {
                        let color = automark_window::marker_color(m);
                        let flag = Rect::from_min_size(pos2(x, ruler.min.y), vec2(8.0, 10.0));
                        p.rect_filled(flag, CornerRadius::ZERO, color);
                        p.text(
                            pos2(x + 10.0, ruler.min.y + 11.0),
                            Align2::LEFT_TOP,
                            &m.name,
                            FontId::proportional(10.0),
                            color,
                        );
                    }
                }
            }
        }
        p.text(
            pos2(ruler.min.x + 6.0, ruler.center().y),
            Align2::LEFT_CENTER,
            format!(
                "{} tracks · {}",
                self.ctl.show().track_count(),
                format_position(self.ctl.timeline_length(), rate)
            ),
            font,
            v.weak_text_color(),
        );
        let x = wave_left + self.view.x_of(self.ctl.position() as f64);
        if x >= wave_left {
            p.vline(
                x,
                ruler.y_range(),
                Stroke::new(2.0, playhead_color(&self.ctl)),
            );
        }
    }

    fn lane_row(&mut self, ui: &mut Ui, t: &Track, lc: &LaneCtx<'_>) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), LANE_H), Sense::hover());
        let header = Rect::from_min_size(rect.min, vec2(HEADER_W, LANE_H));
        let wave = Rect::from_min_max(pos2(rect.min.x + HEADER_W, rect.min.y), rect.max);
        let available = self.ctl.is_available(t);
        let selected = self.selection.contains(t.id);
        let color = t.color.as_deref().and_then(parse_color);

        // Drop target for lane reordering (FR-26).
        let drop = ui.interact(rect, Id::unique(("lane-drop", t.id)), Sense::hover());
        // Background click selects (FR-25).
        let bg = ui.interact(header, Id::unique(("lane-bg", t.id)), Sense::click());
        if bg.clicked() {
            let m = ui.input(|i| i.modifiers);
            self.selection
                .click(t.id, Click::from_modifiers(&m), lc.lane_ids);
        }

        let v = ui.visuals().clone();
        let painter = ui.painter().clone();
        let bg_color = if selected {
            v.selection.bg_fill.gamma_multiply(0.5)
        } else {
            v.faint_bg_color
        };
        painter.rect_filled(header, CornerRadius::ZERO, bg_color);
        // Track color (FR-25): a solid strip on the left edge and a wash
        // fading out across the header; no swatch, so it is never confused
        // with the lit R/M/S buttons.
        let strip = Rect::from_min_size(header.min, vec2(6.0, LANE_H));
        if let Some(c) = color {
            paint_fade(&painter, header, c, 0.35, Fade::LeftToRight);
            painter.rect_filled(strip, CornerRadius::ZERO, c);
        } else {
            painter.rect_filled(strip, CornerRadius::ZERO, v.widgets.inactive.weak_bg_fill);
        }
        // The strip, or a right-click on the header, opens the color picker
        // for this lane or the whole selection.
        let color_targets = if selected {
            self.selection.ids()
        } else {
            vec![t.id]
        };
        let strip_resp = ui
            .interact(
                strip.expand2(vec2(2.0, 0.0)),
                Id::unique(("lane-color", t.id)),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(
                "Track color (applies to all selected lanes); or right-click the header",
            );
        self.color_popup(&strip_resp, &color_targets);
        let mut ctx_apply = None;
        let mut mode_change = None;
        let custom = &mut self.custom_color;
        bg.context_menu(|ui| {
            let (label, mode) = if t.is_play() {
                ("Make record track", TrackMode::Record)
            } else {
                ("Make play track", TrackMode::Play)
            };
            if ui
                .add_enabled(!lc.recording, Button::new(label))
                .on_hover_text(
                    "Play tracks play audio files to their channel and are never recorded (FR-31)",
                )
                .clicked()
            {
                mode_change = Some(mode);
                ui.close();
            }
            ui.separator();
            ctx_apply = color_choices(ui, custom, color_targets.len());
            if ctx_apply.is_some() {
                ui.close();
            }
        });
        self.apply_color(ctx_apply, &color_targets);
        if let Some(m) = mode_change {
            let r = self.ctl.set_track_mode(t.id, m);
            self.report(r);
        }
        painter.hline(
            rect.x_range(),
            rect.max.y - 0.5,
            Stroke::new(1.0, v.widgets.noninteractive.bg_stroke.color),
        );

        // Header widgets.
        let inner = Rect::from_min_max(header.min + vec2(10.0, 3.0), header.max - vec2(6.0, 10.0));
        let mut hui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::top_down(Align::Min))
                .id_salt(("lane-header", t.id)),
        );
        hui.spacing_mut().item_spacing = vec2(4.0, 3.0);
        hui.spacing_mut().button_padding = vec2(4.0, 1.0);
        let number = self.ctl.show().position(t.id).unwrap_or(0); // 1-based
        hui.horizontal(|ui| {
            ui.dnd_drag_source(Id::unique(("lane-drag", t.id)), t.id, |ui| {
                ui.label(RichText::new("☰").weak())
                    .on_hover_text("Drag to reorder lanes");
            });
            ui.label(RichText::new(format!("{number:>3}")).monospace().strong());
            self.name_field(ui, t, 150.0);
            if t.is_play() && self.ctl.overlapping_segments(t.id) {
                ui.colored_label(Color32::from_rgb(240, 160, 40), "⚠")
                    .on_hover_text("Fixed segments overlap on this track: their audio is summed (and limited if it clips)");
            }
            if !available {
                ui.label(
                    RichText::new("N/A")
                        .small()
                        .color(Color32::BLACK)
                        .background_color(Color32::from_rgb(230, 160, 40)),
                )
                .on_hover_text(format!(
                    "Unavailable: channel {} is above the device's {} channels (FR-22)",
                    t.channel,
                    self.ctl.device_channels().unwrap_or(0)
                ));
            }
        });
        hui.horizontal(|ui| {
            ui.add_space(14.0);
            let mut ch = t.channel;
            let r = ui.add_enabled(
                !lc.recording,
                number_field(&mut ch)
                    .range(1..=1024)
                    .prefix("ch ")
                    .speed(0.1),
            );
            if r.changed() {
                let _ = self.ctl.edit_show(|s| s.set_channel(t.id, ch));
            }
            if t.is_play() {
                self.play_header_controls(ui, t, lc.recording);
            }
            let arm = ui.add_enabled(
                available && !lc.recording,
                Button::new(RichText::new("R").strong())
                    .selected(t.armed)
                    .fill(if t.armed {
                        Color32::from_rgb(190, 30, 30)
                    } else {
                        v.widgets.inactive.weak_bg_fill
                    }),
            );
            if !t.is_play() && arm.on_hover_text("Record arm").clicked() {
                let r = self.ctl.set_armed(t.id, !t.armed);
                self.report(r);
            }
            let mute = ui.add(Button::new("M").selected(t.muted).fill(if t.muted {
                Color32::from_rgb(200, 140, 30)
            } else {
                v.widgets.inactive.weak_bg_fill
            }));
            if mute.on_hover_text("Mute (playback)").clicked() {
                self.ctl.set_muted(t.id, !t.muted);
            }
            let solo = ui.add(Button::new("S").selected(t.solo).fill(if t.solo {
                Color32::from_rgb(40, 150, 60)
            } else {
                v.widgets.inactive.weak_bg_fill
            }));
            if solo.on_hover_text("Solo (playback)").clicked() {
                self.ctl.set_solo(t.id, !t.solo);
            }
        });

        // Meter strip along the bottom of the header.
        let meter = Rect::from_min_max(
            pos2(header.min.x + 10.0, header.max.y - 8.0),
            pos2(header.max.x - 6.0, header.max.y - 3.0),
        );
        draw_meter(
            &painter,
            meter,
            if available {
                self.ctl.track_meter(t)
            } else {
                None
            },
            false,
            &v,
        );

        // Waveform area.
        self.draw_wave(ui, wave, t, color, available, lc);
        if t.is_play() && available {
            self.play_segment_input(ui, wave, t, lc.recording);
        }

        // Drop indicator / drop.
        if let Some(dragged) = drop.dnd_hover_payload::<u32>() {
            let lower = ui
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|p| p.y > rect.center().y);
            let y = if lower { rect.max.y } else { rect.min.y };
            if *dragged != t.id {
                painter.hline(
                    rect.x_range(),
                    y,
                    Stroke::new(3.0, v.selection.stroke.color),
                );
            }
        }
        if let Some(dragged) = drop.dnd_release_payload::<u32>() {
            let lower = ui
                .input(|i| i.pointer.interact_pos())
                .is_some_and(|p| p.y > rect.center().y);
            let group = if self.selection.contains(*dragged) {
                self.selection.in_lane_order(lc.lane_ids)
            } else {
                vec![*dragged]
            };
            let before = if lower { lc.next } else { Some(t.id) };
            let r = self.ctl.edit_show(|s| s.move_lanes(&group, before));
            self.report(r.map_err(Into::into));
        }
    }

    /// A track-name text field; commits on Enter / focus loss (FR-18).
    fn name_field(&mut self, ui: &mut Ui, t: &Track, width: f32) {
        let recording = self.ctl.is_recording();
        let buf = self
            .name_edits
            .entry(t.id)
            .or_insert_with(|| t.name.clone());
        // Sized explicitly: inside a grid, `desired_width` alone can leave
        // the field a few characters wide.
        let h = ui.spacing().interact_size.y;
        let r = ui
            .add_enabled_ui(!recording, |ui| {
                ui.add_sized(vec2(width, h), egui::TextEdit::singleline(buf))
            })
            .inner;
        if r.lost_focus() {
            let name = buf.clone();
            let res = self.ctl.edit_show(|s| s.rename(t.id, &name));
            self.report(res.map_err(Into::into));
            self.name_edits.remove(&t.id);
        } else if !r.has_focus() && *buf != t.name {
            // Changed elsewhere (paste list, show editor): follow it.
            *buf = t.name.clone();
        }
    }

    fn draw_wave(
        &self,
        ui: &mut Ui,
        wave: Rect,
        t: &Track,
        color: Option<Color32>,
        available: bool,
        lc: &LaneCtx<'_>,
    ) {
        let resp = ui.interact(wave, Id::unique(("lane-wave", t.id)), Sense::click());
        if !lc.recording && resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                // Seeking needs &mut; handled by the caller pattern below.
                ui.ctx().data_mut(|d| {
                    d.insert_temp(
                        Id::unique("seek-request"),
                        self.view.sample_at(p.x - wave.min.x),
                    )
                });
            }
        }
        let p = ui.painter_at(wave);
        let v = ui.visuals();
        p.rect_filled(wave, CornerRadius::ZERO, v.extreme_bg_color);
        let width = wave.width();

        // Loop region.
        if let Some((a, b)) = lc.loop_range {
            let xa = wave.min.x + self.view.x_of(a as f64).max(0.0);
            let xb = wave.min.x + self.view.x_of(b as f64).min(width);
            if xb > xa {
                p.rect_filled(
                    Rect::from_min_max(pos2(xa, wave.min.y), pos2(xb, wave.max.y)),
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(60, 120, 220, 30),
                );
            }
        }

        // Time selection (FR-24).
        if let Some((a, b)) = lc.time_selection {
            let xa = wave.min.x + self.view.x_of(a as f64).max(0.0);
            let xb = wave.min.x + self.view.x_of(b as f64).min(width);
            if xb > xa {
                p.rect_filled(
                    Rect::from_min_max(pos2(xa, wave.min.y), pos2(xb, wave.max.y)),
                    CornerRadius::ZERO,
                    SELECTION_FILL,
                );
            }
        }

        // Waveform, one column per pixel, per take (FR-12), in the track
        // color (FR-25), muted against the black lane. Recorded audio sits
        // on a dim fill of the same color, like a clip in a DAW; empty
        // timeline stays black.
        let base = color.unwrap_or(Color32::from_rgb(110, 160, 200));
        let dim = if available { 1.0 } else { 0.4 };
        let wave_color = base.gamma_multiply(0.7 * dim);
        let clip_color = base.gamma_multiply(0.16 * dim);
        let mid = wave.center().y;
        let half = wave.height() * 0.45;
        let mut mesh = Mesh::default();
        // Play tracks show their segments, not what they once recorded.
        let takes: &[(u32, u64, u64)] = if t.is_play() { &[] } else { lc.takes };
        for &(take, start, len) in takes {
            let Some(peaks) = self.ctl.waves().get(take, t.id) else {
                continue;
            };
            // Only where peaks exist: while recording they trail the take.
            let recorded = len.min(peaks.len() as u64 * SAMPLES_PER_PEAK);
            let xa = self.view.x_of(start as f64).max(0.0);
            let xb = self.view.x_of((start + recorded) as f64).min(width);
            if xb <= xa {
                continue;
            }
            mesh.add_colored_rect(
                Rect::from_min_max(
                    pos2(wave.min.x + xa, wave.min.y + 1.0),
                    pos2(wave.min.x + xb, wave.max.y - 1.0),
                ),
                clip_color,
            );
            let mut x = xa.floor();
            while x < xb {
                let s0 = self.view.sample_at(x).max(start);
                let s1 = self.view.sample_at(x + 1.0).min(start + len);
                if s1 > s0 {
                    if let Some(mm) = peaks.query(s0 - start, s1 - start) {
                        // dB scale, so quiet live inputs are visible.
                        let top = mid - wave_height(mm.max) * half;
                        let bot = (mid - wave_height(mm.min) * half).max(top + 1.0);
                        mesh.add_colored_rect(
                            Rect::from_min_max(
                                pos2(wave.min.x + x, top),
                                pos2(wave.min.x + x + 1.0, bot),
                            ),
                            wave_color,
                        );
                    }
                }
                x += 1.0;
            }
            // Take boundary.
            let bx = wave.min.x + self.view.x_of(start as f64);
            if bx >= wave.min.x {
                p.vline(bx, wave.y_range(), Stroke::new(1.0, Color32::from_gray(90)));
            }
        }
        p.add(mesh);
        p.hline(
            wave.x_range(),
            mid,
            Stroke::new(1.0, Color32::from_gray(50)),
        );
        if t.is_play() {
            self.draw_play_segments(ui, wave, t, color);
        }

        for &m in lc.markers {
            let x = wave.min.x + self.view.x_of(m as f64);
            if x >= wave.min.x && x <= wave.max.x {
                p.vline(
                    x,
                    wave.y_range(),
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(240, 200, 60, 140)),
                );
            }
        }
        let x = wave.min.x + self.view.x_of(lc.pos as f64);
        if x >= wave.min.x && x <= wave.max.x {
            p.vline(
                x,
                wave.y_range(),
                Stroke::new(1.5, playhead_color(&self.ctl)),
            );
        }
        if !available {
            p.text(
                wave.left_center() + vec2(8.0, 0.0),
                Align2::LEFT_CENTER,
                format!(
                    "Unavailable: channel {} > {} device channels",
                    t.channel,
                    self.ctl.device_channels().unwrap_or(0)
                ),
                FontId::proportional(12.0),
                Color32::from_rgb(230, 160, 40),
            );
        }
    }

    /// Color picker (FR-25) opened by clicking `button`.
    fn color_popup(&mut self, button: &egui::Response, ids: &[u32]) {
        let mut apply: Option<Option<String>> = None;
        let custom = &mut self.custom_color;
        Popup::from_toggle_button_response(button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                apply = color_choices(ui, custom, ids.len());
                if apply.is_some() {
                    ui.close();
                }
            });
        self.apply_color(apply, ids);
    }

    /// Sets the color of `ids` if one was chosen.
    fn apply_color(&mut self, apply: Option<Option<String>>, ids: &[u32]) {
        if let Some(c) = apply {
            let ids = ids.to_vec();
            let r = self.ctl.edit_show(|s| s.set_color(&ids, c.as_deref()));
            self.report(r.map_err(Into::into));
        }
    }

    // --------------------------------------------------------- meter bridge

    fn meter_bridge(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let src = match self.ctl.meter_source() {
                MeterSource::Input => "Showing input levels",
                MeterSource::Playback => "Showing playback levels",
            };
            ui.label(src);
            if ui.button("Reset clips").clicked() {
                self.ctl.reset_clips();
            }
        });
        let tracks: Vec<Track> = self.ctl.show().lanes().into_iter().cloned().collect();
        let v = ui.visuals().clone();
        ScrollArea::vertical()
            .id_salt("bridge")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(4.0, 8.0);
                    for t in &tracks {
                        let (rect, _) = ui.allocate_exact_size(vec2(58.0, 250.0), Sense::hover());
                        let p = ui.painter_at(rect);
                        let available = self.ctl.is_available(t);
                        let color = t.color.as_deref().and_then(parse_color);
                        p.rect_filled(rect, CornerRadius::same(3), v.faint_bg_color);
                        if let Some(c) = color {
                            // Same look as the lane headers, turned upright:
                            // a solid bar on top and a fade down the block.
                            paint_fade(&p, rect, c, 0.35, Fade::TopToBottom);
                            p.rect_filled(
                                Rect::from_min_size(rect.min, vec2(rect.width(), 5.0)),
                                CornerRadius::ZERO,
                                c,
                            );
                        }
                        let text_color = if available {
                            v.strong_text_color()
                        } else {
                            v.weak_text_color()
                        };
                        let name: String = t.name.chars().take(9).collect();
                        p.text(
                            pos2(rect.center().x, rect.min.y + 8.0),
                            Align2::CENTER_TOP,
                            name,
                            FontId::proportional(11.0),
                            text_color,
                        );
                        p.text(
                            pos2(rect.center().x, rect.min.y + 22.0),
                            Align2::CENTER_TOP,
                            format!("ch {}", t.channel),
                            FontId::monospace(11.0),
                            if available {
                                v.text_color()
                            } else {
                                Color32::from_rgb(230, 160, 40)
                            },
                        );
                        let m = Rect::from_min_max(
                            pos2(rect.center().x - 7.0, rect.min.y + 40.0),
                            pos2(rect.center().x + 7.0, rect.max.y - 22.0),
                        );
                        let value = available.then(|| self.ctl.track_meter(t)).flatten();
                        draw_meter(&p, m, value, true, &v);
                        let label = if !available {
                            "N/A".to_owned()
                        } else {
                            value.map_or("-".into(), |x| {
                                if x.hold_db <= METER_FLOOR_DB {
                                    "-inf".into()
                                } else {
                                    format!("{:.0}", x.hold_db)
                                }
                            })
                        };
                        p.text(
                            pos2(rect.center().x, rect.max.y - 4.0),
                            Align2::CENTER_BOTTOM,
                            label,
                            FontId::monospace(11.0),
                            text_color,
                        );
                        ui.interact(rect, Id::unique(("bridge", t.id)), Sense::hover())
                            .on_hover_text(format!(
                                "{} · channel {}{}",
                                t.name,
                                t.channel,
                                if available { "" } else { " · unavailable" }
                            ));
                    }
                });
            });
    }

    // ------------------------------------------------- takes and markers

    fn takes_panel(&mut self, ui: &mut Ui) {
        let recording = self.ctl.is_recording();
        let Some(session) = self.ctl.session().cloned() else {
            ui.heading("Takes");
            ui.label("No recording open.");
            self.preflight_takes_button(ui);
            return;
        };
        let rate = session.show.sample_rate;
        ScrollArea::vertical().id_salt("takes").show(ui, |ui| {
            ui.heading("Takes");
            self.report_buttons(ui);
            self.preflight_takes_button(ui);
            ui.add_enabled_ui(!recording, |ui| {
                let mut pick = self.ctl.play_take();
                ui.radio_value(&mut pick, None, "All takes, end to end");
                for t in &session.takes {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut pick, Some(t.id), naming::take_label(t.id));
                        ui.label(
                            RichText::new(timeline::format_secs(
                                self.ctl.take_length(t) as f64 / f64::from(rate),
                                false,
                            ))
                            .monospace(),
                        );
                        let buf = self
                            .take_edits
                            .entry(t.id)
                            .or_insert_with(|| t.name.clone().unwrap_or_default());
                        let r = ui.add(
                            egui::TextEdit::singleline(buf)
                                .hint_text("name")
                                .desired_width(120.0),
                        );
                        let current = t.name.as_deref().unwrap_or_default();
                        if r.lost_focus() && buf.as_str() != current {
                            let name = buf.clone();
                            let res = self.ctl.rename_take(t.id, &name);
                            self.report(res);
                        } else if !r.has_focus() && buf.as_str() != current {
                            // Renamed elsewhere: follow it.
                            *buf = current.to_owned();
                        }
                    });
                }
                if pick != self.ctl.play_take() {
                    self.ctl.set_play_take(pick);
                }
            });
            ui.separator();
            ui.heading("Markers");
            if session.markers.is_empty() {
                ui.label("None yet. Press M to add one at the playhead.");
            }
            let mut delete = None;
            let mut clear_mix = None;
            let mut markers: Vec<_> = session
                .markers
                .iter()
                .map(|m| (session.marker_timeline_position(m).unwrap_or(0), m))
                .collect();
            markers.sort_by_key(|(pos, m)| (*pos, m.id));
            for (pos, m) in markers {
                ui.horizontal(|ui| {
                    if ui
                        .button(RichText::new(format_position(pos, rate)).monospace())
                        .on_hover_text("Go to marker")
                        .clicked()
                    {
                        self.ctl.seek(pos);
                    }
                    // Also while recording (FR-10): the writer makes the change.
                    let buf = self
                        .marker_edits
                        .entry(m.id)
                        .or_insert_with(|| m.name.clone());
                    let r = ui.add(egui::TextEdit::singleline(buf).desired_width(120.0));
                    if r.lost_focus() && *buf != m.name {
                        let name = buf.clone();
                        let res = self.ctl.rename_marker(m.id, &name);
                        if res.is_err() {
                            *buf = m.name.clone();
                        }
                        self.report(res);
                    } else if !r.has_focus() && *buf != m.name {
                        // Renamed elsewhere (or by the writer a moment
                        // later, while recording): follow it.
                        *buf = m.name.clone();
                    }
                    self.marker_tempo_button(ui, m);
                    // Its section mix (FR-40): shown, and can be cleared.
                    if m.mix.is_some() {
                        let r = ui
                            .small_button(RichText::new("Mix ✖").color(MIX_MARK))
                            .on_hover_text(
                                "This section has its own mix (FR-40). Click to clear it: the section continues the mix before it.",
                            );
                        if r.clicked() {
                            clear_mix = Some(m.id);
                        }
                    }
                    if ui.button("✖").on_hover_text("Delete marker").clicked() {
                        delete = Some(m.id);
                    }
                    let tag = automark_window::marker_tag(m);
                    if !tag.is_empty() {
                        ui.label(
                            RichText::new(tag)
                                .small()
                                .color(automark_window::marker_color(m)),
                        );
                    }
                });
            }
            if let Some(id) = delete {
                let r = self.ctl.delete_marker(id);
                self.marker_edits.remove(&id);
                self.report(r);
            }
            if let Some(id) = clear_mix {
                let r = self.ctl.set_marker_mix(id, None);
                self.report(r);
            }
        });
    }

    /// The tempo of the section starting at marker `m` (FR-30): a button
    /// showing it, with a popup to set, change or clear it.
    fn marker_tempo_button(&mut self, ui: &mut Ui, m: &osmt_core::Marker) {
        let label = match m.tempo() {
            Some(t) => format!("♩ {} {}/{}", bpm_text(t.bpm), t.time_sig[0], t.time_sig[1]),
            None => "♩".to_owned(),
        };
        let button = ui.button(label).on_hover_text(
            "Section tempo from this marker (FR-30): used for the DAW export's tempo map",
        );
        if button.clicked() {
            let t = m.tempo().unwrap_or(MarkerTempo {
                bpm: 120.0,
                time_sig: [4, 4],
            });
            self.tempo_edit = Some((m.id, t.bpm, t.time_sig));
        }
        let mut action: Option<Option<MarkerTempo>> = None;
        let edit = &mut self.tempo_edit;
        Popup::from_toggle_button_response(&button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                let Some((_, bpm, sig)) = edit.as_mut().filter(|e| e.0 == m.id) else {
                    return;
                };
                ui.horizontal(|ui| {
                    ui.add(
                        number_field(bpm)
                            .range(BPM_RANGE.0..=BPM_RANGE.1)
                            .speed(0.5)
                            .max_decimals(0)
                            .suffix(" BPM"),
                    );
                    ui.add(number_field(&mut sig[0]).range(1..=32));
                    ui.label("/");
                    egui::ComboBox::from_id_salt(("tempo-note", m.id))
                        .width(40.0)
                        .selected_text(sig[1].to_string())
                        .show_ui(ui, |ui| {
                            for n in [1u8, 2, 4, 8, 16, 32] {
                                ui.selectable_value(&mut sig[1], n, n.to_string());
                            }
                        });
                });
                ui.horizontal(|ui| {
                    if ui.button("Set").clicked() {
                        if let Some(t) = MarkerTempo::new(bpm.round(), *sig) {
                            action = Some(Some(t));
                        }
                        ui.close();
                    }
                    if m.bpm.is_some() && ui.button("Clear").clicked() {
                        action = Some(None);
                        ui.close();
                    }
                });
            });
        if let Some(t) = action {
            let r = self.ctl.set_marker_tempo(m.id, t);
            self.report(r);
        }
    }

    // ---------------------------------------------------------- show editor

    fn show_editor_window(&mut self, ctx: &egui::Context) {
        if !self.show_editor {
            return;
        }
        let mut open = true;
        let recording = self.ctl.is_recording();
        egui::Window::new("Show editor")
            .open(&mut open)
            .default_size([620.0, 560.0])
            .show(ctx, |ui| {
                ui.add_enabled_ui(!recording, |ui| self.show_editor_body(ui));
                if recording {
                    ui.label("Names, channels and track count are locked while recording.");
                }
            });
        self.show_editor = open;
    }

    fn show_editor_body(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label("Show name");
            let mut name = self.ctl.show().name.clone();
            if ui.text_edit_singleline(&mut name).changed() {
                self.ctl.edit_show(|s| s.name = name);
            }
        });
        ui.horizontal(|ui| {
            ui.label("Tracks");
            ui.add(number_field(&mut self.track_count).range(MIN_TRACKS..=MAX_TRACKS));
            let current = self.ctl.show().track_count();
            if ui
                .add_enabled(self.track_count != current, Button::new("Apply"))
                .clicked()
            {
                if self.track_count < current {
                    self.dialog = Some(Dialog::ReduceTracks(self.track_count));
                } else {
                    let n = self.track_count;
                    let r = self.ctl.edit_show(|s| s.set_track_count(n));
                    self.report(r.map_err(Into::into));
                }
            }
            ui.separator();
            let mut off = self.ctl.show().play_offset_ms;
            ui.label("Play offset");
            if ui
                .add(
                    number_field(&mut off)
                        .range(-MAX_PLAY_OFFSET_MS..=MAX_PLAY_OFFSET_MS)
                        .suffix(" ms"),
                )
                .on_hover_text("Shifts play tracks in playback only, to line them up with the recorded band (FR-31)")
                .changed()
            {
                self.ctl.set_play_offset_ms(off);
            }
            ui.separator();
            ui.label("Format");
            let mut fmt = self.ctl.show().sample_format;
            egui::ComboBox::from_id_salt("format")
                .selected_text(match fmt {
                    SampleFormat::Pcm24 => "24-bit PCM",
                    SampleFormat::F32 => "32-bit float",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut fmt, SampleFormat::Pcm24, "24-bit PCM");
                    ui.selectable_value(&mut fmt, SampleFormat::F32, "32-bit float");
                });
            if fmt != self.ctl.show().sample_format {
                self.ctl.edit_show(|s| s.sample_format = fmt);
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Paste names…").clicked() {
                self.paste = Some(String::new());
            }
            if ui.button("Import names…").clicked() {
                self.console.import_open = true;
            }
            let kind = self.ctl.console_settings().kind;
            if ui
                .add_enabled(
                    osmt_console::supports_routing_read(kind),
                    Button::new("Console channels from console…"),
                )
                .on_hover_text(format!(
                    "Read which {} channel strip feeds each recorder output, so names, colors and the mix grab come from the right strip",
                    kind.label()
                ))
                .on_disabled_hover_text(format!(
                    "{} cannot report its routing. Only a Behringer Wing's or X32/M32's routing can be read (Options → Console). For other consoles (dLive, Avantis, Yamaha…), set each track's console channel in the Console column from the console's routing or patch screens.",
                    kind.label()
                ))
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.start_routing(&ctx);
            }
            if ui.button("Arm all").clicked() {
                self.ctl.arm_all();
            }
            if ui.button("Disarm all").clicked() {
                self.ctl.disarm_all();
            }
            let n = self.selection.len();
            if ui
                .add_enabled(
                    n > 0 && n < self.ctl.show().track_count(),
                    Button::new(format!("Remove {n} selected")),
                )
                .clicked()
            {
                self.dialog = Some(Dialog::RemoveSelected);
            }
        });
        self.schedule_section(ui);
        ui.separator();

        let tracks: Vec<Track> = self.ctl.show().tracks().to_vec();
        let dups = self.ctl.show().duplicate_channels();
        let lane_ids = self.ctl.show().lane_ids();
        ScrollArea::vertical()
            .id_salt("show-tracks")
            .auto_shrink(false)
            .show(ui, |ui| {
                egui::Grid::new("show-grid")
                    .striped(true)
                    .num_columns(8)
                    .show(ui, |ui| {
                        ui.strong("#");
                        ui.strong("Name");
                        ui.strong("Mode");
                        ui.strong("Channel");
                        ui.strong("Console").on_hover_text(
                            "The console channel strip this track's name, color and fader come from (Import names, Grab mix). Normally the same number as its channel.",
                        );
                        ui.strong("Send");
                        ui.strong("Color");
                        ui.strong("");
                        ui.end_row();
                        for (i, t) in tracks.iter().enumerate() {
                            let sel = self.selection.contains(t.id);
                            if ui.selectable_label(sel, format!("{}", i + 1)).clicked() {
                                let m = ui.input(|i| i.modifiers);
                                self.selection
                                    .click(t.id, Click::from_modifiers(&m), &lane_ids);
                            }
                            self.name_field(ui, t, 200.0);
                            let mut mode = t.mode;
                            let mut print = t.print;
                            ui.add_enabled_ui(!self.ctl.is_recording(), |ui| {
                                ui.horizontal(|ui| {
                                    egui::ComboBox::from_id_salt(("mode", t.id))
                                        .width(70.0)
                                        .selected_text(match mode {
                                            TrackMode::Record => "Record",
                                            TrackMode::Play => "Play",
                                        })
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut mode,
                                                TrackMode::Record,
                                                "Record",
                                            );
                                            ui.selectable_value(&mut mode, TrackMode::Play, "Play");
                                        });
                                    if t.is_play() {
                                        ui.checkbox(&mut print, "Print").on_hover_text(
                                            "Write what this play track sends to a file in each take (FR-33)",
                                        );
                                    }
                                });
                            });
                            if mode != t.mode {
                                let r = self.ctl.set_track_mode(t.id, mode);
                                self.report(r);
                            } else if print != t.print {
                                let r = self.ctl.set_track_print(t.id, print);
                                self.report(r);
                            }
                            let mut ch = t.channel;
                            if ui
                                .add(number_field(&mut ch).range(1..=1024).speed(0.1))
                                .changed()
                            {
                                let _ = self.ctl.edit_show(|s| s.set_channel(t.id, ch));
                            }
                            self.console_route_cell(ui, t);
                            let targets = if sel {
                                self.selection.ids()
                            } else {
                                vec![t.id]
                            };
                            if t.is_play() {
                                ui.horizontal(|ui| self.send_control(ui, t, &targets));
                            } else {
                                ui.label(RichText::new("unity").weak()).on_hover_text(
                                    "Record tracks play back to their outputs at unity (FR-34); set their level for the stereo mix in the Mixer",
                                );
                            }
                            let swatch = ui.add(
                                Button::new("  ")
                                    .fill(
                                        t.color
                                            .as_deref()
                                            .and_then(parse_color)
                                            .unwrap_or(ui.visuals().widgets.inactive.weak_bg_fill),
                                    )
                                    .min_size(vec2(22.0, 16.0)),
                            );
                            self.color_popup(&swatch, &targets);
                            let mut notes = Vec::new();
                            if let Some(others) = dups.get(&t.channel) {
                                let names: Vec<String> = others
                                    .iter()
                                    .filter(|&&o| o != t.id)
                                    .filter_map(|&o| {
                                        self.ctl.show().track(o).map(|x| x.name.clone())
                                    })
                                    .collect();
                                notes.push(format!(
                                    "⚠ shares ch {} with {}",
                                    t.channel,
                                    names.join(", ")
                                ));
                            }
                            if !self.ctl.is_available(t) {
                                notes.push("unavailable on this device".into());
                            }
                            ui.colored_label(Color32::from_rgb(240, 160, 40), notes.join(" · "));
                            ui.end_row();
                        }
                    });
            });
    }

    /// The show editor's Console cell: which console channel strip the
    /// track's name, color and fader come from (v0.7.1).
    fn console_route_cell(&mut self, ui: &mut Ui, t: &Track) {
        use osmt_console::ConsoleRoute;
        let text = routing_window::route_text(t.console, t.channel);
        let mut route = t.console;
        let shown = if t.console.is_some() {
            RichText::new(text).color(Color32::from_rgb(240, 200, 60))
        } else {
            RichText::new(text).weak()
        };
        egui::ComboBox::from_id_salt(("console-route", t.id))
            .width(74.0)
            .selected_text(shown)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut route, None, format!("Same as channel ({})", t.channel));
                ui.selectable_value(
                    &mut route,
                    Some(ConsoleRoute::None),
                    "None (not on a fader)",
                );
                ui.horizontal(|ui| {
                    ui.label("Console channel");
                    let mut n = match route {
                        Some(ConsoleRoute::Channel(n)) => n,
                        _ => t.channel,
                    };
                    if ui
                        .add(number_field(&mut n).range(1..=256).speed(0.1))
                        .changed()
                    {
                        route = Some(ConsoleRoute::Channel(n));
                    }
                });
            });
        if route != t.console {
            let r = self.ctl.set_console_route(t.id, route);
            self.report(r);
        }
    }

    fn paste_window(&mut self, ctx: &egui::Context) {
        let Some(mut text) = self.paste.take() else {
            return;
        };
        let mut open = true;
        let mut done = false;
        egui::Window::new("Paste track names")
            .open(&mut open)
            .default_size([360.0, 420.0])
            .show(ctx, |ui| {
                ui.label("One name per line, in track order (e.g. the console's channel list). Empty lines keep the current name.");
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .desired_rows(16)
                        .desired_width(f32::INFINITY),
                );
                if ui.button("Rename tracks").clicked() {
                    let n = self.ctl.edit_show(|s| s.rename_from_list(&text));
                    self.ctl.info(format!("Renamed {n} tracks."));
                    self.name_edits.clear();
                    done = true;
                }
            });
        if open && !done {
            self.paste = Some(text);
        }
    }

    // -------------------------------------------------------------- dialogs

    fn dialogs(&mut self, ctx: &egui::Context, now: Instant) {
        // Seek requests from lane clicks.
        if let Some(pos) = ctx.data_mut(|d| d.remove_temp::<u64>(Id::unique("seek-request"))) {
            self.ctl.seek(pos);
        }
        let Some(dialog) = self.dialog.clone() else {
            return;
        };
        let mut close = false;
        egui::Modal::new(Id::unique("dialog")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            match &dialog {
                Dialog::Unsaved(next) => {
                    ui.heading("Unsaved show changes");
                    ui.label(format!(
                        "Save the changes to \"{}\" first?",
                        self.ctl.show().name
                    ));
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() && self.save_show(false) {
                            close = true;
                            self.finish(next.clone(), ui.ctx());
                        }
                        if ui.button("Don't save").clicked() {
                            close = true;
                            self.finish(next.clone(), ui.ctx());
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                }
                Dialog::QuitWhileRecording => {
                    ui.heading("Recording in progress");
                    ui.label("Quitting stops the recording. Hold the button for 1 second (or double-click) to stop and quit.");
                    ui.horizontal(|ui| {
                        let b = ui.add(
                            Button::new("⏹ Stop recording and quit").sense(Sense::click_and_drag()),
                        );
                        let p = self.stop_guard.progress(now);
                        if p > 0.0 {
                            let mut r = b.rect;
                            r.set_width(r.width() * p);
                            ui.painter().rect_filled(
                                r,
                                CornerRadius::same(3),
                                Color32::from_rgba_unmultiplied(255, 80, 80, 90),
                            );
                        }
                        if self
                            .stop_guard
                            .update(b.is_pointer_button_down_on(), b.double_clicked(), now)
                        {
                            close = true;
                            let r = self.ctl.stop_recording();
                            self.report(r);
                            self.stop_guard.reset();
                            if self.ctl.show_dirty() {
                                self.dialog = Some(Dialog::Unsaved(Next::Quit));
                            } else {
                                self.quit(ui.ctx());
                            }
                        }
                        if ui.button("Keep recording").clicked() {
                            close = true;
                        }
                    });
                }
                Dialog::ReduceTracks(n) => {
                    let current = self.ctl.show().track_count();
                    ui.heading("Remove tracks?");
                    ui.label(format!(
                        "This removes the last {} track(s) from the show (numbers {}–{}). Recordings are not touched.",
                        current - n,
                        n + 1,
                        current
                    ));
                    ui.horizontal(|ui| {
                        if ui.button("Remove").clicked() {
                            let n = *n;
                            let r = self.ctl.edit_show(|s| s.set_track_count(n));
                            self.report(r.map_err(Into::into));
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            self.track_count = current;
                            close = true;
                        }
                    });
                }
                Dialog::RemoveSelected => {
                    let ids = self.selection.ids();
                    ui.heading("Remove selected tracks?");
                    ui.label(format!(
                        "This removes {} track(s) from the show. Recordings are not touched.",
                        ids.len()
                    ));
                    ui.horizontal(|ui| {
                        if ui.button("Remove").clicked() {
                            let r = self.ctl.edit_show(|s| s.remove_tracks(&ids));
                            self.report(r.map(|_| ()).map_err(Into::into));
                            self.selection.clear();
                            self.track_count = self.ctl.show().track_count();
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                }
                Dialog::ExportSelection => {
                    ui.heading("Export selection");
                    let rate = self.ctl.timeline_rate();
                    match self.ctl.time_selection() {
                        Some((a, b)) => {
                            ui.label(format!(
                                "{} – {} ({})",
                                format_position(a, rate),
                                format_position(b, rate),
                                format_position(b - a, rate)
                            ));
                            ui.label(format!(
                                "{} stem(s): one per track with audio in the range, into a new folder in Exports/. Mute and solo do not apply.",
                                self.ctl.export_track_count((a, b))
                            ));
                        }
                        None => {
                            ui.label("Nothing is selected.");
                        }
                    }
                    ui.horizontal(|ui| {
                        ui.label("Name:");
                        ui.text_edit_singleline(&mut self.export_name);
                    });
                    ui.weak(
                        "Files are named <track name>_<name>.wav. An existing export is never overwritten.",
                    );
                    self.daw_with_stems(ui);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(self.ctl.time_selection().is_some(), Button::new("Export"))
                            .clicked()
                        {
                            let name = self.export_name.clone();
                            let r = self.ctl.export_selection(&name);
                            self.report(r);
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                }
                Dialog::ExportSections => {
                    ui.heading("Export all sections");
                    let rate = self.ctl.timeline_rate();
                    let sections = self.ctl.export_sections();
                    ui.label(format!(
                        "{} section(s), from each marker to the next, each into its own folder in Exports/:",
                        sections.len()
                    ));
                    ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        egui::Grid::new("export-sections")
                            .striped(true)
                            .show(ui, |ui| {
                                ui.strong("Name");
                                ui.strong("Start");
                                ui.strong("Length");
                                ui.strong("Stems");
                                ui.end_row();
                                for sec in &sections {
                                    let name = sec
                                        .name
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|n| !n.is_empty())
                                        .unwrap_or("Export NNN");
                                    ui.label(name);
                                    ui.monospace(format_position(sec.start, rate));
                                    ui.monospace(format_position(sec.end - sec.start, rate));
                                    ui.label(
                                        self.ctl
                                            .export_track_count((sec.start, sec.end))
                                            .to_string(),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
                    ui.weak("A section whose folder already exists gets a new name (e.g. \"Song 1 2\"); nothing is overwritten.");
                    self.daw_with_stems(ui);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!sections.is_empty(), Button::new("Export all"))
                            .clicked()
                        {
                            let r = self.ctl.export_all_sections();
                            self.report(r);
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                }
                Dialog::ExportDaw => {
                    ui.heading("Export for DAW");
                    ui.label(
                        "Writes a project into Exports/ with every take of every track in place, in lane order, with names, colors, the mix, markers and the tempo map. The audio is referenced where it is, not copied, so keep the recording folder together.",
                    );
                    let mut d = self.ctl.daw_settings();
                    for f in osmt_core::DawFormat::ALL {
                        ui.radio_value(&mut d.format, f, f.label());
                    }
                    include_mix(ui, &mut d.include_mix);
                    self.ctl.set_daw_settings(d);
                    ui.weak(
                        "DAWproject opens in Bitwig Studio, Studio One, Cubase and Nuendo, among others. Pro Tools and Logic: import the WAVs; they line up by their BWF time stamp.",
                    );
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(self.can_export(), Button::new("Export"))
                            .clicked()
                        {
                            let r = self.ctl.export_daw_project();
                            self.report(r);
                            close = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                }
                Dialog::Recovery => {
                    ui.heading("Recover recordings?");
                    ui.label("The app was closed while recording to:");
                    let mut open = None;
                    for p in self.ctl.pending_recovery() {
                        ui.horizontal(|ui| {
                            ui.monospace(p.display().to_string());
                            if ui.button("Recover and open").clicked() {
                                open = Some(p.clone());
                            }
                        });
                    }
                    ui.label("Recovery rebuilds session.json from the audio files; nothing is deleted.");
                    if let Some(p) = open {
                        let r = self.ctl.open_folder(&p);
                        self.after_show_change();
                        self.report(r);
                    }
                    if self.ctl.pending_recovery().is_empty() {
                        close = true;
                    }
                    if ui.button("Later").clicked() {
                        self.ctl.dismiss_recovery();
                        close = true;
                    }
                }
            }
        });
        if close && self.dialog.as_ref() == Some(&dialog) {
            self.dialog = None;
        }
    }

    fn finish(&mut self, next: Next, ctx: &egui::Context) {
        if next == Next::Quit {
            self.quit(ctx);
        } else {
            self.run(next);
        }
    }
}

impl eframe::App for OsmtApp {
    /// Ticks the controller: called also while the window is minimized or
    /// hidden (throttled by eframe), so a schedule still arms and starts
    /// and the remote still answers.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ctl.tick(Instant::now());
        self.logic_ticks = true;
        ctx.request_repaint_after(FRAME_INTERVAL);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }
}

struct LaneCtx<'a> {
    lane_ids: &'a [u32],
    next: Option<u32>,
    takes: &'a [(u32, u64, u64)],
    markers: &'a [u64],
    pos: u64,
    loop_range: Option<(u64, u64)>,
    time_selection: Option<(u64, u64)>,
    recording: bool,
}

/// Time selection shading over the lanes (FR-24).
/// A marker with its own section mix (FR-40).
const MIX_MARK: Color32 = Color32::from_rgb(40, 150, 200);
const SELECTION_FILL: Color32 = Color32::from_rgba_premultiplied(22, 22, 22, 22);
/// Time selection on the ruler.
const SELECTION_RULER: Color32 = Color32::from_rgba_premultiplied(60, 60, 60, 60);
/// Time selection edges on the ruler.
const SELECTION_EDGE: Color32 = Color32::from_rgb(230, 230, 230);

fn playhead_color(ctl: &Controller) -> Color32 {
    if ctl.is_recording() {
        Color32::from_rgb(255, 70, 70)
    } else {
        Color32::from_rgb(240, 240, 240)
    }
}

/// Every non-ASCII character the UI draws; all must be in the bundled
/// fonts (checked by a test), or egui shows a placeholder box. (The
/// window title is drawn by the OS and may use others.)
pub const UI_SYMBOLS: &str = "©…·–−⏩⏪⏮⏵⏸⏹⏺⚑☰⚠✂✖🔁♩Ø";

/// A number field that takes typed text when Enter is pressed or the field
/// loses focus, not on every key. Storing each key's partial number (the
/// "1" of "120", below the BPM range, is stored as no tempo) changes the
/// value under the field, and egui then throws the typing away. Dragging
/// still updates live.
fn number_field<Num: egui::emath::Numeric>(value: &mut Num) -> egui::DragValue<'_> {
    egui::DragValue::new(value).update_while_editing(false)
}

/// Seconds as `10 s` or `2.5 s`.
fn seconds_text(s: f64) -> String {
    if (s - s.round()).abs() < 0.05 {
        format!("{:.0} s", s)
    } else {
        format!("{s:.1} s")
    }
}

/// `"#RRGGBB"` → color.
pub fn parse_color(s: &str) -> Option<Color32> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// The color choices (FR-25): 16 presets, a custom color, or none. Returns
/// `Some(choice)` when the user picked one (`Some(None)` = no color).
fn color_choices(ui: &mut Ui, custom: &mut [u8; 3], count: usize) -> Option<Option<String>> {
    let mut apply = None;
    ui.label(format!("Color for {count} track(s)"));
    egui::Grid::new("swatches")
        .spacing(vec2(4.0, 4.0))
        .show(ui, |ui| {
            for (i, c) in PRESET_COLORS.iter().enumerate() {
                let col = parse_color(c).unwrap_or(Color32::GRAY);
                if ui
                    .add(Button::new("").fill(col).min_size(vec2(26.0, 20.0)))
                    .on_hover_text(*c)
                    .clicked()
                {
                    apply = Some(Some((*c).to_owned()));
                }
                if i % 8 == 7 {
                    ui.end_row();
                }
            }
        });
    ui.horizontal(|ui| {
        egui::color_picker::color_edit_button_srgb(ui, custom);
        if ui.button("Use custom").clicked() {
            apply = Some(Some(format!(
                "#{:02X}{:02X}{:02X}",
                custom[0], custom[1], custom[2]
            )));
        }
        if ui.button("No color").clicked() {
            apply = Some(None);
        }
    });
    apply
}

/// Direction of a [`paint_fade`] color wash.
#[derive(Clone, Copy)]
enum Fade {
    /// Strongest at the left edge (lane headers).
    LeftToRight,
    /// Strongest at the top edge (meter-bridge blocks).
    TopToBottom,
}

/// Paints `color` over `rect` fading from `alpha` at one edge to nothing at
/// the opposite one: the track-color wash (FR-25) of lane headers and
/// meter-bridge blocks.
fn paint_fade(p: &egui::Painter, rect: Rect, color: Color32, alpha: f32, dir: Fade) {
    let solid = color.gamma_multiply(alpha);
    let clear = Color32::TRANSPARENT;
    // Corners clockwise from the top left.
    let shades = match dir {
        Fade::LeftToRight => [solid, clear, clear, solid],
        Fade::TopToBottom => [solid, solid, clear, clear],
    };
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), shades[0]);
    mesh.colored_vertex(rect.right_top(), shades[1]);
    mesh.colored_vertex(rect.right_bottom(), shades[2]);
    mesh.colored_vertex(rect.left_bottom(), shades[3]);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(mesh);
}

/// Fraction 0..1 of a meter for a dBFS value.
pub fn meter_fraction(db: f32) -> f32 {
    ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0)
}

/// Draws a peak meter with hold and clip (FR-11).
fn draw_meter(
    p: &egui::Painter,
    rect: Rect,
    v: Option<MeterValue>,
    vertical: bool,
    visuals: &egui::Visuals,
) {
    p.rect_filled(rect, CornerRadius::ZERO, visuals.extreme_bg_color);
    let Some(v) = v else {
        p.rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, Color32::from_gray(60)),
            StrokeKind::Inside,
        );
        return;
    };
    let clip_len = 4.0;
    let (len, bar) = if vertical {
        (
            rect.height() - clip_len - 1.0,
            Rect::from_min_max(pos2(rect.min.x, rect.min.y + clip_len + 1.0), rect.max),
        )
    } else {
        (
            rect.width() - clip_len - 1.0,
            Rect::from_min_max(rect.min, pos2(rect.max.x - clip_len - 1.0, rect.max.y)),
        )
    };
    let seg = |from_db: f32, to_db: f32, color: Color32| {
        let level = meter_fraction(v.level_db.max(MIN_DB));
        let a = meter_fraction(from_db);
        let b = meter_fraction(to_db).min(level);
        if b <= a {
            return;
        }
        let r = if vertical {
            Rect::from_min_max(
                pos2(bar.min.x, bar.max.y - b * len),
                pos2(bar.max.x, bar.max.y - a * len),
            )
        } else {
            Rect::from_min_max(
                pos2(bar.min.x + a * len, bar.min.y),
                pos2(bar.min.x + b * len, bar.max.y),
            )
        };
        p.rect_filled(r, CornerRadius::ZERO, color);
    };
    seg(METER_FLOOR_DB, -18.0, Color32::from_rgb(60, 190, 90));
    seg(-18.0, -6.0, Color32::from_rgb(220, 200, 50));
    seg(-6.0, 0.0, Color32::from_rgb(240, 80, 60));
    let h = meter_fraction(v.hold_db);
    if h > 0.0 {
        let c = Stroke::new(1.5, Color32::from_gray(230));
        if vertical {
            p.hline(bar.x_range(), bar.max.y - h * len, c);
        } else {
            p.vline(bar.min.x + h * len, bar.y_range(), c);
        }
    }
    let clip = if vertical {
        Rect::from_min_size(rect.min, vec2(rect.width(), clip_len))
    } else {
        Rect::from_min_max(pos2(rect.max.x - clip_len, rect.min.y), rect.max)
    };
    p.rect_filled(
        clip,
        CornerRadius::ZERO,
        if v.clip {
            Color32::from_rgb(255, 30, 30)
        } else {
            Color32::from_gray(50)
        },
    );
}

/// Adds egui's monospace font (Hack) as the last fallback of the
/// proportional font, which has no arrows: "old → new", "Options → Console",
/// "←/→" draw instead of empty boxes.
fn fallback_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mono = fonts
        .families
        .get(&egui::FontFamily::Monospace)
        .and_then(|f| f.first())
        .cloned();
    if let (Some(mono), Some(prop)) = (
        mono,
        fonts.families.get_mut(&egui::FontFamily::Proportional),
    ) {
        if !prop.contains(&mono) {
            prop.push(mono);
        }
    }
    ctx.set_fonts(fonts);
}

/// The **Include the mix** checkbox of the DAW exports (FR-37).
fn include_mix(ui: &mut egui::Ui, on: &mut bool) {
    ui.checkbox(on, "Include the mix").on_hover_text(
        "Each track's level, pan, mute and polarity from the base mix; in Reaper, \
         section mixes as volume, pan and mute envelopes. Unticked: every track at \
         0 dB, centred, unmuted, with no envelopes.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_and_meter_scale() {
        assert_eq!(
            parse_color("#E5484D"),
            Some(Color32::from_rgb(0xE5, 0x48, 0x4D))
        );
        assert_eq!(parse_color("E5484D"), None);
        assert_eq!(parse_color("#12345"), None);
        for c in PRESET_COLORS {
            assert!(parse_color(c).is_some(), "{c}");
        }
        assert_eq!(meter_fraction(0.0), 1.0);
        assert_eq!(meter_fraction(-60.0), 0.0);
        assert_eq!(meter_fraction(-120.0), 0.0);
        assert_eq!(meter_fraction(-30.0), 0.5);
    }
}
