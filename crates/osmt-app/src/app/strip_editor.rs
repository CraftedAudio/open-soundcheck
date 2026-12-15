// SPDX-License-Identifier: GPL-3.0-or-later

//! The channel strip editor (FR-48), opened from a Mixer strip's strip
//! button. Light shows its filters, EQ, dynamics and routing with the EQ
//! curve and gain-reduction meters; S-Channel shows its five modules in
//! their order (drag to reorder), the EQ curve, each module's gain
//! reduction, input, output and the limiter. Meters come from the mix
//! thread. Edits apply at once, while recording too: they change the
//! show's base mix, never the recording or a section mix.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui,
};
use osmt_core::strip::{
    LightBell, LightShelf, SBellType, SCompType, SDeEssBand, SDeEssShape, SEqBand, SFilter,
    SModule, SSaturation, SScBand, SShelfType, STRIP_MINUS_INF_DB, STRIP_RATIO_INF,
};
use osmt_core::{LightStrip, SChannelStrip, Strip, StripKind};
use osmt_engine::{strip_curve, MeterValue, StripReading};

use super::{draw_meter, OsmtApp};

const GR_COLOR: Color32 = Color32::from_rgb(240, 160, 40);
const CURVE_COLOR: Color32 = Color32::from_rgb(90, 180, 255);
const ON_COLOR: Color32 = Color32::from_rgb(70, 140, 220);
/// The curve's frequency range (Hz) and level range (± dB).
const CURVE_HZ: (f64, f64) = (20.0, 20_000.0);
const CURVE_DB: f32 = 18.0;
const CURVE_POINTS: usize = 160;
/// Gain-reduction meters' full scale (dB).
const GR_FULL_DB: f32 = 24.0;

/// Something the editor asks before doing.
#[derive(Debug, Clone, PartialEq)]
enum Ask {
    /// Switch these tracks to `kind`, replacing strips of the other type.
    Switch(Vec<u32>, StripKind, usize),
    /// Paste over strips of the other type.
    Paste(Vec<u32>, usize),
    /// Reset these tracks' strips to their defaults.
    Reset(Vec<u32>),
}

/// The meters as shown: they fall back slowly after a peak.
#[derive(Debug, Default, Clone, Copy)]
struct Shown {
    gate: f32,
    de_ess: [f32; 2],
    comp: f32,
    limiter: f32,
    input: f32,
    output: f32,
}

impl Shown {
    fn update(&mut self, r: Option<StripReading>) {
        let r = r.unwrap_or_default();
        let fall = |shown: &mut f32, new: f32, k: f32| *shown = new.max(*shown * k);
        fall(&mut self.gate, r.gate_db, 0.9);
        fall(&mut self.de_ess[0], r.de_ess_db[0], 0.9);
        fall(&mut self.de_ess[1], r.de_ess_db[1], 0.9);
        fall(&mut self.comp, r.comp_db, 0.9);
        fall(&mut self.limiter, r.limiter_db, 0.9);
        fall(&mut self.input, r.input, 0.85);
        fall(&mut self.output, r.output, 0.85);
    }
}

/// State of the strip editor window.
#[derive(Default)]
pub struct StripEditor {
    /// The track being edited.
    track: Option<u32>,
    ask: Option<Ask>,
    shown: Shown,
    /// The last curve drawn: the strip and rate it is for, and its points.
    curve: Option<(Strip, u32, Vec<f32>)>,
    /// Save as: the name typed.
    save_name: String,
    /// The user preset picked for rename or delete, and the new name.
    user_pick: Option<String>,
    rename_to: String,
}

impl StripEditor {
    /// Opens the editor on a track.
    pub fn open(&mut self, id: u32) {
        if self.track != Some(id) {
            *self = StripEditor {
                track: Some(id),
                ..StripEditor::default()
            };
        }
    }

    /// The track being edited.
    pub fn track(&self) -> Option<u32> {
        self.track
    }
}

/// Short label for a mixer strip button.
pub fn strip_button_text(kind: Option<StripKind>, stored: bool) -> &'static str {
    match kind {
        Some(StripKind::Light) => "Light",
        Some(StripKind::SChannel) => "S-Ch",
        None if stored => "Off*",
        None => "Off",
    }
}

impl OsmtApp {
    /// The strip editor window (FR-48).
    pub(super) fn strip_editor_window(&mut self, ctx: &egui::Context) {
        self.strip_ask(ctx);
        let Some(id) = self.strip_editor.track else {
            return;
        };
        let Some(name) = self.ctl.show().track(id).map(|t| t.name.clone()) else {
            self.strip_editor.track = None;
            return;
        };
        let mut open = true;
        egui::Window::new(format!("Strip: {name}"))
            .id(egui::Id::unique("strip-editor"))
            .open(&mut open)
            .default_width(720.0)
            .default_height(620.0)
            .vscroll(true)
            .show(ctx, |ui| self.strip_editor_body(ui, id));
        if !open {
            self.strip_editor.track = None;
        }
    }

