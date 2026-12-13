// SPDX-License-Identifier: GPL-3.0-or-later

//! The Big clock window (FR-47, SPEC "Big clock"): a separate window,
//! movable to another monitor, resizable or full screen, readable from
//! across the desk. It shows the controller's clock lines and changes
//! nothing but its own settings: no transport command comes from it.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, text::LayoutJob, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind,
    TextFormat, Ui, Vec2, ViewportBuilder, ViewportId,
};
use osmt_remote::{ClockStatus, TransportMode};

use super::OsmtApp;
use crate::settings::{BigClockSettings, ClockLines};

const REC: Color32 = Color32::from_rgb(224, 69, 58);
const PLAY: Color32 = Color32::from_rgb(63, 174, 90);
const STOP: Color32 = Color32::from_rgb(106, 106, 114);
const AMBER: Color32 = Color32::from_rgb(240, 160, 48);
const CREAM: Color32 = Color32::from_rgb(245, 239, 230);
const GREY: Color32 = Color32::from_rgb(150, 145, 138);
/// How often a moved or resized window's place is saved.
const SAVE_EVERY: Duration = Duration::from_secs(1);

/// A window place: position and inner size, each once known.
type Place = (Option<[f32; 2]>, Option<[f32; 2]>);

/// The Big clock window's state in the app.
#[derive(Debug, Default)]
pub struct ClockWindow {
    /// Where the window opened: given once, so the user can move it.
    opened_at: Option<Place>,
    /// Its latest place, saved at most once a second.
    unsaved: Option<BigClockSettings>,
    saved_at: Option<Instant>,
}

/// One line as drawn: its text pieces and its height share.
struct Line {
    job: Vec<(String, Color32)>,
    weight: f32,
    warning: bool,
}

/// The lines `c` gives with `lines` switched on, in the SPEC's order.
fn clock_lines(c: &ClockStatus, lines: ClockLines) -> Vec<Line> {
    let mut out = Vec::new();
    let line = |job: Vec<(String, Color32)>, weight: f32| Line {
        job,
        weight,
        warning: false,
    };
    if lines.main {
        let (state, color) = state_label(c.mode);
        out.push(line(
            vec![(format!("{state}  "), color), (c.main.clone(), CREAM)],
            3.0,
        ));
    }
    if lines.time_of_day {
        out.push(line(vec![(c.time_of_day.clone(), GREY)], 1.3));
    }
    if c.setlist {
        let dash = |s: &str| {
            if s.is_empty() {
                "–".to_owned()
            } else {
                s.to_owned()
            }
        };
        if lines.song {
            let mut job = vec![("Song  ".to_owned(), GREY), (dash(&c.song), CREAM)];
            if !c.song_time.is_empty() {
                let color = if c.song_over { AMBER } else { CREAM };
                job.push((format!("   {}", c.song_time), color));
            }
            out.push(line(job, 1.2));
        }
        if lines.set {
            let color = if c.behind { AMBER } else { CREAM };
            out.push(line(
                vec![("Set  ".to_owned(), GREY), (dash(&c.set), color)],
                1.2,
            ));
        }
        if lines.next {
            out.push(line(
                vec![("Next  ".to_owned(), GREY), (dash(&c.next), CREAM)],
                1.2,
            ));
        }
    }
    if lines.schedule {
        if let Some(s) = &c.schedule {
            out.push(line(vec![(s.clone(), CREAM)], 1.1));
        }
    }
    if lines.preflight {
        if let Some(p) = &c.preflight {
            out.push(Line {
                job: vec![(p.clone(), Color32::WHITE)],
                weight: 1.1,
                warning: true,
            });
        }
    }
    if lines.warnings {
        if let Some(w) = &c.warning {
            out.push(Line {
                job: vec![(w.clone(), Color32::WHITE)],
                weight: 1.1,
                warning: true,
            });
        }
    }
    out
}

/// "REC" in red, "PLAY" in green, "STOP" in grey.
fn state_label(mode: TransportMode) -> (&'static str, Color32) {
    match mode {
        TransportMode::Recording => ("REC", REC),
        TransportMode::Playing => ("PLAY", PLAY),
        TransportMode::Stopped => ("STOP", STOP),
    }
}

fn job(pieces: &[(String, Color32)], size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    for (text, color) in pieces {
        job.append(
            text,
            0.0,
            TextFormat::simple(FontId::proportional(size), *color),
        );
    }
    job
}

