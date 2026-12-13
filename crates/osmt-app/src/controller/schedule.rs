// SPDX-License-Identifier: GPL-3.0-or-later

//! Scheduled recording in the controller (FR-46, NFR-14).
//!
//! - Each tick feeds the show's schedule to the core [`Scheduler`] with the
//!   local time, a monotonic time, whether recording, and the armed record
//!   tracks' peaks (the meters' own schedule set), and carries out what it
//!   asks.
//! - **Arm:** the dated folder `<yyyy-mm-dd> <show name>` under the
//!   recordings folder (when not recording), the device if it is closed,
//!   Preflight, and the pre-roll on at least 10 s while armed.
//! - **Start** and **Stop** go through the same `record` and
//!   `stop_recording` as the buttons (record-safe rules, take numbers,
//!   never overwriting). The schedule only stops a recording it started.
//! - The computer is kept awake while armed and while recording.
//! - Arming, the start and the stop are logged, and listed in the report
//!   written when that recording stops.
//! - The clock is the system's, or a simulated one in tests.

use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use osmt_core::schedule::{DisarmReason, ARMED_PRE_ROLL_S};
use osmt_core::{
    schedule_folder_name, unique_folder, ScheduleAction, ScheduleInput, ScheduleState, Scheduler,
    StartBy,
};
use osmt_engine::StayAwake;
use osmt_remote::ScheduleStatus;

use super::{msg, AppResult, Controller};

/// A clock: local wall time and a monotonic time.
pub type ScheduleClock = Box<dyn FnMut() -> (NaiveDateTime, Duration) + Send>;

/// The controller's schedule state.
pub(super) struct ScheduleCtl {
    sched: Scheduler,
    clock: Option<ScheduleClock>,
    epoch: Instant,
    /// The last time the clock gave (for status lines between ticks).
    now: Option<(NaiveDateTime, Duration)>,
    awake: Option<StayAwake>,
    /// The system refused to stay awake (warned once).
    awake_refused: bool,
    /// What happened today, for the report of the recording it belongs to.
    events: Vec<String>,
    /// The running recording belongs to today's schedule (started by it,
    /// or by a person while armed): its report lists `events`.
    report_events: bool,
}

impl Default for ScheduleCtl {
    fn default() -> Self {
        ScheduleCtl {
            sched: Scheduler::default(),
            clock: None,
            epoch: Instant::now(),
            now: None,
            awake: None,
            awake_refused: false,
            events: Vec::new(),
            report_events: false,
        }
    }
}

impl std::fmt::Debug for ScheduleCtl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScheduleCtl")
            .field("state", &self.sched.state())
            .finish_non_exhaustive()
    }
}

impl ScheduleCtl {
    fn clock(&mut self) -> (NaiveDateTime, Duration) {
        let t = match &mut self.clock {
            Some(c) => c(),
            None => (chrono::Local::now().naive_local(), self.epoch.elapsed()),
        };
        self.now = Some(t);
        t
    }
}

impl Controller {
    /// Uses a simulated clock for the schedule (tests): it returns the
    /// local wall time and a monotonic time.
    pub fn set_schedule_clock(&mut self, clock: ScheduleClock) {
        self.schedule.clock = Some(clock);
        self.schedule.now = None;
    }

    /// The schedule's state (FR-46).
    pub fn schedule_state(&self) -> ScheduleState {
        self.schedule.sched.state()
    }

    /// Whether a schedule is armed.
    pub fn schedule_armed(&self) -> bool {
        self.schedule.sched.is_armed()
    }

    /// Whether the running recording was started by the schedule, which
    /// may still stop it.
    pub fn schedule_owns_recording(&self) -> bool {
        self.schedule.sched.owns_recording()
    }

    /// The schedule's line for the transport, the Big clock and the phone:
    /// `None` without a schedule.
    pub fn schedule_line(&self) -> Option<String> {
        let (now, mono) = self.schedule.now?;
        self.schedule.sched.line(now, mono)
    }

    /// Whether Skip today would do something now.
    pub fn can_skip_schedule(&self) -> bool {
        self.schedule
            .now
            .is_some_and(|(now, _)| self.schedule.sched.can_skip(now))
    }

