// SPDX-License-Identifier: GPL-3.0-or-later

//! Play-track lanes (FR-31): segments drawn as waveforms at their placed
//! times (tied segments whose song has not started hatched at the song's
//! planned start), dragged or nudged to move them (←/→ 10 ms, Shift 1 ms),
//! right-click to re-tie, fix, type a time or remove. A locked play track,
//! and every lane while recording, refuses hand edits. The Add audio file
//! dialog converts a file into the show's media folder.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, pos2, Align2, Button, Color32, CornerRadius, FontId, Id, Key, Mesh, Rect, RichText,
    Sense, Stroke, StrokeKind, Ui,
};
use osmt_core::{Anchor, Track};
use osmt_engine::{probe, ChannelChoice, MediaInfo};

use super::OsmtApp;
use crate::controller::{AddMedia, LaneSegment, MediaWave};
use crate::waveforms::wave_height;

/// Nudge steps (FR-31): arrow keys, and with Shift.
const NUDGE_S: f64 = 0.010;
const FINE_NUDGE_S: f64 = 0.001;
/// Placeholder length of a segment whose media length is not known yet.
const UNKNOWN_LEN_S: f64 = 2.0;

/// Audio file extensions offered in the file picker.
pub const MEDIA_EXTENSIONS: [&str; 8] = ["wav", "aif", "aiff", "flac", "mp3", "ogg", "m4a", "aac"];

/// A segment being dragged.
#[derive(Debug, Clone, Copy)]
struct Drag {
    id: u32,
    /// Movement so far, in samples.
    delta: f64,
}

/// The Add audio file dialog.
#[derive(Debug, Clone)]
pub struct AddDialog {
    file: PathBuf,
    info: Result<MediaInfo, String>,
    track: u32,
    tied: bool,
    time_s: f64,
    song: Option<u32>,
    offset_s: f64,
    /// `None`: mono mix; else a 0-based channel.
    channel: Option<usize>,
}

/// Play-lane UI state.
#[derive(Debug, Default)]
pub struct PlayLanes {
    /// The selected segment (nudged with the arrow keys).
    pub selected: Option<u32>,
    drag: Option<Drag>,
    /// The open Add audio file dialog.
    pub add: Option<AddDialog>,
}

impl OsmtApp {
    /// Opens the Add audio file dialog for `file` on play track `track`, as
    /// a fixed segment at `at` (timeline sample) by default.
    pub fn open_add_media(&mut self, file: PathBuf, track: u32, at: u64) {
        let info = probe(&file).map_err(|e| e.to_string());
        let rate = f64::from(self.ctl.timeline_rate().max(1));
        let run = self.ctl.run_start_at(at);
        let song = self
            .ctl
            .setlist()
            .and_then(|l| l.songs.first())
            .map(|s| s.id);
        self.play_lanes.add = Some(AddDialog {
            file,
            info,
            track,
            tied: false,
            time_s: (at.saturating_sub(run)) as f64 / rate,
            song,
            offset_s: 0.0,
            channel: None,
        });
    }

    /// Picks a file, then opens the Add audio file dialog.
    pub(super) fn pick_media(&mut self, track: u32, at: u64) {
        if let Some(p) = rfd::FileDialog::new()
            .add_filter("Audio", &MEDIA_EXTENSIONS)
            .pick_file()
        {
            self.open_add_media(p, track, at);
        }
    }

