// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel per track through the app controller (v0.7.1, v0.9):
//! set by hand or from a Wing or X32 routing read, saved with the show, used by the mix
//! grab, refused while recording; the routing preview and the show editor
//! draw. The console side (queries, matching) is tested in `osmt-console`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use osmt_app::controller::GrabTarget;
use osmt_app::settings::Settings;
use osmt_app::Controller;
use osmt_console::{
    ChannelMix, ConsoleFader, ConsoleMixRead, ConsoleRoute, Mapping, MixPlan, StripInput,
    WingRouting, WingSource, X32Routing,
};
use osmt_core::ShowConfig;
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-routing-{name}-{}-{}",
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

fn controller() -> Controller {
    let device = Device::fake(FakeConfig {
        name: "Fake".into(),
        channels: 4,
        buffer_frames: 64,
        signal: FakeSignal::Sine { amplitude: 0.5 },
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    });
    let mut ctl = Controller::with_device(Settings::default(), device).unwrap();
    ctl.new_show(4).unwrap();
    ctl
}

/// USB 1: LCL 5 on strip 12; USB 2: A 3 on no strip; USB 3: B 1 on strips
/// 2 and 4; USB 4: LCL 4 on strip 4 (its own channel).
fn routing() -> WingRouting {
    let src = |g: &str, i| Some(WingSource::new(g, i));
    let strip = |g: &str, i| {
        Some(StripInput {
            main: src(g, i),
            ..StripInput::default()
        })
    };
    let mut strips = vec![strip("OFF", 1); 40];
    strips[11] = strip("LCL", 5);
    strips[1] = strip("B", 1);
    strips[3] = Some(StripInput {
        main: src("LCL", 4),
        alt: src("B", 1),
        alt_on: false,
        stereo: false,
    });
    strips[2] = strip("B", 1);
    let mut usb = vec![src("OFF", 1); 48];
    usb[0] = src("LCL", 5);
    usb[1] = src("A", 3);
    usb[2] = src("B", 1);
    usb[3] = src("LCL", 4);
    WingRouting {
        usb,
        strips,
        user: BTreeMap::new(),
    }
}

#[test]
fn routes_apply_save_and_steer_the_grab() {
    let dir = TestDir::new("apply");
    let mut ctl = controller();
    let plan = routing().plan(ctl.show());
    let mut picks = BTreeMap::new();
    picks.insert(3, ConsoleRoute::Channel(2));
    assert_eq!(ctl.apply_console_routes(&plan, &picks).unwrap(), 3);
    let routes: Vec<Option<u32>> = ctl
        .show()
        .tracks()
        .iter()
        .map(|t| t.console_channel())
        .collect();
    assert_eq!(routes, vec![Some(12), None, Some(2), Some(4)]);
    // By hand: back to the default, then to strip 7.
    ctl.set_console_route(1, None).unwrap();
    ctl.set_console_route(1, Some(ConsoleRoute::Channel(7)))
        .unwrap();
    assert_eq!(ctl.show().tracks()[0].console_channel(), Some(7));

    // Saved with the show.
    let path = dir.0.join("Wing.osmt");
    ctl.save_show(Some(&path)).unwrap();
    let back = ShowConfig::load(&path).unwrap();
    assert_eq!(back.tracks()[1].console, Some(ConsoleRoute::None));
    assert_eq!(back.tracks()[0].console, Some(ConsoleRoute::Channel(7)));

    // The grab takes strip 7 for track 1, nothing for track 2.
    let read = ConsoleMixRead {
        model: None,
        channels: (1..=8)
            .map(|n| ChannelMix {
                channel: n,
                mix: ConsoleFader::new(-f64::from(n), 0.0, false),
            })
            .collect(),
    };
    let current = ctl.grab_current(GrabTarget::Base);
    let grab = MixPlan::new(ctl.show(), &read, Mapping::ByChannel, &current);
    ctl.apply_grab(GrabTarget::Base, &grab).unwrap();
    let levels: Vec<f64> = ctl.show().tracks().iter().map(|t| t.mix.level_db).collect();
    assert_eq!(levels, vec![-7.0, 0.0, -2.0, -4.0]);
}

#[test]
fn routes_are_locked_while_recording() {
    let dir = TestDir::new("rec");
    let mut ctl = controller();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.arm_all();
    ctl.record().unwrap();
    for _ in 0..10 {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
    assert!(ctl
        .set_console_route(1, Some(ConsoleRoute::Channel(9)))
        .is_err());
    let plan = routing().plan(ctl.show());
    assert!(ctl.apply_console_routes(&plan, &BTreeMap::new()).is_err());
    assert_eq!(ctl.show().tracks()[0].console, None);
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
fn the_routing_preview_and_show_editor_draw() {
    let mut ctl = controller();
    ctl.set_console_route(2, Some(ConsoleRoute::None)).unwrap();
    let mut app = osmt_app::OsmtApp::new(ctl);
    app.show_editor = true;
    let ctx = eframe::egui::Context::default();
    frame(&ctx, &mut app);
    app.open_routing_preview(routing());
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    assert!(app.routing_open());
    app.close_routing();
    assert!(!app.routing_open());
}

#[test]
fn the_routing_preview_draws_an_x32_read() {
    // Default X32 routing, but card outputs 1-8 carry Out 1-8 and Out 1 is
    // strip 12's direct out.
    let read = X32Routing {
        inputs: vec![Some(0), Some(1), Some(2), Some(3)],
        card: vec![Some(20), Some(1), Some(2), Some(3)],
        strips: (1..=32).map(Some).collect(),
        outputs: [(1, 26 + 11)].into_iter().collect(),
        ..X32Routing::default()
    };
    let ctl = controller();
    let plan = osmt_console::ConsoleRouting::from(read.clone()).plan(ctl.show());
    assert_eq!(plan.rows[0].new, Some(Some(ConsoleRoute::Channel(12))));
    let mut app = osmt_app::OsmtApp::new(ctl);
    let ctx = eframe::egui::Context::default();
    app.open_routing_preview(read);
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    assert!(app.routing_open());
}
