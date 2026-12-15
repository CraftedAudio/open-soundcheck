// SPDX-License-Identifier: GPL-3.0-or-later

//! The Mixer view (FR-38, v0.6): one strip per track in lane order with its
//! mix level, pan, mix mute, mix polarity, solo and a post-fader meter,
//! play tracks' send level (FR-34), and a master strip. The mix feeds only
//! the stereo mix (FR-39); it never changes the device outputs or a file.

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Button, Color32, CornerRadius, FontId, Id, Layout, Rect,
    RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui,
};
use osmt_core::{Track, MAX_MIX_DB, MAX_SEND_DB, MIN_SEND_DB, MIX_OFF_DB};
use osmt_engine::MeterValue;

use super::{draw_meter, paint_fade, parse_color, Fade, OsmtApp};
use crate::controller::MixSection;
use crate::selection::Click;

const STRIP_W: f32 = 74.0;
/// Fader length range; the faders use the view's height.
const FADER_H: std::ops::RangeInclusive<f32> = 160.0..=480.0;
/// Fader cap size: console-like, tall enough to grab without looking.
const CAP_W: f32 = 30.0;
const CAP_H: f32 = 38.0;
const MUTE_ON: Color32 = Color32::from_rgb(200, 140, 30);
const SOLO_ON: Color32 = Color32::from_rgb(40, 150, 60);
const INVERT_ON: Color32 = Color32::from_rgb(150, 70, 200);
const SEND_SET: Color32 = Color32::from_rgb(230, 170, 40);
const STRIP_ON: Color32 = Color32::from_rgb(60, 110, 170);

/// Fader travel (0 = bottom, 1 = top) against dB, console-like: half the
/// travel covers the top 20 dB, so the region around 0 dB is fine.
const FADER_POINTS: [(f32, f64); 6] = [
    (0.0, MIX_OFF_DB),
    (0.05, -60.0),
    (0.25, -30.0),
    (0.5, -10.0),
    (0.75, 0.0),
    (1.0, MAX_MIX_DB),
];

/// A fader position (0..=1) for a level in dB.
pub fn db_to_fader(db: f64) -> f32 {
    let db = db.clamp(MIX_OFF_DB, MAX_MIX_DB);
    for w in FADER_POINTS.windows(2) {
        let ((p0, d0), (p1, d1)) = (w[0], w[1]);
        if db <= d1 {
            return p0 + (p1 - p0) * ((db - d0) / (d1 - d0)) as f32;
        }
    }
    1.0
}

/// The level in dB at a fader position (0..=1).
pub fn fader_to_db(pos: f32) -> f64 {
    let pos = pos.clamp(0.0, 1.0);
    for w in FADER_POINTS.windows(2) {
        let ((p0, d0), (p1, d1)) = (w[0], w[1]);
        if pos <= p1 {
            return d0 + (d1 - d0) * f64::from((pos - p0) / (p1 - p0));
        }
    }
    MAX_MIX_DB
}

/// A level as shown on a strip: "off" or a signed value.
pub fn level_text(db: f64) -> String {
    if db <= MIX_OFF_DB {
        "off".into()
    } else {
        format!("{db:+.1}")
    }
}

/// A pan as shown on a strip: "C", "L30" or "R100".
pub fn pan_text(pan: f64) -> String {
    let p = (pan * 100.0).round() as i32;
    match p {
        0 => "C".into(),
        p if p < 0 => format!("L{}", -p),
        p => format!("R{p}"),
    }
}

/// What a fader did this frame.
enum FaderEdit {
    /// Moved to this level (dragged or typed).
    To(f64),
    /// Reset to 0 dB (double-click).
    Reset,
}

