// SPDX-License-Identifier: GPL-3.0-or-later

//! Scheduler cases with a simulated clock (FR-46, NFR-14).

use super::*;

fn t(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

fn date(y: i32, mo: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, mo, d).unwrap()
}

fn at(d: NaiveDate, h: u32, m: u32, s: u32) -> NaiveDateTime {
    d.and_hms_opt(h, m, s).unwrap()
}

const DAY: fn() -> NaiveDate = || date(2026, 12, 12);

/// A simulated clock: wall time and monotonic time move together unless a
/// test moves the wall clock alone (DST, a clock change).
struct Sim {
    sched: Scheduler,
    now: NaiveDateTime,
    mono: Duration,
    recording: bool,
    loud: Vec<u32>,
    silent: bool,
    log: Vec<ScheduleAction>,
}

impl Sim {
    fn new(s: Schedule, now: NaiveDateTime) -> Self {
        Sim {
            sched: Scheduler::new(Some(s)),
            now,
            mono: Duration::from_secs(1000),
            recording: false,
            loud: Vec::new(),
            silent: false,
            log: Vec::new(),
        }
    }

    /// One tick; applies Start and Stop to `recording` like the app.
    fn tick(&mut self) -> Vec<ScheduleAction> {
        let loud = self.loud.clone();
        let a = self.sched.tick(&ScheduleInput {
            now: self.now,
            mono: self.mono,
            recording: self.recording,
            loud: &loud,
            silent: self.silent,
        });
        for x in &a {
            match x {
                ScheduleAction::Start(_) => self.recording = true,
                ScheduleAction::Stop(_) => self.recording = false,
                _ => {}
            }
        }
        self.log.extend(a.iter().copied());
        a
    }

    /// Runs for `secs` seconds in ticks of 100 ms; returns every action.
    fn run(&mut self, secs: u64) -> Vec<ScheduleAction> {
        let mut all = Vec::new();
        for _ in 0..secs * 10 {
            self.now += chrono::Duration::milliseconds(100);
            self.mono += Duration::from_millis(100);
            all.extend(self.tick());
        }
        all
    }

    /// Runs until `when` (wall time) in ticks of 1 s.
    fn run_to(&mut self, when: NaiveDateTime) -> Vec<ScheduleAction> {
        let mut all = Vec::new();
        while self.now < when {
            self.now += chrono::Duration::seconds(1);
            self.mono += Duration::from_secs(1);
            all.extend(self.tick());
        }
        all
    }

    fn state(&self) -> ScheduleState {
        self.sched.state()
    }
}

fn on_time() -> Schedule {
    Schedule {
        arm_at: t(19, 30),
        start: StartMode::Time,
        start_at: Some(t(20, 0)),
        ..Schedule::default()
    }
}

fn on_signal() -> Schedule {
    Schedule {
        arm_at: t(19, 30),
        start: StartMode::Signal,
        start_at: Some(t(21, 0)),
        stop_after_silence_min: Some(10),
        stop_not_before: Some(t(22, 30)),
        ..Schedule::default()
    }
}

fn arms(a: &[ScheduleAction]) -> Vec<(NaiveDate, bool)> {
    a.iter()
        .filter_map(|x| match x {
            ScheduleAction::Arm { day, missed } => Some((*day, *missed)),
            _ => None,
        })
        .collect()
}

fn starts(a: &[ScheduleAction]) -> Vec<StartBy> {
    a.iter()
        .filter_map(|x| match x {
            ScheduleAction::Start(b) => Some(*b),
            _ => None,
        })
        .collect()
}

fn stops(a: &[ScheduleAction]) -> usize {
    a.iter()
        .filter(|x| matches!(x, ScheduleAction::Stop(_)))
        .count()
}

