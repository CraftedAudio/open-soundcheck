// SPDX-License-Identifier: GPL-3.0-or-later

//! "Open Soundcheck MT" desktop app.
//!
//! Milestone 1 placeholder. The eframe/egui GUI arrives in Milestone 7.

/// Display name shown in the window title and About box.
const DISPLAY_NAME: &str = "Open Soundcheck MT";

fn main() {
    println!(
        "{DISPLAY_NAME} {}: GUI not implemented yet (Milestone 7). Audio hosts: {}",
        env!("CARGO_PKG_VERSION"),
        osmt_engine::available_hosts().join(", ")
    );
}
