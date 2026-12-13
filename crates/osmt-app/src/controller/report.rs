// SPDX-License-Identifier: GPL-3.0-or-later

//! The show report in the controller (FR-44, NFR-13).
//!
//! - After each recording stops, a report is made on the engine's
//!   [`Reporter`] thread, with what only this run knows: dropouts, the
//!   backup's result and printed frames written as silence. The disk
//!   writer has already stored every file's level statistics, so nothing
//!   needs measuring.
//! - **Make report** (Takes panel) makes one for any recording folder;
//!   files without statistics (recordings before v0.7) are measured from
//!   their WAVs on that thread, with progress.
//! - Never while recording: Make report is refused, and Record cancels a
//!   running report (nothing is written).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use osmt_core::ReportRun;
use osmt_engine::{latest_report, BackupState, EngineError, ReportEvent, Reporter};

use super::{msg, AppResult, Controller};

/// The controller's report state.
#[derive(Debug, Default)]
pub(super) struct ReportState {
    job: Option<Reporter>,
    progress: f64,
    /// The recorder's printed-silence count when this recording started.
    print_base: u64,
}

impl Controller {
    /// Notes the counters a report compares against (at Record).
    pub(super) fn report_on_record(&mut self) {
        if let Some(j) = self.report.job.take() {
            // Dropping cancels and waits; nothing is written.
            drop(j);
            self.warn("Report cancelled: recording started.");
        }
        self.report.print_base = self
            .recorder
            .as_ref()
            .map_or(0, osmt_engine::Recorder::print_missing_frames);
    }

    /// Makes the report of the recording that just stopped (FR-44).
    pub(super) fn report_after_stop(&mut self) {
        let backup = self.settings.backup.active_folder().is_some().then(|| {
            self.backup_refused
                || self
                    .recorder
                    .as_ref()
                    .is_some_and(|r| r.backup_state() == BackupState::Stopped)
        });
        let mut run = self.stop_run(backup);
        run.schedule = self.schedule_report_events();
        self.start_report(Some(run));
    }

    fn stop_run(&self, backup_stopped: Option<bool>) -> ReportRun {
        let printed = self
            .recorder
            .as_ref()
            .map_or(0, osmt_engine::Recorder::print_missing_frames);
        ReportRun {
            dropout_frames: self.dropout_frames,
            backup_stopped,
            print_silence_frames: printed.saturating_sub(self.report.print_base),
            schedule: Vec::new(),
        }
    }

    /// Whether Make report can run now: a recording with takes is open,
    /// nothing is recording and no report is being made.
    pub fn can_make_report(&self) -> bool {
        self.rec.is_none()
            && self.report.job.is_none()
            && self.folder.is_some()
            && self.session.as_ref().is_some_and(|s| !s.takes.is_empty())
    }

    /// Makes a report for the open recording folder (FR-44): Make report.
    pub fn make_report(&mut self) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording to make a report.");
        }
        if self.report.job.is_some() {
            return msg("A report is already being made.");
        }
        if !self.can_make_report() {
            return msg("Open a recording folder with takes first.");
        }
        self.start_report(None);
        Ok(())
    }

    fn start_report(&mut self, run: Option<ReportRun>) {
        let (Some(folder), Some(session)) = (self.folder.clone(), self.session.clone()) else {
            return;
        };
        if session.takes.is_empty() {
            return;
        }
        match Reporter::spawn(folder, &session, run) {
            Ok(j) => {
                self.report.job = Some(j);
                self.report.progress = 0.0;
            }
            Err(e) => self.error(format!("Report: {e}")),
        }
    }

    /// Progress of the report being made (0 to 1).
    pub fn report_progress(&self) -> Option<f64> {
        self.report.job.as_ref().map(|_| self.report.progress)
    }

    /// Stops making a report; nothing is written.
    pub fn cancel_report(&mut self) {
        if let Some(j) = &self.report.job {
            j.cancel();
        }
    }

    /// The newest show report of the open recording folder.
    pub fn latest_report(&self) -> Option<PathBuf> {
        self.folder.as_ref().and_then(latest_report)
    }

    /// Ends a running report (app exit).
    pub(super) fn drop_report(&mut self) {
        self.report.job = None;
    }

    pub(super) fn drain_report(&mut self) {
        let Some(j) = &self.report.job else {
            return;
        };
        let mut done = None;
        while let Ok(e) = j.events().try_recv() {
            match e {
                ReportEvent::Progress(p) => self.report.progress = p,
                ReportEvent::Done(r) => done = Some(r),
            }
        }
        let Some(r) = done else {
            return;
        };
        self.report.job = None;
        match r {
            Ok(p) => {
                self.info(format!("Show report: {}.", p.display()));
                self.refresh_share(true);
            }
            Err(EngineError::ReportCancelled) => self.info("Report cancelled."),
            Err(e) => self.error(format!("Report: {e}")),
        }
    }

    /// Waits for the report being made (tests).
    pub fn wait_report(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.report.job.is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            self.drain_report();
        }
        self.report.job.is_none()
    }
}
