// SPDX-License-Identifier: GPL-3.0-or-later

//! `osmt-cli`: headless front end for Open Soundcheck MT.
//!
//! - `osmt-cli devices`: list hosts and devices with channel counts and
//!   sample rates (FR-01).
//! - `osmt-cli meter`: a live text meter bridge for every input (FR-11).
//!   `--host fake` runs it on the fake device, with no hardware.
//! - `osmt-cli record`: record a show into a recording folder, with splice,
//!   markers and auto-splice (FR-05, FR-10, FR-23).
//! - `osmt-cli play`: play a recording folder to the outputs, with seek,
//!   loop, markers, mute/solo (FR-08, FR-09, FR-14, FR-21).
//! - `osmt-cli export`: export a time range, a take or every marker
//!   section to stems (FR-16).
//! - `osmt-cli console-names`: read channel names and colors from an
//!   X32/M32, Wing, Yamaha or Allen & Heath dLive / Avantis console,
//!   read-only (FR-28).
//! - `osmt-cli console-watch`: print scene recalls and drop-outs (FR-28).
//! - `osmt-cli console-mix`: grab fader levels, mutes and pans from an
//!   X32/M32, Wing or Yamaha console, optionally into a show's base mix
//!   (FR-41).
//! - `osmt-cli media-info` / `media-convert`: media for play tracks
//!   (FR-31). `record` and `play` play the show's play tracks.
//! - `osmt-cli midi-inputs`: list MIDI input ports; `record --midi-in`
//!   places markers from program changes (FR-36). MIDI is only read.

mod bounce;
mod console;
mod export;
mod media;
mod play;
mod preflight;
mod record;
mod report;
mod schedule;
mod stereo;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use osmt_engine::{
    default_host_name, list_devices, list_hosts, open_device, open_input, InputConfig, MeterReader,
    MeterValue, MIN_DB,
};

// Debug builds: abort if the audio callback allocates (NFR-01). The callback
// runs inside assert_no_alloc; this allocator enforces it.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