    /// Lane-header controls of a play track: P badge, lock, add audio.
    pub(super) fn play_header_controls(&mut self, ui: &mut Ui, t: &Track, recording: bool) {
        ui.label(
            RichText::new("P")
                .strong()
                .color(Color32::WHITE)
                .background_color(Color32::from_rgb(40, 110, 190)),
        )
        .on_hover_text("Play track: plays its segments to its channel; never recorded (FR-31)");
        let (text, tip) = if t.locked {
            (
                "🔒",
                "Locked: segments cannot be moved by hand. Click to unlock.",
            )
        } else {
            ("🔓", "Unlocked: segments can be moved. Click to lock.")
        };
        if ui
            .add(Button::new(text).selected(t.locked))
            .on_hover_text(tip)
            .clicked()
        {
            let r = self.ctl.set_track_locked(t.id, !t.locked);
            self.report(r);
        }
        let print_tip = if t.print {
            "Printing: while recording, what this track sends is written to a file in each take (FR-33). Click to stop printing."
        } else {
            "Print: while recording, write what this track sends to a file in each take, for the DAW and export (FR-33)."
        };
        let print_text = if t.print && recording {
            RichText::new("PRINT")
                .color(Color32::from_rgb(255, 90, 90))
                .strong()
        } else {
            RichText::new("Print")
        };
        if ui
            .add_enabled(!recording, Button::new(print_text).selected(t.print))
            .on_hover_text(print_tip)
            .on_disabled_hover_text(print_tip)
            .clicked()
        {
            let r = self.ctl.set_track_print(t.id, !t.print);
            self.report(r);
        }
        let can_add = !recording && !t.locked;
        if ui
            .add_enabled(can_add, Button::new("+ Audio"))
            .on_hover_text("Add an audio file to this play track (or drop one on the lane)")
            .on_disabled_hover_text("Unlock the track (and stop recording) to add audio")
            .clicked()
        {
            let at = self.ctl.position();
            self.pick_media(t.id, at);
        }
    }

    /// A segment's timeline span `[start, end)` and the file sample at its
    /// start.
    fn segment_span(&self, s: &LaneSegment) -> (u64, u64) {
        let rate = f64::from(self.ctl.timeline_rate());
        let len = self
            .ctl
            .media_len(&s.file)
            .unwrap_or((UNKNOWN_LEN_S * rate) as u64);
        let mut end = s.at + len.saturating_sub(s.skip);
        if let Some(e) = s.end {
            end = end.min(e);
        }
        (s.at, end.max(s.at + 1))
    }

    /// Draws a play track's segments in `wave`.
    pub(super) fn draw_play_segments(
        &self,
        ui: &Ui,
        wave: Rect,
        t: &Track,
        color: Option<Color32>,
    ) {
        let p = ui.painter_at(wave);
        let base = color.unwrap_or(Color32::from_rgb(90, 150, 220));
        let mid = wave.center().y;
        let half = wave.height() * 0.38;
        let rate = f64::from(self.ctl.timeline_rate().max(1));
        for s in self.ctl.lane_segments(t.id) {
            let drag = self
                .play_lanes
                .drag
                .filter(|d| d.id == s.id)
                .map_or(0.0, |d| d.delta);
            let (a, b) = self.segment_span(&s);
            let xa = wave.min.x + self.view.x_of(a as f64 + drag);
            let xb = wave.min.x + self.view.x_of(b as f64 + drag);
            if xb < wave.min.x || xa > wave.max.x {
                continue;
            }
            let r = Rect::from_min_max(pos2(xa, wave.min.y + 2.0), pos2(xb, wave.max.y - 2.0));
            let fill = if s.provisional {
                base.gamma_multiply(0.10)
            } else {
                base.gamma_multiply(0.22)
            };
            p.rect_filled(r, CornerRadius::same(3), fill);
            if s.provisional {
                // Hatched: waiting for its song to start.
                let mut x = r.min.x - r.height();
                while x < r.max.x {
                    let from = pos2(x.max(r.min.x), r.max.y - (x.max(r.min.x) - x));
                    let to_x = (x + r.height()).min(r.max.x);
                    let to = pos2(to_x, r.max.y - (to_x - x));
                    p.line_segment([from, to], Stroke::new(1.0, base.gamma_multiply(0.35)));
                    x += 8.0;
                }
            }
            // Waveform from the media's peaks.
            if let Some(MediaWave::Ready(peaks, _)) = self.ctl.media_wave(&s.file) {
                let mut mesh = Mesh::default();
                let color = base.gamma_multiply(if s.provisional { 0.45 } else { 0.85 });
                let mut x = xa.max(wave.min.x).floor();
                let right = xb.min(wave.max.x);
                while x < right {
                    let px = f64::from(x - wave.min.x);
                    let t0 = self.view.start + px * self.view.samples_per_px - drag;
                    let t1 = t0 + self.view.samples_per_px;
                    let f0 = (t0 - a as f64).max(0.0) as u64 + s.skip;
                    let f1 = (t1 - a as f64).max(0.0) as u64 + s.skip;
                    if f1 > f0 {
                        if let Some(mm) = peaks.query(f0, f1) {
                            let top = mid - wave_height(mm.max) * half;
                            let bot = (mid - wave_height(mm.min) * half).max(top + 1.0);
                            mesh.add_colored_rect(
                                Rect::from_min_max(pos2(x, top), pos2(x + 1.0, bot)),
                                color,
                            );
                        }
                    }
                    x += 1.0;
                }
                p.add(mesh);
            }
            let selected = self.play_lanes.selected == Some(s.id);
            p.rect_stroke(
                r,
                CornerRadius::same(3),
                Stroke::new(
                    if selected { 2.0 } else { 1.0 },
                    if selected {
                        Color32::WHITE
                    } else {
                        base.gamma_multiply(0.7)
                    },
                ),
                StrokeKind::Inside,
            );
            let label = segment_label(&self.ctl, s.id, rate);
            p.text(
                pos2(xa.max(wave.min.x) + 4.0, r.min.y + 2.0),
                Align2::LEFT_TOP,
                label,
                FontId::proportional(11.0),
                Color32::from_gray(220),
            );
            if let Some(MediaWave::Failed(e)) = self.ctl.media_wave(&s.file) {
                p.text(
                    pos2(xa.max(wave.min.x) + 4.0, r.max.y - 2.0),
                    Align2::LEFT_BOTTOM,
                    format!("missing: {e}"),
                    FontId::proportional(11.0),
                    Color32::from_rgb(240, 120, 90),
                );
            }
        }
    }

