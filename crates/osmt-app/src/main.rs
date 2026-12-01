// SPDX-License-Identifier: GPL-3.0-or-later

//! "Open Soundcheck MT" desktop app.

use osmt_app::settings::Settings;
use osmt_app::{Controller, OsmtApp, DISPLAY_NAME};

// Debug builds: abort if the audio callback allocates (NFR-01).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

fn main() -> eframe::Result {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();

    let path = Settings::default_path();
    let settings = path.as_deref().map(Settings::load).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(DISPLAY_NAME)
            .with_inner_size([1400.0, 860.0])
            .with_min_inner_size([900.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        DISPLAY_NAME,
        options,
        Box::new(move |_cc| {
            let ctl = Controller::new(settings, path);
            Ok(Box::new(OsmtApp::new(ctl)))
        }),
    )
}
