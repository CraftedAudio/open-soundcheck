<p align="center">
  <img alt="Open Soundcheck MT by Crafted Audio" src="assets/brand/osmt-banner.png" width="640">
</p>

# Open Soundcheck MT

An open-source, cross-platform multitrack recorder and player for live sound, written in Rust.

Open Soundcheck MT (`osmt`) records every console channel to its own WAV file during a show. The next day it plays those files back into the console, so you can do a virtual soundcheck without the band.

> **Status:** version 0.5.0 goes from soundcheck to mixdown: pre-roll keeps the downbeat when Record is pressed late, markers can be renamed and given a tempo while recording, MIDI program changes place markers, per-track playback trims and polarity fix gain changes at the virtual soundcheck, and Export for DAW writes a Reaper or DAWproject session with every take in place. Version 0.4.0 added belt and braces: a backup copy of every recording on a second drive, printing play tracks (stems and the click recorded with the show), and Allen & Heath dLive and Avantis names, colors and scene-recall markers. Version 0.3.0 added hands-off shows: auto-markers at every song start and end, a setlist with Go and ahead/behind pacing, tap tempo, backing tracks and a click on play tracks, and track names and scene-recall markers read from the console. Version 0.2.0 added the phone and OSC remote; 0.1.0 brought recording, gapless splices, playback for a virtual soundcheck, selection and loop, and stem export. Download it for Windows (ASIO), macOS or Linux from [GitHub Releases](https://github.com/CraftedAudio/open-soundcheck/releases). See [`SPEC.md`](SPEC.md) for the full specification.

![Open Soundcheck MT recording an 18-track band: live waveforms per track, a marker per song and a meter on every lane](assets/screenshots/hero.png)

The [user manual](docs/manual/OpenSoundcheckMT-Manual.pdf) (PDF) explains setup, recording, the virtual soundcheck and exporting stems. Release packages include it, and the app opens it from **Help → User manual (PDF)**.

## Goals for v1

- Record 64+ channels at 48 kHz / 24-bit for 3+ hours with zero dropped samples.
- Play a recorded session back to the same device outputs, sample-aligned.
- One-click workflow at FOH: open the app, pick the device, arm all, record.
- Never lose audio already captured, even if the app or OS crashes.

Recordings are plain mono BWF/RF64 WAV files, one per track per take. They open directly in Reaper, Pro Tools, Logic and other DAWs.

## Platforms

| OS | Audio hosts |
| --- | --- |
| macOS 12+ (Apple Silicon and Intel) | CoreAudio |
| Windows 10/11 x64 | **ASIO (required, default)**, WASAPI fallback |
| Linux x64 (Ubuntu 22.04+) | ALSA (JACK optional) |

Dante Virtual Soundcard, MADI cards and console USB interfaces work as ordinary multichannel devices.

## Workspace

| Crate | Purpose |
| --- | --- |
| `crates/osmt-core` | Show config and session model, naming and take rules. No audio deps. |
| `crates/osmt-wav` | WAV / BWF / RF64 writer and reader. No audio deps. |
| `crates/osmt-engine` | Audio devices (cpal), ring buffers, disk threads, transport, fake test device. |
| `crates/osmt-cli` | Headless binary `osmt-cli`: devices, meter, record, play. |
| `crates/osmt-app` | Desktop GUI "Open Soundcheck MT" (eframe/egui). |
| `crates/osmt-remote` | Remote control over OSC and a phone web page: servers, phone page, network addresses and QR code. No audio or GUI deps. |

## Building

You need stable Rust 1.95 or newer (see [rustup.rs](https://rustup.rs)).

```sh
cargo build --workspace
cargo test --workspace
```

### Linux

```sh
sudo apt-get install libasound2-dev libjack-jackd2-dev   libxkbcommon-dev libgl1-mesa-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev
```

The last line is for the GUI (`osmt-app`).

### Windows (ASIO)

Every Windows build includes ASIO (FR-01), so building on Windows needs:

1. **LLVM/Clang** for bindgen: `winget install LLVM.LLVM`, or a release from <https://github.com/llvm/llvm-project/releases>. The default install folder (`C:\Program Files\LLVM\bin`) is found automatically; for another folder, set `LIBCLANG_PATH`.
2. **The Steinberg ASIO SDK.** cpal's `asio-sys` build script downloads it on the first build. To use a copy you downloaded from <https://www.steinberg.net/asiosdk>, set `CPAL_ASIO_DIR` to the unzipped folder (the one containing `common\asio.h`).

ASIO is the default host whenever an ASIO driver is installed; WASAPI is the fallback.

The ASIO SDK is not part of this repository. Windows releases use it under its GPLv3 option and include its license (`ASIO-SDK-LICENSE.txt`); the SDK source used for a release is attached to it as `asio-sdk-source.zip`. ASIO is a trademark and software of Steinberg Media Technologies GmbH.

### Desktop app

```sh
cargo run -p osmt-app --release
```

- **Device bar:** pick the host, device, sample rate and buffer size. The "Fake" host is a 64-channel test device that needs no hardware.
  - If the device does not support the show's sample rate, the show switches to one it does. A recording folder that has takes keeps its rate.
  - With an ASIO driver, *Control panel* opens the driver's own settings. If a change there resets the driver, the device is reopened automatically.
- **File menu:** a show config (`.osmt`: track names and channel numbers) is separate from the recording folder.
  - Use case 1: open or create a show, then *New recording folder…*, arm, and record.
  - Use case 2: *Open recording folder…* loads that recording and its show. Open another show afterwards to play into a console with different channel numbers.
- **Show editor:** track count, names, channels, colors and format. *Paste names…* takes one name per line, e.g. copied from the console.
- **Console names (v0.3):** *Tracks → Import names…* fills in names and colors from a CSV file or pasted table (`channel,name[,color]`), or reads them from the console set in *Options → Console…*: Behringer X32/M32 and Wing (OSC), Yamaha TF, QL, CL, DM3 and DM7 (TCP), or, from v0.4, Allen & Heath dLive and Avantis (MIDI over TCP, with the console's MIDI channel; scene markers are named *Scene N*). Read-only: only queries are sent. A preview shows what changes; nothing changes until *Apply*. Confirmed on a Yamaha TF; the other consoles are experimental until checked on each. `osmt-cli console-names --kind x32 --address 192.168.1.50 --csv` does the same from the command line (manual chapter 10).
  - *Markers on scene recall* (Options → Console…): while recording, each scene recalled on the console places a marker named after the scene. The status bar shows whether the console is connected; the app reconnects by itself if it drops off. `osmt-cli console-watch --kind … --address …` prints recalls for testing.
- **Track lanes:** drag ☰ to reorder lanes. Click a header to select it; Shift-click selects a range and Ctrl/Cmd-click adds or removes a lane. To color lanes, click the strip on a header's left edge or right-click the header (or use *Color…*); the color applies to the whole selection and shows as that strip plus a fade across the header.
- **Selection and export:** drag on the ruler to select a time range (a click still moves the playhead). Drag a selection edge to move it; with *Snap* on, edges snap to markers. Double-click between two markers to select that section (e.g. one song). I / O set the start / end at the playhead, and Esc clears the selection.
  - *Export…* writes the selection as stems: one mono WAV per track with audio in the range, into a new folder in `Exports/` named after the marker at the start (you can rename it). Files are `<track name>_<export name>.wav`, sample-exact, in the recording's format, with the original position as the BWF time reference, so they line up in a DAW. Markers inside the range are kept.
  - *Export sections…* exports every marker-to-marker section at once, one folder each.
  - Exports run in the background with a progress bar and can be cancelled. Recordings are never modified, and an existing export is never overwritten.
  - *File → Export for DAW…* (v0.5) writes a Reaper (`.RPP`) or DAWproject (`.dawproject`: Bitwig Studio, Studio One, Cubase, Nuendo…) session into `Exports/`: every take in place, tracks in lane order with names, colors, trims and polarity (Reaper), markers, song regions (Reaper) and a tempo map from the marker tempos. Audio is referenced by relative path, never copied. *Also write a DAW project* in the export dialogs adds one next to each set of stems.
- **Auto-markers (v0.3):** with *Auto* on in the transport bar (Shift+M), song starts are marked where the level rises after a silence, and song ends back where the silence began. Right-click *Auto* (or *Options → Auto-markers…*) for the threshold, silence length (default 10 s), minimum sound, song ends and which tracks to listen to; the settings are saved in the show (manual chapter 6).
- **Setlist (v0.3):** *☰ Setlist* under the transport (or *View → Setlist*) holds the songs with target durations (m:ss), BPM, time signature and changeover; paste a list to fill it. While recording, song start markers take the next song's name; **Go** (G) starts the next song at once (a second Go within 2 s is ignored), and you can pick a different next song. The bar under the transport shows the current song, its time against the target, how far ahead or behind the set the show is, and the next song. **Tap** (T) gives a BPM from your taps, compared with the song's; *Save* stores it as the song's BPM, *Use for click* gives it to the click (manual chapter 8).
- **Play tracks (v0.3):** right-click a lane header → *Make play track* (or *Mode* in the show editor). A play track sends audio files to its channel instead of recording: **+ Audio** (or drop a file on the lane) converts WAV, AIFF, FLAC, MP3, Ogg or AAC into the show's `<show> Media` folder and places it at a fixed time from the record start or tied to a setlist song. Fixed segments play on exact samples every time you record; in playback, segments play from their current positions, so you can drag or nudge them (←/→ 10 ms, Shift 1 ms) against the recorded band and save the show. The lock button stops hand edits; while recording everything is locked. Tied segments start on their song's start marker plus their offset: at once on **Go**, on a marker that starts the song, or on an auto-marker if the song allows it (the late part is skipped so they stay in time). Play underruns never affect the recording (manual chapter 9). *Print* (v0.4) on a play track writes what it sends (segments and click, before mute) to a file in each take, sample-aligned with the recorded tracks, for the DAW and export; playback still plays the segments.
- **Click (v0.3):** under *Setlist → Click*, choose a play track, a sound (beep, woodblock, cowbell, stick, hi-hat), accent and level. Switch it on with *Click* or C, while recording or stopped (not in playback). Each song start whose song has a BPM sets the tempo and time signature with beat 1 on the marker; a tapped or remote tempo takes over at the next beat (manual chapter 9).
- **Backup copy (v0.4):** *Options → Backup…* writes a second, complete copy of every recording to another drive while it is made, in `<backup folder>/<recording folder name>`, with the same take numbers, file names and markers. It has its own thread and a 10 s buffer: a slow, full or unplugged backup drive stops only the backup (with a warning), never the main recording. The status bar shows the backup state (OK, behind, stopped) and its drive's time left. `osmt-cli record --backup <folder>` does the same (manual chapter 6).
- **Trims and markers (v0.5, in development):** each lane header has a playback **trim** (−24 to +24 dB, right-click for 0 dB) and **Ø** polarity invert, for one lane or the selection, also in the show editor; they change only what is played back. Markers can be renamed and deleted while recording (takes and markers panel, or the phone). Markers carry an optional section tempo: song starts take their song's BPM, a tap run fills an empty section when it ends, and **Set section** (next to Tap) replaces it; tapping never adds markers. **Pre-roll** (next to Record, off by default, 1–60 s) keeps the last seconds of input in memory so a late Record press still gets the downbeat: the first take starts that much earlier, in the backup copy too; `osmt-cli record --pre-roll 10` listens first and records on Enter. **MIDI markers** (*Options → MIDI…*): program changes from a console or MIDI interface place a marker (*Program N*), a song start or Go while recording, on one MIDI channel or all; MIDI is only read, never sent, and an unplugged port reconnects when it returns. `osmt-cli midi-inputs` lists ports; `osmt-cli record --midi-in <port>` does the same.
- **Meter bridge view:** one meter per track, labeled with its name and channel. Meters show input levels, or playback levels while playing.
- **Stop while recording:** hold the Stop button for 1 s, or double-click it.
- **Hotkeys:**
  - Space: play/pause
  - S: splice
  - M: marker; Shift+M: auto-markers on/off
  - G: Go (next song); T: tap tempo; C: click on/off
  - ←/→: nudge the selected play-track segment 10 ms (Shift: 1 ms)
  - Home: start
  - PageUp / PageDown: previous / next marker
  - L: loop the selection, or the section between the markers around the playhead
  - I / O: selection start / end at the playhead; Esc: clear the selection

Settings (last device, recent files) live in the OS config folder under "Open Soundcheck MT". The log of the last run is `osmt.log` in the app's local data folder (on Windows, `%LOCALAPPDATA%\CraftedAudio\Open Soundcheck MT\data`). If the app quits while recording, it offers to recover the recording at the next start.

### Command-line tool

```sh
cargo run -p osmt-cli -- devices                     # hosts, devices, channels, sample rates
cargo run -p osmt-cli -- meter                       # live meters on the default input
cargo run -p osmt-cli -- meter --device "IN 1-4"     # pick a device by name or index
cargo run -p osmt-cli -- meter --host fake           # no hardware: 64-ch fake device
cargo run -p osmt-cli -- meter --host asio         # Windows: an ASIO driver
```

`meter` stops on Enter, or after `--seconds N`. `--plain` prints one line per second instead of a redrawing meter bridge.

Record a show (see [`examples/demo.osmt`](examples/demo.osmt)) into a recording folder:

```sh
cargo run -p osmt-cli -- record --show examples/demo.osmt --out ./Recordings/test --host fake
cargo run -p osmt-cli -- record --show MyTour.osmt --out ./Recordings/2026-12-05 --device "Dante" --auto-splice-min 10
```

While recording, type `s` + Enter to splice (a new take starts gaplessly), `m Song 2` + Enter to add a marker, and `stop` + Enter to stop. Running it again on the same folder adds new takes.

Play a recording folder back to the outputs (virtual soundcheck):

```sh
cargo run -p osmt-cli -- play --folder ./Recordings/test --host fake
cargo run -p osmt-cli -- play --folder ./Recordings/2026-12-05 --show OtherConsole.osmt --take 3 --loop 1:00-2:30
```

Each track plays on its current channel number; `--show` takes names and channels from another show file (same track IDs), for playing into a different console. While playing: Enter or `p` play/pause, `0` start, `n`/`b` next/previous marker, `l` loop between the markers around the playhead, `l 1:00-2:30`, `l off`, `seek 1:23`, `mute 3`, `solo 3`, `q` quit.

Export stems from a recording folder (into its `Exports/`):

```sh
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --sections                      # every marker section
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --range 12:30-17:05 --name "Song 3"
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --take 3
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --daw reaper                     # DAW project, whole recording
```

### Remote control

Run the transport, add markers, record, splice and stop from a phone or an OSC controller (SPEC "Remote control", manual chapter 14). It is off until you switch it on:

1. In the app, choose **Options → Remote control…** and tick **Remote on**. The status bar shows *Remote on*.
2. Scan the QR code with a phone on the same network. The code includes the 4-digit PIN, so the phone logs in at once. Or open the address shown (e.g. `http://192.168.1.20:8010`) and type the PIN.
3. For OSC (TouchOSC, Bitfocus Companion, a console), send to UDP port 9010: `/osmt/play`, `/osmt/marker "Chorus"`, `/osmt/record`, `/osmt/splice`, … Stopping a recording needs `/osmt/record/stop 1`; on the phone, hold Stop for 1 second. `/osmt/automark/on` and `/osmt/automark/off` switch auto-markers; `/osmt/go`, `/osmt/song/next 3` and `/osmt/tap` drive the setlist; `/osmt/click/on`, `/osmt/click/off` and `/osmt/tempo 120` drive the click. The phone page shows the setlist with Go, Tap (taps are timed on the phone) and the click switch with *Use tapped tempo*. From v0.5 it has two pages: **Show** (Go, Marker, rename the last marker, Record/Splice/Stop, and the Tap pad on its own at the bottom with *Set section*) and **Playback** (transport and the marker list: go to, rename, delete); `/osmt/tempo/section 124` sets the current section's tempo.

The first time, your OS may ask whether to allow the app on the network. OSC has no PIN, so use the remote only on a network you trust. Every remote action is logged with the sender's address.

To try the remote without the app, with a pretend show that prints every command it gets:

```sh
cargo run -p osmt-remote --example remote_demo            # prints the phone address and a random PIN
cargo run -p osmt-remote --example remote_demo -- 1234    # with this PIN
```

Open the printed address on a phone on the same network. The first time, your OS may ask whether to allow the program on the network.

To send OSC without an OSC app, e.g. to check the remote in the app (use PowerShell or cmd; in Git Bash set `MSYS_NO_PATHCONV=1`, or `/osmt/...` becomes a file path):

```sh
cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/status       # prints the status reply
cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/marker Chorus
cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/record/stop 1
```

### Release builds

The [Release workflow](.github/workflows/release.yml) builds the Windows zip (ASIO), a universal macOS app and a Linux AppImage, plus the third-party license notices ([`about.toml`](about.toml)). It runs by hand only (Actions → Release → Run workflow). Without *Create draft release* it builds a release candidate whose packages stay as workflow artifacts. With it, from `main`, it also creates a draft GitHub Release `v<workspace version>` for that commit, which the maintainer signs and publishes; publishing creates the tag. Pushing a tag does not start a release. The app icon is drawn by [`assets/make_icon.py`](assets/make_icon.py); on Windows, the `build.rs` of `osmt-app` and `osmt-cli` embeds it in both `.exe` files.

### User manual

[`docs/manual/OpenSoundcheckMT-Manual.pdf`](docs/manual/OpenSoundcheckMT-Manual.pdf) is built from the real app. The release packages bundle it (next to the Windows exe, in the macOS app's `Resources`, in the AppImage's `usr/share/doc/osmt`). To rebuild it after a UI change (needs Python with Pillow and ReportLab, and the [Inter](https://github.com/rsms/inter/releases) and DejaVu Sans Mono fonts in one folder):

```sh
cargo run --release -p osmt-app --example manual_shots -- <work dir> <shots dir>   # screenshots of an 18-track demo show
python docs/manual/make_images.py <shots dir> <font dir>                            # crops, window tour, README hero
python docs/manual/build_manual.py <font dir>                                       # the PDF
```

### Checks run in CI

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check licenses bans sources
```

## License

Copyright © Crafted Audio and contributors.

Open Soundcheck MT is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. See [`LICENSE`](LICENSE).

The code and the app's own assets are GPL-3.0-or-later. Every dependency must have a GPL-3.0-compatible license, which `cargo-deny` checks ([`deny.toml`](deny.toml)).

The Crafted Audio name and logo are trademarks of Crafted Audio and are **not** licensed under the GPL (an additional term under GPLv3 section 7(e)). The logo files in `assets/brand/crafted-audio/` are all rights reserved. If you distribute a modified version, remove the Crafted Audio branding. See [`TRADEMARKS.md`](TRADEMARKS.md).
