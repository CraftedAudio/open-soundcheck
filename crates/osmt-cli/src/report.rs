// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli report`: write a show report (FR-44) into the recording
//! folder's `Reports/`. Files without stored level statistics (recordings
//! before v0.7) are measured from their WAVs; `session.json` is not
//! changed.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use osmt_core::RecordingFolder;
use osmt_engine::{make_report, needs_recovery};

pub fn run(folder: &Path) -> Result<()> {
    let folder = RecordingFolder::open(folder)?;
    if needs_recovery(&folder) {
        // NFR-13: the report is made after the recording has stopped.
        bail!(
            "{} is being recorded, or was not closed after a crash (open it in the app to recover it)",
            folder.root().display()
        );
    }
    let session = folder
        .load_session()
        .with_context(|| format!("loading {}", folder.session_path().display()))?;
    if session.takes.is_empty() {
        bail!("{} has no takes", folder.root().display());
    }
    let measuring = session
        .takes
        .iter()
        .flat_map(|t| &t.files)
        .any(|f| f.stats.is_none());
    let mut last = -1i32;
    let path = make_report(&folder, &session, None, &AtomicBool::new(false), &mut |d| {
        let pct = (d * 100.0) as i32;
        if measuring && pct != last {
            last = pct;
            print!("\rMeasuring files: {pct:3} %");
            let _ = std::io::stdout().flush();
        }
    })?;
    if measuring {
        println!();
    }
    println!("Show report: {}", path.display());
    Ok(())
}
