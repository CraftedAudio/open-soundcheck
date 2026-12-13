// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli preflight` (FR-45): checks the show, the device, the drives
//! and the console before a show, prints each check, writes the report
//! into the recording folder's `Reports/` and exits with 1 on a failure.
//! Never while the folder is being recorded (NFR-14); nothing is recorded.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use osmt_core::{
    CheckStatus, PreflightResult, RecordingFolder, ShowConfig, MAX_PREFLIGHT_LISTEN_S,
    MIN_PREFLIGHT_LISTEN_S,
};
use osmt_engine::{
    device_facts, needs_recovery, open_device, open_input, run_preflight, InputConfig,
    PreflightRequest, WriteTest,
};

/// What `preflight` was given.
pub struct PreflightArgs {
    pub show: PathBuf,
    pub out: PathBuf,
    pub host: Option<String>,
    pub device: Option<String>,
    pub buffer: Option<u32>,
    pub listen: Option<u32>,
    pub backup: Option<PathBuf>,
}

/// Runs Preflight; `Ok(false)` when a check failed.
pub fn run(args: PreflightArgs) -> Result<bool> {
    let show = ShowConfig::load(&args.show)
        .with_context(|| format!("loading show {}", args.show.display()))?;
    let folder = if args.out.join(osmt_core::SESSION_FILE).exists() {
        let folder = RecordingFolder::open(&args.out)?;
        if needs_recovery(&folder) {
            // NFR-14: never while recording.
            bail!(
                "{} is being recorded, or was not closed after a crash (open it in the app to recover it)",
                folder.root().display()
            );
        }
        folder
    } else {
        RecordingFolder::create(&args.out)
            .with_context(|| format!("creating {}", args.out.display()))?
    };
    let listen = args
        .listen
        .unwrap_or_else(|| show.preflight_listen_s())
        .clamp(MIN_PREFLIGHT_LISTEN_S, MAX_PREFLIGHT_LISTEN_S);

    let (input, device_error, info) =
        match open_device(args.host.as_deref(), args.device.as_deref()) {
            Ok(dev) => {
                let info = dev.info.clone();
                match open_input(
                    &dev,
                    &InputConfig {
                        sample_rate: Some(show.sample_rate),
                        buffer_frames: args.buffer,
                    },
                ) {
                    Ok(s) => (Some(s), None, Some(info)),
                    Err(e) => (None, Some(e.to_string()), Some(info)),
                }
            }
            Err(e) => (None, Some(e.to_string()), None),
        };
    let console_show = show.clone();
    let req = PreflightRequest {
        show: show.clone(),
        show_path: Some(args.show.clone()),
        folder: folder.clone(),
        backup: args.backup.clone(),
        device: match (&info, &input) {
            (Some(i), Some(s)) => Some(device_facts(i, s)),
            _ => None,
        },
        device_error,
        outputs: info.as_ref().map(|i| u32::from(i.output_channels)),
        meters: input.as_ref().map(|s| Arc::clone(s.meters())),
        listen: Duration::from_secs(u64::from(listen)),
        write_test: WriteTest::default(),
        extra: Some(Box::new(move |cancel| {
            osmt_console::preflight_console(&console_show, osmt_console::DEFAULT_TIMEOUT, cancel)
                .into_iter()
                .collect()
        })),
    };
    eprintln!(
        "Preflight for {} in {} (listening {listen} s)…",
        args.show.display(),
        folder.root().display()
    );
    let terminal = std::io::stderr().is_terminal();
    let mut last = (String::new(), -1i32);
    let (result, report) = run_preflight(req, &AtomicBool::new(false), &mut |d, step| {
        let pct = (d * 100.0) as i32;
        if terminal {
            if (step, pct) != (last.0.as_str(), last.1) {
                eprint!("\r  {:<34}{pct:3} %", format!("{step}…"));
                let _ = std::io::stderr().flush();
            }
        } else if step != last.0 {
            eprintln!("  {step}…");
        }
        last = (step.to_owned(), pct);
    })?;
    if terminal {
        eprintln!();
    }
    drop(input);
    print_result(&result, report.as_deref());
    Ok(result.status() != CheckStatus::Failed)
}

/// Prints each check, the summary and where the report went.
pub fn print_result(result: &PreflightResult, report: Option<&Path>) {
    for c in &result.checks {
        println!(
            "{:<8} {:<18} {}",
            c.status.label(),
            c.kind.title(),
            c.reason
        );
        for d in &c.details {
            println!("{:<8} {:<18}   {d}", "", "");
        }
    }
    println!();
    println!("Preflight: {}", result.summary());
    match report {
        Some(p) => println!("Report: {}", p.display()),
        None => eprintln!("The report could not be written (see the log)."),
    }
}
