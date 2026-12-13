// SPDX-License-Identifier: GPL-3.0-or-later

//! Scheduled recording (FR-46, NFR-14): the show's optional `schedule` and
//! the [`Scheduler`], a state machine driven by the clock it is given.
//!
//! The scheduler never touches a device or a file. Each [`Scheduler::tick`]
//! gets the local wall-clock time (for the arm, start and stop times), a
//! monotonic time (for the signal hold and the silence period, so a clock
//! change never shortens them), whether anything is recording, and the
//! levels; it answers with what to do. Its rules:
//!
//! - A schedule **day** begins at its arm time: a start or stop time earlier
//!   in the day than the arm time is on the next calendar day.
//! - It arms at the arm time, or when it is first ticked inside the day's
//!   window (between the arm time and the later of the latest start and the
//!   stop time; without either, until the next arm time). Ticked after the
//!   window, it waits for the next day.
//! - Armed after its start time had passed (the app was closed or the
//!   computer asleep), it does not start by itself: the start was **missed**
//!   and only a person starts the recording.
//! - A recording a person started belongs to the person: the schedule never
//!   stops it. A stop by hand ends the schedule's day.
//! - The silence stop counts silence only from the stop time on, in
//!   monotonic time.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{Datelike, Days, NaiveDate, NaiveDateTime, NaiveTime};
use serde::{Deserialize, Serialize};

/// Start level of a new schedule, in dBFS (FR-46).
pub const DEFAULT_START_LEVEL_DB: f64 = -40.0;
/// Allowed start levels, in dBFS.
pub const START_LEVEL_RANGE_DB: (f64, f64) = (-60.0, -10.0);
/// Allowed silence periods, in minutes.
pub const SILENCE_MIN_RANGE: (u32, u32) = (1, 60);
/// How long a track must stay above the start level to start a recording.
pub const SIGNAL_HOLD: Duration = Duration::from_millis(500);
/// A start time this late is still kept; later, the start was missed.
pub const LATE_GRACE: Duration = Duration::from_secs(60);
/// Shortest pre-roll while a schedule is armed, in seconds (FR-46).
pub const ARMED_PRE_ROLL_S: f64 = 10.0;

/// How a scheduled recording starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StartMode {
    /// At `start_at`.
    Time,
    /// On the first signal after arming, at the latest at `start_at`.
    Signal,
}

/// The show's schedule (FR-46): arm, start and stop times in local time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schedule {
    /// Whether the schedule runs.
    pub enabled: bool,
    /// The one day it runs; `None` means every day the show is open.
    #[serde(default, with = "opt_date")]
    pub date: Option<NaiveDate>,
    /// When it arms (Preflight, device, pre-roll).
    #[serde(with = "hm")]
    pub arm_at: NaiveTime,
    /// How the recording starts.
    pub start: StartMode,
    /// Start time ([`StartMode::Time`]), or the latest start
    /// ([`StartMode::Signal`], optional).
    #[serde(default, with = "opt_hm")]
    pub start_at: Option<NaiveTime>,
    /// Minutes of silence that stop the recording; `None` never stops it.
    #[serde(default)]
    pub stop_after_silence_min: Option<u32>,
    /// The silence stop only counts from this time; `None` means any time.
    #[serde(default, with = "opt_hm")]
    pub stop_not_before: Option<NaiveTime>,
    /// Start level in dBFS ([`StartMode::Signal`]); omitted at
    /// [`DEFAULT_START_LEVEL_DB`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_level_db: Option<f64>,
}

impl Default for Schedule {
    /// Every day: arm at 18:00, start on signal, at the latest at 20:00, no
    /// automatic stop.
    fn default() -> Self {
        Schedule {
            enabled: true,
            date: None,
            arm_at: hm_time(18, 0),
            start: StartMode::Signal,
            start_at: Some(hm_time(20, 0)),
            stop_after_silence_min: None,
            stop_not_before: None,
            start_level_db: None,
        }
    }
}

fn hm_time(h: u32, m: u32) -> NaiveTime {
    // Hours and minutes in range: always a valid time.
    NaiveTime::from_hms_opt(h, m, 0).unwrap_or_default()
}

