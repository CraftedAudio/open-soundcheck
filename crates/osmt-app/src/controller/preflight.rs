// SPDX-License-Identifier: GPL-3.0-or-later

//! Preflight in the controller (FR-45, NFR-14).
//!
//! - **Preflight** (button, transport menu, phone) runs the checks on the
//!   engine's [`PreflightJob`] thread and writes the report into the
//!   recording folder's `Reports/`. It needs a recording folder.
//! - Never while recording: refused then, and Record cancels a running
//!   one (its test file is removed, no report is written). Preflight never
//!   blocks Record.
//! - The result stays shown (panel, transport, phone, Big clock) until the
//!   next Preflight or Record.
//! - The app adds the checks only it has settings for: the console's
//!   names (read on the Preflight thread), and from its own state the
//!   stereo-mix device (while the switch is on), the MIDI input (when on)
//!   and the remote and share ports (when on).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use osmt_core::{Check, CheckKind, CheckStatus, PreflightResult};
use osmt_engine::{
    device_facts, latest_preflight, EngineError, PreflightEvent, PreflightJob, PreflightRequest,
    WriteTest,
};
use osmt_remote::{PreflightState, PreflightStatus};

use super::midi::MidiLink;
use super::remote::RemoteState;
use super::share::ShareState;
use super::stereo::StereoLink;
use super::{msg, AppResult, Controller};

/// The controller's Preflight state.
#[derive(Debug, Default)]
pub(super) struct PreflightCtl {
    job: Option<PreflightJob>,
    progress: f64,
    step: String,
    /// The latest result and its report, until the next Preflight or
    /// Record.
    last: Option<(PreflightResult, Option<PathBuf>)>,
    /// Write test settings (tests make it short).
    write_test: WriteTest,
    /// Overrides the show's listening time (tests).
    listen: Option<Duration>,
}

impl Controller {
    /// Whether Preflight can run now: a recording folder is open, nothing
    /// is recording and no Preflight is running.
    pub fn can_preflight(&self) -> bool {
        self.rec.is_none() && self.preflight.job.is_none() && self.folder.is_some()
    }

    /// Runs Preflight (FR-45). Refused while recording (NFR-14) and
    /// without a recording folder (the app then asks for one).
    pub fn preflight(&mut self) -> AppResult<()> {
        if self.rec.is_some() {
            return msg("Preflight does not run while recording.");
        }
        if self.preflight.job.is_some() {
            return msg("Preflight is already running.");
        }
        let Some(folder) = self.folder.clone() else {
            return msg("Choose a recording folder first: the preflight report goes into it.");
        };
        let show = self.show.clone();
        let (device, device_error, meters) = match (&self.recorder, self.device_info()) {
            (Some(r), Some(info)) => (
                Some(device_facts(info, r.input())),
                None,
                Some(Arc::clone(r.input().meters())),
            ),
            (_, Some(_)) => (None, Some("its input did not open".to_owned()), None),
            _ => (None, None, None),
        };
        let listen = self
            .preflight
            .listen
            .unwrap_or_else(|| Duration::from_secs(u64::from(show.preflight_listen_s())));
        let own = self.app_checks();
        let console_show = show.clone();
        let req = PreflightRequest {
            show,
            show_path: self.show_path.clone(),
            folder,
            backup: self.settings.backup.active_folder().map(PathBuf::from),
            device,
            device_error,
            outputs: self.output_channels(),
            meters,
            listen,
            write_test: self.preflight.write_test.clone(),
            extra: Some(Box::new(move |cancel| {
                let mut checks = own;
                checks.extend(osmt_console::preflight_console(
                    &console_show,
                    osmt_console::DEFAULT_TIMEOUT,
                    cancel,
                ));
                checks
            })),
        };
        match PreflightJob::spawn(req) {
            Ok(j) => {
                self.preflight.job = Some(j);
                self.preflight.progress = 0.0;
                self.preflight.step = "Starting".into();
                self.preflight.last = None;
                Ok(())
            }
            Err(e) => msg(format!("Preflight: {e}")),
        }
    }

    /// The checks from the app's own state: the stereo-mix device, the
    /// MIDI input and the remote and share ports, each only when on.
    fn app_checks(&self) -> Vec<Check> {
        let mut out = Vec::new();
        match self.stereo_link() {
            StereoLink::Off => {}
            StereoLink::Playing => out.push(Check::passed(
                CheckKind::StereoDevice,
                "The stereo mix is playing.",
            )),
            StereoLink::Waiting => out.push(Check::warning(
                CheckKind::StereoDevice,
                "The stereo mix waits for the main device.",
            )),
            StereoLink::Lost(why) => out.push(Check::failed(
                CheckKind::StereoDevice,
                format!("The stereo-mix device is missing: {why}"),
            )),
        }
        let midi = &self.settings.midi;
        if midi.enabled {
            out.push(match self.midi_link() {
                MidiLink::Connected(p) => {
                    Check::passed(CheckKind::Midi, format!("Listening to {p}."))
                }
                MidiLink::Connecting(p) => {
                    Check::warning(CheckKind::Midi, format!("Still opening {p}."))
                }
                MidiLink::Lost { port, reason } => Check::failed(
                    CheckKind::Midi,
                    format!("The MIDI input {port} is missing: {reason}"),
                ),
                MidiLink::Off => Check::warning(CheckKind::Midi, "No MIDI input port is chosen."),
            });
        }
        let mut ports = Vec::new();
        let mut problems = Vec::new();
        match self.remote_state() {
            RemoteState::Off => {}
            RemoteState::On { osc, web } => ports.push(format!(
                "remote on OSC port {} and phone port {}",
                osc.port(),
                web.port()
            )),
            RemoteState::Failed(e) => problems.push(format!("The remote did not start: {e}")),
        }
        match self.share_state() {
            ShareState::Off => {}
            ShareState::On { web, .. } => {
                ports.push(format!("sharing on port {}", web.port()));
            }
            ShareState::Failed(e) => problems.push(format!("Sharing did not start: {e}")),
        }
        if let Some((first, rest)) = problems.split_first() {
            out.push(Check::failed(CheckKind::Ports, first.clone()).with_details(rest.to_vec()));
        } else if !ports.is_empty() {
            out.push(Check::passed(
                CheckKind::Ports,
                format!("Open: {}.", ports.join(", ")),
            ));
        }
        out
    }

