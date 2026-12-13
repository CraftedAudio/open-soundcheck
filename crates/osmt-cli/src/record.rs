// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli record`: record a show's armed tracks into a recording folder.
//!
//! While recording, type a line and press Enter:
//! - `s` splices (new take, gapless, FR-23)
//! - `m [name]` adds a marker (FR-10)
//! - `g` is Go: the next setlist song starts now, with its tied segments
//!   (FR-31)
//! - `c` switches the click on or off (FR-30)
//! - `stop` stops (typed in full: a small record-safe guard, FR-06)
//!
//! A show with play tracks plays their fixed segments from the record start
//! on the play tracks' outputs (FR-31), from the show's media folder, and
//! tied segments on their songs' start markers. `--click` starts with the
//! click on, on the show's click track.
//!
//! `--backup <folder>` also writes a complete copy of the recording into
//! `<folder>/<recording folder name>` (FR-32); if the backup falls behind,
//! fails or fills up, it stops and the recording carries on.
//!
//! `--pre-roll <s>` (or `pre_roll_s` in the show) keeps the last seconds
//! of input while listening; Enter starts recording, and the first take
//! begins that much earlier (FR-35).
//!
//! `--midi-in <port>` listens to a MIDI input: each program change (on
//! `--midi-channel`, default all) places a marker *Program N*, a song start
//! or Go (`--midi-action`), while recording only (FR-36). MIDI is only
//! read; nothing is ever sent.
//!
//! Ctrl+C while recording only reminds to type `stop`; the recording goes
//! on. Before recording it quits (after removing Preflight's test file).
//!
//! `--stereo-out <device>[:<left channel>]` adds a headphone mix of the
//! live inputs and play tracks (the show's base mix); the device outputs
//! are never touched, and a failing stereo device never affects the
//! recording (FR-39, NFR-12).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use crossbeam_channel::{never, select, unbounded, Receiver, RecvTimeoutError};
use osmt_core::click::initial_tempo;
use osmt_core::setlist::bpm_text;
use osmt_core::{
    AutoState, DeviceInfo, MarkerSource, MarkerVia, RecordingFolder, Session, ShowConfig,
    ShowFolder,
};
use osmt_engine::{
    open_device, AutoSplice, BackupState, InputConfig, MixBus, OutputConfig, Recorder,
    RecorderEvent, RecorderOptions, StopReason,
};
use osmt_remote::{
    program_marker_name, MidiAction, MidiConfig, MidiEvent, MidiListener, MidiSource, MidirSource,
};

/// Arguments of `osmt-cli record`.
pub struct RecordArgs {
    pub show: PathBuf,
    pub out: PathBuf,
    pub host: Option<String>,
    pub device: Option<String>,
    pub buffer: Option<u32>,
    pub seconds: Option<f64>,
    pub auto_splice_min: Option<f64>,
    pub auto_splice_gb: Option<f64>,
    pub click: bool,
    pub backup: Option<PathBuf>,
    pub pre_roll: Option<f64>,
    pub midi_in: Option<String>,
    pub midi_channel: Option<u8>,
    pub midi_action: MidiAction,
    pub stereo_out: Option<crate::stereo::StereoArg>,
    /// Wait for the show's schedule and record into dated folders inside
    /// `out`, day after day (FR-46).
    pub schedule: bool,
}

/// How one recording run ended.
pub(crate) enum Ended {
    /// Recorded, then stopped.
    Stopped,
    /// Armed by the schedule, which disarmed without a start.
    Disarmed,
    /// `stop` typed before recording.
    Quit,
}

/// A take is being recorded: Ctrl+C then only reminds to type stop.
static RECORDING: AtomicBool = AtomicBool::new(false);
/// Ctrl+C was pressed while not recording: the waiting loops quit.
static QUIT: AtomicBool = AtomicBool::new(false);

/// Whether Ctrl+C asked to quit (while not recording).
pub(crate) fn quit_requested() -> bool {
    QUIT.load(Ordering::SeqCst)
}