impl OsmtApp {
    /// The Mixer view (FR-38).
    pub(super) fn mixer(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label("Mix for the stereo mix only: it never changes the device outputs, the recording or any file.");
            if ui.button("Reset clips").clicked() {
                self.ctl.reset_clips();
            }
            ui.separator();
            self.stereo_switch(ui);
            ui.separator();
            let target = self.ctl.mixer_grab_target();
            if ui
                .button("Grab mix")
                .on_hover_text(format!(
                    "Read every input channel's fader, mute and pan from the console (FR-41) into {}, with a preview. Read-only: nothing on the console changes.",
                    self.ctl.grab_target_text(target)
                ))
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.start_grab(&ctx, target);
            }
        });
        self.section_bar(ui);
        ui.separator();
        // The strips show the mix in effect: the base mix or the current
        // section's (FR-40).
        let tracks: Vec<Track> = self
            .ctl
            .show()
            .lanes()
            .into_iter()
            .map(|t| {
                let mut t = t.clone();
                *t.mix = self.ctl.track_mix(&t);
                t
            })
            .collect();
        let master_w = STRIP_W + 30.0;
        // Everything on a strip but the fader takes about 275 points.
        let fader_h = (ui.available_height() - 295.0).clamp(*FADER_H.start(), *FADER_H.end());
        ui.horizontal_top(|ui| {
            let w = (ui.available_width() - master_w - 12.0).max(STRIP_W);
            ui.allocate_ui(vec2(w, ui.available_height()), |ui| {
                ScrollArea::horizontal()
                    .id_salt("mixer-strips")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            for t in &tracks {
                                self.mixer_strip(ui, t, fader_h);
                            }
                        });
                    });
            });
            ui.separator();
            self.master_strip(ui, fader_h);
        });
    }

    /// Section mixes (FR-40): the switch, the section the mixer edits and
    /// its song, and **Save to song**.
    fn section_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let mut on = self.ctl.section_mixes();
            if ui
                .checkbox(&mut on, "Section mixes")
                .on_hover_text(
                    "A mix per song or marker section (FR-40): mixer changes go to the current section, and playback switches mix at each marker. Off: one mix everywhere.",
                )
                .changed()
            {
                self.ctl.set_section_mixes(on);
            }
            let text = match self.ctl.mix_section() {
                MixSection::Off => return,
                MixSection::Base => "Editing: the base mix (before the first marker)".to_owned(),
                MixSection::Marker { name, own, .. } => {
                    let song = self
                        .ctl
                        .section_song()
                        .map(|s| format!(" · song \"{}\"", s.name))
                        .unwrap_or_default();
                    let from = if own {
                        ""
                    } else {
                        " (no mix of its own yet: continues the one before)"
                    };
                    format!("Editing section \"{name}\"{song}{from}")
                }
            };
            ui.separator();
            ui.label(RichText::new(text).strong());
            if self.ctl.section_song().is_some() {
                let r = ui
                    .add_enabled(self.ctl.can_save_to_song(), Button::new("Save to song"))
                    .on_hover_text(
                        "Copy this section's mix to its setlist song, so the next show starts from it (the show only, never the recording)",
                    );
                if r.clicked() {
                    let res = self.ctl.save_section_to_song();
                    self.report(res);
                }
            }
        });
    }

    /// The tracks a strip control applies to: the selection when `t` is in
    /// it, else `t` alone.
    fn strip_targets(&self, t: &Track) -> Vec<u32> {
        if self.selection.contains(t.id) {
            self.selection.ids()
        } else {
            vec![t.id]
        }
    }

    fn mixer_strip(&mut self, ui: &mut Ui, t: &Track, fader_h: f32) {
        let v = ui.visuals().clone();
        let selected = self.selection.contains(t.id);
        let available = self.ctl.is_available(t);
        let targets = self.strip_targets(t);
        let group = targets.len() > 1;
        let number = self.ctl.show().position(t.id).unwrap_or(0);
        let frame = egui::Frame::new()
            .fill(if selected {
                v.selection.bg_fill.gamma_multiply(0.35)
            } else {
                v.faint_bg_color
            })
            .corner_radius(CornerRadius::same(3))
            .inner_margin(egui::Margin::symmetric(3, 4));
        frame.show(ui, |ui| {
            ui.set_width(STRIP_W - 6.0);
            ui.spacing_mut().item_spacing = vec2(2.0, 3.0);
            ui.spacing_mut().button_padding = vec2(3.0, 1.0);
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                // Header: color, number, name and channel; click selects.
                let (head, resp) = ui.allocate_exact_size(vec2(STRIP_W - 6.0, 40.0), Sense::click());
                let p = ui.painter_at(head);
                if let Some(c) = t.color.as_deref().and_then(parse_color) {
                    paint_fade(&p, head, c, 0.35, Fade::TopToBottom);
                    p.rect_filled(
                        Rect::from_min_size(head.min, vec2(head.width(), 4.0)),
                        CornerRadius::ZERO,
                        c,
                    );
                }
                let name: String = t.name.chars().take(10).collect();
                p.text(
                    pos2(head.center().x, head.min.y + 6.0),
                    Align2::CENTER_TOP,
                    format!("{number} {name}"),
                    FontId::proportional(11.0),
                    if available {
                        v.strong_text_color()
                    } else {
                        v.weak_text_color()
                    },
                );
                p.text(
                    pos2(head.center().x, head.min.y + 22.0),
                    Align2::CENTER_TOP,
                    if t.is_play() {
                        format!("▶ ch {}", t.channel)
                    } else {
                        format!("ch {}", t.channel)
                    },
                    FontId::monospace(10.0),
                    v.text_color(),
                );
                if resp
                    .on_hover_text(format!(
                        "{} · channel {}{} · click to select",
                        t.name,
                        t.channel,
                        if available { "" } else { " · unavailable" }
                    ))
                    .clicked()
                {
                    let m = ui.input(|i| i.modifiers);
                    let lanes = self.ctl.show().lane_ids();
                    self.selection.click(t.id, Click::from_modifiers(&m), &lanes);
                }

                // Send level (play tracks only, FR-34): what the console gets.
                if t.is_play() {
                    self.send_control(ui, t, &targets);
                } else {
                    ui.add_space(ui.spacing().interact_size.y + 3.0);
                }

                // Pan.
                let mut pan = t.mix.pan * 100.0;
                let r = ui
                    .add_sized(
                        vec2(STRIP_W - 10.0, 14.0),
                        egui::Slider::new(&mut pan, -100.0..=100.0).show_value(false),
                    )
                    .on_hover_text("Pan in the stereo mix (constant power, −3 dB at the centre); double-click to centre");
                let reset = r.double_clicked();
                if r.changed() || reset {
                    let pan = if reset { 0.0 } else { pan / 100.0 };
                    let res = self.ctl.set_pan(&targets, pan);
                    self.report(res);
                }
                ui.label(RichText::new(pan_text(t.mix.pan)).monospace().small());

                // Mix mute, mix polarity, solo.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let m = ui
                        .add(toggle("M", t.mix.mute, MUTE_ON, &v))
                        .on_hover_text("Mute in the mix (the stereo mix only; the lane M mutes what is playing)");
                    if m.clicked() {
                        let res = self.ctl.set_mix_mute(&targets, !t.mix.mute);
                        self.report(res);
                    }
                    let i = ui
                        .add(toggle("Ø", t.mix.invert, INVERT_ON, &v))
                        .on_hover_text("Polarity in the mix (the stereo mix only)");
                    if i.clicked() {
                        let res = self.ctl.set_mix_invert(&targets, !t.mix.invert);
                        self.report(res);
                    }
                    let s = ui
                        .add(toggle("S", t.solo, SOLO_ON, &v))
                        .on_hover_text("Solo (the same as the lane S)");
                    if s.clicked() {
                        self.ctl.set_solo(t.id, !t.solo);
                    }
                });

                // Channel strip (FR-48): opens the editor; right-click
                // for the type, copy, paste and reset.
                self.strip_button(ui, t, &targets);

                // Fader and post-fader meter.
                let meter = if available && !t.mix.mute {
                    self.ctl
                        .track_meter(t)
                        .and_then(|m| post_fader(m, t.mix.level_db))
                } else {
                    None
                };
                let hover = if group {
                    format!(
                        "Mix level for the {} selected tracks: they move together and keep their offsets. Shift drags finely, double-click for 0 dB.",
                        targets.len()
                    )
                } else {
                    "Mix level (the stereo mix only). Shift drags finely, double-click for 0 dB."
                        .to_owned()
                };
                let edit = fader(
                    ui,
                    Id::unique(("mix-fader", t.id)),
                    t.mix.level_db,
                    &[meter],
                    &v,
                    &hover,
                    fader_h,
                );
                self.apply_fader(edit, t, &targets);

                // Typed value.
                let mut db = t.mix.level_db;
                let r = ui.add(
                    super::number_field(&mut db)
                        .range(MIX_OFF_DB..=MAX_MIX_DB)
                        .speed(0.1)
                        .custom_formatter(|x, _| level_text(x))
                        .custom_parser(|s| {
                            let s = s.trim();
                            if s.eq_ignore_ascii_case("off") {
                                Some(MIX_OFF_DB)
                            } else {
                                s.trim_end_matches("dB").trim().parse().ok()
                            }
                        }),
                );
                if r.changed() {
                    self.apply_fader(Some(FaderEdit::To(db)), t, &targets);
                }
            });
        });
    }

    /// A track's strip button (FR-48): its strip type, lit while on.
    fn strip_button(&mut self, ui: &mut Ui, t: &Track, targets: &[u32]) {
        let kind = self.ctl.strip_choice(t.id);
        let stored = self.ctl.track_strip(t.id).is_some();
        let text = super::strip_editor::strip_button_text(kind, stored);
        let editing = self.strip_editor.track() == Some(t.id);
        let r = ui
            .add_sized(
                vec2(STRIP_W - 10.0, 18.0),
                Button::new(RichText::new(text).small().strong())
                    .selected(editing)
                    .fill(if kind.is_some() {
                        STRIP_ON
                    } else {
                        ui.visuals().widgets.inactive.weak_bg_fill
                    }),
            )
            .on_hover_text(match kind {
                Some(k) => format!("{} strip in the stereo mix and bounces: click to edit, right-click for the type, copy, paste and reset", k.label()),
                None if stored => "Strip Off, its settings kept: click to edit, right-click for the type, copy, paste and reset".to_owned(),
                None => "No strip: click to open the strip editor, right-click for the type".to_owned(),
            });
        if r.clicked() {
            self.strip_editor.open(t.id);
        }
        let id = t.id;
        r.context_menu(|ui| {
            self.strip_actions(ui, id, targets);
            if ui.button("Edit…").clicked() {
                self.strip_editor.open(id);
                ui.close();
            }
        });
    }

    fn apply_fader(&mut self, edit: Option<FaderEdit>, t: &Track, targets: &[u32]) {
        let res = match edit {
            None => return,
            Some(FaderEdit::Reset) => self.ctl.set_mix_level(targets, 0.0),
            Some(FaderEdit::To(db)) if targets.len() > 1 => {
                self.ctl.move_mix_level(targets, db - t.mix.level_db)
            }
            Some(FaderEdit::To(db)) => self.ctl.set_mix_level(targets, db),
        };
        self.report(res);
    }

    /// A play track's send level (FR-34), for `targets` (play tracks among
    /// them; record tracks stay at unity). A level other than 0 dB stands
    /// out.
    pub(super) fn send_control(&mut self, ui: &mut Ui, t: &Track, targets: &[u32]) {
        let mut db = t.send_db;
        let r = ui
            .add(
                super::number_field(&mut db)
                    .range(MIN_SEND_DB..=MAX_SEND_DB)
                    .speed(0.1)
                    .fixed_decimals(1)
                    .prefix("send ")
                    .suffix(" dB"),
            )
            .on_hover_text(if targets.len() > 1 {
                format!(
                    "Send level for the selected play tracks: what the console gets on their outputs (FR-34). Never taken from the console. Double-click to type, right-click for 0 dB ({} selected)",
                    targets.len()
                )
            } else {
                "Send level: what the console gets on this play track's output (FR-34). Never taken from the console. Double-click to type, right-click for 0 dB".to_owned()
            });
        if t.send_db != 0.0 {
            ui.painter().rect_stroke(
                r.rect.expand(1.0),
                3.0,
                Stroke::new(1.0, SEND_SET),
                StrokeKind::Outside,
            );
        }
        let reset = r.secondary_clicked();
        if r.changed() || reset {
            let db = if reset { 0.0 } else { db };
            let res = self.ctl.set_send(targets, db);
            self.report(res);
        }
    }

    fn master_strip(&mut self, ui: &mut Ui, fader_h: f32) {
        let v = ui.visuals().clone();
        ui.vertical(|ui| {
            ui.set_width(STRIP_W + 20.0);
            ui.spacing_mut().item_spacing = vec2(2.0, 3.0);
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                ui.add_space(4.0);
                ui.strong("Master");
                ui.label(RichText::new("stereo mix").small().weak());
                ui.add_space(ui.spacing().interact_size.y + 30.0);
                let master = self.ctl.show().stereo_mix().master_db;
                let hover = "Stereo mix master level; a safety limiter follows it. Shift drags finely, double-click for 0 dB.";
                let meters = self.ctl.stereo_meters();
                match fader(
                    ui,
                    Id::unique("mix-master"),
                    master,
                    &[meters.map(|m| m[0]), meters.map(|m| m[1])],
                    &v,
                    hover,
                    fader_h,
                ) {
                    Some(FaderEdit::To(db)) => self.ctl.set_master_db(db),
                    Some(FaderEdit::Reset) => self.ctl.set_master_db(0.0),
                    None => {}
                }
                let mut db = master;
                if ui
                    .add(
                        super::number_field(&mut db)
                            .range(MIX_OFF_DB..=MAX_MIX_DB)
                            .speed(0.1)
                            .custom_formatter(|x, _| level_text(x)),
                    )
                    .on_hover_text("Stereo mix master level; a safety limiter follows it")
                    .changed()
                {
                    self.ctl.set_master_db(db);
                }
                let limiting = self.ctl.stereo_limiting();
                ui.label(
                    RichText::new("LIMIT")
                        .small()
                        .strong()
                        .color(if limiting {
                            Color32::from_rgb(240, 160, 40)
                        } else {
                            v.weak_text_color()
                        }),
                )
                .on_hover_text("Lights while the safety limiter turns the stereo mix down");
            });
        });
    }
}