    /// Skip today (FR-46): disarms, or cancels the schedule's stop of a
    /// running recording (never stops it), or skips today's arm still to
    /// come.
    pub fn skip_schedule(&mut self) -> AppResult<()> {
        let (now, _) = self.schedule.clock();
        let Some(actions) = self.schedule.sched.skip(now) else {
            return msg("Nothing to skip today.");
        };
        self.schedule_event(now, "Skipped today");
        self.info("Schedule: today is skipped.");
        for a in actions {
            self.schedule_act(a, now);
        }
        Ok(())
    }

    /// The schedule as remotes see it.
    pub fn schedule_status(&self) -> ScheduleStatus {
        let state = self.schedule.sched.state();
        let next = self
            .schedule
            .now
            .and_then(|(now, _)| self.schedule.sched.next(now));
        ScheduleStatus {
            state: state.as_str().to_owned(),
            line: self.schedule_line().unwrap_or_default(),
            next_at: next
                .as_ref()
                .map(|(t, _)| t.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default(),
            next: next.map(|(_, what)| what).unwrap_or_default(),
            can_skip: self.can_skip_schedule(),
        }
    }

    /// The pre-roll to use: the show's, at least 10 s while a schedule is
    /// armed (FR-46).
    pub(super) fn effective_pre_roll(&self) -> Option<f64> {
        if self.schedule.sched.is_armed() {
            Some(self.show.pre_roll_s.unwrap_or(0.0).max(ARMED_PRE_ROLL_S))
        } else {
            self.show.pre_roll_s
        }
    }

    /// The events of today's schedule for the report of the recording that
    /// just stopped (empty when it was not the schedule's).
    pub(super) fn schedule_report_events(&mut self) -> Vec<String> {
        if std::mem::take(&mut self.schedule.report_events) {
            self.schedule.events.clone()
        } else {
            Vec::new()
        }
    }

    fn schedule_event(&mut self, now: NaiveDateTime, what: &str) {
        self.schedule
            .events
            .push(format!("{} {what}", now.format("%H:%M:%S")));
    }

    /// One schedule step (every tick).
    pub(super) fn schedule_tick(&mut self) {
        if self.schedule.sched.schedule() != self.show.schedule.as_ref() {
            self.schedule.sched.set_schedule(self.show.schedule.clone());
        }
        let (now, mono) = self.schedule.clock();
        let (loud, silent) = self.schedule_levels();
        let actions = self.schedule.sched.tick(&ScheduleInput {
            now,
            mono,
            recording: self.rec.is_some(),
            loud: &loud,
            silent,
        });
        for a in actions {
            self.schedule_act(a, now);
        }
        self.keep_awake();
    }

    /// The armed record tracks at or above the start level since the last
    /// tick, and whether all were below the silence threshold. Takes the
    /// meters' schedule peaks every tick, so each covers one tick.
    fn schedule_levels(&mut self) -> (Vec<u32>, bool) {
        let Some(r) = &self.recorder else {
            return (Vec::new(), false);
        };
        let meters = r.input().meters();
        let channels = u32::from(r.input().channels());
        let peaks: Vec<f32> = (0..meters.channels())
            .map(|c| meters.take_watch_peak(c))
            .collect();
        let start = self
            .show
            .schedule
            .as_ref()
            .map_or(0.01, osmt_core::Schedule::start_level_linear);
        let quiet = self.show.auto_marker_settings().threshold_linear() as f32;
        let mut loud = Vec::new();
        let mut silent = true;
        let mut any = false;
        for t in self.show.recordable_tracks(channels) {
            let Some(&p) = peaks.get(t.channel as usize - 1) else {
                continue;
            };
            any = true;
            if p >= start {
                loud.push(t.id);
            }
            if p >= quiet {
                silent = false;
            }
        }
        (loud, any && silent)
    }

    fn track_name(&self, id: u32) -> String {
        self.show
            .tracks()
            .iter()
            .find(|t| t.id == id)
            .map_or_else(|| format!("track {id}"), |t| t.name.clone())
    }

    fn schedule_act(&mut self, a: ScheduleAction, now: NaiveDateTime) {
        match a {
            ScheduleAction::Arm { day, missed } => {
                self.schedule.events.clear();
                self.schedule.report_events = false;
                self.schedule_event(now, "Armed");
                self.info(format!("Schedule armed for {day}."));
                self.schedule_arm(day);
                if missed {
                    self.schedule_missed(now);
                }
            }
            ScheduleAction::Missed => self.schedule_missed(now),
            ScheduleAction::Disarm(why) => {
                let text = match why {
                    DisarmReason::WindowEnded => "Disarmed: no recording started in time",
                    DisarmReason::Skipped => "Disarmed: skipped today",
                    DisarmReason::Changed => "Disarmed: the schedule changed",
                };
                self.schedule_event(now, text);
                self.info(format!("Schedule: {}.", text.to_lowercase()));
                self.sync_pre_roll();
            }
            ScheduleAction::Start(by) => {
                let why = match by {
                    StartBy::Time => "Started at the start time".to_owned(),
                    StartBy::Signal(id) => format!("Started on signal: {}", self.track_name(id)),
                    StartBy::LatestStart => {
                        "Started at the latest start time, without a signal".to_owned()
                    }
                };
                self.schedule_event(now, &why);
                self.schedule.report_events = true;
                match self.record() {
                    Ok(_) => self.info(format!("Schedule: {}.", why.to_lowercase())),
                    Err(e) => {
                        self.schedule.sched.start_failed();
                        self.schedule_event(now, &format!("Could not start: {e}"));
                        self.error(format!(
                            "The schedule could not start recording: {e}. Press Record to record."
                        ));
                    }
                }
            }
            ScheduleAction::Stop(silence) => {
                let what = format!(
                    "Stopped after {} min of silence",
                    (silence.as_secs() + 30) / 60
                );
                self.schedule_event(now, &what);
                self.info(format!("Schedule: {}.", what.to_lowercase()));
                if let Err(e) = self.stop_recording() {
                    self.error(format!("The schedule could not stop recording: {e}"));
                }
            }
            ScheduleAction::TakenOver => {
                self.schedule_event(
                    now,
                    "Recording started by hand: the schedule leaves it alone",
                );
                self.schedule.report_events = true;
                self.info("Schedule: recording started by hand; the schedule will not stop it.");
            }
        }
    }

    fn schedule_missed(&mut self, now: NaiveDateTime) {
        self.schedule_event(now, "Missed the start");
        self.warn(
            "Schedule: the start time passed while the app was closed or the computer was \
             asleep. Press Record to record.",
        );
    }

    /// Arming (FR-46): dated folder, device, pre-roll, Preflight.
    fn schedule_arm(&mut self, day: chrono::NaiveDate) {
        if self.rec.is_some() {
            return;
        }
        self.close_player();
        match self.settings.recordings_folder() {
            Some(parent) => {
                let name = schedule_folder_name(day, &self.show.name);
                let path = unique_folder(&parent, &name);
                let made = std::fs::create_dir_all(&parent)
                    .map_err(|e| e.to_string())
                    .and_then(|()| self.new_folder(&path).map_err(|e| e.to_string()));
                match made {
                    Ok(()) => self.info(format!("Schedule: recording into {}.", path.display())),
                    Err(e) => self.error(format!(
                        "Schedule: could not create {}: {e}",
                        path.display()
                    )),
                }
            }
            None => self.error("Schedule: no recordings folder is set (Options → Schedule)."),
        }
        if self.recorder.is_none() {
            if let Err(e) = self.reopen_input() {
                self.error(format!("Schedule: the audio device did not open: {e}"));
            }
        }
        self.sync_pre_roll();
        if self.folder.is_some() {
            if let Err(e) = self.preflight() {
                self.warn(format!("Schedule: {e}"));
            }
        }
    }

    /// Keeps the computer awake while armed and while recording (FR-46).
    fn keep_awake(&mut self) {
        let want = self.schedule.sched.is_armed() || self.rec.is_some();
        if !want {
            self.schedule.awake = None;
            self.schedule.awake_refused = false;
            return;
        }
        if self.schedule.awake.is_some() || self.schedule.awake_refused {
            return;
        }
        match StayAwake::new("Open Soundcheck MT is recording or armed") {
            Ok(a) => self.schedule.awake = Some(a),
            Err(e) => {
                self.schedule.awake_refused = true;
                self.warn(format!("The computer could not be kept awake: {e}"));
            }
        }
    }

    /// Whether the app is keeping the computer awake now.
    pub fn keeping_awake(&self) -> bool {
        self.schedule.awake.is_some()
    }
}