/// Catches Ctrl+C: while recording it only prints a reminder, so a stray
/// press never ends a show; otherwise the waiting loops quit.
fn guard_ctrl_c() {
    let r = ctrlc::set_handler(|| {
        if RECORDING.load(Ordering::SeqCst) {
            eprintln!("\nStill recording. Type stop and press Enter to stop.");
        } else {
            QUIT.store(true, Ordering::SeqCst);
        }
    });
    if let Err(e) = r {
        eprintln!("WARNING: Ctrl+C is not caught ({e}): it would end a recording.");
    }
}

/// Sets [`RECORDING`] until dropped.
struct RecordingFlag;

impl RecordingFlag {
    fn on() -> Self {
        RECORDING.store(true, Ordering::SeqCst);
        RecordingFlag
    }
}

impl Drop for RecordingFlag {
    fn drop(&mut self) {
        RECORDING.store(false, Ordering::SeqCst);
    }
}

/// A second Go within this time is ignored (the double-Go rule, FR-31).
const GO_GUARD: Duration = Duration::from_secs(2);

/// `--midi-action`: marker, song-start or go.
pub fn parse_midi_action(s: &str) -> std::result::Result<MidiAction, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "marker" => Ok(MidiAction::Marker),
        "song-start" | "song_start" | "song" => Ok(MidiAction::SongStart),
        "go" => Ok(MidiAction::Go),
        other => Err(format!(
            "\"{other}\" is not an action: use marker, song-start or go"
        )),
    }
}

/// `osmt-cli midi-inputs`: the MIDI input ports.
pub fn midi_inputs() -> Result<()> {
    let ports = MidirSource.ports().map_err(|e| anyhow::anyhow!(e))?;
    if ports.is_empty() {
        println!("No MIDI input found.");
    }
    for p in ports {
        println!("{p}");
    }
    Ok(())
}

/// Go, unless a Go was less than [`GO_GUARD`] before `now`.
fn go(
    rec: &Recorder,
    setlist: Option<&osmt_core::Setlist>,
    next_song: Option<u32>,
    last_go: &mut Option<Instant>,
    now: Instant,
    via: Option<MarkerVia>,
) -> Result<()> {
    if last_go.is_some_and(|t| now.saturating_duration_since(t) < GO_GUARD) {
        eprintln!("Go ignored: pressed again within 2 s.");
        return Ok(());
    }
    match next_song.and_then(|id| setlist?.song(id)) {
        Some(s) => {
            rec.start_song_via(s.name.clone(), s.id, via)?;
            *last_go = Some(now);
            eprintln!("Go: \"{}\".", s.name);
        }
        None => eprintln!("Go: there is no next song in the setlist."),
    }
    Ok(())
}

pub(crate) enum Input {
    Splice,
    Marker(String),
    Go,
    Click,
    Stop,
    Help(String),
}

const HELP: &str = "s = splice, m [name] = marker, g = Go, c = click on/off, stop = stop";

fn read_stdin() -> Receiver<Input> {
    let (tx, rx) = unbounded();
    std::thread::spawn(move || {
        let mut line = String::new();
        while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
            let t = line.trim();
            let cmd = match t {
                "s" | "splice" => Input::Splice,
                "g" | "go" => Input::Go,
                "c" | "click" => Input::Click,
                "stop" => Input::Stop,
                _ if t == "m" || t.starts_with("m ") => Input::Marker(t[1..].trim().to_owned()),
                _ => Input::Help(t.to_owned()),
            };
            if tx.send(cmd).is_err() {
                break;
            }
            line.clear();
        }
    });
    rx
}

/// Prints a MIDI connection change; returns whether `e` was one.
fn midi_status(e: &MidiEvent) -> bool {
    match e {
        MidiEvent::Connected(p) => eprintln!("MIDI: listening to \"{p}\"."),
        MidiEvent::Lost(p, why) => {
            eprintln!("WARNING: MIDI input \"{p}\": {why}; it reconnects when it returns.");
        }
        MidiEvent::Program { .. } => return false,
    }
    true
}