    /// Mouse on a play lane's segments: select, drag to move, right-click
    /// menu; files dropped on the lane open the Add audio file dialog.
    pub(super) fn play_segment_input(
        &mut self,
        ui: &mut Ui,
        wave: Rect,
        t: &Track,
        recording: bool,
    ) {
        let editable = !recording && !t.locked;
        let rate = f64::from(self.ctl.timeline_rate().max(1));
        // Files dropped on this lane.
        let dropped = ui.input(|i| {
            let over = i.pointer.hover_pos().is_some_and(|p| wave.contains(p));
            if over {
                i.raw
                    .dropped_files
                    .first()
                    .map(|f| f.path().to_path_buf())
                    .filter(|p| !p.as_os_str().is_empty())
            } else {
                None
            }
        });
        if let Some(path) = dropped {
            if editable {
                let x = ui
                    .input(|i| i.pointer.hover_pos())
                    .map_or(0.0, |p| p.x - wave.min.x);
                let at = self.view.sample_at(x);
                self.open_add_media(path, t.id, at);
            } else {
                self.ctl.warn(format!(
                    "{} is locked (or recording): unlock it to add audio.",
                    t.name
                ));
            }
        }

        for s in self.ctl.lane_segments(t.id) {
            let (a, b) = self.segment_span(&s);
            let drag = self
                .play_lanes
                .drag
                .filter(|d| d.id == s.id)
                .map_or(0.0, |d| d.delta);
            let xa = wave.min.x + self.view.x_of(a as f64 + drag);
            let xb = wave.min.x + self.view.x_of(b as f64 + drag);
            let r = Rect::from_min_max(pos2(xa, wave.min.y), pos2(xb, wave.max.y)).intersect(wave);
            if r.width() <= 0.0 {
                continue;
            }
            let sense = if editable {
                Sense::click_and_drag()
            } else {
                Sense::click()
            };
            let resp = ui.interact(r, Id::unique(("segment", t.id, s.id, a)), sense);
            let Some(seg) = self.ctl.show().segment(s.id).cloned() else {
                continue;
            };
            if resp.clicked() || resp.drag_started() {
                self.play_lanes.selected = Some(s.id);
            }
            if editable && resp.dragged() {
                let d = self.play_lanes.drag.get_or_insert(Drag {
                    id: s.id,
                    delta: 0.0,
                });
                if d.id == s.id {
                    d.delta += f64::from(resp.drag_delta().x) * self.view.samples_per_px;
                }
            }
            if let Some(d) = self.play_lanes.drag.filter(|d| d.id == s.id) {
                let now = seg.anchor.shifted(d.delta / rate);
                resp.clone()
                    .on_hover_text_at_pointer(anchor_change(&seg.anchor, &now));
                if resp.drag_stopped() {
                    self.play_lanes.drag = None;
                    let r = self.ctl.set_segment_anchor(s.id, now);
                    self.report(r);
                }
            } else if !editable {
                resp.clone().on_hover_text(if recording {
                    "Segments are locked while recording"
                } else {
                    "Locked: unlock the track to move its segments"
                });
            } else {
                resp.clone().on_hover_text(format!(
                    "{}: drag to move, ←/→ to nudge (Shift: 1 ms), right-click for more",
                    seg.display_name()
                ));
            }
            resp.context_menu(|ui| self.segment_menu(ui, &seg, a, editable, rate));
        }
    }