/// One schedule day's times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// The day (the date of its arm time).
    pub day: NaiveDate,
    /// Arm time.
    pub arm: NaiveDateTime,
    /// Start time, or latest start.
    pub start: Option<NaiveDateTime>,
    /// Silence counts from here.
    pub stop_not_before: Option<NaiveDateTime>,
    /// Arming ends here (and a missed start is given up).
    pub end: NaiveDateTime,
}

impl Schedule {
    /// Why the schedule cannot run, if it cannot.
    pub fn problem(&self) -> Option<&'static str> {
        (self.start == StartMode::Time && self.start_at.is_none())
            .then_some("a start at a time needs the start time")
    }

    /// Whether it runs: switched on and without a problem.
    pub fn runs(&self) -> bool {
        self.enabled && self.problem().is_none()
    }

    /// Keeps the silence period and start level in range (a hand-edited
    /// file); a start level at the default is stored as `None`.
    pub fn repair(&mut self) {
        let (lo, hi) = SILENCE_MIN_RANGE;
        self.stop_after_silence_min = self.stop_after_silence_min.map(|m| m.clamp(lo, hi));
        self.start_level_db = self.start_level_db.and_then(|db| {
            let (lo, hi) = START_LEVEL_RANGE_DB;
            let db = if db.is_finite() {
                db.clamp(lo, hi)
            } else {
                DEFAULT_START_LEVEL_DB
            };
            (db != DEFAULT_START_LEVEL_DB).then_some(db)
        });
    }

    /// The start level in dBFS.
    pub fn start_level_db(&self) -> f64 {
        self.start_level_db.unwrap_or(DEFAULT_START_LEVEL_DB)
    }

    /// The start level as a linear peak (1.0 = full scale).
    pub fn start_level_linear(&self) -> f32 {
        10f64.powf(self.start_level_db() / 20.0) as f32
    }

    /// Sets the start level, clamped to its range.
    pub fn set_start_level_db(&mut self, db: f64) {
        self.start_level_db = Some(db);
        self.repair();
    }

    /// The schedule day `now` falls in: the date of the last arm time at or
    /// before `now`.
    pub fn day_of(&self, now: NaiveDateTime) -> NaiveDate {
        if now.time() >= self.arm_at {
            now.date()
        } else {
            now.date().pred_opt().unwrap_or(now.date())
        }
    }

    /// Whether the schedule runs on `day`.
    pub fn runs_on(&self, day: NaiveDate) -> bool {
        self.date.is_none_or(|d| d == day)
    }

    /// The times of `day`.
    pub fn window(&self, day: NaiveDate) -> Window {
        let next = day.checked_add_days(Days::new(1)).unwrap_or(day);
        let arm = day.and_time(self.arm_at);
        let at = |t: NaiveTime| {
            if t >= self.arm_at {
                day.and_time(t)
            } else {
                next.and_time(t)
            }
        };
        let start = self.start_at.map(at);
        let stop_not_before = self.stop_not_before.map(at);
        let next_arm = next.and_time(self.arm_at);
        let end = match (start, stop_not_before) {
            (None, None) => next_arm,
            (a, b) => a.max(b).unwrap_or(next_arm).min(next_arm),
        };
        Window {
            day,
            arm,
            start,
            stop_not_before,
            end,
        }
    }

    /// The next arm time after the day `done` (or from `now` when `None`),
    /// if there is one.
    pub fn next_arm(&self, now: NaiveDateTime, done: Option<NaiveDate>) -> Option<NaiveDateTime> {
        let today = self.day_of(now);
        let open_today = done.is_none_or(|d| d < today) && now < self.window(today).end;
        let first = if open_today {
            today
        } else {
            today.checked_add_days(Days::new(1))?
        };
        match self.date {
            Some(d) if d >= first => Some(self.window(d).arm),
            Some(_) => None,
            None => Some(self.window(first).arm),
        }
    }
}

/// The folder name of a scheduled recording: `<yyyy-mm-dd> <show name>`,
/// sanitized like file names (FR-46).
pub fn schedule_folder_name(day: NaiveDate, show_name: &str) -> String {
    let name = crate::naming::sanitize(&format!(
        "{:04}-{:02}-{:02} {}",
        day.year(),
        day.month(),
        day.day(),
        show_name.trim()
    ));
    if name.is_empty() {
        format!("{:04}-{:02}-{:02}", day.year(), day.month(), day.day())
    } else {
        name
    }
}

