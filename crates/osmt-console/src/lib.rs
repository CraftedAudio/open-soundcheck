// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel names for Open Soundcheck MT (FR-28).
//!
//! - [`parse_channel_list`]: a CSV file or pasted table (`channel,name[,color]`).
//! - [`read_channels`]: a one-way read from a Behringer X32/M32 or Wing (OSC
//!   over UDP), a Yamaha TF, QL, CL, DM3 or DM7 (text protocol over TCP) or
//!   an Allen & Heath dLive or Avantis (MIDI over TCP, v0.4). The clients
//!   only ever send the queries on their fixed lists ([`X32Query`],
//!   [`WingQuery`], [`YamahaQuery`], [`AhQuery`]); none of them can change
//!   the console.
//! - [`SceneWatch`]: a background connection that reports scene recalls
//!   and reconnects when the console drops off (FR-28, Milestone 16).
//! - [`ImportPlan`]: the preview of what an import changes in a show, and
//!   applying it under the track rules (FR-18 to FR-22).
//! - [`read_console_mix`] and [`MixPlan`]: grabbing the fader levels,
//!   mutes and pans of an X32/M32, Wing or Yamaha console for the mixer
//!   (FR-41, v0.6), read-only.
//! - [`read_console_routing`] and [`RoutePlan`]: which channel strip
//!   feeds each recorder output, for each track's console channel: a
//!   Behringer Wing's USB outputs ([`read_wing_routing`], v0.7.1) or a
//!   Behringer X32 / Midas M32's card outputs ([`read_x32_routing`], v0.9).
//!   Other consoles cannot report their routing.
//!
//! Console colors map to the nearest FR-25 preset ([`colors`]).
//!
//! This crate has no audio, GUI or engine dependencies.

mod allen_heath;
pub mod colors;
mod csv;
mod error;
mod import;
mod mix;
mod osc;
mod read;
mod routing;
mod watch;
mod wing_routing;
mod x32_routing;
mod yamaha;

pub use allen_heath::{ah_channel_count, AhQuery, AVANTIS_CHANNELS, DLIVE_CHANNELS};
pub use csv::{parse_channel_list, CsvProblem, CsvResult};
pub use error::ConsoleError;
pub use import::{ImportOptions, ImportPlan, ImportRow, Mapping};
pub use mix::{
    read_console_mix, supports_mix_grab, wing_fader_db, wing_pan, x32_fader_db, x32_pan,
    yamaha_fader_db, yamaha_pan, ChannelMix, ConsoleFader, ConsoleMixRead, MixPlan, MixRow,
    MIX_TIMEOUT,
};
pub use osc::{
    read_wing_raw, reply_text, WingQuery, X32Query, WING_CHANNELS, X32_CHANNELS, X32_SCENES,
};
pub use read::{
    preflight_console, read_channels, read_console, resolve_address, ConsoleRead, DEFAULT_TIMEOUT,
};
pub use routing::{
    read_console_routing, supports_routing_read, ConsoleRouting, RoutePlan, RouteRow, UsbMatch,
    UsbStrip,
};
pub use watch::{scene_marker_name, SceneWatch, WatchEvent, WatchTiming};
pub use wing_routing::{
    read_wing_routing, StripInput, WingRouting, WingSource, WING_USB_OUTPUTS, WING_USER_SIGNALS,
};
pub use x32_routing::{
    card_block_tap, input_block_tap, output_source, read_x32_routing, strip_source, user_in_tap,
    user_out_tap, X32Input, X32OutputSource, X32Routing, X32StripSource, X32Tap, X32_AUX_OUTPUTS,
    X32_CARD_OUTPUTS, X32_OUTPUTS, X32_ROUTING_BLOCKS, X32_USER_INS, X32_USER_OUTS,
};
pub use yamaha::{yamaha_channel_limit, SceneBook, SceneNumber, YamahaQuery, YAMAHA_MAX_CHANNELS};

pub use osmt_core::{ConsoleKind, ConsoleRoute, ConsoleSettings, MIDI_CHANNELS};

/// One console input channel: its number, name and color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleChannel {
    /// 1-based console channel number.
    pub channel: u32,
    /// Name on the console (trimmed; may be empty).
    pub name: String,
    /// Color as `#RRGGBB` (a preset for console colors), or `None` for no
    /// color (off) or none given.
    pub color: Option<String>,
}
