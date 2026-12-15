// SPDX-License-Identifier: GPL-3.0-or-later

//! Preflight (FR-45): the checks before a show, their rules and the report.
//!
//! Each check is passed, a warning or a failure with a one-line reason.
//! This module holds the results and the rules that need no hardware: the
//! engine measures (device, levels, drives, memory, power) and the front
//! ends add the checks only they have settings for (console, stereo-mix
//! device, MIDI, remote ports). [`preflight_html`] renders the report.
//! Preflight never blocks Record (FR-45) and never runs while recording
//! (NFR-14).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset, NaiveDateTime};
use serde::Serialize;

use crate::report::{db, esc, STYLE};
use crate::setlist::format_duration;
use crate::stats::SILENCE_DB;
use crate::{SampleFormat, ShowConfig};

/// A track that never reaches this level while Preflight listens has no
/// signal (FR-45), in dBFS.
pub const SIGNAL_DB: f64 = -60.0;
/// A sample at or above this magnitude clips (as the input meters).
pub const CLIP_LINEAR: f32 = 0.9999;
/// Planned show length without a setlist with targets, in seconds.
pub const DEFAULT_PLANNED_S: u64 = 3 * 3600;
/// The drives need time for the planned length × this (FR-45).
pub const DISK_MARGIN: f64 = 1.5;
/// The write test writes this many seconds of the armed tracks' data…
pub const WRITE_TEST_SECONDS: f64 = 10.0;
/// …at this many times the rate they need (FR-45).
pub const WRITE_TEST_FACTOR: f64 = 3.0;
/// Free memory to spare after the pre-roll (FR-45), in bytes.
pub const MEMORY_SPARE_BYTES: u64 = 1 << 30;

/// A check's result, from best to worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    /// Fine.
    Passed,
    /// Look at it; recording works.
    Warning,
    /// Fix it before the show (Record still works).
    Failed,
}

impl CheckStatus {
    /// `passed`, `warning`, `failed`.
    pub fn label(self) -> &'static str {
        match self {
            CheckStatus::Passed => "passed",
            CheckStatus::Warning => "warning",
            CheckStatus::Failed => "failed",
        }
    }
}

/// What a check looks at, in report order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    /// The device opens at the show's rate; buffer size; ASIO on Windows.
    Device,
    /// Armed record tracks are available; shared channels.
    Tracks,
    /// Every armed record track has signal without clipping.
    Signal,
    /// The main drive: time, write speed, file system.
    MainDrive,
    /// The backup drive (FR-32), when a backup is set.
    BackupDrive,
    /// The pre-roll fits in free memory.
    Memory,
    /// The computer can be kept awake; battery.
    Power,
    /// The console answers with matching names (when set).
    Console,
    /// Play-track media and the click (when the show has them).
    Media,
    /// The stereo-mix device (when on).
    StereoDevice,
    /// The channel strips' load (when any is on, FR-48).
    Strips,
    /// The MIDI input port (when on).
    Midi,
    /// The remote and share ports (when on).
    Ports,
}

impl CheckKind {
    /// The check's name as shown.
    pub fn title(self) -> &'static str {
        match self {
            CheckKind::Device => "Device",
            CheckKind::Tracks => "Tracks",
            CheckKind::Signal => "Signal",
            CheckKind::MainDrive => "Main drive",
            CheckKind::BackupDrive => "Backup drive",
            CheckKind::Memory => "Memory",
            CheckKind::Power => "Power",
            CheckKind::Console => "Console",
            CheckKind::Media => "Play-track media",
            CheckKind::StereoDevice => "Stereo-mix device",
            CheckKind::Strips => "Strips",
            CheckKind::Midi => "MIDI input",
            CheckKind::Ports => "Remote ports",
        }
    }
}

/// One check's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// What was checked.
    pub kind: CheckKind,
    /// Passed, warning or failed.
    pub status: CheckStatus,
    /// One line: why.
    pub reason: String,
    /// More lines for the report (e.g. each track or name difference).
    pub details: Vec<String>,
}

impl Check {
    /// A check without details.
    pub fn new(kind: CheckKind, status: CheckStatus, reason: impl Into<String>) -> Self {
        Check {
            kind,
            status,
            reason: reason.into(),
            details: Vec::new(),
        }
    }

    /// A passed check.
    pub fn passed(kind: CheckKind, reason: impl Into<String>) -> Self {
        Check::new(kind, CheckStatus::Passed, reason)
    }