/// `parent/<name>`, or `parent/<name> 2`, ` 3`… when it exists.
pub fn unique_folder(parent: &Path, name: &str) -> PathBuf {
    let first = parent.join(name);
    if !first.exists() {
        return first;
    }
    (2u32..)
        .map(|n| parent.join(format!("{name} {n}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

// ------------------------------------------------------------ scheduler

/// What the scheduler is told on each tick.
#[derive(Debug, Clone, Copy)]
pub struct ScheduleInput<'a> {
    /// Local wall-clock time.
    pub now: NaiveDateTime,
    /// Monotonic time (any fixed origin).
    pub mono: Duration,
    /// Whether a recording is running (by the schedule or by hand).
    pub recording: bool,
    /// IDs of the armed record tracks at or above the start level since
    /// the last tick.
    pub loud: &'a [u32],
    /// Whether every armed record track was below the silence threshold
    /// since the last tick.
    pub silent: bool,
}

/// What started a scheduled recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartBy {
    /// The start time.
    Time,
    /// A signal on this track.
    Signal(u32),
    /// The latest start time, without a signal.
    LatestStart,
}

/// Why a schedule disarmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisarmReason {
    /// The day's window ended without a start.
    WindowEnded,
    /// Skip today.
    Skipped,
    /// The schedule was switched off or changed so today's window no
    /// longer holds now.
    Changed,
}

/// What the scheduler asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleAction {
    /// Arm for `day`: dated folder, device, Preflight, pre-roll. `missed`
    /// when the start time had already passed.
    Arm {
        /// The schedule day.
        day: NaiveDate,
        /// The start time had passed: it will not start by itself.
        missed: bool,
    },
    /// No longer armed (the device and folder stay as they are).
    Disarm(DisarmReason),
    /// Start recording, as Record.
    Start(StartBy),
    /// Stop the recording it started, as a confirmed Stop, after this much
    /// silence.
    Stop(Duration),
    /// A person started recording while armed (or inside the window): the
    /// schedule leaves this recording alone.
    TakenOver,
    /// The start time passed while armed without the app seeing it in time
    /// (the computer was asleep): only a person starts the recording now.
    Missed,
}

/// The scheduler's state, as the phone shows it (FR-46).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleState {
    /// No schedule, or switched off.
    Off,
    /// Waiting for an arm time.
    Waiting,
    /// Armed.
    Armed,
    /// Recording, started by the schedule or taken over by a person.
    Recording,
    /// Today's scheduled recording is over.
    Done,
    /// Today was skipped.
    Skipped,
}

impl ScheduleState {
    /// The word for the remote status.
    pub fn as_str(self) -> &'static str {
        match self {
            ScheduleState::Off => "off",
            ScheduleState::Waiting => "waiting",
            ScheduleState::Armed => "armed",
            ScheduleState::Recording => "recording",
            ScheduleState::Done => "done",
            ScheduleState::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Armed {
        day: NaiveDate,
        missed: bool,
    },
    /// Recording that the schedule started; `auto_stop` off after Skip.
    Recording {
        day: NaiveDate,
        auto_stop: bool,
    },
    /// Recording a person started while the day was the schedule's.
    Hand {
        day: NaiveDate,
    },
    Finished {
        day: NaiveDate,
        skipped: bool,
    },
}

/// The scheduler (FR-46): see the module documentation for its rules.
#[derive(Debug, Clone, Default)]
pub struct Scheduler {
    schedule: Option<Schedule>,
    phase: Option<Phase>,
    /// Per loud track: when it went loud (monotonic).
    loud_since: Vec<(u32, Duration)>,
    /// Silence start (monotonic), counted from the stop time on.
    silent_since: Option<Duration>,
    /// When the stop time was first seen passed (monotonic).
    stop_open: Option<Duration>,
    last_now: Option<NaiveDateTime>,
}

impl Scheduler {
    /// A scheduler for `schedule`.
    pub fn new(schedule: Option<Schedule>) -> Self {
        Scheduler {
            schedule,
            ..Scheduler::default()
        }
    }

    /// The schedule it follows.
    pub fn schedule(&self) -> Option<&Schedule> {
        self.schedule.as_ref()
    }

