<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# Command line and remote control

Reference for `osmt-cli` (record, play and export without the GUI) and for the OSC and phone remote. The [user manual](manual/OpenSoundcheckMT-Manual.pdf) covers the same in chapters 15 and 18.

## Command-line tool

```sh
cargo run -p osmt-cli -- devices                     # hosts, devices, channels, sample rates
cargo run -p osmt-cli -- meter                       # live meters on the default input
cargo run -p osmt-cli -- meter --device "IN 1-4"     # pick a device by name or index
cargo run -p osmt-cli -- meter --host fake           # no hardware: 64-ch fake device
cargo run -p osmt-cli -- meter --host asio         # Windows: an ASIO driver
```

`meter` stops on Enter, or after `--seconds N`. `--plain` prints one line per second instead of a redrawing meter bridge.

Record a show (see [`examples/demo.osmt`](../examples/demo.osmt)) into a recording folder:

```sh
cargo run -p osmt-cli -- record --show examples/demo.osmt --out ./Recordings/test --host fake
cargo run -p osmt-cli -- record --show MyTour.osmt --out ./Recordings/2026-12-05 --device "Dante" --auto-splice-min 10
```

While recording, type `s` + Enter to splice (a new take starts gaplessly), `m Song 2` + Enter to add a marker, and `stop` + Enter to stop. Running it again on the same folder adds new takes. With pre-roll (`--pre-roll <s>`, or `pre_roll_s` in the show; new shows have 30 s), it listens first and Enter starts recording with the audio from up to that long before, starting at the first sample with a signal if the inputs were silent until then (FR-35). `--pre-roll 0` switches it off.

When it stops, it writes a show report (FR-44) into `Reports/` in the recording folder (see `report` below). Ctrl+C while recording does not stop it: it only reminds you to type `stop`, so a stray press never ends a show. Before recording, Ctrl+C quits.

Record on the show's schedule (FR-46; set it in the app's Show editor → Schedule), day after day:

```sh
cargo run -p osmt-cli -- record --show MyTour.osmt --out D:/Shows --schedule --device "Dante"
cargo run -p osmt-cli -- record --show MyTour.osmt --out D:/Shows --schedule --backup E:/Backup
```

It waits for the arm time, then makes `<yyyy-mm-dd> <show name>` inside `--out` (` 2`, ` 3`… if it exists), opens the device, starts the pre-roll (at least 10 s) and runs Preflight, whose result is printed and whose report goes into the new folder. It starts recording at the start time, or when an armed track stays at or above the schedule's start level (−40 dBFS by default) for 0.5 s, at the latest at the latest start time; the pre-roll puts the first notes in the take. With a silence stop, it stops once every armed track has been below the auto-marker threshold for the set minutes after the stop time. Then it writes the show report (which lists the arming, the start and what started it, and the stop) and waits for the next day. While armed, Enter records at once (the schedule then never stops that recording); `stop` quits while waiting or armed, and stops a recording as always. Armed after its start time had passed (started late, or the computer was asleep), it does not start by itself: press Enter. The computer is kept awake while armed and recording.

Play a recording folder back to the outputs (virtual soundcheck):

```sh
cargo run -p osmt-cli -- play --folder ./Recordings/test --host fake
cargo run -p osmt-cli -- play --folder ./Recordings/2026-12-05 --show OtherConsole.osmt --take 3 --loop 1:00-2:30
```

Each track plays on its current channel number; `--show` takes names and channels from another show file (same track IDs), for playing into a different console. While playing: Enter or `p` play/pause, `0` start, `n`/`b` next/previous marker, `l` loop between the markers around the playhead, `l 1:00-2:30`, `l off`, `seek 1:23`, `mute 3`, `solo 3`, `q` quit.

Listen on headphones or a second output with the show's base mix (the Mixer's levels, pans, mutes and polarity, FR-39):