    /// Record cancels a running Preflight and clears the last result
    /// (FR-45: shown until the next Preflight or Record).
    pub(super) fn preflight_on_record(&mut self) {
        if let Some(j) = self.preflight.job.take() {
            // Cancel, and let it end on its own thread: a console read may
            // take a moment to give up, and Record must not wait. It
            // removes its test file and writes no report.
            j.cancel();
            let _ = std::thread::Builder::new()
                .name("osmt-preflight-end".into())
                .spawn(move || drop(j));
            self.warn("Preflight cancelled: recording started.");
        }
        self.preflight.last = None;
    }

    /// Stops a running Preflight; nothing is written.
    pub fn cancel_preflight(&mut self) {
        if let Some(j) = &self.preflight.job {
            j.cancel();
        }
    }

    /// Progress (0 to 1) and step of the running Preflight.
    pub fn preflight_progress(&self) -> Option<(f64, &str)> {
        self.preflight
            .job
            .as_ref()
            .map(|_| (self.preflight.progress, self.preflight.step.as_str()))
    }

    /// The latest Preflight and its report, until the next Preflight or
    /// Record.
    pub fn preflight_result(&self) -> Option<&(PreflightResult, Option<PathBuf>)> {
        self.preflight.last.as_ref()
    }

    /// The newest preflight report of the open recording folder.
    pub fn latest_preflight(&self) -> Option<PathBuf> {
        self.folder.as_ref().and_then(latest_preflight)
    }

    /// Preflight as remotes see it.
    pub fn preflight_status(&self) -> PreflightStatus {
        if self.preflight.job.is_some() {
            return PreflightStatus {
                state: PreflightState::Running,
                ..PreflightStatus::default()
            };
        }
        let Some((r, _)) = &self.preflight.last else {
            return PreflightStatus::default();
        };
        let names = |s| r.names(s).into_iter().map(str::to_owned).collect();
        PreflightStatus {
            state: match r.status() {
                CheckStatus::Passed => PreflightState::Passed,
                CheckStatus::Warning => PreflightState::Warnings,
                CheckStatus::Failed => PreflightState::Failed,
            },
            summary: r.summary(),
            at: r.made_at.format("%H:%M").to_string(),
            failed: names(CheckStatus::Failed),
            warnings: names(CheckStatus::Warning),
        }
    }

    /// The Big clock's preflight line: only while a check has failed.
    pub(super) fn preflight_clock_line(&self) -> Option<String> {
        let (r, _) = self.preflight.last.as_ref()?;
        (r.status() == CheckStatus::Failed).then(|| {
            format!(
                "Preflight failed: {}",
                r.names(CheckStatus::Failed).join(", ")
            )
        })
    }

    /// Makes the write test short and the listening time `listen`
    /// (tests).
    pub fn set_preflight_test_timing(&mut self, listen: Duration, write_seconds: f64) {
        self.preflight.listen = Some(listen);
        self.preflight.write_test.seconds = write_seconds;
    }

    /// Ends a running Preflight (app exit).
    pub(super) fn drop_preflight(&mut self) {
        self.preflight.job = None;
    }

    pub(super) fn drain_preflight(&mut self) {
        let Some(j) = &self.preflight.job else {
            return;
        };
        let mut done = None;
        while let Ok(e) = j.events().try_recv() {
            match e {
                PreflightEvent::Progress(p, step) => {
                    self.preflight.progress = p;
                    self.preflight.step = step;
                }
                PreflightEvent::Done(r) => done = Some(r),
            }
        }
        let Some(r) = done else {
            return;
        };
        self.preflight.job = None;
        match r {
            Ok(b) => {
                let (result, report) = *b;
                let line = format!("Preflight: {}.", result.summary());
                match result.status() {
                    CheckStatus::Failed => self.error(line),
                    CheckStatus::Warning => self.warn(line),
                    CheckStatus::Passed => self.info(line),
                }
                if report.is_none() {
                    self.warn("The preflight report could not be written.");
                }
                self.preflight.last = Some((result, report));
                self.refresh_share(true);
            }
            Err(EngineError::PreflightCancelled) => self.info("Preflight cancelled."),
            Err(e) => self.error(format!("Preflight: {e}")),
        }
    }

    /// Waits for the running Preflight (tests).
    pub fn wait_preflight(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.preflight.job.is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            self.drain_preflight();
        }
        self.preflight.job.is_none()
    }
}