#[test]
fn json_matches_the_spec_example_and_round_trips() {
    let json = r#"{ "enabled": true, "date": null, "arm_at": "19:30", "start": "signal", "start_at": "20:00", "stop_after_silence_min": 10, "stop_not_before": "22:30" }"#;
    let s: Schedule = serde_json::from_str(json).unwrap();
    assert_eq!(s.arm_at, t(19, 30));
    assert_eq!(s.start, StartMode::Signal);
    assert_eq!(s.start_at, Some(t(20, 0)));
    assert_eq!(s.stop_after_silence_min, Some(10));
    assert_eq!(s.stop_not_before, Some(t(22, 30)));
    assert_eq!(s.start_level_db(), DEFAULT_START_LEVEL_DB);
    let out = serde_json::to_value(&s).unwrap();
    assert_eq!(
        out,
        serde_json::from_str::<serde_json::Value>(json).unwrap()
    );
    // The start level is written only when not the default.
    let mut s2 = s.clone();
    s2.set_start_level_db(-30.0);
    let v = serde_json::to_value(&s2).unwrap();
    assert_eq!(v["start_level_db"], -30.0);
    let back: Schedule = serde_json::from_value(v).unwrap();
    assert_eq!(back, s2);
    s2.set_start_level_db(-40.0);
    assert_eq!(s2.start_level_db, None);
    // A one-day schedule.
    let d: Schedule =
        serde_json::from_str(&json.replace("\"date\": null", "\"date\": \"2026-12-31\"")).unwrap();
    assert_eq!(d.date, Some(date(2026, 12, 31)));
    assert!(serde_json::from_str::<Schedule>(&json.replace("19:30", "7.30pm")).is_err());
}

#[test]
fn repair_clamps_and_problem_stops_it() {
    let mut s = Schedule {
        stop_after_silence_min: Some(500),
        start_level_db: Some(f64::NAN),
        ..on_signal()
    };
    s.repair();
    assert_eq!(s.stop_after_silence_min, Some(60));
    assert_eq!(s.start_level_db, None);
    s.set_start_level_db(-100.0);
    assert_eq!(s.start_level_db(), -60.0);
    let bad = Schedule {
        start_at: None,
        ..on_time()
    };
    assert!(bad.problem().is_some());
    assert!(!bad.runs());
    let mut sim = Sim::new(bad, at(DAY(), 19, 0, 0));
    assert!(sim.run_to(at(DAY(), 21, 0, 0)).is_empty());
    assert_eq!(sim.state(), ScheduleState::Off);
    assert!(sim
        .sched
        .line(sim.now, sim.mono)
        .unwrap()
        .starts_with("Schedule off"));
}

#[test]
fn arms_then_starts_on_time() {
    let mut sim = Sim::new(on_time(), at(DAY(), 19, 0, 0));
    sim.tick();
    assert_eq!(sim.state(), ScheduleState::Waiting);
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Schedule: arms 19:30"
    );
    let a = sim.run_to(at(DAY(), 19, 30, 0));
    assert_eq!(arms(&a), [(DAY(), false)]);
    assert_eq!(sim.state(), ScheduleState::Armed);
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Armed: starts in 30:00"
    );
    let a = sim.run_to(at(DAY(), 19, 59, 59));
    assert!(a.is_empty());
    let a = sim.run(2);
    assert_eq!(starts(&a), [StartBy::Time]);
    assert!(sim.sched.owns_recording());
    assert_eq!(sim.state(), ScheduleState::Recording);
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Scheduled recording: stop by hand"
    );
    // No silence stop set: it never stops by itself.
    sim.silent = true;
    assert_eq!(stops(&sim.run_to(at(DAY(), 23, 59, 0))), 0);
    // Stop by hand ends the day; the next day arms again.
    sim.recording = false;
    sim.tick();
    assert_eq!(sim.state(), ScheduleState::Done);
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Schedule done: arms tomorrow 19:30"
    );
    let next = date(2026, 12, 13);
    let a = sim.run_to(at(next, 20, 0, 1));
    assert_eq!(arms(&a), [(next, false)]);
    assert_eq!(starts(&a), [StartBy::Time]);
}