    /// Replaces the schedule; it applies from the next tick, also while
    /// armed (FR-46).
    pub fn set_schedule(&mut self, schedule: Option<Schedule>) {
        if self.schedule != schedule {
            self.schedule = schedule;
            self.stop_open = None;
            self.silent_since = None;
        }
    }

    fn phase(&self) -> Phase {
        self.phase.unwrap_or(Phase::Idle)
    }

    /// Whether it is armed (waiting to start, or with a missed start).
    pub fn is_armed(&self) -> bool {
        matches!(self.phase(), Phase::Armed { .. })
    }

    /// Whether the running recording was started by the schedule (and the
    /// schedule may still stop it).
    pub fn owns_recording(&self) -> bool {
        matches!(self.phase(), Phase::Recording { .. })
    }

    /// Whether armed with the start missed.
    pub fn missed(&self) -> bool {
        matches!(self.phase(), Phase::Armed { missed: true, .. })
    }

    /// The schedule day it is armed or recording for.
    pub fn day(&self) -> Option<NaiveDate> {
        match self.phase() {
            Phase::Armed { day, .. } | Phase::Recording { day, .. } | Phase::Hand { day } => {
                Some(day)
            }
            Phase::Idle | Phase::Finished { .. } => None,
        }
    }

    /// The Start it asked for failed: it stays armed, as a missed start,
    /// so a person can start.
    pub fn start_failed(&mut self) {
        if let Phase::Recording { day, .. } = self.phase() {
            self.phase = Some(Phase::Armed { day, missed: true });
        }
    }

    /// One step. Returns what to do, in order.
    pub fn tick(&mut self, input: &ScheduleInput) -> Vec<ScheduleAction> {
        let mut out = Vec::new();
        self.track_loud(input);
        let now = input.now;
        let last = self.last_now.replace(now);
        let Some(s) = self.schedule.clone().filter(Schedule::runs) else {
            match self.phase() {
                Phase::Armed { .. } => {
                    out.push(ScheduleAction::Disarm(DisarmReason::Changed));
                    self.phase = Some(Phase::Idle);
                }
                // The person's now: never stopped by a schedule that is off.
                Phase::Recording { day, .. } => self.phase = Some(Phase::Hand { day }),
                _ => {}
            }
            return out;
        };
        if let Phase::Finished { day, .. } = self.phase() {
            if s.day_of(now) > day {
                self.phase = Some(Phase::Idle);
            }
        }
        match self.phase() {
            Phase::Idle => self.idle(&s, input, last, &mut out),
            Phase::Armed { day, missed } => self.armed(&s, input, last, day, missed, &mut out),
            Phase::Recording { day, auto_stop } => {
                if !input.recording {
                    self.phase = Some(Phase::Finished {
                        day,
                        skipped: !auto_stop,
                    });
                } else if auto_stop {
                    if let Some(d) = self.silence_stop(&s, input, day) {
                        out.push(ScheduleAction::Stop(d));
                        self.phase = Some(Phase::Finished {
                            day,
                            skipped: false,
                        });
                    }
                }
            }
            Phase::Hand { day } => {
                if !input.recording {
                    self.phase = Some(Phase::Finished {
                        day,
                        skipped: false,
                    });
                }
            }
            Phase::Finished { .. } => {}
        }
        out
    }

    fn idle(
        &mut self,
        s: &Schedule,
        input: &ScheduleInput,
        last: Option<NaiveDateTime>,
        out: &mut Vec<ScheduleAction>,
    ) {
        let now = input.now;
        let day = s.day_of(now);
        if !s.runs_on(day) {
            return;
        }
        let w = s.window(day);
        if now < w.arm || now >= w.end {
            return;
        }
        if input.recording {
            self.phase = Some(Phase::Hand { day });
            out.push(ScheduleAction::TakenOver);
            return;
        }
        // Missed: its start had passed when first seen inside the window
        // (opened late), or passed during a gap in the ticks (asleep).
        let missed = w.start.is_some_and(|t| {
            let late = now.signed_duration_since(t);
            late.to_std().is_ok_and(|l| l > LATE_GRACE)
                || last.is_some_and(|l| l < t && gap(l, now))
        });
        self.phase = Some(Phase::Armed { day, missed });
        self.silent_since = None;
        self.stop_open = None;
        out.push(ScheduleAction::Arm { day, missed });
        if !missed {
            // A start time reached on this very tick.
            self.armed(s, input, last, day, false, out);
        }
    }

