// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli export`: export a time range, a take, or every marker section
//! of a recording folder to stems in `Exports/` (FR-16); with `--daw`, a DAW
//! project for the whole recording or next to each set of stems (FR-37),
//! with the mix unless `--no-mix` (FR-38, FR-40).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use osmt_core::{DawFormat, DawOptions, ExportSection, RecordingFolder, ShowConfig};
use osmt_engine::{export_daw_project, export_sections};

use crate::play::parse_range;

/// Arguments of `osmt-cli export`.
pub struct ExportArgs {
    pub folder: PathBuf,
    pub show: Option<PathBuf>,
    pub range: Option<String>,
    pub take: Option<u32>,
    pub sections: bool,
    pub name: Option<String>,
    pub daw: Option<DawFormat>,
    /// `--no-mix`: tracks at unity, centred, no envelopes.
    pub no_mix: bool,
}

/// `--daw reaper|dawproject`.
pub fn parse_daw(s: &str) -> Result<DawFormat, String> {
    DawFormat::parse(s).ok_or_else(|| format!("\"{s}\": use reaper or dawproject"))
}

pub fn export(args: ExportArgs) -> Result<()> {
    let folder = RecordingFolder::open(&args.folder)?;
    let mut session = folder
        .load_session()
        .with_context(|| format!("loading {}", folder.session_path().display()))?;
    if let Some(path) = &args.show {
        // Stem names from another show (same track IDs, FR-21).
        let rate = session.show.sample_rate;
        session.show =
            ShowConfig::load(path).with_context(|| format!("loading show {}", path.display()))?;
        session.show.sample_rate = rate;
    }
    let rate = f64::from(session.show.sample_rate);
    let daw = args.daw.map(|format| DawOptions {
        format,
        mix: !args.no_mix,
    });
    let sections = if args.sections {
        let s = session.marker_sections();
        if s.is_empty() {
            bail!("the session has no markers, so no sections");
        }
        s
    } else if let Some(r) = &args.range {
        let (a, b) =
            parse_range(r).with_context(|| format!("bad range \"{r}\", e.g. 1:00-2:30"))?;
        vec![ExportSection {
            name: args.name.clone(),
            start: (a * rate).round() as u64,
            end: (b * rate).round() as u64,
        }]
    } else if let Some(t) = args.take {
        let (start, end) = session
            .take_range(t)
            .with_context(|| format!("no take {t} in the session"))?;
        let name = args
            .name
            .clone()
            .or_else(|| session.take(t).and_then(|t| t.name.clone()));
        vec![ExportSection { name, start, end }]
    } else if let Some(options) = daw {
        // A project for the whole recording only.
        let path = export_daw_project(&folder, &session, options)?;
        println!("{}", path.display());
        return Ok(());
    } else {
        bail!("give --range A-B, --take N, --sections or --daw");
    };

    let mut shown = 0;
    let cancel = AtomicBool::new(false);
    export_sections(
        &folder,
        &session,
        &sections,
        daw,
        &cancel,
        |done, total| {
            let pct = done * 100 / total.max(1);
            if pct >= shown + 10 || done == total {
                shown = pct;
                eprintln!("  {pct:3} %");
            }
        },
        |r| {
            println!(
                "{}: {} stem(s), {:.3} s",
                r.dir.display(),
                r.files.len(),
                (r.range.1 - r.range.0) as f64 / rate
            );
            if let Some(p) = &r.project {
                println!("{}", p.display());
            }
        },
    )?;
    Ok(())
}
