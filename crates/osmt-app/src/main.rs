// SPDX-License-Identifier: GPL-3.0-or-later

//! "Open Soundcheck MT" desktop app.

// Release builds on Windows open no console window; the log goes to a file
// (see `init_logging`).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Mutex;

use osmt_app::settings::Settings;
use osmt_app::{Controller, OsmtApp, DISPLAY_NAME};
use tracing_subscriber::fmt::writer::MakeWriterExt;

// Debug builds: abort if the audio callback allocates (NFR-01).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

/// Logs to stderr and to `osmt.log` in the app's local data folder
/// (replaced at each start), which is where release builds without a
/// console leave their log.
fn init_logging() {
    let file = directories::ProjectDirs::from("org", "CraftedAudio", "Open Soundcheck MT")
        .map(|d| d.data_local_dir().to_path_buf())
        .and_then(|dir| {
            std::fs::create_dir_all(&dir).ok()?;
            std::fs::File::create(dir.join("osmt.log")).ok()
        });
    match file {
        Some(f) => tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(std::io::stderr.and(Mutex::new(f)))
            .init(),
        None => tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .init(),
    }
}

/// The app icon (assets/make_icon.py) for the window and taskbar.
fn window_icon() -> eframe::egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon-256.png"))
        .unwrap_or_else(|e| {
            tracing::warn!("window icon: {e}");
            eframe::egui::IconData::default()
        })
}

fn main() -> eframe::Result {
    init_logging();

    let path = Settings::default_path();
    let settings = path.as_deref().map(Settings::load).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(DISPLAY_NAME)
            .with_inner_size([1400.0, 860.0])
            .with_min_inner_size([900.0, 500.0])
            .with_icon(window_icon()),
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
