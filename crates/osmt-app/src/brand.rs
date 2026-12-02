// SPDX-License-Identifier: GPL-3.0-or-later
//
// This file draws the Crafted Audio logo. The code is GPL-3.0-or-later,
// but the Crafted Audio name and logo are trademarks of Crafted Audio and
// are not licensed under the GPL (GPLv3 section 7(e)). See TRADEMARKS.md;
// a modified version you distribute must remove or replace them.

//! Crafted Audio branding: the logo mark (drawn as shapes, so no image
//! file is built in), the small mark in the menu bar and the About window.

use eframe::egui::{
    self, pos2, vec2, Align, Color32, CornerRadius, Layout, Rect, RichText, Sense, Stroke, Ui,
};

use crate::DISPLAY_NAME;

/// The company that makes the app.
pub const COMPANY: &str = "Crafted Audio";
/// The source repository.
pub const REPO_URL: &str = "https://github.com/CraftedAudio/open-soundcheck";
/// Crafted Audio on GitHub.
pub const COMPANY_URL: &str = "https://github.com/CraftedAudio";
/// The license text.
pub const LICENSE_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";

/// Brand colours (assets/brand/README.md).
const TILE: Color32 = Color32::from_rgb(0x2A, 0x2A, 0x30);
const COPPER: Color32 = Color32::from_rgb(0xA0, 0x69, 0x41);
const ORANGE: Color32 = Color32::from_rgb(0xD9, 0x8A, 0x50);
const CREAM: Color32 = Color32::from_rgb(0xF5, 0xEF, 0xE6);

/// The six bars as (x offset, half height), in units of the ring radius,
/// measured from `assets/brand/crafted-audio/crafted-audio-mark.png`.
const BARS: [(f32, f32); 6] = [
    (-0.668, 0.203),
    (-0.403, 0.394),
    (-0.141, 0.585),
    (0.141, 0.585),
    (0.403, 0.394),
    (0.668, 0.203),
];
const BAR_WIDTH: f32 = 0.16;
const RING_WIDTH: f32 = 0.07;

/// Paints the Crafted Audio mark (tile, copper ring, bars) into `rect`.
pub fn paint_mark(painter: &egui::Painter, rect: Rect) {
    let size = rect.width().min(rect.height());
    let rect = Rect::from_center_size(rect.center(), vec2(size, size));
    painter.rect_filled(rect, CornerRadius::same(radius(size * 0.2)), TILE);
    let c = rect.center();
    let r = size * 0.4;
    painter.circle_stroke(c, r, Stroke::new((r * RING_WIDTH).max(1.0), COPPER));
    let w = (r * BAR_WIDTH).max(1.0);
    for (i, (dx, half)) in BARS.into_iter().enumerate() {
        let bar = Rect::from_center_size(pos2(c.x + dx * r, c.y), vec2(w, 2.0 * half * r));
        let color = if i == 2 || i == 3 { ORANGE } else { CREAM };
        painter.rect_filled(bar, CornerRadius::same(radius(w / 2.0)), color);
    }
}

fn radius(r: f32) -> u8 {
    // A corner radius is at most half a small shape, so it fits in a u8.
    r.round().clamp(0.0, 255.0) as u8
}

/// The mark and "Crafted Audio" for the right end of the menu bar.
/// Returns true when clicked (to open the About window).
pub fn menu_mark(ui: &mut Ui) -> bool {
    let mut clicked = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let (rect, mark) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
        paint_mark(ui.painter(), rect);
        let name = ui.add(
            egui::Label::new(
                RichText::new(COMPANY)
                    .small()
                    .color(ui.visuals().weak_text_color()),
            )
            .sense(Sense::click()),
        );
        let hover = format!("About {DISPLAY_NAME}");
        clicked = mark.on_hover_text(&hover).clicked() || name.on_hover_text(hover).clicked();
    });
    clicked
}

/// The About window (Help → About).
pub fn about_window(ctx: &egui::Context, open: &mut bool) {
    egui::Window::new(format!("About {DISPLAY_NAME}"))
        .open(open)
        .collapsible(false)
        .resizable(false)
        .default_width(420.0)
        .show(ctx, about_body);
}

fn about_body(ui: &mut Ui) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
        paint_mark(ui.painter(), rect);
        ui.vertical(|ui| {
            ui.label(RichText::new(DISPLAY_NAME).heading().strong());
            ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
            ui.label(RichText::new(format!("by {COMPANY}")).color(ORANGE));
        });
    });
    ui.add_space(8.0);
    ui.label("Multitrack recorder and player for live sound and virtual soundcheck.");
    ui.add_space(8.0);
    ui.label(format!("Copyright © {COMPANY} and contributors."));
    ui.label(
        "Free software under the GNU General Public License, version 3 or later. \
         It comes with ABSOLUTELY NO WARRANTY.",
    );
    ui.label(format!(
        "{COMPANY} and the {COMPANY} logo are trademarks of {COMPANY} and are not \
         covered by the GPL (see TRADEMARKS.md)."
    ));
    if cfg!(windows) {
        ui.label("ASIO is a trademark and software of Steinberg Media Technologies GmbH.");
    }
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.hyperlink_to("Source code", REPO_URL);
        ui.label("·");
        ui.hyperlink_to("License (GPL-3.0)", LICENSE_URL);
        ui.label("·");
        ui.hyperlink_to(COMPANY, COMPANY_URL);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_paints_at_menu_and_about_sizes() {
        let ctx = egui::Context::default();
        for size in [12.0, 18.0, 56.0, 512.0] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_mark(
                    ui.painter(),
                    Rect::from_min_size(pos2(0.0, 0.0), vec2(size, size)),
                );
            });
            // No GPU here.
            out.textures_delta.clear();
            // Tile + ring + six bars.
            assert_eq!(out.shapes.len(), 8, "size {size}");
        }
    }
}