    /// A warning.
    pub fn warning(kind: CheckKind, reason: impl Into<String>) -> Self {
        Check::new(kind, CheckStatus::Warning, reason)
    }

    /// A failure.
    pub fn failed(kind: CheckKind, reason: impl Into<String>) -> Self {
        Check::new(kind, CheckStatus::Failed, reason)
    }

    /// With these details.
    pub fn with_details(mut self, details: Vec<String>) -> Self {
        self.details = details;
        self
    }
}

/// The device as Preflight found it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceFacts {
    /// Audio host (e.g. ASIO, CoreAudio).
    pub host: String,
    /// Device name.
    pub name: String,
    /// The rate its input runs at, in Hz.
    pub sample_rate: u32,
    /// Its buffer in frames, when known.
    pub buffer_frames: Option<u32>,
    /// Input channels.
    pub inputs: u32,
}

/// The device check (FR-45): `device` is `None` when it could not be
/// opened (`error` says why). On Windows (`windows`), a host other than
/// ASIO is a warning.
pub fn check_device(
    device: Option<&DeviceFacts>,
    error: Option<&str>,
    show_rate: u32,
    windows: bool,
) -> Check {
    let Some(d) = device else {
        return Check::failed(
            CheckKind::Device,
            match error {
                Some(e) => format!("The audio device did not open: {e}"),
                None => "No audio device is selected.".to_owned(),
            },
        );
    };
    let buffer = d
        .buffer_frames
        .map_or("buffer size not reported".to_owned(), |b| {
            format!(
                "buffer {b} frames ({:.1} ms)",
                f64::from(b) * 1000.0 / f64::from(d.sample_rate.max(1))
            )
        });
    let details = vec![
        format!("{} ({}), {} inputs", d.name, d.host, d.inputs),
        format!("{} Hz, {buffer}", d.sample_rate),
    ];
    if d.sample_rate != show_rate {
        return Check::failed(
            CheckKind::Device,
            format!(
                "{} runs at {} Hz, the show is set to {} Hz.",
                d.name, d.sample_rate, show_rate
            ),
        )
        .with_details(details);
    }
    if windows && !d.host.eq_ignore_ascii_case("ASIO") {
        return Check::warning(
            CheckKind::Device,
            format!(
                "{} runs through {}, not ASIO: install the interface's ASIO driver.",
                d.name, d.host
            ),
        )
        .with_details(details);
    }
    Check::passed(
        CheckKind::Device,
        format!("{} at {} Hz, {buffer}.", d.name, d.sample_rate),
    )
    .with_details(details)
}

/// `Track 5 "Kick"`.
fn track_label(number: usize, name: &str) -> String {
    format!("Track {number} \"{name}\"")
}

/// The tracks check (FR-45, FR-22): at least one record track is armed,
/// every armed one is available on a device with `inputs` channels, and
/// armed tracks sharing a channel (a warning).
pub fn check_tracks(show: &ShowConfig, inputs: u32) -> Check {
    let armed: Vec<(usize, &crate::Track)> = show
        .tracks()
        .iter()
        .enumerate()
        .filter(|(_, t)| t.armed && !t.is_play())
        .map(|(i, t)| (i + 1, t))
        .collect();
    if armed.is_empty() {
        return Check::failed(CheckKind::Tracks, "No track is armed.");
    }
    let unavailable: Vec<String> = armed
        .iter()
        .filter(|(_, t)| t.channel > inputs)
        .map(|(n, t)| {
            format!(
                "{}: channel {} is above the device's {} inputs",
                track_label(*n, &t.name),
                t.channel,
                inputs
            )
        })
        .collect();
    if !unavailable.is_empty() {
        return Check::failed(
            CheckKind::Tracks,
            format!(
                "{} armed track{} cannot record: channel above the device's {} inputs.",
                unavailable.len(),
                plural(unavailable.len()),
                inputs
            ),
        )
        .with_details(unavailable);
    }
    let mut shared = Vec::new();
    let mut channels: Vec<u32> = armed.iter().map(|(_, t)| t.channel).collect();
    channels.sort_unstable();
    channels.dedup();
    for ch in channels {
        let on: Vec<String> = armed
            .iter()
            .filter(|(_, t)| t.channel == ch)
            .map(|(n, t)| track_label(*n, &t.name))
            .collect();
        if on.len() > 1 {
            shared.push(format!("Channel {ch}: {}", on.join(", ")));
        }
    }
    if !shared.is_empty() {
        return Check::warning(
            CheckKind::Tracks,
            format!(
                "{} armed, {} channel{} shared by several tracks.",
                armed.len(),
                shared.len(),
                plural(shared.len())
            ),
        )
        .with_details(shared);
    }
    Check::passed(
        CheckKind::Tracks,
        format!(
            "{} track{} armed, all available.",
            armed.len(),
            plural(armed.len())
        ),
    )
}

