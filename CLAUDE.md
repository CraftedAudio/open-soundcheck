# CLAUDE.md — Open Soundcheck MT

Instructions for Claude Code working in this repository. Read this file and `SPEC.md` before every task.

## What we are building

**Open Soundcheck MT** (short name `osmt`) is an open-source, cross-platform multitrack recorder and player for live sound, written in Rust. It records every console channel to its own WAV file during a show and plays them back to the console for a virtual soundcheck. Think Waves Tracks Live, open source.

- Repo: `CraftedAudio/open-soundcheck`
- License: GPL-3.0-or-later, except the Crafted Audio name and logo (trademarks, not GPL; see `TRADEMARKS.md`)
- Platforms: macOS 12+ (Apple Silicon + Intel), Windows 10/11 x64 (ASIO required), Linux x64

`SPEC.md` is the source of truth. Requirements have stable IDs (`FR-xx`, `NFR-xx`). If this file and `SPEC.md` disagree, or the spec is ambiguous, **stop and ask** rather than guess.

## How to work

1. Work on **one milestone at a time** (list below). Do not start the next milestone until the human says so.
2. At the start of a milestone, post a short plan: files you will create or change, public types/functions, tests you will write. Wait for a go-ahead if the plan changes anything in `SPEC.md`.
3. Implement in small commits. Every commit message references requirement IDs, e.g. `osmt-wav: RF64 switch at 4 GB (NFR-05)`.
4. Before saying a task is done, all of these must pass:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
5. Never edit `SPEC.md` on your own. If you find a gap or contradiction, propose the change and wait. Record decisions the human makes in `docs/decisions.md` (date, decision, reason).
6. You cannot test with real audio hardware. Use the fake device (see Testing) for everything automated, and list any hardware checks the human must run at the end of each milestone.

## Workspace layout and crate boundaries

```
open-soundcheck/
  Cargo.toml            # [workspace]
  CLAUDE.md
  SPEC.md
  LICENSE               # GPL-3.0-or-later
  README.md
  docs/decisions.md
  crates/
    osmt-core/          # show config + session model, serde, naming/take rules. No audio deps.
    osmt-wav/           # WAV / BWF / RF64 writer + reader. No audio deps.
    osmt-engine/        # cpal devices, ring buffers, writer/reader threads, transport, fake device
    osmt-cli/           # headless binary: devices, meter, record, play
    osmt-app/           # eframe/egui GUI binary "Open Soundcheck MT"
    osmt-remote/        # v0.2: OSC + phone web remote (commands, status, servers). No audio/GUI deps.
    osmt-console/       # v0.3: console names (CSV, X32/M32, Wing, Yamaha), scene recalls. No audio/GUI deps.
  .github/workflows/ci.yml
```

- `osmt-core` and `osmt-wav` must **not** depend on `cpal`, `egui` or any audio/GUI crate.
- `osmt-engine` must not depend on `egui`.
- `osmt-remote` must not depend on `cpal`, `egui` or `osmt-engine`; the app connects it to its controller. Remote commands go through the same controller methods as the app's buttons.
- `osmt-console` has the same boundaries as `osmt-remote`. It only ever sends the read queries and subscription renewals on its fixed list: never a command that changes the console (FR-28). For Allen & Heath (v0.4) that list is Get Channel Name and Get Channel Colour. v0.6 adds, for the mix grab (FR-41) only, the fader, mute/on and pan reads listed in SPEC "Console connection" for X32/M32, Wing and Yamaha; no Allen & Heath level queries without asking. v0.7.1 adds, for the Wing only, the USB-output, channel-input and User Signal routing reads listed in SPEC "Console channel per track"; v0.7.2 adds the Wing channel-link and input-source name and color reads listed there. v0.9 adds, for the X32/M32 only, the routing-switch, input/playback/card block, User In/Out, output source and channel source reads listed there (approved 2026-12-14).
- `osmt-app` and `osmt-cli` talk to the engine only through its public command/event API.
- v0.5: MIDI input (FR-36) lives in `osmt-remote` (with `midir`, behind a trait so tests use a simulated source) and is read-only: it never sends MIDI.
- v0.9: `breakers_dsp` (VST_Craft, git dependency pinned to a tag) is used only by `osmt-engine`. `osmt-core` holds the strip settings and presets without it.