    fn armed(
        &mut self,
        s: &Schedule,
        input: &ScheduleInput,
        last: Option<NaiveDateTime>,
        day: NaiveDate,
        missed: bool,
        out: &mut Vec<ScheduleAction>,
    ) {
        let now = input.now;
        let w = s.window(day);
        if !s.runs_on(day) || now < w.arm {
            out.push(ScheduleAction::Disarm(DisarmReason::Changed));
            self.phase = Some(Phase::Idle);
            return;
        }
        if input.recording {
            self.phase = Some(Phase::Hand { day });
            out.push(ScheduleAction::TakenOver);
            return;
        }
        if !missed && self.try_start(s, input, last, day, &w, out) {
            return;
        }
        // The window ends after a start due at its end had its chance.
        if now >= w.end {
            out.push(ScheduleAction::Disarm(DisarmReason::WindowEnded));
            self.phase = Some(Phase::Finished {
                day,
                skipped: false,
            });
        }
    }

    /// Starts when due; marks a start the app did not see in time as
    /// missed. Returns whether it started.
    fn try_start(
        &mut self,
        s: &Schedule,
        input: &ScheduleInput,
        last: Option<NaiveDateTime>,
        day: NaiveDate,
        w: &Window,
        out: &mut Vec<ScheduleAction>,
    ) -> bool {
        let now = input.now;
        let start_due = w.start.filter(|&t| now >= t);
        if let Some(t) = start_due {
            let late = now
                .signed_duration_since(t)
                .to_std()
                .unwrap_or(Duration::ZERO);
            if late > LATE_GRACE || last.is_some_and(|l| l < t && gap(l, now)) {
                self.phase = Some(Phase::Armed { day, missed: true });
                out.push(ScheduleAction::Missed);
                return false;
            }
        }
        let by = match s.start {
            StartMode::Time => start_due.map(|_| StartBy::Time),
            StartMode::Signal => self
                .held(input.mono)
                .map(StartBy::Signal)
                .or(start_due.map(|_| StartBy::LatestStart)),
        };
        let Some(by) = by else {
            return false;
        };
        self.phase = Some(Phase::Recording {
            day,
            auto_stop: true,
        });
        self.silent_since = None;
        self.stop_open = None;
        out.push(ScheduleAction::Start(by));
        true
    }

    fn track_loud(&mut self, input: &ScheduleInput) {
        self.loud_since.retain(|(id, _)| input.loud.contains(id));
        for &id in input.loud {
            if !self.loud_since.iter().any(|(i, _)| *i == id) {
                self.loud_since.push((id, input.mono));
            }
        }
    }

    /// The first track that has stayed loud for [`SIGNAL_HOLD`].
    fn held(&self, mono: Duration) -> Option<u32> {
        self.loud_since
            .iter()
            .filter(|(_, since)| mono.saturating_sub(*since) >= SIGNAL_HOLD)
            .min_by_key(|(_, since)| *since)
            .map(|(id, _)| *id)
    }

    fn silence_stop(
        &mut self,
        s: &Schedule,
        input: &ScheduleInput,
        day: NaiveDate,
    ) -> Option<Duration> {
        let minutes = s.stop_after_silence_min?;
        let w = s.window(day);
        if w.stop_not_before.is_some_and(|t| input.now < t) {
            return None;
        }
        let open = *self.stop_open.get_or_insert(input.mono);
        if !input.silent {
            self.silent_since = None;
            return None;
        }
        let since = (*self.silent_since.get_or_insert(input.mono)).max(open);
        let silent = input.mono.saturating_sub(since);
        (silent >= Duration::from_secs(u64::from(minutes) * 60)).then_some(silent)
    }