#[test]
fn starts_on_a_held_signal_only() {
    let mut sim = Sim::new(on_signal(), at(DAY(), 19, 29, 0));
    sim.run_to(at(DAY(), 19, 31, 0));
    assert!(sim.sched.is_armed());
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Armed: waiting for signal, latest 21:00"
    );
    // A short burst (0.3 s) is not enough.
    sim.loud = vec![3];
    assert!(starts(&sim.run(0)).is_empty());
    let mut a = Vec::new();
    for _ in 0..3 {
        sim.now += chrono::Duration::milliseconds(100);
        sim.mono += Duration::from_millis(100);
        a.extend(sim.tick());
    }
    sim.loud.clear();
    a.extend(sim.run(1));
    assert!(starts(&a).is_empty());
    // Signal on track 5, then 3 joins: 5 started it after 0.5 s.
    sim.loud = vec![5];
    sim.run(0);
    let mut a = Vec::new();
    for i in 0..6 {
        if i == 2 {
            sim.loud = vec![3, 5];
        }
        sim.now += chrono::Duration::milliseconds(100);
        sim.mono += Duration::from_millis(100);
        a.extend(sim.tick());
    }
    assert_eq!(starts(&a), [StartBy::Signal(5)]);
    assert!(sim.sched.owns_recording());
}

#[test]
fn latest_start_without_a_signal() {
    let mut sim = Sim::new(on_signal(), at(DAY(), 19, 0, 0));
    let a = sim.run_to(at(DAY(), 21, 0, 0));
    assert_eq!(arms(&a).len(), 1);
    assert_eq!(starts(&a), [StartBy::LatestStart]);
}

#[test]
fn signal_without_latest_start_waits_until_the_stop_time() {
    let s = Schedule {
        start_at: None,
        ..on_signal()
    };
    let mut sim = Sim::new(s, at(DAY(), 19, 0, 0));
    let a = sim.run_to(at(DAY(), 22, 29, 0));
    assert_eq!(arms(&a).len(), 1);
    assert!(starts(&a).is_empty());
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Armed: waiting for signal"
    );
    // At the stop time the window ends: disarmed, done for today.
    let a = sim.run_to(at(DAY(), 22, 31, 0));
    assert!(a.contains(&ScheduleAction::Disarm(DisarmReason::WindowEnded)));
    assert_eq!(sim.state(), ScheduleState::Done);
}

#[test]
fn silence_stops_only_after_the_stop_time_and_full_period() {
    let mut sim = Sim::new(on_signal(), at(DAY(), 19, 0, 0));
    sim.run_to(at(DAY(), 21, 0, 0));
    assert!(sim.sched.owns_recording());
    // Silent from 22:00: what came before the stop time does not count.
    sim.run_to(at(DAY(), 22, 0, 0));
    sim.silent = true;
    let a = sim.run_to(at(DAY(), 22, 30, 0));
    assert_eq!(stops(&a), 0);
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Stops in 10:00 (silence)"
    );
    // Sound at 22:35 resets it.
    let a = sim.run_to(at(DAY(), 22, 35, 0));
    assert_eq!(stops(&a), 0);
    sim.silent = false;
    sim.run(1);
    sim.silent = true;
    let a = sim.run_to(at(DAY(), 22, 44, 59));
    assert_eq!(stops(&a), 0);
    let a = sim.run_to(at(DAY(), 22, 45, 2));
    assert_eq!(stops(&a), 1);
    assert!(!sim.recording);
    assert_eq!(sim.state(), ScheduleState::Done);
    // Once a day: nothing more today.
    sim.silent = false;
    assert!(sim.run_to(at(DAY(), 23, 59, 0)).is_empty());
}