/// What one armed record track was heard at while Preflight listened.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TrackLevel {
    /// Track number (position in the show).
    pub number: usize,
    /// Name.
    pub name: String,
    /// Channel.
    pub channel: u32,
    /// Highest sample in dBFS ([`SILENCE_DB`] for none); `None` when the
    /// track is unavailable and was not heard.
    pub peak_db: Option<f64>,
    /// Whether it clipped.
    pub clipped: bool,
}

impl TrackLevel {
    /// Whether it never reached [`SIGNAL_DB`].
    pub fn no_signal(&self) -> bool {
        self.peak_db.is_some_and(|p| p < SIGNAL_DB)
    }
}

/// dBFS of a linear peak, floored at [`SILENCE_DB`].
pub fn peak_db(linear: f32) -> f64 {
    let a = f64::from(linear.abs());
    if a > 0.0 {
        (20.0 * a.log10()).max(SILENCE_DB)
    } else {
        SILENCE_DB
    }
}

/// The level of every armed record track from `peaks`: the highest
/// sample heard on each device input (0-based, linear). Tracks on a
/// channel beyond `peaks` were not heard.
pub fn track_levels(show: &ShowConfig, peaks: &[f32]) -> Vec<TrackLevel> {
    show.tracks()
        .iter()
        .enumerate()
        .filter(|(_, t)| t.armed && !t.is_play())
        .map(|(i, t)| {
            let peak = usize::try_from(t.channel)
                .ok()
                .and_then(|c| c.checked_sub(1))
                .and_then(|c| peaks.get(c))
                .copied();
            TrackLevel {
                number: i + 1,
                name: t.name.clone(),
                channel: t.channel,
                peak_db: peak.map(peak_db),
                clipped: peak.is_some_and(|p| p.abs() >= CLIP_LINEAR),
            }
        })
        .collect()
}

/// The signal check (FR-45): an armed track that never reached −60 dBFS
/// in `listen_s` seconds, or that clipped, is a warning.
pub fn check_signal(levels: &[TrackLevel], listen_s: u32) -> Check {
    let heard: Vec<&TrackLevel> = levels.iter().filter(|l| l.peak_db.is_some()).collect();
    if heard.is_empty() {
        return Check::warning(CheckKind::Signal, "No armed track could be heard.");
    }
    let mut details = Vec::new();
    let silent: Vec<&&TrackLevel> = heard.iter().filter(|l| l.no_signal()).collect();
    let clipped: Vec<&&TrackLevel> = heard.iter().filter(|l| l.clipped).collect();
    for l in &silent {
        details.push(format!(
            "{} (ch {}): no signal: muted, unpatched or not playing yet?",
            track_label(l.number, &l.name),
            l.channel
        ));
    }
    for l in &clipped {
        details.push(format!(
            "{} (ch {}): clipped, peak {}",
            track_label(l.number, &l.name),
            l.channel,
            db(l.peak_db.unwrap_or(0.0), "dBFS")
        ));
    }
    if silent.is_empty() && clipped.is_empty() {
        return Check::passed(
            CheckKind::Signal,
            format!("Every armed track had signal in {listen_s} s, none clipped."),
        );
    }
    let mut parts = Vec::new();
    if !silent.is_empty() {
        parts.push(format!(
            "{} with no signal",
            count(silent.len(), "track", "tracks")
        ));
    }
    if !clipped.is_empty() {
        parts.push(format!(
            "{} clipped",
            count(clipped.len(), "track", "tracks")
        ));
    }
    Check::warning(
        CheckKind::Signal,
        format!("{} in {listen_s} s.", capitalize(&parts.join(", "))),
    )
    .with_details(details)
}

