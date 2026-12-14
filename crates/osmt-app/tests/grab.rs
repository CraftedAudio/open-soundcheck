// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 33 through the app controller (FR-41): a grab preview applies
//! to the base mix, a setlist song's snapshot, or the current section (also
//! while recording, through the writer into `session.json` only). Only
//! level, pan and mute change: polarity is kept, play tracks keep their
//! send level, and channels that did not answer are left unchanged. The
//! console side (queries, values, mapping) is tested in `osmt-console`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use osmt_app::controller::{GrabTarget, MixSection};
use osmt_app::settings::Settings;
use osmt_app::Controller;
use osmt_console::{ChannelMix, ConsoleFader, ConsoleMixRead, Mapping, MixPlan};
use osmt_core::{Session, TrackMix, TrackMode, MIX_OFF_DB};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-grab-{name}-{}-{}",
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

fn manual() -> Device {
    Device::fake(FakeConfig {
        name: "Fake".into(),
        channels: 4,
        buffer_frames: 64,
        signal: FakeSignal::Sine { amplitude: 0.5 },
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// Four tracks; track 4 is a play track with a −6 dB send level; track 1
/// has its polarity inverted in the mix; a setlist with Opener and Ballad.
fn controller() -> Controller {
    let mut ctl = Controller::with_device(Settings::default(), manual()).unwrap();
    ctl.new_show(4).unwrap();
    ctl.set_track_mode(4, TrackMode::Play).unwrap();
    ctl.set_send(&[4], -6.0).unwrap();
    ctl.set_mix_invert(&[1], true).unwrap();
    ctl.edit_setlist(|l| {
        l.paste("Opener\nBallad");
    });
    ctl
}

fn fader(level_db: f64, pan: f64, mute: bool) -> Option<ConsoleFader> {
    Some(ConsoleFader {
        level_db,
        pan,
        mute,
    })
}

/// Console channels 1–5: channel 3 did not answer; channel 5 has no track.
fn console(level: f64) -> ConsoleMixRead {
    ConsoleMixRead {
        model: Some("TF5".into()),
        channels: vec![
            ChannelMix {
                channel: 1,
                mix: fader(level, -0.5, false),
            },
            ChannelMix {
                channel: 2,
                mix: fader(MIX_OFF_DB, 0.0, true),
            },
            ChannelMix {
                channel: 3,
                mix: None,
            },
            ChannelMix {
                channel: 4,
                mix: fader(level - 1.0, 1.0, false),
            },
            ChannelMix {
                channel: 5,
                mix: fader(0.0, 0.0, false),
            },
        ],
    }
}

fn grab(ctl: &mut Controller, target: GrabTarget, level: f64) -> usize {
    let plan = MixPlan::new(
        ctl.show(),
        &console(level),
        Mapping::ByChannel,
        &ctl.grab_current(target),
    );
    ctl.apply_grab(target, &plan).unwrap()
}

/// What channels 1, 2 and 4 of [`console`] give (track 1 keeps its
/// polarity).
fn assert_grabbed(get: impl Fn(u32) -> TrackMix, level: f64, what: &str) {
    assert_eq!(
        get(1),
        TrackMix {
            level_db: level,
            pan: -0.5,
            mute: false,
            invert: true,
        },
        "{what}: track 1, polarity kept"
    );
    assert_eq!(
        get(2),
        TrackMix {
            level_db: MIX_OFF_DB,
            pan: 0.0,
            mute: true,
            invert: false,
        },
        "{what}: track 2"
    );
    assert_eq!(get(3), TrackMix::default(), "{what}: no answer, unchanged");
    assert_eq!(
        get(4),
        TrackMix {
            level_db: level - 1.0,
            pan: 1.0,
            mute: false,
            invert: false,
        },
        "{what}: play track's mix"
    );
}

fn assert_send_untouched(ctl: &Controller) {
    let t = ctl.show().track(4).unwrap();
    assert_eq!(t.send_db, -6.0, "send level never grabbed");
    assert!(t.is_play());
}

#[test]
fn grab_into_the_base_mix_and_a_song() {
    let mut ctl = controller();
    assert_eq!(ctl.mix_section(), MixSection::Off);
    let target = ctl.mixer_grab_target();
    assert_eq!(target, GrabTarget::Base);
    assert_eq!(ctl.grab_target_text(target), "the base mix");
    assert_eq!(grab(&mut ctl, target, -4.0), 3, "tracks 1, 2 and 4");
    let show = ctl.show().clone();
    assert_grabbed(|id| *show.track(id).unwrap().mix, -4.0, "base");
    assert_send_untouched(&ctl);
    // The same values again change nothing.
    assert_eq!(grab(&mut ctl, target, -4.0), 0);

    // Into a song: a full snapshot; the base mix is unchanged.
    let song = ctl.setlist().unwrap().songs[1].id;
    let target = GrabTarget::Song(song);
    assert_eq!(ctl.grab_target_text(target), "song \"Ballad\"");
    assert_eq!(
        grab(&mut ctl, target, 2.0),
        2,
        "track 2 is already off and muted"
    );
    let snap = ctl
        .setlist()
        .unwrap()
        .song(song)
        .unwrap()
        .mix
        .clone()
        .unwrap();
    assert_eq!(snap.0.len(), 4, "a full snapshot");
    assert_grabbed(|id| snap.get(id).unwrap(), 2.0, "song");
    let show = ctl.show().clone();
    assert_grabbed(
        |id| *show.track(id).unwrap().mix,
        -4.0,
        "base after the song",
    );
    assert_send_untouched(&ctl);
    assert!(ctl.setlist().unwrap().songs[0].mix.is_none(), "other song");
}

fn marker_mix(ctl: &Controller, name: &str) -> Option<osmt_core::MixSnapshot> {
    let s = ctl.session().unwrap();
    s.markers.iter().find(|m| m.name == name)?.mix.clone()
}

fn on_disk(ctl: &Controller) -> Session {
    let path = ctl.folder().unwrap().session_path();
    Session::from_json(&std::fs::read_to_string(path).unwrap()).unwrap()
}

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
fn grab_into_the_current_section_while_recording_and_after() {
    let dir = TestDir::new("section");
    let mut ctl = controller();
    ctl.set_section_mixes(true);
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.arm_all();
    ctl.record().unwrap();
    for _ in 0..50 {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
    assert_eq!(ctl.mixer_grab_target(), GrabTarget::Base);
    ctl.go_at(Instant::now()).unwrap();
    tick_until(
        &mut ctl,
        "Opener",
        |c| matches!(c.mix_section(), MixSection::Marker { ref name, .. } if name == "Opener"),
    );
    let target = ctl.mixer_grab_target();
    let GrabTarget::Marker(id) = target else {
        panic!("{target:?}");
    };
    assert_eq!(ctl.grab_target_text(target), "section \"Opener\"");

    // While recording: through the writer to the marker; base unchanged.
    assert_eq!(grab(&mut ctl, target, -3.0), 3);
    tick_until(&mut ctl, "the writer", |c| {
        marker_mix(c, "Opener").is_some()
    });
    let snap = marker_mix(&ctl, "Opener").unwrap();
    assert_eq!(snap.0.len(), 4, "a full snapshot");
    assert_grabbed(|id| snap.get(id).unwrap(), -3.0, "section");
    let t1 = ctl.show().track(1).unwrap().clone();
    assert_eq!(ctl.track_mix(&t1).level_db, -3.0, "in effect");
    assert_eq!(t1.mix.level_db, 0.0, "base unchanged");
    assert_send_untouched(&ctl);
    for _ in 0..50 {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
    ctl.stop_recording().unwrap();
    assert_eq!(ctl.dropout_frames(), 0);
    let disk = on_disk(&ctl);
    let m = disk.markers.iter().find(|m| m.id == id).unwrap();
    assert_eq!(m.mix.as_ref(), Some(&snap));

    // After recording: into session.json at once; no WAV changes.
    let root = ctl.folder().unwrap().root().to_path_buf();
    let before = wavs(&root);
    assert!(before.len() >= 3);
    let pos = disk.marker_timeline_position(m).unwrap();
    ctl.seek(pos + 10);
    assert_eq!(ctl.mixer_grab_target(), target);
    assert_eq!(grab(&mut ctl, target, 5.0), 2, "track 2 unchanged");
    let disk = on_disk(&ctl);
    let snap = disk
        .markers
        .iter()
        .find(|m| m.id == id)
        .unwrap()
        .mix
        .clone()
        .unwrap();
    assert_grabbed(|id| snap.get(id).unwrap(), 5.0, "after recording");
    assert_eq!(wavs(&root), before, "no WAV reopened");
    assert_send_untouched(&ctl);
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
fn the_grab_preview_mixer_and_setlist_draw() {
    let ctl = controller();
    let song = ctl.setlist().unwrap().songs[0].id;
    let mut app = osmt_app::OsmtApp::new(ctl);
    app.setlist.open = true;
    app.main_view = osmt_app::app::View::Mixer;
    let ctx = eframe::egui::Context::default();
    frame(&ctx, &mut app);
    app.open_grab_preview(GrabTarget::Song(song), console(-4.0));
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    assert!(app.grab_open());
    app.open_grab_preview(GrabTarget::Base, console(0.0));
    frame(&ctx, &mut app);
    assert!(app.grab_open());
}