    /// The menu of a strip button and the editor's header: type, copy,
    /// paste and reset for `targets`.
    pub(super) fn strip_actions(&mut self, ui: &mut Ui, id: u32, targets: &[u32]) {
        let current = self.ctl.strip_choice(id);
        let group = if targets.len() > 1 {
            format!(" ({} selected tracks)", targets.len())
        } else {
            String::new()
        };
        ui.horizontal(|ui| {
            ui.label(format!("Strip{group}:"));
            for (kind, text) in [
                (None, "Off"),
                (Some(StripKind::Light), "Light"),
                (Some(StripKind::SChannel), "S-Channel"),
            ] {
                if ui.selectable_label(current == kind, text).clicked() {
                    self.choose_strip(targets, kind);
                }
            }
            ui.separator();
            if ui
                .button("Copy")
                .on_hover_text("Copy this track's strip")
                .clicked()
            {
                let r = self.ctl.copy_strip(id);
                self.report(r);
            }
            let paste = ui
                .add_enabled(
                    self.ctl.strip_clipboard().is_some(),
                    egui::Button::new("Paste"),
                )
                .on_hover_text(format!("Put the copied strip on this track{group}"));
            if paste.clicked() {
                let replaced = self.ctl.paste_replaces(targets).len();
                if replaced > 0 {
                    self.strip_editor.ask = Some(Ask::Paste(targets.to_vec(), replaced));
                } else {
                    let r = self.ctl.paste_strip(targets);
                    self.report(r);
                }
            }
            let has = targets.iter().any(|&t| self.ctl.track_strip(t).is_some());
            if ui
                .add_enabled(has, egui::Button::new("Reset"))
                .on_hover_text(format!("Every setting back to its default{group}"))
                .clicked()
            {
                self.strip_editor.ask = Some(Ask::Reset(targets.to_vec()));
            }
        });
    }

    /// Chooses Off, Light or S-Channel for `targets`; asks first when it
    /// replaces strips of the other type.
    fn choose_strip(&mut self, targets: &[u32], kind: Option<StripKind>) {
        let replaced = kind.map_or(0, |k| self.ctl.strip_switch_replaces(targets, k).len());
        match kind {
            Some(k) if replaced > 0 => {
                self.strip_editor.ask = Some(Ask::Switch(targets.to_vec(), k, replaced));
            }
            _ => {
                let r = self.ctl.set_strip_kind(targets, kind);
                self.report(r);
            }
        }
    }

    fn strip_ask(&mut self, ctx: &egui::Context) {
        let Some(ask) = self.strip_editor.ask.clone() else {
            return;
        };
        let tracks = |n: usize| {
            if n == 1 {
                "1 track".to_owned()
            } else {
                format!("{n} tracks")
            }
        };
        let (title, text, button) = match &ask {
            Ask::Switch(_, kind, n) => (
                format!("Switch to {}?", kind.label()),
                format!(
                    "{} {} a strip of the other type. Switching starts from the {} defaults: the other strip's settings are lost.",
                    tracks(*n),
                    if *n == 1 { "has" } else { "have" },
                    kind.label()
                ),
                "Switch",
            ),
            Ask::Paste(_, n) => (
                "Paste strip?".to_owned(),
                format!(
                    "{} {} a strip of the other type; pasting replaces it and its settings are lost.",
                    tracks(*n),
                    if *n == 1 { "has" } else { "have" }
                ),
                "Paste",
            ),
            Ask::Reset(ids) => (
                "Reset strip?".to_owned(),
                format!(
                    "Every strip setting of {} goes back to its default.",
                    tracks(ids.len())
                ),
                "Reset",
            ),
        };
        let mut open = true;
        let mut done = false;
        egui::Window::new(title)
            .id(egui::Id::unique("strip-ask"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.label(text);
                ui.horizontal(|ui| {
                    if ui.button(button).clicked() {
                        let r = match &ask {
                            Ask::Switch(ids, kind, _) => self.ctl.set_strip_kind(ids, Some(*kind)),
                            Ask::Paste(ids, _) => self.ctl.paste_strip(ids),
                            Ask::Reset(ids) => self.ctl.reset_strip(ids),
                        };
                        self.report(r);
                        done = true;
                    }
                    if ui.button("Cancel").clicked() {
                        done = true;
                    }
                });
            });
        if !open || done {
            self.strip_editor.ask = None;
        }
    }

