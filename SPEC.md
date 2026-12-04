# Open Soundcheck MT — Project Spec v0.1

Nov 30, 2026

## Overview

Open Soundcheck MT is an open-source, cross-platform multitrack recorder and player for live sound, written in Rust. It records every input channel from a mixing console to its own WAV file during a show, then plays those files back to the console so engineers can do a virtual soundcheck without the band. It is in the same space as Waves Tracks Live, built under the Crafted Audio GitHub.

**Naming**

| Use | Value |
| --- | --- |
| Display name | Open Soundcheck MT |
| GitHub repo | `CraftedAudio/open-soundcheck` |
| Short name (binary, config dir, file extension prefix) | `osmt` |
| Show config file extension | `.osmt` |

Avoid `osc` anywhere in names: it means Open Sound Control in pro audio.

**Goals for v1**

- Record 64+ channels at 48 kHz / 24-bit for 3+ hours with zero dropped samples.
- Play a recorded session back to the same device outputs, sample-aligned.
- One-click workflow at FOH: open app, pick device, arm all, record.
- Never lose audio already captured, even if the app or OS crashes.

**Non-goals for v1**

- No editing, mixing, plugins or effects. It is a recorder/player, not a DAW.
- No video, MIDI or timecode chase.
- No mobile app.

## Use cases

The primary user is a FOH or monitor engineer with a laptop connected to a console over Dante, MADI or USB.

1. **Show capture.** Engineer creates a session, sees every console channel as a track, arms all, records the full show. Drops markers at song starts.
2. **Virtual soundcheck.** Next day, the console's inputs are switched to the laptop's returns. Engineer plays the session back and mixes as if the band were on stage. Loops a song section between two markers.
3. **Archive / post mix.** After the tour stop, the engineer copies the session folder and opens the WAVs directly in any DAW (Reaper, Pro Tools, Logic) with no conversion.
4. **Line check.** Before doors, engineer glances at the meter bridge to confirm every channel has signal and nothing is clipping.

## Functional requirements

IDs are stable so issues, commits and tests can reference them. MVP = must ship in v0.1.

