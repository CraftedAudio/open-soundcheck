// SPDX-License-Identifier: GPL-3.0-or-later

//! Milestone 19 acceptance tests on the fake device, through the app
//! controller (FR-30, FR-31): Go starts a song's tied segment on its exact
//! samples and the click takes the song's tempo with beat 1 there; the
//! click plays while stopped, takes a tapped tempo, is switched by OSC and
//! shows in the status; it is refused without a click track and switched
//! off by playback; the Setlist window with its click section draws.

// Test-only crate: helpers may unwrap (CLAUDE.md allows it in tests).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use osmt_app::controller::{AddMedia, Mode, RemoteState};
use osmt_app::settings::{RemoteSettings, Settings};
use osmt_app::{Controller, OsmtApp};
use osmt_core::{Anchor, ClickSettings, ClickSound, TrackMode};
use osmt_engine::{click_sound, ChannelChoice, Device, FakeConfig, FakeSignal, FakeSpeed};
use osmt_wav::WavReader;
use rosc::{OscMessage, OscPacket, OscType};

// Any allocation inside an audio callback aborts this test binary (debug
// builds; the crate compiles the checker out of release builds).
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

const B: usize = 64; // frames per fake block
const OUTS: usize = 4;
const RATE: u32 = 48_000;
const WAIT: Duration = Duration::from_secs(20);

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osmt-app-click-{name}-{}-{}",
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
        channels: OUTS as u16,
        sample_rate: RATE,
        buffer_frames: B as u32,
        signal: FakeSignal::Counter,
        speed: FakeSpeed::Manual,
        ..FakeConfig::default()
    })
}

fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../osmt-engine/tests/fixtures/tone48-mono.wav")
}

fn read_wav(path: &Path) -> Vec<f32> {
    let mut r = WavReader::open(path).unwrap();
    let mut v = vec![0.0; r.info().num_samples as usize];
    let n = r.read_f32(&mut v).unwrap();
    v.truncate(n);
    v
}

fn channel(out: &[f32], ch: usize) -> Vec<f32> {
    out.as_chunks::<OUTS>()
        .0
        .iter()
        .map(|f| f[ch - 1])
        .collect()
}

/// Steps the play output, then the input, `blocks` times.
fn step(ctl: &mut Controller, blocks: usize) -> Vec<f32> {
    let mut out = Vec::new();
    for _ in 0..blocks {
        out.extend(ctl.step_play_output(1).unwrap());
        ctl.step_input(1).unwrap();
    }
    out
}