/// A switch button that lights in `on_color`.
fn toggle(text: &str, on: bool, on_color: Color32, v: &egui::Visuals) -> Button<'static> {
    Button::new(RichText::new(text.to_owned()).strong())
        .selected(on)
        .fill(if on {
            on_color
        } else {
            v.widgets.inactive.weak_bg_fill
        })
        .min_size(vec2(20.0, 18.0))
}

/// A track meter after its mix level: what it adds to the stereo mix,
/// before the pan. `None` when the fader is off.
fn post_fader(m: MeterValue, level_db: f64) -> Option<MeterValue> {
    if level_db <= MIX_OFF_DB {
        return None;
    }
    let g = level_db as f32;
    Some(MeterValue {
        level_db: m.level_db + g,
        hold_db: m.hold_db + g,
        clip: m.clip,
    })
}

/// A vertical fader with a scale and a meter beside it. Dragging follows
/// the console-like travel ([`fader_to_db`]); Shift drags ten times finer;
/// double-click resets to 0 dB.
fn fader(
    ui: &mut Ui,
    id: Id,
    db: f64,
    meters: &[Option<MeterValue>],
    v: &egui::Visuals,
    hover: &str,
    height: f32,
) -> Option<FaderEdit> {
    let (rect, resp) =
        ui.allocate_exact_size(vec2(STRIP_W - 10.0, height), Sense::click_and_drag());
    // Half a cap of room at each end, so the cap is whole at +10 dB and off.
    let track = Rect::from_center_size(
        pos2(rect.min.x + 22.0, rect.center().y),
        vec2(4.0, rect.height() - CAP_H - 2.0),
    );
    // One 8-point meter, or several side by side in the same width plus
    // 6 points (the master's L and R).
    let n = meters.len().max(1) as f32;
    let meters_w = if n > 1.0 { 14.0 } else { 8.0 };
    let meter_x = rect.max.x - 4.0 - meters_w;
    let gap = 2.0;
    let each = (meters_w - gap * (n - 1.0)) / n;
    let y_of = |pos: f32| track.max.y - pos * track.height();
    let p = ui.painter_at(rect);

    // Scale.
    for mark in [10.0, 5.0, 0.0, -5.0, -10.0, -20.0, -30.0, -40.0, -60.0] {
        let y = y_of(db_to_fader(mark));
        p.hline(
            (track.max.x + 3.0)..=(track.max.x + 8.0),
            y,
            Stroke::new(1.0, v.weak_text_color()),
        );
        if mark == 0.0 || mark == -10.0 || mark == -30.0 || mark == 10.0 {
            p.text(
                pos2(rect.min.x + 1.0, y),
                Align2::LEFT_CENTER,
                format!("{}", mark as i32),
                FontId::monospace(8.0),
                v.weak_text_color(),
            );
        }
    }
    p.rect_filled(track, CornerRadius::same(2), v.extreme_bg_color);
    for (i, m) in meters.iter().enumerate() {
        let x = meter_x + i as f32 * (each + gap);
        let r = Rect::from_min_max(pos2(x, track.min.y), pos2(x + each, track.max.y));
        draw_meter(&p, r, *m, true, v);
    }

    let mut edit = None;
    let state = id.with("drag");
    if resp.double_clicked() {
        edit = Some(FaderEdit::Reset);
    } else if resp.drag_started() {
        ui.data_mut(|d| d.insert_temp(state, db_to_fader(db)));
    } else if resp.dragged() {
        let fine = ui.input(|i| i.modifiers.shift);
        let dy = resp.drag_delta().y / track.height() * if fine { 0.1 } else { 1.0 };
        let pos = ui
            .data(|d| d.get_temp::<f32>(state))
            .unwrap_or_else(|| db_to_fader(db))
            - dy;
        let pos = pos.clamp(0.0, 1.0);
        ui.data_mut(|d| d.insert_temp(state, pos));
        let to = fader_to_db(pos);
        if (to - db).abs() >= 0.05 {
            edit = Some(FaderEdit::To(to));
        }
    }

    // Cap: a console-style fader knob with ridges and a centre line that
    // marks the level.
    let cap = Rect::from_center_size(
        pos2(track.center().x, y_of(db_to_fader(db))),
        vec2(CAP_W, CAP_H),
    );
    draw_cap(&p, cap, resp.hovered() || resp.dragged());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    resp.on_hover_text(format!("{} · {hover}", level_text(db)));
    edit
}