```sh
cargo run -p osmt-cli -- play --folder ./Recordings/2026-12-05 --stereo-out "Speakers"        # another output device, outputs 1-2
cargo run -p osmt-cli -- play --folder ./Recordings/2026-12-05 --stereo-out main:7            # outputs 7-8 of the main device
cargo run -p osmt-cli -- record --show MyTour.osmt --out ./Recordings/test --stereo-out default # headphone mix while recording
```

`--stereo-out <device>[:<left channel>]` takes an output device's index or name (on Windows with an ASIO main device, from WASAPI, since only one ASIO driver runs at a time), `default` for the computer's normal output, or `main` for a pair of the main device's outputs. In `play` the device outputs are then silent and the playback goes to the stereo mix; in `record` the stereo mix carries the live inputs and play tracks and the device outputs are untouched. Live inputs reach the stereo mix about 20 to 50 ms late. If the stereo device fails or is removed, only the stereo mix stops (with a warning) and it starts again when the device returns. With **Section mixes** on in the show (FR-40), `play` switches the stereo mix at each marker that has a section mix, at its exact sample, and `record` switches it at each song start whose setlist song has one.

Export stems from a recording folder (into its `Exports/`):

```sh
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --sections                      # every marker section
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --range 12:30-17:05 --name "Song 3"
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --take 3
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --daw reaper                     # DAW project, whole recording
cargo run -p osmt-cli -- export --folder ./Recordings/2026-12-05 --daw dawproject --no-mix        # flat: unity, centred, no envelopes
```

A DAW project includes the mix (FR-38): each track's level, pan, mute and polarity from the base mix. In Reaper, with **Section mixes** on in the show (FR-40), a level, pan or mute that changes between sections becomes an envelope stepping at each marker that has a section mix; DAWproject gets the base mix only. Play tracks' send levels are never written. `--no-mix` leaves the mix out.

Bounce the stereo mix (FR-42) into `Exports/Mix <date time>/`:

```sh
cargo run -p osmt-cli -- bounce --folder ./Recordings/2026-12-05                                  # whole recording, MP3 256 kbps, -16 LUFS
cargo run -p osmt-cli -- bounce --folder ./Recordings/2026-12-05 --songs --format flac            # one file per song, FLAC
cargo run -p osmt-cli -- bounce --folder ./Recordings/2026-12-05 --sections --lufs -14 --format wav
cargo run -p osmt-cli -- bounce --folder ./Recordings/2026-12-05 --range 12:30-17:05 --no-normalize --click
cargo run -p osmt-cli -- bounce --folder ./Recordings/2026-12-05 --bitrate 320                     # MP3 at 320 kbps
```

A bounce is the stereo mix as playback would play it (base mix, master level and, with **Section mixes** on, the section mixes), rendered from the files faster than real time; no audio device is needed. Lane mute and solo are ignored. `--songs` makes one file per song, from its start marker to its end marker (else to the next song), named after the song and numbered in setlist order; `--sections` one per marker-to-marker section. `--format` is `mp3` (default), `flac` or `wav`. MP3 is constant bit rate (`--bitrate` 128, 192, 256 (default) or 320 kbps), joint stereo, with a LAME/Xing header so players play songs gaplessly, and ID3v2.3 tags; recordings above 48 kHz are resampled to 48 kHz for MP3. FLAC is 24-bit with Vorbis comments; WAV is 24-bit with a BWF time reference and INFO tags. With normalizing on (default `--lufs -16`, from -23 to -9), each file is set to its loudness target and a true-peak limiter keeps it at or under -1 dBTP; `--no-normalize` uses the master level and the stereo mix's safety limiter. `--click` includes the click where its play track was printed. Each track's channel strip (v0.9) plays as in the stereo mix, on time to the sample; `--no-strips` leaves the strips out. Files are written as `.part` and renamed when complete; nothing is overwritten and sources are never changed. Refused while the folder is being recorded (or needs recovery after a crash).

Check everything before the show, without recording (Preflight, FR-45):