#[test]
fn a_wall_clock_jump_does_not_shorten_the_silence() {
    let mut sim = Sim::new(on_signal(), at(DAY(), 19, 0, 0));
    sim.run_to(at(DAY(), 22, 31, 0));
    sim.silent = true;
    sim.run(60);
    // The wall clock jumps an hour ahead (a clock change): monotonic time
    // decides the period.
    sim.now += chrono::Duration::hours(1);
    let a = sim.run(60 * 8);
    assert_eq!(stops(&a), 0);
    let a = sim.run(60 * 2 + 1);
    assert_eq!(stops(&a), 1);
}

#[test]
fn a_hand_start_takes_over_and_is_never_stopped() {
    let mut sim = Sim::new(on_signal(), at(DAY(), 19, 0, 0));
    sim.run_to(at(DAY(), 19, 45, 0));
    assert!(sim.sched.is_armed());
    sim.recording = true; // Record pressed by hand
    let a = sim.run(1);
    assert!(a.contains(&ScheduleAction::TakenOver));
    assert!(!sim.sched.owns_recording());
    assert_eq!(sim.state(), ScheduleState::Recording);
    sim.silent = true;
    let a = sim.run_to(at(DAY(), 23, 59, 0));
    assert!(starts(&a).is_empty());
    assert_eq!(stops(&a), 0);
    assert!(sim.recording);
    sim.recording = false;
    sim.run(1);
    assert_eq!(sim.state(), ScheduleState::Done);
}

#[test]
fn a_hand_recording_running_at_arm_time_is_left_alone() {
    let mut sim = Sim::new(on_time(), at(DAY(), 19, 0, 0));
    sim.recording = true;
    let a = sim.run_to(at(DAY(), 20, 30, 0));
    assert_eq!(a, [ScheduleAction::TakenOver]);
    assert!(!sim.sched.owns_recording());
}

#[test]
fn a_hand_stop_of_a_scheduled_recording_ends_the_day() {
    let mut sim = Sim::new(on_signal(), at(DAY(), 19, 0, 0));
    sim.run_to(at(DAY(), 21, 0, 1));
    assert!(sim.recording);
    sim.recording = false;
    sim.run(1);
    assert_eq!(sim.state(), ScheduleState::Done);
    sim.loud = vec![1];
    assert!(sim.run_to(at(DAY(), 23, 0, 0)).is_empty());
}

#[test]
fn skip_today_disarms_and_never_stops_a_recording() {
    // Waiting: skips today's arm.
    let mut sim = Sim::new(on_time(), at(DAY(), 18, 0, 0));
    sim.tick();
    assert!(sim.sched.can_skip(sim.now));
    assert_eq!(sim.sched.skip(sim.now), Some(vec![]));
    assert_eq!(sim.state(), ScheduleState::Skipped);
    assert!(sim.run_to(at(DAY(), 23, 0, 0)).is_empty());
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Schedule skipped: arms tomorrow 19:30"
    );
    assert!(!sim.sched.can_skip(sim.now), "nothing left today");

    // Armed: disarms.
    let mut sim = Sim::new(on_time(), at(DAY(), 19, 40, 0));
    sim.tick();
    assert!(sim.sched.is_armed());
    assert_eq!(
        sim.sched.skip(sim.now),
        Some(vec![ScheduleAction::Disarm(DisarmReason::Skipped)])
    );
    assert!(sim.run_to(at(DAY(), 21, 0, 0)).is_empty());
    assert_eq!(sim.state(), ScheduleState::Skipped);

    // Recording: keeps recording, no silence stop.
    let mut sim = Sim::new(on_signal(), at(DAY(), 19, 0, 0));
    sim.run_to(at(DAY(), 21, 0, 1));
    assert!(sim.recording);
    assert_eq!(sim.sched.skip(sim.now), Some(vec![]));
    sim.silent = true;
    assert_eq!(stops(&sim.run_to(at(DAY(), 23, 59, 0))), 0);
    assert!(sim.recording);
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Scheduled recording: stop by hand"
    );
    sim.recording = false;
    sim.run(1);
    assert_eq!(sim.state(), ScheduleState::Skipped);
}

