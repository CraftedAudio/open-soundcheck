// SPDX-License-Identifier: GPL-3.0-or-later

//! The Big clock (FR-47, SPEC "Big clock"): its lines from the same state
//! as the transport, for the app's window and the phone's Clock page. It
//! only reads; nothing here changes anything.

use chrono::{NaiveTime, Timelike};
use osmt_remote::{ClockStatus, TransportMode};

use super::{BackupState, Controller, DiskStatus, Mode};
use crate::settings::BigClockSettings;
use crate::timeline::{format_position, format_secs};

impl Controller {
    /// The Big clock's lines now, with this computer's time of day.
    pub fn clock_status(&self) -> ClockStatus {
        self.clock_status_at(chrono::Local::now().time())
    }

    /// The Big clock's lines with `time_of_day` as the time (tests).
    pub fn clock_status_at(&self, time_of_day: NaiveTime) -> ClockStatus {
        let mode = match self.mode() {
            Mode::Idle => TransportMode::Stopped,
            Mode::Playing => TransportMode::Playing,
            Mode::Recording => TransportMode::Recording,
        };
        let mut c = ClockStatus {
            mode,
            // As in the transport: while recording the position counts
            // from the take's start, which includes the pre-roll.
            main: format_position(self.position(), self.timeline_rate()),
            time_of_day: time_text(time_of_day, self.settings.clock_12h),
            warning: self.clock_warning(),
            preflight: self.preflight_clock_line(),
            schedule: self.schedule_line(),
            ..ClockStatus::default()
        };
        if self.setlist().is_some() {
            let s = self.setlist_status();
            c.setlist = true;
            c.song = s.current.clone().unwrap_or_default();
            if s.current.is_some() {
                let elapsed = s.song_time.unwrap_or(0.0);
                c.song_time = match s.song_target {
                    Some(t) => format!(
                        "{} / {}",
                        format_secs(elapsed, false),
                        format_secs(t, false)
                    ),
                    None => format_secs(elapsed, false),
                };
                c.song_over = s.song_target.is_some_and(|t| elapsed > t);
            }
            c.set = s.pacing;
            c.behind = s.ahead.is_some_and(|a| a < 0.0);
            c.next = match s.next {
                Some(n) if s.waiting_for_go => format!("{n} (waits for Go)"),
                Some(n) => n,
                None => String::new(),
            };
        }
        c
    }

    /// The Big clock's warning: the most serious one that applies (FR-47).
    fn clock_warning(&self) -> Option<String> {
        pick_warning(&ClockAlerts {
            disk: self.disk,
            backup_disk: self.backup_disk(),
            dropouts: self.dropout_frames,
            backup_stopped: self.backup_state() == BackupState::Stopped,
            pre_roll_waiting: self.pre_roll_waiting(),
            play_underruns: self.play_counters().map_or(0, |(under, _)| under),
        })
    }

    /// The Big clock window's settings (FR-47).
    pub fn big_clock(&self) -> BigClockSettings {
        self.settings.big_clock
    }

    /// Changes the Big clock window's settings; kept in the settings.
    pub fn set_big_clock(&mut self, b: BigClockSettings) {
        if b != self.settings.big_clock {
            self.edit_settings(|s| s.big_clock = b);
        }
    }

    /// Whether times of day are shown as 12-hour.
    pub fn clock_12h(&self) -> bool {
        self.settings.clock_12h
    }

    /// Shows times of day as 12-hour (`true`) or 24-hour.
    pub fn set_clock_12h(&mut self, on: bool) {
        if on != self.settings.clock_12h {
            self.edit_settings(|s| s.clock_12h = on);
        }
    }
}

/// What the warnings line looks at.
#[derive(Debug, Clone, Copy, Default)]
struct ClockAlerts {
    disk: Option<DiskStatus>,
    backup_disk: Option<DiskStatus>,
    dropouts: u64,
    backup_stopped: bool,
    pre_roll_waiting: bool,
    play_underruns: u64,
}

/// The most serious warning, in the SPEC's order: disk time under 30
/// minutes (main, then backup), dropouts, backup stopped, pre-roll waiting
/// for a signal, play-track underruns.
fn pick_warning(a: &ClockAlerts) -> Option<String> {
    let left = |d: DiskStatus| format_secs(d.seconds_left, false);
    if let Some(d) = a.disk.filter(|d| d.low) {
        Some(format!("Disk: {} left", left(d)))
    } else if let Some(d) = a.backup_disk.filter(|d| d.low) {
        Some(format!("Backup disk: {} left", left(d)))
    } else if a.dropouts > 0 {
        Some(format!("Dropouts: {}", a.dropouts))
    } else if a.backup_stopped {
        Some("Backup stopped".into())
    } else if a.pre_roll_waiting {
        Some("Pre-roll: waiting for a signal".into())
    } else if a.play_underruns > 0 {
        Some(format!("Play-track underruns: {}", a.play_underruns))
    } else {
        None
    }
}

/// `21:05:09`, or `9:05:09 PM` as 12-hour.
pub fn time_text(t: NaiveTime, twelve: bool) -> String {
    let (h, m, s) = (t.hour(), t.minute(), t.second());
    if twelve {
        let (pm, h12) = t.hour12();
        format!("{h12}:{m:02}:{s:02} {}", if pm { "PM" } else { "AM" })
    } else {
        format!("{h:02}:{m:02}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_of_day() {
        let t = |h, m, s| NaiveTime::from_hms_opt(h, m, s).unwrap();
        assert_eq!(time_text(t(21, 5, 9), false), "21:05:09");
        assert_eq!(time_text(t(21, 5, 9), true), "9:05:09 PM");
        assert_eq!(time_text(t(0, 0, 0), false), "00:00:00");
        assert_eq!(time_text(t(0, 0, 0), true), "12:00:00 AM");
        assert_eq!(time_text(t(12, 30, 0), true), "12:30:00 PM");
        assert_eq!(time_text(t(9, 1, 2), false), "09:01:02");
    }

    #[test]
    fn warnings_most_serious_first() {
        let disk = |s: f64| {
            Some(DiskStatus {
                free_bytes: 1,
                seconds_left: s,
                low: s < 1800.0,
            })
        };
        let mut a = ClockAlerts {
            disk: disk(7200.0),
            backup_disk: disk(7200.0),
            ..ClockAlerts::default()
        };
        assert_eq!(pick_warning(&a), None);
        a.play_underruns = 64;
        assert_eq!(pick_warning(&a).unwrap(), "Play-track underruns: 64");
        a.pre_roll_waiting = true;
        assert_eq!(pick_warning(&a).unwrap(), "Pre-roll: waiting for a signal");
        a.backup_stopped = true;
        assert_eq!(pick_warning(&a).unwrap(), "Backup stopped");
        a.dropouts = 128;
        assert_eq!(pick_warning(&a).unwrap(), "Dropouts: 128");
        a.backup_disk = disk(1500.0);
        assert_eq!(pick_warning(&a).unwrap(), "Backup disk: 25:00 left");
        a.disk = disk(1799.0);
        assert_eq!(pick_warning(&a).unwrap(), "Disk: 29:59 left");
        // No disk known: no disk warning.
        let none = ClockAlerts::default();
        assert_eq!(pick_warning(&none), None);
    }
}
