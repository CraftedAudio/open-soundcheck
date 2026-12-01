// SPDX-License-Identifier: GPL-3.0-or-later

//! "Open Soundcheck MT" desktop app.
//!
//! Placeholder until the eframe/egui GUI arrives in Milestone 7.

// Debug builds: abort if the audio callback allocates (NFR-01).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

/// Display name shown in the window title and About box.
const DISPLAY_NAME: &str = "Open Soundcheck MT";

fn main() {
    let hosts: Vec<String> = osmt_engine::list_hosts()
        .into_iter()
        .map(|h| {
            if h.is_default {
                format!("{} (default)", h.name)
            } else {
                h.name
            }
        })
        .collect();
    println!(
        "{DISPLAY_NAME} {}: GUI not implemented yet (Milestone 7). Audio hosts: {}",
        env!("CARGO_PKG_VERSION"),
        hosts.join(", ")
    );
}