| ID | Area | Requirement | Priority |
| --- | --- | --- | --- |
| FR-01 | Device | List audio devices from the host API (CoreAudio on macOS, ASIO and WASAPI on Windows, ALSA and JACK on Linux). ASIO is required on Windows: every Windows build includes it, ASIO is the default host whenever an ASIO driver is installed, and WASAPI is only a fallback. Works with ASIO drivers such as Dante Virtual Soundcard, RME, Focusrite and console USB drivers; uses one ASIO driver for both inputs and outputs; respects the driver's buffer size and sample rate; offers a button to open the driver's control panel (may need a small addition to cpal's asio-sys). Show channel counts and supported sample rates. | MVP |
| FR-02 | Device | Select one device for both input and output; choose sample rate (44.1/48/96 kHz) and buffer size. Remember the last choice. | MVP |
| FR-03 | Tracks | Session has N mono tracks (FR-19). Each track: stable ID, name, channel number (FR-20), armed, muted, solo, optional color (FR-25). | MVP |
| FR-04 | Tracks | Bulk actions: arm all, disarm all, rename from a pasted list (one name per line, for copying the console's channel list). | MVP |
| FR-18 | Tracks | Pre-name tracks before recording (e.g. Kick, Snare, Vocal 1). Track count and names can be set up offline with no audio device connected, then mapped to inputs when the device is present. Names are used for WAV file names and shown on meters and the timeline. Every track always has a name: new tracks start as Track-01, Track-02 and so on (FR-19), and clearing a name restores its default. Renaming after recording renames the session entry only, not the files. | MVP |
| FR-19 | Tracks | When first setting up a show, the user enters the total number of tracks (1 to 256), independent of the connected device. Any track not already in the config is created automatically, named Track-NN by its position (Track-01, Track-02; three digits when the show has more than 99 tracks) and given the next free channel number. Raising the total later adds only the missing tracks; existing tracks keep their names and channel numbers. Tracks can be removed from the end or by selection. | MVP |
| FR-20 | Routing | Each track has a user-editable channel number (1-based, like console channel numbers) that maps it to that device input for recording and the same-numbered device output for playback. New tracks get numbers in order (track 1 = ch 1, track 2 = ch 2). Changing a number remaps the track, e.g. Kick moves from ch 1 to ch 17 on a different console. Two tracks on the same channel show a warning. | MVP |
| FR-21 | Show config | Track count, names and channel numbers are saved in a reusable show config file (.osmt), separate from the recordings. Workflow: open the config, choose a new recording folder, record. On a different console, only the channel numbers are edited; names and track order stay. Each recording folder stores a snapshot of the config used to make it. | MVP |
| FR-22 | Routing | Device mismatch: if a track's channel number is higher than the device's channel count, the track is shown as unavailable, cannot be armed, and is not recorded or played back. Its channel number stays unchanged in the config, so the track works again on a device with enough channels. The UI shows a count, e.g. 64 of 72 tracks available. | MVP |
| FR-25 | Tracks | Track color. Select one or more tracks (click, Shift-click for a range, Ctrl/Cmd-click to add) and set their color in one action: 16 preset swatches plus a custom color picker, or "no color". The color shows on the track's lane header, waveform and meter-bridge label. Saved in the show config as an optional `"#RRGGBB"`. | MVP |
| FR-26 | Tracks | Lane order. Drag lane headers (one or a selected group) to reorder lanes, e.g. to group similar instruments whose inputs are far apart. Lane order is a view setting only: it never changes a track's number (its position in the show's track list, which sets default names and file-name suffix order), ID, name, channel or files. Saved in the show config as an optional `lane_order` list of track IDs; a reset restores track-number order. New tracks are appended at the end of the lane order. | MVP |
| FR-05 | Record | Record all armed tracks simultaneously to one mono WAV per track, named after the track plus a take number (e.g. Kick In\_001.wav; see Data formats), sample-aligned, 24-bit PCM or 32-bit float. | MVP |
| FR-06 | Record | Record-safe: once recording, stopping requires a confirm (hold or double-click) so a stray click cannot end a show. | MVP |
| FR-07 | Record | Show elapsed time, remaining disk time at the current channel count, and a dropout counter (must stay 0). | MVP |
| FR-23 | Record | Splice: one button (hotkey S) that, while recording, closes every recording track's file and starts a new set of files in a new take folder, e.g. between songs so each song has its own stems, or to keep files small. Same result as stop + record, but gapless: the split happens at one exact sample on all tracks, no samples are lost, and the transport never stops. The next set of files is opened ahead of time so the split causes no disk stall. Not covered by record-safe (FR-06). Optional auto-splice setting: split every N minutes or when files reach N GB (off by default). Each take stores its start sample relative to the first take so takes can be lined up end to end. | MVP |
| FR-08 | Playback | Play back all tracks from the playhead to their assigned outputs, sample-aligned. Mute/solo per track. | MVP |
| FR-09 | Playback | Transport: play, stop, return to start, jump to previous/next marker, loop between two markers or over a timeline selection (FR-24). Space bar toggles play. | MVP |
| FR-10 | Markers | Add a marker at the playhead during record or playback (hotkey M). Rename and delete markers. Markers saved in the session and in each WAV's cue chunk. | MVP |
| FR-11 | Monitoring | Input meter per track (peak with hold, clip indicator) visible at all times, recording or not: in each lane header (FR-12) and in a meter bridge view for line checks (use case 4). Each meter-bridge meter is labeled with the track name and its channel number, for troubleshooting; unavailable tracks (FR-22) are shown as such. | MVP |
| FR-12 | Timeline | Track lanes. Each track is one horizontal lane, like a DAW. On the left, a fixed header shows the track number, name, channel, availability (FR-22), rec-arm, mute, solo, color (FR-25) and an input meter. On the right, the lane shows the track's waveform on a shared timeline, with a marker ruler and a draggable playhead. While recording, waveforms draw live as audio arrives. In playback, the active take's waveforms are shown, and spliced takes line up end to end. Zoom and scroll horizontally; scroll vertically for many tracks; lanes follow the lane order (FR-26). No editing. Waveforms come from the peak cache (see Data formats). | MVP |
| FR-24 | Timeline | Selection: drag across the timeline ruler to highlight a time range covering all tracks; edges can be dragged, snap to markers (toggle), or set at the playhead with hotkeys I (in) and O (out). Double-click between two markers selects that section (e.g. one song). The selection can span splice boundaries, since takes line up end to end (FR-23). Actions on a selection: loop playback (L) and export (FR-16). | MVP |
| FR-13 | Session | New, open, save, save-as. Autosave session metadata every 10 s while recording. Recent show configs and recording folders lists. | MVP |
| FR-14 | Session | Multiple takes per session: each record pass and each splice (FR-23) becomes a new take with its own folder and uniquely numbered files; earlier takes are never overwritten or deleted by the app; every track recording in a take shares that take's number and start sample, including newly armed tracks; user picks which take plays back, and can rename a take (e.g. after the song). | MVP |
| FR-15 | Templates | Folded into FR-21: the show config is the reusable template. | MVP |
| FR-16 | Export | Export the current selection (FR-24) as a new set of stems in a new folder under Exports/, e.g. one folder per song from a recorded show. Folder name defaults to the marker at the selection start (e.g. Song 1), else Export 001; user can edit it. Files are named \<track name>\_\<export name>.wav, one per track that has audio in the range, sample-exact, same format as the source, with the BWF time reference set to the original position so stems still line up in a DAW. Source recordings are never modified. Export runs on a background thread with progress and can run while not recording. Batch option: export every marker-to-marker section at once, one folder each. | MVP |
| FR-17 | Remote | Control transport and markers from another device: over OSC (UDP) and from a simple web page for a phone on the local network. Play, pause, go to start, previous/next marker, loop, add a marker, record, splice, and stop recording with a confirmation; live status back. Off by default; the web page asks for a PIN. Details in "Remote control". | v0.2 |

## Non-functional requirements

Reliability beats features: a recorder that drops one buffer during a show has failed.

| ID | Requirement |
| --- | --- |
| NFR-01 | **Real-time safety.** The audio callback never allocates, locks a mutex, does file or network I/O, or logs. It only copies samples to/from lock-free ring buffers and reads atomics. |
| NFR-02 | **Throughput.** Sustain 128 ch × 96 kHz × 32-bit (about 49 MB/s) to an SSD on a mid-range 2022 laptop. Target 64 ch × 48 kHz for v0.1 acceptance. |
| NFR-03 | **Buffering.** At least 2 s of audio buffered between callback and disk writer, so a slow disk write does not cause a dropout. Any overrun increments the dropout counter and is logged with a timestamp. |
| NFR-04 | **Crash safety.** WAV headers are rewritten with correct sizes every few seconds. If the app dies, every file is playable up to the last header update, and the session can be recovered on next launch. |
| NFR-05 | **Large files.** Files over 4 GB switch to RF64 automatically (a 3-hour 96 kHz 32-bit mono track is about 4.1 GB). |
| NFR-06 | **Platforms.** macOS 12+ (Apple Silicon and Intel), Windows 10/11 x64 (ASIO required, WASAPI fallback), Linux x64 (Ubuntu 22.04+). |
| NFR-07 | **Latency.** Playback output is sample-aligned across all channels. Round-trip latency is whatever the device buffer gives; the app adds none. |
| NFR-08 | **Startup.** App launches and shows meters in under 2 s. No network access required. |
| NFR-09 | **Disk safety.** Warn at 30 min remaining, stop cleanly (closing all files) when disk is nearly full rather than corrupting files. |
| NFR-10 | **Waveforms never affect recording.** Waveform peaks are computed on the disk-writer thread (recording) or a background thread (playback), never in the audio callback. The UI stays at 30 fps or more with 64 tracks recording. |

## Architecture

Four threads, connected only by lock-free ring buffers and atomics on the real-time path. The audio callback does the minimum; everything slow happens on other threads.

&#91;embedded content: engine threads · record and playback paths\]

**Threads**

1. **Audio callback** (owned by cpal). Input: copy the interleaved block into the capture ring, update per-channel peak atomics. Output: pull the interleaved block from the playback ring, apply mute/solo gains read from atomics, write zeros on underrun and count it.
2. **Disk writer.** Pops from the capture ring, de-interleaves, converts to the file sample format, appends to one buffered file per armed track. Rewrites headers every 5 s. Writes marker cue chunks on stop. Also computes waveform peaks for each track, sends them to the UI for live drawing, and appends them to the peak cache (NFR-10).
3. **Disk reader.** For playback, reads ahead from each track's file, interleaves into the playback ring, keeps the ring at least 2 s full. Handles seek and loop by flushing and refilling.
4. **UI / controller.** egui app. Sends commands (Arm, Record, Stop, Seek, AddMarker) to the engine over a channel; reads meters, transport position and counters from atomics at 30 fps, and new waveform peaks from the engine's event channel. Peak files for playback are loaded, or rebuilt if missing, on a background thread.

Dante, MADI and AVB need no special code: Dante Virtual Soundcard, a MADI card or the console's USB interface appears to the OS as an ordinary multichannel device, which cpal opens.

Recording and playback use separate cpal input and output streams. v0.1 runs record or playback, not both at once; simultaneous record + playback with alignment is post-MVP.

**Crates**

| Crate | Purpose |
| --- | --- |
| `cpal` | Cross-platform audio I/O. The `asio` feature is always on for Windows builds (required); `jack` on Linux is optional. ASIO builds need LLVM/Clang (`LIBCLANG_PATH`) and the Steinberg ASIO SDK, found via `CPAL_ASIO_DIR` or downloaded by the asio-sys build script. |
| `rtrb` | Wait-free single-producer single-consumer ring buffers for audio between threads. |
| `crossbeam-channel` | Command and event messages on the non-real-time side. |
| `eframe` / `egui` | GUI. Immediate mode suits meters and a transport that redraw constantly. |
| `serde`, `serde_json` | Session file. |
| `rfd` | Native open/save dialogs. |
| `directories` | Per-OS config and recent-sessions paths. |
| `fs4` or `sysinfo` | Free disk space for the remaining-time display. |
| `tracing`, `tracing-subscriber` | Logging (never from the audio callback). |
| `thiserror`, `anyhow` | Errors in libraries and the app. |
| `assert_no_alloc` | Tests and debug builds: panic if the audio callback allocates. |
| `hound` | Tests only, to check that our WAV files read correctly in a third-party parser. |
| `rosc` | v0.2 remote: OSC message encoding and decoding (MIT/Apache-2.0). |
| `tiny_http` | v0.2 remote: the phone page's small HTTP server, no async runtime (MIT/Apache-2.0). |
| `qrcode` | v0.2 remote: QR code of the phone address in Options (MIT/Apache-2.0). |
| `if-addrs` | v0.2 remote: list the computer's IPv4 addresses for the phone link (MIT/BSD-3-Clause). |

WAV/RF64/BWF writing and reading is our own small crate (`osmt-wav`), because we need RF64, cue chunks and periodic header rewrites.

The v0.2 remote is a sixth crate, `osmt-remote`: the command and status model and the OSC and web servers. It has no audio or GUI dependencies; the app connects it to its controller.

## Data formats

Two kinds of file: a reusable **show config** (tracks, names, channel numbers) and a **recording folder** per show that anyone can open in a DAW. One show config can drive many recording folders (FR-21).

**Folder layout**

```
Shows/
  MyTour.osmt                  # show config: track count, names, channel numbers (reusable)

Recordings/
  2026-12-05_Seattle/          # recording folder, chosen each time you record
    session.json               # snapshot of the show config + device, takes, markers
    Audio/
      T001/                    # take 1 (e.g. song 1)
        Kick In_001.wav
        Vocal Mic_001.wav
        ...
      T002/                    # take 2, after a splice or stop + record
        Kick In_002.wav
        Vocal Mic_002.wav
        ...
    Exports/
      Song 1/                  # FR-16 export of a timeline selection
        Kick In_Song 1.wav
        Vocal Mic_Song 1.wav
    Peaks/                     # waveform peak cache (FR-12); safe to delete, rebuilt from the WAVs
      T001/
        Kick In_001.peaks
    Recovery/
      session.autosave.json    # written every 10 s while recording
```

**File names are the track name plus a take number**, so every file in a recording folder is unique and nothing is ever overwritten: `<track name>_<take>.wav`. Vocal Mic records to `Vocal Mic_001.wav`; after a splice, or a stop and a new record, it records to `Vocal Mic_002.wav`, and `Vocal Mic_001.wav` is kept. Rules:

- Every record start and every splice (FR-23) creates the next take. Take numbers are three digits, start at 001 per recording folder, only go up, and are never reused, even if a take's files are deleted outside the app. The take number belongs to the whole recording, not to a track: every track armed for a take gets the same number, including tracks that have never recorded before. Example: Kick and Snare record takes 001 and 002; then Vocal and Bass are armed too, and all four record take 003 (Vocal and Bass simply have no 001 or 002 files). This keeps each take's stems together when imported into a DAW.
- Stopping never deletes, truncates or reopens earlier takes. The app never opens an existing WAV for writing.
- Before creating a take's files, the writer checks none of them exist; if any do (e.g. copied in by hand), it moves to the next take number until all files are new.
- Each take also gets its own folder (`Audio/T001/`) so a song's stems sit together, but names stay unique even if every file is copied into one folder.
- Characters illegal on any OS (`/ \ : * ? " < > |`) become `-`; leading/trailing spaces and dots are trimmed.
- Two tracks with the same name get a suffix before the take number: `Vocal_001.wav`, `Vocal 2_001.wav`.
- An empty name falls back to the default track name from FR-18 (e.g. `Track-07_001.wav`).
- The track name and take number are also written into the WAV's BWF `bext` description so they survive if the file is renamed.

**Audio files**

- Mono, one file per track per take, PCM 24-bit (default) or IEEE float 32-bit.
- RIFF/WAVE with a `bext` chunk (BWF: origination date/time, time reference in samples) so DAWs place files at the same start.
- ` cue  ` + `LIST/adtl` chunks carry the session markers.
- Switch to RF64 (`ds64` chunk) when a file passes 4 GB. Reserve a `JUNK` chunk at file creation so the switch is an in-place header rewrite.

**Show config (`.osmt`, v1)**. Track `id` is stable for the life of the config, so renaming or renumbering a track never loses its identity. `channel` is 1-based.

```json
{
  "format": "osmt-show",
  "version": 1,
  "name": "MyTour",
  "sample_rate": 48000,
  "sample_format": "pcm24",
  "tracks": [
    { "id": 1, "name": "Kick In",   "channel": 1,  "armed": true },
    { "id": 2, "name": "Kick Out",  "channel": 2,  "armed": true },
    { "id": 3, "name": "Snare Top", "channel": 5,  "armed": true },
    { "id": 4, "name": "Vocal 1",   "channel": 33, "armed": true }
  ],
  "last_recording_folder": "/path/to/Recordings/2026-12-05_Seattle"
}
```

The track count is the length of `tracks`. If the device has 32 channels, Vocal 1 (channel 33) is unavailable and skipped (FR-22), but its `channel` stays 33 in the file.

Optional fields (omitted when unset, so files without them stay valid v1):

- Per track, `"color": "#E5484D"` (FR-25). Missing means no color.
- At top level, `"lane_order": [4, 1, 2, 3]`: the track IDs in lane display order (FR-26). Missing means track-number order. IDs not listed (e.g. new tracks) are shown at the end in track order; IDs of removed tracks are ignored. The order of `tracks` itself is the track numbering and is never changed by reordering lanes.

**Waveform peak cache (`Peaks/`)**. One `.peaks` file per WAV, at `Peaks/T###/<wav name>.peaks`, holding min/max peaks at a few zoom levels (e.g. one min/max pair per 1,024 and per 16,384 samples, 16-bit each; about 0.7 MB per track-hour at 48 kHz). The format is private to osmt and starts with a magic string and a version. The cache is never the only copy of anything: a missing, outdated, partial (e.g. after a crash) or invalid peak file is rebuilt from its WAV in the background, and the app may delete it at any time. Peak files are written while recording (FR-12, NFR-10) and are not part of the audio a DAW needs (use case 3).

**Recording session (`session.json`, v1)**

```json
{
  "format": "osmt-session",
  "version": 1,
  "show": { "...": "full copy of the show config at record time" },
  "device": { "host": "CoreAudio", "name": "Dante Virtual Soundcard", "channels": 64 },
  "takes": [
    { "id": 1, "started_at": "2026-12-05T20:01:13Z", "start_sample": 0, "length_samples": 0,
      "folder": "Audio/T001", "spliced": false,
      "files": [ { "track_id": 1, "file": "Kick In_001.wav" } ] }
  ],
  "active_take": 1,
  "markers": [
    { "id": 1, "take": 1, "position_samples": 480000, "name": "Song 1" }
  ]
}
```

Playback maps files to tracks by `track_id`, then routes each track to its **current** channel number, so a show recorded on one console can be played back into another after renumbering.

Both files carry a required `version`; the loader refuses versions newer than it knows and migrates older ones.

## Remote control (FR-17, v0.2)

A phone or an OSC controller (TouchOSC, Bitfocus Companion, a console's OSC output) can run the transport and add markers, so the engineer can work from the stage or the monitor desk. Everything else (mute, solo, arming, track and show settings, recording folders, export) stays at the computer.

**Scope.** Commands go through the same controller as the app's buttons and hotkeys and follow the same rules:

| Action | OSC address | Phone page |
| --- | --- | --- |
| Play, pause, toggle | `/osmt/play`, `/osmt/pause`, `/osmt/toggle` | Play/Pause button |
| Go to start | `/osmt/start` | button |
| Previous / next marker | `/osmt/marker/prev`, `/osmt/marker/next` | buttons |
| Loop on/off (selection, else the section around the playhead) | `/osmt/loop` | button |
| Add a marker at the playhead or record position, optional name | `/osmt/marker` with an optional string | button and name field |
| Record | `/osmt/record` | button |
| Splice | `/osmt/splice` | button |
| Stop recording | `/osmt/record/stop` with int or float `1` | Stop held for 1 s |
| Status | `/osmt/status` (one reply), `/osmt/subscribe` (updates for 60 s, renewed by sending it again) | updates about 4 times a second |

**Record-safe stop.** As at the desk, stopping a recording needs a confirmation: on the phone, Stop must be held for 1 s (a tap does nothing); over OSC, `/osmt/record/stop` without the argument `1` is ignored and answered with a status message saying so. Record and splice need no confirmation: they never lose audio. Stopping playback needs none either.

**Button releases.** Many OSC buttons send `1` when pressed and `0` when released. A message whose only argument is `0` (or false) is therefore a release and is ignored, so each press runs its command once; `/osmt/record/stop 0` gets no warning reply either.

**Status** (OSC replies under `/osmt/status/...`, JSON for the web page): mode (stopped, playing, recording), position in seconds, current take, recording time, disk time left, dropout count, loop on/off, the show name, the markers (name and time), and a short message when the app refused a remote command (e.g. "Record refused: arm at least one available track."), shown on the phone for a few seconds and sent over OSC as `/osmt/status/message`.

**Network and safety.**
- The remote is off by default and opens no port until it is switched on in Options (NFR-08). The setting is remembered.
- When on, it listens on all IPv4 interfaces: OSC on UDP port 9010, the web page on TCP port 8010 (both changeable).
- The web page and its API need a 4-digit PIN, generated when the remote is first switched on and shown in Options (changeable). After 5 wrong PINs from one address, that address is refused for 60 s.
- OSC has no authentication: anyone on the network who knows the port can send commands. Options says so next to the switch.
- Options shows the phone address (e.g. `http://192.168.1.20:8010`) as text and as a QR code; the status bar shows that the remote is on. When the computer is on several networks, Options lists its addresses and the user picks the phone's network.
- Remote actions are logged in the app's messages with the sender's address.
- The audio callback and the disk writer are not involved (NFR-01); the servers run on their own threads.
- The page is built into the program (one HTML file with its script and styles), needs no internet access and works in current Safari and Chrome on a phone.
- v0.2 has the remote in the app only, not in `osmt-cli`.

## Repo, license and tooling

A Cargo workspace keeps the real-time engine separate from the GUI, so the engine can be tested headless.

```
open-soundcheck/
  Cargo.toml                 # [workspace]
  CLAUDE.md                  # rules for Claude Code (below)
  SPEC.md                    # this document, exported as Markdown
  LICENSE                    # GPL-3.0-or-later
  TRADEMARKS.md              # Crafted Audio name and logo: not GPL
  README.md
  crates/
    osmt-core/               # session model, serde, track/marker types, no audio deps
    osmt-wav/                # WAV / BWF / RF64 writer + reader
    osmt-engine/             # cpal devices, ring buffers, writer/reader threads, transport
    osmt-cli/                # headless binary: list devices, record N ch to a folder, play back
    osmt-app/                # eframe GUI binary "Open Soundcheck MT"
  .github/workflows/ci.yml
```

**License:** the project is GPL-3.0-or-later, so it and any distributed fork stay open source. The one exception is the Crafted Audio name and logo: they are trademarks, not licensed under the GPL (GPLv3 section 7(e)), and the logo files are all rights reserved (`TRADEMARKS.md`). This also covers the ASIO requirement (FR-01): Steinberg's open-source option for the ASIO SDK is GPLv3. Every source file starts with `// SPDX-License-Identifier: GPL-3.0-or-later`. Windows releases include the ASIO SDK license notice and follow Steinberg's usage guidelines if the ASIO name or logo is shown.

**Toolchain:** stable Rust, edition 2021, `rustfmt` and `clippy -D warnings` required to pass. `cargo-deny` checks that every dependency's license is GPL-3.0-compatible.

**CI (GitHub Actions):** build + test on macos-latest, windows-latest, ubuntu-latest. Linux job installs `libasound2-dev` and `libjack-jackd2-dev`. The Windows job always builds with ASIO: it installs LLVM, provides the ASIO SDK through CPAL\_ASIO\_DIR, and fails if the ASIO host is missing from the build.

**Suggested CLAUDE.md rules**

- Read SPEC.md before starting a task; reference FR/NFR IDs in commit messages.
- Nothing in the audio callback may allocate, lock, log or touch files (NFR-01). Use `rtrb` and atomics only.
- `osmt-core` and `osmt-wav` must not depend on `cpal` or `egui`.
- Every feature lands with tests; `osmt-wav` output must round-trip through `hound`.
- Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test --workspace` before saying a task is done.

## Milestones and build order

Build bottom-up: file format, then headless engine, then GUI. Hand Claude Code one step at a time; each ends with its acceptance check passing.

1. **Scaffold.** Workspace, five crates, licenses, README, CLAUDE.md, CI green on all three OSes with placeholder tests.
   - Done when: `cargo test --workspace` passes in CI.
2. **osmt-wav writer.** Mono WAV writer (pcm24, f32), BWF `bext`, reserved `JUNK`, periodic header rewrite, RF64 switch, cue markers.
   - Done when: unit tests write files that `hound` reads back sample-exact; a simulated >4 GB file (sparse or mocked) produces a valid `ds64`; a file killed mid-write is readable up to the last header update.
3. **osmt-core session model.** Types, serde JSON v1, file-name sanitizing, folder creation.
   - Done when: round-trip tests for the example show config and session JSON in this spec, plus tests for the FR-22 device-mismatch rules and for shared take numbers when tracks are armed between takes.
4. **Engine: devices + meters.** List devices/hosts, open an input stream, peak meters via atomics. `osmt-cli devices` and `osmt-cli meter`.
   - Done when: meters move with real input, including through an ASIO driver on Windows; `assert_no_alloc` is active in the callback in debug builds.
5. **Engine: record.** Capture ring → disk writer thread → one file per armed track. Dropout counter. Waveform peaks computed by the writer, sent as engine events and written to the peak cache (FR-12, NFR-10). `osmt-cli record --channels 64 --out ./test`.
   - Done when: 64 ch × 48 kHz for 30 min on a laptop SSD with 0 dropouts, including 10 splices with no samples lost at any boundary; files line up sample-exact in a DAW; peak files match peaks rebuilt from the WAVs.
6. **Engine: playback.** Disk reader thread → playback ring → output stream. Seek, loop, mute/solo. Load peak files, rebuilding missing or invalid ones in the background. `osmt-cli play`.
   - Done when: a recorded session plays back to the matching outputs; a loopback test (output wired to input) shows no channel offset.
7. **GUI v0.1.** eframe app: device picker, track lanes with live waveforms (FR-12), lane headers with number/name/channel/arm/mute/solo/color/meter, multi-select, track colors (FR-25), lane reordering (FR-26), meter bridge labeled with track name and channel (FR-11), transport, record-safe stop, markers, disk time remaining, session new/open/save, autosave and crash recovery.
   - Done when: the use cases 1, 2 and 4 work end to end without the CLI.
8. **Selection + export.** Timeline selection (FR-24): drag on the ruler, drag edges, snap to markers, I/O at the playhead, double-click between markers; loop the selection (L). Export the selection to stems (FR-16) on a background thread with progress, plus batch export of every marker-to-marker section.
   - Done when: on the fake device, an export spanning a splice boundary is sample-exact against the source, with the BWF time reference at the original position; batch export makes one folder per section; source recordings are unchanged and no existing file is overwritten; a selection loop is sample-continuous.
9. **Release v0.1.** First, enable ASIO in every Windows build and CI (FR-01), and the human confirms meters, record and playback through an ASIO driver (deferred here from Milestone 4). Then: signed/notarized macOS build, Windows zip, Linux AppImage via GitHub Releases. First real-show test.

**v0.2: remote control (FR-17)**

10. **osmt-remote: commands and OSC.** New crate `osmt-remote` (no audio or GUI dependencies): remote command and status types, OSC server on UDP (`rosc`) with replies and subscriptions, record-safe stop rule.
   - Done when: tests over a loopback UDP socket map every OSC address to its command, ignore malformed messages and `/osmt/record/stop` without `1`, and deliver status replies and subscription updates.
11. **Web remote.** HTTP server (`tiny_http`) serving the built-in phone page plus a JSON status and command API; PIN check with the 5-tries lockout.
   - Done when: tests over local TCP show the page loads, a wrong or missing PIN is refused and locked out after 5 tries, and every button's command arrives.
12. **Remote in the app.** Options → Remote (on/off, ports, PIN, phone address and QR code), status-bar indicator, remote commands routed through the controller, remote actions logged; manual chapter and README.
   - Done when: controller tests on the fake device record, splice, add markers, refuse an unconfirmed stop and play back via remote commands; the human confirms with a phone and an OSC app on real hardware.
13. **Release v0.2.** Version 0.2.0, release candidate, human checks, draft release from the Release workflow.

## Roadmap and open questions

**v0.2:** OSC and phone remote (FR-17, "Remote control"; milestones 10 to 13). (The original v0.2 goals, selection and export, shipped in v0.1.)

**After v0.1, not yet planned:** simultaneous record + playback, redundant recording to a second drive, per-track playback gain trims, console channel-name import (e.g. from Yamaha, DiGiCo, Allen & Heath show files).

**Open questions**

- [ ] Default sample format: 24-bit PCM (smaller files, what most DAWs expect) or 32-bit float (no clipping risk)?
- [ ] Is 128 channels the right ceiling for v1, or do we need 256 for large MADI rigs?
- [ ] Contributions: require a DCO sign-off (a Signed-off-by line on each commit) from outside contributors?
- [ ] Do we need record + playback at the same time in v0.1 (e.g. recording a virtual soundcheck pass)?
- [ ] Code-signing: Apple Developer ID and a Windows certificate under Crafted Audio?