#[derive(Parser)]
#[command(
    name = "osmt-cli",
    version,
    about = "Open Soundcheck MT command-line tool"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List audio hosts and devices.
    Devices {
        /// Only this host (e.g. ASIO, WASAPI, CoreAudio, ALSA, Fake).
        #[arg(long)]
        host: Option<String>,
    },
    /// Show live input meters for every channel of a device.
    Meter {
        /// Host (default: ASIO if a driver is installed, else the system default).
        #[arg(long)]
        host: Option<String>,
        /// Device index or name (default: the host's default input).
        #[arg(long)]
        device: Option<String>,
        /// Sample rate in Hz (default: the device's).
        #[arg(long)]
        rate: Option<u32>,
        /// Buffer size in frames (default: the driver's).
        #[arg(long)]
        buffer: Option<u32>,
        /// Stop after this many seconds (default: run until Enter).
        #[arg(long)]
        seconds: Option<f64>,
        /// Print one summary line per second instead of a redrawing bridge.
        #[arg(long)]
        plain: bool,
    },
    /// Record a show's armed tracks into a recording folder.
    ///
    /// While recording, type `s` + Enter to splice, `m [name]` + Enter for a
    /// marker, `g` for Go (the next setlist song), `c` to switch the click
    /// on or off, `stop` + Enter to stop.
    ///
    /// With pre-roll (`--pre-roll`, or `pre_roll_s` in the show), it listens
    /// first and records when you press Enter, from up to that many seconds
    /// before.
    Record {
        /// Show config (.osmt): tracks, names, channels, sample rate and format.
        #[arg(long)]
        show: PathBuf,
        /// Recording folder (created if needed; an existing one gets new takes).
        #[arg(long)]
        out: PathBuf,
        /// Host (default: ASIO if a driver is installed, else the system default).
        #[arg(long)]
        host: Option<String>,
        /// Device index or name (default: the host's default input).
        #[arg(long)]
        device: Option<String>,
        /// Buffer size in frames (default: the driver's).
        #[arg(long)]
        buffer: Option<u32>,
        /// Stop after this many seconds.
        #[arg(long)]
        seconds: Option<f64>,
        /// Auto-splice every N minutes.
        #[arg(long)]
        auto_splice_min: Option<f64>,
        /// Auto-splice when files reach N GB.
        #[arg(long)]
        auto_splice_gb: Option<f64>,
        /// Start with the click on, on the show's click track (FR-30).
        #[arg(long)]
        click: bool,
        /// Also write a complete copy into <BACKUP>/<recording folder name>,
        /// e.g. on a second drive (FR-32). If the backup fails or fills
        /// up, it stops and the recording carries on.
        #[arg(long)]
        backup: Option<PathBuf>,
        /// Pre-roll in seconds, 1 to 60 (FR-35); 0 switches off the show's
        /// pre-roll. Listens first; Enter starts recording with the audio
        /// from up to this long before.
        #[arg(long, value_name = "S")]
        pre_roll: Option<f64>,
        /// MIDI input port (name, see `midi-inputs`): program changes place
        /// markers while recording (FR-36). Only read; nothing is sent.
        #[arg(long, value_name = "PORT")]
        midi_in: Option<String>,
        /// MIDI channel for --midi-in, 1 to 16 (default: all).
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..=16))]
        midi_channel: Option<u8>,
        /// What a program change does: marker (named "Program N"),
        /// song-start (named from the setlist) or go.
        #[arg(long, value_name = "ACTION", default_value = "marker", value_parser = record::parse_midi_action)]
        midi_action: osmt_remote::MidiAction,
        /// Also play a headphone mix of the live inputs and play tracks
        /// (the show's base mix): <DEVICE>[:<LEFT CHANNEL>], where DEVICE is
        /// an output device's index or name, "default", or "main" for a
        /// pair of this device's outputs (FR-39).
        #[arg(long, value_name = "DEVICE[:CH]", value_parser = stereo::parse_stereo_out)]
        stereo_out: Option<stereo::StereoArg>,
        /// Wait for the show's schedule (FR-46) and record each day into a
        /// dated folder `<yyyy-mm-dd> <show name>` inside --out, then wait
        /// for the next day. Type stop (or Ctrl+C) to quit while waiting.
        #[arg(long)]
        schedule: bool,
    },
    /// Play a recording folder back to a device's outputs (virtual soundcheck).
    ///
    /// While playing, type: Enter/p = play/pause, 0 = start, n/b = next/prev
    /// marker, l = loop section, l A-B, l off, seek T, mute N, solo N, q = quit.
    Play {
        /// Recording folder (contains session.json).
        #[arg(long)]
        folder: PathBuf,
        /// Use this show's track names and channel numbers (e.g. another console).
        #[arg(long)]
        show: Option<PathBuf>,
        /// Host (default: ASIO if a driver is installed, else the system default).
        #[arg(long)]
        host: Option<String>,
        /// Device index or name (default: the host's default device).
        #[arg(long)]
        device: Option<String>,
        /// Buffer size in frames (default: the driver's).
        #[arg(long)]
        buffer: Option<u32>,
        /// Play only this take.
        #[arg(long)]
        take: Option<u32>,
        /// Start at this time (e.g. 1:30).
        #[arg(long)]
        from: Option<String>,
        /// Loop this time range (e.g. 1:00-2:30).
        #[arg(long = "loop")]
        loop_range: Option<String>,
        /// Stop after this many seconds.
        #[arg(long)]
        seconds: Option<f64>,
        /// Play back to a stereo mix of the show's base mix instead of the
        /// device outputs: <DEVICE>[:<LEFT CHANNEL>], where DEVICE is an
        /// output device's index or name, "default", or "main" for a pair of
        /// this device's outputs (FR-39).
        #[arg(long, value_name = "DEVICE[:CH]", value_parser = stereo::parse_stereo_out)]
        stereo_out: Option<stereo::StereoArg>,
    },
    /// Export a time range, a take, or every marker section to stems in the
    /// recording folder's Exports/ (one mono WAV per track with audio); and/or
    /// a DAW project (--daw): alone for the whole recording, else one next to
    /// each set of stems.
    #[command(group(clap::ArgGroup::new("what").args(["range", "take", "sections"])))]
    #[command(group(clap::ArgGroup::new("any").required(true).multiple(true).args(["range", "take", "sections", "daw"])))]
    Export {
        /// Recording folder (contains session.json).
        #[arg(long)]
        folder: PathBuf,
        /// Time range on the session timeline, e.g. 1:00-2:30.
        #[arg(long)]
        range: Option<String>,
        /// One take's range.
        #[arg(long)]
        take: Option<u32>,
        /// Every marker-to-marker section, one folder each, named after the markers.
        #[arg(long)]
        sections: bool,
        /// Export name (folder and file-name suffix); default: Export NNN.
        #[arg(long, conflicts_with = "sections")]
        name: Option<String>,
        /// Take track names from this show (same track IDs).
        #[arg(long)]
        show: Option<PathBuf>,
        /// Write a DAW project (FR-37): reaper (.RPP) or dawproject.
        #[arg(long, value_parser = export::parse_daw)]
        daw: Option<osmt_core::DawFormat>,
        /// Leave the mix out of the DAW project: every track at 0 dB,
        /// centred, unmuted and not inverted, with no section-mix envelopes.
        #[arg(long, requires = "daw")]
        no_mix: bool,
    },
    /// Bounce the stereo mix (FR-42) to Exports/Mix <date time>/ in the
    /// recording folder: the whole recording by default, a range, each song
    /// or each section; normalized to -16 LUFS (true peak at most -1 dBTP)
    /// unless --no-normalize. Lane mute and solo are ignored.
    #[command(group(clap::ArgGroup::new("what").args(["songs", "sections", "range"])))]
    Bounce {
        /// Recording folder (contains session.json).
        #[arg(long)]
        folder: PathBuf,
        /// One file per song, from its start marker to its end marker (else
        /// the next song), numbered in setlist order.
        #[arg(long)]
        songs: bool,
        /// One file per marker-to-marker section.
        #[arg(long)]
        sections: bool,
        /// A time range on the session timeline, e.g. 1:00-2:30.
        #[arg(long)]
        range: Option<String>,
        /// File format: mp3, flac (24-bit) or wav (24-bit).
        #[arg(long, default_value = "mp3", value_parser = bounce::parse_format)]
        format: osmt_core::BounceFormat,
        /// MP3 bit rate in kbps (constant): 128, 192, 256 or 320.
        #[arg(long, default_value = "256", value_parser = bounce::parse_bitrate)]
        bitrate: u16,
        /// Loudness target in LUFS, -23 to -9.
        #[arg(long, allow_hyphen_values = true, value_parser = bounce::parse_lufs)]
        lufs: Option<f64>,
        /// No loudness normalization: the master level and the stereo mix's
        /// safety limiter instead.
        #[arg(long, conflicts_with = "lufs")]
        no_normalize: bool,
        /// Include the click: its play track's printed file, where it was
        /// printed.
        #[arg(long)]
        click: bool,
        /// Leave out the tracks' channel strips.
        #[arg(long)]
        no_strips: bool,
    },
    /// Check the show before it starts (FR-45): the device at the show's
    /// rate, armed tracks, signal on every armed track, both drives' time
    /// and write speed, memory, power, the console's names and play-track
    /// media. Prints each check, writes a report into Reports/ and exits
    /// with 1 if a check failed. Nothing is recorded.
    Preflight {
        /// Show config (.osmt).
        #[arg(long)]
        show: PathBuf,
        /// Recording folder (created if needed); the report goes into its
        /// Reports/, the write test uses its Recovery/.
        #[arg(long)]
        out: PathBuf,
        /// Host (default: ASIO if a driver is installed, else the system default).
        #[arg(long)]
        host: Option<String>,
        /// Device index or name (default: the host's default input).
        #[arg(long)]
        device: Option<String>,
        /// Buffer size in frames (default: the driver's).
        #[arg(long)]
        buffer: Option<u32>,
        /// Seconds to listen for signal, 5 to 60 (default: the show's, 10).
        #[arg(long, value_name = "S")]
        listen: Option<u32>,
        /// Backup folder to check as well (FR-32), as for `record --backup`.
        #[arg(long)]
        backup: Option<PathBuf>,
    },
    /// Write a show report (FR-44) into Reports/ in the recording folder:
    /// takes, setlist timing, markers, and per track its peak, average
    /// level, clipped runs and whether it had a signal. Recordings made
    /// before 0.7 are measured from their WAVs.
    Report {
        /// Recording folder (contains session.json).
        #[arg(long)]
        folder: PathBuf,
    },
    /// Read input channel names and colors from a console (read-only: only
    /// queries are sent).
    ConsoleNames {
        /// Console: x32 (also M32), wing, yamaha (TF, QL, CL, DM3, DM7),
        /// dlive or avantis.
        #[arg(long)]
        kind: String,
        /// Console IP address or host name, optionally with :port.
        #[arg(long)]
        address: String,
        /// Allen & Heath: the console's base MIDI channel, 1-12 (default 1
        /// for dLive, 12 for Avantis).
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=12))]
        midi_channel: Option<u8>,
        /// Print a CSV channel list (channel,name,color) for Tracks → Import names.
        #[arg(long)]
        csv: bool,
        /// Wait for each reply this long, in milliseconds.
        #[arg(long, default_value_t = 1500)]
        timeout_ms: u64,
    },
    /// Grab every input channel's fader level, mute and pan from an
    /// X32/M32, Wing or Yamaha console (FR-41; read-only: only queries are
    /// sent).
    ConsoleMix {
        /// Console: x32 (also M32), wing or yamaha (TF, QL, CL, DM3, DM7).
        #[arg(long)]
        kind: String,
        /// Console IP address or host name, optionally with :port.
        #[arg(long)]
        address: String,
        /// Show config (.osmt): print what would change in its base mix,
        /// console channel N to the tracks that take it (each track's
        /// console channel, normally its channel number).
        #[arg(long)]
        show: Option<PathBuf>,
        /// With --show: the Nth console channel to track N instead.
        #[arg(long, requires = "show")]
        track_order: bool,
        /// With --show: set the show's base mix and save the show (send
        /// levels and polarity are not changed).
        #[arg(long, requires = "show")]
        save: bool,
        /// Wait for each reply this long, in milliseconds; a channel that
        /// does not answer is left unchanged.
        #[arg(long, default_value_t = 1000)]
        timeout_ms: u64,
    },
    /// Read which channel strip feeds each recorder output of a Behringer
    /// Wing (USB) or X32/M32 (card; experimental, firmware 4.0+)
    /// (read-only), and with --show each track's console channel from it.
    ConsoleRouting {
        /// Console: x32 (also M32) or wing. Other consoles cannot report
        /// their routing.
        #[arg(long)]
        kind: String,
        /// Console IP address or host name, optionally with :port.
        #[arg(long)]
        address: String,
        /// Show config (.osmt): print each track's console channel before
        /// and after (the track on channel N is recorded from output N).
        #[arg(long)]
        show: Option<PathBuf>,
        /// With --show: save the console channels in the show. Tracks whose
        /// source is on several strips keep theirs.
        #[arg(long, requires = "show")]
        save: bool,
        /// Wait for each reply this long, in milliseconds.
        #[arg(long, default_value_t = 1000)]
        timeout_ms: u64,
    },
    /// Same as `console-routing --kind wing`: read which channel strip
    /// feeds each USB output of a Behringer Wing (read-only).
    WingRouting {
        /// Wing IP address or host name, optionally with :port.
        #[arg(long)]
        address: String,
        /// Show config (.osmt): print each track's console channel before
        /// and after (the track on channel N is recorded from USB output N).
        #[arg(long)]
        show: Option<PathBuf>,
        /// With --show: save the console channels in the show. Tracks whose
        /// source is on several strips keep theirs.
        #[arg(long, requires = "show")]
        save: bool,
        /// Wait for each reply this long, in milliseconds.
        #[arg(long, default_value_t = 1000)]
        timeout_ms: u64,
    },
    /// Print a Behringer Wing's raw replies to the name, color and channel
    /// link queries
    /// (and with --routing the routing queries), to check its reply
    /// formats (read-only: only queries on the Wing's list are sent).
    WingRaw {
        /// Wing IP address or host name, optionally with :port.
        #[arg(long)]
        address: String,
        /// Also the USB output, channel input and User Signal queries.
        #[arg(long)]
        routing: bool,
        /// Wait for each reply this long, in milliseconds.
        #[arg(long, default_value_t = 1000)]
        timeout_ms: u64,
    },
    /// List MIDI input ports, for `record --midi-in` (FR-36).
    MidiInputs,
    /// Show an audio file's channels, sample rate and length.
    MediaInfo {
        /// Audio file (WAV, AIFF, FLAC, MP3, Ogg Vorbis, AAC/M4A).
        file: PathBuf,
    },
    /// Convert an audio file for a play track: mono 32-bit float at the
    /// show's rate, into the show's media folder (never overwriting).
    #[command(group(clap::ArgGroup::new("anchor").args(["at", "song"])))]
    MediaConvert {
        /// Audio file (WAV, AIFF, FLAC, MP3, Ogg Vorbis, AAC/M4A).
        file: PathBuf,
        /// Show config (.osmt): sample rate, and where the media folder is.
        #[arg(long)]
        show: PathBuf,
        /// Use this channel of the file (1-based; default: mix to mono).
        #[arg(long)]
        channel: Option<usize>,
        /// Media name (default: the file's name).
        #[arg(long)]
        name: Option<String>,
        /// Also add a segment on this play track (ID) and save the show.
        #[arg(long, requires = "anchor")]
        track: Option<u32>,
        /// Fixed segment: seconds from the record start.
        #[arg(long, requires = "track")]
        at: Option<f64>,
        /// Tied segment: setlist song ID.
        #[arg(long, requires = "track")]
        song: Option<u32>,
        /// Tied segment: seconds from the song's start marker.
        #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
        offset: f64,
    },
    /// Watch a console for scene recalls and print them, with connection
    /// losses and reconnects (read-only).
    ConsoleWatch {
        /// Console: x32 (also M32), wing, yamaha (TF, QL, CL, DM3, DM7),
        /// dlive or avantis.
        #[arg(long)]
        kind: String,
        /// Console IP address or host name, optionally with :port.
        #[arg(long)]
        address: String,
        /// Allen & Heath: the console's base MIDI channel, 1-12 (default 1
        /// for dLive, 12 for Avantis).
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=12))]
        midi_channel: Option<u8>,
        /// Stop after this many seconds (default: on Enter).
        #[arg(long)]
        seconds: Option<f64>,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Devices { host } => devices(host.as_deref()),
        Command::Meter {
            host,
            device,
            rate,
            buffer,
            seconds,
            plain,
        } => meter(
            host.as_deref(),
            device.as_deref(),
            InputConfig {
                sample_rate: rate,
                buffer_frames: buffer,
            },
            seconds.map(Duration::from_secs_f64),
            plain || !std::io::stdout().is_terminal(),
        ),
        Command::Record {
            show,
            out,
            host,
            device,
            buffer,
            seconds,
            auto_splice_min,
            auto_splice_gb,
            click,
            backup,
            pre_roll,
            midi_in,
            midi_channel,
            midi_action,
            stereo_out,
            schedule,
        } => record::record(record::RecordArgs {
            show,
            out,
            host,
            device,
            buffer,
            seconds,
            auto_splice_min,
            auto_splice_gb,
            click,
            backup,
            pre_roll,
            midi_in,
            midi_channel,
            midi_action,
            stereo_out,
            schedule,
        }),
        Command::Play {
            folder,
            show,
            host,
            device,
            buffer,
            take,
            from,
            loop_range,
            seconds,
            stereo_out,
        } => play::play(play::PlayArgs {
            folder,
            show,
            host,
            device,
            buffer,
            take,
            from,
            loop_range,
            seconds,
            stereo_out,
        }),
        Command::Export {
            folder,
            range,
            take,
            sections,
            name,
            show,
            daw,
            no_mix,
        } => export::export(export::ExportArgs {
            folder,
            show,
            range,
            take,
            sections,
            name,
            daw,
            no_mix,
        }),
        Command::Bounce {
            folder,
            songs,
            sections,
            range,
            format,
            bitrate,
            lufs,
            no_normalize,
            click,
            no_strips,
        } => bounce::run(bounce::BounceArgs {
            folder,
            songs,
            sections,
            range,
            format,
            bitrate,
            lufs,
            no_normalize,
            click,
            no_strips,
        }),
        Command::Report { folder } => report::run(&folder),
        Command::Preflight {
            show,
            out,
            host,
            device,
            buffer,
            listen,
            backup,
        } => {
            let ok = preflight::run(preflight::PreflightArgs {
                show,
                out,
                host,
                device,
                buffer,
                listen,
                backup,
            })?;
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::ConsoleNames {
            kind,
            address,
            midi_channel,
            csv,
            timeout_ms,
        } => console::console_names(
            &console::target(&kind, &address, midi_channel)?,
            csv,
            Duration::from_millis(timeout_ms),
        ),
        Command::ConsoleMix {
            kind,
            address,
            show,
            track_order,
            save,
            timeout_ms,
        } => console::console_mix(
            &console::target(&kind, &address, None)?,
            show.as_deref().map(|path| console::MixShow {
                path,
                track_order,
                save,
            }),
            Duration::from_millis(timeout_ms),
        ),
        Command::ConsoleRouting {
            kind,
            address,
            show,
            save,
            timeout_ms,
        } => console::console_routing(
            &console::target(&kind, &address, None)?,
            show.as_deref(),
            save,
            Duration::from_millis(timeout_ms),
        ),
        Command::WingRouting {
            address,
            show,
            save,
            timeout_ms,
        } => console::console_routing(
            &console::target("wing", &address, None)?,
            show.as_deref(),
            save,
            Duration::from_millis(timeout_ms),
        ),
        Command::WingRaw {
            address,
            routing,
            timeout_ms,
        } => console::wing_raw(&address, routing, Duration::from_millis(timeout_ms)),
        Command::ConsoleWatch {
            kind,
            address,
            midi_channel,
            seconds,
        } => console::console_watch(
            &console::target(&kind, &address, midi_channel)?,
            seconds.map(Duration::from_secs_f64),
        ),
        Command::MediaInfo { file } => media::media_info(&file),
        Command::MidiInputs => record::midi_inputs(),
        Command::MediaConvert {
            file,
            show,
            channel,
            name,
            track,
            at,
            song,
            offset,
        } => media::media_convert(media::ConvertArgs {
            file,
            show,
            channel,
            name,
            track,
            at,
            song,
            offset,
        }),
    }
}