## Non-negotiable rules

Breaking any of these is a bug, even if tests pass.

### Real-time safety (NFR-01)
- The audio callback never allocates, locks a mutex, does file/network I/O, logs, or blocks.
- It only copies samples to/from `rtrb` ring buffers and reads/writes atomics.
- Enable `assert_no_alloc` around the callback in debug builds and tests.
- Ring buffers hold at least 2 s of audio (NFR-03). Overruns/underruns increment a dropout counter; they are logged from a non-RT thread.
- v0.3: the callback may mix tied-segment starts and click buffers prepared ahead in memory by other threads (copying and arithmetic only). Decoding, resampling and media reads never run on the audio thread, and a play-track underrun never affects recording (NFR-11).

### Never lose or overwrite audio
- The app **never opens an existing WAV for writing** and never deletes or truncates a recording.
- Stopping, splicing or crashing must leave every file playable. Rewrite WAV headers with correct sizes every 5 s (NFR-04); autosave session metadata every 10 s while recording.
- Switch to RF64 automatically past 4 GB; reserve a `JUNK` chunk at file creation (NFR-05).
- Low disk: warn at 30 min remaining; stop cleanly before the disk is full (NFR-09).
- v0.4 backup copy (FR-32): written by its own thread from its own ring; a slow, full or failed backup drive stops only the backup, never the main recording, and never causes a dropout. Take numbers are checked in both copies.

### Tracks and channel mapping (FR-03, FR-18–FR-22)
- A show has N tracks (1–256), set by the user, independent of the connected device.
- Each track has a stable `id`, a `name` and a 1-based `channel` number. The channel number maps the track to that device input for recording and the same-numbered output for playback.
- New tracks get default names `Track-01`, `Track-02`… (three digits if the show has more than 99 tracks) and the next free channel number. Every track always has a name; clearing a name restores its default.
- Raising the track count adds only the missing tracks; existing names and channels never change.
- Two tracks on the same channel: allowed, but show a warning.
- If a track's channel is higher than the device's channel count, the track is **unavailable**: it cannot be armed and is not recorded or played back. Its `channel` value is left unchanged in the config (FR-22).
- A track's **number** is its position in the show's `tracks` list. **Lane order** (FR-26) is a separate, optional `lane_order` list of track IDs: reordering lanes never changes track numbers, IDs, names, channels or file names.
- Tracks may have an optional `"#RRGGBB"` color (FR-25), set for one or a selected group (16 presets + custom).
- v0.3: a track's `mode` is `record` (default) or `play` (FR-31). Play tracks are never armed or recorded; they output segments (and the click) to their channel. What play tracks send is not recorded.

