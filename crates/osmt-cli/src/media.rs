// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli media-info` and `osmt-cli media-convert`: media for play
//! tracks (FR-31).
//!
//! `media-convert` converts an audio file (WAV, AIFF, FLAC, MP3, Ogg
//! Vorbis, AAC/M4A) to a mono 32-bit float WAV at the show's sample rate in
//! the show's media folder (`<show> Media/`), never overwriting a file.
//! With `--track`, it also adds a segment to the show and saves it.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use osmt_core::segment::media_folder_name;
use osmt_core::{Anchor, ShowConfig};
use osmt_engine::{convert, probe, ChannelChoice, ConvertRequest};

/// Arguments of `osmt-cli media-convert`.
pub struct ConvertArgs {
    pub file: PathBuf,
    pub show: PathBuf,
    pub channel: Option<usize>,
    pub name: Option<String>,
    pub track: Option<u32>,
    pub at: Option<f64>,
    pub song: Option<u32>,
    pub offset: f64,
}

pub fn media_info(file: &Path) -> Result<()> {
    let info = probe(file).with_context(|| format!("reading {}", file.display()))?;
    println!("{}", file.display());
    println!("  channels:    {}", info.channels);
    println!("  sample rate: {} Hz", info.sample_rate);
    match info.frames {
        Some(n) => println!(
            "  length:      {n} frames ({:.3} s)",
            n as f64 / f64::from(info.sample_rate.max(1))
        ),
        None => println!("  length:      unknown"),
    }
    Ok(())
}

/// The folder holding `show` (absolute).
pub fn show_dir(show: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(show).with_context(|| format!("resolving {}", show.display()))?;
    Ok(abs
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf))
}

pub fn media_convert(args: ConvertArgs) -> Result<()> {
    let mut show = ShowConfig::load(&args.show)
        .with_context(|| format!("loading show {}", args.show.display()))?;
    let anchor = match (args.track, args.at, args.song) {
        (None, None, None) => None,
        (Some(_), Some(time_s), None) => Some(Anchor::Fixed { time_s }),
        (Some(_), None, Some(song)) => Some(Anchor::Tied {
            song,
            offset_s: args.offset,
        }),
        (Some(_), None, None) => bail!("--track needs --at SECONDS or --song ID"),
        (None, _, _) => bail!("--at and --song need --track"),
        (Some(_), Some(_), Some(_)) => bail!("use --at or --song, not both"),
    };
    if let Some(id) = args.track {
        let t = show
            .track(id)
            .with_context(|| format!("no track {id} in the show"))?;
        if !t.is_play() {
            bail!("track {id} ({}) is not a play track", t.name);
        }
        if t.locked {
            bail!("track {id} ({}) is locked", t.name);
        }
    }
    let folder_name = media_folder_name(&args.show);
    let dir = show_dir(&args.show)?.join(&folder_name);
    let stem = match &args.name {
        Some(n) => n.clone(),
        None => args
            .file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Media".into()),
    };
    let channels = match args.channel {
        Some(0) => bail!("channels are counted from 1"),
        Some(c) => ChannelChoice::Channel(c - 1),
        None => ChannelChoice::MonoMix,
    };
    let req = ConvertRequest {
        source: args.file.clone(),
        dir,
        stem,
        sample_rate: show.sample_rate,
        channels,
    };
    let mut last = 0u64;
    let done = convert(&req, &AtomicBool::new(false), |done, total| {
        if let Some(total) = total.filter(|&t| t > 0) {
            let pct = done * 100 / total;
            if pct >= last + 10 {
                last = pct;
                eprint!("{pct}% ");
            }
        }
    })
    .with_context(|| format!("converting {}", args.file.display()))?;
    eprintln!();
    let name = done
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rel = format!("{folder_name}/{name}");
    println!(
        "{} -> {} ({} frames at {} Hz, mono)",
        args.file.display(),
        done.path.display(),
        done.frames,
        show.sample_rate
    );
    if let (Some(track), Some(anchor)) = (args.track, anchor) {
        let id = show.add_segment(track, &rel, anchor)?;
        show.save(&args.show)
            .with_context(|| format!("saving {}", args.show.display()))?;
        println!("Added segment {id} on track {track}; saved the show.");
    } else {
        println!("Media file for the show: {rel}");
    }
    Ok(())
}