/// The planned show length in seconds and whether it comes from the
/// setlist: the songs' targets and changeovers, else 3 hours (FR-45).
pub fn planned_show_s(show: &ShowConfig) -> (u64, bool) {
    let from_setlist: u64 = show.setlist.as_ref().map_or(0, |l| {
        let targets: u64 = l
            .songs
            .iter()
            .map(|s| u64::from(s.target_s.unwrap_or(0)))
            .sum();
        if targets == 0 {
            0
        } else {
            targets + u64::from(l.changeover_s) * l.songs.len().saturating_sub(1) as u64
        }
    });
    if from_setlist > 0 {
        (from_setlist, true)
    } else {
        (DEFAULT_PLANNED_S, false)
    }
}

/// Bytes per second the show writes on one drive: the armed record tracks
/// and the printed play tracks (FR-33), at the show's rate and format.
pub fn bytes_per_second(show: &ShowConfig) -> f64 {
    let files = show
        .tracks()
        .iter()
        .filter(|t| if t.is_play() { t.print } else { t.armed })
        .count();
    let sample = match show.sample_format {
        SampleFormat::Pcm24 => 3.0,
        SampleFormat::F32 => 4.0,
    };
    f64::from(show.sample_rate) * sample * files.max(1) as f64
}

/// Which drive a drive check is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveRole {
    /// The recording folder's drive.
    Main,
    /// The backup copy's drive (FR-32).
    Backup,
}

impl DriveRole {
    fn kind(self) -> CheckKind {
        match self {
            DriveRole::Main => CheckKind::MainDrive,
            DriveRole::Backup => CheckKind::BackupDrive,
        }
    }
}

/// A drive as Preflight measured it.
#[derive(Debug, Clone, PartialEq)]
pub struct DriveFacts {
    /// Main or backup.
    pub role: DriveRole,
    /// The folder recorded into.
    pub path: PathBuf,
    /// Where the drive is mounted (`D:\`, `/Volumes/Show`), when found.
    pub mount: Option<PathBuf>,
    /// Its file system (`NTFS`, `apfs`, `vfat`…), when known.
    pub file_system: Option<String>,
    /// Whether it is a network drive (or one the system does not list).
    pub network: bool,
    /// Free bytes, when known.
    pub free_bytes: Option<u64>,
    /// Bytes per second the write test reached; `None`: not tested.
    pub write_bytes_per_s: Option<f64>,
    /// Why the drive could not be used or tested, if so.
    pub error: Option<String>,
}

/// Whether `fs` (a file system name as the system reports it) is FAT32 or
/// older FAT, which cannot hold files over 4 GB.
pub fn is_fat32(fs: &str) -> bool {
    let f = fs.trim().to_ascii_lowercase();
    matches!(f.as_str(), "fat32" | "fat" | "fat16" | "vfat" | "msdos")
}

/// Whether `fs` is a network file system.
pub fn is_network_fs(fs: &str) -> bool {
    let f = fs.trim().to_ascii_lowercase();
    f.starts_with("nfs")
        || f.starts_with("smb")
        || matches!(
            f.as_str(),
            "cifs" | "afpfs" | "webdav" | "davfs" | "9p" | "fuse.sshfs" | "sshfs" | "ncpfs"
        )
}

