// SPDX-License-Identifier: GPL-3.0-or-later

//! Real-time audio engine for Open Soundcheck MT.
//!
//! Will own device selection (cpal), the lock-free capture and playback
//! rings, the disk writer and reader threads, the transport and the fake
//! test device. Front ends talk to it only through its command/event API.
//! Device and meter support lands in Milestone 4.

/// Names of the audio host APIs compiled into this build, in cpal's order
/// (e.g. `["ASIO", "WASAPI"]` on Windows, `["CoreAudio"]` on macOS).
pub fn available_hosts() -> Vec<&'static str> {
    cpal::available_hosts()
        .into_iter()
        .map(|id| id.name())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_least_one_host() {
        assert!(!available_hosts().is_empty());
    }

    /// FR-01: ASIO is required on Windows. This fails the Windows CI job if
    /// the build was made without cpal's `asio` feature: `HostId::Asio` then
    /// does not exist, so the test does not even compile.
    #[cfg(windows)]
    #[test]
    fn asio_host_compiled_in() {
        assert!(
            cpal::available_hosts().contains(&cpal::HostId::Asio),
            "ASIO host missing from the Windows build; hosts: {:?}",
            available_hosts()
        );
    }
}
