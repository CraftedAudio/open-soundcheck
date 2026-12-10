// SPDX-License-Identifier: GPL-3.0-or-later

//! Bounce mix in the controller (FR-42, NFR-13).
//!
//! - A bounce renders the stereo mix offline on the engine's
//!   [`Bouncer`] thread, from the recording folder's files and the play
//!   tracks' segments, with the current show's mix (like playback, FR-21).
//! - Never while recording: Bounce is refused while recording, and Record
//!   cancels a running bounce (the disk is needed for the show); only its
//!   unfinished `.part` files are removed, finished files stay.
//! - The choices (format, bit rate, normalize and target, include the
//!   click) are kept in the settings for the next bounce.

use std::time::{Duration, Instant};

use osmt_core::BounceRange;
use osmt_engine::{BounceEvent, BounceResult, Bouncer, EngineError};

use super::{msg, AppResult, Controller};
use crate::settings::BounceChoices;

/// The controller's bounce state.
#[derive(Debug, Default)]
pub(super) struct BounceState {
    job: Option<Bouncer>,
    /// Fraction done, file being made (1-based), files.
    progress: (f64, usize, usize),
    /// A finished bounce not yet shown.
    finished: Option<BounceResult>,
}

impl Controller {
    /// The bounce choices (FR-42).
    pub fn bounce_choices(&self) -> BounceChoices {
        self.settings.bounce
    }

    /// Changes the bounce choices; kept in the settings.
    pub fn set_bounce_choices(&mut self, c: BounceChoices) {
        if c != self.settings.bounce {
            self.edit_settings(|s| s.bounce = c);
        }
    }

    /// Files a bounce of `range` would make (0: nothing to bounce).
    pub fn bounce_count(&self, range: BounceRange) -> usize {
        self.export_session()
            .map_or(0, |s| s.bounce_items(range).len())
    }

    /// Whether a bounce can start now: a recording with takes is open,
    /// nothing is recording and no bounce is running.
    pub fn can_bounce(&self) -> bool {
        self.rec.is_none()
            && self.bounce.job.is_none()
            && self.folder.is_some()
            && self.session.as_ref().is_some_and(|s| !s.takes.is_empty())
    }

    /// Starts bouncing `range` with the current choices into a new
    /// `Exports/Mix <date time>` folder (FR-42). Refused while recording
    /// (NFR-13) or while another bounce runs.
    pub fn start_bounce(&mut self, range: BounceRange) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Stop recording to bounce.");
        }
        if self.bounce.job.is_some() {
            return msg("A bounce is already running.");
        }
        let (Some(folder), Some(session)) = (self.folder.clone(), self.export_session()) else {
            return msg("Open a recording folder first.");
        };
        let n = session.bounce_items(range).len();
        if n == 0 {
            return msg("Nothing to bounce in that range.");
        }
        let settings = self.settings.bounce.settings(range);
        let media_root = self.media_root();
        self.bounce.job = Some(Bouncer::spawn(folder, &session, settings, media_root)?);
        self.bounce.progress = (0.0, 1, n);
        self.bounce.finished = None;
        self.info(if n == 1 {
            format!("Bouncing the mix to {}…", settings.format.label())
        } else {
            format!("Bouncing {n} files to {}…", settings.format.label())
        });
        Ok(())
    }

    /// Progress of the running bounce: (fraction done, file being made,
    /// files).
    pub fn bounce_progress(&self) -> Option<(f64, usize, usize)> {
        self.bounce.job.as_ref().map(|_| self.bounce.progress)
    }

    /// Stops the running bounce; its unfinished file is removed.
    pub fn cancel_bounce(&mut self) {
        if let Some(b) = &self.bounce.job {
            b.cancel();
        }
    }

    /// The last finished bounce, once (for the results dialog).
    pub fn take_finished_bounce(&mut self) -> Option<BounceResult> {
        self.bounce.finished.take()
    }

    /// Cancels a running bounce because recording starts (NFR-13).
    pub(super) fn cancel_bounce_for_recording(&mut self) {
        if let Some(b) = self.bounce.job.take() {
            // Dropping cancels the job and waits for it: its unfinished
            // `.part` files are gone before the first take is created.
            drop(b);
            self.warn("Bounce cancelled: recording started.");
        }
    }

    /// Ends a running bounce (app exit).
    pub(super) fn drop_bounce(&mut self) {
        self.bounce.job = None;
    }

    pub(super) fn drain_bounce(&mut self) {
        let Some(b) = &self.bounce.job else {
            return;
        };
        let mut done = None;
        while let Ok(e) = b.events().try_recv() {
            match e {
                BounceEvent::Progress { done, file, files } => {
                    self.bounce.progress = (done, file, files);
                }
                BounceEvent::File(_) => {}
                BounceEvent::Done(r) => done = Some(r),
            }
        }
        let Some(r) = done else {
            return;
        };
        self.bounce.job = None;
        match r {
            Ok(res) => {
                self.info(format!(
                    "Bounced {} file(s) to {}.",
                    res.files.len(),
                    res.dir.display()
                ));
                for p in &res.problems {
                    self.warn(format!("Bounce: {p}"));
                }
                self.bounce.finished = Some(res);
                self.refresh_share(true);
            }
            Err(EngineError::BounceCancelled) => self.info("Bounce cancelled."),
            Err(e) => self.error(format!("Bounce: {e}")),
        }
    }

    /// Waits for the running bounce (tests).
    pub fn wait_bounce(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.bounce.job.is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            self.drain_bounce();
        }
        self.bounce.job.is_none()
    }
}
