// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli play`: play a recording folder back to a device's outputs
//! (virtual soundcheck, FR-08, FR-09, FR-14, FR-21).
//!
//! While playing, type a line and press Enter:
//! - Enter or `p`: play/pause
//! - `0`: return to start
//! - `n` / `b`: next / previous marker
//! - `l`: loop the section between the markers around the playhead;
//!   `l 1:00-2:30`: loop a time range; `l off`: stop looping
//! - `seek 1:23`: move the playhead
//! - `mute N` / `solo N`: toggle by track number
//! - `q`: quit
//!
//! `--stereo-out` plays to a stereo mix of the show's mix (with section
//! mixes on, each marker's section mix from its sample, FR-40) instead of
//! the device outputs, which stay silent (FR-39).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use crossbeam_channel::{unbounded, Receiver};
use osmt_core::{RecordingFolder, ShowConfig};
use osmt_engine::{open_device, MixBus, OutputConfig, Player, PlayerEvent, PlayerOptions};

use crate::stereo::{player_gains, CliStereo, StereoArg};

/// Arguments of `osmt-cli play`.
pub struct PlayArgs {
    pub folder: PathBuf,
    pub show: Option<PathBuf>,
    pub host: Option<String>,
    pub device: Option<String>,
    pub buffer: Option<u32>,
    pub take: Option<u32>,
    pub from: Option<String>,
    pub loop_range: Option<String>,
    pub seconds: Option<f64>,
    pub stereo_out: Option<StereoArg>,
}

const HELP: &str = "Enter/p = play/pause, 0 = start, n/b = next/prev marker, l = loop section, \
l A-B = loop times, l off, seek T, mute N, solo N, q = quit";

/// Parses `SS`, `SS.s`, `M:SS` or `H:MM:SS` into seconds.
pub fn parse_time(s: &str) -> Option<f64> {
    let mut total = 0.0;
    for part in s.trim().split(':') {
        let v: f64 = part.trim().parse().ok()?;
        if v < 0.0 {
            return None;
        }
        total = total * 60.0 + v;
    }
    Some(total)
}

/// Parses `A-B` (two times) into seconds.
pub fn parse_range(s: &str) -> Option<(f64, f64)> {
    let (a, b) = s.split_once('-')?;
    let (a, b) = (parse_time(a)?, parse_time(b)?);
    (b > a).then_some((a, b))
}

fn hms(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

fn read_stdin() -> Receiver<String> {
    let (tx, rx) = unbounded();
    std::thread::spawn(move || {
        let mut line = String::new();
        while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
            if tx.send(line.trim().to_owned()).is_err() {
                break;
            }
            line.clear();
        }
    });
    rx
}