    fn strip_editor_body(&mut self, ui: &mut Ui, id: u32) {
        let targets = self.strip_targets_of(id);
        self.strip_actions(ui, id, &targets);
        ui.label(
            RichText::new(
                "The stereo mix and bounces only: never the device outputs, the recording or the console. One strip per track for the whole show (not part of section mixes).",
            )
            .small()
            .weak(),
        );
        ui.separator();
        let Some(strip) = self.ctl.track_strip(id).cloned() else {
            ui.label("Off: this track plays in the stereo mix without a strip. Choose Light or S-Channel above.");
            return;
        };
        if !strip.is_on() {
            ui.label(format!(
                "Off. Its {} settings are kept: choose {} above to switch them back on.",
                strip.kind().label(),
                strip.kind().label()
            ));
            return;
        }
        self.strip_presets_row(ui, id, &strip);
        ui.separator();
        let reading = self.ctl.strip_reading(id);
        self.strip_editor.shown.update(reading);
        let running = reading.is_some();
        let rate = self.ctl.show().sample_rate;
        self.draw_curve(ui, &strip, rate);
        if !running {
            ui.label(
                RichText::new("Meters show while the stereo mix is on.")
                    .small()
                    .weak(),
            );
        }
        let mut edited = strip.clone();
        let shown = self.strip_editor.shown;
        match &mut edited {
            Strip::Light(s) => light_body(ui, s, &shown),
            Strip::SChannel(s) => s_channel_body(ui, s, &shown),
        }
        if edited != strip {
            let r = self.ctl.set_track_strip(id, edited);
            self.report(r);
        }
    }

    /// The tracks the type, paste and reset buttons apply to: the
    /// selection when it holds `id`, else `id`.
    fn strip_targets_of(&self, id: u32) -> Vec<u32> {
        if self.selection.contains(id) {
            self.selection.ids()
        } else {
            vec![id]
        }
    }

    fn strip_presets_row(&mut self, ui: &mut Ui, id: u32, strip: &Strip) {
        let kind = strip.kind();
        ui.horizontal(|ui| {
            let mut pick: Option<Strip> = None;
            egui::ComboBox::from_id_salt(("strip-presets", id))
                .selected_text("Presets")
                .width(160.0)
                .height(480.0)
                .show_ui(ui, |ui| {
                    let mut folder = "";
                    for p in self.ctl.factory_strip_presets(kind) {
                        if p.folder != folder {
                            folder = p.folder;
                            ui.label(RichText::new(folder).small().strong());
                        }
                        if ui
                            .selectable_label(false, format!("  {}", p.name))
                            .on_hover_text(p.description)
                            .clicked()
                        {
                            pick = Some(p.strip);
                        }
                    }
                    let user = self.ctl.user_strip_presets(kind).presets();
                    if !user.is_empty() {
                        ui.separator();
                        ui.label(RichText::new("User").small().strong());
                        for p in user {
                            if ui
                                .selectable_label(false, format!("  {}", p.name))
                                .clicked()
                            {
                                pick = Some(p.strip.clone());
                            }
                        }
                    }
                });
            if let Some(p) = pick {
                let r = self.ctl.apply_strip_preset(id, &p);
                self.report(r);
            }
            ui.separator();
            ui.add(
                egui::TextEdit::singleline(&mut self.strip_editor.save_name)
                    .hint_text("preset name")
                    .desired_width(130.0),
            );
            let name = self.strip_editor.save_name.trim().to_owned();
            let exists = self.ctl.user_strip_presets(kind).get(&name).is_some();
            let save = ui
                .add_enabled(
                    !name.is_empty(),
                    egui::Button::new(if exists {
                        "Replace preset"
                    } else {
                        "Save preset"
                    }),
                )
                .on_hover_text(format!(
                    "Save this strip as a {} user preset (an app setting, not part of the show)",
                    kind.label()
                ));
            if save.clicked() {
                let r = self.ctl.save_user_preset(&name, strip);
                if r.is_ok() {
                    self.ctl.info(format!("Preset \"{name}\" saved."));
                    self.strip_editor.save_name.clear();
                }
                self.report(r);
            }
        });
        let user: Vec<String> = self
            .ctl
            .user_strip_presets(kind)
            .presets()
            .iter()
            .map(|p| p.name.clone())
            .collect();
        if user.is_empty() {
            return;
        }
        egui::CollapsingHeader::new(format!("{} user presets", kind.label()))
            .id_salt(("strip-user-presets", kind.id()))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let ed = &mut self.strip_editor;
                    if ed.user_pick.as_ref().is_some_and(|p| !user.contains(p)) {
                        ed.user_pick = None;
                    }
                    egui::ComboBox::from_id_salt("strip-user-pick")
                        .selected_text(ed.user_pick.clone().unwrap_or_else(|| "Choose…".into()))
                        .show_ui(ui, |ui| {
                            for n in &user {
                                if ui
                                    .selectable_label(ed.user_pick.as_ref() == Some(n), n)
                                    .clicked()
                                {
                                    ed.user_pick = Some(n.clone());
                                    ed.rename_to = n.clone();
                                }
                            }
                        });
                    let Some(picked) = ed.user_pick.clone() else {
                        return;
                    };
                    ui.add(egui::TextEdit::singleline(&mut ed.rename_to).desired_width(130.0));
                    let to = ed.rename_to.clone();
                    if ui.button("Rename").clicked() {
                        let r = self.ctl.rename_user_preset(kind, &picked, &to);
                        if r.is_ok() {
                            self.strip_editor.user_pick = Some(to.trim().to_owned());
                        }
                        self.report(r);
                    }
                    if ui.button("Delete").clicked() {
                        let r = self.ctl.delete_user_preset(kind, &picked);
                        self.report(r);
                    }
                });
            });
    }

    /// The filter and EQ curve, with a 0 dB line and octave grid.
    fn draw_curve(&mut self, ui: &mut Ui, strip: &Strip, rate: u32) {
        let fresh = matches!(&self.strip_editor.curve, Some((s, r, _)) if s == strip && *r == rate);
        if !fresh {
            let freqs: Vec<f64> = (0..CURVE_POINTS).map(curve_hz).collect();
            let points = strip_curve(strip, rate, &freqs);
            self.strip_editor.curve = Some((strip.clone(), rate, points));
        }
        let Some((_, _, points)) = &self.strip_editor.curve else {
            return;
        };
        let w = ui.available_width().max(200.0);
        let (rect, _) = ui.allocate_exact_size(vec2(w, 120.0), Sense::hover());
        let v = ui.visuals();
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(3), v.extreme_bg_color);
        let y_of = |db: f32| {
            rect.center().y - db.clamp(-CURVE_DB, CURVE_DB) / CURVE_DB * rect.height() * 0.45
        };
        let x_of = |hz: f64| {
            let t = (hz / CURVE_HZ.0).ln() / (CURVE_HZ.1 / CURVE_HZ.0).ln();
            rect.min.x + t as f32 * rect.width()
        };
        let grid = Stroke::new(1.0, v.weak_text_color().gamma_multiply(0.35));
        for hz in [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10_000.0] {
            let x = x_of(hz);
            p.vline(x, rect.y_range(), grid);
            let label = if hz >= 1000.0 {
                format!("{}k", hz / 1000.0)
            } else {
                format!("{hz}")
            };
            p.text(
                pos2(x + 2.0, rect.max.y - 2.0),
                Align2::LEFT_BOTTOM,
                label,
                FontId::monospace(9.0),
                v.weak_text_color(),
            );
        }
        for db in [-12.0, -6.0, 6.0, 12.0] {
            p.hline(rect.x_range(), y_of(db), grid);
        }
        p.hline(
            rect.x_range(),
            y_of(0.0),
            Stroke::new(1.0, v.weak_text_color()),
        );
        let line: Vec<_> = points
            .iter()
            .enumerate()
            .map(|(i, db)| pos2(x_of(curve_hz(i)), y_of(*db)))
            .collect();
        p.add(Shape::line(line, Stroke::new(2.0, CURVE_COLOR)));
    }
}

