// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 32 acceptance tests through the app controller (FR-40), on
//! manually clocked fake devices: Go for a song with a snapshot copies it to
//! the marker and the stereo mix follows at once; mixer edits land on the
//! current section (through the writer while recording, in `session.json`
//! afterwards) and never reopen a WAV; a section without a snapshot
//! inherits the one before and gets a full copy on its first edit; Save to
//! song changes only the show; playback switches mix at the markers, also
//! across a splice and after a seek. The exact-sample switch with its ramp
//! is checked frame by frame in the engine (`section_mix` unit tests).

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use osmt_app::controller::MixSection;
use osmt_app::settings::Settings;
use osmt_app::Controller;
use osmt_core::{GainSchedule, MarkerKind, MixEntry, MixSnapshot, Session, TrackMix, MIX_OFF_DB};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};

// Any allocation inside an audio callback aborts this test binary (debug
// builds; the crate compiles the checker out of release builds).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block
const AMP: f32 = 0.5; // the fake sines' peak
const RATE: f64 = 48_000.0;
const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-section-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TestDir(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn manual(name: &str, channels: u16, signal: FakeSignal) -> Device {
    Device::fake(FakeConfig {
        name: name.into(),
        channels,
        buffer_frames: B as u32,
        signal,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// Only `id` sounds, panned `pan`, at 0 dB.
fn solo_mix(id: u32, pan: f64) -> MixSnapshot {
    MixSnapshot(
        (1..=4)
            .map(|t| MixEntry {
                track_id: t,
                mix: if t == id {
                    TrackMix {
                        pan,
                        ..TrackMix::default()
                    }
                } else {
                    TrackMix {
                        level_db: MIX_OFF_DB,
                        ..TrackMix::default()
                    }
                },
            })
            .collect(),
    )
}

/// Four armed tracks on sines; the base mix is silent; setlist Opener
/// (track 1 hard left) and Ballad (track 2 hard left); section mixes on;
/// the stereo mix on another fake device; a recording folder in `dir`.
fn controller(dir: &Path) -> Controller {
    let main = manual("Fake", 4, FakeSignal::Sine { amplitude: AMP });
    let mut ctl = Controller::with_device(Settings::default(), main).unwrap();
    ctl.new_show(4).unwrap();
    ctl.arm_all();
    ctl.set_mix_level(&[1, 2, 3, 4], MIX_OFF_DB).unwrap();
    ctl.edit_setlist(|l| {
        l.paste("Opener\nBallad");
    });
    let ids: Vec<u32> = ctl.setlist().unwrap().songs.iter().map(|s| s.id).collect();
    ctl.set_song_mix(ids[0], Some(solo_mix(1, -1.0))).unwrap();
    ctl.set_song_mix(ids[1], Some(solo_mix(2, -1.0))).unwrap();
    assert_eq!(ctl.mix_section(), MixSection::Off);
    ctl.set_section_mixes(true);
    ctl.set_stereo_opener(Box::new(|_| Ok(manual("Phones", 2, FakeSignal::Silence))));
    ctl.new_folder(&dir.join("rec")).unwrap();
    ctl
}

fn rms(v: impl Iterator<Item = f32>) -> f32 {
    let (mut sum, mut n) = (0.0f64, 0usize);
    for x in v {
        sum += f64::from(x) * f64::from(x);
        n += 1;
    }
    (sum / n.max(1) as f64).sqrt() as f32
}

/// Left and right RMS of the last `frames` of interleaved stereo.
fn lr(out: &[f32], frames: usize) -> (f32, f32) {
    let tail = &out[out.len() - 2 * frames..];
    (
        rms(tail.iter().step_by(2).copied()),
        rms(tail.iter().skip(1).step_by(2).copied()),
    )
}

/// Records `blocks` blocks with the stereo mix running; its output.
fn run_input(ctl: &mut Controller, blocks: usize) -> Vec<f32> {
    let mut out = Vec::new();
    for _ in 0..blocks {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
        let o = ctl.stereo_out_mut().expect("stereo mix playing");
        o.pump();
        out.extend(o.step_device(B).unwrap());
    }
    out
}

/// A sounding track's RMS in the stereo mix: hard left or right, 0 dB.
const SIDE: f32 = AMP / std::f32::consts::SQRT_2;

fn assert_side(out: &[f32], left: bool, what: &str) {
    let (l, r) = lr(out, 40 * B);
    let (on, off) = if left { (l, r) } else { (r, l) };
    assert!(
        (on - SIDE).abs() < 0.02 * SIDE && off < 1e-3,
        "{what}: left {l}, right {r}"
    );
}

fn marker_mix(ctl: &Controller, name: &str) -> Option<MixSnapshot> {
    let s = ctl.session().unwrap();
    s.markers
        .iter()
        .find(|m| m.name == name)
        .unwrap()
        .mix
        .clone()
}

fn on_disk(ctl: &Controller) -> Session {
    let path = ctl.folder().unwrap().session_path();
    Session::from_json(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Every WAV in the recording folder and its bytes.
fn wavs(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "wav") {
                out.insert(p.clone(), std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// Ticks, feeding the input, until `done` holds.
fn tick_until(ctl: &mut Controller, what: &str, mut done: impl FnMut(&Controller) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
        if done(ctl) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn sections_while_recording_then_edits_save_to_song_and_playback() {
    let dir = TestDir::new("show");
    let mut ctl = controller(&dir.0);
    ctl.set_stereo_on(true);
    ctl.record().unwrap();
    let out = run_input(&mut ctl, 200);
    assert!(
        rms(out[out.len() - 80 * B..].iter().copied()) < 1e-4,
        "base mix: silent"
    );
    assert_eq!(ctl.mix_section(), MixSection::Base);

    // Go: the marker gets the song's snapshot and the mix follows at once.
    let t0 = Instant::now();
    ctl.go_at(t0).unwrap();
    tick_until(&mut ctl, "Opener", |c| c.mix_in_effect().is_some());
    assert_eq!(marker_mix(&ctl, "Opener"), Some(solo_mix(1, -1.0)));
    let out = run_input(&mut ctl, 400);
    assert_side(&out, true, "Opener: track 1 hard left");

    // An edit while recording goes to the section's marker (through the
    // writer), not the base mix.
    ctl.set_pan(&[1], 1.0).unwrap();
    let out = run_input(&mut ctl, 400);
    assert_side(&out, false, "Opener after the edit");
    assert_eq!(marker_mix(&ctl, "Opener").unwrap().get(1).unwrap().pan, 1.0);
    assert_eq!(ctl.show().track(1).unwrap().mix.pan, 0.0, "base unchanged");

    // A splice, then a marker without a snapshot: it continues the mix.
    ctl.splice().unwrap();
    ctl.add_marker_named(Some("Solo")).unwrap();
    tick_until(
        &mut ctl,
        "Solo",
        |c| matches!(c.mix_section(), MixSection::Marker { ref name, .. } if name == "Solo"),
    );
    assert_eq!(
        ctl.mix_section(),
        MixSection::Marker {
            id: 2,
            name: "Solo".into(),
            own: false
        }
    );
    let t1 = ctl.show().track(1).unwrap().clone();
    assert_eq!(ctl.track_mix(&t1).pan, 1.0, "inherited");
    // Its first edit makes a full copy of the mix in effect, then changes.
    ctl.set_mix_level(&[2], -6.0).unwrap();
    let solo = marker_mix(&ctl, "Solo").unwrap();
    assert_eq!(solo.0.len(), 4, "a full copy");
    assert_eq!(solo.get(1).unwrap().pan, 1.0);
    assert_eq!(solo.get(2).unwrap().level_db, -6.0);
    let _ = run_input(&mut ctl, 400);

    // The next song switches again.
    ctl.go_at(t0 + Duration::from_secs(3)).unwrap();
    tick_until(&mut ctl, "Ballad", |c| {
        c.session()
            .is_some_and(|s| s.markers.iter().any(|m| m.name == "Ballad"))
    });
    let out = run_input(&mut ctl, 400);
    assert_side(&out, true, "Ballad: track 2 hard left");
    ctl.stop_recording().unwrap();
    assert_eq!(ctl.dropout_frames(), 0);

    // Everything is in session.json; the marker kinds are as placed.
    let disk = on_disk(&ctl);
    let m = |n: &str| disk.markers.iter().find(|m| m.name == n).unwrap().clone();
    assert_eq!(m("Opener").mix.unwrap().get(1).unwrap().pan, 1.0);
    assert_eq!(m("Solo").mix, Some(solo.clone()));
    assert_eq!(m("Ballad").mix, Some(solo_mix(2, -1.0)));
    assert_eq!(m("Ballad").kind, Some(MarkerKind::SongStart));
    assert_eq!(disk.takes.len(), 2, "spliced");

    // After recording: edits go to session.json at once; no WAV reopened.
    let root = ctl.folder().unwrap().root().to_path_buf();
    let before = wavs(&root);
    assert!(before.len() >= 8);
    let pos = |n: &str| disk.marker_timeline_position(&m(n)).unwrap();
    ctl.seek(pos("Solo") + 100);
    ctl.set_mix_mute(&[2], true).unwrap();
    assert!(on_disk(&ctl)
        .markers
        .iter()
        .any(|x| x.name == "Solo" && x.mix.as_ref().unwrap().get(2).unwrap().mute));
    // Cleared, the section continues the one before (Opener's).
    ctl.set_marker_mix(m("Solo").id, None).unwrap();
    assert_eq!(
        on_disk(&ctl)
            .markers
            .iter()
            .find(|x| x.name == "Solo")
            .unwrap()
            .mix,
        None
    );
    assert_eq!(ctl.track_mix(&t1).pan, 1.0);
    let t2 = ctl.show().track(2).unwrap().clone();
    assert!(ctl.track_mix(&t2).is_off());

    // Save to song: only the show changes.
    let json = std::fs::read(ctl.folder().unwrap().session_path()).unwrap();
    assert!(!ctl.can_save_to_song(), "Solo is no song's marker");
    ctl.seek(pos("Opener") + 100);
    assert_eq!(ctl.section_song().unwrap().name, "Opener");
    ctl.save_section_to_song().unwrap();
    let opener = ctl.setlist().unwrap().songs[0].mix.clone().unwrap();
    assert_eq!(opener.get(1).unwrap().pan, 1.0);
    assert!(ctl.show_dirty());
    assert_eq!(
        std::fs::read(ctl.folder().unwrap().session_path()).unwrap(),
        json
    );
    assert_eq!(wavs(&root), before, "no WAV changed");

    // Playback: the schedule has Opener and Ballad (Solo cleared), across
    // the splice; the stereo mix switches at them, also after a seek.
    let s = ctl.session().unwrap().clone();
    let g = GainSchedule::of_session(&s, ctl.show());
    let starts: Vec<u64> = g.sections.iter().map(|x| x.0).collect();
    assert_eq!(starts, vec![pos("Opener"), pos("Ballad")]);
    assert!(pos("Ballad") > s.takes[1].start_sample, "after the splice");

    ctl.seek(0);
    ctl.play().unwrap();
    ctl.pause();
    let deadline = Instant::now() + WAIT;
    while ctl.player_buffered() == Some(false) {
        assert!(Instant::now() < deadline, "never buffered");
        ctl.step_output(1).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    ctl.play().unwrap();
    // (position, stereo frames) every block.
    let play = |ctl: &mut Controller, blocks: usize| -> Vec<(u64, Vec<f32>)> {
        let mut trace = Vec::new();
        for _ in 0..blocks {
            let at = ctl.position();
            ctl.step_output(1).unwrap();
            ctl.tick(Instant::now());
            let o = ctl.stereo_out_mut().expect("stereo mix playing");
            o.pump();
            trace.push((at, o.step_device(B).unwrap()));
        }
        trace
    };
    // Left and right RMS over 15 blocks (two periods of the 100 Hz sine),
    // by the position of the first.
    let windows = |trace: &[(u64, Vec<f32>)]| -> Vec<(u64, f32, f32)> {
        trace
            .windows(15)
            .map(|w| {
                let v: Vec<f32> = w.iter().flat_map(|(_, b)| b.iter().copied()).collect();
                let (l, r) = lr(&v, v.len() / 2);
                (w[0].0, l, r)
            })
            .collect()
    };
    let end = s.timeline_length();
    let blocks = (end as usize) / B - 10;
    let trace = windows(&play(&mut ctl, blocks));
    // The stereo mix runs 30 to 50 ms behind: judge each window by what
    // played 0.1 s before and after it, away from the switches.
    let margin = (0.1 * RATE) as u64;
    let section = |p: u64| {
        if p < margin {
            None // still the live mix's last 30 ms
        } else if p + margin < pos("Opener") {
            Some(0)
        } else if p > pos("Opener") + margin && p + margin < pos("Ballad") {
            Some(1)
        } else if p > pos("Ballad") + margin {
            Some(2)
        } else {
            None
        }
    };
    if std::env::var("OSMT_TRACE").is_ok() {
        eprintln!("Opener {} Ballad {}", pos("Opener"), pos("Ballad"));
        for t in trace.iter().step_by(4) {
            eprintln!("{t:?}");
        }
    }
    let mut seen = [0usize; 3];
    for &(p, l, r) in &trace {
        let Some(sec) = section(p) else { continue };
        seen[sec] += 1;
        let ok = match sec {
            0 => l < 1e-3 && r < 1e-3,
            1 => r > 0.9 * SIDE && l < 1e-3, // Opener as edited: hard right
            _ => l > 0.9 * SIDE && r < 1e-3, // Ballad: track 2 hard left
        };
        assert!(ok, "section {sec} at {p}: left {l}, right {r}");
    }
    assert!(seen.iter().all(|&n| n > 20), "{seen:?}");

    // A seek back into the base section: silent again.
    ctl.seek(pos("Opener") / 4);
    let deadline = Instant::now() + WAIT;
    while ctl.player_buffered() == Some(false) {
        assert!(Instant::now() < deadline, "never buffered");
        ctl.step_output(1).unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    let trace = windows(&play(&mut ctl, 100));
    assert!(
        trace[60..].iter().all(|&(_, l, r)| l < 1e-3 && r < 1e-3),
        "{trace:?}"
    );
}

#[test]
fn switched_off_edits_change_the_base_mix_and_snapshots_stay_unused() {
    let dir = TestDir::new("off");
    let mut ctl = controller(&dir.0);
    ctl.record().unwrap();
    for _ in 0..100 {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
    ctl.go_at(Instant::now()).unwrap();
    tick_until(&mut ctl, "Opener", |c| c.mix_in_effect().is_some());
    ctl.stop_recording().unwrap();
    ctl.seek(u64::MAX / 2);
    assert!(matches!(
        ctl.mix_section(),
        MixSection::Marker { own: true, .. }
    ));

    ctl.set_section_mixes(false);
    assert_eq!(ctl.mix_section(), MixSection::Off);
    assert_eq!(ctl.mix_in_effect(), None);
    assert!(!ctl.can_save_to_song());
    ctl.set_mix_level(&[3], -3.0).unwrap();
    assert_eq!(
        ctl.show().track(3).unwrap().mix.level_db,
        -3.0,
        "the base mix"
    );
    let t3 = ctl.show().track(3).unwrap().clone();
    assert_eq!(ctl.track_mix(&t3).level_db, -3.0);
    // The marker keeps its snapshot, unchanged and unused.
    assert_eq!(marker_mix(&ctl, "Opener"), Some(solo_mix(1, -1.0)));
    assert_eq!(on_disk(&ctl).markers[0].mix, Some(solo_mix(1, -1.0)));
    // On again: the section's mix is back.
    ctl.set_section_mixes(true);
    assert!(ctl.track_mix(&t3).is_off());
    // A song's snapshot can be cleared; unknown songs and tracks refused.
    let id = ctl.setlist().unwrap().songs[1].id;
    ctl.set_song_mix(id, None).unwrap();
    assert_eq!(ctl.setlist().unwrap().songs[1].mix, None);
    assert!(ctl.set_song_mix(999, None).is_err());
    assert!(ctl.set_pan(&[1, 99], 0.5).is_err());
}

fn frame(ctx: &eframe::egui::Context, app: &mut osmt_app::OsmtApp) {
    use eframe::egui;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600.0, 1000.0),
        )),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| app.draw(ui));
    out.textures_delta.clear(); // no GPU here
    assert!(!ctx.tessellate(out.shapes, out.pixels_per_point).is_empty());
}

#[test]
fn the_mixer_section_bar_setlist_and_marker_list_draw() {
    let dir = TestDir::new("draw");
    let mut ctl = controller(&dir.0);
    ctl.record().unwrap();
    for _ in 0..100 {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
    ctl.go_at(Instant::now()).unwrap();
    tick_until(&mut ctl, "Opener", |c| c.mix_in_effect().is_some());
    ctl.stop_recording().unwrap();
    ctl.seek(u64::MAX / 2);
    let mut app = osmt_app::OsmtApp::new(ctl);
    app.setlist.open = true;
    app.main_view = osmt_app::app::View::Mixer;
    let ctx = eframe::egui::Context::default();
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    assert!(app.ctl.can_save_to_song());
    app.main_view = osmt_app::app::View::Lanes;
    frame(&ctx, &mut app);
}