    /// Skip today (FR-46): disarms, ends the schedule's stop of a running
    /// recording (never stops it), or skips today's arm still to come.
    /// Returns what to do, or `None` when there is nothing to skip today.
    pub fn skip(&mut self, now: NaiveDateTime) -> Option<Vec<ScheduleAction>> {
        let s = self.schedule.clone().filter(Schedule::runs)?;
        match self.phase() {
            Phase::Armed { day, .. } => {
                self.phase = Some(Phase::Finished { day, skipped: true });
                Some(vec![ScheduleAction::Disarm(DisarmReason::Skipped)])
            }
            Phase::Recording {
                day,
                auto_stop: true,
            } => {
                self.phase = Some(Phase::Recording {
                    day,
                    auto_stop: false,
                });
                Some(Vec::new())
            }
            Phase::Idle => {
                let arm = s.next_arm(now, None)?;
                let day = s.day_of(arm);
                (arm.date() == now.date() || day == s.day_of(now)).then(|| {
                    self.phase = Some(Phase::Finished { day, skipped: true });
                    Vec::new()
                })
            }
            _ => None,
        }
    }

    /// Whether Skip today would do something.
    pub fn can_skip(&self, now: NaiveDateTime) -> bool {
        self.clone().skip(now).is_some()
    }

    /// The state for the phone (FR-46).
    pub fn state(&self) -> ScheduleState {
        if !self.schedule.as_ref().is_some_and(Schedule::runs)
            && !matches!(self.phase(), Phase::Recording { .. } | Phase::Hand { .. })
        {
            return ScheduleState::Off;
        }
        match self.phase() {
            Phase::Idle => ScheduleState::Waiting,
            Phase::Armed { .. } => ScheduleState::Armed,
            Phase::Recording { .. } | Phase::Hand { .. } => ScheduleState::Recording,
            Phase::Finished { skipped: false, .. } => ScheduleState::Done,
            Phase::Finished { skipped: true, .. } => ScheduleState::Skipped,
        }
    }

    /// The next time something happens and what, for the status line:
    /// `(time, text)`.
    pub fn next(&self, now: NaiveDateTime) -> Option<(NaiveDateTime, String)> {
        let s = self.schedule.as_ref().filter(|s| s.runs())?;
        match self.phase() {
            Phase::Idle | Phase::Finished { .. } => {
                let done = match self.phase() {
                    Phase::Finished { day, .. } => Some(day),
                    _ => None,
                };
                s.next_arm(now, done).map(|t| (t, "arms".to_owned()))
            }
            Phase::Armed { missed: true, .. } => None,
            Phase::Armed { day, .. } => {
                let w = s.window(day);
                let t = w.start?;
                Some((
                    t,
                    match s.start {
                        StartMode::Time => "starts".to_owned(),
                        StartMode::Signal => "starts at the latest".to_owned(),
                    },
                ))
            }
            Phase::Recording {
                day,
                auto_stop: true,
            } => {
                s.stop_after_silence_min?;
                let w = s.window(day);
                w.stop_not_before
                    .filter(|&t| now < t)
                    .map(|t| (t, "silence counts".to_owned()))
            }
            _ => None,
        }
    }