    fn segment_menu(
        &mut self,
        ui: &mut Ui,
        seg: &osmt_core::Segment,
        at: u64,
        editable: bool,
        rate: f64,
    ) {
        ui.label(RichText::new(seg.display_name()).strong());
        if !editable {
            ui.weak("Locked (unlock the track, and stop recording, to edit)");
            return;
        }
        // Type the time or offset.
        let mut changed = None;
        match seg.anchor {
            Anchor::Fixed { time_s } => {
                let mut v = time_s;
                ui.horizontal(|ui| {
                    ui.label("Time from record start");
                    if ui
                        .add(
                            egui::DragValue::new(&mut v)
                                .speed(0.001)
                                .suffix(" s")
                                .max_decimals(4),
                        )
                        .changed()
                    {
                        changed = Some(Anchor::Fixed { time_s: v });
                    }
                });
                if let Some(songs) = self.ctl.setlist().map(|l| l.songs.clone()) {
                    ui.menu_button("Tie to song", |ui| {
                        for s in songs {
                            if ui.button(&s.name).clicked() {
                                changed = Some(Anchor::Tied {
                                    song: s.id,
                                    offset_s: 0.0,
                                });
                                ui.close();
                            }
                        }
                    });
                }
            }
            Anchor::Tied { song, offset_s } => {
                let mut v = offset_s;
                ui.horizontal(|ui| {
                    ui.label("Offset from the song start");
                    if ui
                        .add(
                            egui::DragValue::new(&mut v)
                                .speed(0.001)
                                .suffix(" s")
                                .max_decimals(4),
                        )
                        .changed()
                    {
                        changed = Some(Anchor::Tied { song, offset_s: v });
                    }
                });
                if let Some(songs) = self.ctl.setlist().map(|l| l.songs.clone()) {
                    ui.menu_button("Tie to another song", |ui| {
                        for s in songs.iter().filter(|s| s.id != song) {
                            if ui.button(&s.name).clicked() {
                                changed = Some(Anchor::Tied {
                                    song: s.id,
                                    offset_s,
                                });
                                ui.close();
                            }
                        }
                    });
                }
                if ui
                    .button("Make fixed here")
                    .on_hover_text("Plays at this time from every record start")
                    .clicked()
                {
                    let run = self.ctl.run_start_at(at);
                    changed = Some(Anchor::Fixed {
                        time_s: at.saturating_sub(run) as f64 / rate,
                    });
                    ui.close();
                }
            }
        }
        if let Some(a) = changed {
            let r = self.ctl.set_segment_anchor(seg.id, a);
            self.report(r);
        }
        ui.separator();
        if ui
            .button("Remove segment")
            .on_hover_text("The media file is kept")
            .clicked()
        {
            let r = self.ctl.remove_segment(seg.id);
            self.report(r);
            if self.play_lanes.selected == Some(seg.id) {
                self.play_lanes.selected = None;
            }
            ui.close();
        }
    }

