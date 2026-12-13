// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli record --schedule` (FR-46): waits for the show's schedule,
//! records each day into a dated folder `<yyyy-mm-dd> <show name>` inside
//! `--out`, then waits for the next day.
//!
//! - **Arming** opens the device, starts the pre-roll (at least 10 s) and
//!   runs Preflight on its own thread; its result is printed and its report
//!   goes into the dated folder.
//! - **Start** at the start time, or on the first signal (with the latest
//!   start), through the same recording as Enter. While armed, Enter starts
//!   recording by hand (the schedule then never stops it) and `stop` quits.
//! - **Stop** after the set minutes of silence past the stop time, only for
//!   a recording the schedule started; `stop` typed by hand works as always.
//! - The computer is kept awake while armed and recording.
//! - The day's events are listed in the show report.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use chrono::NaiveDateTime;
use crossbeam_channel::{Receiver, RecvTimeoutError};
use osmt_core::schedule::DisarmReason;
use osmt_core::{
    schedule_folder_name, unique_folder, RecordingFolder, ScheduleAction, ScheduleInput, Scheduler,
    ShowConfig, StartBy,
};
use osmt_engine::{
    device_facts, PreflightEvent, PreflightJob, PreflightRequest, Recorder, StayAwake, WriteTest,
};

use crate::record::{quit_requested, record_into, Ended, Input, RecordArgs};

/// The schedule while `record --schedule` runs.
pub(crate) struct Sched {
    sched: Scheduler,
    epoch: Instant,
    /// The day's events, for the report.
    pub events: Vec<String>,
    awake: Option<StayAwake>,
    awake_warned: bool,
}

/// How waiting while armed ended.
pub(crate) enum Wait {
    /// Record now (the schedule's start, or Enter).
    Start,
    /// The window ended, or the schedule changed.
    Disarmed,
    /// `stop` typed: quit.
    Quit,
}

impl Sched {
    fn new(show: &ShowConfig) -> Self {
        Sched {
            sched: Scheduler::new(show.schedule.clone()),
            epoch: Instant::now(),
            events: Vec::new(),
            awake: None,
            awake_warned: false,
        }
    }

    /// One scheduler step on the system clock.
    fn tick(
        &mut self,
        recording: bool,
        levels: (Vec<u32>, bool),
    ) -> (NaiveDateTime, Vec<ScheduleAction>) {
        let now = chrono::Local::now().naive_local();
        let actions = self.sched.tick(&ScheduleInput {
            now,
            mono: self.epoch.elapsed(),
            recording,
            loud: &levels.0,
            silent: levels.1,
        });
        self.keep_awake(recording);
        (now, actions)
    }

    fn event(&mut self, now: NaiveDateTime, what: &str) {
        eprintln!("Schedule: {what}.");
        self.events
            .push(format!("{} {what}", now.format("%H:%M:%S")));
    }

    fn line(&self) -> Option<String> {
        self.sched
            .line(chrono::Local::now().naive_local(), self.epoch.elapsed())
    }

    /// Keeps the computer awake while armed and recording (FR-46).
    fn keep_awake(&mut self, recording: bool) {
        if !(recording || self.sched.is_armed()) {
            self.awake = None;
            return;
        }
        if self.awake.is_some() || self.awake_warned {
            return;
        }
        match StayAwake::new("osmt-cli is recording or armed") {
            Ok(a) => self.awake = Some(a),
            Err(e) => {
                self.awake_warned = true;
                eprintln!("WARNING: the computer could not be kept awake: {e}");
            }
        }
    }

    /// While recording: whether the schedule stops it now.
    pub fn should_stop(&mut self, rec: &Recorder, show: &ShowConfig) -> bool {
        let (now, actions) = self.tick(true, levels(rec, show));
        let mut stop = false;
        for a in actions {
            match a {
                ScheduleAction::Stop(silence) => {
                    let what = format!(
                        "Stopped after {} min of silence",
                        (silence.as_secs() + 30) / 60
                    );
                    self.event(now, &what);
                    stop = true;
                }
                ScheduleAction::TakenOver => {
                    self.event(
                        now,
                        "Recording started by hand: the schedule leaves it alone",
                    );
                }
                _ => {}
            }
        }
        stop
    }
}

/// The scheduler's levels from the meters' schedule peaks.
fn levels(rec: &Recorder, show: &ShowConfig) -> (Vec<u32>, bool) {
    let m = rec.input().meters();
    let peaks: Vec<f32> = (0..m.channels()).map(|c| m.take_watch_peak(c)).collect();
    osmt_core::schedule::schedule_levels(show, &peaks)
}

fn track_name(show: &ShowConfig, id: u32) -> String {
    show.track(id)
        .map_or_else(|| format!("track {id}"), |t| t.name.clone())
}