pub fn play(args: PlayArgs) -> Result<()> {
    let folder = RecordingFolder::open(&args.folder)?;
    let mut session = folder
        .load_session()
        .with_context(|| format!("loading {}", folder.session_path().display()))?;
    if let Some(path) = &args.show {
        // Play into another console: names and channels from this show,
        // files still mapped by track ID (FR-21).
        session.show =
            ShowConfig::load(path).with_context(|| format!("loading show {}", path.display()))?;
    }
    if session.takes.is_empty() {
        bail!("the session has no takes");
    }
    let range = match args.take {
        Some(t) => Some(
            session
                .take_range(t)
                .with_context(|| format!("no take {t} in the session"))?,
        ),
        None => None,
    };
    let dev =
        open_device(args.host.as_deref(), args.device.as_deref()).context("opening device")?;
    let bus = args.stereo_out.as_ref().map(|_| MixBus::new());
    let mut player = Player::open_with_mix(
        &dev,
        &OutputConfig {
            sample_rate: None,
            buffer_frames: args.buffer,
        },
        &folder,
        &session,
        PlayerOptions {
            range,
            ..PlayerOptions::default()
        },
        bus.as_ref(),
    )
    .context("opening output")?;
    let master_db = session.show.stereo_mix().master_db;
    let mut stereo = match (&args.stereo_out, &bus) {
        (Some(arg), Some(bus)) => {
            let s = CliStereo::start(arg.clone(), bus, player.sample_rate(), &dev, false)?;
            s.set_master_db(master_db);
            player_gains(&mut player, &session);
            player.set_device_outputs(false);
            eprintln!("The device outputs are silent: the playback goes to the stereo mix.");
            Some(s)
        }
        _ => None,
    };
    let rate = f64::from(player.sample_rate());
    let secs = |s: f64| (s * rate).round() as u64;
    let time = |p: u64| hms(p as f64 / rate);

    eprintln!(
        "{} / {}: {} outputs at {} Hz. {} of {} tracks play:",
        dev.info.host,
        dev.info.name,
        player.output_channels(),
        player.sample_rate(),
        player.routes().len(),
        session.show.track_count()
    );
    if let Some(path) = &args.show {
        // Play-track media from this show's folder (FR-31).
        player.set_play_tracks(&session, Some(&crate::media::show_dir(path)?));
    }
    for r in player.routes() {
        let kind = if r.play { "  (play track)" } else { "" };
        eprintln!("  {:<24} -> out {}{kind}", r.name, r.channel);
    }
    for t in session
        .show
        .tracks()
        .iter()
        .filter(|t| !t.is_available(u32::from(player.output_channels())))
    {
        eprintln!("  unavailable: {} (channel {})", t.name, t.channel);
    }

    let (start, end) = player.range();
    if let Some(from) = &args.from {
        let t = parse_time(from).with_context(|| format!("bad --from time \"{from}\""))?;
        player.seek(start + secs(t));
    }
    if let Some(l) = &args.loop_range {
        let (a, b) = parse_range(l).with_context(|| format!("bad --loop range \"{l}\""))?;
        player.set_loop(Some((start + secs(a), start + secs(b))));
    }
    eprintln!("Playing {} to {}. {HELP}", time(start), time(end));
    player.play();

    let input = read_stdin();
    let begun = Instant::now();
    let mut last_status = Instant::now();
    loop {
        if args
            .seconds
            .is_some_and(|s| begun.elapsed().as_secs_f64() >= s)
        {
            break;
        }
        match input.recv_timeout(Duration::from_millis(100)) {
            Ok(cmd) => {
                let (word, rest) = cmd.split_once(' ').unwrap_or((cmd.as_str(), ""));
                let rest = rest.trim();
                match word {
                    "" | "p" => player.toggle(),
                    "0" => player.seek(start),
                    "n" => match session.next_marker(player.position()) {
                        Some(m) => player.seek(m),
                        None => eprintln!("No marker after the playhead."),
                    },
                    "b" => match session.prev_marker(player.position().saturating_sub(secs(0.5))) {
                        Some(m) => player.seek(m),
                        None => player.seek(start),
                    },
                    "l" if rest.is_empty() => {
                        let (a, b) = session.marker_section(player.position());
                        player.set_loop(Some((a, b)));
                        eprintln!("Looping {} - {}.", time(a), time(b));
                    }
                    "l" if rest == "off" => player.set_loop(None),
                    "l" => match parse_range(rest) {
                        Some((a, b)) => player.set_loop(Some((start + secs(a), start + secs(b)))),
                        None => eprintln!("Use: l 1:00-2:30"),
                    },
                    "seek" => match parse_time(rest) {
                        Some(t) => player.seek(start + secs(t)),
                        None => eprintln!("Use: seek 1:23"),
                    },
                    "mute" | "solo" => {
                        let track = rest
                            .parse::<usize>()
                            .ok()
                            .and_then(|n| session.show.tracks().get(n.wrapping_sub(1)));
                        match track.and_then(|t| player.mute_solo(t.id).map(|ms| (t, ms))) {
                            Some((t, (m, s))) => {
                                let (id, name) = (t.id, t.name.clone());
                                if word == "mute" {
                                    player.set_mute(id, !m)?;
                                    let _ = session.show.set_muted(id, !m);
                                    eprintln!("{name}: {}", if m { "unmuted" } else { "muted" });
                                } else {
                                    player.set_solo(id, !s)?;
                                    let _ = session.show.set_solo(id, !s);
                                    eprintln!("{name}: {}", if s { "solo off" } else { "solo" });
                                }
                                // The lane M/S apply to the stereo mix too.
                                if stereo.is_some() {
                                    player_gains(&mut player, &session);
                                }
                            }
                            None => eprintln!("No playing track number \"{rest}\"."),
                        }
                    }
                    "q" | "quit" => break,
                    _ => eprintln!("{HELP}"),
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            // Stdin closed (e.g. piped input ended): keep playing.
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        player.flush_mix_schedule();
        if let Some(s) = &mut stereo {
            s.tick(&dev, false, master_db);
        }
        let mut ended = false;
        for e in player.events().try_iter() {
            match e {
                PlayerEvent::Ended => ended = true,
                PlayerEvent::Error(msg) => eprintln!("ERROR: {msg}"),
            }
        }
        if ended {
            eprintln!("End reached.");
            break;
        }
        if last_status.elapsed() >= Duration::from_secs(1) {
            last_status = Instant::now();
            let pos = player.position();
            // At the very end the playhead is just past the last sample.
            let take = session
                .take_at(pos.min(end.saturating_sub(1)))
                .map_or(0, |t| t.id);
            eprintln!(
                "{} {} / {}  take {take:03}{}  underruns {}{}",
                if player.is_playing() {
                    "PLAY "
                } else {
                    "PAUSE"
                },
                time(pos),
                time(end),
                player
                    .loop_range()
                    .map_or_else(String::new, |(a, b)| format!(
                        "  loop {}-{}",
                        time(a),
                        time(b)
                    )),
                player.underrun_frames(),
                stereo.as_ref().map_or_else(String::new, CliStereo::status)
            );
        }
    }
    player.pause();
    let underruns = player.underrun_frames();
    eprintln!(
        "Stopped at {}. {underruns} underrun frames.",
        time(player.position())
    );
    if underruns > 0 {
        bail!("{underruns} frames of silence were played because the disk reader fell behind");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_ranges_parse() {
        assert_eq!(parse_time("90"), Some(90.0));
        assert_eq!(parse_time("1:30"), Some(90.0));
        assert_eq!(parse_time("1:02:03.5"), Some(3723.5));
        assert_eq!(parse_time("x"), None);
        assert_eq!(parse_time("-3"), None);
        assert_eq!(parse_range("1:00-2:30"), Some((60.0, 150.0)));
        assert_eq!(parse_range("2:00-1:00"), None);
    }
}
