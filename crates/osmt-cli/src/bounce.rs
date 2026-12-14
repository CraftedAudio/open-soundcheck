// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli bounce`: bounce the stereo mix of a recording folder to MP3,
//! FLAC or WAV files in `Exports/Mix <date time>/` (FR-42): the whole recording, a
//! range, each song or each section, normalized to a loudness target unless
//! `--no-normalize`.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use osmt_core::bounce::{clean_target_lufs, DEFAULT_TARGET_LUFS, MP3_BITRATES, TARGET_LUFS_RANGE};
use osmt_core::{BounceFormat, BounceRange, BounceSettings, RecordingFolder};
use osmt_engine::{bounce, needs_recovery};

use crate::play::parse_range;

/// Arguments of `osmt-cli bounce`.
pub struct BounceArgs {
    pub folder: PathBuf,
    pub songs: bool,
    pub sections: bool,
    pub range: Option<String>,
    pub format: BounceFormat,
    pub bitrate: u16,
    pub lufs: Option<f64>,
    pub no_normalize: bool,
    pub click: bool,
    pub no_strips: bool,
}

/// `--format mp3|flac|wav`.
pub fn parse_format(s: &str) -> Result<BounceFormat, String> {
    BounceFormat::parse(s).ok_or_else(|| format!("\"{s}\": use mp3, flac or wav"))
}

/// `--bitrate 128|192|256|320`.
pub fn parse_bitrate(s: &str) -> Result<u16, String> {
    s.trim()
        .parse::<u16>()
        .ok()
        .filter(|b| MP3_BITRATES.contains(b))
        .ok_or_else(|| format!("\"{s}\": use 128, 192, 256 or 320"))
}

/// `--lufs`, within the allowed targets.
pub fn parse_lufs(s: &str) -> Result<f64, String> {
    let v: f64 = s
        .trim()
        .parse()
        .map_err(|_| format!("\"{s}\" is not a number"))?;
    let (lo, hi) = TARGET_LUFS_RANGE;
    if !(lo..=hi).contains(&v) {
        return Err(format!("{v} is outside {lo} to {hi} LUFS"));
    }
    Ok(v)
}

fn db(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.1}")
    } else {
        "-inf".into()
    }
}

pub fn run(args: BounceArgs) -> Result<()> {
    let folder = RecordingFolder::open(&args.folder)?;
    if needs_recovery(&folder) {
        // NFR-13: never while recording. An autosave is there while a
        // recording runs (or after a crash, until it is recovered).
        bail!(
            "{} is being recorded, or was not closed after a crash (open it in the app to recover it)",
            folder.root().display()
        );
    }
    let session = folder
        .load_session()
        .with_context(|| format!("loading {}", folder.session_path().display()))?;
    let range = if args.songs {
        BounceRange::Songs
    } else if args.sections {
        BounceRange::Sections
    } else if let Some(r) = &args.range {
        let (a, b) =
            parse_range(r).with_context(|| format!("bad range \"{r}\", e.g. 1:00-2:30"))?;
        let rate = f64::from(session.show.sample_rate);
        BounceRange::Selection {
            start: (a * rate).round() as u64,
            end: (b * rate).round() as u64,
        }
    } else {
        BounceRange::Whole
    };
    let settings = BounceSettings {
        range,
        format: args.format,
        mp3_kbps: args.bitrate,
        normalize: (!args.no_normalize)
            .then(|| clean_target_lufs(args.lufs.unwrap_or(DEFAULT_TARGET_LUFS))),
        include_click: args.click,
        strips: !args.no_strips,
    };
    let cancel = AtomicBool::new(false);
    let mut shown = -1i64;
    let result = bounce(
        &folder,
        &session,
        settings,
        None,
        &cancel,
        |done, file, files| {
            let pct = (done * 100.0) as i64;
            if pct != shown {
                shown = pct;
                eprint!("\rBouncing file {file} of {files}: {pct:3}%");
                let _ = std::io::stderr().flush();
            }
        },
        |_| {},
    );
    eprintln!();
    let r = result?;
    for p in &r.problems {
        eprintln!("Warning: {p}");
    }
    println!("{}", r.dir.display());
    for f in &r.files {
        let name = f
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let limited = if f.frames > 0 {
            100.0 * f.limited_frames as f64 / f.frames as f64
        } else {
            0.0
        };
        println!(
            "  {name}  {} LUFS  {} dBTP  limited {limited:.1}%",
            db(f.lufs),
            db(f.true_peak_db)
        );
    }
    Ok(())
}