fn devices(only: Option<&str>) -> Result<()> {
    let default = default_host_name();
    for host in list_hosts() {
        if only.is_some_and(|h| !h.eq_ignore_ascii_case(&host.name)) {
            continue;
        }
        let mark = if host.is_default { " (default)" } else { "" };
        println!("Host: {}{mark}", host.name);
        match list_devices(&host.name) {
            Ok(devs) if devs.is_empty() => println!("  (no devices)"),
            Ok(devs) => {
                for d in devs {
                    let rates: Vec<String> = d.sample_rates.iter().map(u32::to_string).collect();
                    println!(
                        "  #{:<2} {}{}\n      in {:>3}  out {:>3}  rates {}  default {}",
                        d.index,
                        d.name,
                        if d.is_default_input {
                            "  [default input]"
                        } else {
                            ""
                        },
                        d.input_channels,
                        d.output_channels,
                        if rates.is_empty() {
                            "-".into()
                        } else {
                            rates.join(", ")
                        },
                        d.default_sample_rate
                            .map_or_else(|| "-".into(), |r| r.to_string()),
                    );
                }
            }
            Err(e) => println!("  error: {e}"),
        }
    }
    if only.is_none() {
        println!("\nDefault host: {default}");
    }
    Ok(())
}

fn meter(
    host: Option<&str>,
    device: Option<&str>,
    config: InputConfig,
    seconds: Option<Duration>,
    plain: bool,
) -> Result<()> {
    let dev = open_device(host, device).context("opening device")?;
    let mut stream = open_input(&dev, &config).context("opening input stream")?;
    let channels = usize::from(stream.channels());
    eprintln!(
        "{} / {}: {} inputs, {} Hz, {} buffer, {}. {}",
        dev.info.host,
        dev.info.name,
        channels,
        stream.sample_rate(),
        stream
            .buffer_frames()
            .map_or_else(|| "driver".into(), |n| format!("{n}-frame")),
        stream.sample_format(),
        if seconds.is_some() {
            "Stopping after the set time."
        } else {
            "Press Enter to stop."
        }
    );

    let stop = Arc::new(AtomicBool::new(false));
    if seconds.is_none() {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            stop.store(true, Ordering::Relaxed);
        });
    }

    let start = Instant::now();
    let mut reader = MeterReader::new(channels);
    let mut out = std::io::stdout().lock();
    let mut drawn = false;
    let mut last_plain = start;
    let interval = Duration::from_millis(if plain { 100 } else { 50 });
    while !stop.load(Ordering::Relaxed) && seconds.is_none_or(|s| start.elapsed() < s) {
        std::thread::sleep(interval);
        let values = reader.update(stream.meters(), Instant::now());
        if plain {
            if last_plain.elapsed() >= Duration::from_secs(1) {
                last_plain = Instant::now();
                writeln!(out, "{}", plain_line(values))?;
            }
        } else {
            if drawn {
                write!(out, "\x1b[{channels}A")?;
            }
            for (ch, v) in values.iter().enumerate() {
                writeln!(out, "{}", bar_line(ch + 1, v))?;
            }
            drawn = true;
        }
        out.flush()?;
        stream.poll_errors();
    }
    let stats = stream.stats();
    eprintln!(
        "Stopped: {} frames in {} callbacks, {} stream errors.",
        stats.frames(),
        stats.callbacks(),
        stats.errors()
    );
    Ok(())
}