/// A drive check (FR-45): time for the planned length × 1.5 (less than the
/// planned length is a failure, less than × 1.5 a warning), the write test
/// at [`WRITE_TEST_FACTOR`] × `need` bytes per second, FAT32 (failure),
/// a network drive (warning), and for the backup, the same drive as the
/// main copy (`same_as_main`, warning).
pub fn check_drive(
    d: &DriveFacts,
    need_bytes_per_s: f64,
    planned_s: u64,
    planned_from_setlist: bool,
    same_as_main: bool,
) -> Check {
    let kind = d.role.kind();
    let mut details = vec![format!("Folder: {}", d.path.display())];
    if let Some(m) = &d.mount {
        details.push(format!(
            "Drive: {}{}",
            m.display(),
            d.file_system
                .as_deref()
                .map_or(String::new(), |f| format!(" ({f})"))
        ));
    }
    if let Some(e) = &d.error {
        return Check::failed(kind, e.clone()).with_details(details);
    }
    let mut found: Vec<(CheckStatus, String)> = Vec::new();
    let need = need_bytes_per_s.max(1.0);
    let planned = format_duration(u32::try_from(planned_s).unwrap_or(u32::MAX));
    let planned_text = if planned_from_setlist {
        format!("the setlist's {planned}")
    } else {
        format!("a {planned} show")
    };
    let mut time_text = String::new();
    if let Some(free) = d.free_bytes {
        let secs = free as f64 / need;
        time_text = format!(
            "{} recording time",
            format_duration(secs.min(f64::from(u32::MAX)) as u32)
        );
        details.push(format!(
            "Free: {:.1} GB, {time_text} for these tracks",
            free as f64 / 1e9
        ));
        if secs < planned_s as f64 {
            found.push((
                CheckStatus::Failed,
                format!("Only {time_text} left, less than {planned_text}."),
            ));
        } else if secs < planned_s as f64 * DISK_MARGIN {
            found.push((
                CheckStatus::Warning,
                format!(
                    "{} left, less than {planned_text} with half again to spare.",
                    capitalize(&time_text)
                ),
            ));
        }
    }
    if let Some(fs) = &d.file_system {
        if is_fat32(fs) {
            found.push((
                CheckStatus::Failed,
                format!("{fs} cannot hold files over 4 GB: use exFAT, NTFS, APFS or ext4."),
            ));
        }
    }
    if d.network {
        found.push((
            CheckStatus::Warning,
            "A network drive (or one the system does not list): recording to a local drive is safer."
                .to_owned(),
        ));
    }
    if same_as_main {
        found.push((
            CheckStatus::Warning,
            "The backup is on the same drive as the main copy.".to_owned(),
        ));
    }
    if let Some(rate) = d.write_bytes_per_s {
        let target = need * WRITE_TEST_FACTOR;
        details.push(format!(
            "Write test: {:.1} MB/s, needs {:.1} MB/s ({}× the tracks' {:.1} MB/s)",
            rate / 1e6,
            target / 1e6,
            WRITE_TEST_FACTOR,
            need / 1e6
        ));
        if rate < target {
            found.push((
                CheckStatus::Failed,
                format!(
                    "Writes only {:.1} MB/s, needs {:.1} MB/s.",
                    rate / 1e6,
                    target / 1e6
                ),
            ));
        }
    }
    found.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    match found.first() {
        Some((status, reason)) => {
            for (_, r) in found.iter().skip(1) {
                details.push(r.clone());
            }
            Check::new(kind, *status, reason.clone()).with_details(details)
        }
        None => Check::passed(
            kind,
            if time_text.is_empty() {
                "Writes fast enough.".to_owned()
            } else {
                format!("{} left, writes fast enough.", capitalize(&time_text))
            },
        )
        .with_details(details),
    }
}

/// The memory check (FR-45): the pre-roll (`pre_roll_bytes`, `None`: off)
/// in `free` bytes of free memory: a failure if it does not fit, a warning
/// with less than 1 GiB to spare.
pub fn check_memory(pre_roll_bytes: Option<u64>, free: Option<u64>) -> Check {
    let Some(free) = free else {
        return Check::warning(CheckKind::Memory, "Free memory is not reported.");
    };
    let gb = |b: u64| {
        if b < 1_000_000_000 {
            format!("{} MB", (b as f64 / 1e6).round())
        } else {
            format!("{:.1} GB", b as f64 / 1e9)
        }
    };
    let Some(need) = pre_roll_bytes.filter(|&b| b > 0) else {
        return Check::passed(
            CheckKind::Memory,
            format!("Pre-roll off, {} free.", gb(free)),
        );
    };
    if need > free {
        return Check::failed(
            CheckKind::Memory,
            format!(
                "The pre-roll needs {}, only {} is free.",
                gb(need),
                gb(free)
            ),
        );
    }
    if free - need < MEMORY_SPARE_BYTES {
        return Check::warning(
            CheckKind::Memory,
            format!(
                "The pre-roll needs {} of {} free: less than 1 GB to spare.",
                gb(need),
                gb(free)
            ),
        );
    }
    Check::passed(
        CheckKind::Memory,
        format!("The pre-roll needs {} of {} free.", gb(need), gb(free)),
    )
}

/// The power check (FR-45): `awake` whether the system lets the app keep
/// it awake (`Err`: why not), `on_battery` when the system reports it.
pub fn check_power(awake: Result<(), String>, on_battery: Option<bool>) -> Check {
    let mut found = Vec::new();
    if let Err(e) = &awake {
        found.push(format!("The computer cannot be kept awake: {e}"));
    }
    if on_battery == Some(true) {
        found.push("Running on battery: plug in the power supply.".to_owned());
    }
    match found.split_first() {
        Some((first, rest)) => {
            Check::warning(CheckKind::Power, first.clone()).with_details(rest.to_vec())
        }
        None => Check::passed(
            CheckKind::Power,
            match on_battery {
                Some(false) => "Can be kept awake, on mains power.",
                _ => "Can be kept awake.",
            },
        ),
    }
}