    /// One line for the transport, the Big clock and the phone (FR-46,
    /// FR-47): `None` when there is no schedule.
    pub fn line(&self, now: NaiveDateTime, mono: Duration) -> Option<String> {
        let s = self.schedule.as_ref();
        let runs = s.is_some_and(Schedule::runs);
        let when = |t: NaiveDateTime| {
            if t.date() == now.date() {
                t.format("%H:%M").to_string()
            } else if Some(t.date()) == now.date().succ_opt() {
                t.format("tomorrow %H:%M").to_string()
            } else {
                t.format("%a %-d %b %H:%M").to_string()
            }
        };
        let left = |t: NaiveDateTime| {
            let secs = t.signed_duration_since(now).num_seconds().max(0);
            if secs >= 3600 {
                format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
            } else {
                format!("{}:{:02}", secs / 60, secs % 60)
            }
        };
        match self.phase() {
            Phase::Hand { .. } => {
                return Some("Schedule: recording started by hand".to_owned());
            }
            Phase::Recording { auto_stop, .. } if !runs || !auto_stop => {
                return Some("Scheduled recording: stop by hand".to_owned());
            }
            _ => {}
        }
        let s = s?;
        if !s.enabled {
            return None;
        }
        if let Some(p) = s.problem() {
            return Some(format!("Schedule off: {p}"));
        }
        let next = self.next(now);
        Some(match self.phase() {
            Phase::Idle => match next {
                Some((t, _)) => format!("Schedule: arms {}", when(t)),
                None => "Schedule: finished".to_owned(),
            },
            Phase::Armed { missed: true, day } => match s.window(day).start {
                Some(t) => format!("Armed: missed the start at {}, press Record", when(t)),
                None => "Armed: press Record".to_owned(),
            },
            Phase::Armed { day, .. } => {
                let w = s.window(day);
                match (s.start, w.start) {
                    (StartMode::Time, Some(t)) => format!("Armed: starts in {}", left(t)),
                    (_, Some(t)) => {
                        format!("Armed: waiting for signal, latest {}", when(t))
                    }
                    _ => "Armed: waiting for signal".to_owned(),
                }
            }
            Phase::Recording { day, .. } => match s.stop_after_silence_min {
                None => "Scheduled recording: stop by hand".to_owned(),
                Some(m) => {
                    let w = s.window(day);
                    match w.stop_not_before.filter(|&t| now < t) {
                        Some(t) => format!("Stops after {m} min of silence from {}", when(t)),
                        None => match self.silent_since {
                            Some(since) => {
                                let since = since.max(self.stop_open.unwrap_or(since));
                                let gone = mono.saturating_sub(since).as_secs();
                                let total = u64::from(m) * 60;
                                let rest = total.saturating_sub(gone);
                                format!("Stops in {}:{:02} (silence)", rest / 60, rest % 60)
                            }
                            None => format!("Stops after {m} min of silence"),
                        },
                    }
                }
            },
            Phase::Finished { skipped, .. } => {
                let what = if skipped { "skipped" } else { "done" };
                match next {
                    Some((t, _)) => format!("Schedule {what}: arms {}", when(t)),
                    None => format!("Schedule {what}"),
                }
            }
            Phase::Hand { .. } => return None,
        })
    }
}

/// Whether two ticks are far enough apart that the computer was asleep or
/// the app stalled.
fn gap(a: NaiveDateTime, b: NaiveDateTime) -> bool {
    b.signed_duration_since(a)
        .to_std()
        .is_ok_and(|d| d > LATE_GRACE)
}

// ------------------------------------------------------------ serde

mod hm {
    use chrono::NaiveTime;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &NaiveTime, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&t.format("%H:%M").to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<NaiveTime, D::Error> {
        let s = String::deserialize(d)?;
        parse(&s).ok_or_else(|| serde::de::Error::custom(format!("not a time HH:MM: {s:?}")))
    }

    pub fn parse(s: &str) -> Option<NaiveTime> {
        NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
    }
}

mod opt_hm {
    use chrono::NaiveTime;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &Option<NaiveTime>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => super::hm::serialize(t, s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<NaiveTime>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|s| {
                super::hm::parse(&s)
                    .ok_or_else(|| serde::de::Error::custom(format!("not a time HH:MM: {s:?}")))
            })
            .transpose()
    }
}

mod opt_date {
    use chrono::NaiveDate;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Option<NaiveDate>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_str(&d.format("%Y-%m-%d").to_string()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<NaiveDate>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|s| {
                NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
                    .map_err(|_| serde::de::Error::custom(format!("not a date yyyy-mm-dd: {s:?}")))
            })
            .transpose()
    }
}

/// The scheduler's level inputs from one reading of per-channel peaks
/// (index 0 = device input 1): the armed, available record tracks at or
/// above the schedule's start level, and whether all of them were below
/// the auto-marker threshold (silence, FR-46). Not silent without any such
/// track.
pub fn schedule_levels(show: &crate::ShowConfig, peaks: &[f32]) -> (Vec<u32>, bool) {
    let start = show.schedule.as_ref().map_or(
        10f32.powf(DEFAULT_START_LEVEL_DB as f32 / 20.0),
        Schedule::start_level_linear,
    );
    let quiet = show.auto_marker_settings().threshold_linear() as f32;
    let channels = u32::try_from(peaks.len()).unwrap_or(u32::MAX);
    let mut loud = Vec::new();
    let mut silent = true;
    let mut any = false;
    for t in show.recordable_tracks(channels) {
        let Some(&p) = (t.channel as usize)
            .checked_sub(1)
            .and_then(|i| peaks.get(i))
        else {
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

/// Parses `"HH:MM"` (for editors).
pub fn parse_hm(s: &str) -> Option<NaiveTime> {
    hm::parse(s)
}

#[cfg(test)]
mod tests;
