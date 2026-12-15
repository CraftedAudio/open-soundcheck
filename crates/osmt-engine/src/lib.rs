// SPDX-License-Identifier: GPL-3.0-or-later

//! Real-time audio engine for Open Soundcheck MT.
//!
//! - Host/device discovery (FR-01, FR-02).
//! - Input streams with lock-free peak meters (FR-11, NFR-01).
//! - [`Recorder`]: capture ring, disk writer thread, takes, gapless splice,
//!   markers, waveform peaks, disk-space guard (FR-05, FR-10, FR-12, FR-14,
//!   FR-23, NFR-03, NFR-04, NFR-09), with an optional backup copy written by
//!   its own thread (FR-32).
//! - A deterministic fake device for tests (`fake-device` feature).
//! - Windows: ASIO in every build, and `open_asio_control_panel` (FR-01).
//!
//! - [`Player`]: disk reader thread, playback ring, routing by current channel,
//!   seek, seamless loop, mute/solo (FR-08, FR-09, FR-14, FR-21, FR-22).
//! - [`load_peaks`] / [`PeakLoader`]: waveform peaks from the cache, rebuilt
//!   from the WAV when missing or stale (FR-12, NFR-10).
//!
//! - [`Exporter`] / [`export_sections`]: export a range, or every marker
//!   section, to stems in `Exports/` (FR-16).
//!
//! - [`PreflightJob`]: the checks before a show and their report (FR-45).
//!
//! - [`recover`]: rebuild a session after a crash; [`disk_time_left`]
//!   (FR-07, FR-13, NFR-04).
//!
//! - Play tracks (FR-31, NFR-11): [`convert`] / [`MediaJob`] turn audio
//!   files into show-rate media; [`Recorder::open_play_output`] plays fixed
//!   segments while recording; the [`Player`] plays segments from their
//!   current positions.
//!
//! - [`StripProcessor`]: a track's channel strip (FR-48), never run in an
//!   audio callback (NFR-15).
//!
//! Front ends use only this public API.

mod automark;
mod awake;
mod backup;
mod bounce;
mod capture;
mod click;
mod device;
mod error;
mod export;
#[cfg(feature = "fake-device")]
mod fake;
mod flac;
mod input;
mod loudness;
mod media;
mod meters;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod mix_golden;
mod mix_source;
mod mp3;
mod output;
mod peaks;
mod player;
mod playout;
mod preflight;
mod preroll;
mod recorder;
mod recovery;
mod report;
mod section_mix;
mod slot_mixer;
mod stereo;
mod strip;
mod strip_run;

#[cfg(windows)]
mod asio_panel;
#[cfg(windows)]
pub use asio_panel::open_asio_control_panel;
pub use awake::StayAwake;
pub use backup::{BackupHook, BackupOptions, BackupState};
pub use bounce::{bounce, BounceEvent, BounceResult, BouncedFile, Bouncer, LOUDNESS_TOLERANCE_LU};
pub use click::click_sound;
#[cfg(windows)]
pub use device::asio_has_drivers;
pub use device::{
    default_host_name, list_devices, list_hosts, open_device, open_output_device,
    stereo_default_host, Device, DeviceInfo, HostInfo, STANDARD_RATES,
};
pub use error::{EngineError, Result};
pub use export::{export_daw_project, export_sections, ExportEvent, ExportResult, Exporter};
#[cfg(feature = "fake-device")]
pub use fake::{
    counter_sample, decode_counter, FakeConfig, FakeSignal, FakeSource, FakeSpeed,
    COUNTER_FRAME_BITS, FAKE_HOST,
};
pub use input::{open_input, InputConfig, InputStream, StreamStats};
pub use media::{
    convert, probe, ChannelChoice, ConvertRequest, Converted, MediaEvent, MediaInfo, MediaJob,
};
pub use meters::{to_db, MeterReader, MeterValue, Meters, CLIP_LEVEL, MIN_DB};
pub use output::OutputConfig;
pub use peaks::{load_media_peaks, load_peaks, PeakLoader, PeakResult};
pub use player::{Player, PlayerEvent, PlayerOptions, Route, DEFAULT_PLAYBACK_RING_SECONDS};
pub use playout::PlayLane;
pub use preflight::{
    device_facts, latest_preflight, run_preflight, ExtraChecks, OpenTestFile, PreflightEvent,
    PreflightJob, PreflightRequest, TestFile, WriteTest,
};
pub use preroll::{pre_roll_plan, PreRollInfo, PRE_ROLL_MAX_BYTES, PRE_ROLL_SIGNAL};
pub use recorder::{
    AutoSplice, FreeSpaceFn, MarkerEdit, Recorder, RecorderEvent, RecorderOptions, StopReason,
    DEFAULT_RING_SECONDS,
};
pub use recovery::{disk_time_left, needs_recovery, recover, Recovery};
pub use report::{latest_report, make_report, measure_wav, ReportEvent, Reporter};
pub use section_mix::RAMP_SECONDS as SECTION_RAMP_SECONDS;
pub use stereo::{MixBus, StereoOut, StereoStatus, StereoTarget, DEFAULT_STEREO_LATENCY_MS};
pub use strip::{strip_curve, StripProcessor};
pub use strip_run::{StripMeters, StripReading};

// Unit tests run the callback under assert_no_alloc; this makes any
// allocation inside it abort the test binary.
// (Debug builds only: assert_no_alloc compiles the checker out of release.)
#[cfg(all(test, debug_assertions))]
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

    /// FR-01: ASIO is required on Windows: fails if the ASIO host is
    /// missing from the build.
    #[cfg(windows)]
    #[test]
    fn asio_host_compiled_in() {
        assert!(
            cpal::available_hosts().contains(&cpal::HostId::Asio),
            "ASIO host missing from the Windows build; hosts: {:?}",
            list_hosts()
        );
    }

    /// FR-01: ASIO is the default host whenever an ASIO driver is installed.
    #[cfg(windows)]
    #[test]
    fn asio_is_default_when_a_driver_exists() {
        assert_eq!(default_host_name() == "ASIO", asio_has_drivers());
    }
}