#[test]
fn opened_inside_the_window_arms_at_once() {
    let mut sim = Sim::new(on_signal(), at(DAY(), 20, 15, 0));
    let a = sim.tick();
    assert_eq!(arms(&a), [(DAY(), false)]);
    sim.loud = vec![2];
    let a = sim.run(1);
    assert_eq!(starts(&a), [StartBy::Signal(2)]);
}

#[test]
fn opened_after_the_start_only_arms() {
    // Start at 20:00, opened at 20:40, before the window's end.
    let s = Schedule {
        stop_after_silence_min: Some(10),
        stop_not_before: Some(t(22, 30)),
        ..on_time()
    };
    let mut sim = Sim::new(s, at(DAY(), 20, 40, 0));
    let a = sim.tick();
    assert_eq!(arms(&a), [(DAY(), true)]);
    assert!(sim.sched.missed());
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Armed: missed the start at 20:00, press Record"
    );
    sim.loud = vec![1];
    assert!(starts(&sim.run(60)).is_empty());
    // A person starts it: theirs, never stopped by the schedule.
    sim.recording = true;
    assert!(sim.run(1).contains(&ScheduleAction::TakenOver));
    sim.silent = true;
    assert_eq!(stops(&sim.run_to(at(DAY(), 23, 30, 0))), 0);
}

#[test]
fn opened_after_the_window_waits_for_the_next_day() {
    let mut sim = Sim::new(on_signal(), at(DAY(), 23, 0, 0));
    assert!(sim.tick().is_empty());
    assert_eq!(sim.state(), ScheduleState::Waiting);
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Schedule: arms tomorrow 19:30"
    );
    // Opened in the morning: waits for the evening.
    let mut sim = Sim::new(on_signal(), at(DAY(), 9, 0, 0));
    assert!(sim.tick().is_empty());
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Schedule: arms 19:30"
    );
}

#[test]
fn asleep_through_the_start_is_a_missed_start() {
    // Without a stop time the window ends at the start: missed, then over.
    let mut sim = Sim::new(on_time(), at(DAY(), 19, 0, 0));
    sim.run_to(at(DAY(), 19, 45, 0));
    sim.now = at(DAY(), 20, 0, 30);
    sim.mono += Duration::from_secs(15 * 60 + 30);
    assert_eq!(
        sim.tick(),
        [
            ScheduleAction::Missed,
            ScheduleAction::Disarm(DisarmReason::WindowEnded)
        ]
    );
    assert!(!sim.recording);
    // With a stop time it stays armed for a person.
    let s = Schedule {
        stop_after_silence_min: Some(10),
        stop_not_before: Some(t(22, 30)),
        ..on_time()
    };
    let mut sim = Sim::new(s, at(DAY(), 19, 0, 0));
    sim.run_to(at(DAY(), 19, 45, 0));
    assert!(sim.sched.is_armed());
    // The computer sleeps from 19:45 to 20:00:30, past the start.
    sim.now = at(DAY(), 20, 0, 30);
    sim.mono += Duration::from_secs(15 * 60 + 30);
    let a = sim.tick();
    assert_eq!(a, [ScheduleAction::Missed]);
    assert!(sim.sched.missed());
    assert!(!sim.recording);
    // A person can still record (NFR-14).
    sim.recording = true;
    assert!(sim.run(1).contains(&ScheduleAction::TakenOver));
}