/// The curve's `i`th frequency, evenly spaced on a log scale.
fn curve_hz(i: usize) -> f64 {
    let t = i as f64 / (CURVE_POINTS - 1) as f64;
    CURVE_HZ.0 * (CURVE_HZ.1 / CURVE_HZ.0).powf(t)
}

// ------------------------------------------------------------- widgets

fn slider(ui: &mut Ui, v: &mut f64, range: (f64, f64), suffix: &str) {
    ui.add(egui::Slider::new(v, range.0..=range.1).suffix(suffix));
}

fn db(ui: &mut Ui, label: &str, v: &mut f64, range: (f64, f64)) {
    ui.label(label);
    ui.add(
        egui::Slider::new(v, range.0..=range.1)
            .step_by(0.1)
            .custom_formatter(|x, _| {
                if x <= STRIP_MINUS_INF_DB {
                    "−∞ dB".into()
                } else {
                    format!("{x:+.1} dB")
                }
            }),
    );
    ui.end_row();
}

fn hz(ui: &mut Ui, label: &str, v: &mut f64, range: (f64, f64)) {
    ui.label(label);
    ui.add(
        egui::Slider::new(v, range.0..=range.1)
            .logarithmic(true)
            .custom_formatter(|x, _| {
                if x >= 1000.0 {
                    format!("{:.2} kHz", x / 1000.0)
                } else {
                    format!("{x:.0} Hz")
                }
            }),
    );
    ui.end_row();
}

fn plain(ui: &mut Ui, label: &str, v: &mut f64, range: (f64, f64), suffix: &str) {
    ui.label(label);
    slider(ui, v, range, suffix);
    ui.end_row();
}

fn timed(ui: &mut Ui, label: &str, v: &mut f64, range: (f64, f64), suffix: &str) {
    ui.label(label);
    ui.add(
        egui::Slider::new(v, range.0..=range.1)
            .logarithmic(true)
            .suffix(suffix),
    );
    ui.end_row();
}

fn ratio(ui: &mut Ui, v: &mut f64) {
    ui.label("Ratio");
    ui.add(
        egui::Slider::new(v, 1.0..=STRIP_RATIO_INF)
            .logarithmic(true)
            .custom_formatter(|x, _| {
                if x >= STRIP_RATIO_INF {
                    "∞:1".into()
                } else {
                    format!("{x:.1}:1")
                }
            }),
    );
    ui.end_row();
}

fn check(ui: &mut Ui, label: &str, v: &mut bool) {
    ui.checkbox(v, label);
}