### v0.3 markers, setlist and play tracks (FR-27–FR-31)
- Show config and session are format **version 2** from Milestone 14; v1 files load and migrate. v2 fields may change until v0.3 ships.
- Every marker has a `source` (manual, remote, auto, console, go). Auto-markers are detected from levels measured on the disk writer, with the state machine in `osmt-core`. Retroactive markers in an already closed take go in `session.json` only: never reopen a finished WAV to add a cue.
- Media for play tracks is converted once into the show's media folder (`<show> Media/`); the original file is never changed and no media file is overwritten.
- Playback places segments from their current positions (fixed: from each recording run's start; tied: song start markers + offset); nothing about where they played is stored. A locked play track blocks hand edits of its segments, never automatic tied starts.

### v0.5 trims, pre-roll, marker edits, tempo and DAW export (FR-10, FR-30, FR-34–FR-37)
- Formats stay version 2; v0.5 only adds optional fields (`trim_db`, `invert`, `pre_roll_s`, marker `bpm`/`time_sig`/`via`, take `pre_roll_samples`). Never add a marker `source` value: 0.4 refuses unknown ones, so MIDI markers are `"source": "remote"` (or `"go"`) with `"via": "midi"`.
- Trims and polarity are plain arithmetic in the callback; they never change recorded files, exported stems or any file.
- Pre-roll audio is kept by the disk writer, never the audio callback; only the first take of a recording is pre-rolled, never a splice; memory stays under 1 GiB.
- While recording, marker renames, deletes and tempo edits go through the disk writer (it owns the session). A closed take's WAV is never reopened: its markers change in `session.json` only.
- Tapping never places a marker and never changes a stored tempo by itself, except to fill a section marker that has no BPM.
- DAW export references audio by relative path, never copies or modifies sources, never overwrites a file, writes only in `Exports/`.

### v0.6 mixer and stereo mix (FR-34, FR-37–FR-41)
- Formats stay version 2; v0.6 only adds optional fields (track `mix`, `section_mixes`, `stereo_mix`, song and marker `mix`). A play track's `trim_db` is its **send level**; a record track's `trim_db` is dropped on load and `invert` migrates to `mix.invert`.
- The mix (level, pan, mute, polarity) feeds **only** the stereo mix. Record tracks always play to the device outputs at unity; play tracks at their send level. The send level is never grabbed from a console and never part of a section mix.
- Lane M/S are listening switches for the output that is playing; the mix mute affects the stereo mix only.
- The callbacks may compute the stereo mix (gains from atomics, a section gain schedule prepared ahead), arithmetic only, and push it to a ring without waiting. Drift/rate correction (`rubato`) and the stereo device's stream run elsewhere. A failing stereo device stops only the stereo mix: recorded files, printed tracks and device outputs are identical with it on or off (NFR-12).
- The live stereo mix is never recorded or written to any file (v0.7 bounces render it offline from the recorded files, see below). While recording, the stereo switch never mutes the device outputs.
- Section-mix edits while recording go through the disk writer into `session.json` only; never reopen a WAV. Nothing is copied back to the setlist except by Save to song.

### v0.7 bounce, sharing and show report (FR-42–FR-44, NFR-13)
- Formats stay version 2; v0.7 only adds the optional take-file `stats`.
- A bounce is rendered **offline** from the recorded files and play-track segments on a background thread, using the stereo mix's own gain, pan, section and ramp code; never through a device or callback, never while recording. Lane M/S are ignored; the click only with Include the click.
- Bounces write only in `Exports/`, as `<name>.part` renamed when complete; Cancel removes only its own unfinished `.part`. Never overwrite, never change a source.
- The Big clock (FR-47), in the app window and on the phone's Clock page, only shows state; it never sends or changes anything. Later features add their lines to it (v0.8: preflight, schedule).
- Level statistics (peak, sum of squares, clipped runs, signal) are kept by the disk writer, never the callback; the report is written after the recording stops, into `Reports/`.
- The Files page uses its own download-only share code, which opens no command; besides the Files page it opens only the read-only Clock page (FR-47). It serves only files from the app's own list, by index, never a path from the request; never `.part` files; refused while recording, and Record cuts off downloads.

### v0.8 preflight and scheduled recording (FR-45, FR-46, NFR-14)
- Formats stay version 2; v0.8 only adds the optional show `schedule` and `preflight_listen_s`.
- Preflight never runs while recording and never blocks Record. Its disk test writes only its own temporary file in `Recovery/` and removes it; it never touches `Audio/`. Its report goes into `Reports/`.
- The scheduler is a state machine in `osmt-core` driven by a clock it is given, so tests use a simulated clock. A scheduled start goes through the same Record as the button. A scheduled stop ends only a recording the schedule started, only after its stop time and full silence period; a person's start or stop always wins.
- Keeping the computer awake goes through a crate (no `unsafe` outside the engine's audio boundary).

### v0.9 channel strips (FR-48, NFR-15)
- Formats stay version 2; v0.9 only adds the optional track `mix.strip`, in osmt's own field names (never VST_Craft plugin state).
- Strips (Off, Light = `breakers_dsp::console::ChannelStrip` with `analog = false` always, S-Channel = `breakers_dsp::session::Channel` as is) process **only the stereo mix and bounces**: never the device outputs, a play track's send level, recorded or printed files, DAW exports or the console. Base mix only, never in section mixes or a console grab.
- Strips run on the stereo mix's thread (and its workers) and the bounce thread, **never in an audio callback**; the callbacks only copy per-track samples into rings without waiting. Overload drops stereo-mix frames only, counted; recording and device outputs are sample-identical with strips on, off or overloaded.
- While any track uses S-Channel, the others are delayed by its latency in the stereo mix; bounces compensate exactly so markers, song files and section switches stay on their samples.
- Factory presets are osmt's own copy, converted once from VST_Craft v0.2.0 into `osmt-core`. Never change VST_Craft for osmt.

### Waveforms (FR-12, NFR-10)
- Peaks are computed on the disk-writer thread (recording) or a background thread (playback), **never in the audio callback**.
- Peak files in `Peaks/T###/<wav name>.peaks` are a cache: never the only copy of anything, rebuilt from the WAV when missing, outdated, partial or invalid.

### Show config vs recording folder (FR-21)
- The **show config** (`.osmt`, JSON, `"format": "osmt-show"`) holds the track count, names and channel numbers. It is reusable: open it, pick a new recording folder, record.
- A **recording folder** holds `session.json` (`"format": "osmt-session"`, with a full snapshot of the show config used), `Audio/T###/` take folders, `Exports/`, `Reports/` (v0.7) and `Recovery/`.
- Playback maps files to tracks by `track_id`, then routes to each track's **current** channel number.
- Both files carry a required `version`. Refuse unknown newer versions; migrate older ones.

### Takes, splice and file names (FR-05, FR-14, FR-23)
- Every record start and every **Splice** creates a new take. Take numbers are three digits, start at `001` per recording folder, only go up, and are never reused.
- The take number belongs to the **whole recording**, not to a track. Every track armed for a take uses that take's number and start sample, including tracks that never recorded before. Example: Kick and Snare record takes 001 and 002; then Vocal and Bass are armed; all four record take 003.
- File name: `<track name>_<take>.wav`, e.g. `Vocal Mic_003.wav`, inside `Audio/T003/`.
  - Replace characters illegal on any OS (`/ \ : * ? " < > |`) with `-`; trim leading/trailing spaces and dots.
  - Duplicate track names get a suffix before the take number: `Vocal_001.wav`, `Vocal 2_001.wav`.
  - Before creating a take's files, check none exist; if any do, move to the next take number until all files are new.
  - Write the track name and take number into the BWF `bext` description.
- Splice is gapless: the split happens at one exact sample on all tracks, no samples are lost, and the transport keeps running. Pre-open the next take's files so the split never stalls the writer. Splice is not behind the record-safe confirm. Each take stores `start_sample` relative to the first take.
- Optional auto-splice every N minutes or N GB (off by default).

### Audio file format
- Mono, one file per track per take. 24-bit PCM (default) or 32-bit float.
- BWF `bext` chunk with time reference in samples so DAWs line files up.
- Markers in `cue ` + `LIST/adtl` chunks and in `session.json`.

### ASIO (FR-01)
- ASIO is **required** on Windows. Every Windows build enables cpal's `asio` feature. ASIO is the default host when an ASIO driver is installed; WASAPI is a fallback.
- One ASIO driver is used for both inputs and outputs. Respect the driver's buffer size and sample rate.
- Build needs LLVM/Clang (`LIBCLANG_PATH`) and the Steinberg ASIO SDK (`CPAL_ASIO_DIR`, or the asio-sys build script downloads it).
- Windows CI must fail if the ASIO host is missing from the build.

### License
- Every source file starts with `// SPDX-License-Identifier: GPL-3.0-or-later`.
- The Crafted Audio name and logo are not GPL (`TRADEMARKS.md`). Keep them in `crates/osmt-app/src/brand.rs`, the `build.rs` `CompanyName` and `assets/brand/`; never build the logo files in `assets/brand/crafted-audio/` into the program.
- `cargo-deny` must confirm every dependency's license is GPL-3.0-compatible. Ask before adding a dependency with an unusual license.

## Coding standards

- Stable Rust, edition 2021. No `unsafe` outside the engine's audio boundary, and every `unsafe` block gets a `// SAFETY:` comment.
- Libraries use `thiserror` error types; binaries may use `anyhow`. No `unwrap()`/`expect()` outside tests and `main` setup, except on invariants with a comment explaining why they hold.
- Logging with `tracing`, never from the audio callback.
- Paths: use `std::path` / `directories`; never hard-code separators or user paths.
- Keep public APIs small and documented (`///` on every public item).
- Preferred crates (from SPEC): `cpal`, `rtrb`, `crossbeam-channel`, `eframe`/`egui`, `serde`/`serde_json`, `rfd`, `directories`, `fs4` or `sysinfo`, `tracing`, `thiserror`, `anyhow`, `assert_no_alloc`; `hound` in tests only; for the v0.2 remote `rosc`, `tiny_http`, `qrcode`, `if-addrs` (approved 2026-12-04); for v0.3 play tracks `symphonia` (MPL-2.0) and `rubato` (approved 2026-12-04); for v0.5 `midir` (MIDI input) and `zip` (DAWproject) (approved 2026-12-06); for v0.7 bounces `mp3lame-encoder` (LAME, LGPL-3.0, builds C), `flacenc` (Apache-2.0) and `ebur128` (MIT) (approved 2026-12-09); `chrono` (MIT OR Apache-2.0, local time for bounce names and tags, and the v0.8 scheduler; approved 2026-12-09). For v0.8, `sysinfo` (MIT, drives and free memory), `keepawake` (MIT, keep the computer awake) and `starship-battery` (ISC, on-battery check) (approved 2026-12-12); `ctrlc` (MIT OR Apache-2.0) in `osmt-cli` only, so Ctrl+C while recording only reminds to type `stop` (approved 2026-12-13). For v0.9, `breakers_dsp` from `github.com/CraftedAudio/VST_Craft` (MIT OR Apache-2.0) as a git dependency pinned to tag `v0.2.0`, in `osmt-engine` only, the one git source `cargo-deny` allows (approved 2026-12-14). Ask before adding others.

## Testing

- **Fake device.** `osmt-engine` provides a test audio backend (behind a `fake-device` cargo feature, on in tests) that generates deterministic multichannel signals (e.g. channel N carries a sample counter or a sine at N × 100 Hz) and can run faster than real time. Use it to test record, splice, playback and channel mapping without hardware.
- `osmt-wav` output must round-trip sample-exact through `hound`.
- Required test cases, at minimum:
  - Header rewrite: a writer killed mid-write leaves a file readable up to the last header update.
  - RF64: a >4 GB file (sparse or mocked writer) produces a valid `ds64`.
  - Splice: 10 splices under load lose zero samples; concatenating the takes reproduces the source signal exactly.
  - Take numbering: the Kick/Snare → Vocal/Bass example above; never overwrite an existing file; never reuse a take number.
  - FR-22: tracks above the device channel count are unavailable and skipped, and their `channel` is unchanged after save/load.
  - Show config and session JSON round-trip, including the examples in `SPEC.md`.
  - File-name sanitizing and duplicate-name suffixes.
  - Peaks: peaks streamed while recording equal peaks rebuilt from the finished WAV; a partial or corrupt peak file is detected and rebuilt.
  - Lane order and color: reordering lanes leaves track numbers, default names and file names unchanged; both round-trip through save/load and are optional in JSON.
  - v0.9: stereo mix on the mix thread equals 0.8's sample-exact with every strip Off; stereo mix and bounces equal each strip run offline on its source then summed, sample-exact, with latency compensated; device outputs and files identical with strips on, off or overloaded, 0 recording dropouts; every factory preset loads in range; `strip` round-trips; v0.9 shows load in 0.8.0.
  - v0.4: backup copy identical to the main copy across splices; a failing backup never touches the main recording; printed files equal what was sent, sample-aligned; A&H client sends only the two Get queries.
  - v0.6: record tracks at unity and play tracks at their send level on the device outputs whatever the mix; v0.5 trim/invert migration; v0.6 files load in 0.5.0; stereo mix correct against a fake stereo device with clock drift and a different rate, steady latency, device outputs and files identical with it on or off, 0 dropouts when the stereo device fails; section mixes switch at exact marker samples; grab sends only allowed queries and never touches send levels.
  - v0.7: a bounce equals the sum of the sources × gains and pans sample-exact before normalization, across splices and section switches; song files start and end on their markers' samples; loudness within 0.1 LU and true peak ≤ −1 dBTP; FLAC bit-exact to WAV; MP3 aligned after the encoder delay; writer stats equal stats measured from the WAVs; share code opens no command (only the Files and Clock pages); Big clock lines per state; only listed files served, path tricks refused, refused while recording; v0.7 files load in 0.6.0.
  - v0.8: each preflight check's passed/warning/failed cases; the disk test leaves no file; scheduler cases with a simulated clock (arm, start on time or signal with pre-roll, latest start, silence stop, hand start/stop wins, Skip today, opening inside/after the window, midnight and DST); v0.8 shows load in 0.7.0.
  - v0.5: trims and invert sample-exact on output, files untouched; marker rename/delete while recording lands in the open take's cues and `session.json`, closed takes in `session.json` only; tap fills an empty section once and never places a marker; pre-roll starts exactly N samples early, sample-exact, never on splices; MIDI simulated source with channel filter and nothing sent; DAW export golden files with every take at its exact sample; v0.5 files load in 0.4.0.
  - v0.3: v1 → v2 migration; auto-marker detector cases (FR-27); console clients against simulated consoles, sending only allowed queries; pacing; Go double-press; tied segments sample-exact at their marker, late starts skip exactly the elapsed samples; click beats on exact samples; a slow media reader never causes a recording dropout.

## Milestones (build in this order)

Each milestone ends when its "Done when" passes. Stop and report after each one.

1. **Scaffold.** Workspace, five crates, LICENSE, README, `docs/decisions.md`, CI on macOS/Windows (with ASIO)/Linux, placeholder tests.
   *Done when:* CI is green on all three OSes.
2. **osmt-wav.** Mono WAV writer/reader (pcm24, f32), BWF `bext`, reserved `JUNK`, periodic header rewrite, RF64 switch, cue markers.
   *Done when:* the osmt-wav tests above pass.
3. **osmt-core.** Show config and session types, JSON v1 with versioning, track count/default names/channel rules (FR-18–FR-22), take numbering, file naming and sanitizing, folder creation.
   *Done when:* the model tests above pass.
4. **Engine: devices + meters.** List hosts and devices (ASIO default on Windows), open input, peak meters via atomics, fake device. `osmt-cli devices`, `osmt-cli meter`.
   *Done when:* meters work on the fake device; human confirms meters on real hardware. (ASIO confirmation deferred to the release milestone, now 9; see docs/decisions.md.)
5. **Engine: record + splice.** Capture ring → disk writer → one file per armed track per take; dropout counter; gapless splice; auto-splice; waveform peaks from the writer as engine events plus peak-cache files. `osmt-cli record --show show.osmt --out <folder>`.
   *Done when:* splice, take and peak tests pass on the fake device; human confirms 64 ch × 48 kHz × 30 min with 0 dropouts and 10 splices on real hardware.
6. **Engine: playback.** Disk reader → playback ring → outputs by current channel number; seek, loop, mute/solo; load peak files, rebuild missing/invalid ones in the background. `osmt-cli play`.
   *Done when:* fake-device loopback shows no channel offset and correct remapping; human confirms on hardware.
7. **GUI v0.1.** Device picker (ASIO control-panel button on Windows), show config editor (track count, names, channel numbers, paste names list), **track lanes** with live waveforms, lane headers (number, name, channel, arm, mute, solo, color, meter), multi-select, track colors, lane reordering, unavailable-track display, meter bridge labeled with track name and channel number, transport, record-safe stop, Splice button, markers, takes list, disk time remaining, new/open/save, autosave, crash recovery.
   *Done when:* SPEC use cases 1, 2 and 4 work end to end without the CLI.
8. **Selection + export.** Timeline selection (FR-24: ruler drag, edge drag, snap to markers, I/O hotkeys, double-click between markers), loop the selection (L), export the selection to stems (FR-16) in `Exports/` on a background thread with progress, and batch export of every marker-to-marker section.
   *Done when:* fake-device tests show an export spanning a splice is sample-exact with the original BWF time reference, batch export makes one folder per section, sources are untouched and no file is overwritten; human confirms selection, loop and export in the app.
9. **Release v0.1.** First step: make ASIO unconditional on Windows again (`asio` feature on for every Windows build, CI `OSMT_ASIO: "true"`, ASIO test gated on `cfg(windows)`), add the ASIO control-panel call, and the human confirms meters, record and playback through an ASIO driver from a CI-built release candidate. Then: macOS build, Windows zip with the ASIO SDK license notice, Linux AppImage, via GitHub Releases. Signing is done by the human.

### v0.2: remote control (FR-17; v0.1 shipped on 2026-12-04)

See SPEC "Remote control". Off by default; record-safe stop applies to remotes too (phone: hold Stop 1 s; OSC: `/osmt/record/stop 1`).

10. **osmt-remote: commands and OSC.** New crate: command and status types, OSC server on UDP (`rosc`), replies and subscriptions, record-safe stop rule.
    *Done when:* loopback-UDP tests map every OSC address to its command, ignore malformed messages and unconfirmed stops, and deliver status replies and subscription updates.
11. **Web remote.** `tiny_http` server with the built-in phone page and a JSON status/command API; 4-digit PIN with a 60 s lockout after 5 wrong tries.
    *Done when:* local-TCP tests show the page loads, wrong/missing PINs are refused and locked out, and every button's command arrives.
12. **Remote in the app.** Options → Remote (on/off, ports, PIN, phone address + QR code), status-bar indicator, commands through the controller, remote actions logged; manual chapter, README.
    *Done when:* fake-device controller tests drive record, splice, markers, refused unconfirmed stop and playback via remote commands; human confirms with a phone and an OSC app.
13. **Release v0.2.** Version 0.2.0, release candidate, human checks, draft release from the Release workflow.

(Waveform track lanes, FR-12, and selection/export, FR-24/FR-16, moved into v0.1; the release after v0.1 is therefore v0.2, not v0.3.)

### v0.3: hands-off show and backing tracks (FR-27–FR-31; v0.2 shipped on 2026-12-04)

See SPEC "Auto-markers", "Setlist and pacing", "Console connection" and "Play tracks". The "Done when" checks are in SPEC.

14. **Auto-markers.** Formats v2, level measurement on the writer, detector in `osmt-core`, panel, remote on/off.
15. **Console names.** `osmt-console`: CSV, X32/M32, Wing, Yamaha (TF, QL, CL, DM3, DM7); import preview in the app.
16. **Console scene recalls.** Scene-recall markers, reconnects.
17. **Setlist, pacing, tap tempo.** Setlist panel, song names on markers, ahead/behind in app and phone, Go, tap (timed on the phone).
18. **Play tracks: engine and media.** Track mode, output while recording, fixed segments, media conversion (`symphonia`, `rubato`), lanes, playback.
19. **Tied segments, Go and click.** Pre-loaded starts mixed in the callback, late-start skip, click generator.
20. **Release v0.3.** Version 0.3.0, manual, release candidate, human checks, draft release.

### v0.4: belt and braces (FR-32, FR-33, FR-28 Allen & Heath; v0.3 shipped on 2026-12-05)

See SPEC "Redundant recording", "Print play tracks" and "Console connection". The "Done when" checks are in SPEC. Formats stay version 2 with new optional fields.

21. **Redundant recording.** Backup writer and ring, failure isolation, take numbers in both copies, Options → Backup, per-drive disk time, `record --backup`.
22. **Print play tracks.** Print toggle, print ring from the output callback, printed files in each take.
23. **Allen & Heath.** dLive and Avantis names, colors and scene recalls in `osmt-console`; app and CLI.
24. **Release v0.4.** Version 0.4.0, manual, release candidate, human checks, draft release.

### v0.5: soundcheck to mixdown (FR-34–FR-37, FR-10/FR-17/FR-30 additions; v0.4 shipped on 2026-12-06)

See SPEC "Section tempo", "Pre-roll", "MIDI markers", "DAW export" and "Remote control" (phone page layout). The "Done when" checks are in SPEC. Formats stay version 2 with new optional fields.

25. **Trims, marker edits and section tempo.** Playback trim and polarity, marker rename/delete while recording, marker tempo with tap rules and Set section, paged phone layout with the separate tap pad.
26. **Pre-roll.** Writer ring, first take moved back, `pre_roll_samples`, memory cap, backup and print, `record --pre-roll`.
27. **MIDI program-change markers.** `midir` input, Options → MIDI, marker/song-start/Go actions, reconnect, CLI.
28. **DAW export.** Reaper `.RPP` and DAWproject, whole recording and with selection exports, `export --daw`.
29. **Release v0.5.** Version 0.5.0, manual, release candidate, human checks, draft release.

### v0.6: mixer and stereo mix (FR-34 change, FR-38–FR-41, FR-37 addition; v0.5 shipped on 2026-12-07)

See SPEC "Mixer and stereo mix", "Section mixes" and "Console connection". The "Done when" checks are in SPEC. Formats stay version 2 with new optional fields.

30. **Mixer.** Base mix and send level in the model with migration, Mixer view, trims removed from lane headers, engine levels on the device outputs.
31. **Stereo mix output.** Mix rings, stereo-mix thread with master, limiter and drift/rate correction, second device stream, Options → Stereo mix, transport switch, `--stereo-out`.
32. **Section mixes.** Song and marker snapshots, switch, copy on song start, playback gain schedule, edits to the current section, Save to song.
33. **Console mix grab.** Fader, mute and pan reads for X32/M32, Wing and Yamaha, preview, Grab mix in mixer and setlist, `console-mix`.
34. **DAW export with the mix.** Base mix in both formats, Reaper envelopes for section mixes, Include the mix checkbox (default on) and `--no-mix`.
35. **Release v0.6.** Version 0.6.0, manual, release candidate, human checks, draft release.

v0.6 shipped on 2026-12-08.

### v0.7: share the show (FR-42–FR-44, FR-47, NFR-13; v0.6 shipped on 2026-12-08)

See SPEC "Bounce, sharing and show report" and "Big clock". The "Done when" checks are in SPEC. Formats stay version 2 with new optional fields.

36. **Bounce engine.** Offline renderer on the stereo mix's code, ranges (whole, selection, songs, sections), WAV and FLAC, loudness and true-peak limiter, tags, `.part` files, `osmt-cli bounce`.
37. **MP3 and the app.** LAME, LAME/Xing header, ID3v2.3, resampling above 48 kHz; Bounce mix… dialog, progress, Cancel.
38. **Show report.** Writer statistics and take-file `stats`, the HTML report in `Reports/` after stop, Make report, `osmt-cli report`.
39. **Sharing to phones.** Share switch and code, Files page, zip of a bounce folder, QR code, refusal while recording.
40. **Big clock.** Big clock window with switchable lines, the phone's read-only Clock page (PIN or share code), warnings line.
41. **Release v0.7.** Version 0.7.0, manual, release candidate, human checks, draft release.

v0.7 shipped on 2026-12-09; v0.7.1 (console channel per track, Wing routing) on 2026-12-10; v0.7.2 (Wing linked-strip names and colors) on 2026-12-12.

### v0.8: unattended show (FR-45, FR-46, NFR-14; v0.7.2 shipped on 2026-12-12)

See SPEC "Preflight and scheduled recording". The "Done when" checks are in SPEC. Formats stay version 2 with new optional fields.

42. **Preflight.** Checks, panel, report in `Reports/`, phone status, Big clock preflight line, `osmt-cli preflight`.
43. **Scheduled recording.** Show `schedule`, scheduler state machine, arming with Preflight and pre-roll, start on time or signal, stop after silence, dated folder, keep awake, phone status and Skip today, Big clock schedule line, `osmt-cli record --schedule`.
44. **Release v0.8.** Version 0.8.0, manual, release candidate, human checks, draft release.

v0.8 shipped on 2026-12-13.

### v0.9: channel strips (FR-48, NFR-15; v0.8 shipped on 2026-12-13)

See SPEC "Channel strip". The "Done when" checks are in SPEC. Formats stay version 2 with new optional fields.

45. **Dependency and presets.** `breakers_dsp` git dependency pinned to VST_Craft `v0.2.0` (engine only), `cargo-deny` git source, `strip` types in `osmt-core`, osmt's own factory presets.
46. **Mix thread.** Per-track rings from the callbacks, summing/master/limiter on the stereo-mix thread, main-device pair back through a ring.
47. **Strips in the engine.** Light and S-Channel on the mix thread with workers, latency alignment, meters, overload, strips in bounces, `bounce --no-strips`.
48. **Strip editor and presets.** Mixer-view editor, EQ curves, meters, module order, factory and user presets, copy/paste/reset, Preflight Strips check, manual chapter.
49. **Release v0.9.** Version 0.9.0, manual, release candidate, human checks, draft release.

## Ask the human before

- Changing `SPEC.md`, the file formats, file naming or take-numbering rules.
- Adding a dependency not listed above.
- Anything involving signing certificates, secrets or publishing releases.
- Starting the next milestone.