```sh
cargo run -p osmt-cli -- preflight --show MyTour.osmt --out ./Recordings/2026-12-05 --device "Dante"
cargo run -p osmt-cli -- preflight --show MyTour.osmt --out ./Recordings/2026-12-05 --backup E:/Backup --listen 20
```

It opens the device as `record` would, listens for `--listen` seconds (5 to 60; default the show's `preflight_listen_s`, else 10) and checks: the device and sample rate; armed tracks above the device's channel count; each armed track's signal (silent under -60 dBFS, or clipping); the recording drive and the backup drive (free space for the planned show, the setlist's targets and changeovers or else 3 hours; a 10 s write test at 3× the recording's data rate; FAT32 refused, network drives and a backup on the main drive warned); free memory for the pre-roll; mains power and keeping the computer awake; the console's names, if a console is set in the show; and the play tracks' media and click. Each check prints *passed*, *warning* or *failed* with its reason, and a report goes into `Reports/Preflight <date time>.html` (linked from the next show report). The write test uses only a temporary file in `Recovery/`, removed afterwards; nothing is written to `Audio/`. The exit code is 1 if a check failed, else 0, so a script can stop before recording.

Write a show report (FR-44) into `Reports/Show report <date time>.html`:

```sh
cargo run -p osmt-cli -- report --folder ./Recordings/2026-12-05
```

One self-contained HTML page: the show, device and format, start and stop times, takes and splices, the setlist with planned and actual song lengths and how far ahead or behind, the markers, and per track its peak, average level, clipped runs (two or more samples in a row at or above -0.1 dBFS) and whether it ever reached -60 dBFS. Clipped and silent tracks are listed again at the top as warnings. The level statistics come from `session.json` (written by the disk writer since 0.7); files of older recordings are measured from their WAVs, with progress, and `session.json` is not changed. Dropouts, the backup's result and printed silence are only known to the report written when a recording stops. Never overwrites (a second report in the same minute gets ` 2`). Refused while the folder is being recorded (or needs recovery after a crash).

Grab the console's mix (FR-41; read-only, X32/M32, Wing or Yamaha):

```sh
cargo run -p osmt-cli -- console-mix --kind yamaha --address 192.168.1.60                         # print every input's level, pan, mute
cargo run -p osmt-cli -- console-mix --kind x32 --address 192.168.1.50 --show MyTour.osmt          # what would change in the show's base mix
cargo run -p osmt-cli -- console-mix --kind wing --address 192.168.1.55 --show MyTour.osmt --save   # set the base mix and save the show
```

Console channel N goes to the tracks that take it: each track's console channel, normally its channel number (`--track-order`: the Nth channel to track N). A console channel feeding several tracks (a stereo strip) gives each its level and mute and leaves their pans. Only level, pan and mute change; polarity and play tracks' send levels are left alone. A channel that does not answer within `--timeout-ms` (default 1000) is left unchanged.

Find which channel strip feeds each recorder output of a Behringer Wing (USB outputs, v0.7.1) or a Behringer X32 / Midas M32 (card outputs, v0.9, firmware 4.0 or later, experimental), read-only, for consoles whose recorder outputs are routed separately from their strips:

```sh
cargo run -p osmt-cli -- console-routing --kind wing --address 192.168.1.55                            # output → source → strip
cargo run -p osmt-cli -- console-routing --kind x32 --address 192.168.1.50 --show MyTour.osmt          # each track's console channel, before and after
cargo run -p osmt-cli -- console-routing --kind x32 --address 192.168.1.50 --show MyTour.osmt --save   # save them in the show
```

`wing-routing --address …` is the same as `console-routing --kind wing`. Other consoles (Yamaha, dLive, Avantis) cannot report their routing: set their console channels by hand in the app's Show editor.

- **Wing:** the track on channel N is recorded from USB output N. Its strip is the one a User Signal on that output taps, or the strip whose active input is the output's source. A play track on channel N plays into USB input N, so its strip is the one whose input is that USB input (v0.7.2).
- **X32/M32:** the track on channel N is recorded from card output N (1–32). Its strip is the one whose direct out the output carries (through Outputs 1–16, P16, Aux outputs or a User Out), or the strip whose source is the same input (through the input blocks, or the playback blocks when the routing switch is on playback, and User Ins). A play track on channel N plays into card input N.

A source on no strip gives *none* (names and the grab leave that track alone), and a source on several strips leaves the track unchanged (pick in the app's Show editor → Console channels from console…).

To check what a Wing actually answers (for bug reports), `wing-raw` prints each query's address with the raw reply (type tags and values), read-only:

```sh
cargo run -p osmt-cli -- wing-raw --address 192.168.1.55              # names, colors and channel links of strips 1–40
cargo run -p osmt-cli -- wing-raw --address 192.168.1.55 --routing    # also every USB output, strip input and User Signal
```

## Remote control

Run the transport, add markers, record, splice and stop from a phone or an OSC controller (SPEC "Remote control", manual chapter 15). It is off until you switch it on:

1. In the app, choose **Options → Remote control…** and tick **Remote on**. The status bar shows *Remote on*.
2. Scan the QR code with a phone on the same network. The code includes the 4-digit PIN, so the phone logs in at once. Or open the address shown (e.g. `http://192.168.1.20:8010`) and type the PIN.
3. For OSC (TouchOSC, Bitfocus Companion, a console), send to UDP port 9010: `/osmt/play`, `/osmt/marker "Chorus"`, `/osmt/record`, `/osmt/splice`, … Stopping a recording needs `/osmt/record/stop 1`; on the phone, hold Stop for 1 second. `/osmt/automark/on` and `/osmt/automark/off` switch auto-markers; `/osmt/go`, `/osmt/song/next 3` and `/osmt/tap` drive the setlist; `/osmt/click/on`, `/osmt/click/off` and `/osmt/tempo 120` drive the click. The phone page shows the setlist with Go, Tap (taps are timed on the phone) and the click switch with *Use tapped tempo*. From v0.5 it has two pages: **Show** (Go, Marker, rename the last marker, Record/Splice/Stop, and the Tap pad on its own at the bottom with *Set section*) and **Playback** (transport and the marker list: go to, rename, delete); `/osmt/tempo/section 124` sets the current section's tempo. From v0.8 the Show page also shows the latest Preflight with **Run**, and the schedule's state with **Skip today**; `/osmt/schedule/skip 1` skips today's schedule from OSC (it never stops a recording).

The first time, your OS may ask whether to allow the app on the network. OSC has no PIN, so use the remote only on a network you trust. Every remote action is logged with the sender's address.

**Share and the Clock page (v0.7).** *Share files to phones* in the same window starts the web page even with the remote off (OSC stays closed). The band opens `http://192.168.1.20:8010/files` (the QR code carries the 6-character share code) to download the bounces and show reports; the share code opens no command and no status. The read-only Big clock is at `/clock`, with the PIN or the share code: it shows the state, time, time of day, song, set, next song and warnings, and has no buttons. Its data is `GET /api/clock` with the PIN in `X-OSMT-PIN` or the code in `X-OSMT-SHARE`.

To try the remote without the app, with a pretend show that prints every command it gets:

```sh
cargo run -p osmt-remote --example remote_demo            # prints the phone address and a random PIN
cargo run -p osmt-remote --example remote_demo -- 1234    # with this PIN
cargo run -p osmt-remote --example remote_demo -- 1234 --time 21:14   # the Clock page's time of day from 21:14
```

Open the printed address on a phone on the same network. The first time, your OS may ask whether to allow the program on the network.

To send OSC without an OSC app, e.g. to check the remote in the app (use PowerShell or cmd; in Git Bash set `MSYS_NO_PATHCONV=1`, or `/osmt/...` becomes a file path):

```sh
cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/status       # prints the status reply
cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/marker Chorus
cargo run -p osmt-remote --example osc_send -- --to 192.168.1.20:9010 /osmt/record/stop 1
```