/// Draws the clock into `rect`: the state frame, then the lines, each as
/// large as the window allows.
fn paint_clock(ui: &Ui, rect: Rect, c: &ClockStatus, lines: ClockLines) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::BLACK);
    let frame_color = state_label(c.mode).1;
    let border = (rect.width().min(rect.height()) * 0.025).max(4.0);
    painter.rect_stroke(
        rect.shrink(border / 2.0),
        0.0,
        Stroke::new(border, frame_color),
        StrokeKind::Middle,
    );
    let inner = rect.shrink(border * 2.5);
    let lines = clock_lines(c, lines);
    if lines.is_empty() {
        painter.text(
            inner.center(),
            Align2::CENTER_CENTER,
            "Right-click to choose lines",
            FontId::proportional(18.0),
            GREY,
        );
        return;
    }
    let total: f32 = lines.iter().map(|l| l.weight).sum();
    // Font size per unit of weight, with some space between lines.
    let unit = inner.height() / (total * 1.3);
    let sizes: Vec<f32> = lines
        .iter()
        .map(|l| {
            let want = (l.weight * unit).max(6.0);
            // Shrink a line that would be wider than the window.
            let width = ui.fonts_mut(|f| f.layout_job(job(&l.job, want))).size().x;
            let room = inner.width() * if l.warning { 0.92 } else { 1.0 };
            if width > room {
                (want * room / width).max(6.0)
            } else {
                want
            }
        })
        .collect();
    let used: f32 = sizes.iter().sum::<f32>() * 1.3;
    let mut y = inner.top() + (inner.height() - used).max(0.0) / 2.0;
    for (l, size) in lines.iter().zip(sizes) {
        let galley = ui.fonts_mut(|f| f.layout_job(job(&l.job, size)));
        let h = size * 1.3;
        let pos = Pos2::new(
            inner.center().x - galley.size().x / 2.0,
            y + (h - galley.size().y) / 2.0,
        );
        if l.warning {
            let bg = Rect::from_min_size(pos, galley.size()).expand2(Vec2::new(size * 0.4, 0.0));
            painter.rect_filled(bg, size * 0.2, REC);
        }
        painter.galley(pos, galley, CREAM);
        y += h;
    }
}

impl OsmtApp {
    /// Whether the Big clock is open.
    pub fn big_clock_open(&self) -> bool {
        self.ctl.big_clock().open
    }

    /// Opens or closes the Big clock (View → Big clock, transport button).
    pub fn set_big_clock_open(&mut self, open: bool) {
        let mut b = self.ctl.big_clock();
        if b.open != open {
            b.open = open;
            self.ctl.set_big_clock(b);
        }
    }

    /// The View menu's Big clock items.
    pub(super) fn big_clock_menu(&mut self, ui: &mut Ui) {
        let mut open = self.big_clock_open();
        if ui
            .checkbox(&mut open, "Big clock")
            .on_hover_text("A large clock in its own window, for a second monitor (FR-47)")
            .changed()
        {
            self.set_big_clock_open(open);
        }
        ui.menu_button("Big clock lines", |ui| self.clock_lines_menu(ui));
    }

    /// Switches for the lines and the time format.
    fn clock_lines_menu(&mut self, ui: &mut Ui) {
        let mut b = self.ctl.big_clock();
        let l = &mut b.lines;
        ui.checkbox(&mut l.main, "State and time");
        ui.checkbox(&mut l.time_of_day, "Time of day");
        ui.checkbox(&mut l.song, "Song (with a setlist)");
        ui.checkbox(&mut l.set, "Set ahead/behind (with a setlist)");
        ui.checkbox(&mut l.next, "Next song (with a setlist)");
        ui.checkbox(&mut l.schedule, "Schedule");
        ui.checkbox(&mut l.preflight, "Preflight failure");
        ui.checkbox(&mut l.warnings, "Warnings");
        ui.separator();
        let mut twelve = self.ctl.clock_12h();
        if ui.checkbox(&mut twelve, "12-hour time of day").changed() {
            self.ctl.set_clock_12h(twelve);
        }
        self.ctl.set_big_clock(b);
    }