/// Share of the strip threads above which the Strips check warns.
pub const STRIP_LOAD_WARN: f64 = 0.7;

/// The Strips check (FR-45, FR-48): the estimated load of every strip
/// that is on ([`crate::Strip::cost_ns`] per sample at `sample_rate`), in
/// cores, against the `threads` the stereo mix may use for strips: a
/// warning above [`STRIP_LOAD_WARN`] of them. `None` when no strip is on.
pub fn check_strips(show: &ShowConfig, sample_rate: u32, threads: usize) -> Option<Check> {
    let mut light = 0;
    let mut s_channel = 0;
    let mut ns = 0u64;
    let mut details = Vec::new();
    for (i, t) in show.tracks().iter().enumerate() {
        let Some(s) = t.mix.running_strip() else {
            continue;
        };
        match s.kind() {
            crate::StripKind::Light => light += 1,
            crate::StripKind::SChannel => s_channel += 1,
        }
        ns += s.cost_ns();
        details.push(format!(
            "{}: {}",
            track_label(i + 1, &t.name),
            s.kind().label()
        ));
    }
    if light + s_channel == 0 {
        return None;
    }
    let cores = ns as f64 * f64::from(sample_rate) / 1e9;
    let threads = threads.max(1);
    let share = cores / threads as f64;
    let what = format!(
        "{} ({light} Light, {s_channel} S-Channel) need about {cores:.2} of the {} the stereo mix may use ({:.0} %)",
        count(light + s_channel, "strip", "strips"),
        count(threads, "core", "cores"),
        share * 100.0
    );
    Some(if share > STRIP_LOAD_WARN {
        Check::warning(
            CheckKind::Strips,
            format!("{what}: the stereo mix may drop frames. Switch some S-Channel strips to Light or Off."),
        )
    } else {
        Check::passed(CheckKind::Strips, format!("{what}."))
    }
    .with_details(details))
}

/// The console check (FR-45): `read` is the console's channel names
/// (`(strip, name)`) or why it did not answer. Each record track's name is
/// compared with its console channel's (FR-28: the track's console
/// channel); differences and no answer are warnings.
pub fn check_console(
    show: &ShowConfig,
    console: &str,
    read: Result<&[(u32, String)], String>,
) -> Check {
    let names = match read {
        Ok(n) => n,
        Err(e) => {
            return Check::warning(CheckKind::Console, format!("{console} did not answer: {e}"))
        }
    };
    let mut diffs = Vec::new();
    for (i, t) in show.tracks().iter().enumerate() {
        if t.is_play() {
            continue;
        }
        let Some(strip) = t.console_channel() else {
            continue;
        };
        let Some((_, name)) = names.iter().find(|(n, _)| *n == strip) else {
            continue;
        };
        let name = name.trim();
        if !name.is_empty() && name != t.name.trim() {
            diffs.push(format!(
                "{}: the console's channel {strip} is \"{name}\"",
                track_label(i + 1, &t.name)
            ));
        }
    }
    if diffs.is_empty() {
        Check::passed(
            CheckKind::Console,
            format!("{console} answered; the names match."),
        )
    } else {
        Check::warning(
            CheckKind::Console,
            format!(
                "{console}: {} from the console's.",
                count(diffs.len(), "track name differs", "track names differ")
            ),
        )
        .with_details(diffs)
    }
}