#[test]
fn an_edit_while_armed_applies_at_once() {
    let mut sim = Sim::new(on_time(), at(DAY(), 19, 40, 0));
    sim.tick();
    assert!(sim.sched.is_armed());
    // Start moved later: still armed, starts at the new time.
    let mut s = on_time();
    s.start_at = Some(t(20, 30));
    sim.sched.set_schedule(Some(s.clone()));
    let a = sim.run_to(at(DAY(), 20, 30, 1));
    assert_eq!(starts(&a), [StartBy::Time]);
    // Arm time moved after now: disarms and waits.
    let mut sim = Sim::new(on_time(), at(DAY(), 19, 40, 0));
    sim.tick();
    s.arm_at = t(19, 50);
    s.start_at = Some(t(20, 0));
    sim.sched.set_schedule(Some(s.clone()));
    let a = sim.tick();
    assert_eq!(a, [ScheduleAction::Disarm(DisarmReason::Changed)]);
    let a = sim.run_to(at(DAY(), 19, 50, 0));
    assert_eq!(arms(&a), [(DAY(), false)]);
    // Switched off while armed: disarms.
    s.enabled = false;
    sim.sched.set_schedule(Some(s.clone()));
    assert_eq!(sim.tick(), [ScheduleAction::Disarm(DisarmReason::Changed)]);
    assert_eq!(sim.state(), ScheduleState::Off);
    // Start moved into the past while armed: missed, not started.
    let mut sim = Sim::new(on_time(), at(DAY(), 19, 40, 0));
    sim.tick();
    let mut s = on_time();
    s.start_at = Some(t(19, 35));
    sim.sched.set_schedule(Some(s));
    // Without a stop time its window ends at the start, too.
    assert_eq!(
        sim.tick(),
        [
            ScheduleAction::Missed,
            ScheduleAction::Disarm(DisarmReason::WindowEnded)
        ]
    );
    // Switched off while it records: the recording goes on, never stopped.
    let mut sim = Sim::new(on_signal(), at(DAY(), 19, 0, 0));
    sim.run_to(at(DAY(), 21, 0, 1));
    sim.sched.set_schedule(None);
    sim.silent = true;
    assert_eq!(stops(&sim.run_to(at(DAY(), 23, 59, 0))), 0);
    assert!(sim.recording);
}

#[test]
fn across_midnight() {
    // Arm 23:00, start 00:30, stop after 5 min of silence from 02:00: all
    // the same schedule day.
    let s = Schedule {
        arm_at: t(23, 0),
        start: StartMode::Time,
        start_at: Some(t(0, 30)),
        stop_after_silence_min: Some(5),
        stop_not_before: Some(t(2, 0)),
        ..Schedule::default()
    };
    let w = s.window(DAY());
    assert_eq!(w.start, Some(at(date(2026, 12, 13), 0, 30, 0)));
    assert_eq!(w.end, at(date(2026, 12, 13), 2, 0, 0));
    let mut sim = Sim::new(s, at(DAY(), 22, 0, 0));
    let a = sim.run_to(at(date(2026, 12, 13), 0, 30, 1));
    assert_eq!(arms(&a), [(DAY(), false)]);
    assert_eq!(starts(&a), [StartBy::Time]);
    sim.silent = true;
    let a = sim.run_to(at(date(2026, 12, 13), 2, 5, 1));
    assert_eq!(stops(&a), 1);
    // The next arm is the same calendar day's 23:00.
    assert!(sim
        .sched
        .line(sim.now, sim.mono)
        .unwrap()
        .ends_with("arms 23:00"));
    // Opened at 01:00 inside the window: armed, start missed.
    let mut sim = Sim::new(
        sim.sched.schedule().unwrap().clone(),
        at(date(2026, 12, 13), 1, 0, 0),
    );
    assert_eq!(arms(&sim.tick()), [(DAY(), true)]);
}