/// A section with an on switch in its title.
fn module(ui: &mut Ui, title: &str, on: Option<&mut bool>, body: impl FnOnce(&mut Ui)) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(330.0);
        ui.horizontal(|ui| {
            let lit = match on {
                Some(on) => {
                    ui.checkbox(on, "");
                    *on
                }
                None => true,
            };
            ui.label(RichText::new(title).strong().color(if lit {
                ON_COLOR
            } else {
                ui.visuals().weak_text_color()
            }));
        });
        body(ui);
    });
}

/// A gain-reduction meter: a bar from the left, full at 24 dB.
fn gr_meter(ui: &mut Ui, label: &str, gr_db: f32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).small());
        let (rect, resp) = ui.allocate_exact_size(vec2(140.0, 10.0), Sense::hover());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::ZERO, ui.visuals().extreme_bg_color);
        let f = (gr_db / GR_FULL_DB).clamp(0.0, 1.0);
        if f > 0.0 {
            p.rect_filled(
                Rect::from_min_size(rect.min, vec2(rect.width() * f, rect.height())),
                CornerRadius::ZERO,
                GR_COLOR,
            );
        }
        p.rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, Color32::from_gray(60)),
            StrokeKind::Inside,
        );
        ui.label(RichText::new(format!("{gr_db:4.1} dB")).small().monospace());
        resp.on_hover_text("Gain reduction");
    });
}

/// Input and output peak meters.
fn io_meters(ui: &mut Ui, shown: &Shown) {
    let v = ui.visuals().clone();
    for (label, peak) in [("In", shown.input), ("Out", shown.output)] {
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).small());
            let (rect, _) = ui.allocate_exact_size(vec2(180.0, 8.0), Sense::hover());
            let m = (peak > 0.0).then(|| {
                let d = 20.0 * peak.log10();
                MeterValue {
                    level_db: d,
                    hold_db: d,
                    clip: peak >= 1.0,
                }
            });
            draw_meter(&ui.painter_at(rect), rect, m, false, &v);
        });
    }
}

fn grid(ui: &mut Ui, id: &str, body: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing(vec2(8.0, 3.0))
        .show(ui, body);
}

// --------------------------------------------------------------- Light

fn light_body(ui: &mut Ui, s: &mut LightStrip, shown: &Shown) {
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            module(ui, "Filters and EQ", Some(&mut s.eq_on), |ui| {
                grid(ui, "light-filters", |ui| {
                    optional_hz(ui, "High-pass", &mut s.hpf_hz, (16.0, 350.0), 80.0);
                    optional_hz(ui, "Low-pass", &mut s.lpf_hz, (3000.0, 22_000.0), 12_000.0);
                });
                shelf(ui, "HF", &mut s.hf, (1500.0, 16_000.0));
                bell(ui, "HMF", &mut s.hmf, (600.0, 7000.0));
                bell(ui, "LMF", &mut s.lmf, (200.0, 2500.0));
                shelf(ui, "LF", &mut s.lf, (30.0, 450.0));
            });
        });
        ui.vertical(|ui| {
            let c = &mut s.comp;
            module(ui, "Compressor", Some(&mut c.on), |ui| {
                grid(ui, "light-comp", |ui| {
                    db(ui, "Threshold", &mut c.threshold_db, (-38.0, -8.0));
                    ratio(ui, &mut c.ratio);
                    timed(ui, "Release", &mut c.release_s, (0.1, 4.0), " s");
                });
                check(ui, "Fast attack", &mut c.fast);
                gr_meter(ui, "GR", shown.comp);
            });
            let g = &mut s.gate;
            module(ui, "Expander / gate", Some(&mut g.on), |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut g.gate, false, "Expander");
                    ui.radio_value(&mut g.gate, true, "Gate");
                });
                grid(ui, "light-gate", |ui| {
                    db(ui, "Threshold", &mut g.threshold_db, (-48.0, -8.0));
                    plain(ui, "Range", &mut g.range_db, (0.0, 40.0), " dB");
                    timed(ui, "Release", &mut g.release_s, (0.1, 4.0), " s");
                });
                check(ui, "Fast attack", &mut g.fast);
                gr_meter(ui, "GR", shown.gate);
            });
            module(ui, "Routing and output", None, |ui| {
                check(ui, "Dynamics before the EQ", &mut s.dyn_first);
                check(ui, "Filters ahead of the dynamics", &mut s.filters_to_dyn);
                check(
                    ui,
                    "EQ shapes the side chain (de-essing)",
                    &mut s.eq_to_sidechain,
                );
                grid(ui, "light-out", |ui| {
                    db(ui, "Output", &mut s.output_db, (-24.0, 24.0));
                });
                io_meters(ui, shown);
            });
        });
    });
}

fn optional_hz(ui: &mut Ui, label: &str, v: &mut Option<f64>, range: (f64, f64), first: f64) {
    let mut on = v.is_some();
    if ui.checkbox(&mut on, label).changed() {
        *v = on.then_some(first);
    }
    match v {
        Some(f) => {
            ui.add(
                egui::Slider::new(f, range.0..=range.1)
                    .logarithmic(true)
                    .suffix(" Hz"),
            );
        }
        None => {
            ui.label(RichText::new("out").weak());
        }
    }
    ui.end_row();
}