/// The media check (FR-45, FR-31): every play-track segment's converted
/// file is in place under `show_folder` (`None`: the show is not saved, so
/// its media cannot be found), and the click's track is a play track on an
/// output the device has (`outputs`). `exists` tells whether a file is
/// there (the file system in use; a test double in tests). `None` when the
/// show has neither segments nor a click.
pub fn check_media(
    show: &ShowConfig,
    show_folder: Option<&Path>,
    outputs: Option<u32>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<Check> {
    let click = show.click.as_ref();
    if show.segments().is_empty() && click.is_none() {
        return None;
    }
    let mut problems = Vec::new();
    if !show.segments().is_empty() {
        match show_folder {
            None => {
                problems.push("The show is not saved, so its media cannot be found.".to_owned())
            }
            Some(dir) => {
                let mut missing: Vec<&str> = show
                    .segments()
                    .iter()
                    .filter(|s| !exists(&s.path(dir)))
                    .map(|s| s.file.as_str())
                    .collect();
                missing.sort_unstable();
                missing.dedup();
                for m in missing {
                    problems.push(format!("Missing: {m}"));
                }
            }
        }
    }
    if let Some(problem) = show.click_problem() {
        problems.push(problem.to_owned());
    } else if let (Some(t), Some(out)) = (click.and_then(|c| show.track(c.track_id)), outputs) {
        if t.channel > out {
            problems.push(format!(
                "The click's track \"{}\" is on output {}, the device has {out}.",
                t.name, t.channel
            ));
        }
    }
    let n = show.segments().len();
    Some(match problems.split_first() {
        None => Check::passed(
            CheckKind::Media,
            format!(
                "{} in place{}.",
                count(n, "media file", "media files"),
                if click.is_some() { ", click ready" } else { "" }
            ),
        ),
        Some((first, _)) => Check::failed(
            CheckKind::Media,
            if problems.len() == 1 {
                first.clone()
            } else {
                format!(
                    "{} problems with play-track media or the click.",
                    problems.len()
                )
            },
        )
        .with_details(problems.clone()),
    })
}

/// A whole Preflight run.
#[derive(Debug, Clone, PartialEq)]
pub struct PreflightResult {
    /// When it ran, in the local time zone.
    pub made_at: DateTime<FixedOffset>,
    /// The show's name.
    pub show_name: String,
    /// The recording folder.
    pub folder: PathBuf,
    /// Seconds it listened.
    pub listen_s: u32,
    /// The checks, in [`CheckKind`] order.
    pub checks: Vec<Check>,
    /// What each armed record track was heard at.
    pub levels: Vec<TrackLevel>,
    /// The device, if it opened.
    pub device: Option<DeviceFacts>,
    /// The drives.
    pub drives: Vec<DriveFacts>,
}

impl PreflightResult {
    /// The worst result.
    pub fn status(&self) -> CheckStatus {
        self.checks
            .iter()
            .map(|c| c.status)
            .max()
            .unwrap_or(CheckStatus::Passed)
    }

    /// The names of the checks with this result.
    pub fn names(&self, status: CheckStatus) -> Vec<&'static str> {
        self.checks
            .iter()
            .filter(|c| c.status == status)
            .map(|c| c.kind.title())
            .collect()
    }

    /// One line: `Passed`, `2 warnings: Signal, Console`, `Failed: Main
    /// drive (and 1 warning)`.
    pub fn summary(&self) -> String {
        let failed = self.names(CheckStatus::Failed);
        let warned = self.names(CheckStatus::Warning);
        match (failed.is_empty(), warned.is_empty()) {
            (true, true) => "Passed".to_owned(),
            (true, false) => format!(
                "{}: {}",
                count(warned.len(), "warning", "warnings"),
                warned.join(", ")
            ),
            (false, true) => format!("Failed: {}", failed.join(", ")),
            (false, false) => format!(
                "Failed: {} (and {})",
                failed.join(", "),
                count(warned.len(), "warning", "warnings")
            ),
        }
    }
}

/// `Preflight yyyy-mm-dd hh-mm.html` for local time `at`.
pub fn preflight_file_name(at: NaiveDateTime) -> String {
    format!("Preflight {}.html", at.format("%Y-%m-%d %H-%M"))
}

