// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel names in the app (FR-28): importing through the
//! controller keeps IDs, lane order and FR-22 channels, is refused while
//! recording, and the windows draw headless.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use osmt_app::settings::Settings;
use osmt_app::{Controller, OsmtApp};
use osmt_console::{
    parse_channel_list, ConsoleKind, ConsoleSettings, ImportOptions, ImportPlan, Mapping,
};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

fn fake(channels: u16) -> Device {
    Device::fake(FakeConfig {
        channels,
        buffer_frames: 64,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-console-{name}-{}-{}",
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

#[test]
fn import_keeps_ids_lanes_and_unavailable_channels() {
    let mut ctl = Controller::with_device(Settings::default(), fake(8)).unwrap();
    ctl.new_show(4).unwrap();
    let ids: Vec<u32> = ctl.show().tracks().iter().map(|t| t.id).collect();
    // Track 4 on channel 12 of an 8-channel device: unavailable (FR-22).
    ctl.edit_show(|s| s.set_channel(ids[3], 12)).unwrap();
    ctl.edit_show(|s| s.move_lanes(&[ids[2]], Some(ids[0])))
        .unwrap();
    let lanes = ctl.show().lane_ids();

    let list = parse_channel_list("1,Kick,red\n2,Snare\n3,Hat\n4,Tom\n5,Bass\n6,Gtr\n").channels;
    let opts = ImportOptions {
        raise_track_count: true,
        ..Default::default()
    };
    let plan = ImportPlan::new(ctl.show(), &list, opts);
    // Console channels 4–6 have no track: three tracks are added on them.
    assert_eq!(ctl.import_names(&plan, "a test").unwrap(), 6);

    let s = ctl.show();
    let names: Vec<&str> = s.tracks().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["Kick", "Snare", "Hat", "Track-04", "Tom", "Bass", "Gtr"]
    );
    let chans: Vec<u32> = s.tracks().iter().map(|t| t.channel).collect();
    assert_eq!(chans, [1, 2, 3, 12, 4, 5, 6]);
    assert_eq!(
        &s.tracks().iter().map(|t| t.id).collect::<Vec<_>>()[..4],
        ids
    );
    assert_eq!(s.tracks()[3].channel, 12, "unavailable track left alone");
    assert_eq!(&s.lane_ids()[..4], lanes, "lane order kept");
    assert!(ctl.show_dirty());
}

#[test]
fn import_is_refused_while_recording() {
    let dir = TestDir::new("rec");
    let mut ctl = Controller::with_device(Settings::default(), fake(4)).unwrap();
    ctl.new_show(2).unwrap();
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while ctl.disk().is_none() {
        ctl.tick(Instant::now());
        assert!(Instant::now() < deadline, "disk estimate");
        std::thread::sleep(Duration::from_millis(2));
    }
    ctl.record().unwrap();
    let list = parse_channel_list("1,Kick\n").channels;
    let plan = ImportPlan::new(ctl.show(), &list, ImportOptions::default());
    assert!(ctl.import_names(&plan, "a test").is_err());
    assert_eq!(ctl.show().tracks()[0].name, "Track-01");
    ctl.stop_recording().unwrap();
}

#[test]
fn console_settings_are_saved_in_the_show() {
    let dir = TestDir::new("save");
    let mut ctl = Controller::with_device(Settings::default(), fake(2)).unwrap();
    ctl.new_show(2).unwrap();
    assert_eq!(ctl.console_settings(), ConsoleSettings::default());
    let s = ConsoleSettings {
        kind: ConsoleKind::Yamaha,
        address: "10.0.0.20".into(),
        markers_on_scene_recall: false,
    };
    ctl.set_console_settings(s.clone());
    let path = dir.0.join("s.osmt");
    ctl.save_show(Some(&path)).unwrap();
    let back = osmt_core::ShowConfig::load(&path).unwrap();
    assert_eq!(back.console, Some(s));
}

fn frame(ctx: &egui::Context, app: &mut OsmtApp) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600.0, 1000.0),
        )),
        ..Default::default()
    };
    let mut out = ctx.run_ui(input, |ui| app.draw(ui));
    out.textures_delta.clear();
    let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
    assert!(!prims.is_empty());
}

#[test]
fn console_windows_draw() {
    let ctl = Controller::with_device(Settings::default(), fake(2)).unwrap();
    let mut app = OsmtApp::new(ctl);
    app.ctl.new_show(4).unwrap();
    app.console.settings_open = true;
    app.console.import_open = true;
    app.console.options.mapping = Mapping::TrackOrder;
    app.console
        .load_csv("a list", "Ch;Name;Color\n1;Kick;red\n9;Vox;\n0;Bad\n");
    let ctx = egui::Context::default();
    frame(&ctx, &mut app);
    frame(&ctx, &mut app);
    assert!(app.console.settings_open && app.console.import_open);
}