    /// ←/→ nudge the selected segment by 10 ms (Shift: 1 ms).
    pub(super) fn play_hotkeys(&mut self, ctx: &egui::Context) {
        let Some(id) = self.play_lanes.selected else {
            return;
        };
        let Some(seg) = self.ctl.show().segment(id).cloned() else {
            self.play_lanes.selected = None;
            return;
        };
        let mut delta = 0.0;
        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::SHIFT, Key::ArrowLeft) {
                delta -= FINE_NUDGE_S;
            }
            if i.consume_key(egui::Modifiers::SHIFT, Key::ArrowRight) {
                delta += FINE_NUDGE_S;
            }
            if i.consume_key(egui::Modifiers::NONE, Key::ArrowLeft) {
                delta -= NUDGE_S;
            }
            if i.consume_key(egui::Modifiers::NONE, Key::ArrowRight) {
                delta += NUDGE_S;
            }
        });
        if delta != 0.0 {
            let now = seg.anchor.shifted(delta);
            match self.ctl.set_segment_anchor(id, now) {
                Ok(()) => self.ctl.info(format!(
                    "{}: {}",
                    seg.display_name(),
                    anchor_change(&seg.anchor, &now)
                )),
                Err(e) => self.report(Err(e)),
            }
        }
    }

    /// The media-not-found banner above the lanes, with Locate.
    pub(super) fn missing_media_banner(&mut self, ui: &mut Ui) {
        let n = self.ctl.missing_media().len();
        if n == 0 {
            return;
        }
        ui.horizontal(|ui| {
            ui.colored_label(
                Color32::from_rgb(240, 160, 40),
                format!("⚠ {n} play-track media file(s) not found: they play as silence."),
            );
            if ui
                .button("Locate media folder…")
                .on_hover_text("Choose the folder that holds the show's \"… Media\" folder")
                .clicked()
            {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.ctl.locate_media(&dir);
                }
            }
        });
    }

    /// The Add audio file window.
    pub(super) fn add_media_window(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.play_lanes.add.take() else {
            return;
        };
        let mut open = true;
        let mut cancel = false;
        let mut done = false;
        let mut save_first = false;
        egui::Window::new("Add audio file")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(RichText::new(file_name(&d.file)).strong());
                match &d.info {
                    Ok(info) => {
                        let len = info.frames.map_or_else(
                            || "length unknown".to_owned(),
                            |n| format!("{:.1} s", n as f64 / f64::from(info.sample_rate.max(1))),
                        );
                        ui.weak(format!(
                            "{} channel(s), {} Hz, {len}. Converted to mono 32-bit float at {} Hz in the show's media folder.",
                            info.channels,
                            info.sample_rate,
                            self.ctl.show().sample_rate
                        ));
                    }
                    Err(e) => {
                        ui.colored_label(Color32::from_rgb(255, 90, 90), format!("Cannot read it: {e}"));
                    }
                }
                ui.separator();
                let plays: Vec<(u32, String)> = self
                    .ctl
                    .show()
                    .tracks()
                    .iter()
                    .filter(|t| t.is_play())
                    .map(|t| (t.id, t.name.clone()))
                    .collect();
                ui.horizontal(|ui| {
                    ui.label("Play track");
                    let current = plays
                        .iter()
                        .find(|(id, _)| *id == d.track)
                        .map_or("?", |(_, n)| n.as_str())
                        .to_owned();
                    egui::ComboBox::from_id_salt("add-media-track")
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            for (id, name) in &plays {
                                ui.selectable_value(&mut d.track, *id, name);
                            }
                        });
                });
                let songs = self.ctl.setlist().map(|l| l.songs.clone()).unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.radio_value(&mut d.tied, false, "Fixed");
                    ui.add_enabled_ui(!d.tied, |ui| {
                        ui.add(
                            egui::DragValue::new(&mut d.time_s)
                                .speed(0.01)
                                .range(0.0..=86_400.0)
                                .suffix(" s from the record start"),
                        );
                    });
                });
                ui.horizontal(|ui| {
                    ui.add_enabled(!songs.is_empty(), egui::RadioButton::new(d.tied, "Tied to"))
                        .on_disabled_hover_text("Add songs to the setlist first")
                        .clicked()
                        .then(|| d.tied = true);
                    ui.add_enabled_ui(d.tied, |ui| {
                        let current = d
                            .song
                            .and_then(|id| songs.iter().find(|s| s.id == id))
                            .map_or("?", |s| s.name.as_str())
                            .to_owned();
                        egui::ComboBox::from_id_salt("add-media-song")
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                for s in &songs {
                                    ui.selectable_value(&mut d.song, Some(s.id), &s.name);
                                }
                            });
                        ui.add(
                            egui::DragValue::new(&mut d.offset_s)
                                .speed(0.01)
                                .prefix("offset ")
                                .suffix(" s"),
                        );
                    });
                });
                let channels = d.info.as_ref().map_or(0, |i| i.channels);
                if channels > 1 {
                    ui.horizontal(|ui| {
                        ui.label("Channels");
                        let text = d.channel.map_or("Mix to mono".to_owned(), |c| format!("Channel {}", c + 1));
                        egui::ComboBox::from_id_salt("add-media-channel")
                            .selected_text(text)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut d.channel, None, "Mix to mono");
                                for c in 0..channels {
                                    ui.selectable_value(&mut d.channel, Some(c), format!("Channel {}", c + 1));
                                }
                            });
                    });
                }
                ui.separator();
                let unsaved = self.ctl.show_path().is_none();
                if unsaved {
                    ui.colored_label(
                        Color32::from_rgb(240, 160, 40),
                        "Save the show first: its media folder goes next to the show file.",
                    );
                }
                ui.horizontal(|ui| {
                    if unsaved {
                        if ui.button("Save show…").clicked() {
                            save_first = true;
                        }
                    } else {
                        let ok = d.info.is_ok() && (!d.tied || d.song.is_some());
                        if ui.add_enabled(ok, Button::new("Add")).clicked() {
                            done = true;
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if save_first {
            self.save_show(true);
        }
        if done {
            let anchor = match (d.tied, d.song) {
                (true, Some(song)) => Anchor::Tied {
                    song,
                    offset_s: d.offset_s,
                },
                _ => Anchor::Fixed { time_s: d.time_s },
            };
            let add = AddMedia {
                track_id: d.track,
                anchor,
                channels: d
                    .channel
                    .map_or(ChannelChoice::MonoMix, ChannelChoice::Channel),
            };
            let r = self.ctl.add_media(&d.file, add);
            self.report(r);
            return;
        }
        if open && !cancel {
            self.play_lanes.add = Some(d);
        }
    }

    /// Conversion progress in the status bar.
    pub(super) fn media_progress(&mut self, ui: &mut Ui) {
        let Some((name, frac)) = self.ctl.media_progress() else {
            return;
        };
        let text = format!("Converting {name}");
        let bar = match frac {
            Some(f) => egui::ProgressBar::new(f).text(format!("{text} {:.0} %", f * 100.0)),
            None => egui::ProgressBar::new(0.0).animate(true).text(text),
        };
        ui.add(bar.desired_width(200.0));
        if ui.small_button("Cancel").clicked() {
            self.ctl.cancel_media();
        }
        ui.separator();
    }

    /// Play-track counters for the transport (NFR-11).
    pub(super) fn play_counters(&self, ui: &mut Ui) {
        let Some((under, limited)) = self.ctl.play_counters() else {
            return;
        };
        if under > 0 {
            ui.colored_label(
                Color32::from_rgb(240, 140, 40),
                format!("Play underruns: {under}"),
            )
            .on_hover_text("Play-track samples output as silence because the media reader fell behind. Recording is not affected.");
        }
        if limited > 0 {
            ui.colored_label(
                Color32::from_rgb(240, 140, 40),
                format!("Play limited: {limited}"),
            )
            .on_hover_text("Play-track samples limited to full scale: overlapping segments, or play tracks sharing a channel, clipped.");
        }
    }
}

/// "Intro Stem: tied to Opener +0.120 s" etc. for a segment label.
fn segment_label(ctl: &crate::controller::Controller, id: u32, rate: f64) -> String {
    let _ = rate;
    let Some(s) = ctl.show().segment(id) else {
        return String::new();
    };
    match s.anchor {
        Anchor::Fixed { time_s } => format!("{}  @ {:.3} s", s.display_name(), time_s),
        Anchor::Tied { song, offset_s } => {
            let name = ctl
                .setlist()
                .and_then(|l| l.song(song))
                .map_or_else(|| format!("song {song}"), |s| s.name.clone());
            format!("{}  {name} {offset_s:+.3} s", s.display_name())
        }
    }
}

/// "offset +0.120 s (was +0.000 s)" or "at 12.345 s (was 12.000 s)".
fn anchor_change(was: &Anchor, now: &Anchor) -> String {
    match (was, now) {
        (Anchor::Tied { offset_s: a, .. }, Anchor::Tied { offset_s: b, .. }) => {
            format!("offset {b:+.3} s (was {a:+.3} s)")
        }
        (Anchor::Fixed { time_s: a }, Anchor::Fixed { time_s: b }) => {
            format!("at {b:.3} s (was {a:.3} s)")
        }
        _ => String::new(),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}
