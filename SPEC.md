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

- No audio editing, mixing, plugins or effects. It is a recorder/player, not a DAW. Play tracks (FR-31, v0.3) place whole audio files on the timeline; they are not cut, faded or mixed beyond summing segments on one lane. The v0.6 mixer (FR-38) is a listening mix only: level, pan, mute and polarity per track, no EQ, dynamics or effects, and it is never written into any audio file.
- No video, MIDI or timecode chase. (MIDI program changes as a marker source were considered for v0.3 and left out, 2026-12-04.)
- No mobile app.

## Use cases

The primary user is a FOH or monitor engineer with a laptop connected to a console over Dante, MADI or USB.

1. **Show capture.** Engineer creates a session, sees every console channel as a track, arms all, records the full show. Drops markers at song starts.
2. **Virtual soundcheck.** Next day, the console's inputs are switched to the laptop's returns. Engineer plays the session back and mixes as if the band were on stage. Loops a song section between two markers.
3. **Archive / post mix.** After the tour stop, the engineer copies the session folder and opens the WAVs directly in any DAW (Reaper, Pro Tools, Logic) with no conversion.
4. **Line check.** Before doors, engineer glances at the meter bridge to confirm every channel has signal and nothing is clipping.
5. **Hands-off show (v0.3).** Engineer reads the channel names from the console, loads the setlist, switches auto-markers on and records. Each song gets a start and end marker named from the setlist without anyone touching the transport; the phone shows how far ahead or behind the set is.
6. **Backing tracks (v0.3).** A smaller band plays with stems, clicks and effects: some tracks are play tracks carrying audio files tied to songs in the setlist. The engineer (or the drummer on a phone) presses Go at each song; the song's segments and click start while every other track records. A theatre production uses the same feature for sound effects and foley cues.
7. **Belt and braces (v0.4).** The engineer sets a backup folder on a second drive once. Every show then records to both drives at the same time; if one drive is unplugged or fills up mid-show, the other copy is complete. Play tracks that are printed land in the takes next to the band, so the DAW session afterwards has the stems and the click exactly as the band heard them.
8. **Soundcheck to mixdown (v0.5).** Pre-roll keeps the downbeat when Record is pressed late. During the show, Marker drops quick markers that get proper names later, still while recording; a tapped tempo is stored on the song's section. At the virtual soundcheck, per-track trims and polarity fix channels whose gain changed since the show. Afterwards, Export for DAW writes a Reaper or DAWproject session with every take in place, named and colored tracks, markers and the tempo map.
9. **Headphone mix (v0.6).** The engineer grabs the console's fader, mute and pan positions into the app's mixer and switches on the stereo mix to the laptop's headphone output: during the show to check the recording as it is made, and afterwards to play the show back on headphones without the console. Each song in the setlist can carry its own mix, grabbed from the console's scene for that song before the show; it switches in when the song's marker is placed. Play tracks keep a fixed send level to the console whatever their level in the headphone mix.
10. **Share the show (v0.7).** After the show the engineer bounces the stereo mix: one MP3 per setlist song, named from the setlist, at an even loudness. At load-out the band scans a QR code on the laptop and downloads their songs to their phones over the venue Wi-Fi, without the PIN that controls the recorder. A one-page show report in the recording folder lists the songs and their timing, dropouts and every channel that clipped or had no signal, so a dead mic or a hot gain is fixed before tomorrow.
11. **Unattended show (v0.8).** The engineer is mixing monitors, or the laptop sits in a rack at a festival stage. The show file says: arm at 19:30, record from the first sound after that (at the latest 20:00), stop after 10 minutes of silence once it is past 22:30. At 19:30 the app runs its preflight check: device and rate, every armed channel has signal, disk speed and time on both drives, console names, play-track media. The result is on the screen and the phone, and the preflight report lands in the new recording folder. Nobody touches the laptop until load-out.

12. **Shape the headphone mix (v0.9).** After the show the engineer opens the recording, puts a Light strip on the toms and overheads (high-pass, a little EQ, a gate) and an S-Channel with the Lead Vocal preset on the singer, and listens on headphones. The console's virtual soundcheck feeds are exactly what was recorded; only the stereo mix and the bounces the band gets carry the strips.

## Functional requirements

