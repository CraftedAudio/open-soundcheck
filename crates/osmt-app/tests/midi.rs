// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 27 app tests: MIDI program-change markers (FR-36) through the
//! controller, with a simulated MIDI source on the fake device. Markers,
//! song starts and Go land at the frame the program change is handled, on
//! the chosen channel only; bank selects and other messages are ignored;
//! nothing happens while stopped; the double-Go rule applies; a removed
//! port is reported and comes back. Markers are stored as source "remote"
//! (or "go") with "via": "midi". The source cannot send, so nothing is sent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use osmt_app::controller::MidiLink;
use osmt_app::settings::{MidiSettings, Settings};
use osmt_app::Controller;
use osmt_core::{MarkerKind, MarkerSource, MarkerVia, Session};
use osmt_engine::{Device, FakeConfig, FakeSignal, FakeSpeed};
use osmt_remote::{MidiAction, SimMidi};
use serde_json::{json, Value};

#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: u64 = 64;
const WAIT: Duration = Duration::from_secs(10);
const PORT: &str = "Console MIDI";

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-midi-{name}-{}-{}",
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

fn fake() -> Device {
    Device::fake(FakeConfig {
        channels: 4,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

/// A controller with an armed 2-track show, the setlist Opener, Ballad,
/// Closer, a recording folder, and MIDI on `PORT` channel 2 doing `action`.
fn controller(dir: &Path, sim: &SimMidi, action: MidiAction) -> Controller {
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(2).unwrap();
    ctl.arm_all();
    ctl.edit_setlist(|l| l.paste("Opener\nBallad\nCloser"));
    ctl.new_folder(&dir.join("rec")).unwrap();
    ctl.set_midi_source(Arc::new(sim.clone()));
    assert!(ctl
        .set_midi(MidiSettings {
            enabled: true,
            port: None,
            ..MidiSettings::default()
        })
        .is_err());
    ctl.set_midi(MidiSettings {
        enabled: true,
        port: Some(PORT.into()),
        channel: Some(2),
        action,
    })
    .unwrap();
    tick_until(&mut ctl, "MIDI open", |c| {
        *c.midi_link() == MidiLink::Connected(PORT.into())
    });
    ctl
}

fn tick_until(ctl: &mut Controller, what: &str, mut done: impl FnMut(&Controller) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        ctl.tick(Instant::now());
        if done(ctl) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Sends `bytes` on the port and lets the controller handle them (the
/// fake input does not move meanwhile, so the frame is exact).
fn midi(ctl: &mut Controller, sim: &SimMidi, bytes: &[u8]) {
    assert_eq!(sim.receive(PORT, bytes), 1);
    std::thread::sleep(Duration::from_millis(20));
    ctl.tick(Instant::now());
}

fn step(ctl: &mut Controller, blocks: usize) {
    for _ in 0..blocks {
        ctl.step_input(1).unwrap();
        ctl.tick(Instant::now());
    }
}

fn stop(ctl: &mut Controller, dir: &Path) -> (Session, Value) {
    step(ctl, 4);
    std::thread::sleep(Duration::from_millis(50));
    ctl.stop_recording().unwrap();
    let path = dir.join("rec").join("session.json");
    let bytes = std::fs::read(path).unwrap();
    (
        serde_json::from_slice(&bytes).unwrap(),
        serde_json::from_slice(&bytes).unwrap(),
    )
}

#[test]
fn program_changes_place_markers_on_the_chosen_channel_while_recording() {
    let dir = TestDir::new("marker");
    let sim = SimMidi::with_ports(&[PORT, "Other"]);
    let mut ctl = controller(&dir.0, &sim, MidiAction::Marker);
    // Not recording: nothing happens.
    midi(&mut ctl, &sim, &[0xC1, 0]);
    assert!(ctl.session().is_none_or(|s| s.markers.is_empty()));

    ctl.record().unwrap();
    step(&mut ctl, 10);
    // Bank select then program 5 on channel 2: one marker, "Program 5".
    midi(
        &mut ctl,
        &sim,
        &[0xB1, 0x00, 0x01, 0xB1, 0x20, 0x00, 0xC1, 0x04],
    );
    step(&mut ctl, 10);
    // Channel 3, a note and clock: ignored. Running status: program 2.
    midi(&mut ctl, &sim, &[0xC2, 0x07, 0x91, 60, 100, 0xF8]);
    midi(&mut ctl, &sim, &[0xC1, 0x01]);
    let (s, v) = stop(&mut ctl, &dir.0);
    let got: Vec<_> = s
        .markers
        .iter()
        .map(|m| (m.name.as_str(), m.position_samples, m.source, m.via))
        .collect();
    let midi_via = Some(MarkerVia::Midi);
    assert_eq!(
        got,
        [
            ("Program 5", 10 * B, MarkerSource::Remote, midi_via),
            ("Program 2", 20 * B, MarkerSource::Remote, midi_via),
        ]
    );
    // As SPEC "Session": "source": "remote", "via": "midi".
    assert_eq!(v["markers"][0]["source"], json!("remote"));
    assert_eq!(v["markers"][0]["via"], json!("midi"));
    // Stopped again: nothing.
    midi(&mut ctl, &sim, &[0xC1, 0x09]);
    assert_eq!(ctl.session().unwrap().markers.len(), 2);
    assert!(ctl
        .messages()
        .iter()
        .any(|m| m.text.contains("MIDI program 5")));
}

#[test]
fn song_starts_are_named_from_the_setlist() {
    let dir = TestDir::new("song");
    let sim = SimMidi::with_ports(&[PORT]);
    let mut ctl = controller(&dir.0, &sim, MidiAction::SongStart);
    ctl.record().unwrap();
    step(&mut ctl, 5);
    midi(&mut ctl, &sim, &[0xC1, 0x10]);
    step(&mut ctl, 5);
    midi(&mut ctl, &sim, &[0xC1, 0x11]);
    let (s, _) = stop(&mut ctl, &dir.0);
    let got: Vec<_> = s
        .markers
        .iter()
        .map(|m| (m.name.as_str(), m.position_samples, m.kind, m.source, m.via))
        .collect();
    let start = Some(MarkerKind::SongStart);
    let midi_via = Some(MarkerVia::Midi);
    assert_eq!(
        got,
        [
            ("Opener", 5 * B, start, MarkerSource::Remote, midi_via),
            ("Ballad", 10 * B, start, MarkerSource::Remote, midi_via),
        ]
    );
    assert!(s.markers.iter().all(|m| m.song.is_some()));
}

#[test]
fn go_from_midi_follows_the_double_go_rule() {
    let dir = TestDir::new("go");
    let sim = SimMidi::with_ports(&[PORT]);
    let mut ctl = controller(&dir.0, &sim, MidiAction::Go);
    ctl.record().unwrap();
    step(&mut ctl, 3);
    // Two program changes at once: the second is a double Go.
    midi(&mut ctl, &sim, &[0xC1, 0x00, 0x01]);
    let (s, v) = stop(&mut ctl, &dir.0);
    assert_eq!(s.markers.len(), 1);
    let m = &s.markers[0];
    assert_eq!(
        (m.name.as_str(), m.position_samples, m.source, m.via),
        ("Opener", 3 * B, MarkerSource::Go, Some(MarkerVia::Midi))
    );
    assert_eq!(v["markers"][0]["source"], json!("go"));
    assert!(ctl.messages().iter().any(|m| m.text.contains("Go ignored")));
}

#[test]
fn a_removed_port_is_reported_and_reconnected() {
    let dir = TestDir::new("port");
    let sim = SimMidi::with_ports(&[PORT]);
    let mut ctl = controller(&dir.0, &sim, MidiAction::Marker);
    ctl.record().unwrap();
    sim.unplug(PORT);
    tick_until(&mut ctl, "lost", |c| {
        matches!(c.midi_link(), MidiLink::Lost { .. })
    });
    assert!(ctl
        .messages()
        .iter()
        .any(|m| m.text.contains("reconnects when the port returns")));
    assert_eq!(sim.receive(PORT, &[0xC1, 3]), 0);
    sim.plug(PORT);
    tick_until(&mut ctl, "back", |c| {
        *c.midi_link() == MidiLink::Connected(PORT.into())
    });
    step(&mut ctl, 2);
    midi(&mut ctl, &sim, &[0xC1, 0x03]);
    let (s, _) = stop(&mut ctl, &dir.0);
    assert_eq!(s.markers.len(), 1);
    assert_eq!(s.markers[0].name, "Program 4");

    // Off closes the port.
    let mut m = ctl.midi_settings().clone();
    m.enabled = false;
    ctl.set_midi(m).unwrap();
    assert_eq!(*ctl.midi_link(), MidiLink::Off);
    assert_eq!(sim.open_count(PORT), 0);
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
fn the_midi_window_and_indicator_draw() {
    let dir = TestDir::new("window");
    let sim = SimMidi::with_ports(&[PORT, "Other"]);
    let ctl = controller(&dir.0, &sim, MidiAction::Go);
    let mut app = osmt_app::OsmtApp::new(ctl);
    app.midi.open = true;
    let ctx = eframe::egui::Context::default();
    for _ in 0..3 {
        frame(&ctx, &mut app);
    }
    sim.unplug(PORT);
    let deadline = Instant::now() + WAIT;
    while !matches!(app.ctl.midi_link(), MidiLink::Lost { .. }) {
        assert!(Instant::now() < deadline);
        frame(&ctx, &mut app);
        std::thread::sleep(Duration::from_millis(5));
    }
    frame(&ctx, &mut app);
    assert!(app.midi.open);
}
