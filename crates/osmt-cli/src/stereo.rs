// SPDX-License-Identifier: GPL-3.0-or-later

//! `--stereo-out <device>[:<left channel>]` for `play` and `record`
//! (FR-39): the show's base mix as a stereo mix on another output device
//! (default host: WASAPI when the main host is ASIO), or with the device
//! `main` on a pair of the main device's outputs. A failing stereo device
//! stops only the stereo mix, with a warning, and is opened again when it
//! returns; playback and recording carry on.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use osmt_core::{
    listen_gains, listen_gains_in, mix_level_gain, GainSchedule, MixSnapshot, Session, ShowConfig,
};
use osmt_engine::{Device, MixBus, Player, Recorder, StereoOut, StereoTarget};

/// Time between attempts to open a failed stereo device.
const RETRY: Duration = Duration::from_secs(2);

/// A parsed `--stereo-out` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StereoArg {
    /// Device index or name; `None` for a pair of the main device.
    pub device: Option<String>,
    /// Left channel, 1-based.
    pub left: u16,
}

/// Parses `<device>[:<left channel>]`; the device `main` is a pair of the
/// main device's outputs, `default` the stereo host's default output.
pub fn parse_stereo_out(s: &str) -> Result<StereoArg, String> {
    let s = s.trim();
    let (device, left) = match s.rsplit_once(':') {
        Some((d, l)) if !l.is_empty() && l.chars().all(|c| c.is_ascii_digit()) => {
            let left: u16 = l.parse().map_err(|_| format!("bad channel \"{l}\""))?;
            if left == 0 {
                return Err("channels count from 1".into());
            }
            (d.trim(), left)
        }
        _ => (s, 1),
    };
    if device.is_empty() {
        return Err("name a device, \"default\" or \"main\"".into());
    }
    let device = match device.to_ascii_lowercase().as_str() {
        "main" => None,
        "default" => Some(String::new()),
        _ => Some(device.to_owned()),
    };
    Ok(StereoArg { device, left })
}

/// The stereo mix of a `play` or `record` run.
pub struct CliStereo {
    arg: StereoArg,
    bus: MixBus,
    rate: u32,
    out: Option<StereoOut>,
    retry_at: Option<Instant>,
    lost: bool,
}

impl CliStereo {
    /// Starts the stereo mix of `bus` (whose taps run at `rate`). For a
    /// main pair, `main` is the main device and `own_stream` says whether
    /// nothing else plays on it.
    pub fn start(
        arg: StereoArg,
        bus: &MixBus,
        rate: u32,
        main: &Device,
        own_stream: bool,
    ) -> Result<Self> {
        let mut s = CliStereo {
            arg,
            bus: bus.clone(),
            rate,
            out: None,
            retry_at: None,
            lost: false,
        };
        match s.open(main, own_stream) {
            Ok(o) => {
                eprintln!("Stereo mix: {}.", s.describe(&o));
                s.out = Some(o);
                Ok(s)
            }
            Err(e) => bail!("--stereo-out: {e}"),
        }
    }

    fn open(&self, main: &Device, own_stream: bool) -> Result<StereoOut> {
        let left = self.arg.left - 1;
        Ok(match &self.arg.device {
            None => StereoOut::open(
                &self.bus,
                self.rate,
                main,
                StereoTarget::MainPair { left },
                own_stream,
            )?,
            Some(name) => {
                let name = (!name.is_empty()).then_some(name.as_str());
                let dev = osmt_engine::open_output_device(None, name)?;
                StereoOut::open(
                    &self.bus,
                    self.rate,
                    &dev,
                    StereoTarget::Device { left },
                    true,
                )?
            }
        })
    }

    fn describe(&self, o: &StereoOut) -> String {
        let pair = format!("outputs {}–{}", self.arg.left, self.arg.left + 1);
        match &self.arg.device {
            None => format!("main device {pair}"),
            Some(d) if d.is_empty() => {
                format!("default output, {pair}, {} Hz", o.status().sample_rate)
            }
            Some(d) => format!("\"{d}\" {pair}, {} Hz", o.status().sample_rate),
        }
    }