/// Draws a fader cap: a shadow, a body lit from above, ridges for grip
/// and a white centre line at the level.
fn draw_cap(p: &egui::Painter, cap: Rect, hot: bool) {
    let r = CornerRadius::same(3);
    p.rect_filled(
        cap.translate(vec2(0.0, 2.0)),
        r,
        Color32::from_black_alpha(120),
    );
    let (body, top, ridge) = if hot {
        (
            Color32::from_gray(92),
            Color32::from_gray(118),
            Color32::from_gray(60),
        )
    } else {
        (
            Color32::from_gray(70),
            Color32::from_gray(96),
            Color32::from_gray(44),
        )
    };
    p.rect_filled(cap, r, body);
    // Light on the upper half, as on a real cap.
    let upper = Rect::from_min_max(cap.min, pos2(cap.max.x, cap.center().y));
    p.rect_filled(upper.shrink2(vec2(1.0, 1.0)), r, top);
    p.rect_stroke(
        cap,
        r,
        Stroke::new(1.0, Color32::from_gray(30)),
        egui::StrokeKind::Inside,
    );
    let x = (cap.min.x + 4.0)..=(cap.max.x - 4.0);
    for k in [-13.0, -9.0, -5.0, 5.0, 9.0, 13.0] {
        p.hline(x.clone(), cap.center().y + k, Stroke::new(1.0, ridge));
    }
    p.hline(
        (cap.min.x + 1.0)..=(cap.max.x - 1.0),
        cap.center().y,
        Stroke::new(2.0, Color32::WHITE),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fader_travel_round_trips_and_is_finer_near_zero() {
        assert_eq!(db_to_fader(MIX_OFF_DB), 0.0);
        assert_eq!(db_to_fader(0.0), 0.75);
        assert_eq!(db_to_fader(MAX_MIX_DB), 1.0);
        assert_eq!(db_to_fader(-200.0), 0.0);
        for db in [-90.0, -72.5, -60.0, -41.0, -10.0, -3.3, 0.0, 4.2, 10.0] {
            assert!((fader_to_db(db_to_fader(db)) - db).abs() < 1e-4, "{db}");
        }
        // 1 % of the travel near 0 dB is a smaller step than near −50 dB.
        let near = 0.0 - fader_to_db(0.74);
        let far = fader_to_db(0.1) - fader_to_db(0.09);
        assert!(near < far, "{near} vs {far}");
    }

    #[test]
    fn texts() {
        assert_eq!(level_text(MIX_OFF_DB), "off");
        assert_eq!(level_text(-4.5), "-4.5");
        assert_eq!(level_text(0.0), "+0.0");
        assert_eq!(pan_text(0.0), "C");
        assert_eq!(pan_text(-0.3), "L30");
        assert_eq!(pan_text(1.0), "R100");
    }
}
