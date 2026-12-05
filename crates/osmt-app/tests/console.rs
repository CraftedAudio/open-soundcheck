// SPDX-License-Identifier: GPL-3.0-or-later

//! Console channel names in the app (FR-28): importing through the
//! controller keeps IDs, lane order and FR-22 channels, is refused while
//! recording, and the windows draw headless.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use osmt_app::controller::ConsoleLink;
use osmt_app::settings::Settings;
use osmt_app::{Controller, OsmtApp};
use osmt_console::{
    parse_channel_list, ConsoleKind, ConsoleSettings, ImportOptions, ImportPlan, Mapping,
    WatchTiming,
};
use osmt_core::{AutoState, MarkerSource};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};
use rosc::{OscMessage, OscPacket, OscType};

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
    app.ctl.set_console_settings(ConsoleSettings {
        kind: ConsoleKind::Yamaha,
        address: "127.0.0.1:9".into(),
        markers_on_scene_recall: true,
    });
    let ctx = egui::Context::default();
    frame(&ctx, &mut app);
    frame(&ctx, &mut app);
    assert!(app.console.settings_open && app.console.import_open);
}

// ------------------------------------------------ scene recalls (Milestone 16)

const FAST: WatchTiming = WatchTiming {
    heartbeat: Duration::from_millis(50),
    lost_after: Duration::from_millis(400),
    retry: Duration::from_millis(150),
    renew: Duration::from_millis(200),
    name_wait: Duration::from_millis(300),
    repeat: Duration::from_millis(200),
};

#[derive(Default)]
struct X32State {
    silent: bool,
    client: Option<SocketAddr>,
    scenes: HashMap<u32, String>,
    received: usize,
}

/// A small simulated X32: answers /info and scene names, and sends scene
/// recalls to whoever asked last.
struct X32 {
    addr: SocketAddr,
    sock: UdpSocket,
    state: Arc<Mutex<X32State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn osc(sock: &UdpSocket, to: SocketAddr, addr: &str, args: Vec<OscType>) {
    let p = OscPacket::Message(OscMessage {
        addr: addr.into(),
        args,
    });
    let _ = sock.send_to(&rosc::encoder::encode(&p).unwrap(), to);
}

impl X32 {
    fn start() -> Self {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let addr = sock.local_addr().unwrap();
        let state: Arc<Mutex<X32State>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (s2, st2, stop2) = (sock.try_clone().unwrap(), state.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut buf = vec![0u8; 4096];
            while !stop2.load(Ordering::Relaxed) {
                let Ok((n, from)) = s2.recv_from(&mut buf) else {
                    continue;
                };
                let Ok((_, OscPacket::Message(m))) = rosc::decoder::decode_udp(&buf[..n]) else {
                    continue;
                };
                let mut st = st2.lock().unwrap();
                st.received += 1;
                if st.silent {
                    continue;
                }
                st.client = Some(from);
                if m.addr == "/info" {
                    let args = ["V2.05", "osc-server", "X32", "4.06"]
                        .map(|a| OscType::String(a.into()))
                        .to_vec();
                    osc(&s2, from, "/info", args);
                } else if let Some(n) = m
                    .addr
                    .strip_prefix("/-show/showfile/scene/")
                    .and_then(|r| r.strip_suffix("/name"))
                    .and_then(|n| n.parse::<u32>().ok())
                {
                    let name = st.scenes.get(&n).cloned().unwrap_or_default();
                    osc(&s2, from, &m.addr, vec![OscType::String(name)]);
                }
            }
        });
        X32 {
            addr,
            sock,
            state,
            stop,
            thread: Some(thread),
        }
    }

    fn recall(&self, n: i32, name: &str) {
        let mut st = self.state.lock().unwrap();
        st.scenes.insert(n as u32, name.into());
        if let Some(c) = st.client {
            osc(
                &self.sock,
                c,
                "/-show/prepos/current",
                vec![OscType::Int(n)],
            );
        }
    }

    fn set_silent(&self, silent: bool) {
        self.state.lock().unwrap().silent = silent;
    }

    fn received(&self) -> usize {
        self.state.lock().unwrap().received
    }
}

impl Drop for X32 {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn tick_until(ctl: &mut Controller, what: &str, mut done: impl FnMut(&Controller) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if ctl.is_recording() {
            ctl.step_input(1).unwrap();
        }
        ctl.tick(Instant::now());
        if done(ctl) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn logged(ctl: &Controller, text: &str) -> bool {
    ctl.messages().iter().any(|m| m.text.contains(text))
}

fn marker_count(ctl: &Controller) -> usize {
    ctl.session().map_or(0, |s| s.markers.len())
}

#[test]
fn scene_recalls_place_console_markers_while_recording() {
    let dir = TestDir::new("scenes");
    let sim = X32::start();
    let mut ctl = Controller::with_device(Settings::default(), fake(4)).unwrap();
    ctl.new_show(2).unwrap();
    ctl.arm_all();
    ctl.new_folder(&dir.0.join("rec")).unwrap();
    ctl.set_console_timing(FAST);
    ctl.set_console_settings(ConsoleSettings {
        kind: ConsoleKind::X32,
        address: sim.addr.to_string(),
        markers_on_scene_recall: true,
    });
    tick_until(&mut ctl, "connected", |c| {
        matches!(c.console_link(), ConsoleLink::Connected { .. })
    });
    assert!(logged(&ctl, "Console connected (X32)"));

    // Stopped: logged, no marker.
    sim.recall(3, "Soundcheck");
    tick_until(&mut ctl, "recall while stopped", |c| {
        logged(c, "not recording, so no marker")
    });
    assert_eq!(marker_count(&ctl), 0);

    // Recording with auto-markers on: a named console marker, which starts
    // a song for the detector.
    ctl.set_auto_markers_on(true);
    tick_until(&mut ctl, "disk estimate", |c| c.disk().is_some());
    ctl.record().unwrap();
    tick_until(&mut ctl, "detector", |c| {
        c.auto_marker_state() == Some(AutoState::WaitingForSilence)
    });
    sim.recall(4, "Verse");
    tick_until(&mut ctl, "console marker", |c| marker_count(c) == 1);
    let m = ctl.session().unwrap().markers[0].clone();
    assert_eq!(
        (m.name.as_str(), m.source),
        ("Verse", MarkerSource::Console)
    );
    tick_until(&mut ctl, "song started", |c| {
        c.auto_marker_state() == Some(AutoState::InSong)
    });
    sim.recall(5, "");
    tick_until(&mut ctl, "unnamed scene", |c| marker_count(c) == 2);
    assert_eq!(ctl.session().unwrap().markers[1].name, "Scene 5");

    // The console drops off and comes back; recording goes on.
    sim.set_silent(true);
    tick_until(&mut ctl, "lost", |c| {
        matches!(c.console_link(), ConsoleLink::Lost { .. })
    });
    assert!(logged(&ctl, "Console not reachable"));
    assert!(ctl.is_recording());
    sim.set_silent(false);
    tick_until(&mut ctl, "back", |c| {
        matches!(c.console_link(), ConsoleLink::Connected { .. })
    });
    ctl.stop_recording().unwrap();

    // Switched off: the watch stops and sends nothing more.
    ctl.set_scene_markers(false);
    ctl.tick(Instant::now());
    assert_eq!(ctl.console_link(), &ConsoleLink::Off);
    std::thread::sleep(Duration::from_millis(100));
    let n = sim.received();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(sim.received(), n, "nothing sent after switching off");
}