    /// Sets the master level (dB).
    pub fn set_master_db(&self, db: f64) {
        if let Some(o) = &self.out {
            o.set_master_gain(mix_level_gain(db));
        }
    }

    /// Watches for failure and reconnects (call about every 100 ms).
    pub fn tick(&mut self, main: &Device, own_stream: bool, master_db: f64) {
        if let Some(why) = self.out.as_mut().and_then(StereoOut::failure) {
            self.out = None;
            self.lost = true;
            self.retry_at = Some(Instant::now() + RETRY);
            eprintln!(
                "WARNING: stereo mix stopped: {why}. The rest carries on; it starts again when the device returns."
            );
        }
        if self.out.is_none() && self.retry_at.is_some_and(|t| Instant::now() >= t) {
            match self.open(main, own_stream) {
                Ok(o) => {
                    eprintln!("Stereo mix playing again: {}.", self.describe(&o));
                    self.out = Some(o);
                    self.lost = false;
                    self.set_master_db(master_db);
                }
                Err(_) => self.retry_at = Some(Instant::now() + RETRY),
            }
        }
    }

    /// For the status line.
    pub fn status(&self) -> String {
        match &self.out {
            Some(o) => {
                let s = o.status();
                format!(
                    "  stereo {:.0} ms limited {} dropped {}",
                    s.latency_ms,
                    s.limited_frames,
                    s.overflow_frames + s.dropped_frames
                )
            }
            None if self.lost => "  stereo LOST".into(),
            None => String::new(),
        }
    }
}

/// Sends the session's show mix (with its lane mutes and solos) to a
/// player: the base mix, and with section mixes on the markers' sections,
/// switching at each marker's sample (FR-40).
pub fn player_gains(player: &Player, session: &Session) {
    let show = &session.show;
    for (id, l, r) in listen_gains(show) {
        let _ = player.set_mix_gain(id, l, r);
    }
    let schedule = show
        .section_mixes
        .then(|| GainSchedule::of_session(session, show))
        .filter(|g| !g.sections.is_empty());
    player.set_mix_schedule(schedule.as_ref());
}

/// Sends the show's mix to a recorder: the base mix, or a section's
/// (FR-40) — live inputs summed per input channel over the available
/// record tracks, and the play tracks.
pub fn recorder_gains(rec: &Recorder, show: &ShowConfig, section: Option<&MixSnapshot>) {
    let n = rec.input().channels();
    let mut inputs = vec![(0.0f32, 0.0f32); usize::from(n)];
    for (t, (id, l, r)) in show.tracks().iter().zip(listen_gains_in(show, section)) {
        if t.is_play() {
            rec.set_mix_play_gain(id, l, r);
        } else if t.is_available(u32::from(n)) {
            let i = usize::try_from(t.channel)
                .ok()
                .and_then(|c| c.checked_sub(1));
            if let Some(g) = i.and_then(|i| inputs.get_mut(i)) {
                g.0 += l;
                g.1 += r;
            }
        }
    }
    rec.set_mix_input_gains(&inputs);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_out_parses() {
        let p = |s| parse_stereo_out(s).unwrap();
        assert_eq!(
            p("Speakers"),
            StereoArg {
                device: Some("Speakers".into()),
                left: 1
            }
        );
        assert_eq!(
            p("Headphones (USB):3"),
            StereoArg {
                device: Some("Headphones (USB)".into()),
                left: 3
            }
        );
        assert_eq!(
            p("main:5"),
            StereoArg {
                device: None,
                left: 5
            }
        );
        assert_eq!(p("default").device, Some(String::new()));
        assert_eq!(p("2").device, Some("2".into()), "a device index");
        assert!(parse_stereo_out("main:0").is_err());
        assert!(parse_stereo_out(":3").is_err());
    }
}