/// Ticks and steps until the play tracks are cued.
fn wait_cued(ctl: &mut Controller) {
    let deadline = Instant::now() + WAIT;
    loop {
        ctl.tick(Instant::now());
        if ctl.step_play_output(1).is_ok() {
            ctl.step_input(1).unwrap();
            if ctl.play_ready() {
                return;
            }
        }
        assert!(Instant::now() < deadline, "play tracks never cued");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A saved 4-track show `Tour.osmt`: tracks 1–2 record, 3 plays the
/// fixture tied to song "Opener" (120 BPM, 3/4), 4 is the click track.
fn setup(dir: &Path) -> Controller {
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(4).unwrap();
    ctl.arm_all();
    ctl.set_track_mode(3, TrackMode::Play).unwrap();
    ctl.set_track_mode(4, TrackMode::Play).unwrap();
    ctl.edit_setlist(|l| {
        l.paste("Opener\t4:05\t120\nBallad");
        l.songs[0].time_sig = Some([3, 4]);
    });
    let opener = ctl.setlist().unwrap().songs[0].id;
    ctl.save_show(Some(&dir.join("Tour.osmt"))).unwrap();
    ctl.add_media(
        &source(),
        AddMedia {
            track_id: 3,
            anchor: Anchor::Tied {
                song: opener,
                offset_s: 0.0,
            },
            channels: ChannelChoice::MonoMix,
        },
    )
    .unwrap();
    assert!(ctl.wait_media(WAIT));
    ctl.set_click_settings(Some(ClickSettings::new(4)));
    ctl.save_show(None).unwrap();
    ctl.new_folder(&dir.join("rec")).unwrap();
    ctl
}

#[test]
fn go_starts_a_tied_segment_and_the_click_follows_the_song() {
    let dir = TestDir::new("go");
    let mut ctl = setup(&dir.0);
    let media = read_wav(&source());
    let gain = ClickSettings::new(4).gain();
    wait_cued(&mut ctl);

    // Practice while stopped: 120 BPM from the setlist's next song.
    ctl.set_click_on(true).unwrap();
    assert!(ctl.click_on());
    let out = step(&mut ctl, 10);
    let accent = click_sound(ClickSound::Beep, true, RATE);
    let want: Vec<f32> = accent[..640].iter().map(|v| v * gain).collect();
    assert_eq!(channel(&out, 4), want, "beat 1 now");
    assert_eq!(ctl.click_tempo().map(|t| t.bpm), Some(120.0));

    ctl.record().unwrap();
    step(&mut ctl, 3);
    // Go: the segment from this frame, the click's beat 1 too.
    ctl.go().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let out = step(&mut ctl, 30); // 1920 frames
    assert_eq!(
        &channel(&out, 3)[..],
        &media[..1920],
        "on its exact samples"
    );
    let want: Vec<f32> = accent[..1920].iter().map(|v| v * gain).collect();
    assert_eq!(channel(&out, 4), want, "beat 1 on the Go frame");
    let t = ctl.click_tempo().unwrap();
    assert_eq!((t.bpm, t.beats_per_bar), (120.0, 3));
    assert_eq!(ctl.play_counters(), Some((0, 0)));

    // A tapped tempo for the click.
    let t0 = Instant::now();
    for i in 0..4 {
        ctl.tap_at(t0 + Duration::from_millis(600 * i));
    }
    assert_eq!(ctl.use_tapped_for_click().unwrap(), 100.0);
    assert_eq!(
        ctl.click_tempo().map(|t| (t.bpm, t.beats_per_bar)),
        Some((100.0, 3))
    );
    ctl.stop_recording().unwrap();

    // Playback switches the click off (it does not play in playback).
    ctl.play().unwrap();
    assert!(!ctl.click_on());
    assert!(ctl
        .messages()
        .iter()
        .any(|m| m.text.contains("does not play in playback")));
    let e = ctl.set_click_on(true).unwrap_err();
    assert!(e.to_string().contains("not in playback"), "{e}");
    ctl.pause();
}

#[test]
fn the_click_needs_a_play_track() {
    let mut ctl = Controller::with_device(Settings::default(), fake()).unwrap();
    ctl.new_show(4).unwrap();
    let e = ctl.set_click_on(true).unwrap_err();
    assert!(e.to_string().contains("Choose a play track"), "{e}");
    // A record track: kept, but it cannot sound.
    ctl.set_click_settings(Some(ClickSettings::new(2)));
    assert!(ctl.show().click.is_some());
    assert!(ctl.set_click_on(true).is_err());
    ctl.set_track_mode(2, TrackMode::Play).unwrap();
    ctl.tick(Instant::now());
    ctl.set_click_on(true).unwrap();
    assert!(ctl.click_on());
    // Removing the click track's settings switches it off.
    ctl.set_click_settings(None);
    assert!(!ctl.click_on());
}

fn osc_send(server: SocketAddr, addr: &str, args: Vec<OscType>) {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let p = OscPacket::Message(OscMessage {
        addr: addr.into(),
        args,
    });
    sock.send_to(&rosc::encoder::encode(&p).unwrap(), server)
        .unwrap();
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

#[test]
fn osc_switches_the_click_and_sets_its_tempo() {
    let dir = TestDir::new("osc");
    let mut ctl = setup(&dir.0);
    ctl.set_remote_bind(IpAddr::V4(Ipv4Addr::LOCALHOST));
    ctl.edit_remote(|r| {
        *r = RemoteSettings {
            enabled: true,
            osc_port: 0,
            web_port: 0,
            pin: Some("2468".into()),
            address: None,
            ..RemoteSettings::default()
        }
    })
    .unwrap();
    let RemoteState::On { osc, .. } = ctl.remote_state() else {
        panic!("remote not on");
    };
    assert!(ctl.setlist_status().click_available);
    osc_send(osc, "/osmt/click/on", vec![]);
    tick_until(&mut ctl, "click on", Controller::click_on);
    osc_send(osc, "/osmt/tempo", vec![OscType::Float(90.0)]);
    tick_until(&mut ctl, "tempo", |c| {
        c.click_tempo().is_some_and(|t| t.bpm == 90.0)
    });
    let st = ctl.setlist_status();
    assert!(st.click);
    assert_eq!(st.click_bpm, Some(90.0));
    osc_send(osc, "/osmt/click/off", vec![]);
    tick_until(&mut ctl, "click off", |c| !c.click_on());
    assert!(ctl
        .messages()
        .iter()
        .any(|m| m.text.contains("Click tempo 90 BPM")));
    assert_eq!(ctl.mode(), Mode::Idle);
}

#[test]
fn the_setlist_window_with_the_click_draws() {
    let dir = TestDir::new("draw");
    let ctl = setup(&dir.0);
    let mut app = OsmtApp::new(ctl);
    app.setlist.open = true;
    app.ctl.set_click_on(true).unwrap();
    let ctx = egui::Context::default();
    for _ in 0..3 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 1000.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.draw(ui));
        out.textures_delta.clear();
        assert!(!ctx.tessellate(out.shapes, out.pixels_per_point).is_empty());
    }
    assert!(app.ctl.click_on());
}