fn hms(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// Like [`hms`] with tenths of a second, for take lengths.
fn hms_tenths(seconds: f64) -> String {
    let tenths = ((seconds.max(0.0) * 10.0) as u64) % 10;
    format!("{}.{tenths}", hms(seconds))
}

pub fn record(args: RecordArgs) -> Result<()> {
    guard_ctrl_c();
    let input = read_stdin();
    if args.schedule {
        return crate::schedule::scheduled(&args, &input);
    }
    record_into(&args, &args.out, &input, None).map(|_| ())
}

/// One recording run into `out`; with `sched`, armed by the schedule: it
/// waits for the schedule's start (or Enter) instead of Enter alone, and
/// the schedule may stop it (FR-46).
pub(crate) fn record_into(
    args: &RecordArgs,
    out: &Path,
    input: &Receiver<Input>,
    mut sched: Option<&mut crate::schedule::Sched>,
) -> Result<Ended> {
    let show = ShowConfig::load(&args.show)
        .with_context(|| format!("loading show {}", args.show.display()))?;
    let dev =
        open_device(args.host.as_deref(), args.device.as_deref()).context("opening device")?;
    let opts = RecorderOptions {
        auto_splice: AutoSplice {
            every_minutes: args.auto_splice_min,
            every_gb: args.auto_splice_gb,
        },
        mix_bus: args.stereo_out.as_ref().map(|_| MixBus::new()),
        ..RecorderOptions::default()
    };
    let bus = opts.mix_bus.clone();
    let mut rec = Recorder::open(
        &dev,
        &InputConfig {
            sample_rate: Some(show.sample_rate),
            buffer_frames: args.buffer,
        },
        opts,
    )
    .context("opening input stream")?;
    let channels = u32::from(rec.input().channels());

    // New folder, or continue an existing recording folder with new takes.
    let (folder, mut session) = if out.join(osmt_core::SESSION_FILE).exists() {
        let folder = RecordingFolder::open(out)?;
        let mut session = folder.load_session().context("loading session.json")?;
        eprintln!(
            "Continuing {} ({} takes so far).",
            out.display(),
            session.takes.len()
        );
        session.show = show;
        (folder, session)
    } else {
        let folder =
            RecordingFolder::create(out).with_context(|| format!("creating {}", out.display()))?;
        let device = DeviceInfo {
            host: dev.info.host.clone(),
            name: dev.info.name.clone(),
            channels,
        };
        (folder, Session::new(show, Some(device)))
    };

    let sh = &session.show;
    eprintln!(
        "{} / {}: {} inputs at {} Hz. {} of {} tracks available.",
        dev.info.host,
        dev.info.name,
        channels,
        rec.input().sample_rate(),
        sh.available_count(channels),
        sh.track_count()
    );
    for t in sh.tracks().iter().filter(|t| !t.is_available(channels)) {
        eprintln!(
            "  unavailable: {} (channel {} > {channels})",
            t.name, t.channel
        );
    }
    for (ch, ids) in sh.duplicate_channels() {
        eprintln!("  warning: channel {ch} is used by {} tracks", ids.len());
    }
    let armed = sh.recordable_tracks(channels).len();
    if armed == 0 {
        bail!("no armed track is available on this device");
    }

    if args.click {
        if let Some(p) = session.show.click_problem() {
            bail!("--click: {p}");
        }
        if session.show.click.is_none() {
            bail!("--click: the show has no click track (\"click\" in the show config)");
        }
    }
    // Play tracks (FR-31): open the outputs and cue before recording.
    let show_dir = crate::media::show_dir(&args.show)?;
    session.show_folder = Some(ShowFolder::new(&show_dir, folder.root()));
    if session.show.has_play_tracks() {
        let lanes = rec
            .open_play_output(
                &dev,
                &OutputConfig {
                    sample_rate: None,
                    buffer_frames: args.buffer,
                },
                &session.show,
                Some(&show_dir),
            )
            .context("opening outputs for the play tracks")?;
        for l in &lanes {
            let name = session
                .show
                .track(l.track_id)
                .map_or("?", |t| t.name.as_str());
            eprintln!("  play track: {name} -> out {}", l.channel);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !rec.play_cued() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        for e in rec.events().try_iter() {
            if let RecorderEvent::Error(msg) = e {
                eprintln!("ERROR: {msg}");
            }
        }
        if session.show.click_problem().is_none() {
            rec.set_click(session.show.click.clone());
        }
    }
    let setlist = session.show.setlist.clone();
    // The first song's tempo, else 120 BPM in 4/4.
    let first_song = setlist.as_ref().and_then(|l| l.songs.first()).map(|s| s.id);
    let click_start = initial_tempo(setlist.as_ref(), None, first_song, None);
    if args.click {
        if rec.play_lanes().is_empty() {
            bail!("--click: the click's track is not on this device's outputs");
        }
        rec.set_click_on(true, click_start);
        eprintln!("Click on: {} BPM.", bpm_text(click_start.bpm));
    }

    // A headphone mix of the live inputs and play tracks (FR-39); the
    // device outputs are never touched.
    let master_db = session.show.stereo_mix().master_db;
    let mut stereo = match (&args.stereo_out, &bus) {
        (Some(arg), Some(bus)) => {
            let own = !rec.has_play_output();
            let s = crate::stereo::CliStereo::start(
                arg.clone(),
                bus,
                rec.input().sample_rate(),
                &dev,
                own,
            )?;
            s.set_master_db(master_db);
            crate::stereo::recorder_gains(&rec, &session.show, None);
            Some(s)
        }
        _ => None,
    };

    let backup = match &args.backup {
        Some(root) => Some(
            folder
                .prepare_backup(root)
                .with_context(|| format!("preparing the backup in {}", root.display()))?,
        ),
        None => None,
    };
    let backup_root = backup.as_ref().map(|b| b.folder.root().to_path_buf());

    // MIDI program changes (FR-36), read-only. Events before recording
    // starts are dropped.
    let (midi_tx, midi_rx) = unbounded();
    let _midi = match &args.midi_in {
        Some(port) => {
            let wake: osmt_remote::WakeFn = std::sync::Arc::new(|| {});
            let cfg = MidiConfig::new(port.clone(), args.midi_channel);
            let l = MidiListener::start(std::sync::Arc::new(MidirSource), cfg, midi_tx, wake)
                .context("starting the MIDI input")?;
            eprintln!(
                "MIDI: {} on channel {} from \"{port}\".",
                args.midi_action.label(),
                args.midi_channel
                    .map_or_else(|| "all".to_owned(), |c| c.to_string())
            );
            Some(l)
        }
        None => None,
    };
    let midi_rx = if args.midi_in.is_some() {
        midi_rx
    } else {
        never()
    };

    // Pre-roll (FR-35): the flag (0 = off), else the show's setting.
    let pre_roll = match args.pre_roll {
        Some(s) if s <= 0.0 => None,
        Some(s) => osmt_core::clean_pre_roll(Some(s)),
        None => session.show.pre_roll_s,
    };
    // At least 10 s while a schedule is armed (FR-46).
    let pre_roll = match sched {
        Some(_) => Some(
            pre_roll
                .unwrap_or(0.0)
                .max(osmt_core::schedule::ARMED_PRE_ROLL_S),
        ),
        None => pre_roll,
    };
    session.show.set_pre_roll(pre_roll);
    if let Some(s) = pre_roll {
        let kept = session.show.pre_roll_channels(channels);
        match rec.set_pre_roll(Some(s), &kept)? {
            Some(info) => {
                eprintln!(
                    "Pre-roll {:.1} s ({:.1} MB of memory{}).",
                    info.seconds,
                    info.bytes as f64 / 1e6,
                    if info.shortened {
                        ", shortened to stay under 1 GiB"
                    } else {
                        ""
                    }
                );
                if sched.is_none() {
                    eprintln!("Listening. Press Enter to record (or type stop to quit).");
                    loop {
                        if quit_requested() {
                            eprintln!("Stopped before recording.");
                            return Ok(Ended::Quit);
                        }
                        match input.recv_timeout(Duration::from_millis(200)) {
                            Ok(Input::Stop) | Err(RecvTimeoutError::Disconnected) => {
                                eprintln!("Stopped before recording.");
                                return Ok(Ended::Quit);
                            }
                            Ok(Input::Help(t)) if t.is_empty() => break,
                            Ok(_) => eprintln!("Not recording yet: press Enter to record."),
                            Err(RecvTimeoutError::Timeout) => {}
                        }
                    }
                }
                if sched.is_none() && rec.pre_roll_waiting() {
                    eprintln!("Pre-roll: no input had a signal yet, so nothing is pre-rolled.");
                }
            }
            None => eprintln!("Pre-roll: no available record track, nothing is kept."),
        }
    }
    // Armed by the schedule: Preflight, then its start or Enter (FR-46).
    if let Some(sc) = sched.as_deref_mut() {
        let wait = crate::schedule::wait_armed(
            sc,
            &rec,
            &dev.info,
            &session.show,
            &args.show,
            &folder,
            args.backup.as_deref(),
            input,
        )?;
        match wait {
            crate::schedule::Wait::Start => {}
            crate::schedule::Wait::Disarmed => return Ok(Ended::Disarmed),
            crate::schedule::Wait::Quit => return Ok(Ended::Quit),
        }
        if rec.pre_roll_waiting() {
            eprintln!("Pre-roll: no input had a signal yet, so nothing is pre-rolled.");
        }
    }
    // Kept for the section mixes of the stereo mix (FR-40).
    let mix_show = session.show.clone();
    let take = rec.record_with_backup(folder.clone(), session, backup)?;
    let recording = RecordingFlag::on();
    let pre_s = rec.last_pre_roll_samples() as f64 / f64::from(rec.input().sample_rate());
    if pre_s > 0.0 {
        let what = if sched.is_some() {
            "the start"
        } else {
            "Enter"
        };
        eprintln!("Pre-roll: the take starts {pre_s:.1} s before {what}.");
    }
    eprintln!(
        "Recording {armed} tracks into {}, take {take:03}. Type: {HELP}.",
        folder.root().display()
    );
    if let Some(b) = &backup_root {
        eprintln!("Backup copy: {}.", b.display());
    }
    let mut backup_left = None;
    let mut next_song: Option<u32> = None;
    let mut last_go: Option<Instant> = None;
    // Program changes that arrived before recording started do nothing.
    for e in midi_rx.try_iter() {
        midi_status(&e);
    }

    let start = Instant::now();
    let mut last_status = Instant::now();
    let mut current_take = take;
    let mut seconds_left = None;
    let mut markers = 0;
    let session = loop {
        if args
            .seconds
            .is_some_and(|s| start.elapsed().as_secs_f64() >= s)
        {
            break rec.stop()?;
        }
        // The schedule stops only a recording it started (FR-46).
        if let Some(sc) = sched.as_deref_mut() {
            if sc.should_stop(&rec, &mix_show) {
                break rec.stop()?;
            }
        }
        // Keyboard and MIDI, whichever comes first.
        let line = select! {
            recv(input) -> m => m.map_err(|_| ()),
            recv(midi_rx) -> e => {
                if let Ok(e) = e {
                    if !midi_status(&e) {
                        if let MidiEvent::Program { change, at } = e {
                            let via = Some(MarkerVia::Midi);
                            let n = u32::from(change.program) + 1;
                            match args.midi_action {
                                MidiAction::Marker => {
                                    let name = program_marker_name(change.program);
                                    eprintln!("MIDI program {n}: marker \"{name}\".");
                                    rec.add_marker_via(name, MarkerSource::Remote, via)?;
                                }
                                MidiAction::SongStart => {
                                    eprintln!("MIDI program {n}: song start.");
                                    rec.song_start_via(MarkerSource::Remote, via)?;
                                }
                                MidiAction::Go => go(
                                    &rec,
                                    setlist.as_ref(),
                                    next_song,
                                    &mut last_go,
                                    at,
                                    via,
                                )?,
                            }
                        }
                    }
                }
                Err(())
            },
            default(Duration::from_millis(100)) => Err(()),
        };
        match line {
            Ok(Input::Splice) => rec.splice()?,
            Ok(Input::Marker(name)) => {
                markers += 1;
                let name = if name.is_empty() {
                    format!("Marker {markers}")
                } else {
                    name
                };
                rec.add_marker(name)?;
            }
            Ok(Input::Go) => go(
                &rec,
                setlist.as_ref(),
                next_song,
                &mut last_go,
                Instant::now(),
                None,
            )?,
            Ok(Input::Click) => {
                if rec.play_lanes().is_empty() {
                    eprintln!("Click: the show has no play track on this device.");
                } else {
                    let (on, _) = rec.click();
                    rec.set_click_on(!on, click_start);
                    eprintln!("Click {}.", if on { "off" } else { "on" });
                }
            }
            Ok(Input::Stop) => break rec.stop()?,
            Ok(Input::Help(t)) => {
                if !t.is_empty() {
                    eprintln!("Unknown command \"{t}\". Type: {HELP}.");
                }
            }
            Err(_) => {}
        }
        let mut stopped = None;
        for e in rec.events().try_iter() {
            match e {
                RecorderEvent::TakeStarted { take, spliced, .. } => {
                    current_take = take;
                    if spliced {
                        eprintln!("Splice: now take {take:03}.");
                    }
                }
                RecorderEvent::TakeFinished {
                    take,
                    length_samples,
                } => eprintln!(
                    "Take {take:03} closed: {}.",
                    hms_tenths(length_samples as f64 / f64::from(rec.input().sample_rate()))
                ),
                RecorderEvent::MarkerAdded(m) => {
                    eprintln!(
                        "Marker \"{}\" ({}) in take {:03} at sample {}.",
                        m.name,
                        m.source.label(),
                        m.take,
                        m.position_samples
                    );
                    // A song's section mix switches the stereo mix (FR-40).
                    if let (Some(mix), true, true) =
                        (&m.mix, mix_show.section_mixes, stereo.is_some())
                    {
                        crate::stereo::recorder_gains(&rec, &mix_show, Some(mix));
                        eprintln!("Stereo mix: section \"{}\".", m.name);
                    }
                }
                RecorderEvent::MarkerChanged(m) => {
                    eprintln!("Marker {} is now \"{}\".", m.id, m.name)
                }
                RecorderEvent::MarkerDeleted(id) => eprintln!("Marker {id} deleted."),
                RecorderEvent::AutoMarkers(state) => match state {
                    Some(AutoState::WaitingForSilence) => {
                        eprintln!("Auto-markers on: waiting for silence.");
                    }
                    Some(AutoState::Silent) => eprintln!("Auto-markers: silence."),
                    Some(AutoState::InSong) => eprintln!("Auto-markers: in a song."),
                    None => {}
                },
                // Song names come with the markers.
                RecorderEvent::NextSong(n) => next_song = n,
                RecorderEvent::Dropout { frames } => {
                    eprintln!("DROPOUT: {frames} frames replaced by silence.");
                }
                RecorderEvent::DiskSpace {
                    seconds_left: s, ..
                } => seconds_left = Some(s),
                RecorderEvent::DiskLow { seconds_left } => {
                    eprintln!("WARNING: disk space low, {} left.", hms(seconds_left));
                }
                RecorderEvent::Error(msg) => eprintln!("ERROR: {msg}"),
                RecorderEvent::Backup { state, message } => match message {
                    Some(m) => eprintln!("WARNING: {m}"),
                    None if state == BackupState::Behind => {
                        eprintln!("WARNING: the backup is falling behind.");
                    }
                    None => {}
                },
                RecorderEvent::BackupDisk { seconds_left, .. } => {
                    backup_left = Some(seconds_left);
                }
                RecorderEvent::BackupDiskLow { seconds_left } => {
                    eprintln!(
                        "WARNING: backup drive space low, {} left.",
                        hms(seconds_left)
                    );
                }
                RecorderEvent::Stopped { session, reason } => stopped = Some((session, reason)),
                RecorderEvent::Peaks { .. } => {}
            }
        }
        if let Some((session, reason)) = stopped {
            if reason != StopReason::User {
                eprintln!("Recording stopped: {reason:?}.");
            }
            break *session;
        }
        if let Some(st) = &mut stereo {
            let own = !rec.has_play_output();
            st.tick(&dev, own, master_db);
        }
        if last_status.elapsed() >= Duration::from_secs(1) {
            last_status = Instant::now();
            let play = if rec.play_lanes().is_empty() {
                String::new()
            } else {
                let click = match rec.click() {
                    (true, Some(t)) => format!("  click {} BPM", bpm_text(t.bpm)),
                    _ => String::new(),
                };
                format!(
                    "  play underruns {}  limited {}{click}",
                    rec.play_underruns(),
                    rec.play_limited()
                )
            };
            let backup = match rec.backup_state() {
                BackupState::Off => String::new(),
                BackupState::Stopped => "  backup STOPPED".into(),
                state => format!(
                    "  backup {} {}",
                    state.as_str(),
                    backup_left.map_or_else(|| "?".into(), |s| format!("{} left", hms(s)))
                ),
            };
            let stereo = stereo
                .as_ref()
                .map_or_else(String::new, crate::stereo::CliStereo::status);
            eprintln!(
                "REC take {current_take:03}  {}  dropouts {}  disk {}{backup}{play}{stereo}",
                // The recording time counts from the take's start (FR-35).
                hms(start.elapsed().as_secs_f64() + pre_s),
                rec.input().stats().dropouts(),
                seconds_left.map_or_else(|| "?".into(), |s| format!("{} left", hms(s)))
            );
        }
    };

    drop(recording);
    let total: u64 = session.takes.iter().map(|t| t.length_samples).sum();
    let dropped = rec.input().stats().dropped_frames();
    eprintln!(
        "Stopped. {} takes, {} recorded, {} markers, {} dropped frames.",
        session.takes.len(),
        hms(total as f64 / f64::from(rec.input().sample_rate())),
        session.markers.len(),
        dropped
    );
    for t in &session.takes {
        eprintln!(
            "  {}  {} files  {}",
            t.folder,
            t.files.len(),
            hms_tenths(t.length_samples as f64 / f64::from(rec.input().sample_rate()))
        );
    }
    let mut backup_stopped = None;
    if backup_root.is_some() {
        if rec.backup_busy() {
            eprintln!("Finishing the backup copy...");
        }
        let done = rec.wait_backup(Duration::from_secs(60));
        let state = rec.backup_state();
        backup_stopped = Some(!done || state == BackupState::Stopped);
        if !done || state == BackupState::Stopped {
            eprintln!("WARNING: the backup copy is incomplete; the main recording is complete.");
        } else if let Some(b) = &backup_root {
            eprintln!("Backup copy complete: {}.", b.display());
        }
    }
    // FR-44: the show report, from the writer's statistics.
    let run = osmt_core::ReportRun {
        dropout_frames: dropped,
        backup_stopped,
        print_silence_frames: rec.print_missing_frames(),
        schedule: sched.as_ref().map_or_else(Vec::new, |s| s.events.clone()),
    };
    let no = std::sync::atomic::AtomicBool::new(false);
    match osmt_engine::make_report(&folder, &session, Some(run), &no, &mut |_| {}) {
        Ok(p) => eprintln!("Show report: {}", p.display()),
        Err(e) => eprintln!("WARNING: no show report: {e}"),
    }
    if dropped > 0 {
        if sched.is_some() {
            // The schedule goes on to the next day.
            eprintln!("WARNING: {dropped} frames were dropped (replaced by silence).");
        } else {
            bail!("{dropped} frames were dropped (replaced by silence)");
        }
    }
    Ok(Ended::Stopped)
}
