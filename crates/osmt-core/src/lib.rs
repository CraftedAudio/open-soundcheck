// SPDX-License-Identifier: GPL-3.0-or-later

//! Show config and recording-session model for Open Soundcheck MT.
//!
//! - [`ShowConfig`]: the reusable `.osmt` file with track count, names and
//!   channel numbers, and the track rules of FR-18 to FR-22.
//! - [`Session`]: `session.json` in a recording folder, with a snapshot of the
//!   show, takes and markers (FR-13, FR-14, FR-21, FR-23).
//! - [`naming`]: file-name sanitizing, duplicate suffixes and take names.
//! - [`RecordingFolder`]: folder layout and take-number allocation.
//! - [`ExportSection`] and export names: what an export covers (FR-16, FR-24).
//! - [`daw`]: Reaper and DAWproject projects for a recording (FR-37).
//! - [`automark`]: auto-marker settings and the song start/end detector (FR-27).
//! - [`ConsoleSettings`]: which console channel names are read from (FR-28).
//! - [`strip`] and [`strip_presets`]: the channel strip's settings and
//!   factory presets (FR-48).
//! - [`setlist`]: setlist, pacing and tap tempo (FR-29, FR-30).
//! - [`click`]: click settings, tempo and the beat grid (FR-30).
//! - [`segment`]: play-track segments and where they play (FR-31).
//!
//! Both file types carry a `format` and a `version`; newer versions are
//! refused and older ones migrated on load.
//!
//! This crate has no audio or GUI dependencies.

pub mod automark;
pub mod bounce;
pub mod click;
mod console;
pub mod daw;
mod error;
mod export;
mod folder;
mod io;
pub mod mix;
pub mod naming;
pub mod preflight;
pub mod report;
pub mod schedule;
pub mod segment;
mod session;
pub mod setlist;
mod show;
pub mod stats;
pub mod strip;
pub mod strip_presets;
pub mod user_presets;

pub use automark::{AutoEvent, AutoMarker, AutoMarkerSettings, AutoState};
pub use bounce::{BounceFormat, BounceItem, BounceRange, BounceSettings, BounceTags};
pub use click::{ClickSettings, ClickSound, Tempo};
pub use console::{ConsoleKind, ConsoleSettings, MIDI_CHANNELS};
pub use daw::{write_daw_project, DawFormat, DawOptions, DawProject};
pub use error::{CoreError, Result};
pub use export::{
    export_bext_description, export_file_name, numbered_export_name, ExportDir, ExportSection,
};
pub use folder::{
    BackupFolder, RecordingFolder, TakeAllocation, AUDIO_DIR, AUTOSAVE_FILE, EXPORTS_DIR,
    PEAKS_DIR, RECOVERY_DIR, REPORTS_DIR, SESSION_FILE,
};
pub use mix::{
    clean_mix_level, clean_pan, clean_send, listen_gains, listen_gains_in, mix_gains_in,
    mix_level_gain, pan_gains, send_gain, BaseMix, GainSchedule, MixEdit, MixEntry, MixSnapshot,
    StereoMix, TrackGains, TrackMix, MAX_MIX_DB, MAX_SEND_DB, MIN_SEND_DB, MIX_OFF_DB,
};
pub use preflight::{
    check_strips, preflight_file_name, preflight_html, Check, CheckKind, CheckStatus, DeviceFacts,
    DriveFacts, DriveRole, PreflightResult, TrackLevel,
};
pub use report::{report_file_name, report_html, ReportInput, ReportRun};
pub use schedule::{
    schedule_folder_name, unique_folder, Schedule, ScheduleAction, ScheduleInput, ScheduleState,
    Scheduler, StartBy, StartMode,
};
pub use segment::{placements, Anchor, Placement, Run, Segment, Unplaced};
pub use session::{
    rfc3339_utc, BackupLink, DeviceInfo, Marker, MarkerKind, MarkerSource, MarkerTempo, MarkerVia,
    NewMarker, PlaybackFile, Session, ShowFolder, Take, TakeFile, SESSION_FORMAT, SESSION_VERSION,
};
pub use setlist::{pacing, Pacing, Setlist, SetlistCursor, Song, TapTempo};
pub use show::{
    clean_pre_roll, default_track_name, normalize_color, preset_color, ConsoleRoute, SampleFormat,
    ShowConfig, Track, TrackMode, DEFAULT_PREFLIGHT_LISTEN_S, DEFAULT_PRE_ROLL_S,
    DEFAULT_SAMPLE_RATE, MAX_PLAY_OFFSET_MS, MAX_PREFLIGHT_LISTEN_S, MAX_PRE_ROLL_S, MAX_TRACKS,
    MIN_PREFLIGHT_LISTEN_S, MIN_PRE_ROLL_S, MIN_TRACKS, PRESET_COLORS, PRESET_NAMES, SHOW_FORMAT,
    SHOW_VERSION,
};
pub use stats::{FileStats, LevelStats};
pub use strip::{LightStrip, SChannelStrip, Strip, StripKind};
pub use user_presets::{PresetError, UserPreset, UserPresets};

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
