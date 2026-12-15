<p align="center">
  <img alt="Open Soundcheck MT by Crafted Audio" src="assets/brand/osmt-banner.png" width="640">
</p>

<p align="center">
  <b>Record every channel of the show. Play it back for a virtual soundcheck. Take it home to mix.</b><br>
  A free, open-source multitrack recorder for live sound, for Windows, macOS and Linux.
</p>

<p align="center">
  <a href="https://github.com/CraftedAudio/open-soundcheck/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/CraftedAudio/open-soundcheck?label=download&color=d98a50"></a>
  <img alt="Windows, macOS, Linux" src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-555">
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-555"></a>
  <a href="docs/manual/OpenSoundcheckMT-Manual.pdf"><img alt="User manual (PDF)" src="https://img.shields.io/badge/manual-PDF-555"></a>
</p>

![Open Soundcheck MT recording a 20-track show: setlist and Go, pre-roll, auto-markers, a backup copy, a click and a backing track on play tracks, live waveforms and a meter on every lane](assets/screenshots/hero.png)

Open Soundcheck MT (`osmt`) sits at front of house next to the console. During the show it records every input channel to its own WAV file. The next afternoon it plays those files back into the same console channels, so you can tune the PA, rebuild a mix or train a new engineer with the band's real performance and no band. Afterwards, the songs go to the studio as stems or as a ready-made Reaper or DAWproject session, and to the band's phones as a mastered MP3 of each song.

It does one job and is built so that job never goes wrong in front of an audience: no dropped samples, nothing overwritten, and every file playable even if the computer crashes.

## Download