#[test]
fn daylight_saving_changes() {
    // Spring forward: 02:00 jumps to 03:00. An arm time of 02:30 never
    // shows on the clock; it arms at 03:00.
    let s = Schedule {
        arm_at: t(2, 30),
        start: StartMode::Signal,
        start_at: None,
        stop_after_silence_min: None,
        stop_not_before: Some(t(6, 0)),
        ..Schedule::default()
    };
    let d = date(2027, 3, 28);
    let mut sim = Sim::new(s, at(d, 1, 59, 0));
    sim.run_to(at(d, 1, 59, 59));
    sim.now = at(d, 3, 0, 0);
    sim.mono += Duration::from_secs(1);
    assert_eq!(arms(&sim.tick()), [(d, false)]);

    // Fall back: 03:00 goes back to 02:00. A start at 02:15 happens once.
    let s = Schedule {
        arm_at: t(1, 0),
        start: StartMode::Time,
        start_at: Some(t(2, 15)),
        ..Schedule::default()
    };
    let d = date(2027, 10, 31);
    let mut sim = Sim::new(s, at(d, 0, 59, 0));
    let a = sim.run_to(at(d, 2, 59, 59));
    assert_eq!(starts(&a), [StartBy::Time]);
    sim.now = at(d, 2, 0, 0);
    sim.recording = false; // stopped by hand during the repeated hour
    let a = sim.run_to(at(d, 2, 59, 59));
    assert!(arms(&a).is_empty());
    assert!(starts(&a).is_empty());
    assert_eq!(sim.state(), ScheduleState::Done);
}

#[test]
fn one_date_only() {
    let s = Schedule {
        date: Some(date(2026, 12, 13)),
        ..on_time()
    };
    let mut sim = Sim::new(s, at(DAY(), 19, 0, 0));
    assert!(sim.run_to(at(DAY(), 21, 0, 0)).is_empty());
    assert_eq!(
        sim.sched.line(sim.now, sim.mono).unwrap(),
        "Schedule: arms tomorrow 19:30"
    );
    let a = sim.run_to(at(date(2026, 12, 13), 20, 0, 1));
    assert_eq!(starts(&a), [StartBy::Time]);
    sim.recording = false;
    sim.run(1);
    assert_eq!(sim.sched.line(sim.now, sim.mono).unwrap(), "Schedule done");
    assert!(sim.run_to(at(date(2026, 12, 15), 21, 0, 0)).is_empty());
}

#[test]
fn a_failed_start_leaves_it_armed_for_a_person() {
    let s = Schedule {
        stop_after_silence_min: Some(10),
        stop_not_before: Some(t(22, 30)),
        ..on_time()
    };
    let mut sim = Sim::new(s, at(DAY(), 19, 59, 0));
    let a = sim.run_to(at(DAY(), 20, 0, 1));
    assert_eq!(starts(&a).len(), 1);
    sim.recording = false;
    sim.sched.start_failed();
    assert!(sim.sched.missed());
    assert!(sim.run(5).is_empty());
}

#[test]
fn folder_names() {
    assert_eq!(
        schedule_folder_name(DAY(), "Berean: Winter?"),
        "2026-12-12 Berean- Winter-"
    );
    assert_eq!(schedule_folder_name(DAY(), "  "), "2026-12-12");
    let dir = std::env::temp_dir().join(format!("osmt-sched-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("2026-12-12 Show")).unwrap();
    assert_eq!(
        unique_folder(&dir, "2026-12-12 Show"),
        dir.join("2026-12-12 Show 2")
    );
    assert_eq!(unique_folder(&dir, "Other"), dir.join("Other"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn levels_from_peaks() {
    let mut show = crate::ShowConfig::new("S", 3).unwrap();
    for id in 1..=3 {
        show.set_armed(id, true, None).unwrap();
    }
    show.schedule = Some(on_signal());
    // -26 dBFS on 1, -46 on 2, nothing on 3; 3 is on channel 3 of only 2.
    let (loud, silent) = schedule_levels(&show, &[0.05, 0.005]);
    assert_eq!(loud, [1]);
    assert!(!silent, "-26 and -46 dBFS are above the -50 dBFS threshold");
    let (loud, silent) = schedule_levels(&show, &[0.001, 0.0]);
    assert!(loud.is_empty());
    assert!(silent);
    assert_eq!(schedule_levels(&show, &[]), (vec![], false));
}