/// The preflight report page, in the show report's style (FR-45).
pub fn preflight_html(r: &PreflightResult) -> String {
    let show_name = if r.show_name.trim().is_empty() {
        "Show"
    } else {
        r.show_name.trim()
    };
    let mut h = String::new();
    h.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    let _ = writeln!(h, "<title>Preflight: {}</title>", esc(show_name));
    h.push_str(STYLE);
    h.push_str(EXTRA_STYLE);
    h.push_str("</head>\n<body>\n");
    let _ = writeln!(h, "<h1>Preflight: {}</h1>", esc(show_name));
    let _ = writeln!(
        h,
        "<p class=\"sub\">Run {} by Open Soundcheck MT</p>",
        r.made_at.format("%Y-%m-%d %H:%M:%S")
    );
    let status = r.status();
    let class = match status {
        CheckStatus::Passed => "ok",
        CheckStatus::Warning => "amber",
        CheckStatus::Failed => "warn",
    };
    let _ = writeln!(
        h,
        "<p class=\"{class}\"><b>{}</b>{}</p>",
        esc(&r.summary()),
        if status == CheckStatus::Failed {
            ". Recording still works: fix what failed before the show."
        } else {
            ""
        }
    );

    h.push_str("<h2>Checks</h2>\n<table>\n<tr><th>Check</th><th>Result</th><th>Why</th></tr>\n");
    for c in &r.checks {
        let row = match c.status {
            CheckStatus::Passed => "",
            CheckStatus::Warning => " class=\"amb\"",
            CheckStatus::Failed => " class=\"bad\"",
        };
        let mut why = esc(&c.reason);
        if !c.details.is_empty() {
            why.push_str("<ul>");
            for d in &c.details {
                let _ = write!(why, "<li>{}</li>", esc(d));
            }
            why.push_str("</ul>");
        }
        let _ = writeln!(
            h,
            "<tr{row}><td>{}</td><td>{}</td><td>{why}</td></tr>",
            c.kind.title(),
            c.status.label()
        );
    }
    h.push_str("</table>\n");

    h.push_str("<h2>Setup</h2>\n<table class=\"facts\">\n");
    let mut fact = |k: &str, v: String| {
        let _ = writeln!(h, "<tr><th>{k}</th><td>{}</td></tr>", esc(&v));
    };
    fact("Recording folder", r.folder.display().to_string());
    fact(
        "Device",
        r.device.as_ref().map_or("did not open".to_owned(), |d| {
            format!(
                "{} ({}, {} inputs), {} Hz{}",
                d.name,
                d.host,
                d.inputs,
                d.sample_rate,
                d.buffer_frames
                    .map_or(String::new(), |b| format!(", buffer {b} frames"))
            )
        }),
    );
    for d in &r.drives {
        let role = match d.role {
            DriveRole::Main => "Main drive",
            DriveRole::Backup => "Backup drive",
        };
        let mut v = d.path.display().to_string();
        if let Some(m) = &d.mount {
            let _ = write!(v, " on {}", m.display());
        }
        if let Some(fs) = &d.file_system {
            let _ = write!(v, " ({fs})");
        }
        if let Some(free) = d.free_bytes {
            let _ = write!(v, ", {:.1} GB free", free as f64 / 1e9);
        }
        if let Some(w) = d.write_bytes_per_s {
            let _ = write!(v, ", writes {:.1} MB/s", w / 1e6);
        }
        fact(role, v);
    }
    fact("Listened", format!("{} s", r.listen_s));
    h.push_str("</table>\n");

    if !r.levels.is_empty() {
        h.push_str("<h2>Levels heard</h2>\n<table>\n<tr><th>#</th><th>Name</th><th class=\"n\">Ch</th><th class=\"n\">Peak</th><th>Signal</th></tr>\n");
        for l in &r.levels {
            let (peak, signal) = match l.peak_db {
                None => ("–".to_owned(), "not heard (unavailable)"),
                Some(p) => (
                    db(p, "dBFS"),
                    if l.clipped {
                        "clipped"
                    } else if l.no_signal() {
                        "No signal"
                    } else {
                        "yes"
                    },
                ),
            };
            let row = if l.clipped || l.no_signal() {
                " class=\"bad\""
            } else {
                ""
            };
            let _ = writeln!(
                h,
                "<tr{row}><td>{}</td><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{peak}</td><td>{signal}</td></tr>",
                l.number,
                esc(&l.name),
                l.channel
            );
        }
        h.push_str("</table>\n");
        let _ = writeln!(
            h,
            "<p class=\"note\">Peak: highest sample heard in {} s. No signal: never reached −60 dBFS. Clipped: a sample at full scale.</p>",
            r.listen_s
        );
    }
    h.push_str("</body>\n</html>\n");
    h
}

const EXTRA_STYLE: &str = "<style>
.amber { border: 2px solid #c80; background: #fff8e6; padding: 6px 10px; }
p.warn { padding: 6px 10px; }
tr.amb td { background: #fff8e6; }
td ul { margin: 2px 0 0; padding-left: 16px; font-weight: normal; }
</style>
";

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// `1 track`, `3 tracks`.
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests;
