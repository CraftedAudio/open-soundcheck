// SPDX-License-Identifier: GPL-3.0-or-later

//! Show config and recording-session model for Open Soundcheck MT.
//!
//! This crate will hold the `.osmt` show config and `session.json` types,
//! track count / default name / channel rules (FR-18 to FR-22), take
//! numbering and file-name sanitizing (FR-05, FR-14, FR-23).
//! It has no audio or GUI dependencies. Implemented in Milestone 3.

/// The short name used for binaries, the config directory and file prefixes.
pub const SHORT_NAME: &str = "osmt";

/// File extension of a show config file (FR-21), without the leading dot.
pub const SHOW_CONFIG_EXTENSION: &str = "osmt";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_avoid_osc() {
        // "osc" means Open Sound Control in pro audio; never use it (SPEC.md Naming).
        assert_eq!(SHORT_NAME, "osmt");
        assert_eq!(SHOW_CONFIG_EXTENSION, "osmt");
    }
}
