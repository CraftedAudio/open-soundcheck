// SPDX-License-Identifier: GPL-3.0-or-later

//! Real-time audio engine for Open Soundcheck MT.
//!
//! - Host/device discovery (FR-01, FR-02).
//! - Input streams with lock-free peak meters (FR-11, NFR-01).
//! - [`Recorder`]: capture ring, disk writer thread, takes, gapless splice,
//!   markers, waveform peaks, disk-space guard (FR-05, FR-10, FR-12, FR-14,
//!   FR-23, NFR-03, NFR-04, NFR-09).
//! - A deterministic fake device for tests (`fake-device` feature).
//!
//! - [`Player`]: disk reader thread, playback ring, routing by current channel,
//!   seek, seamless loop, mute/solo (FR-08, FR-09, FR-14, FR-21, FR-22).
//! - [`load_peaks`] / [`PeakLoader`]: waveform peaks from the cache, rebuilt
//!   from the WAV when missing or stale (FR-12, NFR-10).
//!
//! - [`recover`]: rebuild a session after a crash; [`disk_time_left`]
//!   (FR-07, FR-13, NFR-04).
//!
//! Front ends use only this public API.

mod capture;
mod device;
mod error;
#[cfg(feature = "fake-device")]
mod fake;
mod input;
mod meters;
mod output;
mod peaks;
mod player;
mod recorder;
mod recovery;

#[cfg(all(windows, feature = "asio"))]
pub use device::asio_has_drivers;
pub use device::{
    default_host_name, list_devices, list_hosts, open_device, Device, DeviceInfo, HostInfo,
    STANDARD_RATES,
};
pub use error::{EngineError, Result};
#[cfg(feature = "fake-device")]
pub use fake::{
    counter_sample, decode_counter, FakeConfig, FakeSignal, FakeSource, FakeSpeed,
    COUNTER_FRAME_BITS, FAKE_HOST,
};
pub use input::{open_input, InputConfig, InputStream, StreamStats};
pub use meters::{to_db, MeterReader, MeterValue, Meters, CLIP_LEVEL, MIN_DB};
pub use output::OutputConfig;
pub use peaks::{load_peaks, PeakLoader, PeakResult};
pub use player::{Player, PlayerEvent, PlayerOptions, Route, DEFAULT_PLAYBACK_RING_SECONDS};
pub use recorder::{
    AutoSplice, FreeSpaceFn, Recorder, RecorderEvent, RecorderOptions, StopReason,
    DEFAULT_RING_SECONDS,
};
pub use recovery::{disk_time_left, needs_recovery, recover, Recovery};

// Unit tests run the callback under assert_no_alloc; this makes any
// allocation inside it abort the test binary.
#[cfg(test)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_listed_with_one_default() {
        let hosts = list_hosts();
        assert!(hosts.iter().any(|h| h.name == FAKE_HOST));
        assert!(hosts.iter().filter(|h| h.is_default).count() <= 1);
        // Listing the default host's devices must not panic, even on CI
        // runners without audio hardware.
        let _ = list_devices(&default_host_name());
    }

    /// FR-01: ASIO is required on Windows. With the `asio` feature on, this
    /// fails if the ASIO host is missing from the build. ASIO is temporarily
    /// opt-in (docs/decisions.md); the gate then becomes `cfg(windows)` again,
    /// so a build without ASIO does not compile its tests.
    #[cfg(all(windows, feature = "asio"))]
    #[test]
    fn asio_host_compiled_in() {
        assert!(
            cpal::available_hosts().contains(&cpal::HostId::Asio),
            "ASIO host missing from the Windows build; hosts: {:?}",
            list_hosts()
        );
    }

    /// FR-01: ASIO is the default host whenever an ASIO driver is installed.
    #[cfg(all(windows, feature = "asio"))]
    #[test]
    fn asio_is_default_when_a_driver_exists() {
        assert_eq!(default_host_name() == "ASIO", asio_has_drivers());
    }
}