Get the latest version from **[GitHub Releases](https://github.com/CraftedAudio/open-soundcheck/releases/latest)**. The [user manual](docs/manual/OpenSoundcheckMT-Manual.pdf) comes with it, and the app opens it from *Help → User manual*.

| | |
| --- | --- |
| **Windows 10/11** (x64) | Zip with the app and `osmt-cli`. Uses your interface's **ASIO** driver (WASAPI as a fallback). |
| **macOS 12+** (Apple Silicon and Intel) | Universal app. CoreAudio. |
| **Linux** (x64) | AppImage. ALSA, with JACK support. |

Anything your computer sees as a multichannel interface works: console USB interfaces, Dante Virtual Soundcard and MADI cards. The built-in **Fake** device plays a test signal on 64 channels, so you can try everything with no hardware.

**Quick start:** pick your interface in the device bar → *File → New show* (or read names from the console) → *New recording folder* → **Arm all** → **Record**.

## What it does

### Record the whole show, and never lose it

![The transport: Record, pre-roll, Stop, Splice, Marker and auto-markers; position, take and recording time; disk time and backup state; the setlist bar with Go, pacing and tap tempo, and the click](assets/screenshots/toolbar.png)

- **One mono WAV per channel, per take**: 24-bit or 32-bit float, Broadcast WAV with a time stamp, so the files drop into any DAW already lined up. Files past 4 GB switch to RF64 by themselves.
- **Splice** starts the next take without a gap: the split is at one exact sample on every track while recording carries on. Use it between songs, or set auto-splice every N minutes or GB.
- **Built not to lose audio.** File headers are rewritten every 5 seconds and the session is saved every 10 seconds. After a crash, the app offers to recover the recording at the next start. It never opens an existing recording for writing, and never deletes or overwrites a file.
- **Backup copy** to a second drive, written at the same time on its own thread. If that drive is slow, full or unplugged, only the backup stops. The main recording never notices.
- **Pre-roll** (on by default, 30 s) keeps the last seconds of every input in memory, so a late press on Record still gets the downbeat. It waits for a signal, so an unplugged cable or the wrong device fills no memory, and changing the device clears it. After Stop it fills up again for the next take.
- **Record-safe stop**: Stop needs a 1-second hold or a double-click, so a stray click can't end the show. Disk time left, the backup state and a dropout counter are always on screen.
- **Preflight** before doors: one button checks the device, every armed track's signal (silent or clipping), both drives (time for the show, a write-speed test, FAT32), memory, power, the console's names and the play tracks' media, and writes a report next to the recording. It runs from the phone and the command line too, and never holds up Record.
- **Scheduled recording** for unattended nights: the show arms itself at a set time (Preflight, device, pre-roll), starts at a time or on the first note, can stop after a few minutes of silence, and records into a dated folder, every night of a run. Skip today from the app or the phone; Record and Stop by hand always win. `osmt-cli record --schedule` does the same on a headless machine.
- **Big clock** for a second monitor: REC in a red frame, the recording time, the time of day, the song against its target, ahead or behind for the set, the next song, and a warning line only when something needs you. The same clock opens read-only on a phone.
- **Show report** after every recording: one HTML page with each track's peak, average level, clipping and a *no signal* flag, the takes, the setlist's planned and actual song lengths, and any dropouts or backup problems.

<p align="center"><img alt="Preflight: device, tracks, signal, both drives, memory, power and play-track media, each passed or with a warning and its reason" src="assets/screenshots/preflight.png" width="520"></p>

### See every channel

<p align="center"><img alt="Lane headers with track number, name, channel, arm, mute, solo and a meter" src="assets/screenshots/lane-headers.png" width="360"></p>

- **A lane per track** with its waveform drawn live while recording, a marker ruler and a meter. Color tracks by group and drag lanes into the order you think in.
- **Names and colors from the console**, read-only: Behringer X32/M32 and Wing, Yamaha TF, QL, CL, DM3 and DM7, Allen & Heath dLive and Avantis, or a CSV or pasted list from any other desk. A preview shows what changes before anything does. When the recorder's channels don't follow the console's channel strips, each track can name its own console channel; on a Behringer Wing (and, experimentally, an X32/M32) the app reads that from the console's routing.
- **Your channel list is not your interface.** A show has 1 to 256 tracks, each mapped to an input number. Shows are reusable: open last night's show, pick a new folder, record.
- **Meter bridge** for the line check, each meter labeled with the track name and channel:

![Meter bridge: one meter per track with its name and channel number](assets/screenshots/meter-bridge.png)

### Run the show hands-off

<p align="center"><img alt="Setlist editor with target times, tempo and time signature per song" src="assets/screenshots/setlist.png" width="600"></p>

- **Auto-markers**: a song start is marked where the level rises after a silence, and the song end back where the silence began. Nobody has to watch the transport.
- **Setlist and Go**: song markers get the next song's name. The bar shows how long the song has run against its target, and whether the set is running ahead or behind.
- **Tap tempo** in the app or on the phone, compared with the song's BPM. Marker tempos become the tempo map when you export to a DAW.
- **Markers from the desk**: a scene recall on the console, or a MIDI program change from any desk or controller, places a named marker, a song start or a Go. Markers can be renamed while still recording.

### Backing tracks and click

![Play-track lanes: a click track and a keys stem tied to the start of the song "Closer"](assets/screenshots/play-tracks.png)

- **Play tracks** send audio to the console while everything else records: stems, a click, a talkback cue. Files in WAV, AIFF, FLAC, MP3, Ogg or AAC are converted once into the show's media folder.
- Segments are **fixed** (at a time from the record start) or **tied** to a setlist song, starting on its marker or on Go at exactly the right sample.
- A **click** generated in the app follows each song's tempo and time signature. *Print* records what a play track sent next to the band, so the mix has exactly what the band heard.

### Virtual soundcheck

![Playback: the ballad looping, every track playing to its own console channel](assets/screenshots/soundcheck.png)

- Every track plays back to the **output with the same channel number**: patch the interface outputs to the channel inputs and the desk can't tell the band isn't there.
- **A different console tomorrow?** Open its show file: playback follows each track's current channel, matched by track, not by position.
- **Exactly what was recorded**: every track goes back to the console at unity, so the desk sees the show as it came in. Play tracks go out at their own send level.
- **Loop** a song or any selection seamlessly, even across a splice. Mute, solo and markers work as you'd expect.

### Mix it on headphones

![The mixer: a strip per track with fader, pan, mute, polarity and meter, the master with its limiter, Section mixes, Grab mix and the Stereo mix switch](assets/screenshots/mixer.png)

- **A mixer for your ears**: level, pan, mute and polarity per track, group fader moves and a master with a safety limiter. It feeds only the stereo mix, never the console outputs or the files.
- **Stereo mix** to headphones or a second output: check the recording while the show runs, or play back the whole show without the PA. A second device's clock drift is corrected; if it fails, only the stereo mix stops.
- **Section mixes**: a mix per song or marker, switched on the marker's exact sample. Songs in the setlist carry their mix to the next show.
- **Grab mix** reads every input's fader, mute and pan from an X32/M32, Wing or Yamaha console, with a preview, read-only like everything else.
- **Channel strips** for the headphone mix and the bounces: a light console strip (filters, four-band EQ, compressor, gate) or a full S-Channel strip (Pre, Gate, De-esser, EQ and Compressor in any order, and a limiter) on any track, with factory and user presets, copy and paste. The recording, the device outputs and the console never hear them.

<p align="center"><img alt="The strip editor: an S-Channel strip with the Lead Vocal preset, its EQ curve, module order and gain-reduction meters" src="assets/screenshots/strip.png" width="720"></p>

### Run it from your phone

Walk the room during soundcheck, stand at the monitor desk, or hand the transport to the stage manager. The phone remote is a web page served by the app: no app to install, and it works on any phone on the same network.

<table>
  <tr>
    <td align="center" width="50%"><img alt="Phone remote, Show page: recording status, the current song with its time against the target and ahead/behind, Go for the next song, Marker with rename, Record, Splice and Stop, the click and auto-markers, and a separate tap pad" src="assets/screenshots/phone-show.png" width="330"></td>
    <td align="center" width="50%"><img alt="Phone remote, Playback page: start, previous and next marker, play/pause and loop, add a marker, and the marker list with each section's tempo" src="assets/screenshots/phone-playback.png" width="330"></td>
  </tr>
  <tr>
    <td align="center"><b>Show</b>: record, splice and stop, Go, markers, the setlist with pacing, the click, and a tap pad set apart from every other button.</td>
    <td align="center"><b>Playback</b>: the virtual soundcheck transport, loop, and every marker to jump to, rename or delete.</td>
  </tr>
</table>

- **Clock page**: the Big clock on a phone held sideways, read-only and kept awake, for the drummer or the stage manager. It opens with the PIN or with the share code, which gives no control of the recorder.
- **Connect in seconds**: scan the QR code in *Options → Remote*, which carries the 4-digit PIN. Five wrong PINs lock it for a minute.
- **Show-safe**: stopping a recording needs a 1-second hold, and the tap pad is on its own so a stray tap never hits a button. Taps are timed on the phone, so network lag doesn't change the tempo.
- **OSC** over UDP for TouchOSC, Bitfocus Companion or a show controller: `/osmt/record`, `/osmt/marker "Chorus"`, `/osmt/go` and [many more](docs/CLI.md#remote-control).
- The remote is off until you switch it on, and every remote action is logged with the sender's address.

### Take it to the mix

<p align="center"><img alt="Export for DAW: Reaper or DAWproject" src="assets/screenshots/export-daw.png" width="520"></p>

- **Stems per song**: select a song (double-click between two markers) or export every marker-to-marker section at once. Each folder has one file per track, sample-exact, time stamped at its original position.
- **Export for DAW** writes a **Reaper** project or a **DAWproject** file (Bitwig Studio, Studio One, Cubase, Nuendo and others). Every take is in place on the timeline, with track names, colors, the rough mix (with section mixes as Reaper envelopes), markers, song regions and the tempo map. The audio is referenced, not copied.
- **Pro Tools and Logic**: import the WAVs; they line up by their time stamps.
- The recording folder is plain files (`Audio/T001/Kick In_001.wav` and a readable `session.json`), so you can copy it, archive it or open it anywhere without this app.

### Share the show

![Bounce mix: the whole recording, the selection, one file per song or per section, as MP3, FLAC or WAV, normalized to a loudness target](assets/screenshots/bounce.png)

- **Bounce mix** renders the stereo mix from the recorded files, faster than real time: the whole show, the selection, **one file per song** (named and numbered from the setlist) or per section. It sounds like the playback, section mixes included, with lane mute and solo ignored.
- **MP3, FLAC or WAV**, tagged with the song, show and date. MP3 plays gaplessly in players that read the LAME tag.
- **Normalized** to −16 LUFS by default (−23 to −9), each file with a true-peak limit of −1 dBTP, so every song arrives at the same level.
- **Share to phones**: switch on *Share* and the band scans a QR code to open a Files page with the bounces and show reports, one tap per song or *All* as a zip. The share code only downloads; it opens no command. Nothing is served while recording, and pressing Record cuts off downloads.
- Bounces go into `Exports/` and never overwrite anything or touch a recorded file. Bouncing waits until the recording stops.

## Why Open Soundcheck MT

- **Made for front of house, not a studio.** A DAW can record 64 tracks, but a show needs more than that: you can't stop by accident, splicing doesn't skip a sample, files are named by channel and take, the recording is recovered after a crash, and playback goes back to the console's channel numbers. These are built in here rather than left to a template and good luck.
- **Your files, in open formats.** Broadcast WAV, RF64 and JSON, documented in [`SPEC.md`](SPEC.md). Nothing proprietary sits between you and your recordings.
- **Free, open source, every platform.** GPL-licensed, no account, no license manager, no subscription. The same app on Windows, macOS and Linux.
- **Engineered for zero dropouts.** The audio thread only copies samples into lock-free ring buffers holding at least 2 seconds of audio. It never allocates, locks or touches the disk. Writing, waveforms, the backup copy and level detection all run on other threads. Recording, splicing, playback and export are tested sample by sample against a deterministic test device.
- **The whole show in your pocket.** The phone remote needs no app, no account and no extra hardware: Record, Splice, Go, markers and playback from anywhere in the room.
- **It only reads from your console.** All it ever sends a desk is a fixed list of read queries (names, colors, scene changes, and faders when you grab the mix) and the subscriptions that keep them coming. It never sends a command that changes the console, and it never sends MIDI.

## Documentation

- **[User manual (PDF)](docs/manual/OpenSoundcheckMT-Manual.pdf)**: setup, recording, the virtual soundcheck, export, the remote and troubleshooting, with screenshots.
- **[Command line and remote reference](docs/CLI.md)**: `osmt-cli` records, plays, exports, bounces, writes reports and runs Preflight headless (handy on a rack machine), plus the full OSC list.
- **[Building from source](docs/BUILDING.md)**: Rust workspace, ASIO setup on Windows, release builds and CI.
- **[`SPEC.md`](SPEC.md)**: the full specification and file formats. **[`docs/decisions.md`](docs/decisions.md)**: why things are the way they are.

Found a bug or have a request? [Open an issue](https://github.com/CraftedAudio/open-soundcheck/issues). Please include the log (`osmt.log`, see the manual's troubleshooting chapter).

## License

Copyright © Crafted Audio and contributors.

Open Soundcheck MT is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. See [`LICENSE`](LICENSE).

The code and the app's own assets are GPL-3.0-or-later. Every dependency must have a GPL-3.0-compatible license, which `cargo-deny` checks ([`deny.toml`](deny.toml)). Windows releases include the Steinberg ASIO SDK under its GPLv3 option; ASIO is a trademark and software of Steinberg Media Technologies GmbH. MP3 encoding uses LAME (LGPL-3.0), built into the app; its notice is in `THIRD-PARTY-LICENSES.html` with every release.

The Crafted Audio name and logo are trademarks of Crafted Audio and are **not** licensed under the GPL (an additional term under GPLv3 section 7(e)). The logo files in `assets/brand/crafted-audio/` are all rights reserved. If you distribute a modified version, remove the Crafted Audio branding. See [`TRADEMARKS.md`](TRADEMARKS.md).