IDs are stable so issues, commits and tests can reference them. MVP = must ship in v0.1; v0.2 to v0.6 mark later releases.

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
| FR-10 | Markers | Add a marker at the playhead during record or playback (hotkey M). Rename and delete markers. Markers saved in the session and in each WAV's cue chunk. v0.5: markers can be renamed and deleted while recording too (the app's marker list, the phone's Show page for the latest marker and its Playback page for any marker), so a marker dropped in a rush gets its name during the show. The edit goes through the disk writer, which owns the session while recording: a marker in the take being recorded gets the new name (or is removed) in `session.json` and in the take's WAV cue chunks when the take closes; a marker in an earlier, already closed take changes in `session.json` only, as after stopping, since a finished WAV is never reopened. | MVP, v0.5 |
| FR-11 | Monitoring | Input meter per track (peak with hold, clip indicator) visible at all times, recording or not: in each lane header (FR-12) and in a meter bridge view for line checks (use case 4). Each meter-bridge meter is labeled with the track name and its channel number, for troubleshooting; unavailable tracks (FR-22) are shown as such. | MVP |
| FR-12 | Timeline | Track lanes. Each track is one horizontal lane, like a DAW. On the left, a fixed header shows the track number, name, channel, availability (FR-22), rec-arm, mute, solo, color (FR-25) and an input meter. On the right, the lane shows the track's waveform on a shared timeline, with a marker ruler and a draggable playhead. While recording, waveforms draw live as audio arrives. In playback, the active take's waveforms are shown, and spliced takes line up end to end. Zoom and scroll horizontally; scroll vertically for many tracks; lanes follow the lane order (FR-26). No editing. Waveforms come from the peak cache (see Data formats). | MVP |
| FR-24 | Timeline | Selection: drag across the timeline ruler to highlight a time range covering all tracks; edges can be dragged, snap to markers (toggle), or set at the playhead with hotkeys I (in) and O (out). Double-click between two markers selects that section (e.g. one song). The selection can span splice boundaries, since takes line up end to end (FR-23). Actions on a selection: loop playback (L) and export (FR-16). | MVP |
| FR-13 | Session | New, open, save, save-as. Autosave session metadata every 10 s while recording. Recent show configs and recording folders lists. | MVP |
| FR-14 | Session | Multiple takes per session: each record pass and each splice (FR-23) becomes a new take with its own folder and uniquely numbered files; earlier takes are never overwritten or deleted by the app; every track recording in a take shares that take's number and start sample, including newly armed tracks; user picks which take plays back, and can rename a take (e.g. after the song). | MVP |
| FR-15 | Templates | Folded into FR-21: the show config is the reusable template. | MVP |
| FR-16 | Export | Export the current selection (FR-24) as a new set of stems in a new folder under Exports/, e.g. one folder per song from a recorded show. Folder name defaults to the marker at the selection start (e.g. Song 1), else Export 001; user can edit it. Files are named \<track name>\_\<export name>.wav, one per track that has audio in the range, sample-exact, same format as the source, with the BWF time reference set to the original position so stems still line up in a DAW. Source recordings are never modified. Export runs on a background thread with progress and can run while not recording. Batch option: export every marker-to-marker section at once, one folder each. v0.5: an option also writes a DAW project for the exported stems (FR-37). | MVP |
| FR-17 | Remote | Control transport and markers from another device: over OSC (UDP) and from a simple web page for a phone on the local network. Play, pause, go to start, previous/next marker, loop, add a marker, record, splice, and stop recording with a confirmation; live status back. Off by default; the web page asks for a PIN. v0.5: the phone page is split into pages (Show and Playback, room for more later), with the tap pad on its own away from every other button. Details in "Remote control". | v0.2, v0.5 |
| FR-27 | Markers | Auto-markers. While recording, the app watches the level of chosen tracks (default: all armed tracks) and places markers by itself. After at least *silence length* (default 10 s, an option) below a threshold (default −50 dBFS), a level above the threshold for at least 0.5 s places a **song start** marker at the sample where the level first crossed. Optionally (on by default), once a song has started and the level then stays below the threshold for the silence length, a **song end** marker is placed retroactively at the sample where the silence began. Start markers are named from the setlist (FR-29) when there is one, else Song 1, Song 2…; end markers are named "<song> end". Recording that starts during sound waits for the first silence. A manual, remote or Go marker (FR-31) counts as a song start, so the detector does not mark the same song twice. Levels are measured on the disk-writer thread, never in the audio callback (NFR-01). Off by default; switchable during recording in the app and from the remote. Every marker stores where it came from: manual, remote, auto, console or go. Details in "Auto-markers". | v0.3 |
| FR-28 | Tracks | Console channel names. Fill in track names, channel numbers and colors from (a) a CSV file or pasted table (`channel,name[,color]`), or (b) a one-way read from the console over the network: Behringer X32/M32 and Wing over OSC, Yamaha TF, QL, CL, DM3 and DM7 over Yamaha's text control protocol (TCP). Reading only sends queries and keep-alive subscriptions, never a command that changes the console. A preview shows console channel → track (default: console channel N goes to the track on channel N; from v0.7.1 a track can name a different console channel, or none, see "Console channel per track"), what changes, and can raise the track count to the console's channel count (FR-19 rules); nothing changes until the user applies it. Console colors map to the nearest FR-25 preset. Optionally, while connected, a **scene recall** on the console places a marker named after the scene (marker source "console"); off by default. v0.4 adds Allen & Heath dLive and Avantis (names, colors and scene recalls over A&H's MIDI over TCP protocol). v0.7.1 adds a console channel per track, and reading it from a Behringer Wing's routing. Details in "Console connection". | v0.3, v0.4, v0.7.1 |
| FR-29 | Setlist | A setlist in the show config: songs in order, each with a name and optional target duration, BPM and time signature (default 4/4), plus an optional changeover time between songs. During recording, each song start marker (any source) takes the next song in the setlist, or a song the user picked as next. The app and the phone show the current and next song, the time in the current song against its target, and how far **ahead or behind the set** the show is: the actual start of the current song against its planned start (first song's start + the targets and changeovers of the songs before it), and live once the current song runs past its target. The actual start and end of each song are kept in `session.json` through its markers. | v0.3 |
| FR-30 | Setlist | Tempo, click and tap tempo. Shows each song's BPM. A **click** is generated on a play track the user chooses (FR-31), with a time signature, accent on beat 1 (option) and a sound: beep, woodblock, cowbell, stick or hi-hat (all made in code, no sample files). The click is switched on and off by hand; while on, a song start marker whose song has a BPM changes the click to that tempo and time signature, with beat 1 on the marker's sample; a song without a BPM keeps the current tempo. No count-in. **Tap tempo**: a Tap button (app, hotkey T, and the phone) gives the BPM from the average of the last taps (at least 4 taps, up to 8; resets after 2 s without a tap) and shows it next to the current song's target, with the difference, so the band's timing can be checked in practice. Buttons use the tapped BPM for the click now, or save it as the song's target BPM. On the phone, taps are timed on the phone and only the resulting BPM is sent, so network delay does not affect it. v0.5: **section tempo**. Markers can carry a BPM and time signature: a marker placed for a setlist song copies the song's, and tap tempo fills or updates the tempo of the section the user is in (the latest marker before the current position). Tapping never places a marker, and never changes a stored tempo by itself except to fill a section that has none. Details in "Section tempo". | v0.3, v0.5 |
| FR-31 | Playback | Play tracks. A track's mode is **record** (default) or **play**. A play track is never armed or recorded; it sends audio to its channel's output, both while recording and during playback, while record tracks record. Audio files are placed on a play track's lane as **segments**; several segments on one lane are summed into one output. Files can be WAV, AIFF, FLAC, MP3, OGG Vorbis or M4A/AAC from any folder or a recording folder; on loading, a file is converted once to a WAV at the show's sample rate (decoded and resampled as needed) in the show's media folder, and the original is never changed. A multichannel file asks for one channel or a mono mix. A segment is either **fixed** at a time on the timeline (from the record start, moving with the record head) or **tied to a setlist song** (FR-29) with an optional offset. A tied segment starts when its song's start marker is placed: by **Go** (app button, hotkey G, phone, OSC, or a console scene recall), which places the next song's marker at once (default), or, if the song allows it, by an auto-marker; since an auto-marker is found after the song began, the segment then starts with the elapsed part skipped so it stays in time. In playback of a recording, segments are placed from their **current** positions: fixed segments from the start of each recording run, tied segments at their song's start markers plus their offset, so timing can be adjusted by reviewing a recording before the next show. A play track can be **locked**: its segments cannot be moved, re-tied, removed or added by hand, while tied segments still start automatically when their song's marker is placed. Play tracks are not recorded. | v0.3 |
| FR-32 | Record | Redundant recording. An optional **backup folder** (a computer setting, e.g. on a second drive) receives a second, complete copy of every recording while it is made: when a recording folder is created, a folder with the same name is created under the backup folder, with its own `session.json`, `Audio/` take folders and `Recovery/`, so it opens on its own if the main drive is lost. Both copies get the same take numbers, file names and markers. The backup is written by its own thread from its own buffer (at least 10 s), so a slow, full or missing backup drive never causes a dropout or stops the main recording: the backup stops for the rest of the recording with a warning, and the main copy carries on. Header rewrites, autosave, crash recovery, RF64 and the low-disk rules (NFR-04, NFR-05, NFR-09) apply to each copy. The transport shows the disk time of both drives and the backup state (OK, behind, stopped). Off by default. Details in "Redundant recording". | v0.4 |
| FR-33 | Record | Print play tracks. A play track (FR-31) can be set to **print**: while recording, what it sends (its segments and the click, after the lane limiter, before mute) is written to a file in each take like a recorded track (`<track name>_<take>.wav`), sample-aligned with the recorded tracks. Silence the play track sent (e.g. after an underrun) is written as silence. Printed files are for the DAW and for export (FR-16); playback of a recording plays the play track's segments from their current positions (FR-31), not its printed files. Off by default, per play track. Details in "Print play tracks". | v0.4 |
| FR-34 | Playback | Play-track send level. v0.5 had a playback **trim** (−24 to +24 dB) and **polarity invert** on every track. From v0.6 only **play tracks** (FR-31) have a level of their own on the device outputs, the **send level** (−24 to +24 dB, 0.1 dB steps, default 0 dB): what the console gets from the track, both while recording and in playback, applied before the lane limiter (so a printed play track, FR-33, prints what was sent). It is set by the user in the mixer (FR-38) and the show editor, for one or a selected group of play tracks, and is never taken from the console (FR-41) or changed by a section mix (FR-40). **Record tracks** play back to their device outputs at unity, unchanged by the mixer; there is no trim or polarity on the device outputs any more. The send level never changes what is recorded, exported stems (FR-16) or any file; changes take effect at once, as plain arithmetic in the callback (NFR-01). Saved in the show config as `trim_db` on play tracks, as in v0.5, so 0.5 sends the same level. On load, a v0.5 `trim_db` on a record track is dropped, and a v0.5 `invert` becomes the track's mix polarity (FR-38). The lane headers no longer show trims or polarity. | v0.5, v0.6 |
| FR-35 | Record | Pre-roll. On by default in new shows, 30 s (1 to 60 s; can be switched off; shows without the setting stay off). While the input is running and not recording, the disk writer keeps the last pre-roll seconds of every available record track in memory, from the first sample with a signal (no silence is kept while no input has a signal, e.g. the cable is not plugged in yet). Changing the device clears it. Pressing Record starts the first take that much earlier, so audio from before the press (e.g. a late press after the downbeat) is in the files; if the input has run for less time, the take starts at the oldest sample kept. Only the first take of a recording is pre-rolled, never a splice. Everything else treats the pre-roll as part of the take: sample-aligned files, BWF time reference, backup copy (FR-32), printed play tracks (FR-33, silence where nothing was sent), waveform peaks and the auto-marker detector (FR-27). Play tracks start when Record is pressed, as before. The memory is kept by the writer thread, never the audio callback (NFR-01); the app shows how much it uses and shortens the pre-roll (with a notice) to keep it under 1 GiB. Setting in the show config (`pre_roll_s`), the record panel and `osmt-cli record --pre-roll <s>`. Details in "Pre-roll". | v0.5 |
| FR-36 | Markers | MIDI program-change markers. The app listens to one MIDI input port (Options → MIDI: port, MIDI channel 1–16 or all; off by default). While recording, each program change places a marker named *Program N* (1-based), or does what the user chose instead: **Go** (FR-31) or a **song start** marker (named from the setlist, FR-29). The double-Go rule applies. MIDI input is read-only: the app never sends MIDI. Nothing happens while not recording. A port that disappears is reported and reconnected when it returns. Uses `midir`. `osmt-cli midi-inputs` lists ports; `osmt-cli record --midi-in <port>` takes the same options. Details in "MIDI markers". | v0.5 |
| FR-37 | Export | DAW project export. **Export for DAW** writes a session for a DAW: a **Reaper** project (`.RPP`) or a **DAWproject** file (`.dawproject`, the open format read by Bitwig Studio, Studio One, Cubase and Nuendo, among others). It covers the whole recording (every take placed at its `start_sample`) or the stems of a selection export (FR-16, which gets a "Write a DAW project" option). The project has one track per track that has audio (recorded and printed play tracks) in lane order (FR-26), with its name, color (FR-25), trim and polarity (FR-34) where the format supports them (v0.6: its mix level, pan, mute and polarity, FR-38, and in Reaper the section mixes, FR-40, with an **Include the mix** checkbox, on by default); the markers with their names; and a tempo map from the markers' tempos (FR-30). Audio is referenced with relative paths, never copied, so the recording folder can be moved. Projects are written to `Exports/`; sources are never modified and no file is overwritten (a name already in use gets a number). Pro Tools and Logic have no open session format: they place the WAVs by their BWF time reference (use case 3). `osmt-cli export --folder <folder> --daw reaper\|dawproject [--no-mix]`. Details in "DAW export". | v0.5, v0.6 |
| FR-38 | Mixer | Mixer. A **Mixer** view (next to Lanes, Meter bridge and Show editor) has one strip per track in lane order (FR-26), with its color, number, name and channel: a **mix level** fader (off, then −90 to +10 dB, 0.1 dB steps, default 0 dB), **pan** (100 L to 100 R, constant power, −3 dB at the centre), a mix **mute**, a mix **polarity** (Ø), the track's solo, and a meter of what the track adds to the stereo mix. Play-track strips also have their **send level** (FR-34). A **master** strip has the stereo-mix level (off to +10 dB, default 0 dB), L/R meters with clip indicators and a safety limiter. Moving one fader of a selected group moves the others by the same number of dB; pans and switches apply to the whole selection. The mix (level, pan, mute and polarity) is used **only for the stereo mix** (FR-39): it never changes what goes to the device outputs, what is recorded, exported stems or any audio file. The lane **M/S** stay listening switches for whichever output is playing (device outputs or stereo mix); the mix mute is part of the mix, so a channel muted on the console never silences a virtual soundcheck. Changes take effect at once, as plain arithmetic in the callbacks (NFR-01). The base mix is saved per track in the show config (`mix`), so it stays from run to run. Details in "Mixer and stereo mix". | v0.6 |
| FR-39 | Monitoring | Stereo mix output. The mixer's stereo mix can be sent to a second output (Options → Stereo mix: any output device, default the computer's normal output, and a channel pair, default 1–2), or to a pair of the main device's outputs, e.g. for headphones. A **Stereo mix** switch in the transport: **in playback** of a recording it sends the playback to the stereo mix **instead** of the device outputs (which are silent while it is on); **while recording**, play tracks and the click always go to the device outputs, and the stereo mix runs alongside with the **live inputs** of the record tracks and the play tracks; while stopped with the input running, it carries the live inputs. The stereo mix is computed with gains read from atomics, as arithmetic in the callbacks; a second device runs on its own clock and sample rate, which a non-real-time thread corrects (`rubato`). A slow, failing or removed stereo-mix device stops only the stereo mix, with a warning; it never causes a recording dropout or touches the device outputs (NFR-12). It is for listening: the stereo mix is never recorded or written to a file. The setting is kept per computer (app settings). Details in "Mixer and stereo mix". | v0.6 |
| FR-40 | Mixer | Section mixes. A setlist song (FR-29) and a marker can carry a **mix snapshot**: mix level, pan, mute and polarity per track. With **Section mixes** switched on (show config, off by default), the mix in effect at a position is the snapshot of the latest marker at or before it that has one, else the base mix (FR-38). A song start marker for a song with a snapshot gets a copy of it when it is placed (Go, auto, manual, remote, console or MIDI), like the song's tempo (FR-30), and the mix switches at once; in playback, the mix switches at the marker's exact sample with a short ramp. Mixer changes made while Section mixes is on go to the **current section** (the latest marker at or before the record position while recording, else the playhead; the base mix before the first marker): a section without a snapshot gets a copy of the mix in effect, then the change. While recording, these edits go through the disk writer like marker renames (FR-10), into `session.json` only, never a WAV. **Save to song** copies the current section's snapshot to its marker's setlist song, so the next show starts from it; nothing is copied back to the setlist automatically. Send levels (FR-34) are never part of a snapshot. Details in "Section mixes". | v0.6 |
| FR-41 | Mixer | Grab the mix from the console. While connected to an X32/M32, Wing or Yamaha console (FR-28), **Grab mix** reads every input channel's fader level, mute and pan with read-only queries and fills the mix: the base mix or current section (FR-40) from the mixer, or a setlist song's snapshot from the Setlist window (recall that song's scene on the console first: the app never recalls a scene). Console channels map to tracks as in the name import preview (default: console channel N to the track on channel N; from v0.7.1 each track's console channel, and a console channel that feeds several tracks, e.g. a stereo strip, gives each its level and mute but leaves each track's pan alone); a preview shows the changes before they apply. Play tracks get only their mix values (level, pan, mute); their send level (FR-34) is never taken from the console. DCA levels, main-LR assignment and polarity are not read. Allen & Heath consoles are included only if their protocol documents such queries, after the maintainer approves the queries. Details in "Console connection". | v0.6 |
| FR-42 | Export | Bounce the stereo mix. The stereo mix (FR-39) with its master level and, when on, the section mixes (FR-40) is rendered offline from the recorded files (and play tracks' segments) into stereo files in `Exports/`: the whole recording, the selection, one file per setlist song, or one file per marker-to-marker section. Formats WAV and FLAC (24-bit) and MP3 (LAME, 128 to 320 kbps). Loudness normalization to a target (default on, −16 LUFS integrated, true peak at most −1 dBTP). Title, album, track number and date tags. Renders faster than real time on a background thread with progress and cancel; refused while recording; never overwrites a file and never changes a source. `osmt-cli bounce`. Details in "Bounce, sharing and show report". | v0.7 |
| FR-43 | Remote | Share files to phones. A **Share** switch (off by default) makes the bounces and show reports of the open recording folder downloadable from a **Files** page of the web remote, with its own download-only **share code** (6 characters, in the QR code the app shows) that gives no access to the transport or any other command; it opens only the Files page and the read-only Clock page (FR-47). Only files the app lists are served, never a path taken from the request; a bounce folder can also be downloaded as one zip. Downloads are refused while recording. Details in "Bounce, sharing and show report". | v0.7 |
| FR-44 | Record | Show report. After each recording stops, the app writes a one-page HTML report into the recording folder's `Reports/`: the show, device and format, start and stop times, takes and splices, dropouts, backup and print results, the setlist with planned and actual song lengths, the markers, and per track its peak and average level, clipped samples and whether it ever had a signal. Level statistics are measured by the disk writer as it writes and stored per take file in `session.json`; for recordings made before v0.7 they are measured from the WAVs on a background thread. Can be made again from the app or `osmt-cli report`. Details in "Bounce, sharing and show report". | v0.7 |
| FR-45 | Record | Preflight check. **Preflight** (a button, and automatically when a schedule arms, FR-46) checks before a show: the device opens at the show's rate; every armed record track is available and has signal (listening for 10 s, adjustable) without clipping; both drives have time for the planned show length with a margin and write fast enough for the track count (a short write test in the recording folder, removed after); the file system takes files over 4 GB; the backup drive is a different drive; the pre-roll fits in free memory; the computer is kept awake; and, where set, the console answers with matching names, play-track media and click are in place, and the stereo-mix device, MIDI port and remote ports are there. Each check is passed, a warning or a failure with a one-line reason; Preflight never blocks Record. The result shows in a panel and on the phone and is written as a report into the recording folder's `Reports/`. Never while recording. `osmt-cli preflight` (non-zero exit on a failure). Details in "Preflight and scheduled recording". | v0.8 |
| FR-46 | Record | Scheduled recording. An optional **schedule** in the show config: arm at a time (local clock, every day the show is open, or on one date), then start recording at a set time, or on the first signal after arming (with a latest start time), and optionally stop after a set number of minutes of silence once a set time has passed. Arming runs Preflight (FR-45), opens the device and starts the pre-roll, so a start on signal keeps the first notes. A scheduled recording creates its own recording folder (`<yyyy-mm-dd> <show name>` under the computer's recordings folder). The app keeps the computer awake while armed and while recording. The countdown and state show in the app and on the phone, with **Skip today**; the schedule never stops a recording that a person started. `osmt-cli record --schedule`. Details in "Preflight and scheduled recording". | v0.8 |
| FR-47 | Transport | Big clock. A **Big clock** window (any size, any monitor, full screen) readable from across the desk: the state as a colour (red frame recording, green playing, grey stopped), the recording time or playhead position, the time of day, and with a setlist the current song with its time against its target, ahead/behind for the set and the next song. Warnings appear only when they apply: disk time under 30 minutes, dropouts, the backup stopped, pre-roll with no signal. Each line can be switched on or off (app settings). The phone has the same view as a read-only **Clock** page, opened with the remote's PIN or the share code (FR-43). It only shows the status; it has no buttons. Later releases add their items to it (v0.8: the preflight result, FR-45, and the schedule's countdown, FR-46). Details in "Big clock". | v0.7 |
| FR-48 | Mixer | Channel strip. Each track (record and play) has a **strip**: **Off** (the default, no processing), **Light** (high- and low-pass filters, a four-band EQ, a compressor/limiter and an expander/gate, about 80 ns per sample) or **S-Channel** (Pre, Gate, De-esser, EQ and Compressor modules in any order, input and output gain and a limiter, several times the cost). The strip processes the track **only in the stereo mix (FR-39) and in bounces (FR-42)**: never the device outputs, a play track's send level, recorded or printed files, DAW exports or anything sent to the console. One strip per track for the whole show, part of the base mix and not of section mixes. Factory presets for each strip type, user presets, copy and paste to selected tracks. The DSP comes from VST_Craft's `breakers_dsp` (MIT/Apache-2.0). Details in "Channel strip". | v0.9 |

## Non-functional requirements

Reliability beats features: a recorder that drops one buffer during a show has failed.

| ID | Requirement |
| --- | --- |
| NFR-01 | **Real-time safety.** The audio callback never allocates, locks a mutex, does file or network I/O, or logs. It only copies samples to/from lock-free ring buffers and reads atomics. From v0.3 it may also mix play-track segment starts and the click (FR-30, FR-31) from memory that other threads prepared ahead, which is still copying and arithmetic only. From v0.6 the callbacks also compute the stereo mix (FR-39): gains, pans and a section-mix gain schedule (FR-40) prepared ahead by other threads and read from atomics or preloaded memory; arithmetic only. |
| NFR-02 | **Throughput.** Sustain 128 ch × 96 kHz × 32-bit (about 49 MB/s) to an SSD on a mid-range 2022 laptop. Target 64 ch × 48 kHz for v0.1 acceptance. |
| NFR-03 | **Buffering.** At least 2 s of audio buffered between callback and disk writer, so a slow disk write does not cause a dropout. Any overrun increments the dropout counter and is logged with a timestamp. |
| NFR-04 | **Crash safety.** WAV headers are rewritten with correct sizes every few seconds. If the app dies, every file is playable up to the last header update, and the session can be recovered on next launch. |
| NFR-05 | **Large files.** Files over 4 GB switch to RF64 automatically (a 3-hour 96 kHz 32-bit mono track is about 4.1 GB). |
| NFR-06 | **Platforms.** macOS 12+ (Apple Silicon and Intel), Windows 10/11 x64 (ASIO required, WASAPI fallback), Linux x64 (Ubuntu 22.04+). |
| NFR-07 | **Latency.** Playback output is sample-aligned across all channels. Round-trip latency is whatever the device buffer gives; the app adds none. |
| NFR-08 | **Startup.** App launches and shows meters in under 2 s. No network access required. |
| NFR-09 | **Disk safety.** Warn at 30 min remaining, stop cleanly (closing all files) when disk is nearly full rather than corrupting files. |
| NFR-10 | **Waveforms never affect recording.** Waveform peaks are computed on the disk-writer thread (recording) or a background thread (playback), never in the audio callback. The UI stays at 30 fps or more with 64 tracks recording. |
| NFR-11 | **Play tracks never affect recording.** Decoding, resampling and reading play-track media happen on non-real-time threads. A play-track underrun outputs silence for that track and is counted separately from recording dropouts; it never stops or delays recording. |
| NFR-12 | **The stereo mix never affects recording or the device outputs.** Drift and rate correction and the second device's stream run off the audio callbacks of the main device; the main callbacks only push stereo frames into a ring and never wait for it. A full ring drops stereo frames and is counted separately; a failed or removed stereo-mix device stops only the stereo mix. Recorded files, printed play tracks and device outputs are sample-identical with the stereo mix on or off. |
| NFR-13 | **Sharing never affects recording.** Bounces and downloads are refused while recording (a download in progress when Record is pressed is cut off); the report is written after the recording has stopped. Bounces, reports and the file server run on their own threads, never the audio callbacks or the disk writer. The writer's level statistics (FR-44) are arithmetic on samples it already has. |
| NFR-14 | **Preflight and the schedule never put a recording at risk.** Preflight never runs while recording, and its disk test writes only its own temporary file in the recording folder's `Recovery/`, removed when done. A scheduled start goes through the same Record as the button (record-safe rules, take numbering, never overwriting). A scheduled stop only ends a recording the schedule started, only after its stop time and its full silence period, and never during pre-roll. Missing the start (computer asleep, app closed) never stops the app from recording when it is next armed by hand. |
| NFR-15 | **Channel strips never affect recording or the device outputs.** Strips run only on the stereo mix's own thread (and its worker threads) and on the bounce thread, never in an audio callback; the callbacks only copy each track's samples into rings and never wait for them. A strip set that cannot keep up drops stereo-mix frames only, counted and shown; recorded files, printed play tracks and device outputs are sample-identical with strips on, off or overloaded. |

## Architecture

Four threads, connected only by lock-free ring buffers and atomics on the real-time path. The audio callback does the minimum; everything slow happens on other threads.

&#91;embedded content: engine threads · record and playback paths\]

**Threads**

1. **Audio callback** (owned by cpal). Input: copy the interleaved block into the capture ring, update per-channel peak atomics. Output: pull the interleaved block from the playback ring, apply mute/solo gains read from atomics, write zeros on underrun and count it.
2. **Disk writer.** Pops from the capture ring, de-interleaves, converts to the file sample format, appends to one buffered file per armed track. Rewrites headers every 5 s. Writes marker cue chunks on stop. Also computes waveform peaks for each track, sends them to the UI for live drawing, and appends them to the peak cache (NFR-10), and from v0.3 the levels the auto-marker detector needs (FR-27).
3. **Disk reader.** For playback, reads ahead from each track's file, interleaves into the playback ring, keeps the ring at least 2 s full. Handles seek and loop by flushing and refilling.
4. **UI / controller.** egui app. Sends commands (Arm, Record, Stop, Seek, AddMarker) to the engine over a channel; reads meters, transport position and counters from atomics at 30 fps, and new waveform peaks from the engine's event channel. Peak files for playback are loaded, or rebuilt if missing, on a background thread.

Dante, MADI and AVB need no special code: Dante Virtual Soundcard, a MADI card or the console's USB interface appears to the OS as an ordinary multichannel device, which cpal opens.

Recording and playback use separate cpal input and output streams. v0.1 and v0.2 run record or playback, not both at once.

**From v0.3 (FR-30, FR-31)**, the output stream also runs while recording whenever the show has play tracks or the click is on, on the same device as the input, and while stopped when the click is on, for practice. Play tracks and the click are rendered like this:

- **Fixed segments** are read ahead by the disk reader into the playback ring, exactly like playback, because their positions are known in advance.
- **Tied segments** can start at any moment (Go, a marker), too soon for a 2 s ring. A background thread keeps the first seconds of every segment that may start next in memory; the audio callback mixes from there from the start sample, while the disk reader catches up and takes over through the ring.
- **The click** is synthesized into memory ahead of time (one short buffer per sound and accent); the callback places clicks at exact samples from the current tempo, which it reads from atomics.
- Real-time rules are unchanged (NFR-01, NFR-11). The play-track outputs reach the console one output latency after their sample position; in playback of a recording, segments are placed from their current positions (FR-31), and a play-track offset setting (ms, default 0) can line them up with the recorded band if the round trip is audible.

**From v0.4 (FR-32, FR-33):** a **backup writer** thread writes the backup copy. The disk writer hands it each block it has written (a copy into a second ring, never blocking): when that ring is full, the backup is marked behind and then stopped, and the disk writer carries on. Printed play tracks travel from the output callback to the disk writer through one more ring (a copy per block, NFR-01) and are written by the disk writer like recorded tracks, placed by the output frame that matches the input frame.

**From v0.6 (FR-38 to FR-40):** the input callback adds each record track's live input into a stereo sum (mix gain and pan from atomics) and pushes stereo frames into a **mix ring**; the output callback does the same for play tracks (before their send level) and, in playback, for the recorded tracks. A **stereo-mix thread** adds the two by frame position, applies the master level and safety limiter, corrects drift and sample rate with `rubato` to the stereo-mix device, and feeds that device's stream through one more ring, kept short (about 20 to 50 ms) so headphones stay close to live. When the stereo pair is on the main device, the output callback writes the mix to those outputs directly and no correction is needed. Section mixes in playback use a gain schedule prepared ahead from the markers by a non-real-time thread; the callback switches at the marker's sample.

**Console connection** (FR-28) and the **remote** (FR-17) run on their own threads and reach the engine only through the app's controller.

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
| `symphonia` | v0.3 play tracks: decode AIFF, FLAC, MP3, OGG Vorbis and M4A/AAC on loading (MPL-2.0, GPL-3.0-compatible; approved 2026-12-04). |
| `rubato` | v0.3 play tracks: resample loaded files to the show's sample rate (MIT; approved 2026-12-04). v0.6: also drift and rate correction for the stereo-mix device (FR-39). |

WAV/RF64/BWF writing and reading is our own small crate (`osmt-wav`), because we need RF64, cue chunks and periodic header rewrites.

The v0.2 remote is a sixth crate, `osmt-remote`: the command and status model and the OSC and web servers. It has no audio or GUI dependencies; the app connects it to its controller.

v0.3 adds a seventh crate, `osmt-console` (FR-28): CSV parsing, console models, the X32/M32 and Wing OSC clients and the Yamaha client (TF, QL, CL, DM3, DM7), with the same boundaries as `osmt-remote` (no audio, GUI or engine dependencies). Auto-marker detection, setlist and pacing logic live in `osmt-core` as plain, testable state machines; media decoding and resampling live in `osmt-engine`. v0.4 adds the Allen & Heath client to `osmt-console`; no new crates or dependencies.

## Data formats

Two kinds of file: a reusable **show config** (tracks, names, channel numbers) and a **recording folder** per show that anyone can open in a DAW. One show config can drive many recording folders (FR-21).

**Folder layout**

```
Shows/
  MyTour.osmt                  # show config: track count, names, channel numbers (reusable)
  MyTour Media/                # v0.3: play-track audio, converted to WAV at the show's rate (FR-31)
    Intro Stem.wav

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
        Song 1.RPP             # v0.5: optional DAW project for the stems (FR-37)
      2026-12-05_Seattle.RPP   # v0.5: DAW project for the whole recording (FR-37)
    Reports/                   # v0.7: show reports (FR-44); v0.8: preflight reports (FR-45)
      Preflight 2026-12-05 19-30.html
      Show report 2026-12-05 23-12.html
    Peaks/                     # waveform peak cache (FR-12); safe to delete, rebuilt from the WAVs
      T001/
        Kick In_001.peaks
    Recovery/
      session.autosave.json    # written every 10 s while recording

Backup/                        # v0.4: the backup folder (FR-32), e.g. on a second drive
  2026-12-05_Seattle/          # same name, a complete recording folder of its own
    session.json
    Audio/T001/Kick In_001.wav ...
    Recovery/
```

A printed play track (FR-33) records like any track: `Audio/T001/Click_001.wav`.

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

**Version 2 (v0.3).** Both files move to `"version": 2` in v0.3, so v0.1/v0.2 refuse them rather than silently dropping the new settings on save. Version 1 files load and migrate with every new field at its default (no setlist, every track in record mode, auto-markers off, markers with source "manual"). A v1 file is only rewritten as v2 when it is saved. Version 2 is fixed as released in v0.3.0. Later releases may add **optional** fields to version 2 that older versions can ignore (v0.4: `print`, `allen_heath` for the Allen & Heath consoles, `backup`; v0.5: `trim_db`, `invert`, `pre_roll_s`, marker `bpm`, `time_sig` and `via`, take `pre_roll_samples`; v0.6: track `mix`, `section_mixes`, `stereo_mix`, song and marker `mix`; v0.7: take file `stats`; v0.7.1: track `console_channel`; v0.8: `schedule`, `preflight_listen_s`; v0.9: track `mix.strip`); a change that older versions could not read safely needs a new format version.

Show config v2 adds (all optional except where noted):

```json
{
  "format": "osmt-show",
  "version": 2,
  "tracks": [
    { "id": 1, "name": "Kick In", "channel": 1, "armed": true },
    { "id": 40, "name": "Stems L", "channel": 41, "mode": "play", "locked": true },
    { "id": 41, "name": "Click", "channel": 43, "mode": "play" }
  ],
  "auto_markers": { "enabled": false, "track_ids": null, "threshold_db": -50.0,
                    "silence_s": 10.0, "min_sound_s": 0.5, "mark_ends": true },
  "setlist": {
    "changeover_s": 30,
    "songs": [
      { "id": 1, "name": "Opener", "target_s": 245, "bpm": 128.0, "time_sig": [4, 4],
        "auto_start": false },
      { "id": 2, "name": "Ballad", "target_s": 300 }
    ]
  },
  "click": { "track_id": 41, "sound": "woodblock", "accent": true, "level_db": -6.0 },
  "segments": [
    { "id": 1, "track_id": 40, "file": "MyTour Media/Intro Stem.wav",
      "anchor": { "song": 1, "offset_s": 0.0 } },
    { "id": 2, "track_id": 40, "file": "MyTour Media/Walk-in.wav",
      "anchor": { "time_s": 0.0 } }
  ],
  "console": { "kind": "x32", "address": "192.168.1.50", "markers_on_scene_recall": false },
  "play_offset_ms": 0
}
```

- `mode`: `"record"` (default, omitted) or `"play"`. `armed` is ignored for play tracks. `locked` (play tracks; default false, omitted): segments on the track cannot be changed by hand (FR-31).
- `auto_markers.track_ids`: `null` means all armed tracks.
- `segments[].file`: relative to the `.osmt` file. `anchor` is either `{ "time_s": … }` (fixed, seconds from the record start) or `{ "song": <song id>, "offset_s": … }` (tied, FR-31). A segment whose track or song no longer exists is kept and shown as unplaced.
- `auto_start`: whether an auto-marker may start this song's tied segments (FR-31); default false, so only Go and manual, remote or console markers start them.
- `console.kind`: `"x32"` (also M32), `"wing"` or `"yamaha"` (TF, QL, CL, DM3, DM7).
- v0.4: an Allen & Heath console is written as `allen_heath` in place of `console`, with the same fields plus `midi_channel` (1–12, the console's base MIDI channel; default 1 for dLive, 12 for Avantis): `"allen_heath": { "kind": "dlive", "address": "192.168.1.70", "markers_on_scene_recall": false, "midi_channel": 1 }` (`kind` `"dlive"` or `"avantis"`). Version 0.3 refuses `console.kind` values it does not know but ignores unknown keys, so it still opens these shows and the recordings made with them (without a console set). A `console` with an A&H kind is also accepted on load.
- v0.4: `print` (play tracks; default false, omitted): record what the track sends (FR-33). Version 0.3 ignores it, and drops it if it saves the show.
- v0.5, per track: `trim_db` (−24.0 to 24.0; default 0, omitted) and `invert` (default false, omitted): playback trim and polarity (FR-34), e.g. `{ "id": 3, "name": "Snare Top", "channel": 5, "trim_db": -3.5, "invert": true }`. Out-of-range trims are clamped on load.
- v0.5, top level: `pre_roll_s` (1 to 60; omitted when pre-roll is off): pre-roll length (FR-35).
- Older versions ignore the v0.5 fields, and drop them if they save the show.
- v0.6, per track: `trim_db` is read only on play tracks, as their send level (FR-34); on a record track it is dropped on load. `invert` is no longer written: on load it becomes `mix.invert`. A track's base mix (FR-38) is an optional `mix` object, each field optional and omitted at its default: `level_db` (−90 to 10, default 0; −90 means off), `pan` (−1.0 = 100 L to 1.0 = 100 R, default 0), `mute` (default false), `invert` (default false), e.g. `{ "id": 3, "name": "Snare Top", "channel": 5, "mix": { "level_db": -4.5, "pan": 0.2, "invert": true } }`. Out-of-range values are clamped on load.
- v0.6, top level: `section_mixes` (default false, omitted): FR-40 switched on; `stereo_mix` (omitted at its defaults): `{ "master_db": 0.0 }`. The stereo-mix device and channel pair are app settings, not part of the show.
- v0.6, per setlist song: an optional `mix` snapshot (FR-40), a list of `{ "track_id": 1, "level_db": -6.0, "pan": -0.3, "mute": false, "invert": false }` with the same optional fields and defaults as the track `mix`. Tracks not listed (e.g. added later) use the base mix; entries for tracks that no longer exist are ignored and kept.
- Version 0.5 ignores the v0.6 fields; it plays play tracks at the same send level, record tracks at unity and nothing inverted, exactly as 0.6 does on the device outputs.
- v0.7.1, per track: `console_channel` (optional, omitted by default): the console channel strip the track's name, color and mix come from (FR-28, FR-41), a number from 1, or `"none"` for a track on no strip (e.g. an input sent straight to the recorder). Without it a track takes the console channel with its channel number. A value equal to the track's channel is not written; `0` is dropped on load. Older versions ignore it (and drop it if they save the show).
- v0.8, top level: an optional `schedule` (FR-46), omitted when there is none: `{ "enabled": true, "date": null, "arm_at": "19:30", "start": "signal", "start_at": "20:00", "stop_after_silence_min": 10, "stop_not_before": "22:30" }`. Times are local `"HH:MM"`; `date` (`"yyyy-mm-dd"`) limits it to one day, `null` means every day the show is open. `start` is `"time"` (record at `start_at`) or `"signal"` (record on the first signal after `arm_at`, at the latest at `start_at`; `start_at` may be `null`). `stop_after_silence_min` (`null` = never stop by itself) and `stop_not_before` (`null` = any time) set the automatic stop. An optional `start_level_db` (−60 to −10, omitted at the default −40) is the start-on-signal level. The recordings folder it creates folders in is a computer setting, not part of the show. Older versions ignore it.
- v0.8, top level: `preflight_listen_s` (5 to 60; omitted at the default 10): how long Preflight's signal check listens (FR-45). Out-of-range values are clamped on load. Older versions ignore it.
- v0.9, per track: an optional `strip` inside the track's `mix` (FR-48), omitted when the track has none; a strip switched Off with its settings kept is stored with `"on": false`. It holds `"type"` (`"light"` or `"s_channel"`) and that type's settings in osmt's own field names (never VST_Craft's plugin state), every field optional and omitted at its default, out-of-range values clamped on load, unknown fields ignored, e.g. `"mix": { "level_db": -3.0, "strip": { "type": "light", "hpf_hz": 100, "lmf": { "gain_db": -3.0, "freq_hz": 400, "q": 1.5 }, "comp": { "threshold_db": -18, "ratio": 4 } } }`.
  - *Light*: `on` (default true; false keeps the settings but bypasses), `hpf_hz` and `lpf_hz` (`null`/omitted = off; 16–350 and 3000–22000), `eq_on`, `hf` and `lf` (`gain_db` ±15, `freq_hz`, `bell`), `hmf` and `lmf` (`gain_db`, `freq_hz`, `q`), `comp` (`on`, `threshold_db` in dBFS, `ratio`, `release_s`, `fast`), `gate` (`on`, `threshold_db`, `range_db`, `release_s`, `fast`, `gate` = gate rather than expander), `dyn_first` (dynamics before the EQ), `filters_to_dyn` (the filters ahead of the dynamics, wherever the EQ is), `eq_to_sidechain` (the EQ keys the dynamics instead of shaping the output), `output_db` (±24).
  - *S-Channel*: `on`, `order` (the five modules, e.g. `["pre", "gate", "ds", "eq", "comp"]`), and per module an object with its `on` and settings: `pre` (filters with slope and resonance, Thump, saturation type and amount), `gate` (expander or gate, threshold, floor, close, attack, release, side-chain filters), `ds` (two bands: shape, frequency, threshold), `eq` (high, mid, tone and low bands: type, gain, frequency, Q), `comp` (type, threshold, ratio, attack, release, mix, output, side-chain filters); `input_db`, `output_db`, `limit_on`, `limit_db`. The tracks are mono, so stereo, dual-mono and mid/side modes, external side chains, listen and monitor modes and the phase switch are not stored.
  - User presets are an app setting (one file per strip type in the app's settings folder), not part of the show. Version 0.8 ignores `strip` and plays without strips; it drops the strips if it saves the show.

Session v2 adds to each marker a `source` (`"manual"`, `"remote"`, `"auto"`, `"console"`, `"go"`), an optional `kind` (`"song_start"`, `"song_end"`, absent for plain markers) and an optional `song` (setlist song id), and where the show folder was, for finding play-track media:

```json
"markers": [
  { "id": 1, "take": 1, "position_samples": 480000, "name": "Opener",
    "source": "go", "kind": "song_start", "song": 1 },
  { "id": 2, "take": 1, "position_samples": 12240000, "name": "Opener end",
    "source": "auto", "kind": "song_end", "song": 1 }
],
"show_folder": { "path": "D:/Shows/MyTour", "relative": "../../Shows/MyTour" }
```

v0.4 adds to the session an optional `backup`: in the main copy, `{ "path": "E:/Backup/2026-12-05_Seattle" }`, and in the backup copy, `{ "of": "D:/Recordings/2026-12-05_Seattle" }`. It is information only (shown in the app); neither copy needs the other. Printed files are listed in `takes[].files` like recorded ones, with the play track's `track_id`.

v0.5 adds to the session (all optional, omitted when unset; older versions ignore them):

- Per marker, `bpm` (a number, as in the setlist) and `time_sig` (`[beats, note]`, as in the setlist): the tempo of the section that starts at the marker (FR-30). `time_sig` is only stored with a `bpm`. A marker without them keeps the tempo of the section before it.
- Per marker, `via`: `"midi"` for a marker placed by a MIDI program change (FR-36). Such markers have `"source": "remote"` (or `"go"` when the program change acted as Go), because versions before 0.5 refuse marker sources they do not know; the app shows them as MIDI.
- Per take, `pre_roll_samples`: how many samples of the take came before Record was pressed (FR-35), on the first take of a recording only. Fixed segments of play tracks (FR-31) are placed from the take's start plus `pre_roll_samples`; versions before 0.5 place them from the take's start.

```json
"takes": [
  { "id": 4, "start_sample": 0, "pre_roll_samples": 480000, "...": "..." }
],
"markers": [
  { "id": 7, "take": 4, "position_samples": 960000, "name": "Opener",
    "source": "go", "kind": "song_start", "song": 1, "bpm": 128.0, "time_sig": [4, 4] },
  { "id": 8, "take": 4, "position_samples": 9600000, "name": "Bridge",
    "source": "manual", "bpm": 124.0, "time_sig": [4, 4] },
  { "id": 9, "take": 4, "position_samples": 14400000, "name": "Program 5",
    "source": "remote", "via": "midi" }
]
```

v0.6 adds to each marker an optional `mix` snapshot (FR-40), in the same form as a setlist song's `mix`. It is copied from the song when a song start marker is placed, and written or changed by mixer edits in that section; it goes into `session.json` only, never into a WAV. Versions before 0.6 ignore it.

v0.7 adds to each file of a take an optional `stats` (FR-44), measured by the disk writer over the whole file: `peak_db` (sample peak in dBFS, −144 for digital silence), `rms_db` (average level in dBFS), `clips` (number of clipped runs: two or more consecutive samples at or above −0.1 dBFS) and `signal` (whether any sample reached −60 dBFS). Files of a crashed recording, and printed files, may lack it. Versions before 0.7 ignore it.

```json
"files": [
  { "track_id": 1, "file": "Kick In_001.wav",
    "stats": { "peak_db": -3.2, "rms_db": -24.8, "clips": 0, "signal": true } }
]
```

Marker `position_samples` stays relative to the start of its take, as in v1 (the same offset as the WAV cue point). `show_folder` is the folder of the `.osmt` used for the recording (absent if it was never saved): `segments[].file` in the session's show snapshot is relative to it. Playback tries `path`, then `relative` (from the recording folder), then asks the user to locate the folder. Where segments played is not stored: playback places them from the current show (FR-31).

**Console CSV** (FR-28). One row per channel: `channel,name[,color]`. Comma, semicolon or tab separated; quotes allowed around names; a first row that does not start with a number is a header and is skipped; colors as `#RRGGBB` or a preset name (red, orange, yellow, green, cyan, blue, purple, pink, …). Rows with a channel number of 0 or above 256 are reported and skipped.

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

**v0.3 additions** (FR-27 to FR-31), following the same rules:

| Action | OSC address | Phone page |
| --- | --- | --- |
| Go: start the next song (marker + its tied segments) | `/osmt/go` | Go button |
| Choose the next song (setlist number, 1-based) | `/osmt/song/next` with an int | song list |
| Auto-markers on / off | `/osmt/automark/on`, `/osmt/automark/off` | switch |
| Click on / off | `/osmt/click/on`, `/osmt/click/off` | switch |
| Set the click tempo | `/osmt/tempo` with a float BPM | from the tap result |
| Tap tempo | `/osmt/tap` (timed when it arrives, so less precise) | Tap button, timed on the phone; only the BPM is sent |

On/off use separate addresses because a lone `0` argument is a button release (see above). Go is refused (with a status message) when not recording or at the end of the setlist; a second Go within 2 s is ignored, so a double press cannot skip a song. The status adds: current and next song, time in the song and its target, ahead/behind the set, the song's BPM, the click tempo and on/off, the last tapped BPM, auto-markers on/off, and whether the next song is waiting for Go.

**v0.4 additions:** the status adds the backup state (`off`, `ok`, `behind`, `stopped`) and the backup drive's disk time (OSC `/osmt/status/backup`, `/osmt/status/backupdisk`). No new commands.

**v0.6:** the mixer, the stereo mix and the console grab stay at the computer; no new remote commands.

**v0.7:** no new remote commands. The web server also serves the download-only **Files** page (FR-43) when Share is on, with its own code, and a read-only **Clock** page (FR-47) that the PIN or the share code opens; see "Bounce, sharing and show report" and "Big clock".

**v0.8 additions:** the status adds the preflight result (passed, warnings, failed, with the failed and warning checks' names) and the schedule (state: off, waiting, armed, recording, done, skipped; the next time and what happens then). The phone's Show page shows them; **Skip today** (OSC `/osmt/schedule/skip` with int `1`) cancels the rest of today's schedule and never stops a recording.

**v0.9:** no new remote commands; strips are set in the app only (FR-48).

**v0.5 additions:**

| Action | OSC address | Phone page |
| --- | --- | --- |
| Set the current section's tempo (FR-30) | `/osmt/tempo/section` with a float BPM | Set section button under the tap pad |
| Rename a marker (FR-10) | none | Rename on the Show page's last-marker line, or tap a marker in the list |
| Delete a marker (FR-10) | none | tap a marker in the list, then confirm |

The status adds the current section's marker name, BPM and time signature.

**Phone page layout (v0.5).** The page has a page bar at the top; the pages are built so more can be added later (each keeps its scroll position). The page switches to Show by itself when recording starts, and can be switched back by hand.

- **Show** (fits one phone screen without scrolling): status (mode, position, take, disk time, dropouts, backup); the current and next song with pacing; **Go** and **Marker** side by side (Marker adds an unnamed marker in one press); a **last marker** line under them with the latest marker's name, time and BPM and a **Rename** button, which opens a name box over the page (OK and Cancel; the name is saved with OK, also while recording, FR-10; no delete on this page); Record, Splice and Stop; click and auto-marker switches; then, below a clear gap and divider, the **tap pad** in a card of its own (full width, nothing else inside it and nothing below it but its result), so a stray touch near it cannot press another button; under the pad, the tapped BPM against the section's, with **Set section** and **For click** buttons that stay disabled while a tap run is in progress (until 2 s after the last tap).
- **Playback**: Start, Previous, Next, Play and Loop; the marker name field and Marker button; the marker list (tap a marker to go to it, rename it or delete it).

## Auto-markers (FR-27, v0.3)

- **Level.** The disk writer measures each chosen track's RMS over 10 ms windows; the loudest chosen track's value is the window level. Tracks that are unavailable (FR-22) or not recording are ignored.
- **States.** *Waiting for silence* (at record start) → *silent* once the level has stayed below the threshold for the silence length → *in song* after the level stays above it for the minimum sound time; the start marker goes at the first window above the threshold. In a song, a stretch below the threshold as long as the silence length ends it; the end marker goes at the start of that stretch. A manual, remote, console or Go song start puts the detector *in song*.
- **Splices.** Markers can land in an earlier take than the current one (e.g. a splice during the silence). They are saved in `session.json` like any marker; a take whose file is already closed does not get the marker in its cue chunk, because the app never reopens a finished WAV.
- **Settings** in the show config (`auto_markers`) and in the app's Auto-markers panel: on/off, tracks, threshold, silence length (default 10 s), minimum sound (0.5 s), mark song ends (on).

## Setlist and pacing (FR-29, FR-30, v0.3)

- **Editing.** A Setlist panel in the app: add, remove, reorder, rename songs; target as m:ss; BPM; time signature; changeover; auto-start (FR-31). Pasting a list (one song per line, optional `name<TAB>m:ss<TAB>bpm`) fills it.
- **During the show.** The next song is the one after the last started song, unless the user picks another (app or remote). A song start marker of any source takes the next song's name and id. When the setlist is used up, song starts are named Song N again.
- **Pacing.** Planned start of song *k* = actual start of the first song + the sum of target and changeover of every setlist song before *k* (songs without a target count as 0). At each song start, ahead/behind = planned − actual start. While a song runs past its target, the behind value grows live. Shown in the app's transport bar and on the phone as e.g. "1:20 behind" or "0:45 ahead".
- **Click and tap.** See FR-30. Click tempo changes take effect at the start marker's sample; the tapped BPM is display-only until the user applies it to the click or saves it to the song (v0.5: or to the section, see "Section tempo"; the one exception is a section without a tempo, which a tap run fills).

## Section tempo (FR-30, v0.5)

- **Sections.** A marker with a `bpm` starts a section at that tempo (and its `time_sig`, default 4/4). A marker without one continues the section before it. The **current section** is the latest marker at or before the current position: the record position while recording, else the playhead.
- **From the show.** A marker placed for a setlist song (song start of any source) copies the song's BPM and time signature when it is placed, if the song has a BPM. Later edits to the setlist do not change markers already placed.
- **Tap tempo.** A tap run ends 2 s after its last tap (from the app, hotkey T, OSC `/osmt/tap` or the phone's BPM reports). When a run with a result ends and the current section's marker has no BPM, the result (a whole number, as tap results are) is written to that marker, with a time signature from, in order: the marker's linked song, the click, else 4/4. If the marker already has a BPM, nothing is written: the app and the phone show the tapped BPM against the section's (e.g. *124 BPM (section 128, −4)*), and **Set section** (next to Use for click and Save) writes it to the marker on request. Tapping never places a marker, so tapping a song again to check it never adds markers or changes a stored tempo.
- **No marker yet.** Before the first marker of the recording, or with no recording open, there is no section: Set section is disabled ("Add a marker first") and nothing is filled in; Use for click and Save still work.
- **Editing.** The marker list shows each marker's BPM and time signature and lets the user set, change or clear them, also while recording (through the disk writer, as renaming, FR-10). Tempos go into `session.json` only, not the WAV cue chunks.
- **Use.** The DAW export (FR-37) turns marker tempos into its tempo map. The click (FR-30) still follows the setlist songs as before.

## Pre-roll (FR-35, v0.5)

- **Default.** New shows have pre-roll on at 30 s (`pre_roll_s: 30`). Switching it on uses 30 s. A show without `pre_roll_s` (older shows, or switched off) has it off.
- **Buffer.** While the input stream runs and the app is not recording, the writer keeps a ring in memory with the last pre-roll seconds of every available record track (armed or not, so arming just before Record still gets the pre-roll) and of every printed play track. Memory is 4 bytes per sample: 64 tracks × 48 kHz × 30 s ≈ 369 MB. If the setting would need more than 1 GiB, the pre-roll is shortened to fit and the app says so.
- **Waiting for a signal.** Until a sample on one of the kept record channels reaches -80 dBFS, the writer drops the input instead of keeping it and takes no memory; the app shows "no signal" on the pre-roll button and `osmt-cli record` says nothing was pre-rolled. This keeps digital silence (cable not plugged in, the wrong device) out of memory and out of the take. The first sample with a signal opens it, and it stays open until the buffer is cleared.
- **Record.** The first take starts at the oldest kept sample (at most the pre-roll length before the press). Its files start with the pre-roll audio; `start_sample` and the BWF time reference count from there, and `pre_roll_samples` says where Record was pressed. The recording time shown counts from the take's start. After the press, the writer writes the kept audio in blocks between its normal reads of the capture ring, so the capture ring never fills while the pre-roll goes to disk (NFR-03); new input keeps being added behind the kept audio until it has all been written.
- **Changes.** Changing the device, sample rate or buffer size opens a new input: the buffer is cleared and waits for a signal again, so audio from the wrong device is never pre-rolled. Changing the kept tracks also clears it. Switching pre-roll off frees its memory.
- **Remote.** Record from the phone or OSC is pre-rolled the same way.

## MIDI markers (FR-36, v0.5)

- **Setting.** Options → MIDI: on/off, input port (by name, remembered per computer), MIDI channel (1–16 or all) and the action for a program change: *Marker* (default, named *Program N*), *Song start* (named from the setlist, starts tied segments if the song allows auto starts, like a manual song start) or *Go*. Bank select messages are ignored; the program number alone is used.
- **Reading.** A MIDI input thread parses the port's messages (running status included); only program changes on the chosen channel are used, everything else is ignored. Nothing is ever sent to a MIDI port. Markers go through the controller like remote markers, so they follow the same rules (only while recording, double-Go guard).
- **Port loss.** If the port disappears (e.g. a USB MIDI interface is unplugged), the app shows a warning and reconnects when a port with the same name returns.
- **Tests** use a simulated MIDI source behind the same interface as `midir`, so no MIDI hardware is needed.

## DAW export (FR-37, v0.5)

- **What is written.** One audio track per track with audio in the range (recorded, and printed play tracks), in lane order (FR-26), with its name, color (FR-25), trim as track volume and polarity invert (FR-34) where the format has them. v0.6: the track volume, pan, mute and polarity come from the base mix (FR-38) instead; in Reaper, section mixes (FR-40, when on) become volume, pan and mute envelopes that step at each marker with a snapshot; DAWproject gets the base mix only. The mix is written only when **Include the mix** is ticked (in Export for DAW and the selection export's "Write a DAW project" option; on by default, the last choice remembered as an app setting); unticked, every track is at 0 dB, centred, unmuted and not inverted, with no envelopes. Each take's file is placed as an item or clip at the take's position on the timeline; files of a selection export are placed at 0. Markers become project markers with their names; a song start with a matching song end also becomes a region where the format has regions (Reaper). The tempo map: each marker with a BPM is a tempo and time-signature change at its position; before the first one, the first known tempo applies, else 120 BPM 4/4. The project's sample rate is the recording's.
- **Formats.** Reaper: a `.RPP` text project for Reaper 6 and later. DAWproject: a `.dawproject` file (version 1.0: a zip with `project.xml` and `metadata.xml`) with the audio referenced as external files, not embedded. The exact fields of each format are checked against its documentation and by opening the result in the DAW during the milestone.
- **Paths.** Audio is referenced relative to the project file (`../Audio/T001/Kick In_001.wav`), so the whole recording folder can be moved or copied.
- **Safety.** Runs on a background thread with progress; never modifies a source file, never overwrites a file (an existing name gets ` 2`, ` 3`…), and writes nothing outside `Exports/`.
- **Command line.** `osmt-cli export --folder <folder> --daw reaper|dawproject` writes a project for the whole recording; with `--range`, `--take` or `--sections`, `--daw` also writes a project next to each set of exported stems. v0.6: the mix is included unless `--no-mix` is given.

## Mixer and stereo mix (FR-34, FR-38, FR-39, v0.6)

- **Two levels per play track.** The **send level** (FR-34) is what the console gets on the device output: set by the user, default 0 dB, never grabbed and never part of a section mix. The **mix level** is only for the stereo mix: grabbed from the console and changed per section like every other track's. Record tracks have only a mix level; on the device outputs they always play at unity.
- **Mutes.** The lane **M/S** are listening switches: they apply to the output that is playing (the device outputs, or the stereo mix while it is on). The **mix mute** belongs to the mix (base, section or grabbed) and applies to the stereo mix only. In the stereo mix a track sounds when neither mutes it and the solo rules allow it.
- **What goes into the stereo mix.** Record tracks: their live input while recording or stopped with the input running, their files in playback. Play tracks: their segments and click after the lane is summed and before the send level and lane limiter. Each track's sample × mix level × polarity is panned with constant power (−3 dB at the centre) into L and R; the master level and a safety limiter (no output above full scale; limited samples are counted and shown) follow. The pan of a track on a stereo-linked console pair comes from the console like any other.
- **Faders.** The mixer's fader scale is console-like (finer near 0 dB); Shift drags finely, double-click resets to 0 dB, and a typed value is accepted. Level changes are ramped over about 10 ms in the callback so they never click.
- **Output.** Options → Stereo mix: on/off, the device (any host's output device; on Windows with an ASIO main device, a WASAPI device or a pair of the ASIO device's own outputs, since only one ASIO driver can run at a time) and the channel pair. A pair on the main device needs no clock correction; a pair that a track also uses shows a warning.
- **The switch.** A **Stereo mix** button in the transport (and in the Mixer view). In playback it routes the playback to the stereo mix instead of the device outputs. While recording, it adds the stereo mix to the headphones and never mutes the device outputs (the band needs the click and the play tracks). It is off at each start of the app.
- **Latency.** Live inputs reach the stereo mix about 20 to 50 ms late, plus the devices' own buffers: fine for checking a recording, not for performing to. The manual says so.
- **Failure.** A stereo-mix device that stops, is removed or cannot keep up stops the stereo mix with a warning (and reconnects when it returns, like a MIDI port); the main device, recording and device outputs carry on untouched (NFR-12).
- **Command line.** `osmt-cli play --stereo-out <device>[:<left channel>]` plays back to a stereo mix of the show's base mix; `osmt-cli record --stereo-out …` adds a headphone mix of the live inputs.

## Section mixes (FR-40, v0.6)

- **Snapshots.** A snapshot holds mix level, pan, mute and polarity for the tracks it lists; a track not listed uses the base mix. Snapshots are made by grabbing from the console (FR-41), by mixer edits in a section, or by copying (Save to song; a song's snapshot copied to its start marker).
- **Sections.** As for tempo (FR-30): the current section is the latest marker at or before the current position. A marker without a snapshot continues the mix before it. Before the first marker, the base mix applies and is what mixer edits change.
- **Switch.** With Section mixes off, the base mix applies everywhere, edits change the base mix, and snapshots stay stored but unused. The switch is saved in the show (`section_mixes`).
- **While recording.** A song start marker for a song with a snapshot gets a copy when it is placed and the stereo mix changes at once. Edits go to the current section's marker through the disk writer (it owns the session), into `session.json`.
- **In playback.** A non-real-time thread prepares a gain schedule from the markers' snapshots; the callback switches gains at each marker's exact sample with a ramp of about 10 ms, through seeks, loops and splices. Edits change the current section's marker in `session.json` at once.
- **Setlist.** The Setlist window shows which songs have a snapshot, with **Grab mix** (FR-41) and **Clear mix** per song. The mixer shows the current section and its song, with **Save to song** when the section's marker belongs to a setlist song. The marker list shows which markers have a snapshot and can clear one.

## Bounce, sharing and show report (FR-42 to FR-44, v0.7)

**Bounce (FR-42).**
- **What is rendered.** The stereo mix as playback with the stereo mix on would play it: every record track's files and every play track's segments, each × its mix level and polarity, panned with constant power, summed, × the master level. Section mixes (when on) switch at each marker's exact sample with the same 10 ms ramp. Lane mute and solo are listening switches and are ignored, so a soloed lane never spoils a bounce. The click is left out unless **Include the click** is ticked; then the click's play track plays its printed file (FR-33) in each take where it was printed, moved by the play offset like the segments, and a click that was not printed cannot be bounced (the bounce says so). Takes join seamlessly across splices. The gains, pan law and ramps are the same code as the stereo mix's, so a bounce sounds like the playback.
- **Offline.** A background thread reads the files and renders faster than real time; nothing goes through a device or the audio callbacks, and no device needs to be open. Bouncing is refused while recording (NFR-13).
- **Ranges.** The whole recording (one file); the selection (FR-24); **each song**: from a song start marker to its song end marker, else to the next song start, else to the end of the recording, named after the song and numbered in setlist order; **each section**: every marker-to-marker section, as in the batch stem export (FR-16).
- **Formats.** WAV (24-bit, stereo, with a BWF `bext` time reference), FLAC (24-bit), MP3 (LAME; constant bit rate 128, 192, 256 or 320 kbps, default 256; joint stereo; a LAME/Xing header with the encoder delay and padding, so players that support it play gaplessly). The recording's sample rate is kept, except MP3 above 48 kHz, which is resampled to 48 kHz (`rubato`).
- **Loudness.** With **Normalize** on (default; target −16 LUFS, adjustable from −23 to −9), a first pass measures each file's integrated loudness (EBU R128, `ebur128`), and the second pass applies one gain per file and a true-peak limiter (4× oversampled, look-ahead) so no file exceeds −1 dBTP. Off, the master level applies and the stereo mix's safety limiter keeps samples under full scale. The bounce dialog shows each file's loudness and how much was limited.
- **Tags.** Title (the song, section or "<show name> <date>"), album ("<show name> <date>"), track number (song or section order), date, and "Open Soundcheck MT" as encoder. WAV: `LIST`/`INFO`; FLAC: Vorbis comments; MP3: ID3v2.3, written by the app.
- **Files.** `Exports/Mix <yyyy-mm-dd hh-mm>/01 Opener.mp3`, with names sanitized like track file names (FR-05). Each file is written as `<name>.part` and renamed when complete; Cancel removes only the unfinished `.part` file of the bounce. Never overwrites (a folder that exists gets ` 2`, ` 3`…), never changes a source file, writes nothing outside `Exports/`.
- **App.** Export → **Bounce mix…** (range, format, bit rate, normalize and target, include the click), also on the selection's menu; progress with Cancel; when done, **Open folder** and, with Share on, the share QR code.
- **Command line.** `osmt-cli bounce --folder <folder> [--songs | --sections | --range <start>-<end>] [--format mp3|flac|wav] [--bitrate 256] [--lufs -16 | --no-normalize] [--click]`; the whole recording by default.

**Sharing to phones (FR-43).**
- **Switch.** Options → Remote has a **Share** switch, off by default and remembered. With Share on, the web server runs (on the remote's TCP port) even when the remote's commands are off; OSC is not involved.
- **Share code.** A 6-character code (letters and digits without look-alikes), separate from the remote's PIN and changeable. It opens only the Files page and its downloads, and the read-only Clock page (FR-47): no commands, no transport, no markers. The same lockout applies (5 wrong codes, 60 s per address). The app shows a QR code with the Files page address and the code, so the band scans it and downloads without typing.
- **Files page.** Lists the open recording folder's bounces (each bounce folder with its files, sizes and lengths) and show reports, newest first; tap to download, or **All** for a bounce folder as one zip (stored, not compressed). It works in current Safari and Chrome on a phone and needs no internet access.
- **Safety.** The server keeps a list of the files it offers (bounces under `Exports/` and reports under `Reports/` that the app wrote) and serves only those, by an index in the list; a path in a request is never opened. Files still being written (`.part`) are never listed. Downloads are refused while recording, and a download in progress when Record is pressed is cut off (NFR-13). Downloads are logged with the address.
- **Command line.** Not in `osmt-cli`.

**Show report (FR-44).**
- **Statistics.** While writing, the disk writer keeps per track and take file: the sample peak, the sum of squares (for the average level), clipped runs (two or more consecutive samples at or above −0.1 dBFS) and whether any sample reached −60 dBFS. They are stored as `stats` on the take's file in `session.json` when the take is closed (and at each autosave). Pre-roll samples count; printed files are measured the same way.
- **Report.** A single self-contained HTML file (styles inline, no script, no external resources; prints on A4 and Letter), `Reports/Show report <yyyy-mm-dd hh-mm>.html`, written after each recording stops and opened from the app's Takes panel. It shows: show name, recording folder, device, sample rate and format; start and stop times, total length, takes and splices with their start times; dropouts, backup state and result, printed frames written as silence; the setlist with planned and actual song lengths and how far ahead or behind; the markers; and a table of every recorded track (number, name, channel) with peak, average level, clipped runs and a **No signal** flag. Tracks that clipped or never had a signal are listed again at the top, as warnings.
- **Older recordings.** **Make report** (Takes panel) and `osmt-cli report --folder <folder>` make a report for any recording folder; files without `stats` are measured from their WAVs on a background thread with progress (the results are not written back into `session.json`).
- **Never** reopens a WAV for writing; the report is the only file written, in `Reports/` (created when first needed), never overwriting.


## Big clock (FR-47, v0.7)

- **Window.** View → **Big clock** (and a transport button) opens a separate window that can be moved to another monitor, resized or made full screen; its position, size and lines are app settings, and it reopens where it was. Text scales with the window. Closing it changes nothing else.
- **Lines**, each switchable, in this order:
  - **State and main time**: recording time (from the take's start, so it includes the pre-roll, as in the transport) while recording; the playhead position in playback; the last position when stopped. Red frame and "REC" while recording, green while playing, grey when stopped.
  - **Time of day**, 24-hour or 12-hour (follows the app setting).
  - **Song**: the current setlist song (FR-29), time in the song against its planned length, turning amber past it; **Set**: ahead or behind for the set; **Next**: the next song and whether it waits for Go. Shown only with a setlist.
  - **Warnings** (one line, only when one applies, most serious first): disk time under 30 minutes (main or backup), dropouts since Record, backup stopped, pre-roll waiting for a signal, play-track underruns.
- **Phone.** The web remote gets a **Clock** page with the same lines, sized for a phone held sideways, updated with the status (about 4 times a second). It has no buttons. It opens with the remote's PIN, which also gives the other pages, or with the share code, which gives only the Clock and Files pages, so a drummer or stage manager can see the clock without control of the recorder. The page asks the browser to keep the screen on where it can.
- **Never** a source of commands: neither the window nor the Clock page changes anything. The window reads the same controller state as the transport, on the GUI thread.
- **Later additions** go here as their features arrive: v0.8 adds the preflight result (a red line while a check has failed) and the schedule (Armed, "Starts in 12:40", "Waiting for signal", "Stops after 10 min of silence").

## Preflight and scheduled recording (FR-45, FR-46, v0.8)

**Preflight (FR-45).**
- **Checks.** Each check gives passed, warning or failed with a one-line reason:
  - *Device*: opens at the show's sample rate; the buffer size; on Windows, an ASIO driver.
  - *Tracks*: every armed record track is available (FR-22); tracks sharing a channel (warning); at least one track armed.
  - *Signal*: listens for 10 s (5 to 60, the show's `preflight_listen_s`): an armed record track that never reaches −60 dBFS is a warning ("no signal: muted, unpatched or not playing yet?"); one that clips is a warning with its peak.
  - *Disk*: for the main and the backup drive, the recording time left against the planned show length (the setlist's planned total, else 3 hours) × 1.5; a write test (about 10 s, at 3 times the rate the armed tracks need, to a temporary file in `Recovery/`, flushed to the drive and then removed) must reach that rate; a FAT32 drive is a failure (no files over 4 GB); a network drive is a warning; the backup on the same drive as the main copy is a warning.
  - *Memory*: the pre-roll (FR-35) fits in free memory with 1 GiB to spare.
  - *Power*: the computer is kept awake (FR-46); running on battery is a warning where the system reports it.
  - *Where set*: the console connects and its channel names match the show's (the differences listed); every play track's media is converted and in place, and the click track is available; the stereo-mix device and the MIDI input port are present; the remote and share ports could be opened.
- **Never blocks.** Record works whatever the result; the engineer decides. A failure shows in red in the panel and the transport until the next Preflight or Record.
- **When.** The **Preflight** button (Takes panel and transport menu), automatically when a schedule arms, and from the phone's status. Never while recording (NFR-14).
- **Report.** `Reports/Preflight <yyyy-mm-dd hh-mm>.html` in the recording folder, in the same style as the show report (FR-44), with every check, the levels heard per track and the device and drive details. Without a recording folder yet, Preflight asks for one (or uses the schedule's). The show report links the latest preflight report of the same recording folder.
- **Command line.** `osmt-cli preflight --show <show.osmt> --out <recording folder> [--listen <s>]`: prints each check, writes the report, exits with 0 (passed or warnings) or 1 (a failure).

**Scheduled recording (FR-46).**
- **Setting.** Show editor → Schedule: on/off; every day or one date; **Arm at**; **Start** at a time, or on the first signal after arming (latest start time optional); **Stop** never by itself, or after N minutes of silence (1 to 60) not before a time. A schedule edit while armed applies at once.
- **Folder.** The schedule's recording folder is `<yyyy-mm-dd> <show name>` (sanitized like file names; ` 2`, ` 3`… if it exists) under the **recordings folder**, an app setting (Options; default the parent of the last recording folder). It is created at arming, so the preflight report goes into it.
- **Arming.** At the arm time (or when the show opens between the arm time and the latest start, or the stop time): the device opens if needed, Preflight runs and the pre-roll starts listening (FR-35, on at least 10 s while a schedule is armed). The transport shows **Armed** with a countdown or "Waiting for signal". Armed after its start time has passed (the app opened late, or the computer was asleep at the start time), it does not start by itself: it shows the missed start and a person starts the recording.
- **Start on signal.** Recording starts when any armed record track stays above the start level (−40 dBFS by default, the schedule's `start_level_db`) for 0.5 s; the pre-roll moves the take's start back, so the first notes are in the files. With a latest start time and no signal by then, recording starts at that time.
- **Stop.** Silence means every armed record track below the auto-marker threshold (FR-27). After the stop time, once silence has lasted the set minutes, the schedule stops the recording as if Stop were confirmed. It only stops a recording it started; Stop by hand works as always; a recording started by hand while armed takes over and the schedule leaves it alone.
- **Staying awake.** While a schedule is armed and while recording (scheduled or not), the app asks the system not to sleep (Windows `SetThreadExecutionState`, macOS an IOKit power assertion, Linux the logind inhibitor); the display may sleep. If the system refuses, Preflight shows it as a warning.
- **Once a day.** After a scheduled recording stops, or after Skip today, the schedule waits for the next day (or ends, with a date). Opening the app after the stop time does nothing until the next arm time.
- **Logged** in the app's messages and the show report: arming, the start (time or signal, with the track that started it), the stop.
- **Command line.** `osmt-cli record --show <show.osmt> --out <recordings folder> --schedule` waits for the show's schedule and records into a dated folder inside `--out`, then waits for the next day; Ctrl+C while waiting quits, while recording asks for `stop`.

## Channel strip (FR-48, NFR-15, v0.9)

- **Two strips, pay for what you use.** Each track picks **Off**, **Light** or **S-Channel** in the Mixer view. Off costs nothing. Light is the console-style strip from VST_Craft's `breakers_dsp::console::ChannelStrip` (the DSP of C-Strip 4000E), in its clean mode only (its analog stage is always off); measured at about 80 ns per mono sample at 48 kHz, about 250 tracks per core. S-Channel is `breakers_dsp::session::Channel` (the DSP of S-Channel) used as is, at 270 to 560 ns per sample depending on the modules on, about 40 to 75 tracks per core. Switching a track between Light and S-Channel asks first and starts from the new type's defaults; switching to Off keeps the settings in the show so switching back restores them.
- **Where it sounds.** In the stereo mix (FR-39): after the track's sample (live input, file or play-track segment as today) and before the mix level, polarity, pan and mute. In bounces (FR-42), the same strips with the same settings, so a bounce sounds like the headphones. Nowhere else: not the device outputs, not a play track's send level, not recorded or printed files, not DAW exports (FR-37 writes the base mix only; the strip is not carried over), not the console.
- **Latency.** Light adds none. S-Channel adds 111 samples (its oversampled Pre and the limiter's look-ahead). While any track uses S-Channel, every other track in the stereo mix is delayed by the same amount so the mix stays aligned; the live stereo mix is that much later (2.3 ms at 48 kHz). Bounces compensate exactly: a bounce's files still start and end on their markers' samples, and section switches still land on their exact samples.
- **The mix thread.** From v0.9 the stereo mix is summed on its own thread, not in the device callbacks: the main callbacks copy each track's samples (input, file or segment) into per-track rings without waiting, and the mix thread runs the strips, sums, applies the master and the safety limiter, and feeds the stereo device. When the stereo mix plays on a pair of the main device's outputs, the mixed frames come back to the output callback through a ring. Strips are spread over worker threads when one core is not enough. Tracks whose strip is Off are not processed.
- **Overload.** If the mix thread falls behind, the stereo mix drops frames (counted and shown, like a stereo-device dropout), never the recording or the device outputs (NFR-15). Preflight (FR-45) adds a **Strips** check: the strips' estimated load against the computer's cores (warning above 70 % of the cores the mix may use).
- **Editor.** A strip editor opens from the Mixer view (the track's strip button) in osmt's own look: Light shows filters, EQ, dynamics and routing with the EQ curve and gain-reduction meters; S-Channel shows its five modules in their order (drag to reorder), the EQ curve and each module's gain reduction, input, output and the limiter. Meters come from the mix thread through atomics. Edits apply at once, while recording too (they change the show, not the recording).
- **Presets.** Factory presets for each type, osmt's own copy of the factory lists of VST_Craft v0.2.0 (C-Strip 4000E and S-Channel), converted once into osmt's strip settings and kept in `osmt-core`. Presets that need what osmt does not offer are left out: S-Channel's mid/side presets (Overheads M/S, Piano Wide M/S, Loop Shaper M/S) and C-Strip's Console Color (analog stage only). A later change to VST_Craft's presets does not change osmt's copy. **User presets** per type (save, rename, delete), **Copy strip** and **Paste strip** to the selected tracks, and **Reset**.
- **Section mixes and the console.** The strip belongs to the base mix only: section snapshots (FR-40) and a console grab (FR-41) never change it. No remote commands; the phone shows nothing new.
- **Command line.** `osmt-cli bounce` and `osmt-cli play --stereo-out` include the strips; `osmt-cli bounce --no-strips` leaves them out.

## Console connection (FR-28, v0.3)

| Console | Protocol | What is read |
| --- | --- | --- |
| Behringer X32, Midas M32 | OSC over UDP, port 10023 | input channel names and colors; scene recalls through the console's change notifications (renewed with `/xremote` about every 9 s); card output and channel source routing (v0.9, firmware 4.0+) |
| Behringer Wing | OSC over UDP, port 2223 | input channel names and colors (from the strip's input source when the strip is linked to it, v0.7.2); scene recalls; USB output and channel input routing (v0.7.1) |
| Yamaha TF, QL, CL, DM3, DM7 | Yamaha's text control protocol over TCP, port 49280 (channel numbers counted from 0 in the protocol) | input channel names and colors; scene recalls (`NOTIFY` messages) |
| Allen & Heath dLive (firmware 2.0+), Avantis (1.10+) (v0.4) | A&H MIDI over TCP, unencrypted, port 51325 (dLive: the MixRack) | input channel names and colors (dLive inputs 1–128, Avantis 1–64); scene recalls (the console sends the bank and program change it uses for a recall) |

- The client sends only queries and subscription renewals, from a fixed list per console; a test checks that nothing else can be sent.
- The console's address and type are set in Options → Console; the connection is off until the user reads names or switches on scene-recall markers.
- Exact addresses and value ranges are checked against each manufacturer's documentation during the milestone. Every console needs a check on real hardware by the human; until then it is marked experimental in the app.
- **Allen & Heath (v0.4).** Messages use the console's base MIDI channel N (set on the console under Utility / Control / MIDI and in Options → Console). Queries: Get Channel Name `F0 00 00 1A 50 10 01 00 0N 01 CH F7` (reply `… 0N 02 CH <ASCII name> F7`) and Get Channel Colour `… 0N 04 CH F7` (reply `… 0N 05 CH Col F7`, Col 0–7: off, red, green, yellow, blue, purple, light blue, white). A recall arrives as `BN 00 BK CN SS`: scene = BK × 128 + SS + 1. The protocol has no scene names, so markers are named *Scene N*. The parser handles MIDI running status. There is no keep-alive message: a Get Channel Name for input 1 every 3 s serves as the heartbeat. The encrypted ports (username and password) are not used. Allen & Heath SQ is not included: its protocol has no name or colour queries, and does not document that a recall is sent.
- DiGiCo, Allen & Heath SQ and other consoles use the CSV import (most can export a channel list).
- **Mix grab (v0.6, FR-41).** The grab adds these read queries to each console's fixed list, sent once per input channel when the user grabs (never on a timer). X32/M32: `/ch/NN/mix/fader` (0.0–1.0 on the X32 fader law: −90 dB just above 0, which is off; 0.75 = 0 dB; 1.0 = +10 dB), `/ch/NN/mix/on` (0 = muted) and `/ch/NN/mix/pan` (0.0–1.0, 0.5 centre). Wing: `/ch/N/fdr` (dB, −144 = off), `/ch/N/mute` and `/ch/N/pan` (−100 to 100). Yamaha: `get MIXER:Current/InCh/Fader/Level <ch> 0` (0.01 dB, −32768 = off), `get MIXER:Current/InCh/Fader/On <ch> 0` (0 = muted) and `get MIXER:Current/InCh/ToSt/Pan <ch> 0` (−63 to 63). Exact paths and ranges per model (TF differs from QL/CL/DM in places) are checked against the documentation during the milestone and on hardware by the human. Levels below −90 dB become off; levels above +10 dB are clamped. A channel that does not answer within 1 s is left unchanged and listed in the preview. Allen & Heath: not included unless the protocol documents queries for fader, mute and pan and the maintainer approves them.

### Console channel per track (v0.7.1)

The recorder's channel N is not always console channel strip N. Most digital consoles route their recording outputs separately from their channel strips: recorder output N carries a *source* (a local input, a stagebox input, a direct out…), and a strip mixes whatever source it is patched to; some recorded sources are on no strip at all. On a Behringer Wing, USB output N carries a source (a local input, an AES50 input, a User Signal…); on a Behringer X32 or Midas M32, the card (X-USB, X-LIVE, Dante) outputs are patched in blocks of 8 from inputs, outputs or User Outs, and each strip picks its own source; on an Allen & Heath dLive or Avantis, sockets are patched to input channels and DX, Dante, MADI or USB outputs are patched from sockets or direct outs; Allen & Heath SQ and Qu patch their USB outputs too, and Yamaha Dante patching can do the same.

- **Per track.** A track has an optional console channel (`console_channel` in the show config): the strip its name, color (FR-28) and mix (FR-41) come from, or *none*. Without one it takes the strip with its channel number, as before. Several tracks can take one strip (a stereo strip, or one input recorded twice); a strip set for a track always reaches it, while of several tracks on one channel without a console channel only the first takes that strip, as before. Set in the show editor's Console column for any console.
- **From a Wing.** Show editor → *Console channels from console…* (and `osmt-cli console-routing --kind wing`, or `wing-routing`) reads the routing with read-only queries, once, when the user asks: for USB outputs 1–48 `/io/out/USB/N/grp` and `/in`; for channel strips 1–40 `/ch/N/in/conn/grp`, `/in`, `/altgrp`, `/altin`, `/ch/N/in/set/altsrc` and `/ch/N/in/set/$mode`; and for the User Signals and Patches those use (1–48) `/io/in/USR/K/user/grp` and `/in` (addresses from Patrick-Gilles Maillot's *WING Remote Protocols*, firmware 3.0.5). A record track on channel N is taken to be recorded from USB output N; a play track on channel N (v0.7.2) plays into USB input N, and its strip is the one whose active input is that USB input. A record track's strip is: the strip a User Signal (1–24) on that output taps; else the strip whose active input (main or alt, as its switch is set) is the output's source, a stereo or M/S strip on source n also covering n + 1, and a User Patch (25–48) counting as the source it is patched to; else none. Several strips on one source are listed for the user to pick; an output that does not answer leaves the track unchanged. Aux strips are not considered (the grab reads channel strips 1–40). A preview shows each track's console channel before and after; nothing changes until the user applies it, never while recording.
- **Linked strips (v0.7.2).** A Wing strip with channel link on (`/ch/N/clink`) shows the name and color of its input source, not its own (which may be stale). The name read asks each strip's link and, for a linked strip, its active input (the routing queries above) and that source's `/io/in/G/K/name` and `/io/in/G/K/col` (G one of the Wing's input groups LCL, AUX, A, B, C, SC, USB, CRD, MOD, PLAY, AES, USR, OSC; K within the group's size). Without a link, an answer or a source, the strip's own name and color are used. Wing colors are 1–12 in the picker's order (gray blue, light blue, dark blue, turquoise, green, olive, yellow, orange, red, coral, magenta, purple; 1 is the default). Confirmed against a firmware 3.1 snapshot.
- **From an X32/M32 (v0.9).** The same button (Show editor → *Console channels from console…*, for the console set in Options → Console) and `osmt-cli console-routing --kind x32` read an X32's or M32's routing with read-only queries, once, when the user asks: `/info` (firmware 4.0 or later, else refused), `/config/routing/routswitch`, the four input blocks `/config/routing/IN/1-8`…`25-32` (or `/config/routing/PLAY/…` when the switch is on playback), the four card blocks `/config/routing/CARD/1-8`…`25-32`, `/ch/01…32/config/source`, and only the ones those use of `/config/userrout/in/01…32`, `/config/userrout/out/01…48`, `/outputs/main/01…16/src`, `/outputs/p16/01…16/src` and `/outputs/aux/01…06/src` (addresses and value tables from Patrick-Gilles Maillot's *Unofficial X32/M32 OSC Remote Protocol* v4.06). A record track on channel N is taken to be recorded from card output N (1–32); a play track on channel N plays into card input N. A record track's strip is: the strip whose direct out the card output carries (through Outputs 1–16, P16, Aux outputs or a User Out); else the strip whose source (In k through its input block and User In, or Aux k taken as Aux In k) is the same physical input; else none. Several strips on one input are listed for the user to pick; an output that does not answer leaves the track unchanged. Not read: `/config/routing/IN/AUX`, aux strips and the AES50 outputs. Experimental until confirmed on a real X32 or M32.
- **Other consoles.** Only the Wing's and X32/M32's routing is read. For every other console, including dLive and Avantis, each track's console channel is set by hand in the Console column. The Allen & Heath MIDI protocol has no queries for the socket or output patch, so dLive and Avantis routing cannot be read; the SQ and Qu are not connected at all (CSV import).
- Exact behaviour is confirmed on a real Wing by the human.

## Play tracks (FR-31, v0.3)

- **Loading.** In the app, drop or open a file on a play track's lane, choose fixed (at the clicked time) or tied (pick a song and an offset). Converting runs in the background with progress; the converted WAV is named after the file and never overwrites an existing one (`Intro Stem 2.wav`). WAVs already at the show's rate are copied too, so the show folder is self-contained.
- **Lanes.** Play-track lanes show their segments as waveforms at their placed times (tied segments at their song's planned start, drawn as provisional until the song starts). Segments can be moved, re-tied and removed; the media file is kept. Fixed segments that overlap on one lane show a warning; overlapping audio is summed, and a sum that clips is limited to full scale and counted.
- **While recording.** Fixed segments play at their time from the record start. Tied segments start on their song's start marker as in FR-31. Splices do not interrupt segments. Stopping the recording stops all play tracks.
- **In playback.** Segments are placed from their current positions: fixed segments at their time from the start of each recording run (each take not started by a splice); tied segments at each start marker of their song plus their offset; tied segments whose song never started are not played. Moving a segment (on an unlocked play track) takes effect at once, also while playing, so its timing can be adjusted against the recorded band and saved in the show for the next show. Seek and loop work as for recorded tracks. The play-track offset (`play_offset_ms`) shifts play tracks in playback only.
- **Locking.** A locked play track's segments cannot be moved, nudged, re-tied, removed or added by hand; tied segments on it still start automatically on their song's marker. While recording, every segment is locked for hand edits.
- **Click track.** The click is mixed into its play track on top of any segments.

## Redundant recording (FR-32, v0.4)

- **Setting.** Options → Backup: on/off and the backup folder. It is kept in the app's settings (each computer has its own drives), not in the show. The CLI takes `record --backup <folder>`.
- **Folders.** Creating or opening a recording folder for recording also creates or opens `<backup folder>/<same name>`. Before a take starts, its file names are checked in both copies; if any exists in either, the take number moves on until all are new in both. A backup copy is never written into a folder that holds a different recording (its `session.json` must name the same recording, or the folder must be new).
- **Writing.** The backup writer writes the same samples, file names, BWF time references, cue markers and session as the main writer, a little later. Waveform peak files are only written in the main copy (the backup's are rebuilt when it is opened).
- **Failure.** If the backup ring fills (the backup drive is too slow), the backup is marked *behind*; if it stays full for 2 s, or a write fails, or the backup drive has less than 1 minute left, the backup is closed cleanly (headers rewritten, session saved, everything written so far stays playable) and *stopped* for the rest of the recording, with a warning in the app and the remote. The main recording is never affected. The next recording starts a fresh backup again.
- **Disk time.** The transport shows the time left on each drive; the low-disk warning (30 min) applies to each. The main drive's limit stops the recording (NFR-09); the backup drive's only stops the backup.
- **Crash recovery** works on each copy separately.

## Print play tracks (FR-33, v0.4)

- **Setting.** A *Print* toggle on each play track (lane header and show editor), saved in the show as `print`.
- **What is printed.** The play track's lane after its segments, click and lane limiter, before mute and before output-channel summing: exactly what that track contributes to its output. While the play output is not running (no device output), nothing is printed.
- **Timing.** Each printed sample is placed at the record position of the output frame it was sent on, so the printed file lines up sample-exactly with the recorded tracks. The time it takes to reach the console (output latency) is not included, as for playback (NFR-07).
- **Files.** Same naming, take numbering, folders, BWF data, markers, header rewrites and backup copy as recorded tracks; the printed file's `bext` description says it was printed. A printed play track counts as recording for disk time.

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
    osmt-remote/             # v0.2: OSC and phone web remote
    osmt-console/            # v0.3: console channel names, CSV import, scene recalls
  .github/workflows/ci.yml
```

**License:** the project is GPL-3.0-or-later, so it and any distributed fork stay open source. The one exception is the Crafted Audio name and logo: they are trademarks, not licensed under the GPL (GPLv3 section 7(e)), and the logo files are all rights reserved (`TRADEMARKS.md`). This also covers the ASIO requirement (FR-01): Steinberg's open-source option for the ASIO SDK is GPLv3. Every source file starts with `// SPDX-License-Identifier: GPL-3.0-or-later`. Windows releases include the ASIO SDK license notice and follow Steinberg's usage guidelines if the ASIO name or logo is shown.

**Toolchain:** stable Rust, edition 2021, `rustfmt` and `clippy -D warnings` required to pass. `cargo-deny` checks that every dependency's license is GPL-3.0-compatible. From v0.9 it allows one git source, VST_Craft (for `breakers_dsp`, pinned to a tag); every other dependency comes from crates.io.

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

**v0.3: hands-off show and backing tracks (FR-27 to FR-31)**

14. **Auto-markers.** Show config and session v2 with migration from v1 (marker `source`/`kind`/`song`, `auto_markers` settings); level measurement on the disk writer; the detector state machine in `osmt-core`; Auto-markers panel; remote on/off; manual and README.
   - Done when: detector tests on synthetic levels cover start, retroactive end, minimum sound, recording that starts mid-song, manual markers putting it in a song, and markers across a splice; a fake-device recording with gaps between "songs" gets start and end markers at the expected samples; v1 files load and round-trip as v2.
15. **Console names: CSV and network read.** New crate `osmt-console`: CSV parser; X32/M32, Wing and Yamaha (TF, QL, CL, DM3, DM7) clients; console color mapping; import preview in the app (Options → Console, Tracks → Import names).
   - Done when: CSV tests (separators, quotes, headers, colors, bad rows); each client reads names and colors from a simulated console over loopback UDP/TCP; a test shows the clients send only allowed queries; applying an import follows FR-18/FR-19/FR-22 and leaves IDs and lane order unchanged; human confirms on each console available.
16. **Console scene recalls.** Scene-recall markers for the three consoles, through the controller like remote markers; reconnects after the console drops off.
   - Done when: simulated scene recalls place named markers while recording, and nothing while stopped; a dropped connection is reported and recovers; human confirms on hardware.
17. **Setlist, pacing and tap tempo.** Setlist in the show config and panel; song markers take setlist names; pacing (ahead/behind) in the app and on the phone; Go places the next song's marker; tap tempo in the app and on the phone (timed on the phone).
   - Done when: pacing tests with targets, changeovers, skipped songs and songs over time; a fake-device recording with Go and auto-markers names markers in setlist order; a second Go within 2 s is ignored; tap tests (average, reset after 2 s); phone tap sends only the BPM.
18. **Play tracks: engine and media.** Track mode; output stream alongside recording; fixed segments through the playback ring; media loading with `symphonia` and `rubato` into the show's media folder; play-track lanes; play tracks in playback; underrun counter (NFR-11).
   - Done when: fake-device tests show fixed segments at the exact sample while every record track records sample-exact; a slow media reader never causes a recording dropout; decoded and resampled files match reference files within tolerance; originals are untouched and no media file is overwritten; human confirms record + play on hardware.
19. **Tied segments, Go and click.** Pre-loaded segment starts mixed by the callback; tied segments started by Go, manual, remote, console and (if allowed) auto-markers, with the late part skipped; click generator with sounds, time signature, accent and tempo changes on song markers; practice click while stopped.
   - Done when: fake-device tests start a tied segment within one buffer of Go, sample-exact at the marker; an auto-marker start skips exactly the elapsed samples; playback places tied segments at their song start markers plus offset; click beats land on exact samples across tempo changes; `assert_no_alloc` holds; human confirms with a band-style test on hardware.
20. **Release v0.3.** Version 0.3.0, manual chapters, release candidate, human checks, draft release.

**v0.4: belt and braces (FR-32, FR-33, FR-28 for Allen & Heath)**

21. **Redundant recording.** Backup writer thread and ring in the engine, failure isolation, take numbers checked in both copies, per-drive disk time; Options → Backup; backup state in the transport and remote status; `osmt-cli record --backup`.
   - Done when: fake-device tests show both copies hold identical files and sessions across 10 splices; a backup that fails (write error, drive removed, ring full) or runs out of space mid-take stops only the backup, leaves its files playable, and leaves the main recording sample-exact with 0 dropouts; take numbers never collide in either copy; each copy recovers after a simulated crash; human confirms with two real drives, unplugging the backup mid-take.
22. **Print play tracks.** Print toggle, the print ring from the output callback, printed files in each take (and the backup), lanes and manual.
   - Done when: fake-device tests show a printed file equals the samples sent (fixed and tied segments, the click, late-start skips, underrun silence), aligned sample-exact with the record tracks, across splices; `assert_no_alloc` holds; a v0.3 show without `print` loads unchanged; human confirms in a DAW.
23. **Allen & Heath.** dLive and Avantis client in `osmt-console` (names, colors, scene recalls, running status, heartbeat); Options → Console, the import preview and `osmt-cli console-names` / `console-watch`.
   - Done when: a simulated console over loopback TCP returns names and colors and sends recalls from all four banks, which place *Scene N* markers while recording; a dropped connection is reported and recovers; a test shows only the two Get queries are ever sent; human confirms on each A&H console available.
24. **Release v0.4.** Version 0.4.0, manual chapters, release candidate, human checks, draft release.

**v0.5: soundcheck to mixdown (FR-34 to FR-37, FR-10, FR-17 and FR-30 additions)**

25. **Trims, marker edits and section tempo.** Playback trim and polarity per track (FR-34) in the playback and play-track mix, lane header and show editor; marker rename and delete while recording through the disk writer (FR-10); marker `bpm`/`time_sig`, copied from setlist songs, filled and set from tap tempo, editable in the marker list (FR-30, "Section tempo"); the paged phone layout with the separate tap pad and marker rename/delete, `/osmt/tempo/section` (FR-17).
   - Done when: fake-device tests show a trimmed and inverted track's output equals the source × gain (sample-exact for 0 dB and invert) while recorded files are unchanged, and `assert_no_alloc` holds; a marker renamed or deleted while recording is right in `session.json` and in the open take's WAV cue chunks, and in `session.json` only for a closed take; song-start markers carry the song's tempo; a tap run fills an empty section once, never overwrites a set one, and never places a marker; Set section writes the tapped tempo; a v0.4 show and session load unchanged and v0.5 files load in 0.4.0; web tests show the pages, the tap pad's buttons disabled during a run and every new command arriving; human confirms trims at a virtual soundcheck and the phone layout.
26. **Pre-roll.** Pre-roll ring on the disk writer, first-take start moved back, `pre_roll_samples`, setting in the show config and record panel, memory display and cap, backup and print copies, `osmt-cli record --pre-roll`.
   - Done when: fake-device tests show a pre-rolled take starts exactly N samples before the Record frame and is sample-exact against the source signal on every track, in the backup copy and in printed files; a recording started before the buffer is full starts at the oldest sample; splices are never pre-rolled; fixed play-track segments still start at the Record frame; auto-markers find a song start inside the pre-roll; 0 dropouts; human confirms on hardware.
27. **MIDI program-change markers.** MIDI input with `midir` behind a small trait; Options → MIDI; marker, song-start and Go actions; port loss and reconnect; `osmt-cli midi-inputs` and `record --midi-in`.
   - Done when: tests with a simulated MIDI source place markers, song starts and Go at the right time with the chosen channel filter, ignore everything else and bank selects, place nothing while stopped, apply the double-Go rule and recover from a removed port; markers have `"source": "remote", "via": "midi"` and load in 0.4.0; nothing is ever sent; human confirms with a console or MIDI interface.
28. **DAW export.** Reaper `.RPP` and DAWproject writers (with `zip`), Export for DAW in the app (whole recording and with selection exports), progress, `osmt-cli export --daw`.
   - Done when: golden-file tests for both formats (tracks, colors, trims, takes, markers, regions, tempo map, relative paths); a recording with splices places every take at its exact sample; a selection export spanning a splice gets a project with its stems at 0; nothing is overwritten and sources are untouched; human confirms the projects open in Reaper and in at least one DAWproject host with files, markers and tempo in place.
29. **Release v0.5.** Version 0.5.0, manual chapters, release candidate, human checks, draft release.

**v0.6: mixer and stereo mix (FR-34 change, FR-38 to FR-41, FR-37 addition)**

30. **Mixer.** Base mix per track and send level for play tracks in `osmt-core` (with the v0.5 `trim_db`/`invert` migration); Mixer view with strips, master, group moves and meters; send level in the mixer and show editor; trims and polarity removed from the lane headers; engine: record tracks at unity on the device outputs, play tracks at their send level.
   - Done when: model tests cover defaults, ranges, clamping, round-trips and the migration (play-track `trim_db` kept as send, record-track `trim_db` dropped, `invert` to `mix.invert`); a v0.6 show loads in 0.5.0 and sends the same levels; fake-device tests show record tracks sample-exact at unity on their outputs whatever their mix, play tracks at their send level (sample-exact at 0 dB), and recorded and printed files unchanged by any mixer setting; `assert_no_alloc` holds.
31. **Stereo mix output.** Mix rings from both callbacks, the stereo-mix thread with master, limiter and drift and rate correction, the second device's stream, the same-device pair, Options → Stereo mix, the transport switch, failure and reconnect, meters, `osmt-cli play|record --stereo-out`.
   - Done when: fake-device tests with a fake stereo device running 200 ppm fast, 200 ppm slow and at 44.1 kHz against 48 kHz show the stereo mix matches the expected gain and pan sum (within the resampler's tolerance) with steady latency over a long run; in playback with the switch on the device outputs are silent, while recording they are sample-exact; recorded files are identical with the stereo mix on or off, with 0 dropouts while the stereo device stalls, fails or is removed; the limiter never exceeds full scale; `assert_no_alloc` holds; human confirms on Windows with an ASIO interface plus the computer's output, and on macOS, over a full show length.
32. **Section mixes.** Song and marker snapshots, the Section mixes switch, copy on song start, the playback gain schedule, edits to the current section (through the writer while recording), Save to song, setlist and marker-list display.
   - Done when: fake-device tests show playback switching at exactly each marker's sample (with its ramp) across splices, seeks and loops; Go for a song with a snapshot copies it to the marker and applies it; edits land on the current section in `session.json`, also while recording, and no WAV is reopened; a section without a snapshot inherits the one before; Save to song updates only the show; v0.6 sessions load in 0.5.0; human confirms in a show-style run.
33. **Console mix grab.** The new read queries for X32/M32, Wing and Yamaha, value conversion, the grab preview, Grab mix in the mixer and the Setlist window, `osmt-cli console-mix`.
   - Done when: simulated consoles over loopback return fader, mute and pan values that convert correctly (including off, 0 dB and +10 dB on each fader law); a test shows the clients send only queries from their fixed lists; play tracks' send levels are never changed; channel mapping follows the import preview; human confirms on a Yamaha TF (and an X32 or Wing if available).
34. **DAW export with the mix.** Base mix as track volume, pan, mute and polarity in both formats; Reaper envelopes for section mixes; the Include the mix checkbox (on by default) and `--no-mix`.
   - Done when: golden-file tests for both formats with a base mix and section mixes, and with the mix left out (unity, centre, no envelopes); envelope points land on each marker's exact time; human confirms in Reaper.
35. **Release v0.6.** Version 0.6.0, manual chapter, release candidate, human checks, draft release.

**v0.7: share the show (FR-42 to FR-44, NFR-13)**

36. **Bounce engine.** The offline renderer (sharing the stereo mix's gain, pan, section and ramp code), ranges (whole, selection, songs, sections), WAV and FLAC (`flacenc`), loudness normalization and the true-peak limiter (`ebur128`), tags, `.part` files, `osmt-cli bounce`.
   - Done when: fake-device tests show a bounce equals the expected sum of the source files × gains and pans, sample-exact before normalization, across splices and section switches at each marker's exact sample; song files start and end at their markers' exact samples; normalized files measure within 0.1 LU of the target with no true peak above −1 dBTP; FLAC decodes bit-exact to the WAV bounce; nothing is overwritten and sources are untouched; a cancelled bounce leaves only the finished files.
37. **MP3 and the app.** MP3 through LAME (`mp3lame-encoder`), the LAME/Xing header with delay and padding, ID3v2.3 tags, resampling above 48 kHz; Bounce mix… dialog, progress, Cancel, loudness results.
   - Done when: MP3 files decode (`symphonia`) to the right length after the encoder delay, aligned with the WAV bounce, with tags read back; the build works on all three OSes in CI; human listens to a bounced show on a phone.
38. **Show report.** Writer statistics and `stats` in `session.json`, the HTML report after stop, Make report for older recordings, `osmt-cli report`.
   - Done when: statistics from the writer equal statistics measured from the finished WAVs (including pre-roll, splices and printed files); clipped-run and no-signal detection cases; a golden-file test of the report; v0.7 sessions load in 0.6.0; the writer keeps 0 dropouts with statistics on; `assert_no_alloc` holds.
39. **Sharing to phones.** Share switch and code, the Files page and its file list, zip of a bounce folder, QR code, refusal while recording.
   - Done when: local-TCP tests show a wrong or missing code is refused and locked out; the share code opens no remote command, and no status beyond the Clock page's; only listed files are served, and path tricks (`..`, encoded separators, absolute paths) get nothing; `.part` files never appear; downloads are refused while recording and cut off when Record is pressed; the zip's contents equal the files; human downloads a bounce on an iPhone and an Android phone.
40. **Big clock.** The Big clock window with its lines and settings, the phone's Clock page (PIN or share code), the warnings line.
   - Done when: controller tests give each line its value in each state (stopped, playing, recording with pre-roll, with and without a setlist, ahead and behind, each warning); local-TCP tests show the Clock page opens with the PIN or the share code, sends nothing, and the share code still opens no command; human checks it on a second monitor and on a phone across the room.
41. **Release v0.7.** Version 0.7.0, manual chapter, release candidate, human checks, draft release.

**v0.8: unattended show (FR-45, FR-46, NFR-14)**

42. **Preflight.** The checks (device, tracks, signal, disk space and write test, file system, memory, power, console, play-track media, stereo-mix device, MIDI and ports), the panel, the report in `Reports/`, the phone status and the Big clock's preflight line (FR-47), `osmt-cli preflight`.
   - Done when: fake-device and temp-folder tests give each check its passed, warning and failed cases (silent and clipping tracks, unavailable and shared channels, too little disk time, a slow simulated drive, a missing backup drive, missing media, a simulated console with different names); the write test leaves no file behind and never touches `Audio/`; Preflight is refused while recording; a golden-file test of the report; human runs it on the real rig and on a FAT32 USB drive.
43. **Scheduled recording.** The `schedule` setting and editor, the scheduler (a state machine in `osmt-core` driven by a clock it is given), arming with Preflight and pre-roll, start on time or signal, stop after silence, the dated folder, keeping the computer awake, the phone status and Skip today, the Big clock's schedule line (FR-47), `osmt-cli record --schedule`.
   - Done when: scheduler tests with a simulated clock cover arm, start on time, start on signal (with the pre-roll's samples in the take), the latest start, the silence stop only after its time and period, a hand start or stop taking over, Skip today, opening the show inside and after the window, a schedule edit while armed, midnight and daylight-saving changes; v0.8 shows load in 0.7.0; a fake-device run records a whole scheduled show with 0 dropouts; human leaves a laptop armed overnight-style (screen locked) on Windows and macOS and finds the recording.
44. **Release v0.8.** Version 0.8.0, manual chapter, release candidate, human checks, draft release.

**v0.9: channel strips (FR-48, NFR-15)**

45. **Dependency and presets.** `breakers_dsp` as a git dependency on `github.com/CraftedAudio/VST_Craft` pinned to tag `v0.2.0` (only in `osmt-engine`; VST_Craft is not changed), that one git source allowed in `cargo-deny`; the `strip` types and their JSON in `osmt-core`; osmt's own factory presets converted from VST_Craft v0.2.0.
   - Done when: `cargo deny` passes on all three OSes; every factory preset loads into its strip with every value in range; strip settings round-trip through save and load with defaults omitted and out-of-range values clamped; a v0.9 show loads in 0.8.0.
46. **Mix thread.** Per-track rings from the callbacks, the summing, master and limiter on the stereo mix's thread, the main-device pair fed back through a ring, the stereo-mix dropout count.
   - Done when: on the fake devices with every strip Off, the stereo mix equals 0.8's sample-exact before the limiter, live and in playback, across splices and section switches; device outputs and recorded files are identical with the stereo mix on or off; 0 recording dropouts when the stereo device fails or the mix thread is stalled; `assert_no_alloc` holds in the callbacks.
47. **Strips in the engine.** Light and S-Channel on the mix thread with worker threads, latency alignment, gain-reduction meters, overload handling, the same strips in bounces with exact compensation, `bounce --no-strips`.
   - Done when: the stereo mix and a bounce equal each strip run offline on its track's source, sample-exact, then summed; markers, song files and section switches stay on their exact samples with S-Channel on; device outputs and files are untouched; an overloaded strip set drops only stereo frames, with 0 recording dropouts.
48. **Strip editor and presets.** The editor in the Mixer view, EQ curves, meters, module order, presets (factory and user), copy, paste and reset, the Preflight Strips check, the manual chapter.
   - Done when: controller tests for presets, copy/paste and type switching; Preflight's Strips check gives its passed and warning cases; human builds a headphone mix with both strip types on the real rig and checks a bounce against it.
49. **Release v0.9.** Version 0.9.0, manual, release candidate, human checks, draft release.

## Roadmap and open questions

**v0.2 (released 2026-12-04):** OSC and phone remote (FR-17, "Remote control"; milestones 10 to 13). (The original v0.2 goals, selection and export, shipped in v0.1.)

**v0.3 (released 2026-12-05):** auto-markers, console channel names and scene recalls, setlist and pacing, click and tap tempo, play tracks (FR-27 to FR-31; milestones 14 to 20).

**v0.4 (released 2026-12-06):** redundant recording to a backup drive (FR-32), printing play tracks (FR-33), Allen & Heath dLive and Avantis names, colors and scene recalls (FR-28); milestones 21 to 24.

**v0.5 (released 2026-12-07):** playback trims (FR-34), pre-roll (FR-35), MIDI program-change markers (FR-36), DAW project export to Reaper and DAWproject (FR-37), marker edits while recording (FR-10), section tempo on markers (FR-30) and the paged phone layout (FR-17); milestones 25 to 29.

**v0.6 (released 2026-12-08):** mixer with a base mix per track (FR-38), stereo mix to headphones or a second output (FR-39), section mixes on setlist songs and markers (FR-40), grabbing the mix from the console (FR-41), the play tracks' send level replacing trims (FR-34), the mix in DAW exports (FR-37), and pre-roll on by default at 30 s, waiting for a signal (FR-35); milestones 30 to 35.

**v0.7 (released 2026-12-09):** bounce the stereo mix to WAV, FLAC and MP3 per song or section with loudness normalization (FR-42), sharing bounces and reports to phones with a download-only code (FR-43), the show report with per-channel clip and signal checks (FR-44), the Big clock on a second screen and on phones (FR-47); milestones 36 to 41. **v0.7.1 (released 2026-12-10):** a console channel per track, and reading it from the Wing's USB routing (FR-28, FR-41). **v0.7.2 (released 2026-12-12):** Wing names and colors from linked strips' input sources, play tracks matched by USB input (FR-28, FR-41).

**v0.8 (released 2026-12-13):** the preflight check with its report in the recording folder (FR-45), scheduled arming and recording from the show file, start on signal and stop after silence, keeping the computer awake (FR-46), both shown on the Big clock (FR-47); milestones 42 to 44.

**v0.9 (planned):** a channel strip per track, Off, Light or S-Channel, for the stereo mix and bounces only (FR-48), with the stereo-mix summing moved to its own thread (NFR-15); the DSP from VST_Craft's `breakers_dsp` (v0.2.0), presets copied into osmt; milestones 45 to 49. Later, if users ask: hosting CLAP plugins (then VST3) in the strip, on that mix thread only, never the device callbacks, in playback and bounces only until plugins can run in a separate process.

**Not yet planned:** recording or printing the live stereo mix (v0.7 bounces it offline from the files); reading DCA levels, main-LR assignment and polarity from the console; console channel-name import from DiGiCo and Allen & Heath SQ (other than CSV); AAF export for Pro Tools and Logic; an Ardour session export.

**Open questions**

- [ ] Default sample format: 24-bit PCM (smaller files, what most DAWs expect) or 32-bit float (no clipping risk)?
- [ ] Is 128 channels the right ceiling for v1, or do we need 256 for large MADI rigs?
- [ ] Contributions: require a DCO sign-off (a Signed-off-by line on each commit) from outside contributors?
- [x] Record + playback at the same time: v0.3 play tracks (FR-31); recording a virtual soundcheck pass of recorded tracks is still not planned.
- [ ] Code-signing: Apple Developer ID and a Windows certificate under Crafted Audio?