fn shelf(ui: &mut Ui, name: &str, b: &mut LightShelf, range: (f64, f64)) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).strong());
        ui.checkbox(&mut b.bell, "Bell");
    });
    grid(ui, &format!("light-{name}"), |ui| {
        db(ui, "Gain", &mut b.gain_db, (-15.0, 15.0));
        hz(ui, "Freq", &mut b.freq_hz, range);
    });
}

fn bell(ui: &mut Ui, name: &str, b: &mut LightBell, range: (f64, f64)) {
    ui.label(RichText::new(name).strong());
    grid(ui, &format!("light-{name}"), |ui| {
        db(ui, "Gain", &mut b.gain_db, (-15.0, 15.0));
        hz(ui, "Freq", &mut b.freq_hz, range);
        timed(ui, "Q", &mut b.q, (0.1, 3.5), "");
    });
}

// ----------------------------------------------------------- S-Channel

fn module_name(m: SModule) -> &'static str {
    match m {
        SModule::Pre => "Pre",
        SModule::Gate => "Gate",
        SModule::Ds => "De-esser",
        SModule::Eq => "EQ",
        SModule::Comp => "Compressor",
    }
}

fn module_on(s: &SChannelStrip, m: SModule) -> bool {
    match m {
        SModule::Pre => s.pre.on,
        SModule::Gate => s.gate.on,
        SModule::Ds => s.ds.on,
        SModule::Eq => s.eq.on,
        SModule::Comp => s.comp.on,
    }
}

fn s_channel_body(ui: &mut Ui, s: &mut SChannelStrip, shown: &Shown) {
    order_row(ui, s);
    ui.add_space(4.0);
    let order = s.order;
    // The modules in their order, two columns.
    for pair in order.chunks(2) {
        ui.horizontal_top(|ui| {
            for &m in pair {
                ui.vertical(|ui| s_module(ui, s, m, shown));
            }
        });
    }
    module(ui, "Input, output and limiter", None, |ui| {
        grid(ui, "s-master", |ui| {
            db(ui, "Input", &mut s.input_db, (STRIP_MINUS_INF_DB, 12.0));
            db(ui, "Output", &mut s.output_db, (STRIP_MINUS_INF_DB, 12.0));
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut s.limit_on, "Limiter");
            ui.add_enabled(
                s.limit_on,
                egui::Slider::new(&mut s.limit_db, -30.0..=0.0).suffix(" dB"),
            );
        });
        gr_meter(ui, "Limiter", shown.limiter);
        io_meters(ui, shown);
    });
}

/// The module order: drag a module onto another's place.
fn order_row(ui: &mut Ui, s: &mut SChannelStrip) {
    ui.horizontal(|ui| {
        ui.label("Order (drag to move):");
        let mut moved: Option<(usize, usize)> = None;
        for (i, &m) in s.order.iter().enumerate() {
            let id = egui::Id::unique(("s-order", i));
            let on = module_on(s, m);
            let resp = ui
                .dnd_drag_source(id, i, |ui| {
                    let text = RichText::new(format!("{} {}", i + 1, module_name(m))).strong();
                    let text = if on {
                        text.color(Color32::WHITE)
                    } else {
                        text.weak()
                    };
                    egui::Frame::new()
                        .fill(if on {
                            ON_COLOR
                        } else {
                            ui.visuals().widgets.inactive.weak_bg_fill
                        })
                        .corner_radius(CornerRadius::same(3))
                        .inner_margin(egui::Margin::symmetric(8, 3))
                        .show(ui, |ui| ui.label(text));
                })
                .response;
            if let Some(from) = resp.dnd_hover_payload::<usize>() {
                if *from != i {
                    ui.painter().rect_stroke(
                        resp.rect.expand(2.0),
                        3.0,
                        Stroke::new(1.5, ui.visuals().strong_text_color()),
                        StrokeKind::Outside,
                    );
                }
            }
            if let Some(from) = resp.dnd_release_payload::<usize>() {
                moved = Some((*from, i));
            }
            if i < 4 {
                ui.label("→");
            }
        }
        if let Some((from, to)) = moved {
            move_module(&mut s.order, from, to);
        }
    });
}

/// Moves the module at `from` to `to`, the others keeping their order.
pub fn move_module(order: &mut [SModule; 5], from: usize, to: usize) {
    if from >= order.len() || to >= order.len() || from == to {
        return;
    }
    let mut v = order.to_vec();
    let m = v.remove(from);
    v.insert(to, m);
    order.copy_from_slice(&v);
}

