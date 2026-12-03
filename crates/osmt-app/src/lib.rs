// SPDX-License-Identifier: GPL-3.0-or-later

//! "Open Soundcheck MT" desktop app (eframe/egui).
//!
//! - [`controller`]: app state and the link to the engine (no drawing).
//! - [`app`]: the egui front end: device picker, show editor, track lanes
//!   with live waveforms, meter bridge, transport, takes and markers.
//! - [`brand`]: Crafted Audio mark and the About window (see TRADEMARKS.md).
//! - [`manual`]: Help → User manual opens the bundled PDF.
//! - Small pure helpers: [`selection`], [`timeline`], [`waveforms`],
//!   [`record_safe`], [`settings`].

pub mod app;
pub mod brand;
pub mod controller;
pub mod manual;
pub mod record_safe;
pub mod selection;
pub mod settings;
pub mod timeline;
pub mod waveforms;

/// Display name shown in the window title.
pub const DISPLAY_NAME: &str = "Open Soundcheck MT";

pub use app::OsmtApp;
pub use controller::Controller;
