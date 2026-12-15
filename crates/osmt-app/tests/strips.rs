// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 48 acceptance tests through the app controller (FR-48), on
//! manually clocked fake devices: type switching (Off keeps the settings,
//! the other type asks and starts from defaults), copy, paste and reset to
//! selected tracks, factory and user presets (one file per type in the
//! settings folder, never overwriting a file it cannot read), strip meters
//! from the mix thread, edits while recording, and the editor drawn
//! headless with both strip types.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use osmt_app::settings::Settings;
use osmt_app::{Controller, OsmtApp};
use osmt_core::strip::SModule;
use osmt_core::strip_presets::factory_presets;
use osmt_core::{LightStrip, ShowConfig, Strip, StripKind, UserPresets};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};

// Any allocation inside an audio callback aborts this test binary (debug
// builds; the crate compiles the checker out of release builds).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block
const AMP: f32 = 0.5; // the fake sines' peak

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-strips-{name}-{}-{}",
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

fn device(name: &str, channels: u16, signal: FakeSignal) -> Device {
    Device::fake(FakeConfig {
        name: name.into(),
        channels,
        buffer_frames: B as u32,
        signal,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// A controller on a 4-channel fake device with a 4-track show, its
/// stereo mix on another fake device.
fn controller() -> Controller {
    let main = device("Fake", 4, FakeSignal::Sine { amplitude: AMP });
    let mut ctl = Controller::with_device(Settings::default(), main).unwrap();
    ctl.new_show(4).unwrap();
    ctl.set_stereo_opener(Box::new(|_| {
        Ok(device("Fake Headphones", 2, FakeSignal::Silence))
    }));
    ctl
}

fn light(edit: impl FnOnce(&mut LightStrip)) -> Strip {
    let mut s = LightStrip::default();
    edit(&mut s);
    Strip::Light(Box::new(s))
}

/// The track's strip as the show file stores it.
fn strip_json(ctl: &Controller, id: u32) -> Option<serde_json::Value> {
    let json: serde_json::Value = serde_json::from_str(&ctl.show().to_json().unwrap()).unwrap();
    let t = json["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == id)
        .unwrap()
        .clone();
    t.get("mix").and_then(|m| m.get("strip")).cloned()
}

fn run_input(ctl: &mut Controller, blocks: usize) {
    for _ in 0..blocks {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
        let o = ctl.stereo_out_mut().expect("stereo mix playing");
        o.pump();
        o.step_device(B).unwrap();
    }
}

#[test]
fn off_keeps_the_settings_and_the_other_type_starts_from_defaults() {
    let mut ctl = controller();
    assert_eq!(ctl.strip_choice(1), None);
    // Off on a track without a strip changes nothing.
    ctl.set_strip_kind(&[1], None).unwrap();
    assert_eq!(ctl.track_strip(1), None);

    ctl.set_strip_kind(&[1, 2], Some(StripKind::Light)).unwrap();
    assert_eq!(ctl.strip_choice(1), Some(StripKind::Light));
    assert_eq!(ctl.track_strip(2), Some(&Strip::new(StripKind::Light)));
    let edited = light(|l| {
        l.hpf_hz = Some(100.0);
        l.comp.ratio = 4.0;
    });
    ctl.set_track_strip(1, edited.clone()).unwrap();
    assert!(ctl.show_dirty());

    // Off: kept with "on": false; back to Light: restored.
    ctl.set_strip_kind(&[1], None).unwrap();
    assert_eq!(ctl.strip_choice(1), None);
    let json = strip_json(&ctl, 1).unwrap();
    assert_eq!(json["on"], false);
    assert_eq!(json["hpf_hz"], 100.0);
    assert!(ctl.strip_switch_replaces(&[1], StripKind::Light).is_empty());
    ctl.set_strip_kind(&[1], Some(StripKind::Light)).unwrap();
    assert_eq!(ctl.track_strip(1), Some(&edited));

    // To S-Channel: tracks 1 and 2 would lose their Light strips (also
    // one switched off), track 3 has none.
    ctl.set_strip_kind(&[2], None).unwrap();
    assert_eq!(
        ctl.strip_switch_replaces(&[1, 2, 3], StripKind::SChannel),
        vec![1, 2]
    );
    ctl.set_strip_kind(&[1, 2, 3], Some(StripKind::SChannel))
        .unwrap();
    for id in [1, 2, 3] {
        assert_eq!(ctl.track_strip(id), Some(&Strip::new(StripKind::SChannel)));
    }
    assert_eq!(
        strip_json(&ctl, 1).unwrap(),
        serde_json::json!({"type": "s_channel"})
    );

    // An unknown track: nothing changes.
    assert!(ctl
        .set_strip_kind(&[4, 99], Some(StripKind::Light))
        .is_err());
    assert_eq!(ctl.track_strip(4), None);

    // The strip survives save and load.
    let dir = TestDir::new("save");
    let path = dir.0.join("show.osmt");
    ctl.save_show(Some(&path)).unwrap();
    let loaded = ShowConfig::load(&path).unwrap();
    assert_eq!(
        loaded.track(1).unwrap().mix.strip,
        Some(Strip::new(StripKind::SChannel))
    );
}

#[test]
fn copy_paste_and_reset_to_the_selected_tracks() {
    let mut ctl = controller();
    assert!(ctl.copy_strip(1).is_err(), "nothing to copy");
    ctl.reset_strip(&[4]).unwrap();
    assert_eq!(ctl.track_strip(4), None, "reset leaves a track Off");
    assert!(ctl.paste_strip(&[2]).is_err(), "nothing copied");

    let mut kick = light(|l| {
        l.lf.gain_db = 4.0;
        l.gate.range_db = 20.0;
    });
    ctl.set_track_strip(1, kick.clone()).unwrap();
    ctl.set_strip_kind(&[3], Some(StripKind::SChannel)).unwrap();
    // A strip switched Off is copied as it is.
    ctl.set_strip_kind(&[1], None).unwrap();
    ctl.copy_strip(1).unwrap();
    kick.set_on(false);
    assert_eq!(ctl.strip_clipboard(), Some(&kick));
    // Editing the track afterwards does not change the copy.
    ctl.set_strip_kind(&[1], Some(StripKind::Light)).unwrap();
    assert_eq!(ctl.strip_clipboard(), Some(&kick));

    // Pasting over track 3's S-Channel asks first.
    assert_eq!(ctl.paste_replaces(&[2, 3, 4]), vec![3]);
    ctl.paste_strip(&[2, 3, 4]).unwrap();
    for id in [2, 3, 4] {
        assert_eq!(ctl.track_strip(id), Some(&kick));
    }
    assert!(ctl.paste_strip(&[2, 99]).is_err());

    // Reset: each strip to its type's defaults, switched on; a track
    // without a strip stays Off.
    ctl.set_strip_kind(&[4], Some(StripKind::SChannel)).unwrap();
    let mut s = Strip::new(StripKind::SChannel);
    if let Strip::SChannel(x) = &mut s {
        x.comp.on = true;
        x.order = [
            SModule::Comp,
            SModule::Pre,
            SModule::Gate,
            SModule::Ds,
            SModule::Eq,
        ];
    }
    ctl.set_track_strip(4, s).unwrap();
    ctl.reset_strip(&[1, 2, 4]).unwrap();
    assert_eq!(ctl.track_strip(1), Some(&Strip::new(StripKind::Light)));
    assert_eq!(ctl.track_strip(2), Some(&Strip::new(StripKind::Light)));
    assert_eq!(ctl.track_strip(4), Some(&Strip::new(StripKind::SChannel)));
    assert_eq!(ctl.track_strip(3), Some(&kick), "not listed, not reset");
    assert!(ctl.reset_strip(&[99]).is_err());
}

#[test]
fn factory_and_user_presets_one_file_per_type() {
    let dir = TestDir::new("presets");
    let mut ctl = controller();
    ctl.set_presets_folder(Some(dir.0.clone()));
    assert!(ctl
        .user_strip_presets(StripKind::Light)
        .presets()
        .is_empty());

    // A factory preset sets the strip, switched on.
    for kind in [StripKind::Light, StripKind::SChannel] {
        let list = ctl.factory_strip_presets(kind);
        assert_eq!(list, factory_presets(kind));
        let p = list.last().unwrap();
        ctl.set_strip_kind(&[1], None).unwrap();
        ctl.apply_strip_preset(1, &p.strip).unwrap();
        assert_eq!(ctl.track_strip(1), Some(&p.strip));
        assert_eq!(ctl.strip_choice(1), Some(kind));
    }

    // User presets: saved into their type's file.
    let kick = light(|l| l.lf.gain_db = 5.0);
    ctl.save_user_preset("Kick", &kick).unwrap();
    ctl.save_user_preset("Snare", &light(|l| l.hmf.gain_db = 2.0))
        .unwrap();
    let s_lead = factory_presets(StripKind::SChannel)[0].strip.clone();
    ctl.save_user_preset("Lead", &s_lead).unwrap();
    let light_file = dir.0.join("strip-presets-light.json");
    let s_file = dir.0.join("strip-presets-s-channel.json");
    assert_eq!(
        ctl.user_presets_path(StripKind::Light).as_deref(),
        Some(light_file.as_path())
    );
    let read =
        |p: &PathBuf, kind| UserPresets::from_json(&std::fs::read(p).unwrap(), kind).unwrap();
    assert_eq!(read(&light_file, StripKind::Light).presets().len(), 2);
    assert_eq!(
        read(&s_file, StripKind::SChannel).presets()[0].strip,
        s_lead
    );
    // Presets are not part of the show.
    assert!(!ctl.show().to_json().unwrap().contains("Kick"));

    // Rename, replace, delete; refused names change nothing.
    ctl.rename_user_preset(StripKind::Light, "snare", "Snare top")
        .unwrap();
    assert!(ctl
        .rename_user_preset(StripKind::Light, "Kick", "SNARE TOP")
        .is_err());
    assert!(ctl.save_user_preset("  ", &kick).is_err());
    let kick2 = light(|l| l.lf.gain_db = 6.0);
    ctl.save_user_preset("kick", &kick2).unwrap();
    ctl.delete_user_preset(StripKind::Light, "Snare top")
        .unwrap();
    assert!(ctl.delete_user_preset(StripKind::Light, "Nope").is_err());
    let on_disk = read(&light_file, StripKind::Light);
    assert_eq!(on_disk, *ctl.user_strip_presets(StripKind::Light));
    assert_eq!(on_disk.presets().len(), 1);
    assert_eq!(on_disk.presets()[0].name, "kick");
    assert_eq!(on_disk.presets()[0].strip, kick2);
    // A user preset goes on a track like a factory one.
    ctl.apply_strip_preset(2, &on_disk.presets()[0].strip)
        .unwrap();
    assert_eq!(ctl.track_strip(2), Some(&kick2));
    assert!(!dir.0.join("strip-presets-light.json.tmp").exists());

    // Another controller with the same settings folder finds them.
    let mut other = controller();
    other.set_presets_folder(Some(dir.0.clone()));
    assert_eq!(other.user_strip_presets(StripKind::Light), &on_disk);

    // A file it cannot read (a later version) is never overwritten.
    let newer = br#"{"format":"osmt-strip-presets","version":7,"type":"light","presets":[]}"#;
    std::fs::write(&light_file, newer).unwrap();
    other.set_presets_folder(Some(dir.0.clone()));
    assert!(other
        .user_strip_presets(StripKind::Light)
        .presets()
        .is_empty());
    let err = other.save_user_preset("Kick", &kick).unwrap_err();
    assert!(err.to_string().contains("not changed"), "{err}");
    assert_eq!(std::fs::read(&light_file).unwrap(), newer);
    // The other type's file is unaffected.
    other.save_user_preset("Lead 2", &s_lead).unwrap();
    assert_eq!(read(&s_file, StripKind::SChannel).presets().len(), 2);

    // Without a settings folder they stay in memory.
    let mut mem = controller();
    mem.save_user_preset("Kick", &kick).unwrap();
    assert_eq!(mem.user_presets_path(StripKind::Light), None);
    assert_eq!(mem.user_strip_presets(StripKind::Light).presets().len(), 1);
}

#[test]
fn meters_come_from_the_mix_thread_and_edits_apply_while_recording() {
    let dir = TestDir::new("rec");
    let mut ctl = controller();
    // A hard Light compressor on track 1.
    ctl.set_track_strip(
        1,
        light(|l| {
            l.comp.threshold_db = -38.0;
            l.comp.ratio = 20.0;
        }),
    )
    .unwrap();
    assert_eq!(ctl.strip_reading(1), None, "no stereo mix yet");
    ctl.set_stereo_on(true);
    run_input(&mut ctl, 200);
    let r = ctl.strip_reading(1).expect("track 1's strip runs");
    run_input(&mut ctl, 20);
    let r2 = ctl.strip_reading(1).unwrap();
    assert!(r.comp_db.max(r2.comp_db) > 10.0, "{r:?} {r2:?}");
    assert!(r2.input > 0.4 && r2.output > 0.0, "{r2:?}");
    assert_eq!(ctl.strip_reading(2), None, "no strip on track 2");

    // While recording: type switches, edits and paste go through at once.
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.record().unwrap();
    run_input(&mut ctl, 50);
    ctl.set_strip_kind(&[2], Some(StripKind::SChannel)).unwrap();
    ctl.copy_strip(1).unwrap();
    ctl.paste_strip(&[3]).unwrap();
    run_input(&mut ctl, 200);
    assert!(ctl.strip_reading(2).is_some());
    assert!(ctl.strip_reading(3).is_some());
    ctl.set_strip_kind(&[1], None).unwrap();
    run_input(&mut ctl, 50);
    ctl.stop_recording().unwrap();
    assert_eq!(ctl.dropout_frames(), 0);
}

fn frame(ctx: &eframe::egui::Context, app: &mut OsmtApp) {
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
fn the_editor_draws_both_types_in_the_mixer() {
    let mut ctl = controller();
    ctl.set_strip_kind(&[1], Some(StripKind::Light)).unwrap();
    ctl.set_strip_kind(&[2], Some(StripKind::SChannel)).unwrap();
    ctl.set_strip_kind(&[3], Some(StripKind::Light)).unwrap();
    ctl.set_strip_kind(&[3], None).unwrap();
    ctl.set_stereo_on(true);
    run_input(&mut ctl, 20);
    let mut app = OsmtApp::new(ctl);
    app.main_view = osmt_app::app::View::Mixer;
    let ctx = eframe::egui::Context::default();
    for id in [1, 2, 3, 4] {
        app.open_strip_editor(id);
        for _ in 0..3 {
            frame(&ctx, &mut app);
        }
        assert_eq!(app.strip_editor_track(), Some(id));
    }
    // Drawing changes nothing.
    assert_eq!(app.ctl.track_strip(1), Some(&Strip::new(StripKind::Light)));
    assert_eq!(
        app.ctl.track_strip(2),
        Some(&Strip::new(StripKind::SChannel))
    );
    assert_eq!(app.ctl.track_strip(4), None);
}