fn s_module(ui: &mut Ui, s: &mut SChannelStrip, m: SModule, shown: &Shown) {
    match m {
        SModule::Pre => {
            let p = &mut s.pre;
            module(ui, "Pre", Some(&mut p.on), |ui| {
                filter(ui, "High-pass", &mut p.hp);
                filter(ui, "Low-pass", &mut p.lp);
                ui.horizontal(|ui| {
                    ui.checkbox(&mut p.thump_on, "Thump");
                    ui.radio_value(&mut p.thump_db, 2.0, "+2 dB");
                    ui.radio_value(&mut p.thump_db, 4.0, "+4 dB");
                });
                ui.horizontal(|ui| {
                    ui.checkbox(&mut p.sat_on, "Saturation");
                    egui::ComboBox::from_id_salt("s-sat")
                        .selected_text(sat_name(p.sat_type))
                        .width(70.0)
                        .show_ui(ui, |ui| {
                            for t in [
                                SSaturation::Odd,
                                SSaturation::Even,
                                SSaturation::Heavy,
                                SSaturation::Crush,
                            ] {
                                ui.selectable_value(&mut p.sat_type, t, sat_name(t));
                            }
                        });
                    slider(ui, &mut p.sat_percent, (0.0, 100.0), " %");
                });
            });
        }
        SModule::Gate => {
            let g = &mut s.gate;
            module(ui, "Gate", Some(&mut g.on), |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut g.expander, false, "Gate");
                    ui.radio_value(&mut g.expander, true, "Expander");
                });
                grid(ui, "s-gate", |ui| {
                    db(
                        ui,
                        "Threshold",
                        &mut g.threshold_db,
                        (STRIP_MINUS_INF_DB, 0.0),
                    );
                    plain(ui, "Floor", &mut g.floor_db, (-60.0, 0.0), " dB");
                    plain(ui, "Close", &mut g.close_db, (-48.0, 0.0), " dB");
                    timed(ui, "Attack", &mut g.attack_ms, (0.1, 1000.0), " ms");
                    timed(ui, "Release", &mut g.release_ms, (1.0, 10_000.0), " ms");
                });
                ui.checkbox(&mut g.sc_on, "Side-chain filters");
                if g.sc_on {
                    grid(ui, "s-gate-sc", |ui| {
                        hz(ui, "SC high-pass", &mut g.sc_hp_hz, (20.0, 15_000.0));
                        hz(ui, "SC low-pass", &mut g.sc_lp_hz, (20.0, 15_000.0));
                    });
                }
                gr_meter(ui, "GR", shown.gate);
            });
        }
        SModule::Ds => {
            let d = &mut s.ds;
            module(ui, "De-esser", Some(&mut d.on), |ui| {
                ds_band(ui, "Band 1", &mut d.band1, shown.de_ess[0]);
                ds_band(ui, "Band 2", &mut d.band2, shown.de_ess[1]);
                grid(ui, "s-ds-out", |ui| {
                    db(ui, "Output", &mut d.output_db, (-12.0, 12.0));
                });
            });
        }
        SModule::Eq => {
            let e = &mut s.eq;
            module(ui, "EQ", Some(&mut e.on), |ui| {
                eq_band(ui, "High", &mut e.high, shelf_types(), shelf_name);
                eq_band(ui, "Mid", &mut e.mid, bell_types(), bell_name);
                eq_band(ui, "Tone", &mut e.tone, bell_types(), bell_name);
                eq_band(ui, "Low", &mut e.low, shelf_types(), shelf_name);
            });
        }
        SModule::Comp => {
            let c = &mut s.comp;
            module(ui, "Compressor", Some(&mut c.on), |ui| {
                ui.horizontal(|ui| {
                    for k in [
                        SCompType::Vca,
                        SCompType::Fet,
                        SCompType::Opt,
                        SCompType::Soft,
                    ] {
                        ui.radio_value(&mut c.kind, k, comp_name(k));
                    }
                });
                grid(ui, "s-comp", |ui| {
                    db(ui, "Threshold", &mut c.threshold_db, (-50.0, 0.0));
                    ratio(ui, &mut c.ratio);
                    timed(ui, "Attack", &mut c.attack_ms, (0.4, 150.0), " ms");
                    timed(ui, "Release", &mut c.release_ms, (50.0, 5000.0), " ms");
                    plain(ui, "Mix", &mut c.mix_percent, (0.0, 100.0), " %");
                    db(ui, "Output", &mut c.output_db, (-12.0, 12.0));
                });
                ui.checkbox(&mut c.sc_on, "Side-chain EQ");
                if c.sc_on {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut c.sc_hp.on, "High-pass");
                        ui.add(
                            egui::Slider::new(&mut c.sc_hp.freq_hz, 20.0..=20_000.0)
                                .logarithmic(true)
                                .suffix(" Hz"),
                        );
                    });
                    sc_band(ui, "Low shelf", &mut c.sc_low);
                    sc_band(ui, "Bell", &mut c.sc_bell);
                }
                gr_meter(ui, "GR", shown.comp);
            });
        }
    }
}

