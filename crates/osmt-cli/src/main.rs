// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli`: headless front end for Open Soundcheck MT.
//!
//! Milestone 1 placeholder: prints the version and the compiled-in audio
//! hosts. The `devices`, `meter`, `record` and `play` subcommands arrive in
//! Milestones 4 to 6.

fn main() {
    println!("osmt-cli {}", env!("CARGO_PKG_VERSION"));
    println!("audio hosts: {}", osmt_engine::available_hosts().join(", "));
}