/// Armed: Preflight on its thread, then waits for the schedule's start,
/// Enter (record by hand) or `stop`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn wait_armed(
    sc: &mut Sched,
    rec: &Recorder,
    dev: &osmt_engine::DeviceInfo,
    show: &ShowConfig,
    show_path: &Path,
    folder: &RecordingFolder,
    backup: Option<&Path>,
    input: &Receiver<Input>,
) -> Result<Wait> {
    let console_show = show.clone();
    let req = PreflightRequest {
        show: show.clone(),
        show_path: Some(show_path.to_path_buf()),
        folder: folder.clone(),
        backup: backup.map(Path::to_path_buf),
        device: Some(device_facts(dev, rec.input())),
        device_error: None,
        outputs: Some(u32::from(dev.output_channels)),
        meters: Some(Arc::clone(rec.input().meters())),
        listen: Duration::from_secs(u64::from(show.preflight_listen_s())),
        write_test: WriteTest::default(),
        extra: Some(Box::new(move |cancel| {
            osmt_console::preflight_console(&console_show, osmt_console::DEFAULT_TIMEOUT, cancel)
                .into_iter()
                .collect()
        })),
    };
    let mut job = match PreflightJob::spawn(req) {
        Ok(j) => {
            eprintln!("Preflight running…");
            Some(j)
        }
        Err(e) => {
            eprintln!("WARNING: Preflight did not start: {e}");
            None
        }
    };
    let end_job = |job: &mut Option<PreflightJob>| {
        if let Some(j) = job.take() {
            // Recording never waits for it: it ends on its own thread.
            j.cancel();
            let _ = std::thread::Builder::new()
                .name("osmt-preflight-end".into())
                .spawn(move || drop(j));
        }
    };
    eprintln!("Armed. Enter records now; stop quits.");
    let mut last_line = Instant::now();
    loop {
        let key = input.recv_timeout(Duration::from_millis(100));
        if quit_requested() || matches!(key, Ok(Input::Stop)) {
            // Quitting (stop or Ctrl+C): Preflight removes its test file
            // before the program ends, so wait for it here.
            if let Some(j) = job.take() {
                j.cancel();
                drop(j);
            }
            eprintln!("Stopped before recording.");
            return Ok(Wait::Quit);
        }
        match key {
            Ok(Input::Stop) => {}
            Ok(Input::Help(t)) if t.is_empty() => {
                end_job(&mut job);
                return Ok(Wait::Start);
            }
            Ok(_) => eprintln!("Armed: press Enter to record now, or type stop to quit."),
            Err(RecvTimeoutError::Timeout) => {}
            // No keyboard (a service): just wait.
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(100)),
        }
        if let Some(j) = &job {
            let mut done = None;
            for e in j.events().try_iter() {
                if let PreflightEvent::Done(r) = e {
                    done = Some(r);
                }
            }
            if let Some(r) = done {
                job = None;
                match r {
                    Ok(b) => {
                        let (result, report) = *b;
                        crate::preflight::print_result(&result, report.as_deref());
                    }
                    Err(e) => eprintln!("WARNING: Preflight: {e}"),
                }
            }
        }
        let (now, actions) = sc.tick(false, levels(rec, show));
        for a in actions {
            match a {
                ScheduleAction::Start(by) => {
                    let what = match by {
                        StartBy::Time => "Started at the start time".to_owned(),
                        StartBy::Signal(id) => {
                            format!("Started on signal: {}", track_name(show, id))
                        }
                        StartBy::LatestStart => {
                            "Started at the latest start time, without a signal".to_owned()
                        }
                    };
                    sc.event(now, &what);
                    end_job(&mut job);
                    return Ok(Wait::Start);
                }
                ScheduleAction::Disarm(why) => {
                    sc.event(
                        now,
                        match why {
                            DisarmReason::WindowEnded => "Disarmed: no recording started in time",
                            DisarmReason::Skipped => "Disarmed: skipped today",
                            DisarmReason::Changed => "Disarmed: the schedule changed",
                        },
                    );
                    end_job(&mut job);
                    return Ok(Wait::Disarmed);
                }
                ScheduleAction::Missed => {
                    sc.event(now, "Missed the start: press Enter to record");
                }
                _ => {}
            }
        }
        if last_line.elapsed() >= Duration::from_secs(30) {
            last_line = Instant::now();
            if let Some(l) = sc.line() {
                eprintln!("{l}");
            }
        }
    }
}

/// `record --schedule`: waits, arms, records into dated folders inside
/// `--out`, day after day, until `stop` (or Ctrl+C while waiting).
pub(crate) fn scheduled(args: &RecordArgs, input: &Receiver<Input>) -> Result<()> {
    let show = ShowConfig::load(&args.show)
        .with_context(|| format!("loading show {}", args.show.display()))?;
    let Some(s) = &show.schedule else {
        bail!("the show has no schedule (set one in the app: Show editor → Schedule)");
    };
    if let Some(p) = s.problem() {
        bail!("the show's schedule cannot run: {p}");
    }
    if !s.enabled {
        bail!("the show's schedule is switched off");
    }
    std::fs::create_dir_all(&args.out)
        .with_context(|| format!("creating {}", args.out.display()))?;
    let mut sc = Sched::new(&show);
    let mut shown = None;
    eprintln!(
        "Waiting for the schedule of \"{}\"; recordings go into {}. Type stop to quit.",
        show.name,
        args.out.display()
    );
    loop {
        if quit_requested() {
            return Ok(());
        }
        match input.recv_timeout(Duration::from_millis(500)) {
            Ok(Input::Stop) => return Ok(()),
            Ok(_) => eprintln!("Waiting for the schedule; type stop to quit."),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(500)),
        }
        let (now, actions) = sc.tick(false, (Vec::new(), false));
        let line = sc.line();
        if line != shown {
            if let Some(l) = &line {
                eprintln!("{l}");
            }
            shown = line;
        }
        for a in actions {
            let ScheduleAction::Arm { day, missed } = a else {
                continue;
            };
            sc.events.clear();
            sc.event(now, "Armed");
            if missed {
                sc.event(now, "Missed the start: press Enter to record");
            }
            // The show as it is now (edited since the start, maybe).
            let show = ShowConfig::load(&args.show)
                .with_context(|| format!("loading show {}", args.show.display()))?;
            sc.sched.set_schedule(show.schedule.clone());
            let folder = unique_folder(&args.out, &schedule_folder_name(day, &show.name));
            eprintln!("Recording folder: {}", folder.display());
            match record_into(args, &folder, input, Some(&mut sc)) {
                Ok(Ended::Quit) => return Ok(()),
                Ok(_) => {}
                Err(e) => eprintln!("ERROR: {e:#}"),
            }
            shown = None;
        }
    }
}