/// Width of the bar, covering -60..0 dBFS.
const BAR: usize = 40;
const BAR_RANGE_DB: f32 = 60.0;

fn bar_line(ch: usize, v: &MeterValue) -> String {
    let pos =
        |db: f32| (((db + BAR_RANGE_DB) / BAR_RANGE_DB).clamp(0.0, 1.0) * BAR as f32) as usize;
    let (level, hold) = (pos(v.level_db), pos(v.hold_db));
    let bar: String = (0..BAR)
        .map(|i| {
            if i < level {
                '#'
            } else if i + 1 == hold && hold > 0 {
                '|'
            } else {
                '.'
            }
        })
        .collect();
    format!(
        "ch {ch:>3} [{bar}] {:>6} dB  hold {:>6}  {}\x1b[K",
        fmt_db(v.level_db),
        fmt_db(v.hold_db),
        if v.clip { "CLIP" } else { "    " }
    )
}

fn plain_line(values: &[MeterValue]) -> String {
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            format!(
                "{}:{}{}",
                i + 1,
                fmt_db(v.hold_db),
                if v.clip { "!" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn fmt_db(db: f32) -> String {
    if db <= MIN_DB {
        "-inf".into()
    } else {
        format!("{db:.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
        let cli = Cli::try_parse_from(["osmt-cli", "meter", "--host", "fake", "--seconds", "1.5"])
            .unwrap();
        assert!(matches!(
            cli.command,
            Command::Meter { seconds: Some(s), .. } if s == 1.5
        ));
    }

    #[test]
    fn record_takes_schedule() {
        let cli = Cli::try_parse_from([
            "osmt-cli",
            "record",
            "--show",
            "s.osmt",
            "--out",
            "Shows",
            "--schedule",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Record { schedule: true, .. }
        ));
    }

    #[test]
    fn report_needs_a_folder() {
        let ok = |a: &[&str]| Cli::try_parse_from(a).is_ok();
        assert!(ok(&["osmt-cli", "report", "--folder", "x"]));
        assert!(!ok(&["osmt-cli", "report"]));
    }

    #[test]
    fn preflight_needs_a_show_and_a_folder() {
        let ok = |a: &[&str]| Cli::try_parse_from(a).is_ok();
        assert!(ok(&[
            "osmt-cli",
            "preflight",
            "--show",
            "s.osmt",
            "--out",
            "x"
        ]));
        assert!(ok(&[
            "osmt-cli",
            "preflight",
            "--show",
            "s.osmt",
            "--out",
            "x",
            "--listen",
            "20",
            "--host",
            "fake",
            "--backup",
            "E:/b"
        ]));
        assert!(!ok(&["osmt-cli", "preflight", "--out", "x"]));
        assert!(!ok(&["osmt-cli", "preflight", "--show", "s.osmt"]));
        assert!(!ok(&[
            "osmt-cli",
            "preflight",
            "--show",
            "s",
            "--out",
            "x",
            "--listen",
            "-1"
        ]));
    }

    #[test]
    fn bounce_takes_one_range_kind_and_a_valid_target() {
        let ok = |a: &[&str]| Cli::try_parse_from(a).is_ok();
        assert!(ok(&["osmt-cli", "bounce", "--folder", "x"]));
        assert!(ok(&[
            "osmt-cli", "bounce", "--folder", "x", "--songs", "--format", "flac", "--lufs", "-14",
            "--click"
        ]));
        assert!(ok(&[
            "osmt-cli",
            "bounce",
            "--folder",
            "x",
            "--range",
            "1:00-2:00",
            "--no-normalize"
        ]));
        assert!(!ok(&[
            "osmt-cli",
            "bounce",
            "--folder",
            "x",
            "--songs",
            "--sections"
        ]));
        assert!(!ok(&[
            "osmt-cli", "bounce", "--folder", "x", "--lufs", "-30"
        ]));
        assert!(!ok(&[
            "osmt-cli",
            "bounce",
            "--folder",
            "x",
            "--lufs",
            "-14",
            "--no-normalize"
        ]));
        assert!(!ok(&[
            "osmt-cli", "bounce", "--folder", "x", "--format", "mp4"
        ]));
        assert!(ok(&[
            "osmt-cli",
            "bounce",
            "--folder",
            "x",
            "--format",
            "mp3",
            "--bitrate",
            "320"
        ]));
        assert!(!ok(&[
            "osmt-cli",
            "bounce",
            "--folder",
            "x",
            "--bitrate",
            "300"
        ]));
    }

    #[test]
    fn export_needs_exactly_one_range_kind() {
        let ok = |a: &[&str]| Cli::try_parse_from(a).is_ok();
        assert!(ok(&[
            "osmt-cli",
            "export",
            "--folder",
            "x",
            "--range",
            "1:00-2:00"
        ]));
        assert!(ok(&["osmt-cli", "export", "--folder", "x", "--sections"]));
        assert!(ok(&[
            "osmt-cli", "export", "--folder", "x", "--take", "2", "--name", "Song"
        ]));
        assert!(!ok(&["osmt-cli", "export", "--folder", "x"]));
        assert!(!ok(&[
            "osmt-cli",
            "export",
            "--folder",
            "x",
            "--take",
            "1",
            "--sections"
        ]));
        assert!(!ok(&[
            "osmt-cli",
            "export",
            "--folder",
            "x",
            "--sections",
            "--name",
            "a"
        ]));
    }

    #[test]
    fn bar_shows_level_hold_and_clip() {
        let v = MeterValue {
            level_db: -30.0,
            hold_db: -15.0,
            clip: true,
        };
        let line = bar_line(7, &v);
        assert!(line.starts_with("ch   7 [####################"), "{line}");
        assert_eq!(line.matches('#').count(), 20, "{line}");
        assert_eq!(line.matches('|').count(), 1, "{line}");
        assert!(line.contains("-30.0 dB"));
        assert!(line.contains("CLIP"));

        let silent = MeterValue {
            level_db: MIN_DB,
            hold_db: MIN_DB,
            clip: false,
        };
        assert!(bar_line(1, &silent).contains("-inf"));
        assert_eq!(plain_line(&[v, silent]), "1:-15.0! 2:-inf");
    }
}