fn filter(ui: &mut Ui, label: &str, f: &mut SFilter) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut f.on, label);
        ui.add(
            egui::Slider::new(&mut f.freq_hz, 20.0..=20_000.0)
                .logarithmic(true)
                .suffix(" Hz"),
        );
    });
    ui.horizontal(|ui| {
        ui.add_space(20.0);
        for slope in [6, 12, 18, 24] {
            ui.radio_value(&mut f.slope_db, slope, format!("{slope}"));
        }
        ui.label("dB/oct  Res");
        ui.add(
            egui::DragValue::new(&mut f.resonance)
                .range(0.1..=4.0)
                .speed(0.01),
        );
    });
}

fn ds_band(ui: &mut Ui, label: &str, b: &mut SDeEssBand, gr: f32) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut b.on, label);
        egui::ComboBox::from_id_salt(("s-ds-shape", label))
            .selected_text(ds_shape_name(b.shape))
            .width(80.0)
            .show_ui(ui, |ui| {
                for s in [
                    SDeEssShape::LowShelf,
                    SDeEssShape::Bell,
                    SDeEssShape::Narrow,
                    SDeEssShape::HighShelf,
                ] {
                    ui.selectable_value(&mut b.shape, s, ds_shape_name(s));
                }
            });
    });
    grid(ui, &format!("s-ds-{label}"), |ui| {
        hz(ui, "Freq", &mut b.freq_hz, (20.0, 20_000.0));
        db(ui, "Threshold", &mut b.threshold_db, (-48.0, 0.0));
    });
    gr_meter(ui, "GR", gr);
}

fn eq_band<T: Copy + PartialEq>(
    ui: &mut Ui,
    label: &str,
    b: &mut SEqBand<T>,
    kinds: &[T],
    name: fn(T) -> &'static str,
) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut b.on, RichText::new(label).strong());
        for &k in kinds {
            ui.radio_value(&mut b.kind, k, name(k));
        }
    });
    grid(ui, &format!("s-eq-{label}"), |ui| {
        db(ui, "Gain", &mut b.gain_db, (-18.0, 18.0));
        hz(ui, "Freq", &mut b.freq_hz, (20.0, 20_000.0));
        timed(ui, "Q", &mut b.q, (0.2, 10.0), "");
    });
}

fn sc_band(ui: &mut Ui, label: &str, b: &mut SScBand) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut b.on, label);
        ui.add(
            egui::DragValue::new(&mut b.gain_db)
                .range(-18.0..=18.0)
                .speed(0.1)
                .suffix(" dB"),
        );
        ui.add(
            egui::Slider::new(&mut b.freq_hz, 20.0..=20_000.0)
                .logarithmic(true)
                .suffix(" Hz"),
        );
    });
}

fn shelf_types() -> &'static [SShelfType] {
    &[
        SShelfType::Shelf,
        SShelfType::Resonant,
        SShelfType::Parametric,
    ]
}

fn bell_types() -> &'static [SBellType] {
    &[SBellType::Wide, SBellType::Narrow, SBellType::Parametric]
}

fn shelf_name(t: SShelfType) -> &'static str {
    match t {
        SShelfType::Resonant => "Resonant",
        SShelfType::Shelf => "Shelf",
        SShelfType::Parametric => "Bell",
    }
}

fn bell_name(t: SBellType) -> &'static str {
    match t {
        SBellType::Wide => "Wide",
        SBellType::Narrow => "Narrow",
        SBellType::Parametric => "Param",
    }
}

fn sat_name(t: SSaturation) -> &'static str {
    match t {
        SSaturation::Odd => "Odd",
        SSaturation::Even => "Even",
        SSaturation::Heavy => "Heavy",
        SSaturation::Crush => "Crush",
    }
}

fn ds_shape_name(s: SDeEssShape) -> &'static str {
    match s {
        SDeEssShape::LowShelf => "Low shelf",
        SDeEssShape::Bell => "Bell",
        SDeEssShape::Narrow => "Narrow",
        SDeEssShape::HighShelf => "High shelf",
    }
}

fn comp_name(k: SCompType) -> &'static str {
    match k {
        SCompType::Vca => "VCA",
        SCompType::Fet => "FET",
        SCompType::Opt => "Opto",
        SCompType::Soft => "Soft",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_a_module_keeps_the_others_in_order() {
        use SModule::*;
        let mut o = SModule::ALL;
        move_module(&mut o, 4, 0);
        assert_eq!(o, [Comp, Pre, Gate, Ds, Eq]);
        move_module(&mut o, 0, 4);
        assert_eq!(o, SModule::ALL);
        move_module(&mut o, 1, 3);
        assert_eq!(o, [Pre, Ds, Eq, Gate, Comp]);
        move_module(&mut o, 9, 0);
        move_module(&mut o, 2, 2);
        assert_eq!(o, [Pre, Ds, Eq, Gate, Comp]);
    }

    #[test]
    fn the_curve_spans_20_hz_to_20_khz() {
        assert!((curve_hz(0) - 20.0).abs() < 1e-9);
        assert!((curve_hz(CURVE_POINTS - 1) - 20_000.0).abs() < 1e-6);
        assert!(curve_hz(1) > curve_hz(0));
    }
}