    /// Draws the Big clock window when it is open.
    pub(super) fn big_clock_window(&mut self, ctx: &egui::Context, now: Instant) {
        let settings = self.ctl.big_clock();
        if !settings.open {
            self.flush_clock_place(now, true);
            self.clock.opened_at = None;
            return;
        }
        let (pos, size) = *self
            .clock
            .opened_at
            .get_or_insert((settings.pos, settings.size));
        let mut builder = ViewportBuilder::default()
            .with_title("Big clock - Open Soundcheck MT")
            .with_min_inner_size([200.0, 120.0])
            .with_inner_size(size.unwrap_or([720.0, 405.0]))
            .with_fullscreen(settings.fullscreen);
        if let Some(p) = pos {
            builder = builder.with_position(p);
        }
        let status = self.ctl.clock_status();
        let id = ViewportId::from_hash_of("osmt-big-clock");
        let mut close = false;
        let mut fullscreen = settings.fullscreen;
        let mut place = None;
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            let rect = ui.max_rect();
            let resp = ui.allocate_rect(rect, Sense::click());
            paint_clock(ui, rect, &status, settings.lines);
            resp.context_menu(|ui| {
                if ui.checkbox(&mut fullscreen, "Full screen (F11)").changed() {
                    ui.close();
                }
                ui.separator();
                self.clock_lines_menu(ui);
            });
            let (toggle, leave, closing, info) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::F11),
                    i.key_pressed(egui::Key::Escape),
                    i.viewport().close_requested(),
                    (i.viewport().outer_rect, i.viewport().inner_rect),
                )
            });
            if toggle || resp.double_clicked() {
                fullscreen = !fullscreen;
            }
            if leave {
                fullscreen = false;
            }
            close = closing;
            place = Some(info);
        });
        // The line switches may have changed inside the window.
        let mut b = self.ctl.big_clock();
        b.fullscreen = fullscreen;
        if close {
            b.open = false;
        }
        if let Some((Some(outer), Some(inner))) = place {
            if !fullscreen && !close {
                b.pos = Some([outer.min.x, outer.min.y]);
                b.size = Some([inner.width(), inner.height()]);
            }
        }
        if b.open != settings.open
            || b.fullscreen != settings.fullscreen
            || b.lines != settings.lines
        {
            self.ctl.set_big_clock(b);
            self.clock.unsaved = None;
        } else if b != settings {
            self.clock.unsaved = Some(b);
        }
        self.flush_clock_place(now, false);
    }

    /// Saves a moved or resized window's place, at most once a second
    /// (or now, with `now_anyway`).
    fn flush_clock_place(&mut self, now: Instant, now_anyway: bool) {
        let Some(b) = self.clock.unsaved else {
            return;
        };
        let due = self
            .clock
            .saved_at
            .is_none_or(|t| now.duration_since(t) >= SAVE_EVERY);
        if due || now_anyway {
            let mut keep = self.ctl.big_clock();
            keep.pos = b.pos;
            keep.size = b.size;
            self.ctl.set_big_clock(keep);
            self.clock.unsaved = None;
            self.clock.saved_at = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(l: &Line) -> String {
        l.job.iter().map(|(t, _)| t.as_str()).collect()
    }

    #[test]
    fn lines_follow_the_switches_and_the_setlist() {
        let mut c = ClockStatus {
            mode: TransportMode::Recording,
            main: "0:01:02.3".into(),
            time_of_day: "21:05:09".into(),
            ..ClockStatus::default()
        };
        let all = ClockLines::default();
        let l = clock_lines(&c, all);
        assert_eq!(
            l.iter().map(text).collect::<Vec<_>>(),
            ["REC  0:01:02.3", "21:05:09"]
        );
        c.setlist = true;
        c.song = "Opener".into();
        c.song_time = "4:12 / 4:00".into();
        c.song_over = true;
        c.set = "1:20 behind".into();
        c.behind = true;
        c.warning = Some("Dropouts: 3".into());
        c.preflight = Some("Preflight failed: Main drive".into());
        c.schedule = Some("Stops after 10 min of silence".into());
        let l = clock_lines(&c, all);
        assert_eq!(
            l.iter().map(text).collect::<Vec<_>>(),
            [
                "REC  0:01:02.3",
                "21:05:09",
                "Song  Opener   4:12 / 4:00",
                "Set  1:20 behind",
                "Next  –",
                "Stops after 10 min of silence",
                "Preflight failed: Main drive",
                "Dropouts: 3"
            ]
        );
        assert_eq!(l[2].job[2].1, AMBER);
        assert_eq!(l[3].job[1].1, AMBER);
        assert!(!l[5].warning);
        assert!(l[6].warning && l[7].warning);
        let some = ClockLines {
            time_of_day: false,
            set: false,
            warnings: false,
            preflight: false,
            schedule: false,
            ..all
        };
        let l = clock_lines(&c, some);
        assert_eq!(
            l.iter().map(text).collect::<Vec<_>>(),
            ["REC  0:01:02.3", "Song  Opener   4:12 / 4:00", "Next  –"]
        );
    }
}
